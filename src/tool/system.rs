//! Homebrew, apt, dnf, pacman and winget. They install for the whole computer
//! and keep their own records, so Nodget looks a package up, shows what would
//! happen and hands over. It keeps no copy and cannot undo.

use std::{
    io::{self, BufRead, Write},
    process::{Command, Stdio},
};

use serde_json::{Value, json};

use super::{
    ask,
    model::{Facts, size},
    rules::{Answer, Rules},
    spec::{Origin, Parsed, ToolRef, parse},
};
use crate::{
    contract::{Stop, StopCode, json_mode, say},
    display::terminal_safe,
    error::{NodgetError, Result},
    toolchain,
};

struct Found {
    version: String,
    about: String,
    from: String,
    bytes: Option<u64>,
    installed: Option<String>,
    /// what installs exactly this, without `sudo`
    command: Vec<String>,
}

/// The tool, when its source is one that Nodget hands over to.
pub fn tool(input: &str) -> Option<ToolRef> {
    match parse(input) {
        Ok(Parsed::Tool(tool)) if program(tool.origin).is_some() => Some(tool),
        _ => None,
    }
}

fn program(origin: Origin) -> Option<&'static str> {
    Some(match origin {
        Origin::Brew => "brew",
        Origin::Apt => "apt-get",
        Origin::Dnf => "dnf",
        Origin::Pacman => "pacman",
        Origin::Winget => "winget",
        _ => return None,
    })
}

/// What a read-only question to the manager printed, or nothing if it said no.
fn read(program: &str, args: &[&str]) -> Result<Option<String>> {
    let output = Command::new(toolchain::find_on_path(program).unwrap_or_else(|| program.into()))
        .args(args)
        // the answers are read by their English labels
        .env("LC_ALL", "C")
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("HOMEBREW_NO_ANALYTICS", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|source| NodgetError::Io {
            context: format!("asking {program}"),
            source,
        })?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// The value of `Name : value` or `Name: value`.
fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == name)
            .then(|| value.trim())
            .filter(|value| !value.is_empty())
    })
}

fn owned(parts: &[&str]) -> Vec<String> {
    parts.iter().map(ToString::to_string).collect()
}

fn look(tool: &ToolRef) -> Result<Option<Found>> {
    let name = tool.name.as_str();
    let asked = tool.requested.as_deref();
    match tool.origin {
        Origin::Brew => brew(name),
        Origin::Apt => apt(name, asked),
        Origin::Dnf => dnf(name, asked),
        Origin::Pacman => pacman(name),
        _ => winget(name, asked),
    }
}

fn brew(name: &str) -> Result<Option<Found>> {
    let Some(text) = read("brew", &["info", "--json=v2", name])? else {
        return Ok(None);
    };
    let answer: Value = serde_json::from_str(&text).map_err(|source| NodgetError::Json {
        context: "reading Homebrew's answer".to_string(),
        source,
    })?;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let formula = &answer["formulae"][0];
    if formula.is_object() {
        return Ok(Some(Found {
            version: text(&formula["versions"]["stable"]),
            about: text(&formula["desc"]),
            from: text(&formula["tap"]),
            bytes: None,
            installed: formula["installed"][0]["version"]
                .as_str()
                .map(str::to_string),
            command: owned(&["brew", "install", "--formula", &text(&formula["full_name"])]),
        }));
    }
    let cask = &answer["casks"][0];
    Ok(cask.is_object().then(|| Found {
        version: text(&cask["version"]),
        about: text(&cask["desc"]),
        from: text(&cask["tap"]),
        bytes: None,
        installed: cask["installed"].as_str().map(str::to_string),
        command: owned(&["brew", "install", "--cask", &text(&cask["full_token"])]),
    }))
}

fn apt(name: &str, asked: Option<&str>) -> Result<Option<Found>> {
    let wanted = asked.map_or_else(|| name.to_string(), |version| format!("{name}={version}"));
    let Some(text) = read("apt-cache", &["show", "--no-all-versions", &wanted])? else {
        return Ok(None);
    };
    let Some(version) = field(&text, "Version") else {
        return Ok(None);
    };
    let installed = read(
        "dpkg-query",
        &["-W", "-f", "${db:Status-Status} ${Version}", name],
    )?;
    Ok(Some(Found {
        about: field(&text, "Description")
            .or_else(|| field(&text, "Description-en"))
            .unwrap_or_default()
            .to_string(),
        from: field(&text, "Origin")
            .unwrap_or("your apt sources")
            .to_string(),
        bytes: field(&text, "Size").and_then(|size| size.parse().ok()),
        installed: installed
            .and_then(|status| status.strip_prefix("installed ").map(str::to_string)),
        command: owned(&["apt-get", "install", &format!("{name}={version}")]),
        version: version.to_string(),
    }))
}

fn dnf(name: &str, asked: Option<&str>) -> Result<Option<Found>> {
    let wanted = asked.map_or_else(|| name.to_string(), |version| format!("{name}-{version}"));
    let format = "%{version}-%{release}\t%{downloadsize}\t%{repoid}\t%{summary}\n";
    let query = [
        "-q",
        "repoquery",
        "--latest-limit=1",
        "--queryformat",
        format,
        &wanted,
    ];
    let Some(text) = read("dnf", &query)? else {
        return Ok(None);
    };
    let mut parts = text.lines().next().unwrap_or_default().split('\t');
    let (Some(version), Some(bytes), Some(from), Some(about)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Ok(None);
    };
    let installed = read(
        "rpm",
        &["-q", "--queryformat", "%{VERSION}-%{RELEASE}\n", name],
    )?;
    Ok(Some(Found {
        version: version.to_string(),
        about: about.to_string(),
        from: from.to_string(),
        bytes: bytes.parse().ok(),
        installed: installed.and_then(|text| text.lines().next().map(str::to_string)),
        command: owned(&["dnf", "install", &format!("{name}-{version}")]),
    }))
}

fn pacman(name: &str) -> Result<Option<Found>> {
    let Some(text) = read("pacman", &["-Si", name])? else {
        return Ok(None);
    };
    let from = field(&text, "Repository").unwrap_or_default().to_string();
    let installed = read("pacman", &["-Q", name])?;
    Ok(field(&text, "Version").map(|version| Found {
        version: version.to_string(),
        about: field(&text, "Description").unwrap_or_default().to_string(),
        bytes: field(&text, "Download Size").and_then(binary_size),
        installed: installed.and_then(|text| text.split_whitespace().nth(1).map(str::to_string)),
        // never -Sy, which leaves a half-updated system
        command: owned(&["pacman", "-S", "--needed", &format!("{from}/{name}")]),
        from,
    }))
}

/// `1.50 MiB`
fn binary_size(text: &str) -> Option<u64> {
    let (number, unit) = text.split_once(' ')?;
    let times = match unit {
        "B" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    number
        .parse::<f64>()
        .ok()
        .map(|number| (number * times) as u64)
}

fn winget(name: &str, asked: Option<&str>) -> Result<Option<Found>> {
    let mut query = vec![
        "show",
        "--id",
        name,
        "--exact",
        "--source",
        "winget",
        "--disable-interactivity",
    ];
    if let Some(version) = asked {
        query.extend(["--version", version]);
    }
    let Some(text) = read("winget", &query)? else {
        return Ok(None);
    };
    // winget answers in the language of Windows, so labels may be missing
    let version = field(&text, "Version").or(asked);
    let mut command = owned(&[
        "winget", "install", "--id", name, "--exact", "--source", "winget",
    ]);
    if let Some(version) = version {
        command.extend(owned(&["--version", version]));
    }
    // without a source it also asks the Microsoft Store, which fails until
    // somebody has accepted the store's terms
    let listed = read(
        "winget",
        &[
            "list",
            "--id",
            name,
            "--exact",
            "--source",
            "winget",
            "--disable-interactivity",
        ],
    )?;
    Ok(Some(Found {
        version: version.unwrap_or("the newest").to_string(),
        about: field(&text, "Description").unwrap_or_default().to_string(),
        from: field(&text, "Publisher").unwrap_or("winget").to_string(),
        bytes: None,
        installed: listed.and(version).map(str::to_string),
        command,
    }))
}

/// apt, dnf and pacman change files that belong to the system.
fn needs_root(origin: Origin) -> bool {
    #[cfg(unix)]
    let root = rustix::process::geteuid().is_root();
    #[cfg(not(unix))]
    let root = false;
    matches!(origin, Origin::Apt | Origin::Dnf | Origin::Pacman) && !root
}

fn undo(origin: Origin) -> &'static str {
    match origin {
        Origin::Apt | Origin::Dnf => "older versions are often gone from the repositories",
        Origin::Brew => "Homebrew keeps only the newest version",
        Origin::Pacman => "pacman installs only the newest version",
        _ => "winget removes the old version first",
    }
}

pub fn install(tool: &ToolRef, yes: bool, only_plan: bool) -> Result<String> {
    let rules = Rules::load()?;
    let manager = program(tool.origin).unwrap_or_default();
    if rules.is_off(tool.origin) {
        return Err(Stop::new(
            StopCode::Refused,
            format!("your rules switch off {} tools", tool.origin),
        )
        .into());
    }
    if !toolchain::exists_on_path(manager) {
        return Err(Stop::new(
            StopCode::CannotRunHere,
            format!(
                "{} is not on this computer, so {tool} cannot be installed here",
                tool.origin
            ),
        )
        .next(format!(
            "nodget search {}",
            crate::display::shell_quote(&tool.name)
        ))
        .into());
    }
    let found = look(tool)?.ok_or_else(|| {
        let what = match &tool.requested {
            Some(version) => format!("{} {version}", tool.name),
            None => format!("package {}", tool.name),
        };
        Stop::new(StopCode::NotFound, format!("{} has no {what}", tool.origin)).next(format!(
            "nodget search {}",
            crate::display::shell_quote(&tool.name)
        ))
    })?;
    if let Some(asked) = &tool.requested
        && *asked != found.version
        && !found.version.starts_with(&format!("{asked}-"))
    {
        return Err(Stop::new(
            StopCode::NotFound,
            format!(
                "{} has {} {}, not {asked}",
                tool.origin, tool.name, found.version
            ),
        )
        .next(format!("nodget install {}", tool.id()))
        .into());
    }
    let exact = tool.at(&found.version);
    let verdict = rules.verdict(&tool.id(), None, &Facts::default());
    if verdict.answer == Answer::Deny {
        return Err(Stop::new(
            StopCode::Refused,
            format!("{exact} is not allowed: {}", verdict.reasons.join(". ")),
        )
        .into());
    }
    if found.installed.as_ref() == Some(&found.version) {
        return say(format!("{exact} is already installed by {}", tool.origin));
    }
    let mut command = found.command.clone();
    let root = needs_root(tool.origin);
    if root {
        command.insert(0, "sudo".to_string());
    }
    let line = command
        .iter()
        .map(|part| crate::display::shell_quote(part))
        .collect::<Vec<_>>()
        .join(" ");
    let agreed = verdict.answer == Answer::Allow || (yes && rules.yes_flag());
    // a password is between you and your system, so that needs you here
    let go = if only_plan {
        false
    } else if agreed && !root {
        true
    } else if ask::at_terminal() {
        eprintln!("{}", card(tool, &found, &line, root));
        confirmed()?
    } else {
        false
    };
    if !go {
        return Err(waits(tool, &found, &exact, &line, root).into());
    }
    run(&command)?;
    match look(tool)?.and_then(|found| found.installed) {
        Some(version) => say(format!(
            "{} now has {} {version}. Update and remove it there, because Nodget keeps no copy",
            tool.origin, tool.name
        )),
        None => Err(Stop::new(
            StopCode::CannotRunHere,
            format!("{manager} finished, but {} is not installed", tool.name),
        )
        .into()),
    }
}

fn waits(tool: &ToolRef, found: &Found, exact: &str, line: &str, root: bool) -> Stop {
    let why = if root {
        "it needs your system password, which only you should type"
    } else {
        "a person has to agree first"
    };
    if !json_mode() {
        eprintln!("{}\n", card(tool, found, line, root));
    }
    // the manager's own command would skip the question
    let next = format!(
        "nodget install {}",
        crate::display::shell_quote(&tool.to_string())
    );
    let message = format!("{exact} was not installed: {why}");
    Stop::new(StopCode::NeedsApproval, message).next(next).with(
        "package",
        json!({
            "tool": tool.id(), "version": found.version, "about": found.about, "from": found.from,
            "download_bytes": found.bytes, "installed": found.installed, "needs_password": root,
            "undo": false, "note": undo(tool.origin),
        }),
    )
}

fn card(tool: &ToolRef, found: &Found, line: &str, root: bool) -> String {
    let mut rows = vec![("Install", tool.at(&found.version))];
    if !found.about.is_empty() {
        rows.push(("What", found.about.clone()));
    }
    rows.push(("From", format!("{}, through {}", found.from, tool.origin)));
    if let Some(bytes) = found.bytes {
        rows.push(("Size", format!("{}, plus anything it needs", size(bytes))));
    }
    if let Some(installed) = &found.installed {
        rows.push(("Now", installed.clone()));
    }
    rows.push((
        "Reach",
        "the whole computer, for every user of it".to_string(),
    ));
    rows.push(("Undo", format!("not by Nodget. {}", undo(tool.origin))));
    rows.push(("Runs", line.to_string()));
    if root {
        rows.push((
            "Asks",
            "your system asks for your password. Nodget never sees it".to_string(),
        ));
    }
    rows.iter()
        .map(|(label, value)| format!("{label:<8}{}", terminal_safe(value)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn confirmed() -> Result<bool> {
    eprint!("[y] hand over  [n] no: ");
    let _ = io::stderr().flush();
    let mut answer = String::new();
    let _ = io::stdin().lock().read_line(&mut answer);
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Ok(true);
    }
    Err(Stop::new(StopCode::Refused, "you said no, so nothing ran").into())
}

fn run(command: &[String]) -> Result<()> {
    let mut child = Command::new(
        toolchain::find_on_path(&command[0]).unwrap_or_else(|| command[0].clone().into()),
    );
    child.args(&command[1..]);
    // the answer on stdout is Nodget's own
    child.stdout(io::stderr());
    if !ask::at_terminal() {
        child.stdin(Stdio::null());
        match command[0].as_str() {
            "apt-get" | "dnf" => drop(child.arg("-y")),
            "pacman" => drop(child.arg("--noconfirm")),
            "winget" => drop(child.args([
                "--disable-interactivity",
                "--accept-package-agreements",
                "--accept-source-agreements",
            ])),
            _ => {}
        }
    }
    let status = child.status().map_err(|source| NodgetError::Io {
        context: format!("starting {}", command[0]),
        source,
    })?;
    if status.success() {
        return Ok(());
    }
    Err(Stop::new(
        StopCode::CannotRunHere,
        format!(
            "{} stopped with {status}, and Nodget changed nothing itself",
            command[0]
        ),
    )
    .into())
}
