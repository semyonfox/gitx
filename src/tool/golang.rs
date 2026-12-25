//! Go programs. Go's public log fixes the exact source of every version, and
//! the compiler builds it here without running any of it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::Deserialize;

use crate::{
    cache::CachePaths,
    contract::{Stop, StopCode},
    error::Result,
    git, report, time, toolchain,
};

use super::{
    adapter::{Options, choose_command},
    clean,
    files::FileCache,
    folder::{Prepared, Start},
    home,
    model::{
        Contents, Facts, FilePin, Notice, PackagePin, Publisher, Resolved, Runtime, Weight,
        platform,
    },
    spec::ToolRef,
};

const MOD: &str = "go.mod";
const SUM: &str = "go.sum";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Module {
    path: String,
    version: String,
    time: Option<String>,
    #[serde(default)]
    versions: Vec<String>,
}

impl Module {
    fn at(&self) -> Option<u64> {
        self.time.as_deref().and_then(time::parse_rfc3339)
    }
}

struct Go<'a> {
    cache: &'a FileCache,
    dir: &'a Path,
}

impl Go<'_> {
    fn command(&self) -> Result<Command> {
        let mut command = toolchain::command_on_path("go").ok_or_else(|| {
            Stop::new(
                StopCode::CannotRunHere,
                "Go tools are built here, and `go` is not on PATH",
            )
            .with("missing", ["go"])
            .next(toolchain::how_to_get("go"))
        })?;
        let root = self.cache.paths().root().join("go");
        self.cache.paths().ensure_managed_dir(&root)?;
        command
            .current_dir(self.dir)
            .env("GOPATH", &root)
            .env("GOMODCACHE", root.join("mod"))
            .env("GOCACHE", root.join("build"))
            .env("GOWORK", "off")
            // never fetches another compiler, and never calls the C one
            .env("GOTOOLCHAIN", "local")
            .env("CGO_ENABLED", "0")
            .env_remove("GOFLAGS")
            .env_remove("GOOS")
            .env_remove("GOARCH")
            .env_remove("GOBIN");
        Ok(command)
    }

    fn run(&self, args: &[&str]) -> Result<String> {
        report::detail(format!("go {}", args.join(" ")));
        let output = self
            .command()?
            .args(args)
            .output()
            .map_err(home::io(self.dir, "running go in"))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<_> = said
            .lines()
            .filter(|line| !line.starts_with("go: downloading"))
            .collect();
        let tail = tail[tail.len().saturating_sub(4)..].join(" ");
        let code = if [
            "dial tcp",
            "no such host",
            "Could not resolve host",
            "timeout",
            "connection refused",
            "429 Too Many Requests",
            "500 Internal Server Error",
            "502 Bad Gateway",
            "503 Service Unavailable",
            "504 Gateway Timeout",
        ]
        .iter()
        .any(|sign| said.contains(sign))
        {
            StopCode::SourceUnreachable
        } else if [
            "404 Not Found",
            "410 Gone",
            "unknown revision",
            "not found",
            "no matching versions",
            "malformed module path",
            "invalid github.com import path",
            "does not contain package",
            // GitHub asks who you are instead of saying it is not there
            "could not read Username",
        ]
        .iter()
        .any(|sign| said.contains(sign))
        {
            StopCode::NotFound
        } else if said.contains("checksum mismatch") {
            StopCode::HashMismatch
        } else {
            StopCode::CannotRunHere
        };
        Err(Stop::new(code, format!("go could not do this: {tail}")).into())
    }

    fn module(&self, module: &str, version: &str, versions: bool) -> Result<Module> {
        let query = format!("{module}@{version}");
        let mut args = vec!["list", "-m", "-json"];
        if versions {
            args.push("-versions");
        }
        args.push(&query);
        let answer = self.run(&args)?;
        serde_json::from_str(&answer).map_err(|source| crate::error::NodgetError::Json {
            context: "reading Go's answer".to_string(),
            source,
        })
    }

    /// `golang.org/x/tools` for `golang.org/x/tools/cmd/goimports`.
    fn owning_module(&self, package: &str, version: &str) -> Result<Module> {
        let mut path = package;
        loop {
            match self.module(path, version, true) {
                Ok(module) => return Ok(module),
                Err(error) if crate::contract::stop_code(&error) == Some(StopCode::NotFound) => {}
                Err(error) => return Err(error),
            }
            path = match path.rsplit_once('/') {
                Some((parent, _)) if parent.contains('/') || parent.contains('.') => parent,
                _ => break,
            };
        }
        if version != "latest" {
            let newest = self.owning_module(package, "latest")?;
            return Err(Stop::new(
                StopCode::NotFound,
                format!(
                    "go:{package} has no version {version}. The newest is {}",
                    newest.version
                ),
            )
            .into());
        }
        Err(Stop::new(
            StopCode::NotFound,
            format!("Go knows no program at {package}"),
        )
        .next(format!(
            "nodget search {} --source go",
            package.rsplit('/').next().unwrap_or(package)
        ))
        .into())
    }
}

/// The version to use, passing over ones that came out today.
fn choose(
    go: &Go<'_>,
    tool: &ToolRef,
    options: &Options,
    notices: &mut Vec<Notice>,
) -> Result<Module> {
    let wanted = tool.requested.as_deref().unwrap_or("latest");
    // people write 1.2.3, Go only knows v1.2.3
    let wanted = if wanted.starts_with(|first: char| first.is_ascii_digit()) && wanted.contains('.')
    {
        format!("v{wanted}")
    } else {
        wanted.to_string()
    };
    let newest = go.owning_module(&tool.name, &wanted)?;
    let now = time::unix_now();
    let is_new = |module: &Module| {
        module
            .at()
            .is_some_and(|at| now.saturating_sub(at) < options.min_age)
    };
    if !is_new(&newest) {
        return Ok(newest);
    }
    if wanted != "latest" {
        notices.push(Notice::new(
            "new",
            Weight::Ask,
            format!(
                "{} came out very recently. Most bad releases are caught in the first day",
                newest.version
            ),
        ));
        return Ok(newest);
    }
    for version in newest
        .versions
        .iter()
        .rev()
        .filter(|version| !version.contains('-') && **version != newest.version)
        .take(5)
    {
        let older = go.module(&newest.path, version, false)?;
        if !is_new(&older) {
            notices.push(Notice::new(
                "waiting",
                Weight::Info,
                format!(
                    "{0} is out but very new, so it was skipped. Add @{0} to the name to use it now",
                    newest.version
                ),
            ));
            return Ok(older);
        }
    }
    Err(Stop::new(
        StopCode::NeedsApproval,
        format!(
            "every release of {} is very new. Name {} to allow it",
            tool.id(),
            newest.version
        ),
    )
    .next(format!("nodget plan run {}@{}", tool.id(), newest.version))
    .into())
}

/// What Go itself calls the program: the last part that is not `v2`.
fn command_name(package: &str) -> String {
    let is_major = |part: &str| {
        part.strip_prefix('v')
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
    };
    let mut parts = package.rsplit('/');
    let last = parts.next().unwrap_or(package);
    if is_major(last) {
        parts.next().unwrap_or(last)
    } else {
        last
    }
    .to_string()
}

/// Where Go keeps the one file it downloads for a package. Capitals are
/// written as `!` and the small letter.
fn zip(downloads: &Path, package: &PackagePin) -> PathBuf {
    let escaped = |text: &str| {
        text.chars().fold(String::new(), |mut output, character| {
            if character.is_ascii_uppercase() {
                output.push('!');
            }
            output.push(character.to_ascii_lowercase());
            output
        })
    };
    downloads
        .join(escaped(&package.name))
        .join("@v")
        .join(format!("{}.zip", escaped(&package.version)))
}

/// Everything Go keeps for Nodget, and whether these tools need it to be built
/// again without a network.
pub fn stored(paths: &CachePaths, tools: &[&Contents]) -> Result<Vec<(PathBuf, bool)>> {
    let root = paths.root().join("go");
    let store = root.join("mod").join("cache");
    let downloads = store.join("download");
    let zips: BTreeSet<PathBuf> = tools
        .iter()
        .flat_map(|contents| &contents.packages)
        .map(|package| zip(&downloads, package))
        .collect();
    if zips.is_empty() {
        return Ok(vec![(root, false)]);
    }
    let mut found = Vec::new();
    let mut open = vec![root.clone()];
    while let Some(dir) = open.pop() {
        for entry in git::entries(&dir)? {
            let path = entry.path();
            let is_dir = entry
                .file_type()
                .map_err(home::io(&path, "reading"))?
                .is_dir();
            if is_dir && (store.starts_with(&path) || path.starts_with(&downloads)) {
                open.push(path);
                continue;
            }
            // the rest is small, and Go reads it before it opens a zip
            let is_zip = path.extension().is_some_and(|extension| extension == "zip");
            let unpacked = dir == root.join("mod") || path == store.join("vcs");
            // `.new-` is what a killed clean-up had moved aside
            let aside = entry.file_name().to_string_lossy().starts_with(".new-");
            let spare = aside
                || unpacked
                || path == root.join("build")
                || (is_zip && !zips.contains(&path));
            found.push((path, !spare));
        }
    }
    Ok(found)
}

pub fn resolve(tool: &ToolRef, options: &Options, cache: &FileCache) -> Result<Resolved> {
    clean::hold(cache.paths())?;
    let work = tempfile::tempdir().map_err(home::io(cache.paths().root(), "making room in"))?;
    let go = Go {
        cache,
        dir: work.path(),
    };
    let write = |name: &str, body: &str| {
        fs::write(work.path().join(name), body).map_err(home::io(work.path(), "writing in"))
    };
    let read = |name: &str| fs::read_to_string(work.path().join(name)).unwrap_or_default();
    report::step("Asking Go for the full package list");
    write(MOD, "module nodget.invalid/tool\n")?;
    let mut notices = Vec::new();
    let module = choose(&go, tool, options, &mut notices)?;
    go.run(&["get", &format!("{}@{}", tool.name, module.version)])?;
    let is_program = go.run(&["list", "-f", "{{.Name}}", &tool.name])?;
    if is_program.trim() != "main" {
        return Err(Stop::new(
            StopCode::NotFound,
            format!("{} is a library. It has no command to run", tool.id()),
        )
        .into());
    }
    let used = go.run(&[
        "list",
        "-deps",
        "-f",
        "{{with .Module}}{{.Path}} {{.Version}}{{end}}",
        &tool.name,
    ])?;
    let mut packages: Vec<PackagePin> = used
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(name, version)| PackagePin {
            name: name.to_string(),
            version: version.to_string(),
        })
        .collect();
    packages.sort();
    packages.dedup();
    let sum = read(SUM);
    let downloads = cache.paths().root().join("go/mod/cache/download");
    let bytes: Option<u64> = packages
        .iter()
        .map(|package| Some(fs::metadata(zip(&downloads, package)).ok()?.len()))
        .sum();
    let files: Vec<FilePin> = packages
        .iter()
        .map(|package| {
            let line = format!("{} {} ", package.name, package.version);
            sum.lines()
                .find_map(|entry| entry.strip_prefix(&line))
                .map(|hash| FilePin {
                    name: format!("{}@{}", package.name, package.version),
                    digest: hash.to_string(),
                })
                .ok_or_else(|| {
                    Stop::new(
                        StopCode::HashMismatch,
                        format!("Go has no hash for {}", package.name),
                    )
                    .into()
                })
        })
        .collect::<Result<_>>()?;
    let version = go
        .run(&["env", "GOVERSION"])?
        .trim()
        .trim_start_matches("go")
        .to_string();
    let command = command_name(&tool.name);
    let command = choose_command(
        tool,
        std::slice::from_ref(&command),
        &command,
        options.command.as_deref(),
    )?;
    Ok(Resolved {
        contents: Contents {
            tool: tool.id(),
            version: module.version.clone(),
            commands: vec![command.clone()],
            files,
            packages,
            // a small compiler update builds the same source
            runtime: Some(Runtime { name: "go".to_string(), version: version.rsplitn(2, '.').last().unwrap_or(&version).to_string() }),
            platform: platform(),
            scripts: false,
            builds: false,
            recipe: BTreeMap::from([(MOD.to_string(), read(MOD)), (SUM.to_string(), sum)]),
        },
        command,
        locations: BTreeMap::new(),
        facts: Facts {
            publisher: Publisher {
                name: Some(module.path.split('/').take(2).collect::<Vec<_>>().join("/")),
                ..Publisher::default()
            },
            published_at: module.at(),
            download_bytes: bytes,
            repository: Some(format!("https://{}", module.path)),
            readable: Some("yes".to_string()),
            notices,
            limits: vec!["Go's public log proves everyone gets this same source. It does not say who published it".to_string()],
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
    clean::hold(cache.paths())?;
    let contents = &resolved.contents;
    let work = tempfile::tempdir().map_err(home::io(root, "making room near"))?;
    for name in [MOD, SUM] {
        let body = contents
            .recipe
            .get(name)
            .map(String::as_str)
            .unwrap_or_default();
        fs::write(work.path().join(name), body).map_err(home::io(work.path(), "writing in"))?;
    }
    report::step(format!("Building {} with Go", tool.id()));
    let go = Go {
        cache,
        dir: work.path(),
    };
    let command = contents.commands.first().cloned().unwrap_or_default();
    let file = if cfg!(windows) {
        format!("{command}.exe")
    } else {
        command.clone()
    };
    let target = root.join(&file);
    // read-only, so a package that is not in the list stops the build
    go.run(&[
        "build",
        "-mod=readonly",
        "-trimpath",
        "-buildvcs=false",
        "-o",
        &target.display().to_string(),
        &tool.name,
    ])?;
    Ok(Prepared {
        engine: "go".to_string(),
        commands: BTreeMap::from([(
            command,
            Start {
                program: format!("{{}}/{file}"),
                args: Vec::new(),
            },
        )]),
        env: BTreeMap::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::command_name;

    #[test]
    fn a_program_is_named_the_way_go_names_it() {
        assert_eq!(
            command_name("golang.org/x/tools/cmd/goimports"),
            "goimports"
        );
        assert_eq!(command_name("github.com/mikefarah/yq/v4"), "yq");
        assert_eq!(command_name("github.com/ada/v8go"), "v8go");
    }
}
