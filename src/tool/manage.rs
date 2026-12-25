//! Rules, private sources, saved approvals, and what this Nodget can do.

use serde_json::json;

use crate::{
    contract::{Stop, StopCode, answer, json_mode, say, stop},
    display::terminal_safe,
    error::Result,
    prompt, toolchain,
};

use super::{
    ask,
    decisions::{self, Scope},
    engine::Engine,
    flow::Session,
    folder, osv,
    plan::tool_of,
    rules::{self, Answer, Rule, Rules, SourceConfig},
    spec::{self, Origin},
};

/// Loosening a rule is an approval in advance, so it needs the same person.
pub(crate) fn needs_person(what: &str) -> Result<()> {
    if ask::on_page() {
        return Ok(());
    }
    let otherwise = Stop::new(
        StopCode::NeedsApproval,
        format!(
            "{what} changes what may run without asking, so a person has to do it at a terminal or on `nodget page`"
        ),
    );
    prompt::confirm(&format!("This is {what}. Go ahead?"), otherwise)
}

pub fn add_rule(tools: Vec<String>, verdict: Answer, reason: Option<String>) -> Result<String> {
    let tools: Vec<String> = tools
        .iter()
        .map(|tool| spec::pattern(tool))
        .collect::<Result<_>>()?;
    let list = tools.join(", ");
    if verdict == Answer::Allow {
        needs_person(&format!("an allow rule for {list}"))?;
    }
    let path = rules::user_path()?;
    let mut file = rules::read_file(&path)?.unwrap_or_default();
    if verdict == Answer::Ask && file.default == Some(Answer::Deny) {
        needs_person(&format!("a rule that stops refusing {list}"))?;
    }
    file.rules.push(Rule {
        tools,
        answer: verdict,
        reason,
        code_while_fetching: false,
    });
    rules::write_user(&file)?;
    say(format!(
        "{} {} in {}{}",
        match verdict {
            Answer::Allow => "Allowed",
            Answer::Ask => "Will ask about",
            Answer::Deny => "Refused",
        },
        terminal_safe(&list),
        path.display(),
        if verdict == Answer::Ask {
            ". Each new version needs its own yes. One you approved stays approved"
        } else {
            ""
        }
    ))
}

pub fn forget_rule(tools: &[String]) -> Result<String> {
    let path = rules::user_path()?;
    let mut file = rules::read_file(&path)?.unwrap_or_default();
    for tool in tools {
        let tool = &spec::pattern(tool).unwrap_or_else(|_| tool.clone());
        let mut loosens = false;
        let mut known = false;
        for rule in &mut file.rules {
            if rule.tools.contains(tool) {
                known = true;
                loosens |= rule.answer != Answer::Allow;
                rule.tools.retain(|name| name != tool);
            }
        }
        if !known {
            return Err(Stop::new(
                StopCode::NotFound,
                format!("you have no rule for `{}`", terminal_safe(tool)),
            )
            .next("nodget rules")
            .into());
        }
        if loosens {
            needs_person("taking back a rule that asks or refuses")?;
        }
    }
    file.rules.retain(|rule| !rule.tools.is_empty());
    rules::write_user(&file)?;
    say(format!(
        "Took back the rule for {}",
        terminal_safe(&tools.join(", "))
    ))
}

pub fn show_rules() -> Result<String> {
    let rules = Rules::load()?;
    let user = rules.user();
    let document = json!({
        "schema": "nodget.rules/1",
        "path": rules::user_path()?,
        "default": user.default.unwrap_or(Answer::Ask),
        "min_age_hours": rules.min_age_seconds() / 3_600,
        "yes_flag": rules.yes_flag(),
        "cache_limit_mb": rules.cache_limit_bytes() / 1_000_000,
        "engine": user.engine,
        "shared_cache": user.shared_cache,
        "off": user.off,
        "rules": user.rules,
        "sources": user.sources,
        "bind": user.bind,
        "project": rules.project_path(),
    });
    let path = rules::user_path()?;
    answer(&document, || {
        let mut lines = vec![
            format!("Rules in {}", path.display()),
            format!(
                "  Without a rule: {}",
                match user.default.unwrap_or(Answer::Ask) {
                    Answer::Allow => "allow",
                    Answer::Ask => "ask",
                    Answer::Deny => "refuse",
                }
            ),
            format!(
                "  Wait before using a new release: {} hours",
                rules.min_age_seconds() / 3_600
            ),
            format!(
                "  --yes counts as an approval: {}",
                if rules.yes_flag() { "yes" } else { "no" }
            ),
        ];
        if !user.off.is_empty() {
            lines.push(format!(
                "  Switched off: {}",
                terminal_safe(&user.off.join(", "))
            ));
        }
        for rule in &user.rules {
            lines.push(format!(
                "  {} {}{}",
                match rule.answer {
                    Answer::Allow => "allow ",
                    Answer::Ask => "ask   ",
                    Answer::Deny => "refuse",
                },
                terminal_safe(&rule.tools.join(", ")),
                rule.reason
                    .as_ref()
                    .map(|reason| format!("  ({})", terminal_safe(reason)))
                    .unwrap_or_default()
            ));
        }
        for (pattern, source) in &user.bind {
            lines.push(format!(
                "  {} only from {}",
                terminal_safe(pattern),
                terminal_safe(source)
            ));
        }
        if let Some(project) = rules.project_path() {
            lines.push(format!(
                "This project adds stricter rules in {}",
                project.display()
            ));
        }
        lines.join("\n")
    })
}

pub fn set_rule(key: &str, value: &str) -> Result<String> {
    let mut file = rules::read_file(&rules::user_path()?)?.unwrap_or_default();
    let switch = || match value {
        "on" | "yes" | "true" => Ok(true),
        "off" | "no" | "false" => Ok(false),
        _ => stop(StopCode::NotFound, format!("`{key}` is `on` or `off`")),
    };
    let number = || {
        value.parse::<u64>().map_err(|_| {
            crate::error::NodgetError::from(Stop::new(
                StopCode::NotFound,
                format!("`{key}` is a whole number"),
            ))
        })
    };
    match key {
        "default" => {
            file.default = Some(match value {
                "ask" => {
                    if file.default == Some(Answer::Deny) {
                        needs_person("no longer refusing by default")?;
                    }
                    Answer::Ask
                }
                "refuse" | "deny" => Answer::Deny,
                "allow" => {
                    needs_person("allowing everything")?;
                    Answer::Allow
                }
                _ => {
                    return stop(StopCode::NotFound, "`default` is ask, allow or refuse");
                }
            });
        }
        "wait-hours" => {
            let hours = number()?;
            if hours < file.min_age_hours.unwrap_or(24) {
                needs_person("a shorter wait")?;
            }
            file.min_age_hours = Some(hours);
        }
        "yes-flag" => {
            let on = switch()?;
            if on && file.yes_flag != Some(true) {
                needs_person("letting --yes approve")?;
            }
            file.yes_flag = Some(on);
        }
        "cache-limit-mb" => file.cache_limit_mb = Some(number()?),
        "engine" => {
            file.engine = match value {
                "auto" => None,
                name => Some(Engine::parse(name)?.as_str().to_string()),
            };
        }
        "shared-cache" => {
            file.shared_cache = match value {
                "off" => None,
                url => Some(crate::catalog_providers::validate_registry_url(url)?),
            };
        }
        "off" => {
            if value == osv::NAME {
                needs_person("switching off the check for known malware")?;
            }
            let known =
                value == osv::NAME || Origin::ALL.iter().any(|origin| origin.as_str() == value);
            if !known {
                return stop(StopCode::NotFound, format!("`{value}` is not a source"));
            }
            if !file.off.iter().any(|name| name == value) {
                file.off.push(value.to_string());
            }
        }
        "on" => {
            if value != osv::NAME && file.off.iter().any(|name| name == value) {
                needs_person("turning a source back on")?;
            }
            file.off.retain(|name| name != value);
        }
        _ => {
            return Err(Stop::new(
                StopCode::NotFound,
                format!("there is no setting called `{key}`"),
            )
            .with(
                "settings",
                [
                    "default",
                    "wait-hours",
                    "yes-flag",
                    "cache-limit-mb",
                    "engine",
                    "shared-cache",
                    "off",
                    "on",
                ],
            )
            .into());
        }
    }
    rules::write_user(&file)?;
    say(format!("Set {key} to {value}"))
}

pub fn add_source(name: &str, url: &str, token_env: Option<String>) -> Result<String> {
    if url.contains('@') && url.contains("://") && !url.starts_with("file:") {
        return stop(
            StopCode::Refused,
            "leave the password out of the address. Put it in an environment variable and name that with --token-env",
        );
    }
    let mut file = rules::read_file(&rules::user_path()?)?.unwrap_or_default();
    let source = SourceConfig {
        kind: "registry".to_string(),
        url: url.trim_end_matches('/').to_string(),
        token_env,
    };
    if file.bind.values().any(|bound| bound == name) && file.sources.get(name) != Some(&source) {
        needs_person("moving a source that names are bound to")?;
    }
    file.sources.insert(name.to_string(), source);
    rules::write_user(&file)?;
    say(format!(
        "Added {}. Nothing uses it until a name is bound to it.\nNext: nodget source bind \"@scope/*\" {name}",
        terminal_safe(name)
    ))
}

pub fn bind_source(pattern: &str, source: &str) -> Result<String> {
    let mut file = rules::read_file(&rules::user_path()?)?.unwrap_or_default();
    if !file.sources.contains_key(source) {
        return Err(Stop::new(
            StopCode::NotFound,
            format!("there is no source called `{source}`"),
        )
        .with("sources", file.sources.keys().collect::<Vec<_>>())
        .next(format!("nodget source add {source} <url>"))
        .into());
    }
    // the names could already be allowed, and would now come from elsewhere
    if file.bind.get(pattern).is_none_or(|bound| bound != source) {
        needs_person("changing where a name comes from")?;
    }
    file.bind.insert(pattern.to_string(), source.to_string());
    rules::write_user(&file)?;
    let public = !pattern.contains('/') && !pattern.contains('*');
    say(format!(
        "{} now only ever comes from {}. Public sources are never asked about it{}",
        terminal_safe(pattern),
        terminal_safe(source),
        if public {
            ".\nNote: this replaces any public package with that name"
        } else {
            ""
        }
    ))
}

pub fn remove_source(name: &str) -> Result<String> {
    let mut file = rules::read_file(&rules::user_path()?)?.unwrap_or_default();
    let bound: Vec<_> = file
        .bind
        .iter()
        .filter(|(pattern, source)| *source == name || *pattern == name)
        .map(|(pattern, _)| pattern.clone())
        .collect();
    if !bound.is_empty() {
        // from here on those names could come from a stranger
        needs_person("freeing a private name")?;
    }
    let known = file.sources.remove(name).is_some();
    if !known && bound.is_empty() {
        return stop(StopCode::NotFound, format!("nothing is called `{name}`"));
    }
    for pattern in &bound {
        file.bind.remove(pattern);
    }
    rules::write_user(&file)?;
    say(format!("Removed {}", terminal_safe(name)))
}

pub fn approvals() -> Result<String> {
    let session = Session::open()?;
    let known = decisions::all(&session.home)?;
    let waiting = super::waiting::waiting()?;
    let rows: Vec<_> = known
        .iter()
        .map(|decision| {
            json!({
                "tool": decision.tool,
                "version": decision.version,
                "tool_id": decision.tool_id,
                "scope": decision.scope,
                "via": decision.via,
                "who": decision.who,
                "at": crate::time::rfc3339(decision.at),
            })
        })
        .collect();
    answer(
        &json!({
            "schema": "nodget.approvals/1",
            "approvals": rows,
            "waiting": waiting.iter().map(|plan| json!({"plan": plan.id, "title": plan.title})).collect::<Vec<_>>(),
        }),
        || {
            let mut lines: Vec<String> = waiting
                .iter()
                .map(|plan| {
                    format!(
                        "waiting: {}. nodget approve {}",
                        terminal_safe(&plan.title),
                        plan.id
                    )
                })
                .collect();
            if known.is_empty() {
                lines.push("Nothing is approved yet.".to_string());
            }
            lines.extend(known.iter().map(|decision| {
                format!(
                    "{:<32} {:<14} {:<17} {}",
                    terminal_safe(&decision.tool),
                    ask::short_version(&decision.version),
                    match decision.scope {
                        Scope::Exact => "this version",
                        Scope::SafeUpdates => "and routine updates",
                    },
                    crate::time::plain_date(decision.at)
                )
            }));
            lines.join("\n")
        },
    )
}

pub fn forget(tool: &str) -> Result<String> {
    let session = Session::open()?;
    let count = decisions::forget(&session.home, tool)?;
    if count == 0 {
        return stop(
            StopCode::NotFound,
            format!("nothing called `{tool}` is approved"),
        );
    }
    super::waiting::discard_for(&session.home, tool);
    let kept: Vec<_> = super::installed::all(&session.home)?
        .into_iter()
        .filter(|record| record.tool == tool || record.current.tool_id == tool)
        .map(|record| record.name)
        .collect();
    say(format!(
        "Forgot {count} approval{} for {}{}",
        if count == 1 { "" } else { "s" },
        terminal_safe(tool),
        if kept.is_empty() {
            String::new()
        } else {
            format!(
                ". The installed `{0}` still starts. `nodget remove {0}` takes it away",
                kept.join("`, `")
            )
        }
    ))
}

/// Build a tool's folder again from the files that were approved.
pub fn repair(input: &str) -> Result<String> {
    let session = Session::open()?;
    let (resolved, engine) = match super::installed::read(&session.home, input) {
        Ok(Some(record)) => (record.current.resolved, record.engine),
        _ => decisions::all(&session.home)?
            .into_iter()
            .find(|decision| decision.tool == input)
            .map(|decision| (decision.resolved, None))
            .ok_or_else(|| {
                Stop::new(
                    StopCode::NotFound,
                    format!("`{input}` is neither installed nor approved here"),
                )
            })?,
    };
    let id = resolved.contents.id();
    let _lock = session.home.lock(&resolved.contents.tool)?;
    if folder::is_in_use(&session.home, &id) {
        return stop(
            StopCode::Busy,
            format!("{input} is running, so it was left alone"),
        );
    }
    session.rules.forbid(&tool_of(&resolved)?)?;
    session.build(&resolved, engine.as_deref())?;
    say(format!(
        "{} is back to the files you approved",
        tool_of(&resolved)?.at(&resolved.contents.version)
    ))
}

pub fn capabilities() -> Result<String> {
    let rules = Rules::load()?;
    let has = |program: &str| toolchain::exists_on_path(program);
    let sources: Vec<_> = Origin::ALL
        .into_iter()
        .map(|origin| {
            let (needs, undo): (&[&str], bool) = match origin {
                Origin::Npm | Origin::Nodget => (&["node", "npm"], true),
                Origin::Pypi => (&["uv"], true),
                Origin::Git => (&["git"], true),
                Origin::Cargo => (&["cargo"], true),
                Origin::Go => (&["go"], true),
                Origin::Release => (&[], true),
                Origin::Brew => (&["brew"], false),
                Origin::Apt => (&["apt-get"], false),
                Origin::Dnf => (&["dnf"], false),
                Origin::Pacman => (&["pacman"], false),
                Origin::Winget => (&["winget"], false),
            };
            let missing: Vec<_> = needs.iter().filter(|program| !has(program)).collect();
            json!({
                "source": origin,
                "usable": missing.is_empty() && !rules.is_off(origin),
                "missing": missing,
                "undo": undo,
            })
        })
        .collect();
    let codes: Vec<_> = StopCode::ALL
        .into_iter()
        .map(|code| json!({"code": code.exit_code(), "reason": code, "meaning": code.meaning()}))
        .collect();
    let document = json!({
        "schema": "nodget.capabilities/1",
        "version": env!("CARGO_PKG_VERSION"),
        "platform": super::model::platform(),
        "sources": sources,
        "sandbox": super::sandbox::works_here(),
        "engines": Engine::ALL.into_iter().filter(|engine| has(engine.as_str())).map(Engine::as_str).collect::<Vec<_>>(),
        "formats": ["nodget.error/1", "nodget.search/1", "nodget.device-search/2", "nodget.plan/1", "nodget.report/1", "nodget.prepared/1", "nodget.list/1", "nodget.update/1", "nodget.undo/1", "nodget.tools/1"],
        "exit_codes": codes,
        "steps": [
            "nodget search \"what you need\" --json",
            "nodget plan run <source>:<name> --json -- <args>",
            "nodget apply <plan>",
        ],
        "contains_running_tools": false,
    });
    if !json_mode() {
        return serde_json::to_string_pretty(&document).map_err(|source| {
            crate::error::NodgetError::Json {
                context: "listing capabilities".to_string(),
                source,
            }
        });
    }
    answer(&document, String::new)
}
