//! Known malware and security problems, from the open database at osv.dev.

use std::env;

use serde::Deserialize;
use serde_json::json;

use super::{
    model::{Notice, PackagePin, Resolved, Weight},
    plan::tool_of,
    rules::Rules,
    spec::{Origin, ToolRef},
};
use crate::{
    error::{NodgetError, Result},
    http, report,
};

const ADDRESS: &str = "https://api.osv.dev";
/// The most questions it takes at once.
const MOST: usize = 1000;
pub const NAME: &str = "osv";

#[derive(Debug, Default)]
pub struct Known {
    pub malware: Vec<(PackagePin, String)>,
    pub problems: Vec<(PackagePin, Vec<String>)>,
}

#[derive(Deserialize)]
struct Answer {
    results: Vec<Found>,
}

#[derive(Deserialize)]
struct Found {
    #[serde(default)]
    vulns: Vec<Problem>,
}

#[derive(Deserialize)]
struct Problem {
    id: String,
}

/// Where to ask, and what it calls this source. Names from a registry of your
/// own are nobody else's business.
fn address(origin: Origin) -> Option<(String, &'static str)> {
    let (kind, own) = match origin {
        Origin::Npm => ("npm", "NODGET_NPM_REGISTRY"),
        Origin::Pypi => ("PyPI", "NODGET_PYPI_INDEX"),
        Origin::Cargo => ("crates.io", "NODGET_CRATES_FILES"),
        Origin::Go => ("Go", "GOPROXY"),
        _ => return None,
    };
    match env::var("NODGET_OSV_URL") {
        Ok(url) => Some((url, kind)),
        Err(_) => env::var_os(own)
            .is_none()
            .then(|| (ADDRESS.to_string(), kind)),
    }
}

/// Open the connection while the source is still answering, which takes most
/// of the wait out of the question itself.
pub fn greet(tool: &ToolRef, rules: &Rules) {
    if !rules.checks_malware() {
        return;
    }
    if let Some((address, _)) = address(tool.origin) {
        std::thread::spawn(move || {
            let answer = http::search_client()?.get(address).send();
            Ok::<_, NodgetError>(answer.map(drop))
        });
    }
}

/// Nothing when this source is not covered or you switched the check off.
pub fn ask(tool: &ToolRef, resolved: &Resolved, rules: &Rules) -> Result<Option<Known>> {
    let Some((address, kind)) = address(tool.origin) else {
        return Ok(None);
    };
    if !rules.checks_malware() || rules.bound_source(tool)?.is_some() {
        return Ok(None);
    }
    let contents = &resolved.contents;
    let mut pins = vec![PackagePin {
        name: tool.npm_name().into_owned(),
        version: contents.version.clone(),
    }];
    for package in &contents.packages {
        let own = ToolRef::new(tool.origin, package.name.as_str(), None);
        if !pins.contains(package) && rules.bound_source(&own)?.is_none() {
            pins.push(package.clone());
        }
    }
    let mut known = Known::default();
    for pins in pins.chunks(MOST) {
        let queries: Vec<_> = pins
            .iter()
            .map(|pin| {
                json!({
                    "package": {"ecosystem": kind, "name": pin.name},
                    "version": pin.version.trim_start_matches('v'),
                })
            })
            .collect();
        let answer: Answer = http::search_client()?
            .post(format!("{address}/v1/querybatch"))
            .json(&json!({ "queries": queries }))
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .and_then(reqwest::blocking::Response::json)
            .map_err(|source| NodgetError::Http {
                context: "asking osv.dev about known problems".to_string(),
                source,
            })?;
        for (pin, found) in pins.iter().zip(answer.results) {
            let ids: Vec<String> = found.vulns.into_iter().map(|problem| problem.id).collect();
            if let Some(id) = ids.iter().find(|id| id.starts_with("MAL-")) {
                known.malware.push((pin.clone(), id.clone()));
            } else if !ids.is_empty() {
                known.problems.push((pin.clone(), ids));
            }
        }
    }
    Ok(Some(known))
}

/// Add what is known to a plan. Not getting an answer is said, not hidden.
pub fn note(tool: &ToolRef, resolved: &mut Resolved, rules: &Rules) {
    let known = match ask(tool, resolved, rules) {
        Ok(Some(known)) => known,
        Ok(None) => return,
        Err(error) => {
            report::detail(crate::render_error(&error));
            resolved.facts.limits.push(
                "osv.dev did not answer, so nobody checked for known security problems".to_string(),
            );
            return;
        }
    };
    let notices = &mut resolved.facts.notices;
    for (pin, id) in &known.malware {
        notices.push(Notice::new("malware", Weight::Refuse, harmful(pin, id)));
    }
    let short = |ids: &[String]| match ids {
        [first, second, _, ..] => format!("{first}, {second} and more"),
        ids => ids.join(" and "),
    };
    let own = tool.npm_name();
    let (main, brought): (Vec<_>, Vec<_>) =
        known.problems.iter().partition(|(pin, _)| pin.name == *own);
    for (pin, ids) in main {
        notices.push(Notice::new(
            "security",
            Weight::Warn,
            format!(
                "{} {} has known security problems: {}. A newer version may not",
                pin.name,
                pin.version,
                short(ids)
            ),
        ));
    }
    if !brought.is_empty() {
        let names: Vec<_> = brought
            .iter()
            .map(|(pin, ids)| format!("{} ({})", pin.name, short(ids)))
            .take(3)
            .collect();
        let rest = brought.len() - names.len();
        let rest = if rest == 0 {
            String::new()
        } else {
            format!(" and {rest} more")
        };
        notices.push(Notice::new(
            "security",
            Weight::Info,
            format!(
                "known security problems in what it brings: {}{rest}",
                names.join(", ")
            ),
        ));
    }
}

pub fn harmful(pin: &PackagePin, id: &str) -> String {
    format!(
        "{} {} is reported as malware, see https://osv.dev/{id}. If you think that is wrong, a person has to look at it",
        pin.name, pin.version
    )
}

/// The same question for a tool somebody already has.
pub fn malware(resolved: &Resolved, rules: &Rules) -> Result<Option<String>> {
    let known = ask(&tool_of(resolved)?, resolved, rules)?;
    Ok(known.and_then(|known| known.malware.first().map(|(pin, id)| harmful(pin, id))))
}
