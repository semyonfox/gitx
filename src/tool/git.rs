//! Tools described by a `nodget.toml` in a Git repository, fixed to a commit.

use std::{collections::BTreeMap, fs, path::Path};

use crate::{
    contract::{Stop, StopCode},
    display::{shell_quote, terminal_safe},
    error::Result,
    git, inspect,
    manifest::{MANIFEST_FILE, Manifest, resolve_entry},
    preflight::Severity,
    source::Source,
    time, toolchain,
};

use super::{
    adapter::{Options, choose_command},
    clean,
    files::FileCache,
    folder::{self, Prepared, Start},
    home,
    model::{
        Contents, Facts, FilePin, Notice, Proof, Publisher, Resolved, Runtime, Weight, digest_of,
        one_line,
    },
    spec::ToolRef,
};

const REMOTE: &str = "remote";
const ENTRY: &str = "entry";

pub fn resolve(tool: &ToolRef, options: &Options, cache: &FileCache) -> Result<Resolved> {
    let source = Source::parse(&tool.to_string())?;
    clean::hold(cache.paths())?;
    let checkout = git::checkout_source(cache.paths(), &source)?;
    let described = checkout.dir.join(MANIFEST_FILE);
    if !described.is_file() {
        let id = tool.id();
        let stop = |more: &str| {
            Stop::new(
                StopCode::NotFound,
                format!(
                    "{id} has no {MANIFEST_FILE}, so Nodget does not know how to start it{more}"
                ),
            )
        };
        return Err(match npm_name(&checkout.dir) {
            Some(name) => stop(&format!(
                ". Its package.json calls it `{}`, which npm may have",
                terminal_safe(&name)
            ))
            .next(format!(
                "nodget inspect {}",
                shell_quote(&format!("npm:{name}"))
            )),
            None => stop("").next(format!("nodget search {}", shell_quote(&tool.name))),
        }
        .into());
    }
    let manifest = Manifest::from_path(described)?;
    resolve_entry(&checkout.dir, &manifest.entry)?;
    runtime_program(&manifest.runtime)?;
    let command = choose_command(
        tool,
        std::slice::from_ref(&manifest.name),
        &manifest.name,
        options.command.as_deref(),
    )?;
    let notices = inspect::tool_warnings(&source, None, &manifest)
        .into_iter()
        .map(|warning| {
            let weight = match warning.severity {
                Severity::Caution => Weight::Info,
                Severity::Elevated | Severity::High => Weight::Warn,
                Severity::Deny => Weight::Refuse,
            };
            Notice::new("manifest", weight, warning.text)
        })
        .collect();
    let owner = checkout
        .remote
        .trim_end_matches(".git")
        .rsplit('/')
        .nth(1)
        .map(str::to_string);
    Ok(Resolved {
        command,
        contents: Contents {
            tool: tool.id(),
            version: checkout.commit.clone(),
            commands: vec![manifest.name.clone()],
            files: vec![FilePin {
                name: checkout.remote.clone(),
                digest: tree_digest(&checkout.dir)?,
            }],
            packages: Vec::new(),
            runtime: Some(Runtime {
                name: manifest.runtime.clone(),
                version: "any".to_string(),
            }),
            // a script has nothing in it that belongs to one system
            platform: "any".to_string(),
            scripts: false,
            builds: false,
            recipe: BTreeMap::from([
                (REMOTE.to_string(), checkout.remote.clone()),
                (ENTRY.to_string(), manifest.entry.clone()),
            ]),
        },
        locations: BTreeMap::new(),
        facts: Facts {
            publisher: Publisher {
                proof: if owner.is_some() {
                    Proof::Reported
                } else {
                    Proof::Unknown
                },
                name: owner,
                ..Publisher::default()
            },
            description: manifest.description.as_deref().map(one_line),
            download_bytes: Some(folder::bytes(&checkout.dir)),
            repository: Some(checkout.remote),
            readable: Some("yes".to_string()),
            command_files: BTreeMap::from([(manifest.name, manifest.entry)]),
            notices,
            limits: vec!["Git names the exact files, not who wrote them".to_string()],
            read_at: time::unix_now(),
            ..Facts::default()
        },
    })
}

/// The commit a prepared Git tool was copied from.
pub fn pinned(contents: &Contents) -> Option<Source> {
    let remote = contents.recipe.get(REMOTE)?;
    Source::parse(&format!("{remote}#{}", contents.version)).ok()
}

pub fn prepare(resolved: &Resolved, cache: &FileCache, root: &Path) -> Result<Prepared> {
    let contents = &resolved.contents;
    let recipe = |key: &str| {
        contents
            .recipe
            .get(key)
            .map(String::as_str)
            .unwrap_or_default()
    };
    let source = Source::parse(&format!("{}#{}", recipe(REMOTE), contents.version))?;
    clean::hold(cache.paths())?;
    let checkout = git::checkout_source(cache.paths(), &source)?;
    copy_tree(&checkout.dir, root)?;
    // the commit names what Git sent, this names what is in the cache now
    if contents.files.first().map(|file| file.digest.as_str()) != Some(&tree_digest(root)?) {
        return Err(Stop::new(
            StopCode::HashMismatch,
            format!(
                "the saved copy of {} is not what you approved",
                contents.tool
            ),
        )
        .next("nodget cache clear")
        .into());
    }
    let manifest = Manifest::from_path(root.join(MANIFEST_FILE))?;
    if manifest.entry != recipe(ENTRY) || contents.commands != [manifest.name.clone()] {
        return Err(Stop::new(
            StopCode::HashMismatch,
            format!(
                "the saved copy of {} is not the commit you approved",
                contents.tool
            ),
        )
        .into());
    }
    let entry = resolve_entry(root, &manifest.entry)?;
    let entry = entry
        .strip_prefix(root.canonicalize().map_err(home::io(root, "resolving"))?)
        .map_or_else(
            |_| manifest.entry.clone(),
            |path| path.display().to_string(),
        );
    let inside = format!("{{}}/{entry}");
    let mut args = Vec::new();
    if manifest.runtime == "bun" {
        // otherwise bun runs preloads and .env from the caller's folder
        fs::write(root.join(".nodget-bunfig.toml"), "").map_err(home::io(root, "writing in"))?;
        args.push("--config={}/.nodget-bunfig.toml".to_string());
        args.push("--no-env-file".to_string());
    }
    args.push(inside);
    let start = Start {
        program: runtime_program(&manifest.runtime)?,
        args,
    };
    Ok(Prepared {
        engine: "git".to_string(),
        commands: BTreeMap::from([(manifest.name, start)]),
        env: BTreeMap::new(),
    })
}

/// The npm package this repository would be, if it has commands.
fn npm_name(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dir.join("package.json")).ok()?;
    let package: serde_json::Value = serde_json::from_str(&text).ok()?;
    if package.get("bin").is_none() || package["private"] == true {
        return None;
    }
    package["name"].as_str().map(str::to_string)
}

fn tree_digest(dir: &Path) -> Result<String> {
    Ok(format!("tree:{}", digest_of(&folder::hash_tree(dir)?)))
}

/// Where the runtime is now.
fn runtime_program(runtime: &str) -> Result<String> {
    let names: &[&str] = match runtime {
        "node" => &["node"],
        "bun" => &["bun"],
        "deno" => &["deno"],
        "python" => &["python3", "python"],
        "shell" => &["sh"],
        other => {
            return Err(Stop::new(
                StopCode::CannotRunHere,
                format!("this Nodget cannot start `{other}` tools"),
            )
            .into());
        }
    };
    names
        .iter()
        .find_map(|name| toolchain::find_on_path(name))
        .map(|path| path.display().to_string())
        .ok_or_else(|| {
            Stop::new(
                StopCode::CannotRunHere,
                format!("this tool needs `{}`, which is not on PATH", names[0]),
            )
            .with("missing", [names[0]])
            .next(toolchain::how_to_get(names[0]))
            .into()
        })
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    for entry in fs::read_dir(from)
        .map_err(home::io(from, "reading"))?
        .flatten()
    {
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(home::io(&source, "reading"))?;
        if kind.is_dir() {
            fs::create_dir(&target).map_err(home::io(&target, "creating"))?;
            copy_tree(&source, &target)?;
        } else if kind.is_symlink() {
            let link = fs::read_link(&source).map_err(home::io(&source, "reading"))?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link, &target).map_err(home::io(&target, "linking"))?;
            #[cfg(not(unix))]
            let _ = link;
        } else {
            fs::copy(&source, &target).map_err(home::io(&target, "copying to"))?;
        }
    }
    Ok(())
}
