use std::collections::BTreeMap;

use super::{matches_query, run_command};
use crate::{
    catalog::{CatalogAction, CatalogCandidate, Compatibility, HostPlatform},
    display::shell_quote,
    error::{NodgetError, Result},
    toolchain,
};

pub(super) fn flatpak_candidates(
    host: &HostPlatform,
    query: &str,
    local_only: bool,
) -> Result<Vec<CatalogCandidate>> {
    if !toolchain::exists_on_path("flatpak") {
        return Err(NodgetError::MissingToolchain("flatpak".to_string()));
    }

    let installed = run_command(
        "flatpak",
        [
            "list",
            "--app",
            "--columns=application,version,description,origin",
        ],
        "reading installed Flatpak applications",
    );
    let cached = (!local_only).then(|| {
        run_command(
            "flatpak",
            [
                "remote-ls",
                "--cached",
                "--app",
                "--columns=application,version,description,origin",
            ],
            "reading cached Flatpak remote summaries",
        )
    });

    let mut candidates = Vec::new();
    let mut read_a_view = false;
    let mut first_error = None;
    match installed {
        Ok(installed) => {
            read_a_view = true;
            candidates.extend(
                parse_flatpak_rows(&installed, query)
                    .into_iter()
                    .map(|app| flatpak_candidate(host, app, true)),
            );
        }
        Err(error) => first_error = Some(error),
    }

    // Flatpak documents --cached as a preference, not an absolute no-network
    // guarantee. Strict offline/device searches therefore use only `list`.
    // Outside those modes, an old release that lacks --cached still leaves
    // installed apps useful.
    match cached {
        Some(Ok(cached)) => {
            read_a_view = true;
            candidates.extend(
                parse_flatpak_rows(&cached, query)
                    .into_iter()
                    .map(|app| flatpak_candidate(host, app, false)),
            );
        }
        Some(Err(error)) if !read_a_view => return Err(first_error.unwrap_or(error)),
        Some(Err(_)) | None => {}
    }
    if read_a_view {
        Ok(candidates)
    } else {
        Err(first_error.expect("a Flatpak view error exists when none could be read"))
    }
}

#[derive(Debug, Clone)]
pub(super) struct FlatpakRow {
    pub(super) application: String,
    pub(super) version: Option<String>,
    pub(super) description: Option<String>,
    pub(super) origin: Option<String>,
}

pub(super) fn parse_flatpak_rows(output: &str, query: &str) -> Vec<FlatpakRow> {
    output
        .lines()
        .filter_map(|line| {
            let fields = line.split('\t').collect::<Vec<_>>();
            let application = fields.first()?.trim();
            if application.is_empty() {
                return None;
            }
            let version = fields
                .get(1)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty());
            let description = fields
                .get(2)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty());
            let origin = fields
                .get(3)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty());
            matches_query(
                query,
                [
                    application.to_string(),
                    description.unwrap_or_default().to_string(),
                    origin.unwrap_or_default().to_string(),
                ],
            )
            .then(|| FlatpakRow {
                application: application.to_string(),
                version: version.map(str::to_string),
                description: description.map(str::to_string),
                origin: origin.map(str::to_string),
            })
        })
        .collect()
}

fn flatpak_candidate(host: &HostPlatform, app: FlatpakRow, installed: bool) -> CatalogCandidate {
    let origin_name = app.origin.as_deref().unwrap_or("unknown remote");
    let mut information = BTreeMap::new();
    information.insert("Remote".to_string(), origin_name.to_string());
    information.insert(
        "State".to_string(),
        if installed {
            "installed".to_string()
        } else {
            "available in cached remote summary".to_string()
        },
    );
    let compatibility = if host.os == "linux" {
        if installed {
            Compatibility::compatible(
                "installed Flatpak application on this Linux host",
                Vec::new(),
            )
        } else {
            Compatibility::compatible(
                "available from a Flatpak remote summary cached on this Linux host",
                vec!["Flatpak and the named remote to install".to_string()],
            )
        }
    } else {
        Compatibility::incompatible(
            "Flatpak application discovery is intended for Linux hosts",
            vec!["Linux".to_string()],
            vec!["Flatpak".to_string()],
        )
    };
    let action = if installed {
        CatalogAction::new(
            "Run",
            format!("flatpak run {}", shell_quote(&app.application)),
        )
    } else if let Some(origin) = &app.origin {
        CatalogAction::new(
            "Install",
            format!(
                "flatpak install {} {}",
                shell_quote(origin),
                shell_quote(&app.application)
            ),
        )
    } else {
        CatalogAction::new(
            "Inspect",
            format!("flatpak info {}", shell_quote(&app.application)),
        )
    };

    CatalogCandidate {
        source: if installed {
            "Flatpak installed app".to_string()
        } else {
            "Flatpak cached remote".to_string()
        },
        origin: if installed {
            format!("Flatpak installation, remote {origin_name}")
        } else {
            format!("Flatpak cached remote summary, remote {origin_name}")
        },
        name: app.application,
        version: app.version,
        description: app.description,
        homepage: None,
        updated_at: None,
        compatibility,
        information,
        action,
    }
}
