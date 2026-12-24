//! What differs between the version you accepted and a new one, and which of
//! it a person should see first.

use super::{
    model::{Change, Proof, Resolved, count, size},
    newcomers,
};

/// What differs between the version you accepted and a new one.
pub fn changes(old: &Resolved, new: &Resolved) -> Vec<Change> {
    let mut found = Vec::new();
    let mut add = |kind: &str, risky: bool, text: String| {
        found.push(Change {
            kind: kind.to_string(),
            risky,
            text,
        });
    };
    let (before, after) = (&old.facts, &new.facts);
    match (&before.publisher.name, &after.publisher.name) {
        (Some(old), Some(new)) if old != new => {
            // anyone can write any author, so a new one there proves nothing
            if after.publisher.proof == Proof::Claimed {
                add(
                    "author",
                    false,
                    format!(
                        "the author it names is now {new}, was {old}. The source checks neither"
                    ),
                );
            } else {
                let same_team = after.publisher.is_known_to(&before.publisher);
                let note = if same_team {
                    ". Both are on its team"
                } else {
                    ""
                };
                add(
                    "publisher",
                    !same_team,
                    format!("published by {new}, was {old}{note}"),
                );
            }
        }
        (Some(old), None) => add(
            "publisher",
            true,
            format!("the source no longer says who published it, was {old}"),
        ),
        _ => {}
    }
    // archives often have the version in every path, which is not news
    let place = |resolved: &Resolved, value: &str| {
        let number = resolved
            .contents
            .version
            .trim_start_matches(|c: char| !c.is_ascii_digit());
        if number.is_empty() {
            value.to_string()
        } else {
            value.replace(number, "*")
        }
    };
    let (was, is) = (old, new);
    // only the command you use is started, so the others are news and no risk
    let used = |kind: &str, name: &str| kind == "script" || name == is.command;
    for (kind, label, old, new) in [
        (
            "script",
            "install script",
            &before.install_scripts,
            &after.install_scripts,
        ),
        (
            "command",
            "command",
            &before.command_files,
            &after.command_files,
        ),
    ] {
        for (name, value) in new {
            match old.get(name) {
                None => add(
                    kind,
                    kind == "script",
                    format!("new {label} {name}: {value}"),
                ),
                Some(previous) if place(was, previous) != place(is, value) => add(
                    kind,
                    kind == "script",
                    format!("{label} {name} changed: {previous} -> {value}"),
                ),
                _ => {}
            }
        }
        for name in old.keys().filter(|name| !new.contains_key(*name)) {
            add(
                kind,
                kind == "command" && used(kind, name),
                format!("{label} {name} removed"),
            );
        }
    }
    if new.contents.builds && !old.contents.builds {
        add("builds", true, "now runs code to build".to_string());
    }
    let names = |resolved: &Resolved| -> std::collections::BTreeSet<String> {
        resolved
            .contents
            .packages
            .iter()
            .map(|package| package.name.clone())
            .collect()
    };
    let (old_names, new_names) = (names(old), names(new));
    let list = |names: Vec<&String>| {
        let shown: Vec<_> = names.iter().take(5).map(|name| name.as_str()).collect();
        let more = names.len().saturating_sub(5);
        let tail = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        format!("{}{tail}", shown.join(", "))
    };
    let added: Vec<_> = new_names.difference(&old_names).collect();
    if !added.is_empty() {
        let young = newcomers::among(&new.contents.tool, &added);
        let (risky, text) = match young.first() {
            None => (
                false,
                format!("{}, all known for months", list(added.clone())),
            ),
            Some(first) => (true, format!("{}. {first}", list(added.clone()))),
        };
        add(
            "packages",
            risky,
            format!("{}: {text}", count(added.len(), "new package")),
        );
    }
    let removed: Vec<_> = old_names.difference(&new_names).collect();
    if !removed.is_empty() {
        add(
            "packages",
            false,
            format!(
                "{} gone: {}",
                count(removed.len(), "package"),
                list(removed)
            ),
        );
    }
    if let (Some(old), Some(new)) = (before.download_bytes, after.download_bytes)
        && new > old.saturating_mul(2)
        && new - old > 1_000_000
    {
        add(
            "size",
            false,
            format!("download grew from {} to {}", size(old), size(new)),
        );
    }
    if before.licence != after.licence {
        add(
            "licence",
            false,
            format!(
                "licence {} -> {}",
                before.licence.as_deref().unwrap_or("unknown"),
                after.licence.as_deref().unwrap_or("unknown")
            ),
        );
    }
    found
}
