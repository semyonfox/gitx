use predicates::prelude::*;

mod common;
use common::*;

#[test]
fn cache_list_uses_nodget_cache_dir() {
    let cache_dir = tempfile::tempdir().unwrap();
    let mut command = nodget();

    command
        .env("NODGET_CACHE_DIR", cache_dir.path())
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
    let mut command = nodget();

    command
        .env("NODGET_CACHE_DIR", cache.path())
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
    let mut command = nodget();

    command
        .env("NODGET_CACHE_DIR", cache.path())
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
fn cache_clear_rejects_the_current_directory() {
    let temp = tempfile::tempdir().unwrap();
    let sentinel = temp.path().join("sentinel");
    std::fs::write(&sentinel, "keep me").unwrap();
    let mut command = nodget();

    command
        .current_dir(temp.path())
        .env("NODGET_CACHE_DIR", temp.path())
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
    let mut command = nodget();

    command
        .env("NODGET_CACHE_DIR", temp.path())
        .args(["cache", "clear"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("valid Nodget marker"));

    assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "keep me");
}

#[test]
fn cache_clear_removes_a_marked_nodget_cache() {
    let temp = tempfile::tempdir().unwrap();
    mark_cache(temp.path());
    let mut command = nodget();

    command
        .env("NODGET_CACHE_DIR", temp.path())
        .args(["cache", "clear"])
        .assert()
        .success();

    assert!(!temp.path().exists());
}
