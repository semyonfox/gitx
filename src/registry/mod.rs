//! A package registry in one program: npm's own protocol, a shared cache of
//! npm that fills as people use it, and packages of its own.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    error::{GitxError, Result},
    tool::home,
};

mod api;
mod audits;
mod db;
mod desk;
mod files;
mod follow;
mod fresh;
mod keep;
pub(crate) mod keys;
mod lists;
mod login;
mod names;
mod origin;
mod ours;
pub(crate) mod pack;
mod people;
mod public;
mod publish;
mod receive;
mod release;
mod store;
mod trust;
mod web;

use db::Db;
use files::{Bucket, Files};
use keys::SigningKey;
use origin::Origin;

pub const CONFIG: &str = "registry.toml";
/// the public search list this registry hands out, made by `tools/index`
pub const INDEX: &str = "index.jsonl.gz";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// the address people and package managers use
    pub url: String,
    pub listen: SocketAddr,
    /// shown on the website
    #[serde(default = "default_title")]
    pub title: String,
    /// let anyone make an account. Off, only `gitx registry invite` does
    #[serde(default)]
    pub open: bool,
    /// every read needs an account too
    #[serde(default)]
    pub private: bool,
    /// only a proxy can reach this port, so believe the address it passes on.
    /// A proxy on this computer is always believed
    #[serde(default)]
    pub behind_proxy: bool,
    /// address of npm, or nothing to serve only packages of its own
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npm: Option<String>,
    /// npm's list of changes, so saved lists stay right without asking often
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npm_changes: Option<String>,
    /// accept npm files without npm's signature. Only for tests and mirrors
    #[serde(default)]
    pub npm_unsigned: bool,
    #[serde(default = "default_limit")]
    pub file_limit_mb: u64,
    /// who answers reports, shown on the website
    #[serde(default)]
    pub contact: String,
    /// a program that gets each new package file and fails when it is bad
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanner: Option<Vec<String>>,
    /// a program that gets addresses a CDN in front has to forget at once
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purge: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<Bucket>,
    /// issuers whose CI jobs may publish without a saved token
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ci_issuers: Vec<String>,
}

fn default_title() -> String {
    "GitX registry".to_string()
}

fn default_limit() -> u64 {
    100
}

/// How long requests that are under way may take once it has to stop.
const LAST_REQUESTS: Duration = Duration::from_secs(7);

pub struct App {
    pub config: Config,
    pub data: PathBuf,
    pub db: Arc<Db>,
    pub files: Files,
    pub key: SigningKey,
    pub origin: Option<Arc<Origin>>,
    pub http: reqwest::Client,
    pub gate: people::Gate,
    /// megabytes that uploads may still take
    pub uploads: tokio::sync::Semaphore,
    /// a last release is read whole, whatever the size of the new one, so
    /// only one at a time
    pub comparing: tokio::sync::Mutex<()>,
    /// widely used names, for noticing lookalikes
    pub known_names: Vec<(String, String, u32)>,
}

pub struct Init {
    pub dir: PathBuf,
    pub url: Option<String>,
    pub listen: SocketAddr,
    pub without_npm: bool,
    pub private: bool,
    pub open: bool,
    pub owner: String,
}

/// A registry that works, in one command.
pub fn init(request: Init) -> Result<String> {
    let path = request.dir.join(CONFIG);
    if path.exists() {
        return crate::contract::stop(
            crate::contract::StopCode::Refused,
            format!("{} already exists", path.display()),
        );
    }
    std::fs::create_dir_all(&request.dir).map_err(home::io(&request.dir, "creating"))?;
    let url = request
        .url
        .unwrap_or_else(|| format!("http://{}", request.listen));
    let config = Config {
        url: url.trim_end_matches('/').to_string(),
        listen: request.listen,
        title: default_title(),
        open: request.open,
        private: request.private,
        behind_proxy: false,
        npm: (!request.without_npm).then(|| crate::npm::DEFAULT_REGISTRY.to_string()),
        npm_changes: (!request.without_npm)
            .then(|| "https://replicate.npmjs.com/registry".to_string()),
        npm_unsigned: false,
        file_limit_mb: default_limit(),
        contact: String::new(),
        scanner: None,
        purge: None,
        bucket: None,
        ci_issuers: Vec::new(),
    };
    SigningKey::create(&request.dir.join("signing.key"))?;
    let db = Db::open(&request.dir.join("registry.sqlite"))?;
    let key = people::create_account(&db, &request.owner, "", true)?;
    // last, because its presence means the rest is there
    let body = toml::to_string_pretty(&config)
        .map_err(|error| GitxError::Message(format!("writing {CONFIG}: {error}")))?;
    home::write_atomic(&path, body.as_bytes(), false)?;
    let dir = crate::display::shell_quote(&request.dir.display().to_string());
    crate::contract::answer(
        &serde_json::json!({
            "schema": "gitx.registry/1", "url": config.url, "config": path,
            "owner": request.owner, "account_key": key,
            "next": [format!("gitx registry serve {dir}")],
        }),
        || {
            format!(
                "Registry ready in {}\n\nYour account is {} and this is its key. It is shown once, so save it in a password manager:\n\n  {key}\n\nNext: gitx registry serve {dir}\nThen: gitx login {}",
                request.dir.display(),
                request.owner,
                config.url,
            )
        },
    )
}

pub fn read_config(dir: &Path) -> Result<Config> {
    let path = dir.join(CONFIG);
    let text = std::fs::read_to_string(&path).map_err(home::io(&path, "reading"))?;
    toml::from_str(&text)
        .map_err(|error| GitxError::Message(format!("{}: {}", path.display(), error.message())))
}

fn client() -> reqwest::ClientBuilder {
    reqwest::Client::builder().user_agent(concat!("gitx-registry/", env!("CARGO_PKG_VERSION")))
}

fn no_client(source: reqwest::Error) -> GitxError {
    GitxError::Http {
        context: "starting the HTTP client, which needs the system's list of trusted certificates (often a package called ca-certificates)".to_string(),
        source,
    }
}

fn open(dir: &Path, database: fn(&Path) -> Result<Db>) -> Result<App> {
    let config = read_config(dir)?;
    let http = client()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(no_client)?;
    let origin = config.npm.as_ref().map(|npm| {
        Arc::new(Origin::new(
            npm.trim_end_matches('/').to_string(),
            config.npm_changes.clone(),
            config.url.clone(),
            dir.join("lists"),
            http.clone(),
            config.file_limit_mb * 1024 * 1024,
            config.npm_unsigned,
        ))
    });
    Ok(App {
        db: Arc::new(database(&dir.join("registry.sqlite"))?),
        files: Files::open(dir, config.bucket.as_ref())?,
        key: SigningKey::open(&dir.join("signing.key"))?,
        origin,
        http,
        gate: people::Gate::default(),
        uploads: tokio::sync::Semaphore::new(receive::MOST_MB as usize),
        comparing: tokio::sync::Mutex::default(),
        known_names: crate::find::names_in(&dir.join(INDEX)),
        data: dir.to_path_buf(),
        config,
    })
}

pub fn serve(dir: &Path) -> Result<()> {
    let app = Arc::new(open(dir, Db::open)?);
    let io = |context: &str, source| GitxError::Io {
        context: context.to_string(),
        source,
    };
    let runtime =
        tokio::runtime::Runtime::new().map_err(|error| io("starting the registry", error))?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(app.config.listen)
            .await
            .map_err(|error| io(&format!("listening on {}", app.config.listen), error))?;
        if let Some(origin) = &app.origin {
            origin.moved(&app.db)?;
            tokio::spawn(Arc::clone(origin).follow(Arc::clone(&app.db)));
        }
        eprintln!("{} is on {}", app.config.title, app.config.url);
        let service =
            api::routes(Arc::clone(&app)).into_make_service_with_connect_info::<SocketAddr>();
        let (tell, told) = tokio::sync::oneshot::channel();
        let serving = axum::serve(
            // otherwise the end of a small file waits 40 ms for the other side
            axum::serve::ListenerExt::tap_io(listener, |stream| drop(stream.set_nodelay(true))),
            service,
        )
        .with_graceful_shutdown(async {
            stopped().await;
            let _ = tell.send(());
        });
        tokio::select! {
            done = serving => done.map_err(|error| io("serving the registry", error)),
            // Docker waits ten seconds, and a release counts once it is saved
            () = async {
                let _ = told.await;
                tokio::time::sleep(LAST_REQUESTS).await;
            } => Ok(()),
        }
    })
}

async fn stopped() {
    let interrupt = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut terminate =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(signal) => signal,
                Err(_) => return drop(interrupt.await),
            };
        tokio::select! {
            _ = interrupt => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    drop(interrupt.await);
}

fn wait<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Runtime::new()
        .map_err(home::io(Path::new("."), "starting in"))?
        .block_on(work)
}

pub fn check(dir: &Path) -> Result<String> {
    let app = open(dir, Db::open_as_it_is)?;
    wait(keep::check(&app))
}

pub fn backup(dir: &Path, to: &Path) -> Result<String> {
    let app = open(dir, Db::open_as_it_is)?;
    wait(keep::backup(&app, to))
}

pub fn invite(dir: &Path, name: &str, contact: &str, admin: bool) -> Result<String> {
    let app = open(dir, Db::open)?;
    let key = people::create_account(&app.db, name, contact, admin)?;
    let url = app.config.url;
    crate::contract::answer(
        &serde_json::json!({ "schema": "gitx.registry-account/1", "name": name, "account_key": key, "url": url }),
        || {
            format!(
                "Made an account for {name}. Send them this key privately. It is shown once:\n\n  {key}\n\nThey run: gitx login {url}"
            )
        },
    )
}

pub struct AuditRequest {
    pub dir: PathBuf,
    /// `name@version`
    pub release: String,
    pub by: String,
    pub what: String,
    pub result: Option<String>,
    pub summary: String,
    pub command: Vec<String>,
}

pub fn audit(request: &AuditRequest) -> Result<String> {
    let app = open(&request.dir, Db::open)?;
    let Some((package, version)) = request
        .release
        .rsplit_once('@')
        .filter(|(name, _)| !name.is_empty())
    else {
        return crate::contract::stop(
            crate::contract::StopCode::NotFound,
            "name one release, such as @mira/shipit@1.0.0",
        );
    };
    let done = wait(async {
        app.audit(&audits::Check {
            package,
            version,
            by: &request.by,
            what: &request.what,
            result: request.result.as_deref(),
            summary: &request.summary,
            command: &request.command,
        })
        .await
        .map_err(|failure| {
            crate::contract::Stop::new(crate::contract::StopCode::Refused, failure.message).into()
        })
    })?;
    crate::contract::answer(&done, || {
        format!(
            "{}: {}\n{}\nSigned as {}",
            request.release, done.result, done.summary, done.keyid
        )
    })
}
