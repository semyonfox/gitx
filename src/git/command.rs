//! Starting `git`, and what its failures mean.

use std::path::Path;

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    report, toolchain,
};

pub fn run_git(dir: &Path, args: &[&str], context: &str) -> Result<String> {
    run_git_command(dir, args, context, None)
}

pub fn run_git_isolated(
    dir: &Path,
    args: &[&str],
    context: &str,
    empty_global_config: &Path,
) -> Result<String> {
    run_git_command(dir, args, context, Some(empty_global_config))
}

/// The two failures that call for different next steps.
fn known_failure(stderr: &str) -> Option<Stop> {
    let says = |words: &[&str]| words.iter().any(|word| stderr.contains(word));
    // a server that hides private repositories asks who you are instead
    if says(&[
        "epository not found",
        "could not read Username",
        "returned error: 404",
        "' not found",
        "does not appear to be a git repository",
    ]) {
        return Some(Stop::new(
            StopCode::NotFound,
            "there is no such repository, or it is private and git is not signed in to it",
        ));
    }
    if says(&["not our ref"]) {
        return Some(Stop::new(
            StopCode::NotFound,
            "the repository has no such commit",
        ));
    }
    says(&[
        "returned error: 429",
        "returned error: 5",
        "Could not resolve host",
        "Failed to connect",
        "Could not connect",
        "timed out",
        "unreachable",
    ])
    .then(|| {
        Stop::new(
            StopCode::SourceUnreachable,
            "git could not reach the server",
        )
    })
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
        // its messages are read below
        .env("LC_ALL", "C")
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
    let output = command.output().map_err(|source| NodgetError::Io {
        context: format!("running git while {context}"),
        source,
    })?;
    activity.finish_quietly();

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if let Some(stop) = known_failure(&stderr) {
            return Err(stop.with("git", &stderr).into());
        }
        return Err(NodgetError::Git {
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
