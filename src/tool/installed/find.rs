use super::all;
use crate::{
    error::Result,
    install::{InstallPaths, legacy},
    tool::home::Home,
};

/// Installed commands that mention every word, for search.
pub fn find(query: &str) -> Result<Vec<InstalledMatch>> {
    let paths = InstallPaths::discover()?;
    if !paths.home.exists() {
        return Ok(Vec::new());
    }
    let home = Home::open()?;
    let mut found: Vec<InstalledMatch> = all(&home)?
        .into_iter()
        .map(|record| {
            let facts = record.current.resolved.facts;
            let contents = record.current.resolved.contents;
            InstalledMatch {
                pinned: format!("{}@{}", contents.tool, contents.version),
                name: record.name,
                tool: contents.tool,
                description: facts.description,
                homepage: facts.repository,
                licence: facts.licence,
                runtime: contents.runtime.map(|runtime| runtime.name),
                commands: contents.commands,
                metadata: Default::default(),
            }
        })
        .collect();
    found.extend(
        legacy::records(&paths)?
            .into_iter()
            .map(|record| InstalledMatch {
                name: record.name,
                tool: record.pinned.clone(),
                pinned: record.pinned,
                description: record.description,
                homepage: record.homepage,
                licence: record.license,
                runtime: record.runtime,
                commands: record.binaries,
                metadata: record.metadata,
            }),
    );
    let words: Vec<String> = query
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    found.retain(|tool| {
        let text = [
            Some(tool.name.as_str()),
            Some(tool.pinned.as_str()),
            tool.description.as_deref(),
            tool.homepage.as_deref(),
            tool.licence.as_deref(),
        ]
        .into_iter()
        .flatten()
        .chain(tool.commands.iter().map(String::as_str))
        .chain(
            tool.metadata
                .iter()
                .flat_map(|(key, value)| [key.as_str(), value.as_str()]),
        )
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
        words.iter().all(|word| text.contains(word))
    });
    Ok(found)
}

#[derive(Debug, Clone)]
pub struct InstalledMatch {
    pub name: String,
    pub tool: String,
    pub pinned: String,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub licence: Option<String>,
    pub runtime: Option<String>,
    pub commands: Vec<String>,
    pub metadata: std::collections::BTreeMap<String, String>,
}
