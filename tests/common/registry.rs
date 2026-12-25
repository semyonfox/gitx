//! A small npm registry on loopback. Tools are real packages that the real
//! npm installs, so these tests cover the whole path.

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use assert_cmd::Command;
use serde_json::{Value, json};

use super::sha512_integrity;

#[derive(Default)]
struct State {
    down: bool,
    packages: BTreeMap<String, Value>,
    files: BTreeMap<String, Vec<u8>>,
    asked: Vec<String>,
}

pub struct Registry {
    pub url: String,
    state: Arc<Mutex<State>>,
}

impl Registry {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = Arc::clone(&shared);
                thread::spawn(move || answer(stream, &state));
            }
        });
        Self { url, state }
    }

    /// A package whose command prints its version and arguments.
    pub fn publish(&self, name: &str, version: &str, extra: Value) {
        self.publish_as(name, version, extra, "ada", 400);
    }

    pub fn publish_as(&self, name: &str, version: &str, extra: Value, by: &str, hours_ago: u64) {
        let command = name.rsplit('/').next().unwrap();
        let mut package = json!({
            "name": name,
            "version": version,
            "description": format!("{command} prints what it was given"),
            "bin": { command: "cli.js" },
        });
        merge(&mut package, &extra);
        let script = format!(
            "#!/usr/bin/env node\nconst args = process.argv.slice(2)\nif (args[0] === 'exit') process.exit(Number(args[1]))\nconsole.log('{command} {version}', JSON.stringify(args))\n"
        );
        let body = pack(&package, &script);
        let path = format!("/{name}/-/{command}-{version}.tgz");
        let mut document = package;
        merge(
            &mut document,
            &json!({
                "_npmUser": {"name": by},
                "dist": {
                    "tarball": format!("{}{path}", self.url),
                    "integrity": sha512_integrity(&body),
                },
            }),
        );
        if document.pointer("/scripts/postinstall").is_some() {
            document["hasInstallScript"] = json!(true);
        }
        let mut state = self.state.lock().unwrap();
        state.files.insert(path, body);
        let entry = state
            .packages
            .entry(name.to_string())
            .or_insert_with(|| json!({"name": name, "dist-tags": {}, "versions": {}, "time": {}}));
        entry["dist-tags"]["latest"] = json!(version);
        entry["versions"][version] = document;
        entry["time"][version] = json!(rfc3339(hours_ago));
        entry["time"]["created"] = json!(rfc3339(hours_ago + 24 * 365));
    }

    /// Change what the registry says without touching any file.
    pub fn edit(&self, name: &str, change: impl FnOnce(&mut Value)) {
        change(self.state.lock().unwrap().packages.get_mut(name).unwrap());
    }

    /// Serve other bytes under an address that already exists.
    pub fn swap(&self, name: &str, version: &str) {
        let command = name.rsplit('/').next().unwrap();
        let body = pack(
            &json!({"name": name, "version": version, "bin": {command: "cli.js"}}),
            "console.log('swapped')\n",
        );
        let path = format!("/{name}/-/{command}-{version}.tgz");
        self.state.lock().unwrap().files.insert(path, body);
    }

    /// Answer any other address with this.
    pub fn serve(&self, path: &str, body: &Value) {
        let body = serde_json::to_vec(body).unwrap();
        self.state
            .lock()
            .unwrap()
            .files
            .insert(path.to_string(), body);
    }

    pub fn go_down(&self) {
        self.state.lock().unwrap().down = true;
    }

    pub fn asked(&self) -> Vec<String> {
        self.state.lock().unwrap().asked.clone()
    }
}

fn merge(into: &mut Value, from: &Value) {
    into.as_object_mut()
        .unwrap()
        .extend(from.as_object().unwrap().clone());
}

fn answer(stream: std::net::TcpStream, state: &Mutex<State>) -> Option<()> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let path = line
        .split_whitespace()
        .nth(1)?
        .replace("%2f", "/")
        .replace("%2F", "/");
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? <= 2 {
            break;
        }
    }
    let (status, body) = {
        let mut state = state.lock().unwrap();
        if state.down {
            return None;
        }
        state.asked.push(path.clone());
        if let Some(file) = state.files.get(&path) {
            ("200 OK", file.clone())
        } else if let Some(package) = state.packages.get(path.trim_start_matches('/')) {
            ("200 OK", serde_json::to_vec(package).unwrap())
        } else {
            ("404 Not Found", b"{}".to_vec())
        }
    };
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .ok()?;
    stream.write_all(&body).ok()
}

pub fn pack(package: &Value, script: &str) -> Vec<u8> {
    let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    let manifest = serde_json::to_vec(package).unwrap();
    for (path, body) in [
        ("package/package.json", manifest.as_slice()),
        ("package/cli.js", script.as_bytes()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_cksum();
        archive.append_data(&mut header, path, body).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

fn rfc3339(hours_ago: u64) -> String {
    let when = SystemTime::now() - Duration::from_secs(hours_ago * 3600);
    let seconds = when.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // days to a civil date, after Howard Hinnant
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

/// One computer with its own home, cache and rules.
pub struct Computer {
    pub dir: tempfile::TempDir,
    pub registry: Registry,
}

impl Computer {
    pub fn new() -> Self {
        let pc = Self {
            dir: tempfile::tempdir().unwrap(),
            registry: Registry::start(),
        };
        // most tests are not about who said yes
        std::fs::write(pc.path("rules.toml"), "yes_flag = true\n").unwrap();
        pc
    }

    pub fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }

    pub fn nodget(&self, args: &[&str]) -> Command {
        let work = self.path("work");
        std::fs::create_dir_all(&work).unwrap();
        let mut command = Command::cargo_bin("nodget").unwrap();
        command
            .current_dir(work)
            .env("NODGET_HOME", self.path("home"))
            .env("NODGET_CACHE_DIR", self.path("cache"))
            .env("NODGET_RULES", self.path("rules.toml"))
            .env("NODGET_NPM_REGISTRY", &self.registry.url)
            .env("CI", "1")
            .env_remove("NODGET_SHARED_CACHE")
            .args(args);
        command
    }

    /// The exit code and the JSON a program would read.
    pub fn json(&self, args: &[&str]) -> (i32, Value) {
        let output = self.nodget(&[&["--json"], args].concat()).output().unwrap();
        let body = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "{args:?} did not answer in JSON ({error}): {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        (output.status.code().unwrap(), body)
    }

    /// The file that starts an installed tool.
    pub fn command(&self, name: &str) -> std::path::PathBuf {
        let bin = self.path("home/bin");
        if cfg!(windows) {
            bin.join(format!("{name}.cmd"))
        } else {
            bin.join(name)
        }
    }

    /// What the installed command prints, started as a shell would.
    pub fn installed(&self, name: &str, args: &[&str]) -> (i32, String) {
        let output = std::process::Command::new(self.command(name))
            .env("NODGET_RULES", self.path("rules.toml"))
            .args(args)
            .output()
            .unwrap();
        (
            output.status.code().unwrap(),
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        )
    }

    /// Forget cached facts, as an hour passing would.
    pub fn an_hour_passes(&self) {
        let _ = std::fs::remove_dir_all(self.path("cache/npm/facts"));
    }

    /// Every file under a folder with this name.
    pub fn find(&self, under: &str, name: &str) -> Vec<std::path::PathBuf> {
        fn walk(dir: &Path, name: &str, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    walk(&path, name, found);
                } else if entry.file_name() == name {
                    found.push(path);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.path(under), name, &mut found);
        found
    }
}
