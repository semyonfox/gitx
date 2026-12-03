use std::{sync::OnceLock, time::Duration};

use reqwest::blocking::Client;

use crate::error::{GitxError, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const SEARCH_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// One client per timeout profile for the whole process, so requests share
/// the connection pool and the TLS setup is paid once.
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
    if let Some(client) = cell.get() {
        return Ok(client);
    }
    // two threads may both build one, and the loser's copy is dropped
    let client = build_client(request_timeout)?;
    Ok(cell.get_or_init(|| client))
}

fn build_client(request_timeout: Duration) -> Result<Client> {
    Client::builder()
        .user_agent(format!("gitx/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(request_timeout)
        .build()
        .map_err(|source| GitxError::Http {
            context: "building HTTP client".to_string(),
            source,
        })
}
