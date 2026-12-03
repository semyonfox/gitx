use std::{
    env,
    path::{Path, PathBuf},
};

use crate::{
    artifact::{self, ImportOutcome},
    error::Result,
    toolchain,
};

use super::{CachePaths, ExternalCacheKind, PackageArtifactImportRequest, display_path};

pub fn import_package_artifact(request: PackageArtifactImportRequest) -> Result<String> {
    let paths = CachePaths::discover()?;
    paths.ensure_base_dirs()?;

    let sources = if request.sources.is_empty() {
        ExternalCacheKind::all()
    } else {
        request.sources
    };
    let target = artifact::tarball_path(paths.root(), &request.integrity)?;
    let mut output = vec![
        format!("Import target: {}@{}", request.package, request.version),
        format!("GitX cache: {}", display_path(paths.root())),
    ];

    if target.exists() {
        artifact::verify_file(&target, &request.integrity)?;
        output.push(format!("Already cached: {}", display_path(&target)));
        return Ok(output.join("\n"));
    }

    let mut imported = false;
    for source in sources {
        match source {
            ExternalCacheKind::Npm => {
                let result = import_from_npm_cache(&paths, &request.integrity)?;
                output.extend(result.lines);
                imported |= result.imported;
                if result.imported && request.stop_after_first_import {
                    break;
                }
            }
            ExternalCacheKind::Pnpm => {
                if request.stop_after_first_import {
                    output.push(
                        "pnpm: skipped in auto import; no original tarball import support yet"
                            .to_string(),
                    );
                } else {
                    output.extend(report_unpacked_store(
                        ExternalCacheKind::Pnpm,
                        pnpm_store_dirs(),
                        "pnpm stores unpacked file content, not the original npm tarball",
                    ));
                }
            }
            ExternalCacheKind::Bun => {
                if request.stop_after_first_import {
                    output.push(
                        "bun: skipped in auto import; no original tarball import support yet"
                            .to_string(),
                    );
                } else {
                    output.extend(report_unpacked_store(
                        ExternalCacheKind::Bun,
                        bun_cache_dirs(),
                        "bun stores unpacked package directories, not the original npm tarball",
                    ));
                }
            }
        }
    }

    if !imported {
        output.push(
            "No importable tarball was found; external caches were left untouched.".to_string(),
        );
    }

    Ok(output.join("\n"))
}

#[derive(Debug, Default)]
pub(super) struct ImportAttempt {
    pub(super) imported: bool,
    pub(super) lines: Vec<String>,
}

pub(super) fn import_from_npm_cache(paths: &CachePaths, integrity: &str) -> Result<ImportAttempt> {
    let hex = artifact::integrity_sha512_hex(integrity)?;
    let cache_dirs = npm_cache_dirs(paths);
    let mut attempt = ImportAttempt::default();

    if cache_dirs.is_empty() {
        attempt
            .lines
            .push("npm: no cache directory discovered".to_string());
        return Ok(attempt);
    }

    for cache_dir in &cache_dirs {
        let candidate = npm_cacache_content_path(cache_dir, &hex);
        if !candidate.is_file() {
            continue;
        }

        match artifact::import_verified_tarball(paths.root(), &candidate, integrity)? {
            ImportOutcome::AlreadyCached(path) => {
                attempt
                    .lines
                    .push(format!("npm: already cached at {}", display_path(&path)));
            }
            ImportOutcome::Imported(path) => {
                attempt.lines.push(format!(
                    "npm: imported {} -> {}",
                    display_path(&candidate),
                    display_path(&path)
                ));
            }
        }
        attempt.imported = true;
        return Ok(attempt);
    }

    attempt.lines.push(format!(
        "npm: checked {} cache dir(s); no matching tarball",
        cache_dirs.len()
    ));
    Ok(attempt)
}

pub(super) fn npm_cache_dirs(paths: &CachePaths) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    push_unique_path(&mut dirs, paths.npm_backend_cache_dir());

    if let Ok(cache) = env::var("npm_config_cache") {
        push_unique_path(&mut dirs, PathBuf::from(cache));
    }

    if let Ok(home) = env::var("HOME") {
        push_unique_path(&mut dirs, PathBuf::from(home).join(".npm"));
    }

    if let Some(cache) = command_stdout("npm", ["config", "get", "cache"]) {
        push_unique_path(&mut dirs, PathBuf::from(cache));
    }

    dirs
}

pub(super) fn pnpm_store_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Ok(store) = env::var("npm_config_store_dir") {
        push_unique_path(&mut dirs, PathBuf::from(store));
    }

    if let Some(store) = command_stdout("pnpm", ["store", "path"]) {
        push_unique_path(&mut dirs, PathBuf::from(store));
    }

    if let Ok(home) = env::var("HOME") {
        push_unique_path(
            &mut dirs,
            PathBuf::from(home).join(".local/share/pnpm/store"),
        );
    }

    dirs
}

pub(super) fn bun_cache_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Ok(cache) = env::var("BUN_INSTALL_CACHE_DIR") {
        push_unique_path(&mut dirs, PathBuf::from(cache));
    }

    if let Ok(home) = env::var("HOME") {
        push_unique_path(&mut dirs, PathBuf::from(home).join(".bun/install/cache"));
    }

    dirs
}

pub(super) fn report_unpacked_store(
    kind: ExternalCacheKind,
    dirs: Vec<PathBuf>,
    reason: &str,
) -> Vec<String> {
    if dirs.is_empty() {
        return vec![format!("{}: no cache directory discovered", kind.name())];
    }

    vec![format!(
        "{}: discovered {} cache dir(s), but skipped import: {reason}",
        kind.name(),
        dirs.len()
    )]
}

pub(super) fn command_stdout<const N: usize>(program: &str, args: [&str; N]) -> Option<String> {
    let output = toolchain::command(program).ok()?.args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }

    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

pub(super) fn npm_cacache_content_path(cache_dir: &Path, sha512_hex: &str) -> PathBuf {
    let (first, rest) = sha512_hex.split_at(2);
    let (second, remaining) = rest.split_at(2);

    cache_dir
        .join("_cacache")
        .join("content-v2")
        .join("sha512")
        .join(first)
        .join(second)
        .join(remaining)
}

pub(super) fn push_unique_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if path.as_os_str().is_empty() || paths.iter().any(|existing| existing == &path) {
        return;
    }

    paths.push(path);
}
