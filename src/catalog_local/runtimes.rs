use std::{collections::BTreeMap, fs, io::Read, path::Path};

use serde::Deserialize;

use super::{LOCAL_CATALOG_OUTPUT_LIMIT, installed_compatibility, matches_query, run_command};
use crate::{
    catalog::{CatalogAction, CatalogCandidate},
    display::shell_quote,
    error::{NodgetError, Result},
    toolchain,
};

/// `pip list` imports all of pip for what the standard library reads faster.
/// Both scripts drop the cwd from sys.path so a `re.py` there cannot run.
const PYTHON_LIST_PACKAGES: &str = r#"import sys
sys.path[:] = [p for p in sys.path if p]
import json, re
from importlib import metadata
seen = {}
for d in metadata.distributions():
    name = d.metadata.get("Name")
    if name and d.version:
        seen.setdefault(re.sub(r"[-_.]+", "-", name).lower(), {"name": name, "version": d.version})
print(json.dumps([seen[k] for k in sorted(seen)]))
"#;

const PYTHON_PIP_LIST: &str = r#"import sys
sys.path[:] = [p for p in sys.path if p]
sys.argv = ["pip", "--disable-pip-version-check", "list", "--format=json"]
import runpy
runpy.run_module("pip", run_name="__main__", alter_sys=True)
"#;

pub(super) fn python_candidates(query: &str) -> Result<Vec<CatalogCandidate>> {
    let python = python_program()
        .ok_or_else(|| NodgetError::MissingToolchain("python3 or python".to_string()))?;
    let context = "reading installed Python packages";
    let output = run_command(python, ["-c", PYTHON_LIST_PACKAGES], context)
        .or_else(|_| run_command(python, ["-c", PYTHON_PIP_LIST], context))?;
    parse_python_packages(&output, python, query)
}

pub(super) fn npm_global_candidates(query: &str) -> Result<Vec<CatalogCandidate>> {
    if !toolchain::exists_on_path("npm") {
        return Err(NodgetError::MissingToolchain("npm".to_string()));
    }
    // `npm ls` loads the whole global tree, but only its top level is listed
    if let Ok(root) = run_command("npm", ["root", "--global"], "finding the npm global root")
        && let Some(packages) = read_npm_global_root(Path::new(root.trim()))
    {
        return Ok(npm_global_matches(packages, query));
    }
    let output = run_command(
        "npm",
        ["ls", "--global", "--depth=0", "--json", "--silent"],
        "reading globally installed npm packages",
    )?;
    parse_npm_global_packages(&output, query)
}

fn read_npm_global_root(root: &Path) -> Option<BTreeMap<String, NpmGlobalPackage>> {
    if !root.is_absolute() {
        return None;
    }
    let mut packages = BTreeMap::new();
    for entry in fs::read_dir(root).ok()?.flatten() {
        let name = entry.file_name().into_string().ok()?;
        let path = entry.path();
        if name.starts_with('.') || !path.is_dir() {
            continue;
        }
        if !name.starts_with('@') {
            packages.insert(name, npm_global_package(&path));
            continue;
        }
        for scoped in fs::read_dir(&path).ok()?.flatten() {
            let child = scoped.file_name().into_string().ok()?;
            if !child.starts_with('.') && scoped.path().is_dir() {
                packages.insert(
                    format!("{name}/{child}"),
                    npm_global_package(&scoped.path()),
                );
            }
        }
    }
    Some(packages)
}

fn npm_global_package(dir: &Path) -> NpmGlobalPackage {
    let version = fs::File::open(dir.join("package.json"))
        .ok()
        .and_then(|file| {
            let mut body = Vec::new();
            file.take(LOCAL_CATALOG_OUTPUT_LIMIT)
                .read_to_end(&mut body)
                .ok()?;
            serde_json::from_slice::<NpmGlobalPackage>(&body)
                .ok()?
                .version
        });
    NpmGlobalPackage { version }
}

pub(super) fn python_program() -> Option<&'static str> {
    ["python3", "python"]
        .into_iter()
        .find(|program| toolchain::exists_on_path(program))
}

#[derive(Debug, Deserialize)]
struct PythonPackage {
    name: String,
    version: String,
}

pub(super) fn parse_python_packages(
    output: &str,
    python: &str,
    query: &str,
) -> Result<Vec<CatalogCandidate>> {
    let packages: Vec<PythonPackage> =
        serde_json::from_str(output).map_err(|source| NodgetError::Json {
            context: "decoding installed Python package list".to_string(),
            source,
        })?;
    Ok(packages
        .into_iter()
        .filter(|package| matches_query(query, [package.name.clone()]))
        .map(|package| {
            let mut information = BTreeMap::new();
            information.insert("Interpreter".to_string(), python.to_string());
            information.insert("State".to_string(), "installed".to_string());
            CatalogCandidate {
                source: "Python installed package".to_string(),
                origin: format!("{python} environment on this device"),
                name: package.name.clone(),
                version: Some(package.version),
                description: None,
                homepage: None,
                updated_at: None,
                compatibility: installed_compatibility("pip"),
                information,
                action: CatalogAction::new(
                    "Inspect",
                    format!("{python} -m pip show {}", shell_quote(&package.name)),
                ),
            }
        })
        .collect())
}

#[derive(Debug, Deserialize)]
struct NpmGlobalList {
    #[serde(default)]
    dependencies: BTreeMap<String, NpmGlobalPackage>,
}

#[derive(Debug, Deserialize)]
struct NpmGlobalPackage {
    version: Option<String>,
}

pub(super) fn parse_npm_global_packages(
    output: &str,
    query: &str,
) -> Result<Vec<CatalogCandidate>> {
    let list: NpmGlobalList = serde_json::from_str(output).map_err(|source| NodgetError::Json {
        context: "decoding globally installed npm package list".to_string(),
        source,
    })?;
    Ok(npm_global_matches(list.dependencies, query))
}

fn npm_global_matches(
    packages: BTreeMap<String, NpmGlobalPackage>,
    query: &str,
) -> Vec<CatalogCandidate> {
    packages
        .into_iter()
        .filter(|(name, _)| matches_query(query, [name.clone()]))
        .map(|(name, package)| {
            let mut information = BTreeMap::new();
            information.insert("Manager".to_string(), "npm".to_string());
            information.insert("State".to_string(), "globally installed".to_string());
            CatalogCandidate {
                source: "npm global package".to_string(),
                origin: "npm global package tree on this device".to_string(),
                name: name.clone(),
                version: package.version,
                description: None,
                homepage: None,
                updated_at: None,
                compatibility: installed_compatibility("npm"),
                information,
                action: CatalogAction::new(
                    "Inspect",
                    format!("npm ls --global --depth=0 {}", shell_quote(&name)),
                ),
            }
        })
        .collect()
}
