//! Signing in: a browser page for people, the older name and password form
//! for clients that have nothing else, and npm's token list.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{delete, get, post, put},
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::{
    App,
    api::{Answer, Fail, bearer, fail},
    people::{self, Can, Person},
};
use crate::{time, tool::one_line};

const WAITS: i64 = 10 * 60;
const TOKEN_LASTS: Duration = Duration::from_secs(90 * 24 * 60 * 60);

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/-/v1/login", post(start))
        .route("/-/v1/done/{code}", get(done))
        .route("/-/user/{user}", put(old_login))
        .route("/-/user/token/{token}", delete(sign_out))
        .route("/-/whoami", get(whoami))
        .route("/-/npm/v1/user", get(profile))
        .route("/-/npm/v1/tokens", get(tokens).post(new_token))
        .route("/-/npm/v1/tokens/token/{hash}", delete(remove_token))
        .route(
            "/-/npm/v1/oidc/token/exchange/package/{package}",
            post(exchange),
        )
}

async fn start(
    State(app): State<Arc<App>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    app.gate.pass(app.caller(from, &headers), "login", 30)?;
    let asked: Value = serde_json::from_slice(&body).unwrap_or_default();
    let machine: String = one_line(asked["hostname"].as_str().unwrap_or("a computer"))
        .chars()
        .take(60)
        .collect();
    let code = people::random("")?;
    let now = time::unix_now().cast_signed();
    app.db.read(|db| {
        db.execute("DELETE FROM login WHERE created < ?1", [now - WAITS])?;
        db.execute(
            "INSERT INTO login(code, created, machine) VALUES(?1, ?2, ?3)",
            params![people::hash(&code), now, machine],
        )
    })?;
    let url = &app.config.url;
    Ok(Json(json!({
        "loginUrl": format!("{url}/-/login/{code}"),
        "doneUrl": format!("{url}/-/v1/done/{code}"),
    }))
    .into_response())
}

async fn done(State(app): State<Arc<App>>, Path(code): Path<String>) -> Answer {
    let hash = people::hash(&code);
    let row: Option<(Option<i64>, String)> = app.db.read(|db| {
        db.query_row(
            "SELECT account, machine FROM login WHERE code = ?1 AND created > ?2",
            params![hash, time::unix_now().cast_signed() - WAITS],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
    })?;
    match row {
        None => Err(fail(
            StatusCode::NOT_FOUND,
            "this sign-in has expired. Start again",
        )),
        Some((None, _)) => Ok((
            StatusCode::ACCEPTED,
            [("retry-after", "2")],
            Json(json!({})),
        )
            .into_response()),
        Some((Some(account), machine)) => {
            // deleting it first means two askers cannot both get a token
            let mine = app
                .db
                .read(|db| db.execute("DELETE FROM login WHERE code = ?1", [&hash]))?;
            if mine == 0 {
                return Err(fail(
                    StatusCode::NOT_FOUND,
                    "this sign-in was finished already",
                ));
            }
            let token = people::give(
                &app.db,
                account,
                "token",
                &machine,
                Can::Publish,
                None,
                Some(TOKEN_LASTS),
            )?;
            Ok(Json(json!({ "token": token })).into_response())
        }
    }
}

/// `npm login --auth-type=legacy`, Yarn and older clients. The password is
/// the account key.
async fn old_login(
    State(app): State<Arc<App>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    app.gate.pass(app.caller(from, &headers), "key", 20)?;
    let asked: Value = serde_json::from_slice(&body).unwrap_or_default();
    let wrong = || {
        fail(
            StatusCode::UNAUTHORIZED,
            "the name or key is wrong. The password is your account key",
        )
    };
    let person = people::whose(&app.db, asked["password"].as_str().unwrap_or_default())?
        .filter(|person| person.can == Can::Manage && asked["name"].as_str() == Some(&person.name))
        .ok_or_else(wrong)?;
    let token = people::give(
        &app.db,
        person.id,
        "token",
        "signed in with a key",
        Can::Publish,
        None,
        Some(TOKEN_LASTS),
    )?;
    let answer =
        json!({ "ok": true, "id": format!("org.couchdb.user:{}", person.name), "token": token });
    Ok((StatusCode::CREATED, Json(answer)).into_response())
}

async fn sign_out(
    State(app): State<Arc<App>>,
    Path(token): Path<String>,
    headers: HeaderMap,
) -> Answer {
    // only a token can end itself this way
    if bearer(&headers) != Some(token.as_str()) {
        return Err(fail(StatusCode::FORBIDDEN, "that is not your token"));
    }
    app.db.read(|db| {
        db.execute(
            "DELETE FROM credential WHERE hash = ?1 AND kind = 'token'",
            [people::hash(&token)],
        )
    })?;
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn whoami(State(app): State<Arc<App>>, headers: HeaderMap) -> Answer {
    let person = app.holder(&headers, Can::Read)?;
    Ok(Json(json!({ "username": person.name })).into_response())
}

async fn profile(State(app): State<Arc<App>>, headers: HeaderMap) -> Answer {
    let person = app.holder(&headers, Can::Read)?;
    Ok(
        Json(json!({ "name": person.name, "tfa": null, "email": "", "email_verified": false }))
            .into_response(),
    )
}

pub struct Token {
    pub hash: String,
    pub kind: String,
    pub label: String,
    pub can: String,
    pub only_package: Option<String>,
    pub created: u64,
    pub expires: Option<u64>,
    pub used: Option<u64>,
}

impl App {
    pub fn tokens(&self, person: &Person) -> crate::error::Result<Vec<Token>> {
        self.db.read(|db| {
            db.prepare(
                "SELECT hash, kind, label, can, only_package, created, expires, used FROM credential
                 WHERE account = ?1 AND (expires IS NULL OR expires > ?2) ORDER BY created DESC",
            )?
            .query_map(params![person.id, time::unix_now().cast_signed()], |row| {
                let time = |value: Option<i64>| value.map(i64::unsigned_abs);
                Ok(Token {
                    hash: row.get(0)?,
                    kind: row.get(1)?,
                    label: row.get(2)?,
                    can: row.get(3)?,
                    only_package: row.get(4)?,
                    created: row.get::<_, i64>(5)?.unsigned_abs(),
                    expires: time(row.get(6)?),
                    used: time(row.get(7)?),
                })
            })?
            .collect()
        })
    }

    /// `hash` may be the first few characters, which is what lists show.
    pub fn end_token(&self, person: &Person, hash: &str) -> std::result::Result<(), Fail> {
        let short = hash.len() < 8 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit());
        let ended = !short
            && self.db.read(|db| {
                db.execute(
                    "DELETE FROM credential WHERE account = ?1 AND kind <> 'key' AND substr(hash, 1, length(?2)) = ?2",
                    params![person.id, hash],
                )
            })? > 0;
        if ended {
            Ok(())
        } else {
            Err(fail(StatusCode::NOT_FOUND, "you have no such token"))
        }
    }
}

fn token_document(token: &Token) -> Value {
    json!({
        "key": token.hash, "token": token.hash[..8], "name": token.label, "readonly": token.can == "read",
        "cidr_whitelist": null, "created": time::rfc3339(token.created),
        "expires": token.expires.map(time::rfc3339), "used": token.used.map(time::rfc3339),
    })
}

async fn tokens(State(app): State<Arc<App>>, headers: HeaderMap) -> Answer {
    let person = app.must_be(&headers, Can::Read)?;
    let list: Vec<Value> = app
        .tokens(&person)?
        .iter()
        .filter(|token| token.kind == "token")
        .map(token_document)
        .collect();
    Ok(Json(json!({ "objects": list, "total": list.len(), "urls": {} })).into_response())
}

async fn new_token(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Answer {
    let person = app.must_be(&headers, Can::Publish)?;
    let asked: Value = serde_json::from_slice(&body).unwrap_or_default();
    let can = if asked["readonly"].as_bool() == Some(true) {
        Can::Read
    } else {
        Can::Publish
    };
    let label = one_line(asked["name"].as_str().unwrap_or("made on the command line"));
    let token = people::give(
        &app.db,
        person.id,
        "token",
        &label,
        can,
        None,
        Some(TOKEN_LASTS),
    )?;
    Ok(
        Json(json!({ "token": token, "key": people::hash(&token), "readonly": can == Can::Read }))
            .into_response(),
    )
}

async fn remove_token(
    State(app): State<Arc<App>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Answer {
    let person = app.must_be(&headers, Can::Publish)?;
    app.end_token(&person, &hash)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn exchange(
    State(app): State<Arc<App>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    Path(package): Path<String>,
    headers: HeaderMap,
) -> Answer {
    app.gate.pass(app.caller(from, &headers), "exchange", 60)?;
    let identity = bearer(&headers).ok_or_else(|| {
        fail(
            StatusCode::UNAUTHORIZED,
            "send the CI identity as a bearer token",
        )
    })?;
    let token = app.exchange(&package, identity).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "token": token, "token_type": "oidc" })),
    )
        .into_response())
}
