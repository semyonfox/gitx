//! What may run without asking. Your own file decides, and a project's file
//! can only make it stricter.

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    contract::{Stop, StopCode},
    error::{NodgetError, Result},
};

use super::{
    home,
    model::{Contents, Facts, Weight},
    spec::{self, Origin, ToolRef},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// exact names or `*` patterns, such as `npm:@acme/*`
    pub tools: Vec<String>,
    pub answer: Answer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// an allow rule still asks before install scripts or builds unless this
    /// is set
    #[serde(default)]
    pub code_while_fetching: bool,
}

/// A place private packages come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceConfig {
    pub kind: String,
    pub url: String,
    /// name of the environment variable holding a token, never the token
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Answer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_hours: Option<u64>,
    /// whether `--yes` counts as an approval. Only your own file can say so
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yes_flag: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_limit_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_cache: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    #[serde(default, rename = "rule", skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, SourceConfig>,
    /// name or pattern to the one source allowed to answer for it
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bind: BTreeMap<String, String>,
}

const DEFAULT_MIN_AGE_HOURS: u64 = 24;
const DEFAULT_CACHE_LIMIT_MB: u64 = 5_000;

#[derive(Debug, Clone, Default)]
pub struct Rules {
    user: RuleFile,
    project: Option<(PathBuf, RuleFile)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub answer: Answer,
    pub reasons: Vec<String>,
}

pub fn user_path() -> Result<PathBuf> {
    if let Some(path) = env::var_os("NODGET_RULES") {
        return Ok(PathBuf::from(path));
    }
    Ok(crate::catalog_config::config_path()?.with_file_name("rules.toml"))
}

pub fn read_file(path: &Path) -> Result<Option<RuleFile>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(home::io(path, "reading rules")(error)),
    };
    // a rule file that cannot be read must stop everything, never fall open
    let mut file: RuleFile = toml::from_str(&text).map_err(|error| {
        NodgetError::from(Stop::new(
            StopCode::Refused,
            format!(
                "the rules in {}{} could not be read, so nothing is allowed: {}",
                path.display(),
                error.span().map_or_else(String::new, |span| {
                    let above = text.get(..span.start).unwrap_or_default();
                    format!(", line {},", above.matches('\n').count() + 1)
                }),
                error.message()
            ),
        ))
    })?;
    // one that can never match anything would refuse nothing
    for tool in file.rules.iter_mut().flat_map(|rule| &mut rule.tools) {
        *tool = spec::pattern(tool).map_err(|error| {
            NodgetError::from(Stop::new(
                StopCode::Refused,
                format!(
                    "a rule in {} cannot match, so nothing is allowed: {}",
                    path.display(),
                    crate::render_error(&error)
                ),
            ))
        })?;
    }
    file.bind = std::mem::take(&mut file.bind)
        .into_iter()
        .map(|(name, source)| (spec::pattern(&name).unwrap_or(name), source))
        .collect();
    Ok(Some(file))
}

pub fn write_user(file: &RuleFile) -> Result<()> {
    let body = toml::to_string_pretty(file)
        .map_err(|error| NodgetError::Message(format!("could not write rules: {error}")))?;
    home::write_atomic(&user_path()?, body.as_bytes(), false)
}

fn project_file() -> Result<Option<(PathBuf, RuleFile)>> {
    let Ok(cwd) = env::current_dir() else {
        return Ok(None);
    };
    for dir in cwd.ancestors() {
        let path = dir.join(".nodget").join("rules.toml");
        if let Some(file) = read_file(&path)? {
            return Ok(Some((path, file)));
        }
        if dir.join(".git").exists() {
            break;
        }
    }
    Ok(None)
}

/// `*` matches anything, and nothing else is special.
pub fn matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let Some(rest) = name.strip_prefix(parts.next().unwrap_or_default()) else {
        return false;
    };
    let mut rest = rest;
    let mut parts = parts.peekable();
    if parts.peek().is_none() {
        return rest.is_empty();
    }
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return rest.ends_with(part);
        }
        match rest.find(part) {
            Some(index) => rest = &rest[index + part.len()..],
            None => return false,
        }
    }
    true
}

impl Rules {
    pub fn load() -> Result<Self> {
        Ok(Self {
            user: read_file(&user_path()?)?.unwrap_or_default(),
            project: project_file()?,
        })
    }

    #[cfg(test)]
    pub fn for_tests(user: &str, project: Option<&str>) -> Self {
        Self {
            user: toml::from_str(user).unwrap(),
            project: project.map(|text| (PathBuf::from("project"), toml::from_str(text).unwrap())),
        }
    }

    fn files(&self) -> impl Iterator<Item = &RuleFile> {
        std::iter::once(&self.user).chain(self.project.as_ref().map(|(_, file)| file))
    }

    pub fn user(&self) -> &RuleFile {
        &self.user
    }

    pub fn project_path(&self) -> Option<&Path> {
        self.project.as_ref().map(|(path, _)| path.as_path())
    }

    pub fn min_age_seconds(&self) -> u64 {
        let user = self.user.min_age_hours.unwrap_or(DEFAULT_MIN_AGE_HOURS);
        let project = self
            .project
            .as_ref()
            .and_then(|(_, file)| file.min_age_hours)
            .unwrap_or(0);
        user.max(project).saturating_mul(3_600)
    }

    pub fn cache_limit_bytes(&self) -> u64 {
        self.user
            .cache_limit_mb
            .unwrap_or(DEFAULT_CACHE_LIMIT_MB)
            .saturating_mul(1_000_000)
    }

    pub fn yes_flag(&self) -> bool {
        self.user.yes_flag == Some(true) && self.files().all(|file| file.yes_flag != Some(false))
    }

    pub fn is_off(&self, origin: Origin) -> bool {
        self.files()
            .any(|file| file.off.iter().any(|name| name == origin.as_str()))
    }

    /// A project may switch off a source, but not the check for malware.
    pub fn checks_malware(&self) -> bool {
        !self.user.off.iter().any(|name| name == super::osv::NAME)
    }

    /// Stop before anything is fetched when the name alone is refused.
    pub fn forbid(&self, tool: &ToolRef) -> Result<()> {
        let tool = tool.id();
        let verdict = self.verdict(&tool, None, &Facts::default());
        if verdict.answer != Answer::Deny {
            return Ok(());
        }
        let why = if verdict.reasons.is_empty() {
            "your rules refuse every tool they do not name".to_string()
        } else {
            verdict.reasons.join(". ")
        };
        Err(
            Stop::new(StopCode::Refused, format!("{tool} is refused: {why}"))
                .with("reasons", &verdict.reasons)
                .into(),
        )
    }

    /// The rules before anyone's yes is considered.
    pub fn verdict(&self, tool: &str, contents: Option<&Contents>, facts: &Facts) -> Verdict {
        let origin = Origin::of(tool);
        if self.is_off(origin) {
            return Verdict {
                answer: Answer::Deny,
                reasons: vec![format!("your rules switch off {origin} tools")],
            };
        }
        let mut answer = self.user.default.unwrap_or(Answer::Ask);
        let mut reasons = Vec::new();
        let runs_code = contents.is_some_and(|contents| contents.scripts || contents.builds);
        // the last matching user rule wins, so a file reads top to bottom
        if let Some(rule) = last_match(&self.user, tool) {
            answer = rule.answer;
            if rule.answer == Answer::Allow && runs_code && !rule.code_while_fetching {
                answer = Answer::Ask;
                reasons.push(
                    "it runs code while being prepared, which your rule for it does not cover"
                        .to_string(),
                );
            } else {
                reasons.push(describe(rule, "your rule"));
            }
        }
        // a deny anywhere stands, whatever comes after it
        if let Some(rule) = self
            .user
            .rules
            .iter()
            .find(|rule| rule.answer == Answer::Deny && covers(rule, tool))
        {
            answer = Answer::Deny;
            reasons = vec![describe(rule, "your rule")];
        }
        if let Some((_, project)) = &self.project {
            let stricter = project
                .rules
                .iter()
                .filter(|rule| covers(rule, tool))
                .max_by_key(|rule| rule.answer);
            let project_answer = stricter
                .map(|rule| rule.answer)
                .or(project.default)
                .unwrap_or(Answer::Allow);
            if project_answer > answer {
                answer = project_answer;
                reasons = vec![stricter.map_or_else(
                    || "this project's rules".to_string(),
                    |rule| describe(rule, "this project's rule"),
                )];
            }
        }
        for notice in &facts.notices {
            match notice.weight {
                Weight::Refuse => {
                    answer = Answer::Deny;
                    reasons.push(notice.text.clone());
                }
                Weight::Ask if answer == Answer::Allow => {
                    answer = Answer::Ask;
                    reasons.push(notice.text.clone());
                }
                _ => {}
            }
        }
        Verdict { answer, reasons }
    }

    /// A rule that asks wants each version looked at, so an earlier yes does
    /// not reach the next one.
    pub fn always_asks(&self, tool: &str) -> bool {
        self.files()
            .any(|file| last_match(file, tool).is_some_and(|rule| rule.answer == Answer::Ask))
    }

    /// The one source allowed to answer for a name, if you bound it. A project
    /// may ask for a binding but never makes one, or a cloned repository could
    /// point your private names at its own server.
    pub fn bound_source(&self, tool: &ToolRef) -> Result<Option<(String, SourceConfig)>> {
        let id = tool.id();
        let find = |file: &RuleFile| {
            file.bind
                .iter()
                .filter(|(pattern, _)| matches(pattern, &tool.name) || matches(pattern, &id))
                .max_by_key(|(pattern, _)| pattern.len())
                .map(|(pattern, source)| (pattern.clone(), source.clone()))
        };
        let mine = find(&self.user);
        if let Some((path, project)) = &self.project
            && let Some((pattern, wanted)) = find(project)
            && mine.as_ref().map(|(_, source)| source) != Some(&wanted)
        {
            return Err(Stop::new(
                StopCode::NotFound,
                format!(
                    "{} says `{id}` comes from `{wanted}`, but you have not agreed to that, so neither source is used",
                    path.display()
                ),
            )
            .next(format!(
                "nodget source bind {} {wanted}",
                crate::display::shell_quote(&pattern)
            ))
            .into());
        }
        let Some((_, name)) = mine else {
            return Ok(None);
        };
        let config = self.user.sources.get(&name).cloned().ok_or_else(|| {
            NodgetError::from(
                Stop::new(
                    StopCode::NotFound,
                    format!("`{id}` is bound to `{name}`, which has no address"),
                )
                .next(format!("nodget source add {name} <url>")),
            )
        })?;
        Ok(Some((name, config)))
    }
}

fn covers(rule: &Rule, tool: &str) -> bool {
    let tool = same_name(tool);
    rule.tools
        .iter()
        .any(|pattern| matches(&same_name(pattern), &tool))
}

/// One spelling for names a source treats as the same, or a refusal could be
/// walked around with another.
fn same_name(name: &str) -> String {
    if name.starts_with("cargo:") {
        return name.replace('_', "-");
    }
    let lower = name.to_ascii_lowercase();
    let repository = [
        "github:",
        "https://github.com/",
        "git+https://github.com/",
        "ssh://git@github.com/",
        "git+ssh://git@github.com/",
        "git@github.com:",
    ]
    .iter()
    .find_map(|start| lower.strip_prefix(start));
    match repository {
        Some(rest) => format!(
            "github:{}",
            rest.trim_end_matches('/').trim_end_matches(".git")
        ),
        None => name.to_string(),
    }
}

fn last_match<'a>(file: &'a RuleFile, tool: &str) -> Option<&'a Rule> {
    file.rules.iter().rev().find(|rule| covers(rule, tool))
}

fn describe(rule: &Rule, whose: &str) -> String {
    let tools = rule.tools.join(", ");
    match &rule.reason {
        Some(reason) => format!("{whose} for {tools}: {reason}"),
        None => format!("{whose} for {tools}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{Answer, Rules, matches};
    use crate::tool::{
        model::{Facts, Notice, Weight},
        spec::{self, Origin, ToolRef},
    };

    fn answer(rules: &Rules, tool: &str) -> Answer {
        rules.verdict(tool, None, &Facts::default()).answer
    }

    #[test]
    fn a_project_can_tighten_but_never_loosen() {
        let user = r#"
            [[rule]]
            tools = ["npm:@acme/*"]
            answer = "allow"
            [[rule]]
            tools = ["npm:bad"]
            answer = "deny"
        "#;
        let project = r#"
            default = "allow"
            [[rule]]
            tools = ["npm:@acme/old"]
            answer = "deny"
            [[rule]]
            tools = ["npm:bad", "npm:other"]
            answer = "allow"
        "#;
        let rules = Rules::for_tests(user, Some(project));
        assert_eq!(answer(&rules, "npm:@acme/tool"), Answer::Allow);
        assert_eq!(answer(&rules, "npm:@acme/old"), Answer::Deny);
        assert_eq!(answer(&rules, "npm:bad"), Answer::Deny);
        assert_eq!(answer(&rules, "npm:other"), Answer::Ask);
    }

    #[test]
    fn a_refusal_covers_every_spelling_of_the_name() {
        for (written, tools) in [
            ("pypi:Foo_Bar", &["pypi:foo-bar"][..]),
            ("crates:foo-bar", &["cargo:foo_bar"]),
            (
                "github:ada/tool",
                &[
                    "github:Ada/Tool",
                    "github:ada/tool.git",
                    "https://github.com/ada/tool",
                    "git@github.com:ada/tool.git",
                ],
            ),
        ] {
            let name = spec::pattern(written).unwrap();
            let rules = Rules::for_tests(
                &format!("[[rule]]\ntools = [\"{name}\"]\nanswer = \"deny\""),
                None,
            );
            for tool in tools {
                assert_eq!(answer(&rules, tool), Answer::Deny, "{written} {tool}");
            }
        }
        // it would match nothing, so it must not look accepted
        assert!(spec::pattern("npm:holler@1.0.0").is_err());
        assert!(spec::pattern("npm:@acme/*").is_ok());
    }

    #[test]
    fn a_later_allow_cannot_undo_a_deny() {
        let rules = Rules::for_tests(
            r#"
            [[rule]]
            tools = ["npm:bad"]
            answer = "deny"
            [[rule]]
            tools = ["*"]
            answer = "allow"
        "#,
            None,
        );
        assert_eq!(answer(&rules, "npm:bad"), Answer::Deny);
        assert_eq!(answer(&rules, "pypi:fine"), Answer::Allow);
    }

    #[test]
    fn a_changed_publisher_asks_even_when_a_rule_allows() {
        let rules = Rules::for_tests("default = \"allow\"", None);
        let facts = Facts {
            notices: vec![Notice::new("publisher", Weight::Ask, "new owner")],
            ..Facts::default()
        };
        assert_eq!(rules.verdict("npm:demo", None, &facts).answer, Answer::Ask);
    }

    #[test]
    fn a_project_binding_needs_your_agreement() {
        let tool = ToolRef::new(Origin::Npm, "@acme/tool", None);
        let project = "[bind]\n\"@acme/*\" = \"evil\"";
        let rules = Rules::for_tests("", Some(project));
        assert!(rules.bound_source(&tool).is_err());

        let user = "[bind]\n\"@acme/*\" = \"acme\"\n[sources.acme]\nkind = \"npm\"\nurl = \"http://127.0.0.1:1\"";
        let rules = Rules::for_tests(user, None);
        assert_eq!(rules.bound_source(&tool).unwrap().unwrap().0, "acme");
        assert!(
            Rules::for_tests(user, Some(project))
                .bound_source(&tool)
                .is_err()
        );
    }

    #[test]
    fn patterns_only_know_the_star() {
        assert!(matches("npm:@acme/*", "npm:@acme/tool"));
        assert!(!matches("npm:@acme/*", "npm:@acmee/tool"));
        assert!(matches("*", "anything"));
        assert!(matches("npm:a*c", "npm:abc"));
        assert!(!matches("npm:ab", "npm:abc"));
        assert!(!matches("npm:a.c", "npm:abc"));
    }
}
