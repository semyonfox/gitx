//! Facts that no registry states, shipped with Nodget as a small table.

use std::{collections::HashMap, sync::OnceLock};

pub struct Retired {
    pub instead: Vec<&'static str>,
    pub why: &'static str,
}

#[derive(Default)]
pub struct Known {
    retired: HashMap<&'static str, Retired>,
    instead: HashMap<&'static str, Vec<&'static str>>,
    same: HashMap<&'static str, Vec<&'static str>>,
}

pub fn known() -> &'static Known {
    static KNOWN: OnceLock<Known> = OnceLock::new();
    KNOWN.get_or_init(|| parse(include_str!("../../data/known.tsv")))
}

fn parse(table: &'static str) -> Known {
    let mut known = Known::default();
    for line in table.lines().filter(|line| !line.starts_with('#')) {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.as_slice() {
            ["retired", name, instead, why] => {
                known.retired.insert(
                    name,
                    Retired {
                        instead: instead.split_whitespace().collect(),
                        why,
                    },
                );
            }
            ["instead", name, others] => {
                known
                    .instead
                    .insert(name, others.split_whitespace().collect());
            }
            ["same", words] => {
                let group: Vec<&str> = words.split_whitespace().collect();
                for word in &group {
                    known
                        .same
                        .entry(word)
                        .or_default()
                        .extend(group.iter().filter(|other| *other != word));
                }
            }
            _ => {}
        }
    }
    known
}

impl Known {
    pub fn retired(&self, name: &str) -> Option<&Retired> {
        self.retired.get(name)
    }

    /// Other tools for the job a familiar command does.
    pub fn instead_of(&self, command: &str) -> &[&'static str] {
        self.instead.get(command).map_or(&[], Vec::as_slice)
    }

    pub fn same_as(&self, word: &str) -> &[&'static str] {
        self.same.get(word).map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_line_of_the_table_is_read() {
        let table = include_str!("../../data/known.tsv");
        let lines = table
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty());
        for line in lines {
            let fields = line.split('\t').count();
            let wanted = match line.split('\t').next() {
                Some("retired") => 4,
                Some("instead") => 3,
                Some("same") => 2,
                other => panic!("unknown kind {other:?}"),
            };
            assert_eq!(fields, wanted, "{line}");
        }
    }
}
