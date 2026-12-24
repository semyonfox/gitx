//! Backups, and proof that nothing is lost or damaged.

use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

use serde_json::json;

use super::{App, CONFIG, INDEX, keys::SigningKey, read_config};
use crate::{
    contract::{StopCode, answer, stop},
    error::Result,
    tool::{Hasher, count, home, one_line},
};

fn every_file(app: &App) -> Result<Vec<(String, String)>> {
    app.db.read(|db| {
        db.prepare(
            "SELECT package || '@' || version, digest FROM version
             UNION SELECT package || '@' || version, digest FROM upstream_file ORDER BY 1",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
    })
}

async fn problem(app: &App, digest: &str) -> Result<Option<&'static str>> {
    let Some(body) = app.files.read(digest).await? else {
        return Ok(Some("is missing"));
    };
    let mut hasher = Hasher::for_digest(digest)?;
    hasher.update(&body);
    Ok((hasher.finish() != digest).then_some("is damaged"))
}

/// Read every stored file and compare it with its hash.
pub async fn check(app: &App) -> Result<String> {
    let files = every_file(app)?;
    let mut problems = Vec::new();
    for (name, digest) in &files {
        if let Some(problem) = problem(app, digest).await? {
            problems.push(format!("{} {problem}", one_line(name)));
        }
    }
    if !problems.is_empty() {
        return stop(
            StopCode::HashMismatch,
            format!(
                "{} of {} are wrong: {}",
                problems.len(),
                count(files.len(), "file"),
                problems.join(", ")
            ),
        );
    }
    answer(
        &json!({ "schema": "gitx.registry-check/1", "files": files.len(), "problems": [] }),
        || {
            format!(
                "{} read, and every one matches its hash.",
                count(files.len(), "file")
            )
        },
    )
}

/// A copy with the same layout, so restoring it means serving it. Only files
/// that are not in the copy yet are written.
pub async fn backup(app: &App, to: &Path) -> Result<String> {
    fs::create_dir_all(to).map_err(home::io(to, "creating"))?;
    // a new file seen from both sides also finds a second mount of one folder
    let probe = tempfile::NamedTempFile::new_in(to).map_err(home::io(to, "writing in"))?;
    let seen = app.data.join(probe.path().file_name().unwrap_or_default());
    if seen.try_exists().map_err(home::io(&seen, "looking for"))? {
        return stop(
            StopCode::Refused,
            format!("{} is the registry itself, not a copy", to.display()),
        );
    }
    let lock = to.join("backup.lock");
    let writing = home::open_lock(&lock)?;
    match writing.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            return stop(
                StopCode::Busy,
                format!("another backup is writing to {}", to.display()),
            );
        }
        Err(fs::TryLockError::Error(error)) => return Err(home::io(&lock, "locking")(error)),
    }
    let settings = to.join(CONFIG);
    let had = settings
        .try_exists()
        .map_err(home::io(&settings, "looking for"))?;
    let key = to.join("signing.key");
    // the key also tells for a copy that was cut short and has no settings
    let keyed = key.try_exists().map_err(home::io(&key, "looking for"))?;
    let other = keyed && SigningKey::open(&key)?.public.keyid != app.key.public.keyid;
    if other || had && read_config(to)?.url != app.config.url {
        return stop(
            StopCode::Refused,
            format!("{} is a copy of another registry", to.display()),
        );
    }
    let database = to.join("registry.sqlite");
    let fresh = to.join("registry.sqlite.new");
    let _ = fs::remove_file(&fresh);
    app.db.copy_to(&fresh)?;
    // the database is copied first, so every file it names is in storage
    let store = super::files::Files::Folder(to.join("files"));
    let files = every_file(app)?;
    let mut added = 0;
    for (name, digest) in &files {
        if store.has(digest).await? {
            continue;
        }
        let Some(body) = app.files.read(digest).await? else {
            return stop(
                StopCode::HashMismatch,
                format!("{} is missing from storage", one_line(name)),
            );
        };
        let mut temporary =
            tempfile::NamedTempFile::new_in(to).map_err(home::io(to, "writing in"))?;
        temporary
            .write_all(&body)
            .map_err(home::io(to, "writing in"))?;
        store.put(digest, temporary).await?;
        added += 1;
    }
    // the key in use, because the file could have changed since it was opened
    app.key.save(&key)?;
    let gone = |path: &Path| match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(home::io(path, "removing")(error)),
        _ => Ok(()),
    };
    let index = app.data.join(INDEX);
    match fs::read(&index) {
        Ok(body) => home::write_atomic(&to.join(INDEX), &body, false)?,
        // there may be no list, and then the copy has none either
        Err(error) if error.kind() == ErrorKind::NotFound => gone(&to.join(INDEX))?,
        Err(error) => return Err(home::io(&index, "reading")(error)),
    }
    let mut config = app.config.clone();
    // the copy holds the files itself
    config.bucket = None;
    let body = toml::to_string_pretty(&config)
        .map_err(|error| crate::error::GitxError::Message(format!("writing {CONFIG}: {error}")))?;
    // an old write-ahead log must not be replayed over the new database
    for suffix in ["-wal", "-shm"] {
        gone(&to.join(format!("registry.sqlite{suffix}")))?;
    }
    // new settings beside the old database could show what neither did. a
    // folder without settings is no registry, so nothing serves it halfway
    let same = had && fs::read(&settings).is_ok_and(|saved| saved == body.as_bytes());
    if !same {
        gone(&settings)?;
    }
    fs::rename(&fresh, &database).map_err(home::io(&database, "saving"))?;
    if !same {
        home::write_atomic(&settings, body.as_bytes(), false)?;
    }
    answer(
        &json!({ "schema": "gitx.registry-backup/1", "to": to, "files": files.len(), "added": added }),
        || {
            format!(
                "Copied to {}: {}, {added} of them new.\nIt holds the signing key, so keep it private.\nTo use it, run gitx registry serve {}",
                to.display(),
                count(files.len(), "file"),
                crate::display::shell_quote(&to.display().to_string())
            )
        },
    )
}
