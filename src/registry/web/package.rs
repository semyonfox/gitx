use std::{collections::HashMap, sync::Arc};

use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use maud::{Markup, PreEscaped, html};
use serde::Deserialize;

use super::{copy, day, from_here, go, page, rows, shown};
use crate::{
    registry::{
        App,
        api::fail,
        people::{self, Person},
        store::{self, Package, Release, State as ReleaseState, missing},
    },
    tool::{count, size},
};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/-/p/{scope}/{name}", get(package))
        .route("/-/p/{scope}/{name}/change", post(change))
        .route("/-/u/{name}", get(author))
}

fn badge(release: &Release) -> Markup {
    html! {
        @if release.state != ReleaseState::Normal { span.tag { (release.state.as_str()) } }
    }
}

/// The release a page is about: the one asked for, or the newest.
pub fn chosen<'a>(
    all: &'a [Release],
    version: Option<&String>,
    decides: bool,
) -> Option<&'a Release> {
    match version {
        Some(version) => all.iter().find(|release| release.version == *version),
        None => all
            .iter()
            .rev()
            .find(|release| release.state.listed())
            .or_else(|| all.last()),
    }
    // a release that waits for review is only for its owners and the desk
    .filter(|release| release.state != ReleaseState::Held || decides)
}

async fn package(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path((scope, name)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    shown(&app, &headers, || {
        let person = app.may_read(&headers)?;
        let name = format!("{scope}/{name}");
        let package = app
            .own(person.as_ref(), &name)?
            .ok_or_else(|| missing(&name))?;
        let (all, team, used) = app.db.read(|db| {
            Ok((
                store::releases(db, &name)?,
                store::members(db, &package.scope)?,
                store::downloads(db, &name, None)?,
            ))
        })?;
        let on_team = person
            .as_ref()
            .is_some_and(|person| team.iter().any(|(member, _)| *member == person.name));
        let decides = app.decides(&package.scope, person.as_ref())?;
        let release = chosen(&all, query.get("v"), decides).ok_or_else(|| missing(&name))?;
        let mut audits = app.audits(&name)?;
        audits.retain(|(version, _)| chosen(&all, Some(version), decides).is_some());
        let manifest = &release.manifest;
        let text = |key: &str| manifest[key].as_str().unwrap_or_default().to_string();
        let commands: Vec<&String> = manifest["bin"]
            .as_object()
            .into_iter()
            .flat_map(serde_json::Map::keys)
            .collect();
        let needs = manifest["dependencies"]
            .as_object()
            .map_or(0, serde_json::Map::len);
        let scripts: Vec<(&str, &str)> = ["preinstall", "install", "postinstall"]
            .into_iter()
            .filter_map(|script| Some((script, manifest["scripts"][script].as_str()?)))
            .collect();
        let bare = name.strip_prefix('@').unwrap_or(&name);
        let url = &app.config.url;
        // GitX waits a day with a release nobody named, so name a young one
        let young = crate::time::unix_now().saturating_sub(release.published) < 86_400;
        let pin = if young || query.contains_key("v") {
            format!("@{}", release.version)
        } else {
            String::new()
        };
        let body = html! {
            h1 { (name) " " span.quiet { (release.version) } @if package.private { span.tag { "private" } } }
            p.lead { (manifest["description"].as_str().unwrap_or("No description")) }
            @if release.state != ReleaseState::Normal {
                p.notice.bad[release.state == ReleaseState::Quarantined] role="note" {
                    strong { "This release is " (release.state.as_str()) ". " } (release.reason)
                }
            }
            @if release.state.listed() {
                h2 { "Use it" }
                @if commands.is_empty() {
                    (copy(&format!("npm install {name} --{}:registry={url}", package.scope)))
                } @else {
                    (copy(&format!("gitx run gitx:{bare}{pin}")))
                    p { "The first time on a computer, " @if package.private { "sign in" } @else { "say where such names come from" } ":" }
                    (copy(&format!("gitx {} {url}", if package.private { "login" } else { "source use" })))
                }
                details {
                    summary { "With npm, pnpm, Yarn or Bun" }
                    p { "Add this line to " code { ".npmrc" } " in your project, then install as usual. npm, pnpm and Bun read it." }
                    (copy(&format!("{}:registry={url}/", package.scope)))
                    p { "Yarn keeps it in " code { ".yarnrc.yml" } " instead." }
                    (copy(&format!("yarn config set npmScopes.{}.npmRegistryServer {url}", package.scope.trim_start_matches('@'))))
                }
            }
            h2 { "Who and what" }
            dl {
                dt { "Published" }
                dd { (day(release.published)) " by " a href={ "/-/u/" (release.publisher) } { (release.publisher) } ", with the key “" (release.how) "”" }
                dt { "Team" }
                dd { @for (index, (member, role)) in team.iter().filter(|(_, role)| role != "reader").enumerate() {
                    @if index > 0 { ", " }
                    a href={ "/-/u/" (member) } { (member) } @if role == "publisher" { " (publisher)" }
                } }
                dt { "Size" } dd { (size(release.size)) " to download, " (size(release.changes.size)) " unpacked" }
                dt { "Files" } dd { a href={ "/-/p/" (name) "/files?v=" (release.version) } { "Read them" } }
                dt { "Signed" } dd { "By this registry. GitX checks that before anything runs" }
                dt { "Needs" } dd { @if needs == 0 { "Nothing else" } @else { (count(needs, "package")) } }
                dt { "Runs while installing" }
                dd { @if scripts.is_empty() { "Nothing" } @else { @for (script, what) in &scripts { div { (script) ": " code { (what) } } } } }
                @if !commands.is_empty() { dt { "Commands" } dd { @for command in &commands { code { (command) } " " } } }
                @if !text("license").is_empty() { dt { "Licence" } dd { (text("license")) } }
                @if let Some(link) = manifest["repository"]["url"].as_str().or(manifest["repository"].as_str()) { dt { "Source, as claimed" } dd { (link) } }
                dt { "Downloads" } dd { (used) }
            }
            h2 { "What changed" }
            (changes(release))
            h2 { "Audits" }
            @if audits.is_empty() {
                p { "Nobody has audited this package. The facts above are checked by the registry, but nobody has judged what the code does." }
            } @else {
                ul { @for (version, audit) in &audits {
                    li {
                        strong { (version) ": " (audit.result) } ". " (audit.what) ", checked by " (audit.checked_by) ". " (audit.summary)
                        br; small { "Signed by this registry on " (&audit.at[..10]) }
                    }
                } }
            }
            h2 { "Releases" }
            div.table { table {
                thead { tr { th { "Version" } th { "Date" } th { "By" } th { "Changes to know about" } } }
                tbody { @for release in all.iter().rev().filter(|release| release.state != ReleaseState::Held || decides) {
                    tr {
                        td { a href={ "?v=" (release.version) } { (release.version) } (badge(release)) }
                        td { (day(release.published)) }
                        td { (release.publisher) }
                        td { @if release.changes.notable.is_empty() { "None" } @else { (release.changes.notable.join(", ")) } }
                    }
                } }
            } }
            @if on_team { (controls(&app, &package, release, person.as_ref())?) }
            p { a href={ "/-/report?package=" (name) "&version=" (release.version) } { "Report this package" } }
            @if let Some(readme) = manifest["readme"].as_str().filter(|text| !text.trim().is_empty()) {
                article.readme { (markdown(readme)) }
            }
        };
        Ok(page(&app, person.as_ref(), &name, &body))
    })
}

fn changes(release: &Release) -> Markup {
    let changes = &release.changes;
    let Some(since) = &changes.since else {
        return html! { p { "This is the first release." } };
    };
    let list = |title: &str, files: &[String]| {
        html! { @if !files.is_empty() {
            details { summary { (count(files.len(), "file")) " " (title) } ul { @for file in files { li { code { (file) } } } } }
        } }
    };
    html! {
        p { "Compared with " (since) ":" }
        @if changes.notable.is_empty() {
            p { "Same publisher, scripts, dependencies and commands." }
        } @else {
            ul { @for line in &changes.notable { li { (line) } } }
        }
        (list("added", &changes.added))
        (list("changed", &changes.changed))
        (list("removed", &changes.removed))
    }
}

fn controls(
    app: &App,
    package: &Package,
    release: &Release,
    person: Option<&Person>,
) -> crate::error::Result<Markup> {
    let Some(person) = person.filter(|person| person.can == people::Can::Manage) else {
        return Ok(html! {});
    };
    let owner = people::role(&app.db, &package.scope, person.id)?.as_deref() == Some("owner");
    let trusted = app.trusted(&package.name)?;
    let action = format!("/-/p/{}/change", package.name);
    Ok(html! {
        h2 { "Manage" }
        @if release.state == ReleaseState::Normal || release.state == ReleaseState::Discouraged {
            form.inline method="post" action=(action) {
                input type="hidden" name="version" value=(release.version);
                label.hidden for="why" { "Why" }
                input #why name="reason" placeholder="Why, for people who have it" required;
                button.plain name="what" value="warn" { "Add a warning" }
                @if owner { button.danger name="what" value="take-back" { "Take back " (release.version) } }
            }
        }
        @if owner && release.state == ReleaseState::Withdrawn {
            form method="post" action=(action) {
                input type="hidden" name="version" value=(release.version);
                button.plain name="what" value="restore" { "Bring " (release.version) " back" }
            }
        }
        @if matches!(release.state, ReleaseState::Held | ReleaseState::Quarantined) {
            p { a href={ "/-/report?kind=appeal&package=" (package.name) "&version=" (release.version) } { "Appeal" } }
        }
        @if owner {
            h3 { "Who can see it" }
            form method="post" action=(action) {
                @if package.private { button.plain name="what" value="public" { "Make it public" } }
                @else { button.plain name="what" value="private" { "Make it private" } }
            }
            @if !app.config.ci_issuers.is_empty() {
                h3 { "Publish from CI without a saved token" }
                @for [issuer, repository, workflow] in &trusted {
                    form.inline method="post" action=(action) {
                        span { code { (repository) } " " code { (workflow) } }
                        input type="hidden" name="issuer" value=(issuer);
                        input type="hidden" name="repository" value=(repository);
                        input type="hidden" name="workflow" value=(workflow);
                        button.danger name="what" value="distrust" { "Remove" }
                    }
                }
                form.stack method="post" action=(action) {
                    label { "CI host" select name="issuer" { @for issuer in &app.config.ci_issuers { option { (issuer) } } } }
                    label { "Repository" input name="repository" placeholder="owner/repo" required; }
                    label { "Workflow file" input name="workflow" placeholder="release.yml" required; }
                    button.plain name="what" value="trust" { "Trust this job" }
                }
            }
        }
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Change {
    what: String,
    version: String,
    reason: String,
    issuer: String,
    repository: String,
    workflow: String,
}

async fn change(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path((scope, name)): Path<(String, String)>,
    Form(form): Form<Change>,
) -> Response {
    shown(&app, &headers, || {
        from_here(&app, &headers)?;
        let person = app.signed_in(&headers)?;
        let name = format!("{scope}/{name}");
        let package = app
            .own(Some(&person), &name)?
            .ok_or_else(|| missing(&name))?;
        let job = [
            form.issuer.as_str(),
            form.repository.as_str(),
            form.workflow.as_str(),
        ];
        match form.what.as_str() {
            "warn" => app.warn_about(&person, &name, &form.version, &form.reason)?,
            "take-back" => {
                app.take_back(&person, &name, &form.version, &form.reason, true)?;
            }
            "restore" => app.restore(&person, &name, &form.version)?,
            "public" | "private" => app.set_private(&person, &package, form.what == "private")?,
            "trust" | "distrust" => app.set_trust(&person, &name, job, form.what == "distrust")?,
            _ => return Err(fail(StatusCode::BAD_REQUEST, "that button is not known")),
        }
        let version = if form.version.is_empty() {
            String::new()
        } else {
            format!("?v={}", urlencoding::encode(&form.version))
        };
        Ok(go(&format!("/-/p/{name}{version}")))
    })
}

async fn author(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    shown(&app, &headers, || {
        let person = app.may_read(&headers)?;
        let found = app.db.read(|db| {
            db.query_row(
                "SELECT about, proof, created, suspended FROM account WHERE name = ?1",
                [&name],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .map(Some)
            .or_else(|error| {
                if error == rusqlite::Error::QueryReturnedNoRows {
                    Ok(None)
                } else {
                    Err(error)
                }
            })
        })?;
        let (about, proof, joined, suspended) = found
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, "there is nobody by that name here"))?;
        let scopes: Vec<String> = app.db.read(|db| {
            db.prepare("SELECT scope FROM member JOIN account ON account.id = account WHERE account.name = ?1 AND role <> 'reader'")?
                .query_map([&name], |row| row.get(0))?
                .collect()
        })?;
        let mut theirs = app.find("", person.as_ref(), usize::MAX)?;
        theirs.retain(|(package, ..)| scopes.contains(&package.scope));
        Ok(page(
            &app,
            person.as_ref(),
            &name,
            &html! {
                h1 { (name) }
                @if !about.is_empty() { p.lead { (about) } }
                @if let Some(reason) = suspended { p.notice.bad { strong { "This account is suspended. " } (reason) } }
                dl {
                    dt { "Here since" } dd { (day(joined.unsigned_abs())) }
                    dt { "Checked identity" }
                    dd { @if proof.is_empty() { "None. Anyone can choose a name" } @else { (proof) } }
                }
                h2 { "Packages" }
                @if theirs.is_empty() { p { "None yet." } } @else { (rows(&theirs)) }
            },
        ))
    })
}

/// Text from strangers. Raw HTML and pictures are left out, and links only go
/// to web pages.
fn markdown(text: &str) -> Markup {
    use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd};
    let events = Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH)
        .filter_map(|event| match event {
            Event::Html(_)
            | Event::InlineHtml(_)
            | Event::Start(Tag::Image { .. } | Tag::HtmlBlock)
            | Event::End(TagEnd::Image | TagEnd::HtmlBlock) => None,
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let safe = dest_url.starts_with("https://") || dest_url.starts_with("http://");
                let dest_url = if safe {
                    dest_url
                } else {
                    CowStr::from("#main")
                };
                Some(Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                }))
            }
            // the page already has its own first heading
            Event::Start(Tag::Heading {
                level,
                id,
                classes,
                attrs,
            }) => Some(Event::Start(Tag::Heading {
                level: lower(level),
                id,
                classes,
                attrs,
            })),
            Event::End(TagEnd::Heading(level)) => Some(Event::End(TagEnd::Heading(lower(level)))),
            other => Some(other),
        });
    let mut out = String::new();
    pulldown_cmark::html::push_html(&mut out, events);
    PreEscaped(out)
}

fn lower(level: pulldown_cmark::HeadingLevel) -> pulldown_cmark::HeadingLevel {
    use pulldown_cmark::HeadingLevel::{H1, H2, H3, H4};
    match level {
        H1 => H2,
        H2 => H3,
        _ => H4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_readme_cannot_bring_scripts_or_strange_links() {
        let page = markdown("# Hi\n<script>alert(1)</script>\n\n<img src=x onerror=y> [a](javascript:alert(1)) [b](https://b.example) ![p](https://t.example/p.gif)").into_string();
        assert!(!page.contains("<script"), "{page}");
        assert!(!page.contains("onerror"), "{page}");
        assert!(!page.contains("javascript:"), "{page}");
        assert!(!page.contains("p.gif"), "{page}");
        assert!(page.contains("https://b.example"), "{page}");
    }
}
