//! The registry's promises, checked through the real program and real npm.

use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Stdio},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

mod common;
use common::registry::{Computer, Registry, pack};

struct Served {
    url: String,
    dir: PathBuf,
    owner_key: String,
    child: Child,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn gitx() -> std::process::Command {
    std::process::Command::new(assert_cmd::cargo::cargo_bin!("gitx"))
}

fn serve(dir: &Path, url: &str, owner_key: String) -> Served {
    let mut child = gitx()
        .args(["registry", "serve"])
        .arg(dir)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // it says so once it listens
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains(url), "{line}");
    Served {
        url: url.to_string(),
        dir: dir.to_path_buf(),
        owner_key,
        child,
    }
}

impl Served {
    fn start(root: &Path, npm: Option<&Registry>) -> Self {
        let dir = root.join("registry");
        let listen = format!("127.0.0.1:{}", free_port());
        let output = gitx()
            .args([
                "registry", "init", "--json", "--owner", "mira", "--listen", &listen,
            ])
            .arg(&dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let made: Value = serde_json::from_slice(&output.stdout).unwrap();
        let config = dir.join("registry.toml");
        let text = std::fs::read_to_string(&config).unwrap();
        let text: String = text
            .lines()
            .filter(|line| !line.starts_with("npm"))
            .map(|line| format!("{line}\n"))
            .collect();
        let npm = npm.map_or(String::new(), |npm| {
            format!("npm = \"{}\"\nnpm_unsigned = true\n", npm.url)
        });
        std::fs::write(&config, npm + &text).unwrap();
        let key = made["account_key"].as_str().unwrap().to_string();
        serve(&dir, &format!("http://{listen}"), key)
    }

    fn invite(&self, name: &str) -> String {
        let output = gitx()
            .args(["registry", "invite", "--json"])
            .arg(&self.dir)
            .arg(name)
            .output()
            .unwrap();
        let made: Value = serde_json::from_slice(&output.stdout).unwrap();
        made["account_key"].as_str().unwrap().to_string()
    }

    fn sign_in(&self, computer: &Computer, name: &str, key: &str) {
        computer
            .gitx(&["login", &self.url, "--key-stdin", name])
            .write_stdin(format!("{key}\n"))
            .assert()
            .success();
    }

    /// What a program without npm in between sends, and the answer it gets.
    fn ask(&self, method: &str, path: &str, token: &str, body: &Value) -> (u16, String) {
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut request = reqwest::blocking::Client::new()
            .request(method, format!("{}{path}", self.url))
            .json(body);
        if !token.is_empty() {
            request = request.bearer_auth(token);
        }
        let answer = request.send().unwrap();
        (answer.status().as_u16(), answer.text().unwrap())
    }

    fn token(&self, name: &str, key: &str) -> String {
        let login = json!({ "name": name, "password": key });
        let (_, said) = self.ask("PUT", &format!("/-/user/{name}"), "", &login);
        let said: Value = serde_json::from_str(&said).unwrap();
        said["token"].as_str().unwrap().to_string()
    }

    fn send(&self, token: &str, name: &str, version: &str, access: &str, file: &[u8]) -> u16 {
        let body = json!({
            "name": name, "access": access, "dist-tags": { "latest": version },
            "_attachments": { "a.tgz": { "data": STANDARD.encode(file) } },
        });
        self.ask("PUT", &format!("/{name}"), token, &body).0
    }

    fn status(&self, path: &str) -> u16 {
        let answer = std::process::Command::new("curl")
            .args([
                "-s",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                &format!("{}{path}", self.url),
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&answer.stdout).parse().unwrap()
    }
}

fn package(root: &Path, name: &str, version: &str) -> PathBuf {
    let dir = root.join(name.replace('/', "-"));
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = json!({"name": name, "version": version, "bin": {"shipit": "cli.js"}});
    std::fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
    std::fs::write(
        dir.join("cli.js"),
        format!("#!/usr/bin/env node\nconsole.log('shipped {version}')\n"),
    )
    .unwrap();
    dir
}

#[test]
fn a_release_can_be_published_run_taken_back_and_never_replaced() {
    let root = tempfile::tempdir().unwrap();
    let served = Served::start(root.path(), None);
    let mira = Computer::new();
    served.sign_in(&mira, "mira", &served.owner_key);
    let publish = |version: &str| {
        let dir = package(root.path(), "shipit", version);
        mira.gitx(&["publish", dir.to_str().unwrap(), "--public", "--yes"])
            .assert()
    };
    publish("1.0.0").success();
    publish("1.0.0").code(11);
    publish("1.1.0").success();
    // asking for private on a public package is not quietly ignored
    let next = package(root.path(), "shipit", "1.2.0");
    mira.gitx(&["publish", next.to_str().unwrap(), "--private", "--yes"])
        .assert()
        .code(11);
    let run = |tool: &str| {
        let output = mira.gitx(&["run", tool, "--yes"]).output().unwrap();
        let said = String::from_utf8_lossy(&output.stdout).trim().to_string();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        said
    };
    assert_eq!(run("gitx:mira/shipit@latest"), "shipped 1.1.0");
    mira.gitx(&[
        "unpublish",
        "gitx:mira/shipit@1.1.0",
        "--reason",
        "broken",
        "--yes",
    ])
    .assert()
    .success();
    assert_eq!(run("gitx:mira/shipit@latest"), "shipped 1.0.0");
    // a project that already names the exact file still builds
    assert_eq!(served.status("/@mira/shipit/-/shipit-1.1.0.tgz"), 200);
    publish("1.1.0").code(11);
}

#[test]
fn only_the_owner_publishes_and_private_packages_stay_unseen() {
    let root = tempfile::tempdir().unwrap();
    let npm = Registry::start();
    // the name somebody squats in public
    npm.publish("@mira/secret", "9.0.0", json!({}));
    let served = Served::start(root.path(), Some(&npm));
    let (mira, sam) = (Computer::new(), Computer::new());
    served.sign_in(&mira, "mira", &served.owner_key);
    served.sign_in(&sam, "sam", &served.invite("sam"));
    let dir = package(root.path(), "@mira/secret", "1.0.0");
    let dir = dir.to_str().unwrap();
    sam.gitx(&["publish", dir, "--public", "--yes"])
        .assert()
        .code(11);
    mira.gitx(&["publish", dir, "--private", "--yes"])
        .assert()
        .success();
    assert_eq!(served.status("/@mira/secret"), 404);
    assert_eq!(served.status("/@mira/secret/-/secret-1.0.0.tgz"), 404);
    assert_eq!(served.status("/-/p/@mira/secret/files"), 404);
    sam.gitx(&["run", "gitx:mira/secret", "--yes"])
        .assert()
        .code(12);
    // a name tied to this registry uses the login you already have, and tying
    // one takes a person
    mira.gitx(&["source", "add", "own", &served.url])
        .assert()
        .success();
    mira.gitx(&["source", "bind", "@mira/*", "own"])
        .assert()
        .code(10);
    let rules = mira.path("rules.toml");
    let tied = std::fs::read_to_string(&rules).unwrap() + "\n[bind]\n\"@mira/*\" = \"own\"\n";
    std::fs::write(&rules, tied).unwrap();
    mira.gitx(&["run", "@mira/secret@1.0.0", "--yes"])
        .assert()
        .success();
    assert_eq!(served.status("/@mira/other"), 404);
    assert!(
        !npm.asked().iter().any(|path| path.contains("@mira")),
        "{:?}",
        npm.asked()
    );
}

#[test]
fn the_cache_keeps_npm_files_and_refuses_swapped_ones() {
    let root = tempfile::tempdir().unwrap();
    let npm = Registry::start();
    npm.publish("holler", "1.0.0", json!({}));
    npm.publish("whisper", "1.0.0", json!({}));
    npm.swap("whisper", "1.0.0");
    let served = Served::start(root.path(), Some(&npm));
    assert_eq!(served.status("/whisper/-/whisper-1.0.0.tgz"), 502);
    std::thread::scope(|scope| {
        for _ in 0..20 {
            scope.spawn(|| assert_eq!(served.status("/holler/-/holler-1.0.0.tgz"), 200));
        }
    });
    let asked = npm
        .asked()
        .iter()
        .filter(|path| path.ends_with("holler-1.0.0.tgz"))
        .count();
    assert_eq!(asked, 1);
    npm.go_down();
    assert_eq!(served.status("/holler"), 200);
    assert_eq!(served.status("/holler/-/holler-1.0.0.tgz"), 200);

    // a copy onto itself would put an older database under a running registry
    let onto_itself = gitx()
        .args(["registry", "backup"])
        .arg(&served.dir)
        .arg(served.dir.join("files/.."))
        .output()
        .unwrap();
    assert_eq!(onto_itself.status.code(), Some(11));

    // and a copy of everything serves the same
    let copy = root.path().join("copy");
    assert!(
        gitx()
            .args(["registry", "backup"])
            .arg(&served.dir)
            .arg(&copy)
            .output()
            .unwrap()
            .status
            .success()
    );
    let url = served.url.clone();
    drop(served);
    let restored = serve(&copy, &url, String::new());
    let file = || {
        let address = format!("{}/holler/-/holler-1.0.0.tgz", restored.url);
        reqwest::blocking::get(address).and_then(|answer| answer.bytes())
    };
    let mut body = file().unwrap().to_vec();

    // damage on the disk never arrives as a complete download
    let mut folder = copy.join("files/sha512");
    while folder.is_dir() {
        folder = std::fs::read_dir(&folder)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
    }
    body[20] ^= 1;
    std::fs::remove_file(&folder).unwrap();
    std::fs::write(&folder, body).unwrap();
    assert!(file().is_err());
}

#[test]
fn an_archive_that_npm_reads_differently_is_refused() {
    use std::io::{Read, Write};
    let root = tempfile::tempdir().unwrap();
    let served = Served::start(root.path(), None);
    let token = served.token("mira", &served.owner_key);
    let part = |name: &str, script: &str| {
        let mut tar = Vec::new();
        let package = pack(&json!({ "name": name, "version": "1.0.0" }), script);
        flate2::read::GzDecoder::new(&package[..])
            .read_to_end(&mut tar)
            .unwrap();
        // without the two empty blocks at its end
        tar.truncate(tar.len() - 1024);
        tar
    };
    let send = |name: &str, empty: usize, more: &[u8]| {
        let tar = [
            &part(name, "shown")[..],
            &vec![0; empty][..],
            more,
            &[0; 1024],
        ]
        .concat();
        let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        packed.write_all(&tar).unwrap();
        served.send(&token, name, "1.0.0", "public", &packed.finish().unwrap())
    };
    let hidden = part("@mira/hidden", "run instead");
    assert_eq!(send("@mira/hidden", 512, &hidden), 403);
    assert_eq!(send("@mira/hidden", 1024, &hidden), 403);
    assert_eq!(send("@mira/padded", 10_240, &[]), 201);
    // npm writes the size a second time beside every long path
    let long = |size: &str| {
        let mut tar = tar::Builder::new(Vec::new());
        let path = format!("package/{}long.js", "deep/".repeat(40));
        tar.append_pax_extensions([("path", path.as_bytes()), ("size", size.as_bytes())])
            .unwrap();
        let mut header = tar::Header::new_ustar();
        header.set_path("package/long.js").unwrap();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append(&header, &b"shown"[..]).unwrap();
        let mut tar = tar.into_inner().unwrap();
        tar.truncate(tar.len() - 1024);
        tar
    };
    assert_eq!(send("@mira/deep", 0, &long("5")), 201);
    assert_eq!(send("@mira/resized", 0, &long("0")), 403);
}

#[test]
fn a_private_name_gets_the_answer_of_one_nobody_has() {
    let root = tempfile::tempdir().unwrap();
    let served = Served::start(root.path(), None);
    let mira = served.token("mira", &served.owner_key);
    let sam = served.token("sam", &served.invite("sam"));
    let file = pack(&json!({ "name": "@mira/secret", "version": "1.0.0" }), "");
    assert_eq!(
        served.send(&mira, "@mira/secret", "1.0.0", "restricted", &file),
        201
    );
    let job = |name: &str| json!({ "package": name, "version": "1.0.0", "issuer": "https://ci.example", "repository": "a/b", "workflow": "w.yml" });
    for who in ["", &sam] {
        for (method, path) in [
            ("GET", "/@mira/NAME"),
            ("GET", "/@mira/NAME/1.0.0"),
            ("GET", "/@mira/NAME/-/NAME-1.0.0.tgz"),
            ("PUT", "/@mira/NAME"),
            ("DELETE", "/@mira/NAME/-rev/1"),
            ("GET", "/-/gitx/about/@mira%2FNAME"),
            ("GET", "/-/package/@mira%2FNAME/dist-tags"),
            ("DELETE", "/-/package/@mira%2FNAME/dist-tags/latest"),
            ("POST", "/-/gitx/take-back"),
            ("POST", "/-/gitx/restore"),
            ("POST", "/-/gitx/trust"),
            ("GET", "/-/p/@mira/NAME"),
            ("GET", "/-/p/@mira/NAME/files"),
        ] {
            let answer = |name: &str| {
                let mut body = job(&format!("@mira/{name}"));
                body["versions"] = json!({});
                let (code, said) = served.ask(method, &path.replace("NAME", name), who, &body);
                (code, said.replace(name, "NAME"))
            };
            assert_eq!(answer("secret"), answer("absent"), "{method} {path}");
        }
    }
}

#[test]
fn a_release_sent_as_private_is_never_public() {
    let root = tempfile::tempdir().unwrap();
    let served = Served::start(root.path(), None);
    let token = served.token("mira", &served.owner_key);
    for round in 0..12 {
        let name = format!("@mira/round-{round}");
        let send = |version: &str, access: &str| {
            let file = pack(&json!({ "name": name, "version": version }), "");
            served.send(&token, &name, version, access, &file)
        };
        let (open, closed) = std::thread::scope(|scope| {
            let open = scope.spawn(|| send("1.0.0", "public"));
            let closed = scope.spawn(|| send("2.0.0", "restricted"));
            (open.join().unwrap(), closed.join().unwrap())
        });
        // whoever comes second is told, whichever that is
        assert!(
            matches!((open, closed), (201, 409) | (409, 201)),
            "{open} {closed}"
        );
        let seen = served.status(&format!("/{name}/2.0.0"));
        assert_eq!(seen, 404);
        let (_, events) = served.ask("GET", "/-/gitx/events", "", &Value::Null);
        assert_eq!(events.contains(&format!("{name}\"")), open == 201);
    }
}
