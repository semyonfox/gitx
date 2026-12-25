use std::{collections::BTreeMap, fs, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    http, report, time,
};

use super::text;
use crate::signatures::PublicKey;
use crate::tool::{
    adapter::Options,
    files::FileCache,
    home,
    model::{Notice, Weight},
    source::Login,
    spec::ToolRef,
};

const FRESH: Duration = Duration::from_secs(60 * 60);

/// One registry and, for a private one, how to sign in to it.
#[derive(Debug, Clone)]
pub struct Registry {
    pub url: String,
    login: Option<Login>,
    /// the key every file of its own must be signed with
    key: Option<PublicKey>,
    /// your account there
    me: Option<String>,
    /// it answers for npm, so only npm's own signatures count
    stand_in: bool,
}

impl Registry {
    pub fn public() -> Result<Self> {
        Ok(Self {
            url: crate::npm::resolution_registry()?,
            login: None,
            key: None,
            me: None,
            stand_in: false,
        })
    }

    /// The shared cache in npm's place, while npm does not answer.
    pub fn stand_in(url: &str) -> Self {
        Self {
            stand_in: true,
            ..Self::private(url, None)
        }
    }

    pub fn is_stand_in(&self) -> bool {
        self.stand_in
    }

    /// Whose signatures every file needs. Empty for npm, which Nodget asks
    /// directly over TLS.
    pub fn trusted_keys(&self) -> Vec<PublicKey> {
        if self.key.is_none() && !self.stand_in {
            return Vec::new();
        }
        let own = self.key.iter().cloned();
        own.chain(super::signed::npm_keys()).collect()
    }

    pub fn private(url: &str, login: Option<Login>) -> Self {
        Self {
            url: url.trim_end_matches('/').to_string(),
            login,
            key: None,
            me: None,
            stand_in: false,
        }
    }

    pub fn signed_by(mut self, key: PublicKey) -> Self {
        self.key = Some(key);
        self
    }

    pub fn known_as(mut self, me: Option<String>) -> Self {
        self.me = me;
        self
    }

    pub fn me(&self) -> Option<&str> {
        self.me.as_deref()
    }

    pub fn key(&self) -> Option<&PublicKey> {
        self.key.as_ref()
    }

    pub fn login(&self) -> Option<&Login> {
        self.login.as_ref()
    }

    /// Where npm looks for a token of its own, such as `//host/path/`.
    pub fn npm_scope(&self) -> &str {
        self.url
            .split_once(':')
            .map_or(self.url.as_str(), |(_, rest)| rest)
    }
}

#[derive(Serialize, Deserialize)]
struct Saved {
    tag: Option<String>,
    body: Value,
}

pub struct Packument {
    pub name: String,
    pub body: Value,
    pub read_at: u64,
}

pub struct Choice {
    /// what npm is asked for
    pub spec: String,
    /// what that is sure to give, when it needs no working out
    pub version: Option<String>,
    /// ignore releases after this moment
    pub before: Option<u64>,
    pub notices: Vec<Notice>,
}

impl Packument {
    pub fn fetch(registry: &Registry, cache: &FileCache, name: &str) -> Result<Self> {
        let path = cache.paths().root().join("npm").join("facts").join(format!(
            "{}.json",
            crate::cache::sanitize_key(&format!("{}/{name}", registry.url))
        ));
        let age = fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok());
        let saved: Option<Saved> = home::read_json(&path, "npm facts").ok().flatten();
        // a Nodget registry answers "nothing changed" cheaply, and a release that
        // was taken back must not linger here
        let fresh = if registry.key.is_some() {
            Duration::ZERO
        } else {
            FRESH
        };
        if let Some(age) = age.filter(|age| *age < fresh)
            && let Some(saved) = saved
        {
            return Ok(Self {
                name: name.to_string(),
                body: saved.body,
                read_at: time::unix_now().saturating_sub(age.as_secs()),
            });
        }
        report::detail(format!("Fetching npm facts for {name}"));
        let url = format!("{}/{}", registry.url, crate::npm::encode_package_name(name));
        let mut request = http::client()?.get(&url);
        if let Some(login) = &registry.login {
            request = request.bearer_auth(login.token());
        }
        let http_error = |source: reqwest::Error| -> NodgetError {
            match source.status() {
                Some(reqwest::StatusCode::NOT_FOUND) => no_such_package(registry, name),
                Some(status) if status.is_client_error() => Stop::new(
                    StopCode::SourceUnreachable,
                    format!(
                        "{} refused to say anything about `{name}`: {status}",
                        registry.url
                    ),
                )
                .into(),
                _ => Stop::new(
                    StopCode::SourceUnreachable,
                    format!("could not reach {} for `{name}`", registry.url),
                )
                .into(),
            }
        };
        if let Some(tag) = saved.as_ref().and_then(|saved| saved.tag.as_ref()) {
            request = request.header("if-none-match", tag);
        }
        let answer = request
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(http_error)?;
        let now = match saved {
            Some(saved) if answer.status() == reqwest::StatusCode::NOT_MODIFIED => saved,
            _ => Saved {
                tag: answer
                    .headers()
                    .get("etag")
                    .and_then(|tag| tag.to_str().ok())
                    .map(str::to_string),
                body: answer.json().map_err(http_error)?,
            },
        };
        if let Some(parent) = path.parent() {
            cache.paths().ensure_managed_dir(parent)?;
        }
        // facts can be read again, so a failed save costs nothing
        let _ = home::write_json(&path, &now);
        Ok(Self {
            name: name.to_string(),
            body: now.body,
            read_at: time::unix_now(),
        })
    }

    pub fn version(&self, version: &str) -> Option<&Value> {
        self.body.get("versions")?.get(version)
    }

    pub fn versions(&self) -> impl Iterator<Item = &String> {
        self.body
            .get("versions")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(serde_json::Map::keys)
    }

    pub fn published_at(&self, version: &str) -> Option<u64> {
        time::parse_rfc3339(self.body.get("time")?.get(version)?.as_str()?)
    }

    pub fn first_release(&self) -> Option<u64> {
        self.published_at("created").or_else(|| {
            self.versions()
                .filter_map(|version| self.published_at(version))
                .min()
        })
    }

    fn tags(&self) -> BTreeMap<String, String> {
        self.body
            .get("dist-tags")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(tag, version)| Some((tag.clone(), version.as_str()?.to_string())))
            .collect()
    }

    /// The release before this one, by date.
    pub fn previous(&self, version: &str) -> Option<&Value> {
        let at = self.published_at(version)?;
        let previous = self
            .versions()
            .filter(|other| *other != version)
            .filter_map(|other| Some((self.published_at(other)?, other)))
            .filter(|(when, _)| *when < at)
            .max()?;
        self.version(previous.1)
    }

    /// Turn what was asked for into something npm can resolve, leaving out
    /// releases that are too new unless one was named exactly.
    pub fn choose(&self, tool: &ToolRef, options: &Options, me: Option<&str>) -> Result<Choice> {
        let requested = tool.requested.as_deref().unwrap_or("latest");
        let now = time::unix_now();
        let cutoff = now.saturating_sub(options.min_age);
        let mut choice = Choice {
            spec: requested.to_string(),
            version: None,
            before: self.body.get("time").map(|_| cutoff),
            notices: Vec::new(),
        };
        if self.version(requested).is_some() {
            choice.version = Some(requested.to_string());
            if let Some(at) = self.published_at(requested).filter(|at| *at > cutoff) {
                choice.before = None;
                if me.is_some() && self.published_by(requested) == me {
                    return Ok(choice);
                }
                choice.notices.push(Notice::new(
                    "new",
                    Weight::Ask,
                    format!(
                        "{requested} came out {} ago. Most bad releases are caught in the first day",
                        time::plain_span(now.saturating_sub(at))
                    ),
                ));
            }
            return Ok(choice);
        }
        let Some(tagged) = self.tags().remove(requested) else {
            if crate::npm::looks_like_exact_version(requested) {
                let near: Vec<_> = self.newest(5);
                return Err(Stop::new(
                    StopCode::NotFound,
                    format!("{} has no version {requested}", tool.id()),
                )
                .with("versions", &near)
                .next(format!(
                    "nodget plan run {}@{}",
                    tool.id(),
                    near.first().map_or("latest", String::as_str)
                ))
                .into());
            }
            return Ok(choice);
        };
        // nobody has to wait for what they published themselves
        if me.is_some_and(|me| self.published_by(&tagged) == Some(me)) {
            choice.before = None;
            choice.version = Some(tagged);
            return Ok(choice);
        }
        let Some(at) = self.published_at(&tagged).filter(|at| *at > cutoff) else {
            choice.version = Some(tagged);
            return Ok(choice);
        };
        let age = time::plain_span(now.saturating_sub(at));
        let has_older = self
            .versions()
            .any(|version| self.published_at(version).is_some_and(|at| at <= cutoff));
        if !has_older {
            return Err(Stop::new(
                StopCode::NeedsApproval,
                format!(
                    "every release of {} is newer than {}. The newest, {tagged}, is {age} old. Name that version to use it now",
                    tool.id(),
                    time::plain_span(options.min_age)
                ),
            )
            .next(format!("nodget plan run {}@{tagged}", tool.id()))
            .into());
        }
        choice.notices.push(Notice::new(
            "waiting",
            Weight::Info,
            format!(
                "{tagged} is out but only {age} old, so it was skipped. Add @{tagged} to the name to use it now"
            ),
        ));
        Ok(choice)
    }

    fn published_by(&self, version: &str) -> Option<&str> {
        self.version(version)?["_npmUser"]["name"].as_str()
    }

    fn newest(&self, count: usize) -> Vec<String> {
        let mut versions: Vec<_> = self
            .versions()
            .map(|version| (self.published_at(version), version.clone()))
            .collect();
        versions.sort();
        versions
            .into_iter()
            .rev()
            .take(count)
            .map(|(_, version)| version)
            .collect()
    }

    pub fn repository(&self) -> Option<String> {
        let repository = self.body.get("repository")?;
        text(repository, "url").or_else(|| repository.as_str().map(str::to_string))
    }
}

fn no_such_package(registry: &Registry, name: &str) -> NodgetError {
    let place = if registry.key.is_some() || registry.login.is_some() {
        registry.url.as_str()
    } else {
        "npm"
    };
    Stop::new(
        StopCode::NotFound,
        format!("{place} has no package called `{name}`"),
    )
    .next(format!(
        "nodget search {}",
        crate::display::shell_quote(name.replace(['-', '/', '@'], " ").trim())
    ))
    .into()
}
