//! What a person reads before saying yes.

use std::io::{self, BufRead, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
    contract::{Stop, StopCode, json_mode},
    display::{Style, colorize_stderr, terminal_safe},
    error::{GitxError, Result},
    time,
};

use super::{
    decisions::Scope,
    model::{Weight, size},
    plan::{Action, Judged, Plan},
};

/// Set while the local page is open. A person started it from a terminal, and
/// only their browser has its key.
static PAGE: AtomicBool = AtomicBool::new(false);

pub fn page_is_open() {
    PAGE.store(true, Ordering::Relaxed);
}

/// Someone is there to read and to answer here.
pub fn at_terminal() -> bool {
    !json_mode() && io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// A person is behind this, wherever they are.
pub fn person_present() -> bool {
    at_terminal() || PAGE.load(Ordering::Relaxed)
}

/// The facts a person decides on.
pub fn rows(plan: &Plan, judged: &Judged) -> Vec<(&'static str, String)> {
    let contents = &plan.resolved.contents;
    let facts = &plan.resolved.facts;
    let mut rows = Vec::new();
    if let Some(description) = &facts.description {
        rows.push(("What", description.clone()));
    }
    rows.push(("Who", facts.who()));
    if let Some(at) = facts.published_at {
        let age = time::plain_span(time::unix_now().saturating_sub(at));
        rows.push(("When", format!("{age} ago, on {}", time::plain_date(at))));
    }
    let bytes = facts
        .download_bytes
        .map_or_else(|| "unknown".to_string(), size);
    let packages = super::count(contents.packages.len().max(1), "package");
    rows.push(("Size", format!("{bytes}, {packages}")));
    let command = &plan.resolved.command;
    match &plan.name {
        Some(name) if name != command => {
            rows.push(("Command", format!("{name}, which starts its `{command}`")));
        }
        _ if contents.commands.len() > 1 => rows.push(("Command", command.clone())),
        _ => {}
    }
    rows.push(("Reach", plan.reach().to_string()));
    if !plan.args.is_empty() {
        rows.push(("With", plan.args.join(" ")));
    }
    if judged.reasons.iter().any(|reason| reason.contains("rule")) {
        rows.push(("Why ask", judged.reasons.join(". ")));
    }
    rows
}

pub fn card(plan: &Plan, judged: &Judged) -> String {
    let verb = match plan.action {
        Action::Run => "Run ",
        Action::Install => "Install ",
    };
    described(verb, plan, judged)
}

/// The card without anything being asked for.
pub fn facts(plan: &Plan, judged: &Judged) -> String {
    described("", plan, judged)
}

fn described(verb: &str, plan: &Plan, judged: &Judged) -> String {
    let contents = &plan.resolved.contents;
    let facts = &plan.resolved.facts;
    let mut lines = vec![colorize_stderr(
        Style::Heading,
        format!(
            "{verb}{} {}",
            terminal_safe(&contents.tool),
            terminal_safe(&short_version(&contents.version))
        ),
    )];
    // whatever is unusual comes first
    let mut loud: Vec<_> = facts.notices.iter().collect();
    loud.sort_by_key(|notice| std::cmp::Reverse(notice.weight));
    for notice in loud {
        let (mark, style) = match notice.weight {
            Weight::Info => ("-", Style::Muted),
            Weight::Warn | Weight::Ask => ("!", Style::Unknown),
            Weight::Refuse => ("x", Style::Incompatible),
        };
        lines.push(format!(
            "{} {}",
            colorize_stderr(style, mark),
            terminal_safe(&notice.text)
        ));
    }
    if let Some(warning) = judged.warning(plan) {
        lines.push(format!(
            "{} {}",
            colorize_stderr(Style::Unknown, "!"),
            terminal_safe(&warning)
        ));
    }
    match &plan.since {
        Some(version) => {
            lines.push(format!(
                "Different from {}, which you approved:",
                terminal_safe(&short_version(version))
            ));
            if plan.changes.is_empty() {
                lines.push("  same publisher, scripts, commands and packages".to_string());
            }
            for change in &plan.changes {
                let mark = if change.risky { "!" } else { "-" };
                lines.push(format!("  {mark} {}", terminal_safe(&change.text)));
            }
        }
        None => lines.push("First time on this computer".to_string()),
    }
    for (label, value) in rows(plan, judged) {
        lines.push(format!("{label:<8}{}", terminal_safe(&value)));
    }
    lines.join("\n")
}

/// A commit is long, and its first letters are enough to talk about it.
pub fn short_version(version: &str) -> String {
    if crate::git::is_commit_dir_name(version) {
        version[..12].to_string()
    } else {
        version.to_string()
    }
}

/// What a yes to updates covers.
pub const ROUTINE: &str = "A routine update has the same publisher, no new install scripts and no brand new packages. GitX asks again about any other";

/// Nothing but a clear yes is a yes.
pub fn ask(plan: &Plan, judged: &Judged) -> Result<Scope> {
    eprintln!("{}", card(plan, judged));
    loop {
        eprint!(
            "Go ahead?  [y] yes, this version  [a] yes, and routine updates  [n] no  [?] more: "
        );
        let _ = io::stderr().flush();
        let mut line = String::new();
        let read = io::stdin().lock().read_line(&mut line).unwrap_or(0);
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(Scope::Exact),
            "a" | "all" => return Ok(Scope::SafeUpdates),
            "?" if read > 0 => {
                eprintln!("{ROUTINE}. This one has:");
                for package in &plan.resolved.contents.packages {
                    eprintln!(
                        "  {} {}",
                        terminal_safe(&package.name),
                        terminal_safe(&package.version)
                    );
                }
                for (name, file) in &plan.resolved.facts.command_files {
                    eprintln!("  command {}: {}", terminal_safe(name), terminal_safe(file));
                }
            }
            _ => {
                return Err(Stop::new(
                    StopCode::Refused,
                    "you said no, so nothing ran and nothing was saved",
                )
                .into());
            }
        }
    }
}

/// What `--yes` gets where it does not count.
pub const YES_IS_NOT_ENOUGH: &str = "--yes is not an approval here. ";

pub fn needs_approval(plan: &Plan, judged: &Judged, said_yes: bool) -> GitxError {
    let mut stop = Stop::new(
        StopCode::NeedsApproval,
        format!(
            "{}{} needs a person's approval. Nothing ran",
            if said_yes { YES_IS_NOT_ENOUGH } else { "" },
            plan.pinned()
        ),
    )
    .next(format!("gitx approve {}", plan.id));
    if let serde_json::Value::Object(fields) = plan.document(judged) {
        for (key, value) in fields {
            if !matches!(key.as_str(), "schema" | "next" | "package_list") {
                stop.detail.insert(key, value);
            }
        }
    }
    if !json_mode() {
        eprintln!("{}\n", card(plan, judged));
    }
    stop.into()
}
