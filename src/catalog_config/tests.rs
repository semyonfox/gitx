use std::path::Path;

use super::{
    CatalogDefinition, CatalogFormat, CatalogKind, entries_to_candidates, parse_entries,
    resolve_config_relative_path, select_catalogs,
};

fn catalog(id: &str) -> CatalogDefinition {
    CatalogDefinition {
        id: id.to_string(),
        label: None,
        kind: CatalogKind::File,
        path: Some("catalog.json".into()),
        command: None,
        format: CatalogFormat::Json,
        origin: Some("fixture catalog".to_string()),
        url: None,
        token_env: None,
        action: vec![
            "toolctl".to_string(),
            "install".to_string(),
            "{name}".to_string(),
        ],
    }
}

#[test]
fn file_catalog_records_origin_and_renders_a_quoted_action() {
    let definition = catalog("company-tools");
    let results = entries_to_candidates(
            &definition,
            Path::new("/tmp/catalogs.toml"),
            r#"[{"name":"tool with spaces","version":"1.2.3","description":"internal tool","origin":"snapshot revision abc"}]"#.to_string(),
            "internal",
        )
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].origin, "snapshot revision abc");
    assert_eq!(
        results[0].action.command,
        "toolctl install 'tool with spaces'"
    );
}

#[test]
fn catalog_selection_rejects_ambiguous_all() {
    let error = select_catalogs(
        &[catalog("one")],
        &["all".to_string(), "one".to_string()],
        Path::new("catalogs.toml"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("cannot be combined"));
}

#[test]
fn parses_jsonl_catalog_records() {
    let records = parse_entries(
        "{\"name\":\"one\"}\n{\"name\":\"two\"}\n",
        CatalogFormat::Jsonl,
        "fixture",
    )
    .unwrap();
    assert_eq!(records.len(), 2);
}

#[test]
fn relative_catalog_paths_follow_the_configuration_file() {
    assert_eq!(
        resolve_config_relative_path(
            Path::new("records.json"),
            Path::new("/tmp/nodget/catalogs.toml")
        ),
        Path::new("/tmp/nodget/records.json")
    );
}
