//! npm's lists of versions as they are kept here.

use std::{
    collections::BTreeMap,
    io::{Read, Write},
};

use rusqlite::params;
use serde_json::{Value, json};

use super::{
    db::{Db, failed},
    origin::Origin,
};
use crate::{
    contract::{Stop, StopCode},
    error::{GitxError, Result},
    time,
    tool::home,
};

type Raw = Box<serde_json::value::RawValue>;

/// One JSON object, packed as it is written.
struct Packed {
    out: flate2::write::GzEncoder<Vec<u8>>,
    first: bool,
}

impl Packed {
    fn new() -> Self {
        Self {
            out: flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6)),
            first: true,
        }
    }

    fn key(&mut self, key: &str) -> std::io::Result<()> {
        self.out.write_all(if self.first { b"{" } else { b"," })?;
        self.first = false;
        serde_json::to_writer(&mut self.out, key)?;
        self.out.write_all(b":")
    }

    fn put(&mut self, key: &str, value: &impl serde::Serialize) -> std::io::Result<()> {
        self.key(key)?;
        Ok(serde_json::to_writer(&mut self.out, value)?)
    }

    fn open(&mut self, key: &str) -> std::io::Result<()> {
        self.key(key)?;
        self.first = true;
        Ok(())
    }

    fn close(&mut self) -> std::io::Result<()> {
        self.out.write_all(if self.first { b"{}" } else { b"}" })?;
        self.first = false;
        Ok(())
    }
}

impl Origin {
    /// Keep the whole list and the short one. The longest lists are 50 MB, so
    /// only one version of the package is taken apart at a time.
    pub(super) fn keep_list(&self, db: &Db, name: &str, body: &[u8]) -> Result<()> {
        let wrong = |source| GitxError::Json {
            context: format!("reading npm's list for {name}"),
            source,
        };
        let mut top: BTreeMap<String, Raw> = serde_json::from_slice(body).map_err(wrong)?;
        let field = |top: &BTreeMap<String, Raw>, key: &str| match top.get(key) {
            Some(raw) => serde_json::from_str::<Value>(raw.get()).map_err(wrong),
            None => Ok(Value::Null),
        };
        if field(&top, "name")?.as_str() != Some(name) {
            return Err(Stop::new(
                StopCode::HashMismatch,
                format!("{} answered with another package than {name}", self.url),
            )
            .into());
        }
        // npm swaps a package it removed for malware with an empty one
        if field(&top, "description")?.as_str() == Some("security holding package") {
            db.write(|write| {
                write
                    .execute(
                        "INSERT OR IGNORE INTO blocked VALUES(?1, '*', 'npm removed it for security reasons', ?2)",
                        params![name, time::unix_now().cast_signed()],
                    )
                    .map(drop)
                    .map_err(failed)
            })?;
        }
        let blocked: Vec<String> = db.read(|db| {
            db.prepare("SELECT version FROM blocked WHERE package = ?1")?
                .query_map([name], |row| row.get(0))?
                .collect()
        })?;
        let raw = top.remove("versions");
        let mut versions: BTreeMap<&str, &serde_json::value::RawValue> = match &raw {
            Some(raw) => serde_json::from_str(raw.get()).map_err(wrong)?,
            None => BTreeMap::new(),
        };
        let mut names = json!({
            "dist-tags": field(&top, "dist-tags")?,
            "versions": versions.keys().map(|version| ((*version).to_string(), Value::Null))
                .collect::<serde_json::Map<_, _>>(),
        });
        drop_versions(&mut names, &blocked);
        versions.retain(|version, _| names["versions"].get(version).is_some());
        top.remove("dist-tags");

        let (mut full, mut short) = (Packed::new(), Packed::new());
        let mut pack = || -> std::io::Result<()> {
            for (key, value) in &top {
                full.put(key, value)?;
            }
            short.put("name", &name)?;
            if let Some(time) = top.get("time") {
                let times: Value = serde_json::from_str(time.get())?;
                short.put("modified", &times["modified"])?;
                // pnpm reads this for its own waiting period
                short.put("time", time)?;
            }
            for list in [&mut full, &mut short] {
                list.put("dist-tags", &names["dist-tags"])?;
                list.open("versions")?;
            }
            for (version, raw) in &versions {
                let mut document: Value = serde_json::from_str(raw.get())?;
                if let Some(link) = document["dist"]["tarball"]
                    .as_str()
                    .and_then(|link| self.our_link(link))
                {
                    document["dist"]["tarball"] = json!(link);
                }
                full.put(version, &document)?;
                short.put(version, &short_version(&document))?;
            }
            for list in [&mut full, &mut short] {
                list.close()?;
                list.first = false;
                list.close()?;
            }
            Ok(())
        };
        pack().map_err(home::io(&self.lists, "packing a list in"))?;
        for (kind, list) in [("full", full), ("short", short)] {
            let path = self.list_path(name, kind);
            list.out
                .finish()
                .map_err(home::io(&path, "packing"))
                .and_then(|body| home::write_atomic(&path, &body, false))?;
        }
        Ok(())
    }

    /// The same file under our address.
    pub(super) fn our_link(&self, link: &str) -> Option<String> {
        let path = link.strip_prefix(self.url.as_str())?;
        Some(format!("{}{path}", self.ours))
    }

    pub(super) fn read_list<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<T> {
        let path = self.list_path(name, "full");
        let file = std::fs::File::open(&path).map_err(home::io(&path, "opening"))?;
        let mut body = Vec::new();
        flate2::read::GzDecoder::new(file)
            .read_to_end(&mut body)
            .map_err(home::io(&path, "reading"))?;
        serde_json::from_slice(&body).map_err(|source| GitxError::Json {
            context: format!("reading the saved list for {name}"),
            source,
        })
    }
}

/// Take versions out of a list, and point `latest` at one that is left.
pub fn drop_versions(list: &mut Value, gone: &[String]) {
    if gone.is_empty() {
        return;
    }
    let Some(versions) = list["versions"].as_object_mut() else {
        return;
    };
    for version in gone {
        versions.remove(version);
    }
    let left: Vec<semver::Version> = versions
        .keys()
        .filter_map(|version| semver::Version::parse(version).ok())
        .collect();
    let newest = left
        .iter()
        .filter(|version| version.pre.is_empty())
        .max()
        .or_else(|| left.iter().max())
        .map(ToString::to_string);
    let Some(tags) = list["dist-tags"].as_object_mut() else {
        return;
    };
    tags.retain(|_, version| !gone.iter().any(|gone| version.as_str() == Some(gone)));
    if !tags.contains_key("latest")
        && let Some(newest) = newest
    {
        tags.insert("latest".to_string(), json!(newest));
    }
}

/// The fields npm clients need to install, which is a tenth of the size.
pub fn short_list(list: &Value) -> Value {
    let versions: serde_json::Map<String, Value> = list["versions"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(version, document)| (version.clone(), short_version(document)))
        .collect();
    json!({
        "name": list["name"],
        "dist-tags": list["dist-tags"],
        "versions": versions,
        "modified": list["time"]["modified"],
        // pnpm reads this for its own waiting period
        "time": list["time"],
    })
}

fn short_version(document: &Value) -> Value {
    const KEPT: [&str; 18] = [
        "name",
        "version",
        "deprecated",
        "dependencies",
        "optionalDependencies",
        "devDependencies",
        "bundleDependencies",
        "bundledDependencies",
        "peerDependencies",
        "peerDependenciesMeta",
        "bin",
        "directories",
        "dist",
        "engines",
        "os",
        "cpu",
        "libc",
        "hasInstallScript",
    ];
    let mut kept: serde_json::Map<String, Value> = document
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| KEPT.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let scripts = &document["scripts"];
    if ["preinstall", "install", "postinstall"]
        .iter()
        .any(|name| scripts[name].is_string())
    {
        kept.insert("hasInstallScript".to_string(), json!(true));
    }
    Value::Object(kept)
}
