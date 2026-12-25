//! The package list npm worked out, in npm's own lock format.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    process::Stdio,
};

use serde_json::{Map, Value, json};

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
    report, time, toolchain,
};

use super::{LOCK, PACKAGE, Registry, missing, text};
use crate::tool::{
    files::{self, FileCache},
    home,
    model::{PackagePin, libc_name},
};

pub struct Lock {
    body: Value,
}

/// One package in the list, at one place in `node_modules`.
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub version: String,
    pub url: String,
    pub digest: String,
    pub optional: bool,
    pub install_script: bool,
    fields: Value,
}

impl Lock {
    pub fn parse(body: &str) -> Result<Self> {
        serde_json::from_str(body)
            .map(|body| Self { body })
            .map_err(|source| NodgetError::Json {
                context: "reading a saved npm package list".to_string(),
                source,
            })
    }

    /// The list for a package that needs nothing else, which npm would only
    /// copy out of the same facts. Nothing when npm has more to work out.
    pub fn alone(name: &str, spec: &str, manifest: &Value) -> Option<Self> {
        let more = [
            "dependencies",
            "optionalDependencies",
            "peerDependencies",
            "bundleDependencies",
            "bundledDependencies",
            "_hasShrinkwrap",
            "gypfile",
        ];
        let nothing = |value: &Value| match value {
            Value::Null | Value::Bool(false) => true,
            Value::Array(list) => list.is_empty(),
            Value::Object(map) => map.is_empty(),
            _ => false,
        };
        if !more.iter().all(|key| nothing(&manifest[*key])) {
            return None;
        }
        let dist = &manifest["dist"];
        files::digest_from_sri(dist["integrity"].as_str()?)?;
        let mut fields = json!({
            "version": manifest["version"].as_str()?,
            "resolved": dist["tarball"].as_str()?,
            "integrity": dist["integrity"],
        });
        for key in ["license", "engines", "os", "cpu", "libc"] {
            if !nothing(&manifest[key]) {
                fields[key] = manifest[key].clone();
            }
        }
        if !nothing(&manifest["bin"]) {
            fields["bin"] = manifest["bin"].clone();
            let commands = Entry::read(name, &fields).ok()?.commands(name);
            fields["bin"] = json!(
                commands
                    .iter()
                    .map(|(command, path)| (command, path.trim_start_matches("./")))
                    .collect::<BTreeMap<_, _>>()
            );
        }
        let scripts = &manifest["scripts"];
        if ["preinstall", "install", "postinstall"]
            .iter()
            .any(|script| !scripts[*script].is_null())
        {
            fields["hasInstallScript"] = json!(true);
        }
        let root = json!({"name": "nodget-tool", "version": "0.0.0", "dependencies": {name: spec}});
        let place = format!("node_modules/{name}");
        Some(Self {
            body: json!({
                "name": "nodget-tool", "version": "0.0.0", "lockfileVersion": 3, "requires": true,
                "packages": {"": root, place: fields},
            }),
        })
    }

    pub fn make(
        registry: &Registry,
        cache: &FileCache,
        package: &Value,
        before: Option<u64>,
    ) -> Result<Self> {
        report::step("Asking npm for the full package list");
        let work = tempfile::tempdir().map_err(home::io(cache.paths().root(), "making room in"))?;
        let write = |name: &str, body: &str| {
            let path = work.path().join(name);
            fs::write(&path, body).map_err(home::io(&path, "writing"))
        };
        write(PACKAGE, &package.to_string())?;
        let resolver = cache.paths().root().join("npm").join("resolver");
        cache.paths().ensure_managed_dir(&resolver)?;
        let mut command = npm_command(work.path())?;
        command
            .args(["install", "--package-lock-only", "--ignore-scripts"])
            .args(["--allow-git=none", "--no-audit", "--no-fund"])
            // by itself npm waits for over a minute before it gives up
            .args(["--fetch-retry-mintimeout=1000"])
            .args(["--fetch-retry-maxtimeout=5000"])
            .arg(format!("--registry={}/", registry.url))
            .arg(format!("--cache={}", resolver.display()))
            .stdin(Stdio::null());
        if registry.key().is_some() {
            // npm trusts its saved list for a minute, and a release may have
            // been taken back since
            command.arg("--prefer-online");
        }
        if let Some(before) = before {
            command.arg(format!("--before={}", time::rfc3339(before)));
        }
        if let Some(login) = registry.login() {
            // in the environment, so it never shows in a process list
            command.env(
                format!("npm_config_{}/:_authToken", registry.npm_scope()),
                login.token(),
            );
        }
        let output = command
            .output()
            .map_err(home::io(work.path(), "running npm in"))?;
        if !output.status.success() {
            return Err(explain(&String::from_utf8_lossy(&output.stderr), before));
        }
        let path = work.path().join(LOCK);
        let body = fs::read_to_string(&path).map_err(home::io(&path, "reading"))?;
        Self::parse(&body)
    }

    fn entries(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.body
            .get("packages")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(path, _)| !path.is_empty())
    }

    pub fn root(&self, name: &str) -> Result<Entry> {
        let path = format!("node_modules/{name}");
        self.entries()
            .find(|(place, _)| **place == path)
            .map(|(place, fields)| Entry::read(place, fields))
            .transpose()?
            .ok_or_else(|| {
                NodgetError::NpmResolution(format!("npm left `{name}` out of its package list"))
            })
    }

    /// Everything that will be unpacked here. Optional packages for other
    /// systems, and whatever only they need, stay in the list but are never
    /// fetched.
    pub fn for_this_computer(&self) -> Result<Vec<Entry>> {
        let all: BTreeMap<&String, &Value> = self.entries().collect();
        let mut wanted = BTreeSet::new();
        let mut open = vec![("", &self.body["packages"][""])];
        while let Some((from, fields)) = open.pop() {
            for key in ["dependencies", "optionalDependencies", "peerDependencies"] {
                for name in fields[key].as_object().into_iter().flat_map(Map::keys) {
                    // it uses that one when something else brings it
                    if key == "peerDependencies"
                        && fields["peerDependenciesMeta"][name]["optional"] == true
                    {
                        continue;
                    }
                    let Some((path, fields)) = nearest(&all, from, name) else {
                        continue;
                    };
                    let left_out = Entry::read(path, fields)
                        .is_ok_and(|entry| entry.optional && !entry.fits());
                    if !left_out && wanted.insert(path) {
                        open.push((path, fields));
                    }
                }
            }
        }
        all.into_iter()
            .filter(|(path, _)| wanted.contains(path.as_str()))
            .filter(|(_, fields)| fields.get("inBundle").and_then(Value::as_bool) != Some(true))
            .map(|(path, fields)| Entry::read(path, fields))
            .collect()
    }

    /// The list without addresses, so a mirror gives the same tool.
    pub fn canonical(&self, name: &str, version: &str) -> Result<String> {
        let mut exact = Self {
            body: self.body.clone(),
        };
        exact.body["packages"][""]["dependencies"][name] = json!(version);
        exact.with_addresses(|entry| {
            format!(
                "https://registry.npmjs.org/{}/-/{}-{}.tgz",
                entry.name,
                entry.name.rsplit('/').next().unwrap_or_default(),
                entry.version
            )
        })
    }

    pub fn with_addresses(&self, address: impl Fn(&Entry) -> String) -> Result<String> {
        let mut body = self.body.clone();
        if let Some(packages) = body.get_mut("packages").and_then(Value::as_object_mut) {
            for (path, fields) in packages.iter_mut().filter(|(path, _)| !path.is_empty()) {
                if fields.get("inBundle").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let entry = Entry::read(path, fields)?;
                if let Some(fields) = fields.as_object_mut() {
                    fields.insert("resolved".to_string(), json!(address(&entry)));
                }
            }
        }
        Ok(body.to_string())
    }
}

/// The copy of `name` that a package at `from` gets, looked for the way Node
/// does.
fn nearest<'a>(
    all: &BTreeMap<&'a String, &'a Value>,
    from: &str,
    name: &str,
) -> Option<(&'a str, &'a Value)> {
    let mut base = from;
    loop {
        let path = if base.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{base}/node_modules/{name}")
        };
        if let Some((path, fields)) = all.get_key_value(&path) {
            return Some((path.as_str(), fields));
        }
        if base.is_empty() {
            return None;
        }
        base = base
            .rfind("/node_modules/")
            .map_or("", |end| base.get(..end).unwrap_or_default());
    }
}

impl Entry {
    fn read(path: &str, fields: &Value) -> Result<Self> {
        let name = text(fields, "name").unwrap_or_else(|| {
            path.rsplit("node_modules/")
                .next()
                .unwrap_or(path)
                .to_string()
        });
        let version = text(fields, "version").unwrap_or_default();
        let unpinned = |why: &str| -> NodgetError {
            Stop::new(
                StopCode::Refused,
                format!("it needs `{name}`, which {why}, so its files cannot be fixed in advance"),
            )
            .into()
        };
        let url = text(fields, "resolved").unwrap_or_default();
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(unpinned("does not come from a registry"));
        }
        let digest = text(fields, "integrity")
            .and_then(|integrity| files::digest_from_sri(&integrity))
            .ok_or_else(|| unpinned("has no sha512 hash"))?;
        let flag = |key: &str| fields.get(key).and_then(Value::as_bool) == Some(true);
        Ok(Self {
            version,
            url,
            digest,
            optional: flag("optional") || flag("devOptional"),
            install_script: flag("hasInstallScript"),
            fields: fields.clone(),
            name,
        })
    }

    pub fn pin(&self) -> PackagePin {
        PackagePin {
            name: self.name.clone(),
            version: self.version.clone(),
        }
    }

    /// Enough of its manifest for a package manager to place it.
    pub fn manifest(&self) -> Value {
        let mut manifest = json!({"name": self.name, "version": self.version});
        for key in [
            "dependencies",
            "optionalDependencies",
            "peerDependencies",
            "peerDependenciesMeta",
            "bin",
            "engines",
            "os",
            "cpu",
            "libc",
            "hasInstallScript",
        ] {
            if let Some(value) = self.fields.get(key) {
                manifest[key] = value.clone();
            }
        }
        manifest
    }

    pub fn engine(&self, name: &str) -> Option<String> {
        text(self.fields.get("engines")?, name)
    }

    pub fn commands(&self, name: &str) -> BTreeMap<String, String> {
        let short = name.rsplit('/').next().unwrap_or(name);
        match self.fields.get("bin") {
            Some(Value::String(path)) => [(short.to_string(), path.clone())].into(),
            Some(Value::Object(bins)) => bins
                .iter()
                .filter(|(name, _)| !name.contains(['/', '\\']) && !name.starts_with('.'))
                .filter_map(|(name, path)| Some((name.clone(), path.as_str()?.to_string())))
                .collect(),
            _ => BTreeMap::new(),
        }
    }

    fn fits(&self) -> bool {
        let empty = Map::new();
        let fields = self.fields.as_object().unwrap_or(&empty);
        allows(fields.get("os"), node_os())
            && allows(fields.get("cpu"), node_cpu())
            && (!cfg!(target_os = "linux")
                || allows(
                    fields.get("libc"),
                    if libc_name() == "musl" {
                        "musl"
                    } else {
                        "glibc"
                    },
                ))
    }

    pub fn check_platform(&self, name: &str) -> Result<()> {
        if self.fits() {
            return Ok(());
        }
        Err(Stop::new(
            StopCode::CannotRunHere,
            format!(
                "{name} {} does not support this computer ({} {})",
                self.version,
                node_os(),
                node_cpu()
            ),
        )
        .with("os", self.fields.get("os"))
        .with("cpu", self.fields.get("cpu"))
        .into())
    }
}

/// npm's rule: `!name` excludes, and any plain name makes it a closed list.
fn allows(list: Option<&Value>, here: &str) -> bool {
    let names: Vec<&str> = match list {
        Some(Value::String(name)) => vec![name],
        Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).collect(),
        _ => return true,
    };
    let excluded = names
        .iter()
        .any(|name| name.strip_prefix('!') == Some(here));
    let mut named = names
        .iter()
        .filter(|name| !name.starts_with('!'))
        .peekable();
    !excluded && (named.peek().is_none() || named.any(|name| *name == here || *name == "any"))
}

fn node_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

fn node_cpu() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

/// npm with none of the caller's settings except how to reach the network.
pub fn npm_command(dir: &std::path::Path) -> Result<std::process::Command> {
    let mut command = toolchain::command_on_path("npm").ok_or_else(|| missing("npm"))?;
    command.current_dir(dir);
    clean_environment(&mut command);
    let empty = dir.join(".nodget-npmrc");
    fs::write(&empty, "").map_err(home::io(&empty, "writing"))?;
    command
        .env("npm_config_userconfig", &empty)
        .env("npm_config_globalconfig", dir.join(".nodget-global-npmrc"))
        .env("npm_config_update_notifier", "false");
    Ok(command)
}

pub fn clean_environment(command: &mut std::process::Command) {
    for (name, _) in std::env::vars_os() {
        let lower = name.to_string_lossy().to_ascii_lowercase();
        let network =
            lower.contains("proxy") || lower.ends_with("cafile") || lower.ends_with("_ca");
        let steers = lower.starts_with("npm_")
            || lower.starts_with("pnpm_")
            || lower.starts_with("bun_")
            || lower == "node_options"
            || lower == "node_path";
        if steers && !network {
            command.env_remove(name);
        }
    }
}

fn explain(stderr: &str, before: Option<u64>) -> NodgetError {
    let lines: Vec<_> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("npm error "))
        .filter(|line| !line.starts_with("A complete log") && !line.trim().is_empty())
        .take(3)
        .collect();
    let message = if lines.is_empty() {
        "npm could not work out the package list".to_string()
    } else {
        format!(
            "npm could not work out the package list: {}",
            lines.join(". ")
        )
    };
    if stderr.contains("EBADPLATFORM") {
        // "Unsupported platform for x@1: wanted {..} (current: {..})"
        let why = lines.iter().find_map(|line| line.strip_prefix("notsup "));
        let why = why.unwrap_or("one of its packages is made for another system");
        return Stop::new(StopCode::CannotRunHere, why).into();
    }
    let code = if [
        "ENOTFOUND",
        "ECONNREFUSED",
        "ETIMEDOUT",
        "EAI_AGAIN",
        "ECONNRESET",
        "ENETUNREACH",
        "EHOSTUNREACH",
        "code E429",
        "code E5",
    ]
    .iter()
    .any(|sign| stderr.contains(sign))
    {
        StopCode::SourceUnreachable
    } else if ["ETARGET", "E404", "notarget"]
        .iter()
        .any(|sign| stderr.contains(sign))
    {
        StopCode::NotFound
    } else if ["EALLOWGIT", "allow-git"]
        .iter()
        .any(|sign| stderr.contains(sign))
    {
        StopCode::Refused
    } else {
        return NodgetError::NpmResolution(message);
    };
    let mut stop = Stop::new(code, message);
    if let Some(before) = before
        && code == StopCode::NotFound
    {
        stop = stop.with("releases_before", time::rfc3339(before));
    }
    stop.into()
}

#[cfg(test)]
mod tests;
