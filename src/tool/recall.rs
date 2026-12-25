//! What became of a version after you approved it. Asked once a day behind
//! your back, so starting a tool never waits for the network.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{
    adapter, decisions,
    home::{self, Home},
    installed, logins,
    model::Resolved,
    npm, osv,
    plan::tool_of,
    pypi,
    rules::Rules,
    spec::Origin,
};
use crate::{
    contract::{Stop, StopCode},
    display::terminal_safe,
    error::Result,
    time, toolchain,
};

const DAY: u64 = 86_400;
const HOUR: u64 = 3_600;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Standing {
    #[default]
    Fine,
    /// with a reason, when there is one
    Withdrawn(String),
    Harmful(String),
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Recall {
    /// when to ask again
    again: u64,
    standing: Standing,
    /// when you were last told, so a script is not told every time
    told: u64,
}

fn path(home: &Home, id: &str) -> PathBuf {
    home.root().join("recalls").join(format!("{id}.json"))
}

fn known(home: &Home, id: &str) -> Recall {
    home::read_json(&path(home, id), "what became of a tool")
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Before an approved tool starts.
pub fn check(home: &Home, resolved: &Resolved) -> Result<()> {
    let contents = &resolved.contents;
    let id = contents.id();
    let mut recall = known(home, &id);
    let now = time::unix_now();
    // the plan itself was the first look
    if now > recall.again.max(resolved.facts.read_at + DAY) {
        let _ = toolchain::in_background(&["refresh-recall", &id]);
    }
    let what = format!("{} {}", contents.tool, contents.version);
    match &recall.standing {
        Standing::Fine => {}
        Standing::Withdrawn(why) => {
            if now > recall.told + DAY {
                let why = if why.is_empty() {
                    String::new()
                } else {
                    format!(": {}", terminal_safe(why))
                };
                eprintln!(
                    "note: {} was withdrawn after you approved it{why}. Your copy still works",
                    terminal_safe(&what)
                );
                recall.told = now;
                let _ = home::write_json(&path(home, &id), &recall);
            }
        }
        Standing::Harmful(why) => {
            return Err(Stop::new(
                StopCode::Refused,
                format!("{what} did not start, because it was found harmful after you approved it: {why}"),
            )
            .next(format!("nodget approvals --forget {}", contents.tool))
            .into());
        }
    }
    Ok(())
}

/// The background half.
pub fn refresh(id: &str) -> Result<()> {
    let home = Home::open()?;
    let approved = decisions::all(&home)?
        .into_iter()
        .map(|decision| (decision.tool_id, decision.resolved));
    // a rule can allow a tool without any yes on record
    let installed = installed::all(&home)?
        .into_iter()
        .map(|tool| (tool.current.tool_id, tool.current.resolved));
    let Some((_, resolved)) = approved.chain(installed).find(|(known, _)| known == id) else {
        return Ok(());
    };
    let mut recall = known(&home, id);
    match ask(&home, &resolved) {
        Ok(standing) => {
            recall.standing = standing;
            recall.again = time::unix_now() + DAY;
        }
        // offline says nothing about the tool
        Err(_) => recall.again = time::unix_now() + HOUR,
    }
    home::write_json(&path(&home, id), &recall)
}

fn ask(home: &Home, resolved: &Resolved) -> Result<Standing> {
    let rules = Rules::load()?;
    if let Some(why) = osv::malware(resolved, &rules)? {
        return Ok(Standing::Harmful(why));
    }
    let tool = tool_of(resolved)?;
    let version = resolved.contents.version.as_str();
    if rules.bound_source(&tool)?.is_some() {
        return Ok(Standing::Fine);
    }
    let name = tool.npm_name();
    match tool.origin {
        Origin::Npm => npm::standing(&adapter::file_cache(&rules)?, &name, version),
        Origin::Pypi => pypi::about::standing(&name, version),
        Origin::Nodget => {
            let registry = logins::registry(home, &logins::default_url(home)?)?;
            crate::share::standing(&registry, &name, version)
        }
        _ => Ok(Standing::Fine),
    }
}
