use std::{
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha512};

use crate::{
    cache::hex_encode,
    error::{GitxError, Result},
    http, report,
};

const SHA512_LEN: usize = 64;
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
    let path = tarball_path_from_digest(cache_root, &expected);

    if path.exists() {
        match verify_file(&path, integrity) {
            Ok(()) => return Ok(path),
            Err(_) => fs::remove_file(&path).map_err(|source| GitxError::Io {
                context: format!("removing corrupt cached tarball {}", path.display()),
                source,
            })?,
        }
    }

    let parent = path
        .parent()
        .ok_or_else(|| GitxError::Message(format!("invalid cache path {}", path.display())))?;
    fs::create_dir_all(parent).map_err(|source| GitxError::Io {
        context: format!("creating artifact cache directory {}", parent.display()),
        source,
    })?;

    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| GitxError::Io {
            context: format!("creating temporary tarball in {}", parent.display()),
            source,
        })?;
    let temporary_path = temporary.path().to_path_buf();
    let actual = download_to(tarball_url, temporary.as_file_mut(), &temporary_path)?;
    verify_digest(&temporary_path, &expected, &actual)?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|source| GitxError::Io {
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
    fs::create_dir_all(&parent).map_err(|source| GitxError::Io {
        context: format!("creating artifact cache directory {}", parent.display()),
        source,
    })?;

    let mut temporary =
        tempfile::NamedTempFile::new_in(&parent).map_err(|source| GitxError::Io {
            context: format!("creating temporary tarball in {}", parent.display()),
            source,
        })?;
    let temporary_path = temporary.path().to_path_buf();
    let digest = download_to(tarball_url, temporary.as_file_mut(), &temporary_path)?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|source| GitxError::Io {
            context: format!("syncing temporary tarball {}", temporary_path.display()),
            source,
        })?;
    let integrity = format!("sha512-{}", STANDARD.encode(digest));
    let path = tarball_path_from_digest(cache_root, &digest);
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
    let io_error = |source| GitxError::Io {
        context: format!("reading package.json from tarball {}", tarball.display()),
        source,
    };
    let refuse = |reason: &str| {
        Err(GitxError::Message(format!(
            "refusing tarball {}: {reason}",
            tarball.display()
        )))
    };
    let file = fs::File::open(tarball).map_err(io_error)?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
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
        // manifest, while `./x/package.json` does not
        let mut components = entry_path.components();
        let is_manifest = matches!(
            components.next(),
            Some(Component::Normal(_) | Component::CurDir)
        ) && matches!(components.next(), Some(Component::Normal(name)) if name == "package.json")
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
            return Err(GitxError::Message(format!(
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
    Ok(tarball_path_from_digest(cache_root, &digest))
}

fn tarball_path_from_digest(cache_root: impl AsRef<Path>, digest: &[u8; SHA512_LEN]) -> PathBuf {
    cache_root
        .as_ref()
        .join("npm")
        .join("tarballs")
        .join(format!("sha512-{}.tgz", hex_encode(digest)))
}

pub fn import_verified_tarball(
    cache_root: impl AsRef<Path>,
    source: impl AsRef<Path>,
    integrity: &str,
) -> Result<ImportOutcome> {
    let expected = sha512_integrity_digest(integrity)?;
    let destination = tarball_path_from_digest(cache_root, &expected);
    let source = source.as_ref();

    if destination.exists() {
        verify_file(&destination, integrity)?;
        return Ok(ImportOutcome::AlreadyCached(destination));
    }

    let mut input = fs::File::open(source).map_err(|io_error| GitxError::Io {
        context: format!("opening verified tarball {} for import", source.display()),
        source: io_error,
    })?;
    let source_size = input
        .metadata()
        .map_err(|io_error| GitxError::Io {
            context: format!("reading tarball size {}", source.display()),
            source: io_error,
        })?
        .len();

    let parent = destination.parent().ok_or_else(|| {
        GitxError::Message(format!("invalid cache path {}", destination.display()))
    })?;
    fs::create_dir_all(parent).map_err(|source| GitxError::Io {
        context: format!("creating artifact cache directory {}", parent.display()),
        source,
    })?;

    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| GitxError::Io {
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
    .map_err(|io_error| GitxError::Io {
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
        .map_err(|source| GitxError::Io {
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
    let mut file = fs::File::open(path.as_ref()).map_err(|source| GitxError::Io {
        context: format!("opening tarball {}", path.as_ref().display()),
        source,
    })?;
    let actual = sha512_reader(&mut file).map_err(|source| GitxError::Io {
        context: format!("hashing tarball {}", path.as_ref().display()),
        source,
    })?;

    verify_digest(path.as_ref(), &expected, &actual)
}

fn verify_digest(
    path: &Path,
    expected: &[u8; SHA512_LEN],
    actual: &[u8; SHA512_LEN],
) -> Result<()> {
    if actual != expected {
        return Err(GitxError::Message(format!(
            "tarball integrity mismatch for {}: expected sha512-{}, got sha512-{}",
            path.display(),
            hex_encode(expected),
            hex_encode(actual)
        )));
    }

    Ok(())
}

fn download_to(
    tarball_url: &str,
    writer: &mut impl Write,
    path: &Path,
) -> Result<[u8; SHA512_LEN]> {
    let mut response = http::client()?
        .get(tarball_url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|source| GitxError::Http {
            context: format!("downloading tarball {tarball_url}"),
            source,
        })?;
    // reqwest follows redirects across schemes, so an https download could
    // otherwise finish over plain http
    if tarball_url.starts_with("https://") && response.url().scheme() != "https" {
        return Err(GitxError::Message(format!(
            "refusing tarball {tarball_url}: it redirected to non-https {}",
            response.url()
        )));
    }

    report::step("Downloading a package tarball into the GitX cache");
    let total = response.content_length();
    copy_with_progress(&mut response, writer, total, "Downloading package tarball").map_err(
        |source| GitxError::Io {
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
) -> io::Result<[u8; SHA512_LEN]> {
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
        Err(error) => Err(GitxError::Io {
            context: format!(
                "persisting verified tarball without overwriting {}",
                destination.display()
            ),
            source: error.error,
        }),
    }
}

fn sha512_integrity_digest(integrity: &str) -> Result<[u8; SHA512_LEN]> {
    let token = integrity
        .split_whitespace()
        .find(|token| token.starts_with("sha512-"))
        .ok_or_else(|| {
            GitxError::Message(format!(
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
        GitxError::Message(format!(
            "invalid base64 in npm integrity `{integrity}`: {source}"
        ))
    })?;

    if decoded.len() != SHA512_LEN {
        return Err(GitxError::Message(format!(
            "invalid sha512 integrity length for `{integrity}`: expected {SHA512_LEN} bytes, got {}",
            decoded.len()
        )));
    }

    let mut digest = [0; SHA512_LEN];
    digest.copy_from_slice(&decoded);
    Ok(digest)
}

fn sha512_reader(reader: &mut impl Read) -> io::Result<[u8; SHA512_LEN]> {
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
mod tests {
    use std::{
        fs,
        sync::{Arc, Barrier},
        thread,
    };

    use super::{
        ImportOutcome, import_verified_tarball, read_package_json, sha512_reader, tarball_path,
        verify_file,
    };

    const HELLO_INTEGRITY: &str = "sha512-m3HSJL1i83hdltRq0+o9czGb+8KJDKra4t/3JRlnPKcjI8PZm6XBHXx6zG4UuMXaDEZjR1wuXDre9G9zvN7AQw==";
    const HELLO_SHA512_HEX: &str = "9b71d224bd62f3785d96d46ad3ea3d73319bfbc2890caadae2dff72519673ca72323c3d99ba5c11d7c7acc6e14b8c5da0c4663475c2e5c3adef46f73bcdec043";

    #[test]
    fn derives_stable_tarball_path_from_integrity_digest() {
        let tempdir = tempfile::tempdir().unwrap();

        let path = tarball_path(tempdir.path(), HELLO_INTEGRITY).unwrap();

        assert_eq!(
            path,
            tempdir
                .path()
                .join("npm")
                .join("tarballs")
                .join(format!("sha512-{HELLO_SHA512_HEX}.tgz"))
        );
    }

    #[test]
    fn verifies_sha512_integrity_for_file() {
        let tempdir = tempfile::tempdir().unwrap();
        let path = tempdir.path().join("artifact.tgz");
        fs::write(&path, b"hello").unwrap();

        verify_file(&path, HELLO_INTEGRITY).unwrap();
    }

    #[test]
    fn rejects_integrity_mismatch() {
        let tempdir = tempfile::tempdir().unwrap();
        let path = tempdir.path().join("artifact.tgz");
        fs::write(&path, b"not hello").unwrap();

        let error = verify_file(&path, HELLO_INTEGRITY).unwrap_err();

        assert!(error.to_string().contains("tarball integrity mismatch"));
    }

    #[test]
    fn hashes_sha512_known_vector() {
        let mut input: &[u8] = b"hello";

        let digest = sha512_reader(&mut input).unwrap();

        assert_eq!(hex_for_test(&digest), HELLO_SHA512_HEX);
    }

    #[test]
    fn imports_verified_tarball_by_copy() {
        let tempdir = tempfile::tempdir().unwrap();
        let source = tempdir.path().join("source.tgz");
        fs::write(&source, b"hello").unwrap();

        let imported = import_verified_tarball(tempdir.path(), &source, HELLO_INTEGRITY).unwrap();
        let cached = tarball_path(tempdir.path(), HELLO_INTEGRITY).unwrap();

        assert_eq!(imported, ImportOutcome::Imported(cached.clone()));
        assert_eq!(fs::read(&source).unwrap(), b"hello");
        assert_eq!(fs::read(&cached).unwrap(), b"hello");

        let second = import_verified_tarball(tempdir.path(), &source, HELLO_INTEGRITY).unwrap();

        assert_eq!(second, ImportOutcome::AlreadyCached(cached));
    }

    #[test]
    fn concurrent_tarball_imports_share_one_verified_destination() {
        let tempdir = tempfile::tempdir().unwrap();
        let source = tempdir.path().join("source.tgz");
        fs::write(&source, b"hello").unwrap();
        let cache = tempdir.path().join("cache");
        let barrier = Arc::new(Barrier::new(2));

        let handles: Vec<_> = (0..2)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                let cache = cache.clone();
                let source = source.clone();
                thread::spawn(move || {
                    barrier.wait();
                    import_verified_tarball(cache, source, HELLO_INTEGRITY)
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap().unwrap();
        }

        verify_file(
            tarball_path(&cache, HELLO_INTEGRITY).unwrap(),
            HELLO_INTEGRITY,
        )
        .unwrap();
    }

    #[test]
    fn package_json_must_be_the_only_manifest_npm_would_extract() {
        let tempdir = tempfile::tempdir().unwrap();
        let pack = |name: &str, entries: &[&str]| {
            let path = tempdir.path().join(name);
            let encoder = flate2::write::GzEncoder::new(
                fs::File::create(&path).unwrap(),
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(encoder);
            for (index, entry) in entries.iter().enumerate() {
                let body = format!("{{\"name\":\"demo{index}\",\"version\":\"1.0.0\"}}");
                // raw name bytes, since `append_data` would normalise `./`
                // away and a hostile archive is free not to
                let mut header = tar::Header::new_old();
                header.as_old_mut().name[..entry.len()].copy_from_slice(entry.as_bytes());
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_entry_type(tar::EntryType::Regular);
                header.set_cksum();
                builder.append(&header, body.as_bytes()).unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap();
            path
        };

        let single = pack(
            "single.tgz",
            &["package/package.json", "package/lib/package.json"],
        );
        assert!(
            String::from_utf8(read_package_json(single).unwrap())
                .unwrap()
                .contains("demo0")
        );

        // npm strips the first component, so both of these become package.json
        let shadowed = pack(
            "shadowed.tgz",
            &["package/package.json", "other/package.json"],
        );
        assert!(read_package_json(shadowed).is_err());
        let dotted = pack("dotted.tgz", &["package/package.json", "./package.json"]);
        assert!(read_package_json(dotted).is_err());
        let absolute = pack("absolute.tgz", &["package/package.json", "/package.json"]);
        assert!(read_package_json(absolute).is_err());
    }

    fn hex_for_test(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
