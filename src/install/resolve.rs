use std::collections::BTreeMap;

use crate::{
    cache::{CachePaths, sanitize_key, unix_now},
    error::{GitxError, Result},
    git, inspect,
    manifest::{MANIFEST_FILE, Manifest, resolve_entry},
    npm,
    preflight::Warning,
    source::Source,
};

use super::store::{InstallKind, InstallRecord};

/// A resolved install target and the preflight warnings that need consent
/// before it is written.
pub(super) struct ResolvedInstall {
    pub(super) record: InstallRecord,
    pub(super) warnings: Vec<Warning>,
    /// The manifest a git install read, for the preflight.
    pub(super) manifest: Option<Manifest>,
}

pub(super) fn resolve_install_record(source: &Source) -> Result<ResolvedInstall> {
    let mut resolved = match source {
        Source::Npm { .. } => install_npm(source.raw()),
        Source::Github { .. } | Source::Git { .. } => install_git(source),
        Source::Local { .. } => Err(GitxError::Message(
            "installing local paths is not supported yet; run them directly with `gitx run`"
                .to_string(),
        )),
    }?;
    resolved.record.normalize_free_text();
    Ok(resolved)
}

pub(super) fn install_npm(raw: &str) -> Result<ResolvedInstall> {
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
        kind: InstallKind::Npm,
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
        manifest: None,
    })
}

pub(super) fn install_git(source: &Source) -> Result<ResolvedInstall> {
    let cache_paths = CachePaths::discover()?;
    cache_paths.ensure_base_dirs()?;

    let checkout = git::checkout_source(&cache_paths, source)?;
    let manifest = Manifest::from_path(checkout.dir.join(MANIFEST_FILE))?;
    resolve_entry(&checkout.dir, &manifest.entry)?;

    let resolved_ref = checkout
        .requested_ref
        .as_deref()
        .map(|name| (name, checkout.commit.as_str()));
    let warnings = inspect::tool_warnings(source, resolved_ref, &manifest);

    let pinned = match source {
        Source::Github { owner, repo, .. } => {
            format!("github:{owner}/{repo}#{}", checkout.commit)
        }
        _ => format!("{}#{}", checkout.remote, checkout.commit),
    };

    let record = InstallRecord {
        name: sanitize_key(&manifest.name),
        kind: InstallKind::Git,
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
    Ok(ResolvedInstall {
        record,
        warnings,
        manifest: Some(manifest),
    })
}

pub(super) fn parse_install_source(input: &str) -> Result<Source> {
    match Source::parse(input) {
        Ok(source) => Ok(source),
        // bare names like `prettier` install from npm
        Err(GitxError::UnsupportedSource(_)) => Source::parse(&format!("npm:{input}")),
        Err(error) => Err(error),
    }
}
