//! Compare what an engine unpacked with the files that were approved.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use super::lock::Entry;
use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    tool::home,
};

type Hash = [u8; 32];
type Listing = BTreeMap<String, Hash>;

/// Notes package managers leave beside the packages. Removed before checking,
/// so nothing can hide in one.
const MARKERS: [&str; 7] = [
    ".pnpm",
    ".package-lock.json",
    ".modules.yaml",
    ".pnpm-workspace-state-v1.json",
    ".pnpm-workspace-state.json",
    ".yarn-integrity",
    ".bun-tag",
];

/// Files as npm unpacks them: the first folder dropped, links left out.
fn listing(tarball: &Path) -> Result<Listing> {
    let error = |source| NodgetError::Io {
        context: format!("reading {}", tarball.display()),
        source,
    };
    let file = fs::File::open(tarball).map_err(error)?;
    let mut archive = tar::Archive::new(flate2::read::MultiGzDecoder::new(file));
    let mut found = Listing::new();
    for entry in archive.entries().map_err(error)? {
        let mut entry = entry.map_err(error)?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(error)?.into_owned();
        let name = path
            .components()
            .skip(1)
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let mut body = Vec::new();
        entry.read_to_end(&mut body).map_err(error)?;
        found.insert(name, hash(&body));
    }
    Ok(found)
}

fn hash(body: &[u8]) -> Hash {
    Sha256::digest(body).into()
}

pub fn remove_markers(root: &Path) {
    for name in MARKERS {
        let path = root.join("node_modules").join(name);
        let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir_all(&path));
    }
}

/// Every package folder must hold exactly one approved package's files.
pub fn check(root: &Path, packages: &[(Entry, PathBuf)]) -> Result<()> {
    let mut known: Vec<(String, Listing)> = Vec::new();
    let mut by_manifest: BTreeMap<Hash, Vec<usize>> = BTreeMap::new();
    let mut seen_files = BTreeSet::new();
    for (entry, path) in packages {
        if !seen_files.insert(&entry.digest) {
            continue;
        }
        let listing = listing(path)?;
        if let Some(manifest) = listing.get("package.json") {
            by_manifest.entry(*manifest).or_default().push(known.len());
        }
        known.push((format!("{}@{}", entry.name, entry.version), listing));
    }
    let mut used = BTreeSet::new();
    check_modules(&root.join("node_modules"), &known, &by_manifest, &mut used)?;
    let missing: Vec<_> = known
        .iter()
        .enumerate()
        .filter(|(index, _)| !used.contains(index))
        .map(|(_, (name, _))| name.as_str())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(differs(&format!("{} missing", missing.join(", "))))
    }
}

fn differs(what: &str) -> NodgetError {
    Stop::new(
        StopCode::HashMismatch,
        format!("the engine did not unpack the approved files: {what}"),
    )
    .into()
}

fn check_modules(
    modules: &Path,
    known: &[(String, Listing)],
    by_manifest: &BTreeMap<Hash, Vec<usize>>,
    used: &mut BTreeSet<usize>,
) -> Result<()> {
    if !modules.is_dir() {
        return Ok(());
    }
    for (name, path) in children(modules)? {
        if name == ".bin" {
            continue;
        }
        if name.starts_with('@') {
            for (_, path) in children(&path)? {
                check_package(&path, known, by_manifest, used)?;
            }
        } else {
            check_package(&path, known, by_manifest, used)?;
        }
    }
    Ok(())
}

fn check_package(
    path: &Path,
    known: &[(String, Listing)],
    by_manifest: &BTreeMap<Hash, Vec<usize>>,
    used: &mut BTreeSet<usize>,
) -> Result<()> {
    let shown = || path.display().to_string();
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink()) {
        return Err(differs(&format!("{} is a link", shown())));
    }
    let manifest = path.join("package.json");
    let body = fs::read(&manifest).map_err(home::io(&manifest, "reading"))?;
    let candidates = by_manifest
        .get(&hash(&body))
        .ok_or_else(|| differs(&format!("{} is not in the plan", shown())))?;
    let mut found = BTreeMap::new();
    let bundles = candidates.iter().any(|index| has_bundle(&known[*index].1));
    collect(path, path, bundles, &mut found)?;
    let mut problem = String::new();
    for index in candidates {
        let (_, listing) = &known[*index];
        match compare(&found, listing) {
            None => {
                used.insert(*index);
                let nested = path.join("node_modules");
                // a bundled package's own modules are part of its files
                if has_bundle(listing) {
                    return Ok(());
                }
                return check_modules(&nested, known, by_manifest, used);
            }
            Some(difference) => problem = difference,
        }
    }
    Err(differs(&format!("{}: {problem}", shown())))
}

fn has_bundle(listing: &Listing) -> bool {
    listing.keys().any(|name| name.starts_with("node_modules/"))
}

/// The first difference, or nothing.
fn compare(found: &BTreeMap<String, Vec<u8>>, listing: &Listing) -> Option<String> {
    for (name, expected) in listing {
        // npm renames these on purpose
        let renamed = name
            .strip_suffix(".gitignore")
            .map(|start| format!("{start}.npmignore"));
        let Some(body) = found
            .get(name)
            .or_else(|| renamed.and_then(|name| found.get(&name)))
        else {
            return Some(format!("{name} is missing"));
        };
        if hash(body) != *expected && !same_but_line_ending(body, expected) {
            return Some(format!("{name} is different"));
        }
    }
    found
        .keys()
        .find(|name| {
            let original = name
                .strip_suffix(".npmignore")
                .map(|start| format!("{start}.gitignore"));
            !listing.contains_key(*name)
                && original.is_none_or(|name| !listing.contains_key(&name))
                // a bundling package can still get neighbours hoisted under it
                && !name.contains("/.bin/")
        })
        .map(|name| format!("{name} was added"))
}

/// npm fixes a Windows line ending on the first line of a command, or the
/// system could not start it.
fn same_but_line_ending(body: &[u8], expected: &Hash) -> bool {
    let Some(end) = body.iter().position(|byte| *byte == b'\n') else {
        return false;
    };
    if !body.starts_with(b"#!") {
        return false;
    }
    let mut original = body.to_vec();
    original.insert(end, b'\r');
    hash(&original) == *expected
}

fn collect(
    root: &Path,
    dir: &Path,
    bundles: bool,
    found: &mut BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    for (_, path) in children(dir)? {
        let name = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let metadata = fs::symlink_metadata(&path).map_err(home::io(&path, "reading"))?;
        if metadata.is_dir() {
            // nested packages are checked as packages of their own
            if bundles || name != "node_modules" {
                collect(root, &path, bundles, found)?;
            }
        } else if metadata.is_file() {
            found.insert(name, fs::read(&path).map_err(home::io(&path, "reading"))?);
        } else if !name.contains(".bin/") {
            return Err(differs(&format!("{} is a link", path.display())));
        }
    }
    Ok(())
}

fn children(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut found: Vec<_> = fs::read_dir(dir)
        .map_err(home::io(dir, "reading"))?
        .flatten()
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .collect();
    found.sort();
    Ok(found)
}
