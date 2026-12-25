use std::fs;

use serde::{Deserialize, Serialize};

use crate::{error::Result, time};

use super::{
    changes::changes,
    home::{self, Home},
    model::{Resolved, Weight},
    plan::Plan,
    spec::ToolRef,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    /// these exact files
    Exact,
    /// later versions too, while nothing risky changes
    SafeUpdates,
}

/// How the yes was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Via {
    Terminal,
    Page,
    Flag,
    /// an earlier "and safe updates" that still held
    SafeUpdate,
}

/// One yes, and exactly what it was for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Decision {
    pub schema: String,
    pub tool_id: String,
    pub tool: String,
    pub version: String,
    pub scope: Scope,
    pub via: Via,
    pub who: String,
    pub at: u64,
    /// the name it was installed under, when one was picked
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub resolved: Resolved,
}

impl Decision {
    pub fn new(plan: &Plan, scope: Scope, via: Via) -> Self {
        let resolved = &plan.resolved;
        Self {
            schema: "nodget.decision/1".to_string(),
            tool_id: resolved.contents.id(),
            tool: resolved.contents.tool.clone(),
            version: resolved.contents.version.clone(),
            scope,
            via,
            who: std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_else(|_| "unknown".to_string()),
            at: time::unix_now(),
            name: plan.name.clone(),
            resolved: resolved.clone(),
        }
    }

    pub fn sentence(&self) -> String {
        format!("you approved it on {}", time::plain_date(self.at))
    }
}

fn file_name(tool: &str, tool_id: &str) -> String {
    format!("{}{tool_id}.json", prefix(tool))
}

/// Lets one tool be looked up without reading every approval.
fn prefix(tool: &str) -> String {
    format!("{}~", crate::cache::sanitize_key(tool))
}

pub fn record(home: &Home, decision: &Decision) -> Result<()> {
    let name = file_name(&decision.tool, &decision.tool_id);
    home::write_json(&home.decisions_dir().join(name), decision)
}

pub fn all(home: &Home) -> Result<Vec<Decision>> {
    read(home, "")
}

fn of(home: &Home, tool: &str) -> Result<Vec<Decision>> {
    let mut found = read(home, &prefix(tool))?;
    found.retain(|decision| decision.tool == tool);
    Ok(found)
}

/// Newest first.
fn read(home: &Home, start: &str) -> Result<Vec<Decision>> {
    let dir = home.decisions_dir();
    let mut found = Vec::new();
    for entry in fs::read_dir(&dir)
        .map_err(home::io(&dir, "reading"))?
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(start) || !name.ends_with(".json") {
            continue;
        }
        match home::read_json::<Decision>(&entry.path(), "approval") {
            // the name on disk has to be the hash of what is inside, so an
            // edited approval approves nothing
            Ok(Some(decision))
                if decision.resolved.contents.id() == decision.tool_id
                    && name == file_name(&decision.tool, &decision.tool_id) =>
            {
                found.push(decision);
            }
            Ok(_) => eprintln!("note: ignoring approval {name}, it does not match its contents"),
            Err(error) => eprintln!("note: {}", crate::render_error(&error)),
        }
    }
    found.sort_by_key(|decision| std::cmp::Reverse(decision.at));
    Ok(found)
}

/// The newest approved release, which a plain `nodget run` uses again. By
/// release date, so trying an old version once does not move you back to it.
pub fn latest_for(home: &Home, tool: &str) -> Result<Option<Decision>> {
    Ok(of(home, tool)?
        .into_iter()
        .max_by_key(|decision| (decision.resolved.facts.published_at, decision.at)))
}

/// The newest yes for this tool, and for the version when one was named.
pub fn latest_matching(home: &Home, tool: &ToolRef) -> Result<Option<Decision>> {
    let id = tool.id();
    if tool.requested.is_none() {
        return latest_for(home, &id);
    }
    let wanted = tool
        .requested
        .as_deref()
        .map(|requested| requested.trim_start_matches('#'));
    Ok(of(home, &id)?
        .into_iter()
        .find(|decision| wanted.is_none_or(|wanted| wanted == decision.version)))
}

/// Routine means newer. An old release can have the hole a later one closed.
fn is_newer(new: &Resolved, old: &Resolved) -> bool {
    let number = |resolved: &Resolved| {
        semver::Version::parse(resolved.contents.version.trim_start_matches('v')).ok()
    };
    if let (Some(new), Some(old)) = (number(new), number(old)) {
        return new >= old;
    }
    new.facts
        .published_at
        .zip(old.facts.published_at)
        .is_some_and(|(new, old)| new >= old)
}

/// A yes that covers this exact tool, or a "safe updates" yes that still
/// holds for it.
pub fn covering(
    home: &Home,
    resolved: &Resolved,
    routine: bool,
) -> Result<Option<(Decision, String)>> {
    let id = resolved.contents.id();
    let known = of(home, &resolved.contents.tool)?;
    if let Some(exact) = known.iter().find(|decision| decision.tool_id == id) {
        return Ok(Some((exact.clone(), exact.sentence())));
    }
    let Some(standing) = known
        .into_iter()
        .find(|decision| routine && decision.scope == Scope::SafeUpdates)
    else {
        return Ok(None);
    };
    let risky = changes(&standing.resolved, resolved)
        .iter()
        .any(|change| change.risky);
    let same_reach = standing.resolved.contents.scripts == resolved.contents.scripts
        && standing
            .resolved
            .contents
            .commands
            .contains(&resolved.command);
    let whose_scripts = |of: &Resolved| -> Vec<String> {
        let scripts = of.facts.notices.iter().filter(|one| one.kind == "script");
        scripts.map(|one| one.text.clone()).collect()
    };
    let same_scripts = whose_scripts(&standing.resolved) == whose_scripts(resolved);
    // install scripts are compared by themselves, the rest is about this release
    let unusual = resolved
        .facts
        .notices
        .iter()
        .any(|notice| notice.weight >= Weight::Ask && notice.kind != "script");
    if risky || unusual || !same_reach || !same_scripts || !is_newer(resolved, &standing.resolved) {
        return Ok(None);
    }
    let sentence = format!(
        "a safe update to {}, which {}",
        standing.version,
        standing.sentence()
    );
    Ok(Some((standing, sentence)))
}

pub fn forget(home: &Home, tool: &str) -> Result<usize> {
    let mut removed = 0;
    for decision in all(home)?
        .into_iter()
        .filter(|decision| decision.tool == tool || decision.tool_id == tool)
    {
        let path = home
            .decisions_dir()
            .join(file_name(&decision.tool, &decision.tool_id));
        fs::remove_file(&path).map_err(home::io(&path, "removing"))?;
        removed += 1;
    }
    Ok(removed)
}
