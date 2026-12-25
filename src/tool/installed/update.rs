//! `nodget update`: find the newer one, compare, then switch the record over.

use serde::Serialize;
use serde_json::json;

use super::{
    Held, Installed, SCHEMA, is_our_shim, not_installed, paths, read, rows, save, shim_path,
    write_shim,
};
use crate::{
    contract::{Stop, StopCode, answer, stop},
    display::{shell_quote, terminal_safe},
    error::Result,
    install::legacy,
    time,
    tool::{
        adapter::{self, Options},
        ask,
        changes::changes,
        clean,
        flow::Session,
        model,
        plan::{Action, Plan},
        spec::{self, Origin, Parsed},
    },
};

pub struct UpdateRequest {
    pub name: Option<String>,
    pub check: bool,
    pub yes: bool,
}

#[derive(Debug, Serialize)]
struct Outcome {
    name: String,
    from: String,
    to: String,
    /// `current`, `available`, `updated`, `needs_approval` or `failed`
    result: &'static str,
    changes: Vec<model::Change>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    next: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
}

pub fn update(request: UpdateRequest) -> Result<String> {
    let session = Session::open()?;
    if let Some(name) = &request.name {
        let outcome = update_one(&session, name, &request)?;
        return answer(
            &json!({"schema": "nodget.update/1", "tools": [&outcome]}),
            || outcome_text(&outcome),
        );
    }
    let names: Vec<String> = rows(&session)?.into_iter().map(|row| row.name).collect();
    let mut outcomes = Vec::new();
    let mut first_failure = None;
    for name in &names {
        match update_one(&session, name, &request) {
            Ok(outcome) => outcomes.push(outcome),
            Err(error) => {
                let waits = crate::contract::stop_code(&error) == Some(StopCode::NeedsApproval);
                let (plan, next) = match &error {
                    crate::error::NodgetError::Stop(stop) => (
                        stop.detail
                            .get("plan")
                            .and_then(|plan| plan.as_str().map(str::to_string)),
                        stop.next.clone(),
                    ),
                    _ => (None, Vec::new()),
                };
                outcomes.push(Outcome {
                    name: name.clone(),
                    from: String::new(),
                    to: String::new(),
                    result: if waits { "needs_approval" } else { "failed" },
                    changes: Vec::new(),
                    message: Some(crate::render_error(&error)),
                    plan,
                    next,
                });
                first_failure.get_or_insert(crate::contract::stop_code(&error));
            }
        }
    }
    let document = json!({"schema": "nodget.update/1", "tools": outcomes});
    let text = if outcomes.is_empty() {
        "No tools installed.".to_string()
    } else {
        outcomes
            .iter()
            .map(outcome_text)
            .collect::<Vec<_>>()
            .join("\n")
    };
    match first_failure {
        None => answer(&document, || text),
        Some(code) => {
            if !crate::contract::json_mode() {
                crate::display::write_stdout(&format!("{text}\n"))?;
            }
            Err(Stop::new(
                code.unwrap_or(StopCode::CannotRunHere),
                "some tools were not updated. The versions you had still work",
            )
            .with("tools", outcomes)
            .into())
        }
    }
}

fn outcome_text(outcome: &Outcome) -> String {
    let name = terminal_safe(&outcome.name);
    let (from, to) = (
        ask::short_version(&outcome.from),
        ask::short_version(&outcome.to),
    );
    let same = from == to;
    let mut lines = vec![match outcome.result {
        "available" if same => {
            format!("{name} {to} is the newest, and what it needs has newer versions")
        }
        "updated" if same => {
            format!(
                "{name} {to} has newer versions of what it needs. `nodget undo {name}` goes back"
            )
        }
        "current" => format!("{name} {to} is up to date"),
        "available" => format!("{name} {from} -> {to} is available"),
        "updated" => format!("{name} {from} -> {to}. `nodget undo {name}` goes back"),
        _ => format!(
            "{name}: {}",
            outcome.message.as_deref().unwrap_or("was not updated")
        ),
    }];
    lines.extend(
        outcome
            .next
            .iter()
            .map(|next| format!("  Next: {}", terminal_safe(next))),
    );
    for change in &outcome.changes {
        let mark = if change.risky { "!" } else { "-" };
        lines.push(format!("  {mark} {}", terminal_safe(&change.text)));
    }
    lines.join("\n")
}

fn update_one(session: &Session, name: &str, request: &UpdateRequest) -> Result<Outcome> {
    let old = match read(&session.home, name)? {
        Some(record) => record,
        None => return convert(session, name, request),
    };
    let mut wanted = match spec::parse(&old.tool)? {
        Parsed::Tool(tool) => tool,
        _ => return Err(not_installed(name)),
    };
    wanted.requested = Some(old.follow.clone().unwrap_or_else(|| "latest".to_string()));
    if wanted.origin == Origin::Git {
        wanted.requested = old.follow.clone();
    }
    let contents = &old.current.resolved.contents;
    let options = Options {
        command: Some(old.current.resolved.command.clone()),
        allow_scripts: contents.scripts,
        engine: old.engine.clone(),
        min_age: session.rules.min_age_seconds(),
        limits: None,
    };
    let from = old.version().to_string();
    let mut resolved = match adapter::resolve(&wanted, &options, &session.rules) {
        // everything newer is too new, or everything is
        Err(error) if crate::contract::stop_code(&error) == Some(StopCode::NeedsApproval) => {
            wanted.requested = Some(from.clone());
            adapter::resolve(&wanted, &options, &session.rules).map_err(|_| error)?;
            old.current.resolved.clone()
        }
        answer => answer?,
    };
    let mut changes = changes(&old.current.resolved, &resolved);
    if is_older(&resolved.contents.version, &from) {
        wanted.requested = Some(from.clone());
        match adapter::resolve(&wanted, &options, &session.rules) {
            // you have one that is still too new to be picked by itself
            Ok(_) => {
                resolved = old.current.resolved.clone();
                changes.clear();
            }
            Err(error) if crate::contract::stop_code(&error) == Some(StopCode::NotFound) => {
                changes.insert(
                    0,
                    model::Change {
                        kind: "withdrawn".to_string(),
                        risky: false,
                        text: format!("{from} is no longer offered. It may have been taken back or refused, so do not go back to it"),
                    },
                );
            }
            Err(error) => return Err(error),
        }
    }
    let to = resolved.contents.version.clone();
    let outcome = |result| Outcome {
        next: Vec::new(),
        name: name.to_string(),
        from: from.clone(),
        to: to.clone(),
        result,
        changes: changes.clone(),
        message: None,
        plan: None,
    };
    if resolved.contents.id() == old.current.tool_id {
        return Ok(outcome("current"));
    }
    if request.check {
        return Ok(outcome("available"));
    }
    let mut plan = Plan::new(
        &session.home,
        Action::Install,
        resolved,
        Vec::new(),
        Some(name.to_string()),
        &options,
    )?;
    plan.since = Some(from.clone());
    plan.changes = changes.clone();
    plan.save(&session.home)?;
    session
        .permit(&plan, request.yes)
        .map_err(|error| update_help(error, name))?;
    let (folder, _in_use) = session.folder(&plan.resolved, old.engine.as_deref())?;
    let _lock = session.home.lock(&format!("name-{name}"))?;
    if read(&session.home, name)?.is_none_or(|now| now.current.tool_id != old.current.tool_id) {
        return moved_on(name);
    }
    let new = Installed {
        current: Held {
            tool_id: folder.built.tool_id,
            at: time::unix_now(),
            resolved: plan.resolved,
        },
        previous: Some(old.current.clone()),
        ..old.clone()
    };
    write_shim(&session.home, name)?;
    save(&session.home, &new)?;
    clean::after_change(session);
    Ok(outcome("updated"))
}

fn moved_on<T>(name: &str) -> Result<T> {
    stop(
        StopCode::Changed,
        format!(
            "{name} was changed or removed while its update was prepared, so it was left alone"
        ),
    )
}

fn is_older(new: &str, old: &str) -> bool {
    let read = |version: &str| semver::Version::parse(version.trim_start_matches('v')).ok();
    read(new).zip(read(old)).is_some_and(|(new, old)| new < old)
}

/// Approving a plan and asking for the update again finishes it.
fn update_help(error: crate::error::NodgetError, name: &str) -> crate::error::NodgetError {
    match error {
        crate::error::NodgetError::Stop(stop) if stop.code == StopCode::NeedsApproval => (*stop)
            .next(format!(
                "nodget update {}  # after it is approved",
                shell_quote(name)
            ))
            .into(),
        other => other,
    }
}

/// Move a tool an older Nodget installed over to the new layout.
fn convert(session: &Session, name: &str, request: &UpdateRequest) -> Result<Outcome> {
    let paths = paths(&session.home);
    let old = legacy::records(&paths)?
        .into_iter()
        .find(|record| record.name == name)
        .ok_or_else(|| not_installed(name))?;
    let shim = shim_path(&session.home, name);
    if shim.exists() && !is_our_shim(&shim) {
        return stop(
            StopCode::Refused,
            format!("{} was not written by Nodget, so it stays", shim.display()),
        );
    }
    let source = old.source.split("#sha512-").next().unwrap_or(&old.source);
    let source = match spec::parse(source)? {
        Parsed::Bare(name) => format!("npm:{name}"),
        _ => source.to_string(),
    };
    let tool = session.exact_tool(&source, Action::Install)?;
    let plan = session.plan(
        Action::Install,
        &tool,
        Vec::new(),
        Some(name.to_string()),
        Options::default(),
    )?;
    let outcome = |result| Outcome {
        next: Vec::new(),
        name: name.to_string(),
        from: old.pinned.clone(),
        to: plan.resolved.contents.version.clone(),
        result,
        changes: Vec::new(),
        message: None,
        plan: Some(plan.id.clone()),
    };
    if request.check {
        return Ok(outcome("available"));
    }
    session
        .permit(&plan, request.yes)
        .map_err(|error| update_help(error, name))?;
    let (folder, _in_use) = session.folder(&plan.resolved, None)?;
    let _lock = session.home.lock(&format!("name-{name}"))?;
    if read(&session.home, name)?.is_some() || !paths.record_path(name).exists() {
        return moved_on(name);
    }
    let record = Installed {
        schema: SCHEMA.to_string(),
        name: name.to_string(),
        tool: plan.resolved.contents.tool.clone(),
        follow: tool.requested.clone(),
        engine: None,
        current: Held {
            tool_id: folder.built.tool_id,
            at: time::unix_now(),
            resolved: plan.resolved.clone(),
        },
        previous: None,
    };
    save(&session.home, &record)?;
    write_shim(&session.home, name)?;
    Ok(outcome("updated"))
}
