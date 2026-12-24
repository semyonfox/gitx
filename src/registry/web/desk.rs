//! Reporting a package, and the desk where reports are answered.

use std::{collections::HashMap, net::SocketAddr, sync::Arc};

use axum::{
    Form, Router,
    extract::{ConnectInfo, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::get,
};
use maud::{Markup, html};
use serde::Deserialize;

use super::{day, from_here, go, page, shown};
use crate::registry::{
    App,
    api::fail,
    desk::{KINDS, New, Report},
    store::{self, State as ReleaseState},
};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/-/report", get(form).post(send))
        .route("/-/report/{code}", get(follow).post(appeal))
        .route("/-/desk", get(desk).post(act))
}

async fn form(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    shown(&app, &headers, || {
        let person = app.visitor(&headers)?;
        let given = |key: &str| query.get(key).map(String::as_str).unwrap_or_default();
        let appeal = given("kind") == "appeal";
        Ok(page(
            &app,
            person.as_ref(),
            "Report a package",
            &html! {
                h1 { @if appeal { "Appeal a decision" } @else { "Report a package" } }
                p { "A person reads this. You don't need an account, and the author is not told who you are." }
                form.stack method="post" action="/-/report" {
                    label { "Package" input name="package" value=(given("package")) placeholder="@name/package" required; }
                    label { "Version, if it is only one" input name="version" value=(given("version")); }
                    @if appeal { input type="hidden" name="kind" value="appeal"; } @else {
                        label { "What is wrong" select name="kind" { @for (kind, what) in KINDS { option value=(kind) { (what) } } } }
                    }
                    label { "What you saw, and how to see it too" textarea name="body" required minlength="10" maxlength="10000" {} }
                    label { "Email, if you want a question answered" input type="email" name="contact" maxlength="200"; }
                    button { "Send" }
                }
            },
        ))
    })
}

#[derive(Deserialize)]
struct Sent {
    package: String,
    #[serde(default)]
    version: String,
    kind: String,
    body: String,
    #[serde(default)]
    contact: String,
}

async fn send(
    State(app): State<Arc<App>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(sent): Form<Sent>,
) -> Response {
    shown(&app, &headers, || {
        from_here(&app, &headers)?;
        app.gate.pass(app.caller(from, &headers), "report", 10)?;
        let person = app.visitor(&headers)?;
        let code = app.file_report(
            person.as_ref(),
            &New {
                package: sent.package.trim(),
                version: sent.version.trim(),
                kind: &sent.kind,
                body: &sent.body,
                contact: &sent.contact,
                about: None,
            },
        )?;
        Ok(go(&format!("/-/report/{code}")))
    })
}

fn letter(report: &Report) -> Markup {
    html! {
        p { strong { (crate::registry::desk::plain_kind(&report.kind)) } ": " (report.package) " " (report.version) ", sent " (day(report.created)) }
        pre { (report.body) }
        @if let Some(answer) = &report.answer {
            p.notice { strong { (report.outcome.as_deref().unwrap_or("Answered")) ". " } (answer)
                @if let Some(at) = report.answered { " " small { (day(at)) } }
            }
        } @else { p { "Waiting for an answer." } }
    }
}

async fn follow(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    shown(&app, &headers, || {
        let person = app.visitor(&headers)?;
        let all = app.report_by_code(&code)?;
        let first = all
            .first()
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, "there is no report with that code"))?;
        let settled = all.iter().all(|report| report.answer.is_some());
        Ok(page(
            &app,
            person.as_ref(),
            "Your report",
            &html! {
                h1 { "Your report" }
                p { "Keep the address of this page. It is the only way back, and the answer appears here." }
                @for report in &all { (letter(report)) }
                @if settled && all.len() < 5 {
                    h2 { "Disagree with the answer?" }
                    form.stack method="post" {
                        input type="hidden" name="package" value=(first.package);
                        input type="hidden" name="kind" value="appeal";
                        label { "Why it should change" textarea name="body" required minlength="10" maxlength="10000" {} }
                        button { "Appeal" }
                    }
                }
            },
        ))
    })
}

async fn appeal(
    State(app): State<Arc<App>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(code): Path<String>,
    Form(sent): Form<Sent>,
) -> Response {
    shown(&app, &headers, || {
        from_here(&app, &headers)?;
        app.gate.pass(app.caller(from, &headers), "report", 10)?;
        let all = app.report_by_code(&code)?;
        let first = all
            .first()
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, "there is no report with that code"))?;
        app.file_report(
            None,
            &New {
                package: &first.package,
                version: &first.version,
                kind: "appeal",
                body: &sent.body,
                contact: &first.contact,
                about: Some(first.about.unwrap_or(first.id)),
            },
        )?;
        Ok(go(&format!("/-/report/{code}")))
    })
}

async fn desk(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    shown(&app, &headers, || {
        let person = app.signed_in(&headers)?;
        if !person.admin {
            return Err(fail(
                StatusCode::NOT_FOUND,
                "there is nothing at this address",
            ));
        }
        let (open, done, held) = (app.reports(true)?, app.reports(false)?, app.held()?);
        Ok(page(
            &app,
            Some(&person),
            "Desk",
            &html! {
                h1 { "Desk" }
                h2 { "Waiting for an answer (" (open.len()) ")" }
                @if open.is_empty() { p { "Nothing is waiting." } }
                @for report in &open {
                    section {
                        (letter(report))
                        @if !report.contact.is_empty() { p { "Write back to " (report.contact) } }
                        form.stack method="post" {
                            input type="hidden" name="id" value=(report.id);
                            input type="hidden" name="package" value=(report.package);
                            label { "Version it is about" input name="version" value=(report.version); }
                            label { "What happens" select name="what" {
                                option value="answer" { "Nothing changes" }
                                option value="quarantine" { "Refuse this release for everyone" }
                                option value="release" { "Let this release out" }
                                option value="allow-name" { "Allow this name" }
                                option value="block" { "Stop passing on this npm package" }
                                option value="unblock" { "Pass on this npm package again" }
                            } }
                            label { "Reason, which they will read" textarea name="reason" required minlength="10" {} }
                            button { "Answer" }
                        }
                    }
                }
                h2 { "Held releases (" (held.len()) ")" }
                @if held.is_empty() { p { "None." } }
                @for (package, version, reason) in &held {
                    section {
                        p { a href={ "/-/p/" (package) "?v=" (version) } { (package) "@" (version) } ": " (reason) }
                        form.inline method="post" {
                            input type="hidden" name="package" value=(package);
                            input type="hidden" name="version" value=(version);
                            input name="reason" placeholder="Reason" aria-label="Reason" required;
                            button name="what" value="release" { "Let it out" }
                            button.danger name="what" value="quarantine" { "Refuse it" }
                        }
                    }
                }
                h2 { "Names and accounts" }
                form.stack method="post" {
                    label { "Account or @scope" input name="package" required; }
                    label { "New owner, for a handover" input name="to"; }
                    label { "Reason" input name="reason" required; }
                    div {
                        button.plain name="what" value="hand-over" { "Hand over the scope" } " "
                        button.plain name="what" value="allow-name" { "Allow a name that npm has or that looks like another" } " "
                        button.danger name="what" value="suspend" { "Suspend the account" } " "
                        button.plain name="what" value="unsuspend" { "Lift a suspension" }
                    }
                }
                h2 { "Answered" }
                @for report in done.iter().take(20) { (letter(report)) }
            },
        ))
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Act {
    id: Option<i64>,
    what: String,
    package: String,
    version: String,
    reason: String,
    to: String,
}

async fn act(State(app): State<Arc<App>>, headers: HeaderMap, Form(form): Form<Act>) -> Response {
    shown(&app, &headers, || {
        from_here(&app, &headers)?;
        let person = app.signed_in(&headers)?;
        if !person.admin {
            return Err(fail(
                StatusCode::NOT_FOUND,
                "there is nothing at this address",
            ));
        }
        let (package, version) = (form.package.trim(), form.version.trim());
        let whole = if version.is_empty() { "*" } else { version };
        let outcome = match form.what.as_str() {
            "answer" => "Nothing changes",
            "quarantine" => {
                app.decide(
                    &person,
                    package,
                    version,
                    ReleaseState::Quarantined,
                    &form.reason,
                )?;
                "This release is refused for everyone"
            }
            "release" => {
                app.decide(&person, package, version, ReleaseState::Normal, "")?;
                "This release is available"
            }
            "block" => {
                if app.db.read(|db| store::package(db, package))?.is_some() {
                    return Err(fail(
                        StatusCode::BAD_REQUEST,
                        "that package is published here, so refuse the release instead",
                    ));
                }
                app.block(&person, package, whole, Some(&form.reason))?;
                "It is no longer passed on"
            }
            "unblock" => {
                app.block(&person, package, whole, None)?;
                "It is passed on again"
            }
            "allow-name" => {
                app.allow_name(&person, package)?;
                "This name is allowed"
            }
            "hand-over" => {
                app.hand_over(&person, package, form.to.trim(), &form.reason)?;
                "Handed over"
            }
            "suspend" => {
                app.suspend(&person, package, Some(&form.reason))?;
                "Suspended"
            }
            "unsuspend" => {
                app.suspend(&person, package, None)?;
                "Suspension lifted"
            }
            _ => return Err(fail(StatusCode::BAD_REQUEST, "that button is not known")),
        };
        if let Some(id) = form.id {
            app.answer_report(&person, id, outcome, &form.reason)?;
        }
        Ok(go("/-/desk"))
    })
}
