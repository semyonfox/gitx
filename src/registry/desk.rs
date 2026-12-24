//! Reports, appeals and the people who answer them.

use axum::http::StatusCode;
use rusqlite::{Row, params};

use super::{
    App,
    api::{Fail, fail},
    db::failed,
    names::{CLOSE, settle},
    people::{Person, random},
    store::{self, Event, State},
};
use crate::{error::Result, time, tool::one_line};

pub const KINDS: [(&str, &str); 5] = [
    ("malware", "It does something harmful"),
    ("security", "It has a security hole"),
    ("name", "It takes someone else's name"),
    ("content", "It has illegal or stolen content"),
    ("other", "Something else"),
];

/// `It does something harmful` for `malware`.
pub fn plain_kind(kind: &str) -> &str {
    KINDS
        .iter()
        .find(|(known, _)| *known == kind)
        .map_or("An appeal", |(_, plain)| plain)
}

#[derive(Debug, Clone)]
pub struct Report {
    pub id: i64,
    pub code: String,
    pub about: Option<i64>,
    pub package: String,
    pub version: String,
    pub kind: String,
    pub body: String,
    pub contact: String,
    pub created: u64,
    pub answer: Option<String>,
    pub outcome: Option<String>,
    pub answered: Option<u64>,
}

const COLUMNS: &str =
    "id, code, about, package, version, kind, body, contact, created, answer, outcome, answered";

fn report(row: &Row<'_>) -> rusqlite::Result<Report> {
    Ok(Report {
        id: row.get(0)?,
        code: row.get(1)?,
        about: row.get(2)?,
        package: row.get(3)?,
        version: row.get(4)?,
        kind: row.get(5)?,
        body: row.get(6)?,
        contact: row.get(7)?,
        created: row.get::<_, i64>(8)?.unsigned_abs(),
        answer: row.get(9)?,
        outcome: row.get(10)?,
        answered: row.get::<_, Option<i64>>(11)?.map(i64::unsigned_abs),
    })
}

pub struct New<'a> {
    pub package: &'a str,
    pub version: &'a str,
    pub kind: &'a str,
    pub body: &'a str,
    pub contact: &'a str,
    pub about: Option<i64>,
}

impl App {
    /// Returns the private code its writer comes back with.
    pub fn file_report(
        &self,
        person: Option<&Person>,
        new: &New<'_>,
    ) -> std::result::Result<String, Fail> {
        let known = new.kind == "appeal" || KINDS.iter().any(|(kind, _)| *kind == new.kind);
        if !known || new.body.trim().len() < 10 {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "say what is wrong in a sentence or two",
            ));
        }
        if new.body.len() > 10_000
            || new.contact.len() > 200
            || new.package.len() > 214
            || new.version.len() > 100
        {
            return Err(fail(StatusCode::BAD_REQUEST, "that is too long"));
        }
        // npm's packages are here too, but a name of ours has to exist for
        // whoever writes. An appeal can come from somebody who is locked out
        if new.kind != "appeal" && !(self.config.private && person.is_none()) {
            self.own(person, new.package)?;
        }
        let code = random("")?[..16].to_string();
        self.db.write(|write| {
            write
                .execute(
                    "INSERT INTO report(code, about, package, version, kind, body, contact, created)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![code, new.about, new.package, new.version, new.kind, new.body.trim(), new.contact.trim(), time::unix_now().cast_signed()],
                )
                .map(drop)
                .map_err(failed)
        })?;
        Ok(code)
    }

    pub fn report_by_code(&self, code: &str) -> Result<Vec<Report>> {
        self.db.read(|db| {
            db.prepare(&format!(
                "SELECT {COLUMNS} FROM report WHERE code = ?1
                    OR about = (SELECT id FROM report WHERE code = ?1) ORDER BY id"
            ))?
            .query_map([code], report)?
            .collect()
        })
    }

    pub fn reports(&self, open: bool) -> Result<Vec<Report>> {
        self.db.read(|db| {
            db.prepare(&format!(
                "SELECT {COLUMNS} FROM report WHERE (answered IS NULL) = ?1 ORDER BY id {} LIMIT 200",
                if open { "" } else { "DESC" }
            ))?
            .query_map([open], report)?
            .collect()
        })
    }

    pub fn answer_report(
        &self,
        person: &Person,
        id: i64,
        outcome: &str,
        answer: &str,
    ) -> std::result::Result<(), Fail> {
        if answer.trim().len() < 10 {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "give the reason, because the person who wrote reads it",
            ));
        }
        let changed = self.db.read(|db| {
            db.execute(
                "UPDATE report SET answer = ?2, outcome = ?3, answered = ?4, answered_by = ?5 WHERE id = ?1 AND answered IS NULL",
                params![id, answer.trim(), one_line(outcome), time::unix_now().cast_signed(), person.name],
            )
        })?;
        if changed == 0 {
            return Err(fail(StatusCode::CONFLICT, "somebody answered this already"));
        }
        Ok(())
    }

    /// Releases waiting for a person.
    pub fn held(&self) -> Result<Vec<(String, String, String)>> {
        self.db.read(|db| {
            db.prepare("SELECT package, version, reason FROM version WHERE state = 'held' ORDER BY published")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect()
        })
    }

    /// What only the people running the registry may do to a release.
    pub fn decide(
        &self,
        person: &Person,
        name: &str,
        version: &str,
        state: State,
        reason: &str,
    ) -> std::result::Result<(), Fail> {
        if !person.admin {
            return Err(fail(
                StatusCode::FORBIDDEN,
                "only the people running this registry can do that",
            ));
        }
        let reason = one_line(reason);
        if reason.len() < 5 && state != State::Normal {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "give a reason. The author and everyone who has it will read it",
            ));
        }
        let (package, release) = self.find_release(name, version)?;
        if state == State::Normal
            && release.state == State::Held
            && release.reason.starts_with(CLOSE)
        {
            self.db.write(|write| settle(write, name))?;
        }
        store::set_state(&self.db, &package, version, state, &reason, &person.name)?;
        self.tell_cdn(vec![self.tarball(name, version)], name);
        Ok(())
    }

    /// The CDN keeps files for a day by itself, which is long for a bad one.
    pub fn tell_cdn(&self, mut addresses: Vec<String>, name: &str) {
        let Some([program, args @ ..]) = self.config.purge.as_deref() else {
            return;
        };
        for form in [
            name.to_string(),
            name.replace('/', "%2f"),
            name.replace('/', "%2F"),
        ] {
            addresses.push(format!("{}/{form}", self.config.url));
        }
        addresses.dedup();
        let child = tokio::process::Command::new(program)
            .args(args)
            .args(addresses)
            .stdin(std::process::Stdio::null())
            .status();
        let name = name.to_string();
        tokio::spawn(async move {
            if !child.await.is_ok_and(|status| status.success()) {
                eprintln!(
                    "the purge program failed for {name}, so a CDN may serve it for up to a day"
                );
            }
        });
    }

    /// Refuse an npm package here, whatever npm says.
    pub fn block(
        &self,
        person: &Person,
        package: &str,
        version: &str,
        reason: Option<&str>,
    ) -> std::result::Result<(), Fail> {
        if !person.admin {
            return Err(fail(
                StatusCode::FORBIDDEN,
                "only the people running this registry can do that",
            ));
        }
        let files: Vec<String> = self.db.read(|db| {
            db.prepare(
                "SELECT path FROM upstream_file WHERE package = ?1 AND ?2 IN ('*', version)",
            )?
            .query_map([package, version], |row| row.get::<_, String>(0))?
            .map(|path| Ok(format!("{}{}", self.config.url, path?)))
            .collect()
        })?;
        let now = time::unix_now().cast_signed();
        self.db.write(|write| {
            match reason {
                Some(reason) => write.execute(
                    "INSERT OR REPLACE INTO blocked VALUES(?1, ?2, ?3, ?4)",
                    params![package, version, one_line(reason), now],
                ),
                None => write.execute(
                    "DELETE FROM blocked WHERE package = ?1 AND version = ?2",
                    [package, version],
                ),
            }
            .map_err(failed)?;
            // the saved list still names it, so read it again
            write
                .execute(
                    "UPDATE upstream SET stale = 1, tag = NULL WHERE name = ?1",
                    [package],
                )
                .map_err(failed)?;
            store::record(
                write,
                &Event {
                    kind: if reason.is_some() {
                        "blocked"
                    } else {
                        "unblocked"
                    },
                    package,
                    version,
                    who: &person.name,
                    private: false,
                    detail: reason.unwrap_or_default(),
                },
            )
        })?;
        self.tell_cdn(files, package);
        Ok(())
    }

    pub fn suspend(
        &self,
        person: &Person,
        account: &str,
        reason: Option<&str>,
    ) -> std::result::Result<(), Fail> {
        if !person.admin || person.name == account {
            return Err(fail(
                StatusCode::FORBIDDEN,
                "only the people running this registry can do that, and not to themselves",
            ));
        }
        let changed = self.db.read(|db| {
            db.execute(
                "UPDATE account SET suspended = ?2 WHERE name = ?1",
                params![account, reason],
            )
        })?;
        if changed == 0 {
            return Err(fail(StatusCode::NOT_FOUND, "there is no such account"));
        }
        Ok(())
    }

    /// Hand a scope to another account after a dispute, or when someone leaves.
    pub fn hand_over(
        &self,
        person: &Person,
        scope: &str,
        to: &str,
        reason: &str,
    ) -> std::result::Result<(), Fail> {
        if !person.admin || reason.trim().len() < 5 {
            return Err(fail(
                StatusCode::FORBIDDEN,
                "only the people running this registry can do that, with a reason",
            ));
        }
        Ok(self.db.write(|write| {
            let to: i64 = write
                .query_row("SELECT id FROM account WHERE name = ?1", [to], |row| row.get(0))
                .map_err(|_| crate::contract::Stop::new(crate::contract::StopCode::NotFound, "there is no such account"))?;
            write.execute("DELETE FROM member WHERE scope = ?1", [scope]).map_err(failed)?;
            write.execute("INSERT INTO member VALUES(?1, ?2, 'owner')", params![scope, to]).map_err(failed)?;
            // jobs the last owner trusted must not outlive them
            write
                .execute("DELETE FROM trusted WHERE package IN (SELECT name FROM package WHERE scope = ?1)", [scope])
                .map_err(failed)?;
            store::record(write, &Event { kind: "handed over", package: scope, version: "", who: &person.name, private: false, detail: reason })
        })?)
    }
}
