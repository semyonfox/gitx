//! CI jobs that publish with the identity their host gives them, so no
//! secret is saved anywhere. This is the exchange npm's own client does.

use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::{
    App,
    api::{Fail, fail},
    people::{self, Can},
};
use crate::{time, tool::one_line};

const LASTS: std::time::Duration = std::time::Duration::from_secs(15 * 60);

fn no(why: &str) -> Fail {
    fail(
        StatusCode::UNAUTHORIZED,
        format!("this CI job may not publish: {why}"),
    )
}

fn part(text: &str) -> Option<Value> {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(text).ok()?).ok()
}

struct Job {
    repository: String,
    workflow: String,
}

/// GitHub and GitLab name the same two things differently.
fn job(claims: &Value) -> Option<Job> {
    let (repository, full) = match claims["repository"].as_str() {
        Some(repository) => (repository, claims["workflow_ref"].as_str()?),
        None => (
            claims["project_path"].as_str()?,
            claims["ci_config_ref_uri"].as_str()?,
        ),
    };
    // owner/repo/.github/workflows/release.yml@refs/heads/main
    let file = full.split('@').next()?.rsplit('/').next()?;
    Some(Job {
        repository: repository.to_string(),
        workflow: file.to_string(),
    })
}

impl App {
    async fn claims(&self, token: &str) -> std::result::Result<Value, Fail> {
        let mut parts = token.split('.');
        let (Some(head), Some(body), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(no("its identity is not in a form this registry reads"));
        };
        let (Some(header), Some(claims)) = (part(head), part(body)) else {
            return Err(no("its identity could not be read"));
        };
        let issuer = claims["iss"].as_str().unwrap_or_default();
        // checked before anything is fetched, so nobody picks where we look
        if !self.config.ci_issuers.iter().any(|known| known == issuer) {
            return Err(no("its host is not one this registry accepts"));
        }
        if header["alg"].as_str() != Some("RS256") {
            return Err(no(
                "its identity is signed in a way this registry does not accept",
            ));
        }
        let get = async |url: String| -> Option<Value> {
            let answer = self
                .http
                .get(url)
                .timeout(std::time::Duration::from_secs(20))
                .send()
                .await
                .ok()?;
            answer.error_for_status().ok()?.json().await.ok()
        };
        let about = get(format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        ))
        .await
        .ok_or_else(|| {
            fail(
                StatusCode::BAD_GATEWAY,
                "the CI host did not answer. Try again",
            )
        })?;
        let keys = get(about["jwks_uri"].as_str().unwrap_or_default().to_string())
            .await
            .ok_or_else(|| {
                fail(
                    StatusCode::BAD_GATEWAY,
                    "the CI host did not give its keys. Try again",
                )
            })?;
        let key = keys["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|key| key["kid"] == header["kid"]);
        let number =
            |name: &str| key.and_then(|key| URL_SAFE_NO_PAD.decode(key[name].as_str()?).ok());
        let signed = number("n")
            .zip(number("e"))
            .zip(URL_SAFE_NO_PAD.decode(signature).ok())
            .is_some_and(|((n, e), signature)| {
                RsaPublicKeyComponents { n, e }
                    .verify(
                        &RSA_PKCS1_2048_8192_SHA256,
                        format!("{head}.{body}").as_bytes(),
                        &signature,
                    )
                    .is_ok()
            });
        if !signed {
            return Err(no("its identity has a wrong signature"));
        }
        let now = time::unix_now();
        let early = claims["nbf"].as_u64().is_some_and(|from| from > now + 60);
        if early || claims["exp"].as_u64().is_none_or(|until| until < now) {
            return Err(no("its identity has expired"));
        }
        let host = self.config.url.split("://").nth(1).unwrap_or_default();
        let expected = format!("npm:{}", host.split('/').next().unwrap_or(host));
        let meant_for_us = match &claims["aud"] {
            Value::Array(list) => list.iter().any(|one| one == &expected),
            one => one == &expected,
        };
        if !meant_for_us {
            return Err(no(&format!(
                "its identity was made for another registry, not {expected}"
            )));
        }
        Ok(claims)
    }

    /// Swap a CI identity for a token that publishes one package for a few
    /// minutes.
    pub async fn exchange(&self, package: &str, token: &str) -> std::result::Result<String, Fail> {
        let claims = self.claims(token).await?;
        let job = job(&claims)
            .ok_or_else(|| no("its identity does not name a repository and workflow"))?;
        let account: Option<i64> = self.db.read(|db| {
            db.query_row(
                "SELECT account FROM trusted WHERE package = ?1 AND issuer = ?2 AND repository = ?3 AND workflow = ?4",
                params![package, claims["iss"].as_str(), job.repository, job.workflow],
                |row| row.get(0),
            )
            .optional()
        })?;
        let account = account.ok_or_else(|| {
            no(&format!(
                "{} in {} is not on the list for {package}",
                one_line(&job.workflow),
                one_line(&job.repository)
            ))
        })?;
        let until = claims["exp"].as_i64().unwrap_or(i64::MAX);
        let fresh = self.db.read(|db| {
            db.execute(
                "DELETE FROM spent WHERE until < ?1",
                [time::unix_now().cast_signed()],
            )?;
            db.execute(
                "INSERT OR IGNORE INTO spent VALUES(?1, ?2)",
                params![people::hash(token), until],
            )
        })?;
        if fresh == 0 {
            return Err(no("its identity was used already"));
        }
        let label = format!("{} in {}", job.workflow, job.repository);
        Ok(people::give(
            &self.db,
            account,
            "token",
            &label,
            Can::Publish,
            Some(package),
            Some(LASTS),
        )?)
    }
}
