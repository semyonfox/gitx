//! Signing in, joining, and looking after an account.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Form, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use maud::{Markup, html};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;

use super::{cookie, day, from_here, go, page, shown};
use crate::{
    registry::{
        App,
        api::{Fail, fail},
        people::{self, Can, Person},
        store,
    },
    time,
    tool::one_line,
};

const SESSION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/-/login", get(login).post(sign_in))
        .route("/-/login/{code}", get(login_for).post(allow))
        .route("/-/join", get(join).post(joined))
        .route("/-/account", get(account).post(change))
        .route("/-/logout", post(sign_out))
}

fn key_form(action: &str) -> Markup {
    html! {
        form.stack method="post" action=(action) {
            label { "Account key"
                input type="password" name="key" autocomplete="current-password" required autofocus;
            }
            button { "Sign in" }
        }
    }
}

fn no_account(app: &App) -> Markup {
    html! {
        p {
            @if app.config.open { "No account yet? " a href="/-/join" { "Make one" } ". You don't need one to download." }
            @else { "Accounts here are made by whoever runs this registry." }
        }
    }
}

async fn login(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    shown(&app, &headers, || {
        Ok(page(
            &app,
            None,
            "Sign in",
            &html! { h1 { "Sign in" } (key_form("/-/login")) (no_account(&app)) },
        ))
    })
}

#[derive(Deserialize)]
struct Key {
    key: String,
}

/// Turn an account key into a session cookie.
fn open_session(
    app: &App,
    key: &str,
) -> std::result::Result<(Person, axum::http::HeaderValue), Fail> {
    let person = people::whose(&app.db, key)?
        .filter(|person| person.can == Can::Manage)
        .ok_or_else(|| {
            fail(
                StatusCode::UNAUTHORIZED,
                "that is not an account key. It starts with gxk_",
            )
        })?;
    let session = people::give(
        &app.db,
        person.id,
        "session",
        "a browser",
        Can::Manage,
        None,
        Some(SESSION),
    )?;
    let cookie = cookie(app, &session, SESSION.as_secs()).ok_or_else(|| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the session could not be saved",
        )
    })?;
    Ok((person, cookie))
}

async fn sign_in(
    State(app): State<Arc<App>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<Key>,
) -> Response {
    shown(&app, &headers, || {
        from_here(&app, &headers)?;
        app.gate.pass(app.caller(from, &headers), "key", 20)?;
        let (_, cookie) = open_session(&app, &form.key)?;
        let mut answer = go("/-/account");
        answer.headers_mut().insert(header::SET_COOKIE, cookie);
        Ok(answer)
    })
}

fn waiting(app: &App, code: &str) -> std::result::Result<String, Fail> {
    let found: Option<String> = app.db.read(|db| {
        db.query_row(
            "SELECT machine FROM login WHERE code = ?1 AND account IS NULL AND created > ?2",
            params![people::hash(code), time::unix_now().cast_signed() - 600],
            |row| row.get(0),
        )
        .optional()
    })?;
    found.ok_or_else(|| {
        fail(
            StatusCode::NOT_FOUND,
            "this sign-in was used or has expired. Run the command again",
        )
    })
}

/// The page a terminal opens.
async fn login_for(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    shown(&app, &headers, || {
        let machine = waiting(&app, &code)?;
        let person = app
            .visitor(&headers)?
            .filter(|person| person.can == Can::Manage);
        let action = format!("/-/login/{code}");
        Ok(page(
            &app,
            person.as_ref(),
            "Sign in",
            &html! {
                h1 { "Let " (machine) " publish as you?" }
                p { "A program on " strong { (machine) } " asked to sign in just now. Carry on only if that was you." }
                @if let Some(person) = &person {
                    form method="post" action=(action) { button { "Yes, sign in as " (person.name) } }
                    p { "It gets a token that can publish and expires after 90 days. You can end it from your account page." }
                } @else {
                    (key_form(&action))
                    (no_account(&app))
                }
            },
        ))
    })
}

#[derive(Deserialize)]
struct Allow {
    #[serde(default)]
    key: Option<String>,
}

async fn allow(
    State(app): State<Arc<App>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(code): Path<String>,
    Form(form): Form<Allow>,
) -> Response {
    shown(&app, &headers, || {
        from_here(&app, &headers)?;
        let machine = waiting(&app, &code)?;
        let (person, cookie) = match &form.key {
            Some(key) => {
                app.gate.pass(app.caller(from, &headers), "key", 20)?;
                let (person, cookie) = open_session(&app, key)?;
                (person, Some(cookie))
            }
            None => (app.signed_in(&headers)?, None),
        };
        app.db.read(|db| {
            db.execute(
                "UPDATE login SET account = ?2 WHERE code = ?1 AND account IS NULL",
                params![people::hash(&code), person.id],
            )
        })?;
        let mut answer = page(
            &app,
            Some(&person),
            "Signed in",
            &html! {
                h1 { "Signed in" }
                p { (machine) " can now publish as " strong { (person.name) } ". You can close this page and go back to your terminal." }
            },
        );
        if let Some(cookie) = cookie {
            answer.headers_mut().insert(header::SET_COOKIE, cookie);
        }
        Ok(answer)
    })
}

async fn join(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    shown(&app, &headers, || {
        if !app.config.open {
            return Err(fail(
                StatusCode::FORBIDDEN,
                "accounts here are made by whoever runs this registry",
            ));
        }
        Ok(page(
            &app,
            None,
            "Make an account",
            &html! {
                h1 { "Make an account" }
                p { "Your name is also where your packages live, as in " code { "@name/package" } ". It can't be changed later." }
                form.stack method="post" {
                    label { "Name"
                        input name="name" required minlength="2" maxlength="39" pattern="[a-z0-9][a-z0-9\\-]*[a-z0-9]" autocomplete="username" autocapitalize="none" spellcheck="false" autofocus;
                    }
                    label { "Email, only for problems with your packages"
                        input type="email" name="contact" autocomplete="email";
                    }
                    button { "Make my account" }
                }
            },
        ))
    })
}

#[derive(Deserialize)]
struct Join {
    name: String,
    #[serde(default)]
    contact: String,
}

async fn joined(
    State(app): State<Arc<App>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<Join>,
) -> Response {
    shown(&app, &headers, || {
        from_here(&app, &headers)?;
        if !app.config.open {
            return Err(fail(
                StatusCode::FORBIDDEN,
                "accounts here are made by whoever runs this registry",
            ));
        }
        app.gate.pass(app.caller(from, &headers), "join", 5)?;
        let key =
            people::create_account(&app.db, form.name.trim(), &one_line(&form.contact), false)?;
        let (person, cookie) = open_session(&app, &key)?;
        let mut answer = page(
            &app,
            Some(&person),
            "Your account key",
            &html! {
                h1 { "Save your account key" }
                p { "This is how you sign in. It is shown once and nobody can look it up for you, so put it in your password manager now." }
                p { code.secret { (key) } }
                p { a.button href="/-/account" { "I saved it" } }
            },
        );
        answer.headers_mut().insert(header::SET_COOKIE, cookie);
        Ok(answer)
    })
}

async fn account(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    shown(&app, &headers, || {
        let person = app.signed_in(&headers)?;
        let scopes: Vec<(String, String)> = app.db.read(|db| {
            db.prepare("SELECT scope, role FROM member WHERE account = ?1 ORDER BY scope")?
                .query_map([person.id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })?;
        let mut mine = app.find("", Some(&person), usize::MAX)?;
        mine.retain(|(package, ..)| scopes.iter().any(|(scope, _)| *scope == package.scope));
        let mut stopped: Vec<(String, String, String, String)> = Vec::new();
        for (scope, role) in &scopes {
            stopped.extend(app.db.read(|db| {
                db.prepare(
                    "SELECT package, version, state, reason FROM version
                     WHERE package LIKE ?1 || '/%' AND (state = 'quarantined' OR state = 'held' AND ?2 = 'owner')",
                )?
                .query_map([scope, role], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })?);
        }
        let tokens = app.tokens(&person)?;
        let mut teams = Vec::new();
        for (scope, role) in &scopes {
            teams.push((scope, role, app.db.read(|db| store::members(db, scope))?));
        }
        Ok(page(
            &app,
            Some(&person),
            "Your account",
            &html! {
                h1 { (person.name) }
                @for (name, version, state, reason) in &stopped {
                    p.notice.bad role="note" {
                        strong { (name) " " (version) " is " (state) ". " } (reason) " "
                        a href={ "/-/report?kind=appeal&package=" (name) "&version=" (version) } { "Appeal" }
                    }
                }
                h2 { "Your packages" }
                @if mine.is_empty() { p { "None yet. Run " code { "gitx publish" } " in a folder with a package." } } @else { (super::rows(&mine)) }
                h2 { "Teams" }
                @for (scope, role, members) in &teams {
                    h3 { (scope) }
                    ul { @for (member, their) in members { li {
                        a href={ "/-/u/" (member) } { (member) } ", " (their) " "
                        @if *role == "owner" && *member != person.name {
                            form.inline method="post" {
                                input type="hidden" name="scope" value=(scope);
                                input type="hidden" name="name" value=(member);
                                button.danger name="what" value="leave" { "Remove " (member) }
                            }
                        }
                    } } }
                    @if *role == "owner" {
                        form.inline method="post" {
                            input type="hidden" name="scope" value=(scope);
                            input name="name" placeholder="Account name" aria-label={ "Add someone to " (scope) } required;
                            select name="role" aria-label="Role" {
                                option value="publisher" { "Can publish" }
                                option value="reader" { "Can read private packages" }
                                option value="owner" { "Owner" }
                            }
                            button.plain name="what" value="member" { "Add" }
                        }
                    }
                }
                h2 { "Signed in" }
                div.table { table {
                    thead { tr { th { "Where" } th { "Can" } th { "Last used" } th { "Ends" } th { "" } } }
                    tbody { @for token in tokens.iter().filter(|token| token.kind != "key") { tr {
                        td { (token.label) }
                        td { (token.can) @if let Some(only) = &token.only_package { ", only " (only) } }
                        td { @if let Some(used) = token.used { (day(used)) } @else { "Never" } }
                        td { @if let Some(end) = token.expires { (day(end)) } }
                        td { form method="post" {
                            input type="hidden" name="name" value=(token.hash[..16]);
                            button.danger name="what" value="end" { "End" }
                        } }
                    } } }
                } }
                form method="post" action="/-/logout" { button.plain { "Sign out of this browser" } }
            },
        ))
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Change {
    what: String,
    scope: String,
    name: String,
    role: String,
}

async fn change(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Form(form): Form<Change>,
) -> Response {
    shown(&app, &headers, || {
        from_here(&app, &headers)?;
        let person = app.signed_in(&headers)?;
        match form.what.as_str() {
            "member" => app.set_member(&person, &form.scope, form.name.trim(), Some(&form.role))?,
            "leave" => app.set_member(&person, &form.scope, &form.name, None)?,
            "end" => app.end_token(&person, &form.name)?,
            _ => return Err(fail(StatusCode::BAD_REQUEST, "that button is not known")),
        }
        Ok(go("/-/account"))
    })
}

async fn sign_out(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    shown(&app, &headers, || {
        from_here(&app, &headers)?;
        let secret = headers
            .get(header::COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|cookies| {
                cookies
                    .split(';')
                    .find_map(|cookie| cookie.trim().strip_prefix("gitx="))
            });
        if let Some(secret) = secret {
            app.db.read(|db| {
                db.execute(
                    "DELETE FROM credential WHERE hash = ?1 AND kind = 'session'",
                    [people::hash(secret)],
                )
            })?;
        }
        let mut answer = go("/");
        if let Some(cookie) = cookie(&app, "", 0) {
            answer.headers_mut().insert(header::SET_COOKIE, cookie);
        }
        Ok(answer)
    })
}
