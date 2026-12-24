use serde::{Deserialize, Serialize};

/// One package as an index line. The keys are one letter because a public
/// index holds tens of thousands of them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    #[serde(rename = "o")]
    pub origin: String,
    #[serde(rename = "n")]
    pub name: String,
    #[serde(rename = "d", skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(rename = "k", skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    #[serde(rename = "c", skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    #[serde(rename = "a", skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(rename = "w", skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(rename = "r", skip_serializing_if = "String::is_empty")]
    pub repository: String,
    #[serde(rename = "u", skip_serializing_if = "String::is_empty")]
    pub updated: String,
    /// position within its own source, 1 for the most used
    #[serde(rename = "p", skip_serializing_if = "Option::is_none")]
    pub place: Option<u32>,
    /// about how widely used, from a live count that gives no position
    #[serde(rename = "b", skip_serializing_if = "Option::is_none")]
    pub band: Option<u32>,
    /// the same project under another source, such as `cargo:ripgrep`
    #[serde(rename = "s", skip_serializing_if = "Vec::is_empty")]
    pub same: Vec<String>,
    /// why its author retired it
    #[serde(rename = "x", skip_serializing_if = "Option::is_none")]
    pub retired: Option<String>,
    #[serde(rename = "i", skip_serializing_if = "Vec::is_empty")]
    pub instead: Vec<String>,
}

impl Entry {
    pub fn tool(&self) -> String {
        format!("{}:{}", self.origin, self.name)
    }

    /// Whether it says this is one of its own commands or names.
    pub fn calls_itself(&self, name: &str) -> bool {
        self.aliases
            .iter()
            .chain(&self.commands)
            .any(|alias| alias.eq_ignore_ascii_case(name))
    }

    /// `delta` for `@scope/delta`, `owner/delta` and `delta`.
    pub fn short_name(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }
}

/// A name with the parts people add or drop without meaning to removed.
pub fn plain(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let mut text = lower.rsplit('/').next().unwrap_or(&lower);
    for suffix in ["-cli", ".js", "-js", "js", "-py", "-python", "-rs", "-bin"] {
        if let Some(rest) = text.strip_suffix(suffix).filter(|rest| rest.len() > 2) {
            text = rest;
            break;
        }
    }
    for prefix in ["python-", "py-", "node-", "go-", "rust-"] {
        if let Some(rest) = text.strip_prefix(prefix).filter(|rest| rest.len() > 2) {
            text = rest;
            break;
        }
    }
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}
