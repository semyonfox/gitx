//! Package files, stored once under their hash and never overwritten.

use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use aws_lc_rs::{digest, hmac};
use axum::body::{Body, Bytes};
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use crate::{
    contract::{Stop, StopCode},
    error::{GitxError, Result},
    time,
    tool::{Hasher, home},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    /// `https://account.r2.cloudflarestorage.com` or your own server
    pub endpoint: String,
    pub name: String,
    #[serde(default = "auto")]
    pub region: String,
    /// names of the variables that hold the keys, never the keys
    pub key_env: String,
    pub secret_env: String,
}

/// How long a bucket may take to begin its answer, and to go quiet during one.
/// Neither limits the whole file, however slow the line is.
const FIRST_WORD: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_secs(20);
/// A bucket says nothing while it receives a file, so sending gets time for
/// its size. Slower than this many bytes a second is as good as stuck.
const SLOWEST: u64 = 100_000;
/// No package here may be larger, so a bigger file is not one of ours.
const LARGEST: u64 = 1024 * 1024 * 1024;

fn oversized() -> GitxError {
    GitxError::Message("a stored file is larger than any package may be".to_string())
}

fn auto() -> String {
    "auto".to_string()
}

#[derive(Clone)]
pub enum Files {
    Folder(PathBuf),
    Bucket {
        bucket: Bucket,
        key: String,
        secret: String,
        http: reqwest::Client,
    },
}

fn bucket_error(source: reqwest::Error) -> GitxError {
    GitxError::Http {
        context: "talking to the storage bucket".to_string(),
        // people asking for a file have no use for its address
        source: source.without_url(),
    }
}

fn silent(limit: Duration) -> GitxError {
    eprintln!(
        "the storage bucket did not answer within {} seconds",
        limit.as_secs()
    );
    Stop::new(
        StopCode::SourceUnreachable,
        format!(
            "the registry's file storage did not answer within {} seconds. Try again later",
            limit.as_secs()
        ),
    )
    .into()
}

/// Send it, and wait only so long for the answer to begin.
async fn answer(request: reqwest::RequestBuilder, limit: Duration) -> Result<reqwest::Response> {
    tokio::time::timeout(limit, request.send())
        .await
        .map_err(|_| silent(limit))?
        .map_err(bucket_error)
}

/// The body in pieces, given up on when it goes quiet.
fn steady(answer: reqwest::Response) -> impl Stream<Item = Result<Bytes>> + Send + 'static {
    futures_util::stream::try_unfold(answer, async |mut answer| {
        let piece = tokio::time::timeout(QUIET, answer.chunk())
            .await
            .map_err(|_| silent(QUIET))?
            .map_err(bucket_error)?;
        Ok(piece.map(|piece| (piece, answer)))
    })
}

impl Files {
    pub fn open(data: &Path, bucket: Option<&Bucket>) -> Result<Self> {
        let Some(bucket) = bucket else {
            return Ok(Self::Folder(data.join("files")));
        };
        // the limits above take the place of one that would also cut off a
        // long upload
        let http = super::client()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(super::no_client)?;
        let read = |name: &str| {
            std::env::var(name)
                .map_err(|_| GitxError::Message(format!("the storage key ${name} is not set")))
        };
        Ok(Self::Bucket {
            key: read(&bucket.key_env)?,
            secret: read(&bucket.secret_env)?,
            bucket: bucket.clone(),
            http,
        })
    }

    /// `sha512/ab/abcd…`, so no folder gets too big.
    fn place(digest: &str) -> String {
        let hex = digest.rsplit(':').next().unwrap_or(digest);
        format!("sha512/{}/{hex}", hex.get(..2).unwrap_or("00"))
    }

    /// Whether a folder takes a new file, or a bucket answers.
    pub async fn works(&self) -> bool {
        match self {
            Self::Folder(root) => tokio::task::block_in_place(|| {
                std::fs::create_dir_all(root)?;
                tempfile::NamedTempFile::new_in(root)?.write_all(&[0; 4096])
            })
            .is_ok(),
            Self::Bucket { .. } => self
                .has(&format!("sha512:{}", "0".repeat(128)))
                .await
                .is_ok(),
        }
    }

    pub async fn has(&self, digest: &str) -> Result<bool> {
        match self {
            Self::Folder(root) => {
                let path = root.join(Self::place(digest));
                tokio::fs::try_exists(&path)
                    .await
                    .map_err(home::io(&path, "looking for"))
            }
            Self::Bucket { http, .. } => {
                let request = self.signed(http, "HEAD", &Self::place(digest), b"");
                let answer = answer(request, FIRST_WORD).await?;
                if answer.status() == reqwest::StatusCode::NOT_FOUND {
                    return Ok(false);
                }
                answer
                    .error_for_status()
                    .map(|_| true)
                    .map_err(bucket_error)
            }
        }
    }

    /// Store a checked file. The caller has compared its hash already.
    pub async fn put(&self, digest: &str, from: tempfile::NamedTempFile) -> Result<()> {
        match self {
            Self::Folder(root) => {
                let path = root.join(Self::place(digest));
                let store = move || {
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent).map_err(home::io(parent, "creating"))?;
                    }
                    from.as_file()
                        .sync_all()
                        .map_err(home::io(&path, "saving"))?;
                    match from.persist_noclobber(&path) {
                        Ok(_) => {}
                        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(home::io(&path, "saving")(error.error)),
                    }
                    if let Some(parent) = path.parent() {
                        home::sync_dir(parent);
                    }
                    Ok(())
                };
                tokio::task::block_in_place(store)
            }
            Self::Bucket { http, .. } => {
                let body = tokio::fs::read(from.path())
                    .await
                    .map_err(home::io(from.path(), "reading"))?;
                let limit = QUIET + Duration::from_secs(body.len() as u64 / SLOWEST);
                let request = self.signed(http, "PUT", &Self::place(digest), &body);
                answer(request.body(body), limit)
                    .await?
                    .error_for_status()
                    .map(drop)
                    .map_err(bucket_error)
            }
        }
    }

    pub async fn stream(&self, digest: &str) -> Result<Option<(Body, Option<u64>)>> {
        match self {
            Self::Folder(root) => {
                let path = root.join(Self::place(digest));
                match tokio::fs::File::open(&path).await {
                    Ok(file) => {
                        let size = file.metadata().await.ok().map(|metadata| metadata.len());
                        let pieces = ReaderStream::with_capacity(file, 256 * 1024);
                        Ok(Some((proven(digest, pieces)?, size)))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(home::io(&path, "opening")(error)),
                }
            }
            Self::Bucket { http, .. } => {
                let request = self.signed(http, "GET", &Self::place(digest), b"");
                let answer = answer(request, FIRST_WORD).await?;
                if answer.status() == reqwest::StatusCode::NOT_FOUND {
                    return Ok(None);
                }
                let answer = answer.error_for_status().map_err(bucket_error)?;
                let size = answer.content_length();
                Ok(Some((proven(digest, steady(answer))?, size)))
            }
        }
    }

    pub async fn read(&self, digest: &str) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Folder(root) => {
                let path = root.join(Self::place(digest));
                let Ok(file) = tokio::fs::File::open(&path).await else {
                    return Ok(None);
                };
                let mut body = Vec::new();
                file.take(LARGEST + 1)
                    .read_to_end(&mut body)
                    .await
                    .map_err(home::io(&path, "reading"))?;
                if body.len() as u64 > LARGEST {
                    return Err(oversized());
                }
                Ok(Some(body))
            }
            Self::Bucket { http, .. } => {
                let request = self.signed(http, "GET", &Self::place(digest), b"");
                let answer = answer(request, FIRST_WORD).await?;
                if answer.status() == reqwest::StatusCode::NOT_FOUND {
                    return Ok(None);
                }
                let answer = answer.error_for_status().map_err(bucket_error)?;
                let mut body = Vec::new();
                let mut pieces = std::pin::pin!(steady(answer));
                while let Some(piece) = pieces.next().await {
                    let piece = piece?;
                    if (body.len() + piece.len()) as u64 > LARGEST {
                        return Err(oversized());
                    }
                    body.extend_from_slice(&piece);
                }
                Ok(Some(body))
            }
        }
    }

    /// A request signed the way S3, R2 and MinIO all expect.
    fn signed(
        &self,
        http: &reqwest::Client,
        method: &'static str,
        place: &str,
        body: &[u8],
    ) -> reqwest::RequestBuilder {
        let Self::Bucket {
            bucket,
            key,
            secret,
            ..
        } = self
        else {
            unreachable!("only a bucket is signed for");
        };
        let endpoint = bucket.endpoint.trim_end_matches('/');
        let host = endpoint.split("://").nth(1).unwrap_or(endpoint);
        let path = format!("/{}/{place}", bucket.name);
        let now = time::rfc3339(time::unix_now());
        // 2026-12-24T05:00:00Z becomes 20261224T050000Z
        let stamp: String = now
            .chars()
            .filter(|character| !matches!(character, '-' | ':'))
            .collect();
        let day = &stamp[..8];
        let hash = hex(digest::digest(&digest::SHA256, body).as_ref());
        let headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical = format!(
            "{method}\n{path}\n\nhost:{host}\nx-amz-content-sha256:{hash}\nx-amz-date:{stamp}\n\n{headers}\n{hash}"
        );
        let scope = format!("{day}/{}/s3/aws4_request", bucket.region);
        let text = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            hex(digest::digest(&digest::SHA256, canonical.as_bytes()).as_ref())
        );
        let mac = |key: &[u8], text: &str| {
            hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), text.as_bytes())
                .as_ref()
                .to_vec()
        };
        let signing = ["s3", "aws4_request"].iter().fold(
            mac(
                &mac(format!("AWS4{secret}").as_bytes(), day),
                &bucket.region,
            ),
            |key, part| mac(&key, part),
        );
        let method = match method {
            "PUT" => reqwest::Method::PUT,
            "HEAD" => reqwest::Method::HEAD,
            _ => reqwest::Method::GET,
        };
        http.request(method, format!("{endpoint}{path}"))
            .header("x-amz-date", &stamp)
            .header("x-amz-content-sha256", hash)
            .header(
                "authorization",
                format!(
                    "AWS4-HMAC-SHA256 Credential={key}/{scope}, SignedHeaders={headers}, Signature={}",
                    hex(&mac(&signing, &text))
                ),
            )
    }
}

/// The file as it is read, with the last piece held back until the whole of it
/// matches its hash. Otherwise the answer breaks off, so no client takes it for
/// complete and no cache in front keeps it.
fn proven<E>(
    digest: &str,
    pieces: impl Stream<Item = std::result::Result<Bytes, E>> + Send + 'static,
) -> Result<Body>
where
    E: Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
{
    struct Reading<S> {
        pieces: S,
        hasher: Option<Hasher>,
        held: Option<Bytes>,
        digest: String,
    }
    let start = Reading {
        pieces: Box::pin(pieces),
        hasher: Some(Hasher::for_digest(digest)?),
        held: None,
        digest: digest.to_string(),
    };
    Ok(Body::from_stream(futures_util::stream::try_unfold(
        start,
        async |mut now| {
            while let Some(hasher) = &mut now.hasher {
                if let Some(piece) = now.pieces.next().await {
                    let piece = piece.map_err(std::io::Error::other)?;
                    hasher.update(&piece);
                    if let Some(ready) = now.held.replace(piece) {
                        return Ok(Some((ready, now)));
                    }
                } else if now.hasher.take().map(Hasher::finish).as_ref() != Some(&now.digest) {
                    eprintln!(
                        "a stored file no longer matches its hash, {}. Run gitx registry check",
                        now.digest
                    );
                    return Err(std::io::Error::other("the stored file is damaged"));
                }
            }
            Ok(now.held.take().map(|last| (last, now)))
        },
    )))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
