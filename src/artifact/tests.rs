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
fn a_corrupt_cached_tarball_is_replaced_on_import() {
    let tempdir = tempfile::tempdir().unwrap();
    let source = tempdir.path().join("source.tgz");
    fs::write(&source, b"hello").unwrap();
    let cached = tarball_path(tempdir.path(), HELLO_INTEGRITY).unwrap();
    fs::create_dir_all(cached.parent().unwrap()).unwrap();
    fs::write(&cached, b"corrupt").unwrap();

    let imported = import_verified_tarball(tempdir.path(), &source, HELLO_INTEGRITY).unwrap();

    assert_eq!(imported, ImportOutcome::Imported(cached.clone()));
    assert_eq!(fs::read(&cached).unwrap(), b"hello");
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
    let cased = pack(
        "cased.tgz",
        &["package/package.json", "other/PACKAGE.JSON."],
    );
    assert!(read_package_json(cased).is_err());

    // npm reads every gzip member, so one tar stream split across two
    // members still holds both manifests
    let mut builder = tar::Builder::new(Vec::new());
    for entry in ["package/package.json", "other/package.json"] {
        let body = br#"{"name":"demo","version":"1.0.0"}"#;
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, entry, &body[..]).unwrap();
    }
    let stream = builder.into_inner().unwrap();
    let mut appended = Vec::new();
    for part in [&stream[..1024], &stream[1024..]] {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut encoder, part).unwrap();
        appended.extend(encoder.finish().unwrap());
    }
    let concatenated = tempdir.path().join("concatenated.tgz");
    fs::write(&concatenated, appended).unwrap();
    assert!(read_package_json(concatenated).is_err());
}

fn hex_for_test(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
