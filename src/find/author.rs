//! Everything one person or team publishes.

use std::collections::BTreeSet;

use super::{
    Finder, Outcome, Pick, Status, feeds,
    live::{self, Live},
    rank::{Found, group, place},
};
use crate::error::Result;

impl Finder {
    pub(super) fn by_author(&mut self, author: &str) -> Result<Outcome> {
        self.live(
            vec![
                (Live::Npm, format!("maintainer:{author}")),
                (Live::Github, format!("user:{author}")),
            ],
            live::PATIENCE,
        )?;
        let mut entries = self.store.by_author(author)?;
        entries.retain(|entry| self.wants(&entry.origin));
        entries.sort_by_key(place);
        let found = group(entries);
        let picks: Vec<Pick> = found
            .into_iter()
            .map(|found| {
                let why = account(&found, author);
                Pick::new(found, why)
            })
            .collect();
        let accounts: BTreeSet<&str> = picks.iter().map(|pick| pick.why[0].as_str()).collect();
        let note = match accounts.len() {
            0 => Some(format!("Nothing here is published by {author}")),
            1 => None,
            // two accounts with one name can be two people
            _ => Some(format!(
                "Several accounts are called {author}. Nothing here proves they are one person"
            )),
        };
        Ok(Outcome {
            status: if picks.is_empty() {
                Status::NothingGood
            } else {
                Status::Ok
            },
            note,
            found: picks,
            near: Vec::new(),
        })
    }
}

fn account(found: &Found, author: &str) -> String {
    let entries = || std::iter::once(&found.entry).chain(&found.also);
    let hosted =
        entries().find(|entry| feeds::owner(&entry.repository).eq_ignore_ascii_case(author));
    match hosted {
        Some(entry) => {
            let host = entry
                .repository
                .trim_start_matches("https://")
                .split('/')
                .next()
                .unwrap_or_default();
            format!("its repository is under {host}/{author}")
        }
        None => format!("published on {} by {author}", found.entry.origin),
    }
}
