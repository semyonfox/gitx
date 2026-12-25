//! Python tools. uv works out the list, Nodget fetches and checks one wheel for
//! each package, and uv installs those files with the network off.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::Deserialize;

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    report, time, toolchain,
};

use super::{
    adapter::{Options, choose_command},
    files::FileCache,
    folder::{Prepared, Start},
    home,
    model::{
        Contents, Facts, FilePin, Notice, PackagePin, Proof, Publisher, Resolved, Runtime, Weight,
        one_line, platform,
    },
    rules::SourceConfig,
    source::Login,
    spec::ToolRef,
    wheel::{self, Tags},
};

pub mod about;

const PUBLIC: &str = "https://pypi.org/simple";
const PYTHON: &str = "python";

#[derive(Debug, Deserialize)]
struct Pylock {
    #[serde(default)]
    packages: Vec<LockedPackage>,
}

#[derive(Debug, Deserialize)]
struct LockedPackage {
    name: String,
    version: Option<String>,
    #[serde(default)]
    wheels: Vec<LockedFile>,
}

#[derive(Debug, Deserialize)]
struct LockedFile {
    url: Option<String>,
    path: Option<String>,
    #[serde(default)]
    hashes: BTreeMap<String, String>,
    #[serde(rename = "upload-time")]
    uploaded: Option<toml::value::Datetime>,
}

impl LockedFile {
    fn name(&self) -> String {
        let address = self.url.as_deref().or(self.path.as_deref()).unwrap_or("");
        let name = address.rsplit(['/', '\\']).next().unwrap_or(address);
        let name = name.split(['#', '?']).next().unwrap_or(name);
        urlencoding::decode(name).map_or_else(|_| name.to_string(), |name| name.into_owned())
    }

    fn address(&self) -> Option<String> {
        self.url.clone().or_else(|| {
            let path = std::path::absolute(self.path.as_deref()?).ok()?;
            Some(format!("file://{}", path.display()))
        })
    }

    fn uploaded_at(&self) -> Option<u64> {
        time::parse_rfc3339(&self.uploaded?.to_string())
    }
}

struct Python {
    path: PathBuf,
    /// `3.12`
    minor: String,
    full: String,
}

pub fn resolve(
    tool: &ToolRef,
    options: &Options,
    cache: &FileCache,
    source: Option<&SourceConfig>,
) -> Result<Resolved> {
    if options.allow_scripts {
        return Err(Stop::new(
            StopCode::Refused,
            "Python wheels have no install scripts, so --allow-scripts has nothing to allow",
        )
        .into());
    }
    let index = match source {
        Some(source) => source.url.clone(),
        None => std::env::var("NODGET_PYPI_INDEX").unwrap_or_else(|_| PUBLIC.to_string()),
    };
    let login = source.map(super::source::login).transpose()?.flatten();
    let exact = tool
        .requested
        .as_deref()
        .filter(|version| *version != "latest");
    let cutoff = time::unix_now().saturating_sub(options.min_age);

    // the newest Python here may have no ready-made files yet
    let mut missing = Vec::new();
    for python in pythons()? {
        // a version named by hand may be younger than the waiting time
        let lock = compile(
            tool,
            exact,
            &python,
            &index,
            login.as_ref(),
            exact.is_none().then_some(cutoff),
        )?;
        let tags = Tags::for_python(&python.minor);
        let chosen: Vec<_> = lock
            .packages
            .iter()
            .map(|package| {
                (
                    package,
                    wheel::best(&package.wheels, &tags, LockedFile::name),
                )
            })
            .collect();
        missing = chosen
            .iter()
            .filter(|(_, wheel)| wheel.is_none())
            .map(|(package, _)| package.name.clone())
            .collect();
        if missing.is_empty() {
            let chosen = chosen
                .into_iter()
                .filter_map(|(package, wheel)| Some((package, wheel?)))
                .collect();
            return finish(
                tool,
                options,
                cache,
                &python,
                chosen,
                login.as_ref(),
                &index,
            );
        }
    }
    Err(Stop::new(
        StopCode::Refused,
        format!(
            "{} has no ready-made file for this computer and Python, and building one would run its code",
            missing.join(", ")
        ),
    )
    .with("needs_building", &missing)
    .into())
}

fn finish(
    tool: &ToolRef,
    options: &Options,
    cache: &FileCache,
    python: &Python,
    chosen: Vec<(&LockedPackage, &LockedFile)>,
    login: Option<&Login>,
    index: &str,
) -> Result<Resolved> {
    let mut files = Vec::new();
    let mut packages = Vec::new();
    let mut locations = BTreeMap::new();
    let mut own = None;
    for (package, wheel) in &chosen {
        let digest = wheel
            .hashes
            .get("sha256")
            .map(|hash| format!("sha256:{hash}"))
            .ok_or_else(|| {
                Stop::new(
                    StopCode::Refused,
                    format!("{} has no sha256 hash, so it cannot be fixed", package.name),
                )
            })?;
        if let Some(address) = wheel.address() {
            locations.insert(digest.clone(), address);
        }
        let file = FilePin {
            name: wheel.name(),
            digest,
        };
        if package.name == tool.name {
            own = Some((
                package.version.clone().unwrap_or_default(),
                *wheel,
                file.clone(),
            ));
        }
        files.push(file);
        packages.push(PackagePin {
            name: package.name.clone(),
            version: package.version.clone().unwrap_or_default(),
        });
    }
    let (version, wheel, file) = own.ok_or_else(|| no_such_package(&tool.name))?;
    files.sort();
    packages.sort();
    let bytes = cache.fetch_all(&files, &locations, login)?;
    let info = wheel::read(&cache.path(&file.digest))?;
    let commands: Vec<String> = info.commands.keys().cloned().collect();
    let command = choose_command(tool, &commands, &tool.name, options.command.as_deref())?;

    let mut facts = Facts {
        description: info.summary.as_deref().map(one_line),
        licence: info.licence.clone(),
        repository: info.repository.clone(),
        published_at: wheel.uploaded_at(),
        download_bytes: Some(bytes),
        readable: Some(if info.compiled { "no" } else { "yes" }.to_string()),
        command_files: info.commands.clone(),
        limits: vec!["PyPI names an author, but not who uploaded a release".to_string()],
        read_at: time::unix_now(),
        ..Facts::default()
    };
    facts.publisher = Publisher {
        proof: if info.author.is_some() {
            Proof::Claimed
        } else {
            Proof::Unknown
        },
        // `Ada <ada@example.org>` is common, and the address helps nobody decide
        name: info
            .author
            .as_ref()
            .map(|author| author.split(" <").next().unwrap_or(author).to_string()),
        ..Publisher::default()
    };
    if index == PUBLIC {
        about::public_facts(&tool.name, &version, &mut facts);
    }
    notices(&mut facts, &version, options);
    Ok(Resolved {
        command,
        contents: Contents {
            tool: tool.id(),
            version,
            commands,
            files,
            packages,
            runtime: Some(Runtime {
                name: PYTHON.to_string(),
                version: python.minor.clone(),
            }),
            platform: platform(),
            scripts: false,
            builds: false,
            recipe: BTreeMap::new(),
        },
        locations,
        facts,
    })
}

fn notices(facts: &mut Facts, version: &str, options: &Options) {
    if let Some(at) = facts.published_at {
        let age = time::unix_now().saturating_sub(at);
        if age < options.min_age {
            facts.notices.push(Notice::new(
                "new",
                Weight::Ask,
                format!(
                    "{version} came out {} ago. Most bad releases are caught in the first day",
                    time::plain_span(age)
                ),
            ));
        }
    }
}

fn no_such_package(name: &str) -> NodgetError {
    Stop::new(
        StopCode::NotFound,
        format!("PyPI has no package called `{name}`"),
    )
    .next(format!(
        "nodget search {}",
        crate::display::shell_quote(&name.replace('-', " "))
    ))
    .into()
}

fn uv() -> Result<Command> {
    let mut command = toolchain::command_on_path("uv").ok_or_else(|| {
        NodgetError::from(
            Stop::new(
                StopCode::CannotRunHere,
                "Python tools need `uv`, which is not on PATH",
            )
            .with("missing", ["uv"])
            .next(toolchain::how_to_get("uv")),
        )
    })?;
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        let steers = (upper.starts_with("UV_") && upper != "UV_PYTHON_INSTALL_DIR")
            || upper.starts_with("PIP_")
            || matches!(upper.as_str(), "VIRTUAL_ENV" | "PYTHONPATH" | "PYTHONHOME");
        if steers {
            command.env_remove(name);
        }
    }
    command.args(["--no-config", "--no-progress", "--color=never"]);
    command.stdin(Stdio::null());
    Ok(command)
}

/// Older ones could unpack other files from a wheel than the ones we list
/// (CVE-2025-54368).
fn uv_is_recent() -> Result<()> {
    let output = uv()?
        .arg("--version")
        .output()
        .map_err(home::io(Path::new("uv"), "running"))?;
    let shown = String::from_utf8_lossy(&output.stdout);
    let version = shown.split_whitespace().nth(1).unwrap_or_default();
    let oldest = semver::Version::new(0, 8, 6);
    if semver::Version::parse(version).is_ok_and(|version| version >= oldest) {
        return Ok(());
    }
    Err(Stop::new(
        StopCode::CannotRunHere,
        format!(
            "Python tools need uv {oldest} or newer, and this is `{}`",
            shown.trim()
        ),
    )
    .next("uv self update")
    .into())
}

/// Pythons already here, the default first.
fn pythons() -> Result<Vec<Python>> {
    let find = |wanted: Option<&str>| -> Result<Option<Python>> {
        let mut command = uv()?;
        command.args([
            "python",
            "find",
            "--system",
            "--no-python-downloads",
            "--no-project",
        ]);
        command.args(wanted);
        let output = command
            .output()
            .map_err(home::io(Path::new("uv"), "running"))?;
        if !output.status.success() {
            return Ok(None);
        }
        let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let output = Command::new(&path)
            .args([
                "-I",
                "-c",
                "import platform; print(platform.python_version())",
            ])
            .output()
            .map_err(home::io(&path, "running"))?;
        let full = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let minor = full.split('.').take(2).collect::<Vec<_>>().join(".");
        Ok((!minor.is_empty()).then_some(Python { path, minor, full }))
    };
    let mut found: Vec<Python> = find(None)?.into_iter().collect();
    for wanted in ["3.14", "3.13", "3.12", "3.11"] {
        if found.iter().any(|python| python.minor == wanted) {
            continue;
        }
        found.extend(find(Some(wanted))?);
    }
    if found.is_empty() {
        return Err(Stop::new(
            StopCode::CannotRunHere,
            "Python tools need Python 3.9 or later, and none was found",
        )
        .with("missing", ["python3"])
        .next("uv python install 3.13")
        .into());
    }
    Ok(found)
}

fn compile(
    tool: &ToolRef,
    exact: Option<&str>,
    python: &Python,
    index: &str,
    login: Option<&Login>,
    before: Option<u64>,
) -> Result<Pylock> {
    report::step(format!(
        "Asking uv for the full package list for Python {}",
        python.full
    ));
    let work = tempfile::tempdir().map_err(home::io(&std::env::temp_dir(), "making room in"))?;
    let input = work.path().join("tool.in");
    let wanted = match exact {
        Some(version) if version.starts_with(['<', '>', '=', '~', '!']) => {
            format!("{}{version}", tool.name)
        }
        Some(version) => format!("{}=={version}", tool.name),
        None => tool.name.clone(),
    };
    fs::write(&input, wanted).map_err(home::io(&input, "writing"))?;
    let output_path = work.path().join("pylock.toml");
    let mut command = uv()?;
    command
        .current_dir(work.path())
        .args([
            "pip",
            "compile",
            "tool.in",
            "--format=pylock.toml",
            "--quiet",
        ])
        // reading an old source package can mean running its setup code
        .args(["--no-build", "--no-header", "--output-file=pylock.toml"])
        .arg(format!("--python={}", python.path.display()))
        .arg(format!("--default-index={index}"))
        .env("UV_PYTHON_DOWNLOADS", "never");
    if let Some(before) = before {
        command.arg(format!("--exclude-newer={}", time::rfc3339(before)));
    }
    if let Some(login) = login {
        command.env("UV_INDEX_DEFAULT_USERNAME", "__token__");
        command.env("UV_INDEX_DEFAULT_PASSWORD", login.token());
    }
    let output = command
        .output()
        .map_err(home::io(Path::new("uv"), "running"))?;
    if !output.status.success() {
        return Err(explain(
            tool,
            &String::from_utf8_lossy(&output.stderr),
            before,
        ));
    }
    let body = fs::read_to_string(&output_path).map_err(home::io(&output_path, "reading"))?;
    toml::from_str(&body).map_err(|error| {
        NodgetError::Message(format!(
            "uv wrote a list Nodget cannot read: {}",
            error.message()
        ))
    })
}

fn explain(tool: &ToolRef, stderr: &str, before: Option<u64>) -> NodgetError {
    let flat = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = &tool.name;
    if flat.contains(&format!("{name} was not found")) {
        return no_such_package(name);
    }
    if [
        "error sending request",
        "Failed to fetch",
        "dns error",
        "Could not connect",
    ]
    .iter()
    .any(|sign| flat.contains(sign))
    {
        return Stop::new(
            StopCode::SourceUnreachable,
            format!("could not reach PyPI for `{name}`"),
        )
        .into();
    }
    let reason = flat
        .split_once("Because ")
        .map_or(flat.as_str(), |(_, reason)| reason);
    let mut stop = Stop::new(
        if flat.contains("building") || flat.contains("no-build") {
            StopCode::Refused
        } else {
            StopCode::NotFound
        },
        format!("uv found no set of files for {tool}: {reason}"),
    );
    if let Some(before) = before {
        stop = stop.with("releases_before", time::rfc3339(before));
    }
    stop.into()
}

pub fn prepare(
    resolved: &Resolved,
    cache: &FileCache,
    login: Option<&Login>,
    root: &Path,
) -> Result<Prepared> {
    let contents = &resolved.contents;
    cache.fetch_all(&contents.files, &resolved.locations, login)?;
    report::step("Preparing the tool with uv");
    let wanted = contents
        .runtime
        .as_ref()
        .map(|runtime| runtime.version.clone())
        .unwrap_or_default();
    // uv reads a wheel's meaning from its file name, so give them back
    let wheels = tempfile::Builder::new()
        .prefix("wheels-")
        .tempdir_in(root.parent().unwrap_or(root))
        .map_err(home::io(root, "making room beside"))?;
    let mut paths = Vec::new();
    for file in &contents.files {
        let from = cache.path(&file.digest);
        let to = super::folder::inside(wheels.path(), &file.name)?;
        if fs::hard_link(&from, &to).is_err() {
            fs::copy(&from, &to).map_err(home::io(&to, "copying to"))?;
        }
        paths.push(to);
    }
    uv_is_recent()?;
    let environment = root.join("venv");
    let mut create = uv()?;
    create
        .args(["venv", "--relocatable", "--no-project", "--quiet"])
        .arg(format!("--python={wanted}"))
        .arg(&environment)
        .env("UV_PYTHON_DOWNLOADS", "never");
    run(create)?;
    let scripts = if cfg!(windows) { "Scripts" } else { "bin" };
    let python = environment.join(scripts).join(if cfg!(windows) {
        "python.exe"
    } else {
        "python"
    });
    let mut install = uv()?;
    install
        .args(["pip", "install", "--offline", "--no-index", "--no-deps"])
        .args([
            "--no-build",
            "--quiet",
            "--compile-bytecode",
            "--link-mode=copy",
        ])
        .arg(format!("--python={}", python.display()))
        .arg(format!(
            "--cache-dir={}",
            wheels.path().join("uv").display()
        ))
        .args(&paths);
    run(install)?;

    let mut commands = BTreeMap::new();
    for command in &contents.commands {
        let file = if cfg!(windows) {
            format!("{command}.exe")
        } else {
            command.clone()
        };
        let relative = format!("venv/{scripts}/{file}");
        let path = super::folder::inside(root, &relative)?;
        if !path.is_file() {
            return Err(NodgetError::Message(format!(
                "uv did not create the command `{command}`"
            )));
        }
        commands.insert(
            command.clone(),
            Start {
                program: format!("{{}}/{relative}"),
                args: Vec::new(),
            },
        );
    }
    Ok(Prepared {
        engine: "uv".to_string(),
        commands,
        env: BTreeMap::new(),
    })
}

fn run(mut command: Command) -> Result<()> {
    let output = command
        .output()
        .map_err(home::io(Path::new("uv"), "running"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(Stop::new(
        StopCode::CannotRunHere,
        format!(
            "uv could not prepare the files: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    )
    .into())
}
