//! Lists the index is built from. Each is read at most once a day.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read},
};

use flate2::read::GzDecoder;
use serde::Deserialize;

use super::{entry::Entry, store::Store};
use crate::{
    error::{GitxError, Result},
    http, report,
};

const DAY: u64 = 24 * 60 * 60;
const BREW: &str = "https://formulae.brew.sh/api";
/// More than this is not a list of packages.
const MOST_BYTES: u64 = 400 * 1024 * 1024;

/// The tools that ship with GitX, for the first search with no network.
pub fn seed(store: &mut Store) -> Result<()> {
    const LIST: &[u8] = include_bytes!("../../data/seed.jsonl.gz");
    // gzip ends in a checksum and a length, so a new list replaces the old
    // one in the same version too
    let version: String = LIST[LIST.len() - 8..]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if store
        .feed("seed")?
        .is_some_and(|(_, tag)| tag.as_deref() == Some(&version))
    {
        return Ok(());
    }
    let lines = GzDecoder::new(LIST);
    store
        .replace("seed", Some(&version), lines_of(lines))
        .map(drop)
}

/// The most used names, which matter before any shared index is read.
pub fn popular() -> impl Iterator<Item = (String, String, u32)> {
    let (mut origin, mut place) = (String::new(), 0);
    BufReader::new(GzDecoder::new(&include_bytes!("../../data/names.gz")[..]))
        .lines()
        .map_while(std::result::Result::ok)
        .filter_map(move |line| {
            if let Some(next) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                (origin, place) = (next.to_string(), 0);
                return None;
            }
            place += 1;
            Some((line, origin.clone(), place))
        })
}

fn lines_of(body: impl Read) -> impl Iterator<Item = Entry> {
    BufReader::new(body)
        .lines()
        .map_while(std::result::Result::ok)
        .filter_map(|line| serde_json::from_str::<Entry>(&line).ok())
        .filter(|entry| {
            super::ORIGINS.contains(&entry.origin.as_str())
                && !entry.name.is_empty()
                && !entry.name.chars().any(crate::display::is_hidden_char)
        })
}

/// What went wrong in the last refresh, kept for the next search to say.
const FAILED: &str = "failed";
/// Set while a refresh is on its way, so ten searches start only one.
const STARTED: &str = "started";

/// Bring the lists up to date without making this search wait. A list in a
/// file is read at once, because someone who names one wants it used.
pub fn refresh(store: &mut Store, index: Option<&str>) -> Result<Vec<(String, String)>> {
    if let Some(path) = index.filter(|address| !address.contains("://")) {
        return Ok(pack(store, path)
            .err()
            .map(|error| ("shared index".to_string(), crate::render_error(&error)))
            .into_iter()
            .collect());
    }
    let list = if index.is_some() { "pack" } else { "brew" };
    let recent = store
        .feed(STARTED)?
        .is_some_and(|(age, tag)| age < 120 && tag.as_deref() == Some(list));
    if !recent && !is_fresh(store, list)?.0 {
        store.touch(STARTED, Some(list))?;
        // without it this search is as good as the last list, so no error
        let _ = crate::toolchain::in_background(&["refresh-lists"]);
    }
    Ok(store
        .feed(FAILED)?
        .and_then(|(_, reason)| Some((list.to_string(), reason?)))
        .map(|(list, reason)| {
            let name = if list == "pack" {
                "shared index"
            } else {
                "brew"
            };
            (name.to_string(), reason)
        })
        .into_iter()
        .collect())
}

/// The background half of [`refresh`].
pub fn refresh_now(store: &mut Store, index: Option<&str>) -> Result<()> {
    let done = match index {
        Some(address) => pack(store, address).or_else(|error| {
            brew(store)?;
            Err(error)
        }),
        None => brew(store),
    };
    let reason = done.err().map(|error| crate::render_error(&error));
    store.touch(FAILED, reason.as_deref())
}

fn is_fresh(store: &Store, name: &str) -> Result<(bool, Option<String>)> {
    Ok(match store.feed(name)? {
        Some((age, tag)) => (age < DAY, tag),
        None => (false, None),
    })
}

/// An index someone else built: a GitX registry, or a file.
fn pack(store: &mut Store, address: &str) -> Result<()> {
    if !address.contains("://") {
        let path = std::path::Path::new(address);
        let changed = path
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map_err(crate::tool::home::io(path, "reading"))?;
        let tag = format!("{address} {changed:?}");
        if store
            .feed("pack")?
            .is_some_and(|(_, old)| old.as_ref() == Some(&tag))
        {
            return Ok(());
        }
        let file = std::fs::File::open(path).map_err(crate::tool::home::io(path, "reading"))?;
        return load(store, file, Some(&tag));
    }
    let (fresh, tag) = is_fresh(store, "pack")?;
    if fresh {
        return Ok(());
    }
    if let Some((answer, tag)) = get(address, tag.as_deref())? {
        load(store, answer, tag.as_deref())
    } else {
        store.touch("pack", tag.as_deref())
    }
}

fn load(store: &mut Store, body: impl Read, tag: Option<&str>) -> Result<()> {
    report::step("Building the search index");
    let lines = lines_of(GzDecoder::new(body).take(MOST_BYTES));
    store.replace("pack", tag, lines).map(drop)
}

/// `None` when the server says nothing changed.
fn get(
    url: &str,
    tag: Option<&str>,
) -> Result<Option<(reqwest::blocking::Response, Option<String>)>> {
    let failed = |source| GitxError::Http {
        context: format!("reading {url}"),
        source,
    };
    let mut request = http::client()?.get(url);
    if let Some(tag) = tag {
        request = request.header("If-None-Match", tag);
    }
    let answer = request
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(failed)?;
    if answer.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    let tag = answer
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    Ok(Some((answer, tag)))
}

#[derive(Deserialize)]
struct Formula {
    name: String,
    #[serde(default)]
    desc: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    oldnames: Vec<String>,
    #[serde(default)]
    executables: Vec<String>,
    #[serde(default)]
    deprecated: bool,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    deprecation_reason: Option<String>,
    #[serde(default)]
    disable_reason: Option<String>,
    #[serde(default)]
    deprecation_replacement_formula: Option<String>,
    #[serde(default)]
    disable_replacement_formula: Option<String>,
}

fn brew(store: &mut Store) -> Result<()> {
    let (fresh, tag) = is_fresh(store, "brew")?;
    if fresh {
        return Ok(());
    }
    let Some((answer, tag)) = get(&format!("{BREW}/formula.json"), tag.as_deref())? else {
        return store.touch("brew", tag.as_deref());
    };
    let formulas: Vec<Formula> = answer.json().map_err(|source| GitxError::Http {
        context: "reading Homebrew's list".to_string(),
        source,
    })?;
    let places: HashMap<String, u32> = get(
        &format!("{BREW}/analytics/install-on-request/homebrew-core/90d.json"),
        None,
    )
    .ok()
    .flatten()
    .and_then(|(answer, _)| answer.json::<serde_json::Value>().ok())
    .map(|body| places(&body))
    .unwrap_or_default();
    let entries = formulas
        .into_iter()
        .map(|formula| formula_entry(formula, &places));
    store.replace("brew", tag.as_deref(), entries).map(drop)
}

fn places(body: &serde_json::Value) -> HashMap<String, u32> {
    let mut counts: Vec<(String, u64)> = body["formulae"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, rows)| {
            let count = rows[0]["count"].as_str().unwrap_or("0").replace(',', "");
            (name.clone(), count.parse().unwrap_or(0))
        })
        .collect();
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    counts
        .into_iter()
        .zip(1..)
        .map(|((name, _), place)| (name, place))
        .collect()
}

fn formula_entry(formula: Formula, places: &HashMap<String, u32>) -> Entry {
    let repository = formula.homepage.unwrap_or_default();
    let retired = (formula.deprecated || formula.disabled).then(|| {
        formula
            .disable_reason
            .or(formula.deprecation_reason)
            .unwrap_or_else(|| "deprecated".to_string())
            .replace('_', " ")
    });
    Entry {
        origin: "brew".to_string(),
        place: places.get(&formula.name).copied(),
        summary: formula.desc.unwrap_or_default(),
        author: owner(&repository),
        repository,
        aliases: [formula.aliases, formula.oldnames].concat(),
        // a compiler can bring hundreds
        commands: formula.executables.into_iter().take(12).collect(),
        retired,
        instead: formula
            .disable_replacement_formula
            .or(formula.deprecation_replacement_formula)
            .into_iter()
            .collect(),
        name: formula.name,
        ..Entry::default()
    }
}

/// `sharkdp` from `https://github.com/sharkdp/fd`.
pub fn owner(repository: &str) -> String {
    let mut parts = repository
        .trim_start_matches("https://")
        .trim_start_matches("www.")
        .split('/');
    match parts.next() {
        Some("github.com" | "gitlab.com" | "codeberg.org") => {
            parts.next().unwrap_or_default().to_string()
        }
        _ => String::new(),
    }
}

/// Widely used names from an index file, or none without one.
pub fn names_in(path: &std::path::Path, most: u32) -> Vec<(String, String, u32)> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    lines_of(GzDecoder::new(file).take(MOST_BYTES))
        .filter_map(|entry| {
            Some((
                entry.name,
                entry.origin,
                entry.place.filter(|place| *place <= most)?,
            ))
        })
        .collect()
}
