//! When npm is asked for a list again, and what people get while it is slow or
//! does not answer.

use std::{
    sync::{Arc, PoisonError},
    time::{Duration, Instant},
};

use rusqlite::OptionalExtension;
use serde_json::Value;

use super::{
    db::{Db, failed},
    origin::{List, Origin, unreachable},
};
use crate::{
    contract::{Stop, StopCode},
    error::Result,
    time,
    tool::home,
};

/// How long a list is trusted when npm's change feed is not being followed.
const LIST_FRESH: u64 = 5 * 60;
/// And when it is, in case a change was missed.
const FOLLOWED_FRESH: u64 = 24 * 60 * 60;
/// How long somebody waits for npm when a saved list would do.
const PATIENCE: Duration = Duration::from_secs(3);
/// And how long saved lists are used without asking after npm failed.
const REST: Duration = Duration::from_secs(30);
impl Origin {
    /// Whether the saved list may be used as it is, or `None` without one. A
    /// backup leaves the lists out, so the database alone cannot tell.
    pub(super) fn is_fresh(&self, db: &Db, name: &str) -> Result<Option<bool>> {
        let row: Option<(i64, bool)> = db.read(|db| {
            db.query_row(
                "SELECT checked, stale FROM upstream WHERE name = ?1",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
        })?;
        if !self.has_list(name) {
            return Ok(None);
        }
        let limit = if self.followed.load(std::sync::atomic::Ordering::Relaxed) {
            FOLLOWED_FRESH
        } else {
            LIST_FRESH
        };
        Ok(row.map(|(checked, stale)| {
            !stale && time::unix_now().saturating_sub(checked.unsigned_abs()) < limit
        }))
    }

    pub(super) fn has_list(&self, name: &str) -> bool {
        ["full", "short"]
            .iter()
            .all(|kind| self.list_path(name, kind).exists())
    }

    fn is_resting(&self) -> bool {
        self.resting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|since| since.elapsed() < REST)
    }

    /// Remember how asking npm went, for the status page and the next one.
    fn note(&self, failure: Option<String>) {
        *self.resting.lock().unwrap_or_else(PoisonError::into_inner) =
            failure.is_some().then(Instant::now);
        *self.failure.lock().unwrap_or_else(PoisonError::into_inner) =
            failure.map(|why| format!("{}: {why}", time::rfc3339(time::unix_now())));
    }

    /// Ask npm for a list unless somebody just did. False when npm has no
    /// such name.
    async fn renew(&self, db: &Db, name: &str, saved: bool) -> Result<bool> {
        let started = Instant::now();
        let flight = self.flight(&format!("list {name}"));
        let mut failed = flight.lock().await;
        // someone else may have asked while this one waited
        if self.is_unknown(name) {
            return Ok(false);
        }
        if self.is_fresh(db, name)? == Some(true) {
            return Ok(true);
        }
        if failed.is_some_and(|at| at > started) || (saved && self.is_resting()) {
            return Err(Stop::new(
                StopCode::SourceUnreachable,
                format!("{} did not answer a moment ago", self.url),
            )
            .into());
        }
        let done = self.refresh(db, name).await;
        self.note(done.as_ref().err().map(ToString::to_string));
        *failed = done.is_err().then(Instant::now);
        done
    }

    /// Every version of a package, or `None` when npm has no such name.
    pub async fn list(
        self: &Arc<Self>,
        db: &Arc<Db>,
        name: &str,
        short: bool,
    ) -> Result<Option<List>> {
        let known = self.is_fresh(db, name)?;
        if known.is_none() && self.is_unknown(name) {
            return Ok(None);
        }
        let mut stale = false;
        if known.is_none() {
            if !self.renew(db, name, false).await? {
                self.set_unknown(name);
                return Ok(None);
            }
        } else if known == Some(false) {
            stale = self.is_resting() || {
                // it goes on when nobody waits, so a long list on a slow line
                // is there the next time
                let (origin, db, name) = (Arc::clone(self), Arc::clone(db), name.to_string());
                let work = tokio::spawn(async move { origin.renew(&db, &name, true).await });
                match tokio::time::timeout(PATIENCE, work).await {
                    // when npm dropped it, people who have it can still get it
                    Ok(done) => !matches!(done, Ok(Ok(_))),
                    Err(_) => {
                        self.note(Some(format!("{} is slow to answer", self.url)));
                        true
                    }
                }
            };
        }
        let path = self.list_path(name, if short { "short" } else { "full" });
        let body = tokio::fs::read(&path)
            .await
            .map_err(home::io(&path, "reading"))?;
        let tag = format!("\"{}\"", &crate::tool::digest_of(&body)[..32]);
        Ok(Some(List { body, tag, stale }))
    }

    /// Whether npm has packages in this scope, which ours would stand in front
    /// of. Its search leaves many out, so this asks for the owner.
    pub async fn has_scope(&self, scope: &str) -> Result<bool> {
        let _turn = self.turns.acquire().await;
        let owner = scope.trim_start_matches('@');
        let answer = self
            .http
            .get(format!("{}/-/org/{owner}/package", self.url))
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|error| unreachable(&self.url, &error))?;
        let status = answer.status();
        let said: Value = answer
            .json()
            .await
            .map_err(|error| unreachable(&self.url, &error))?;
        // plenty of people have an account there and nothing under its name
        if let Some(packages) = said.as_object().filter(|_| status.is_success()) {
            let start = format!("{scope}/");
            return Ok(packages.keys().any(|name| name.starts_with(&start)));
        }
        // a mirror without this address says 404 as well
        if status == reqwest::StatusCode::NOT_FOUND && said["error"] == "Scope not found" {
            return Ok(false);
        }
        Err(Stop::new(
            StopCode::SourceUnreachable,
            format!("{} cannot say who has {scope}", self.url),
        )
        .into())
    }

    /// Lists hold our own address, so they are read again when it changes.
    pub fn moved(&self, db: &Db) -> Result<()> {
        db.write(|write| {
            let changed = write
                .execute(
                    "INSERT INTO setting VALUES('lists-for', ?1)
                     ON CONFLICT(name) DO UPDATE SET value = excluded.value WHERE value <> excluded.value",
                    [&self.ours],
                )
                .map_err(failed)?;
            if changed > 0 {
                write
                    .execute("UPDATE upstream SET stale = 1, tag = NULL", [])
                    .map_err(failed)?;
            }
            Ok(())
        })
    }

    /// The last time npm did not answer, until it answers again.
    pub fn last_failure(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
