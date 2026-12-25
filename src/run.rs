use std::{
    path::Path,
    process::{Command, Stdio},
};

use crate::{
    contract::{Stop, StopCode},
    display::terminal_safe,
    error::{NodgetError, Result},
    inspect,
    manifest::{MANIFEST_FILE, Manifest, resolve_entry},
    preflight, prompt, report,
    source::Source,
    tool, toolchain,
};

#[derive(Debug, Clone)]
pub struct RunRequest {
    pub source: Source,
    pub args: Vec<String>,
    pub yes: bool,
    pub preview: bool,
}

/// Run a folder of yours as it is.
pub fn run_folder(request: &RunRequest) -> Result<()> {
    let path = request.source.local_path().ok_or_else(|| {
        NodgetError::Message("only a folder on this computer runs this way".to_string())
    })?;
    if !path.is_dir() {
        return Err(NodgetError::Message(format!(
            "local source `{}` is not a directory",
            path.display()
        )));
    }
    let dir = path.canonicalize().map_err(|io_error| NodgetError::Io {
        context: format!("resolving local source {}", path.display()),
        source: io_error,
    })?;
    run_tool(&dir, request)
}

fn run_tool(dir: &Path, request: &RunRequest) -> Result<()> {
    let manifest = Manifest::from_path(dir.join(MANIFEST_FILE))?;
    let entry_path = resolve_entry(dir, &manifest.entry)?;
    let warnings = inspect::tool_warnings(&request.source, None, &manifest);

    eprintln!("Nodget run preflight");
    eprintln!("Source: {}", terminal_safe(request.source.raw()));
    eprintln!("Directory: {}", terminal_safe(&dir.display().to_string()));
    for line in inspect::manifest_lines(&manifest) {
        eprintln!("{line}");
    }
    preflight::print(&warnings);
    if request.preview {
        return Ok(());
    }
    if !warnings.is_empty() && !(request.yes && tool::yes_counts()?) {
        prompt::confirm(
            "Run?",
            Stop::new(
                StopCode::NeedsApproval,
                "this folder needs a person's yes at a terminal. Nothing ran",
            ),
        )?;
    }
    report::step(format!(
        "Starting {} with {}",
        manifest.name, manifest.runtime
    ));

    let mut command = runtime_command(&manifest.runtime)?;
    // otherwise bun runs bunfig.toml preloads and .env from the caller's cwd
    let _empty_bunfig = if manifest.runtime == "bun" {
        let empty = tempfile::Builder::new()
            .suffix(".toml")
            .tempfile()
            .map_err(|source| NodgetError::Io {
                context: "creating an empty bun config".to_string(),
                source,
            })?;
        let mut config = std::ffi::OsString::from("--config=");
        config.push(empty.path());
        command.arg(config).arg("--no-env-file");
        Some(empty)
    } else {
        None
    };
    command.arg(&entry_path).args(&request.args);
    command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let status = command.status().map_err(|io_error| NodgetError::Io {
        context: format!("running entrypoint {}", entry_path.display()),
        source: io_error,
    })?;

    if status.success() {
        Ok(())
    } else {
        Err(NodgetError::ToolExit {
            command: manifest.name.clone(),
            code: status.code().unwrap_or(1),
        })
    }
}

fn runtime_command(runtime: &str) -> Result<Command> {
    let candidates: &[&str] = match runtime {
        "node" => &["node"],
        "bun" => &["bun"],
        "deno" => &["deno"],
        "python" => &["python3", "python"],
        "shell" => &["sh"],
        other => {
            return Err(NodgetError::Message(format!(
                "runtime `{other}` is not supported for execution yet"
            )));
        }
    };

    for candidate in candidates {
        if let Some(command) = toolchain::command_on_path(candidate) {
            return Ok(command);
        }
    }

    Err(NodgetError::MissingToolchain(candidates.join(", ")))
}
