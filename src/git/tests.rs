use std::{fs, path::Path, process::Command};

use super::{
    checkout_source, is_commit_dir_name, snapshot_marker_path, sweep_abandoned_work,
    validate_ref_name, validate_remote,
};
use crate::{cache::CachePaths, source::Source};

#[test]
fn recognizes_full_commit_dir_names() {
    assert!(is_commit_dir_name(&"a".repeat(40)));
    assert!(!is_commit_dir_name("abc123"));
    assert!(!is_commit_dir_name(&"z".repeat(40)));
}

#[test]
fn validates_ref_names_like_git_check_ref_format() {
    for valid in ["main", "v1.2.3", "refs/tags/v1", "feature/x", "HEAD"] {
        assert!(validate_ref_name(valid).is_ok(), "{valid}");
    }
    for invalid in [
        "", "@", "-x", "/main", "main/", "a..b", "a//b", "x@{1}", "a b", "a~1", "a^", "a:b", "a?",
        "a*", "a[", "a\\b", ".hidden", "x/.y", "x.lock", "main.",
    ] {
        assert!(validate_ref_name(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn rejects_remote_helpers_that_can_execute_during_resolution() {
    assert!(validate_remote("ext::sh -c exploit.git").is_err());
    assert!(validate_remote("custom://example.test/tool.git").is_err());
    assert!(validate_remote("https://example.test/tool.git").is_ok());
    assert!(validate_remote("git@example.test:owner/tool.git").is_ok());
}

/// The same number after another checkout means nothing was fetched again.
#[cfg(unix)]
fn folder_number(checkout: &super::GitCheckout) -> u64 {
    std::os::unix::fs::MetadataExt::ino(&fs::metadata(&checkout.dir).unwrap())
}

#[test]
#[cfg(unix)]
fn resolves_named_refs_and_reuses_commit_cache() {
    let fixture = GitFixture::new();
    let cache = tempfile::tempdir().unwrap();
    let paths = CachePaths::from_root_for_tests(cache.path());
    let source = Source::parse(&format!("{}@main", fixture.remote_url)).unwrap();

    let first = checkout_source(&paths, &source).unwrap();
    let fetched = folder_number(&first);
    let second = checkout_source(&paths, &source).unwrap();

    assert_eq!(first.commit, fixture.first_commit);
    assert_eq!(second.commit, first.commit);
    assert_eq!(folder_number(&second), fetched);
    assert_eq!(
        fs::read_to_string(second.dir.join("index.js")).unwrap(),
        "v1\n"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn sweeps_only_work_whose_owner_exited_and_old_stale_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    let commit = "a".repeat(40);
    let now = crate::cache::unix_now();
    let keep = [
        // a live fetch whose directory mtime never moved
        format!(".fetch-{}-live", std::process::id()),
        // an older nodget's work dir with no owner in its name
        ".fetch-oldfmt".to_string(),
        // moved aside just now, though the rename kept an old mtime
        format!(".stale-{commit}-1-{now}"),
    ];
    let sweep = [
        format!(".fetch-{dead}-gone"),
        format!(".stale-{commit}-1-{}", now - 2 * 60 * 60),
    ];
    for name in keep.iter().chain(&sweep) {
        fs::create_dir(temp.path().join(name)).unwrap();
    }

    sweep_abandoned_work(temp.path());

    let mut left: Vec<_> = fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    let mut expected = keep.to_vec();
    expected.sort();
    assert_eq!(left, expected);
}

#[test]
#[cfg(unix)]
fn refreshes_a_moved_named_ref_without_losing_the_old_snapshot() {
    let mut fixture = GitFixture::new();
    let cache = tempfile::tempdir().unwrap();
    let paths = CachePaths::from_root_for_tests(cache.path());
    let source = Source::parse(&format!("{}@main", fixture.remote_url)).unwrap();
    let first = checkout_source(&paths, &source).unwrap();
    let fetched = folder_number(&first);

    let second_commit = fixture.push_change("v2\n");
    let second = checkout_source(&paths, &source).unwrap();
    let pinned = Source::parse(&format!("{}#{}", fixture.remote_url, first.commit)).unwrap();
    let old = checkout_source(&paths, &pinned).unwrap();

    assert_eq!(second.commit, second_commit);
    assert_ne!(second.commit, first.commit);
    assert_eq!(
        fs::read_to_string(second.dir.join("index.js")).unwrap(),
        "v2\n"
    );
    assert_eq!(folder_number(&old), fetched);
    assert_eq!(
        fs::read_to_string(old.dir.join("index.js")).unwrap(),
        "v1\n"
    );
}

#[test]
#[cfg(unix)]
fn replaces_an_incomplete_or_corrupt_snapshot_instead_of_blessing_it() {
    let fixture = GitFixture::new();
    let cache = tempfile::tempdir().unwrap();
    let paths = CachePaths::from_root_for_tests(cache.path());
    let source =
        Source::parse(&format!("{}#{}", fixture.remote_url, fixture.first_commit)).unwrap();
    let first = checkout_source(&paths, &source).unwrap();
    let remote_dir = first.dir.parent().unwrap();

    fs::remove_file(snapshot_marker_path(remote_dir, &first.commit)).unwrap();
    fs::write(first.dir.join("index.js"), "tampered\n").unwrap();

    let repaired = checkout_source(&paths, &source).unwrap();

    assert_eq!(
        fs::read_to_string(repaired.dir.join("index.js")).unwrap(),
        "v1\n"
    );
}

#[test]
#[cfg(unix)]
fn refs_that_only_share_a_tail_cannot_hijack_a_named_ref() {
    let mut fixture = GitFixture::new();
    let cache = tempfile::tempdir().unwrap();
    let paths = CachePaths::from_root_for_tests(cache.path());
    let main = fixture.first_commit.clone();
    let other = fixture.push_change("hijacked\n");
    git(
        &fixture.work,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("+{main}:refs/heads/main"),
        ],
    );
    for refspec in ["refs/heads/x/main", "refs/tags/x/main", "refs/heads/x/HEAD"] {
        git(
            &fixture.work,
            &["push", "--quiet", "origin", &format!("{other}:{refspec}")],
        );
    }

    let named = Source::parse(&format!("{}@main", fixture.remote_url)).unwrap();
    let head = Source::parse(&fixture.remote_url).unwrap();

    assert_eq!(checkout_source(&paths, &named).unwrap().commit, main);
    assert_eq!(checkout_source(&paths, &head).unwrap().commit, main);
}

#[test]
#[cfg(unix)]
fn a_name_that_is_both_a_tag_and_a_branch_is_refused() {
    let fixture = GitFixture::new();
    let cache = tempfile::tempdir().unwrap();
    let paths = CachePaths::from_root_for_tests(cache.path());
    let commit = &fixture.first_commit;
    git(
        &fixture.work,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("{commit}:refs/heads/v1"),
        ],
    );
    git(
        &fixture.work,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("{commit}:refs/tags/v1"),
        ],
    );

    let ambiguous = Source::parse(&format!("{}@v1", fixture.remote_url)).unwrap();
    let exact = Source::parse(&format!("{}@refs/tags/v1", fixture.remote_url)).unwrap();

    let error = checkout_source(&paths, &ambiguous).unwrap_err().to_string();
    assert!(error.contains("both a tag and a branch"), "{error}");
    assert_eq!(checkout_source(&paths, &exact).unwrap().commit, *commit);
}

struct GitFixture {
    _temp: tempfile::TempDir,
    work: std::path::PathBuf,
    remote: std::path::PathBuf,
    remote_url: String,
    first_commit: String,
}

impl GitFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let work = temp.path().join("work");
        let remote = temp.path().join("remote.git");

        git(
            temp.path(),
            &["init", "--quiet", "--initial-branch=main", path(&work)],
        );
        fs::write(
            work.join("nodget.toml"),
            "schema = 1\nname = \"fixture\"\nruntime = \"node\"\nentry = \"index.js\"\n",
        )
        .unwrap();
        fs::write(work.join("index.js"), "v1\n").unwrap();
        git(&work, &["add", "."]);
        git(
            &work,
            &[
                "-c",
                "user.name=Nodget Tests",
                "-c",
                "user.email=nodget@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "initial",
            ],
        );
        let first_commit = git_output(&work, &["rev-parse", "HEAD"]);
        git(
            temp.path(),
            &["clone", "--quiet", "--bare", path(&work), path(&remote)],
        );
        git(&work, &["remote", "add", "origin", path(&remote)]);

        Self {
            remote_url: format!("file://{}", remote.display()),
            _temp: temp,
            work,
            remote,
            first_commit,
        }
    }

    fn push_change(&mut self, contents: &str) -> String {
        fs::write(self.work.join("index.js"), contents).unwrap();
        git(&self.work, &["add", "index.js"]);
        git(
            &self.work,
            &[
                "-c",
                "user.name=Nodget Tests",
                "-c",
                "user.email=nodget@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "update",
            ],
        );
        git(&self.work, &["push", "--quiet", "origin", "main"]);
        let commit = git_output(&self.work, &["rev-parse", "HEAD"]);
        assert!(self.remote.exists());
        commit
    }
}

fn path(path: &Path) -> &str {
    path.to_str().expect("temporary test paths are UTF-8")
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_output(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}
