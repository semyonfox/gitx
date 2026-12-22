use std::path::Path;

use super::{
    package_scope, registry_from_bunfig, registry_from_npmrc, registry_values_from_bunfig,
    registry_values_from_npmrc, validate_registry_url,
};

#[test]
fn reads_a_bun_registry_url_from_a_string_or_table() {
    assert_eq!(
        registry_from_bunfig(
            "[install]\nregistry = \"https://packages.example.test/\"",
            Path::new("bunfig.toml")
        )
        .unwrap(),
        Some("https://packages.example.test".to_string())
    );
    assert_eq!(
        registry_from_bunfig(
            "[install]\nregistry = { url = \"https://packages.example.test\" }",
            Path::new("bunfig.toml")
        )
        .unwrap(),
        Some("https://packages.example.test".to_string())
    );
}

#[test]
fn reads_project_npmrc_registry_and_refuses_credentials() {
    assert_eq!(
        registry_from_npmrc("registry=https://registry.example.test/\n"),
        Some("https://registry.example.test/".to_string())
    );
    assert!(validate_registry_url("https://user:secret@example.test").is_err());
}

#[test]
fn retains_scoped_bun_and_npmrc_registries_without_reading_credentials() {
    let bunfig = registry_values_from_bunfig(
            "[install]\nregistry = \"https://registry.example.test\"\n[install.scopes]\nmyorg = { url = \"https://packages.example.test\", token = \"$TOKEN\" }\n",
            Path::new("bunfig.toml"),
        )
        .unwrap();
    assert_eq!(
        bunfig.scopes.get("myorg"),
        Some(&"https://packages.example.test".to_string())
    );

    let npmrc = registry_values_from_npmrc(
        "registry=https://registry.example.test\n@myorg:registry=https://packages.example.test\n//packages.example.test/:_authToken=${TOKEN}\n",
    );
    assert_eq!(
        npmrc.scopes.get("@myorg"),
        Some(&"https://packages.example.test".to_string())
    );
    assert_eq!(package_scope("@myorg/tool"), Some("myorg".to_string()));
}
