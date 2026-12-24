//! Names, versions, owners and what happened, in one SQLite file. Package
//! files live elsewhere, under their hash.

use std::{
    path::Path,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::error::{GitxError, Result};

pub struct Db {
    connection: Mutex<Connection>,
}

const STEPS: [&str; 2] = [include_str!("schema.sql"), include_str!("upgrade-2.sql")];

pub fn failed(error: rusqlite::Error) -> GitxError {
    GitxError::Message(format!("the registry's database: {error}"))
}

fn connect(path: &Path, flags: OpenFlags) -> Result<(Connection, usize)> {
    let connection = Connection::open_with_flags(path, flags).map_err(failed)?;
    connection
        .busy_timeout(Duration::from_secs(10))
        .and_then(|()| connection.pragma_update(None, "journal_mode", "WAL"))
        // an accepted release must survive a power cut
        .and_then(|()| connection.pragma_update(None, "synchronous", "FULL"))
        .and_then(|()| connection.pragma_update(None, "foreign_keys", "ON"))
        .map_err(failed)?;
    let done: usize = connection
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .map(|version| usize::try_from(version).unwrap_or(0))
        .map_err(failed)?;
    if done > STEPS.len() {
        return Err(GitxError::Message(
            "this data was written by a newer GitX. Use that one, or restore a backup".to_string(),
        ));
    }
    Ok((connection, done))
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let (connection, done) = connect(path, OpenFlags::default())?;
        for (index, step) in STEPS.iter().enumerate().skip(done) {
            connection
                .execute_batch(&format!(
                    "BEGIN IMMEDIATE; {step}; PRAGMA user_version = {}; COMMIT;",
                    index + 1
                ))
                .map_err(failed)?;
        }
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    /// Without bringing it up to date, so a backup taken before an upgrade
    /// still opens in the program it came from.
    pub fn open_as_it_is(path: &Path) -> Result<Self> {
        let flags = OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE;
        let (connection, _) = connect(path, flags)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    /// Short reads. One connection is plenty, because a CDN answers most
    /// requests.
    pub fn read<T>(&self, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        work(&connection).map_err(failed)
    }

    /// Everything in `work` happens, or none of it.
    pub fn write<T>(&self, work: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut connection = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let write = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        let done = work(&write)?;
        write.commit().map_err(failed)?;
        Ok(done)
    }

    /// A whole copy that is safe to take while the registry runs.
    pub fn copy_to(&self, path: &Path) -> Result<()> {
        self.read(|db| db.execute("VACUUM INTO ?1", [path.display().to_string()]))
            .map(drop)
    }
}
