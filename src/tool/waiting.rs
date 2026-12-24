//! Plans that wait for a person, and the answers given on the local page.

use std::fs;

use serde_json::json;

use super::{
    adapter::Options,
    ask,
    decisions::{self, Decision, Scope, Via},
    flow::{self, Session},
    home::{self, Home},
    model::Weight,
    plan::{Action, Plan, Standing},
};
use crate::{
    contract::{Stop, StopCode, answer},
    error::Result,
};

pub struct Waiting {
    pub id: String,
    pub title: String,
    pub rows: Vec<(&'static str, String)>,
    /// what is unusual about it, and what changed since the last yes
    pub careful: Vec<String>,
    pub other: Vec<String>,
}

pub fn waiting() -> Result<Vec<Waiting>> {
    let session = Session::open()?;
    let dir = session.home.plans_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // one that is too old or was edited cannot be approved anyway
        let Some(plan) = name
            .strip_suffix(".json")
            .and_then(|id| Plan::load(&session.home, id).ok())
        else {
            continue;
        };
        let judged = plan.judge(&session.home, &session.rules)?;
        if judged.standing != Standing::NeedsApproval {
            continue;
        }
        let mut careful: Vec<_> = judged.warning(&plan).into_iter().collect();
        let mut other = Vec::new();
        for notice in &plan.resolved.facts.notices {
            let list = if notice.weight == Weight::Info {
                &mut other
            } else {
                &mut careful
            };
            list.push(notice.text.clone());
        }
        for change in &plan.changes {
            let list = if change.risky {
                &mut careful
            } else {
                &mut other
            };
            list.push(change.text.clone());
        }
        let verb = if plan.action == Action::Install {
            "Install"
        } else {
            "Run"
        };
        found.push((
            plan.created_at,
            Waiting {
                title: match &plan.name {
                    Some(name) => format!("{verb} {} as {name}", plan.pinned()),
                    None => format!("{verb} {}", plan.pinned()),
                },
                rows: ask::rows(&plan, &judged),
                id: plan.id,
                careful,
                other,
            },
        ));
    }
    found.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    Ok(found.into_iter().map(|(_, waiting)| waiting).collect())
}

pub fn approve(ids: &[String], safe_updates: bool) -> Result<String> {
    let session = Session::open()?;
    if let [id] = ids {
        return flow::approved(id, &approve_one(&session, id, safe_updates)?);
    }
    for id in ids {
        approve_one(&session, id, safe_updates)?;
    }
    answer(&json!({"schema": "gitx.approval/1", "plans": ids}), || {
        format!("Allowed {} plans", ids.len())
    })
}

fn approve_one(session: &Session, id: &str, safe_updates: bool) -> Result<String> {
    let plan = Plan::load(&session.home, id)?;
    let judged = plan.judge(&session.home, &session.rules)?;
    match judged.standing {
        Standing::Refused => return Err(session.refusal(&plan, &judged)),
        Standing::Allowed => {
            return Ok(judged.reasons.join(". "));
        }
        Standing::NeedsApproval => {}
    }
    if !ask::at_terminal() {
        return Err(Stop::new(
            StopCode::NeedsApproval,
            "only a person at a terminal, the local page, or a rule can approve a plan",
        )
        .with("plan", id)
        .into());
    }
    let mut scope = ask::ask(&plan, &judged).inspect_err(|_| plan.discard(&session.home))?;
    if safe_updates {
        scope = Scope::SafeUpdates;
    }
    decisions::record(&session.home, &Decision::new(&plan, scope, Via::Terminal))?;
    Ok("you approved it just now".to_string())
}

/// Record a yes from the page. An install is done at once, because that is
/// all the plan was for. A run is left to whoever asked for it.
pub fn say_yes(id: &str, safe_updates: bool) -> Result<String> {
    let session = Session::open()?;
    let plan = Plan::load(&session.home, id)?;
    let judged = plan.judge(&session.home, &session.rules)?;
    match judged.standing {
        Standing::Refused => return Err(session.refusal(&plan, &judged)),
        Standing::Allowed => {}
        Standing::NeedsApproval => {
            let scope = if safe_updates {
                Scope::SafeUpdates
            } else {
                Scope::Exact
            };
            decisions::record(&session.home, &Decision::new(&plan, scope, Via::Page))?;
        }
    }
    if plan.action == Action::Install {
        let done = flow::apply(id, None)?;
        let done: serde_json::Value = done
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let mut text = format!("Installed {}", plan.pinned());
        if let Some(command) = done["next"][0].as_str() {
            text.push_str(&format!(
                ". Your terminal does not find it yet. Run this there once, then open a new one: {command}"
            ));
        }
        return Ok(text);
    }
    Ok(format!(
        "{} may run now. Go back to whoever asked, or run `gitx apply {id}`",
        plan.pinned()
    ))
}

pub fn say_no(id: &str) -> Result<String> {
    let home = home::Home::open()?;
    let plan = Plan::load(&home, id)?;
    plan.discard(&home);
    Ok(format!("{} will not run", plan.pinned()))
}

/// A plan that was already used would otherwise start waiting again.
pub(super) fn discard_for(home: &Home, tool: &str) {
    for entry in fs::read_dir(home.plans_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(plan) = name
            .strip_suffix(".json")
            .and_then(|id| Plan::load(home, id).ok())
            && (plan.resolved.contents.tool == tool || plan.resolved.contents.id() == tool)
        {
            plan.discard(home);
        }
    }
}

/// `gitx inspect`: the same facts, for someone who is only curious.
pub fn look(input: &str) -> Result<String> {
    let session = Session::open()?;
    let tool = session.exact_tool(input, Action::Run)?;
    let plan = session.work_out(Action::Run, &tool, Vec::new(), None, Options::default())?;
    let judged = plan.judge(&session.home, &session.rules)?;
    let mut document = plan.document(&judged);
    if let Some(fields) = document.as_object_mut() {
        fields.retain(|key, _| !matches!(key.as_str(), "plan" | "id" | "next" | "expires_at"));
        fields.insert("schema".to_string(), json!("gitx.facts/1"));
    }
    answer(&document, || {
        let run = crate::display::shell_quote(&plan.pinned());
        format!("{}\nNext: gitx run {run}", ask::facts(&plan, &judged))
    })
}
