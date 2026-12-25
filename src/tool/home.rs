use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::Write,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use serde::{Serialize, de::DeserializeOwned};

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    install::InstallPaths,
};

/// Plans, yeses, tool folders and locks, all under `~/.nodget`.
#[derive(Debug, Clone)]
pub struct Home {
    root: PathBuf,
}

const LOCK_WAIT: Duration = Duration::from_secs(20);
const RETRY_AFTER_SECONDS: u64 = 10;

impl Home {
    pub fn open() -> Result<Self> {
        let paths = InstallPaths::discover()?;
        paths.ensure_dirs()?;
        let home = Self { root: paths.home };
        for dir in ["plans", "decisions", "tools", "locks", "seen"] {
            let path = home.root.join(dir);
            fs::create_dir_all(&path).map_err(io(&path, "creating"))?;
            private_dir(&path)?;
        }
        Ok(home)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn plan_path(&self, id: &str) -> PathBuf {
        self.root.join("plans").join(format!("{id}.json"))
    }

    pub fn plans_dir(&self) -> PathBuf {
        self.root.join("plans")
    }

    pub fn seen_dir(&self) -> PathBuf {
        self.root.join("seen")
    }

    pub fn decisions_dir(&self) -> PathBuf {
        self.root.join("decisions")
    }

    pub fn tools_dir(&self) -> PathBuf {
        self.root.join("tools")
    }

    pub fn lock_path(&self, name: &str) -> PathBuf {
        self.root
            .join("locks")
            .join(format!("{}.lock", crate::cache::sanitize_key(name)))
    }

    /// One writer per tool. The second waits, then gives up with code 17.
    pub fn lock(&self, name: &str) -> Result<File> {
        let path = self.lock_path(name);
        let file = open_lock(&path)?;
        let started = Instant::now();
        let wait = std::env::var("NODGET_LOCK_WAIT_MS")
            .ok()
            .and_then(|value| value.parse().ok())
            .map_or(LOCK_WAIT, Duration::from_millis);
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if started.elapsed() < wait => {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(Stop::new(
                        StopCode::Busy,
                        format!("another Nodget is changing `{name}`"),
                    )
                    .with("retry_after_seconds", RETRY_AFTER_SECONDS)
                    .into());
                }
                Err(TryLockError::Error(source)) => return Err(io(&path, "locking")(source)),
            }
        }
    }
}

pub fn open_lock(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(io(path, "opening lock"))
}

pub fn io(path: &Path, doing: &str) -> impl FnOnce(std::io::Error) -> NodgetError + use<> {
    let context = format!("{doing} {}", path.display());
    move |source| NodgetError::Io { context, source }
}

#[cfg(unix)]
fn private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(io(path, "making private"))
}

#[cfg(not(unix))]
fn private_dir(_path: &Path) -> Result<()> {
    Ok(())
}

pub fn read_json<T: DeserializeOwned>(path: &Path, what: &str) -> Result<Option<T>> {
    let body = match fs::read(path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(path, "reading")(error)),
    };
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|source| NodgetError::Json {
            context: format!("reading {what} {}", path.display()),
            source,
        })
}

/// Replace a file in one step, so a reader or a power cut sees the old one or
/// the new one and never half of either.
pub fn write_atomic(path: &Path, body: &[u8], executable: bool) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| NodgetError::Message(format!("{} has no parent", path.display())))?;
    fs::create_dir_all(parent).map_err(io(parent, "creating"))?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(io(parent, "writing a file in"))?;
    temporary
        .write_all(body)
        .and_then(|()| {
            #[cfg(unix)]
            if executable {
                use std::os::unix::fs::PermissionsExt;
                temporary
                    .as_file()
                    .set_permissions(fs::Permissions::from_mode(0o755))?;
            }
            #[cfg(not(unix))]
            let _ = executable;
            temporary.as_file().sync_all()
        })
        .map_err(io(path, "writing"))?;
    temporary
        .persist(path)
        .map_err(|error| io(path, "replacing")(error.error))?;
    sync_dir(parent);
    Ok(())
}

pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let body = serde_json::to_vec_pretty(value).map_err(|source| NodgetError::Json {
        context: format!("encoding {}", path.display()),
        source,
    })?;
    write_atomic(path, &body, false)
}

/// The rename itself is only durable once the directory is synced.
pub fn sync_dir(path: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = File::open(path) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}
