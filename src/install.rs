use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    cache::{CachePaths, home_dir, sanitize_key},
    display::{is_hidden_char, outln, terminal_safe},
    error::{GitxError, Result},
    git, inspect,
    manifest::{MANIFEST_FILE, Manifest, resolve_entry},
    npm,
    prompt::{self, ConfirmAction},
    report,
    source::Source,
    toolchain,
};

#[derive(Debug, Clone)]
pub struct InstallPaths {
    home: PathBuf,
}

impl InstallPaths {
    pub fn discover() -> Result<Self> {
        if let Some(home) = env::var_os("GITX_HOME") {
            return Ok(Self {
                home: PathBuf::from(home),
            });
        }

        Ok(Self {
            home: home_dir("GITX_HOME")?.join(".gitx"),
        })
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.home.join("bin")
    }

    pub fn records_dir(&self) -> PathBuf {
        self.home.join("installed")
    }

    pub fn shim_path(&self, name: &str) -> PathBuf {
        self.bin_dir().join(name)
    }

    pub fn record_path(&self, name: &str) -> PathBuf {
        self.records_dir().join(format!("{name}.json"))
    }

    fn ensure_dirs(&self) -> Result<()> {
        self.validate_root()?;
        for path in [self.bin_dir(), self.records_dir()] {
            fs::create_dir_all(&path).map_err(|source| GitxError::Io {
                context: format!("creating install directory {}", path.display()),
                source,
            })?;
        }
        // Re-resolve after creation so a pre-existing symlink cannot turn the
        // managed install root into the filesystem root, home, or cwd.
        self.validate_root()?;
        self.validate_managed_dirs()?;

        Ok(())
    }

    fn validate_managed_dirs(&self) -> Result<()> {
        let canonical_root = self.home.canonicalize().map_err(|source| GitxError::Io {
            context: format!("resolving install root {}", self.home.display()),
            source,
        })?;

        for path in [self.bin_dir(), self.records_dir()] {
            if !path.exists() {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).map_err(|source| GitxError::Io {
                context: format!("inspecting managed install directory {}", path.display()),
                source,
            })?;
            let resolved = path.canonicalize().map_err(|source| GitxError::Io {
                context: format!("resolving managed install directory {}", path.display()),
                source,
            })?;
            if metadata.file_type().is_symlink()
                || !metadata.is_dir()
                || !resolved.starts_with(&canonical_root)
                || resolved == canonical_root
            {
                return Err(GitxError::Message(format!(
                    "refusing unsafe managed install directory {}",
                    path.display()
                )));
            }
        }

        Ok(())
    }

    fn validate_root(&self) -> Result<()> {
        if self.home.as_os_str().is_empty() {
            return Err(GitxError::Message(
                "GITX_HOME cannot be an empty path".to_string(),
            ));
        }

        if self.home.to_string_lossy().chars().any(char::is_control) {
            return Err(GitxError::Message(
                "GITX_HOME cannot contain control characters".to_string(),
            ));
        }

        if self
            .home
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(GitxError::Message(format!(
                "GITX_HOME cannot contain parent-directory traversal: {}",
                self.home.display()
            )));
        }

        let absolute = if self.home.is_absolute() {
            self.home.clone()
        } else {
            env::current_dir()
                .map_err(|source| GitxError::Io {
                    context: "resolving current directory for GITX_HOME".to_string(),
                    source,
                })?
                .join(&self.home)
        };
        let resolved = resolve_with_existing_ancestor(&absolute)?;
        let current = env::current_dir()
            .and_then(|path| path.canonicalize())
            .map_err(|source| GitxError::Io {
                context: "resolving current directory for GITX_HOME".to_string(),
                source,
            })?;
        let user_home = env::var_os("HOME")
            .map(PathBuf::from)
            .map(|path| resolve_with_existing_ancestor(&path))
            .transpose()?;

        if resolved.parent().is_none()
            || resolved == current
            || user_home.as_ref().is_some_and(|home| resolved == *home)
        {
            return Err(GitxError::Message(format!(
                "refusing unsafe GITX_HOME {}",
                self.home.display()
            )));
        }

        Ok(())
    }
}

fn resolve_with_existing_ancestor(path: &Path) -> Result<PathBuf> {
    let mut ancestor = path;
    while !ancestor.exists() {
        ancestor = ancestor.parent().ok_or_else(|| {
            GitxError::Message(format!("cannot resolve install path {}", path.display()))
        })?;
    }

    let canonical_ancestor = ancestor.canonicalize().map_err(|source| GitxError::Io {
        context: format!("resolving install path ancestor {}", ancestor.display()),
        source,
    })?;
    let tail = path.strip_prefix(ancestor).map_err(|_| {
        GitxError::Message(format!("cannot resolve install path {}", path.display()))
    })?;

    Ok(canonical_ancestor.join(tail))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallRecord {
    name: String,
    kind: String,
    source: String,
    pinned: String,
    runtime: Option<String>,
    integrity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    entrypoint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    binaries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    platforms: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    requirements: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    metadata: BTreeMap<String, String>,
    installed_at: u64,
}

/// A managed tool that can be surfaced by local search without executing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledToolMatch {
    pub name: String,
    pub kind: String,
    pub pinned: String,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub runtime: Option<String>,
    pub entrypoint: Option<String>,
    pub binaries: Vec<String>,
    pub platforms: Vec<String>,
    pub requirements: Vec<String>,
    pub metadata: BTreeMap<String, String>,
}

pub fn install(input: &str, name_override: Option<&str>, yes: bool) -> Result<String> {
    if let Some(name) = name_override {
        validate_tool_name(name)?;
    }

    if !cfg!(unix) {
        return Err(GitxError::Message(
            "managed install shims are currently supported only on Unix-like systems".to_string(),
        ));
    }

    let paths = InstallPaths::discover()?;
    paths.ensure_dirs()?;
    // a chosen name can be checked before any network work
    if let Some(name) = name_override {
        ensure_not_installed(&paths, name)?;
    }

    let source = parse_install_source(input)?;

    report::step("Resolving the source to an immutable install record");
    let ResolvedInstall {
        mut record,
        warnings,
    } = resolve_install_record(&source)?;

    if let Some(name) = name_override {
        record.name = name.to_string();
    }

    validate_tool_name(&record.name)?;

    ensure_not_installed(&paths, &record.name)?;
    let shim_path = paths.shim_path(&record.name);
    let record_path = paths.record_path(&record.name);
    // the repo picked this name, so it must not quietly shadow `git` or `sudo`
    if name_override.is_none()
        && let Some(existing) = toolchain::find_on_path(&record.name)
    {
        return Err(GitxError::Message(format!(
            "`{}` already runs {} from PATH; pass --as NAME to pick another command name, or --as {} to shadow it on purpose",
            terminal_safe(&record.name),
            terminal_safe(&existing.display().to_string()),
            terminal_safe(&record.name)
        )));
    }
    let shim = shim_body(&shim_command(&record)?);
    let record_body = encode_record(&record_path, &record)?;
    print_preflight("GitX install preflight", &record, &shim_path, &warnings);
    prompt::confirm_if_needed(&warnings, yes, ConfirmAction::Install)?;
    report::step("Writing the managed install shim and record");
    // shim first: a record without its shim reads as installed but cannot run
    write_atomic_new(&shim_path, shim.as_bytes(), true)?;
    if let Err(error) = write_atomic_new(&record_path, &record_body, false) {
        let _ = fs::remove_file(&shim_path);
        return Err(error);
    }

    let mut output = vec![format!(
        "Installed {} -> {}",
        record.name,
        shim_path.display()
    )];
    output.push(format!("Pinned: {}", record.pinned));

    let bin_dir = paths.bin_dir();
    if !path_env_contains(&bin_dir) {
        output.push(format!(
            "Note: add {} to PATH to use installed tools directly",
            bin_dir.display()
        ));
    }

    Ok(output.join("\n"))
}

fn ensure_not_installed(paths: &InstallPaths, name: &str) -> Result<()> {
    if paths.shim_path(name).exists() || paths.record_path(name).exists() {
        return Err(GitxError::Message(format!(
            "`{name}` is already installed; remove it before replacing the pinned target"
        )));
    }
    Ok(())
}

/// Re-resolve the source originally used for an installed tool and replace its
/// immutable pin only when the resolved identity changed.
pub fn update(name: &str, check: bool, yes: bool) -> Result<String> {
    let outcome = update_one(name, check, yes)?;
    Ok(render_update_detail(&outcome, check))
}

#[derive(Debug, Clone)]
struct UpdateOutcome {
    name: String,
    source: String,
    current_pin: String,
    resolved_pin: String,
    changes: Vec<UpdateChange>,
    pin_changed: bool,
    shim_changed: bool,
}

impl UpdateOutcome {
    fn changed(&self) -> bool {
        !self.changes.is_empty() || self.shim_changed
    }
}

/// Resolve the latest identity for one installed tool; unless `check` is set,
/// apply any resulting pin or metadata change.
fn update_one(name: &str, check: bool, yes: bool) -> Result<UpdateOutcome> {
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
        warnings,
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
    let shim_changed = if shim_exists {
        let current_shim = fs::read(&shim_path).map_err(|source| GitxError::Io {
            context: format!("reading installed shim {}", shim_path.display()),
            source,
        })?;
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
        if changed && !is_generated_shim(&current_shim) {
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
    let outcome = UpdateOutcome {
        name: name.to_string(),
        source: previous.source.clone(),
        current_pin: previous.pinned.clone(),
        resolved_pin: next.pinned.clone(),
        pin_changed: previous.pinned != next.pinned,
        shim_changed,
        changes,
    };

    // an unchanged pin keeps the consent given when it was installed
    if outcome.pin_changed {
        print_preflight("GitX update preflight", &next, &shim_path, &warnings);
    }
    if check || !outcome.changed() {
        return Ok(outcome);
    }
    if outcome.pin_changed {
        prompt::confirm_if_needed(&warnings, yes, ConfirmAction::Update)?;
    }

    if outcome.pin_changed || outcome.shim_changed {
        report::step("Writing the new immutable pin and shim");
        replace_record_and_shim(&paths, &next, &previous_record_body)?;
    } else {
        report::step("Refreshing managed install metadata");
        replace_record(&paths, &next)?;
    }
    Ok(outcome)
}

fn render_update_detail(outcome: &UpdateOutcome, check: bool) -> String {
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

/// Find installed commands by name, pin, or source kind without touching the
/// network or executing a managed shim.
pub fn search(query: &str) -> Result<Vec<InstalledToolMatch>> {
    let paths = InstallPaths::discover()?;
    paths.validate_root()?;
    if !paths.home.exists() {
        return Ok(Vec::new());
    }
    paths.validate_managed_dirs()?;

    let normalized = query.trim().to_ascii_lowercase();
    let mut matches: Vec<_> = read_records(&paths)?
        .into_iter()
        .filter(|record| {
            let haystack = std::iter::once(record.name.as_str())
                .chain(std::iter::once(record.kind.as_str()))
                .chain(std::iter::once(record.pinned.as_str()))
                .chain(record.description.as_deref())
                .chain(record.homepage.as_deref())
                .chain(record.license.as_deref())
                .chain(record.entrypoint.as_deref())
                .chain(record.binaries.iter().map(String::as_str))
                .chain(record.metadata.keys().map(String::as_str))
                .chain(record.metadata.values().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            haystack.contains(&normalized)
        })
        .map(|record| InstalledToolMatch {
            name: record.name,
            kind: record.kind,
            pinned: record.pinned,
            description: record.description,
            homepage: record.homepage,
            license: record.license,
            runtime: record.runtime,
            entrypoint: record.entrypoint,
            binaries: record.binaries,
            platforms: record.platforms,
            requirements: record.requirements,
            metadata: record.metadata,
        })
        .collect();
    matches.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(matches)
}

pub fn remove(name: &str) -> Result<String> {
    validate_tool_name(name)?;
    let paths = InstallPaths::discover()?;
    paths.validate_root()?;
    if paths.home.exists() {
        paths.validate_managed_dirs()?;
    }
    let shim_path = paths.shim_path(name);
    let record_path = paths.record_path(name);
    if fs::symlink_metadata(&shim_path).is_ok() {
        ensure_regular_file(&shim_path, "installed shim")?;
        let body = fs::read(&shim_path).map_err(|source| GitxError::Io {
            context: format!("reading installed shim {}", shim_path.display()),
            source,
        })?;
        if !is_generated_shim(&body) {
            return Err(GitxError::Message(format!(
                "refusing to remove {} because GitX did not write it",
                shim_path.display()
            )));
        }
    }
    let mut removed = false;

    for path in [&shim_path, &record_path] {
        if path.exists() {
            fs::remove_file(path).map_err(|source| GitxError::Io {
                context: format!("removing {}", path.display()),
                source,
            })?;
            removed = true;
        }
    }

    if removed {
        Ok(format!("Removed {name}"))
    } else {
        Err(GitxError::Message(format!(
            "`{name}` is not installed; see `gitx list`"
        )))
    }
}

pub fn list() -> Result<String> {
    let paths = InstallPaths::discover()?;
    paths.validate_root()?;
    if paths.home.exists() {
        paths.validate_managed_dirs()?;
    }
    let mut records = read_records(&paths)?;

    if records.is_empty() {
        return Ok("No tools installed.".to_string());
    }

    records.sort_by(|left, right| left.name.cmp(&right.name));

    let mut output = vec![format!("{:<24} {:<6} {}", "name", "kind", "pinned target")];
    for record in records {
        output.push(format!(
            "{:<24} {:<6} {}",
            terminal_safe(&record.name),
            terminal_safe(&record.kind),
            terminal_safe(&record.pinned)
        ));
    }

    Ok(output.join("\n"))
}

/// A resolved install target and the preflight warnings that need consent
/// before it is written.
struct ResolvedInstall {
    record: InstallRecord,
    warnings: Vec<String>,
}

fn resolve_install_record(source: &Source) -> Result<ResolvedInstall> {
    match source {
        Source::Npm { .. } => install_npm(source.raw()),
        Source::Github { .. } | Source::Git { .. } => install_git(source),
        Source::Local { .. } => Err(GitxError::Message(
            "installing local paths is not supported yet; run them directly with `gitx run`"
                .to_string(),
        )),
    }
}

fn read_records(paths: &InstallPaths) -> Result<Vec<InstallRecord>> {
    let records_dir = paths.records_dir();
    if !records_dir.exists() {
        return Ok(Vec::new());
    }

    let mut records = Vec::new();
    for entry in fs::read_dir(&records_dir).map_err(|source| GitxError::Io {
        context: format!("reading install records {}", records_dir.display()),
        source,
    })? {
        let entry = entry.map_err(|source| GitxError::Io {
            context: format!("reading install record entry in {}", records_dir.display()),
            source,
        })?;
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        // one stray or corrupt file must not hide every other tool
        match read_record(&path) {
            Ok(record) => records.push(record),
            Err(error) => eprintln!(
                "note: skipping install record {}: {}",
                terminal_safe(&path.display().to_string()),
                crate::render_error(&error)
            ),
        }
    }

    Ok(records)
}

fn read_record(path: &Path) -> Result<InstallRecord> {
    Ok(read_record_with_body(path)?.0)
}

fn read_record_with_body(path: &Path) -> Result<(InstallRecord, Vec<u8>)> {
    ensure_regular_file(path, "install record")?;
    let body = fs::read(path).map_err(|source| GitxError::Io {
        context: format!("reading install record {}", path.display()),
        source,
    })?;
    let record =
        serde_json::from_slice::<InstallRecord>(&body).map_err(|source| GitxError::Json {
            context: format!("decoding install record {}", path.display()),
            source,
        })?;
    validate_record(&record)?;
    Ok((record, body))
}

fn validate_record(record: &InstallRecord) -> Result<()> {
    validate_tool_name(&record.name)?;
    if !matches!(record.kind.as_str(), "npm" | "git") {
        return Err(GitxError::Message(format!(
            "invalid installed tool kind `{}`",
            record.kind
        )));
    }
    if record.source.trim().is_empty()
        || record.pinned.trim().is_empty()
        || record.source.chars().any(is_hidden_char)
        || record.pinned.chars().any(is_hidden_char)
    {
        return Err(GitxError::Message(format!(
            "invalid install record for `{}`",
            record.name
        )));
    }

    let optional_text = [
        record.description.as_deref(),
        record.homepage.as_deref(),
        record.license.as_deref(),
        record.entrypoint.as_deref(),
        record.runtime.as_deref(),
        record.integrity.as_deref(),
    ];
    if optional_text
        .into_iter()
        .flatten()
        .any(|value| value.chars().any(is_hidden_char))
        || record
            .binaries
            .iter()
            .chain(record.platforms.iter())
            .chain(record.requirements.iter())
            .any(|value| value.chars().any(is_hidden_char))
        || record.metadata.iter().any(|(key, value)| {
            key.is_empty() || key.chars().any(is_hidden_char) || value.chars().any(is_hidden_char)
        })
    {
        return Err(GitxError::Message(format!(
            "invalid metadata in install record for `{}`",
            record.name
        )));
    }

    Ok(())
}

fn ensure_regular_file(path: &Path, kind: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path).map_err(|source| GitxError::Io {
        context: format!("inspecting {kind} {}", path.display()),
        source,
    })?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Err(GitxError::Message(format!(
            "refusing unsafe {kind} {}",
            path.display()
        )));
    }

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UpdateChange {
    field: String,
    current: String,
    resolved: String,
}

impl UpdateChange {
    fn render(&self) -> String {
        format!(
            "  {}: {} -> {}",
            terminal_safe(&self.field),
            terminal_safe(&self.current),
            terminal_safe(&self.resolved)
        )
    }
}

fn record_changes(current: &InstallRecord, resolved: &InstallRecord) -> Vec<UpdateChange> {
    let mut changes = Vec::new();
    add_change(&mut changes, "Kind", &current.kind, &resolved.kind);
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

fn add_change(changes: &mut Vec<UpdateChange>, field: &str, current: &str, resolved: &str) {
    if current != resolved {
        changes.push(UpdateChange {
            field: field.to_string(),
            current: current.to_string(),
            resolved: resolved.to_string(),
        });
    }
}

fn add_optional_change(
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

fn add_list_change(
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

fn render_list(values: &[String]) -> String {
    if values.is_empty() {
        "<none>".to_string()
    } else {
        values.join(", ")
    }
}

fn install_npm(raw: &str) -> Result<ResolvedInstall> {
    let inspection = npm::inspect_package_spec(raw)?;
    if inspection.has_deny_findings {
        return Err(GitxError::Message(format!(
            "refusing to install {}@{} because its metadata has deny-level lifecycle-script findings; inspect it and use an explicit one-off execution override only if you accept that risk",
            inspection.package, inspection.version
        )));
    }
    if inspection.compatibility.status == crate::catalog::CompatibilityStatus::Incompatible {
        return Err(GitxError::Message(format!(
            "refusing to install {}@{} because it is incompatible with this host: {}",
            inspection.package, inspection.version, inspection.compatibility.summary
        )));
    }
    let name = inspection
        .bin
        .clone()
        .ok_or_else(|| {
            GitxError::Message(format!(
                "package `{}` has no single bin to install; install is limited to single-bin packages for now",
                inspection.package
            ))
        })?;

    let record = InstallRecord {
        name: sanitize_key(&name),
        kind: "npm".to_string(),
        source: raw.to_string(),
        pinned: format!("npm:{}@{}", inspection.package, inspection.version),
        runtime: Some("node".to_string()),
        integrity: inspection.integrity,
        description: inspection.description,
        homepage: inspection.homepage,
        license: inspection.license,
        entrypoint: inspection.bin,
        binaries: inspection.bins,
        platforms: inspection.platforms,
        requirements: inspection.requirements,
        metadata: BTreeMap::new(),
        installed_at: unix_now(),
    };
    Ok(ResolvedInstall {
        record,
        warnings: inspection.warnings,
    })
}

fn install_git(source: &Source) -> Result<ResolvedInstall> {
    let cache_paths = CachePaths::discover()?;
    cache_paths.ensure_base_dirs()?;

    let checkout = git::checkout_source(&cache_paths, source)?;
    let manifest = Manifest::from_path(checkout.dir.join(MANIFEST_FILE))?;
    resolve_entry(&checkout.dir, &manifest.entry)?;

    let mut warnings = Vec::new();
    if let Some(name) = &checkout.requested_ref {
        warnings.push(format!(
            "Ref `{name}` is mutable; this install is pinned to commit {}.",
            checkout.commit
        ));
    }
    warnings.extend(inspect::transport_warnings(source));
    warnings.extend(inspect::manifest_warnings(&manifest));

    let pinned = match source {
        Source::Github { owner, repo, .. } => {
            format!("github:{owner}/{repo}#{}", checkout.commit)
        }
        _ => format!("{}#{}", checkout.remote, checkout.commit),
    };

    let record = InstallRecord {
        name: sanitize_key(&manifest.name),
        kind: "git".to_string(),
        source: source.raw().to_string(),
        pinned,
        runtime: Some(manifest.runtime.clone()),
        integrity: None,
        description: manifest.description.clone(),
        homepage: manifest
            .metadata
            .get("homepage")
            .or_else(|| manifest.metadata.get("repository"))
            .or_else(|| manifest.metadata.get("url"))
            .cloned(),
        license: manifest.metadata.get("license").cloned(),
        entrypoint: Some(manifest.entry.clone()),
        binaries: Vec::new(),
        platforms: manifest
            .metadata
            .get("platforms")
            .map(|platforms| {
                platforms
                    .split(',')
                    .map(str::trim)
                    .filter(|platform| !platform.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        requirements: Vec::new(),
        metadata: manifest.metadata.clone(),
        installed_at: unix_now(),
    };
    Ok(ResolvedInstall { record, warnings })
}

fn print_preflight(heading: &str, record: &InstallRecord, shim_path: &Path, warnings: &[String]) {
    eprintln!("{heading}");
    eprintln!("Source: {}", terminal_safe(&record.source));
    eprintln!("Pinned: {}", terminal_safe(&record.pinned));
    eprintln!(
        "Command: {} -> {}",
        terminal_safe(&record.name),
        terminal_safe(&shim_path.display().to_string())
    );
    if let Some(runtime) = &record.runtime {
        eprintln!("Runtime: {}", terminal_safe(runtime));
    }
    eprintln!("Risk: {}", inspect::risk_level(warnings));
    eprintln!(
        "Policy: {}",
        if warnings.is_empty() { "allow" } else { "ask" }
    );
    if warnings.is_empty() {
        eprintln!("Warnings: none");
    } else {
        eprintln!("Warnings:");
        for warning in warnings {
            eprintln!("  - {}", terminal_safe(warning));
        }
    }
}

fn parse_install_source(input: &str) -> Result<Source> {
    match Source::parse(input) {
        Ok(source) => Ok(source),
        // bare names like `prettier` install from npm
        Err(GitxError::UnsupportedSource(_)) => Source::parse(&format!("npm:{input}")),
        Err(error) => Err(error),
    }
}

/// The shim calls this gitx by absolute path, so it cannot recurse into
/// itself or into another `gitx` earlier on PATH.
fn shim_command(record: &InstallRecord) -> Result<String> {
    let gitx = env::current_exe().map_err(|source| GitxError::Io {
        context: "finding the gitx executable for the shim".to_string(),
        source,
    })?;
    let gitx = gitx.to_str().ok_or_else(|| {
        GitxError::Message(format!(
            "the gitx executable path {} is not valid UTF-8",
            gitx.display()
        ))
    })?;
    let gitx = shell_quote(gitx);
    Ok(match record.kind.as_str() {
        "npm" => format!(
            "exec {gitx} exec {} --yes -- \"$@\"",
            shell_quote(record.pinned.trim_start_matches("npm:"))
        ),
        _ => format!(
            "exec {gitx} run {} --yes -- \"$@\"",
            shell_quote(&record.pinned)
        ),
    })
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn validate_tool_name(name: &str) -> Result<()> {
    if name == "gitx" {
        return Err(GitxError::Message(
            "`gitx` is reserved for GitX itself; pass --as NAME".to_string(),
        ));
    }
    let valid = !name.is_empty()
        && !matches!(name, "." | "..")
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_' | '+' | '=')
        });

    if valid {
        Ok(())
    } else {
        Err(GitxError::Message(format!(
            "invalid installed tool name `{name}`; expected letters, numbers, `.`, `-`, `_`, `+`, or `=`"
        )))
    }
}

fn replace_record(paths: &InstallPaths, record: &InstallRecord) -> Result<()> {
    let path = paths.record_path(&record.name);
    let body = encode_record(&path, record)?;
    write_atomic_replace(&path, &body, false)
}

fn replace_record_and_shim(
    paths: &InstallPaths,
    record: &InstallRecord,
    previous_record_body: &[u8],
) -> Result<()> {
    let record_path = paths.record_path(&record.name);
    let shim_path = paths.shim_path(&record.name);
    let record_body = encode_record(&record_path, record)?;
    let shim_body = shim_body(&shim_command(record)?);

    write_atomic_replace(&record_path, &record_body, false)?;
    if let Err(update_error) = write_atomic_replace(&shim_path, shim_body.as_bytes(), true) {
        if let Err(rollback_error) = write_atomic_replace(&record_path, previous_record_body, false)
        {
            return Err(GitxError::Message(format!(
                "updating `{}` failed: {update_error}; restoring the previous install record also failed: {rollback_error}",
                record.name
            )));
        }
        return Err(update_error);
    }

    Ok(())
}

fn encode_record(path: &Path, record: &InstallRecord) -> Result<Vec<u8>> {
    // never write a record that the reader would reject
    validate_record(record)?;
    serde_json::to_vec_pretty(record).map_err(|source| GitxError::Json {
        context: format!("encoding install record {}", path.display()),
        source,
    })
}

fn shim_body(command: &str) -> String {
    format!("#!/bin/sh\n# generated by gitx install; do not edit\n{command}\n")
}

fn is_generated_shim(body: &[u8]) -> bool {
    let Ok(body) = std::str::from_utf8(body) else {
        return false;
    };
    let Some(command) = body.strip_prefix("#!/bin/sh\n# generated by gitx install; do not edit\n")
    else {
        return false;
    };
    let Some(command) = command.strip_suffix(" --yes -- \"$@\"\n") else {
        return false;
    };
    // older shims called `gitx` from PATH, newer ones a quoted absolute path
    command.starts_with("exec ")
        && (command.contains(" run '") || command.contains(" exec '"))
        && command.ends_with('\'')
        && !command.chars().any(char::is_control)
}

fn write_atomic_new(path: &Path, body: &[u8], executable: bool) -> Result<()> {
    write_atomic(path, body, executable, true)
}

fn write_atomic_replace(path: &Path, body: &[u8], executable: bool) -> Result<()> {
    write_atomic(path, body, executable, false)
}

fn write_atomic(path: &Path, body: &[u8], executable: bool, no_clobber: bool) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| GitxError::Message(format!("invalid install path {}", path.display())))?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|source| GitxError::Io {
            context: format!("creating temporary install file in {}", parent.display()),
            source,
        })?;
    temporary
        .write_all(body)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|source| GitxError::Io {
            context: format!("writing temporary install file for {}", path.display()),
            source,
        })?;

    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))
            .map_err(|source| GitxError::Io {
                context: format!("marking shim executable {}", path.display()),
                source,
            })?;
    }

    #[cfg(not(unix))]
    let _ = executable;

    if no_clobber {
        temporary
            .persist_noclobber(path)
            .map(|_| ())
            .map_err(|error| GitxError::Io {
                context: format!("installing {} without overwriting it", path.display()),
                source: error.error,
            })
    } else {
        temporary
            .persist(path)
            .map(|_| ())
            .map_err(|error| GitxError::Io {
                context: format!("replacing installed file {}", path.display()),
                source: error.error,
            })
    }
}

fn path_env_contains(dir: &Path) -> bool {
    let Some(paths) = env::var_os("PATH") else {
        return false;
    };

    env::split_paths(&paths).any(|entry| entry == dir)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use super::{InstallPaths, shell_quote, validate_tool_name, write_atomic_new};

    #[test]
    fn shell_quotes_pinned_sources_without_command_injection() {
        assert_eq!(
            shell_quote("github:owner/repo#abc"),
            "'github:owner/repo#abc'"
        );
        assert_eq!(
            shell_quote("file:///tmp/it's-a-tool#abc"),
            "'file:///tmp/it'\"'\"'s-a-tool#abc'"
        );
    }

    #[test]
    fn installed_tool_names_cannot_escape_managed_directories() {
        for invalid in ["", ".", "..", "../tool", "/tmp/tool", "tool/name", "gitx"] {
            assert!(validate_tool_name(invalid).is_err(), "accepted {invalid:?}");
        }
        for valid in ["prettier", "+eslint=js", "tool-1.0"] {
            assert!(validate_tool_name(valid).is_ok(), "rejected {valid:?}");
        }
    }

    #[test]
    fn atomic_install_writes_do_not_replace_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("tool");

        write_atomic_new(&path, b"first", false).unwrap();
        assert!(write_atomic_new(&path, b"second", false).is_err());

        assert_eq!(fs::read(path).unwrap(), b"first");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_install_roots_symlinked_to_the_current_directory() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        symlink(env::current_dir().unwrap(), &root).unwrap();

        let paths = InstallPaths { home: root };
        assert!(paths.validate_root().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_managed_directory_symlinks_that_escape_the_install_root() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, home.join("bin")).unwrap();
        let paths = InstallPaths { home };

        assert!(paths.ensure_dirs().is_err());
        assert!(fs::read_dir(outside).unwrap().next().is_none());
    }
}
