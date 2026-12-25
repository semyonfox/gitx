//! What is inside a release, to read before running it.

use std::{collections::HashMap, sync::Arc};

use axum::{
    Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::get,
};
use maud::html;

use super::{package::chosen, page, shown};
use crate::{
    pack,
    registry::{
        App,
        api::{Fail, fail},
        people,
        store::{self, Release, State as ReleaseState, missing},
    },
    tool::{count, size},
};

/// Unpacking costs time on every visit, so big packages are left to npm.
const MOST_PACKED: u64 = 10_000_000;
const MOST_UNPACKED: u64 = 100_000_000;

pub fn routes() -> Router<Arc<App>> {
    Router::new().route("/-/p/{scope}/{name}/files", get(files))
}

/// A file name can hold anything, so it is encoded.
fn address(version: &str, file: &str) -> String {
    let query = reqwest::Url::parse_with_params("http://x/", [("v", version), ("file", file)]);
    format!(
        "?{}",
        query
            .as_ref()
            .ok()
            .and_then(|url| url.query())
            .unwrap_or_default()
    )
}

fn release(
    app: &App,
    headers: &HeaderMap,
    name: &str,
    version: Option<&String>,
) -> Result<Release, Fail> {
    let person = app.may_read(headers)?;
    let package = app
        .own(person.as_ref(), name)?
        .ok_or_else(|| missing(name))?;
    let all = app.db.read(|db| store::releases(db, name))?;
    let team = match &person {
        Some(person) => person.admin || people::role(&app.db, &package.scope, person.id)?.is_some(),
        None => false,
    };
    chosen(&all, version, app.decides(&package.scope, person.as_ref())?)
        // nobody else should copy from something that was called harmful
        .filter(|release| team || release.state != ReleaseState::Quarantined)
        .cloned()
        .ok_or_else(|| missing(name))
}

async fn files(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path((scope, name)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let name = format!("{scope}/{name}");
    let found = match release(&app, &headers, &name, query.get("v")) {
        Ok(release) if release.size > MOST_PACKED || release.changes.size > MOST_UNPACKED => {
            Err(fail(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "{name} is {}, which is too big to show here. `npm pack` gets the file without running it",
                    size(release.size.max(release.changes.size))
                ),
            ))
        }
        Ok(release) => match app.files.read(&release.digest).await {
            Ok(Some(body)) => Ok((release, body)),
            Ok(None) => Err(missing(&name)),
            Err(error) => Err(error.into()),
        },
        Err(failure) => Err(failure),
    };
    shown(&app, &headers, || {
        let (release, body) = found?;
        let person = app.visitor(&headers)?;
        let command = release.manifest["bin"]
            .as_object()
            .and_then(|bin| bin.values().next()?.as_str())
            .map(|path| path.trim_start_matches("./"));
        let wanted = query
            .get("file")
            .map(String::as_str)
            .or(command)
            .unwrap_or("package.json");
        let pack::Look { names, content } =
            tokio::task::block_in_place(|| pack::look(&body, wanted))?;
        Ok(page(
            &app,
            person.as_ref(),
            &format!("{name} files"),
            &html! {
                h1 { "Inside " (name) " " span.quiet { (release.version) } }
                p { a href={ "/-/p/" (name) "?v=" (release.version) } { "Back to the package" } }
                h2 { code { (wanted) } }
                @match &content {
                    None => p { "There is no such file in this release." },
                    Some(content) if content.contains(&0) => p { "This file is not text." },
                    Some(content) => {
                        pre.source tabindex="0" { (String::from_utf8_lossy(content)) }
                        @if content.len() as u64 == pack::MOST_SHOWN { p { "This file is longer than what is shown." } }
                    }
                }
                h2 { (count(names.len(), "file")) }
                ul { @for (path, bytes) in &names {
                    li { a href=(address(&release.version, path)) { (path) } " " small { (size(*bytes)) } }
                } }
            },
        ))
    })
}
