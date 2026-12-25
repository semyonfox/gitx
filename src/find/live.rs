//! Sources that are asked while you wait. Their answers are kept for a day
//! and join the index, so it grows with use.

use std::{
    fs,
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use super::{entry::Entry, feeds::owner};
use crate::{
    cache::CachePaths,
    error::{NodgetError, Result},
    http,
};

/// Nobody waits longer than this for a slow source.
pub const PATIENCE: Duration = Duration::from_millis(3500);
/// Extra finds are worth less waiting than whether a name exists at all.
pub const EXTRA_PATIENCE: Duration = Duration::from_millis(1200);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Live {
    Npm,
    Cargo,
    Go,
    Github,
    /// one exact name, for registries that cannot search
    Exact(&'static str),
}

pub struct Answer {
    pub source: Live,
    /// best first, as the source ordered them
    pub found: std::result::Result<Vec<Entry>, String>,
}

impl Live {
    pub fn origin(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Cargo => "cargo",
            Self::Go => "go",
            Self::Github => "github",
            Self::Exact(origin) => origin,
        }
    }

    /// Whether its silence about a name proves nobody has it there.
    pub fn knows_every_name(self) -> bool {
        matches!(self, Self::Exact(_) | Self::Github)
    }

    fn url(self, query: &str) -> Result<String> {
        let words = urlencoding::encode(query);
        Ok(match self {
            Self::Npm => format!(
                "{}/-/v1/search?text={words}&size=40",
                crate::npm::resolution_registry()?
            ),
            Self::Cargo => {
                format!("https://crates.io/api/v1/crates?q={words}&per_page=30")
            }
            Self::Go => format!("https://pkg.go.dev/v1/search?q={words}&limit=20"),
            Self::Github => {
                format!(
                    "{}/search/repositories?q={words}&per_page=30",
                    std::env::var("NODGET_GITHUB_API")
                        .unwrap_or_else(|_| "https://api.github.com".to_string())
                        .trim_end_matches('/')
                )
            }
            Self::Exact("npm") => format!(
                "{}/{}/latest",
                crate::npm::resolution_registry()?,
                crate::npm::encode_package_name(query)
            ),
            Self::Exact("pypi") => format!(
                "{}/pypi/{words}/json",
                std::env::var("NODGET_PYPI_URL")
                    .unwrap_or_else(|_| "https://pypi.org".to_string())
                    .trim_end_matches('/')
            ),
            Self::Exact(_) => format!("https://crates.io/api/v1/crates/{words}"),
        })
    }

    fn read(self, body: &Value) -> Vec<Entry> {
        match self {
            Self::Npm => list(body, "objects").map(npm).collect(),
            Self::Cargo => list(body, "crates").map(krate).collect(),
            Self::Go => list(body, "items").map(go).collect(),
            Self::Github => list(body, "items").map(github).collect(),
            Self::Exact("npm") => vec![npm_exact(body)],
            Self::Exact("pypi") => vec![pypi_exact(body)],
            Self::Exact(_) => vec![krate(&body["crate"])],
        }
    }
}

fn list<'a>(body: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    body[key].as_array().into_iter().flatten()
}

fn text(value: &Value) -> String {
    crate::tool::one_line(value.as_str().unwrap_or_default())
}

/// Some authors paste a whole story there, which matches any question.
fn summary(value: &Value) -> String {
    text(value).chars().take(200).collect()
}

fn day(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(10)
        .collect()
}

fn link(value: &Value) -> String {
    let url = value.as_str().unwrap_or_default();
    let url = url.trim_start_matches("git+").trim_end_matches(".git");
    url.replace("git://", "https://")
        .replace("ssh://git@", "https://")
}

fn npm(item: &Value) -> Entry {
    let package = &item["package"];
    Entry {
        origin: "npm".to_string(),
        name: text(&package["name"]),
        summary: summary(&package["description"]),
        keywords: list(package, "keywords").map(text).take(15).collect(),
        author: text(&package["publisher"]["username"]),
        repository: link(&package["links"]["repository"]),
        updated: day(&package["date"]),
        band: item["downloads"]["monthly"].as_u64().map(npm_band),
        ..Entry::default()
    }
}

/// Roughly where a package with this many downloads a month sits. The index
/// has the real position for anything well known.
fn npm_band(downloads: u64) -> u32 {
    match downloads {
        50_000_000.. => 1_000,
        10_000_000.. => 3_000,
        1_000_000.. => 9_000,
        100_000.. => 25_000,
        10_000.. => 60_000,
        1_000.. => 150_000,
        _ => 1_000_000,
    }
}

fn npm_exact(body: &Value) -> Entry {
    let commands = match &body["bin"] {
        Value::String(_) => vec![text(&body["name"])],
        Value::Object(names) => names.keys().take(12).cloned().collect(),
        _ => Vec::new(),
    };
    Entry {
        origin: "npm".to_string(),
        name: text(&body["name"]),
        summary: summary(&body["description"]),
        keywords: list(body, "keywords").map(text).take(15).collect(),
        author: text(&body["_npmUser"]["name"]),
        repository: link(&body["repository"]["url"]),
        retired: body["deprecated"]
            .as_str()
            .filter(|reason| !reason.is_empty())
            .map(crate::tool::one_line),
        commands,
        ..Entry::default()
    }
}

fn pypi_exact(body: &Value) -> Entry {
    let info = &body["info"];
    let repository = info["project_urls"]
        .as_object()
        .into_iter()
        .flat_map(|links| links.values())
        .chain([&info["home_page"]])
        .map(link)
        .find(|url| !owner(url).is_empty())
        .unwrap_or_default();
    Entry {
        origin: "pypi".to_string(),
        name: text(&info["name"]),
        summary: summary(&info["summary"]),
        author: owner(&repository),
        repository,
        ..Entry::default()
    }
}

fn krate(item: &Value) -> Entry {
    let repository = link(&item["repository"]);
    Entry {
        origin: "cargo".to_string(),
        name: text(&item["id"]),
        summary: summary(&item["description"]),
        author: owner(&repository),
        repository,
        updated: day(&item["updated_at"]),
        band: item["recent_downloads"].as_u64().map(|count| match count {
            1_000_000.. => 1_000,
            100_000.. => 5_000,
            10_000.. => 12_000,
            1_000.. => 30_000,
            _ => 100_000,
        }),
        ..Entry::default()
    }
}

fn go(item: &Value) -> Entry {
    let module = text(&item["modulePath"]);
    let repository = format!("https://{module}");
    Entry {
        origin: "go".to_string(),
        name: text(&item["packagePath"]),
        summary: summary(&item["synopsis"]),
        author: owner(&repository),
        repository,
        ..Entry::default()
    }
}

fn github(item: &Value) -> Entry {
    Entry {
        origin: "github".to_string(),
        name: text(&item["full_name"]),
        summary: summary(&item["description"]),
        keywords: list(item, "topics").map(text).take(15).collect(),
        author: text(&item["owner"]["login"]),
        repository: link(&item["html_url"]),
        updated: day(&item["pushed_at"]),
        band: item["stargazers_count"].as_u64().map(|stars| match stars {
            20_000.. => 1_000,
            5_000.. => 5_000,
            1_000.. => 15_000,
            100.. => 60_000,
            _ => 500_000,
        }),
        retired: item["archived"]
            .as_bool()
            .filter(|archived| *archived)
            .map(|_| "its repository is archived".to_string()),
        ..Entry::default()
    }
}

fn saved_path(paths: &CachePaths, url: &str) -> PathBuf {
    super::store::dir(paths)
        .join("live")
        .join(format!("{}.json", crate::cache::sanitize_key(url)))
}

/// An empty list means the source has no such name.
fn ask_one(paths: &CachePaths, source: Live, query: &str) -> Result<Vec<Entry>> {
    let url = source.url(query)?;
    let path = saved_path(paths, &url);
    let fresh = fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age < DAY);
    if fresh
        && let Ok(body) = fs::read(&path)
        && let Ok(found) = serde_json::from_slice(&body)
    {
        return Ok(found);
    }
    let failed = |source| NodgetError::Http {
        context: format!("asking {url}"),
        source,
    };
    let answer = http::search_client()?.get(&url).send().map_err(failed)?;
    let found = if answer.status() == reqwest::StatusCode::NOT_FOUND {
        Vec::new()
    } else {
        let body: Value = answer
            .error_for_status()
            .and_then(reqwest::blocking::Response::json)
            .map_err(failed)?;
        source
            .read(&body)
            .into_iter()
            .filter(|entry| !entry.name.is_empty())
            .collect()
    };
    crate::tool::home::write_json(&path, &found)?;
    Ok(found)
}

/// Ask every source at once and keep whatever arrives in time.
pub fn ask(paths: &CachePaths, asks: Vec<(Live, String)>, patience: Duration) -> Vec<Answer> {
    let (send, receive) = mpsc::channel();
    let mut waiting = asks.clone();
    for (source, query) in asks {
        let (send, paths) = (send.clone(), paths.clone());
        thread::spawn(move || {
            let found = ask_one(&paths, source, &query);
            let _ = send.send((source, query, found));
        });
    }
    drop(send);
    let deadline = Instant::now() + patience;
    let mut answers = Vec::new();
    while let Ok((source, query, found)) =
        receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        waiting.retain(|(other, text)| !(*other == source && *text == query));
        answers.push(Answer {
            source,
            found: found.map_err(|error| reason(&error)),
        });
    }
    answers.extend(waiting.into_iter().map(|(source, _)| Answer {
        source,
        found: Err("too slow to answer".to_string()),
    }));
    answers
}

fn reason(error: &NodgetError) -> String {
    match error {
        NodgetError::Http { source, .. } => match source.status() {
            Some(status) if status.as_u16() == 403 || status.as_u16() == 429 => {
                "asked too often, try again later".to_string()
            }
            Some(status) => format!("answered {status}"),
            None => "could not be reached".to_string(),
        },
        other => crate::render_error(other),
    }
}
