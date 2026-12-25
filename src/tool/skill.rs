//! `nodget.tools.json`, a list beside a skill (or anything else) that fixes the
//! tools it calls. Another computer gets the same files or an error.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    adapter::{self, Options},
    decisions,
    flow::Session,
    home,
    model::{Contents, Resolved, platform},
    plan::{Action, Plan},
    spec::ToolRef,
};
use crate::{
    contract::{Stop, StopCode, answer},
    display::{shell_quote, terminal_safe},
    error::{NodgetError, Result},
    time,
};

const FILE: &str = "nodget.tools.json";
const SCHEMA: &str = "nodget.tools/1";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    schema: String,
    tools: Vec<Pinned>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pinned {
    /// with its source and exact version, such as `npm:prettier@3.6.2`
    tool: String,
    command: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    scripts: bool,
    /// nothing published after this belongs to it, so what it depends on is
    /// chosen the same way later
    until: String,
    /// where the files below were seen
    platforms: BTreeSet<String>,
    files: BTreeMap<String, String>,
}

fn path_of(folder: &Path) -> PathBuf {
    if folder.is_dir() {
        folder.join(FILE)
    } else {
        folder.to_path_buf()
    }
}

fn read(path: &Path) -> Result<Option<List>> {
    let list = home::read_json::<List>(path, "the list")?;
    if let Some(list) = &list
        && list.schema != SCHEMA
    {
        return Err(NodgetError::Message(format!(
            "{} is a {} list, and this Nodget reads {SCHEMA}",
            path.display(),
            terminal_safe(&list.schema)
        )));
    }
    Ok(list)
}

/// It is shared, so unlike Nodget's own files everyone may read it.
fn write(path: &Path, list: &List) -> Result<()> {
    let mut body = serde_json::to_string_pretty(list).map_err(|source| NodgetError::Json {
        context: "writing the list".to_string(),
        source,
    })?;
    body.push('\n');
    fs::write(path, body).map_err(home::io(path, "writing"))
}

/// Why these are not the files on the list, if they are not.
fn differs(pinned: &Pinned, contents: &Contents) -> Option<String> {
    let known_platform =
        pinned.platforms.contains(&contents.platform) || contents.platform == "any";
    for file in &contents.files {
        match pinned.files.get(&file.name) {
            Some(digest) if *digest == file.digest => {}
            Some(_) => return Some(format!("{} has other contents", file.name)),
            // another system brings its own parts, such as a different binary
            None if !known_platform => {}
            None => return Some(format!("{} is not on the list", file.name)),
        }
    }
    let shared = |name: &String| contents.files.iter().any(|file| file.name == *name);
    if known_platform && pinned.platforms.len() == 1 {
        return pinned
            .files
            .keys()
            .find(|name| !shared(name))
            .map(|name| format!("{name} is missing"));
    }
    (!pinned.files.keys().any(shared)).then(|| "none of its files are on the list".to_string())
}

fn exact(session: &Session, input: &str) -> Result<ToolRef> {
    let tool = session.exact_tool(input, Action::Run)?;
    if super::system::tool(input).is_some() {
        return Err(Stop::new(
            StopCode::CannotRunHere,
            format!(
                "{} gives each computer its own version, so it cannot be fixed on a list",
                tool.origin
            ),
        )
        .into());
    }
    Ok(tool)
}

/// Put tools on the list, or replace what it says about them.
pub fn add(folder: &Path, tools: &[String], allow_scripts: bool, yes: bool) -> Result<String> {
    let session = Session::open()?;
    let path = path_of(folder);
    let mut list = read(&path)?.unwrap_or_else(|| List {
        schema: SCHEMA.to_string(),
        tools: Vec::new(),
    });
    let mut added = Vec::new();
    let mut waiting = Vec::new();
    for input in tools {
        let tool = exact(&session, input)?;
        let min_age = session.rules.min_age_seconds();
        let options = Options {
            allow_scripts,
            min_age,
            ..Options::default()
        };
        let resolved = adapter::resolve(&tool, &options, &session.rules)?;
        let contents = &resolved.contents;
        let same_tool = |pinned: &Pinned| {
            session
                .exact_tool(&pinned.tool, Action::Run)
                .is_ok_and(|other| other.id() == tool.id())
        };
        let pinned = Pinned {
            tool: tool.at(&contents.version),
            command: resolved.command.clone(),
            scripts: contents.scripts,
            until: time::rfc3339(time::unix_now().saturating_sub(min_age)),
            platforms: BTreeSet::from([contents.platform.clone()]),
            files: contents
                .files
                .iter()
                .map(|file| (file.name.clone(), file.digest.clone()))
                .collect(),
        };
        if later(
            prepare_one(&session, &pinned, Some(resolved), yes),
            &mut waiting,
        )? {
            continue;
        }
        added.push(pinned.tool.clone());
        list.tools.retain(|pinned| !same_tool(pinned));
        list.tools.push(pinned);
        list.tools.sort_by(|left, right| left.tool.cmp(&right.tool));
        // each on its own, so a failure further on loses nothing
        write(&path, &list)?;
    }
    all_approved(waiting)?;
    answer(
        &json!({"schema": "nodget.prepared/1", "list": path, "added": added}),
        || {
            format!(
                "Put {} on {}\nOn another computer: nodget prepare {}",
                added.join(", "),
                path.display(),
                shell_quote(&folder.display().to_string())
            )
        },
    )
}

/// Get every tool on the list ready to run here.
pub fn prepare(folder: &Path, yes: bool) -> Result<String> {
    let path = path_of(folder);
    let list = read(&path)?.ok_or_else(|| {
        Stop::new(
            StopCode::NotFound,
            format!("there is no {FILE} in {}", folder.display()),
        )
        .next(format!(
            "nodget prepare {} --add npm:prettier",
            shell_quote(&folder.display().to_string())
        ))
    })?;
    let session = Session::open()?;
    let mut waiting = Vec::new();
    for pinned in &list.tools {
        later(prepare_one(&session, pinned, None, yes), &mut waiting)?;
    }
    all_approved(waiting)?;
    let ready: Vec<_> = list
        .tools
        .iter()
        .map(|pinned| json!({"tool": pinned.tool, "run": run_line(pinned)}))
        .collect();
    answer(
        &json!({"schema": "nodget.prepared/1", "list": path, "tools": ready}),
        || {
            let lines = list
                .tools
                .iter()
                .map(|pinned| format!("  {}", run_line(pinned)));
            format!("Ready:\n{}", lines.collect::<Vec<_>>().join("\n"))
        },
    )
}

/// Keep a tool that waits for a yes until the rest are planned, so a person is
/// asked for all of them in one go. True when it waits.
fn later(result: Result<()>, waiting: &mut Vec<Stop>) -> Result<bool> {
    match result {
        Err(NodgetError::Stop(stop))
            if stop.code == StopCode::NeedsApproval && !super::ask::at_terminal() =>
        {
            waiting.push(*stop);
            Ok(true)
        }
        other => other.map(|()| false),
    }
}

fn all_approved(mut waiting: Vec<Stop>) -> Result<()> {
    let again = "# then run this `nodget prepare` command again";
    if waiting.len() < 2 {
        return waiting
            .pop()
            .map_or(Ok(()), |stop| Err(stop.next(again).into()));
    }
    let ids: Vec<_> = waiting
        .iter()
        .filter_map(|stop| stop.detail.get("plan")?.as_str())
        .collect();
    let approve = format!("nodget approve {}", ids.join(" "));
    let message = format!(
        "{} tools need a person's approval. None of them ran",
        waiting.len()
    );
    let plans: Vec<_> = waiting.iter().map(|stop| &stop.detail).collect();
    Err(Stop::new(StopCode::NeedsApproval, message)
        .with("plans", plans)
        .next(approve)
        .next(again)
        .into())
}

fn run_line(pinned: &Pinned) -> String {
    format!(
        "nodget run {} --command {}",
        shell_quote(&pinned.tool),
        shell_quote(&pinned.command)
    )
}

fn prepare_one(
    session: &Session,
    pinned: &Pinned,
    fresh: Option<Resolved>,
    yes: bool,
) -> Result<()> {
    let tool = exact(session, &pinned.tool)?;
    if tool.requested.is_none() {
        return Err(Stop::new(
            StopCode::NotFound,
            format!(
                "{} has no exact version on the list",
                terminal_safe(&pinned.tool)
            ),
        )
        .into());
    }
    let here = |contents: &Contents| {
        (contents.platform == "any" || contents.platform == platform())
            && contents.scripts == pinned.scripts
            && differs(pinned, contents).is_none()
    };
    let mut resolved = match fresh {
        Some(resolved) => resolved,
        // the same files were approved here before, so no network is needed
        None => match decisions::latest_matching(&session.home, &tool)?
            .map(|decision| decision.resolved)
            .filter(|resolved| here(&resolved.contents))
        {
            Some(resolved) => resolved,
            None => adapter::resolve(&tool, &as_listed(session, pinned)?, &session.rules)?,
        },
    };
    if let Some(why) = differs(pinned, &resolved.contents) {
        return Err(Stop::new(
            StopCode::Changed,
            format!(
                "{} is not what the list fixed: {}. Nothing ran",
                terminal_safe(&pinned.tool),
                terminal_safe(&why)
            ),
        )
        .into());
    }
    resolved.command = adapter::choose_command(
        &tool,
        &resolved.contents.commands,
        &resolved.command,
        Some(&pinned.command),
    )?;
    let plan = Plan::new(
        &session.home,
        Action::Run,
        resolved,
        Vec::new(),
        None,
        &Options::default(),
    )?;
    plan.save(&session.home)?;
    let (_, resolved) = session.permit(&plan, yes)?;
    session.folder(&resolved, None).map(drop)
}

/// Choose what it depends on as it was chosen when the list was made.
fn as_listed(session: &Session, pinned: &Pinned) -> Result<Options> {
    let until = time::parse_rfc3339(&pinned.until).ok_or_else(|| {
        NodgetError::Message(format!("`{}` is not a date", terminal_safe(&pinned.until)))
    })?;
    Ok(Options {
        command: Some(pinned.command.clone()),
        allow_scripts: pinned.scripts,
        min_age: time::unix_now()
            .saturating_sub(until)
            .max(session.rules.min_age_seconds()),
        ..Options::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::model::FilePin;

    #[test]
    fn a_list_accepts_only_its_own_files() {
        let pinned = Pinned {
            tool: "npm:tool@1.0.0".into(),
            command: "tool".into(),
            scripts: false,
            until: String::new(),
            platforms: BTreeSet::from(["linux".to_string()]),
            files: BTreeMap::from([
                ("tool".to_string(), "a".to_string()),
                ("part".to_string(), "b".to_string()),
            ]),
        };
        let with = |platform: &str, files: &[(&str, &str)]| {
            let contents = Contents {
                tool: "npm:tool".into(),
                version: "1.0.0".into(),
                commands: vec!["tool".into()],
                files: files
                    .iter()
                    .map(|(name, digest)| FilePin {
                        name: (*name).into(),
                        digest: (*digest).into(),
                    })
                    .collect(),
                packages: Vec::new(),
                runtime: None,
                platform: platform.into(),
                scripts: false,
                builds: false,
                recipe: BTreeMap::new(),
            };
            differs(&pinned, &contents).is_none()
        };
        assert!(with("linux", &[("tool", "a"), ("part", "b")]));
        assert!(!with("linux", &[("tool", "a")]));
        assert!(!with(
            "linux",
            &[("tool", "a"), ("part", "b"), ("extra", "c")]
        ));
        assert!(!with("mac", &[("tool", "x"), ("mac-part", "c")]));
        assert!(with("mac", &[("tool", "a"), ("mac-part", "c")]));
        assert!(!with("mac", &[("mac-part", "c")]));
    }
}
