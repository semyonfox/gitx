//! `nodget login`, `nodget publish` and `nodget unpublish`.

use std::{
    env,
    io::IsTerminal,
    path::PathBuf,
    time::{Duration, Instant},
};

use reqwest::blocking::{RequestBuilder, Response};
use serde_json::{Value, json};

use crate::{
    contract::{Stop, StopCode, answer, json_mode, stop},
    error::{NodgetError, Result},
    http,
    tool::{
        home::Home,
        logins::{self, Logins, Saved},
        npm::Registry,
        recall::Standing,
    },
};

mod build;
mod publish;
mod script;

pub use publish::{Request as PublishRequest, Where, publish};

/// Send a request and turn whatever the registry says into a reason a person
/// can act on.
fn send(request: RequestBuilder, url: &str) -> Result<Response> {
    let answer = request.send().map_err(|_| {
        Stop::new(
            StopCode::SourceUnreachable,
            format!("could not reach {url}"),
        )
    })?;
    let status = answer.status();
    if status.is_success() {
        return Ok(answer);
    }
    let body: Value = answer.json().unwrap_or_default();
    let said = body["error"]
        .as_str()
        .map_or_else(|| format!("{url} answered {status}"), crate::tool::one_line);
    let code = match status.as_u16() {
        401 => StopCode::NeedsApproval,
        403 | 409 => StopCode::Refused,
        404 => StopCode::NotFound,
        _ => StopCode::SourceUnreachable,
    };
    let stop = Stop::new(code, said);
    Err(if code == StopCode::NeedsApproval {
        stop.next(format!("nodget login {url}"))
    } else {
        stop
    }
    .into())
}

fn read(answer: Response, url: &str) -> Result<Value> {
    answer.json().map_err(|_| {
        Stop::new(
            StopCode::SourceUnreachable,
            format!("{url} gave an answer Nodget cannot read"),
        )
        .into()
    })
}

pub struct LoginRequest {
    pub url: Option<String>,
    /// read an account key from standard input instead of opening a page
    pub key_from_input: Option<String>,
    pub no_browser: bool,
}

pub fn login(request: &LoginRequest) -> Result<String> {
    let home = Home::open()?;
    let url = match &request.url {
        Some(url) => logins::tidy_url(url)?,
        None => logins::default_url(&home)?,
    };
    let key = logins::ask_key(&url)?;
    if let Some(known) = Logins::load(&home)?.registries.get(&url)
        && known.key.keyid != key.keyid
    {
        return Err(Stop::new(
            StopCode::HashMismatch,
            format!("{url} now signs with another key than it did before. Ask whoever runs it whether they changed it"),
        )
        .next(format!("nodget logout {url}  # forgets the old key"))
        .into());
    }
    let token = match &request.key_from_input {
        Some(name) => {
            // signing in on the page takes a person already
            logins::may_move(&home, &url)?;
            with_key(&url, name)?
        }
        None => with_browser(&url, request.no_browser)?,
    };
    let who = read(
        send(
            http::client()?
                .get(format!("{url}/-/whoami"))
                .bearer_auth(&token),
            &url,
        )?,
        &url,
    )?;
    let name = who["username"].as_str().unwrap_or_default().to_string();
    let saved = Saved {
        name: Some(name.clone()),
        token: Some(token),
        key,
    };
    Logins::change(&home, |logins| {
        logins.registries.insert(url.clone(), saved);
        logins.default = Some(url.clone());
    })?;
    answer(
        &json!({ "schema": "nodget.login/1", "registry": url, "name": name, "next": ["nodget publish --dry-run"] }),
        || {
            format!(
                "Signed in to {url} as {name}.\nNames such as nodget:{name}/tool now come from there."
            )
        },
    )
}

fn with_key(url: &str, name: &str) -> Result<String> {
    let mut key = String::new();
    std::io::stdin()
        .read_line(&mut key)
        .map_err(|source| NodgetError::Io {
            context: "reading the account key".to_string(),
            source,
        })?;
    let body = json!({ "name": name, "password": key.trim() });
    let request = http::client()?
        .put(format!("{url}/-/user/org.couchdb.user:{name}"))
        .json(&body);
    let answer = read(send(request, url)?, url)?;
    answer["token"].as_str().map(str::to_string).ok_or_else(|| {
        Stop::new(
            StopCode::SourceUnreachable,
            format!("{url} did not give a token"),
        )
        .into()
    })
}

const WAIT: Duration = Duration::from_secs(9 * 60);

fn with_browser(url: &str, no_browser: bool) -> Result<String> {
    let machine = crate::toolchain::command_on_path("hostname")
        .and_then(|mut command| command.output().ok())
        .map(|output| crate::tool::one_line(&String::from_utf8_lossy(&output.stdout)))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "a computer".to_string());
    let asked = read(
        send(
            http::client()?
                .post(format!("{url}/-/v1/login"))
                .json(&json!({ "hostname": machine })),
            url,
        )?,
        url,
    )?;
    let (Some(page), Some(done)) = (asked["loginUrl"].as_str(), asked["doneUrl"].as_str()) else {
        return stop(
            StopCode::SourceUnreachable,
            format!("{url} did not say where to sign in"),
        );
    };
    // the registry must not send people or the token request somewhere else
    if [page, done]
        .iter()
        .any(|address| !address.starts_with(&format!("{url}/")))
    {
        return stop(
            StopCode::Refused,
            format!("{url} tried to send you to another site to sign in"),
        );
    }
    eprintln!("Open this page to sign in:\n\n  {page}\n\nWaiting for you…");
    if !no_browser && !json_mode() && std::io::stderr().is_terminal() {
        open_page(page);
    }
    let started = Instant::now();
    while started.elapsed() < WAIT {
        let answer = send(http::client()?.get(done), url)?;
        if answer.status() == reqwest::StatusCode::ACCEPTED {
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        if let Some(token) = read(answer, url)?["token"].as_str() {
            return Ok(token.to_string());
        }
        return stop(
            StopCode::SourceUnreachable,
            format!("{url} did not give a token"),
        );
    }
    stop(
        StopCode::NeedsApproval,
        "nobody signed in on that page, so nothing changed",
    )
}

pub(crate) fn open_page(page: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    if let Some(mut command) = crate::toolchain::command_on_path(opener) {
        // the address is on screen as well, so a failure here costs nothing
        let _ = command
            .arg(page)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

/// What the registry says today about a version somebody has.
pub(crate) fn standing(registry: &Registry, name: &str, version: &str) -> Result<Standing> {
    let Some(about) = build::about(registry, name)? else {
        return Ok(Standing::Withdrawn(
            "the registry no longer has it".to_string(),
        ));
    };
    let release = about["versions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|release| release["version"] == version);
    let reason = release
        .and_then(|release| release["reason"].as_str())
        .unwrap_or_default()
        .to_string();
    Ok(match release.map(|release| &release["state"]) {
        Some(state) if state == "quarantined" => Standing::Harmful(reason),
        Some(state) if state == "withdrawn" => Standing::Withdrawn(reason),
        None => Standing::Withdrawn("the registry no longer has it".to_string()),
        Some(_) => Standing::Fine,
    })
}

pub fn logout(url: Option<&str>) -> Result<String> {
    let home = Home::open()?;
    let url = match url {
        Some(url) => logins::tidy_url(url)?,
        None => logins::default_url(&home)?,
    };
    let saved = Logins::load(&home)?.registries.remove(&url);
    let Some(saved) = saved.filter(|saved| saved.token.is_some()) else {
        return stop(
            StopCode::NotFound,
            format!("you are not signed in to {url}"),
        );
    };
    let mut ended = true;
    if let Some(token) = &saved.token {
        let request = http::client()?
            .delete(format!("{url}/-/user/token/{token}"))
            .bearer_auth(token);
        ended = request
            .send()
            .is_ok_and(|answer| answer.status().is_success());
    }
    Logins::change(&home, |logins| {
        // its key and its public packages have nothing to do with who you are
        if let Some(saved) = logins.registries.get_mut(&url) {
            saved.name = None;
            saved.token = None;
        }
    })?;
    answer(
        &json!({ "schema": "nodget.logout/1", "registry": url, "token_ended": ended }),
        || {
            if ended {
                format!("Signed out of {url}.")
            } else {
                format!(
                    "Removed your login for {url} from this computer. The registry did not answer, so end the token on your account page too."
                )
            }
        },
    )
}

pub fn unpublish(release: &str, reason: &str, bring_back: bool, yes: bool) -> Result<String> {
    let home = Home::open()?;
    let url = logins::default_url(&home)?;
    let registry = logins::registry(&home, &url)?;
    let name = release.strip_prefix("nodget:").unwrap_or(release);
    let Some((name, version)) = name.rsplit_once('@').filter(|(name, _)| !name.is_empty()) else {
        return stop(
            StopCode::NotFound,
            "name one release, such as nodget:mira/shipit@1.0.0",
        );
    };
    let package = if name.starts_with('@') {
        name.to_string()
    } else {
        format!("@{name}")
    };
    let (what, doing) = if bring_back {
        ("restore", "bringing a release back")
    } else {
        ("take-back", "taking a release back")
    };
    if !(yes && crate::tool::yes_counts()?) {
        crate::prompt::confirm(
            &format!("This is {doing}, {package}@{version}, for everyone. Go ahead?"),
            Stop::new(
                StopCode::NeedsApproval,
                format!(
                    "{doing} changes what everyone gets, so a person has to do it at a terminal"
                ),
            ),
        )?;
    }
    let body = json!({ "package": package, "version": version, "reason": reason });
    let request = signed(
        http::client()?
            .post(format!("{url}/-/nodget/{what}"))
            .json(&body),
        &registry,
    );
    let done = read(send(request, &url)?, &url)?;
    let state = done["state"].as_str().unwrap_or_default().to_string();
    answer(
        &json!({ "schema": "nodget.unpublish/1", "package": package, "version": version, "state": state }),
        || match state.as_str() {
            "withdrawn" => format!(
                "Took back {package}@{version}. New installs skip it, and projects that already name it still work.\nThe number {version} can't be used again. To bring it back: nodget unpublish --undo {release}"
            ),
            "discouraged" => format!(
                "{package}@{version} is too old or too widely used to take back, so it now carries a warning: {}",
                if reason.is_empty() {
                    "taken back by its author"
                } else {
                    reason
                }
            ),
            _ => format!("{package}@{version} is available again."),
        },
    )
}

fn signed(request: RequestBuilder, registry: &Registry) -> RequestBuilder {
    match registry.login() {
        Some(login) => request.bearer_auth(login.token()),
        None => request,
    }
}

/// A CI job's own identity, swapped for a token that lasts minutes.
fn ci_token(url: &str, package: &str) -> Result<Option<String>> {
    let (Ok(ask), Ok(proof)) = (
        env::var("ACTIONS_ID_TOKEN_REQUEST_URL"),
        env::var("ACTIONS_ID_TOKEN_REQUEST_TOKEN"),
    ) else {
        return Ok(None);
    };
    let host = url
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default();
    let request = http::client()?
        .get(format!("{ask}&audience=npm:{host}"))
        .bearer_auth(proof);
    let identity = read(send(request, "the CI host")?, "the CI host")?;
    let identity = identity["value"].as_str().unwrap_or_default();
    let address = format!(
        "{url}/-/npm/v1/oidc/token/exchange/package/{}",
        urlencoding::encode(package)
    );
    let answer = read(
        send(http::client()?.post(address).bearer_auth(identity), url)?,
        url,
    )?;
    Ok(answer["token"].as_str().map(str::to_string))
}

pub(crate) fn here() -> Result<PathBuf> {
    env::current_dir().map_err(|source| NodgetError::Io {
        context: "finding the current folder".to_string(),
        source,
    })
}
