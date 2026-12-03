use std::{collections::BTreeMap, fmt, fs, io::Write, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    display::{is_hidden_char, terminal_safe},
    error::{GitxError, Result},
    git, npm,
};

use super::paths::InstallPaths;
use super::shim::{shim_body, shim_command, validate_tool_name};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallKind {
    Npm,
    Git,
}

impl InstallKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Git => "git",
        }
    }
}

impl fmt::Display for InstallKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.pad(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InstallRecord {
    pub(super) name: String,
    pub(super) kind: InstallKind,
    pub(super) source: String,
    pub(super) pinned: String,
    pub(super) runtime: Option<String>,
    pub(super) integrity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) entrypoint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) binaries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) platforms: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) requirements: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) metadata: BTreeMap<String, String>,
    pub(super) installed_at: u64,
}

impl InstallRecord {
    /// Descriptions, links and `[metadata]` are free text from a repo or a
    /// registry. The record keeps them on one line with no invisible
    /// formatting, so `list` and `search` show what is there and the reader
    /// accepts them: line breaks and tabs become spaces and format characters
    /// such as zero-width joiners are dropped.
    pub(super) fn normalize_free_text(&mut self) {
        for value in [&mut self.description, &mut self.homepage, &mut self.license]
            .into_iter()
            .flatten()
        {
            *value = single_line(value);
        }
        for value in self
            .platforms
            .iter_mut()
            .chain(self.requirements.iter_mut())
        {
            *value = single_line(value);
        }
        self.metadata = std::mem::take(&mut self.metadata)
            .into_iter()
            .map(|(key, value)| (single_line(&key), single_line(&value)))
            .filter(|(key, _)| !key.is_empty())
            .collect();
    }
}

fn single_line(value: &str) -> String {
    let visible: String = value
        .chars()
        .filter_map(|character| {
            if character.is_control() {
                Some(' ')
            } else if is_hidden_char(character) {
                None
            } else {
                Some(character)
            }
        })
        .collect();
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn read_records(paths: &InstallPaths) -> Result<Vec<InstallRecord>> {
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

pub(super) fn read_record(path: &Path) -> Result<InstallRecord> {
    Ok(read_record_with_body(path)?.0)
}

pub(super) fn read_record_with_body(path: &Path) -> Result<(InstallRecord, Vec<u8>)> {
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

pub(super) fn validate_record(record: &InstallRecord) -> Result<()> {
    validate_tool_name(&record.name)?;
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

    // records from before M5 could pin a short commit prefix, which only
    // matches what is already on disk
    if !is_exact_pin(record.kind, &record.pinned) {
        return Err(GitxError::Message(format!(
            "`{}` is pinned to `{}`, which is not an exact npm version or a full commit; remove and reinstall it",
            record.name,
            terminal_safe(&record.pinned)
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

fn is_exact_pin(kind: InstallKind, pinned: &str) -> bool {
    match kind {
        InstallKind::Npm => match pinned
            .strip_prefix("npm:")
            .and_then(|spec| npm::parse_package_spec(spec).ok())
        {
            // records from before the integrity suffix are still exact pins
            Some(npm::PackageSpec::Registry {
                requested: Some(version),
                ..
            }) => npm::looks_like_exact_version(&version),
            Some(npm::PackageSpec::Tarball { integrity, .. }) => integrity.is_some(),
            _ => false,
        },
        InstallKind::Git => pinned
            .rsplit_once('#')
            .is_some_and(|(remote, commit)| !remote.is_empty() && git::is_commit_dir_name(commit)),
    }
}

pub(super) fn ensure_regular_file(path: &Path, kind: &str) -> Result<()> {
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

pub(super) fn replace_record(paths: &InstallPaths, record: &InstallRecord) -> Result<()> {
    let path = paths.record_path(&record.name);
    let body = encode_record(&path, record)?;
    write_atomic_replace(&path, &body, false)
}

pub(super) fn replace_record_and_shim(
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

pub(super) fn encode_record(path: &Path, record: &InstallRecord) -> Result<Vec<u8>> {
    // never write a record that the reader would reject
    validate_record(record)?;
    serde_json::to_vec_pretty(record).map_err(|source| GitxError::Json {
        context: format!("encoding install record {}", path.display()),
        source,
    })
}

pub(super) fn write_atomic_new(path: &Path, body: &[u8], executable: bool) -> Result<()> {
    write_atomic(path, body, executable, true)
}

pub(super) fn write_atomic_replace(path: &Path, body: &[u8], executable: bool) -> Result<()> {
    write_atomic(path, body, executable, false)
}

pub(super) fn write_atomic(
    path: &Path,
    body: &[u8],
    executable: bool,
    no_clobber: bool,
) -> Result<()> {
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
