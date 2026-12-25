//! Downloaded files, each stored once under its own hash.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256, Sha512};

use crate::{
    cache::{CachePaths, hex_encode},
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    http, report,
};

use super::{home, model::FilePin, source::Login};

const WORKERS: usize = 8;

pub enum Hasher {
    Sha256(Sha256),
    Sha512(Box<Sha512>),
}

impl Hasher {
    pub fn for_digest(digest: &str) -> Result<Self> {
        match digest.split_once(':') {
            Some(("sha256", hex)) if is_hex(hex, 64) => Ok(Self::Sha256(Sha256::new())),
            Some(("sha512", hex)) if is_hex(hex, 128) => Ok(Self::Sha512(Box::new(Sha512::new()))),
            _ => Err(NodgetError::Message(format!(
                "`{digest}` is not a hash Nodget can check"
            ))),
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha256(hasher) => hasher.update(bytes),
            Self::Sha512(hasher) => hasher.update(bytes),
        }
    }

    pub fn finish(self) -> String {
        match self {
            Self::Sha256(hasher) => format!("sha256:{}", hex_encode(&hasher.finalize())),
            Self::Sha512(hasher) => format!("sha512:{}", hex_encode(&hasher.finalize())),
        }
    }
}

// lowercase only, because the hash becomes a file name
fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// `sha512-<base64>` as npm writes it, or nothing without a sha512.
pub fn digest_from_sri(integrity: &str) -> Option<String> {
    crate::artifact::integrity_sha512_hex(integrity)
        .ok()
        .map(|hex| format!("sha512:{hex}"))
}

pub fn sri_from_digest(digest: &str) -> Option<String> {
    let (kind, hex) = digest.split_once(':')?;
    let bytes: Option<Vec<u8>> = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(hex.get(index..index + 2)?, 16).ok())
        .collect();
    Some(format!("{kind}-{}", STANDARD.encode(bytes?)))
}

pub fn hash_file(path: &Path, digest: &str) -> Result<String> {
    let mut hasher = Hasher::for_digest(digest)?;
    let mut file = File::open(path).map_err(home::io(path, "opening"))?;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(home::io(path, "reading"))?;
        if read == 0 {
            return Ok(hasher.finish());
        }
        hasher.update(&buffer[..read]);
    }
}

pub struct FileCache {
    paths: CachePaths,
    shared: Option<String>,
}

impl FileCache {
    pub fn open(shared: Option<String>) -> Result<Self> {
        let paths = CachePaths::discover()?;
        paths.ensure_base_dirs()?;
        Ok(Self { paths, shared })
    }

    pub fn paths(&self) -> &CachePaths {
        &self.paths
    }

    /// npm files keep the place older Nodget versions gave them.
    pub fn path(&self, digest: &str) -> PathBuf {
        match digest.split_once(':') {
            Some(("sha512", hex)) => self
                .paths
                .npm_tarballs_dir()
                .join(format!("sha512-{hex}.tgz")),
            _ => self
                .paths
                .root()
                .join("files")
                .join(digest.replace(':', "-")),
        }
    }

    /// The cached file, but only while it still matches its hash.
    pub fn checked(&self, digest: &str) -> Result<Option<PathBuf>> {
        let path = self.path(digest);
        if !path.is_file() {
            return Ok(None);
        }
        if hash_file(&path, digest)? == digest {
            return Ok(Some(path));
        }
        fs::remove_file(&path).map_err(home::io(&path, "removing damaged"))?;
        Ok(None)
    }

    /// Fetch whatever is missing. Every file is checked, cached or not.
    pub fn fetch_all(
        &self,
        files: &[FilePin],
        locations: &BTreeMap<String, String>,
        login: Option<&Login>,
    ) -> Result<u64> {
        super::clean::hold(&self.paths)?;
        let next = AtomicUsize::new(0);
        let failure: Mutex<Option<NodgetError>> = Mutex::new(None);
        let failed = || failure.lock().unwrap_or_else(PoisonError::into_inner);
        thread::scope(|scope| {
            for _ in 0..WORKERS.min(files.len()) {
                scope.spawn(|| {
                    while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if failed().is_some() {
                            return;
                        }
                        if let Err(error) = self.fetch(file, locations, login) {
                            failed().get_or_insert(error);
                            return;
                        }
                    }
                });
            }
        });
        if let Some(error) = failure.into_inner().unwrap_or_else(PoisonError::into_inner) {
            return Err(error);
        }
        let mut total = 0;
        for file in files {
            let path = self.path(&file.digest);
            total += fs::metadata(&path)
                .map_err(home::io(&path, "reading"))?
                .len();
        }
        Ok(total)
    }

    pub fn fetch(
        &self,
        file: &FilePin,
        locations: &BTreeMap<String, String>,
        login: Option<&Login>,
    ) -> Result<PathBuf> {
        if let Some(path) = self.checked(&file.digest)? {
            return Ok(path);
        }
        let url = locations.get(&file.digest).ok_or_else(|| {
            NodgetError::Message(format!("no address is known for `{}`", file.name))
        })?;
        // a file from a private source is never asked for anywhere else
        if login.is_none()
            && let Some(mirror) = self
                .shared
                .as_deref()
                .and_then(|shared| on_mirror(shared, url))
        {
            match self.download(file, &mirror, None) {
                Ok(path) => return Ok(path),
                Err(error) => report::step(format!(
                    "The shared cache could not help with {}, asking the source: {}",
                    file.name,
                    crate::render_error(&error)
                )),
            }
        }
        self.download(file, url, login.and_then(|login| login.token_for(url)))
    }

    /// Keep a file nobody published a hash for, and return the one it has.
    pub fn adopt(&self, name: &str, url: &str) -> Result<String> {
        let dir = self.paths.root().join("files");
        self.paths.ensure_managed_dir(&dir)?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(&dir).map_err(home::io(&dir, "writing in"))?;
        report::step(format!("Downloading {name}"));
        let (mut response, _) = open_url(url, None)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let read = response
                .read(&mut buffer)
                .map_err(home::io(&dir, "reading into"))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            temporary
                .write_all(&buffer[..read])
                .map_err(|error| disk_error(&dir, error))?;
        }
        let digest = format!("sha256:{}", hex_encode(&hasher.finalize()));
        let path = self.path(&digest);
        temporary
            .persist(&path)
            .map_err(|error| home::io(&path, "saving")(error.error))?;
        Ok(digest)
    }

    fn download(&self, file: &FilePin, url: &str, token: Option<&str>) -> Result<PathBuf> {
        let path = self.path(&file.digest);
        let parent = path.parent().ok_or_else(|| {
            NodgetError::Message(format!("invalid cache path {}", path.display()))
        })?;
        self.paths.ensure_managed_dir(parent)?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(parent).map_err(home::io(parent, "writing in"))?;
        let mut hasher = Hasher::for_digest(&file.digest)?;
        let (mut response, total) = open_url(url, token)?;
        let progress = report::transfer(format!("Downloading {}", file.name), total);
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let read = response.read(&mut buffer).map_err(|error| {
                Stop::new(
                    StopCode::SourceUnreachable,
                    format!("the download of {} stopped: {error}", file.name),
                )
            })?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            temporary
                .write_all(&buffer[..read])
                .map_err(|error| disk_error(&path, error))?;
            progress.advance(read as u64);
        }
        progress.finish();
        let actual = hasher.finish();
        if actual != file.digest {
            return Err(Stop::new(
                StopCode::HashMismatch,
                format!(
                    "{} from {url} is not the file that was expected, so it was thrown away",
                    file.name
                ),
            )
            .with("expected", &file.digest)
            .with("got", actual)
            .into());
        }
        temporary
            .as_file()
            .sync_all()
            .map_err(home::io(&path, "saving"))?;
        // whoever else got here first stored the same bytes
        match temporary.persist_noclobber(&path) {
            Ok(_) => Ok(path),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(path),
            Err(error) => Err(home::io(&path, "saving")(error.error)),
        }
    }
}

fn disk_error(path: &Path, error: io::Error) -> NodgetError {
    if error.kind() == io::ErrorKind::StorageFull {
        return Stop::new(
            StopCode::CannotRunHere,
            "the disk is full. Installed tools were not touched",
        )
        .next("nodget cache prune")
        .into();
    }
    home::io(path, "writing")(error)
}

/// The same path on the shared cache, for files npm serves.
fn on_mirror(shared: &str, url: &str) -> Option<String> {
    let path = url.strip_prefix("https://registry.npmjs.org/")?;
    Some(format!("{}/{path}", shared.trim_end_matches('/')))
}

fn open_url(url: &str, token: Option<&str>) -> Result<(Box<dyn Read>, Option<u64>)> {
    if let Some(path) = url.strip_prefix("file://") {
        let path = Path::new(path);
        let file = File::open(path).map_err(home::io(path, "opening"))?;
        let length = file.metadata().ok().map(|metadata| metadata.len());
        return Ok((Box::new(file), length));
    }
    let context = || format!("downloading {url}");
    let mut request = http::client()?.get(url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|source| NodgetError::Http {
            context: context(),
            source,
        })?;
    // reqwest follows redirects across schemes, so an https download could
    // otherwise finish over plain http
    if url.starts_with("https://") && response.url().scheme() != "https" {
        return Err(Stop::new(
            StopCode::Refused,
            format!("{url} redirected to an address without encryption"),
        )
        .into());
    }
    let length = response.content_length();
    Ok((Box::new(response), length))
}

#[cfg(test)]
mod tests {
    use super::{digest_from_sri, on_mirror, sri_from_digest};

    #[test]
    fn npm_and_nodget_spell_the_same_hash() {
        let digest = format!("sha512:{}", "ab".repeat(64));
        let sri = sri_from_digest(&digest).unwrap();
        assert_eq!(digest_from_sri(&sri), Some(digest));
        assert_eq!(digest_from_sri("sha1-abc"), None);
    }

    #[test]
    fn only_npm_files_are_asked_of_the_shared_cache() {
        assert_eq!(
            on_mirror(
                "http://127.0.0.1:1/",
                "https://registry.npmjs.org/a/-/a-1.0.0.tgz"
            )
            .as_deref(),
            Some("http://127.0.0.1:1/a/-/a-1.0.0.tgz")
        );
        assert_eq!(
            on_mirror("http://127.0.0.1:1", "https://npm.acme.test/a.tgz"),
            None
        );
    }
}
