mod common;
use common::*;

fn echo_tool(dir: &std::path::Path) -> String {
    git_tool_remote(
        dir,
        "schema = 1\nname = \"echo-tool\"\nruntime = \"node\"\nentry = \"run.js\"\n",
        "run.js",
        "console.log('ran')\n",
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
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\ntouch '{}'\n",
            marker.display().to_string().replace('\\', "/")
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let cache = tempfile::tempdir().unwrap();

    nodget()
        .env("NODGET_CACHE_DIR", cache.path())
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

    nodget()
        .current_dir(cwd.path())
        .env("NODGET_CACHE_DIR", cache.path())
        .args(["run", "--yes", &format!("{remote}@main")])
        .assert()
        .success()
        .stdout("ran\n");
}

#[cfg(not(windows))] // no colons in its file names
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
        planted.join("nodget.toml"),
        "schema = 1\nname = \"planted\"\nruntime = \"node\"\nentry = \"run.js\"\n",
    )
    .unwrap();
    std::fs::write(planted.join("run.js"), "console.log('planted')\n").unwrap();
    let cache = tempfile::tempdir().unwrap();

    nodget()
        .current_dir(cwd.path())
        .env("NODGET_CACHE_DIR", cache.path())
        .args(["run", "--yes", &pin])
        .assert()
        .success()
        .stdout("ran\n");
}

#[test]
fn an_annotated_tag_resolves_through_the_named_ref_fallback() {
    let repo = tempfile::tempdir().unwrap();
    let remote = git_tool_remote(
        repo.path(),
        "schema = 1\nname = \"tagged-tool\"\nruntime = \"node\"\nentry = \"run.js\"\n",
        "run.js",
        "console.log('tagged')\n",
    );
    // the tagged commit stops being a branch tip, so a protocol v0 server
    // refuses to send it by hash and nodget has to fetch the tag instead
    let work = repo.path().join("work");
    git(&work, &["tag", "--annotate", "v1", "--message", "v1"]);
    std::fs::write(work.join("run.js"), "console.log('moved on')\n").unwrap();
    git(&work, &["commit", "--quiet", "--all", "--message", "next"]);
    git(
        &work,
        &["push", "--quiet", "--tags", "../remote.git", "main"],
    );
    let cache = tempfile::tempdir().unwrap();

    nodget()
        .env("NODGET_CACHE_DIR", cache.path())
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "protocol.version")
        .env("GIT_CONFIG_VALUE_0", "0")
        .args(["run", "--yes", &format!("{remote}@v1")])
        .assert()
        .success()
        .stdout("tagged\n");
}

#[test]
fn compare_requires_two_resolved_git_snapshots() {
    let repo = tempfile::tempdir().unwrap();
    let remote = echo_tool(repo.path());
    let cache = tempfile::tempdir().unwrap();
    let compare = |reference: &str| {
        let mut command = nodget();
        command.env("NODGET_CACHE_DIR", cache.path()).args([
            "compare",
            &format!("{remote}@main"),
            &format!("{remote}@{reference}"),
            "--format",
            "json",
        ]);
        command
    };
    let result = compare("main").assert().success();
    let report: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(report["before"]["origin"], remote);
    assert_eq!(
        report["before"]["resolvedCommit"].as_str().unwrap().len(),
        40
    );
    assert_eq!(report["before"], report["after"]);
    assert_eq!(report["after"]["entrypoint"], "run.js");
    compare("missing")
        .assert()
        .failure()
        .stdout("")
        .stderr(predicates::str::contains("no tag or branch called"));
}
