use std::{collections::BTreeMap, env};

use serde::Deserialize;

use crate::{
    catalog::{CatalogAction, CatalogCandidate, Compatibility, HostPlatform},
    error::{NodgetError, Result},
    http,
};

const AUR_RPC: &str = "https://aur.archlinux.org/rpc/v5";

pub fn aur_candidates(host: &HostPlatform, query: &str) -> Result<Vec<CatalogCandidate>> {
    let client = http::search_client()?;
    let base = env::var("NODGET_AUR_RPC").unwrap_or_else(|_| AUR_RPC.to_string());
    let origin = format!("AUR RPC: {}", base.trim_end_matches('/'));
    let url = format!(
        "{}/search/{}?by=name-desc",
        base.trim_end_matches('/'),
        urlencoding::encode(query)
    );
    let response = client
        .get(url)
        .send()
        .map_err(|source| NodgetError::Http {
            context: format!("searching the AUR for `{query}`"),
            source,
        })?
        .error_for_status()
        .map_err(|source| NodgetError::Http {
            context: format!("searching the AUR for `{query}`"),
            source,
        })?
        .json::<AurResponse>()
        .map_err(|source| NodgetError::Http {
            context: format!("decoding AUR search results for `{query}`"),
            source,
        })?;
    if response.response_type == "error" {
        return Err(NodgetError::Message(format!(
            "AUR search failed: {}",
            response
                .error
                .as_deref()
                .unwrap_or("the AUR returned an unspecified error")
        )));
    }

    let compatibility = if host.is_arch_linux() {
        Compatibility::compatible(
            "AUR package for the current Arch Linux host; review the PKGBUILD before building",
            vec!["pacman and an AUR helper, or a manual PKGBUILD build".to_string()],
        )
    } else {
        Compatibility::incompatible(
            "AUR packages target Arch Linux and its derivatives",
            vec!["Arch Linux".to_string()],
            vec!["pacman and an AUR helper, or a manual PKGBUILD build".to_string()],
        )
    };

    let results: Vec<_> = response
        .results
        .into_iter()
        .map(|package| {
            let mut information = BTreeMap::new();
            if let Some(votes) = package.num_votes {
                information.insert("Votes".to_string(), votes.to_string());
            }
            if let Some(popularity) = package.popularity {
                information.insert("Popularity".to_string(), format!("{popularity:.3}"));
            }
            if package.out_of_date.is_some() {
                information.insert("Out of date".to_string(), "yes".to_string());
            }
            if let Some(maintainer) = package.maintainer {
                information.insert("Maintainer".to_string(), maintainer);
            }
            CatalogCandidate {
                source: "Arch User Repository".to_string(),
                origin: origin.clone(),
                name: package.name.clone(),
                version: Some(package.version),
                description: package.description,
                homepage: package.url,
                updated_at: package
                    .last_modified
                    .map(|timestamp| format!("Unix {timestamp}")),
                compatibility: compatibility.clone(),
                information,
                action: CatalogAction::new(
                    "Open",
                    format!(
                        "https://aur.archlinux.org/packages/{}",
                        urlencoding::encode(&package.name)
                    ),
                ),
            }
        })
        .collect();
    Ok(results)
}

#[derive(Debug, Deserialize)]
struct AurResponse {
    #[serde(rename = "type")]
    response_type: String,
    error: Option<String>,
    results: Vec<AurPackage>,
}

#[derive(Debug, Deserialize)]
struct AurPackage {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Version")]
    version: String,
    #[serde(rename = "Description")]
    description: Option<String>,
    #[serde(rename = "URL")]
    url: Option<String>,
    #[serde(rename = "NumVotes")]
    num_votes: Option<u64>,
    #[serde(rename = "Popularity")]
    popularity: Option<f64>,
    #[serde(rename = "OutOfDate")]
    out_of_date: Option<u64>,
    #[serde(rename = "Maintainer")]
    maintainer: Option<String>,
    #[serde(rename = "LastModified")]
    last_modified: Option<u64>,
}
