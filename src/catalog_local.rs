use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

use crate::{
    catalog::{CatalogAction, CatalogCandidate, Compatibility, HostPlatform},
    display::shell_quote,
    error::{NodgetError, Result},
    toolchain,
};

/// A local catalog command should be quick. It reads an already-present package
/// database or cache, never asks a package manager to refresh it, and Nodget
/// stops it after this bound.
pub const LOCAL_CATALOG_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const LOCAL_CATALOG_OUTPUT_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceProvider {
    System,
    AptCache,
    PacmanCache,
    Flatpak,
    Snap,
    Cargo,
    Python,
    NpmGlobal,
}

impl DeviceProvider {
    pub fn available(self, host: &HostPlatform) -> bool {
        match self {
            Self::System => system_database(host).is_some(),
            Self::AptCache => host.os == "linux" && toolchain::exists_on_path("apt-cache"),
            Self::PacmanCache => host.os == "linux" && toolchain::exists_on_path("pacman"),
            Self::Flatpak => toolchain::exists_on_path("flatpak"),
            Self::Snap => host.os == "linux" && toolchain::exists_on_path("snap"),
            Self::Cargo => toolchain::exists_on_path("cargo"),
            Self::Python => runtimes::python_program().is_some(),
            Self::NpmGlobal => toolchain::exists_on_path("npm"),
        }
    }

    pub fn search(
        self,
        host: &HostPlatform,
        query: &str,
        local_only: bool,
    ) -> Result<Vec<CatalogCandidate>> {
        match self {
            Self::System => system_candidates(host, query),
            Self::AptCache => apt::apt_cache_candidates(host, query),
            Self::PacmanCache => pacman_cache_candidates(host, query),
            Self::Flatpak => flatpak::flatpak_candidates(host, query, local_only),
            Self::Snap => installed_candidates(&SNAP, query),
            Self::Cargo => cargo_candidates(query),
            Self::Python => runtimes::python_candidates(query),
            Self::NpmGlobal => runtimes::npm_global_candidates(query),
        }
    }
}

struct InstalledDatabase {
    manager: &'static str,
    source: &'static str,
    origin: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    context: &'static str,
    rows: RowFormat,
    /// `{}` is replaced with the quoted package name.
    inspect: &'static str,
    runs_on: fn(&HostPlatform) -> bool,
}

#[derive(Debug, Clone, Copy)]
enum RowFormat {
    /// name, version and summary separated by tabs
    TabSummary,
    /// name then version separated by whitespace, after `header` lines
    Columns { header: usize },
    /// `name|version`
    Pipe,
}

fn on_linux(host: &HostPlatform) -> bool {
    host.os == "linux"
}

const SYSTEM_DATABASES: &[InstalledDatabase] = &[
    InstalledDatabase {
        manager: "dpkg",
        source: "Debian installed package",
        origin: "dpkg status database on this device",
        program: "dpkg-query",
        args: &[
            "-W",
            "-f=${binary:Package}\\t${Version}\\t${binary:Summary}\\n",
        ],
        context: "reading the local dpkg status database",
        rows: RowFormat::TabSummary,
        inspect: "dpkg -s {}",
        runs_on: on_linux,
    },
    InstalledDatabase {
        manager: "pacman",
        source: "Arch installed package",
        origin: "pacman local database on this device",
        program: "pacman",
        args: &["-Q"],
        context: "reading the local pacman database",
        rows: RowFormat::Columns { header: 0 },
        inspect: "pacman -Qi {}",
        runs_on: on_linux,
    },
    InstalledDatabase {
        manager: "rpm",
        source: "RPM installed package",
        origin: "RPM database on this device",
        program: "rpm",
        args: &[
            "-qa",
            "--qf",
            "%{NAME}\\t%{VERSION}-%{RELEASE}\\t%{SUMMARY}\\n",
        ],
        context: "reading the local RPM database",
        rows: RowFormat::TabSummary,
        inspect: "rpm -qi {}",
        runs_on: on_linux,
    },
    InstalledDatabase {
        manager: "Homebrew",
        source: "Homebrew installed package",
        origin: "Homebrew cellar on this device",
        program: "brew",
        args: &["list", "--versions"],
        context: "reading Homebrew installs",
        rows: RowFormat::Columns { header: 0 },
        inspect: "brew info {}",
        runs_on: |host| host.is_macos() || host.os == "linux",
    },
    InstalledDatabase {
        manager: "Chocolatey",
        source: "Chocolatey installed package",
        origin: "Chocolatey local package state on this device",
        program: "choco",
        args: &["list", "--local-only", "--limit-output", "--no-color"],
        context: "reading Chocolatey installs",
        rows: RowFormat::Pipe,
        inspect: "choco info {} --local-only",
        runs_on: HostPlatform::is_windows,
    },
];

const SNAP: InstalledDatabase = InstalledDatabase {
    manager: "snapd",
    source: "Snap installed package",
    origin: "snapd local package state on this device",
    program: "snap",
    args: &["list"],
    context: "reading installed Snap packages",
    rows: RowFormat::Columns { header: 1 },
    inspect: "snap info {}",
    runs_on: on_linux,
};

fn system_database(host: &HostPlatform) -> Option<&'static InstalledDatabase> {
    SYSTEM_DATABASES
        .iter()
        .find(|database| (database.runs_on)(host) && toolchain::exists_on_path(database.program))
}

fn system_candidates(host: &HostPlatform, query: &str) -> Result<Vec<CatalogCandidate>> {
    let database = system_database(host).ok_or_else(|| {
        NodgetError::Message(
            "no supported local system package database was found for this host".to_string(),
        )
    })?;
    installed_candidates(database, query)
}

fn installed_candidates(
    database: &InstalledDatabase,
    query: &str,
) -> Result<Vec<CatalogCandidate>> {
    if !toolchain::exists_on_path(database.program) {
        return Err(NodgetError::MissingToolchain(database.program.to_string()));
    }
    let output = run_command(database.program, database.args, database.context)?;
    Ok(parse_installed_packages(database, &output, query))
}

fn pacman_cache_candidates(host: &HostPlatform, query: &str) -> Result<Vec<CatalogCandidate>> {
    if host.os != "linux" {
        return Err(NodgetError::Message(
            "the pacman source is available only on Linux hosts".to_string(),
        ));
    }
    if !toolchain::exists_on_path("pacman") {
        return Err(NodgetError::MissingToolchain("pacman".to_string()));
    }
    let pattern = literal_regex_pattern(query);
    let output = run_command(
        "pacman",
        ["-Ss", pattern.as_str()],
        "searching local pacman sync databases",
    )?;
    Ok(parse_pacman_sync_packages(&output))
}

fn cargo_candidates(query: &str) -> Result<Vec<CatalogCandidate>> {
    if !toolchain::exists_on_path("cargo") {
        return Err(NodgetError::MissingToolchain("cargo".to_string()));
    }
    let output = run_command("cargo", ["install", "--list"], "reading Cargo installs")?;
    Ok(parse_cargo_installs(&output, query))
}

pub fn run_command<I, S>(program: &str, args: I, context: &str) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_string())
        .collect();
    // Use a temporary file so large stdout cannot block the child on a full pipe.
    // The byte limit applies when reading the finished file.
    let mut stdout = tempfile::tempfile().map_err(|source| NodgetError::Io {
        context: format!("creating temporary output for {context}"),
        source,
    })?;
    let child_stdout = stdout.try_clone().map_err(|source| NodgetError::Io {
        context: format!("preparing temporary output for {context}"),
        source,
    })?;
    let mut child = toolchain::command(program)?
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(child_stdout))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|source| NodgetError::Io {
            context: format!("starting {context}"),
            source,
        })?;
    let deadline = Instant::now() + LOCAL_CATALOG_COMMAND_TIMEOUT;

    loop {
        if child
            .try_wait()
            .map_err(|source| NodgetError::Io {
                context: format!("waiting for {context}"),
                source,
            })?
            .is_some()
        {
            let status = child.wait().map_err(|source| NodgetError::Io {
                context: format!("collecting status from {context}"),
                source,
            })?;
            if !status.success() {
                return Err(NodgetError::Message(format!(
                    "{context} exited with status {}",
                    status.code().unwrap_or(1)
                )));
            }
            let size = stdout
                .metadata()
                .map_err(|source| NodgetError::Io {
                    context: format!("measuring output from {context}"),
                    source,
                })?
                .len();
            if size > LOCAL_CATALOG_OUTPUT_LIMIT {
                return Err(NodgetError::Message(format!(
                    "{context} produced more than {} MiB of catalog data",
                    LOCAL_CATALOG_OUTPUT_LIMIT / (1024 * 1024)
                )));
            }
            stdout
                .seek(SeekFrom::Start(0))
                .map_err(|source| NodgetError::Io {
                    context: format!("rewinding output from {context}"),
                    source,
                })?;
            let mut output = String::new();
            stdout
                .read_to_string(&mut output)
                .map_err(|source| NodgetError::Io {
                    context: format!("reading output from {context}"),
                    source,
                })?;
            return Ok(output);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(NodgetError::Message(format!(
                "{context} exceeded the {} second local catalog limit",
                LOCAL_CATALOG_COMMAND_TIMEOUT.as_secs()
            )));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn matches_query(query: &str, values: impl IntoIterator<Item = String>) -> bool {
    let query = query.trim().to_ascii_lowercase();
    values
        .into_iter()
        .any(|value| value.to_ascii_lowercase().contains(&query))
}

fn installed_compatibility(manager: &str) -> Compatibility {
    Compatibility::compatible(
        format!("installed through {manager} on this host"),
        Vec::new(),
    )
}

fn parse_installed_packages(
    database: &InstalledDatabase,
    output: &str,
    query: &str,
) -> Vec<CatalogCandidate> {
    let header = match database.rows {
        RowFormat::Columns { header } => header,
        RowFormat::TabSummary | RowFormat::Pipe => 0,
    };
    output
        .lines()
        .skip(header)
        .filter_map(|line| {
            let (name, version, description) = match database.rows {
                RowFormat::TabSummary => {
                    let mut fields = line.splitn(3, '\t');
                    let name = fields.next()?.trim();
                    let version = fields.next()?.trim();
                    let description = fields.next().map(str::trim);
                    (name, Some(version), description)
                }
                RowFormat::Columns { .. } => {
                    let mut fields = line.split_whitespace();
                    (fields.next()?, fields.next(), None)
                }
                RowFormat::Pipe => {
                    let (name, version) = line.split_once('|')?;
                    (name.trim(), Some(version.trim()), None)
                }
            };
            let version = version.filter(|value| !value.is_empty());
            let description = description.filter(|value| !value.is_empty());
            (!name.is_empty()
                && matches_query(
                    query,
                    [
                        name.to_string(),
                        description.unwrap_or_default().to_string(),
                    ],
                ))
            .then(|| {
                let mut information = BTreeMap::new();
                information.insert("Manager".to_string(), database.manager.to_string());
                information.insert("State".to_string(), "installed".to_string());
                CatalogCandidate {
                    source: database.source.to_string(),
                    origin: database.origin.to_string(),
                    name: name.to_string(),
                    version: version.map(str::to_string),
                    description: description.map(str::to_string),
                    homepage: None,
                    updated_at: None,
                    compatibility: installed_compatibility(database.manager),
                    information,
                    action: CatalogAction::new(
                        "Inspect",
                        database.inspect.replacen("{}", &shell_quote(name), 1),
                    ),
                }
            })
        })
        .collect()
}

#[derive(Debug, Clone)]
struct PacmanSyncPackage {
    repository: String,
    name: String,
    version: Option<String>,
    description: Option<String>,
}

fn literal_regex_pattern(query: &str) -> String {
    query.chars().fold(String::new(), |mut pattern, character| {
        if matches!(
            character,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            pattern.push('\\');
        }
        pattern.push(character);
        pattern
    })
}

fn parse_pacman_sync_packages(output: &str) -> Vec<CatalogCandidate> {
    let mut packages = Vec::<PacmanSyncPackage>::new();
    let mut current = None::<PacmanSyncPackage>;
    for line in output.lines() {
        if line.starts_with(char::is_whitespace) {
            if let Some(package) = &mut current {
                let description = line.trim();
                if !description.is_empty() {
                    package.description = Some(description.to_string());
                }
            }
            continue;
        }
        if let Some(package) = current.take() {
            packages.push(package);
        }
        let mut fields = line.split_whitespace();
        let Some(repository_name) = fields.next() else {
            continue;
        };
        let Some((repository, name)) = repository_name.split_once('/') else {
            continue;
        };
        let version = fields.next().map(str::to_string);
        if !repository.is_empty() && !name.is_empty() {
            current = Some(PacmanSyncPackage {
                repository: repository.to_string(),
                name: name.to_string(),
                version,
                description: None,
            });
        }
    }
    if let Some(package) = current {
        packages.push(package);
    }

    packages
        .into_iter()
        .map(|package| {
            let mut information = BTreeMap::new();
            information.insert("Manager".to_string(), "pacman".to_string());
            information.insert("Repository".to_string(), package.repository.clone());
            information.insert(
                "State".to_string(),
                "available in local sync database".to_string(),
            );
            CatalogCandidate {
                source: "pacman sync cache".to_string(),
                origin: format!(
                    "pacman local sync database, repository {}",
                    package.repository
                ),
                name: package.name.clone(),
                version: package.version,
                description: package.description,
                homepage: None,
                updated_at: None,
                compatibility: Compatibility::compatible(
                    "available in this host's local pacman sync database",
                    vec!["pacman and administrator privileges to install".to_string()],
                ),
                information,
                action: CatalogAction::new(
                    "Install",
                    format!("sudo pacman -S {}", shell_quote(&package.name)),
                ),
            }
        })
        .collect()
}

#[derive(Debug, Clone)]
struct CargoInstall {
    name: String,
    version: Option<String>,
    binaries: Vec<String>,
}

fn parse_cargo_installs(output: &str, query: &str) -> Vec<CatalogCandidate> {
    let mut installs = Vec::new();
    let mut current = None::<CargoInstall>;
    for line in output.lines() {
        if !line.starts_with(char::is_whitespace) && line.trim_end().ends_with(':') {
            if let Some(install) = current.take() {
                installs.push(install);
            }
            let header = line.trim().trim_end_matches(':');
            let (name, version) = header
                .rsplit_once(" v")
                .map(|(name, version)| (name.trim(), Some(version.trim().to_string())))
                .unwrap_or((header, None));
            if !name.is_empty() {
                current = Some(CargoInstall {
                    name: name.to_string(),
                    version,
                    binaries: Vec::new(),
                });
            }
        } else if let Some(install) = &mut current {
            let binary = line.trim();
            if !binary.is_empty() {
                install.binaries.push(binary.to_string());
            }
        }
    }
    if let Some(install) = current {
        installs.push(install);
    }

    installs
        .into_iter()
        .filter(|install| {
            matches_query(
                query,
                std::iter::once(install.name.clone()).chain(install.binaries.clone()),
            )
        })
        .map(|install| {
            let mut information = BTreeMap::new();
            if !install.binaries.is_empty() {
                information.insert("Binaries".to_string(), install.binaries.join(", "));
            }
            let action = install
                .binaries
                .first()
                .map(|binary| {
                    CatalogAction::new("Run", format!("{} -- <args>", shell_quote(binary)))
                })
                .unwrap_or_else(|| {
                    CatalogAction::new(
                        "Inspect",
                        format!("cargo install --list {}", shell_quote(&install.name)),
                    )
                });
            CatalogCandidate {
                source: "Cargo installed package".to_string(),
                origin: "Cargo install records on this device".to_string(),
                name: install.name,
                version: install.version,
                description: None,
                homepage: None,
                updated_at: None,
                compatibility: installed_compatibility("Cargo"),
                information,
                action,
            }
        })
        .collect()
}

mod apt;
mod flatpak;
mod runtimes;

#[cfg(test)]
mod tests;
