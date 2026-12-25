//! npm packages. npm works out the package list, Nodget fetches and checks the
//! files, and an engine only unpacks them.

use std::{collections::BTreeMap, path::Path};

use serde_json::Value;

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    toolchain,
};

mod facts;
mod lock;
mod loopback;
mod packument;
pub mod prepare;
mod signed;
pub mod timing;
mod unpacked;

pub use packument::{Packument, Registry};

use super::{
    adapter::{Options, choose_command},
    engine,
    files::FileCache,
    model::{Contents, FilePin, Notice, Resolved, Runtime, Weight, platform},
    recall::Standing,
    spec::ToolRef,
};

pub const LOCK: &str = "package-lock.json";
pub const PACKAGE: &str = "package.json";

pub fn resolve(
    tool: &ToolRef,
    options: &Options,
    cache: &FileCache,
    registry: &Registry,
) -> Result<Resolved> {
    let node = node_version()?;
    let name = &*tool.npm_name();
    let packument = Packument::fetch(registry, cache, name)?;
    let choice = packument
        .choose(tool, options, registry.me())
        .map_err(|error| why_missing(tool, registry, error))?;
    let package = |spec: &str| {
        serde_json::json!({
            "name": "nodget-tool",
            "version": "0.0.0",
            "private": true,
            "dependencies": { name: spec },
        })
    };
    let alone = choice
        .version
        .as_deref()
        .and_then(|version| lock::Lock::alone(name, &choice.spec, packument.version(version)?));
    let lock = match alone {
        // a yes is no use when nothing here can unpack it
        Some(_) if !engine::any() => return Err(missing("npm")),
        Some(lock) => lock,
        None => lock::Lock::make(registry, cache, &package(&choice.spec), choice.before)?,
    };
    let root = lock.root(name)?;
    root.check_platform(&tool.id())?;

    let packages = lock.for_this_computer()?;
    // npm's packages arrive through a Nodget registry with npm's own signatures
    let keys = registry.trusted_keys();
    if !keys.is_empty() {
        signed::check(&packages, registry, cache, &keys)?;
    }
    let mut files: Vec<FilePin> = Vec::new();
    let mut locations = BTreeMap::new();
    for package in &packages {
        locations.insert(package.digest.clone(), package.url.clone());
        files.push(FilePin {
            name: format!("{}@{}", package.name, package.version),
            digest: package.digest.clone(),
        });
    }
    files.sort();
    files.dedup();
    let bytes = cache.fetch_all(&files, &locations, registry.login())?;

    let commands: Vec<String> = root.commands(name).into_keys().collect();
    let short = name.rsplit('/').next().unwrap_or(name);
    let command = choose_command(tool, &commands, short, options.command.as_deref())?;
    let mut facts = facts::gather(&packument, &root.version, &lock, cache, options)?;
    facts.notices.splice(0..0, choice.notices);
    if registry.is_stand_in() {
        facts.notices.push(Notice::new(
            "npm-unreachable",
            Weight::Warn,
            format!(
                "npm did not answer, so {} did. Every file has npm's signature, but newer releases may be missing",
                registry.url
            ),
        ));
    }
    facts.download_bytes = Some(bytes);

    let mut recipe = BTreeMap::new();
    // `latest` and the version it stood for are the same files, so the same tool
    recipe.insert(LOCK.to_string(), lock.canonical(name, &root.version)?);
    recipe.insert(PACKAGE.to_string(), package(&root.version).to_string());
    let mut pins: Vec<_> = packages.iter().map(|package| package.pin()).collect();
    pins.sort();
    pins.dedup();
    Ok(Resolved {
        command,
        contents: Contents {
            tool: tool.id(),
            version: root.version.clone(),
            commands,
            files,
            packages: pins,
            runtime: Some(Runtime {
                name: "node".to_string(),
                version: node.split('.').next().unwrap_or(&node).to_string(),
            }),
            platform: platform(),
            scripts: options.allow_scripts,
            builds: false,
            recipe,
        },
        locations,
        facts,
    })
}

/// When a public package first appeared.
pub fn first_release(cache: &FileCache, name: &str) -> Option<u64> {
    Packument::fetch(&Registry::public().ok()?, cache, name)
        .ok()?
        .first_release()
}

/// A version that was taken back is missing for a reason, which the registry
/// knows.
fn why_missing(tool: &ToolRef, registry: &Registry, error: NodgetError) -> NodgetError {
    let (NodgetError::Stop(stop), Some(version)) = (&error, &tool.requested) else {
        return error;
    };
    if tool.origin != super::spec::Origin::Nodget || stop.code != StopCode::NotFound {
        return error;
    }
    let (word, why) = match crate::share::standing(registry, &tool.npm_name(), version) {
        Ok(Standing::Withdrawn(why)) => ("withdrawn", why),
        Ok(Standing::Harmful(why)) => ("found harmful", why),
        _ => return error,
    };
    let mut stop = (**stop).clone();
    stop.message = format!("{} {version} was {word}: {why}", tool.id());
    stop.into()
}

/// What npm says today about a version somebody has.
pub fn standing(cache: &FileCache, name: &str, version: &str) -> Result<Standing> {
    let packument = match Packument::fetch(&Registry::public()?, cache, name) {
        Err(error) if crate::contract::stop_code(&error) == Some(StopCode::NotFound) => {
            return Ok(Standing::Withdrawn("npm no longer has it".to_string()));
        }
        answer => answer?,
    };
    if packument.versions().any(|offered| offered == version) {
        return Ok(Standing::Fine);
    }
    // npm leaves this in place of a package it took down for security
    let held = packument
        .versions()
        .any(|offered| offered.starts_with("0.0.1-security"));
    Ok(if held {
        Standing::Harmful("npm took it down for security".to_string())
    } else {
        Standing::Withdrawn("npm no longer offers this version".to_string())
    })
}

/// `24.22.1`, asked of the `node` that would run the tool.
pub fn node_version() -> Result<String> {
    let mut command = toolchain::command_on_path("node").ok_or_else(|| missing("node"))?;
    let output = command
        .arg("--version")
        .output()
        .map_err(super::home::io(Path::new("node"), "running"))?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim()
        .trim_start_matches('v')
        .to_string())
}

pub fn missing(program: &str) -> NodgetError {
    Stop::new(
        StopCode::CannotRunHere,
        format!("npm tools need `{program}`, which is not on PATH"),
    )
    .with("missing", [program])
    .next(toolchain::how_to_get(program))
    .into()
}

/// npm ignores fields of the wrong type, and so does this.
fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_string)
}
