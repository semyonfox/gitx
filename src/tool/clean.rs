//! Keep the disk use under your limit without touching anything you use.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::SystemTime,
};

use serde_json::json;

use crate::{
    cache::CachePaths,
    contract::answer,
    error::Result,
    git,
    install::{InstallPaths, legacy},
    source::Source,
};

use super::{adapter, flow::Session, folder, golang, home, installed, model::size};

struct Item {
    path: PathBuf,
    /// a tool folder, by its number
    folder: Option<String>,
    /// held by whoever runs it straight from the cache
    lock: Option<PathBuf>,
    bytes: u64,
    used: SystemTime,
    kept: bool,
}

static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());

fn lock_path(paths: &CachePaths) -> PathBuf {
    paths.root().join(".cache.use")
}

/// Clean-up leaves the cache alone from here until this process ends or has
/// recorded what it installed. Before that nothing says the files are needed.
pub fn hold(paths: &CachePaths) -> Result<()> {
    let file = git::hold(&lock_path(paths))?;
    HELD.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(file);
    Ok(())
}

pub struct Space {
    items: Vec<Item>,
    /// nothing while somebody else is using the cache
    alone: Option<File>,
    pub limit: u64,
}

impl Space {
    pub fn read(session: &Session) -> Result<Self> {
        let cache = adapter::file_cache(&session.rules)?;
        // before reading what is installed, so nobody adds to that meanwhile
        HELD.lock().unwrap_or_else(PoisonError::into_inner).clear();
        let files = cache.paths().root().join("files");
        cache.paths().ensure_managed_dir(&files)?;
        let alone = Some(home::open_lock(&lock_path(cache.paths()))?)
            .filter(|file| file.try_lock().is_ok());
        let protected = installed::protected(&session.home)?;
        let mut items = Vec::new();
        for built in folder::list(&session.home)? {
            let path = folder::path(&session.home, &built.tool_id);
            let lock = session.home.lock_path(&format!("use-{}", built.tool_id));
            items.push(Item {
                bytes: folder::bytes(&path),
                // the lock file is opened on every start
                used: fs::metadata(&lock)
                    .and_then(|metadata| metadata.accessed().or_else(|_| metadata.modified()))
                    .unwrap_or(SystemTime::UNIX_EPOCH),
                kept: protected.contains(&built.tool_id)
                    || folder::is_in_use(&session.home, &built.tool_id),
                folder: Some(built.tool_id),
                lock: None,
                path,
            });
        }
        // files of kept tools are kept too, so undo and repair work offline
        let tools: Vec<_> = installed::all(&session.home)?
            .into_iter()
            .flat_map(|record| std::iter::once(record.current).chain(record.previous))
            .map(|held| held.resolved.contents)
            .collect();
        let needed: BTreeSet<PathBuf> = tools
            .iter()
            .flat_map(|contents| &contents.files)
            .map(|file| cache.path(&file.digest))
            .collect();
        for dir in [cache.paths().npm_tarballs_dir(), files] {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if !metadata.is_file() {
                    continue;
                }
                let path = entry.path();
                items.push(Item {
                    bytes: metadata.len(),
                    used: metadata
                        .accessed()
                        .or_else(|_| metadata.modified())
                        .unwrap_or(SystemTime::UNIX_EPOCH),
                    kept: needed.contains(&path),
                    folder: None,
                    lock: None,
                    path,
                });
            }
        }
        let paths = cache.paths();
        let mut stores = Vec::new();
        let go: Vec<_> = tools
            .iter()
            .filter(|contents| contents.tool.starts_with("go:"))
            .collect();
        // what a killed clean-up had moved aside
        for entry in git::entries(paths.root())? {
            if entry.file_name().to_string_lossy().starts_with(".new-") {
                stores.push((entry.path(), None, false));
            }
        }
        for (path, kept) in golang::stored(paths, &go)? {
            stores.push((path, None, kept));
        }
        // only the index for crates without a package list. The crates
        // themselves are with the files above
        stores.push((paths.root().join("cargo"), None, false));
        // the ones an older Nodget installed still start from their snapshot
        let older = legacy::records(&InstallPaths {
            home: session.home.root().to_path_buf(),
        })?;
        let snapshots: BTreeSet<PathBuf> = tools
            .iter()
            .filter_map(super::git::pinned)
            .chain(
                older
                    .iter()
                    .filter_map(|record| Source::parse(&record.pinned).ok()),
            )
            .filter_map(|source| git::snapshot_path(paths, &source))
            .collect();
        for path in git::snapshots(paths)? {
            let kept = snapshots.contains(&path);
            stores.push((path.clone(), Some(git::lock_path(&path)), kept));
        }
        for (path, lock, kept) in stores {
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_symlink() {
                continue;
            }
            items.push(Item {
                bytes: if metadata.is_dir() {
                    folder::bytes(&path)
                } else {
                    metadata.len()
                },
                used: lock
                    .as_ref()
                    .map_or(Ok(metadata), fs::metadata)
                    .and_then(|metadata| metadata.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH),
                kept,
                folder: None,
                lock,
                path,
            });
        }
        items.sort_by_key(|item| item.used);
        Ok(Self {
            items,
            alone,
            limit: session.rules.cache_limit_bytes(),
        })
    }

    pub fn total(&self) -> u64 {
        self.items.iter().map(|item| item.bytes).sum()
    }

    pub fn kept(&self) -> u64 {
        self.items
            .iter()
            .filter(|item| item.kept)
            .map(|item| item.bytes)
            .sum()
    }

    /// Oldest first, down to the target.
    fn remove_until(&self, session: &Session, target: u64) -> Result<(usize, u64)> {
        let mut left = self.total();
        let (mut count, mut freed) = (0, 0);
        for item in self.items.iter().filter(|item| !item.kept) {
            if left <= target {
                break;
            }
            if item.folder.is_none() && self.alone.is_none() {
                continue;
            }
            let _unused = match &item.lock {
                Some(lock) => {
                    let file = home::open_lock(lock)?;
                    if file.try_lock().is_err() {
                        continue;
                    }
                    Some(file)
                }
                None => None,
            };
            match &item.folder {
                Some(id) => {
                    // checked again, because a tool may have started since
                    if folder::is_in_use(&session.home, id) {
                        continue;
                    }
                    folder::remove(&item.path)?;
                }
                None if git::is_snapshot(&item.path) => git::remove_snapshot(&item.path)?,
                None if item.path.is_dir() => folder::remove(&item.path)?,
                None => fs::remove_file(&item.path).map_err(home::io(&item.path, "removing"))?,
            }
            left -= item.bytes;
            freed += item.bytes;
            count += 1;
        }
        Ok((count, freed))
    }
}

/// Only when over the limit, and never a reason for an install to fail.
pub fn after_change(session: &Session) {
    let result = Space::read(session).and_then(|space| {
        if space.total() > space.limit {
            space.remove_until(session, space.limit)
        } else {
            Ok((0, 0))
        }
    });
    match result {
        Ok((0, _)) => {}
        Ok((_, freed)) => crate::report::step(format!("Cleaned up {}", size(freed))),
        Err(error) => eprintln!(
            "note: clean-up was skipped: {}",
            crate::render_error(&error)
        ),
    }
}

pub fn prune(dry_run: bool) -> Result<String> {
    let session = Session::open()?;
    let space = Space::read(&session)?;
    let unused: Vec<_> = space.items.iter().filter(|item| !item.kept).collect();
    let (count, bytes) = if dry_run {
        (unused.len(), unused.iter().map(|item| item.bytes).sum())
    } else {
        // less than that when some of it is being used right now
        space.remove_until(&session, 0)?
    };
    let document = json!({
        "schema": "nodget.prune/1",
        "dry_run": dry_run,
        "items": count,
        "bytes": bytes,
        "kept_bytes": space.kept(),
        "limit_bytes": space.limit,
    });
    answer(&document, || {
        let verb = if dry_run { "Would free" } else { "Freed" };
        format!(
            "{verb} {} from {count} unused item{}. Kept {} for installed tools",
            size(bytes),
            if count == 1 { "" } else { "s" },
            size(space.kept())
        )
    })
}
