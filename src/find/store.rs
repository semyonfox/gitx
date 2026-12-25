//! The local index: one SQLite file built from public lists and safe to
//! delete.

use std::{collections::HashMap, fs, path::PathBuf, time::Duration};

use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};

use super::{
    entry::Entry,
    question::{Word, stem},
};
use crate::{
    cache::CachePaths,
    error::{NodgetError, Result},
    time,
};

pub struct Store {
    db: Connection,
}

/// what a list said until its new version is in
const OLD: &str = "-old";
// a change here starts a new file, and clean-up removes the old one
const FILE: &str = "index-2.sqlite";
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS package(
  id INTEGER PRIMARY KEY, origin TEXT NOT NULL, name TEXT NOT NULL COLLATE NOCASE,
  author TEXT NOT NULL COLLATE NOCASE, owner TEXT NOT NULL COLLATE NOCASE, place INTEGER, feed TEXT NOT NULL, line TEXT NOT NULL,
  UNIQUE(origin, name)) STRICT;
CREATE INDEX IF NOT EXISTS by_name ON package(name);
CREATE INDEX IF NOT EXISTS by_author ON package(author);
CREATE INDEX IF NOT EXISTS by_owner ON package(owner);
CREATE TABLE IF NOT EXISTS alias(name TEXT NOT NULL COLLATE NOCASE, package INTEGER NOT NULL) STRICT;
CREATE INDEX IF NOT EXISTS by_alias ON alias(name);
CREATE INDEX IF NOT EXISTS by_package ON alias(package);
CREATE TABLE IF NOT EXISTS feed(name TEXT PRIMARY KEY, read_at INTEGER NOT NULL, tag TEXT) STRICT;
CREATE VIRTUAL TABLE IF NOT EXISTS words USING fts5(origin, name, commands, keywords, summary, content='', contentless_delete=1);
CREATE VIRTUAL TABLE IF NOT EXISTS vocabulary USING fts5vocab(words, row);
";

fn failed(context: &'static str) -> impl Fn(rusqlite::Error) -> NodgetError {
    move |error| NodgetError::Message(format!("{context}: {error}"))
}

pub fn dir(paths: &CachePaths) -> PathBuf {
    paths.root().join("search")
}

impl Store {
    pub fn open(paths: &CachePaths) -> Result<Self> {
        let dir = dir(paths);
        fs::create_dir_all(&dir).map_err(crate::tool::home::io(&dir, "creating"))?;
        let path = dir.join(FILE);
        match Self::open_at(&path) {
            Ok(store) => Ok(store),
            // it only holds public lists, so a damaged one is made again
            Err(_) => {
                let _ = fs::remove_file(&path);
                Self::open_at(&path)
            }
        }
    }

    fn open_at(path: &std::path::Path) -> Result<Self> {
        let db = Connection::open(path).map_err(failed("opening the search index"))?;
        db.busy_timeout(Duration::from_secs(20))
            .and_then(|()| db.pragma_update(None, "journal_mode", "WAL"))
            .and_then(|()| db.pragma_update(None, "synchronous", "NORMAL"))
            .and_then(|()| db.execute_batch(SCHEMA))
            .map_err(failed("preparing the search index"))?;
        Ok(Self { db })
    }

    /// Seconds since a list was read, and the tag its server gave it.
    pub fn feed(&self, name: &str) -> Result<Option<(u64, Option<String>)>> {
        self.db
            .query_row(
                "SELECT read_at, tag FROM feed WHERE name = ?1",
                [name],
                |row| Ok((row.get::<_, i64>(0)?, row.get(1)?)),
            )
            .optional()
            .map(|found| {
                found.map(|(at, tag)| (time::unix_now().saturating_sub(at.unsigned_abs()), tag))
            })
            .map_err(failed("reading the search index"))
    }

    pub fn touch(&self, feed: &str, tag: Option<&str>) -> Result<()> {
        self.db
            .execute(
                "INSERT INTO feed VALUES(?1, ?2, ?3)
                 ON CONFLICT(name) DO UPDATE SET read_at = excluded.read_at, tag = excluded.tag",
                params![feed, time::unix_now().cast_signed(), tag],
            )
            .map(drop)
            .map_err(failed("updating the search index"))
    }

    /// Swap everything a list said before for what it says now. In small
    /// steps, so a search in another process never waits long for its turn.
    pub fn replace(
        &mut self,
        feed: &str,
        tag: Option<&str>,
        entries: impl Iterator<Item = Entry>,
    ) -> Result<usize> {
        const STEP: usize = 2000;
        let building = failed("building the search index");
        let old = format!("{feed}{OLD}");
        self.change(|write| {
            write.execute("UPDATE package SET feed = ?2 WHERE feed = ?1", [feed, &old])
        })
        .map_err(&building)?;
        let mut entries = entries.peekable();
        let mut count = 0;
        while entries.peek().is_some() {
            count += self
                .change(|write| {
                    let mut done = 0;
                    for entry in entries.by_ref().take(STEP) {
                        put(write, feed, &entry)?;
                        done += 1;
                    }
                    Ok(done)
                })
                .map_err(&building)?;
        }
        self.change(|write| {
            for table in [
                "words WHERE rowid IN (SELECT id FROM package WHERE feed = ?1)",
                "alias WHERE package IN (SELECT id FROM package WHERE feed = ?1)",
                "package WHERE feed = ?1",
            ] {
                write.execute(&format!("DELETE FROM {table}"), [&old])?;
            }
            // one tidy list per word, which every later search reads
            write.execute("INSERT INTO words(words) VALUES('optimize')", [])
        })
        .map_err(&building)?;
        self.touch(feed, tag)?;
        Ok(count)
    }

    /// Keep what a live search found, without losing what a list knew.
    pub fn remember(&mut self, entries: &[Entry]) -> Result<()> {
        self.change(|write| {
            for entry in entries {
                put(write, "seen", entry)?;
            }
            Ok(())
        })
        .map_err(failed("updating the search index"))
    }

    fn change<T>(
        &mut self,
        work: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let write = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let done = work(&write)?;
        write.commit()?;
        Ok(done)
    }

    fn lines(&self, query: &str, values: &[&str]) -> Result<Vec<Entry>> {
        let read = || -> rusqlite::Result<Vec<String>> {
            self.db
                .prepare_cached(query)?
                .query_map(params_from_iter(values), |row| row.get(0))?
                .collect()
        };
        Ok(read()
            .map_err(failed("searching the index"))?
            .iter()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect())
    }

    /// Packages, commands and aliases with exactly this name.
    pub fn named(&self, name: &str) -> Result<Vec<Entry>> {
        self.lines(
            "SELECT line FROM package WHERE id IN (
               SELECT id FROM package WHERE name = ?1
               UNION SELECT package FROM alias WHERE name = ?1)
             ORDER BY place IS NULL, place LIMIT 40",
            &[name],
        )
    }

    pub fn by_author(&self, author: &str) -> Result<Vec<Entry>> {
        self.lines(
            "SELECT line FROM package WHERE author = ?1 OR owner = ?1 ORDER BY place IS NULL, place LIMIT 200",
            &[author],
        )
    }

    /// The best word matches of one source, best first.
    pub fn matching(&self, origin: &str, words: &[Word], limit: usize) -> Result<Vec<Entry>> {
        let terms: Vec<String> = words
            .iter()
            .flat_map(|word| std::iter::once(&word.stem).chain(&word.others))
            .map(|term| format!("\"{}\"", term.replace('"', "")))
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        self.lines(
            &format!(
                "SELECT line FROM package WHERE id IN (
                   SELECT rowid FROM words WHERE words MATCH ?1
                   ORDER BY bm25(words, 0.0, 4.0, 3.0, 2.0, 3.0) LIMIT {limit})"
            ),
            &[&format!("origin:{origin} AND ({})", terms.join(" OR "))],
        )
    }

    /// How much each word narrows things down. Rare words say more.
    pub fn weights(&self, words: &[Word]) -> Result<HashMap<String, f64>> {
        let read = || -> rusqlite::Result<HashMap<String, f64>> {
            let total: i64 = self
                .db
                .query_row("SELECT count(*) FROM package", [], |row| row.get(0))?;
            let mut statement = self
                .db
                .prepare_cached("SELECT doc FROM vocabulary WHERE term = ?1")?;
            words
                .iter()
                .map(|word| {
                    let mut narrows = |forms: &[&String]| -> rusqlite::Result<f64> {
                        let mut seen: i64 = 0;
                        for form in forms {
                            seen += statement
                                .query_row([form], |row| row.get::<_, i64>(0))
                                .optional()?
                                .unwrap_or(0);
                        }
                        #[allow(clippy::cast_precision_loss)]
                        Ok(((total as f64 + 1.0) / (seen.min(total) as f64 + 1.0))
                            .ln()
                            .max(0.3))
                    };
                    let every: Vec<&String> =
                        std::iter::once(&word.stem).chain(&word.others).collect();
                    // a rare word with common forms is not as telling as it looks
                    let weight = narrows(&[&word.stem])?.min(narrows(&every)? + 1.0);
                    Ok((word.stem.clone(), weight))
                })
                .collect()
        };
        read().map_err(failed("reading the search index"))
    }

    /// Names people know well enough for a slip to be worth pointing out.
    pub fn well_known(&self, most: u32) -> Result<Vec<(String, String, u32)>> {
        let read = || -> rusqlite::Result<Vec<_>> {
            self.db
                .prepare_cached(
                    "SELECT name, origin, coalesce(place, 0) FROM package
                     WHERE place <= ?1 OR (place IS NULL AND feed = 'seed')",
                )?
                .query_map([most], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect()
        };
        read().map_err(failed("reading the search index"))
    }
}

fn put(write: &Transaction<'_>, feed: &str, new: &Entry) -> rusqlite::Result<()> {
    let old: Option<(i64, String, String)> = write
        .prepare_cached("SELECT id, feed, line FROM package WHERE origin = ?1 AND name = ?2")?
        .query_row([&new.origin, &new.name], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let mut entry = new.clone();
    let mut kept_by = feed.to_string();
    if let Some((id, old_feed, line)) = old {
        let outdated = old_feed.strip_suffix(OLD) == Some(feed);
        if !outdated && let Ok(old) = serde_json::from_str::<Entry>(&line) {
            entry = joined(old, entry);
        }
        // the longer-lived list keeps it, so a refresh of the other one
        // cannot drop it
        if feed == "seen" || old_feed == "seed" {
            kept_by = old_feed;
        }
        write
            .prepare_cached("DELETE FROM words WHERE rowid = ?1")?
            .execute([id])?;
        write
            .prepare_cached("DELETE FROM alias WHERE package = ?1")?
            .execute([id])?;
        write
            .prepare_cached("DELETE FROM package WHERE id = ?1")?
            .execute([id])?;
    }
    let line = serde_json::to_string(&entry).unwrap_or_default();
    write
        .prepare_cached(
            "INSERT INTO package(origin, name, author, owner, place, feed, line)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            entry.origin,
            entry.name,
            entry.author,
            super::feeds::owner(&entry.repository),
            entry.place,
            kept_by,
            line
        ])?;
    let id = write.last_insert_rowid();
    let stems = |text: &str| {
        text.split(|character: char| !character.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(stem)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let names = format!("{} {}", entry.name, entry.aliases.join(" "));
    write
        .prepare_cached("INSERT INTO words(rowid, origin, name, commands, keywords, summary) VALUES(?1, ?2, ?3, ?4, ?5, ?6)")?
        .execute(params![
            id,
            entry.origin,
            stems(&names),
            stems(&entry.commands.join(" ")),
            stems(&entry.keywords.join(" ")),
            stems(&entry.summary),
        ])?;
    let mut alias = write.prepare_cached("INSERT INTO alias VALUES(?1, ?2)")?;
    if entry.short_name() != entry.name {
        alias.execute(params![entry.short_name(), id])?;
    }
    for name in entry.aliases.iter().chain(&entry.commands) {
        alias.execute(params![name, id])?;
    }
    Ok(())
}

fn joined(old: Entry, new: Entry) -> Entry {
    fn all(old: Vec<String>, new: Vec<String>) -> Vec<String> {
        let mut all = new;
        for word in old {
            if !all.contains(&word) {
                all.push(word);
            }
        }
        all.truncate(40);
        all
    }
    fn first(new: String, old: String) -> String {
        if new.is_empty() { old } else { new }
    }
    Entry {
        // two descriptions find more than one, and the newer is shown
        summary: first(new.summary, old.summary),
        keywords: all(old.keywords, new.keywords),
        commands: all(old.commands, new.commands),
        aliases: all(old.aliases, new.aliases),
        same: all(old.same, new.same),
        instead: all(old.instead, new.instead),
        author: first(new.author, old.author),
        repository: first(new.repository, old.repository),
        updated: first(new.updated, old.updated),
        place: new.place.or(old.place),
        band: new.band.or(old.band),
        retired: new.retired.or(old.retired),
        origin: new.origin,
        name: new.name,
    }
}
