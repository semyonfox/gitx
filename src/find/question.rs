//! What was asked: a name, a need or an author.

use std::collections::BTreeSet;

use super::known::known;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Name(String),
    Author(String),
    Need,
}

#[derive(Debug, Clone)]
pub struct Question {
    pub text: String,
    pub kind: Kind,
    pub words: Vec<Word>,
    /// tools known to do the job of a command that was mentioned
    pub instead: Vec<String>,
    /// the source a prefix such as `npm:` asked for
    pub origin: Option<String>,
}

/// One idea from the question, in every form it may be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    pub stem: String,
    pub others: Vec<String>,
}

// words that say nothing about which tool is wanted
const EMPTY: &str = "a an the to of for in on at by with without from into and or not no my your our \
    me i we you it its is are be that this which what how do does can could should would want need \
    tool tools utility utilities program programs app apps application software package command \
    commands line something some any all using use used via over per as only just easily quickly \
    simple best good better nice great losing respecting quality latest versions version known";

pub fn ask(input: &str) -> Question {
    let text = input.trim().to_string();
    let lower = text.to_lowercase();
    let (origin, bare) = match text.split_once(':') {
        Some((prefix, rest))
            if super::ORIGINS.contains(&prefix.to_lowercase().as_str()) && !rest.is_empty() =>
        {
            (Some(prefix.to_lowercase()), rest.to_string())
        }
        _ => (None, text.clone()),
    };
    let kind = if let Some(author) = author(&lower) {
        Kind::Author(author)
    } else if !bare.contains(char::is_whitespace) {
        Kind::Name(
            bare.split('@')
                .next()
                .filter(|name| !name.is_empty())
                .map_or_else(
                    || {
                        // a scope starts with the sign that also starts a version
                        let rest = &bare[1..];
                        format!("@{}", rest.split('@').next().unwrap_or(rest))
                    },
                    str::to_string,
                ),
        )
    } else {
        Kind::Need
    };
    let empty: BTreeSet<&str> = EMPTY.split_whitespace().collect();
    let mut words: Vec<Word> = Vec::new();
    for raw in lower
        .split(|character: char| {
            !character.is_alphanumeric() && character != '+' && character != '#'
        })
        .filter(|word| !word.is_empty())
    {
        if kind == Kind::Need && empty.contains(raw) {
            continue;
        }
        let stem = stem(raw);
        if words.iter().any(|word| word.stem == stem) {
            continue;
        }
        words.push(Word {
            text: raw.to_string(),
            others: known()
                .same_as(raw)
                .iter()
                .map(|other| self::stem(other))
                .filter(|other| *other != stem)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            stem,
        });
    }
    let instead = lower
        .split_whitespace()
        .filter(|_| kind == Kind::Need && asks_for_another(&lower))
        .flat_map(|word| known().instead_of(word))
        .map(ToString::to_string)
        .collect();
    Question {
        text,
        kind,
        words,
        instead,
        origin,
    }
}

fn asks_for_another(text: &str) -> bool {
    [
        "replacement",
        "alternative",
        "instead",
        "better",
        "faster",
        "modern",
        "like ",
        "nicer",
    ]
    .iter()
    .any(|word| text.contains(word))
}

fn author(text: &str) -> Option<String> {
    let name = text.strip_prefix("author:").or_else(|| {
        let (before, name) = match text.strip_prefix("by ") {
            Some(name) => ("", name),
            None => text.rsplit_once(" by ")?,
        };
        before
            .split_whitespace()
            .all(|word| {
                [
                    "tools",
                    "tool",
                    "packages",
                    "things",
                    "stuff",
                    "programs",
                    "made",
                    "built",
                    "written",
                    "everything",
                    "all",
                ]
                .contains(&word)
            })
            .then_some(name)
    })?;
    let name = name.trim().trim_start_matches('@');
    (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| name.to_string())
}

/// Enough of Porter's rules to match `formatter`, `formatting` and `format`.
pub fn stem(word: &str) -> String {
    let word = word.to_lowercase();
    if !word.is_ascii() || word.len() < 4 {
        return word;
    }
    let mut text = word.as_str();
    if let Some(rest) = text.strip_suffix("ies").filter(|rest| rest.len() > 2) {
        return format!("{rest}y");
    }
    if let Some(rest) = text
        .strip_suffix('s')
        .filter(|rest| rest.len() > 2 && !rest.ends_with(['s', 'u', 'i']))
    {
        text = rest;
    }
    for suffix in [
        "ization", "ation", "ting", "ing", "ter", "ed", "er", "or", "e",
    ] {
        if let Some(rest) = text.strip_suffix(suffix).filter(|rest| rest.len() > 2) {
            let doubled = rest.len() > 3
                && rest.as_bytes()[rest.len() - 1] == rest.as_bytes()[rest.len() - 2]
                && !rest.ends_with(['l', 's', 'z']);
            return match suffix {
                // `counting` and `formatter` keep the letter they really end in
                "ting" | "ter" if !rest.ends_with('t') => format!("{rest}t"),
                _ if doubled => rest[..rest.len() - 1].to_string(),
                _ => rest.to_string(),
            };
        }
    }
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_of_a_word_share_a_stem() {
        for (left, right) in [
            ("formatter", "format"),
            ("formatting", "formats"),
            ("compress", "compressing"),
            ("dependencies", "dependency"),
            ("files", "file"),
            ("logging", "logger"),
            ("linter", "linting"),
            ("optimize", "optimizer"),
        ] {
            assert_eq!(stem(left), stem(right), "{left} and {right}");
        }
    }

    #[test]
    fn names_needs_and_authors_are_told_apart() {
        assert_eq!(ask("ripgrep").kind, Kind::Name("ripgrep".into()));
        assert_eq!(
            ask("@angular/cli@20").kind,
            Kind::Name("@angular/cli".into())
        );
        assert_eq!(ask("npm:prettier").origin.as_deref(), Some("npm"));
        assert_eq!(ask("tools by sharkdp").kind, Kind::Author("sharkdp".into()));
        assert_eq!(ask("sort lines by length").kind, Kind::Need);
        assert_eq!(ask("a faster find").instead, ["fd"]);
    }
}
