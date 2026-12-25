//! Which of a release's files is the one for this computer.

use crate::{
    contract::{Stop, StopCode},
    error::Result,
};

use super::{
    super::{
        model::{libc_name, platform},
        spec::ToolRef,
    },
    Asset,
};

const ENDINGS: [&str; 8] = [
    ".tar.gz", ".tgz", ".zip", ".tar.xz", ".tar.bz2", ".tar.zst", ".exe", "",
];

/// How well a file name fits this computer, or nothing when it is for another.
pub(super) fn fits(name: &str, os: &str, arch: &str, libc: &str) -> Option<i32> {
    let name = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    let never = [
        ".sha",
        ".sig",
        ".asc",
        ".pem",
        ".minisig",
        ".sbom",
        ".json",
        ".txt",
        ".md5",
        ".deb",
        ".rpm",
        ".apk",
        ".msi",
        ".pkg",
        ".dmg",
        ".appimage",
        ".whl",
        ".crt",
        ".cert",
        ".yml",
        ".yaml",
        ".xml",
        ".vsix",
        ".gem",
        ".jar",
        ".b3",
        "source",
        "vendor",
        "debuginfo",
        "symbols",
        ".pdb",
        ".intoto",
        ".cdx",
        ".spdx",
        ".snap",
        ".flatpak",
        ".1",
    ];
    if has(&never) && !name.ends_with(".tar.gz") && !name.ends_with(".zip")
        || has(&["debuginfo", "symbols", "vendored", "-src"])
    {
        return None;
    }
    let systems: [(&str, &[&str]); 3] = [
        ("linux", &["linux", "musl"]),
        ("macos", &["darwin", "macos", "apple", "osx", "mac"]),
        ("windows", &["windows", "win32", "win64", "pc-win", ".exe"]),
    ];
    // "darwin" has "win" inside, so a system is only looked for by whole names
    let mine = systems.iter().find(|(system, _)| *system == os)?;
    if !has(mine.1) {
        return None;
    }
    let machines: [(&str, &[&str]); 4] = [
        (
            "x86_64",
            &[
                "x86_64", "x64", "amd64", "x86-64", "win64", "linux64", "64bit", "64-bit",
            ],
        ),
        ("aarch64", &["aarch64", "arm64", "armv8"]),
        (
            "arm",
            &[
                "armv7", "armv6", "armhf", "arm-", "arm.", "armv5", "gnueabi",
            ],
        ),
        (
            "other",
            &[
                "i386", "i686", "x86.", "x86-", "386", "ppc64", "s390x", "riscv", "mips", "loong",
                "32bit", "32-bit",
            ],
        ),
    ];
    let mut score = 100;
    let named = |machine: &str| {
        machines
            .iter()
            .find(|(name, _)| *name == machine)
            .is_some_and(|(_, words)| has(words))
    };
    if has(&["universal", "all"]) && os == "macos" {
        score -= 5;
    } else if !named(arch) {
        // a name with no machine in it is nearly always the common one
        if arch != "x86_64"
            || machines
                .iter()
                .any(|(machine, _)| *machine != "x86_64" && named(machine))
        {
            return None;
        }
        score -= 20;
    }
    if os == "linux" {
        let musl = name.contains("musl");
        match (libc, musl) {
            // a musl build is nearly always fixed to nothing, so it runs anywhere
            ("glibc" | "gnu", true) => score -= 2,
            ("musl", false) if has(&["gnu", "glibc"]) => return None,
            ("musl", false) => score -= 10,
            _ => {}
        }
    }
    let ending = ENDINGS.iter().position(|ending| name.ends_with(ending))?;
    Some(score - i32::try_from(ending).unwrap_or(0) - i32::from(name.len() > 60))
}

pub(super) fn pick(assets: &[Asset], tool: &ToolRef) -> Result<Asset> {
    if assets.is_empty() {
        return Err(Stop::new(
            StopCode::NotFound,
            format!("{tool} is a release with no files to download"),
        )
        .next(format!("nodget run {}", tool.id()))
        .into());
    }
    let short = tool
        .name
        .rsplit('/')
        .next()
        .unwrap_or(&tool.name)
        .to_lowercase();
    assets
        .iter()
        .filter_map(|asset| {
            let score = fits(
                &asset.name,
                std::env::consts::OS,
                std::env::consts::ARCH,
                libc_name(),
            )?;
            Some((
                score + i32::from(asset.name.to_lowercase().starts_with(&short)) * 10,
                asset,
            ))
        })
        // the shorter name is the plain build, not a variant of it
        .max_by_key(|(score, asset)| (*score, std::cmp::Reverse(asset.name.len())))
        .map(|(_, asset)| asset.clone())
        .ok_or_else(|| {
            Stop::new(
                StopCode::CannotRunHere,
                format!(
                    "{} has no ready-made file for this computer ({})",
                    tool.id(),
                    platform()
                ),
            )
            .with(
                "files",
                assets
                    .iter()
                    .map(|asset| &asset.name)
                    .take(20)
                    .collect::<Vec<_>>(),
            )
            .next(format!(
                "nodget search {}",
                crate::display::shell_quote(&short)
            ))
            .into()
        })
}

#[cfg(test)]
mod tests {
    use super::fits;

    fn best<'a>(names: &[&'a str], os: &str, arch: &str, libc: &str) -> Option<&'a str> {
        names
            .iter()
            .filter_map(|name| Some((fits(name, os, arch, libc)?, *name)))
            .max_by_key(|(score, name)| (*score, std::cmp::Reverse(name.len())))
            .map(|(_, name)| name)
    }

    #[test]
    fn the_right_download_is_picked_for_each_computer() {
        let fd = [
            "fd-v10.3.0-aarch64-apple-darwin.tar.gz",
            "fd-v10.3.0-aarch64-unknown-linux-gnu.tar.gz",
            "fd-v10.3.0-i686-pc-windows-msvc.zip",
            "fd-v10.3.0-x86_64-pc-windows-msvc.zip",
            "fd-v10.3.0-x86_64-unknown-linux-gnu.tar.gz",
            "fd-v10.3.0-x86_64-unknown-linux-musl.tar.gz",
            "fd-musl_10.3.0_amd64.deb",
        ];
        assert_eq!(best(&fd, "linux", "x86_64", "glibc"), Some(fd[4]));
        assert_eq!(best(&fd, "linux", "x86_64", "musl"), Some(fd[5]));
        assert_eq!(best(&fd, "macos", "aarch64", ""), Some(fd[0]));
        assert_eq!(best(&fd, "windows", "x86_64", ""), Some(fd[3]));
        assert_eq!(best(&fd, "macos", "x86_64", ""), None);
        let jq = [
            "jq-linux-amd64",
            "jq-linux-arm64",
            "jq-linux-i386",
            "jq-macos-arm64",
            "jq-windows-amd64.exe",
            "sha256sum.txt",
        ];
        assert_eq!(best(&jq, "linux", "x86_64", "glibc"), Some(jq[0]));
        assert_eq!(best(&jq, "windows", "x86_64", ""), Some(jq[4]));
        assert_eq!(best(&jq, "macos", "aarch64", ""), Some(jq[3]));
    }
}
