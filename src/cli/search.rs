use std::path::PathBuf;

use clap::{Args, ValueEnum};

use crate::{
    error::{NodgetError, Result},
    find, report,
    search::{self, SearchFormat, SearchRequest, SearchSource},
};

#[derive(Debug, Args)]
pub(super) struct SearchCommand {
    /// Search query.
    query: String,

    /// Mark the strongest matching result as a suggestion; it never executes a tool.
    #[arg(long)]
    recommend: bool,

    /// Maximum number of results to show (1-20).
    #[arg(short = 'n', long, default_value_t = 10, value_parser = parse_search_limit)]
    limit: usize,

    /// Only these sources: npm, pypi, crates, go, brew, release, github, or ones on this device. Repeat it or use commas.
    #[arg(
        long = "source",
        value_enum,
        value_delimiter = ',',
        value_name = "SOURCE"
    )]
    sources: Vec<SearchSourceArg>,

    /// Project directory whose node_modules/.bin directory should be searched.
    #[arg(long, default_value = ".", value_name = "DIR")]
    project: PathBuf,

    /// Select one or more displayed results and print their next commands.
    #[arg(
        long,
        value_name = "SELECTION",
        conflicts_with_all = ["interactive", "details"]
    )]
    select: Option<String>,

    /// Prompt to select displayed results; never executes a selected tool.
    #[arg(long, conflicts_with_all = ["select", "details"])]
    interactive: bool,

    /// Show full metadata for one numbered result; JSON output already includes every field.
    #[arg(
        long,
        value_name = "RESULT",
        conflicts_with_all = ["select", "interactive"]
    )]
    details: Option<String>,

    /// Do not contact registry, Git-host, or AUR providers.
    #[arg(long)]
    offline: bool,

    /// Use only on-device Nodget state and available local package databases or caches.
    #[arg(long, visible_alias = "device-only", conflicts_with = "sources")]
    device: bool,

    /// User catalog id from ~/.config/nodget/catalogs.toml; repeat or comma-separate ids.
    #[arg(long = "catalog", value_delimiter = ',', value_name = "ID")]
    catalogs: Vec<String>,

    /// Output format for people (`text`) or scripts (`json`).
    #[arg(long, value_enum, default_value_t = SearchFormatArg::Text)]
    format: SearchFormatArg,
}

fn parse_search_limit(input: &str) -> std::result::Result<usize, String> {
    let limit = input
        .parse::<usize>()
        .map_err(|_| "limit must be a whole number from 1 to 20".to_string())?;

    if (1..=20).contains(&limit) {
        Ok(limit)
    } else {
        Err("limit must be a whole number from 1 to 20".to_string())
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SearchSourceArg {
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
    Pypi,
    Crates,
    Go,
    Brew,
    Release,
}

impl SearchSourceArg {
    /// Sources the index covers. The rest are looked through as they are.
    fn indexed(self) -> Option<&'static str> {
        Some(match self {
            Self::Npm => "npm",
            Self::Github => "github",
            Self::Pypi => "pypi",
            Self::Crates => "cargo",
            Self::Go => "go",
            Self::Brew => "brew",
            Self::Release => "release",
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SearchFormatArg {
    Text,
    Json,
}

impl From<SearchSourceArg> for SearchSource {
    fn from(value: SearchSourceArg) -> Self {
        match value {
            SearchSourceArg::All => SearchSource::All,
            SearchSourceArg::Device => SearchSource::Device,
            SearchSourceArg::Npm => SearchSource::Npm,
            SearchSourceArg::Bun => SearchSource::Bun,
            SearchSourceArg::Github => SearchSource::Github,
            SearchSourceArg::Gitlab => SearchSource::Gitlab,
            SearchSourceArg::Codeberg => SearchSource::Codeberg,
            SearchSourceArg::Aur => SearchSource::Aur,
            SearchSourceArg::Installed => SearchSource::Installed,
            SearchSourceArg::Cache => SearchSource::Cache,
            SearchSourceArg::Project => SearchSource::Project,
            SearchSourceArg::System => SearchSource::System,
            SearchSourceArg::Apt => SearchSource::Apt,
            SearchSourceArg::Pacman => SearchSource::Pacman,
            SearchSourceArg::Flatpak => SearchSource::Flatpak,
            SearchSourceArg::Snap => SearchSource::Snap,
            SearchSourceArg::Cargo => SearchSource::Cargo,
            SearchSourceArg::Python => SearchSource::Python,
            SearchSourceArg::NpmGlobal => SearchSource::NpmGlobal,
            // only reached beside a source on this device, which cannot use the index
            SearchSourceArg::Pypi
            | SearchSourceArg::Crates
            | SearchSourceArg::Go
            | SearchSourceArg::Brew
            | SearchSourceArg::Release => SearchSource::Installed,
        }
    }
}

impl From<SearchFormatArg> for SearchFormat {
    fn from(value: SearchFormatArg) -> Self {
        match value {
            SearchFormatArg::Text => SearchFormat::Text,
            SearchFormatArg::Json => SearchFormat::Json,
        }
    }
}

impl SearchCommand {
    pub(super) fn execute(self) -> Result<String> {
        report::step(format!("Searching for {}", self.query));
        if self.format == SearchFormatArg::Json {
            crate::contract::set_json(true);
        }
        let origins: Vec<String> = self
            .sources
            .iter()
            .filter_map(|source| source.indexed())
            .map(str::to_string)
            .collect();
        if !self.device && self.catalogs.is_empty() && origins.len() == self.sources.len() {
            return find::search(find::Request {
                query: self.query,
                limit: self.limit,
                offline: self.offline,
                origins,
                select: self.select.or(self.details.clone()),
                details: self.details.is_some(),
                interactive: self.interactive,
            });
        }
        if let Some(source) = self.sources.iter().find(|source| {
            source
                .indexed()
                .is_some_and(|origin| !["npm", "github"].contains(&origin))
        }) {
            let name = source
                .to_possible_value()
                .map(|value| value.get_name().to_string());
            return Err(NodgetError::Message(format!(
                "search {} by itself, not together with sources on this device",
                name.unwrap_or_default()
            )));
        }
        let format = if crate::contract::json_mode() {
            SearchFormatArg::Json
        } else {
            self.format
        };
        search::search(SearchRequest {
            query: self.query,
            sources: self.sources.into_iter().map(Into::into).collect(),
            project: self.project,
            limit: self.limit,
            recommend: self.recommend,
            select: self.select,
            interactive: self.interactive,
            details: self.details,
            offline: self.offline,
            device_only: self.device,
            catalogs: self.catalogs,
            format: format.into(),
        })
    }
}
