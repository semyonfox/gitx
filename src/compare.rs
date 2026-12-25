use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::{
    cache::CachePaths,
    display::terminal_safe,
    error::{NodgetError, Result},
    git, inspect,
    manifest::{MANIFEST_FILE, Manifest, resolve_entry},
    npm::{self, PackageReview},
    report,
    source::Source,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Comparison<'a> {
    schema_version: u32,
    before: &'a Snapshot,
    after: &'a Snapshot,
    lifecycle_changes: Option<Vec<ScriptChange<'a>>>,
}

#[derive(Serialize)]
struct Snapshot {
    source: String,
    #[serde(flatten)]
    target: Target,
}

#[derive(PartialEq, Eq, Serialize)]
#[serde(
    tag = "sourceType",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Target {
    Npm(PackageReview),
    Git {
        origin: String,
        resolved_commit: String,
        tool_name: String,
        runtime: String,
        entrypoint: String,
        warnings: Vec<String>,
    },
}

#[derive(Serialize)]
struct ScriptChange<'a> {
    script: &'a str,
    before: Option<&'a str>,
    after: Option<&'a str>,
}

pub(crate) fn compare(before: &str, after: &str, json: bool) -> Result<String> {
    let before = Source::parse(before)?;
    let after = Source::parse(after)?;
    let paths = CachePaths::discover()?;
    paths.ensure_base_dirs()?;
    let before = snapshot(&paths, &before)?;
    let after = snapshot(&paths, &after)?;
    let comparison = Comparison {
        schema_version: 1,
        before: &before,
        after: &after,
        lifecycle_changes: match (&before.target, &after.target) {
            (Target::Npm(old), Target::Npm(new)) => Some(script_changes(old, new)),
            _ => None,
        },
    };
    if json {
        return serde_json::to_string_pretty(&comparison).map_err(|source| NodgetError::Json {
            context: "encoding tool comparison".to_string(),
            source,
        });
    }
    Ok(comparison.render())
}

fn snapshot(paths: &CachePaths, source: &Source) -> Result<Snapshot> {
    report::step(format!("Resolving {} for comparison", source.raw()));
    let target = match source {
        Source::Npm { .. } => Target::Npm(npm::review_package(paths, source.raw())?),
        Source::Git { .. } | Source::Github { .. } => {
            let checkout = git::checkout_source(paths, source)?;
            let manifest = Manifest::from_path(checkout.dir.join(MANIFEST_FILE))?;
            resolve_entry(&checkout.dir, &manifest.entry)?;
            let reference = checkout.requested_ref.as_deref().map(|name| (name, checkout.commit.as_str()));
            let warnings = inspect::tool_warnings(source, reference, &manifest)
                .into_iter().map(|warning| warning.text).collect();
            Target::Git {
                origin: checkout.remote,
                resolved_commit: checkout.commit,
                tool_name: manifest.name,
                runtime: manifest.runtime,
                entrypoint: manifest.entry,
                warnings,
            }
        }
        Source::Local { .. } => return Err(NodgetError::Message(
            "compare needs a Git or npm source with a resolved identity, use inspect for a local directory".to_string(),
        )),
    };
    Ok(Snapshot {
        source: source.raw().to_string(),
        target,
    })
}

fn script_changes<'a>(old: &'a PackageReview, new: &'a PackageReview) -> Vec<ScriptChange<'a>> {
    let before = &old.lifecycle_scripts;
    let after = &new.lifecycle_scripts;
    before
        .keys()
        .chain(after.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|script| {
            let before = before.get(script).map(String::as_str);
            let after = after.get(script).map(String::as_str);
            (before != after).then_some(ScriptChange {
                script,
                before,
                after,
            })
        })
        .collect()
}

/// What someone needs to decide on an npm version change, one fact a line.
pub(crate) fn package_changes(old: &PackageReview, new: &PackageReview) -> Vec<String> {
    let mut lines = Vec::new();
    map_changes("Command", &old.binaries, &new.binaries, &mut lines);
    map_changes(
        "Install script",
        &old.lifecycle_scripts,
        &new.lifecycle_scripts,
        &mut lines,
    );
    map_changes(
        "Dependency",
        &old.dependencies,
        &new.dependencies,
        &mut lines,
    );
    if lines.is_empty() {
        lines.push("Commands, install scripts and direct dependencies are unchanged.".to_string());
    }
    lines.push(match (&old.registry_publisher, &new.registry_publisher) {
        (Some(old), Some(new)) if old == new => format!("Publisher unchanged: {new}"),
        (None, None) => "Publisher unknown for both versions.".to_string(),
        (old, new) => format!(
            "Publisher changed: {} -> {}",
            old.as_deref().unwrap_or("unknown"),
            new.as_deref().unwrap_or("unknown")
        ),
    });
    if old.integrity != new.integrity {
        lines.push("The code differs and was not reviewed.".to_string());
    }
    lines
}

fn map_changes(
    label: &str,
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
    lines: &mut Vec<String>,
) {
    for name in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
        match (old.get(name), new.get(name)) {
            (Some(old), Some(new)) if old == new => {}
            (Some(old), Some(new)) => {
                lines.push(format!("{label} changed: {name}: {old} -> {new}"));
            }
            (None, Some(new)) => lines.push(format!("{label} added: {name}: {new}")),
            (Some(old), None) => lines.push(format!("{label} removed: {name}: {old}")),
            (None, None) => {}
        }
    }
}

impl Comparison<'_> {
    fn render(&self) -> String {
        let mut lines = Vec::new();
        self.before.render("Before", &mut lines);
        self.after.render("After", &mut lines);
        match (&self.before.target, &self.after.target) {
            (Target::Npm(old), Target::Npm(new)) => lines.extend(package_changes(old, new)),
            (old, new) if old == new => lines.push("No changes to the reported facts.".to_string()),
            _ => {}
        }
        lines
            .iter()
            .map(|line| terminal_safe(line))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Snapshot {
    fn render(&self, label: &str, lines: &mut Vec<String>) {
        lines.push(format!("{label}: {}", self.source));
        let warnings = match &self.target {
            Target::Npm(package) => {
                lines.push(format!("  Origin: {}", package.origin));
                lines.push(format!(
                    "  Package: {}@{}",
                    package.package, package.package_version
                ));
                lines.push(format!(
                    "  Integrity ({}): {}",
                    package.integrity_source, package.integrity
                ));
                lines.push(format!(
                    "  Registry publisher (unverified): {}",
                    package.registry_publisher.as_deref().unwrap_or("unknown")
                ));
                lines.push(format!(
                    "  Default bin: {}",
                    package.bin.as_deref().unwrap_or("unknown")
                ));
                for (name, path) in &package.binaries {
                    lines.push(format!("  Bin {name}: {path}"));
                }
                for (name, command) in &package.lifecycle_scripts {
                    lines.push(format!("  {name}: {command}"));
                }
                &package.warnings
            }
            Target::Git {
                origin,
                resolved_commit,
                tool_name,
                runtime,
                entrypoint,
                warnings,
            } => {
                lines.push(format!("  Origin: {origin}"));
                lines.push(format!("  Commit: {resolved_commit}"));
                lines.push(format!("  Tool: {tool_name}"));
                lines.push(format!("  Runtime: {runtime}"));
                lines.push(format!("  Entrypoint: {entrypoint}"));
                warnings
            }
        };
        lines.extend(
            warnings
                .iter()
                .map(|warning| format!("  Warning: {warning}")),
        );
    }
}
