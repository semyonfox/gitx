use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{
    error::{NodgetError, Result},
    npm,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceKind {
    Local,
    Github,
    Git,
    Npm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Local {
        raw: String,
        path: PathBuf,
    },
    Github {
        raw: String,
        owner: String,
        repo: String,
        remote: String,
        reference: Option<RefSpec>,
    },
    Git {
        raw: String,
        remote: String,
        reference: Option<RefSpec>,
    },
    Npm {
        raw: String,
        package: String,
        version: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefSpec {
    Named(String),
    Commit(String),
}

impl Source {
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();

        if trimmed.is_empty() {
            return Err(NodgetError::UnsupportedSource(input.to_string()));
        }

        if trimmed.chars().any(char::is_control) {
            return Err(NodgetError::Message(
                "source cannot contain control characters".to_string(),
            ));
        }

        if trimmed.starts_with("github:") {
            return parse_github(trimmed);
        }

        if trimmed.starts_with("gitlab:") {
            return parse_hosted_git(trimmed, "gitlab", "https://gitlab.com");
        }

        if let Some(body) = trimmed.strip_prefix("codeberg:") {
            let repository = body.split(['@', '#']).next().unwrap_or_default();
            if repository.split('/').count() != 2 {
                return Err(NodgetError::InvalidHostedGitSource {
                    host: "codeberg".to_string(),
                    input: trimmed.to_string(),
                });
            }
            return parse_gitea(trimmed, &format!("codeberg.org/{body}"));
        }

        if let Some(body) = trimmed
            .strip_prefix("gitea:")
            .or_else(|| trimmed.strip_prefix("forgejo:"))
        {
            return parse_gitea(trimmed, body);
        }

        if looks_like_tarball_url(trimmed) {
            return Ok(Source::Npm {
                raw: trimmed.to_string(),
                package: trimmed.trim_start_matches("npm:").to_string(),
                version: None,
            });
        }

        if trimmed.starts_with("npm:") {
            return parse_npm(trimmed);
        }

        // never a relative dir, or a checked-in `file:/r.git#<sha>/` replaces a pin
        if !looks_like_path(trimmed) && (trimmed.contains("://") || trimmed.starts_with("git@")) {
            return if looks_like_git_url(trimmed) {
                parse_git_url(trimmed)
            } else {
                Err(NodgetError::UnsupportedSource(trimmed.to_string()))
            };
        }

        // ADR-0002
        let path = Path::new(trimmed);
        if path.is_dir()
            && !is_bare_repository(path)
            && (looks_like_path(trimmed)
                || trimmed.ends_with(".git")
                || (has_path_separator(trimmed) && !trimmed.starts_with('@')))
        {
            return Ok(Source::Local {
                raw: trimmed.to_string(),
                path: path.to_path_buf(),
            });
        }

        if looks_like_git_url(trimmed) {
            return parse_git_url(trimmed);
        }

        if looks_like_path(trimmed) {
            return Ok(Source::Local {
                raw: trimmed.to_string(),
                path: path.to_path_buf(),
            });
        }

        Err(NodgetError::UnsupportedSource(trimmed.to_string()))
    }

    pub fn raw(&self) -> &str {
        match self {
            Source::Local { raw, .. }
            | Source::Github { raw, .. }
            | Source::Git { raw, .. }
            | Source::Npm { raw, .. } => raw,
        }
    }

    pub fn kind(&self) -> SourceKind {
        match self {
            Source::Local { .. } => SourceKind::Local,
            Source::Github { .. } => SourceKind::Github,
            Source::Git { .. } => SourceKind::Git,
            Source::Npm { .. } => SourceKind::Npm,
        }
    }

    pub fn resolved_remote(&self) -> Option<&str> {
        match self {
            Source::Github { remote, .. } | Source::Git { remote, .. } => Some(remote),
            Source::Local { .. } | Source::Npm { .. } => None,
        }
    }

    pub fn requested_ref(&self) -> Option<&str> {
        self.reference().and_then(|reference| match reference {
            RefSpec::Named(name) => Some(name.as_str()),
            RefSpec::Commit(_) => None,
        })
    }

    pub fn resolved_commit(&self) -> Option<&str> {
        self.reference().and_then(|reference| match reference {
            RefSpec::Commit(commit) => Some(commit.as_str()),
            RefSpec::Named(_) => None,
        })
    }

    pub fn reference(&self) -> Option<&RefSpec> {
        match self {
            Source::Github { reference, .. } | Source::Git { reference, .. } => reference.as_ref(),
            Source::Local { .. } | Source::Npm { .. } => None,
        }
    }

    pub fn local_path(&self) -> Option<&PathBuf> {
        match self {
            Source::Local { path, .. } => Some(path),
            Source::Github { .. } | Source::Git { .. } | Source::Npm { .. } => None,
        }
    }

    pub fn npm_package(&self) -> Option<&str> {
        match self {
            Source::Npm { package, .. } => Some(package),
            Source::Local { .. } | Source::Github { .. } | Source::Git { .. } => None,
        }
    }

    pub fn npm_version(&self) -> Option<&str> {
        match self {
            Source::Npm { version, .. } => version.as_deref(),
            Source::Local { .. } | Source::Github { .. } | Source::Git { .. } => None,
        }
    }
}

fn parse_github(input: &str) -> Result<Source> {
    let body = input
        .strip_prefix("github:")
        .expect("caller checked github prefix");
    let (repo_part, reference) = split_reference(body, |_| true)?;
    let mut pieces = repo_part.split('/');
    let Some(owner) = pieces.next().filter(|part| !part.is_empty()) else {
        return Err(NodgetError::InvalidGithubSource {
            input: input.to_string(),
        });
    };
    let Some(repo) = pieces.next().filter(|part| !part.is_empty()) else {
        return Err(NodgetError::InvalidGithubSource {
            input: input.to_string(),
        });
    };

    if pieces.next().is_some() {
        return Err(NodgetError::InvalidGithubSource {
            input: input.to_string(),
        });
    }

    let repo = repo.strip_suffix(".git").unwrap_or(repo).to_string();
    let remote = format!("https://github.com/{owner}/{repo}.git");

    Ok(Source::Github {
        raw: input.to_string(),
        owner: owner.to_string(),
        repo,
        remote,
        reference,
    })
}

/// ADR-0002
fn parse_hosted_git(input: &str, host: &str, web_base: &str) -> Result<Source> {
    let body = input.strip_prefix(&format!("{host}:")).ok_or_else(|| {
        NodgetError::InvalidHostedGitSource {
            host: host.to_string(),
            input: input.to_string(),
        }
    })?;
    let (path, reference) = split_reference(body, |_| true)?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments: Vec<_> = path.split('/').collect();
    if segments.len() < 2
        || segments
            .iter()
            .any(|segment| segment.is_empty() || matches!(*segment, "." | ".."))
    {
        return Err(NodgetError::InvalidHostedGitSource {
            host: host.to_string(),
            input: input.to_string(),
        });
    }

    Ok(Source::Git {
        raw: input.to_string(),
        remote: format!("{}/{path}.git", web_base.trim_end_matches('/')),
        reference,
    })
}

/// ADR-0002
fn parse_gitea(input: &str, body: &str) -> Result<Source> {
    let invalid = || NodgetError::InvalidGiteaSource {
        input: input.to_string(),
    };
    let (path, reference) = split_reference(body, |_| true)?;
    let (scheme, path) = match path.split_once("://") {
        Some((scheme @ ("http" | "https"), rest)) => (scheme, rest),
        Some(_) => return Err(invalid()),
        None => ("https", path),
    };
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments: Vec<_> = path.split('/').collect();
    if segments.len() < 3
        || segments[0].contains('@')
        || segments
            .iter()
            .any(|segment| segment.is_empty() || matches!(*segment, "." | ".."))
    {
        return Err(invalid());
    }

    Ok(Source::Git {
        raw: input.to_string(),
        remote: format!("{scheme}://{path}.git"),
        reference,
    })
}

fn parse_git_url(input: &str) -> Result<Source> {
    // `user@host:path.git` has an `@` too, so only a `.git` remote takes a ref
    let (remote, reference) = split_reference(input, |remote| remote.ends_with(".git"))?;

    Ok(Source::Git {
        raw: input.to_string(),
        remote: canonical_local_remote(remote)?,
        reference,
    })
}

/// git runs in a scratch directory, so a relative local remote would resolve
/// against the wrong place. Local paths become absolute `file://` URLs.
fn canonical_local_remote(remote: &str) -> Result<String> {
    // `C:\tool.git` has a colon too, so an absolute path wins over scp syntax
    let is_path = looks_like_path(remote) || Path::new(remote).is_absolute();
    if remote.contains("://") || (!is_path && remote.contains(':')) {
        return Ok(remote.to_string());
    }

    let absolute = Path::new(remote)
        .canonicalize()
        .map_err(|source| NodgetError::Io {
            context: format!("resolving local git remote {remote}"),
            source,
        })?;
    let absolute = absolute.to_str().ok_or_else(|| {
        NodgetError::Message(format!(
            "local git remote {} is not valid UTF-8",
            absolute.display()
        ))
    })?;
    Ok(file_url(absolute))
}

/// canonicalize gives `\\?\C:\dir` on Windows, which git cannot read as a URL
#[cfg(windows)]
fn file_url(absolute: &str) -> String {
    let path = match absolute.strip_prefix(r"\\?\UNC\") {
        Some(unc) => format!("//{unc}"),
        None => format!("/{}", absolute.strip_prefix(r"\\?\").unwrap_or(absolute)),
    };
    format!("file://{}", path.replace('\\', "/"))
}

#[cfg(not(windows))]
fn file_url(absolute: &str) -> String {
    format!("file://{absolute}")
}

fn is_bare_repository(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir()
}

fn parse_npm(input: &str) -> Result<Source> {
    let invalid = || NodgetError::InvalidNpmSource {
        input: input.to_string(),
    };
    let npm::PackageSpec::Registry {
        name, requested, ..
    } = npm::parse_package_spec(input).map_err(|_| invalid())?
    else {
        return Err(invalid());
    };

    Ok(Source::Npm {
        raw: input.to_string(),
        package: name,
        version: requested,
    })
}

fn split_reference(
    input: &str,
    takes_named_ref: impl Fn(&str) -> bool,
) -> Result<(&str, Option<RefSpec>)> {
    if let Some((rest, commit)) = input.rsplit_once('#') {
        return Ok((rest, Some(RefSpec::Commit(parse_commit(commit)?))));
    }

    if let Some((rest, name)) = input.rsplit_once('@')
        && takes_named_ref(rest)
    {
        if name.is_empty() {
            return Err(NodgetError::Message(format!(
                "`{input}` ends with `@` but names no ref"
            )));
        }
        // people write a commit with `@` too. Git warns against refs that look like one
        let spec = match parse_commit(name) {
            Ok(commit) => RefSpec::Commit(commit),
            Err(_) => RefSpec::Named(name.to_string()),
        };
        return Ok((rest, Some(spec)));
    }

    Ok((input, None))
}

/// Commit pins must be full hashes. A prefix can only be matched against
/// what is already on disk, which a planted directory could win.
fn parse_commit(commit: &str) -> Result<String> {
    if commit.len() == 40
        && commit
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        Ok(commit.to_ascii_lowercase())
    } else {
        Err(NodgetError::Message(format!(
            "`#{commit}` is not a full commit hash; pin the full 40-character hash"
        )))
    }
}

/// The npm resolver owns the https check, so plain http lands there too and
/// gets a clear refusal instead of "unsupported source".
fn looks_like_tarball_url(input: &str) -> bool {
    let url = input.strip_prefix("npm:").unwrap_or(input);
    let path = url.split(['#', '?']).next().unwrap_or(url);
    (url.starts_with("https://") || url.starts_with("http://"))
        && (path.ends_with(".tgz") || path.ends_with(".tar.gz") || input.starts_with("npm:"))
}

fn looks_like_git_url(input: &str) -> bool {
    input.starts_with("git@")
        || input.starts_with("ssh://")
        || input.starts_with("git://")
        || input.starts_with("file://")
        || input.ends_with(".git")
        || input.contains(".git@")
        || input.contains(".git#")
}

fn has_path_separator(input: &str) -> bool {
    input.contains('/') || input.contains(std::path::MAIN_SEPARATOR)
}

/// Bare names are package names, never paths in the current directory.
fn looks_like_path(input: &str) -> bool {
    input.starts_with("./")
        || input.starts_with("../")
        || input.starts_with('/')
        || input == "."
        || input == ".."
}

#[cfg(test)]
mod tests;
