//! The questions every source answers in the same way.

use std::path::Path;

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
};

use super::{
    cargo,
    files::FileCache,
    folder::Prepared,
    git, golang,
    model::Resolved,
    npm, osv, pypi, release,
    rules::Rules,
    spec::{Origin, ToolRef},
};

/// What was asked for, beyond the tool itself.
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub command: Option<String>,
    pub allow_scripts: bool,
    pub min_age: u64,
    pub engine: Option<String>,
    pub limits: Option<super::sandbox::Limits>,
}

pub fn shared_cache(rules: &Rules) -> Option<String> {
    std::env::var("NODGET_SHARED_CACHE")
        .ok()
        .filter(|url| !url.is_empty())
        .or_else(|| rules.user().shared_cache.clone())
}

pub fn unreachable(error: &NodgetError) -> bool {
    crate::contract::stop_code(error) == Some(StopCode::SourceUnreachable)
}

pub fn file_cache(rules: &Rules) -> Result<FileCache> {
    FileCache::open(shared_cache(rules))
}

/// Exact files, the full package list and the facts. Runs nothing.
pub fn resolve(tool: &ToolRef, options: &Options, rules: &Rules) -> Result<Resolved> {
    rules.forbid(tool)?;
    osv::greet(tool, rules);
    let mut resolved = from_source(tool, options, rules)?;
    osv::note(tool, &mut resolved, rules);
    Ok(resolved)
}

fn from_source(tool: &ToolRef, options: &Options, rules: &Rules) -> Result<Resolved> {
    let cache = file_cache(rules)?;
    let bound = rules.bound_source(tool)?;
    match (tool.origin, bound) {
        (Origin::Npm, None) => {
            let direct = npm::resolve(tool, options, &cache, &npm::Registry::public()?);
            match (direct, shared_cache(rules)) {
                (Err(error), Some(url)) if unreachable(&error) => {
                    npm::resolve(tool, options, &cache, &npm::Registry::stand_in(&url))
                        .map_err(|other| if unreachable(&other) { error } else { other })
                }
                (direct, _) => direct,
            }
        }
        (Origin::Npm | Origin::Nodget, Some((_, source))) => {
            npm::resolve(tool, options, &cache, &super::source::registry(&source)?)
        }
        (Origin::Nodget, None) => {
            let home = super::home::Home::open()?;
            let url = super::logins::default_url(&home)?;
            npm::resolve(
                tool,
                options,
                &cache,
                &super::logins::registry(&home, &url)?,
            )
        }
        (Origin::Git, None) => git::resolve(tool, options, &cache),
        (Origin::Pypi, bound) => pypi::resolve(
            tool,
            options,
            &cache,
            bound.map(|(_, source)| source).as_ref(),
        ),
        (Origin::Release, None) => release::resolve(tool, options, &cache),
        (Origin::Go, None) => golang::resolve(tool, options, &cache),
        (Origin::Cargo, None) => cargo::resolve(tool, options, &cache),
        (origin, _) => Err(Stop::new(
            StopCode::CannotRunHere,
            format!("{origin} installs for the whole computer, so {tool} cannot run just once"),
        )
        .next(format!("nodget install {tool}"))
        .into()),
    }
}

/// Fill a folder with exactly the approved files.
pub fn prepare(
    tool: &ToolRef,
    resolved: &Resolved,
    options: &Options,
    rules: &Rules,
    root: &Path,
) -> Result<Prepared> {
    let cache = file_cache(rules)?;
    let engine = options.engine.as_deref().or(rules.user().engine.as_deref());
    let login = match rules.bound_source(tool)? {
        Some((_, source)) => super::source::login(&source)?,
        None if tool.origin == Origin::Nodget => {
            let home = super::home::Home::open()?;
            let url = super::logins::default_url(&home)?;
            super::logins::registry(&home, &url)?.login().cloned()
        }
        None => None,
    };
    let login = login.as_ref();
    match tool.origin {
        Origin::Npm | Origin::Nodget => {
            npm::prepare::prepare(tool, resolved, engine, &cache, login, root)
        }
        Origin::Git => git::prepare(resolved, &cache, root),
        Origin::Pypi => pypi::prepare(resolved, &cache, login, root),
        Origin::Release => release::prepare(resolved, &cache, root),
        Origin::Go => golang::prepare(tool, resolved, &cache, root),
        Origin::Cargo => cargo::prepare(tool, resolved, &cache, root),
        origin => Err(Stop::new(
            StopCode::CannotRunHere,
            format!("this Nodget cannot prepare {origin} tools yet"),
        )
        .into()),
    }
}

/// The one asked for, the only one, or the one named like the package.
pub fn choose_command(
    tool: &ToolRef,
    commands: &[String],
    preferred: &str,
    asked: Option<&str>,
) -> Result<String> {
    let wanted = asked.map(str::to_string).or_else(|| match commands {
        [only] => Some(only.clone()),
        many => many.iter().find(|command| *command == preferred).cloned(),
    });
    match wanted {
        Some(wanted) if commands.contains(&wanted) => Ok(wanted),
        _ if commands.is_empty() => Err(Stop::new(
            StopCode::NotFound,
            format!("{tool} is a library. It has no command to run"),
        )
        .next(format!("nodget add {tool}"))
        .into()),
        _ => {
            let mut stop = Stop::new(
                StopCode::NotFound,
                match asked {
                    Some(asked) => format!("{tool} has no command `{asked}`"),
                    None => format!("{tool} has several commands, so say which one"),
                },
            )
            .with("commands", commands);
            for command in commands.iter().take(5) {
                stop = stop.next(format!(
                    "nodget run {} --command {}",
                    crate::display::shell_quote(&tool.to_string()),
                    crate::display::shell_quote(command)
                ));
            }
            Err(stop.into())
        }
    }
}
