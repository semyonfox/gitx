use std::{collections::BTreeMap, io::Read, path::Path};

use serde_json::Value;

use crate::{
    artifact,
    error::Result,
    scanner::{self, NpmPackageScanInput, ScanSeverity},
};

use super::{
    Packument,
    lock::{Entry, Lock},
    node_version, text,
};
use crate::tool::{
    adapter::Options,
    files::FileCache,
    model::{Facts, Notice, Proof, Publisher, Weight, one_line},
};

const SCRIPTS: [&str; 3] = ["preinstall", "install", "postinstall"];

pub fn gather(
    packument: &Packument,
    version: &str,
    lock: &Lock,
    cache: &FileCache,
    options: &Options,
) -> Result<Facts> {
    let empty = Value::Null;
    let document = packument.version(version).unwrap_or(&empty);
    let root = lock.root(&packument.name)?;
    let tarball = cache.path(&root.digest);
    // the author's own file, not what the registry says about it
    let packed: Value =
        serde_json::from_slice(&artifact::read_package_json(&tarball)?).unwrap_or(Value::Null);

    let mut facts = Facts {
        publisher: publisher(document, packument.first_release()),
        description: text(document, "description").as_deref().map(one_line),
        published_at: packument.published_at(version),
        licence: text(&packed, "license"),
        repository: packument.repository(),
        readable: readable(&tarball, &root),
        install_scripts: scripts(&packed, &root),
        command_files: root.commands(&packument.name),
        read_at: packument.read_at,
        ..Facts::default()
    };
    if let Some(previous) = packument.previous(version) {
        let before = publisher(previous, None);
        if let (Some(now), Some(then)) = (&facts.publisher.name, &before.name)
            && !facts.publisher.is_known_to(&before)
        {
            facts.notices.push(Notice::new(
                "publisher",
                Weight::Ask,
                format!("a new publisher, {now}. The release before was by {then}"),
            ));
        }
    }
    if let Some(reason) = text(document, "deprecated").filter(|reason| !reason.is_empty()) {
        facts.notices.push(Notice::new(
            "retired",
            Weight::Ask,
            format!("its author has retired it: {reason}"),
        ));
    }
    script_notices(&mut facts, &packed, lock, options)?;
    if let Some(wanted) = root.engine("node")
        && let Ok(node) = node_version()
        && satisfies(&node, &wanted) == Some(false)
    {
        facts.notices.push(Notice::new(
            "runtime",
            Weight::Warn,
            format!("it asks for Node {wanted}, and this computer has {node}"),
        ));
    }
    if facts.readable.as_deref() == Some("no") {
        facts.notices.push(Notice::new(
            "readable",
            Weight::Info,
            "its shipped code is minified, so it is hard to read",
        ));
    }
    Ok(facts)
}

fn publisher(document: &Value, first_release: Option<u64>) -> Publisher {
    let user = document.get("_npmUser");
    let name = user
        .and_then(|user| text(user, "name"))
        .filter(|name| !name.trim().is_empty());
    let team = document
        .get("maintainers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|person| text(person, "name"))
        .collect();
    Publisher {
        proof: if name.is_some() {
            Proof::Reported
        } else {
            Proof::Unknown
        },
        name,
        first_release,
        team,
        from_ci: user.is_some_and(|user| user.get("trustedPublisher").is_some()),
    }
}

fn scripts(packed: &Value, root: &Entry) -> BTreeMap<String, String> {
    let mut found: BTreeMap<String, String> = SCRIPTS
        .iter()
        .filter_map(|name| Some((name.to_string(), text(packed.get("scripts")?, name)?)))
        .collect();
    if found.is_empty() && root.install_script {
        found.insert("install".to_string(), "node-gyp rebuild".to_string());
    }
    found
}

fn script_notices(facts: &mut Facts, packed: &Value, lock: &Lock, options: &Options) -> Result<()> {
    let own = !facts.install_scripts.is_empty();
    let names: Vec<_> = facts.install_scripts.keys().cloned().collect();
    if own && !options.allow_scripts {
        facts.notices.push(Notice::new(
            "script",
            Weight::Refuse,
            format!(
                "it runs a script while installing ({}). Add --allow-scripts to make that part of the plan",
                names.join(", ")
            ),
        ));
    }
    let others: Vec<_> = lock
        .for_this_computer()?
        .into_iter()
        .filter(|entry| entry.install_script && text(packed, "name").as_ref() != Some(&entry.name))
        .map(|entry| entry.name)
        .collect();
    if options.allow_scripts {
        let mut input = NpmPackageScanInput::new("package", "");
        input.scripts = facts.install_scripts.clone();
        for finding in scanner::scan_npm_package(&input).findings {
            if finding.severity == ScanSeverity::Deny {
                facts
                    .notices
                    .push(Notice::new("script", Weight::Refuse, finding.message));
            }
        }
        if own || !others.is_empty() {
            let mut whose = others.clone();
            if own {
                whose.insert(0, "the tool itself".to_string());
            }
            facts.notices.push(Notice::new(
                "script",
                Weight::Ask,
                format!("runs install scripts from {}", whose.join(", ")),
            ));
        }
    } else if !others.is_empty() {
        facts.notices.push(Notice::new(
            "script",
            Weight::Info,
            format!(
                "install scripts of {} will not run, which some tools need",
                others.join(", ")
            ),
        ));
    }
    Ok(())
}

/// A guess from line lengths of the command files. Nothing is executed.
fn readable(tarball: &Path, root: &Entry) -> Option<String> {
    let wanted: Vec<String> = root
        .commands(&root.name)
        .into_values()
        .map(|path| path.trim_start_matches("./").to_string())
        .collect();
    let file = std::fs::File::open(tarball).ok()?;
    let mut archive = tar::Archive::new(flate2::read::MultiGzDecoder::new(file));
    let mut answer = None;
    for entry in archive.entries().ok()?.flatten() {
        let path = entry.path().ok()?.into_owned();
        let inside: std::path::PathBuf = path.components().skip(1).collect();
        if !wanted.iter().any(|name| Path::new(name) == inside) {
            continue;
        }
        let mut body = Vec::new();
        entry.take(4_000_000).read_to_end(&mut body).ok()?;
        let Ok(body) = String::from_utf8(body) else {
            return Some("no".to_string());
        };
        let lines = body.lines().count().max(1);
        let minified = body.len() / lines > 400 && body.len() > 5_000;
        if minified {
            return Some("no".to_string());
        }
        answer = Some("yes".to_string());
    }
    answer.or_else(|| Some("unknown".to_string()))
}

/// npm version ranges, for the forms packages use in `engines`. Nothing for
/// a range this cannot read, which is never treated as a mismatch.
pub fn satisfies(version: &str, range: &str) -> Option<bool> {
    let version = semver::Version::parse(version).ok()?;
    let mut any = false;
    for part in range.split("||") {
        let part = part.trim();
        let requirement = if part.is_empty() || part == "*" {
            semver::VersionReq::STAR
        } else {
            let mut joined = String::new();
            for word in part.split_whitespace() {
                let glued = joined.ends_with(['>', '<', '=', '^', '~']);
                if !joined.is_empty() && !glued {
                    joined.push_str(", ");
                }
                joined.push_str(word.trim_start_matches('v'));
            }
            // a plain `18` means that release line, where Cargo reads `^18`
            semver::VersionReq::parse(&joined).ok()?
        };
        any |= requirement.matches(&version);
    }
    Some(any)
}

#[cfg(test)]
mod tests {
    use super::satisfies;

    #[test]
    fn engine_ranges_as_packages_write_them() {
        assert_eq!(satisfies("24.22.1", ">=18"), Some(true));
        assert_eq!(satisfies("24.22.1", "^18.17.0 || >=20.5.0"), Some(true));
        assert_eq!(satisfies("16.0.0", "^18.17.0 || >= 20.5.0"), Some(false));
        assert_eq!(satisfies("24.22.1", ">=18 <25"), Some(true));
        assert_eq!(satisfies("24.22.1", "lts/*"), None);
    }
}
