use std::{
    sync::{Mutex, OnceLock, PoisonError},
    time::Duration,
};

use reqwest::blocking::Client;

use crate::{
    contract::{Stop, StopCode},
    error::Result,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const SEARCH_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Sharing a client lets requests reuse its connection pool.
pub(crate) fn client() -> Result<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    shared(&CLIENT, REQUEST_TIMEOUT)
}

/// Search fans out to independent public providers, so it has a stricter
/// whole-request budget than a resolution or artifact operation.
pub(crate) fn search_client() -> Result<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    shared(&CLIENT, SEARCH_REQUEST_TIMEOUT)
}

fn shared(cell: &'static OnceLock<Client>, request_timeout: Duration) -> Result<&'static Client> {
    static BUILDING: Mutex<()> = Mutex::new(());
    if let Some(client) = cell.get() {
        return Ok(client);
    }
    // search workers start together, and each build loads the system roots
    let _building = BUILDING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(client) = cell.get() {
        return Ok(client);
    }
    let client = build_client(request_timeout)?;
    Ok(cell.get_or_init(|| client))
}

fn build_client(request_timeout: Duration) -> Result<Client> {
    Client::builder()
        .user_agent(format!("nodget/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(request_timeout)
        .build()
        // small containers often leave the certificates out, and nothing else
        // set here can fail
        .map_err(|_| {
            Stop::new(
                StopCode::CannotRunHere,
                "this computer has no trusted certificates, so Nodget cannot connect to anything safely",
            )
            .next("# install the ca-certificates package, such as: apt-get install ca-certificates")
            .into()
        })
}
