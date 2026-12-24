//! The addresses npm, pnpm, Yarn and Bun use, and a few of our own under
//! `/-/gitx/`. npm names cannot start with a dash, so the two never clash.

use std::{
    io::Write,
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::{
    App, lists, login,
    people::Can,
    receive::{Sent, discard},
    release::no_release,
    store::{self, State as ReleaseState, missing},
    web,
};
use crate::{
    contract::{StopCode, stop_code},
    error::GitxError,
    tool::one_line,
};

#[derive(Debug)]
pub struct Fail {
    pub status: StatusCode,
    pub message: String,
}

pub type Answer = std::result::Result<Response, Fail>;

pub fn fail(status: StatusCode, message: impl Into<String>) -> Fail {
    Fail {
        status,
        message: message.into(),
    }
}

impl From<GitxError> for Fail {
    fn from(error: GitxError) -> Self {
        let status = match stop_code(&error) {
            Some(StopCode::NotFound) => StatusCode::NOT_FOUND,
            Some(StopCode::Refused | StopCode::NeedsApproval) => StatusCode::FORBIDDEN,
            Some(StopCode::SourceUnreachable | StopCode::HashMismatch) => StatusCode::BAD_GATEWAY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let message = crate::render_error(&error);
        if status == StatusCode::INTERNAL_SERVER_ERROR {
            // paths and storage errors are for whoever runs this, not for callers
            eprintln!("error: {message}");
            return fail(
                status,
                "something went wrong here, and it was written to the log",
            );
        }
        fail(status, message)
    }
}

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        let mut answer = (
            self.status,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "error": self.message })),
        )
            .into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            answer
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        answer
    }
}

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))
}

impl App {
    /// The address to slow down when someone tries too much. Behind a proxy
    /// on this computer it is the one the proxy saw.
    pub fn caller(&self, from: SocketAddr, headers: &HeaderMap) -> IpAddr {
        let direct = from.ip();
        if !direct.is_loopback() && !self.config.behind_proxy {
            return direct;
        }
        headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.rsplit(',').next()?.trim().parse().ok())
            .unwrap_or(direct)
    }
}

pub fn routes(app: Arc<App>) -> Router {
    Router::new()
        .route("/-/ping", get(async || Json(json!({}))))
        .merge(super::public::routes())
        .merge(super::ours::routes())
        .merge(login::routes())
        .merge(web::routes())
        .fallback(package)
        // only a publish is larger, and that is read apart from the rest
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(axum::middleware::map_response(harden))
        .with_state(app)
}

async fn harden(mut answer: Response) -> Response {
    let headers = answer.headers_mut();
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "same-origin"),
        ("x-frame-options", "DENY"),
        (
            "content-security-policy",
            "default-src 'none'; style-src 'self'; script-src 'self'; img-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    ] {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    answer
}

/// `If-None-Match` answers with nothing when the reader is up to date.
pub fn tagged(
    headers: &HeaderMap,
    body: Vec<u8>,
    kind: &'static str,
    encoding: Option<&'static str>,
    cache: &'static str,
) -> Response {
    let tag = format!("\"{}\"", &crate::tool::digest_of(&body)[..32]);
    let known = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|known| {
            known
                .split(',')
                .any(|one| one.trim().trim_start_matches("W/") == tag)
        });
    let mut answer = if known {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, kind)], body).into_response()
    };
    let out = answer.headers_mut();
    if let Ok(tag) = HeaderValue::from_str(&tag) {
        out.insert(header::ETAG, tag);
    }
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    out.insert(
        header::VARY,
        HeaderValue::from_static("accept, accept-encoding"),
    );
    if let Some(encoding) = encoding {
        out.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    answer
}

const PUBLIC_LIST: &str = "public, max-age=60, stale-while-revalidate=30, stale-if-error=604800";
const PRIVATE: &str = "private, no-store";
/// A file never changes, but a CDN has to notice within a day that it is
/// refused, even when nobody told it.
const FOREVER: &str = "public, max-age=31536000, s-maxage=86400, immutable";

fn send_list(headers: &HeaderMap, packed: Vec<u8>, short: bool, cache: &'static str) -> Answer {
    let kind = if short {
        "application/vnd.npm.install-v1+json"
    } else {
        "application/json"
    };
    let takes_gzip = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("gzip"));
    if takes_gzip {
        return Ok(tagged(headers, packed, kind, Some("gzip"), cache));
    }
    let mut plain = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&packed[..]), &mut plain)
        .map_err(|_| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the saved list is damaged",
            )
        })?;
    Ok(tagged(headers, plain, kind, None, cache))
}

fn gzip(value: &Value) -> Vec<u8> {
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    // writing to memory cannot fail
    let _ = packed.write_all(value.to_string().as_bytes());
    packed.finish().unwrap_or_default()
}

/// `/name…` and `/@scope/name…`, however the slash was written.
fn split(uri: &Uri) -> Option<(String, String)> {
    let path = urlencoding::decode(uri.path().trim_start_matches('/')).ok()?;
    let slash = if path.starts_with('@') {
        let first = path.find('/')?;
        path[first + 1..].find('/').map(|at| at + first + 1)
    } else {
        path.find('/')
    };
    let (name, rest) = slash.map_or((&*path, ""), |at| (&path[..at], &path[at + 1..]));
    let good = !name.is_empty()
        && !name.starts_with(['.', '_', '-'])
        && name.len() <= 214
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_graphic() && !matches!(c, '\\' | '?' | '#' | '%'));
    good.then(|| (name.to_string(), rest.to_string()))
}

async fn package(
    State(app): State<Arc<App>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Answer {
    // npm never asks for a page, so whoever does is a person in a browser
    let page = method == Method::GET
        && headers
            .get(header::ACCEPT)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|kinds| kinds.contains("text/html"));
    let answer = answer(&app, &method, &uri, &headers, body).await;
    match answer {
        Err(failure) if page => Ok(web::sorry(&app, None, &failure)),
        answer => answer,
    }
}

async fn answer(
    app: &Arc<App>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: Body,
) -> Answer {
    let Some((name, rest)) = split(uri) else {
        return Err(fail(
            StatusCode::NOT_FOUND,
            "there is nothing at this address",
        ));
    };
    let parts: Vec<&str> = rest.split('/').filter(|part| !part.is_empty()).collect();
    match (method, parts.as_slice()) {
        (&Method::GET | &Method::HEAD, []) => app.send_package(headers, uri, &name).await,
        (&Method::GET | &Method::HEAD, ["-", file]) => app.send_file(headers, &name, file).await,
        (&Method::GET, [version]) => app.send_version(headers, &name, version).await,
        (&Method::PUT, []) => app.put(&name, None, headers, body).await,
        (&Method::PUT, ["-rev", revision]) => app.put(&name, Some(*revision), headers, body).await,
        (&Method::DELETE, ["-rev", revision]) => {
            let person = app.must_be(headers, Can::Publish)?;
            app.take_all_back(&person, &name, revision)
        }
        // npm asks for this after a version was taken out of the list
        (&Method::DELETE, ["-", _, "-rev", _]) => {
            app.must_be(headers, Can::Publish)?;
            Ok(Json(json!({ "ok": true })).into_response())
        }
        _ => Err(fail(
            StatusCode::NOT_FOUND,
            "there is nothing at this address",
        )),
    }
}

impl App {
    async fn send_package(&self, headers: &HeaderMap, uri: &Uri, name: &str) -> Answer {
        let short = headers
            .get(header::ACCEPT)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("application/vnd.npm.install-v1+json"));
        let Some(package) = self.own(self.person(headers)?.as_ref(), name)? else {
            let list = self.upstream(name, short).await?;
            let cache = if self.config.private {
                PRIVATE
            } else {
                PUBLIC_LIST
            };
            return send_list(headers, list, short, cache);
        };
        let list = self.document(&package)?.ok_or_else(|| missing(name))?;
        // clients that are about to change it must not get an old copy
        let writing = uri
            .query()
            .is_some_and(|query| query.contains("write=true"));
        let cache = if package.private || self.config.private || writing {
            PRIVATE
        } else {
            PUBLIC_LIST
        };
        let list = if short {
            lists::short_list(&list)
        } else {
            list
        };
        send_list(headers, gzip(&list), short, cache)
    }

    async fn upstream(&self, name: &str, short: bool) -> std::result::Result<Vec<u8>, Fail> {
        let origin = self.origin.as_ref().ok_or_else(|| missing(name))?;
        let list = origin.list(&self.db, name, short).await?;
        self.refuse_blocked(name, "*")?;
        Ok(list.ok_or_else(|| missing(name))?.body)
    }

    fn refuse_blocked(&self, name: &str, version: &str) -> std::result::Result<(), Fail> {
        let reason: Option<String> = self.db.read(|db| {
            db.query_row(
                "SELECT reason FROM blocked WHERE package = ?1 AND version IN ('*', ?2)",
                params![name, version],
                |row| row.get(0),
            )
            .optional()
        })?;
        match reason {
            Some(reason) => Err(fail(
                StatusCode::FORBIDDEN,
                format!("{name} is blocked here: {reason}"),
            )),
            None => Ok(()),
        }
    }

    async fn send_version(&self, headers: &HeaderMap, name: &str, asked: &str) -> Answer {
        let (list, private) = match self.own(self.person(headers)?.as_ref(), name)? {
            Some(package) => {
                let private = package.private || self.config.private;
                (
                    self.document(&package)?.ok_or_else(|| missing(name))?,
                    private,
                )
            }
            None => {
                let packed = self.upstream(name, false).await?;
                let list = serde_json::from_reader(flate2::read::GzDecoder::new(&packed[..]))
                    .map_err(|_| {
                        fail(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "the saved list is damaged",
                        )
                    })?;
                (list, self.config.private)
            }
        };
        let version = list["dist-tags"][asked].as_str().unwrap_or(asked);
        let document = &list["versions"][version];
        if document.is_null() {
            return Err(fail(
                StatusCode::NOT_FOUND,
                format!("there is no {name}@{}", one_line(asked)),
            ));
        }
        let cache = if private { PRIVATE } else { PUBLIC_LIST };
        Ok(([(header::CACHE_CONTROL, cache)], Json(document.clone())).into_response())
    }

    async fn send_file(&self, headers: &HeaderMap, name: &str, file: &str) -> Answer {
        let person = self.person(headers)?;
        let (digest, cache) = match self.own(person.as_ref(), name)? {
            Some(package) => {
                let bare = name.rsplit('/').next().unwrap_or(name);
                let version = file
                    .strip_prefix(bare)
                    .and_then(|rest| rest.strip_prefix('-'))
                    .and_then(|rest| rest.strip_suffix(".tgz"))
                    .ok_or_else(|| missing(file))?;
                let (_, release) = self.find_release(name, version)?;
                match release.state {
                    ReleaseState::Quarantined => {
                        return Err(fail(
                            StatusCode::FORBIDDEN,
                            format!("{name}@{version} is refused here: {}", release.reason),
                        ));
                    }
                    ReleaseState::Held if !self.decides(&package.scope, person.as_ref())? => {
                        return Err(no_release(name, version));
                    }
                    ReleaseState::Held => {
                        return Err(fail(
                            StatusCode::NOT_FOUND,
                            format!("{name}@{version} is waiting for a person to look at it"),
                        ));
                    }
                    _ => {}
                }
                store::count_download(&self.db, name, version)?;
                let private = package.private || self.config.private;
                (release.digest, if private { PRIVATE } else { FOREVER })
            }
            None => {
                let origin = self.origin.as_ref().ok_or_else(|| missing(name))?;
                let path = format!("/{name}/-/{file}");
                let found = origin
                    .file(&self.db, &self.files, name, &path)
                    .await?
                    .ok_or_else(|| missing(file))?;
                self.refuse_blocked(&found.package, &found.version)?;
                (
                    found.digest,
                    if self.config.private {
                        PRIVATE
                    } else {
                        FOREVER
                    },
                )
            }
        };
        let (body, size) = self.files.stream(&digest).await?.ok_or_else(|| {
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the file is missing from storage",
            )
        })?;
        let mut answer = Response::new(Body::empty());
        let out = answer.headers_mut();
        out.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        out.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
        if let Ok(tag) = HeaderValue::from_str(&format!("\"{digest}\"")) {
            out.insert(header::ETAG, tag);
        }
        if let Some(size) = size {
            out.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
        }
        *answer.body_mut() = body;
        Ok(answer)
    }

    async fn put(
        &self,
        name: &str,
        revision: Option<&str>,
        headers: &HeaderMap,
        body: Body,
    ) -> Answer {
        let person = match self.holder(headers, Can::Publish) {
            Ok(person) => person,
            Err(failure) => {
                discard(body, 1024 * 1024 * 1024).await;
                return Err(failure);
            }
        };
        let (sent, _space) = self.receive(headers, body).await?;
        let upload = match sent {
            Sent::Release(upload) => upload,
            Sent::Edit(edit) => {
                let person = self.must_be(headers, Can::Publish)?;
                return self.edit(&person, name, revision, &edit);
            }
        };
        let done = self.publish(&person, name, upload).await?;
        let answer = json!({
            "ok": true, "success": true, "id": done.name, "version": done.version,
            "held": done.held, "changes": done.changes,
        });
        Ok((StatusCode::CREATED, Json(answer)).into_response())
    }
}
