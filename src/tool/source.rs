//! Private places packages come from, and how to sign in to them.

use std::env;

use crate::{
    contract::{Stop, StopCode},
    error::Result,
};

use super::{
    home::Home,
    logins::{self, Logins},
    npm::Registry,
    rules::SourceConfig,
};

/// A token and the one server it may be sent to. Lists can name files
/// anywhere, and those addresses must never receive it.
#[derive(Clone)]
pub struct Login {
    server: String,
    token: String,
}

impl Login {
    pub fn new(url: &str, token: String) -> Self {
        Self {
            server: server(url).to_string(),
            token,
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn token_for(&self, url: &str) -> Option<&str> {
        (server(url) == self.server).then_some(self.token.as_str())
    }
}

impl std::fmt::Debug for Login {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Login({})", self.server)
    }
}

/// `https://host:port` of an address.
fn server(url: &str) -> &str {
    let start = url.find("://").map_or(0, |at| at + 3);
    let end = url[start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |at| at + start);
    &url[..end]
}

/// The login named by the source, read when it is needed and never saved.
pub fn login(source: &SourceConfig) -> Result<Option<Login>> {
    let Some(name) = &source.token_env else {
        return Ok(None);
    };
    match env::var(name) {
        Ok(token) if !token.trim().is_empty() => {
            Ok(Some(Login::new(&source.url, token.trim().to_string())))
        }
        _ => Err(Stop::new(
            StopCode::SourceUnreachable,
            format!("{} needs a token in ${name}, which is not set", source.url),
        )
        .into()),
    }
}

pub fn registry(source: &SourceConfig) -> Result<Registry> {
    let url = crate::catalog_providers::validate_registry_url(&source.url)?;
    // `nodget login` already said who you are there
    let home = Home::open()?;
    if source.token_env.is_none() && Logins::load(&home)?.registries.contains_key(&url) {
        return logins::registry(&home, &url);
    }
    Ok(Registry::private(&url, login(source)?))
}

#[cfg(test)]
mod tests {
    use super::Login;

    #[test]
    fn a_token_only_goes_to_its_own_server() {
        let login = Login::new("https://pkgs.acme.example/npm", "t".to_string());
        assert_eq!(
            login.token_for("https://pkgs.acme.example/x.tgz"),
            Some("t")
        );
        for other in [
            "https://pkgs.acme.example.evil.example/x.tgz",
            "http://pkgs.acme.example/x.tgz",
            "https://pkgs.acme.example:8443/x.tgz",
            "https://registry.npmjs.org/x.tgz",
        ] {
            assert_eq!(login.token_for(other), None, "{other}");
        }
    }
}
