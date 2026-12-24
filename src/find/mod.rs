//! `gitx search`: find a tool by need, name or author. Never runs one.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::json;

use crate::{
    cache::CachePaths,
    contract::answer,
    error::Result,
    tool::{self, Rules},
};

mod author;
mod entry;
mod feeds;
mod known;
mod live;
mod question;
mod rank;
mod show;
mod store;

use entry::Entry;
use known::known;
use live::{Answer, Live};
use question::{Kind, Question};
pub(crate) use rank::close_to;
use rank::{Found, group, place, rank};
use store::Store;

pub(crate) const ORIGINS: [&str; 7] = ["npm", "pypi", "cargo", "go", "brew", "release", "github"];

/// When no result answers this much of a need, nothing here fits it.
const FITS: f64 = 0.6;
/// The same for one hardly anybody uses. Among millions of those, some share
/// words with any question.
const LITTLE_USED_FITS: f64 = 0.8;
const LITTLE_USED: u32 = 100_000;
/// Beside one that fits, right answers in the test set cover at least this.
const GOOD_ENOUGH: f64 = 0.45;
/// how many word matches of each source are looked at closely
const CANDIDATES: usize = 150;
/// Lookalikes are only looked for among names this widely used.
const WELL_KNOWN: u32 = 12_000;

pub(crate) use feeds::popular;

/// Names worth protecting from lookalikes, for a registry.
pub(crate) fn names_in(path: &std::path::Path) -> Vec<(String, String, u32)> {
    feeds::names_in(path, WELL_KNOWN)
}

/// The far more used name this one is easily mistaken for, and why. Reads
/// only what ships with GitX.
pub(crate) fn slip(origin: &str, name: &str) -> Option<(String, String)> {
    let names: Vec<_> = feeds::popular()
        .filter(|(_, from, _)| from == origin)
        .collect();
    let own = names
        .iter()
        .find(|(other, ..)| other.eq_ignore_ascii_case(name))
        .map(|(_, _, place)| *place);
    close_to(name, own, &names).map(|(other, _, why)| (other, why))
}

pub struct Request {
    pub query: String,
    pub limit: usize,
    pub offline: bool,
    /// only these sources, or every one when empty
    pub origins: Vec<String>,
    /// result numbers to say more about
    pub select: Option<String>,
    pub details: bool,
    pub interactive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ok,
    /// nobody has published this name
    NoSuchName,
    /// it exists, and its author has retired it
    Retired,
    NothingGood,
    /// not in the local index, and not every registry could say
    NotFoundHere,
}

struct Outcome {
    status: Status,
    note: Option<String>,
    found: Vec<Pick>,
    /// too far off to be an answer, kept apart so nobody takes the first one
    near: Vec<Found>,
}

/// A result and what is worth saying about it.
struct Pick {
    found: Found,
    why: Vec<String>,
    lookalike_of: Option<String>,
    guess: bool,
}

impl Pick {
    fn new(found: Found, why: impl Into<String>) -> Self {
        Self {
            found,
            why: vec![why.into()],
            lookalike_of: None,
            guess: false,
        }
    }
}

struct Finder {
    store: Store,
    paths: CachePaths,
    request: Request,
    not_checked: BTreeMap<String, String>,
}

pub fn search(request: Request) -> Result<String> {
    let rules = Rules::load()?;
    let paths = CachePaths::discover()?;
    paths.ensure_base_dirs()?;
    let mut store = Store::open(&paths)?;
    feeds::seed(&mut store)?;
    let mut not_checked = BTreeMap::new();
    if request.offline {
        for origin in ["npm", "pypi", "cargo", "github"] {
            not_checked.insert(
                origin.to_string(),
                "offline, only what is saved here".to_string(),
            );
        }
    } else {
        let index = index_address(&rules);
        not_checked.extend(feeds::refresh(&mut store, index.as_deref())?);
    }
    let question = question::ask(&request.query);
    let mut finder = Finder {
        store,
        paths,
        request,
        not_checked,
    };
    if let Kind::Name(name) = &question.kind
        && let Ok(tool) = tool::npm_name(name)
        && let Some((pattern, source)) = rules.bound_source(&tool)?
    {
        return private_name(&question, &pattern, &source.url);
    }
    let outcome = match &question.kind {
        Kind::Name(name) => {
            // Homebrew's `python@3.12` is a name, not a version of `python`
            let whole = question
                .text
                .strip_prefix("brew:")
                .unwrap_or(&question.text);
            let versioned = whole.contains('@') && !finder.store.named(whole)?.is_empty();
            finder.by_name(if versioned { whole } else { name }, &question)?
        }
        Kind::Author(author) => finder.by_author(author)?,
        Kind::Need => finder.by_need(&question)?,
    };
    show::show(&question, &finder, outcome)
}

/// `gitx refresh-lists`, which a search starts and does not wait for.
pub fn refresh_lists() -> Result<()> {
    let paths = CachePaths::discover()?;
    let index = index_address(&Rules::load()?);
    feeds::refresh_now(&mut Store::open(&paths)?, index.as_deref())
}

fn index_address(rules: &Rules) -> Option<String> {
    std::env::var("GITX_INDEX")
        .ok()
        .filter(|address| !address.is_empty())
        .or_else(|| {
            let shared = tool::shared_cache(rules)?;
            Some(format!(
                "{}/-/gitx/index.jsonl.gz",
                shared.trim_end_matches('/')
            ))
        })
}

fn private_name(question: &Question, pattern: &str, url: &str) -> Result<String> {
    let note = format!("{pattern} only comes from {url}, so no public source was asked");
    let document = json!({
        "schema": "gitx.search/1", "query": question.text, "status": "private",
        "note": note, "results": [], "not_checked": [],
    });
    answer(&document, || note.clone())
}

impl Finder {
    fn wants(&self, origin: &str) -> bool {
        self.request.origins.is_empty() || self.request.origins.iter().any(|one| one == origin)
    }

    /// Ask live sources, keep what they said and note who stayed silent.
    fn live(
        &mut self,
        asks: Vec<(Live, String)>,
        patience: std::time::Duration,
    ) -> Result<Vec<Answer>> {
        if self.request.offline {
            return Ok(Vec::new());
        }
        let asks = asks
            .into_iter()
            .filter(|(source, _)| self.wants(source.origin()))
            .collect();
        let mut answers = live::ask(&self.paths, asks, patience);
        for answer in &mut answers {
            match &answer.found {
                Ok(entries) => self.store.remember(entries)?,
                Err(reason) => {
                    self.not_checked
                        .insert(answer.source.origin().to_string(), reason.clone());
                }
            }
        }
        Ok(answers)
    }

    fn need(&mut self, question: &Question, least: f64, live: bool) -> Result<Vec<Found>> {
        if live {
            let plain: Vec<&str> = question
                .words
                .iter()
                .map(|word| word.text.as_str())
                .collect();
            let plain = plain.join(" ");
            let mut asks = vec![
                (Live::Npm, plain.clone()),
                (Live::Cargo, plain.clone()),
                (
                    Live::Github,
                    format!("{plain} in:name,description,topics stars:>=20"),
                ),
            ];
            // it lists every package of a module, so only when it was named
            if self.request.origins.iter().any(|origin| origin == "go") {
                asks.push((Live::Go, plain));
            }
            // the answers join the index, and are ranked with everything else
            self.live(asks, live::EXTRA_PATIENCE)?;
        }
        let mut entries = Vec::new();
        for origin in ORIGINS {
            if self.wants(origin) {
                entries.extend(self.store.matching(origin, &question.words, CANDIDATES)?);
            }
        }
        let weights = self.store.weights(&question.words)?;
        Ok(rank(entries, &question.words, &weights, least))
    }

    fn by_need(&mut self, question: &Question) -> Result<Outcome> {
        let mut picks = Vec::new();
        for name in &question.instead {
            if let Some(entry) = self.best_named(name, None)? {
                picks.push(Pick::new(
                    alone(entry),
                    "a known alternative to the command you named",
                ));
            }
        }
        let mut found = self.need(question, GOOD_ENOUGH, true)?;
        let near = if found.iter().any(fits) {
            Vec::new()
        } else {
            std::mem::take(&mut found)
        };
        for found in found {
            if !picks.iter().any(|pick| same(&pick.found, &found)) {
                let why = format!("matches {}", quoted(&found.matched));
                picks.push(Pick::new(found, why));
            }
        }
        if picks.is_empty() {
            return Ok(Outcome {
                status: Status::NothingGood,
                note: Some(
                    if self.request.offline {
                        "Nothing in the list saved here matched enough of that, and the list is not complete. Leave out --offline to ask every source"
                    } else {
                        "Nothing matched enough of that. Fewer or more common words may find more"
                    }
                    .to_string(),
                ),
                found: picks,
                near,
            });
        }
        Ok(Outcome {
            status: Status::Ok,
            note: None,
            found: picks,
            near: Vec::new(),
        })
    }

    fn best_named(&self, name: &str, home: Option<&str>) -> Result<Option<Entry>> {
        let mut named = self.store.named(name)?;
        named.retain(|entry| self.wants(&entry.origin));
        named.sort_by_key(|entry| {
            let exact = entry.name.eq_ignore_ascii_case(name);
            (
                !exact,
                home.is_some_and(|home| entry.origin != home),
                place(entry),
            )
        });
        Ok(named.into_iter().next())
    }

    fn by_name(&mut self, name: &str, question: &Question) -> Result<Outcome> {
        if let Some(origin) = &question.origin {
            self.request.origins = vec![origin.clone()];
        }
        let mut asks = vec![
            (Live::Exact("npm"), name.to_string()),
            (Live::Exact("pypi"), name.to_string()),
            (Live::Exact("cargo"), name.to_string()),
            (Live::Npm, name.to_string()),
        ];
        // it finds a repository for any word, so only when it was named
        if self.request.origins.iter().any(|origin| origin == "github") {
            asks.push((Live::Github, format!("{name} in:name")));
        }
        let answers = self.live(asks, live::PATIENCE)?;
        // one registry that stayed silent may be the one that has it
        let mut exact = answers
            .iter()
            .filter(|answer| answer.source.knows_every_name())
            .peekable();
        let asked = exact.peek().is_some() && exact.all(|answer| answer.found.is_ok());
        let mut named = self.store.named(name)?;
        named.retain(|entry| self.wants(&entry.origin));
        named.sort_by_key(|entry| {
            let known = place(entry) <= WELL_KNOWN;
            let class = if entry.name.eq_ignore_ascii_case(name) {
                if known { 0 } else { 2 }
            } else if entry.calls_itself(name) {
                // `rg` should find ripgrep before an unknown package called rg
                if known { 1 } else { 3 }
            } else {
                4
            };
            (class, place(entry))
        });
        let own_place = named
            .iter()
            .filter(|entry| entry.name.eq_ignore_ascii_case(name) || entry.calls_itself(name))
            .map(place)
            .min()
            .filter(|place| *place != u32::MAX);
        let mut well_known = self.store.well_known(WELL_KNOWN)?;
        well_known.extend(feeds::popular());
        let listed = well_known
            .iter()
            .filter(|(other, ..)| other.eq_ignore_ascii_case(name));
        let own_place = own_place
            .into_iter()
            .chain(
                listed
                    .map(|(_, _, place)| *place)
                    .filter(|place| *place > 0),
            )
            .min();
        well_known.retain(|(_, origin, _)| self.wants(origin));
        let close = close_to(name, own_place, &well_known);

        let mut picks: Vec<Pick> = Vec::new();
        if let Some((other, origin, why)) = &close {
            let entry = self
                .store
                .named(other)?
                .into_iter()
                .find(|entry| entry.origin == *origin && entry.name.eq_ignore_ascii_case(other))
                .unwrap_or_else(|| Entry {
                    origin: origin.clone(),
                    name: other.clone(),
                    ..Entry::default()
                });
            let mut pick = Pick::new(alone(entry), format!("{why} from what you typed"));
            pick.guess = true;
            picks.push(pick);
        }
        let retired = self.retired(name, &named);
        let found = group(named);
        let exists = !found.is_empty();
        for found in found {
            let whole = found.entry.name.eq_ignore_ascii_case(name);
            let mut pick = Pick::new(
                found,
                if whole {
                    "the exact name"
                } else {
                    "a command or other name of it"
                },
            );
            if whole {
                pick.lookalike_of = close.as_ref().map(|(other, ..)| other.clone());
            }
            picks.push(pick);
        }
        for tool in tool::find_installed(name)? {
            let Some((origin, package)) = tool.tool.split_once(':') else {
                continue;
            };
            let entry = Entry {
                origin: origin.to_string(),
                name: package.to_string(),
                ..Entry::default()
            };
            let here = Pick::new(alone(entry), "you have it installed");
            if !picks.iter().any(|pick| same(&pick.found, &here.found)) {
                picks.push(here);
            }
        }
        let home = picks
            .first()
            .map_or_else(|| "npm".to_string(), |pick| pick.found.entry.origin.clone());
        let mut instead: Vec<String> = Vec::new();
        if let Some((_, others)) = &retired {
            instead.extend(others.iter().cloned());
        }
        for other in &instead {
            if let Some(entry) = self.best_named(other, Some(&home))?
                && !picks
                    .iter()
                    .any(|pick| same(&pick.found, &alone(entry.clone())))
            {
                picks.push(Pick::new(
                    alone(entry),
                    format!("what people moved to from {name}"),
                ));
            }
        }
        if let Some((reason, _)) = retired {
            return Ok(Outcome {
                status: Status::Retired,
                note: Some(format!("{name} is retired: {reason}")),
                found: picks,
                near: Vec::new(),
            });
        }
        let enough = if exists { 0.75 } else { 0.5 };
        for found in self.need(question, enough, false)? {
            if !picks.iter().any(|pick| same(&pick.found, &found)) {
                let why = format!("matches {}", quoted(&found.matched));
                let mut pick = Pick::new(found, why);
                pick.guess = !exists;
                picks.push(pick);
            }
        }
        let (status, note) = if exists {
            (Status::Ok, None)
        } else {
            let more = if picks.is_empty() {
                ""
            } else {
                ". What follows only comes close to that name"
            };
            if asked {
                let note = format!("No source has a tool called {name}{more}");
                (Status::NoSuchName, Some(note))
            } else {
                let why = if self.request.offline {
                    "That list is not complete, so offline GitX cannot tell whether it exists. Leave out --offline to find out"
                } else {
                    "Not every source answered, so GitX cannot tell whether it exists"
                };
                let note = format!("{name} is not in the list saved here. {why}{more}");
                (Status::NotFoundHere, Some(note))
            }
        };
        Ok(Outcome {
            status,
            note,
            found: picks,
            near: Vec::new(),
        })
    }

    /// Why a name is retired, and what took its place.
    fn retired(&self, name: &str, named: &[Entry]) -> Option<(String, Vec<String>)> {
        let lower = name.to_lowercase();
        if let Some(fact) = known().retired(&lower) {
            let instead = fact.instead.iter().map(ToString::to_string).collect();
            return Some((fact.why.to_string(), instead));
        }
        // the best known package with that name decides, not any of them
        let main = named
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))?;
        let reason = main.retired.clone()?;
        Some((reason, main.instead.clone()))
    }
}

fn fits(found: &Found) -> bool {
    // elsewhere no known place says nothing about how many use it. On GitHub
    // it is one repository among all of them
    let used = found.all().any(|entry| {
        entry
            .place
            .or(entry.band)
            .map_or(entry.origin != "github", |place| place < LITTLE_USED)
    });
    found.covers >= if used { FITS } else { LITTLE_USED_FITS }
}

fn alone(entry: Entry) -> Found {
    Found {
        entry,
        matched: Vec::new(),
        covers: 0.0,
        also: Vec::new(),
    }
}

fn same(left: &Found, right: &Found) -> bool {
    left.entry.tool().eq_ignore_ascii_case(&right.entry.tool())
        || group(left.all().chain(right.all()).cloned()).len() == 1
}

fn quoted(words: &[String]) -> String {
    let words: Vec<String> = words.iter().map(|word| format!("\"{word}\"")).collect();
    words.join(", ")
}

/// The source GitX can start it from, before ones it only knows about.
fn best_tool(found: &Found) -> &Entry {
    let order = |entry: &&Entry| {
        ["npm", "pypi", "cargo", "go", "release", "brew", "github"]
            .iter()
            .position(|origin| *origin == entry.origin)
    };
    std::iter::once(&found.entry)
        .chain(&found.also)
        .min_by_key(order)
        .unwrap_or(&found.entry)
}
