//! Ready-made programs that a project puts on its GitHub releases.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

use serde::Deserialize;

use crate::{
    contract::{Stop, StopCode},
    error::Result,
    http, time, toolchain,
};

use super::{
    adapter::{Options, choose_command},
    files::FileCache,
    folder::{Prepared, Start},
    home,
    model::{
        Contents, Facts, FilePin, Notice, Proof, Publisher, Resolved, Weight, libc_name, platform,
    },
    spec::ToolRef,
};

const ASSET: &str = "asset";

mod pick;
use pick::{fits, pick};

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    published_at: Option<String>,
    author: Option<Account>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Account {
    login: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    /// GitHub works this out itself since June 2025
    digest: Option<String>,
    uploader: Option<Uploader>,
}

#[derive(Debug, Clone, Deserialize)]
struct Uploader {
    login: String,
}

impl Release {
    fn at(&self) -> Option<u64> {
        self.published_at.as_deref().and_then(time::parse_rfc3339)
    }
}

fn api() -> String {
    std::env::var("NODGET_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".to_string())
}

fn ask<T: serde::de::DeserializeOwned>(repo: &str, path: &str) -> Result<Option<T>> {
    let answer = http::client()?
        .get(format!("{}/repos/{repo}/{path}", api()))
        .header("accept", "application/vnd.github+json")
        .send();
    let failed = |why: String| {
        Stop::new(
            StopCode::SourceUnreachable,
            format!("GitHub {why} about {repo}"),
        )
    };
    let answer = answer.map_err(|_| failed("could not be reached".to_string()))?;
    match answer.status().as_u16() {
        404 => Ok(None),
        403 | 429 => Err(failed("is asking for a pause and says nothing".to_string())
            .next("wait an hour, because GitHub allows 60 questions an hour")
            .into()),
        200 => answer
            .json()
            .map(Some)
            .map_err(|_| failed("gave an unreadable answer".to_string()).into()),
        status => Err(failed(format!("answered {status}")).into()),
    }
}

fn choose(tool: &ToolRef, options: &Options, notices: &mut Vec<Notice>) -> Result<Release> {
    let repo = &tool.name;
    let missing = |what: &str| {
        Stop::new(StopCode::NotFound, format!("{repo} on GitHub has {what}")).next(format!(
            "nodget search {}",
            repo.rsplit('/').next().unwrap_or(repo)
        ))
    };
    let age = |release: &Release| release.at().map(|at| time::unix_now().saturating_sub(at));
    if let Some(wanted) = tool
        .requested
        .as_deref()
        .filter(|wanted| *wanted != "latest")
    {
        let mut found = ask::<Release>(
            repo,
            &format!("releases/tags/{}", urlencoding::encode(wanted)),
        )?;
        if found.is_none() && !wanted.starts_with('v') {
            found = ask(
                repo,
                &format!("releases/tags/v{}", urlencoding::encode(wanted)),
            )?;
        }
        let release = found.ok_or_else(|| missing(&format!("no release called {wanted}")))?;
        if let Some(age) = age(&release).filter(|age| *age < options.min_age) {
            notices.push(Notice::new(
                "new",
                Weight::Ask,
                format!(
                    "{} came out {} ago. Most bad releases are caught in the first day",
                    release.tag_name,
                    time::plain_span(age)
                ),
            ));
        }
        return Ok(release);
    }
    // the project's own idea of its latest, which a fix to an old version is not
    if let Some(latest) = ask::<Release>(repo, "releases/latest")?
        && !latest.assets.is_empty()
        && age(&latest).is_none_or(|age| age >= options.min_age)
    {
        return Ok(latest);
    }
    let mut releases: Vec<Release> = ask::<Vec<Release>>(repo, "releases?per_page=30")?
        .ok_or_else(|| missing("no such project"))?;
    releases.retain(|release| !release.draft && !release.prerelease && !release.assets.is_empty());
    let Some(newest) = releases.first().map(|release| release.tag_name.clone()) else {
        return Err(missing("no releases with files to download").into());
    };
    let index = releases
        .iter()
        .position(|release| age(release).is_none_or(|age| age >= options.min_age));
    match index {
        Some(0) => {}
        Some(_) => notices.push(Notice::new(
            "waiting",
            Weight::Info,
            format!(
                "{newest} is out but very new, so it was skipped. Add @{newest} to the name to use it now"
            ),
        )),
        None => {
            return Err(Stop::new(
                StopCode::NeedsApproval,
                format!("every release of {tool} is very new. Name {newest} to allow it"),
            )
            .next(format!("nodget plan run {}@{newest}", tool.id()))
            .into());
        }
    }
    Ok(releases.swap_remove(index.unwrap_or(0)))
}

pub fn resolve(tool: &ToolRef, options: &Options, cache: &FileCache) -> Result<Resolved> {
    let mut notices = Vec::new();
    let release = choose(tool, options, &mut notices)?;
    let asset = pick(&release.assets, tool)?;
    let mut limits = vec!["GitHub names who uploaded it. Nobody checked that it was built from the source you can read".to_string()];
    let digest = match asset
        .digest
        .as_ref()
        .filter(|digest| digest.starts_with("sha256:"))
    {
        Some(digest) => digest.clone(),
        None => {
            limits.push(
                "GitHub gives no hash for a file this old, so Nodget fixed the one it got today"
                    .to_string(),
            );
            cache.adopt(&asset.name, &asset.browser_download_url)?
        }
    };
    let file = FilePin {
        name: asset.name.clone(),
        digest: digest.clone(),
    };
    let locations = BTreeMap::from([(digest.clone(), asset.browser_download_url.clone())]);
    let bytes = cache.fetch_all(std::slice::from_ref(&file), &locations, None)?;
    let look = tempfile::tempdir().map_err(home::io(cache.paths().root(), "making room in"))?;
    let programs = unpack(&cache.path(&digest), &asset.name, &tool.name, look.path())?;
    let commands: Vec<String> = programs.keys().cloned().collect();
    let short = tool.name.rsplit('/').next().unwrap_or(&tool.name);
    let command = choose_command(tool, &commands, short, options.command.as_deref())?;
    let uploader = asset
        .uploader
        .map(|uploader| uploader.login)
        .or(release.author.as_ref().map(|author| author.login.clone()));
    let owner = tool.name.split('/').next().unwrap_or_default().to_string();
    let published_at = release.at();
    Ok(Resolved {
        command,
        contents: Contents {
            tool: tool.id(),
            version: release.tag_name,
            commands,
            files: vec![file],
            packages: Vec::new(),
            runtime: None,
            platform: platform(),
            scripts: false,
            builds: false,
            recipe: BTreeMap::from([(ASSET.to_string(), asset.name)]),
        },
        locations,
        facts: Facts {
            publisher: Publisher {
                from_ci: uploader.as_deref() == Some("github-actions[bot]"),
                name: uploader,
                proof: Proof::Reported,
                team: vec![owner],
                first_release: None,
            },
            published_at,
            download_bytes: Some(bytes),
            repository: Some(format!("https://github.com/{}", tool.name)),
            readable: Some("no".to_string()),
            command_files: programs,
            notices,
            limits,
            read_at: time::unix_now(),
            ..Facts::default()
        },
    })
}

pub fn prepare(resolved: &Resolved, cache: &FileCache, root: &Path) -> Result<Prepared> {
    let contents = &resolved.contents;
    cache.fetch_all(&contents.files, &resolved.locations, None)?;
    let file = contents
        .files
        .first()
        .ok_or_else(|| Stop::new(StopCode::HashMismatch, "the plan names no file"))?;
    let repo = contents.tool.split_once(':').map_or("", |(_, name)| name);
    let programs = unpack(&cache.path(&file.digest), &file.name, repo, root)?;
    if programs.keys().ne(contents.commands.iter()) {
        return Err(Stop::new(
            StopCode::HashMismatch,
            "the file holds other commands than the plan says",
        )
        .into());
    }
    let commands = programs
        .into_iter()
        .map(|(name, path)| {
            (
                name,
                Start {
                    program: format!("{{}}/{path}"),
                    args: Vec::new(),
                },
            )
        })
        .collect();
    Ok(Prepared {
        engine: "nodget".to_string(),
        commands,
        env: BTreeMap::new(),
    })
}

/// Unpack, and return each program with its place.
fn unpack(file: &Path, name: &str, repo: &str, to: &Path) -> Result<BTreeMap<String, String>> {
    let lower = name.to_lowercase();
    let short = repo.rsplit('/').next().unwrap_or(repo).to_string();
    let open = || File::open(file).map_err(home::io(file, "opening"));
    let unpacking = || home::io(file, "unpacking");
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        // the archive reader keeps every entry inside the folder
        tar::Archive::new(flate2::read::MultiGzDecoder::new(open()?))
            .unpack(to)
            .map_err(unpacking())?;
    } else if lower.ends_with(".zip") {
        let mut archive =
            zip::ZipArchive::new(open()?).map_err(|error| unpacking()(io::Error::other(error)))?;
        archive
            .extract(to)
            .map_err(|error| unpacking()(io::Error::other(error)))?;
    } else if lower.contains(".tar.") {
        let mut command = toolchain::command_on_path("tar").ok_or_else(|| {
            Stop::new(
                StopCode::CannotRunHere,
                format!("{name} needs `tar` to unpack it"),
            )
        })?;
        let output = command
            .arg("-xf")
            .arg(file)
            .arg("-C")
            .arg(to)
            .arg("--no-same-owner")
            .output()
            .map_err(unpacking())?;
        if !output.status.success() {
            return Err(Stop::new(
                StopCode::CannotRunHere,
                format!(
                    "tar could not unpack {name}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            )
            .into());
        }
    } else {
        let program = if cfg!(windows) {
            format!("{short}.exe")
        } else {
            short.clone()
        };
        let target = to.join(&program);
        fs::copy(file, &target).map_err(home::io(&target, "writing"))?;
        executable(&target)?;
        return Ok(BTreeMap::from([(short, program)]));
    }
    let mut found = Vec::new();
    programs(to, to, &mut found)?;
    let only = found.len() == 1;
    let mut commands = BTreeMap::new();
    for path in found {
        executable(&to.join(&path))?;
        let file = path
            .rsplit('/')
            .next()
            .unwrap_or(&path)
            .trim_end_matches(".exe");
        // `fd-linux-amd64` alone in an archive is simply `fd`
        let name = if only
            && fits(
                file,
                std::env::consts::OS,
                std::env::consts::ARCH,
                libc_name(),
            )
            .is_some()
        {
            short.clone()
        } else {
            file.to_string()
        };
        commands.entry(name).or_insert(path);
    }
    Ok(commands)
}

/// Files that start like a program for this system. The permission bits in an
/// archive are not reliable, and zips often have none.
fn programs(root: &Path, dir: &Path, found: &mut Vec<String>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(home::io(dir, "reading"))?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        let kind = fs::symlink_metadata(&path).map_err(home::io(&path, "reading"))?;
        if kind.is_dir() {
            programs(root, &path, found)?;
        } else if kind.is_file() {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            let library = [".so", ".dylib", ".dll", ".node", ".o", ".a"]
                .iter()
                .any(|end| name.ends_with(end))
                || name.contains(".so.");
            let mut head = [0; 4];
            let read = File::open(&path)
                .and_then(|mut file| file.read(&mut head))
                .unwrap_or(0);
            let starts = match &head[..read] {
                [0x7f, b'E', b'L', b'F'] => cfg!(target_os = "linux"),
                [0xcf | 0xce, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe] => {
                    cfg!(target_os = "macos")
                }
                [b'M', b'Z', ..] => cfg!(windows),
                [b'#', b'!', ..] => toolchain::is_executable(&path) && !name.ends_with(".sh"),
                _ => false,
            };
            if starts && !library {
                let relative = path.strip_prefix(root).unwrap_or(&path);
                found.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .map_err(home::io(path, "making executable"))
}

#[cfg(not(unix))]
fn executable(_path: &Path) -> Result<()> {
    Ok(())
}
