//! The website. Every page works without scripts, and nothing on it can
//! change the computer of whoever is reading.

use std::sync::Arc;

use axum::{
    Router,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use maud::{DOCTYPE, Markup, html};
use serde::Deserialize;

use super::{
    App,
    api::{Answer, Fail, fail},
    people::{Can, Person},
    store::{Package, Release},
};
use crate::time;

mod account;
mod desk;
mod files;
mod package;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/", get(home))
        .route("/-/search", get(search))
        .route("/-/rules", get(rules))
        .route("/-/status", get(status))
        .route(
            "/-/site.css",
            get(async || asset("text/css", include_str!("../../page/site.css"))),
        )
        .route(
            "/-/site.js",
            get(async || asset("text/javascript", include_str!("site.js"))),
        )
        .merge(package::routes())
        .merge(files::routes())
        .merge(account::routes())
        .merge(desk::routes())
}

fn asset(kind: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

/// Everything around a page.
fn page(app: &App, person: Option<&Person>, title: &str, body: &Markup) -> Response {
    let whole = html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                meta name="color-scheme" content="light dark";
                title { (title) " · " (app.config.title) }
                link rel="stylesheet" href="/-/site.css";
                script src="/-/site.js" defer {}
            }
            body {
                a.skip href="#main" { "Skip to the page" }
                header {
                    a.brand href="/" { (app.config.title) }
                    form action="/-/search" role="search" {
                        label.hidden for="top-search" { "Search packages" }
                        input #top-search type="search" name="q" placeholder="Search packages";
                    }
                    nav aria-label="Account" {
                        @if let Some(person) = person {
                            @if person.admin { a href="/-/desk" { "Desk" } }
                            a href="/-/account" { (person.name) }
                        } @else {
                            a href="/-/login" { "Sign in" }
                        }
                    }
                }
                main #main { (body) }
                footer {
                    a href="/-/rules" { "Rules" }
                    a href="/-/report" { "Report a package" }
                    a href="/-/status" { "Status" }
                    @if !app.config.contact.is_empty() { span { "Contact: " (app.config.contact) } }
                }
            }
        }
    };
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        whole.into_string(),
    )
        .into_response()
}

/// A failure a person reads, not a program.
pub(super) fn sorry(app: &App, person: Option<&Person>, failure: &Fail) -> Response {
    let title = match failure.status {
        StatusCode::NOT_FOUND => "Not found",
        StatusCode::UNAUTHORIZED => "Sign in first",
        _ => "That did not work",
    };
    let mut answer = page(
        app,
        person,
        title,
        &html! {
            h1 { (title) }
            p.notice.bad role="alert" { (sentence(&failure.message)) }
            @if failure.status == StatusCode::UNAUTHORIZED { p { a.button href="/-/login" { "Sign in" } } }
            p { a href="/" { "Back to the start" } }
        },
    );
    *answer.status_mut() = failure.status;
    answer
}

fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters
        .next()
        .map(|first| first.to_uppercase().to_string())
        .unwrap_or_default();
    let rest = letters.as_str();
    let end = if rest.ends_with(['.', '?', '!']) {
        ""
    } else {
        "."
    };
    format!("{first}{rest}{end}")
}

/// Forms only count when they were sent from our own pages.
fn from_here(app: &App, headers: &HeaderMap) -> std::result::Result<(), Fail> {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let site = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok());
    let good = match (site, origin) {
        (Some(site), _) => site == "same-origin",
        (None, Some(origin)) => origin == app.config.url,
        (None, None) => false,
    };
    if good {
        Ok(())
    } else {
        Err(fail(
            StatusCode::FORBIDDEN,
            "that form did not come from this site",
        ))
    }
}

fn go(to: &str) -> Response {
    Redirect::to(to).into_response()
}

fn cookie(app: &App, secret: &str, lasts: u64) -> Option<HeaderValue> {
    let secure = if app.config.url.starts_with("https:") {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "gitx={secret}; Path=/; HttpOnly; SameSite=Strict; Max-Age={lasts}{secure}"
    ))
    .ok()
}

impl App {
    /// A person with a browser session, or a page asking them to sign in.
    fn signed_in(&self, headers: &HeaderMap) -> std::result::Result<Person, Fail> {
        self.visitor(headers)?
            .filter(|person| person.can == Can::Manage)
            .ok_or_else(|| fail(StatusCode::UNAUTHORIZED, "sign in first"))
    }

    fn may_read(&self, headers: &HeaderMap) -> std::result::Result<Option<Person>, Fail> {
        let person = self.visitor(headers)?;
        if self.config.private && person.is_none() {
            return Err(fail(StatusCode::UNAUTHORIZED, "this registry is private"));
        }
        Ok(person)
    }
}

/// Run a page, and show what went wrong as a page too.
fn shown(app: &App, headers: &HeaderMap, work: impl FnOnce() -> Answer) -> Response {
    work().unwrap_or_else(|failure| {
        sorry(app, app.visitor(headers).ok().flatten().as_ref(), &failure)
    })
}

fn copy(command: &str) -> Markup {
    html! {
        div.copy {
            code { (command) }
            button type="button" data-copy=(command) aria-label={ "Copy " (command) } { "Copy" }
        }
    }
}

fn day(seconds: u64) -> Markup {
    html! { time datetime=(time::rfc3339(seconds)) { (time::plain_date(seconds)) } }
}

fn rows(found: &[(Package, Release, u64)]) -> Markup {
    html! {
        ul.packages {
            @for (package, release, used) in found {
                li {
                    a href={ "/-/p/" (package.name) } { (package.name) }
                    @if package.private { span.tag { "private" } }
                    p { (release.manifest["description"].as_str().unwrap_or("No description")) }
                    small {
                        (release.version) " by " (release.publisher) " on " (day(release.published))
                        @if *used > 0 { ", downloaded " (used) " times" }
                    }
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct Asked {
    #[serde(default)]
    q: String,
}

async fn home(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    shown(&app, &headers, || {
        let person = app.may_read(&headers)?;
        let mut newest = app.find("", person.as_ref(), usize::MAX)?;
        newest.sort_by_key(|(_, release, _)| std::cmp::Reverse(release.published));
        newest.truncate(8);
        let url = &app.config.url;
        Ok(page(
            &app,
            person.as_ref(),
            "Packages",
            &html! {
                h1 { "Tools and packages that can't change under you" }
                p.lead {
                    "Every release here is signed, shows what changed since the last one, and belongs to a named owner. "
                    "It works with GitX, npm, pnpm, Yarn and Bun."
                }
                form.big action="/-/search" role="search" aria-label="What do you need?" {
                    label.hidden for="search" { "What do you need?" }
                    input #search type="search" name="q" placeholder="What do you need?" autofocus;
                    button { "Search" }
                }
                section {
                    h2 { "New here" }
                    @if newest.is_empty() { p { "Nothing has been published yet." } } @else { (rows(&newest)) }
                }
                section {
                    h2 { "Publish yours" }
                    ol {
                        li { "Sign in from your terminal." (copy(&format!("gitx login {url}"))) }
                        li { "In the folder with your package, see what would be shared, then share it." (copy("gitx publish")) }
                    }
                    p { "npm works too: " code { "npm publish --registry " (url) } }
                }
                @if app.origin.is_some() {
                    section {
                        h2 { "Use it for npm packages" }
                        p { "This registry also passes on packages from npm. Each file is checked against npm's hash and signature once, then kept, so your installs still work when npm is down." }
                        (copy(&format!("npm config set registry {url}")))
                    }
                }
            },
        ))
    })
}

async fn search(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(asked): Query<Asked>,
) -> Response {
    shown(&app, &headers, || {
        let person = app.may_read(&headers)?;
        let found = app.find(&asked.q, person.as_ref(), 50)?;
        Ok(page(
            &app,
            person.as_ref(),
            "Search",
            &html! {
                h1 { "Search" }
                form.big action="/-/search" role="search" aria-label="What do you need?" {
                    label.hidden for="search" { "What do you need?" }
                    input #search type="search" name="q" value=(asked.q);
                    button { "Search" }
                }
                @if found.is_empty() {
                    p { "Nothing published here matches " strong { (asked.q) } "." }
                    p { "To look on npm, PyPI, crates.io, Homebrew and GitHub as well:" }
                    (copy(&format!("gitx search {}", crate::display::shell_quote(&asked.q))))
                } @else {
                    p role="status" { (crate::tool::count(found.len(), "package")) }
                    (rows(&found))
                }
            },
        ))
    })
}

async fn rules(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    shown(&app, &headers, || {
        let person = app.visitor(&headers)?;
        Ok(page(
            &app,
            person.as_ref(),
            "Rules",
            &html! {
                h1 { "Rules" }
                h2 { "Names" }
                p { "Every package sits under its owner's name, as in " code { "@mira/shipit" } ". Nobody else can publish there. Disputes and handovers are decided by a person, with a reason, and either side can appeal." }
                p { "A name that npm already has, or that looks like a well known one, waits until somebody running this registry allows it." }
                h2 { "Releases" }
                ul {
                    li { "A version number is used once. What was published under it never changes." }
                    li { "You can take a release back within 72 hours, or later if you are the only owner, nothing here needs it and it has under 100 downloads." }
                    li { "New installs skip a release that was taken back. Projects that already name it still work." }
                    li { "An older or widely used release stays, with your warning on it." }
                    li { "A harmful release is refused for everyone, and the reason is shown." }
                }
                h2 { "Reports" }
                p { "Anyone can report a package without an account. The person who reported and the author each get an answer with the reason, and the author can appeal." }
                h2 { "Your data" }
                ul {
                    li { "You don't need an account to download, and addresses are only kept in memory for ten minutes to stop abuse." }
                    li { "Private packages are invisible to anyone outside the team, including in search and in the list of changes." }
                    li { "Every file is an ordinary npm package, so you can leave by changing one line." }
                }
            },
        ))
    })
}

async fn status(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let status = app.status().await;
    shown(&app, &headers, || {
        let person = app.visitor(&headers)?;
        let status = status?;
        let number = |key: &str| status[key].as_u64().unwrap_or(0);
        Ok(page(
            &app,
            person.as_ref(),
            "Status",
            &html! {
                h1 { "Status" }
                dl {
                    dt { "Storage" } dd { @if status["storage"] == true { "Working" } @else { "Not answering" } }
                    @if !status["npm"].is_null() {
                        dt { "npm" }
                        dd {
                            @if let Some(failure) = status["npm"]["last_failure"].as_str() { "Not answering since " (failure) }
                            @else if status["npm"]["following_changes"] == true { "Answering, and changes arrive within a minute" }
                            @else { "Answering. Lists are checked every five minutes" }
                        }
                        dt { "Kept from npm" } dd { (number("npm_files")) " files from " (number("npm_packages")) " packages" }
                    }
                    dt { "Published here" } dd { (number("packages")) " public packages, " (number("releases")) " releases" }
                    dt { "Stored" } dd { (crate::tool::size(number("bytes"))) }
                    dt { "Reports waiting" } dd { (number("open_reports")) }
                    dt { "Version" } dd { (status["version"].as_str().unwrap_or_default()) }
                }
            },
        ))
    })
}
