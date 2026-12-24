//! Who may use a name: scopes that npm has too, names that look like others,
//! and the people here who can agree to one.

use axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    App,
    api::{Fail, fail},
    db::failed,
    people::Person,
    store::{self, Event, Package},
};
use crate::{
    contract::{Stop, StopCode},
    error::Result,
};

/// What a release held for its name says first. Letting it out settles the name.
pub const CLOSE: &str = "its name is close to ";

fn no(message: impl Into<String>) -> Fail {
    fail(StatusCode::FORBIDDEN, message)
}

impl App {
    /// The first package in a scope takes the scope from npm for everyone who
    /// installs through here, so a stranger's needs an answer from a person.
    pub async fn may_open(&self, person: &Person, scope: &str) -> std::result::Result<(), Fail> {
        let Some(origin) = self.origin.as_ref().filter(|_| !person.admin) else {
            return Ok(());
        };
        let settled: bool = self.db.read(|db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM scope WHERE name = ?1 AND npm_ok)
                     OR EXISTS(SELECT 1 FROM package WHERE scope = ?1)",
                [scope],
                |row| row.get(0),
            )
        })?;
        if settled {
            return Ok(());
        }
        match origin.has_scope(scope).await {
            Ok(false) => Ok(()),
            Ok(true) => Err(no(format!(
                "npm has packages in {scope} too, so somebody running this registry has to allow it first. Ask at {}/-/report?kind=appeal&package={scope}",
                self.config.url
            ))),
            Err(_) => Err(fail(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "nothing was published, because npm did not say whether it has {scope} too. Try again later"
                ),
            )),
        }
    }

    /// The well known or older name this one could be mistaken for. `None`
    /// once a person agreed to it.
    fn close_name(
        &self,
        db: &Connection,
        name: &str,
        against_all: bool,
    ) -> rusqlite::Result<Option<String>> {
        if self.config.private {
            return Ok(None);
        }
        let row: Option<(bool, i64)> = db
            .query_row(
                "SELECT name_ok, created FROM package WHERE name = ?1",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if row.is_some_and(|(agreed, _)| agreed) {
            return Ok(None);
        }
        // otherwise a newer lookalike could hold back the one it copies
        let before = row
            .filter(|_| !against_all)
            .map_or(i64::MAX, |(_, created)| created);
        let (scope, bare) = name.split_once('/').unwrap_or(("", name));
        // nearly every short name is one letter from another
        if bare.chars().count() < 5 {
            return Ok(None);
        }
        let others: Vec<String> = db
            .prepare_cached(
                "SELECT name FROM package WHERE private = 0 AND scope <> ?1 AND created < ?2
                 AND EXISTS(SELECT 1 FROM version WHERE package = name AND state <> 'held')",
            )?
            .query_map(params![scope, before], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut known: Vec<_> = self
            .known_names
            .iter()
            .filter(|(other, ..)| {
                other
                    .split_once('/')
                    .is_none_or(|(theirs, _)| theirs != scope)
            })
            .cloned()
            .collect();
        known.extend(others.into_iter().map(|name| (name, "gitx".to_string(), 1)));
        Ok(crate::find::close_to(name, None, &known)
            .or_else(|| crate::find::close_to(bare, None, &known))
            .map(|(other, _, why)| format!("{CLOSE}{other}: {why}")))
    }

    /// Why a public release has to wait for its name, or nothing.
    pub fn hold_for_name(&self, db: &Connection, name: &str) -> rusqlite::Result<Option<String>> {
        self.close_name(db, name, false)
    }

    pub fn set_private(
        &self,
        person: &Person,
        package: &Package,
        private: bool,
    ) -> std::result::Result<(), Fail> {
        self.owns(person, &package.scope)?;
        let name = &package.name;
        self.db.write(|write| {
            if !private
                && let Some(why) = self.close_name(write, name, true).map_err(failed)?
            {
                return Err(Stop::new(
                    StopCode::Refused,
                    format!(
                        "{name} stays private, because {why}. Somebody running this registry has to allow the name first. Ask at {}/-/report?kind=appeal&package={name}",
                        self.config.url
                    ),
                )
                .into());
            }
            write
                .execute(
                    "UPDATE package SET private = ?2 WHERE name = ?1",
                    params![name, private],
                )
                .map_err(failed)?;
            store::record(
                write,
                &Event {
                    kind: if private {
                        "made private"
                    } else {
                        "made public"
                    },
                    package: name,
                    version: "",
                    who: &person.name,
                    private,
                    detail: "",
                },
            )
        })?;
        if private {
            // copies were allowed to stay for a day while it was public
            let files = self.db.read(|db| store::releases(db, name))?;
            let files = files
                .iter()
                .map(|release| self.tarball(name, &release.version));
            self.tell_cdn(files.collect(), name);
        }
        Ok(())
    }

    /// Agree to a name: a scope that npm has too, or one that looks like another.
    pub fn allow_name(&self, person: &Person, name: &str) -> std::result::Result<(), Fail> {
        if !person.admin {
            return Err(no("only the people running this registry can do that"));
        }
        let scope = name.split('/').next().unwrap_or(name);
        Ok(self.db.write(|write| {
            let scopes = write
                .execute("UPDATE scope SET npm_ok = 1 WHERE name = ?1", [scope])
                .map_err(failed)?;
            if scopes == 0 {
                return Err(Stop::new(
                    StopCode::NotFound,
                    "there is no such scope here. Write it as @scope or @scope/name",
                )
                .into());
            }
            settle(write, name)?;
            store::record(
                write,
                &Event {
                    kind: "name allowed",
                    package: name,
                    version: "",
                    who: &person.name,
                    private: true,
                    detail: "",
                },
            )
        })?)
    }
}

pub fn settle(db: &Connection, name: &str) -> Result<()> {
    db.execute("UPDATE package SET name_ok = 1 WHERE name = ?1", [name])
        .map(drop)
        .map_err(failed)
}
