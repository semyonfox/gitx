//! What the page shows. Each part reads the same answer its command gives.

use axum::response::Html;
use maud::{DOCTYPE, Markup, html};
use serde_json::Value;

use crate::{
    error::{NodgetError, Result},
    tool::{self, manage, waiting},
};

pub fn read(answer: Result<String>) -> Result<Value> {
    serde_json::from_str(&answer?).map_err(|source| NodgetError::Json {
        context: "reading an answer".to_string(),
        source,
    })
}

pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

pub fn bytes(value: &Value) -> String {
    tool::size(value.as_u64().unwrap_or(0))
}

pub fn shell(body: &Markup, open: bool) -> Html<String> {
    let page = html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                meta name="color-scheme" content="light dark";
                title { "Nodget on this computer" }
                link rel="stylesheet" href="site.css";
                @if open { script src="page.js" defer {} }
            }
            body {
                a.skip href="#main" { "Skip to the page" }
                @if open {
                    header {
                        a.brand href="./" { "Nodget on this computer" }
                        nav aria-label="Sections" {
                            a href="#waiting" { "Waiting" } a href="#tools" { "Tools" } a href="#approvals" { "Approvals" }
                            a href="#space" { "Space" } a href="#settings" { "Settings" }
                        }
                        form.inline method="post" action="close" { button.plain { "Close" } }
                    }
                }
                main #main { (body) }
            }
        }
    };
    Html(page.into_string())
}

/// A form of one button. The command it stands for is beside it.
fn button(action: &str, name: &str, about: &str, label: &str, class: &str) -> Markup {
    html! {
        form.inline method="post" action="do" {
            input type="hidden" name="action" value=(action);
            input type="hidden" name="name" value=(name);
            button class=(class) aria-label=[(!about.is_empty()).then(|| format!("{label}, {about}"))] { (label) }
        }
    }
}

pub fn everything(message: Option<&(&str, bool, String)>) -> Result<Markup> {
    let asked = waiting::waiting()?;
    let tools = read(tool::list())?;
    let approvals = read(manage::approvals())?;
    let rules = read(manage::show_rules())?;
    let space = read(tool::prune(true))?;
    // what just happened is told where it was asked for
    let said = |section: &str| {
        let message = message.filter(|(about, _, _)| *about == section);
        html! { @if let Some((_, good, text)) = message {
            p #answer .notice.bad[!good] role="status" tabindex="-1" { (text) }
        } }
    };
    Ok(html! {
        h1 { "Nodget on this computer" }
        section aria-labelledby="waiting" {
            h2 #waiting { "Waiting for your answer" }
            (said("waiting"))
            @if asked.is_empty() {
                p.quiet { "Nothing. When an agent or a script plans something you have not approved, it shows up here." }
            } @else {
                p.quiet { (tool::ROUTINE) "." }
            }
            @for plan in &asked { (question(plan)) }
        }
        section aria-labelledby="tools" {
            h2 #tools { "Tools" }
            (said("tools"))
            (tools_table(&tools))
        }
        section aria-labelledby="approvals" {
            h2 #approvals { "Approvals" }
            (said("approvals"))
            (approvals_table(&approvals))
        }
        section aria-labelledby="space" {
            h2 #space { "Space" }
            (said("space"))
            p { "Installed tools use " strong { (bytes(&space["kept_bytes"])) } ". Another " strong { (bytes(&space["bytes"])) } " is saved but unused. Nodget cleans up by itself above " (bytes(&space["limit_bytes"])) "." }
            @if space["bytes"].as_u64() > Some(0) { (button("prune", "", "", "Free the unused space", "plain")) }
            p.quiet { "Same as " code { "nodget cache prune" } }
        }
        section aria-labelledby="settings" {
            h2 #settings { "Settings" }
            (said("settings"))
            (settings(&rules))
        }
    })
}

fn question(plan: &waiting::Waiting) -> Markup {
    html! {
        article.card aria-labelledby=(plan.id) {
            h3 id=(plan.id) { (plan.title) }
            @if !plan.careful.is_empty() {
                ul.notice { @for line in &plan.careful { li { (line) } } }
            }
            dl { @for (label, value) in &plan.rows { dt { (label) } dd { (value) } } }
            @if !plan.other.is_empty() {
                ul.quiet { @for line in &plan.other { li { (line) } } }
            }
            div.row {
                (button("yes", &plan.id, &plan.title, "Yes, this version", ""))
                (button("yes-updates", &plan.id, &plan.title, "Yes, and routine updates", "plain"))
                (button("no", &plan.id, &plan.title, "No", "danger"))
            }
            p.quiet { "Same as " code { "nodget approve " (plan.id) } }
        }
    }
}

fn tools_table(tools: &Value) -> Markup {
    html! {
        @if list(&tools["tools"]).next().is_none() {
            p.quiet { "Nothing installed. Find a tool with " code { "nodget search" } " and keep it with " code { "nodget install" } "." }
        } @else {
            div.table.stacks { table {
                thead { tr { th scope="col" { "Command" } th scope="col" { "Tool" } th scope="col" { "Version" } th scope="col" { "Do" } } }
                tbody { @for tool in list(&tools["tools"]) {
                    @let name = text(tool, "name");
                    tr {
                        th scope="row" { code { (name) } }
                        td { (text(tool, "tool")) }
                        td { (text(tool, "version")) @if let Some(previous) = tool["previous"].as_str() { br; small { "before: " (previous) } } }
                        td { div.row {
                            (button("check", name, name, "Check", "plain"))
                            (button("update", name, name, "Update", "plain"))
                            @if tool["previous"].is_string() { (button("undo", name, name, "Undo", "plain")) }
                            details { summary { "Remove" } (button("remove", name, name, "Yes, remove", "danger")) }
                        } }
                    }
                } }
            } }
            p.quiet { "Same as " code { "nodget update" } ", " code { "nodget undo" } " and " code { "nodget remove" } }
        }
    }
}

fn approvals_table(approvals: &Value) -> Markup {
    html! {
        @if list(&approvals["approvals"]).next().is_none() {
            p.quiet { "Nothing is approved yet." }
        } @else {
            div.table.stacks { table {
                thead { tr { th scope="col" { "Tool" } th scope="col" { "Version" } th scope="col" { "For" } th scope="col" { "When" } th scope="col" { "Do" } } }
                tbody { @for row in list(&approvals["approvals"]) {
                    tr {
                        th scope="row" { (text(row, "tool")) }
                        td { (text(row, "version")) }
                        td { @if text(row, "scope") == "exact" { "this version" } @else { "this and routine updates" } }
                        td { (text(row, "at").split('T').next().unwrap_or_default()) }
                        td { (button("forget", text(row, "tool"), text(row, "tool"), "Forget", "plain")) }
                    }
                } }
            } }
            p.quiet { "Same as " code { "nodget approvals --forget" } }
        }
    }
}

fn settings(rules: &Value) -> Markup {
    let choice = |key: &str, label: &str, now: &str, options: &[(&str, &str)]| {
        html! {
            form.stack method="post" action="do" {
                input type="hidden" name="action" value="set";
                input type="hidden" name="name" value=(key);
                label { (label)
                    select name="value" { @for (value, text) in options { option value=(value) selected[*value == now] { (text) } } }
                }
                button.plain aria-label={ "Save " (label) } { "Save" }
            }
        }
    };
    let number = |key: &str, label: &str, now: u64| {
        html! {
            form.stack method="post" action="do" {
                input type="hidden" name="action" value="set";
                input type="hidden" name="name" value=(key);
                label { (label) input type="number" name="value" min="0" required value=(now); }
                button.plain aria-label={ "Save " (label) } { "Save" }
            }
        }
    };
    let on = |yes: bool| if yes { "on" } else { "off" };
    html! {
        div.grid {
            (choice("default", "A tool you have not approved", text(rules, "default"), &[("ask", "Ask me"), ("deny", "Refuse it"), ("allow", "Allow it")]))
            (choice("yes-flag", "Scripts may approve with --yes", on(rules["yes_flag"].as_bool().unwrap_or(false)), &[("on", "Yes"), ("off", "No, only people")]))
            (choice("engine", "What unpacks npm tools", rules["engine"].as_str().unwrap_or("auto"), &[("auto", "The fastest here"), ("npm", "npm"), ("bun", "Bun"), ("pnpm", "pnpm")]))
            (number("wait-hours", "Hours to wait before using a new release", rules["min_age_hours"].as_u64().unwrap_or(24)))
            (number("cache-limit-mb", "Most space for unused files, in MB", rules["cache_limit_mb"].as_u64().unwrap_or(5000)))
        }
        h3 { "Rules" }
        @if list(&rules["rules"]).next().is_some() {
            ul { @for rule in list(&rules["rules"]) { @for tool in list(&rule["tools"]).filter_map(Value::as_str) {
                li { div.row {
                    span { (match text(rule, "answer") { "allow" => "Allow ", "deny" => "Refuse ", _ => "Always ask about " }) code { (tool) } }
                    (button("unrule", tool, tool, "Take back", "plain"))
                } }
            } } }
        }
        form.stack method="post" action="do" {
            input type="hidden" name="action" value="rule";
            label { "Names to match" input type="text" name="name" required placeholder="npm:prettier or pypi:*"; }
            label { "What to do"
                select name="value" { option value="deny" { "Refuse them" } option value="ask" { "Always ask" } option value="allow" { "Allow them" } }
            }
            button.plain { "Add rule" }
        }
        p.quiet { "Saved in " code { (text(rules, "path")) } ". Same as " code { "nodget rules" } }
    }
}
