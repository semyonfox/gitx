use std::{
    fs,
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use super::{
    build::{Built, about, build},
    ci_token, read, send, signed,
};
use crate::{
    contract::{Stop, StopCode, answer, json_mode, stop},
    error::{NodgetError, Result},
    http,
    pack::{self, Changes},
    tool::{
        Hasher,
        home::{self, Home},
        logins::{self, Logins},
        npm::Registry,
        one_line, size,
        source::Login,
        sri_from_digest,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Where {
    Nodget,
    Npm,
    Both,
}

#[derive(Clone)]
pub struct Request {
    /// a folder, a script or a finished .tgz
    pub path: Option<PathBuf>,
    pub to: Where,
    pub private: Option<bool>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub tag: String,
    pub dry_run: bool,
    pub yes: bool,
    pub share_secrets: bool,
}

struct Before {
    version: Option<String>,
    /// who sees it now, if the registry has it
    private: Option<bool>,
    changes: Changes,
}

pub fn publish(request: &Request) -> Result<String> {
    let home = Home::open()?;
    let to_nodget = request.to != Where::Npm;
    let url = if to_nodget {
        Some(logins::default_url(&home)?)
    } else {
        None
    };
    let me = url
        .as_ref()
        .and_then(|url| Logins::load(&home).ok()?.registries.get(url)?.name.clone());
    let built = build(request, me.as_deref(), url.as_deref(), &home)?;
    let mut registry = match &url {
        Some(url) => Some(logins::registry(&home, url)?),
        None => None,
    };
    if let (Some(url), Some(known)) = (&url, &registry)
        && known.login().is_none()
        && let Some(token) = ci_token(url, &built.name)?
    {
        let login = Login::new(url, token);
        registry = known
            .key()
            .map(|key| Registry::private(url, Some(login)).signed_by(key.clone()));
    }
    let before = match &registry {
        Some(registry) => look_back(registry, &built, me.as_deref())?,
        None => Before {
            version: None,
            private: None,
            changes: Changes {
                size: built.pack.unpacked,
                ..Changes::default()
            },
        },
    };
    if let (Some(now), Some(asked)) = (before.private, request.private)
        && now != asked
    {
        let is = if now { "private" } else { "public" };
        return stop(
            StopCode::Refused,
            format!(
                "{} is {is}, and a release cannot change that. Nothing was sent. Change who can see it on its page first",
                built.name
            ),
        );
    }
    let private = before.private.or(request.private);
    let shown = preview(request, &built, &before, private, url.as_deref());
    let document = document(request, &built, &before, private, url.as_deref());
    if request.dry_run {
        return answer(&document, || format!("{shown}\nNothing was sent."));
    }
    if !built.pack.secrets.is_empty() && !request.share_secrets {
        return Err(Stop::new(
            StopCode::Refused,
            format!("{shown}\nNothing was sent, because of what looks like a secret"),
        )
        .with("plan", document)
        .next("remove the secret, change it where it is used, then run nodget publish again")
        .into());
    }
    if to_nodget
        && registry
            .as_ref()
            .is_none_or(|registry| registry.login().is_none())
    {
        return Err(
            Stop::new(StopCode::NeedsApproval, "sign in before publishing")
                .next(format!("nodget login {}", url.unwrap_or_default()))
                .into(),
        );
    }
    let private = agree(request, &shown, private, document)?;
    let mut done = json!({ "schema": "nodget.publish/1", "name": built.name, "version": built.version, "private": private });
    let mut lines = Vec::new();
    if let (Some(registry), Some(url)) = (&registry, &url) {
        let sent = upload(request, registry, url, &built, private)?;
        done["registry"] = json!(url);
        done["held"] = sent["held"].clone();
        if let Some(why) = sent["held"].as_str() {
            lines.push(format!(
                "{}@{} arrived and waits for a person, because {why}.",
                built.name, built.version
            ));
            lines.push(format!(
                "Nobody can install it from there until then. Its state is on {url}/-/account"
            ));
        } else {
            lines.push(format!(
                "Published {}@{} to {url}.",
                built.name, built.version
            ));
            lines.push(how_to_use(&built, url));
        }
        done["install"] = commands(&built, url);
    }
    if request.to != Where::Nodget {
        to_npm(request, &built, private)?;
        done["npm"] = json!(true);
        lines.push(format!(
            "Published {}@{} to npm.",
            built.name, built.version
        ));
    }
    answer(&done, || lines.join("\n"))
}

/// The same request, for a person to type.
fn again(request: &Request, private: Option<bool>) -> String {
    let mut line = vec!["nodget publish".to_string()];
    let mut add = |flag: &str, value: &str| {
        line.push(format!("{flag}{}", crate::display::shell_quote(value)));
    };
    if let Some(path) = &request.path {
        add("", &path.display().to_string());
    }
    for (flag, value) in [
        ("--name ", &request.name),
        ("--version ", &request.version),
        ("--description ", &request.description),
    ] {
        if let Some(value) = value {
            add(flag, value);
        }
    }
    if request.tag != "latest" {
        add("--tag ", &request.tag);
    }
    line.extend(
        match request.to {
            Where::Nodget => None,
            Where::Npm => Some("--to npm"),
            Where::Both => Some("--to both"),
        }
        .map(str::to_string),
    );
    line.extend(private.map(|private| if private { "--private" } else { "--public" }.to_string()));
    line.join(" ")
}

/// Whoever sends this has seen what becomes public.
fn agree(request: &Request, shown: &str, private: Option<bool>, document: Value) -> Result<bool> {
    let terminal =
        !json_mode() && std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    // what Nodget shows says nothing about the package on npm, and npm would
    // change that one to match
    let unsaid = private.is_some() && request.private.is_none() && request.to == Where::Both;
    if unsaid && !terminal {
        return Err(Stop::new(
            StopCode::NeedsApproval,
            "say who can see it on npm too, with --public or --private",
        )
        .with("plan", document)
        .next(again(request, private))
        .into());
    }
    if private.is_none() && !terminal {
        return Err(Stop::new(
            StopCode::NeedsApproval,
            "say who can see it, because this is its first release",
        )
        .with("plan", document)
        .next(format!(
            "{}  # anyone can see and install it",
            again(request, Some(false))
        ))
        .next(format!("{}  # only your team", again(request, Some(true))))
        .into());
    }
    if request.yes
        && !unsaid
        && crate::tool::yes_counts()?
        && let Some(private) = private
    {
        return Ok(private);
    }
    if !terminal {
        return Err(Stop::new(
            StopCode::NeedsApproval,
            "a person has to agree at a terminal before this is sent",
        )
        .with("plan", document)
        .next(again(request, private))
        .into());
    }
    eprintln!("{shown}");
    let ask = |question: &str| -> Result<String> {
        eprint!("{question} ");
        let mut line = String::new();
        std::io::stderr()
            .flush()
            .and_then(|()| std::io::stdin().read_line(&mut line))
            .map_err(|source| NodgetError::Io {
                context: "asking a question".to_string(),
                source,
            })?;
        Ok(line.trim().to_lowercase())
    };
    let private = match private {
        Some(private) => private,
        None => match ask("Who can see it? [e]veryone, [t]eam only:")?.as_str() {
            "e" | "everyone" => false,
            "t" | "team" => true,
            _ => return stop(StopCode::NeedsApproval, "nothing was sent"),
        },
    };
    let whom = if private { "your team" } else { "everyone" };
    if matches!(
        ask(&format!(
            "Publish it to {whom}? This version number can't be reused. [y/N]"
        ))?
        .as_str(),
        "y" | "yes"
    ) {
        Ok(private)
    } else {
        stop(StopCode::NeedsApproval, "nothing was sent")
    }
}

fn look_back(registry: &Registry, built: &Built, me: Option<&str>) -> Result<Before> {
    let first = || Changes {
        size: built.pack.unpacked,
        ..Changes::default()
    };
    let Some(about) = about(registry, &built.name)? else {
        return Ok(Before {
            version: None,
            private: None,
            changes: first(),
        });
    };
    let versions = about["versions"].as_array().cloned().unwrap_or_default();
    if let Some(used) = versions
        .iter()
        .find(|release| release["version"] == json!(built.version))
    {
        let day: String = used["published"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(10)
            .collect();
        return Err(Stop::new(
            StopCode::Refused,
            format!(
                "{}@{} was published on {day}, and a version number is never used twice",
                built.name, built.version
            ),
        )
        .next("npm version patch  # or raise the version in package.json")
        .into());
    }
    let private = about["private"].as_bool();
    let Some(newest) = versions
        .iter()
        .find(|release| !matches!(release["state"].as_str(), Some("held" | "quarantined")))
    else {
        return Ok(Before {
            version: None,
            private,
            changes: first(),
        });
    };
    let version = newest["version"].as_str().unwrap_or_default().to_string();
    let bare = built.name.rsplit('/').next().unwrap_or(&built.name);
    let address = format!("{}/{}/-/{bare}-{version}.tgz", registry.url, built.name);
    let answer = send(
        signed(http::client()?.get(address), registry),
        &registry.url,
    )?;
    let body = answer.bytes().map_err(|source| NodgetError::Http {
        context: "reading the last release".to_string(),
        source,
    })?;
    let old = pack::read(&body)?;
    let was = newest["publisher"].as_str().unwrap_or_default();
    let changes = pack::changes(Some((&version, &old, was)), &built.pack, me.unwrap_or(was));
    Ok(Before {
        version: Some(version),
        private,
        changes,
    })
}

fn preview(
    request: &Request,
    built: &Built,
    before: &Before,
    private: Option<bool>,
    url: Option<&str>,
) -> String {
    let mut lines = vec![format!("{} {}", built.name, built.version)];
    let place = match (request.to, url) {
        (Where::Npm, _) | (_, None) => "npm".to_string(),
        (Where::Nodget, Some(url)) => url.to_string(),
        (Where::Both, Some(url)) => format!("{url} and npm"),
    };
    lines.push(format!("  Goes to      {place}"));
    lines.push(format!(
        "  Seen by      {}",
        match private {
            Some(true) => "your team only",
            Some(false) => "everyone",
            None => "not chosen yet, use --public or --private",
        }
    ));
    lines.push(format!(
        "  Size         {} packed, {} unpacked",
        size(built.body.len() as u64),
        size(built.pack.unpacked)
    ));
    lines.push(format!("  Files        {}", built.pack.files.len()));
    for path in built.pack.files.keys().take(15) {
        lines.push(format!("    {}", one_line(path)));
    }
    if built.pack.files.len() > 15 {
        lines.push(format!("    and {} more", built.pack.files.len() - 15));
    }
    if let Some(version) = &before.version {
        let changes = &before.changes;
        lines.push(format!(
            "  Since {version}: {} added, {} changed, {} removed",
            changes.added.len(),
            changes.changed.len(),
            changes.removed.len()
        ));
        lines.extend(
            changes
                .notable
                .iter()
                .map(|line| format!("    {}", one_line(line))),
        );
    } else {
        lines.push("  First release".to_string());
    }
    for secret in &built.pack.secrets {
        lines.push(format!(
            "  WARNING      {} looks like {}",
            one_line(&secret.file),
            secret.what
        ));
    }
    lines.join("\n")
}

fn document(
    request: &Request,
    built: &Built,
    before: &Before,
    private: Option<bool>,
    url: Option<&str>,
) -> Value {
    json!({
        "schema": "nodget.publish-plan/1", "name": built.name, "version": built.version,
        "registry": url, "npm": request.to != Where::Nodget, "private": private,
        "packed_bytes": built.body.len(), "unpacked_bytes": built.pack.unpacked,
        "files": built.pack.files.keys().take(500).collect::<Vec<_>>(), "file_count": built.pack.files.len(),
        "secrets": built.pack.secrets, "changes": before.changes,
    })
}

fn upload(
    request: &Request,
    registry: &Registry,
    url: &str,
    built: &Built,
    private: bool,
) -> Result<Value> {
    let mut hasher = Hasher::for_digest(&format!("sha512:{}", "0".repeat(128)))?;
    hasher.update(&built.body);
    let digest = hasher.finish();
    let bare = built.name.rsplit('/').next().unwrap_or(&built.name);
    let file = format!("{}-{}.tgz", built.name, built.version);
    let mut document = built.pack.manifest.clone();
    document["dist"] = json!({ "integrity": sri_from_digest(&digest), "tarball": format!("{url}/{}/-/{bare}-{}.tgz", built.name, built.version) });
    let body = json!({
        "_id": built.name, "name": built.name, "access": if private { "restricted" } else { "public" },
        "dist-tags": { &request.tag: built.version }, "versions": { &built.version: document },
        "nodgetSecretsSeen": request.share_secrets,
        "_attachments": { file: { "content_type": "application/octet-stream", "data": STANDARD.encode(&built.body), "length": built.body.len() } },
    });
    let address = format!("{url}/{}", crate::npm::encode_package_name(&built.name));
    // it travels twice, to the registry and from there to its storage
    let patience = Duration::from_secs(120 + built.body.len() as u64 / 50_000);
    let put = http::client()?.put(address).timeout(patience).json(&body);
    read(send(signed(put, registry), url)?, url)
}

/// npm's own command does this, with the npm login you already have.
fn to_npm(request: &Request, built: &Built, private: bool) -> Result<()> {
    let file = tempfile::Builder::new()
        .suffix(".tgz")
        .tempfile()
        .map_err(home::io(Path::new("."), "making a file near"))?;
    fs::write(file.path(), &built.body).map_err(home::io(file.path(), "writing"))?;
    let mut command = crate::toolchain::command_on_path("npm").ok_or_else(|| {
        Stop::new(
            StopCode::CannotRunHere,
            "publishing to npm needs npm, which is not on PATH",
        )
    })?;
    let output = command
        .arg("publish")
        .arg(file.path())
        .args(["--access", if private { "restricted" } else { "public" }])
        .args(["--tag", &request.tag])
        .stdout(Stdio::null())
        .output()
        .map_err(home::io(file.path(), "running npm for"))?;
    if output.status.success() {
        return Ok(());
    }
    let first = if request.to == Where::Both {
        "It is on the Nodget registry, but npm refused it"
    } else {
        "npm refused it"
    };
    let mut stop = Stop::new(
        StopCode::Refused,
        format!(
            "{first}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    );
    if request.to == Where::Both {
        let only = Request {
            to: Where::Npm,
            // what was filled in for the first registry has to stay the same
            name: Some(built.name.clone()),
            version: Some(built.version.clone()),
            ..request.clone()
        };
        stop = stop.next(format!(
            "{}  # tries only npm again",
            again(&only, Some(private))
        ));
    }
    Err(stop.into())
}

fn commands(built: &Built, url: &str) -> Value {
    let scope = built.name.split('/').next().unwrap_or_default();
    let bare = built.name.trim_start_matches('@');
    let has_command = built.pack.manifest["bin"].is_object();
    json!({
        "nodget": if has_command { format!("nodget run nodget:{bare}@{}", built.version) } else { format!("npm install {} --{scope}:registry={url}", built.name) },
        "npm": format!("npm install {} --{scope}:registry={url}", built.name),
        "npmrc": format!("{scope}:registry={url}/"),
    })
}

fn how_to_use(built: &Built, url: &str) -> String {
    let commands = commands(built, url);
    let text = |key: &str| commands[key].as_str().unwrap_or_default().to_string();
    let mut lines = Vec::new();
    if built.pack.manifest["bin"].is_object() {
        lines.push(format!("Run it:       {}", text("nodget")));
    }
    lines.push(format!("With npm:     {}", text("npm")));
    lines.push(format!("pnpm and Bun: put {} in .npmrc", text("npmrc")));
    lines.push(format!("On the web:   {url}/-/p/{}", built.name));
    lines.push(format!(
        "Changed your mind? Within 72 hours: nodget unpublish nodget:{}@{}",
        built.name.trim_start_matches('@'),
        built.version
    ));
    lines.join("\n")
}
