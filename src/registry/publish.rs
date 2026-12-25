//! The gate every release passes, whichever client sent it.

use std::io::Write;

use axum::http::StatusCode;
use rusqlite::params;
use serde_json::json;

use super::{
    App,
    api::{Fail, fail},
    db::failed,
    people::{self, Person},
    receive::Upload,
    store::{self, Event, Release, State},
};
use crate::{
    error::Result,
    pack::{self, Pack},
    signatures, time,
    tool::{Hasher, home, one_line, sri_from_digest},
};

pub struct Accepted {
    pub name: String,
    pub version: String,
    pub held: Option<String>,
    pub changes: pack::Changes,
}

pub fn no(message: impl Into<String>) -> Fail {
    fail(StatusCode::FORBIDDEN, message)
}

/// npm's own rule for new names, inside a scope.
fn valid_package(name: &str) -> Option<(&str, &str)> {
    let (scope, bare) = name.strip_prefix('@')?.split_once('/')?;
    let good = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '_', '-'])
            && part.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')
            })
    };
    (name.len() <= 214 && good(scope) && good(bare)).then(|| (&name[..=scope.len()], bare))
}

impl App {
    /// Whether this person may change this package.
    pub fn may_change(
        &self,
        person: &Person,
        name: &str,
        role: &str,
    ) -> std::result::Result<String, Fail> {
        let Some((scope, _)) = valid_package(name) else {
            return Err(no(format!(
                "packages here are named @you/name, in small letters. `{}` is not",
                one_line(name)
            )));
        };
        if person
            .only_package
            .as_deref()
            .is_some_and(|only| only != name)
        {
            return Err(no(format!(
                "this token only works for {}",
                person.only_package.as_deref().unwrap_or_default()
            )));
        }
        match people::role(&self.db, scope, person.id)?.as_deref() {
            Some("owner") => Ok(scope.to_string()),
            Some("publisher") if role == "publisher" => Ok(scope.to_string()),
            // the same words whether or not the scope exists
            _ => Err(no(format!(
                "{0} cannot publish or change packages in {scope}. Your own names start with @{0}/, and an owner of {scope} can add you on their account page",
                person.name
            ))),
        }
    }

    pub async fn publish(
        &self,
        person: &Person,
        name: &str,
        upload: Upload,
    ) -> std::result::Result<Accepted, Fail> {
        let scope = self.may_change(person, name, "publisher")?;
        if upload.name != name {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "the address and the package name differ",
            ));
        }
        let (file, how) = (upload.file, &person.using);
        if file.len() as u64 > self.config.file_limit_mb * 1024 * 1024 {
            return Err(no(format!(
                "packages here are at most {} MB",
                self.config.file_limit_mb
            )));
        }
        self.may_open(person, &scope).await?;
        let new = tokio::task::block_in_place(|| pack::read(&file))?;
        if new.manifest["name"].as_str() != Some(name) {
            return Err(no("the package.json inside the file has another name"));
        }
        let version = new.manifest["version"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if semver::Version::parse(&version).is_err() {
            return Err(no(format!(
                "`{}` is not a version such as 1.2.3",
                one_line(&version)
            )));
        }
        if !new.secrets.is_empty() && !upload.secrets_seen {
            let list: Vec<_> = new
                .secrets
                .iter()
                .map(|secret| format!("{} looks like {}", secret.file, secret.what))
                .collect();
            return Err(no(format!(
                "nothing was published, because {}. Remove it and change the secret. If it is safe to share, `gitx publish --share-secrets` sends it",
                list.join(", and ")
            )));
        }
        self.check_dependencies(&new)?;

        let all = self.db.read(|db| store::releases(db, name))?;
        if let Some(old) = all.iter().find(|release| release.version == version) {
            return Err(no(format!(
                "{name}@{version} was published on {} and a version number is never used twice",
                time::plain_date(old.published)
            )));
        }
        let changes = self.compare(&all, &new, &person.name).await?;
        let scanned = self.scan(&file).await?;

        let mut hasher = Hasher::for_digest(&format!("sha512:{}", "0".repeat(128)))?;
        hasher.update(&file);
        let digest = hasher.finish();
        let sha1: String =
            aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY, &file)
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
        let integrity = sri_from_digest(&digest).unwrap_or_default();
        let signature = self
            .key
            .sign(signatures::statement(name, &version, &integrity).as_bytes())?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.data)
            .map_err(home::io(&self.data, "writing in"))?;
        temporary
            .write_all(&file)
            .map_err(home::io(&self.data, "writing in"))?;
        self.files.put(&digest, temporary).await?;

        let mut manifest = new.manifest;
        manifest["readme"] = json!(new.readme);
        let now = time::unix_now();
        let held = self.db.write(|write| {
            // decided here, because another first release may have come in since
            let asked = upload.access.as_deref();
            let private = match store::package(write, name).map_err(failed)? {
                Some(known) => {
                    if asked.is_some_and(|asked| (asked == "restricted") != known.private) {
                        return Ok(Err(fail(StatusCode::CONFLICT, format!(
                            "{name} is {}, so nothing was published. Publish it without --access, or change who can see it on its page first",
                            if known.private { "private" } else { "public" }
                        ))));
                    }
                    known.private
                }
                // npm keeps a new scoped name private too. where everybody has
                // to sign in, that already does it
                None => asked.map_or(!self.config.private, |asked| asked != "public"),
            };
            let close = if private { None } else { self.hold_for_name(write, name).map_err(failed)? };
            let held = match (close, &scanned) {
                (Some(close), Some(scanned)) => Some(format!("{close}, and {scanned}")),
                (close, scanned) => close.or_else(|| scanned.clone()),
            };
            write.execute("INSERT OR IGNORE INTO package(name, scope, private, created) VALUES(?1, ?2, ?3, ?4)", params![name, scope, private, now.cast_signed()]).map_err(failed)?;
            // two uploads of one version race to here, and the key lets one win
            write
                .execute(
                    "INSERT INTO version VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL)",
                    params![
                        name, version, manifest.to_string(), digest, sha1, (file.len() as u64).cast_signed(), json!(signature).to_string(),
                        now.cast_signed(), person.name, how, json!(changes).to_string(),
                        if held.is_some() { State::Held } else { State::Normal }.as_str(),
                        held.as_deref().unwrap_or_default()
                    ],
                )
                .map_err(|_| crate::contract::Stop::new(crate::contract::StopCode::Refused, format!("{name}@{version} was published a moment ago")))?;
            for (tag, wanted) in &upload.tags {
                if *wanted == version && semver::VersionReq::parse(tag).is_err() {
                    store::set_tag(write, name, tag, &version).map_err(failed)?;
                }
            }
            store::record(write, &Event {
                kind: if held.is_some() { "held" } else { "published" },
                package: name,
                version: &version,
                who: &person.name,
                // the reason is for its owners and the people running this
                private: private || held.is_some(),
                detail: held.as_deref().unwrap_or(how),
            })?;
            Ok(Ok(held))
        })??;
        Ok(Accepted {
            name: name.to_string(),
            version,
            held,
            changes,
        })
    }

    fn check_dependencies(&self, new: &Pack) -> std::result::Result<(), Fail> {
        for kind in ["dependencies", "optionalDependencies"] {
            for name in new.manifest[kind]
                .as_object()
                .into_iter()
                .flat_map(serde_json::Map::keys)
            {
                let blocked: bool = self.db.read(|db| {
                    db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM blocked WHERE package = ?1 AND version = '*')",
                        [name],
                        |row| row.get(0),
                    )
                })?;
                if blocked {
                    return Err(no(format!(
                        "it needs {name}, which was removed for security reasons"
                    )));
                }
            }
        }
        Ok(())
    }

    async fn compare(&self, all: &[Release], new: &Pack, publisher: &str) -> Result<pack::Changes> {
        let before = all
            .iter()
            .rev()
            .find(|release| release.state != State::Held);
        let Some(before) = before else {
            return Ok(pack::changes(None, new, publisher));
        };
        let _one = self.comparing.lock().await;
        let body = self.files.read(&before.digest).await?.ok_or_else(|| {
            crate::error::GitxError::Message(format!(
                "the file of {} is missing from storage",
                before.version
            ))
        })?;
        let old = match tokio::task::block_in_place(|| pack::read(&body)) {
            Ok(old) => old,
            // accepted before a rule was added, which must not stop a better one
            Err(error) => {
                return Ok(pack::Changes {
                    since: Some(before.version.clone()),
                    notable: vec![format!("{} could not be compared: {error}", before.version)],
                    ..pack::changes(None, new, publisher)
                });
            }
        };
        Ok(pack::changes(
            Some((&before.version, &old, &before.publisher)),
            new,
            publisher,
        ))
    }

    /// What the scanner objects to, or nothing.
    async fn scan(&self, file: &[u8]) -> Result<Option<String>> {
        let Some(scanner) = &self.config.scanner else {
            return Ok(None);
        };
        let [program, args @ ..] = scanner.as_slice() else {
            return Ok(None);
        };
        let mut copy = tempfile::Builder::new()
            .suffix(".tgz")
            .tempfile()
            .map_err(home::io(&self.data, "writing in"))?;
        copy.write_all(file)
            .map_err(home::io(copy.path(), "writing"))?;
        let done = tokio::process::Command::new(program)
            .args(args)
            .arg(copy.path())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        // a scanner that is broken or slow must not let anything through
        Ok(
            match tokio::time::timeout(std::time::Duration::from_secs(120), done).await {
                Ok(Ok(output)) if output.status.success() => None,
                Ok(Ok(output)) => Some(format!(
                    "the scanner objected: {}",
                    one_line(&String::from_utf8_lossy(&output.stdout))
                )),
                Ok(Err(_)) | Err(_) => Some("the scanner did not answer".to_string()),
            },
        )
    }
}
