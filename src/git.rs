use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    cache::{CachePaths, unix_now},
    error::{GitxError, Result},
    report,
    source::{RefSpec, Source},
    toolchain,
};

#[derive(Debug, Clone)]
pub struct GitCheckout {
    pub remote: String,
    pub requested_ref: Option<String>,
    pub commit: String,
    pub dir: PathBuf,
    pub cache_hit: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotRecord {
    remote: String,
    commit: String,
    requested_ref: Option<String>,
    fetched_at: u64,
}

/// Resolve a git source to an exact commit and materialize a pinned snapshot
/// of that commit in the GitX cache.
pub fn checkout_source(paths: &CachePaths, source: &Source) -> Result<GitCheckout> {
    report::step("Resolving a Git source");
    let remote = source
        .resolved_remote()
        .ok_or_else(|| GitxError::Message(format!("`{}` is not a git source", source.raw())))?;
    validate_remote(remote)?;

    if !toolchain::exists_on_path("git") {
        return Err(GitxError::MissingToolchain("git".to_string()));
    }

    match source.reference() {
        Some(RefSpec::Commit(commit)) => checkout_commit(paths, remote, commit, None),
        Some(RefSpec::Named(name)) => {
            let resolved = resolve_ref(remote, name)?;
            checkout_commit(
                paths,
                remote,
                &resolved.commit,
                Some((name, &resolved.refname)),
            )
        }
        None => {
            let resolved = resolve_ref(remote, "HEAD")?;
            checkout_commit(
                paths,
                remote,
                &resolved.commit,
                Some(("HEAD", &resolved.refname)),
            )
        }
    }
}

/// A user-supplied ref name resolved to one exact refname on the remote.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedRef {
    refname: String,
    commit: String,
}

/// Resolve a named ref to a full commit hash with `git ls-remote`.
///
/// `ls-remote` patterns match on the refname tail, so `main` also matches
/// `refs/heads/x/main` or `refs/tags/x/main`. Only exact refnames are kept:
/// `HEAD` for `HEAD`, the name itself when it starts with `refs/`, otherwise a
/// tag (peeled when annotated) or a branch. A name that is both a tag and a
/// branch is refused rather than guessed.
fn resolve_ref(remote: &str, name: &str) -> Result<ResolvedRef> {
    validate_ref_name(name)?;
    let candidates = exact_ref_candidates(name);
    let mut args = vec!["ls-remote", "--", remote];
    args.extend(candidates.iter().map(String::as_str));
    let output = run_git(None, &args, &format!("resolving `{name}` on {remote}"))?;

    let advertised: Vec<(&str, &str)> = output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?, parts.next()?))
        })
        .collect();
    let lookup = |refname: &str| {
        advertised
            .iter()
            .find(|(_, advertised)| *advertised == refname)
            .map(|(sha, _)| (*sha).to_string())
    };
    // an annotated tag advertises the tag object and then the peeled commit
    let peeled = |refname: &str| lookup(&format!("{refname}^{{}}")).or_else(|| lookup(refname));

    let found = if name == "HEAD" || name.starts_with("refs/") {
        peeled(name).map(|commit| (name.to_string(), commit))
    } else {
        let tag = format!("refs/tags/{name}");
        let branch = format!("refs/heads/{name}");
        match (peeled(&tag), lookup(&branch)) {
            (Some(_), Some(_)) => {
                return Err(GitxError::Message(format!(
                    "`{name}` is both a tag and a branch on {remote}; use `refs/tags/{name}` or `refs/heads/{name}`"
                )));
            }
            (Some(commit), None) => Some((tag, commit)),
            (None, Some(commit)) => Some((branch, commit)),
            (None, None) => None,
        }
    };

    let (refname, commit) = found
        .ok_or_else(|| GitxError::Message(format!("remote {remote} has no ref named `{name}`")))?;
    Ok(ResolvedRef { refname, commit })
}

fn exact_ref_candidates(name: &str) -> Vec<String> {
    if name == "HEAD" {
        vec![name.to_string()]
    } else if name.starts_with("refs/") {
        vec![name.to_string(), format!("{name}^{{}}")]
    } else {
        vec![
            format!("refs/tags/{name}"),
            format!("refs/tags/{name}^{{}}"),
            format!("refs/heads/{name}"),
        ]
    }
}

fn checkout_commit(
    paths: &CachePaths,
    remote: &str,
    commit: &str,
    named_ref: Option<(&str, &str)>,
) -> Result<GitCheckout> {
    // the name the user asked for, and the exact refname it resolved to
    let requested_ref = named_ref.map(|(name, _)| name);
    let commit = commit.to_ascii_lowercase();

    // the commit becomes a cache path, so check it even when git produced it
    if !is_commit_dir_name(&commit) {
        return Err(GitxError::Message(format!(
            "`{commit}` is not a full commit hash; expected 40 hex characters"
        )));
    }

    let remote_dir = paths.git_remote_dir(remote);
    let final_dir = remote_dir.join(&commit);

    if is_real_dir(&final_dir) && snapshot_is_valid(&remote_dir, remote, &commit) {
        report::step("Using a cached Git snapshot");
        return Ok(GitCheckout {
            remote: remote.to_string(),
            requested_ref: requested_ref.map(str::to_string),
            commit,
            dir: final_dir,
            cache_hit: true,
        });
    }

    paths.ensure_managed_dir(&remote_dir)?;
    sweep_abandoned_work(&remote_dir);
    report::step("Fetching a pinned Git snapshot");

    let work = tempfile::Builder::new()
        .prefix(&work_prefix())
        .tempdir_in(&remote_dir)
        .map_err(|source| GitxError::Io {
            context: format!("creating fetch workspace in {}", remote_dir.display()),
            source,
        })?;
    fetch_into(
        work.path(),
        remote,
        &commit,
        named_ref.map(|(_, refname)| refname),
    )?;
    remove_dir(&work.path().join(".git"))?;

    publish_snapshot(&remote_dir, remote, &commit, requested_ref, work)?;

    Ok(GitCheckout {
        remote: remote.to_string(),
        requested_ref: requested_ref.map(str::to_string),
        commit,
        dir: final_dir,
        cache_hit: false,
    })
}

/// Work dirs, marker temp files and stale snapshots all start with one of
/// these, so a crashed run leaves nothing the sweep cannot recognise. Work
/// names carry the owning pid as `.fetch-<pid>-<random>` and stale names the
/// time they were moved aside as `.stale-<commit>-<pid>-<unix time>`.
const WORK_PREFIX: &str = ".fetch-";
const STALE_PREFIX: &str = ".stale-";
/// A stale snapshot may still be running a tool when it is moved aside.
const STALE_AFTER: Duration = Duration::from_secs(60 * 60);
/// Without a way to tell whether the owner is alive, wait this long. A
/// directory's mtime does not move while git fetches into it, so age alone
/// says little about a live fetch.
const UNOWNED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

fn work_prefix() -> String {
    format!("{WORK_PREFIX}{}-", std::process::id())
}

/// Publish a fetched snapshot. The marker goes down first and the directory
/// appears by one atomic rename, so a visible snapshot dir is always complete
/// and nothing ever deletes a directory another process is publishing.
fn publish_snapshot(
    remote_dir: &Path,
    remote: &str,
    commit: &str,
    requested_ref: Option<&str>,
    work: tempfile::TempDir,
) -> Result<()> {
    let final_dir = remote_dir.join(commit);
    if fs::symlink_metadata(&final_dir).is_ok() && !snapshot_is_valid(remote_dir, remote, commit) {
        // left behind without a valid marker, possibly still in use, so move
        // it aside for the sweep rather than deleting it under someone
        let stale = remote_dir.join(format!(
            "{STALE_PREFIX}{commit}-{}-{}",
            std::process::id(),
            unix_now()
        ));
        match fs::rename(&final_dir, &stale) {
            Ok(()) => {}
            // another process moved it aside first
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(GitxError::Io {
                    context: format!("moving aside stale snapshot {}", final_dir.display()),
                    source,
                });
            }
        }
    }

    write_snapshot_record(
        remote_dir,
        &SnapshotRecord {
            remote: remote.to_string(),
            commit: commit.to_string(),
            requested_ref: requested_ref.map(str::to_string),
            fetched_at: unix_now(),
        },
    )?;

    match fs::rename(work.path(), &final_dir) {
        Ok(()) => {
            // the directory now lives at final_dir, so there is nothing to clean up
            let _ = work.keep();
            Ok(())
        }
        // another process published the same commit first
        Err(_) if is_real_dir(&final_dir) && snapshot_is_valid(remote_dir, remote, commit) => {
            Ok(())
        }
        Err(source) => Err(GitxError::Io {
            context: format!("moving snapshot into {}", final_dir.display()),
            source,
        }),
    }
}

fn write_snapshot_record(remote_dir: &Path, record: &SnapshotRecord) -> Result<()> {
    let marker = snapshot_marker_path(remote_dir, &record.commit);
    let body = serde_json::to_vec_pretty(record).map_err(|source| GitxError::Json {
        context: format!("encoding snapshot record {}", marker.display()),
        source,
    })?;
    let mut temp = tempfile::Builder::new()
        .prefix(&work_prefix())
        .tempfile_in(remote_dir)
        .map_err(|source| GitxError::Io {
            context: format!("creating snapshot record in {}", remote_dir.display()),
            source,
        })?;
    temp.write_all(&body).map_err(|source| GitxError::Io {
        context: format!("writing snapshot record {}", marker.display()),
        source,
    })?;
    temp.persist(&marker).map_err(|error| GitxError::Io {
        context: format!("writing snapshot record {}", marker.display()),
        source: error.error,
    })?;
    Ok(())
}

/// Best effort: remove work dirs whose owner has exited and stale snapshots
/// moved aside long enough ago that nothing should still run from them.
fn sweep_abandoned_work(remote_dir: &Path) {
    let Ok(entries) = fs::read_dir(remote_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !is_abandoned(name, &metadata) {
            continue;
        }
        let _ = if metadata.is_dir() {
            fs::remove_dir_all(entry.path())
        } else {
            fs::remove_file(entry.path())
        };
    }
}

fn is_abandoned(name: &str, metadata: &fs::Metadata) -> bool {
    let older_than = |limit: Duration| {
        metadata
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > limit)
    };
    if let Some(rest) = name.strip_prefix(WORK_PREFIX) {
        let owner = rest
            .split_once('-')
            .and_then(|(pid, _)| pid.parse::<u32>().ok());
        return match owner {
            Some(pid) if cfg!(target_os = "linux") => !process_is_alive(pid),
            _ => older_than(UNOWNED_AFTER),
        };
    }
    if let Some(rest) = name.strip_prefix(STALE_PREFIX) {
        // a rename keeps the old mtime, so trust the time in the name
        return match rest
            .rsplit_once('-')
            .and_then(|(_, at)| at.parse::<u64>().ok())
        {
            Some(moved_at) => unix_now().saturating_sub(moved_at) > STALE_AFTER.as_secs(),
            None => older_than(UNOWNED_AFTER),
        };
    }
    false
}

/// A pid that has been reused only makes the sweep keep a directory longer.
fn process_is_alive(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Fetch a single commit into a fresh workspace and check it out,
/// mirroring how CI checkouts pin exact commits.
fn fetch_into(work: &Path, remote: &str, commit: &str, fetch_ref: Option<&str>) -> Result<()> {
    run_git(
        Some(work),
        &["init", "--quiet"],
        "initializing fetch workspace",
    )?;

    // fetching from the URL directly saves configuring a named remote, and a
    // throwaway workspace has no use for git's automatic maintenance
    let by_commit = run_git(
        Some(work),
        &[
            "fetch",
            "--quiet",
            "--no-auto-gc",
            "--depth",
            "1",
            "--",
            remote,
            commit,
        ],
        &format!("fetching commit {commit} from {remote}"),
    );

    if let Err(fetch_error) = by_commit {
        // some servers refuse direct commit fetches; fall back to the named
        // ref and verify it still points at the commit we resolved
        let Some(name) = fetch_ref else {
            return Err(fetch_error);
        };

        run_git(
            Some(work),
            &[
                "fetch",
                "--quiet",
                "--no-auto-gc",
                "--depth",
                "1",
                "--",
                remote,
                name,
            ],
            &format!("fetching ref `{name}` from {remote}"),
        )?;
        // an annotated tag fetches the tag object, so peel it to its commit
        let fetched = run_git(
            Some(work),
            &["rev-parse", "FETCH_HEAD^{commit}"],
            "reading FETCH_HEAD",
        )?
        .trim()
        .to_string();
        if fetched != commit {
            return Err(GitxError::Message(format!(
                "remote ref `{name}` moved while fetching: expected {commit}, got {fetched}"
            )));
        }
    }

    let isolated_config = work.join(".git").join("gitx-empty-global-config");
    fs::write(&isolated_config, []).map_err(|source| GitxError::Io {
        context: format!(
            "creating isolated checkout config {}",
            isolated_config.display()
        ),
        source,
    })?;
    // checking out the hash itself pins HEAD to it, so there is nothing
    // left to read back
    run_git_isolated(
        Some(work),
        &["checkout", "--quiet", "--detach", commit],
        "checking out fetched commit",
        &isolated_config,
    )?;

    Ok(())
}

fn snapshot_is_valid(remote_dir: &Path, remote: &str, commit: &str) -> bool {
    read_snapshot_record(remote_dir, commit)
        .is_some_and(|record| record.remote == remote && record.commit == commit)
}

pub(crate) fn snapshot_identity(remote_dir: &Path, commit: &str) -> Option<(String, String)> {
    let record = read_snapshot_record(remote_dir, commit)?;
    (record.commit == commit).then_some((record.remote, record.commit))
}

fn read_snapshot_record(remote_dir: &Path, commit: &str) -> Option<SnapshotRecord> {
    let marker = snapshot_marker_path(remote_dir, commit);
    let body = fs::read_to_string(marker).ok()?;
    serde_json::from_str(&body).ok()
}

pub fn is_commit_dir_name(name: &str) -> bool {
    name.len() == 40 && name.chars().all(|character| character.is_ascii_hexdigit())
}

pub fn snapshot_marker_path(remote_dir: &Path, commit: &str) -> PathBuf {
    remote_dir.join(format!("{commit}.complete"))
}

fn remove_dir(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }

    fs::remove_dir_all(path).map_err(|source| GitxError::Io {
        context: format!("removing {}", path.display()),
        source,
    })
}

fn validate_remote(remote: &str) -> Result<()> {
    let supported_transport = ["https://", "http://", "ssh://", "git://", "file://"]
        .iter()
        .any(|prefix| remote.starts_with(prefix))
        || remote.starts_with("git@")
        || (!remote.contains("://") && !remote.contains("::") && remote.ends_with(".git"));

    if remote.is_empty()
        || remote.starts_with('-')
        || remote.chars().any(char::is_control)
        || !supported_transport
    {
        return Err(GitxError::Message(format!(
            "invalid or unsupported git remote `{remote}`; expected HTTPS, HTTP, SSH, git, file, git@host:path, or a local .git path"
        )));
    }
    Ok(())
}

/// The rules of `git check-ref-format --allow-onelevel`, checked here so
/// resolving a ref does not spawn git just to validate it, plus a ban on a
/// leading `-` so a ref can never read as an option.
fn validate_ref_name(name: &str) -> Result<()> {
    let invalid = name.is_empty()
        || name == "@"
        || name.starts_with(['-', '/'])
        || name.ends_with(['/', '.'])
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.chars().any(|character| {
            character.is_ascii_control()
                || matches!(character, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
        || name
            .split('/')
            .any(|component| component.starts_with('.') || component.ends_with(".lock"));
    if invalid {
        return Err(GitxError::Message(format!("invalid git ref `{name}`")));
    }
    Ok(())
}

fn run_git(dir: Option<&Path>, args: &[&str], context: &str) -> Result<String> {
    run_git_command(dir, args, context, None)
}

fn run_git_isolated(
    dir: Option<&Path>,
    args: &[&str],
    context: &str,
    empty_global_config: &Path,
) -> Result<String> {
    run_git_command(dir, args, context, Some(empty_global_config))
}

fn run_git_command(
    dir: Option<&Path>,
    args: &[&str],
    context: &str,
    empty_global_config: Option<&Path>,
) -> Result<String> {
    let mut command = Command::new("git");
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES");
    if let Some(config) = empty_global_config {
        command
            .env("GIT_CONFIG_GLOBAL", config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS");
    }

    let activity = report::activity(git_activity_label(args));
    let output = command.output().map_err(|source| GitxError::Io {
        context: format!("running git while {context}"),
        source,
    })?;
    activity.finish_quietly();

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(GitxError::Git {
            context: context.to_string(),
            stderr: if stderr.is_empty() {
                format!("exited with {}", output.status)
            } else {
                stderr
            },
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn git_activity_label(args: &[&str]) -> &'static str {
    match args.first().copied() {
        Some("ls-remote") => "Resolving remote Git ref",
        Some("fetch") => "Fetching Git snapshot",
        Some("checkout") => "Checking out Git snapshot",
        Some("init") => "Preparing Git workspace",
        _ => "Checking Git snapshot",
    }
}

#[cfg(test)]
mod tests {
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
            "", "@", "-x", "/main", "main/", "a..b", "a//b", "x@{1}", "a b", "a~1", "a^", "a:b",
            "a?", "a*", "a[", "a\\b", ".hidden", "x/.y", "x.lock", "main.",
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

    #[test]
    #[cfg(unix)]
    fn resolves_named_refs_and_reuses_commit_cache() {
        let fixture = GitFixture::new();
        let cache = tempfile::tempdir().unwrap();
        let paths = CachePaths::from_root_for_tests(cache.path());
        let source = Source::parse(&format!("{}@main", fixture.remote_url)).unwrap();

        let first = checkout_source(&paths, &source).unwrap();
        let second = checkout_source(&paths, &source).unwrap();

        assert_eq!(first.commit, fixture.first_commit);
        assert!(!first.cache_hit);
        assert_eq!(second.commit, first.commit);
        assert!(second.cache_hit);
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
            // an older gitx's work dir with no owner in its name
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
        assert!(old.cache_hit);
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

        assert!(!repaired.cache_hit);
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
                work.join("gitx.toml"),
                "schema = 1\nname = \"fixture\"\nruntime = \"node\"\nentry = \"index.js\"\n",
            )
            .unwrap();
            fs::write(work.join("index.js"), "v1\n").unwrap();
            git(&work, &["add", "."]);
            git(
                &work,
                &[
                    "-c",
                    "user.name=GitX Tests",
                    "-c",
                    "user.email=gitx@example.invalid",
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
                    "user.name=GitX Tests",
                    "-c",
                    "user.email=gitx@example.invalid",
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
}
