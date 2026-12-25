use std::fmt;

use serde::Serialize;

use crate::{
    contract::{Stop, StopCode},
    error::Result,
    source::{RefSpec, Source},
};

/// Where a tool comes from. The word before the colon in `npm:prettier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Npm,
    Pypi,
    Git,
    Cargo,
    Go,
    Release,
    Nodget,
    Brew,
    Apt,
    Dnf,
    Pacman,
    Winget,
}

impl Origin {
    pub const ALL: [Self; 12] = [
        Self::Npm,
        Self::Pypi,
        Self::Git,
        Self::Cargo,
        Self::Go,
        Self::Release,
        Self::Nodget,
        Self::Brew,
        Self::Apt,
        Self::Dnf,
        Self::Pacman,
        Self::Winget,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pypi => "pypi",
            Self::Git => "git",
            Self::Cargo => "cargo",
            Self::Go => "go",
            Self::Release => "release",
            Self::Nodget => "nodget",
            Self::Brew => "brew",
            Self::Apt => "apt",
            Self::Dnf => "dnf",
            Self::Pacman => "pacman",
            Self::Winget => "winget",
        }
    }

    /// Of a saved name, which only Git writes without its source.
    pub fn of(id: &str) -> Self {
        id.split_once(':')
            .and_then(|(prefix, _)| Self::from_prefix(prefix))
            .unwrap_or(Self::Git)
    }

    fn from_prefix(prefix: &str) -> Option<Self> {
        Some(match prefix {
            "npm" => Self::Npm,
            "pypi" => Self::Pypi,
            "cargo" | "crates" => Self::Cargo,
            "go" => Self::Go,
            "release" => Self::Release,
            "nodget" => Self::Nodget,
            "brew" => Self::Brew,
            "apt" => Self::Apt,
            "dnf" => Self::Dnf,
            "pacman" => Self::Pacman,
            "winget" => Self::Winget,
            _ => return None,
        })
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.pad(self.as_str())
    }
}

/// One tool from one source, with whatever version was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRef {
    pub origin: Origin,
    /// `prettier`, `golang.org/x/tools/cmd/goimports`, or for Git the whole
    /// source without its ref, such as `github:owner/repo`
    pub name: String,
    pub requested: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Tool(ToolRef),
    /// a name with no source, which never picks one by itself
    Bare(String),
    Local(String),
}

impl ToolRef {
    pub fn new(origin: Origin, name: impl Into<String>, requested: Option<String>) -> Self {
        Self {
            origin,
            name: name.into(),
            requested,
        }
    }

    /// The name to use everywhere, without a version.
    pub fn id(&self) -> String {
        match self.origin {
            Origin::Git => self.name.clone(),
            origin => format!("{origin}:{}", self.name),
        }
    }

    /// `nodget:mira/shipit` is `@mira/shipit` to every npm client.
    pub fn npm_name(&self) -> std::borrow::Cow<'_, str> {
        match self.origin {
            Origin::Nodget => format!("@{}", self.name).into(),
            _ => self.name.as_str().into(),
        }
    }

    pub fn at(&self, version: &str) -> String {
        match self.origin {
            Origin::Git => format!("{}#{version}", self.name),
            _ => format!("{}@{version}", self.id()),
        }
    }
}

impl fmt::Display for ToolRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.requested {
            Some(requested) if self.origin == Origin::Git => {
                write!(formatter, "{}{requested}", self.name)
            }
            Some(requested) => write!(formatter, "{}@{requested}", self.id()),
            None => formatter.write_str(&self.id()),
        }
    }
}

/// The name without a version. A scope starts with `@` too.
pub fn plain(name: &str) -> &str {
    match name.rfind('@') {
        Some(at) if at > 0 => &name[..at],
        _ => name,
    }
}

fn invalid(input: &str, why: &str) -> crate::error::NodgetError {
    Stop::new(
        StopCode::NotFound,
        format!("`{input}` is not a tool name Nodget can use: {why}"),
    )
    .next("nodget search \"what you need\"")
    .into()
}

pub fn parse(input: &str) -> Result<Parsed> {
    let input = input.trim();
    if input.is_empty() || input.chars().any(crate::display::is_hidden_char) {
        return Err(invalid(input, "it is empty or has hidden characters"));
    }
    if let Some((prefix, rest)) = input.split_once(':')
        && let Some(origin) = Origin::from_prefix(prefix)
    {
        return parse_named(input, origin, rest).map(Parsed::Tool);
    }
    match Source::parse(input) {
        Ok(Source::Local { .. }) => Ok(Parsed::Local(input.to_string())),
        Ok(source @ (Source::Github { .. } | Source::Git { .. })) => {
            Ok(Parsed::Tool(git_ref(&source)))
        }
        Ok(Source::Npm { .. }) => parse_named(input, Origin::Npm, input).map(Parsed::Tool),
        Err(crate::error::NodgetError::UnsupportedSource(_)) => {
            if input.starts_with('-') || input.contains(char::is_whitespace) {
                return Err(invalid(input, "names have no spaces or leading dash"));
            }
            Ok(Parsed::Bare(input.to_string()))
        }
        Err(error) => Err(error),
    }
}

/// A name for a rule, written the way saved names are, so it can match them.
pub fn pattern(input: &str) -> Result<String> {
    let input = input.trim();
    if input == "*" {
        return Ok(input.to_string());
    }
    let versions = || {
        Stop::new(
            StopCode::NotFound,
            format!("`{input}` names a version, and a rule is for every version of a tool"),
        )
    };
    if !input.contains('*') {
        return match parse(input)? {
            Parsed::Tool(tool) if tool.requested.is_some() => {
                Err(versions().with("name", tool.id()).into())
            }
            Parsed::Tool(tool) => Ok(tool.id()),
            _ => Err(needs_source(input)),
        };
    }
    let Some((prefix, rest)) = input.split_once(':') else {
        return Err(needs_source(input));
    };
    let Some(origin) = Origin::from_prefix(prefix) else {
        // `github:acme/*` and addresses, kept as they are
        return Ok(input.to_string());
    };
    if !rest.starts_with("https://") && split_version(rest).1.is_some() {
        return Err(versions().into());
    }
    let rest = match origin {
        Origin::Pypi => rest.to_ascii_lowercase().replace(['_', '.'], "-"),
        _ => rest.to_string(),
    };
    Ok(format!("{origin}:{rest}"))
}

fn needs_source(input: &str) -> crate::error::NodgetError {
    Stop::new(
        StopCode::NotFound,
        format!("`{input}` needs its source, such as npm:{input} or npm:@scope/*"),
    )
    .into()
}

fn git_ref(source: &Source) -> ToolRef {
    let requested = source.reference().map(|reference| match reference {
        RefSpec::Commit(commit) => format!("#{commit}"),
        RefSpec::Named(name) => format!("@{name}"),
    });
    let raw = source.raw();
    let name = requested
        .as_deref()
        .and_then(|suffix| {
            // a commit may have been written with either sign
            raw.to_ascii_lowercase()
                .ends_with(&suffix[1..].to_ascii_lowercase())
                .then(|| raw[..raw.len() - suffix.len()].to_string())
        })
        .unwrap_or_else(|| raw.to_string());
    ToolRef::new(Origin::Git, name, requested)
}

fn parse_named(input: &str, origin: Origin, rest: &str) -> Result<ToolRef> {
    // an npm tarball URL is its own name, and its pin is part of it
    if origin == Origin::Npm && (rest.starts_with("https://") || rest.starts_with("http://")) {
        return Ok(ToolRef::new(origin, rest, None));
    }
    let (name, requested) = match origin {
        Origin::Pypi => match rest.split_once("==") {
            Some((name, version)) => (name, Some(version)),
            None => split_version(rest),
        },
        _ => split_version(rest),
    };
    if requested.is_some_and(|version| version.trim().is_empty()) {
        return Err(invalid(input, "the version after `@` is empty"));
    }
    let name = match origin {
        Origin::Pypi => normalise_pypi(name),
        Origin::Npm => name.to_string(),
        _ => name.trim_end_matches('/').to_string(),
    };
    check_name(input, origin, &name)?;
    Ok(ToolRef::new(origin, name, requested.map(str::to_string)))
}

fn split_version(rest: &str) -> (&str, Option<&str>) {
    match rest.rfind('@').filter(|index| *index > 0) {
        Some(index) => (&rest[..index], Some(&rest[index + 1..])),
        None => (rest, None),
    }
}

/// PEP 503
pub fn normalise_pypi(name: &str) -> String {
    let (base, extras) = match name.split_once('[') {
        Some((base, extras)) => (base, format!("[{extras}")),
        None => (name, String::new()),
    };
    let mut output = String::with_capacity(name.len());
    for part in base.split(['-', '_', '.']).filter(|part| !part.is_empty()) {
        if !output.is_empty() {
            output.push('-');
        }
        output.push_str(&part.to_ascii_lowercase());
    }
    output + &extras
}

// these names become arguments, paths and URLs, so only plain ones pass
fn check_name(input: &str, origin: Origin, name: &str) -> Result<()> {
    let slashes = name.matches('/').count();
    let shape = match origin {
        Origin::Npm => {
            if let Some(scoped) = name.strip_prefix('@') {
                scoped
                    .split_once('/')
                    .is_some_and(|(scope, name)| !scope.is_empty() && !name.is_empty())
                    && slashes == 1
            } else {
                slashes == 0
            }
        }
        Origin::Release | Origin::Nodget => slashes == 1,
        Origin::Go => slashes >= 1 && name.contains('.'),
        Origin::Brew => slashes == 0 || slashes == 2,
        _ => slashes == 0,
    };
    let characters = name.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || matches!(character, '-' | '_' | '.' | '/' | '@' | '+' | '~')
            || (origin == Origin::Pypi && matches!(character, '[' | ']' | ','))
    });
    let parts = name
        .split('/')
        .all(|part| !part.is_empty() && part != "." && part != ".." && !part.starts_with('-'));
    if !(shape && characters && parts) {
        let expected = match origin {
            Origin::Npm => "npm:name or npm:@scope/name",
            Origin::Go => "go:host/path/command",
            Origin::Release => "release:owner/repo",
            Origin::Nodget => "nodget:owner/tool",
            _ => "source:name",
        };
        return Err(invalid(input, &format!("expected {expected}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Origin, Parsed, ToolRef, parse};

    fn tool(input: &str) -> ToolRef {
        match parse(input).unwrap() {
            Parsed::Tool(tool) => tool,
            other => panic!("{input} parsed as {other:?}"),
        }
    }

    #[test]
    fn a_source_prefix_names_one_tool() {
        for (input, origin, name, requested) in [
            ("npm:prettier", Origin::Npm, "prettier", None),
            (
                "npm:@angular/cli@20",
                Origin::Npm,
                "@angular/cli",
                Some("20"),
            ),
            ("pypi:Foo_Bar==1.2", Origin::Pypi, "foo-bar", Some("1.2")),
            ("pypi:ruff@0.9.0", Origin::Pypi, "ruff", Some("0.9.0")),
            (
                "go:golang.org/x/tools/cmd/goimports@v0.30.0",
                Origin::Go,
                "golang.org/x/tools/cmd/goimports",
                Some("v0.30.0"),
            ),
            ("release:sharkdp/fd", Origin::Release, "sharkdp/fd", None),
            (
                "github:ada/tool@v1",
                Origin::Git,
                "github:ada/tool",
                Some("@v1"),
            ),
        ] {
            let parsed = tool(input);
            assert_eq!(parsed.origin, origin, "{input}");
            assert_eq!(parsed.name, name, "{input}");
            assert_eq!(parsed.requested.as_deref(), requested, "{input}");
        }
        assert_eq!(
            tool("npm:@angular/cli@20").to_string(),
            "npm:@angular/cli@20"
        );
        assert_eq!(tool("github:ada/tool@v1").to_string(), "github:ada/tool@v1");
    }

    #[test]
    fn a_bare_name_never_picks_a_source() {
        assert_eq!(
            parse("prettier").unwrap(),
            Parsed::Bare("prettier".to_string())
        );
        assert!(matches!(parse("./tool").unwrap(), Parsed::Local(_)));
    }

    #[test]
    fn names_that_could_become_flags_paths_or_urls_are_refused() {
        for input in [
            "npm:-rf",
            "npm:../evil",
            "npm:a/b",
            "npm:@scope",
            "pypi:a/../b",
            "cargo:x;y",
            "release:owner",
            "release:owner/..",
            "go:fmt",
            "npm:demo@",
            "npm:de\u{202e}mo",
        ] {
            assert!(parse(input).is_err(), "accepted {input}");
        }
    }
}
