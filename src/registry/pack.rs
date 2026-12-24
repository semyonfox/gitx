//! What is inside a package file. The person publishing and the registry both
//! use this, so what you are shown is what the registry sees.

use std::{collections::BTreeMap, io::Read};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest;

use crate::{
    contract::{Stop, StopCode},
    error::{GitxError, Result},
};

/// The files in a package add up to at most this much.
const MOST_BYTES: u64 = 512 * 1024 * 1024;
/// Room for the headers around them.
const MOST_AROUND: u64 = 128 * 1024 * 1024;
/// A file name, which is held in memory, and the header that carries it.
const MOST_NAME: usize = 1024;
const MOST_HEADER: u64 = 64 * 1024;
const MOST_FILES: usize = 50_000;
/// Text larger than this is generated code, not somewhere people leave a key.
const SECRET_SCAN: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Secret {
    pub file: String,
    pub what: String,
}

#[derive(Debug, Clone)]
pub struct Pack {
    /// `package.json` from inside the file, never what a client says it is
    pub manifest: Value,
    pub files: BTreeMap<String, Entry>,
    pub unpacked: u64,
    pub secrets: Vec<Secret>,
    pub readme: String,
}

fn refused(why: impl Into<String>) -> GitxError {
    Stop::new(StopCode::Refused, why).into()
}

/// The start of one file is enough to judge it on a page.
pub const MOST_SHOWN: u64 = 200_000;

/// The files with their sizes, and the start of the one asked for.
pub struct Look {
    pub names: Vec<(String, u64)>,
    pub content: Option<Vec<u8>>,
}

/// Open a package that `read` accepted before.
pub fn look(body: &[u8], wanted: &str) -> Result<Look> {
    let bad = |error: std::io::Error| refused(format!("this is not a package file: {error}"));
    let mut archive =
        tar::Archive::new(flate2::read::MultiGzDecoder::new(body).take(MOST_BYTES + MOST_AROUND));
    let (mut names, mut content) = (Vec::new(), None);
    for entry in archive.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let full = entry
            .path()
            .map_err(bad)?
            .to_string_lossy()
            .replace('\\', "/");
        let Some((_, path)) = full.split_once('/') else {
            continue;
        };
        if path == wanted {
            let mut start = Vec::new();
            (&mut entry)
                .take(MOST_SHOWN)
                .read_to_end(&mut start)
                .map_err(bad)?;
            content = Some(start);
        }
        names.push((path.to_string(), entry.size()));
    }
    names.sort();
    Ok(Look { names, content })
}

/// Package managers do not agree on where an odd archive ends or what a file
/// in it is called, so one could show us something else than it installs.
/// Only archives that every one of them reads the same way pass.
fn plain(body: &[u8]) -> Result<()> {
    let bad = |error: std::io::Error| refused(format!("this is not a package file: {error}"));
    let two_ways = || refused("this archive can be read in two ways. Pack it again with npm pack");
    let mut archive =
        tar::Archive::new(flate2::read::MultiGzDecoder::new(body).take(MOST_BYTES + MOST_AROUND));
    let mut unpacked = 0_u64;
    let mut named = false;
    // npm repeats the size beside a long path, so only another size is refused
    let mut told: Option<u64> = None;
    for entry in archive.entries().map_err(bad)?.raw(true) {
        let mut entry = entry.map_err(bad)?;
        let kind = entry.header().entry_type();
        unpacked = unpacked.saturating_add(entry.size());
        if unpacked > MOST_BYTES {
            return Err(refused(format!(
                "packages unpack to at most {} MB",
                MOST_BYTES / 1024 / 1024
            )));
        }
        let global = kind.is_pax_global_extensions();
        let pax = global || kind.is_pax_local_extensions();
        if !pax && !kind.is_gnu_longname() && !kind.is_gnu_longlink() {
            if told.take().is_some_and(|told| told != entry.size()) {
                return Err(two_ways());
            }
            named = false;
            continue;
        }
        if entry.size() > MOST_HEADER || (named && !global) {
            return Err(two_ways());
        }
        named |= !global;
        if pax {
            let mut records = Vec::new();
            entry.read_to_end(&mut records).map_err(bad)?;
            let mut paths = 0;
            for record in tar::PaxExtensions::new(&records) {
                let record = record.map_err(bad)?;
                match record.key_bytes() {
                    b"size" => {
                        let size = record.value().ok().and_then(|size| size.parse().ok());
                        if global || size.is_none() || told.is_some_and(|told| Some(told) != size) {
                            return Err(two_ways());
                        }
                        told = size;
                    }
                    b"path" => paths += 1,
                    _ => {}
                }
            }
            if paths > usize::from(!global) {
                return Err(two_ways());
            }
        }
    }
    // npm and Bun read on after one empty block, and this reader does not
    let mut rest = archive.into_inner();
    let mut chunk = [0; 16 * 1024];
    loop {
        match rest.read(&mut chunk).map_err(bad)? {
            0 => return Ok(()),
            read if chunk[..read].iter().any(|byte| *byte != 0) => return Err(two_ways()),
            _ => {}
        }
    }
}

pub fn read(body: &[u8]) -> Result<Pack> {
    plain(body)?;
    let bad = |error: std::io::Error| refused(format!("this is not a package file: {error}"));
    let mut archive =
        tar::Archive::new(flate2::read::MultiGzDecoder::new(body).take(MOST_BYTES + MOST_AROUND));
    let mut files = BTreeMap::new();
    let mut manifest = None;
    let mut readme = String::new();
    let mut secrets = Vec::new();
    let mut unpacked = 0;
    let mut chunk = vec![0; 64 * 1024];
    for entry in archive.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        let kind = entry.header().entry_type();
        if kind.is_dir() || kind.is_pax_global_extensions() {
            continue;
        }
        let full = entry
            .path()
            .map_err(bad)?
            .to_string_lossy()
            .replace('\\', "/");
        if !kind.is_file() {
            return Err(refused(format!(
                "{full} is a link, and packages may only hold plain files"
            )));
        }
        // the first folder is `package/` from npm, and anything from others
        let path = full
            .split_once('/')
            .map_or("", |(_, rest)| rest)
            .to_string();
        if path.is_empty()
            || path.starts_with('/')
            || path
                .split('/')
                .any(|part| part == ".." || part == "." || part.is_empty())
            || path.chars().any(crate::display::is_hidden_char)
        {
            return Err(refused(format!("{full:?} is not a safe file name")));
        }
        if path.len() > MOST_NAME {
            return Err(refused("a file name in it is too long"));
        }
        if files.len() >= MOST_FILES {
            return Err(refused(format!("packages hold at most {MOST_FILES} files")));
        }
        // the start is enough to judge a file. The rest only passes through
        let mut content = Vec::new();
        (&mut entry)
            .take(SECRET_SCAN as u64)
            .read_to_end(&mut content)
            .map_err(bad)?;
        let mut hasher = sha2::Sha256::new();
        hasher.update(&content);
        let mut size = content.len() as u64;
        loop {
            let read = entry.read(&mut chunk).map_err(bad)?;
            if read == 0 {
                break;
            }
            hasher.update(&chunk[..read]);
            size += read as u64;
        }
        unpacked += size;
        if let Some(what) = secret_in(&path, &content) {
            secrets.push(Secret {
                file: path.clone(),
                what,
            });
        }
        if path == "package.json" {
            if size > SECRET_SCAN as u64 {
                return Err(refused("its package.json is too large"));
            }
            manifest = serde_json::from_slice(&content).ok();
        }
        if readme.is_empty()
            && !path.contains('/')
            && path.to_ascii_lowercase().starts_with("readme")
        {
            readme = String::from_utf8_lossy(&content[..content.len().min(64 * 1024)]).into_owned();
        }
        let hash: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let entry = Entry { size, sha256: hash };
        if files.insert(path.clone(), entry).is_some() {
            return Err(refused(format!("{path} is in the package twice")));
        }
    }
    let manifest: Value =
        manifest.ok_or_else(|| refused("the package has no readable package.json"))?;
    if !manifest.is_object() {
        return Err(refused("package.json is not an object"));
    }
    Ok(Pack {
        manifest: tidy(manifest, &files),
        files,
        unpacked,
        secrets,
        readme,
    })
}

/// The few things npm fills in when it publishes.
fn tidy(mut manifest: Value, files: &BTreeMap<String, Entry>) -> Value {
    let bare = manifest["name"]
        .as_str()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string();
    if let Some(path) = manifest["bin"].as_str().map(str::to_string) {
        manifest["bin"] = json!({ bare: path });
    }
    if files.contains_key("binding.gyp")
        && !manifest["scripts"]["install"].is_string()
        && !manifest["scripts"]["preinstall"].is_string()
    {
        if !manifest["scripts"].is_object() {
            manifest["scripts"] = json!({});
        }
        manifest["scripts"]["install"] = json!("node-gyp rebuild");
        manifest["gypfile"] = json!(true);
    }
    if files.contains_key("npm-shrinkwrap.json") {
        manifest["_hasShrinkwrap"] = json!(true);
    }
    manifest
}

const PREFIXES: [(&str, usize, &str); 13] = [
    ("ghp_", 36, "a GitHub token"),
    ("gho_", 36, "a GitHub token"),
    ("ghs_", 36, "a GitHub token"),
    ("github_pat_", 60, "a GitHub token"),
    ("glpat-", 20, "a GitLab token"),
    ("npm_", 36, "an npm token"),
    ("pypi-AgEI", 50, "a PyPI token"),
    ("AKIA", 16, "an AWS key"),
    ("sk_live_", 24, "a Stripe key"),
    ("sk-ant-", 40, "an Anthropic key"),
    ("xoxb-", 40, "a Slack token"),
    ("gxt_", 40, "a GitX token"),
    ("gxk_", 40, "a GitX account key"),
];

fn secret_in(path: &str, content: &[u8]) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if matches!(
        name,
        "id_rsa" | "id_ed25519" | "id_ecdsa" | ".netrc" | ".pypirc"
    ) {
        return Some("a private key or login file".to_string());
    }
    if name == ".env"
        || (name.starts_with(".env.") && !name.contains("example") && !name.contains("sample"))
    {
        return Some("a file of private settings".to_string());
    }
    let text = std::str::from_utf8(content).ok()?;
    if name == ".npmrc" && text.contains("_authToken=") && !text.contains("_authToken=$") {
        return Some("an npm login".to_string());
    }
    // documentation often shows an empty or shortened one, so look for a full line
    let private_key = text
        .split("PRIVATE KEY-----")
        .skip(1)
        .step_by(2)
        .any(|rest| {
            rest.trim_start()
                .lines()
                .next()
                .is_some_and(|line| line.len() >= 60 && !line.contains(' '))
        });
    if private_key && text.contains("-----BEGIN ") {
        return Some("a private key".to_string());
    }
    PREFIXES.iter().find_map(|(prefix, length, what)| {
        text.match_indices(prefix).find_map(|(at, _)| {
            let before = text[..at].chars().next_back();
            let token: String = text[at + prefix.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect();
            let different = token
                .chars()
                .collect::<std::collections::HashSet<_>>()
                .len();
            (token.len() >= *length
                // xxxxxxxx and 00000000 stand in for a real one
                && different >= 8
                && !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_'))
            .then(|| (*what).to_string())
        })
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    /// the release this one is compared with
    pub since: Option<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
    /// lines a person should read, most important first
    pub notable: Vec<String>,
    pub size_before: u64,
    pub size: u64,
}

const LISTED: usize = 200;

/// The facts about a release next to the one before it.
pub fn changes(old: Option<(&str, &Pack, &str)>, new: &Pack, publisher: &str) -> Changes {
    let Some((since, before, was)) = old else {
        return Changes {
            size: new.unpacked,
            ..Changes::default()
        };
    };
    let mut changes = Changes {
        since: Some(since.to_string()),
        size_before: before.unpacked,
        size: new.unpacked,
        ..Changes::default()
    };
    for (path, entry) in &new.files {
        match before.files.get(path) {
            None => changes.added.push(path.clone()),
            Some(old) if old.sha256 != entry.sha256 => changes.changed.push(path.clone()),
            Some(_) => {}
        }
    }
    changes.removed = before
        .files
        .keys()
        .filter(|path| !new.files.contains_key(*path))
        .cloned()
        .collect();
    if was != publisher {
        changes
            .notable
            .push(format!("published by {publisher}, was {was}"));
    }
    for script in ["preinstall", "install", "postinstall"] {
        match (
            before.manifest["scripts"][script].as_str(),
            new.manifest["scripts"][script].as_str(),
        ) {
            (None, Some(now)) => changes.notable.push(format!("new {script} script: {now}")),
            (Some(then), Some(now)) if then != now => changes
                .notable
                .push(format!("{script} script is now: {now}")),
            (Some(_), None) => changes
                .notable
                .push(format!("no longer has a {script} script")),
            _ => {}
        }
    }
    let list = |pack: &Pack, kind: &str| -> BTreeMap<String, String> {
        pack.manifest[kind]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, range)| (name.clone(), range.as_str().unwrap_or("?").to_string()))
            .collect()
    };
    for kind in ["dependencies", "optionalDependencies", "peerDependencies"] {
        let (then, now) = (list(before, kind), list(new, kind));
        for (name, range) in &now {
            match then.get(name) {
                None => changes
                    .notable
                    .push(format!("new dependency {name} {range}")),
                Some(old) if old != range => {
                    changes.notable.push(format!("{name} {old} is now {range}"))
                }
                Some(_) => {}
            }
        }
        for name in then.keys().filter(|name| !now.contains_key(*name)) {
            changes.notable.push(format!("no longer needs {name}"));
        }
    }
    if before.manifest["bin"] != new.manifest["bin"] {
        changes
            .notable
            .push("the commands it adds are different".to_string());
    }
    if before.manifest["license"] != new.manifest["license"] {
        let text = |pack: &Pack| {
            pack.manifest["license"]
                .as_str()
                .unwrap_or("none")
                .to_string()
        };
        changes
            .notable
            .push(format!("licence {}, was {}", text(new), text(before)));
    }
    if new.unpacked > before.unpacked.saturating_mul(2).max(100_000) {
        changes.notable.push(format!(
            "unpacks to {}, was {}",
            crate::tool::size(new.unpacked),
            crate::tool::size(before.unpacked)
        ));
    }
    for list in [
        &mut changes.added,
        &mut changes.removed,
        &mut changes.changed,
    ] {
        if list.len() > LISTED {
            let more = list.len() - LISTED;
            list.truncate(LISTED);
            list.push(format!("and {more} more"));
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(files: &[(&str, &str)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        for (path, content) in files {
            let mut header = tar::Header::new_ustar();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            builder
                .append_data(&mut header, format!("package/{path}"), content.as_bytes())
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn secrets_are_found_and_placeholders_are_not() {
        let token = format!(
            "const t = \"ghp_{}\"",
            "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8"
        );
        let body = pack(&[
            ("package.json", r#"{"name":"@mira/a","version":"1.0.0"}"#),
            ("leak.js", &token),
            ("docs.md", "ghp_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
            (".env.example", "KEY="),
        ]);
        let found: Vec<_> = read(&body)
            .unwrap()
            .secrets
            .into_iter()
            .map(|secret| secret.file)
            .collect();
        assert_eq!(found, ["leak.js"]);
    }

    #[test]
    fn a_new_script_dependency_and_publisher_are_all_reported() {
        let old = read(&pack(&[
            ("package.json", r#"{"name":"@mira/a","version":"1.0.0"}"#),
            ("a.js", "1"),
        ]))
        .unwrap();
        let new = read(&pack(&[
            ("package.json", r#"{"name":"@mira/a","version":"1.1.0","scripts":{"postinstall":"node x"},"dependencies":{"b":"^1"}}"#),
            ("a.js", "2"),
        ]))
        .unwrap();
        let changes = changes(Some(("1.0.0", &old, "mira")), &new, "sam");
        assert_eq!(
            changes.notable,
            [
                "published by sam, was mira",
                "new postinstall script: node x",
                "new dependency b ^1"
            ]
        );
        assert_eq!(changes.changed, ["a.js", "package.json"]);
    }
}
