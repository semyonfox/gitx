use std::collections::{HashMap, HashSet};

use crate::catalog::CatalogCandidate;

/// ADR-0001
pub(super) fn deduplicate_candidates(candidates: Vec<CatalogCandidate>) -> Vec<CatalogCandidate> {
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|candidate| {
            seen.insert((
                candidate.action.verb.clone(),
                candidate.action.command.clone(),
            ))
        })
        .collect()
}

/// Stable sorting preserves the collection order among equally relevant results.
pub(super) fn rank_candidates(
    candidates: Vec<CatalogCandidate>,
    query: &str,
) -> Vec<CatalogCandidate> {
    if query.is_empty() {
        return candidates;
    }

    let mut ranked: Vec<_> = candidates
        .into_iter()
        .map(|candidate| (relevance(&candidate.name, query), candidate))
        .collect();
    ranked.sort_by_key(|(score, _)| *score);
    ranked.into_iter().map(|(_, candidate)| candidate).collect()
}

/// `query` must already be lowercase.
pub(crate) fn relevance(name: &str, query: &str) -> u8 {
    let name = name.to_ascii_lowercase();
    if name == query {
        0
    } else if name.starts_with(query) {
        1
    } else if name
        .split(['-', '_', '/', '@', '.'])
        .any(|part| part == query)
    {
        2
    } else {
        3
    }
}

/// ADR-0001
pub(super) fn diversify_candidates(
    candidates: Vec<CatalogCandidate>,
    limit: usize,
) -> Vec<CatalogCandidate> {
    let cap = limit.div_ceil(2).max(1);
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut selected = Vec::new();
    let mut overflow = Vec::new();

    for candidate in candidates {
        let count = counts.entry(candidate.source.clone()).or_default();
        if *count < cap && selected.len() < limit {
            *count += 1;
            selected.push(candidate);
        } else {
            overflow.push(candidate);
        }
    }
    selected.extend(
        overflow
            .into_iter()
            .take(limit.saturating_sub(selected.len())),
    );

    selected
}

pub(super) fn recommended_index(candidates: &[CatalogCandidate], query: &str) -> usize {
    candidates
        .iter()
        .position(|candidate| candidate.name.eq_ignore_ascii_case(query.trim()))
        .unwrap_or(0)
}
