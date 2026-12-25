//! The package file that would be sent, from a folder, a script or a file.

use std::{fs, io::Read, path::Path, process::Stdio};

use serde_json::{Value, json};

use super::{Where, publish::Request, read, script, send, signed};
use crate::{
    contract::{Stop, StopCode, stop},
    error::{NodgetError, Result},
    http,
    pack::{self, Pack},
    tool::{
        self,
        home::{self, Home},
        logins,
        npm::Registry,
    },
};

pub struct Built {
    pub name: String,
    pub version: String,
    pub body: Vec<u8>,
    pub pack: Pack,
}

pub fn build(request: &Request, me: Option<&str>, url: Option<&str>, home: &Home) -> Result<Built> {
    let path = match &request.path {
        Some(path) => path.clone(),
        None => super::here()?,
    };
    // the owner comes from the login, unless the name already has one
    let full = |name: &str| -> Result<String> {
        if name.starts_with('@') || request.to == Where::Npm {
            return Ok(name.to_string());
        }
        match me {
            Some(me) => Ok(format!("@{me}/{name}")),
            None => Err(Stop::new(
                StopCode::NeedsApproval,
                "sign in first, so the package gets your name",
            )
            .next(format!("nodget login {}", url.unwrap_or_default()))
            .next(format!("nodget publish --name @you/{name}"))
            .into()),
        }
    };
    if path.is_dir() || path.extension().is_some_and(|kind| kind == "tgz") {
        let body = if path.is_dir() {
            npm_pack(&path, request)?
        } else {
            fs::read(&path).map_err(home::io(&path, "reading"))?
        };
        let pack = pack::read(&body)?;
        let text = |key: &str| pack.manifest[key].as_str().unwrap_or_default().to_string();
        let wanted = full(request.name.as_deref().unwrap_or(&text("name")))?;
        let version = request.version.clone().unwrap_or_else(|| text("version"));
        if wanted == text("name") && version == text("version") {
            return Ok(Built {
                name: wanted,
                version,
                body,
                pack,
            });
        }
        let body = rename(&body, &wanted, &version)?;
        let pack = pack::read(&body)?;
        return Ok(Built {
            name: wanted,
            version,
            body,
            pack,
        });
    }
    if !path.is_file() {
        return stop(
            StopCode::NotFound,
            format!("there is no file or folder at {}", path.display()),
        );
    }
    let short = match &request.name {
        Some(name) => name.clone(),
        None => script::name_of(&path)?,
    };
    let name = full(&short)?;
    let version = match (&request.version, url) {
        (Some(version), _) => version.clone(),
        (None, Some(url)) => next_version(&logins::registry(home, url)?, &name)?,
        (None, None) => {
            return stop(
                StopCode::NotFound,
                "give the script a version with --version",
            );
        }
    };
    let body = script::pack(
        &path,
        &name,
        &version,
        request.description.as_deref().unwrap_or_default(),
    )?;
    let pack = pack::read(&body)?;
    Ok(Built {
        name,
        version,
        body,
        pack,
    })
}

pub fn about(registry: &Registry, name: &str) -> Result<Option<Value>> {
    let address = format!(
        "{}/-/nodget/about/{}",
        registry.url,
        urlencoding::encode(name)
    );
    match send(
        signed(http::client()?.get(address), registry),
        &registry.url,
    ) {
        Ok(answer) => read(answer, &registry.url).map(Some),
        Err(error) if crate::contract::stop_code(&error) == Some(StopCode::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

fn next_version(registry: &Registry, name: &str) -> Result<String> {
    let newest = about(registry, name)?.and_then(|about| {
        about["versions"]
            .as_array()?
            .iter()
            .filter_map(|release| semver::Version::parse(release["version"].as_str()?).ok())
            .max()
    });
    Ok(newest.map_or_else(
        || "1.0.0".to_string(),
        |version| format!("{}.{}.{}", version.major, version.minor, version.patch + 1),
    ))
}

/// A script lying in the folder, to suggest by name.
fn script_in(folder: &Path) -> Option<String> {
    let mut found: Vec<String> = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|entry| {
            let mut start = [0; 2];
            entry.path().is_file()
                && std::fs::File::open(entry.path())
                    .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut start))
                    .is_ok()
                && start == *b"#!"
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found.into_iter().next()
}

fn npm_pack(folder: &Path, request: &Request) -> Result<Vec<u8>> {
    if !folder.join("package.json").exists() {
        return Err(Stop::new(
            StopCode::NotFound,
            format!(
                "{} has no package.json, so there is no package to publish",
                folder.display()
            ),
        )
        .next(format!(
            "nodget publish ./{}  # one script needs no project",
            crate::display::shell_quote(&script_in(folder).unwrap_or("script.sh".to_string()))
        ))
        .next("npm init")
        .into());
    }
    let work = tempfile::tempdir().map_err(home::io(folder, "making room near"))?;
    let mut command = crate::toolchain::command_on_path("npm").ok_or_else(|| {
        Stop::new(
            StopCode::CannotRunHere,
            "packing a folder needs npm, which is not on PATH",
        )
    })?;
    // `prepack` and its like are code, so they wait for somebody to agree
    if !tool::at_terminal() && !(request.yes && tool::yes_counts()?) {
        command.arg("--ignore-scripts");
        if let Some(script) = pack_script(folder) {
            eprintln!(
                "note: the {script} script did not run, because nobody was here to agree. A person's release can hold other files"
            );
        }
    }
    let output = command
        .args(["pack", "--loglevel=error", "--pack-destination"])
        .arg(work.path())
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .map_err(home::io(folder, "running npm in"))?;
    if !output.status.success() {
        return stop(
            StopCode::CannotRunHere,
            format!(
                "npm could not pack this folder: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        );
    }
    let file = fs::read_dir(work.path())
        .map_err(home::io(work.path(), "reading"))?
        .flatten()
        .find(|entry| entry.path().extension().is_some_and(|kind| kind == "tgz"))
        .ok_or_else(|| Stop::new(StopCode::CannotRunHere, "npm made no package file"))?;
    fs::read(file.path()).map_err(home::io(&file.path(), "reading"))
}

fn pack_script(folder: &Path) -> Option<&'static str> {
    let manifest: Value =
        serde_json::from_slice(&fs::read(folder.join("package.json")).ok()?).ok()?;
    ["prepack", "prepare", "postpack"]
        .into_iter()
        .find(|name| manifest["scripts"][name].is_string())
}

/// The same package under another name. Only package.json changes.
fn rename(body: &[u8], name: &str, version: &str) -> Result<Vec<u8>> {
    let bad = |error| home::io(Path::new("the package"), "repacking")(error);
    let mut archive = tar::Archive::new(flate2::read::MultiGzDecoder::new(body));
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::best(),
    ));
    for entry in archive.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        let path = entry.path().map_err(bad)?.into_owned();
        let mut header = entry.header().clone();
        let mut content = Vec::new();
        entry.read_to_end(&mut content).map_err(bad)?;
        if path.components().count() == 2 && path.ends_with("package.json") {
            let mut manifest: Value =
                serde_json::from_slice(&content).map_err(|source| NodgetError::Json {
                    context: "reading package.json".to_string(),
                    source,
                })?;
            let command = name.rsplit('/').next().unwrap_or(name);
            if let Some(file) = manifest["bin"].as_str().map(str::to_string) {
                manifest["bin"] = json!({ command: file });
            }
            manifest["name"] = json!(name);
            manifest["version"] = json!(version);
            content = format!("{manifest:#}\n").into_bytes();
            header.set_size(content.len() as u64);
        }
        builder
            .append_data(&mut header, path, &content[..])
            .map_err(bad)?;
    }
    builder
        .into_inner()
        .and_then(flate2::write::GzEncoder::finish)
        .map_err(bad)
}
