//! npm behind the shared cache. A list or file is fetched the first time
//! somebody asks, checked, and kept.

use std::{
    collections::HashMap,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::{
    db::{Db, failed},
    files::Files,
};
use crate::{
    contract::{Stop, StopCode},
    error::{GitxError, Result},
    signatures::{self, PublicKey, Signature},
    time,
    tool::{Hasher, digest_from_sri, home},
};

/// Asking for a name npm does not have costs it nothing for this long.
const UNKNOWN_FRESH: Duration = Duration::from_secs(60);
const MOST_UNKNOWN: usize = 10_000;
/// A crowd asking for different things is still polite to npm.
const AT_ONCE: usize = 32;
/// The longest lists are 50 MB, and several times that while they are read.
const LISTS_AT_ONCE: usize = 2;

/// Held by whoever asks npm, with when that last failed.
pub(super) type Flight = Arc<tokio::sync::Mutex<Option<Instant>>>;

pub struct Origin {
    pub url: String,
    /// where npm publishes what changed, when it is followed
    pub feed: Option<String>,
    /// what our own addresses start with
    pub ours: String,
    pub lists: PathBuf,
    pub http: reqwest::Client,
    pub limit: u64,
    /// accept files npm did not sign, for registries that cannot
    pub unsigned: bool,
    keys: tokio::sync::RwLock<Vec<PublicKey>>,
    flights: Mutex<HashMap<String, Flight>>,
    pub(super) followed: std::sync::atomic::AtomicBool,
    pub(super) failure: Mutex<Option<String>>,
    pub(super) resting: Mutex<Option<Instant>>,
    unknown: Mutex<HashMap<String, Instant>>,
    pub(super) turns: tokio::sync::Semaphore,
    reading: tokio::sync::Semaphore,
}

/// The part of a list that says where its files are.
#[derive(serde::Deserialize)]
struct Places {
    #[serde(default)]
    versions: HashMap<String, Place>,
    #[serde(default)]
    time: Value,
}

#[derive(serde::Deserialize)]
struct Place {
    #[serde(default)]
    dist: Value,
}

/// A list ready to send, already compressed.
pub struct List {
    pub body: Vec<u8>,
    pub tag: String,
    /// npm could not be asked, so this may be behind
    pub stale: bool,
}

#[derive(Debug, Clone)]
pub struct UpstreamFile {
    pub package: String,
    pub version: String,
    pub digest: String,
}

pub(super) fn unreachable(url: &str, error: &reqwest::Error) -> GitxError {
    let why = match error.status() {
        Some(status) => format!("answered {status}"),
        None => "could not be reached".to_string(),
    };
    Stop::new(StopCode::SourceUnreachable, format!("{url} {why}")).into()
}

impl Origin {
    pub fn new(
        url: String,
        feed: Option<String>,
        ours: String,
        lists: PathBuf,
        http: reqwest::Client,
        limit: u64,
        unsigned: bool,
    ) -> Self {
        Self {
            url,
            feed,
            ours,
            lists,
            http,
            limit,
            unsigned,
            keys: tokio::sync::RwLock::new(Vec::new()),
            flights: Mutex::new(HashMap::new()),
            followed: std::sync::atomic::AtomicBool::new(false),
            failure: Mutex::new(None),
            resting: Mutex::new(None),
            unknown: Mutex::new(HashMap::new()),
            turns: tokio::sync::Semaphore::new(AT_ONCE),
            reading: tokio::sync::Semaphore::new(LISTS_AT_ONCE),
        }
    }

    /// A hundred people asking for the same thing wait for one request.
    pub(super) fn flight(&self, key: &str) -> Flight {
        let mut flights = self.flights.lock().unwrap_or_else(PoisonError::into_inner);
        flights.retain(|_, flight| Arc::strong_count(flight) > 1);
        Arc::clone(flights.entry(key.to_string()).or_default())
    }

    pub(super) fn is_unknown(&self, name: &str) -> bool {
        self.unknown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .is_some_and(|at| at.elapsed() < UNKNOWN_FRESH)
    }

    pub(super) fn set_unknown(&self, name: &str) {
        let mut unknown = self.unknown.lock().unwrap_or_else(PoisonError::into_inner);
        if unknown.len() >= MOST_UNKNOWN {
            unknown.retain(|_, at| at.elapsed() < UNKNOWN_FRESH);
        }
        if unknown.len() < MOST_UNKNOWN {
            unknown.insert(name.to_string(), Instant::now());
        }
    }

    pub(super) fn list_path(&self, name: &str, kind: &str) -> PathBuf {
        let key = crate::cache::sanitize_key(name);
        self.lists
            .join(key.get(..2).unwrap_or("_"))
            .join(format!("{key}.{kind}.json.gz"))
    }

    pub(super) async fn refresh(&self, db: &Db, name: &str) -> Result<bool> {
        let _turn = self.turns.acquire().await;
        let url = format!("{}/{}", self.url, crate::npm::encode_package_name(name));
        let tag: Option<String> = db
            .read(|db| {
                db.query_row("SELECT tag FROM upstream WHERE name = ?1", [name], |row| {
                    row.get(0)
                })
                .optional()
            })?
            .flatten()
            // npm would say that nothing changed, about a list that is not here
            .filter(|_| self.has_list(name));
        let mut request = self.http.get(&url).timeout(Duration::from_secs(60));
        if let Some(tag) = &tag {
            request = request.header("if-none-match", tag);
        }
        let answer = request
            .send()
            .await
            .map_err(|error| unreachable(&self.url, &error))?;
        let touch = |tag: Option<&str>, gone: bool| {
            db.write(|write| {
                write
                    .execute(
                        "INSERT INTO upstream(name, tag, checked, stale, gone) VALUES(?1, ?2, ?3, 0, ?4)
                         ON CONFLICT(name) DO UPDATE SET tag = coalesce(excluded.tag, tag),
                           checked = excluded.checked, stale = 0, gone = excluded.gone",
                        params![name, tag, time::unix_now().cast_signed(), gone],
                    )
                    .map(drop)
                    .map_err(failed)
            })
        };
        if answer.status() == reqwest::StatusCode::NOT_MODIFIED {
            touch(None, false)?;
            return Ok(true);
        }
        if answer.status() == reqwest::StatusCode::NOT_FOUND {
            if self.is_fresh(db, name)?.is_some() {
                touch(None, true)?;
            }
            return Ok(false);
        }
        let answer = answer
            .error_for_status()
            .map_err(|error| unreachable(&self.url, &error))?;
        let new_tag = answer
            .headers()
            .get("etag")
            .and_then(|tag| tag.to_str().ok())
            .map(str::to_string);
        let body = answer
            .bytes()
            .await
            .map_err(|error| unreachable(&self.url, &error))?;
        let turn = self.reading.acquire().await;
        tokio::task::block_in_place(|| self.keep_list(db, name, &body))?;
        drop(turn);
        touch(new_tag.as_deref(), false)?;
        Ok(true)
    }

    /// The hash of a file by its path, fetching and storing it if this is the
    /// first time anyone asked.
    pub async fn file(
        self: &Arc<Self>,
        db: &Arc<Db>,
        files: &Files,
        name: &str,
        path: &str,
    ) -> Result<Option<UpstreamFile>> {
        let saved = || {
            db.read(|db| {
                db.query_row(
                    "SELECT package, version, digest FROM upstream_file WHERE path = ?1",
                    [path],
                    |row| {
                        Ok(UpstreamFile {
                            package: row.get(0)?,
                            version: row.get(1)?,
                            digest: row.get(2)?,
                        })
                    },
                )
                .optional()
            })
        };
        if let Some(file) = saved()? {
            return Ok(Some(file));
        }
        let flight = self.flight(&format!("file {path}"));
        let _turn = flight.lock().await;
        if let Some(file) = saved()? {
            return Ok(Some(file));
        }
        if self.list(db, name, false).await?.is_none() {
            return Ok(None);
        }
        let mut found = tokio::task::block_in_place(|| self.find_version(name, path))?;
        if found.is_none() {
            // published since the list was read
            self.refresh(db, name).await?;
            found = tokio::task::block_in_place(|| self.find_version(name, path))?;
        }
        let Some((version, dist, published)) = found else {
            return Ok(None);
        };
        let integrity = dist["integrity"].as_str().unwrap_or_default();
        let Some(digest) = digest_from_sri(integrity) else {
            return Err(Stop::new(
                StopCode::HashMismatch,
                format!("npm gives no usable hash for {name}@{version}, so it is not passed on"),
            )
            .into());
        };
        self.check_signature(name, &version, integrity, &dist, published.as_deref())
            .await?;
        let size = self.fetch(files, path, &digest).await?;
        db.write(|write| {
            write
                .execute(
                    "INSERT OR IGNORE INTO upstream_file VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        path,
                        name,
                        version,
                        digest,
                        size.cast_signed(),
                        time::unix_now().cast_signed()
                    ],
                )
                .map(drop)
                .map_err(failed)
        })?;
        Ok(Some(UpstreamFile {
            package: name.to_string(),
            version,
            digest,
        }))
    }

    fn find_version(
        &self,
        name: &str,
        path: &str,
    ) -> Result<Option<(String, Value, Option<String>)>> {
        let Places { versions, time } = self.read_list(name)?;
        let found = versions.into_iter().find(|(_, document)| {
            // the list may still hold an address this registry had before
            document.dist["tarball"]
                .as_str()
                .and_then(|link| link.split_once("://")?.1.split_once('/'))
                .is_some_and(|(_, link)| format!("/{link}").ends_with(path))
        });
        Ok(found.map(|(version, document)| {
            let published = time[&version].as_str().map(str::to_string);
            (version, document.dist, published)
        }))
    }

    async fn check_signature(
        &self,
        name: &str,
        version: &str,
        integrity: &str,
        dist: &Value,
        published: Option<&str>,
    ) -> Result<()> {
        if self.unsigned {
            return Ok(());
        }
        let signatures: Vec<Signature> =
            serde_json::from_value(dist["signatures"].clone()).unwrap_or_default();
        let text = signatures::statement(name, version, integrity);
        for attempt in 0..2 {
            let known = self.keys.read().await;
            // npm signed older releases later, with the key of that day
            let good = signatures::verify(&known, &signatures, text.as_bytes(), published);
            drop(known);
            if good {
                return Ok(());
            }
            if attempt == 0 {
                *self.keys.write().await = self.fetch_keys().await?;
            }
        }
        Err(Stop::new(
            StopCode::HashMismatch,
            format!(
                "npm's signature for {name}@{version} is missing or wrong, so it is not passed on"
            ),
        )
        .into())
    }

    /// npm's signing keys, asked for once.
    pub async fn known_keys(&self) -> Vec<PublicKey> {
        if self.keys.read().await.is_empty()
            && let Ok(keys) = self.fetch_keys().await
        {
            *self.keys.write().await = keys;
        }
        self.keys.read().await.clone()
    }

    async fn fetch_keys(&self) -> Result<Vec<PublicKey>> {
        let answer = self
            .http
            .get(format!("{}/-/npm/v1/keys", self.url))
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| unreachable(&self.url, &error))?;
        let body: Value = answer
            .json()
            .await
            .map_err(|error| unreachable(&self.url, &error))?;
        Ok(serde_json::from_value(body["keys"].clone()).unwrap_or_default())
    }

    async fn fetch(&self, files: &Files, path: &str, digest: &str) -> Result<u64> {
        let _turn = self.turns.acquire().await;
        let url = format!("{}{path}", self.url);
        let answer = self
            .http
            .get(&url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| unreachable(&url, &error))?;
        std::fs::create_dir_all(&self.lists).map_err(home::io(&self.lists, "creating"))?;
        let near = match files {
            // the same disk, so storing it is a rename
            Files::Folder(root) => {
                std::fs::create_dir_all(root).map_err(home::io(root, "creating"))?;
                root.clone()
            }
            Files::Bucket { .. } => self.lists.clone(),
        };
        let mut temporary =
            tempfile::NamedTempFile::new_in(&near).map_err(home::io(&near, "writing in"))?;
        let mut hasher = Hasher::for_digest(digest)?;
        let mut size = 0_u64;
        let mut body = answer.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|error| unreachable(&url, &error))?;
            size += chunk.len() as u64;
            if size > self.limit {
                return Err(Stop::new(
                    StopCode::Refused,
                    format!("{path} is larger than this registry accepts"),
                )
                .into());
            }
            hasher.update(&chunk);
            temporary
                .write_all(&chunk)
                .map_err(home::io(&near, "writing in"))?;
        }
        if hasher.finish() != digest {
            return Err(Stop::new(
                StopCode::HashMismatch,
                format!("{url} is not the file npm describes, so it was thrown away"),
            )
            .into());
        }
        files.put(digest, temporary).await?;
        Ok(size)
    }
}
