//! Whether the source itself signed these exact files.

use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicUsize, Ordering},
};

use serde_json::Value;

use super::{Packument, Registry, lock::Entry};
use crate::{
    contract::{Stop, StopCode},
    error::Result,
    signatures::{self, PublicKey, Signature},
    tool::files::{FileCache, sri_from_digest},
};

const WORKERS: usize = 8;

/// npm's keys as they were when this Nodget was built. They are not asked for,
/// because whoever could swap a file could swap a key.
pub fn npm_keys() -> Vec<PublicKey> {
    serde_json::from_str(include_str!("../../../fixtures/npm-keys.json")).unwrap_or_default()
}

/// Stops unless every package carries a signature from one of these keys.
pub fn check(
    packages: &[Entry],
    registry: &Registry,
    cache: &FileCache,
    keys: &[PublicKey],
) -> Result<()> {
    let next = AtomicUsize::new(0);
    let failure = Mutex::new(None);
    let failed = || failure.lock().unwrap_or_else(PoisonError::into_inner);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(packages.len()) {
            scope.spawn(|| {
                while let Some(package) = packages.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if failed().is_some() {
                        return;
                    }
                    if let Err(error) = check_one(package, registry, cache, keys) {
                        failed().get_or_insert(error);
                    }
                }
            });
        }
    });
    failure
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .map_or(Ok(()), Err)
}

fn check_one(
    package: &Entry,
    registry: &Registry,
    cache: &FileCache,
    keys: &[PublicKey],
) -> Result<()> {
    let list = Packument::fetch(registry, cache, &package.name)?;
    let document = list.version(&package.version).unwrap_or(&Value::Null);
    let signatures: Vec<Signature> =
        serde_json::from_value(document["dist"]["signatures"].clone()).unwrap_or_default();
    // the hash of the file that will run, not the one the list claims
    let integrity = sri_from_digest(&package.digest).unwrap_or_default();
    let text = signatures::statement(&package.name, &package.version, &integrity);
    let published = list.body["time"][&package.version].as_str();
    if signatures::verify(keys, &signatures, text.as_bytes(), published) {
        return Ok(());
    }
    Err(Stop::new(
        StopCode::HashMismatch,
        format!(
            "{}@{} from {} has no valid signature, so it is not used",
            package.name, package.version, registry.url
        ),
    )
    .into())
}
