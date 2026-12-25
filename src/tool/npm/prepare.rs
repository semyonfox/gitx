use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    report, toolchain,
};

use super::{
    LOCK, PACKAGE,
    lock::{Entry, Lock, clean_environment, npm_command},
    loopback::{self, Loopback},
    missing, unpacked,
};
use crate::tool::{
    engine::{self, Engine},
    files::FileCache,
    folder::{self, Prepared, Start},
    home,
    model::Resolved,
    source::Login,
    spec::ToolRef,
};

pub fn prepare(
    tool: &ToolRef,
    resolved: &Resolved,
    asked: Option<&str>,
    cache: &FileCache,
    login: Option<&Login>,
    root: &Path,
) -> Result<Prepared> {
    let contents = &resolved.contents;
    let recipe = |name: &str| {
        contents.recipe.get(name).ok_or_else(|| {
            NodgetError::Message(format!("the plan for {} has no {name}", contents.tool))
        })
    };
    let lock = Lock::parse(recipe(LOCK)?)?;
    let package = recipe(PACKAGE)?;
    // anything cleaned up since the plan comes back by its hash
    cache.fetch_all(&contents.files, &resolved.locations, login)?;
    let packages: Vec<(Entry, PathBuf)> = lock
        .for_this_computer()?
        .into_iter()
        .map(|entry| {
            let path = cache.path(&entry.digest);
            (entry, path)
        })
        .collect();

    let engines = engine::candidates(asked)?;
    let mut used = None;
    let mut failure = None;
    for engine in engines {
        match install(engine, &lock, package, &packages, contents.scripts, root) {
            Ok(()) => {
                used = Some(engine);
                break;
            }
            Err(error) => {
                if asked.is_some() {
                    return Err(error);
                }
                eprintln!(
                    "note: {} could not prepare this tool, trying another engine: {}",
                    engine.as_str(),
                    crate::render_error(&error)
                );
                empty(root)?;
                failure = Some(error);
            }
        }
    }
    let Some(engine) = used else {
        return Err(failure.unwrap_or_else(|| missing("npm")));
    };
    let name = &*tool.npm_name();
    let entry = lock.root(name)?;
    let mut commands = BTreeMap::new();
    for (command, path) in entry.commands(name) {
        let relative = format!("node_modules/{name}/{}", path.trim_start_matches("./"));
        commands.insert(command, start(root, &relative)?);
    }
    Ok(Prepared {
        engine: engine.as_str().to_string(),
        commands,
        env: BTreeMap::new(),
    })
}

/// Unpack with one engine, check every file, and only then let install
/// scripts run if they were approved.
pub fn install(
    engine: Engine,
    lock: &Lock,
    package: &str,
    packages: &[(Entry, PathBuf)],
    scripts: bool,
    root: &Path,
) -> Result<()> {
    report::step(format!("Preparing the tool with {}", engine.as_str()));
    let write = |name: &str, body: &str| {
        let path = root.join(name);
        fs::write(&path, body).map_err(home::io(&path, "writing"))
    };
    let server = Loopback::serve(packages)?;
    let url = server.url();
    write(PACKAGE, package)?;
    write(
        LOCK,
        &lock.with_addresses(|entry| format!("{url}{}", loopback::file_path(&entry.digest)))?,
    )?;
    // beside the folder, so an engine can link files instead of copying them
    let scratch = tempfile::Builder::new()
        .prefix("engine-")
        .tempdir_in(root.parent().unwrap_or(root))
        .map_err(home::io(root, "making room beside"))?;
    let cache = scratch.path();
    match engine {
        Engine::Npm => {
            let mut command = npm_command(root)?;
            command
                .args(["ci", "--ignore-scripts", "--allow-git=none"])
                .args(["--no-audit", "--no-fund"])
                .arg(format!("--registry={url}/"))
                .arg(format!("--cache={}", cache.display()));
            quiet(command, engine)?;
        }
        Engine::Bun => {
            let mut command = other(engine, root, cache)?;
            command
                .args(["install", "--frozen-lockfile", "--ignore-scripts"])
                .args(["--no-progress", "--linker=hoisted"])
                .arg(format!("--registry={url}/"))
                .arg(format!("--cache-dir={}", cache.join("cache").display()));
            quiet(command, engine)?;
        }
        Engine::Pnpm => {
            let settings = [
                format!("--config.registry={url}/"),
                "--config.node-linker=hoisted".to_string(),
                "--config.package-import-method=copy".to_string(),
                format!("--config.store-dir={}", cache.join("store").display()),
                format!("--config.cache-dir={}", cache.join("cache").display()),
            ];
            let mut import = other(engine, root, cache)?;
            import.arg("import").args(&settings);
            quiet(import, engine)?;
            let mut command = other(engine, root, cache)?;
            command
                .args(["install", "--frozen-lockfile", "--ignore-scripts"])
                .args(&settings);
            quiet(command, engine)?;
        }
    }
    unpacked::remove_markers(root);
    unpacked::check(root, packages)?;
    if scripts {
        report::step("Running the install scripts you approved");
        let mut command = npm_command(root)?;
        command
            .args(["rebuild", "--foreground-scripts", "--ignore-scripts=false"])
            .arg("--dangerously-allow-all-scripts")
            .arg(format!("--cache={}", cache.display()));
        quiet(command, Engine::Npm)?;
    }
    for name in [
        LOCK,
        "pnpm-lock.yaml",
        "bun.lock",
        "bun.lockb",
        ".nodget-npmrc",
        ".nodget-global-npmrc",
    ] {
        let _ = fs::remove_file(root.join(name));
    }
    Ok(())
}

fn other(engine: Engine, root: &Path, cache: &Path) -> Result<Command> {
    let mut command =
        toolchain::command_on_path(engine.as_str()).ok_or_else(|| missing(engine.as_str()))?;
    command.current_dir(root);
    clean_environment(&mut command);
    let empty = cache.join("empty-npmrc");
    fs::write(&empty, "").map_err(home::io(&empty, "writing"))?;
    // both read settings from the home folder, so give them an empty one
    command
        .env("HOME", cache)
        .env("USERPROFILE", cache)
        .env("XDG_CONFIG_HOME", cache.join("config"))
        .env("npm_config_userconfig", &empty)
        .env("BUN_INSTALL_CACHE_DIR", cache.join("cache"))
        .env("DO_NOT_TRACK", "1")
        .env("CI", "1");
    Ok(command)
}

fn quiet(mut command: Command, engine: Engine) -> Result<()> {
    report::detail(format!("{} {:?}", engine.as_str(), command.get_args()));
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|source| NodgetError::Io {
            context: format!("running {}", engine.as_str()),
            source,
        })?;
    if output.status.success() {
        return Ok(());
    }
    let mut said = String::from_utf8_lossy(&output.stderr).into_owned();
    if said.trim().is_empty() {
        said = String::from_utf8_lossy(&output.stdout).into_owned();
    }
    let lines: Vec<_> = said
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(6)..].join("\n");
    Err(Stop::new(
        StopCode::CannotRunHere,
        format!("{} could not prepare the files: {tail}", engine.as_str()),
    )
    .into())
}

fn empty(root: &Path) -> Result<()> {
    fs::remove_dir_all(root).map_err(home::io(root, "emptying"))?;
    fs::create_dir(root).map_err(home::io(root, "creating"))
}

/// Start a command file the way its first line asks, with the Node this
/// computer has now instead of whatever PATH holds later.
fn start(root: &Path, relative: &str) -> Result<Start> {
    let path = folder::inside(root, relative)?;
    let inside = format!("{{}}/{relative}");
    let head = read_start(&path)?;
    let direct = Start {
        program: inside.clone(),
        args: Vec::new(),
    };
    let node = |arguments: Vec<String>| -> Result<Start> {
        let program = toolchain::find_on_path("node").ok_or_else(|| missing("node"))?;
        Ok(Start {
            program: program.display().to_string(),
            args: arguments.into_iter().chain([inside.clone()]).collect(),
        })
    };
    let Some(line) = head.strip_prefix("#!") else {
        let script = [".js", ".cjs", ".mjs"]
            .iter()
            .any(|extension| relative.ends_with(extension));
        if script {
            return node(Vec::new());
        }
        make_executable(&path)?;
        return Ok(direct);
    };
    let mut words = line.split_whitespace().map(str::to_string).peekable();
    let mut program = words.next().unwrap_or_default();
    if program.ends_with("/env") {
        words.next_if(|word| word == "-S");
        program = words.next().unwrap_or_default();
    }
    let program = program.rsplit('/').next().unwrap_or_default().to_string();
    if program == "node" || program == "nodejs" {
        return node(words.collect());
    }
    if cfg!(windows) {
        let found = toolchain::find_on_path(&program).ok_or_else(|| missing(&program))?;
        return Ok(Start {
            program: found.display().to_string(),
            args: words.chain([inside]).collect(),
        });
    }
    make_executable(&path)?;
    Ok(direct)
}

fn read_start(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut head = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(256).read_to_end(&mut head))
        .map_err(home::io(path, "opening the command"))?;
    let head = String::from_utf8_lossy(&head);
    Ok(head.lines().next().unwrap_or_default().to_string())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .map_err(home::io(path, "making executable"))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}
