//! Registries you signed in to. Tokens stay in one private file of yours.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    home::{self, Home},
    npm::Registry,
    source::Login,
};
use crate::{
    contract::{Stop, StopCode, say},
    display::terminal_safe,
    error::{NodgetError, Result},
    http,
    signatures::PublicKey,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    /// the key this registry signed with the first time, so a swap is noticed
    pub key: PublicKey,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Logins {
    /// the one `nodget:` names come from
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub registries: BTreeMap<String, Saved>,
}

fn path(home: &Home) -> std::path::PathBuf {
    home.root().join("logins.json")
}

impl Logins {
    pub fn load(home: &Home) -> Result<Self> {
        Ok(home::read_json(&path(home), "your logins")?.unwrap_or_default())
    }

    pub fn change(home: &Home, change: impl FnOnce(&mut Self)) -> Result<()> {
        let _lock = home.lock("logins")?;
        let mut logins = Self::load(home)?;
        change(&mut logins);
        // temporary files start private and stay that way when renamed
        home::write_json(&path(home), &logins)
    }
}

/// A rule for a `nodget:` name means the registry it was written for.
pub fn may_move(home: &Home, url: &str) -> Result<()> {
    match Logins::load(home)?.default {
        Some(now) if now != url => super::manage::needs_person(&format!(
            "moving every `nodget:` name from {} to {}",
            terminal_safe(&now),
            terminal_safe(url)
        )),
        _ => Ok(()),
    }
}

/// Take `nodget:` names from here, with no account.
pub fn use_registry(url: &str) -> Result<String> {
    let home = Home::open()?;
    let url = tidy_url(url)?;
    may_move(&home, &url)?;
    // remembers its key, and fails for an address that is no registry
    registry(&home, &url)?;
    Logins::change(&home, |logins| logins.default = Some(url.clone()))?;
    say(format!(
        "Names such as nodget:ada/tool now come from {}",
        terminal_safe(&url)
    ))
}

pub fn tidy_url(url: &str) -> Result<String> {
    let with_scheme = if url.contains("://") {
        url.to_string()
    } else {
        format!("https://{url}")
    };
    crate::catalog_providers::validate_registry_url(with_scheme.trim_end_matches('/'))
}

/// The registry `nodget:` names come from.
pub fn default_url(home: &Home) -> Result<String> {
    if let Some(url) = std::env::var("NODGET_REGISTRY")
        .ok()
        .filter(|url| !url.trim().is_empty())
    {
        return tidy_url(url.trim());
    }
    Logins::load(home)?.default.ok_or_else(|| {
        Stop::new(
            StopCode::NotFound,
            "no Nodget registry is set up yet, so `nodget:` names have nowhere to come from",
        )
        .next("nodget source use <address of the registry>")
        .next("nodget login <address of the registry>  # to publish, or for private packages")
        .into()
    })
}

/// A registry with your token for it, and its key checked against the first
/// one you saw.
pub fn registry(home: &Home, url: &str) -> Result<Registry> {
    let saved = Logins::load(home)?.registries.get(url).cloned();
    let key = match &saved {
        Some(saved) => saved.key.clone(),
        None => {
            let key = ask_key(url)?;
            let first = Saved {
                name: None,
                token: None,
                key: key.clone(),
            };
            Logins::change(home, |logins| {
                logins.registries.entry(url.to_string()).or_insert(first);
            })?;
            key
        }
    };
    let token = std::env::var("NODGET_TOKEN")
        .ok()
        .filter(|token| !token.trim().is_empty())
        .or_else(|| saved.as_ref().and_then(|saved| saved.token.clone()));
    let login = token.map(|token| Login::new(url, token.trim().to_string()));
    Ok(Registry::private(url, login)
        .signed_by(key)
        .known_as(saved.and_then(|saved| saved.name)))
}

/// A registry lists its own key first, before any it passes on.
pub fn ask_key(url: &str) -> Result<PublicKey> {
    let unreachable = |_: reqwest::Error| -> NodgetError {
        Stop::new(
            StopCode::SourceUnreachable,
            format!("{url} did not answer like a package registry"),
        )
        .into()
    };
    let answer: Value = http::client()?
        .get(format!("{url}/-/npm/v1/keys"))
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .and_then(reqwest::blocking::Response::json)
        .map_err(unreachable)?;
    serde_json::from_value(answer["keys"][0].clone()).map_err(|_| {
        Stop::new(
            StopCode::Refused,
            format!("{url} does not sign its packages, so Nodget does not use it"),
        )
        .into()
    })
}
