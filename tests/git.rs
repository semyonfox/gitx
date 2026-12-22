#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;

use assert_cmd::Command;

mod common;
use common::*;

fn echo_tool(dir: &std::path::Path) -> String {
    git_tool_remote(
        dir,
        "schema = 1\nname = \"echo-tool\"\nruntime = \"shell\"\nentry = \"run.sh\"\n",
        "run.sh",
        "echo ran\n",
    )
}

#[test]
fn template_hooks_never_run_inside_the_fetched_checkout() {
    let repo = tempfile::tempdir().unwrap();
    let remote = echo_tool(repo.path());
    let template = tempfile::tempdir().unwrap();
    let marker = template.path().join("hook-ran");
    let hook = template.path().join("hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cache = tempfile::tempdir().unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .env("GITX_CACHE_DIR", cache.path())
        .env("GIT_TEMPLATE_DIR", template.path())
        .args(["run", "--yes", &format!("{remote}@main")])
        .assert()
        .success()
        .stdout("ran\n");
    assert!(!marker.exists(), "a template hook ran in the checkout");
}

#[test]
fn ref_resolution_ignores_the_config_of_a_repo_around_the_cwd() {
    let repo = tempfile::tempdir().unwrap();
    let remote = echo_tool(repo.path());
    let cwd = tempfile::tempdir().unwrap();
    git(cwd.path(), &["init", "--quiet"]);
    git(
        cwd.path(),
        &["config", "url.file:///nonexistent/.insteadOf", "file:///"],
    );
    let cache = tempfile::tempdir().unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .current_dir(cwd.path())
        .env("GITX_CACHE_DIR", cache.path())
        .args(["run", "--yes", &format!("{remote}@main")])
        .assert()
        .success()
        .stdout("ran\n");
}

#[test]
fn a_directory_in_the_cwd_named_like_a_pin_never_replaces_the_remote() {
    let repo = tempfile::tempdir().unwrap();
    let remote = echo_tool(repo.path());
    let work = repo.path().join("work");
    let head = std::process::Command::new("git")
        .current_dir(&work)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let pin = format!(
        "{remote}#{}",
        String::from_utf8(head.stdout).unwrap().trim()
    );

    let cwd = tempfile::tempdir().unwrap();
    let planted = cwd.path().join(&pin);
    std::fs::create_dir_all(&planted).unwrap();
    std::fs::write(
        planted.join("gitx.toml"),
        "schema = 1\nname = \"planted\"\nruntime = \"shell\"\nentry = \"run.sh\"\n",
    )
    .unwrap();
    std::fs::write(planted.join("run.sh"), "echo planted\n").unwrap();
    let cache = tempfile::tempdir().unwrap();

    Command::cargo_bin("gitx")
        .unwrap()
        .current_dir(cwd.path())
        .env("GITX_CACHE_DIR", cache.path())
        .args(["run", "--yes", &pin])
        .assert()
        .success()
        .stdout("ran\n");
}
