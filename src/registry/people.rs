//! Accounts and the keys that prove them. Keys are long random numbers, so a
//! plain hash of one is safe to store, and there are no passwords to guess.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use axum::http::{HeaderMap, StatusCode};
use rusqlite::{OptionalExtension, params};

use super::{
    App,
    api::{Fail, bearer, fail},
    db::{Db, failed},
};
use crate::{
    contract::{Stop, StopCode},
    error::{GitxError, Result},
    time,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Can {
    Read,
    Publish,
    Manage,
}

impl Can {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Publish => "publish",
            Self::Manage => "manage",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Read, Self::Publish, Self::Manage]
            .into_iter()
            .find(|can| can.as_str() == text)
    }
}

#[derive(Debug, Clone)]
pub struct Person {
    pub id: i64,
    pub name: String,
    pub admin: bool,
    pub can: Can,
    /// a CI token works for one package only
    pub only_package: Option<String>,
    /// what the key they used is called
    pub using: String,
}

impl Person {
    /// A token for one package gives no rights anywhere else.
    pub fn reaches(&self, name: &str) -> bool {
        self.only_package
            .as_deref()
            .is_none_or(|only| only.eq_ignore_ascii_case(name))
    }
}

pub fn random(prefix: &str) -> Result<String> {
    let mut bytes = [0_u8; 25];
    aws_lc_rs::rand::fill(&mut bytes)
        .map_err(|_| GitxError::Message("the system gave no random numbers".to_string()))?;
    // no letters or digits that are easily confused when copied by hand
    const LETTERS: &[u8; 32] = b"abcdefghjkmnpqrstuvwxyz23456789_";
    let mut text = String::from(prefix);
    let mut bits = 0_u32;
    let mut held = 0_u32;
    for byte in bytes {
        held = held << 8 | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            text.push(char::from(LETTERS[(held >> bits & 31) as usize]));
        }
    }
    Ok(text)
}

pub fn hash(secret: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(secret.trim().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn valid_name(name: &str) -> bool {
    (2..=39).contains(&name.len())
        && name.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        })
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// Names that would look like they speak for the registry.
const KEPT: [&str; 14] = [
    "admin", "api", "gitx", "help", "npm", "official", "registry", "root", "security", "staff",
    "status", "support", "system", "types",
];

/// Make an account with its own scope and return its key.
pub fn create_account(db: &Db, name: &str, contact: &str, admin: bool) -> Result<String> {
    if !valid_name(name) {
        return Err(Stop::new(
            StopCode::Refused,
            "account names are 2 to 39 small letters, digits and dashes",
        )
        .into());
    }
    if KEPT.contains(&name) && !admin {
        return Err(Stop::new(
            StopCode::Refused,
            format!("`{name}` is kept for the registry"),
        )
        .into());
    }
    let key = random("gxk_")?;
    let now = time::unix_now().cast_signed();
    db.write(|write| {
        let taken: bool = write
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM account WHERE name = ?1)
                     OR EXISTS(SELECT 1 FROM scope WHERE name = '@' || ?1)",
                [name],
                |row| row.get(0),
            )
            .map_err(failed)?;
        if taken {
            return Err(Stop::new(StopCode::Refused, format!("`{name}` is taken")).into());
        }
        write
            .execute(
                "INSERT INTO account(name, contact, admin, created) VALUES(?1, ?2, ?3, ?4)",
                params![name, contact, admin, now],
            )
            .map_err(failed)?;
        let id = write.last_insert_rowid();
        write
            .execute(
                "INSERT INTO credential(hash, account, kind, label, can, created)
                 VALUES(?1, ?2, 'key', 'account key', 'manage', ?3)",
                params![hash(&key), id, now],
            )
            .map_err(failed)?;
        write
            .execute(
                "INSERT INTO scope(name, created) VALUES('@' || ?1, ?2)",
                params![name, now],
            )
            .map_err(failed)?;
        write
            .execute(
                "INSERT INTO member VALUES('@' || ?1, ?2, 'owner')",
                params![name, id],
            )
            .map(drop)
            .map_err(failed)
    })?;
    Ok(key)
}

pub fn give(
    db: &Db,
    account: i64,
    kind: &str,
    label: &str,
    can: Can,
    only_package: Option<&str>,
    lasts: Option<Duration>,
) -> Result<String> {
    let secret = random(if kind == "session" { "gxs_" } else { "gxt_" })?;
    let now = time::unix_now();
    let expires = lasts.map(|lasts| (now + lasts.as_secs()).cast_signed());
    db.write(|write| {
        write
            .execute(
                "INSERT INTO credential VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
                params![
                    hash(&secret),
                    account,
                    kind,
                    label,
                    can.as_str(),
                    only_package,
                    now.cast_signed(),
                    expires
                ],
            )
            .map(drop)
            .map_err(failed)
    })?;
    Ok(secret)
}

/// Whose secret this is, if it is still good.
pub fn whose(db: &Db, secret: &str) -> Result<Option<Person>> {
    let hash = hash(secret);
    let now = time::unix_now().cast_signed();
    let found = db.read(|db| {
        db.query_row(
            "SELECT account.id, account.name, account.admin, credential.can, credential.only_package, credential.used, credential.label
             FROM credential JOIN account ON account.id = credential.account
             WHERE credential.hash = ?1 AND (expires IS NULL OR expires > ?2) AND account.suspended IS NULL",
            params![hash, now],
            |row| {
                let can: String = row.get(3)?;
                Ok((
                    Person {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        admin: row.get(2)?,
                        can: Can::parse(&can).unwrap_or(Can::Read),
                        only_package: row.get(4)?,
                        using: row.get(6)?,
                    },
                    row.get::<_, Option<i64>>(5)?,
                ))
            },
        )
        .optional()
    })?;
    let Some((person, used)) = found else {
        return Ok(None);
    };
    // once an hour is enough to see what is still in use
    if used.is_none_or(|used| now - used > 3600) {
        db.read(|db| {
            db.execute(
                "UPDATE credential SET used = ?1 WHERE hash = ?2",
                params![now, hash],
            )
        })?;
    }
    Ok(Some(person))
}

/// The role someone has in a scope.
pub fn role(db: &Db, scope: &str, account: i64) -> Result<Option<String>> {
    db.read(|db| {
        db.query_row(
            "SELECT role FROM member WHERE scope = ?1 AND account = ?2",
            params![scope, account],
            |row| row.get(0),
        )
        .optional()
    })
}

impl App {
    /// Who is asking, by token. A browser sends its cookie along whichever
    /// site made it ask, so only pages count that.
    pub fn person(&self, headers: &HeaderMap) -> std::result::Result<Option<Person>, Fail> {
        let Some(secret) = bearer(headers) else {
            return Ok(None);
        };
        whose(&self.db, secret)?.map(Some).ok_or_else(|| {
            fail(
                StatusCode::UNAUTHORIZED,
                "that token is not known here, or has expired. Run `gitx login` again",
            )
        })
    }

    /// Who is looking at a page.
    pub fn visitor(&self, headers: &HeaderMap) -> std::result::Result<Option<Person>, Fail> {
        if bearer(headers).is_some() {
            return self.person(headers);
        }
        let cookie = headers
            .get("cookie")
            .and_then(|value| value.to_str().ok())
            .and_then(|cookies| {
                cookies
                    .split(';')
                    .find_map(|cookie| cookie.trim().strip_prefix("gitx="))
            });
        match cookie {
            Some(secret) => Ok(whose(&self.db, secret)?),
            None => Ok(None),
        }
    }

    /// Whoever this token belongs to, also when it is for one package.
    pub fn holder(&self, headers: &HeaderMap, can: Can) -> std::result::Result<Person, Fail> {
        let person = self
            .person(headers)?
            .ok_or_else(|| fail(StatusCode::UNAUTHORIZED, "sign in first, with `gitx login`"))?;
        if person.can < can {
            return Err(fail(
                StatusCode::FORBIDDEN,
                format!("this token can only {}", person.can.as_str()),
            ));
        }
        Ok(person)
    }

    pub fn must_be(&self, headers: &HeaderMap, can: Can) -> std::result::Result<Person, Fail> {
        let person = self.holder(headers, can)?;
        match &person.only_package {
            Some(only) => Err(fail(
                StatusCode::FORBIDDEN,
                format!("this token can only publish {only}"),
            )),
            None => Ok(person),
        }
    }
}

/// How often one address tried one thing, and since when.
type Tries = HashMap<(IpAddr, &'static str), (u32, Instant)>;

/// Slows down anyone who tries many keys, names or reports.
#[derive(Default)]
pub struct Gate {
    seen: Mutex<Tries>,
}

impl Gate {
    const WINDOW: Duration = Duration::from_secs(10 * 60);

    pub fn pass(
        &self,
        from: IpAddr,
        what: &'static str,
        most: u32,
    ) -> std::result::Result<(), Fail> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        // addresses are kept in memory only, and only this long
        seen.retain(|_, (_, since)| since.elapsed() < Self::WINDOW);
        let (count, _) = seen.entry((from, what)).or_insert((0, Instant::now()));
        *count += 1;
        if *count > most {
            return Err(fail(
                StatusCode::TOO_MANY_REQUESTS,
                "too many tries from this address. Wait ten minutes",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_account_owns_its_scope_and_nobody_can_take_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("r.sqlite")).unwrap();
        let key = create_account(&db, "mira", "", false).unwrap();
        let mira = whose(&db, &key).unwrap().unwrap();
        assert_eq!(
            role(&db, "@mira", mira.id).unwrap().as_deref(),
            Some("owner")
        );
        assert!(create_account(&db, "mira", "", false).is_err());
        assert!(create_account(&db, "npm", "", false).is_err());
        assert!(whose(&db, "gxk_wrong").unwrap().is_none());
        let short = give(
            &db,
            mira.id,
            "token",
            "ci",
            Can::Publish,
            None,
            Some(Duration::ZERO),
        )
        .unwrap();
        assert!(whose(&db, &short).unwrap().is_none());
    }
}
