//! How well a tool answers the question comes first. How many people use it,
//! by its place within its own source and never by stars, can lift a tool
//! that already matches and nothing else.

use std::collections::{BTreeSet, HashMap};

use super::{
    entry::{Entry, plain},
    question::{Word, stem},
};

// measured on tools/bench/search, where results barely move around these
const OTHER_FORM: f64 = 0.6;
const LENGTH: f64 = 0.45;
const NOT_A_COMMAND: f64 = 0.7;
const USE: f64 = 0.8;
/// what is left of the score when its author retired it everywhere
const RETIRED: f64 = 0.3;
/// how many different words a usual project says about itself
const USUAL_LENGTH: f64 = 9.7;

#[derive(Debug, Clone)]
pub struct Found {
    pub entry: Entry,
    pub matched: Vec<String>,
    /// how much of the question it answers, from 0 to 1
    pub covers: f64,
    pub also: Vec<Entry>,
}

impl Found {
    pub fn all(&self) -> impl Iterator<Item = &Entry> + Clone {
        std::iter::once(&self.entry).chain(&self.also)
    }
}

/// Everything a project says about itself, over all the sources it is on.
struct Said {
    names: BTreeSet<String>,
    keywords: BTreeSet<String>,
    summary: BTreeSet<String>,
    joined: String,
}

impl Said {
    fn by(found: &Found) -> Self {
        let mut said = Self {
            names: BTreeSet::new(),
            keywords: BTreeSet::new(),
            summary: BTreeSet::new(),
            joined: plain(found.entry.short_name()),
        };
        for entry in found.all() {
            said.names.extend(stems(&entry.name));
            for name in entry.aliases.iter().chain(&entry.commands) {
                said.names.extend(stems(name));
            }
            for keyword in &entry.keywords {
                said.keywords.extend(stems(keyword));
            }
            said.summary.extend(stems(&entry.summary));
        }
        said
    }

    fn has(&self, form: &String) -> f64 {
        if self.summary.contains(form) || self.names.contains(form) {
            1.0
        } else if self.keywords.contains(form) {
            0.8
        } else {
            0.0
        }
    }

    /// Long descriptions match more by luck.
    #[allow(clippy::cast_precision_loss)]
    fn shortness(&self) -> f64 {
        let length = self.summary.len() as f64 + 0.3 * self.keywords.len() as f64;
        1.0 / (1.0 - LENGTH + LENGTH * length.max(4.0) / USUAL_LENGTH)
    }
}

fn stems(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(stem)
}

/// How much of the question a project answers, from 0 to 1.
fn relevance(
    found: &Found,
    said: &Said,
    words: &[Word],
    weights: &HashMap<String, f64>,
) -> (f64, Vec<String>) {
    let (mut got, mut possible) = (0.0, 0.0);
    let mut matched = Vec::new();
    for word in words {
        let weight = weights.get(&word.stem).copied().unwrap_or(1.0);
        possible += weight;
        let mut share = said.has(&word.stem);
        for other in &word.others {
            share = share.max(OTHER_FORM * said.has(other));
        }
        let speaks = language_of(&word.text);
        if found
            .all()
            .any(|entry| speaks.contains(&entry.origin.as_str()))
        {
            share = share.max(0.8);
        }
        if word.stem.len() >= 4 && said.joined.contains(&word.stem) {
            share = share.max(0.8);
        }
        if share > 0.0 {
            got += weight * share;
            matched.push(word.text.clone());
        }
    }
    (if possible > 0.0 { got / possible } else { 0.0 }, matched)
}

/// `python` in a question is answered by being on PyPI at all.
fn language_of(word: &str) -> &'static [&'static str] {
    match word {
        "python" | "pypi" | "pip" => &["pypi"],
        "javascript" | "js" | "node" | "nodejs" | "npm" | "typescript" => &["npm"],
        "rust" | "cargo" | "crate" => &["cargo"],
        "go" | "golang" => &["go"],
        _ => &[],
    }
}

/// Whether it says it is something to start, not only a library.
fn is_command(entry: &Entry) -> bool {
    entry.origin == "release"
        || !entry.commands.is_empty()
        || entry.keywords.iter().any(|keyword| {
            matches!(
                keyword.to_lowercase().as_str(),
                "cli" | "cli-app" | "command-line" | "command line" | "command-line-utilities"
            )
        })
}

/// 1 for the most used package of a source, near 0 for the least known one.
fn use_share(entry: &Entry) -> f64 {
    let most: f64 = match entry.origin.as_str() {
        "npm" => 57_000.0,
        "pypi" => 15_000.0,
        "cargo" => 14_000.0,
        "brew" => 9_000.0,
        _ => return 0.0,
    };
    entry.place.or(entry.band).map_or(0.0, |place| {
        (1.0 - f64::from(place.max(1)).ln() / most.ln()).max(0.0)
    })
}

/// The projects that answer at least `least` of the question, best first.
pub fn rank(
    entries: Vec<Entry>,
    words: &[Word],
    weights: &HashMap<String, f64>,
    least: f64,
) -> Vec<Found> {
    let mut found: Vec<(f64, Found)> = group(entries.into_iter().filter(|entry| !is_list(entry)))
        .into_iter()
        .filter_map(|mut found| {
            let said = Said::by(&found);
            let (relevance, matched) = relevance(&found, &said, words, weights);
            if relevance < least {
                return None;
            }
            let runs = if found.all().any(is_command) {
                1.0
            } else {
                NOT_A_COMMAND
            };
            let used = found.all().map(use_share).fold(0.0, f64::max);
            let short = 0.6 + 0.4 * said.shortness().min(1.4);
            found.matched = matched;
            found.covers = relevance;
            let alive = if found.all().all(|entry| entry.retired.is_some()) {
                RETIRED
            } else {
                1.0
            };
            Some((relevance * short * runs * alive * (1.0 + USE * used), found))
        })
        .collect();
    found.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then_with(|| left.1.entry.tool().cmp(&right.1.entry.tool()))
    });
    found.into_iter().map(|(_, found)| found).collect()
}

pub fn place(entry: &Entry) -> u32 {
    entry.place.or(entry.band).unwrap_or(u32::MAX)
}

/// Put the same project from several sources in one result.
pub fn group(entries: impl IntoIterator<Item = Entry>) -> Vec<Found> {
    let mut grouped: Vec<Found> = Vec::new();
    let mut by_tool: HashMap<String, usize> = HashMap::new();
    let mut by_repository: HashMap<String, Vec<usize>> = HashMap::new();
    for next in entries {
        let own: Vec<String> = std::iter::once(next.tool())
            .chain(next.same.iter().cloned())
            .map(|tool| tool.to_lowercase())
            .collect();
        let link = Some(next.repository.trim_end_matches('/').to_lowercase())
            .filter(|link| !super::feeds::owner(link).is_empty());
        let beside = |at: &&usize| grouped[**at].all().all(|entry| entry.origin != next.origin);
        let at = own
            .iter()
            .find_map(|tool| by_tool.get(tool))
            .or_else(|| by_repository.get(link.as_ref()?)?.iter().find(beside))
            .copied()
            .unwrap_or(grouped.len());
        for tool in own {
            by_tool.entry(tool).or_insert(at);
        }
        if let Some(link) = link {
            let places = by_repository.entry(link).or_default();
            if !places.contains(&at) {
                places.push(at);
            }
        }
        match grouped.get_mut(at) {
            Some(kept) if kept.all().any(|entry| entry.tool() == next.tool()) => {}
            Some(kept) => kept.also.push(next),
            None => grouped.push(Found {
                entry: next,
                matched: Vec::new(),
                covers: 0.0,
                also: Vec::new(),
            }),
        }
    }
    grouped
}

fn is_list(entry: &Entry) -> bool {
    entry.origin == "github" && entry.short_name().to_lowercase().starts_with("awesome")
}

/// Single letters swapped, added, dropped or changed, up to `most`.
fn distance(left: &str, right: &str, most: usize) -> Option<usize> {
    let (left, right): (Vec<char>, Vec<char>) = (left.chars().collect(), right.chars().collect());
    if left.len().abs_diff(right.len()) > most {
        return None;
    }
    let mut before: Vec<usize> = Vec::new();
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for i in 1..=left.len() {
        let mut next = vec![i; right.len() + 1];
        for j in 1..=right.len() {
            let changed = usize::from(left[i - 1] != right[j - 1]);
            next[j] = (row[j] + 1).min(next[j - 1] + 1).min(row[j - 1] + changed);
            if i > 1 && j > 1 && left[i - 1] == right[j - 2] && left[i - 2] == right[j - 1] {
                next[j] = next[j].min(before[j - 2] + 1);
            }
        }
        before = std::mem::replace(&mut row, next);
        if row.iter().min().is_some_and(|least| *least > most) {
            return None;
        }
    }
    row.last().copied().filter(|distance| *distance <= most)
}

fn unmasked(name: &str) -> String {
    let swapped: String = name
        .to_lowercase()
        .chars()
        .map(|character| match character {
            '0' => 'o',
            '1' => 'l',
            '3' => 'e',
            '5' => 's',
            other => other,
        })
        .collect();
    let name = plain(&swapped).replace("rn", "m").replace("vv", "w");
    // everyone has a package called cli, so the owner is part of the name
    match swapped.rsplit_once('/') {
        Some((owner, _)) => format!("{owner}/{name}"),
        None => name,
    }
}

/// A name used this much is meant, however close it is to another.
const OWN_FOLLOWING: u32 = 2_000;

/// The well-known name this one is easily mistaken for, and why.
pub fn close_to(
    name: &str,
    known_place: Option<u32>,
    well_known: &[(String, String, u32)],
) -> Option<(String, String, String)> {
    let lower = name.to_lowercase();
    let bare = unmasked(name);
    let digits = |text: &str| {
        text.trim_end_matches(|c: char| c.is_ascii_digit())
            .to_string()
    };
    let most = match lower.chars().count() {
        0..=3 => return None,
        4..=7 => 1,
        _ => 2,
    };
    well_known
        .iter()
        .filter(|(other, _, _)| !other.eq_ignore_ascii_case(name))
        // a name with many users of its own is not a slip
        .filter(|(_, _, place)| {
            known_place.is_none_or(|own| own > OWN_FOLLOWING && own / 20 > *place)
        })
        .filter_map(|(other, origin, place)| {
            let short = other.to_lowercase();
            let other_bare = unmasked(other);
            if bare == other_bare {
                return Some((
                    2,
                    *place,
                    other,
                    origin,
                    "the same name written differently",
                ));
            }
            if digits(&bare) == digits(&other_bare) {
                return Some((
                    2,
                    *place,
                    other,
                    origin,
                    "the same name with another number",
                ));
            }
            distance(&lower, &short, most).map(|far| {
                let why = if far == 1 {
                    "one letter away"
                } else {
                    "two letters away"
                };
                (far * 2, *place, other, origin, why)
            })
        })
        // of two that are as close, the one more people use was meant
        .min_by_key(|(far, place, ..)| (*far, *place))
        .map(|(_, _, other, origin, why)| (other.clone(), origin.clone(), why.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn use_lifts_a_match_but_never_replaces_one() {
        let entry = |name: &str, summary: &str, place| Entry {
            origin: "npm".into(),
            name: name.into(),
            summary: summary.into(),
            place,
            ..Entry::default()
        };
        let words = crate::find::question::ask("shrink png pictures").words;
        let names: Vec<String> = rank(
            vec![
                entry("famous", "a web framework", Some(1)),
                entry("unknown", "shrink png pictures", None),
                entry("liked", "shrink png pictures", Some(500)),
            ],
            &words,
            &HashMap::new(),
            0.5,
        )
        .into_iter()
        .map(|found| found.entry.name)
        .collect();
        assert_eq!(names, ["liked", "unknown"]);
    }

    #[test]
    fn close_names_are_noticed_and_known_ones_left_alone() {
        let known = [
            ("is-odd", 900),
            ("lodash", 5),
            ("webpack", 40),
            ("jquery", 60),
            ("pack", 70),
            ("1password/cli", 80),
        ]
        .map(|(name, place)| (name.to_string(), "npm".to_string(), place));
        let close = |name, place| close_to(name, place, &known).map(|(name, ..)| name);
        assert_eq!(close("is-0dd", None).as_deref(), Some("is-odd"));
        assert_eq!(close("lodahs", None).as_deref(), Some("lodash"));
        assert_eq!(close("jquery.js", None).as_deref(), Some("jquery"));
        assert_eq!(close("webpackk", Some(90_000)).as_deref(), Some("webpack"));
        assert_eq!(close("lodahs", Some(80)), None);
        assert_eq!(close("vite", None), None);
        assert_eq!(close("@angular/cli", Some(400)), None);
    }
}
