//! Checks run on the registry's own copy of a file and signed by it, so an
//! author cannot send in a result of their own.

use std::{path::Path, process::Command};

use axum::http::StatusCode;
use rusqlite::params;
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    App,
    api::{Fail, fail},
    db::failed,
};
use crate::{
    contract::{StopCode, stop},
    error::Result,
    time,
    tool::{home, one_line},
};

#[derive(Debug, Clone, Serialize)]
pub struct Audit {
    pub checked_by: String,
    pub what: String,
    pub result: String,
    pub summary: String,
    pub at: String,
    /// the exact text that was signed
    pub statement: String,
    pub signature: String,
    pub keyid: String,
}

pub struct Check<'a> {
    pub package: &'a str,
    pub version: &'a str,
    /// who stands behind the result
    pub by: &'a str,
    pub what: &'a str,
    /// what a person concluded, when no command decides
    pub result: Option<&'a str>,
    pub summary: &'a str,
    /// run with the unpacked files as its folder
    pub command: &'a [String],
}

impl App {
    pub async fn audit(&self, check: &Check<'_>) -> std::result::Result<Audit, Fail> {
        let digest = self.digest_of_file(check.package, check.version)?;
        let body = self.files.read(&digest).await?.ok_or_else(|| {
            fail(
                StatusCode::NOT_FOUND,
                "its file is not in storage. Install it once first",
            )
        })?;
        let (result, summary) = match (check.command, check.result) {
            ([], Some(result @ ("clear" | "concerns" | "bad"))) => {
                (result.to_string(), one_line(check.summary))
            }
            ([], _) => {
                return Err(fail(
                    StatusCode::BAD_REQUEST,
                    "give a result of clear, concerns or bad, or a command that decides",
                ));
            }
            (command, _) => tokio::task::block_in_place(|| run(command, &body))?,
        };
        let now = time::rfc3339(time::unix_now());
        let statement = json!({
            "schema": "gitx.audit/1", "package": check.package, "version": check.version, "file": digest,
            "checked_by": check.by, "what": check.what, "result": result, "summary": summary,
            "at": now, "registry": self.config.url,
        })
        .to_string();
        let signature = self.key.sign(statement.as_bytes())?;
        self.db.write(|write| {
            write
                .execute(
                    "INSERT INTO audit(package, version, digest, checked_by, what, result, summary, at, statement, signature, keyid)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        check.package, check.version, digest, check.by, check.what, result, summary,
                        time::unix_now().cast_signed(), statement, signature.sig, signature.keyid
                    ],
                )
                .map(drop)
                .map_err(failed)
        })?;
        Ok(Audit {
            checked_by: check.by.to_string(),
            what: check.what.to_string(),
            result,
            summary,
            at: now,
            statement,
            signature: signature.sig,
            keyid: signature.keyid,
        })
    }

    fn digest_of_file(&self, package: &str, version: &str) -> std::result::Result<String, Fail> {
        let found: Option<String> = self.db.read(|db| {
            db.prepare(
                "SELECT digest FROM version WHERE package = ?1 AND version = ?2
                 UNION ALL SELECT digest FROM upstream_file WHERE package = ?1 AND version = ?2",
            )?
            .query_map([package, version], |row| row.get(0))?
            .next()
            .transpose()
        })?;
        found.ok_or_else(|| {
            fail(
                StatusCode::NOT_FOUND,
                format!("there is no copy of {package}@{version} here"),
            )
        })
    }

    pub fn audits(&self, package: &str) -> Result<Vec<(String, Audit)>> {
        self.db.read(|db| {
            db.prepare(
                "SELECT version, checked_by, what, result, summary, at, statement, signature, keyid
                 FROM audit WHERE package = ?1 ORDER BY id DESC LIMIT 100",
            )?
            .query_map([package], |row| {
                Ok((
                    row.get(0)?,
                    Audit {
                        checked_by: row.get(1)?,
                        what: row.get(2)?,
                        result: row.get(3)?,
                        summary: row.get(4)?,
                        at: time::rfc3339(row.get::<_, i64>(5)?.unsigned_abs()),
                        statement: row.get(6)?,
                        signature: row.get(7)?,
                        keyid: row.get(8)?,
                    },
                ))
            })?
            .collect()
        })
    }

    pub fn audits_document(&self, package: &str) -> Result<Value> {
        let audits: Vec<Value> = self
            .audits(package)?
            .into_iter()
            .map(|(version, audit)| {
                let mut value = json!(audit);
                value["version"] = json!(version);
                value
            })
            .collect();
        Ok(json!({ "schema": "gitx.audits/1", "package": package, "audits": audits }))
    }
}

/// Success is clear, and 1 means it found something to read.
fn run(command: &[String], body: &[u8]) -> Result<(String, String)> {
    let [program, args @ ..] = command else {
        return stop(StopCode::Refused, "no command was given");
    };
    let dir = tempfile::tempdir().map_err(home::io(Path::new("."), "making a folder in"))?;
    tar::Archive::new(flate2::read::MultiGzDecoder::new(body))
        .unpack(dir.path())
        .map_err(home::io(dir.path(), "unpacking into"))?;
    let output = Command::new(program)
        .args(args)
        .current_dir(dir.path())
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(home::io(Path::new(program), "running"))?;
    let result = match output.status.code() {
        Some(0) => "clear",
        Some(1) => "concerns",
        _ => {
            return stop(
                StopCode::CannotRunHere,
                format!("{program} failed, so there is no result"),
            );
        }
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let last = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    Ok((result.to_string(), one_line(last)))
}
