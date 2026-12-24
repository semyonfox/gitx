//! What anyone may read about this registry as a whole.

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use serde_json::{Value, json};

use super::{
    App, INDEX,
    api::{Answer, fail, tagged},
    people::Can,
};
use crate::time;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/-/npm/v1/keys", get(keys))
        .route("/-/v1/search", get(search))
        .route("/-/gitx/index.jsonl.gz", get(index))
        .route("/-/gitx/events", get(events))
        .route("/-/gitx/status", get(status))
}

async fn keys(State(app): State<Arc<App>>) -> Answer {
    let mut keys = vec![app.key.public.clone()];
    if let Some(origin) = &app.origin {
        // clients check npm's own files with npm's own keys
        keys.extend(origin.known_keys().await);
    }
    Ok((
        [(header::CACHE_CONTROL, "public, max-age=300")],
        Json(json!({ "keys": keys })),
    )
        .into_response())
}

async fn index(State(app): State<Arc<App>>, headers: HeaderMap) -> Answer {
    if app.config.private {
        app.must_be(&headers, Can::Read)?;
    }
    let path = app.data.join(INDEX);
    let Ok(body) = tokio::fs::read(&path).await else {
        return Err(fail(
            StatusCode::NOT_FOUND,
            "this registry has no search list yet",
        ));
    };
    Ok(tagged(
        &headers,
        body,
        "application/gzip",
        None,
        "public, max-age=3600, stale-if-error=604800",
    ))
}

/// Everything public that happened, in order, so a mirror can follow along.
async fn events(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    if app.config.private {
        app.must_be(&headers, Can::Read)?;
    }
    let since: i64 = query
        .get("since")
        .and_then(|since| since.parse().ok())
        .unwrap_or(0);
    let list: Vec<Value> = app.db.read(|db| {
        db.prepare("SELECT id, at, kind, package, version, who, detail FROM event WHERE private = 0 AND id > ?1 ORDER BY id LIMIT 1000")?
            .query_map([since], |row| {
                Ok(json!({
                    "id": row.get::<_, i64>(0)?, "at": time::rfc3339(row.get::<_, i64>(1)?.unsigned_abs()),
                    "kind": row.get::<_, String>(2)?, "package": row.get::<_, String>(3)?,
                    "version": row.get::<_, String>(4)?, "who": row.get::<_, String>(5)?, "detail": row.get::<_, String>(6)?,
                }))
            })?
            .collect()
    })?;
    Ok((
        [(header::CACHE_CONTROL, "public, max-age=10")],
        Json(json!({ "schema": "gitx.events/1", "events": list })),
    )
        .into_response())
}

async fn status(State(app): State<Arc<App>>) -> Answer {
    let document = app.status().await?;
    let code = if document["ok"].as_bool() == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    Ok((code, [(header::CACHE_CONTROL, "no-store")], Json(document)).into_response())
}

/// Packages published here, in the shape `npm search` reads.
async fn search(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    let person = app.person(&headers)?;
    let text = query.get("text").map(String::as_str).unwrap_or_default();
    let size = query
        .get("size")
        .and_then(|size| size.parse().ok())
        .unwrap_or(20_usize)
        .min(250);
    let found: Vec<Value> = app
        .find(text, person.as_ref(), size)?
        .into_iter()
        .map(|(package, release, used)| {
            json!({
                "package": {
                    "name": package.name, "version": release.version, "description": release.manifest["description"],
                    "keywords": release.manifest["keywords"], "date": time::rfc3339(release.published),
                    "publisher": { "username": release.publisher }, "maintainers": [], "links": {
                        "npm": format!("{}/-/p/{}", app.config.url, package.name),
                        "repository": release.manifest["repository"]["url"], "homepage": release.manifest["homepage"],
                    },
                },
                "downloads": { "monthly": used, "weekly": used },
                "score": { "final": 1.0, "detail": { "quality": 1.0, "popularity": 1.0, "maintenance": 1.0 } },
                "searchScore": 1.0,
            })
        })
        .collect();
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(json!({ "objects": found, "total": found.len(), "time": time::rfc3339(time::unix_now()) }))).into_response())
}
