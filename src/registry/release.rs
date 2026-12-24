//! What can change about a release that is out: taking it back, a warning, its
//! tags, and the two ways npm asks for those.

use std::collections::HashMap;

use axum::{Json, http::StatusCode, response::IntoResponse};
use serde_json::json;

use super::{
    App,
    api::{Answer, Fail, fail},
    people::Person,
    publish::no,
    receive::Edit,
    store::{self, Package, Release, State, missing},
};
use crate::{time, tool::one_line};

const WITHDRAW_WITHIN: u64 = 72 * 60 * 60;
const FEW_DOWNLOADS: u64 = 100;

pub fn no_release(name: &str, version: &str) -> Fail {
    fail(
        StatusCode::NOT_FOUND,
        format!("there is no {}@{}", one_line(name), one_line(version)),
    )
}

impl App {
    /// The releases as they are, if npm based its change on them. A release
    /// it had not seen yet would otherwise look like one it took out.
    fn unchanged(
        &self,
        name: &str,
        revisions: &[Option<&str>],
    ) -> std::result::Result<Vec<Release>, Fail> {
        // read first, so anything newer makes the revisions differ
        let all = self.db.read(|db| store::releases(db, name))?;
        let package = self
            .db
            .read(|db| store::package(db, name))?
            .ok_or_else(|| missing(name))?;
        let list = self.document(&package)?.ok_or_else(|| missing(name))?;
        let now = list["_rev"].as_str();
        let mut given = revisions.iter().flatten().peekable();
        if given.peek().is_none() || given.any(|revision| Some(*revision) != now) {
            return Err(fail(
                StatusCode::CONFLICT,
                format!(
                    "{name} changed since this was read, so nothing was done. Run the command again"
                ),
            ));
        }
        Ok(all)
    }

    /// `npm deprecate`, and `npm unpublish` for one version.
    pub fn edit(&self, person: &Person, name: &str, revision: Option<&str>, edit: &Edit) -> Answer {
        self.may_change(person, name, "publisher")?;
        let all = self.unchanged(name, &[revision, edit.revision.as_deref()])?;
        let versions: &HashMap<_, _> = &edit.versions;
        for release in all.iter().filter(|release| release.state.listed()) {
            match versions.get(&release.version) {
                None => {
                    self.take_back(person, name, &release.version, "", false)?;
                }
                Some(warning) => self.warn_about(person, name, &release.version, warning)?,
            }
        }
        Ok(Json(json!({ "ok": true })).into_response())
    }

    /// `npm unpublish` for all of it.
    pub fn take_all_back(&self, person: &Person, name: &str, revision: &str) -> Answer {
        self.may_change(person, name, "owner")?;
        let all = self.unchanged(name, &[Some(revision)])?;
        for release in all.iter().filter(|release| release.state.listed()) {
            self.take_back(person, name, &release.version, "", false)?;
        }
        Ok(Json(json!({ "ok": true })).into_response())
    }

    /// Hide a release if few people can depend on it, and otherwise warn
    /// about it. The number is never used again either way.
    pub fn take_back(
        &self,
        person: &Person,
        name: &str,
        version: &str,
        reason: &str,
        or_discourage: bool,
    ) -> std::result::Result<State, Fail> {
        self.may_change(person, name, "owner")?;
        let (package, release) = self.find_release(name, version)?;
        if matches!(release.state, State::Quarantined | State::Held) {
            return Err(no(format!(
                "{name}@{version} is {}, and only the registry can change that",
                release.state.as_str()
            )));
        }
        let (used, owners, needed_by) = self.db.read(|db| {
            let owners: i64 = db.query_row("SELECT count(*) FROM member WHERE scope = ?1 AND role = 'owner'", [&package.scope], |row| row.get(0))?;
            let needed: Option<String> = db
                .query_row(
                    "SELECT DISTINCT v.package FROM version v, json_each(v.manifest, '$.dependencies') d
                     WHERE d.key = ?1 AND v.package <> ?1 AND v.state IN ('normal', 'discouraged') LIMIT 1",
                    [name],
                    |row| row.get(0),
                )
                .map(Some)
                .or_else(|error| if error == rusqlite::Error::QueryReturnedNoRows { Ok(None) } else { Err(error) })?;
            Ok((store::downloads(db, name, Some(version))?, owners, needed))
        })?;
        let young = time::unix_now().saturating_sub(release.published) < WITHDRAW_WITHIN;
        let state = if young || (used < FEW_DOWNLOADS && owners == 1 && needed_by.is_none()) {
            State::Withdrawn
        } else if or_discourage {
            State::Discouraged
        } else {
            return Err(no(format!(
                "{name}@{version} is more than 72 hours old and others use it, so it stays. `npm deprecate` or `gitx unpublish` adds a warning instead"
            )));
        };
        let reason = one_line(reason);
        let reason = if reason.is_empty() {
            "taken back by its author"
        } else {
            &reason
        };
        store::set_state(&self.db, &package, version, state, reason, &person.name)?;
        Ok(state)
    }

    pub fn find_release(
        &self,
        name: &str,
        version: &str,
    ) -> std::result::Result<(Package, Release), Fail> {
        let found = self.db.read(|db| {
            let package = store::package(db, name)?;
            let release = store::releases(db, name)?
                .into_iter()
                .find(|release| release.version == version);
            Ok(package.zip(release))
        })?;
        found.ok_or_else(|| no_release(name, version))
    }

    /// Set or clear the warning on a release.
    pub fn warn_about(
        &self,
        person: &Person,
        name: &str,
        version: &str,
        reason: &str,
    ) -> std::result::Result<(), Fail> {
        self.may_change(person, name, "publisher")?;
        let (package, release) = self.find_release(name, version)?;
        let state = match (release.state, reason.trim()) {
            (State::Normal, "") => return Ok(()),
            (State::Discouraged, "") => State::Normal,
            (State::Normal | State::Discouraged, _) => State::Discouraged,
            (other, _) => return Err(no(format!("{name}@{version} is {}", other.as_str()))),
        };
        if state == release.state && release.reason == reason {
            return Ok(());
        }
        Ok(store::set_state(
            &self.db,
            &package,
            version,
            state,
            &one_line(reason),
            &person.name,
        )?)
    }

    pub fn set_tag(
        &self,
        person: &Person,
        name: &str,
        tag: &str,
        version: Option<&str>,
    ) -> std::result::Result<(), Fail> {
        self.may_change(person, name, "publisher")?;
        if semver::VersionReq::parse(tag).is_ok() || tag.is_empty() || tag.len() > 60 {
            return Err(no("a tag cannot look like a version"));
        }
        let Some(version) = version else {
            if tag == "latest" {
                return Err(no("`latest` always points at a release"));
            }
            self.db.read(|db| {
                db.execute(
                    "DELETE FROM tag WHERE package = ?1 AND tag = ?2",
                    [name, tag],
                )
            })?;
            return Ok(());
        };
        let (_, release) = self.find_release(name, version)?;
        if !release.state.listed() {
            return Err(no(format!(
                "{name}@{version} is {}",
                release.state.as_str()
            )));
        }
        self.db.read(|db| store::set_tag(db, name, tag, version))?;
        Ok(())
    }

    pub fn restore(
        &self,
        person: &Person,
        name: &str,
        version: &str,
    ) -> std::result::Result<(), Fail> {
        self.may_change(person, name, "owner")?;
        let (package, release) = self.find_release(name, version)?;
        if release.state != State::Withdrawn {
            return Err(fail(
                StatusCode::CONFLICT,
                format!(
                    "{name}@{version} is {}, not withdrawn",
                    release.state.as_str()
                ),
            ));
        }
        Ok(store::set_state(
            &self.db,
            &package,
            version,
            State::Normal,
            "",
            &person.name,
        )?)
    }
}
