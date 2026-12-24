//! One script, published as it is, with no project around it.

use std::{fs, path::Path};

use serde_json::json;

use crate::{
    contract::{Stop, StopCode, stop},
    error::Result,
    tool::home,
};

/// Build a package file around a script. `latest` is the version published
/// before, so a second publish needs no thought.
pub fn pack(script: &Path, name: &str, version: &str, description: &str) -> Result<Vec<u8>> {
    let body = fs::read(script).map_err(home::io(script, "reading"))?;
    let file = script
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let is_js = [".js", ".mjs", ".cjs"]
        .iter()
        .any(|end| file.ends_with(end));
    if !body.starts_with(b"#!") && !is_js {
        return Err(Stop::new(
            StopCode::Refused,
            format!("{file} does not say what runs it. Start it with a line such as #!/usr/bin/env python3"),
        )
        .into());
    }
    let command = name.rsplit('/').next().unwrap_or(name);
    let manifest = json!({
        "name": name, "version": version, "description": description,
        "bin": { command: file }, "files": [file],
    });
    let manifest = format!("{manifest:#}\n");
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::best(),
    ));
    for (path, content, mode) in [
        ("package.json", manifest.as_bytes(), 0o644),
        (file.as_str(), &body[..], 0o755),
    ] {
        let mut header = tar::Header::new_ustar();
        header.set_size(content.len() as u64);
        header.set_mode(mode);
        // a fixed date, so the same script always gives the same file
        header.set_mtime(499_162_500);
        builder
            .append_data(&mut header, format!("package/{path}"), content)
            .map_err(home::io(script, "packing"))?;
    }
    builder
        .into_inner()
        .and_then(flate2::write::GzEncoder::finish)
        .map_err(home::io(script, "packing"))
}

/// `tidy-logs` for `Tidy Logs.sh`.
pub fn name_of(script: &Path) -> Result<String> {
    let stem = script
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let name: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let name = name.trim_matches('-').to_string();
    if name.is_empty() {
        return stop(StopCode::NotFound, "give it a name with --name");
    }
    Ok(name)
}
