//! The managed install is two files, and only one combination is an install.
//! The shim is what actually runs. The record is what `list` claims.
//! Publishing the record first lets those two disagree, and the old updater
//! did that. `list` and `search` then reported the new pin while the command
//! still ran the old one.

use std::{fs, io::ErrorKind, path::Path};

use crate::{
    display::terminal_safe,
    error::{GitxError, Result},
};

use super::paths::InstallPaths;
use super::shim::{executed_pin, shim_target};
use super::store::{
    InstallRecord, encode_record, read_record_with_body, read_records, regular_file_metadata,
    replace_record, write_atomic_new, write_atomic_replace,
};

/// Which managed file is published. The legal order is the shim, then the
/// record. The reverse is the rejected publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PublishStep {
    Shim,
    Record,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InstallEvent {
    /// Report this phase as a runnable install of the record pin.
    ObserveInstalled,
    /// Write a new record while the shim still names the previous pin.
    PublishRecordAheadOfShim,
}

/// What the shim and the record mean together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InstallPhase {
    Absent,
    /// A generated shim with no record. Install writes the shim first, so a
    /// crash leaves this behind. It is not an install.
    PendingShim {
        name: String,
        shim_pin: String,
    },
    /// A record whose shim is gone. Remove deletes the shim first, and a
    /// deleted shim is repaired by update rather than listed as installed.
    OrphanRecord {
        name: String,
        record_pin: String,
    },
    /// The shim on disk was not written by GitX, so the record pin is not
    /// what the command runs.
    ForeignShim {
        name: String,
        record_pin: String,
    },
    /// Both files exist and name different pins.
    Diverged {
        name: String,
        record_pin: String,
        shim_pin: String,
    },
    Installed {
        name: String,
        pin: String,
    },
}

impl InstallPhase {
    pub(super) fn apply(self, event: InstallEvent) -> Result<Self> {
        match event {
            InstallEvent::PublishRecordAheadOfShim => Err(GitxError::Message(
                "refusing to publish an install record before its shim matches that record"
                    .to_string(),
            )),
            InstallEvent::ObserveInstalled => match &self {
                Self::Installed { .. } => Ok(self),
                other => Err(GitxError::Message(other.observe_refusal())),
            },
        }
    }

    fn observe_refusal(&self) -> String {
        match self {
            Self::Installed { name, pin } => format!(
                "`{}` is installed at {}",
                terminal_safe(name),
                terminal_safe(pin)
            ),
            Self::Absent => "nothing is installed".to_string(),
            Self::PendingShim { name, shim_pin } => format!(
                "`{}` is not installed: its shim runs {} and it has no record",
                terminal_safe(name),
                terminal_safe(shim_pin)
            ),
            Self::OrphanRecord { name, .. } => format!(
                "`{}` is not installed: its record has no shim",
                terminal_safe(name)
            ),
            Self::ForeignShim { name, .. } => format!(
                "`{}` is not installed: its shim was not written by GitX",
                terminal_safe(name)
            ),
            Self::Diverged {
                name,
                record_pin,
                shim_pin,
            } => format!(
                "`{}` is not installed: its record says {} and its shim still runs {}",
                terminal_safe(name),
                terminal_safe(record_pin),
                terminal_safe(shim_pin)
            ),
        }
    }
}

pub(super) fn publish_steps() -> [PublishStep; 2] {
    [PublishStep::Shim, PublishStep::Record]
}

/// Reject every order except shim then record. The old updater wrote the
/// record first.
pub(super) fn admit_publish_order(steps: &[PublishStep]) -> Result<()> {
    let event = match steps {
        [PublishStep::Shim, PublishStep::Record] => return Ok(()),
        _ => InstallEvent::PublishRecordAheadOfShim,
    };
    InstallPhase::Absent.apply(event).map(|_| ())
}

pub(super) fn classify_record(
    paths: &InstallPaths,
    record: &InstallRecord,
) -> Result<InstallPhase> {
    let name = record.name.clone();
    let shim_path = paths.shim_path(&name);
    let metadata = match fs::symlink_metadata(&shim_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(InstallPhase::OrphanRecord {
                name,
                record_pin: record.pinned.clone(),
            });
        }
        Err(source) => {
            return Err(GitxError::Io {
                context: format!("inspecting installed shim {}", shim_path.display()),
                source,
            });
        }
    };
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        return Ok(InstallPhase::ForeignShim {
            name,
            record_pin: record.pinned.clone(),
        });
    }

    let body = fs::read(&shim_path).map_err(|source| GitxError::Io {
        context: format!("reading installed shim {}", shim_path.display()),
        source,
    })?;
    let Some(shim_pin) = shim_target(&body) else {
        return Ok(InstallPhase::ForeignShim {
            name,
            record_pin: record.pinned.clone(),
        });
    };
    if shim_pin != executed_pin(record) {
        return Ok(InstallPhase::Diverged {
            name,
            record_pin: record.pinned.clone(),
            shim_pin,
        });
    }
    Ok(InstallPhase::Installed {
        name,
        pin: record.pinned.clone(),
    })
}

/// Records whose shim runs the same pin. Anything else is noted and left out,
/// because listing it would repeat the lie the old code allowed.
pub(super) fn visible_records(paths: &InstallPaths) -> Result<Vec<InstallRecord>> {
    let mut visible = Vec::new();
    for record in read_records(paths)? {
        match classify_record(paths, &record) {
            Ok(phase) => match phase.apply(InstallEvent::ObserveInstalled) {
                Ok(_) => visible.push(record),
                Err(error) => eprintln!("note: {error}"),
            },
            Err(error) => eprintln!(
                "note: skipping install record for `{}`: {}",
                terminal_safe(&record.name),
                crate::render_error(&error)
            ),
        }
    }
    for phase in pending_shims(paths)? {
        if let Err(error) = phase.apply(InstallEvent::ObserveInstalled) {
            eprintln!("note: {error}");
        }
    }
    Ok(visible)
}

fn pending_shims(paths: &InstallPaths) -> Result<Vec<InstallPhase>> {
    let bin = paths.bin_dir();
    if !bin.exists() {
        return Ok(Vec::new());
    }
    let mut pending = Vec::new();
    for entry in fs::read_dir(&bin).map_err(|source| GitxError::Io {
        context: format!("reading installed shims {}", bin.display()),
        source,
    })? {
        let entry = entry.map_err(|source| GitxError::Io {
            context: format!("reading installed shim entry in {}", bin.display()),
            source,
        })?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if paths.record_path(&name).exists() {
            continue;
        }
        let file_type = entry.file_type().map_err(|source| GitxError::Io {
            context: format!("inspecting installed shim {}", entry.path().display()),
            source,
        })?;
        if !file_type.is_file() || file_type.is_symlink() {
            continue;
        }
        let Ok(body) = fs::read(entry.path()) else {
            continue;
        };
        if let Some(shim_pin) = shim_target(&body) {
            pending.push(InstallPhase::PendingShim { name, shim_pin });
        }
    }
    Ok(pending)
}

pub(super) fn publish_new(
    shim_path: &Path,
    shim: &str,
    record_path: &Path,
    record_body: &[u8],
) -> Result<()> {
    admit_publish_order(&publish_steps())?;
    let mut shim_written = false;
    for step in publish_steps() {
        match step {
            PublishStep::Shim => {
                write_atomic_new(shim_path, shim.as_bytes(), true)?;
                shim_written = true;
            }
            PublishStep::Record => {
                if let Err(error) = write_atomic_new(record_path, record_body, false) {
                    if shim_written {
                        let _ = fs::remove_file(shim_path);
                    }
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

pub(super) enum UpdateWrite {
    RecordOnly,
    RecordAndShim(String),
}

#[derive(PartialEq, Eq)]
pub(super) struct ShimSnapshot {
    pub(super) body: Vec<u8>,
    permissions: fs::Permissions,
}

impl ShimSnapshot {
    pub(super) fn read(path: &Path) -> Result<Option<Self>> {
        let metadata = match regular_file_metadata(path, "installed shim") {
            Ok(metadata) => metadata,
            Err(GitxError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let body = fs::read(path).map_err(|source| GitxError::Io {
            context: format!("reading installed shim {}", path.display()),
            source,
        })?;
        Ok(Some(Self {
            body,
            permissions: metadata.permissions(),
        }))
    }

    pub(super) fn needs_repair(&self, expected: &[u8]) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if self.permissions.mode() & 0o777 != 0o755 {
                return true;
            }
        }
        self.body != expected
    }
}

pub(super) struct UpdateBase {
    pub(super) record_body: Vec<u8>,
    pub(super) shim: Option<ShimSnapshot>,
}

impl UpdateBase {
    pub(super) fn publish(
        self,
        paths: &InstallPaths,
        next: &InstallRecord,
        write: UpdateWrite,
    ) -> Result<()> {
        paths.validate_root()?;
        paths.validate_managed_dirs()?;
        let record_path = paths.record_path(&next.name);
        let shim_path = paths.shim_path(&next.name);
        let record_matches = match read_record_with_body(&record_path) {
            Ok((_, body)) => body == self.record_body,
            Err(GitxError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        if !record_matches || ShimSnapshot::read(&shim_path)? != self.shim {
            return Err(GitxError::Message(format!(
                "refusing to update `{}` because its install changed during resolution or confirmation",
                next.name
            )));
        }

        match write {
            UpdateWrite::RecordOnly => replace_record(paths, next),
            UpdateWrite::RecordAndShim(shim) => {
                let previous_shim = self.shim.as_ref().map(|shim| shim.body.as_slice());
                replace_record_and_shim(&record_path, &shim_path, next, &shim, previous_shim)
            }
        }
    }
}

fn replace_record_and_shim(
    record_path: &Path,
    shim_path: &Path,
    record: &InstallRecord,
    next_shim: &str,
    previous_shim: Option<&[u8]>,
) -> Result<()> {
    admit_publish_order(&publish_steps())?;
    let record_body = encode_record(record_path, record)?;

    let mut shim_written = false;
    for step in publish_steps() {
        match step {
            PublishStep::Shim => {
                write_atomic_replace(shim_path, next_shim.as_bytes(), true)?;
                shim_written = true;
            }
            PublishStep::Record => {
                if let Err(error) = write_atomic_replace(record_path, &record_body, false) {
                    if shim_written
                        && let Err(rollback_error) = restore_shim(shim_path, previous_shim)
                    {
                        return Err(GitxError::Message(format!(
                            "updating `{}` failed: {error}. Restoring the previous shim also failed: {rollback_error}",
                            record.name
                        )));
                    }
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

fn restore_shim(path: &Path, previous: Option<&[u8]>) -> Result<()> {
    match previous {
        Some(body) => write_atomic_replace(path, body, true),
        None => fs::remove_file(path).map_err(|source| GitxError::Io {
            context: format!("removing new shim {}", path.display()),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs};

    use super::{
        InstallEvent, InstallPhase, PublishStep, ShimSnapshot, UpdateBase, UpdateWrite,
        admit_publish_order, classify_record, publish_steps, visible_records,
    };
    use crate::install::paths::InstallPaths;
    use crate::install::shim::{shim_body, shim_command};
    use crate::install::store::{InstallKind, InstallRecord, encode_record};

    fn record(name: &str, pinned: &str) -> InstallRecord {
        InstallRecord {
            name: name.to_string(),
            kind: InstallKind::Npm,
            source: pinned.to_string(),
            pinned: pinned.to_string(),
            runtime: Some("node".to_string()),
            integrity: None,
            description: None,
            homepage: None,
            license: None,
            entrypoint: None,
            binaries: Vec::new(),
            platforms: Vec::new(),
            requirements: Vec::new(),
            metadata: BTreeMap::new(),
            installed_at: 0,
        }
    }

    fn write_record(paths: &InstallPaths, record: &InstallRecord) {
        let path = paths.record_path(&record.name);
        fs::write(&path, encode_record(&path, record).unwrap()).unwrap();
    }

    #[test]
    fn publishing_the_record_before_the_shim_is_rejected() {
        let installed = InstallPhase::Installed {
            name: "demo".to_string(),
            pin: "npm:demo@1.0.0".to_string(),
        };
        let error = installed
            .apply(InstallEvent::PublishRecordAheadOfShim)
            .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("record"), "{message}");
        assert!(message.contains("shim"), "{message}");

        let old_order = [PublishStep::Record, PublishStep::Shim];
        assert!(admit_publish_order(&old_order).is_err());
        assert!(admit_publish_order(&publish_steps()).is_ok());
    }

    #[test]
    fn an_update_cannot_recreate_an_install_removed_since_resolution_started() {
        let temp = tempfile::tempdir().unwrap();
        let paths = InstallPaths {
            home: temp.path().join("home"),
        };
        paths.ensure_dirs().unwrap();
        let previous = record("demo", "npm:demo@1.0.0");
        let record_path = paths.record_path("demo");
        let shim_path = paths.shim_path("demo");
        write_record(&paths, &previous);
        fs::write(&shim_path, shim_body(&shim_command(&previous).unwrap())).unwrap();
        let base = UpdateBase {
            record_body: fs::read(&record_path).unwrap(),
            shim: ShimSnapshot::read(&shim_path).unwrap(),
        };
        fs::remove_file(&shim_path).unwrap();
        fs::remove_file(&record_path).unwrap();

        let next = record("demo", "npm:demo@2.0.0");
        let shim = shim_body(&shim_command(&next).unwrap());
        let error = base
            .publish(&paths, &next, UpdateWrite::RecordAndShim(shim))
            .unwrap_err();
        assert!(error.to_string().contains("install changed"));
        assert!(!shim_path.exists());
        assert!(!record_path.exists());
    }

    #[test]
    fn a_record_whose_shim_names_another_pin_is_not_listed() {
        let temp = tempfile::tempdir().unwrap();
        let paths = InstallPaths {
            home: temp.path().join("home"),
        };
        paths.ensure_dirs().unwrap();

        let current = record("current", "npm:demo@1.0.0");
        write_record(&paths, &current);
        fs::write(
            paths.shim_path("current"),
            shim_body(&shim_command(&current).unwrap()),
        )
        .unwrap();

        let moved = record("moved", "npm:demo@2.0.0");
        write_record(&paths, &moved);
        fs::write(
            paths.shim_path("moved"),
            "#!/bin/sh\n# generated by gitx install; do not edit\nexec gitx exec 'demo@1.0.0' --yes -- \"$@\"\n",
        )
        .unwrap();

        let orphan = record("orphan", "npm:demo@3.0.0");
        write_record(&paths, &orphan);

        let diverged = classify_record(&paths, &moved).unwrap();
        assert!(
            diverged
                .apply(InstallEvent::ObserveInstalled)
                .unwrap_err()
                .to_string()
                .contains("shim still runs")
        );

        let names: Vec<_> = visible_records(&paths)
            .unwrap()
            .into_iter()
            .map(|record| record.name)
            .collect();
        assert_eq!(names, vec!["current".to_string()]);
    }
}
