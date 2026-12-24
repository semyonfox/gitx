//! Packages an update brings along for the first time. Most are old and widely
//! used. One that was made last week is how several attacks arrived, so only
//! those are worth a question.

use std::{
    collections::BTreeMap,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

use super::{
    adapter, home, npm, pypi,
    rules::Rules,
    spec::{Origin, Parsed, parse},
};
use crate::{error::Result, time};

const SETTLED: u64 = 90 * 24 * 60 * 60;
const WORKERS: usize = 8;

/// One line for each name that is not known to be older than three months.
pub fn among(tool: &str, names: &[&String]) -> Vec<String> {
    unsettled(tool, names).unwrap_or_else(|_| names.iter().map(|name| unknown(name)).collect())
}

fn unknown(name: &str) -> String {
    format!("How long {name} exists could not be checked")
}

fn unsettled(tool: &str, names: &[&String]) -> Result<Vec<String>> {
    let rules = Rules::load()?;
    let origin = match parse(tool)? {
        // a private name must not reach a public registry, not even as a question
        Parsed::Tool(tool) if rules.bound_source(&tool)?.is_none() => tool.origin,
        _ => return Ok(names.iter().map(|name| unknown(name)).collect()),
    };
    let known: Vec<String> = crate::find::popular()
        .filter(|(_, from, _)| from == origin.as_str())
        .map(|(name, _, _)| name)
        .collect();
    let rest: Vec<&str> = names
        .iter()
        .map(|name| name.as_str())
        .filter(|name| !known.iter().any(|known| known == name))
        .collect();
    let cache = adapter::file_cache(&rules)?;
    // the first release never moves, so it is asked for once
    let path = cache.paths().root().join("first-releases.json");
    let mut saved: BTreeMap<String, u64> = home::read_json(&path, "first releases")
        .ok()
        .flatten()
        .unwrap_or_default();
    let key = |name: &str| format!("{origin}:{name}");
    let missing: Vec<&str> = rest
        .iter()
        .copied()
        .filter(|name| !saved.contains_key(&key(name)))
        .collect();
    let found = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(missing.len()) {
            scope.spawn(|| {
                while let Some(name) = missing.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let first = match origin {
                        Origin::Npm => npm::first_release(&cache, name),
                        Origin::Pypi => pypi::about::first_release(name),
                        _ => None,
                    };
                    if let Some(first) = first {
                        found
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((key(name), first));
                    }
                }
            });
        }
    });
    let found = found.into_inner().unwrap_or_else(PoisonError::into_inner);
    if !found.is_empty() {
        saved.extend(found);
        // only saves a question next time
        let _ = home::write_json(&path, &saved);
    }
    let now = time::unix_now();
    Ok(rest
        .into_iter()
        .filter_map(|name| match saved.get(&key(name)) {
            Some(first) if now.saturating_sub(*first) >= SETTLED => None,
            Some(first) => Some(format!(
                "{name} exists for only {}",
                time::plain_span(now.saturating_sub(*first))
            )),
            None => Some(unknown(name)),
        })
        .collect())
}
