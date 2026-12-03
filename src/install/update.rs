use std::fs;

use crate::{
    artifact::canonical_sha512,
    display::{outln, terminal_safe},
    error::{GitxError, Result},
    preflight::Warning,
    prompt::{self, ConfirmAction},
    report,
};

use super::paths::InstallPaths;
use super::print_preflight;
use super::resolve::{ResolvedInstall, parse_install_source, resolve_install_record};
use super::shim::{is_generated_shim, is_legacy_shim, shim_body, shim_command, validate_tool_name};
use super::store::{
    InstallKind, InstallRecord, ensure_regular_file, read_record_with_body, read_records,
    replace_record, replace_record_and_shim,
};

/// Re-resolve the source originally used for an installed tool and replace its
/// pin only when the resolved identity changed.
pub fn update(name: &str, check: bool, yes: bool) -> Result<String> {
    let outcome = update_one(name, check, yes)?;
    Ok(render_update_detail(&outcome, check))
}

#[derive(Debug, Clone)]
pub(super) struct UpdateOutcome {
    pub(super) name: String,
    pub(super) source: String,
    pub(super) current_pin: String,
    pub(super) resolved_pin: String,
    pub(super) changes: Vec<UpdateChange>,
    pub(super) pin_changed: bool,
    pub(super) shim_changed: bool,
}

impl UpdateOutcome {
    pub(super) fn changed(&self) -> bool {
        !self.changes.is_empty() || self.shim_changed
    }
}

/// Resolve the latest identity for one installed tool; unless `check` is set,
/// apply any resulting pin or metadata change.
pub(super) fn update_one(name: &str, check: bool, yes: bool) -> Result<UpdateOutcome> {
    if !cfg!(unix) {
        return Err(GitxError::Message(
            "managed install shims are currently supported only on Unix-like systems".to_string(),
        ));
    }

    validate_tool_name(name)?;
    let paths = InstallPaths::discover()?;
    paths.validate_root()?;
    if !paths.home.exists() {
        return Err(GitxError::Message(format!(
            "`{name}` is not installed; see `gitx list`"
        )));
    }
    paths.validate_managed_dirs()?;

    let record_path = paths.record_path(name);
    let shim_path = paths.shim_path(name);
    if !record_path.exists() {
        return Err(GitxError::Message(format!(
            "`{name}` is not installed; see `gitx list`"
        )));
    }
    report::step("Reading the installed record and shim");
    let (previous, previous_record_body) = read_record_with_body(&record_path)?;
    if previous.name != name {
        return Err(GitxError::Message(format!(
            "install record {} belongs to `{}` instead of `{name}`",
            record_path.display(),
            previous.name
        )));
    }
    let shim_exists = fs::symlink_metadata(&shim_path).is_ok();
    if shim_exists {
        ensure_regular_file(&shim_path, "installed shim")?;
    }

    report::step("Resolving the original source again");
    let source = parse_install_source(&previous.source)?;
    let ResolvedInstall {
        record: mut next,
        mut warnings,
        manifest,
    } = resolve_install_record(&source)?;
    if next.kind != previous.kind {
        return Err(GitxError::Message(format!(
            "refusing to update `{name}` because its source changed from {} to {}",
            previous.kind, next.kind
        )));
    }

    // Updating a pin must not silently rename a command, including an install
    // that originally used `--as`.
    next.name = previous.name.clone();
    next.source = previous.source.clone();
    let expected_shim = shim_body(&shim_command(&next)?);
    // a deleted shim is out of sync, so update puts it back
    let current_shim = if shim_exists {
        Some(fs::read(&shim_path).map_err(|source| GitxError::Io {
            context: format!("reading installed shim {}", shim_path.display()),
            source,
        })?)
    } else {
        None
    };
    let shim_changed = if let Some(current_shim) = &current_shim {
        #[cfg(unix)]
        let shim_mode_changed = {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(&shim_path)
                .map_err(|source| GitxError::Io {
                    context: format!("inspecting installed shim {}", shim_path.display()),
                    source,
                })?
                .permissions()
                .mode()
                & 0o777
                != 0o755
        };
        #[cfg(not(unix))]
        let shim_mode_changed = false;
        let changed = current_shim.as_slice() != expected_shim.as_bytes() || shim_mode_changed;
        if changed && !is_generated_shim(current_shim) {
            return Err(GitxError::Message(format!(
                "refusing to replace modified installed shim {}; inspect it before updating",
                shim_path.display()
            )));
        }
        changed
    } else {
        true
    };
    let mut changes = record_changes(&previous, &next);
    if shim_changed {
        changes.push(UpdateChange {
            field: "Shim".to_string(),
            current: if shim_exists {
                "out of sync"
            } else {
                "missing"
            }
            .to_string(),
            resolved: "matches resolved pin".to_string(),
        });
    }
    // the same version with different bytes is a new pin, not a metadata
    // refresh, because the shim would run whatever the registry now serves
    let integrity_changed =
        !same_integrity(previous.integrity.as_deref(), next.integrity.as_deref());
    if integrity_changed && pinned_version(&previous) == pinned_version(&next) {
        warnings.push(Warning::elevated(format!(
            "`{}` now has a different integrity for the same version: {} -> {}",
            pinned_version(&next),
            previous.integrity.as_deref().unwrap_or("<none>"),
            next.integrity.as_deref().unwrap_or("<none>")
        )));
    }
    let outcome = UpdateOutcome {
        name: name.to_string(),
        source: previous.source.clone(),
        current_pin: previous.pinned.clone(),
        resolved_pin: next.pinned.clone(),
        pin_changed: pinned_version(&previous) != pinned_version(&next) || integrity_changed,
        shim_changed,
        changes,
    };

    // an unchanged pin keeps the consent given when it was installed. Shims
    // written before install asked for consent never recorded any, so
    // repairing one is a fresh install of that pin.
    // a missing shim leaves no trace of whether it was ever consented to
    let legacy_shim = shim_changed && current_shim.as_deref().is_none_or(is_legacy_shim);
    let needs_consent = outcome.pin_changed || legacy_shim;
    if needs_consent {
        print_preflight(
            "GitX update preflight",
            &next,
            manifest.as_ref(),
            &shim_path,
            &warnings,
        );
    }
    if check || !outcome.changed() {
        return Ok(outcome);
    }
    if needs_consent {
        prompt::confirm_if_needed(&warnings, yes, ConfirmAction::Update)?;
    }

    if outcome.pin_changed || outcome.shim_changed {
        report::step("Writing the new pin and shim");
        replace_record_and_shim(&paths, &next, &previous_record_body)?;
    } else {
        report::step("Refreshing managed install metadata");
        replace_record(&paths, &next)?;
    }
    Ok(outcome)
}

/// An npm pin without its `#sha512-...` suffix. Records from before registry
/// pins carried the suffix name the same bytes through their `integrity`, so
/// adding it is a shim refresh, not a new pin. Git pins end in a commit and
/// stay whole.
fn pinned_version(record: &InstallRecord) -> &str {
    match record.kind {
        InstallKind::Npm => record
            .pinned
            .rsplit_once("#sha512-")
            .map_or(record.pinned.as_str(), |(version, _)| version),
        InstallKind::Git => &record.pinned,
    }
}

fn same_integrity(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => match (canonical_sha512(left), canonical_sha512(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => left == right,
        },
        (left, right) => left == right,
    }
}

pub(super) fn render_update_detail(outcome: &UpdateOutcome, check: bool) -> String {
    let mut output = vec![format!("Update {}", terminal_safe(&outcome.name))];
    output.push(format!("Source: {}", terminal_safe(&outcome.source)));
    output.push(format!("Current: {}", terminal_safe(&outcome.current_pin)));
    output.push(format!(
        "Resolved: {}",
        terminal_safe(&outcome.resolved_pin)
    ));
    if outcome.changed() {
        output.push("Changes:".to_string());
        output.extend(outcome.changes.iter().map(UpdateChange::render));
    }

    if check {
        output.push(if outcome.changed() {
            if outcome.pin_changed {
                "Action: would replace the pinned target and record the shown metadata".to_string()
            } else if outcome.shim_changed {
                "Action: would repair the installed shim and refresh any changed metadata"
                    .to_string()
            } else {
                "Action: would refresh the recorded metadata; the pinned target is unchanged"
                    .to_string()
            }
        } else {
            "Action: no change; the current pin is already up to date".to_string()
        });
        return output.join("\n");
    }

    if !outcome.changed() {
        output.push("No update needed.".to_string());
        return output.join("\n");
    }

    if outcome.pin_changed {
        output.push(format!(
            "Updated pin: {}",
            terminal_safe(&outcome.resolved_pin)
        ));
    } else if outcome.shim_changed {
        if outcome.changes.len() > 1 {
            output.push("Updated metadata.".to_string());
        }
        output.push("Repaired installed shim.".to_string());
    } else {
        output.push("Updated metadata.".to_string());
    }
    output.join("\n")
}

/// Re-resolve every installed tool and refresh each pin whose resolved identity
/// changed. Per-tool failures are collected and reported in a summary; the run
/// fails after reporting when any tool could not be updated.
pub fn update_all(check: bool, yes: bool) -> Result<()> {
    if !cfg!(unix) {
        return Err(GitxError::Message(
            "managed install shims are currently supported only on Unix-like systems".to_string(),
        ));
    }

    let paths = InstallPaths::discover()?;
    paths.validate_root()?;
    if !paths.home.exists() {
        outln!("No tools installed.")?;
        return Ok(());
    }
    paths.validate_managed_dirs()?;

    let mut names: Vec<String> = read_records(&paths)?
        .into_iter()
        .map(|record| record.name)
        .collect();
    names.sort();

    if names.is_empty() {
        outln!("No tools installed.")?;
        return Ok(());
    }

    let mut updated = 0_usize;
    let mut failed = 0_usize;
    for name in &names {
        match update_one(name, check, yes) {
            Ok(outcome) => {
                if !outcome.changed() {
                    outln!("{}: up to date", terminal_safe(name))?;
                } else if check && outcome.shim_changed && !outcome.pin_changed {
                    let action = if outcome.changes.len() > 1 {
                        "would update metadata and repair shim"
                    } else {
                        "would repair shim"
                    };
                    outln!("{}: {action}", terminal_safe(name))?;
                } else if check {
                    outln!(
                        "{}: would update {} -> {}",
                        terminal_safe(name),
                        terminal_safe(&outcome.current_pin),
                        terminal_safe(&outcome.resolved_pin)
                    )?;
                } else if outcome.shim_changed && !outcome.pin_changed {
                    updated += 1;
                    let action = if outcome.changes.len() > 1 {
                        "updated metadata and repaired shim"
                    } else {
                        "repaired shim"
                    };
                    outln!("{}: {action}", terminal_safe(name))?;
                } else {
                    updated += 1;
                    outln!(
                        "{}: updated {} -> {}",
                        terminal_safe(name),
                        terminal_safe(&outcome.current_pin),
                        terminal_safe(&outcome.resolved_pin)
                    )?;
                }
            }
            Err(error) => {
                failed += 1;
                outln!(
                    "{}: failed: {}",
                    terminal_safe(name),
                    crate::render_error(&error)
                )?;
            }
        }
    }

    outln!(
        "Summary: {} checked, {updated} updated, {failed} failed",
        names.len()
    )?;

    if failed > 0 {
        return Err(GitxError::ToolExit {
            command: "gitx update --all".to_string(),
            code: 1,
        });
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UpdateChange {
    pub(super) field: String,
    pub(super) current: String,
    pub(super) resolved: String,
}

impl UpdateChange {
    pub(super) fn render(&self) -> String {
        format!(
            "  {}: {} -> {}",
            terminal_safe(&self.field),
            terminal_safe(&self.current),
            terminal_safe(&self.resolved)
        )
    }
}

pub(super) fn record_changes(
    current: &InstallRecord,
    resolved: &InstallRecord,
) -> Vec<UpdateChange> {
    let mut changes = Vec::new();
    add_change(
        &mut changes,
        "Kind",
        current.kind.as_str(),
        resolved.kind.as_str(),
    );
    add_change(&mut changes, "Pin", &current.pinned, &resolved.pinned);
    add_optional_change(
        &mut changes,
        "Runtime",
        current.runtime.as_deref(),
        resolved.runtime.as_deref(),
    );
    add_optional_change(
        &mut changes,
        "Integrity",
        current.integrity.as_deref(),
        resolved.integrity.as_deref(),
    );
    add_optional_change(
        &mut changes,
        "Description",
        current.description.as_deref(),
        resolved.description.as_deref(),
    );
    add_optional_change(
        &mut changes,
        "Homepage",
        current.homepage.as_deref(),
        resolved.homepage.as_deref(),
    );
    add_optional_change(
        &mut changes,
        "License",
        current.license.as_deref(),
        resolved.license.as_deref(),
    );
    add_optional_change(
        &mut changes,
        "Entrypoint",
        current.entrypoint.as_deref(),
        resolved.entrypoint.as_deref(),
    );
    add_list_change(
        &mut changes,
        "Binaries",
        &current.binaries,
        &resolved.binaries,
    );
    add_list_change(
        &mut changes,
        "Platform constraints",
        &current.platforms,
        &resolved.platforms,
    );
    add_list_change(
        &mut changes,
        "Runtime requirements",
        &current.requirements,
        &resolved.requirements,
    );

    let keys: std::collections::BTreeSet<_> = current
        .metadata
        .keys()
        .chain(resolved.metadata.keys())
        .collect();
    for key in keys {
        add_optional_change(
            &mut changes,
            &format!("Metadata.{key}"),
            current.metadata.get(key).map(String::as_str),
            resolved.metadata.get(key).map(String::as_str),
        );
    }

    changes
}

pub(super) fn add_change(
    changes: &mut Vec<UpdateChange>,
    field: &str,
    current: &str,
    resolved: &str,
) {
    if current != resolved {
        changes.push(UpdateChange {
            field: field.to_string(),
            current: current.to_string(),
            resolved: resolved.to_string(),
        });
    }
}

pub(super) fn add_optional_change(
    changes: &mut Vec<UpdateChange>,
    field: &str,
    current: Option<&str>,
    resolved: Option<&str>,
) {
    if current != resolved {
        changes.push(UpdateChange {
            field: field.to_string(),
            current: current.unwrap_or("<none>").to_string(),
            resolved: resolved.unwrap_or("<none>").to_string(),
        });
    }
}

pub(super) fn add_list_change(
    changes: &mut Vec<UpdateChange>,
    field: &str,
    current: &[String],
    resolved: &[String],
) {
    if current != resolved {
        changes.push(UpdateChange {
            field: field.to_string(),
            current: render_list(current),
            resolved: render_list(resolved),
        });
    }
}

pub(super) fn render_list(values: &[String]) -> String {
    if values.is_empty() {
        "<none>".to_string()
    } else {
        values.join(", ")
    }
}
