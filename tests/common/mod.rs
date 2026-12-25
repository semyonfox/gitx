#![allow(dead_code)]

pub mod registry;

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::OnceLock,
    thread,
};

use assert_cmd::Command;
use predicates::prelude::*;

pub const HELLO_INTEGRITY: &str = "sha512-m3HSJL1i83hdltRq0+o9czGb+8KJDKra4t/3JRlnPKcjI8PZm6XBHXx6zG4UuMXaDEZjR1wuXDre9G9zvN7AQw==";
pub const HELLO_SHA512_HEX: &str = "9b71d224bd62f3785d96d46ad3ea3d73319bfbc2890caadae2dff72519673ca72323c3d99ba5c11d7c7acc6e14b8c5da0c4663475c2e5c3adef46f73bcdec043";

/// The program, kept away from the home of whoever runs the tests.
pub fn nodget() -> Command {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    let home = HOME.get_or_init(|| {
        let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(env!("CARGO_CRATE_NAME"));
        // tool folders are read-only, and a leftover approval would hide a bug
        if home.exists() {
            let _ = std::process::Command::new("chmod")
                .args(["-R", "u+w"])
                .arg(&home)
                .status();
            std::fs::remove_dir_all(&home).unwrap();
        }
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("rules.toml"), "yes_flag = true\n").unwrap();
        home
    });
    let mut command = Command::cargo_bin("nodget").unwrap();
    command
        .env("NODGET_HOME", home.join("nodget"))
        .env("NODGET_CACHE_DIR", home.join("cache"))
        .env("NODGET_RULES", home.join("rules.toml"))
        .env("CI", "1");
    command
}

pub fn assert_remote_catalog_search(
    source: &str,
    endpoint_variable: &str,
    body: &str,
    expected_source: &str,
    expected_action: &str,
) {
    let (endpoint, server) = serve_json_once(body.to_string());
    let mut command = nodget();

    command
        .env(endpoint_variable, endpoint)
        .args(["search", "tool", "--source", source, "--details", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains(expected_source))
        .stdout(predicate::str::contains(expected_action));

    server.join().unwrap();
}

pub fn serve_json_once(body: String) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0_u8; 4096];
        let _ = stream.read(&mut request).unwrap();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    });

    (format!("http://{address}"), handle)
}

/// Panic if git is missing so Git-backed tests cannot pass vacuously.
pub fn git_tool_remote(dir: &std::path::Path, manifest: &str, entry: &str, body: &str) -> String {
    let work = dir.join("work");
    let remote = dir.join("remote.git");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(work.join("nodget.toml"), manifest).unwrap();
    std::fs::write(work.join(entry), body).unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "--quiet", "-m", "init"]);
    git(dir, &["clone", "--quiet", "--bare", "work", "remote.git"]);
    if cfg!(windows) {
        format!(
            "file:///{}",
            remote.display().to_string().replace('\\', "/")
        )
    } else {
        format!("file://{}", remote.display())
    }
}

pub fn git(cwd: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .expect("git must be installed for git-backed tests");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Replace `{registry}` in text responses so metadata can point at local tarballs.
pub fn serve_registry(
    routes: Vec<(&'static str, Vec<u8>)>,
    requests: usize,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let routes: Vec<(&'static str, Vec<u8>)> = routes
        .into_iter()
        .map(|(route, body)| match String::from_utf8(body) {
            Ok(text) => (route, text.replace("{registry}", &base).into_bytes()),
            Err(error) => (route, error.into_bytes()),
        })
        .collect();
    let handle = thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..requests {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            let path = request
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            match routes.iter().find(|(route, _)| *route == path) {
                Some((_, body)) => {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    stream.write_all(body).unwrap();
                }
                None => write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap(),
            }
            seen.push(path);
        }
        seen
    });

    (format!("http://{address}"), handle)
}

pub fn mark_cache(cache: &std::path::Path) {
    std::fs::write(cache.join(".nodget-cache-v1"), "nodget-cache-v1\n").unwrap();
}

/// Cache `package@version` the way a resolved run leaves it: exact metadata
/// and the verified tarball, so nothing touches the network.
pub fn seed_cached_package(cache: &std::path::Path, package: &str, version: &str) -> String {
    seed_cached_package_with(cache, package, version, &serde_json::json!({}))
}

/// `demo` before and after an update, both cached as a used install has them.
pub fn seed_demo_versions(cache: &std::path::Path) {
    seed_cached_package(cache, "demo", "1.2.2");
    seed_cached_package(cache, "demo", "1.2.3");
}

pub fn seed_cached_package_with(
    cache: &std::path::Path,
    package: &str,
    version: &str,
    manifest: &serde_json::Value,
) -> String {
    let tarball = demo_tarball(package, version, manifest);
    let integrity = sha512_integrity(&tarball);
    let hex: String = {
        use sha2::Digest;
        sha2::Sha512::digest(&tarball)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    let path = cache.join("npm/tarballs").join(format!("sha512-{hex}.tgz"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, &tarball).unwrap();
    seed_cached_metadata(cache, package, version, &integrity, manifest);
    integrity
}

pub fn seed_cached_metadata(
    cache: &std::path::Path,
    package: &str,
    version: &str,
    integrity: &str,
    manifest: &serde_json::Value,
) {
    let path = cache
        .join("npm/versions")
        .join(package)
        .join(format!("{version}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut metadata = serde_json::json!({
        "name": package,
        "version": version,
        "description": "hermetic CLI fixture",
        "bin": "cli.js",
        "scripts": null,
        "dependencies": null,
        "optionalDependencies": null,
        "peerDependencies": null,
        "dist": {
            // never fetched: the verified tarball is already cached
            "tarball": "http://127.0.0.1:9/unreachable.tgz",
            "integrity": integrity,
            "shasum": null,
            "fileCount": 2,
            "unpackedSize": 5
        }
    });
    if let (Some(metadata), Some(manifest)) = (metadata.as_object_mut(), manifest.as_object()) {
        metadata.extend(manifest.clone());
    }
    let body = serde_json::json!({
        "package": package,
        "version": version,
        "schema": 2,
        "cached_at": 0,
        "metadata": metadata
    });
    std::fs::write(path, serde_json::to_vec_pretty(&body).unwrap()).unwrap();
}

/// An npm tarball for `package@version`, byte-for-byte the same on every
/// call so its integrity is stable.
pub fn demo_tarball(package: &str, version: &str, manifest: &serde_json::Value) -> Vec<u8> {
    let mut package_json = serde_json::json!({
        "name": package,
        "version": version,
        "description": "hermetic CLI fixture",
        "bin": "cli.js"
    });
    if let (Some(package_json), Some(manifest)) =
        (package_json.as_object_mut(), manifest.as_object())
    {
        package_json.extend(manifest.clone());
    }
    let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (path, body, mode) in [
        (
            "package/package.json",
            serde_json::to_vec(&package_json).unwrap(),
            0o644,
        ),
        ("package/cli.js", b"#!/usr/bin/env node\n".to_vec(), 0o755),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(mode);
        header.set_mtime(0);
        header.set_cksum();
        archive
            .append_data(&mut header, path, body.as_slice())
            .unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

pub fn integrity_hex(integrity: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(integrity.trim_start_matches("sha512-"))
        .unwrap()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn sha512_integrity(bytes: &[u8]) -> String {
    use base64::Engine;
    use sha2::Digest;
    format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD.encode(sha2::Sha512::digest(bytes))
    )
}

pub fn demo_pin() -> String {
    format!(
        "npm:demo@1.2.3#{}",
        sha512_integrity(&demo_tarball("demo", "1.2.3", &serde_json::json!({})))
    )
}

pub fn seed_installed_npm_tool(home: &std::path::Path, name: &str, description: &str) {
    let records = home.join("installed");
    std::fs::create_dir_all(&records).unwrap();
    let body = serde_json::json!({
        "schema": "nodget.installed/2",
        "name": name,
        "tool": "npm:demo",
        "current": {
            "tool_id": "t_demo",
            "at": 0,
            "resolved": {
                "contents": {
                    "tool": "npm:demo", "version": "1.2.3", "commands": ["demo", "demo-format"],
                    "files": [], "packages": [], "runtime": null, "platform": "any",
                    "scripts": false, "builds": false, "recipe": {},
                },
                "command": "demo",
                "locations": {},
                "facts": {
                    "publisher": {"name": "acme", "proof": "unknown"},
                    "description": description,
                    "licence": "MIT",
                    "repository": "https://example.test/demo",
                },
            },
        },
    });
    std::fs::write(
        records.join(format!("{name}.json")),
        serde_json::to_vec_pretty(&body).unwrap(),
    )
    .unwrap();
}
