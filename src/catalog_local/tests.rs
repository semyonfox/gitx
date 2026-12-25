use super::{
    SNAP, SYSTEM_DATABASES,
    apt::{best_apt_matches, parse_apt_details, parse_apt_search},
    flatpak::parse_flatpak_rows,
    literal_regex_pattern, parse_cargo_installs, parse_installed_packages,
    parse_pacman_sync_packages,
    runtimes::{parse_npm_global_packages, parse_python_packages},
};

#[test]
fn parses_dpkg_status_rows_with_origin_and_description() {
    let dpkg = &SYSTEM_DATABASES[0];
    let results = parse_installed_packages(
        dpkg,
        "ripgrep\t14.1.0-1\tfast line-oriented search\n",
        "grep",
    );
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].name, "ripgrep");
    assert_eq!(results[0].origin, "dpkg status database on this device");
    assert_eq!(
        results[0].description.as_deref(),
        Some("fast line-oriented search")
    );
}

#[test]
fn ranks_apt_matches_before_reading_their_details() {
    let mut output: String = (0..40).map(|index| format!("libx{index} - x\n")).collect();
    output.push_str("lib - the exact one\n");
    let found = best_apt_matches(&output, "LIB");
    assert_eq!(found.len(), crate::search::MAX_LIMIT);
    assert_eq!(found[0].name, "lib");
}

#[test]
fn parses_apt_cache_search_and_control_stanzas() {
    let found = parse_apt_search("ripgrep - fast search\nripgrep-doc - docs\n");
    assert_eq!(found.len(), 2);
    let details = parse_apt_details(
        "Package: ripgrep\nVersion: 14.1.0-1\nHomepage: https://example.test/ripgrep\nDescription: Fast search\n more detail\n\n",
    );
    let ripgrep = details.get("ripgrep").unwrap();
    assert_eq!(ripgrep.version.as_deref(), Some("14.1.0-1"));
    assert_eq!(
        ripgrep.description.as_deref(),
        Some("Fast search more detail")
    );
    assert_eq!(
        ripgrep.homepage.as_deref(),
        Some("https://example.test/ripgrep")
    );
}

#[test]
fn parses_flatpak_rows_and_keeps_the_remote() {
    let rows = parse_flatpak_rows("org.gnome.Builder\t46.2\tIDE\tflathub\n", "builder");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].origin.as_deref(), Some("flathub"));
}

#[test]
fn parses_pacman_sync_rows_and_escapes_a_literal_search() {
    assert_eq!(literal_regex_pattern("tool+test"), "tool\\+test");
    let results = parse_pacman_sync_packages(
        "extra/ripgrep 14.1.0-1 [installed]\n    Recursively searches directories\n",
    );
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].name, "ripgrep");
    assert_eq!(
        results[0].information.get("Repository").map(String::as_str),
        Some("extra")
    );
}

#[test]
fn parses_installed_snap_rows() {
    let results = parse_installed_packages(
        &SNAP,
        "Name     Version  Rev  Tracking  Publisher  Notes\nhello    2.10     29   latest    canonical  -\n",
        "hello",
    );
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].version.as_deref(), Some("2.10"));
    assert_eq!(
        results[0].origin,
        "snapd local package state on this device"
    );
}

#[test]
fn parses_cargo_installs_and_their_binaries() {
    let results = parse_cargo_installs("ripgrep v14.1.0:\n    rg\n", "rg");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].name, "ripgrep");
    assert_eq!(results[0].version.as_deref(), Some("14.1.0"));
    assert_eq!(
        results[0].information.get("Binaries").map(String::as_str),
        Some("rg")
    );
}

#[test]
fn parses_python_and_npm_json_without_network_data() {
    let python =
        parse_python_packages(r#"[{"name":"ruff","version":"0.9.1"}]"#, "python3", "ruff").unwrap();
    assert_eq!(python[0].origin, "python3 environment on this device");

    let npm = parse_npm_global_packages(
        r#"{"dependencies":{"prettier":{"version":"3.5.0"}}}"#,
        "prett",
    )
    .unwrap();
    assert_eq!(npm[0].version.as_deref(), Some("3.5.0"));
}
