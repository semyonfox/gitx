//! `nodget run --sandbox`: the tool sees the system and the folder it was
//! started in, and nothing else of yours. Linux only, through bubblewrap. If
//! a limit cannot be applied, the tool does not start.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};

use super::home;
use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    toolchain,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub network: bool,
}

fn cannot(why: &str) -> NodgetError {
    Stop::new(
        StopCode::CannotRunHere,
        format!("the tool was not started, because {why}"),
    )
    .next("nodget capabilities")
    .into()
}

pub fn works_here() -> bool {
    cfg!(target_os = "linux") && toolchain::exists_on_path("bwrap")
}

/// The program that sets the limits, looked for before anyone is asked for a yes.
pub fn helper() -> Result<PathBuf> {
    if !cfg!(target_os = "linux") {
        return Err(cannot("--sandbox works only on Linux"));
    }
    toolchain::find_on_path("bwrap").ok_or_else(|| {
        Stop::new(
            StopCode::CannotRunHere,
            "nothing ran, because --sandbox and --no-network need `bwrap` from the package bubblewrap, which is not on PATH",
        )
        .with("missing", ["bwrap"])
        .next(toolchain::how_to_get("bwrap"))
        .into()
    })
}

/// The same command with everything else out of sight.
pub fn wrap(command: &Command, folder: &Path, limits: Limits) -> Result<Command> {
    let bwrap = helper()?;
    let here = env::current_dir().map_err(home::io(Path::new("."), "reading"))?;
    let user = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if here == Path::new("/") || user.starts_with(&here) {
        return Err(cannot(&format!(
            "it would have all of {}. Start it from the folder it should work in",
            here.display()
        )));
    }
    let mut limited = Command::new(&bwrap);
    limited.args([
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
    ]);
    if !limits.network {
        limited.arg("--unshare-net");
    }
    for system in [
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/etc",
        "/opt",
        "/nix/store",
    ] {
        limited.args(["--ro-bind-try", system, system]);
    }
    // where many systems keep the real resolv.conf
    limited.args([
        "--ro-bind-try",
        "/run/systemd/resolve",
        "/run/systemd/resolve",
    ]);
    limited.args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
    limited.arg("--tmpfs").arg(&user);
    let program = PathBuf::from(command.get_program());
    let real = program
        .canonicalize()
        .map_err(home::io(&program, "finding"))?;
    // node and python live in <prefix>/bin and read the rest of <prefix>
    let prefix = real
        .parent()
        .and_then(Path::parent)
        .filter(|prefix| prefix.parent().is_some() && !user.starts_with(prefix));
    // a python tool points at an interpreter kept somewhere else
    let python = fs::read_link(folder.join("root/venv/bin/python")).ok();
    let python = python
        .as_deref()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|prefix| prefix.starts_with(&user) && *prefix != user);
    for needed in [prefix, python, program.parent(), Some(folder)]
        .into_iter()
        .flatten()
    {
        limited.arg("--ro-bind").arg(needed).arg(needed);
    }
    // last, so it stays writable whatever came before
    limited
        .arg("--bind")
        .arg(&here)
        .arg(&here)
        .arg("--chdir")
        .arg(&here);
    limited.arg("--clearenv");
    let set = |name: &str| {
        command
            .get_envs()
            .find(|(known, _)| *known == name)
            .map(|(_, value)| value.map(ToOwned::to_owned))
    };
    // tokens are often kept in variables, so only harmless ones go in
    for name in [
        "PATH",
        "HOME",
        "USER",
        "LANG",
        "LC_ALL",
        "TERM",
        "COLORTERM",
        "NO_COLOR",
        "FORCE_COLOR",
        "TZ",
        "CI",
    ] {
        if set(name).is_none()
            && let Some(value) = env::var_os(name)
        {
            limited.arg("--setenv").arg(name).arg(value);
        }
    }
    for (name, value) in command.get_envs() {
        if let Some(value) = value {
            limited.arg("--setenv").arg(name).arg(value);
        }
    }
    try_it(&limited)?;
    limited.arg("--").arg(&program).args(command.get_args());
    Ok(limited)
}

/// Some systems have bubblewrap and still forbid it, so find out before
/// anything of the tool runs.
fn try_it(limited: &Command) -> Result<()> {
    let output = Command::new(limited.get_program())
        .args(limited.get_args())
        .args(["--", "/bin/sh", "-c", ":"])
        .stdin(Stdio::null())
        .output()
        .map_err(home::io(Path::new(limited.get_program()), "starting"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(cannot(&format!(
        "this system does not allow the sandbox: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}
