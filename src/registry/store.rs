//! Packages published here, and who may see them.

use std::collections::BTreeMap;

use axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde_json::{Value, json};

use super::{
    App,
    api::{Fail, fail},
    db::{Db, failed},
    lists,
    people::{self, Person},
};
use crate::{
    error::Result,
    pack::Changes,
    signatures::Signature,
    time,
    tool::{one_line, sri_from_digest},
};

#[derive(Debug, Clone)]
pub struct Package {
    pub name: String,
    pub scope: String,
    pub private: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Normal,
    /// waiting for a person to look
    Held,
    /// new installs skip it, exact copies still work
    Withdrawn,
    /// still offered, with a warning
    Discouraged,
    /// refused everywhere, and kept as evidence
    Quarantined,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Held => "held",
            Self::Withdrawn => "withdrawn",
            Self::Discouraged => "discouraged",
            Self::Quarantined => "quarantined",
        }
    }

    fn parse(text: &str) -> Self {
        [Self::Normal, Self::Held, Self::Withdrawn, Self::Discouraged]
            .into_iter()
            .find(|state| state.as_str() == text)
            // an unknown state must never be handed out
            .unwrap_or(Self::Quarantined)
    }

    pub fn listed(self) -> bool {
        matches!(self, Self::Normal | Self::Discouraged)
    }
}

#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    pub manifest: Value,
    pub digest: String,
    pub sha1: String,
    pub size: u64,
    pub signature: Signature,
    pub published: u64,
    pub publisher: String,
    pub how: String,
    pub changes: Changes,
    pub state: State,
    pub reason: String,
}

const COLUMNS: &str = "version, manifest, digest, size, signature, published, publisher, how, changes, state, reason, sha1";

fn release(row: &Row<'_>) -> rusqlite::Result<Release> {
    let json = |index: usize| -> rusqlite::Result<Value> {
        let text: String = row.get(index)?;
        serde_json::from_str(&text).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                index,
                rusqlite::types::Type::Text,
                error.into(),
            )
        })
    };
    let signature = json(4)?;
    Ok(Release {
        version: row.get(0)?,
        manifest: json(1)?,
        digest: row.get(2)?,
        size: row.get::<_, i64>(3)?.unsigned_abs(),
        signature: Signature {
            keyid: signature["keyid"].as_str().unwrap_or_default().to_string(),
            sig: signature["sig"].as_str().unwrap_or_default().to_string(),
        },
        published: row.get::<_, i64>(5)?.unsigned_abs(),
        publisher: row.get(6)?,
        how: row.get(7)?,
        changes: serde_json::from_value(json(8)?).unwrap_or_default(),
        state: State::parse(&row.get::<_, String>(9)?),
        reason: row.get(10)?,
        sha1: row.get(11)?,
    })
}

pub fn package(db: &Connection, name: &str) -> rusqlite::Result<Option<Package>> {
    db.query_row(
        "SELECT name, scope, private FROM package WHERE name = ?1",
        [name],
        |row| {
            Ok(Package {
                name: row.get(0)?,
                scope: row.get(1)?,
                private: row.get(2)?,
            })
        },
    )
    .optional()
}

/// Oldest first.
pub fn releases(db: &Connection, name: &str) -> rusqlite::Result<Vec<Release>> {
    db.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM version WHERE package = ?1 ORDER BY published, rowid"
    ))?
    .query_map([name], release)?
    .collect()
}

/// Where each tag points today. `latest` always names a release people can get.
pub fn tags(db: &Connection, name: &str) -> rusqlite::Result<Vec<(String, String)>> {
    let mut tags: BTreeMap<String, String> = db
        .prepare_cached(
            "SELECT tag, version FROM tag JOIN version USING(package, version)
             WHERE package = ?1 AND state IN ('normal', 'discouraged') ORDER BY asked",
        )?
        .query_map([name], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if !tags.contains_key("latest") {
        let listed: Vec<String> = db
            .prepare_cached(
                "SELECT version FROM version WHERE package = ?1 AND state IN ('normal', 'discouraged')",
            )?
            .query_map([name], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let best = listed
            .into_iter()
            .filter_map(|version| semver::Version::parse(&version).ok())
            // a plain release before a test one, then the newest
            .max_by_key(|version| (version.pre.is_empty(), version.clone()));
        if let Some(best) = best {
            tags.insert("latest".to_string(), best.to_string());
        }
    }
    Ok(tags.into_iter().collect())
}

pub fn set_tag(db: &Connection, name: &str, tag: &str, version: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO tag SELECT ?1, ?2, ?3, coalesce(max(asked), 0) + 1 FROM tag WHERE package = ?1
         ON CONFLICT(package, tag, version) DO UPDATE SET asked = excluded.asked",
        [name, tag, version],
    )
    .map(drop)
}

pub fn members(db: &Connection, scope: &str) -> rusqlite::Result<Vec<(String, String)>> {
    db.prepare_cached(
        "SELECT account.name, role FROM member JOIN account ON account.id = account
         WHERE scope = ?1 ORDER BY role, account.name",
    )?
    .query_map([scope], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

pub fn downloads(db: &Connection, name: &str, version: Option<&str>) -> rusqlite::Result<u64> {
    db.query_row(
        "SELECT coalesce(sum(count), 0) FROM download WHERE package = ?1 AND (?2 IS NULL OR version = ?2)",
        params![name, version],
        |row| row.get::<_, i64>(0),
    )
    .map(i64::unsigned_abs)
}

pub fn count_download(db: &Db, name: &str, version: &str) -> Result<()> {
    db.read(|db| {
        db.prepare_cached(
            "INSERT INTO download VALUES(?1, ?2, ?3, 1)
             ON CONFLICT(package, version, day) DO UPDATE SET count = count + 1",
        )?
        .execute(params![
            name,
            version,
            &time::rfc3339(time::unix_now())[..10]
        ])
    })
    .map(drop)
}

pub struct Event<'a> {
    pub kind: &'a str,
    pub package: &'a str,
    pub version: &'a str,
    pub who: &'a str,
    pub private: bool,
    pub detail: &'a str,
}

pub fn record(write: &Transaction<'_>, event: &Event<'_>) -> Result<()> {
    write
        .execute(
            "INSERT INTO event(at, kind, package, version, who, private, detail)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                time::unix_now().cast_signed(),
                event.kind,
                event.package,
                event.version,
                event.who,
                event.private,
                event.detail
            ],
        )
        .map(drop)
        .map_err(failed)
}

pub fn set_state(
    db: &Db,
    package: &Package,
    version: &str,
    state: State,
    reason: &str,
    who: &str,
) -> Result<()> {
    db.write(|write| {
        let before: String = write
            .query_row(
                "SELECT state FROM version WHERE package = ?1 AND version = ?2",
                [&package.name, version],
                |row| row.get(0),
            )
            .map_err(failed)?;
        write
            .execute(
                "UPDATE version SET state = ?3, reason = ?4, state_at = ?5 WHERE package = ?1 AND version = ?2",
                params![package.name, version, state.as_str(), reason, time::unix_now().cast_signed()],
            )
            .map_err(failed)?;
        record(
            write,
            &Event {
                // nobody outside heard of it while it was held
                kind: if before == State::Held.as_str() && state == State::Normal {
                    "published"
                } else {
                    state.as_str()
                },
                package: &package.name,
                version,
                who,
                private: package.private,
                detail: reason,
            },
        )
    })
}

pub fn missing(name: &str) -> Fail {
    fail(
        StatusCode::NOT_FOUND,
        format!("there is no package called {}", one_line(name)),
    )
}

impl App {
    /// Private packages do not exist for anyone outside the team, and on a
    /// closed registry nothing does without an account.
    pub fn may_see(&self, package: &Package, person: Option<&Person>) -> Result<bool> {
        let person = person.filter(|person| person.reaches(&package.name));
        if !package.private {
            return Ok(!self.config.private || person.is_some());
        }
        match person {
            Some(person) => Ok(people::role(&self.db, &package.scope, person.id)?.is_some()),
            None => Ok(false),
        }
    }

    /// Whether someone may know what is held, and why.
    pub fn decides(&self, scope: &str, person: Option<&Person>) -> Result<bool> {
        match person.filter(|person| person.only_package.is_none()) {
            Some(person) if person.admin => Ok(true),
            Some(person) => {
                Ok(people::role(&self.db, scope, person.id)?.as_deref() == Some("owner"))
            }
            None => Ok(false),
        }
    }

    /// Our own package by this name, if this person may know about it. The
    /// answer for one they may not see is the one for a name nobody has.
    pub fn own(
        &self,
        person: Option<&Person>,
        name: &str,
    ) -> std::result::Result<Option<Package>, Fail> {
        if self.config.private && !person.is_some_and(|person| person.reaches(name)) {
            return Err(fail(
                StatusCode::UNAUTHORIZED,
                "sign in first, with `gitx login`",
            ));
        }
        let (found, ours, shown) = self.db.read(|db| {
            // a scope that lives here is never looked up on npm, so nobody
            // can publish the same name there and be installed instead
            let scope = name.split('/').next().unwrap_or(name);
            let yes = |sql: &str, what: &str| db.query_row(sql, [what], |row| row.get(0));
            Ok((
                package(db, name)?,
                yes(
                    "SELECT EXISTS(SELECT 1 FROM package WHERE scope = ?1)",
                    scope,
                )?,
                yes(
                    "SELECT EXISTS(SELECT 1 FROM version WHERE package = ?1 AND state <> 'held')",
                    name,
                )?,
            ))
        })?;
        let (ours, shown): (bool, bool) = (ours, shown);
        match found {
            None if ours => Err(missing(name)),
            None => Ok(None),
            Some(package)
                if self.may_see(&package, person)?
                    && (shown || self.decides(&package.scope, person)?) =>
            {
                Ok(Some(package))
            }
            Some(_) => Err(missing(name)),
        }
    }

    pub fn tarball(&self, name: &str, version: &str) -> String {
        let bare = name.rsplit('/').next().unwrap_or(name);
        format!("{}/{name}/-/{bare}-{version}.tgz", self.config.url)
    }

    /// The list npm clients read.
    pub fn document(&self, package: &Package) -> Result<Option<Value>> {
        let (all, tags, members) = self.db.read(|db| {
            Ok((
                releases(db, &package.name)?,
                tags(db, &package.name)?,
                members(db, &package.scope)?,
            ))
        })?;
        let hidden: Vec<String> = all
            .iter()
            .filter(|release| !release.state.listed())
            .map(|release| release.version.clone())
            .collect();
        if hidden.len() == all.len() {
            return Ok(None);
        }
        let maintainers: Vec<Value> = members
            .iter()
            .filter(|(_, role)| role != "reader")
            .map(|(name, _)| json!({ "name": name }))
            .collect();
        let mut versions = serde_json::Map::new();
        let mut times = serde_json::Map::new();
        let modified = all
            .iter()
            .map(|release| release.published)
            .max()
            .unwrap_or(0);
        let created = all.first().map_or(0, |release| release.published);
        times.insert("created".to_string(), json!(time::rfc3339(created)));
        times.insert("modified".to_string(), json!(time::rfc3339(modified)));
        for release in &all {
            times.insert(
                release.version.clone(),
                json!(time::rfc3339(release.published)),
            );
            versions.insert(
                release.version.clone(),
                self.version_document(package, release, &maintainers),
            );
        }
        let newest = all.iter().rev().find(|release| release.state.listed());
        let latest =
            |key: &str| newest.map_or(Value::Null, |release| release.manifest[key].clone());
        let mut list = json!({
            "_id": package.name,
            "name": package.name,
            "description": latest("description"),
            "license": latest("license"),
            "repository": latest("repository"),
            "homepage": latest("homepage"),
            "keywords": latest("keywords"),
            "maintainers": maintainers,
            "dist-tags": tags.into_iter().map(|(tag, version)| (tag, json!(version))).collect::<serde_json::Map<_, _>>(),
            "versions": versions,
            "time": times,
        });
        lists::drop_versions(&mut list, &hidden);
        // npm sends it back with a change, which shows what the change was based on
        list["_rev"] = json!(format!(
            "{}-{}",
            all.len(),
            &crate::tool::digest_of(&list)[..32]
        ));
        Ok(Some(list))
    }

    pub fn version_document(
        &self,
        package: &Package,
        release: &Release,
        maintainers: &[Value],
    ) -> Value {
        let mut document = release.manifest.clone();
        document["_id"] = json!(format!("{}@{}", package.name, release.version));
        document["dist"] = json!({
            "integrity": sri_from_digest(&release.digest),
            "shasum": release.sha1,
            "tarball": self.tarball(&package.name, &release.version),
            "unpackedSize": release.changes.size,
            "signatures": [release.signature],
        });
        document["maintainers"] = json!(maintainers);
        document["_npmUser"] = json!({ "name": release.publisher });
        if release.state == State::Discouraged {
            document["deprecated"] = json!(release.reason);
        }
        document
    }
}
