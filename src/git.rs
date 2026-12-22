use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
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

pub fn checkout_source(paths: &CachePaths, source: &Source) -> Result<GitCheckout> {
    report::step("Resolving a Git source");
    let remote = source
        .resolved_remote()
        .ok_or_else(|| GitxError::Message(format!("`{}` is not a git source", source.raw())))?;
    validate_remote(remote)?;

    if !toolchain::exists_on_path("git") {
        return Err(GitxError::MissingToolchain("git".to_string()));
    }

    let name = match source.reference() {
        Some(RefSpec::Commit(commit)) => return checkout_commit(paths, remote, commit, None),
        Some(RefSpec::Named(name)) => name.as_str(),
        None => "HEAD",
    };
    // ls-remote reads the config of any repo around its cwd, so run it
    // somewhere gitx owns
    let remote_dir = paths.git_remote_dir(remote);
    paths.ensure_managed_dir(&remote_dir)?;
    let resolved = resolve_ref(&remote_dir, remote, name)?;
    checkout_commit(
        paths,
        remote,
        &resolved.commit,
        Some((name, &resolved.refname)),
    )
}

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
fn resolve_ref(dir: &Path, remote: &str, name: &str) -> Result<ResolvedRef> {
    validate_ref_name(name)?;
    let candidates = exact_ref_candidates(name);
    let mut args = vec!["ls-remote", "--", remote];
    args.extend(candidates.iter().map(String::as_str));
    let output = run_git(dir, &args, &format!("resolving `{name}` on {remote}"))?;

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
    let requested_ref = named_ref.map(|(name, _)| name);
    let commit = commit.to_ascii_lowercase();

    // the commit becomes a cache path, so check it even when git produced it
    if !is_commit_dir_name(&commit) {
        return Err(GitxError::Message(format!(
            "`{commit}` is not a full commit hash; expected 40 hex characters"
        )));
    }

    let remote_dir = paths.git_remote_dir(remote);
    let cache_hit = if snapshot_is_valid(&remote_dir, remote, &commit) {
        true
    } else {
        paths.ensure_managed_dir(&remote_dir)?;
        let work = fetch_snapshot(
            &remote_dir,
            remote,
            &commit,
            named_ref.map(|(_, name)| name),
        )?;
        publish_snapshot(&remote_dir, remote, &commit, requested_ref, work)?
    };
    if cache_hit {
        report::step("Using a cached Git snapshot");
    }

    Ok(GitCheckout {
        remote: remote.to_string(),
        requested_ref: requested_ref.map(str::to_string),
        dir: remote_dir.join(&commit),
        commit,
        cache_hit,
    })
}

fn fetch_snapshot(
    remote_dir: &Path,
    remote: &str,
    commit: &str,
    fetch_ref: Option<&str>,
) -> Result<tempfile::TempDir> {
    sweep_abandoned_work(remote_dir);
    report::step("Fetching a pinned Git snapshot");

    let work = tempfile::Builder::new()
        .prefix(&work_prefix())
        .tempdir_in(remote_dir)
        .map_err(|source| GitxError::Io {
            context: format!("creating fetch workspace in {}", remote_dir.display()),
            source,
        })?;
    fetch_into(work.path(), remote, commit, fetch_ref)?;
    remove_dir(&work.path().join(".git"))?;
    Ok(work)
}

/// Work names carry their owner's PID for the sweep.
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

/// Returns true if another process published the snapshot while we fetched.
fn publish_snapshot(
    remote_dir: &Path,
    remote: &str,
    commit: &str,
    requested_ref: Option<&str>,
    work: tempfile::TempDir,
) -> Result<bool> {
    // keep the lock file so waiting processes always lock the same file
    let lock_path = remote_dir.join(format!(".{commit}.lock"));
    let _lock = fs::File::create_new(&lock_path)
        .or_else(|error| {
            if error.kind() == ErrorKind::AlreadyExists
                && fs::symlink_metadata(&lock_path)?.is_file()
            {
                fs::OpenOptions::new().write(true).open(&lock_path)
            } else {
                Err(error)
            }
        })
        .and_then(|file| {
            file.lock()?;
            Ok(file)
        })
        .map_err(|source| GitxError::Io {
            context: format!("locking snapshot {}", lock_path.display()),
            source,
        })?;

    if snapshot_is_valid(remote_dir, remote, commit) {
        return Ok(true);
    }

    let final_dir = remote_dir.join(commit);
    if fs::symlink_metadata(&final_dir).is_ok() {
        // a running tool may still need the old snapshot, so leave it for the sweep
        let stale = remote_dir.join(format!(
            "{STALE_PREFIX}{commit}-{}-{}",
            std::process::id(),
            unix_now()
        ));
        fs::rename(&final_dir, &stale).map_err(|source| GitxError::Io {
            context: format!("moving aside stale snapshot {}", final_dir.display()),
            source,
        })?;
    }

    // marker first, then one atomic rename, so a visible dir is complete
    write_snapshot_record(
        remote_dir,
        &SnapshotRecord {
            remote: remote.to_string(),
            commit: commit.to_string(),
            requested_ref: requested_ref.map(str::to_string),
            fetched_at: unix_now(),
        },
    )?;

    fs::rename(work.path(), &final_dir).map_err(|source| GitxError::Io {
        context: format!("moving snapshot into {}", final_dir.display()),
        source,
    })?;
    let _ = work.keep();
    Ok(false)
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

fn fetch_into(work: &Path, remote: &str, commit: &str, fetch_ref: Option<&str>) -> Result<()> {
    // an empty template keeps the user's template hooks out of the untrusted checkout
    run_git(
        work,
        &["init", "--quiet", "--template="],
        "initializing fetch workspace",
    )?;

    // fetching from the URL directly saves configuring a named remote, and a
    // throwaway workspace has no use for git's automatic maintenance
    let by_commit = run_git(
        work,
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
            work,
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
            work,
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
        work,
        &["checkout", "--quiet", "--detach", commit],
        "checking out fetched commit",
        &isolated_config,
    )?;

    Ok(())
}

fn snapshot_is_valid(remote_dir: &Path, remote: &str, commit: &str) -> bool {
    // read the marker first, so a new marker cannot validate a directory already moved aside
    read_snapshot_record(remote_dir, commit)
        .is_some_and(|record| record.remote == remote && record.commit == commit)
        && fs::symlink_metadata(remote_dir.join(commit)).is_ok_and(|metadata| metadata.is_dir())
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

fn run_git(dir: &Path, args: &[&str], context: &str) -> Result<String> {
    run_git_command(dir, args, context, None)
}

fn run_git_isolated(
    dir: &Path,
    args: &[&str],
    context: &str,
    empty_global_config: &Path,
) -> Result<String> {
    run_git_command(dir, args, context, Some(empty_global_config))
}

fn run_git_command(
    dir: &Path,
    args: &[&str],
    context: &str,
    empty_global_config: Option<&Path>,
) -> Result<String> {
    let mut command = toolchain::command("git")?;
    command
        .current_dir(dir)
        .env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap_or(dir))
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
mod tests;
