use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{cache::hex_encode, time};

/// One downloaded file, named by what it contains.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FilePin {
    pub name: String,
    /// `sha512:<hex>`, `sha256:<hex>` or `git:<commit>`
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PackagePin {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runtime {
    /// `node`, `python`, `bun`, `deno`, `sh`, or `native`
    pub name: String,
    /// only as exact as it has to be: `24` for Node, `3.12` for Python
    pub version: String,
}

/// Everything a yes covers. Two of these are the same tool only when every
/// field is, so changing any one of them asks again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contents {
    pub tool: String,
    pub version: String,
    pub commands: Vec<String>,
    pub files: Vec<FilePin>,
    pub packages: Vec<PackagePin>,
    pub runtime: Option<Runtime>,
    pub platform: String,
    /// install scripts were asked for and will run
    pub scripts: bool,
    /// fetching or preparing runs code from the package
    pub builds: bool,
    /// what the adapter needs to prepare it again, such as a lockfile
    pub recipe: BTreeMap<String, String>,
}

impl Contents {
    /// Names what is approved, whatever arguments it later runs with.
    pub fn id(&self) -> String {
        format!("t_{}", &digest_of(self)[..32])
    }
}

/// A stable hash of plain data. `Serialize` for these types has one order.
pub fn digest_of(value: &impl Serialize) -> String {
    let body = serde_json::to_vec(value).unwrap_or_default();
    hex_encode(&Sha256::digest(&body))
}

/// Someone else's description, made safe to print on one line.
pub fn one_line(text: &str) -> String {
    let words: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .filter(|character| !crate::display::is_hidden_char(*character))
        .collect();
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How well a fact is known. A registry's word is `reported`, and what the
/// author wrote about themselves is `claimed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Proof {
    Checked,
    Reported,
    Claimed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publisher {
    pub name: Option<String>,
    pub proof: Proof,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_release: Option<u64>,
    /// others who may publish, so a colleague is not a stranger
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub team: Vec<String>,
    /// published by a CI job the registry itself identified
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_ci: bool,
}

impl Publisher {
    /// Whether this publisher was already trusted with the older release.
    pub fn is_known_to(&self, older: &Self) -> bool {
        self.name == older.name
            || self
                .name
                .as_ref()
                .is_some_and(|name| older.team.contains(name))
            || (self.from_ci && self.team.iter().any(|name| older.team.contains(name)))
    }
}

impl Default for Publisher {
    fn default() -> Self {
        Self {
            name: None,
            proof: Proof::Unknown,
            first_release: None,
            team: Vec::new(),
            from_ci: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Weight {
    Info,
    Warn,
    /// worth asking a person even when a rule allows the tool
    Ask,
    Refuse,
}

/// Something unusual about this tool, the part a person should read first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub kind: String,
    pub weight: Weight,
    pub text: String,
}

impl Notice {
    pub fn new(kind: &str, weight: Weight, text: impl Into<String>) -> Self {
        Self {
            kind: kind.to_string(),
            weight,
            text: text.into(),
        }
    }
}

/// What is known about the tool. Facts inform a yes but are not part of it,
/// so a new download count never asks again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facts {
    pub publisher: Publisher,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub licence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// `yes`, `no` or `unknown`: can a person read the shipped code
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readable: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub install_scripts: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub command_files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<Notice>,
    /// what this source cannot promise
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
    /// when these facts were read from the source
    #[serde(default)]
    pub read_at: u64,
}

/// What an adapter found: exact contents, where to get them, and facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    pub contents: Contents,
    /// which of its commands was meant, not part of what a yes covers
    pub command: String,
    /// digest to URL. The hash decides, so a mirror may change without asking
    pub locations: BTreeMap<String, String>,
    pub facts: Facts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub kind: String,
    /// a person should see this before saying yes
    pub risky: bool,
    pub text: String,
}

pub fn count(number: usize, thing: &str) -> String {
    format!("{number} {thing}{}", if number == 1 { "" } else { "s" })
}

pub fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} KB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

impl Facts {
    /// `ada, 6 years of releases`
    pub fn who(&self) -> String {
        let mut name = self.publisher.name.clone().unwrap_or("unknown".to_string());
        if self.publisher.from_ci || name == "GitHub Actions" {
            let team: Vec<_> = self.publisher.team.iter().take(2).cloned().collect();
            if !team.is_empty() {
                name = format!("{}, through {name}", team.join(" and "));
            }
        }
        if self.publisher.proof == Proof::Claimed {
            name = format!("not proven, it says {name}");
        }
        match self.publisher.first_release {
            Some(first) => format!(
                "{name}, first release {} ago",
                time::plain_span(time::unix_now().saturating_sub(first))
            ),
            None => name,
        }
    }
}

/// `linux-x86_64-gnu`
pub fn platform() -> String {
    let base = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    if cfg!(target_os = "linux") {
        format!("{base}-{}", libc_name())
    } else {
        base
    }
}

/// The C library of the computer, not of this binary, which may be static.
pub fn libc_name() -> &'static str {
    let musl = std::fs::read_dir("/lib").is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("ld-musl-"))
    });
    if musl { "musl" } else { "gnu" }
}
