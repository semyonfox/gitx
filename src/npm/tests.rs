use std::{collections::HashMap, fs};

use super::platform::package_compatibility;
use super::policy::lifecycle_scripts;
use super::registry::{BinField, PackageDist, PackageVersion};
use super::resolve::looks_like_exact_version;
use super::version_cache::{PackageVersionCache, read_version_cache, write_version_cache};
use super::{PackageSpec, parse_package_spec, validate_command_name};
use crate::{
    cache::CachePaths,
    catalog::{CompatibilityStatus, HostPlatform},
};

#[test]
fn parses_unscoped_package_spec() {
    assert_eq!(
        parse_package_spec("prettier@3.6.2").unwrap(),
        PackageSpec::Registry {
            name: "prettier".to_string(),
            requested: Some("3.6.2".to_string()),
            integrity: None
        }
    );
}

#[test]
fn parses_scoped_package_spec() {
    assert_eq!(
        parse_package_spec("@eslint/js@9.30.0").unwrap(),
        PackageSpec::Registry {
            name: "@eslint/js".to_string(),
            requested: Some("9.30.0".to_string()),
            integrity: None
        }
    );
}

#[test]
fn parses_scoped_package_without_version() {
    assert_eq!(
        parse_package_spec("@eslint/js").unwrap(),
        PackageSpec::Registry {
            name: "@eslint/js".to_string(),
            requested: None,
            integrity: None
        }
    );
}

#[test]
fn parses_https_tarball_specs_with_optional_sha512_pin() {
    let url = "https://example.com/@scope/tool-1.0.0.tgz";
    assert_eq!(
        parse_package_spec(url).unwrap(),
        PackageSpec::Tarball {
            url: url.to_string(),
            integrity: None
        }
    );

    let pin = "sha512-m3HSJL1i83hdltRq0+o9czGb+8KJDKra4t/3JRlnPKcjI8PZm6XBHXx6zG4UuMXaDEZjR1wuXDre9G9zvN7AQw==";
    assert_eq!(
        parse_package_spec(&format!("npm:{url}#{pin}")).unwrap(),
        PackageSpec::Tarball {
            url: url.to_string(),
            integrity: Some(pin.to_string())
        }
    );

    for input in [
        "http://example.com/tool-1.0.0.tgz",
        "https://example.com/tool-1.0.0.tgz#v1.0.0",
        "https://example.com/tool-1.0.0.tgz#sha512-short",
    ] {
        assert!(parse_package_spec(input).is_err(), "{input}");
    }
}

#[test]
fn parses_registry_specs_with_sha512_pin_on_exact_versions_only() {
    let pin = "sha512-m3HSJL1i83hdltRq0+o9czGb+8KJDKra4t/3JRlnPKcjI8PZm6XBHXx6zG4UuMXaDEZjR1wuXDre9G9zvN7AQw==";
    assert_eq!(
        parse_package_spec(&format!("npm:@scope/tool@1.2.3#{pin}")).unwrap(),
        PackageSpec::Registry {
            name: "@scope/tool".to_string(),
            requested: Some("1.2.3".to_string()),
            integrity: Some(pin.to_string())
        }
    );

    for input in [
        format!("tool#{pin}"),
        format!("tool@latest#{pin}"),
        "tool@1.2.3#sha1-abc".to_string(),
        "tool@1.2.3#".to_string(),
    ] {
        assert!(parse_package_spec(&input).is_err(), "{input}");
    }
}

#[test]
fn recognizes_semver_exact_versions() {
    assert!(looks_like_exact_version("1.2.3"));
    assert!(looks_like_exact_version("1.2.3-alpha.1"));
    assert!(looks_like_exact_version("1.2.3+build.4"));
    assert!(!looks_like_exact_version("latest"));
    assert!(!looks_like_exact_version("1"));
    assert!(!looks_like_exact_version("^1.2.3"));
}

#[test]
fn rejects_option_like_package_and_binary_names() {
    assert!(parse_package_spec("--help@1.0.0").is_err());
    assert!(validate_command_name("--help").is_err());
    assert!(validate_command_name("tools/demo").is_err());
    assert!(validate_command_name("demo").is_ok());
}

#[test]
fn decodes_adversarial_metadata_shapes_without_failing() {
    let body = r#"{
            "dist-tags": { "latest": "1.0.0" },
            "versions": {
                "1.0.0": {
                    "name": "weird",
                    "version": "1.0.0",
                    "description": 42,
                    "homepage": null,
                    "license": null,
                    "bin": false,
                    "os": "linux",
                    "cpu": ["x64", 7],
                    "engines": ["node >=0.4"],
                    "keywords": "one, two",
                    "scripts": { "postinstall": "node setup.js", "test": ["not", "a", "string"] },
                    "dependencies": ["lodash"],
                    "optionalDependencies": { "fsevents": 1 },
                    "peerDependencies": "react",
                    "dist": {
                        "tarball": "https://example.com/weird-1.0.0.tgz",
                        "integrity": null,
                        "shasum": null,
                        "fileCount": null,
                        "unpackedSize": null
                    }
                },
                "2.0.0": {
                    "name": "weird",
                    "version": "2.0.0",
                    "description": "fine",
                    "bin": null,
                    "os": null,
                    "cpu": null,
                    "engines": {"node": ">=18"},
                    "keywords": ["ok", true],
                    "scripts": null,
                    "dependencies": null,
                    "optionalDependencies": null,
                    "peerDependencies": null,
                    "dist": {
                        "tarball": "https://example.com/weird-2.0.0.tgz",
                        "integrity": null,
                        "shasum": null,
                        "fileCount": null,
                        "unpackedSize": null
                    }
                }
            }
        }"#;

    let versions = decode_versions(body);
    let removed_bin = versions.get("1.0.0").unwrap();
    // `bin: false` means "no binaries", not "undecodable metadata"
    assert!(super::bin_names(removed_bin).is_empty());
    // odd shapes in old versions (lodash, qs, jsdom) keep what is usable
    let scripts = removed_bin.scripts.as_ref().unwrap();
    assert_eq!(
        scripts.get("postinstall").map(String::as_str),
        Some("node setup.js")
    );
    assert!(!scripts.contains_key("test"));
    assert!(super::engine_requirements(removed_bin).is_empty());
    // a bare-string `os` still expresses a constraint; junk array entries
    // are dropped while valid ones are kept
    assert_eq!(
        super::platform_constraints(removed_bin),
        vec!["OS: linux".to_string(), "CPU: x64".to_string()]
    );
    let normal = versions.get("2.0.0").unwrap();
    assert_eq!(super::engine_requirements(normal), vec!["node >=18"]);
}

#[test]
fn decodes_metadata_with_non_string_engine_values() {
    // ccusage-style metadata publishes a structured `runtime` entry inside
    // `engines`; decoding must not fail on it.
    let body = r#"{
            "dist-tags": { "latest": "18.0.6" },
            "versions": {
                "18.0.6": {
                    "name": "ccusage",
                    "version": "18.0.6",
                    "description": "usage tool",
                    "homepage": null,
                    "license": "MIT",
                    "bin": { "ccusage": "dist/index.js" },
                    "os": null,
                    "cpu": null,
                    "engines": {
                        "node": ">=20.19.4",
                        "runtime": [
                            { "name": "node", "onFail": "download", "version": "^24.11.0" }
                        ]
                    },
                    "keywords": null,
                    "scripts": null,
                    "dependencies": null,
                    "optionalDependencies": null,
                    "peerDependencies": null,
                    "dist": {
                        "tarball": "https://example.com/ccusage-18.0.6.tgz",
                        "integrity": "sha512-abc",
                        "shasum": "abc",
                        "fileCount": 10,
                        "unpackedSize": 1024
                    }
                }
            }
        }"#;

    let versions = decode_versions(body);
    let version = versions.get("18.0.6").unwrap();
    assert_eq!(
        super::engine_requirements(version),
        vec!["node >=20.19.4".to_string()]
    );
}

#[test]
fn respects_positive_and_negative_npm_platform_constraints() {
    let host = HostPlatform {
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        distribution: Some("arch".to_string()),
    };
    let mut version = package_version_for_test();
    version.os = Some(vec!["linux".to_string()]);
    version.cpu = Some(vec!["x64".to_string()]);
    assert_eq!(
        package_compatibility(&version, &host).status,
        CompatibilityStatus::Compatible
    );

    version.os = Some(vec!["!linux".to_string()]);
    assert_eq!(
        package_compatibility(&version, &host).status,
        CompatibilityStatus::Incompatible
    );
}

#[test]
fn prepare_script_is_not_registry_install_lifecycle() {
    let mut version = package_version_for_test();
    version.scripts = Some(HashMap::from([(
        "prepare".to_string(),
        "rollup -c".to_string(),
    )]));

    assert!(lifecycle_scripts(&version).is_none());

    version
        .scripts
        .as_mut()
        .unwrap()
        .insert("postinstall".to_string(), "node install.js".to_string());

    assert_eq!(lifecycle_scripts(&version), Some(vec!["postinstall"]));
}

#[test]
fn reads_cached_exact_version() {
    let tempdir = tempfile::tempdir().unwrap();
    let paths = CachePaths::from_root_for_tests(tempdir.path());
    let version = package_version_for_test();

    write_version_cache(&paths, &version).unwrap();

    let cached = read_version_cache(&paths, "demo", "1.2.3")
        .unwrap()
        .unwrap();

    assert_eq!(cached.name, "demo");
    assert_eq!(cached.version, "1.2.3");
}

#[test]
fn discards_corrupt_or_mismatched_exact_version_cache_entries() {
    let tempdir = tempfile::tempdir().unwrap();
    let paths = CachePaths::from_root_for_tests(tempdir.path());
    let path = paths.package_version_path("demo", "1.2.3");
    fs::create_dir_all(path.parent().unwrap()).unwrap();

    fs::write(&path, "not json").unwrap();
    assert!(
        read_version_cache(&paths, "demo", "1.2.3")
            .unwrap()
            .is_none()
    );
    assert!(!path.exists());

    fs::create_dir(&path).unwrap();
    assert!(
        read_version_cache(&paths, "demo", "1.2.3")
            .unwrap()
            .is_none()
    );
    assert!(!path.exists());

    let mut metadata = package_version_for_test();
    metadata.name = "other".to_string();
    let mismatched = PackageVersionCache {
        schema: super::version_cache::VERSION_CACHE_SCHEMA,
        package: "demo".to_string(),
        version: "1.2.3".to_string(),
        cached_at: 0,
        registry: None,
        metadata,
    };
    fs::write(&path, serde_json::to_vec(&mismatched).unwrap()).unwrap();

    assert!(
        read_version_cache(&paths, "demo", "1.2.3")
            .unwrap()
            .is_none()
    );
    assert!(!path.exists());
}

fn decode_versions(packument: &str) -> std::collections::BTreeMap<String, PackageVersion> {
    let packument: serde_json::Value = serde_json::from_str(packument).unwrap();
    serde_json::from_value(packument["versions"].clone()).unwrap()
}

fn package_version_for_test() -> PackageVersion {
    PackageVersion {
        name: "demo".to_string(),
        version: "1.2.3".to_string(),
        publisher: None,
        description: None,
        homepage: None,
        license: None,
        bin: Some(BinField::Path("cli.js".to_string())),
        os: None,
        cpu: None,
        engines: None,
        keywords: None,
        scripts: None,
        has_install_script: None,
        gypfile: None,
        dependencies: None,
        optional_dependencies: None,
        peer_dependencies: None,
        dist: PackageDist {
            tarball: None,
            integrity: Some("sha512-demo".to_string()),
            shasum: None,
            file_count: None,
            unpacked_size: None,
        },
    }
}
