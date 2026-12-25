use std::{collections::BTreeMap, path::PathBuf};

use super::{
    CatalogAction, CatalogCandidate, Compatibility, SearchFormat, SearchRequest, SearchSource,
    deduplicate_candidates, one_detail_index, recommended_index, search,
};

fn candidate(name: &str, action: &str) -> CatalogCandidate {
    CatalogCandidate {
        source: "test".to_string(),
        origin: "test fixture".to_string(),
        name: name.to_string(),
        version: None,
        description: None,
        homepage: None,
        updated_at: None,
        compatibility: Compatibility::unknown("test candidate"),
        information: BTreeMap::new(),
        action: CatalogAction::new("Inspect", action),
    }
}

#[test]
fn exact_name_wins_the_recommendation() {
    let candidates = vec![
        candidate("pretty-quick", "one"),
        candidate("prettier", "two"),
    ];

    assert_eq!(recommended_index(&candidates, "prettier"), 1);
}

#[test]
fn exact_name_wins_over_substring_matches_from_other_sources() {
    let mut plugins = Vec::new();
    for suffix in ["a52dec", "alsa", "qt"] {
        let mut item = candidate(&format!("vlc-plugin-{suffix}"), "inspect");
        item.source = "Arch installed package".to_string();
        plugins.push(item);
    }
    let mut exact = candidate("vlc", "install pacman -S vlc");
    exact.source = "Arch installed package".to_string();
    plugins.push(exact);

    let ranked = super::rank_candidates(plugins, "vlc");

    assert_eq!(ranked[0].name, "vlc");
}

#[test]
fn one_source_cannot_fill_every_result_slot() {
    let mut candidates = Vec::new();
    for index in 0..10 {
        let mut item = candidate(&format!("vlc-plugin-{index}"), "inspect");
        item.source = "Arch installed package".to_string();
        candidates.push(item);
    }
    let mut npm = candidate("vlc.js", "npm install vlc.js");
    npm.source = "npm registry".to_string();
    candidates.push(npm);

    let results = super::diversify_candidates(candidates, 4);

    assert_eq!(results.len(), 4);
    assert!(results.iter().any(|item| item.source == "npm registry"));
}

#[test]
fn diversify_falls_back_to_overflow_when_only_one_source_has_results() {
    let mut candidates = Vec::new();
    for index in 0..6 {
        let mut item = candidate(&format!("demo-{index}"), "inspect");
        item.source = "only source".to_string();
        candidates.push(item);
    }

    let results = super::diversify_candidates(candidates, 4);

    assert_eq!(results.len(), 4);
}

#[test]
fn duplicate_next_actions_keep_the_highest_priority_result() {
    let candidates = vec![
        candidate("cached-demo", "nodget inspect npm:demo@1.0.0"),
        candidate("registry-demo", "nodget inspect npm:demo@1.0.0"),
    ];

    let candidates = deduplicate_candidates(candidates);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].name, "cached-demo");
}

#[test]
fn details_accepts_one_result_only() {
    assert_eq!(one_detail_index("2", 3).unwrap(), 1);
    assert!(one_detail_index("1-2", 3).is_err());
}

#[test]
fn library_search_rejects_an_out_of_range_limit_before_lookup() {
    let error = search(SearchRequest {
        query: "demo".to_string(),
        sources: vec![SearchSource::Npm],
        project: PathBuf::from("."),
        limit: 0,
        recommend: false,
        select: None,
        interactive: false,
        details: None,
        offline: false,
        device_only: false,
        catalogs: Vec::new(),
        format: SearchFormat::Text,
    })
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("search limit must be a whole number from 1 to 20")
    );
}
