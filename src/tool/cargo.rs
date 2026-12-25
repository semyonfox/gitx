//! Rust programs from crates.io. Building one runs code its packages ship, so
//! a rule that allows a tool does not cover that by itself.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::Deserialize;

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    http, report, time, toolchain,
};

use super::{
    adapter::{Options, choose_command},
    clean,
    files::FileCache,
    folder::{Prepared, Start},
    home,
    model::{
        Contents, Facts, FilePin, Notice, PackagePin, Proof, Publisher, Resolved, Weight, count,
        one_line, platform,
    },
    spec::ToolRef,
};

const LOCK: &str = "Cargo.lock";

#[derive(Debug, Deserialize)]
struct Answer {
    #[serde(rename = "crate")]
    about: About,
    versions: Vec<Version>,
}

#[derive(Debug, Deserialize)]
struct About {
    description: Option<String>,
    repository: Option<String>,
    created_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Version {
    num: String,
    checksum: String,
    created_at: String,
    #[serde(default)]
    yanked: bool,
    license: Option<String>,
    #[serde(default)]
    bin_names: Vec<Option<String>>,
    published_by: Option<Account>,
    rust_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Account {
    login: String,
}

impl Version {
    fn at(&self) -> Option<u64> {
        time::parse_rfc3339(&self.created_at)
    }
}

fn ask(name: &str) -> Result<Answer> {
    let base = std::env::var("NODGET_CRATES_API")
        .unwrap_or_else(|_| "https://crates.io/api/v1".to_string());
    let answer = http::client()?
        .get(format!("{base}/crates/{name}"))
        .send()
        .map_err(|_| {
            Stop::new(
                StopCode::SourceUnreachable,
                "crates.io could not be reached",
            )
        })?;
    if answer.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(Stop::new(
            StopCode::NotFound,
            format!("crates.io has no crate called `{name}`"),
        )
        .next(format!("nodget search {name}"))
        .into());
    }
    answer
        .error_for_status()
        .and_then(reqwest::blocking::Response::json)
        .map_err(|_| {
            Stop::new(
                StopCode::SourceUnreachable,
                "crates.io did not give a usable answer",
            )
            .into()
        })
}

fn choose<'a>(
    tool: &ToolRef,
    options: &Options,
    versions: &'a [Version],
    notices: &mut Vec<Notice>,
) -> Result<&'a Version> {
    let now = time::unix_now();
    let is_new = |version: &Version| {
        version
            .at()
            .is_some_and(|at| now.saturating_sub(at) < options.min_age)
    };
    let parsed = |version: &Version| semver::Version::parse(&version.num).ok();
    if let Some(wanted) = tool
        .requested
        .as_deref()
        .filter(|wanted| *wanted != "latest")
    {
        let exact = versions
            .iter()
            .find(|version| version.num == wanted.trim_start_matches('='));
        let range = semver::VersionReq::parse(wanted).ok();
        let found = exact.or_else(|| {
            versions
                .iter()
                .filter(|version| !version.yanked)
                .filter(|version| {
                    parsed(version)
                        .zip(range.as_ref())
                        .is_some_and(|(version, range)| range.matches(&version))
                })
                .max_by_key(|version| parsed(version))
        });
        let found = found.ok_or_else(|| {
            Stop::new(
                StopCode::NotFound,
                format!("{} has no version {wanted}", tool.id()),
            )
        })?;
        if found.yanked {
            notices.push(Notice::new(
                "retired",
                Weight::Ask,
                "its author has withdrawn this version".to_string(),
            ));
        }
        if is_new(found) {
            notices.push(Notice::new(
                "new",
                Weight::Ask,
                format!(
                    "{} came out very recently. Most bad releases are caught in the first day",
                    found.num
                ),
            ));
        }
        return Ok(found);
    }
    let mut usable: Vec<&Version> = versions
        .iter()
        .filter(|version| {
            !version.yanked && parsed(version).is_some_and(|version| version.pre.is_empty())
        })
        .collect();
    usable.sort_by_key(|version| std::cmp::Reverse(parsed(version)));
    let newest = usable.first().ok_or_else(|| {
        Stop::new(
            StopCode::NotFound,
            format!("{} has no usable release", tool.id()),
        )
    })?;
    let found = usable
        .iter()
        .find(|version| !is_new(version))
        .ok_or_else(|| {
            Stop::new(
                StopCode::NeedsApproval,
                format!(
                    "every release of {} is very new. Name {} to allow it",
                    tool.id(),
                    newest.num
                ),
            )
            .next(format!("nodget plan run {}@{}", tool.id(), newest.num))
        })?;
    if found.num != newest.num {
        notices.push(Notice::new(
            "waiting",
            Weight::Info,
            format!(
                "{0} is out but very new, so it was skipped. Add @{0} to the name to use it now",
                newest.num
            ),
        ));
    }
    Ok(found)
}

fn missing() -> NodgetError {
    Stop::new(
        StopCode::CannotRunHere,
        "this crate has to be built here, and `cargo` is not on PATH",
    )
    .with("missing", ["cargo"])
    .next(toolchain::how_to_get("cargo"))
    .into()
}

fn command(cache: &FileCache, dir: &Path) -> Result<Command> {
    let mut command = toolchain::command_on_path("cargo").ok_or_else(missing)?;
    let home = cache.paths().root().join("cargo");
    cache.paths().ensure_managed_dir(&home)?;
    command
        .current_dir(dir)
        // its own folder, so settings that swap the source do not apply
        .env("CARGO_HOME", home)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("RUSTFLAGS")
        .env_remove("RUSTC_WRAPPER")
        .env("CARGO_TERM_COLOR", "never");
    Ok(command)
}

fn run(mut command: Command) -> Result<()> {
    report::detail(format!("cargo {:?}", command.get_args()));
    let output = command
        .output()
        .map_err(home::io(Path::new("cargo"), "running"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<_> = said
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail = lines
        .iter()
        .position(|line| line.starts_with("error"))
        .map_or_else(
            || lines[lines.len().saturating_sub(4)..].join(" "),
            |at| {
                lines[at..]
                    .iter()
                    .take(4)
                    .copied()
                    .collect::<Vec<_>>()
                    .join(" ")
            },
        );
    let code = if [
        "could not resolve host",
        "Could not resolve",
        "Could not connect",
        "failed to download",
        "network failure",
        "failed to get successful HTTP response",
    ]
    .iter()
    .any(|sign| said.contains(sign))
    {
        StopCode::SourceUnreachable
    } else {
        StopCode::CannotRunHere
    };
    Err(Stop::new(code, format!("cargo could not build it: {tail}")).into())
}

/// Every crate has one address, so an old plan needs none of its own.
fn addresses(files: &[FilePin]) -> BTreeMap<String, String> {
    let base = std::env::var("NODGET_CRATES_FILES")
        .unwrap_or_else(|_| "https://static.crates.io/crates".to_string());
    files
        .iter()
        .filter_map(|file| {
            let (name, version) = file.name.rsplit_once('@')?;
            let version = urlencoding::encode(version);
            Some((
                file.digest.clone(),
                format!("{base}/{name}/{name}-{version}.crate"),
            ))
        })
        .collect()
}

fn unpack(cache: &FileCache, digest: &str, to: &Path) -> Result<PathBuf> {
    let path = cache.path(digest);
    let file = fs::File::open(&path).map_err(home::io(&path, "opening"))?;
    tar::Archive::new(flate2::read::MultiGzDecoder::new(file))
        .unpack(to)
        .map_err(home::io(&path, "unpacking"))?;
    // every crate holds one folder, `name-version`
    fs::read_dir(to)
        .map_err(home::io(to, "reading"))?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.is_dir())
        .ok_or_else(|| Stop::new(StopCode::HashMismatch, "the crate is empty").into())
}

/// The approved crates the way `cargo vendor` lays them out. Cargo compares
/// each hash with the package list, and has nowhere else to look.
fn lay_out(cache: &FileCache, crates: &[FilePin], work: &Path) -> Result<PathBuf> {
    let all = work.join("crates");
    fs::create_dir(&all).map_err(home::io(&all, "creating"))?;
    for file in crates {
        let one = tempfile::tempdir_in(work).map_err(home::io(work, "making room in"))?;
        let from = unpack(cache, &file.digest, one.path())?;
        let to = all.join(file.name.replacen('@', "-", 1));
        fs::rename(&from, &to).map_err(home::io(&to, "moving to"))?;
        let hash = file.digest.trim_start_matches("sha256:");
        let note = to.join(".cargo-checksum.json");
        let body = serde_json::json!({"files": {}, "package": hash}).to_string();
        fs::write(&note, body).map_err(home::io(&note, "writing"))?;
    }
    Ok(all)
}

fn locked(lock: &str) -> Result<Vec<(PackagePin, String)>> {
    #[derive(Deserialize)]
    struct Lock {
        #[serde(default)]
        package: Vec<Package>,
    }
    #[derive(Deserialize)]
    struct Package {
        name: String,
        version: String,
        source: Option<String>,
        checksum: Option<String>,
    }
    let lock: Lock = toml::from_str(lock).map_err(|error| {
        NodgetError::Message(format!("reading its package list: {}", error.message()))
    })?;
    lock.package
        .into_iter()
        // the crate itself has no source in its own list
        .filter_map(|package| Some((package.source.clone()?, package)))
        .map(|(source, package)| {
            let checksum = package.checksum.filter(|_| source.starts_with("registry+")).ok_or_else(|| {
                Stop::new(StopCode::Refused, format!("it needs `{}`, which does not come from crates.io, so its files cannot be fixed in advance", package.name))
            })?;
            Ok((PackagePin { name: package.name, version: package.version }, checksum))
        })
        .collect()
}

pub fn resolve(tool: &ToolRef, options: &Options, cache: &FileCache) -> Result<Resolved> {
    let answer = ask(&tool.name)?;
    let mut notices = Vec::new();
    let version = choose(tool, options, &answer.versions, &mut notices)?;
    let commands: Vec<String> = version.bin_names.iter().flatten().cloned().collect();
    let command = choose_command(tool, &commands, &tool.name, options.command.as_deref())?;
    let digest = format!("sha256:{}", version.checksum);
    let root = FilePin {
        name: format!("{}@{}", tool.name, version.num),
        digest: digest.clone(),
    };
    // said now, not after a person has approved it
    if !toolchain::exists_on_path("cargo") {
        return Err(missing());
    }
    clean::hold(cache.paths())?;
    let own = std::slice::from_ref(&root);
    cache.fetch_all(own, &addresses(own), None)?;
    let work = tempfile::tempdir().map_err(home::io(cache.paths().root(), "making room in"))?;
    let dir = unpack(cache, &digest, work.path())?;
    let lock_path = dir.join(LOCK);
    if !lock_path.exists() {
        report::step("Asking Cargo for the full package list");
        let mut make = self::command(cache, &dir)?;
        make.args(["generate-lockfile", "--quiet"]);
        run(make)?;
        notices.push(Notice::new(
            "unlocked",
            Weight::Info,
            "its author fixed no versions, so Cargo picked today's".to_string(),
        ));
    }
    let lock = fs::read_to_string(&lock_path).map_err(home::io(&lock_path, "reading"))?;
    let locked = locked(&lock)?;
    notices.insert(
        0,
        Notice::new(
            "builds",
            Weight::Warn,
            format!(
                "building it here runs code from {}",
                count(locked.len() + 1, "package")
            ),
        ),
    );
    if let Some(needs) = &version.rust_version {
        let have = toolchain::command_on_path("rustc")
            .and_then(|mut rustc| rustc.arg("--version").output().ok());
        let have = have.map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .split(' ')
                .nth(1)
                .unwrap_or_default()
                .to_string()
        });
        let number = |text: &str| -> Option<(u32, u32)> {
            let mut parts = text.split('.');
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        };
        if let Some(have) = have
            && number(&have)
                .zip(number(needs))
                .is_some_and(|(have, needs)| have < needs)
        {
            return Err(Stop::new(
                StopCode::CannotRunHere,
                format!("it needs Rust {needs}, and this computer has {have}"),
            )
            .next("rustup update stable")
            .into());
        }
    }
    let mut files = vec![root];
    files.extend(locked.iter().map(|(package, checksum)| FilePin {
        name: format!("{}@{}", package.name, package.version),
        digest: format!("sha256:{checksum}"),
    }));
    files.sort();
    files.dedup();
    // all of them now, so the size is real and building needs no network
    let locations = addresses(&files);
    let bytes = cache.fetch_all(&files, &locations, None)?;
    let mut packages: Vec<PackagePin> = locked.into_iter().map(|(package, _)| package).collect();
    packages.push(PackagePin {
        name: tool.name.clone(),
        version: version.num.clone(),
    });
    packages.sort();
    Ok(Resolved {
        command,
        contents: Contents {
            tool: tool.id(),
            version: version.num.clone(),
            commands,
            files,
            packages,
            runtime: None,
            platform: platform(),
            scripts: false,
            builds: true,
            recipe: BTreeMap::from([(LOCK.to_string(), lock), ("crate".to_string(), digest)]),
        },
        locations,
        facts: Facts {
            publisher: Publisher {
                name: version
                    .published_by
                    .as_ref()
                    .map(|account| account.login.clone()),
                proof: if version.published_by.is_some() {
                    Proof::Reported
                } else {
                    Proof::Unknown
                },
                first_release: answer
                    .about
                    .created_at
                    .as_deref()
                    .and_then(time::parse_rfc3339),
                ..Publisher::default()
            },
            description: answer.about.description.as_deref().map(one_line),
            published_at: version.at(),
            download_bytes: Some(bytes),
            licence: version.license.clone(),
            repository: answer.about.repository,
            readable: Some("yes".to_string()),
            notices,
            read_at: time::unix_now(),
            ..Facts::default()
        },
    })
}

pub fn prepare(
    tool: &ToolRef,
    resolved: &Resolved,
    cache: &FileCache,
    root: &Path,
) -> Result<Prepared> {
    let contents = &resolved.contents;
    let recipe = |key: &str| {
        contents
            .recipe
            .get(key)
            .map(String::as_str)
            .unwrap_or_default()
    };
    let digest = recipe("crate");
    clean::hold(cache.paths())?;
    cache.fetch_all(&contents.files, &addresses(&contents.files), None)?;
    let work = tempfile::Builder::new()
        .prefix("build-")
        .tempdir_in(root.parent().unwrap_or(root))
        .map_err(home::io(root, "making room beside"))?;
    let dir = unpack(cache, digest, work.path())?;
    let lock = dir.join(LOCK);
    fs::write(&lock, recipe(LOCK)).map_err(home::io(&lock, "writing"))?;
    let crates = lay_out(cache, &contents.files, work.path())?;
    let crates = toml::Value::String(crates.display().to_string());
    report::step(format!(
        "Building {} with Cargo. This can take a few minutes",
        tool.id()
    ));
    let mut build = command(cache, &dir)?;
    // locked means Cargo stops when a hash or version differs from the list
    build
        .args([
            "install",
            "--locked",
            "--offline",
            "--quiet",
            "--no-track",
            "--path",
            ".",
        ])
        .args(["--config", "source.crates-io.replace-with='nodget'"])
        .arg("--config")
        .arg(format!("source.nodget.directory={crates}"))
        .arg("--root")
        .arg(root)
        .arg("--target-dir")
        .arg(work.path().join("target"));
    run(build)?;
    let commands = contents
        .commands
        .iter()
        .map(|name| {
            let file = if cfg!(windows) {
                format!("bin/{name}.exe")
            } else {
                format!("bin/{name}")
            };
            (name, file)
        })
        // features can leave a program out
        .filter(|(_, file)| root.join(file).is_file())
        .map(|(name, file)| {
            (
                name.clone(),
                Start {
                    program: format!("{{}}/{file}"),
                    args: Vec::new(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    if commands.is_empty() {
        return Err(Stop::new(
            StopCode::CannotRunHere,
            "Cargo built it but made no command",
        )
        .into());
    }
    Ok(Prepared {
        engine: "cargo".to_string(),
        commands,
        env: BTreeMap::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::locked;

    #[test]
    fn a_crate_that_needs_a_git_checkout_is_refused() {
        let good = "[[package]]\nname='me'\nversion='1.0.0'\n[[package]]\nname='a'\nversion='1.0.0'\nsource='registry+https://github.com/rust-lang/crates.io-index'\nchecksum='ab'\n";
        assert_eq!(locked(good).unwrap().len(), 1);
        let bad = "[[package]]\nname='a'\nversion='1.0.0'\nsource='git+https://example.test/a#1'\n";
        assert!(locked(bad).is_err());
    }
}
