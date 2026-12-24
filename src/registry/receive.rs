//! Reading what a package manager sends when it publishes, without letting a
//! few large packages at once fill the memory.

use std::{borrow::Cow, collections::HashMap, time::Duration};

use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::SemaphorePermit;

use super::{
    App,
    api::{Fail, fail},
};

/// What all uploads together may hold. `compose.yaml` gives the whole
/// registry 1 GB, and two of the largest packages fit in this at once.
pub const MOST_MB: u32 = 576;
/// Somebody who stops halfway must not keep others waiting.
const SILENCE: Duration = Duration::from_secs(30);

/// The parts of an npm request that decide something. Everything else is read
/// from the package file.
#[derive(Deserialize)]
struct Document<'a> {
    name: Option<String>,
    #[serde(rename = "_rev")]
    revision: Option<String>,
    access: Option<String>,
    #[serde(rename = "dist-tags")]
    tags: Option<HashMap<String, Value>>,
    #[serde(borrow, rename = "_attachments")]
    attachments: Option<HashMap<String, Attachment<'a>>>,
    versions: Option<HashMap<String, Listed>>,
    /// sent by `gitx publish` once a person has seen the warning
    #[serde(default, rename = "gitxSecretsSeen")]
    secrets_seen: bool,
}

#[derive(Deserialize)]
struct Attachment<'a> {
    #[serde(borrow, default)]
    data: Cow<'a, str>,
}

#[derive(Deserialize)]
struct Listed {
    deprecated: Option<Value>,
}

pub struct Upload {
    pub name: String,
    pub access: Option<String>,
    pub tags: Vec<(String, String)>,
    pub file: Vec<u8>,
    pub secrets_seen: bool,
}

/// npm's whole list sent back with something changed.
pub struct Edit {
    pub revision: Option<String>,
    /// the versions still in it, with their warnings
    pub versions: HashMap<String, String>,
}

pub enum Sent {
    Release(Upload),
    Edit(Edit),
}

fn bad(why: impl Into<String>) -> Fail {
    fail(StatusCode::BAD_REQUEST, why)
}

fn understand(body: &[u8]) -> std::result::Result<Sent, Fail> {
    let document: Document<'_> = serde_json::from_slice(body)
        .map_err(|error| bad(format!("that is not a publish request: {error}")))?;
    let attachments = document.attachments.unwrap_or_default();
    if attachments.is_empty() {
        let versions = document
            .versions
            .ok_or_else(|| bad("there is no package file in this request"))?;
        return Ok(Sent::Edit(Edit {
            revision: document.revision,
            versions: versions
                .into_iter()
                .map(|(version, listed)| {
                    let warning = listed.deprecated.as_ref().and_then(Value::as_str);
                    (version, warning.unwrap_or_default().to_string())
                })
                .collect(),
        }));
    }
    let file = attachments
        .iter()
        // npm also attaches its own provenance file, which nobody here can check
        .find(|(name, _)| name.ends_with(".tgz"))
        .and_then(|(_, file)| STANDARD.decode(file.data.as_bytes()).ok())
        .ok_or_else(|| bad("the package file is missing"))?;
    Ok(Sent::Release(Upload {
        name: document.name.unwrap_or_default(),
        access: document.access,
        tags: document
            .tags
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(tag, version)| Some((tag, version.as_str()?.to_string())))
            .collect(),
        file,
        secrets_seen: document.secrets_seen,
    }))
}

impl App {
    /// The space one upload takes is held for as long as the permit lives.
    pub async fn receive(
        &self,
        headers: &HeaderMap,
        body: Body,
    ) -> std::result::Result<(Sent, SemaphorePermit<'_>), Fail> {
        // a package travels as base64 inside JSON, which is a third larger
        let most = usize::try_from(self.config.file_limit_mb).unwrap_or(100) * 1024 * 1024 / 3 * 4
            + 8 * 1024 * 1024;
        let length = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok()?.parse::<usize>().ok())
            .unwrap_or(most);
        let too_large = || {
            fail(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("packages here are at most {} MB", self.config.file_limit_mb),
            )
        };
        if length > most {
            return Err(too_large());
        }
        // the request with the file in it, then that file with the last release
        let megabytes = u32::try_from(length * 2 / 1024 / 1024).unwrap_or(MOST_MB) + 1;
        let permit = self
            .uploads
            .acquire_many(megabytes.min(MOST_MB))
            .await
            .map_err(|_| fail(StatusCode::SERVICE_UNAVAILABLE, "the registry is stopping"))?;
        let mut whole = Vec::with_capacity(length);
        let mut parts = body.into_data_stream();
        while let Some(part) = tokio::time::timeout(SILENCE, parts.next())
            .await
            .map_err(|_| fail(StatusCode::REQUEST_TIMEOUT, "the upload stopped halfway"))?
        {
            let part = part.map_err(|_| bad("the upload was cut off"))?;
            if whole.len() + part.len() > most {
                return Err(too_large());
            }
            whole.extend_from_slice(&part);
        }
        let sent = tokio::task::block_in_place(|| understand(&whole))?;
        Ok((sent, permit))
    }
}

/// Read a refused upload to its end, because npm only shows an answer that
/// comes after it has sent everything.
pub async fn discard(body: Body, most: usize) {
    let mut parts = body.into_data_stream();
    let mut read = 0;
    while let Ok(Some(Ok(part))) = tokio::time::timeout(SILENCE, parts.next()).await {
        read += part.len();
        if read > most {
            return;
        }
    }
}
