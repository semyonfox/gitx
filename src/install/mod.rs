use std::{collections::BTreeMap, fs, path::Path};

use crate::{
    display::terminal_safe,
    error::{GitxError, Result},
    inspect,
    manifest::Manifest,
    preflight::{self, Warning},
    prompt::{self, ConfirmAction},
    report, toolchain,
};

mod paths;
mod resolve;
mod shim;
mod store;
mod update;

pub(crate) use paths::InstallPaths;
pub(crate) use store::InstallKind;
pub(crate) use update::{update, update_all};

use resolve::{ResolvedInstall, parse_install_source, resolve_install_record};
use shim::{is_generated_shim, path_env_contains, shim_body, shim_command, validate_tool_name};
use store::{InstallRecord, encode_record, ensure_regular_file, read_records, write_atomic_new};

/// A managed tool that can be surfaced by local search without executing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledToolMatch {
    pub name: String,
    pub kind: InstallKind,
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
        manifest,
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
    print_preflight(
        "GitX install preflight",
        &record,
        manifest.as_ref(),
        &shim_path,
        &warnings,
    );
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
            record.kind,
            terminal_safe(&record.pinned)
        ));
    }

    Ok(output.join("\n"))
}

fn print_preflight(
    heading: &str,
    record: &InstallRecord,
    manifest: Option<&Manifest>,
    shim_path: &Path,
    warnings: &[Warning],
) {
    eprintln!("{heading}");
    eprintln!("Source: {}", terminal_safe(&record.source));
    eprintln!("Pinned: {}", terminal_safe(&record.pinned));
    eprintln!(
        "Command: {} -> {}",
        terminal_safe(&record.name),
        terminal_safe(&shim_path.display().to_string())
    );
    match manifest {
        Some(manifest) => {
            for line in inspect::manifest_lines(manifest) {
                eprintln!("{line}");
            }
        }
        None => {
            if let Some(runtime) = &record.runtime {
                eprintln!("Runtime: {}", terminal_safe(runtime));
            }
        }
    }
    preflight::print(warnings);
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use super::paths::InstallPaths;
    use super::shim::validate_tool_name;
    use super::store::write_atomic_new;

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
