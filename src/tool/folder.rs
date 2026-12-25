//! A prepared tool: a folder nothing writes to again, started without a
//! package manager.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    cache::hex_encode,
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    time,
};

use super::{
    files,
    home::{self, Home},
    model::{Contents, Runtime},
};

/// How one command starts. `{}/` stands for the folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Built {
    pub schema: String,
    pub tool_id: String,
    pub tool: String,
    pub version: String,
    pub engine: String,
    pub runtime: Option<Runtime>,
    pub commands: BTreeMap<String, Start>,
    pub env: BTreeMap<String, String>,
    pub built_at: u64,
    /// sizes, times and file numbers of everything in `root`
    pub quick: String,
    /// the same for the runtime, which lives outside the folder
    #[serde(default)]
    pub programs: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct Folder {
    pub path: PathBuf,
    pub built: Built,
}

/// What an adapter reports after filling a folder.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub engine: String,
    pub commands: BTreeMap<String, Start>,
    pub env: BTreeMap<String, String>,
}

const RECORD: &str = "nodget.json";
const HASHES: &str = "files.json";
const ROOT: &str = "root";
const WORK_PREFIX: &str = ".new-";

impl Folder {
    pub fn root(&self) -> PathBuf {
        self.path.join(ROOT)
    }

    fn fill(&self, text: &str) -> String {
        text.replacen("{}/", &format!("{}/", self.root().display()), 1)
    }

    pub fn command(&self, name: &str) -> Result<std::process::Command> {
        let start = self.built.commands.get(name).ok_or_else(|| {
            Stop::new(
                StopCode::NotFound,
                format!("{} has no command `{name}`", self.built.tool),
            )
            .with("commands", self.built.commands.keys().collect::<Vec<_>>())
        })?;
        let mut command = crate::toolchain::command_for_path(Path::new(&self.fill(&start.program)));
        command.args(start.args.iter().map(|argument| self.fill(argument)));
        for (name, value) in &self.built.env {
            command.env(name, self.fill(value));
        }
        Ok(command)
    }
}

pub fn path(home: &Home, tool_id: &str) -> PathBuf {
    home.tools_dir().join(tool_id)
}

/// The folder if it is there and nothing in it moved since it was made.
pub fn open(home: &Home, tool_id: &str) -> Result<Option<Folder>> {
    let path = path(home, tool_id);
    let Some(built) = home::read_json::<Built>(&path.join(RECORD), "tool folder")? else {
        return Ok(None);
    };
    let folder = Folder { path, built };
    if quick_print(&folder.root())? == folder.built.quick {
        return Ok(Some(folder));
    }
    // a restore or a copy changes times without changing files
    let hashes =
        home::read_json::<BTreeMap<String, String>>(&folder.path.join(HASHES), "file list")?
            .unwrap_or_default();
    let now = hash_tree(&folder.root())?;
    if now == hashes {
        return Ok(Some(folder));
    }
    let changed: Vec<_> = hashes
        .iter()
        .filter(|(name, hash)| now.get(*name) != Some(hash))
        .map(|(name, _)| name)
        .chain(now.keys().filter(|name| !hashes.contains_key(*name)))
        .take(5)
        .cloned()
        .collect();
    Err(Stop::new(
        StopCode::Changed,
        format!(
            "files of {} {} changed on this computer after you approved them: {}",
            folder.built.tool,
            folder.built.version,
            changed.join(", ")
        ),
    )
    .with("changed", changed)
    .next(format!("nodget repair {}", folder.built.tool))
    .into())
}

/// Changes when the runtime was upgraded or removed.
fn program_print(program: &str) -> String {
    fs::metadata(program).map_or_else(
        |_| "gone".to_string(),
        |metadata| {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .unwrap_or_default();
            format!("{}-{}", metadata.len(), modified.as_nanos())
        },
    )
}

impl Built {
    /// The runtime this was made for is still the one that would start it.
    pub fn runtime_moved(&self) -> bool {
        self.programs
            .iter()
            .any(|(program, print)| program_print(program) != *print)
    }
}

/// Fill a new folder beside the others, then show it in one rename. A crash
/// leaves only a work folder, which the next build removes.
pub fn build(
    home: &Home,
    contents: &Contents,
    fill: impl FnOnce(&Path) -> Result<Prepared>,
) -> Result<Folder> {
    let id = contents.id();
    sweep(home);
    let work = tempfile::Builder::new()
        .prefix(&format!("{WORK_PREFIX}{}-", std::process::id()))
        .tempdir_in(home.tools_dir())
        .map_err(home::io(&home.tools_dir(), "making a folder in"))?;
    let root = work.path().join(ROOT);
    fs::create_dir(&root).map_err(home::io(&root, "creating"))?;
    let prepared = fill(&root)?;
    home::write_json(&work.path().join(HASHES), &hash_tree(&root)?)?;
    set_writable(&root, false)?;
    let built = Built {
        schema: "nodget.folder/1".to_string(),
        tool_id: id.clone(),
        tool: contents.tool.clone(),
        version: contents.version.clone(),
        engine: prepared.engine,
        runtime: contents.runtime.clone(),
        commands: prepared.commands,
        env: prepared.env,
        built_at: time::unix_now(),
        quick: quick_print(&root)?,
        programs: Default::default(),
    };
    let mut built = built;
    for start in built.commands.values() {
        if !start.program.starts_with("{}/") {
            built
                .programs
                .insert(start.program.clone(), program_print(&start.program));
        }
    }
    home::write_json(&work.path().join(RECORD), &built)?;
    let path = path(home, &id);
    if path.exists() {
        remove(&path)?;
    }
    fs::rename(work.path(), &path).map_err(home::io(&path, "finishing"))?;
    let _ = work.keep();
    home::sync_dir(&home.tools_dir());
    Ok(Folder { path, built })
}

pub fn remove(path: &Path) -> Result<()> {
    // out of sight first, so a half-removed folder is never opened
    let aside = path.with_file_name(format!(
        "{WORK_PREFIX}{}-old-{}",
        std::process::id(),
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    fs::rename(path, &aside).map_err(home::io(path, "removing"))?;
    set_writable(&aside, true)?;
    fs::remove_dir_all(&aside).map_err(home::io(&aside, "removing"))
}

/// Remove what a killed Nodget left half done.
fn sweep(home: &Home) {
    let Ok(entries) = fs::read_dir(home.tools_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(owner) = name
            .to_str()
            .and_then(|name| name.strip_prefix(WORK_PREFIX))
            .and_then(|rest| rest.split('-').next())
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        // without /proc nothing says who is alive, so an old age has to do
        let abandoned = if cfg!(target_os = "linux") {
            !crate::git::process_is_alive(owner)
        } else {
            entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|time| time.elapsed().is_ok_and(|age| age.as_secs() > 86_400))
        };
        if owner != std::process::id() && abandoned {
            let _ = set_writable(&entry.path(), true);
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Held while a tool runs, so clean-up leaves its folder alone.
pub fn in_use(home: &Home, tool_id: &str) -> Result<File> {
    let path = home.lock_path(&format!("use-{tool_id}"));
    let file = match home::open_lock(&path) {
        // a home nobody may write to still has tools to start
        Err(_) if path.exists() => fs::File::open(&path).map_err(home::io(&path, "opening"))?,
        file => file?,
    };
    file.lock_shared().map_err(home::io(&path, "locking"))?;
    Ok(file)
}

pub fn is_in_use(home: &Home, tool_id: &str) -> bool {
    home::open_lock(&home.lock_path(&format!("use-{tool_id}")))
        .is_ok_and(|file| file.try_lock().is_err())
}

fn walk(root: &Path, visit: &mut impl FnMut(&Path, &fs::Metadata) -> Result<()>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(root)
        .map_err(home::io(root, "reading"))?
        .collect::<std::io::Result<_>>()
        .map_err(home::io(root, "reading"))?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let metadata = entry.metadata().map_err(home::io(&path, "reading"))?;
        visit(&path, &metadata)?;
        if metadata.is_dir() {
            walk(&path, visit)?;
        }
    }
    Ok(())
}

fn quick_print(root: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    walk(root, &mut |path, metadata| {
        hasher.update(
            path.strip_prefix(root)
                .unwrap_or(path)
                .as_os_str()
                .as_encoded_bytes(),
        );
        hasher.update([0]);
        // the folder itself is renamed into place, which only touches it
        if metadata.is_file() {
            hasher.update(metadata.len().to_le_bytes());
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                for number in [
                    metadata.mtime(),
                    metadata.mtime_nsec(),
                    metadata.ctime(),
                    metadata.ctime_nsec(),
                    metadata.ino() as i64,
                ] {
                    hasher.update(number.to_le_bytes());
                }
            }
            #[cfg(not(unix))]
            if let Ok(age) = metadata.modified().map(|time| {
                time.duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
            }) {
                hasher.update(age.as_nanos().to_le_bytes());
            }
        } else if metadata.is_symlink() {
            hasher.update(link_target(path).as_bytes());
        }
        Ok(())
    })?;
    Ok(hex_encode(&hasher.finalize()))
}

fn link_target(path: &Path) -> String {
    fs::read_link(path).map_or_else(|_| "?".to_string(), |target| target.display().to_string())
}

/// Every file with its hash, and every link with where it points.
pub fn hash_tree(root: &Path) -> Result<BTreeMap<String, String>> {
    let mut found = BTreeMap::new();
    let sample = format!("sha256:{}", "0".repeat(64));
    walk(root, &mut |path, metadata| {
        let name = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        if metadata.is_file() {
            found.insert(name, files::hash_file(path, &sample)?);
        } else if metadata.is_symlink() {
            found.insert(name, format!("link:{}", link_target(path)));
        }
        Ok(())
    })?;
    Ok(found)
}

pub fn bytes(root: &Path) -> u64 {
    let mut total = 0;
    let _ = walk(root, &mut |_, metadata| {
        if metadata.is_file() {
            total += metadata.len();
        }
        Ok(())
    });
    total
}

/// A tool that tries to change its own folder fails instead of drifting.
#[cfg(unix)]
fn set_writable(root: &Path, writable: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let set = |path: &Path, metadata: &fs::Metadata| -> Result<()> {
        if metadata.is_symlink() {
            return Ok(());
        }
        let mode = metadata.permissions().mode();
        let wanted = if writable {
            mode | 0o200
        } else {
            mode & !0o222
        };
        fs::set_permissions(path, fs::Permissions::from_mode(wanted))
            .map_err(home::io(path, "setting permissions on"))
    };
    // opened from the top before reading, closed from the top after
    let own = fs::metadata(root).map_err(home::io(root, "reading"))?;
    if writable {
        set(root, &own)?;
    }
    walk(root, &mut |path, metadata| set(path, metadata))?;
    if !writable {
        set(root, &own)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_writable(_root: &Path, _writable: bool) -> Result<()> {
    Ok(())
}

pub fn list(home: &Home) -> Result<Vec<Built>> {
    let dir = home.tools_dir();
    let mut found = Vec::new();
    for entry in fs::read_dir(&dir)
        .map_err(home::io(&dir, "reading"))?
        .flatten()
    {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if let Ok(Some(built)) = home::read_json::<Built>(&entry.path().join(RECORD), "tool folder")
        {
            found.push(built);
        }
    }
    Ok(found)
}

/// A folder path that must stay inside its root, as package files name them.
pub fn inside(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = Path::new(relative);
    let escapes = path.components().any(|part| {
        !matches!(
            part,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )
    });
    if escapes || relative.is_empty() {
        return Err(NodgetError::Message(format!(
            "`{relative}` points outside its package"
        )));
    }
    Ok(root.join(path))
}
