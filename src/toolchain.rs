use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    display::terminal_safe,
    error::{GitxError, Result},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainStatus {
    pub name: &'static str,
    pub version: Option<String>,
}

pub fn detect_all() -> Vec<ToolchainStatus> {
    [
        "git", "node", "bun", "deno", "python3", "python", "npm", "pnpm", "yarn",
    ]
    .into_iter()
    .map(detect)
    .collect()
}

pub fn detect(name: &'static str) -> ToolchainStatus {
    let version = command(name)
        .ok()
        .and_then(|mut command| command.arg("--version").output().ok())
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|version| !version.is_empty());

    ToolchainStatus { name, version }
}

/// Cheap PATH lookup for binaries whose `--version` behavior varies,
/// such as `sh` and `git`.
pub fn exists_on_path(name: &str) -> bool {
    find_on_path(name).is_some()
}

/// The first executable called `name` on PATH.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    let path = find_in_dirs(name, env::split_paths(&paths))?;
    if cfg!(windows) {
        return std::path::absolute(path).ok();
    }
    Some(path)
}

pub(crate) fn find_in_dirs(
    name: &str,
    mut dirs: impl Iterator<Item = impl AsRef<Path>>,
) -> Option<PathBuf> {
    if cfg!(windows) && Path::new(name).extension().is_none() {
        // npm may ship an extensionless shell script beside npm.cmd
        let extensions = env::var_os("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
        let extensions = extensions.to_string_lossy();
        return dirs.find_map(|dir| {
            extensions
                .split(';')
                .map(str::trim)
                .filter(|ext| ext.starts_with('.') && ext.len() > 1)
                .map(|ext| dir.as_ref().join(format!("{name}{ext}")))
                .find(|path| is_executable(path))
        });
    }
    dirs.map(|dir| dir.as_ref().join(name))
        .find(|path| is_executable(path))
}

pub(crate) fn command_on_path(name: &str) -> Option<Command> {
    let path = find_on_path(name)?;
    Some(if cfg!(windows) {
        Command::new(path)
    } else {
        Command::new(name)
    })
}

pub(crate) fn command(name: &str) -> Result<Command> {
    if cfg!(windows) {
        return command_on_path(name).ok_or_else(|| GitxError::MissingToolchain(name.to_string()));
    }
    Ok(Command::new(name))
}

#[cfg(unix)]
pub(crate) fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
pub(crate) fn is_executable(path: &Path) -> bool {
    path.is_file()
}

pub fn render_doctor() -> String {
    let mut output = vec!["GitX doctor:".to_string()];

    for toolchain in detect_all() {
        output.push(format!(
            "  {:<5} {}",
            toolchain.name,
            toolchain
                .version
                .as_deref()
                .map(terminal_safe)
                .unwrap_or_else(|| "not found".to_string())
        ));
    }

    output.join("\n")
}
