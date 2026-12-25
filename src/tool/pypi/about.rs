//! Ages and withdrawals, from PyPI's own JSON.

use std::collections::BTreeMap;

use reqwest::StatusCode;
use serde::Deserialize;

use crate::{
    error::{NodgetError, Result},
    http, time,
    tool::{
        model::{Facts, Notice, Weight},
        recall::Standing,
    },
};

/// Dates and withdrawals, which are only in PyPI's own JSON. Losing them
/// costs facts, not safety, so a failure here does not stop a plan.
#[derive(Deserialize)]
struct Upload {
    upload_time_iso_8601: Option<String>,
    #[serde(default)]
    yanked: bool,
    yanked_reason: Option<String>,
}

#[derive(Deserialize)]
struct Project {
    #[serde(default)]
    releases: BTreeMap<String, Vec<Upload>>,
}

impl Project {
    fn fetch(name: &str) -> Result<Self> {
        http::client()?
            .get(format!("https://pypi.org/pypi/{name}/json"))
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .and_then(reqwest::blocking::Response::json)
            .map_err(|source| NodgetError::Http {
                context: format!("reading facts about {name}"),
                source,
            })
    }

    fn withdrawn(&self, version: &str) -> Option<String> {
        let upload = self
            .releases
            .get(version)?
            .iter()
            .find(|file| file.yanked)?;
        Some(upload.yanked_reason.clone().unwrap_or_default())
    }

    fn first_release(&self) -> Option<u64> {
        self.releases
            .values()
            .flatten()
            .filter_map(|file| time::parse_rfc3339(file.upload_time_iso_8601.as_deref()?))
            .min()
    }
}

pub fn first_release(name: &str) -> Option<u64> {
    Project::fetch(name).ok()?.first_release()
}

pub fn public_facts(name: &str, version: &str, facts: &mut Facts) {
    let Ok(project) = Project::fetch(name) else {
        facts
            .limits
            .push("PyPI did not say how old it is".to_string());
        return;
    };
    facts.publisher.first_release = project.first_release();
    if let Some(reason) = project.withdrawn(version) {
        let why = if reason.is_empty() {
            reason
        } else {
            format!(": {reason}")
        };
        facts.notices.push(Notice::new(
            "withdrawn",
            Weight::Ask,
            format!("its author has withdrawn {version}{why}"),
        ));
    }
}

/// What PyPI says today about a version somebody has.
pub fn standing(name: &str, version: &str) -> Result<Standing> {
    let project = match Project::fetch(name) {
        Ok(project) => project,
        Err(NodgetError::Http { source, .. }) if source.status() == Some(StatusCode::NOT_FOUND) => {
            return Ok(Standing::Withdrawn("PyPI no longer has it".to_string()));
        }
        Err(error) => return Err(error),
    };
    if let Some(reason) = project.withdrawn(version) {
        return Ok(Standing::Withdrawn(reason));
    }
    Ok(if project.releases.contains_key(version) {
        Standing::Fine
    } else {
        Standing::Withdrawn("PyPI no longer offers this version".to_string())
    })
}
