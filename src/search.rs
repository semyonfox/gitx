use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    thread,
};

use serde::Serialize;

use crate::{
    catalog::{CatalogAction, CatalogCandidate, Compatibility, HostPlatform},
    catalog_config,
    catalog_local::DeviceProvider,
    catalog_providers::{self, Forge, RegistryProfile},
    contract::{Stop, StopCode},
    display::{shell_quote, terminal_safe},
    error::{GitxError, Result},
    npm, report, selector, tool,
};

/// A discovery source. `All` is only a command-line convenience: it expands to
/// the sources that make sense for the current host before any lookup starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchSource {
    All,
    Device,
    Npm,
    Bun,
    Github,
    Gitlab,
    Codeberg,
    Aur,
    Installed,
    Cache,
    Project,
    System,
    Apt,
    Pacman,
    Flatpak,
    Snap,
    Cargo,
    Python,
    NpmGlobal,
}

impl SearchSource {
    fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Device => "device",
            Self::Npm => "npm",
            Self::Bun => "bun",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Codeberg => "codeberg",
            Self::Aur => "aur",
            Self::Installed => "installed",
            Self::Cache => "cache",
            Self::Project => "project",
            Self::System => "system",
            Self::Apt => "apt",
            Self::Pacman => "pacman",
            Self::Flatpak => "flatpak",
            Self::Snap => "snap",
            Self::Cargo => "cargo",
            Self::Python => "python",
            Self::NpmGlobal => "npm-global",
        }
    }

    fn is_remote(self) -> bool {
        matches!(
            self,
            Self::Npm | Self::Bun | Self::Github | Self::Gitlab | Self::Codeberg | Self::Aur
        )
    }

    fn device_provider(self) -> Option<DeviceProvider> {
        match self {
            Self::System => Some(DeviceProvider::System),
            Self::Apt => Some(DeviceProvider::AptCache),
            Self::Pacman => Some(DeviceProvider::PacmanCache),
            Self::Flatpak => Some(DeviceProvider::Flatpak),
            Self::Snap => Some(DeviceProvider::Snap),
            Self::Cargo => Some(DeviceProvider::Cargo),
            Self::Python => Some(DeviceProvider::Python),
            Self::NpmGlobal => Some(DeviceProvider::NpmGlobal),
            Self::All
            | Self::Device
            | Self::Npm
            | Self::Bun
            | Self::Github
            | Self::Gitlab
            | Self::Codeberg
            | Self::Aur
            | Self::Installed
            | Self::Cache
            | Self::Project => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFormat {
    Text,
    Json,
}

#[derive(Debug, Clone)]
pub struct SearchRequest {
    pub query: String,
    pub sources: Vec<SearchSource>,
    pub project: PathBuf,
    pub limit: usize,
    pub recommend: bool,
    pub select: Option<String>,
    pub interactive: bool,
    pub details: Option<String>,
    pub offline: bool,
    pub device_only: bool,
    pub catalogs: Vec<String>,
    pub format: SearchFormat,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub schema: &'static str,
    pub schema_version: u32,
    pub query: String,
    pub host: HostPlatform,
    pub sources: Vec<SearchSource>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub catalogs: Vec<String>,
    pub results: Vec<CatalogCandidate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

const SEARCH_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone)]
enum RemoteProvider {
    Npm,
    Bun(RegistryProfile),
    Github,
    Gitlab,
    Codeberg,
    Aur(HostPlatform),
}

impl RemoteProvider {
    fn source(&self) -> SearchSource {
        match self {
            Self::Npm => SearchSource::Npm,
            Self::Bun(_) => SearchSource::Bun,
            Self::Github => SearchSource::Github,
            Self::Gitlab => SearchSource::Gitlab,
            Self::Codeberg => SearchSource::Codeberg,
            Self::Aur(_) => SearchSource::Aur,
        }
    }

    fn search(&self, query: &str) -> Result<Vec<CatalogCandidate>> {
        match self {
            Self::Npm => catalog_providers::npm_candidates(query),
            Self::Bun(profile) => catalog_providers::bun_candidates(profile, query),
            Self::Github => catalog_providers::forge_candidates(&Forge::GitHub, query),
            Self::Gitlab => catalog_providers::forge_candidates(&Forge::GitLab, query),
            Self::Codeberg => catalog_providers::forge_candidates(
                &Forge::Gitea(catalog_providers::GiteaInstance::codeberg()),
                query,
            ),
            Self::Aur(host) => catalog_providers::aur_candidates(host, query),
        }
    }
}

pub(crate) const MAX_LIMIT: usize = 20;

pub fn search(mut request: SearchRequest) -> Result<String> {
    let query = request.query.trim().to_string();
    if query.is_empty() || query.chars().any(char::is_control) {
        return Err(GitxError::Message(
            "search query cannot be empty or contain control characters".to_string(),
        ));
    }
    if !(1..=MAX_LIMIT).contains(&request.limit) {
        return Err(GitxError::Message(
            "search limit must be a whole number from 1 to 20".to_string(),
        ));
    }
    if request.format == SearchFormat::Json
        && (request.select.is_some() || request.interactive || request.details.is_some())
    {
        return Err(GitxError::Message(
            "--format json cannot be combined with --select, --interactive, or --details; JSON already includes complete result data"
                .to_string(),
        ));
    }
    if request.details.is_some() && (request.select.is_some() || request.interactive) {
        return Err(GitxError::Message(
            "--details cannot be combined with --select or --interactive".to_string(),
        ));
    }
    request.query = query.clone();

    let host = HostPlatform::detect();
    let (sources, default_sources, device_source_selected) =
        expand_sources(&request.sources, &host, request.device_only)?;
    report::step(format!(
        "Using {} search source(s) on {}",
        sources.len(),
        host.label()
    ));
    let mut notes = Vec::new();
    let mut candidates = collect_candidates(
        &request,
        &sources,
        &host,
        default_sources,
        device_source_selected,
        &mut notes,
    )?;
    if candidates.is_empty() && !default_sources && notes.len() >= sources.len() {
        return Err(Stop::new(StopCode::CannotRunHere, notes.join(". ")).into());
    }
    candidates = deduplicate_candidates(candidates);
    let query = request.query.trim().to_ascii_lowercase();
    candidates = rank_candidates(candidates, &query);
    candidates = diversify_candidates(candidates, request.limit);

    let response = SearchResponse {
        schema: "gitx.device-search/2",
        schema_version: SEARCH_SCHEMA_VERSION,
        query,
        host,
        sources,
        catalogs: request.catalogs.clone(),
        results: candidates,
        notes,
    };

    match request.format {
        SearchFormat::Text => show::render_text_response(&request, &response),
        SearchFormat::Json => Ok(serde_json::to_string_pretty(&response)
            .expect("search response should always serialize")),
    }
}

fn expand_sources(
    requested: &[SearchSource],
    host: &HostPlatform,
    device_only: bool,
) -> Result<(Vec<SearchSource>, bool, bool)> {
    if device_only && !requested.is_empty() {
        return Err(GitxError::Message(
            "--device cannot be combined with --source; use --source device for a local source alongside another source"
                .to_string(),
        ));
    }
    let uses_default = requested.is_empty() || requested.contains(&SearchSource::All);
    if uses_default && requested.len() > 1 {
        return Err(GitxError::Message(
            "--source all cannot be combined with another source".to_string(),
        ));
    }

    let sources = if device_only {
        device_sources(host)
    } else if uses_default {
        let mut sources = device_sources(host);
        sources.extend([
            SearchSource::Npm,
            SearchSource::Bun,
            SearchSource::Github,
            SearchSource::Gitlab,
            SearchSource::Codeberg,
        ]);
        if host.is_arch_linux() {
            sources.push(SearchSource::Aur);
        }
        sources
    } else {
        let mut sources = Vec::new();
        for source in requested {
            if *source == SearchSource::Device {
                sources.extend(device_sources(host));
            } else {
                sources.push(*source);
            }
        }
        deduplicate_sources(&sources)
    };

    Ok((
        sources,
        uses_default,
        device_only || requested.contains(&SearchSource::Device),
    ))
}

fn device_sources(host: &HostPlatform) -> Vec<SearchSource> {
    let mut sources = vec![
        SearchSource::Installed,
        SearchSource::Project,
        SearchSource::Cache,
    ];
    for (source, provider) in [
        (SearchSource::System, DeviceProvider::System),
        (SearchSource::Apt, DeviceProvider::AptCache),
        (SearchSource::Pacman, DeviceProvider::PacmanCache),
        (SearchSource::Flatpak, DeviceProvider::Flatpak),
        (SearchSource::Snap, DeviceProvider::Snap),
        (SearchSource::Cargo, DeviceProvider::Cargo),
        (SearchSource::Python, DeviceProvider::Python),
        (SearchSource::NpmGlobal, DeviceProvider::NpmGlobal),
    ] {
        if provider.available(host) {
            sources.push(source);
        }
    }
    sources
}

fn deduplicate_sources(sources: &[SearchSource]) -> Vec<SearchSource> {
    let mut seen = HashSet::new();
    sources
        .iter()
        .copied()
        .filter(|source| seen.insert(*source))
        .collect()
}

fn collect_candidates(
    request: &SearchRequest,
    sources: &[SearchSource],
    host: &HostPlatform,
    default_sources: bool,
    device_source_selected: bool,
    notes: &mut Vec<String>,
) -> Result<Vec<CatalogCandidate>> {
    // one that was asked for by itself has to work, beside others it is a note
    let explicit = !default_sources && sources.len() + request.catalogs.len() == 1;

    // ADR-0001
    let remote = start_remote_providers(request, sources, host, explicit, notes)?;

    let mut candidates = Vec::new();
    if sources.contains(&SearchSource::Installed) {
        report::detail("Searching GitX managed installs");
        candidates.extend(installed_candidates(&request.query)?);
    }
    if sources.contains(&SearchSource::Project) {
        report::detail("Searching the project command directory");
        candidates.extend(project_candidates(
            &request.project,
            &request.query,
            notes,
            explicit,
        )?);
    }
    if sources.contains(&SearchSource::Cache) {
        report::detail("Searching the GitX exact-version cache");
        candidates.extend(cache_candidates(&request.query)?);
    }
    let device_providers: Vec<_> = sources
        .iter()
        .copied()
        .filter_map(|source| source.device_provider().map(|provider| (source, provider)))
        .collect();
    if !device_providers.is_empty() {
        report::step(format!(
            "Searching {} on-device catalog(s)",
            device_providers.len()
        ));
    }
    candidates.extend(query_device_providers(
        device_providers,
        host,
        &request.query,
        request.offline || request.device_only || device_source_selected,
        explicit,
        notes,
    )?);
    if !request.catalogs.is_empty() {
        report::step(format!(
            "Searching {} configured catalog(s)",
            request.catalogs.len()
        ));
        candidates.extend(catalog_config::search(
            &request.catalogs,
            &request.query,
            request.offline || request.device_only || device_source_selected,
        )?);
    }

    // local results stay first, so deduplication prefers them
    candidates.extend(join_remote_providers(remote, explicit, notes)?);
    Ok(candidates)
}

/// Blocking HTTP, one short-lived thread per remote source. There are at
/// most six remote sources, so this never fans out unbounded requests.
type RemoteWorker = (
    SearchSource,
    thread::JoinHandle<Result<Vec<CatalogCandidate>>>,
);

fn start_remote_providers(
    request: &SearchRequest,
    sources: &[SearchSource],
    host: &HostPlatform,
    explicit: bool,
    notes: &mut Vec<String>,
) -> Result<Vec<RemoteWorker>> {
    let requested_remote: Vec<_> = sources
        .iter()
        .copied()
        .filter(|source| source.is_remote())
        .collect();
    if requested_remote.is_empty() {
        return Ok(Vec::new());
    }

    if request.offline {
        if explicit {
            let names = requested_remote
                .iter()
                .map(|source| source.label())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(GitxError::Message(format!(
                "--offline cannot search remote source(s): {names}; choose device, installed, project, cache, or another local source"
            )));
        }
        notes.push(
            "offline mode skipped npm, Bun, GitHub, GitLab, Codeberg, and AUR lookups".to_string(),
        );
        return Ok(Vec::new());
    }

    let providers = remote_providers(
        &requested_remote,
        &request.project,
        &request.query,
        host,
        explicit,
        notes,
    )?;
    if !providers.is_empty() {
        report::step(format!("Querying {} remote source(s)", providers.len()));
    }
    Ok(providers
        .into_iter()
        .map(|provider| {
            let query = request.query.clone();
            let source = provider.source();
            report::step(format!("Querying {}", source.label()));
            (source, thread::spawn(move || provider.search(&query)))
        })
        .collect())
}

fn join_remote_providers(
    workers: Vec<RemoteWorker>,
    explicit: bool,
    notes: &mut Vec<String>,
) -> Result<Vec<CatalogCandidate>> {
    let mut candidates = Vec::new();
    for (source, handle) in workers {
        match handle.join() {
            Ok(Ok(matches)) => {
                report::detail(format!(
                    "{} returned {} match(es)",
                    source.label(),
                    matches.len()
                ));
                candidates.extend(matches);
            }
            Ok(Err(error)) if explicit => return Err(error),
            Ok(Err(error)) => notes.push(format!(
                "{} search was unavailable: {}",
                source.label(),
                terminal_safe(&error.to_string())
            )),
            Err(_) if explicit => {
                return Err(GitxError::Message(format!(
                    "{} search worker stopped unexpectedly",
                    source.label()
                )));
            }
            Err(_) => notes.push(format!(
                "{} search worker stopped unexpectedly",
                source.label()
            )),
        }
    }

    Ok(candidates)
}

fn query_device_providers(
    providers: Vec<(SearchSource, DeviceProvider)>,
    host: &HostPlatform,
    query: &str,
    local_only: bool,
    explicit: bool,
    notes: &mut Vec<String>,
) -> Result<Vec<CatalogCandidate>> {
    let handles: Vec<_> = providers
        .into_iter()
        .map(|(source, provider)| {
            let host = host.clone();
            let query = query.to_string();
            report::detail(format!("Starting {} local catalog", source.label()));
            (
                source,
                thread::spawn(move || provider.search(&host, &query, local_only)),
            )
        })
        .collect();

    let mut candidates = Vec::new();
    for (source, handle) in handles {
        match handle.join() {
            Ok(Ok(matches)) => {
                report::detail(format!(
                    "{} local catalog returned {} match(es)",
                    source.label(),
                    matches.len()
                ));
                candidates.extend(matches);
            }
            Ok(Err(error)) if explicit => return Err(error),
            Ok(Err(error)) => notes.push(format!(
                "{} local catalog was unavailable: {}",
                source.label(),
                terminal_safe(&error.to_string())
            )),
            Err(_) if explicit => {
                return Err(GitxError::Message(format!(
                    "{} local catalog worker stopped unexpectedly",
                    source.label()
                )));
            }
            Err(_) => notes.push(format!(
                "{} local catalog worker stopped unexpectedly",
                source.label()
            )),
        }
    }

    Ok(candidates)
}

fn remote_providers(
    requested: &[SearchSource],
    project: &Path,
    query: &str,
    host: &HostPlatform,
    explicit: bool,
    notes: &mut Vec<String>,
) -> Result<Vec<RemoteProvider>> {
    let mut providers = Vec::new();
    let wants_npm = requested.contains(&SearchSource::Npm);

    for source in requested {
        match source {
            SearchSource::Npm => providers.push(RemoteProvider::Npm),
            SearchSource::Bun => match catalog_providers::bun_registry_for_query(project, query) {
                Ok(profile) if wants_npm && profile.url == npm::DEFAULT_REGISTRY && !explicit => {
                    notes.push(
                        "Bun uses the npm registry here; npm results are also available through bunx when Bun is installed"
                            .to_string(),
                    );
                }
                Ok(profile) => providers.push(RemoteProvider::Bun(profile)),
                Err(error) if explicit => return Err(error),
                Err(error) => notes.push(format!(
                    "skipped the configured Bun registry: {}",
                    terminal_safe(&error.to_string())
                )),
            },
            SearchSource::Github => providers.push(RemoteProvider::Github),
            SearchSource::Gitlab => providers.push(RemoteProvider::Gitlab),
            SearchSource::Codeberg => providers.push(RemoteProvider::Codeberg),
            SearchSource::Aur => providers.push(RemoteProvider::Aur(host.clone())),
            SearchSource::All
            | SearchSource::Device
            | SearchSource::Installed
            | SearchSource::Cache
            | SearchSource::Project
            | SearchSource::System
            | SearchSource::Apt
            | SearchSource::Pacman
            | SearchSource::Flatpak
            | SearchSource::Snap
            | SearchSource::Cargo
            | SearchSource::Python
            | SearchSource::NpmGlobal => {}
        }
    }

    Ok(providers)
}

fn installed_candidates(query: &str) -> Result<Vec<CatalogCandidate>> {
    tool::find_installed(query).map(|matches| {
        matches
            .into_iter()
            .map(|tool| {
                let mut information = BTreeMap::new();
                information.insert("Pinned".to_string(), tool.pinned.clone());
                for (label, value) in [("Runtime", &tool.runtime), ("License", &tool.licence)] {
                    if let Some(value) = value {
                        information.insert(label.to_string(), value.clone());
                    }
                }
                if !tool.commands.is_empty() {
                    information.insert("Binaries".to_string(), tool.commands.join(", "));
                }
                for (key, value) in &tool.metadata {
                    information.insert(format!("Metadata.{key}"), value.clone());
                }
                CatalogCandidate {
                    source: "GitX install".to_string(),
                    origin: "GitX managed install record on this device".to_string(),
                    action: CatalogAction::new(
                        "Run",
                        format!("gitx run {} -- <args>", shell_quote(&tool.name)),
                    ),
                    version: None,
                    description: tool
                        .description
                        .or_else(|| Some(format!("{}, installed by GitX", tool.tool))),
                    name: tool.name,
                    homepage: tool.homepage,
                    updated_at: None,
                    compatibility: Compatibility::compatible("installed here", Vec::new()),
                    information,
                }
            })
            .collect()
    })
}

fn cache_candidates(query: &str) -> Result<Vec<CatalogCandidate>> {
    npm::search_cached(query).map(|matches| {
        matches
            .into_iter()
            .map(|package| {
                let mut information = BTreeMap::new();
                information.insert(
                    "Cache".to_string(),
                    "GitX exact-version metadata".to_string(),
                );
                if let Some(license) = &package.license {
                    information.insert("License".to_string(), license.clone());
                }
                if !package.bins.is_empty() {
                    information.insert("Binaries".to_string(), package.bins.join(", "));
                }
                CatalogCandidate {
                    source: "GitX package cache".to_string(),
                    origin: "GitX exact-version package metadata cache on this device".to_string(),
                    name: package.name.clone(),
                    version: Some(package.version.clone()),
                    description: package.description,
                    homepage: package.homepage,
                    updated_at: None,
                    compatibility: package.compatibility,
                    information,
                    action: CatalogAction::new(
                        "Inspect",
                        format!(
                            "gitx inspect {}",
                            shell_quote(&format!("npm:{}@{}", package.name, package.version))
                        ),
                    ),
                }
            })
            .collect()
    })
}

fn project_candidates(
    project: &Path,
    query: &str,
    notes: &mut Vec<String>,
    required: bool,
) -> Result<Vec<CatalogCandidate>> {
    if !project.is_dir() {
        if required {
            return Err(GitxError::Message(format!(
                "project directory {} does not exist or is not a directory",
                project.display()
            )));
        }
        return Ok(Vec::new());
    }

    let bin_dir = project.join("node_modules").join(".bin");
    if !bin_dir.exists() {
        return Ok(Vec::new());
    }
    let metadata = fs::symlink_metadata(&bin_dir).map_err(|source| GitxError::Io {
        context: format!("inspecting project bin directory {}", bin_dir.display()),
        source,
    })?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        if required {
            return Err(GitxError::Message(format!(
                "refusing unsafe project bin directory {}",
                bin_dir.display()
            )));
        }
        notes.push(format!(
            "skipped unsafe project bin directory {}",
            terminal_safe(&bin_dir.display().to_string())
        ));
        return Ok(Vec::new());
    }

    let normalized = query.trim().to_ascii_lowercase();
    let mut candidates = Vec::new();
    for entry in fs::read_dir(&bin_dir).map_err(|source| GitxError::Io {
        context: format!("reading project bin directory {}", bin_dir.display()),
        source,
    })? {
        let entry = entry.map_err(|source| GitxError::Io {
            context: format!("reading project bin entry in {}", bin_dir.display()),
            source,
        })?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.is_empty()
            || name.chars().any(char::is_control)
            || !name.to_ascii_lowercase().contains(&normalized)
        {
            continue;
        }
        let path = entry.path();
        let mut information = BTreeMap::new();
        information.insert("Path".to_string(), path.display().to_string());
        candidates.push(CatalogCandidate {
            source: "project bin".to_string(),
            origin: format!("project directory {}", project.display()),
            name,
            version: None,
            description: Some(path.display().to_string()),
            homepage: None,
            updated_at: None,
            compatibility: Compatibility::compatible(
                "available from this project's node_modules/.bin",
                Vec::new(),
            ),
            information,
            action: CatalogAction::new(
                "Run",
                format!("{} -- <args>", shell_quote(&path.display().to_string())),
            ),
        });
    }
    candidates.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(candidates)
}

/// ADR-0001
fn deduplicate_candidates(candidates: Vec<CatalogCandidate>) -> Vec<CatalogCandidate> {
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|candidate| {
            seen.insert((
                candidate.action.verb.clone(),
                candidate.action.command.clone(),
            ))
        })
        .collect()
}

/// Stable sorting preserves the collection order among equally relevant results.
fn rank_candidates(candidates: Vec<CatalogCandidate>, query: &str) -> Vec<CatalogCandidate> {
    if query.is_empty() {
        return candidates;
    }

    let mut ranked: Vec<_> = candidates
        .into_iter()
        .map(|candidate| (relevance(&candidate.name, query), candidate))
        .collect();
    ranked.sort_by_key(|(score, _)| *score);
    ranked.into_iter().map(|(_, candidate)| candidate).collect()
}

/// `query` must already be lowercase.
pub(crate) fn relevance(name: &str, query: &str) -> u8 {
    let name = name.to_ascii_lowercase();
    if name == query {
        0
    } else if name.starts_with(query) {
        1
    } else if name
        .split(['-', '_', '/', '@', '.'])
        .any(|part| part == query)
    {
        2
    } else {
        3
    }
}

/// ADR-0001
fn diversify_candidates(candidates: Vec<CatalogCandidate>, limit: usize) -> Vec<CatalogCandidate> {
    let cap = limit.div_ceil(2).max(1);
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut selected = Vec::new();
    let mut overflow = Vec::new();

    for candidate in candidates {
        let count = counts.entry(candidate.source.clone()).or_default();
        if *count < cap && selected.len() < limit {
            *count += 1;
            selected.push(candidate);
        } else {
            overflow.push(candidate);
        }
    }
    selected.extend(
        overflow
            .into_iter()
            .take(limit.saturating_sub(selected.len())),
    );

    selected
}

fn recommended_index(candidates: &[CatalogCandidate], query: &str) -> usize {
    candidates
        .iter()
        .position(|candidate| candidate.name.eq_ignore_ascii_case(query.trim()))
        .unwrap_or(0)
}

fn one_detail_index(selection: &str, candidate_count: usize) -> Result<usize> {
    let indices = selector::parse_selection(selection, candidate_count)
        .map_err(|error| GitxError::Message(error.to_string()))?;
    if indices.len() != 1 {
        return Err(GitxError::Message(
            "--details accepts exactly one result number".to_string(),
        ));
    }
    Ok(indices[0])
}

fn selection_for_request(request: &SearchRequest, candidate_count: usize) -> Result<Vec<usize>> {
    if request.select.is_none() && !request.interactive {
        return Ok(Vec::new());
    }
    selector::choose(
        request.select.as_deref(),
        request.interactive.then_some(""),
        candidate_count,
    )
}

mod show;
#[cfg(test)]
mod tests;
