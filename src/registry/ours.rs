//! What npm has no word for: taking a release back, who is on a team, which
//! CI jobs are trusted, and what changed in each release.

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post, put},
};
use rusqlite::params;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{
    App,
    api::{Answer, Fail, fail},
    db::failed,
    people::{Can, Person},
    store::{self, Event, Package, Release, State as ReleaseState, missing},
};
use crate::{
    error::Result,
    time,
    tool::{one_line, sri_from_digest},
};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/-/package/{package}/dist-tags", get(tags))
        .route(
            "/-/package/{package}/dist-tags/{tag}",
            put(set_tag).post(set_tag).delete(remove_tag),
        )
        .route("/-/gitx/take-back", post(take_back))
        .route("/-/gitx/restore", post(restore))
        .route("/-/gitx/member", post(member))
        .route("/-/gitx/trust", post(trust))
        .route("/-/gitx/about/{package}", get(about))
}

fn read<T: DeserializeOwned>(body: &Bytes) -> std::result::Result<T, Fail> {
    serde_json::from_slice(body).map_err(|error| {
        fail(
            StatusCode::BAD_REQUEST,
            format!("that request is not understood: {error}"),
        )
    })
}

async fn tags(State(app): State<Arc<App>>, Path(name): Path<String>, headers: HeaderMap) -> Answer {
    let package = app
        .own(app.person(&headers)?.as_ref(), &name)?
        .ok_or_else(|| missing(&name))?;
    let tags: serde_json::Map<String, Value> = app
        .db
        .read(|db| store::tags(db, &package.name))?
        .into_iter()
        .map(|(tag, version)| (tag, json!(version)))
        .collect();
    Ok(Json(Value::Object(tags)).into_response())
}

async fn set_tag(
    State(app): State<Arc<App>>,
    Path((name, tag)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let person = app.must_be(&headers, Can::Publish)?;
    let version: String = read(&body)?;
    app.set_tag(&person, &name, &tag, Some(&version))?;
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn remove_tag(
    State(app): State<Arc<App>>,
    Path((name, tag)): Path<(String, String)>,
    headers: HeaderMap,
) -> Answer {
    let person = app.must_be(&headers, Can::Publish)?;
    app.set_tag(&person, &name, &tag, None)?;
    Ok(Json(json!({ "ok": true })).into_response())
}

#[derive(Deserialize)]
struct Named {
    package: String,
    version: String,
    #[serde(default)]
    reason: String,
}

async fn take_back(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Answer {
    let person = app.must_be(&headers, Can::Publish)?;
    let asked: Named = read(&body)?;
    let state = app.take_back(&person, &asked.package, &asked.version, &asked.reason, true)?;
    Ok(Json(json!({ "state": state.as_str() })).into_response())
}

async fn restore(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Answer {
    let person = app.must_be(&headers, Can::Publish)?;
    let asked: Named = read(&body)?;
    app.restore(&person, &asked.package, &asked.version)?;
    Ok(Json(json!({ "state": "normal" })).into_response())
}

#[derive(Deserialize)]
struct Member {
    scope: String,
    name: String,
    /// nothing takes them off the team
    #[serde(default)]
    role: Option<String>,
}

async fn member(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Answer {
    let person = app.must_be(&headers, Can::Publish)?;
    let asked: Member = read(&body)?;
    app.set_member(&person, &asked.scope, &asked.name, asked.role.as_deref())?;
    Ok(Json(json!({ "ok": true })).into_response())
}

#[derive(Deserialize)]
struct Trust {
    package: String,
    issuer: String,
    repository: String,
    workflow: String,
    #[serde(default)]
    remove: bool,
}

async fn trust(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Answer {
    let person = app.must_be(&headers, Can::Publish)?;
    let asked: Trust = read(&body)?;
    app.set_trust(
        &person,
        &asked.package,
        [&asked.issuer, &asked.repository, &asked.workflow],
        asked.remove,
    )?;
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn about(
    State(app): State<Arc<App>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Answer {
    let person = app.person(&headers)?;
    let package = app
        .own(person.as_ref(), &name)?
        .ok_or_else(|| missing(&name))?;
    let decides = app.decides(&package.scope, person.as_ref())?;
    let (releases, team) = app.db.read(|db| {
        Ok((
            store::releases(db, &package.name)?,
            store::members(db, &package.scope)?,
        ))
    })?;
    let versions: Vec<Value> = releases
        .iter()
        .rev()
        .filter(|release| release.state != ReleaseState::Held || decides)
        .map(|release| {
            json!({
                "version": release.version, "state": release.state.as_str(), "reason": release.reason,
                "published": time::rfc3339(release.published), "publisher": release.publisher, "how": release.how,
                "size": release.size, "integrity": sri_from_digest(&release.digest), "changes": release.changes,
            })
        })
        .collect();
    let mut audits = app.audits_document(&package.name)?["audits"].take();
    if let Some(audits) = audits.as_array_mut() {
        audits.retain(|audit| {
            versions
                .iter()
                .any(|shown| shown["version"] == audit["version"])
        });
    }
    let answer = json!({
        "schema": "gitx.package/1", "name": package.name, "private": package.private,
        "team": team.into_iter().map(|(name, role)| json!({ "name": name, "role": role })).collect::<Vec<_>>(),
        "versions": versions, "audits": audits,
    });
    Ok(Json(answer).into_response())
}

impl App {
    pub fn owns(&self, person: &Person, scope: &str) -> std::result::Result<(), Fail> {
        let owner = super::people::role(&self.db, scope, person.id)?.as_deref() == Some("owner");
        if owner && person.only_package.is_none() {
            Ok(())
        } else {
            Err(fail(
                StatusCode::FORBIDDEN,
                format!("only an owner of {} can do that", one_line(scope)),
            ))
        }
    }

    pub fn set_member(
        &self,
        person: &Person,
        scope: &str,
        name: &str,
        role: Option<&str>,
    ) -> std::result::Result<(), Fail> {
        self.owns(person, scope)?;
        if role.is_some_and(|role| !["owner", "publisher", "reader"].contains(&role)) {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "a role is owner, publisher or reader",
            ));
        }
        Ok(self.db.write(|write| {
            let refuse = |why: &str| crate::error::GitxError::from(crate::contract::Stop::new(crate::contract::StopCode::Refused, why));
            let account: i64 = write
                .query_row("SELECT id FROM account WHERE name = ?1", [name], |row| row.get(0))
                .map_err(|_| refuse("there is no account with that name here"))?;
            match role {
                Some(role) => write.execute(
                    "INSERT INTO member VALUES(?1, ?2, ?3) ON CONFLICT(scope, account) DO UPDATE SET role = excluded.role",
                    params![scope, account, role],
                ),
                None => {
                    // jobs they set up would keep publishing in their name
                    write
                        .execute(
                            "DELETE FROM trusted WHERE account = ?2 AND package IN (SELECT name FROM package WHERE scope = ?1)",
                            params![scope, account],
                        )
                        .map_err(failed)?;
                    write.execute("DELETE FROM member WHERE scope = ?1 AND account = ?2", params![scope, account])
                }
            }
            .map_err(failed)?;
            let owners: i64 = write
                .query_row("SELECT count(*) FROM member WHERE scope = ?1 AND role = 'owner'", [scope], |row| row.get(0))
                .map_err(failed)?;
            if owners == 0 {
                return Err(refuse("a team needs at least one owner"));
            }
            store::record(write, &Event {
                kind: "team",
                package: scope,
                version: "",
                who: &person.name,
                private: true,
                detail: &format!("{name} is now {}", role.unwrap_or("off the team")),
            })
        })?)
    }

    pub fn set_trust(
        &self,
        person: &Person,
        package: &str,
        job: [&str; 3],
        remove: bool,
    ) -> std::result::Result<(), Fail> {
        // whether the package exists is only for people who own the scope
        self.owns(person, package.split('/').next().unwrap_or_default())?;
        if self.db.read(|db| store::package(db, package))?.is_none() {
            return Err(missing(package));
        }
        let [issuer, repository, workflow] = job;
        if !remove && !self.config.ci_issuers.iter().any(|known| known == issuer) {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "this registry does not accept that CI host",
            ));
        }
        if !repository.contains('/') || workflow.is_empty() || workflow.contains('/') {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "give the repository as owner/repo and the workflow as its file name",
            ));
        }
        self.db.read(|db| {
            if remove {
                db.execute(
                    "DELETE FROM trusted WHERE package = ?1 AND issuer = ?2 AND repository = ?3 AND workflow = ?4",
                    params![package, issuer, repository, workflow],
                )
            } else {
                db.execute(
                    "INSERT OR REPLACE INTO trusted VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![package, issuer, repository, workflow, person.id],
                )
            }
        })?;
        Ok(())
    }

    pub fn trusted(&self, package: &str) -> Result<Vec<[String; 3]>> {
        self.db.read(|db| {
            db.prepare("SELECT issuer, repository, workflow FROM trusted WHERE package = ?1")?
                .query_map([package], |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]))?
                .collect()
        })
    }

    /// Packages published here that match, most used first.
    pub fn find(
        &self,
        text: &str,
        person: Option<&Person>,
        most: usize,
    ) -> Result<Vec<(Package, Release, u64)>> {
        let words: Vec<String> = text
            .to_lowercase()
            .split_whitespace()
            .take(8)
            .map(str::to_string)
            .collect();
        let packages: Vec<Package> = self.db.read(|db| {
            db.prepare("SELECT name, scope, private FROM package ORDER BY name")?
                .query_map([], |row| {
                    Ok(Package {
                        name: row.get(0)?,
                        scope: row.get(1)?,
                        private: row.get(2)?,
                    })
                })?
                .collect()
        })?;
        let mut found = Vec::new();
        for package in packages {
            if !self.may_see(&package, person)? {
                continue;
            }
            let (all, used) = self.db.read(|db| {
                Ok((
                    store::releases(db, &package.name)?,
                    store::downloads(db, &package.name, None)?,
                ))
            })?;
            let Some(release) = all.into_iter().rev().find(|release| release.state.listed()) else {
                continue;
            };
            let about = format!(
                "{} {} {} {}",
                package.name,
                release.manifest["description"].as_str().unwrap_or_default(),
                release.manifest["keywords"],
                release.publisher
            )
            .to_lowercase();
            if words.iter().all(|word| about.contains(word)) {
                found.push((package, release, used));
            }
        }
        found.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.name.cmp(&b.0.name)));
        found.truncate(most);
        Ok(found)
    }

    pub async fn status(&self) -> Result<Value> {
        // a file that cannot exist still proves the storage answers
        let storage = self
            .files
            .has(&format!("sha512:{}", "0".repeat(128)))
            .await
            .is_ok();
        let (packages, versions, npm_lists, npm_files, bytes, waiting): (i64, i64, i64, i64, i64, i64) = self.db.read(|db| {
            db.query_row(
                "SELECT (SELECT count(*) FROM package WHERE private = 0), (SELECT count(*) FROM version JOIN package ON name = package WHERE private = 0 AND state <> 'held'),
                        (SELECT count(*) FROM upstream), (SELECT count(*) FROM upstream_file),
                        (SELECT coalesce(sum(size), 0) FROM upstream_file) + (SELECT coalesce(sum(size), 0) FROM version),
                        (SELECT count(*) FROM report WHERE answered IS NULL)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
        })?;
        let npm = self.origin.as_ref().map(|origin| {
            json!({
                "address": origin.url,
                "following_changes": origin.followed.load(std::sync::atomic::Ordering::Relaxed),
                "last_failure": origin.last_failure(),
            })
        });
        Ok(json!({
            "schema": "gitx.status/1", "ok": storage, "storage": storage, "npm": npm,
            "packages": packages, "releases": versions, "npm_packages": npm_lists, "npm_files": npm_files,
            "bytes": bytes, "open_reports": waiting, "version": env!("CARGO_PKG_VERSION"),
        }))
    }
}
