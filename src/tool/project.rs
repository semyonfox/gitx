//! `nodget add` and `nodget task` hand over to what a project already uses. Nodget
//! never picks another manager for it, and never touches its lockfile.

use std::{
    collections::BTreeSet,
    env, fs,
    io::{BufRead, Cursor},
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::{Value, json};

use super::{
    child::{exit_code, finish},
    home,
    rules::Rules,
    spec::{Origin, Parsed, ToolRef, parse},
};
use crate::{
    contract::{Stop, StopCode, answer, json_mode},
    display::shell_quote,
    error::Result,
    find, prompt, toolchain,
};

/// A kind of project: its manifest, and the managers with their lockfiles.
struct Kind {
    origin: Origin,
    manifest: &'static str,
    locks: &'static [(&'static str, &'static str)],
}

const KINDS: [Kind; 4] = [
    Kind {
        origin: Origin::Npm,
        manifest: "package.json",
        locks: &[
            ("package-lock.json", "npm"),
            ("npm-shrinkwrap.json", "npm"),
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
        ],
    },
    Kind {
        origin: Origin::Pypi,
        manifest: "pyproject.toml",
        locks: &[
            ("uv.lock", "uv"),
            ("poetry.lock", "poetry"),
            ("pdm.lock", "pdm"),
        ],
    },
    Kind {
        origin: Origin::Cargo,
        manifest: "Cargo.toml",
        locks: &[("Cargo.lock", "cargo")],
    },
    Kind {
        origin: Origin::Go,
        manifest: "go.mod",
        locks: &[("go.sum", "go")],
    },
];

pub struct Add {
    pub packages: Vec<String>,
    pub dev: bool,
    pub with: Option<String>,
    pub preview: bool,
    pub yes: bool,
}

fn here() -> Result<PathBuf> {
    env::current_dir().map_err(home::io(Path::new("."), "reading"))
}

/// The nearest folder at or above this one that has the file.
fn nearest(from: &Path, file: &str) -> Option<PathBuf> {
    from.ancestors()
        .find(|folder| folder.join(file).is_file())
        .map(Path::to_path_buf)
}

fn json_file(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok())
        .unwrap_or_default()
}

/// The managers a project shows signs of. One is an answer.
fn managers(kind: &Kind, project: &Path) -> BTreeSet<&'static str> {
    // a workspace keeps its lockfile and settings in a folder above
    for folder in project.ancestors() {
        // `packageManager` is the project saying it in so many words
        if kind.origin == Origin::Npm
            && let Some(said) = json_file(&folder.join(kind.manifest))["packageManager"].as_str()
            && let Some((_, manager)) = kind
                .locks
                .iter()
                .find(|(_, manager)| said.split('@').next() == Some(manager))
        {
            return BTreeSet::from([*manager]);
        }
        let found: BTreeSet<_> = kind
            .locks
            .iter()
            .filter(|(file, _)| folder.join(file).is_file())
            .map(|(_, manager)| *manager)
            .collect();
        if !found.is_empty() {
            return found;
        }
        if folder.join(".git").exists() {
            break;
        }
    }
    BTreeSet::new()
}

fn choose(kind: &Kind, project: &Path, with: Option<&str>) -> Result<&'static str> {
    let known: BTreeSet<_> = kind.locks.iter().map(|(_, manager)| *manager).collect();
    if let Some(with) = with {
        return known
            .iter()
            .find(|manager| **manager == with)
            .copied()
            .ok_or_else(|| {
                let known: Vec<_> = known.iter().copied().collect();
                Stop::new(
                    StopCode::NotFound,
                    format!(
                        "`{with}` does not manage {} projects. Choose {}",
                        kind.origin,
                        known.join(", ")
                    ),
                )
                .into()
            });
    }
    let found = managers(kind, project);
    let found: Vec<_> = found.into_iter().collect();
    match found.as_slice() {
        [only] => Ok(only),
        [] => Ok(match kind.origin {
            Origin::Npm => "npm",
            Origin::Pypi => "uv",
            Origin::Cargo => "cargo",
            _ => "go",
        }),
        several => {
            let mut stop = Stop::new(
                StopCode::NeedsApproval,
                format!(
                    "this project has lockfiles of {}. Say which one it uses, and remove the other",
                    several.join(" and ")
                ),
            );
            for manager in several {
                stop = stop.next(format!("nodget add --with {manager} ..."));
            }
            Err(stop.into())
        }
    }
}

/// Which project a package belongs to, from its source or the only one here.
fn place(input: &str, cwd: &Path) -> Result<(&'static Kind, PathBuf, ToolRef)> {
    let (bare, tool) = match parse(input)? {
        Parsed::Tool(tool) => (!input.contains(':'), tool),
        Parsed::Bare(name) => (true, ToolRef::new(Origin::Npm, name, None)),
        Parsed::Local(_) => {
            return Err(Stop::new(
                StopCode::NotFound,
                format!("`{input}` is a folder. Add it with the project's own manager"),
            )
            .into());
        }
    };
    let origin = match tool.origin {
        Origin::Nodget => Origin::Npm,
        origin => origin,
    };
    let mut fits: Vec<_> = KINDS
        .iter()
        .filter(|kind| bare || kind.origin == origin)
        .filter_map(|kind| nearest(cwd, kind.manifest).map(|project| (kind, project)))
        .collect();
    // the innermost project is the one you are working in
    let depth = |project: &Path| project.components().count();
    let deepest = fits.iter().map(|(_, project)| depth(project)).max();
    fits.retain(|(_, project)| Some(depth(project)) == deepest);
    match fits.as_slice() {
        [(kind, project)] => {
            let tool = if bare {
                let (name, version) = match input.rsplit_once('@') {
                    Some((name, version)) if !name.is_empty() => (name, Some(version)),
                    _ => (input, None),
                };
                ToolRef::new(kind.origin, name, version.map(str::to_string))
            } else {
                tool
            };
            Ok((kind, project.clone(), tool))
        }
        [] => Err(Stop::new(
            StopCode::NotFound,
            if bare || KINDS.iter().any(|kind| kind.origin == origin) {
                format!("there is no project here to add {input} to")
            } else {
                format!("{origin} has tools, not packages for a project")
            },
        )
        .next(format!("nodget run {}", shell_quote(input)))
        .into()),
        several => {
            let mut stop = Stop::new(
                StopCode::NotFound,
                format!(
                    "this folder is more than one kind of project, so say where `{input}` comes from"
                ),
            );
            for (kind, _) in several {
                stop = stop.next(format!("nodget add {}:{input}", kind.origin));
            }
            Err(stop.into())
        }
    }
}

fn add_line(manager: &str, dev: bool) -> Vec<&'static str> {
    match (manager, dev) {
        ("npm", false) => vec!["install"],
        ("npm", true) => vec!["install", "--save-dev"],
        ("pdm" | "bun", true) => vec!["add", "-d"],
        ("poetry", true) => vec!["add", "--group", "dev"],
        // Go has no such difference
        ("go", _) => vec!["get"],
        (_, false) => vec!["add"],
        (_, true) => vec!["add", "--dev"],
    }
}

/// How to keep a manager from running install scripts, where it would.
fn without_scripts(manager: &str, project: &Path) -> &'static [&'static str] {
    // a workspace says it in a folder above, a repository ends the search
    let modern_yarn = || {
        for folder in project.ancestors() {
            let said = &json_file(&folder.join("package.json"))["packageManager"];
            if let Some(version) = said.as_str().and_then(|said| said.strip_prefix("yarn@")) {
                return version.split('.').next() != Some("1");
            }
            if folder.join(".yarnrc.yml").exists() {
                return true;
            }
            if folder.join(".git").exists() {
                break;
            }
        }
        false
    };
    match manager {
        // npm runs `prepare` for a git dependency whatever --ignore-scripts says
        "npm" => &["--ignore-scripts", "--allow-git=none"],
        "pnpm" | "bun" => &["--ignore-scripts"],
        "yarn" if modern_yarn() => &["--mode=skip-build"],
        "yarn" => &["--ignore-scripts"],
        _ => &[],
    }
}

pub fn add(request: &Add) -> Result<Option<String>> {
    let cwd = here()?;
    let rules = Rules::load()?;
    let mut chosen: Option<(&Kind, PathBuf)> = None;
    let mut names = Vec::new();
    for input in &request.packages {
        let (kind, project, tool) = place(input, &cwd)?;
        rules.forbid(&tool)?;
        if chosen
            .as_ref()
            .is_some_and(|(other, _)| other.origin != kind.origin)
        {
            return Err(Stop::new(
                StopCode::NotFound,
                "these belong to different kinds of project. Add them one kind at a time",
            )
            .into());
        }
        let name = tool.npm_name().into_owned();
        let agreed = request.yes && rules.yes_flag();
        if !agreed && let Some((_, source)) = rules.bound_source(&tool)? {
            let what = format!(
                "{} only comes from {}, and this project's own manager may look elsewhere",
                tool.id(),
                source.url
            );
            prompt::confirm(
                &format!("{what}. Is it set up for that?"),
                Stop::new(
                    StopCode::NeedsApproval,
                    format!("{what}. A person has to say it is set up for that. Nothing was added"),
                ),
            )?;
        }
        if !agreed && let Some((other, why)) = find::slip(tool.origin.as_str(), &name) {
            prompt::confirm(&format!("{name} is {why} from {other}. Add it?"), Stop::new(
                StopCode::NeedsApproval,
                format!(
                    "{name} is {why} from {other}, which far more people use. A person has to say it is the one they mean. Nothing was added"
                ),
            )
            .next(format!("nodget add {}:{other}", tool.origin)))?;
        }
        names.push(match (&tool.requested, kind.origin) {
            (Some(version), Origin::Pypi) => format!("{name}=={version}"),
            (Some(version), _) => format!("{name}@{version}"),
            (None, _) => name,
        });
        chosen = Some((kind, project));
    }
    let Some((kind, project)) = chosen else {
        return Ok(None);
    };
    let manager = choose(kind, &project, request.with.as_deref())?;
    let mut line = vec![manager.to_string()];
    line.extend(
        add_line(manager, request.dev)
            .into_iter()
            .map(str::to_string),
    );
    // nobody is here to agree to code that runs while installing
    let quiet = !super::at_terminal() && !(request.yes && rules.yes_flag());
    if quiet {
        let without = without_scripts(manager, &project);
        line.extend(without.iter().map(|flag| (*flag).to_string()));
    }
    line.extend(names);
    if request.preview {
        return preview(&line, &project).map(Some);
    }
    hand_over(&line, &project).map(|()| None)
}

fn preview(line: &[String], folder: &Path) -> Result<String> {
    answer(
        &json!({"schema": "nodget.handover/1", "command": line, "folder": folder}),
        || format!("Would run in {}:\n  {}", folder.display(), shown(line)),
    )
}

fn shown(line: &[String]) -> String {
    line.iter()
        .map(|part| shell_quote(part))
        .collect::<Vec<_>>()
        .join(" ")
}

fn hand_over(line: &[String], folder: &Path) -> Result<()> {
    let program = toolchain::find_on_path(&line[0]).ok_or_else(|| {
        Stop::new(
            StopCode::CannotRunHere,
            format!(
                "this project uses {}, which is not on this computer",
                line[0]
            ),
        )
        .next(format!("nodget search {}", line[0]))
    })?;
    if !json_mode() {
        eprintln!("{} (in {})", shown(line), folder.display());
    }
    let status = Command::new(&program)
        .args(&line[1..])
        .current_dir(folder)
        .status()
        .map_err(home::io(&program, "starting"))?;
    finish(exit_code(status), &line[0])
}

struct Task {
    name: String,
    /// what starts it, without the arguments
    line: Vec<String>,
    folder: PathBuf,
    file: &'static str,
}

/// Every task of the nearest project, the closest folder first.
fn all_tasks() -> Result<Vec<Task>> {
    let cwd = here()?;
    let mut found = Vec::new();
    let mut put = |folder: &Path, file, start: &[&str], names: Vec<String>| {
        found.extend(names.into_iter().map(|name| {
            let mut line: Vec<String> = start.iter().map(ToString::to_string).collect();
            line.push(name.clone());
            Task {
                name,
                line,
                folder: folder.to_path_buf(),
                file,
            }
        }));
    };
    if let Some(folder) = nearest(&cwd, "package.json") {
        let names = keys(&json_file(&folder.join("package.json"))["scripts"]);
        if !names.is_empty() {
            let manager = choose(&KINDS[0], &folder, None)?;
            put(&folder, "package.json", &[manager, "run"], names);
        }
    }
    if let Some(folder) = nearest(&cwd, "deno.json") {
        let names = keys(&json_file(&folder.join("deno.json"))["tasks"]);
        put(&folder, "deno.json", &["deno", "task"], names);
    }
    for file in ["justfile", "Justfile"] {
        if let Some(folder) = nearest(&cwd, file) {
            let names = targets(&folder.join(file), true);
            put(&folder, "justfile", &["just"], names);
            break;
        }
    }
    if let Some(folder) = nearest(&cwd, "Makefile") {
        let names = targets(&folder.join("Makefile"), false);
        put(&folder, "Makefile", &["make"], names);
    }
    Ok(found)
}

fn keys(value: &Value) -> Vec<String> {
    value
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default()
}

/// The names before a colon at the start of a line. `just` allows
/// parameters after the name, and `make` does not.
fn targets(path: &Path, parameters: bool) -> Vec<String> {
    let body = fs::read(path).unwrap_or_default();
    let mut found = Vec::new();
    for line in Cursor::new(body).lines().map_while(std::result::Result::ok) {
        let Some((head, rest)) = line.split_once(':') else {
            continue;
        };
        if rest.starts_with('=') || head.starts_with([' ', '\t', '#', '.']) {
            continue;
        }
        let head = head.trim_start_matches('@');
        let mut words = head.split_whitespace();
        let Some(name) = words.next() else { continue };
        let plain = name
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '-' | '_'));
        if plain && !name.starts_with('_') && (parameters || words.next().is_none()) {
            found.push(name.to_string());
        }
    }
    found.dedup();
    found
}

pub fn tasks() -> Result<String> {
    let found = all_tasks()?;
    let rows: Vec<_> = found
        .iter()
        .map(|task| json!({"name": task.name, "command": task.line, "folder": task.folder, "file": task.file}))
        .collect();
    answer(&json!({"schema": "nodget.tasks/1", "tasks": rows}), || {
        if found.is_empty() {
            return "This project has no tasks Nodget can read.".to_string();
        }
        found
            .iter()
            .map(|task| {
                format!(
                    "{:<24} {}",
                    crate::display::terminal_safe(&task.name),
                    crate::display::terminal_safe(&shown(&task.line))
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    })
}

pub fn task(name: &str, args: &[String]) -> Result<()> {
    let found = all_tasks()?;
    let Some(task) = found.iter().find(|task| task.name == name) else {
        return Err(Stop::new(
            StopCode::NotFound,
            format!("this project has no task `{name}`"),
        )
        .with(
            "tasks",
            found.iter().map(|task| &task.name).collect::<Vec<_>>(),
        )
        .next("nodget task")
        .into());
    };
    let mut line = task.line.clone();
    // npm keeps options for itself unless they come after this
    if !args.is_empty() && line[0] == "npm" {
        line.push("--".to_string());
    }
    line.extend(args.iter().cloned());
    hand_over(&line, &task.folder)
}
