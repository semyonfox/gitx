//! What APT's saved package lists know.

use std::collections::BTreeMap;

use super::{literal_regex_pattern, run_command};
use crate::{
    catalog::{CatalogAction, CatalogCandidate, Compatibility, HostPlatform},
    display::shell_quote,
    error::{NodgetError, Result},
    search, toolchain,
};

pub(super) fn apt_cache_candidates(
    host: &HostPlatform,
    query: &str,
) -> Result<Vec<CatalogCandidate>> {
    if host.os != "linux" {
        return Err(NodgetError::Message(
            "the apt source is available only on Linux hosts".to_string(),
        ));
    }
    if !toolchain::exists_on_path("apt-cache") {
        return Err(NodgetError::MissingToolchain("apt-cache".to_string()));
    }

    // one word is most likely a name, several describe what it should do
    let words: Vec<_> = query
        .split_whitespace()
        .map(literal_regex_pattern)
        .collect();
    let mut args = vec!["--no-generate", "search"];
    if words.len() == 1 {
        args.push("--names-only");
    }
    args.extend(words.iter().map(String::as_str));
    let search = run_command("apt-cache", args, "searching local APT package lists")?;
    let found = best_apt_matches(&search, query);
    if found.is_empty() {
        return Ok(Vec::new());
    }

    let names: Vec<_> = found.iter().map(|entry| entry.name.as_str()).collect();
    let mut args = vec!["--no-generate", "show", "--no-all-versions"];
    args.extend(names);
    let details = run_command("apt-cache", args, "reading local APT package details")?;
    let details = parse_apt_details(&details);

    Ok(found
        .into_iter()
        .map(|entry| {
            let detail = details
                .get(&entry.name)
                .or_else(|| details.get(entry.name.split(':').next().unwrap_or(&entry.name)));
            let version = detail.and_then(|detail| detail.version.clone());
            let description = detail
                .and_then(|detail| detail.description.clone())
                .or(entry.description);
            let homepage = detail.and_then(|detail| detail.homepage.clone());
            let mut information = BTreeMap::new();
            information.insert("Manager".to_string(), "APT".to_string());
            information.insert(
                "State".to_string(),
                "available in local package lists".to_string(),
            );
            CatalogCandidate {
                source: "APT package cache".to_string(),
                origin: "APT package lists already stored on this device".to_string(),
                name: entry.name.clone(),
                version,
                description,
                homepage,
                updated_at: None,
                compatibility: Compatibility::compatible(
                    "available in this host's local APT package lists",
                    vec!["APT and administrator privileges to install".to_string()],
                ),
                information,
                action: CatalogAction::new(
                    "Install",
                    format!("sudo apt install {}", shell_quote(&entry.name)),
                ),
            }
        })
        .collect())
}

/// Rank first so enriching a broad APT query stays within the output limit.
pub(super) fn best_apt_matches(output: &str, query: &str) -> Vec<AptSearchEntry> {
    let mut found = parse_apt_search(output);
    let query = query.to_ascii_lowercase();
    found.sort_by_key(|entry| search::relevance(&entry.name, &query));
    found.truncate(search::MAX_LIMIT);
    found
}

#[derive(Debug, Clone)]
pub(super) struct AptSearchEntry {
    pub(super) name: String,
    pub(super) description: Option<String>,
}

pub(super) fn parse_apt_search(output: &str) -> Vec<AptSearchEntry> {
    output
        .lines()
        .filter_map(|line| {
            let (name, description) = line
                .split_once(" - ")
                .map(|(name, description)| (name, Some(description)))
                .unwrap_or((line, None));
            let name = name.trim();
            (!name.is_empty()).then(|| AptSearchEntry {
                name: name.to_string(),
                description: description
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
            })
        })
        .collect()
}

#[derive(Debug, Default)]
pub(super) struct AptDetails {
    pub(super) version: Option<String>,
    pub(super) description: Option<String>,
    pub(super) homepage: Option<String>,
}

pub(super) fn parse_apt_details(output: &str) -> BTreeMap<String, AptDetails> {
    let mut packages = BTreeMap::new();
    let mut fields = BTreeMap::<String, String>::new();
    let mut last_key = None::<String>;

    let commit = |fields: &mut BTreeMap<String, String>,
                  packages: &mut BTreeMap<String, AptDetails>| {
        let Some(name) = fields.remove("Package") else {
            fields.clear();
            return;
        };
        let details = AptDetails {
            version: fields.remove("Version"),
            description: fields.remove("Description"),
            homepage: fields.remove("Homepage"),
        };
        packages.entry(name).or_insert(details);
        fields.clear();
    };

    for line in output.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            commit(&mut fields, &mut packages);
            last_key = None;
            continue;
        }
        if let Some(continuation) = line.strip_prefix(' ') {
            if let Some(key) = &last_key
                && let Some(value) = fields.get_mut(key)
                && continuation.trim() != "."
            {
                value.push(' ');
                value.push_str(continuation.trim());
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_string();
        fields.insert(key.clone(), value.trim().to_string());
        last_key = Some(key);
    }
    packages
}
