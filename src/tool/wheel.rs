//! Which wheel fits this computer, and what a wheel says about itself.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};

use crate::error::{NodgetError, Result};

use super::model::libc_name;

/// Tags this computer accepts, best first (PEP 425).
pub struct Tags(Vec<String>);

impl Tags {
    pub fn for_python(minor: &str) -> Self {
        let platforms = platforms();
        let digits = minor.replace('.', "");
        let minor: u32 = minor
            .split_once('.')
            .and_then(|(_, minor)| minor.parse().ok())
            .unwrap_or(0);
        let mut tags = Vec::new();
        for abi in [
            format!("cp{digits}"),
            "abi3".to_string(),
            "none".to_string(),
        ] {
            for platform in &platforms {
                tags.push(format!("cp{digits}-{abi}-{platform}"));
            }
        }
        for older in (2..minor).rev() {
            for platform in &platforms {
                tags.push(format!("cp3{older}-abi3-{platform}"));
            }
        }
        let pythons: Vec<_> = std::iter::once(format!("py{digits}"))
            .chain(std::iter::once("py3".to_string()))
            .chain((0..minor).rev().map(|older| format!("py3{older}")))
            .collect();
        for python in &pythons {
            for platform in &platforms {
                tags.push(format!("{python}-none-{platform}"));
            }
        }
        tags.push(format!("cp{digits}-none-any"));
        tags.extend(pythons.iter().map(|python| format!("{python}-none-any")));
        Self(tags)
    }

    /// Lower is better.
    fn rank(&self, file: &str) -> Option<usize> {
        let stem = file.strip_suffix(".whl")?;
        let mut parts = stem.rsplitn(4, '-');
        let (platforms, abis, pythons) = (parts.next()?, parts.next()?, parts.next()?);
        let mut best = None;
        for python in pythons.split('.') {
            for abi in abis.split('.') {
                for platform in platforms.split('.') {
                    let tag = format!("{python}-{abi}-{platform}");
                    let found = self.0.iter().position(|known| *known == tag);
                    best = match (best, found) {
                        (Some(old), Some(new)) => Some(usize::min(old, new)),
                        (old, new) => old.or(new),
                    };
                }
            }
        }
        best
    }
}

pub fn best<'a, T>(files: &'a [T], tags: &Tags, name: impl Fn(&T) -> String) -> Option<&'a T> {
    files
        .iter()
        .filter_map(|file| Some((tags.rank(&name(file))?, file)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, file)| file)
}

fn platforms() -> Vec<String> {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "linux" => {
            let mut found = Vec::new();
            if libc_name() == "musl" {
                found.extend(
                    (1..=2)
                        .rev()
                        .map(|minor| format!("musllinux_1_{minor}_{arch}")),
                );
            } else {
                let newest = glibc_minor().unwrap_or(17);
                for minor in (5..=newest).rev() {
                    found.push(format!("manylinux_2_{minor}_{arch}"));
                    match minor {
                        17 => found.push(format!("manylinux2014_{arch}")),
                        12 => found.push(format!("manylinux2010_{arch}")),
                        5 => found.push(format!("manylinux1_{arch}")),
                        _ => {}
                    }
                }
            }
            found.push(format!("linux_{arch}"));
            found
        }
        "macos" => {
            let arch = if arch == "aarch64" { "arm64" } else { arch };
            let newest = macos_version().unwrap_or((11, 0));
            let mut found = Vec::new();
            for major in (11..=newest.0).rev() {
                for kind in [arch, "universal2"] {
                    found.push(format!("macosx_{major}_0_{kind}"));
                }
            }
            for minor in (4..=16).rev() {
                if arch == "x86_64" {
                    found.push(format!("macosx_10_{minor}_x86_64"));
                }
                found.push(format!("macosx_10_{minor}_universal2"));
            }
            found
        }
        "windows" => vec![
            match arch {
                "aarch64" => "win_arm64",
                "x86" => "win32",
                _ => "win_amd64",
            }
            .to_string(),
        ],
        _ => Vec::new(),
    }
}

fn first_number_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    text.split_once(marker).map(|(_, rest)| rest)
}

fn glibc_minor() -> Option<u32> {
    let output = std::process::Command::new("getconf")
        .arg("GNU_LIBC_VERSION")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    first_number_after(&text, "glibc 2.")?
        .trim()
        .split('.')
        .next()?
        .parse()
        .ok()
}

fn macos_version() -> Option<(u32, u32)> {
    let output = std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut parts = text.trim().split('.').map(|part| part.parse().ok());
    Some((parts.next()??, parts.next().flatten().unwrap_or(0)))
}

#[derive(Debug, Default)]
pub struct WheelInfo {
    pub commands: BTreeMap<String, String>,
    pub summary: Option<String>,
    pub author: Option<String>,
    pub licence: Option<String>,
    pub repository: Option<String>,
    /// holds machine code, which nobody can read
    pub compiled: bool,
}

pub fn read(path: &Path) -> Result<WheelInfo> {
    let bad = |what: String| NodgetError::Message(format!("{} {what}", path.display()));
    let file = File::open(path).map_err(super::home::io(path, "opening"))?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|error| bad(format!("is not a wheel: {error}")))?;
    let mut info = WheelInfo::default();
    let names = archive
        .file_names()
        .map(|name| name.map(|name| name.to_string()))
        .collect::<std::result::Result<Vec<String>, _>>()
        .map_err(|error| bad(format!("is damaged: {error}")))?;
    for name in names {
        if [".so", ".pyd", ".dylib", ".dll"]
            .iter()
            .any(|extension| name.ends_with(extension))
        {
            info.compiled = true;
        }
        // a script with no entry point, such as a compiled program
        if let Some((folder, script)) = name.split_once(".data/scripts/")
            && !folder.contains('/')
            && !script.is_empty()
            && !script.contains('/')
        {
            // Windows starts `ruff.exe` as `ruff`
            let command = script.strip_suffix(".exe").unwrap_or(script);
            info.commands.insert(command.to_string(), name.clone());
        }
        let Some((folder, inside)) = name.split_once(".dist-info/") else {
            continue;
        };
        if folder.contains('/') || !matches!(inside, "METADATA" | "entry_points.txt") {
            continue;
        }
        let mut body = String::new();
        archive
            .by_name(&name)
            .map_err(|error| bad(format!("is damaged: {error}")))?
            .take(1024 * 1024)
            .read_to_string(&mut body)
            .map_err(super::home::io(path, "reading"))?;
        if inside == "METADATA" {
            read_metadata(&body, &mut info);
        } else {
            read_entry_points(&body, &mut info.commands);
        }
    }
    Ok(info)
}

fn read_metadata(body: &str, info: &mut WheelInfo) {
    for line in body.as_bytes().lines().map_while(std::io::Result::ok) {
        let Some((key, value)) = line.split_once(": ") else {
            break;
        };
        let value = value.trim().to_string();
        if value.is_empty() || value == "UNKNOWN" {
            continue;
        }
        match key {
            "Summary" => info.summary = Some(value),
            "Author" | "Maintainer" => {
                info.author.get_or_insert(value);
            }
            "Author-email" | "Maintainer-email" => {
                let name = value.split_once('<').map_or("", |(name, _)| name);
                let name = name.trim().trim_matches('"');
                if !name.is_empty() {
                    info.author.get_or_insert(name.to_string());
                }
            }
            "License-Expression" | "License" => info.licence = Some(value),
            "Project-URL" => {
                if let Some((label, url)) = value.split_once(", ")
                    && ["source", "repository", "github", "code", "homepage"]
                        .contains(&label.to_ascii_lowercase().as_str())
                {
                    info.repository = Some(url.to_string());
                }
            }
            _ => {}
        }
    }
}

fn read_entry_points(body: &str, commands: &mut BTreeMap<String, String>) {
    let mut wanted = false;
    for line in body.lines().map(str::trim) {
        if line.starts_with('[') {
            wanted = line == "[console_scripts]";
        } else if wanted
            && let Some((name, target)) = line.split_once('=')
            && !name.trim().contains(['/', '\\'])
        {
            // an optional extra such as `[d]` says nothing about what starts
            let target = target.split('[').next().unwrap_or(target).trim();
            commands.insert(name.trim().to_string(), target.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Tags, best};

    #[test]
    fn the_most_specific_wheel_that_fits_wins() {
        let tags = Tags(
            [
                "cp312-cp312-manylinux_2_17_x86_64",
                "cp312-abi3-manylinux_2_17_x86_64",
                "cp39-abi3-manylinux_2_17_x86_64",
                "py3-none-any",
            ]
            .map(str::to_string)
            .to_vec(),
        );
        let pick = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(ToString::to_string).collect();
            best(&names, &tags, Clone::clone).cloned()
        };
        assert_eq!(
            pick(&[
                "a-1-py3-none-any.whl",
                "a-1-cp312-cp312-manylinux2014_x86_64.manylinux_2_17_x86_64.whl",
            ])
            .as_deref(),
            Some("a-1-cp312-cp312-manylinux2014_x86_64.manylinux_2_17_x86_64.whl")
        );
        assert_eq!(
            pick(&["a-1-cp39-abi3-manylinux_2_17_x86_64.whl"]).as_deref(),
            Some("a-1-cp39-abi3-manylinux_2_17_x86_64.whl")
        );
        assert_eq!(pick(&["a-1-cp312-cp312-win_amd64.whl", "a-1.tar.gz"]), None);
        // `py2.py3` means either one
        assert_eq!(
            pick(&["a-1-py2.py3-none-any.whl"]).as_deref(),
            Some("a-1-py2.py3-none-any.whl")
        );
    }
}
