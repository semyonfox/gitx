use std::{
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha512};

use crate::{
    cache::hex_encode,
    error::{NodgetError, Result},
    http, report,
};

const SHA512_LEN: usize = 64;
type Sha512Sum = [u8; SHA512_LEN];
const MAX_PACKAGE_JSON_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportOutcome {
    AlreadyCached(PathBuf),
    Imported(PathBuf),
}

pub fn ensure_tarball(
    cache_root: impl AsRef<Path>,
    tarball_url: &str,
    integrity: &str,
) -> Result<PathBuf> {
    let expected = sha512_integrity_digest(integrity)?;
    let path = tarball_path(cache_root, integrity)?;

    if path.exists() {
        match verify_file(&path, integrity) {
            Ok(()) => return Ok(path),
            Err(_) => fs::remove_file(&path).map_err(|source| NodgetError::Io {
                context: format!("removing corrupt cached tarball {}", path.display()),
                source,
            })?,
        }
    }

    let parent = path
        .parent()
        .ok_or_else(|| NodgetError::Message(format!("invalid cache path {}", path.display())))?;
    fs::create_dir_all(parent).map_err(|source| NodgetError::Io {
        context: format!("creating artifact cache directory {}", parent.display()),
        source,
    })?;

    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| NodgetError::Io {
            context: format!("creating temporary tarball in {}", parent.display()),
            source,
        })?;
    let temporary_path = temporary.path().to_path_buf();
    let actual = download_to(tarball_url, temporary.as_file_mut(), &temporary_path)?;
    verify_digest(&temporary_path, &expected, &actual)?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|source| NodgetError::Io {
            context: format!("syncing temporary tarball {}", temporary_path.display()),
            source,
        })?;
    persist_verified(temporary, &path, integrity)?;

    Ok(path)
}

/// Download a tarball nobody has pinned yet and cache it under the sha512 of
/// what actually arrived. Returns the cached path and its SRI integrity.
pub fn download_unpinned_tarball(
    cache_root: impl AsRef<Path>,
    tarball_url: &str,
) -> Result<(PathBuf, String)> {
    let parent = cache_root.as_ref().join("npm").join("tarballs");
    fs::create_dir_all(&parent).map_err(|source| NodgetError::Io {
        context: format!("creating artifact cache directory {}", parent.display()),
        source,
    })?;

    let mut temporary =
        tempfile::NamedTempFile::new_in(&parent).map_err(|source| NodgetError::Io {
            context: format!("creating temporary tarball in {}", parent.display()),
            source,
        })?;
    let temporary_path = temporary.path().to_path_buf();
    let digest = download_to(tarball_url, temporary.as_file_mut(), &temporary_path)?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|source| NodgetError::Io {
            context: format!("syncing temporary tarball {}", temporary_path.display()),
            source,
        })?;
    let integrity = format!("sha512-{}", STANDARD.encode(digest));
    let path = tarball_path(cache_root, &integrity)?;
    persist_verified(temporary, &path, &integrity)?;

    Ok((path, integrity))
}

/// Read `package.json` from an npm-style tarball. npm strips the first path
/// component whatever its name, so `package/package.json` and
/// `other/package.json` land on the same file. More than one such entry, or a
/// link, would let the preflight read a different manifest from the one npm
/// ends up with, so the archive must hold exactly one regular file there.
pub fn read_package_json(tarball: impl AsRef<Path>) -> Result<Vec<u8>> {
    let tarball = tarball.as_ref();
    let io_error = |source| NodgetError::Io {
        context: format!("reading package.json from tarball {}", tarball.display()),
        source,
    };
    let refuse = |reason: &str| {
        Err(NodgetError::Message(format!(
            "refusing tarball {}: {reason}",
            tarball.display()
        )))
    };
    let file = fs::File::open(tarball).map_err(io_error)?;
    // npm reads every gzip member, so a second one must not hide a manifest
    let mut archive = tar::Archive::new(flate2::read::MultiGzDecoder::new(file));
    let mut manifest = None;

    for entry in archive.entries().map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let entry_path = entry.path().map_err(io_error)?.into_owned();
        // npm turns `/package.json` into the root manifest too, and nothing
        // legitimate packs absolute or parent paths, so refuse them outright
        if entry_path.components().any(|component| {
            matches!(
                component,
                Component::RootDir | Component::Prefix(_) | Component::ParentDir
            )
        }) {
            return refuse("it has an absolute or parent-relative entry path");
        }
        // npm drops the first component whatever it is, `.` included, so
        // `./package.json` and `package/package.json` both become the root
        // manifest, while `./x/package.json` does not. case-insensitive
        // filesystems, and Windows trimming trailing dots and spaces, turn
        // `PACKAGE.JSON.` into the same file
        let mut components = entry_path.components();
        let is_manifest = matches!(
            components.next(),
            Some(Component::Normal(_) | Component::CurDir)
        ) && matches!(components.next(), Some(Component::Normal(name)) if name
            .to_str()
            .is_some_and(|name| name.trim_end_matches(['.', ' ']).eq_ignore_ascii_case("package.json")))
            && components.next().is_none();
        if !is_manifest {
            continue;
        }

        if manifest.is_some() {
            return refuse("it has more than one top-level package.json");
        }
        if !entry.header().entry_type().is_file() {
            return refuse("its top-level package.json is not a regular file");
        }
        if entry.size() > MAX_PACKAGE_JSON_BYTES {
            return Err(NodgetError::Message(format!(
                "package.json in {} is larger than {MAX_PACKAGE_JSON_BYTES} bytes",
                tarball.display()
            )));
        }
        let mut body = Vec::new();
        entry
            .take(MAX_PACKAGE_JSON_BYTES)
            .read_to_end(&mut body)
            .map_err(io_error)?;
        manifest = Some(body);
    }

    match manifest {
        Some(body) => Ok(body),
        None => refuse("it has no top-level package.json"),
    }
}

pub fn tarball_path(cache_root: impl AsRef<Path>, integrity: &str) -> Result<PathBuf> {
    let digest = sha512_integrity_digest(integrity)?;
    Ok(cache_root
        .as_ref()
        .join("npm")
        .join("tarballs")
        .join(format!("sha512-{}.tgz", hex_encode(&digest))))
}

pub fn import_verified_tarball(
    cache_root: impl AsRef<Path>,
    source: impl AsRef<Path>,
    integrity: &str,
) -> Result<ImportOutcome> {
    let expected = sha512_integrity_digest(integrity)?;
    let destination = tarball_path(cache_root, integrity)?;
    let source = source.as_ref();

    if destination.exists() {
        if verify_file(&destination, integrity).is_ok() {
            return Ok(ImportOutcome::AlreadyCached(destination));
        }
        fs::remove_file(&destination).map_err(|source| NodgetError::Io {
            context: format!("removing corrupt cached tarball {}", destination.display()),
            source,
        })?;
    }

    let mut input = fs::File::open(source).map_err(|io_error| NodgetError::Io {
        context: format!("opening verified tarball {} for import", source.display()),
        source: io_error,
    })?;
    let source_size = input
        .metadata()
        .map_err(|io_error| NodgetError::Io {
            context: format!("reading tarball size {}", source.display()),
            source: io_error,
        })?
        .len();

    let parent = destination.parent().ok_or_else(|| {
        NodgetError::Message(format!("invalid cache path {}", destination.display()))
    })?;
    fs::create_dir_all(parent).map_err(|source| NodgetError::Io {
        context: format!("creating artifact cache directory {}", parent.display()),
        source,
    })?;

    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| NodgetError::Io {
            context: format!("creating temporary tarball in {}", parent.display()),
            source,
        })?;
    report::step("Importing a verified package tarball from the local cache");
    let actual = copy_with_progress(
        &mut input,
        &mut temporary,
        Some(source_size),
        "Importing cached package tarball",
    )
    .map_err(|io_error| NodgetError::Io {
        context: format!(
            "copying verified tarball {} into {}",
            source.display(),
            parent.display()
        ),
        source: io_error,
    })?;
    verify_digest(source, &expected, &actual)?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|source| NodgetError::Io {
            context: format!("syncing imported tarball for {}", destination.display()),
            source,
        })?;

    if persist_verified(temporary, &destination, integrity)? {
        Ok(ImportOutcome::Imported(destination))
    } else {
        Ok(ImportOutcome::AlreadyCached(destination))
    }
}

/// The sha512 entry of an SRI string in one standard spelling, so two
/// integrities can be compared as text
pub fn canonical_sha512(integrity: &str) -> Result<String> {
    let digest = sha512_integrity_digest(integrity)?;
    Ok(format!("sha512-{}", STANDARD.encode(digest)))
}

pub fn integrity_sha512_hex(integrity: &str) -> Result<String> {
    let digest = sha512_integrity_digest(integrity)?;
    Ok(hex_encode(&digest))
}

pub fn verify_file(path: impl AsRef<Path>, integrity: &str) -> Result<()> {
    let expected = sha512_integrity_digest(integrity)?;
    let mut file = fs::File::open(path.as_ref()).map_err(|source| NodgetError::Io {
        context: format!("opening tarball {}", path.as_ref().display()),
        source,
    })?;
    let actual = sha512_reader(&mut file).map_err(|source| NodgetError::Io {
        context: format!("hashing tarball {}", path.as_ref().display()),
        source,
    })?;

    verify_digest(path.as_ref(), &expected, &actual)
}

fn verify_digest(path: &Path, expected: &Sha512Sum, actual: &Sha512Sum) -> Result<()> {
    if actual != expected {
        return Err(NodgetError::Message(format!(
            "tarball integrity mismatch for {}: expected sha512-{}, got sha512-{}",
            path.display(),
            hex_encode(expected),
            hex_encode(actual)
        )));
    }

    Ok(())
}

fn download_to(tarball_url: &str, writer: &mut impl Write, path: &Path) -> Result<Sha512Sum> {
    let mut response = http::client()?
        .get(tarball_url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|source| NodgetError::Http {
            context: format!("downloading tarball {tarball_url}"),
            source,
        })?;
    // reqwest follows redirects across schemes, so an https download could
    // otherwise finish over plain http
    if tarball_url.starts_with("https://") && response.url().scheme() != "https" {
        return Err(NodgetError::Message(format!(
            "refusing tarball {tarball_url}: it redirected to non-https {}",
            response.url()
        )));
    }

    report::step("Downloading a package tarball into the Nodget cache");
    let total = response.content_length();
    copy_with_progress(&mut response, writer, total, "Downloading package tarball").map_err(
        |source| NodgetError::Io {
            context: format!("writing temporary tarball {}", path.display()),
            source,
        },
    )
}

fn copy_with_progress(
    reader: &mut impl Read,
    writer: &mut impl Write,
    total: Option<u64>,
    label: &str,
) -> io::Result<Sha512Sum> {
    let progress = report::transfer(label, total);
    let mut hasher = Sha512::new();
    let mut buffer = [0; 32 * 1024];

    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        writer.write_all(&buffer[..read])?;
        progress.advance(read as u64);
    }

    progress.finish();
    Ok(hasher.finalize().into())
}

fn persist_verified(
    temporary: tempfile::NamedTempFile,
    destination: &Path,
    integrity: &str,
) -> Result<bool> {
    match temporary.persist_noclobber(destination) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            // A concurrent writer won the race. Its file is reusable only if
            // it independently satisfies the same content identity.
            verify_file(destination, integrity)?;
            Ok(false)
        }
        Err(error) => Err(NodgetError::Io {
            context: format!(
                "persisting verified tarball without overwriting {}",
                destination.display()
            ),
            source: error.error,
        }),
    }
}

fn sha512_integrity_digest(integrity: &str) -> Result<Sha512Sum> {
    let token = integrity
        .split_whitespace()
        .find(|token| token.starts_with("sha512-"))
        .ok_or_else(|| {
            NodgetError::Message(format!(
                "unsupported npm integrity `{integrity}`: expected sha512 SRI"
            ))
        })?;
    let encoded = token
        .strip_prefix("sha512-")
        .unwrap_or(token)
        .split_once('?')
        .map(|(value, _)| value)
        .unwrap_or_else(|| token.strip_prefix("sha512-").unwrap_or(token));
    let decoded = STANDARD.decode(encoded).map_err(|source| {
        NodgetError::Message(format!(
            "invalid base64 in npm integrity `{integrity}`: {source}"
        ))
    })?;

    if decoded.len() != SHA512_LEN {
        return Err(NodgetError::Message(format!(
            "invalid sha512 integrity length for `{integrity}`: expected {SHA512_LEN} bytes, got {}",
            decoded.len()
        )));
    }

    let mut digest = [0; SHA512_LEN];
    digest.copy_from_slice(&decoded);
    Ok(digest)
}

fn sha512_reader(reader: &mut impl Read) -> io::Result<Sha512Sum> {
    let mut hasher = Sha512::new();
    let mut buffer = [0; 32 * 1024];

    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }

    Ok(hasher.finalize().into())
}

#[cfg(test)]
mod tests;
