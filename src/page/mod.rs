//! `nodget page`: what Nodget manages here, in your own browser. It listens on
//! this computer only, at an address only the browser it opened knows, and ends
//! when you close it. Everything on it is also a command.

use std::{
    net::Ipv4Addr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Form, Router,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use maud::html;
use serde::Deserialize;

use crate::{
    contract::{self, Stop, StopCode},
    error::{NodgetError, Result},
    share,
    tool::{self, Answer, UpdateRequest, manage, waiting},
};

/// The page tells us it is still open every 20 seconds, though a browser may
/// slow that down to once a minute.
const GONE: Duration = Duration::from_secs(150);
/// Without scripts there is no such sign, so wait longer.
const IDLE: Duration = Duration::from_secs(30 * 60);

mod view;

use view::{bytes, everything, list, read, shell, text};

struct Page {
    address: String,
    /// in the first link only, and worth nothing once used
    key: Mutex<Option<String>>,
    secret: String,
    last: Mutex<Instant>,
    says_when_open: AtomicBool,
    message: Mutex<Option<(&'static str, bool, String)>>,
    end: tokio::sync::Notify,
    over: tokio::sync::Notify,
}

fn random() -> Result<String> {
    let mut bytes = [0; 24];
    aws_lc_rs::rand::fill(&mut bytes)
        .map_err(|_| NodgetError::Message("this computer gave no random numbers".to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn serve(no_browser: bool) -> Result<()> {
    if !tool::at_terminal() {
        return Err(Stop::new(
            StopCode::NeedsApproval,
            "the page can approve tools, so a person has to open it from a terminal",
        )
        .into());
    }
    let io = |source| NodgetError::Io {
        context: "opening the page".to_string(),
        source,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(io)?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(io)?;
        let address = listener.local_addr().map_err(io)?.to_string();
        let key = random()?;
        let link = format!("http://{address}/open?key={key}");
        let page = Arc::new(Page {
            address,
            key: Mutex::new(Some(key)),
            secret: random()?,
            last: Mutex::new(Instant::now()),
            says_when_open: AtomicBool::new(false),
            message: Mutex::new(None),
            end: tokio::sync::Notify::new(),
            over: tokio::sync::Notify::new(),
        });
        eprintln!("Nodget is open at\n\n  {link}\n\nThe link works once. Close the page or press Ctrl+C to stop.");
        if !no_browser {
            share::open_page(&link);
        }
        // from here the answers are read by the page, not printed
        contract::set_json(true);
        tool::page_is_open();
        let app = Router::new()
            .route("/{secret}/", get(show))
            .route("/{secret}/do", post(act))
            .route("/{secret}/alive", post(alive))
            .route("/{secret}/close", post(close))
            .route("/{secret}/site.css", get(async || ([(header::CONTENT_TYPE, "text/css")], include_str!("site.css"))))
            .route("/{secret}/page.js", get(async || ([(header::CONTENT_TYPE, "text/javascript")], include_str!("page.js"))))
            .layer(middleware::from_fn_with_state(Arc::clone(&page), guard))
            .route("/open", get(open))
            .layer(middleware::from_fn_with_state(Arc::clone(&page), headers))
            .with_state(Arc::clone(&page));
        let server = axum::serve(listener, app).with_graceful_shutdown(ended(Arc::clone(&page)));
        // a browser keeps its connection open long after the last answer
        let limit = async {
            page.over.notified().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        };
        tokio::select! {
            result = server => result.map_err(io),
            () = limit => Ok(()),
        }
    })
}

async fn ended(page: Arc<Page>) {
    let gone = async {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let limit = if page.says_when_open.load(Ordering::Relaxed) {
                GONE
            } else {
                IDLE
            };
            if page.last.lock().is_ok_and(|last| last.elapsed() > limit) {
                break;
            }
        }
    };
    tokio::select! {
        () = gone => {}
        () = page.end.notified() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    page.over.notify_one();
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    (status, text).into_response()
}

/// A site elsewhere can point its own name at this computer, or send a form
/// here. Neither knows the address and the key together.
async fn headers(State(page): State<Arc<Page>>, request: Request, next: Next) -> Response {
    let given = |headers: &HeaderMap, name| {
        let value: Option<&HeaderValue> = headers.get(name);
        value
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    if given(request.headers(), header::HOST).as_deref() != Some(page.address.as_str()) {
        return plain(StatusCode::MISDIRECTED_REQUEST, "wrong address");
    }
    let origin = format!("http://{}", page.address);
    if request.method() != axum::http::Method::GET
        && given(request.headers(), header::ORIGIN).as_deref() != Some(origin.as_str())
    {
        return plain(StatusCode::FORBIDDEN, "that form is not from this page");
    }
    let mut response = next.run(request).await;
    for (name, value) in [
        (
            "content-security-policy",
            "default-src 'none'; style-src 'self'; script-src 'self'; connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "same-origin"),
        ("cache-control", "no-store"),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn guard(State(page): State<Arc<Page>>, request: Request, next: Next) -> Response {
    // in the address, because a cookie goes to every port of this computer
    let given = request.uri().path().split('/').nth(1);
    if !given.is_some_and(|given| same(given, &page.secret)) {
        return plain(
            StatusCode::FORBIDDEN,
            "This page belongs to another browser. Run `nodget page` again to open it here.",
        );
    }
    if let Ok(mut last) = page.last.lock() {
        *last = Instant::now();
    }
    next.run(request).await
}

fn same(left: &str, right: &str) -> bool {
    aws_lc_rs::constant_time::verify_slices_are_equal(left.as_bytes(), right.as_bytes()).is_ok()
}

#[derive(Deserialize)]
struct Key {
    key: String,
}

async fn open(State(page): State<Arc<Page>>, Query(given): Query<Key>) -> Response {
    let right = page
        .key
        .lock()
        .is_ok_and(|mut key| key.take_if(|key| same(key, &given.key)).is_some());
    if !right {
        return plain(
            StatusCode::FORBIDDEN,
            "This link was used already. Run `nodget page` again for a new one.",
        );
    }
    Redirect::to(&format!("/{}/", page.secret)).into_response()
}

async fn alive(State(page): State<Arc<Page>>) -> StatusCode {
    page.says_when_open.store(true, Ordering::Relaxed);
    StatusCode::NO_CONTENT
}

async fn close(State(page): State<Arc<Page>>) -> Response {
    // the last page still has to fetch its styles
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        page.end.notify_one();
    });
    shell(&html! { h1 { "Nodget has stopped" } p { "You can close this tab. Run " code { "nodget page" } " to open it again." } }, false)
        .into_response()
}

#[derive(Deserialize)]
struct Act {
    action: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    value: String,
}

async fn act(State(page): State<Arc<Page>>, Form(form): Form<Act>) -> Redirect {
    let section = match form.action.as_str() {
        "yes" | "yes-updates" | "no" => "waiting",
        "forget" => "approvals",
        "prune" => "space",
        "set" | "rule" | "unrule" => "settings",
        _ => "tools",
    };
    let done = tokio::task::spawn_blocking(move || perform(&form)).await;
    let message = match done {
        Ok(Ok(text)) => (true, text),
        Ok(Err(error)) => (false, crate::render_error(&error)),
        Err(_) => (
            false,
            "Nodget failed while doing that. Nothing else was changed".to_string(),
        ),
    };
    if let Ok(mut last) = page.message.lock() {
        *last = Some((section, message.0, message.1));
    }
    // the keyboard and a screen reader go on from the answer
    Redirect::to(&format!("/{}/#answer", page.secret))
}

fn perform(act: &Act) -> Result<String> {
    let name = act.name.as_str();
    let update = |check| {
        let answer = read(tool::update(UpdateRequest {
            name: Some(name.to_string()),
            check,
            yes: false,
        }))?;
        let tool = &answer["tools"][0];
        let changes: Vec<&str> = list(&tool["changes"])
            .filter_map(|change| change["text"].as_str())
            .collect();
        Ok(match text(tool, "result") {
            "current" => format!("{name} is up to date"),
            "available" => format!(
                "{name} {} is out, you have {}. {}",
                text(tool, "to"),
                text(tool, "from"),
                changes.join(". ")
            ),
            _ => format!(
                "{name} is now {}. Undo goes back to {}",
                text(tool, "to"),
                text(tool, "from")
            ),
        })
    };
    match act.action.as_str() {
        "yes" => waiting::say_yes(name, false),
        "yes-updates" => waiting::say_yes(name, true),
        "no" => waiting::say_no(name),
        "check" => update(true),
        "update" => update(false).or_else(|error| {
            if contract::stop_code(&error) == Some(StopCode::NeedsApproval) {
                return Ok(format!(
                    "The new {name} has changes to look at first. It is waiting for your answer"
                ));
            }
            Err(error)
        }),
        "undo" => read(tool::undo(name)).map(|_| format!("{name} is back to its previous version")),
        "remove" => read(tool::remove(name)).map(|_| format!("Removed {name}")),
        "forget" => read(manage::forget(name)).map(|answer| text(&answer, "message").to_string()),
        "prune" => {
            let answer = read(tool::prune(false))?;
            Ok(format!("Freed {}", bytes(&answer["bytes"])))
        }
        "rule" => {
            let verdict = match act.value.as_str() {
                "allow" => Answer::Allow,
                "ask" => Answer::Ask,
                _ => Answer::Deny,
            };
            read(manage::add_rule(
                vec![name.trim().to_string()],
                verdict,
                None,
            ))
            .map(|_| "Rule added".to_string())
        }
        "unrule" => read(manage::forget_rule(&[name.to_string()]))
            .map(|_| format!("The rule for {name} is gone")),
        "set" => read(manage::set_rule(name, act.value.trim())).map(|_| "Saved".to_string()),
        _ => Err(NodgetError::Message(
            "that is not something this page does".to_string(),
        )),
    }
}

async fn show(State(page): State<Arc<Page>>) -> Response {
    let message = page
        .message
        .lock()
        .ok()
        .and_then(|mut message| message.take());
    let body = tokio::task::spawn_blocking(move || everything(message.as_ref())).await;
    match body {
        Ok(Ok(body)) => shell(&body, true).into_response(),
        Ok(Err(error)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            crate::render_error(&error),
        )
            .into_response(),
        Err(_) => plain(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Nodget could not read its own files",
        ),
    }
}
