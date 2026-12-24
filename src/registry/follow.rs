//! npm publishes what changed, so only those lists are read again.

use std::{sync::Arc, time::Duration};

use rusqlite::OptionalExtension;
use serde_json::Value;

use super::{
    db::{Db, failed},
    origin::{Origin, unreachable},
};
use crate::error::Result;

const FOLLOW_EVERY: Duration = Duration::from_secs(20);

impl Origin {
    /// Follow npm's change feed, so only lists that changed are read again.
    pub async fn follow(self: Arc<Self>, db: Arc<Db>) {
        let Some(feed) = self.feed.clone() else {
            return;
        };
        loop {
            let done = self.follow_once(&db, &feed).await;
            self.followed
                .store(done.is_ok(), std::sync::atomic::Ordering::Relaxed);
            // more is waiting only when a full page came back
            if !matches!(done, Ok(true)) {
                tokio::time::sleep(FOLLOW_EVERY).await;
            }
        }
    }

    async fn follow_once(&self, db: &Db, feed: &str) -> Result<bool> {
        const PAGE: usize = 5_000;
        let since: Option<String> = db.read(|db| {
            db.query_row(
                "SELECT value FROM setting WHERE name = 'npm-feed'",
                [],
                |row| row.get(0),
            )
            .optional()
        })?;
        let ask = async |url: String| -> Result<Value> {
            self.http
                .get(&url)
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| unreachable(&url, &error))?
                .json()
                .await
                .map_err(|error| unreachable(&url, &error))
        };
        let save = |seq: &str, names: &[String]| {
            db.write(|write| {
                let mut mark = write
                    .prepare_cached("UPDATE upstream SET stale = 1 WHERE name = ?1")
                    .map_err(failed)?;
                for name in names {
                    mark.execute([name]).map_err(failed)?;
                }
                write
                    .execute(
                        "INSERT INTO setting VALUES('npm-feed', ?1)
                         ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                        [seq],
                    )
                    .map(drop)
                    .map_err(failed)
            })
        };
        let number = |value: &Value| match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let Some(since) = since else {
            // starting now is enough, because every list so far was just read
            let head = ask(format!("{feed}/")).await?;
            let seq = number(&head["update_seq"]);
            db.write(|write| {
                write
                    .execute("UPDATE upstream SET stale = 1", [])
                    .map(drop)
                    .map_err(failed)
            })?;
            save(&seq, &[])?;
            return Ok(false);
        };
        let page = ask(format!("{feed}/_changes?since={since}&limit={PAGE}")).await?;
        let names: Vec<String> = page["results"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|change| change["id"].as_str().map(str::to_string))
            .collect();
        save(&number(&page["last_seq"]), &names)?;
        Ok(names.len() >= PAGE)
    }
}
