//! A plan fixes everything before anyone is asked, and applying one can only
//! do what it says.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    contract::{Stop, StopCode, stop},
    display::shell_quote,
    error::Result,
    time,
};

use super::{
    adapter::Options,
    changes::changes,
    decisions::{self, Decision},
    home::{self, Home},
    model::{Change, Resolved, digest_of},
    rules::{Answer, Rules},
    sandbox::Limits,
    spec::ToolRef,
};

const LIFETIME: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Run,
    Install,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Install => "install",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub schema: String,
    pub id: String,
    pub action: Action,
    pub args: Vec<String>,
    /// the command name an install will get
    pub name: Option<String>,
    /// `^1` or a tag, which an install goes on following
    #[serde(default)]
    pub requested: Option<String>,
    pub engine: Option<String>,
    /// kept here so `nodget apply` cannot lose them
    pub sandbox: Option<Limits>,
    pub created_at: u64,
    pub resolved: Resolved,
    /// against the last version you approved
    pub since: Option<String>,
    pub changes: Vec<Change>,
    /// of everything above, so what a person reads is what was found
    #[serde(default)]
    seal: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Allowed,
    NeedsApproval,
    Refused,
}

/// Where a plan stands now, under the rules now.
#[derive(Debug, Clone)]
pub struct Judged {
    pub standing: Standing,
    pub reasons: Vec<String>,
    /// the yes that allows it, when it was a person's
    pub decision: Option<Decision>,
    /// the program its new name would start instead of
    pub hides: Option<PathBuf>,
}

impl Judged {
    /// What somebody typing this name out of habit has to know.
    pub fn warning(&self, plan: &Plan) -> Option<String> {
        let (name, program) = (plan.name.as_ref()?, self.hides.as_ref()?);
        Some(format!(
            "typing `{name}` would start this tool instead of {}",
            program.display()
        ))
    }
}

impl Plan {
    pub fn new(
        home: &Home,
        action: Action,
        resolved: Resolved,
        args: Vec<String>,
        name: Option<String>,
        options: &Options,
    ) -> Result<Self> {
        let before = decisions::latest_for(home, &resolved.contents.tool)?
            .filter(|decision| decision.version != resolved.contents.version);
        let mut plan = Self {
            schema: "nodget.saved-plan/1".to_string(),
            id: String::new(),
            action,
            args,
            name,
            requested: None,
            engine: options.engine.clone(),
            sandbox: options.limits,
            created_at: time::unix_now(),
            changes: before
                .as_ref()
                .map(|decision| changes(&decision.resolved, &resolved))
                .unwrap_or_default(),
            since: before.map(|decision| decision.version),
            resolved,
            seal: String::new(),
        };
        plan.id = plan.expected_id();
        Ok(plan)
    }

    pub fn asked_for(mut self, requested: Option<String>) -> Self {
        self.requested = requested;
        self.id = self.expected_id();
        self
    }

    pub fn reach(&self) -> &'static str {
        match self.sandbox {
            None => "everything you can: your files, your programs and the network",
            Some(Limits { network: true }) => {
                "the folder you start it in, and the network. A yes also covers running it without --sandbox"
            }
            Some(Limits { network: false }) => {
                "the folder you start it in, and no network. A yes also covers running it without these limits"
            }
        }
    }

    /// Files, options and computer. The same request gives the same number.
    fn expected_id(&self) -> String {
        let digest = digest_of(&(
            self.resolved.contents.id(),
            self.action,
            &self.args,
            (&self.name, &self.requested),
            &self.engine,
            self.sandbox,
            &self.resolved.command,
        ));
        format!("p_{}", &digest[..16])
    }

    fn sealed(&self) -> Self {
        let mut plan = Self {
            seal: String::new(),
            ..self.clone()
        };
        plan.seal = digest_of(&plan);
        plan
    }

    pub fn save(&self, home: &Home) -> Result<()> {
        sweep(&home.plans_dir());
        home::write_json(&home.plan_path(&self.id), &self.sealed())
    }

    pub fn load(home: &Home, id: &str) -> Result<Self> {
        let plain = id.strip_prefix("p_").is_some_and(|rest| {
            rest.len() == 16 && rest.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        if !plain {
            return stop(
                StopCode::NotFound,
                format!("`{id}` is not a plan number. They look like p_0123456789abcdef"),
            );
        }
        let Some(plan) = home::read_json::<Self>(&home.plan_path(id), "plan")? else {
            return Err(Stop::new(
                StopCode::Changed,
                format!("there is no plan {id} here. Plans last a day"),
            )
            .into());
        };
        if plan.expected_id() != id || plan.sealed().seal != plan.seal {
            return Err(Stop::new(
                StopCode::Changed,
                format!("plan {id} was edited after it was made, so nothing ran"),
            )
            .next(plan.make_again())
            .into());
        }
        if time::unix_now().saturating_sub(plan.created_at) > LIFETIME {
            return Err(Stop::new(
                StopCode::Changed,
                format!("plan {id} is more than a day old, so its facts are out of date"),
            )
            .next(plan.make_again())
            .into());
        }
        Ok(plan)
    }

    /// Someone said no, so it no longer waits for an answer.
    pub fn discard(&self, home: &Home) {
        let _ = std::fs::remove_file(home.plan_path(&self.id));
    }

    /// The command that makes this plan again.
    pub fn make_again(&self) -> String {
        let mut words = vec![
            "nodget plan".to_string(),
            self.action.as_str().to_string(),
            shell_quote(&match (&self.requested, tool_of(&self.resolved)) {
                (Some(requested), Ok(tool)) => tool.at(requested.trim_start_matches(['#', '@'])),
                _ => self.pinned(),
            }),
        ];
        if self.resolved.contents.scripts {
            words.push("--allow-scripts".to_string());
        }
        match self.sandbox {
            None => {}
            Some(Limits { network: true }) => words.push("--sandbox".to_string()),
            Some(Limits { network: false }) => words.push("--no-network".to_string()),
        }
        if let Some(name) = &self.name {
            words.push(format!("--as {}", shell_quote(name)));
        }
        if !self.args.is_empty() {
            words.push("--".to_string());
            words.extend(self.args.iter().map(|argument| shell_quote(argument)));
        }
        words.join(" ")
    }

    pub fn pinned(&self) -> String {
        tool_of(&self.resolved).map_or_else(
            |_| self.resolved.contents.tool.clone(),
            |tool| tool.at(&self.resolved.contents.version),
        )
    }

    pub fn judge(&self, home: &Home, rules: &Rules) -> Result<Judged> {
        let mut judged = judge(home, rules, &self.resolved)?;
        if let (Action::Install, Some(name)) = (self.action, &self.name) {
            judged.hides = super::installed::hides(home, name);
        }
        let known = |decision: &Decision| decision.name == self.name;
        if judged.standing == Standing::Allowed
            && judged.hides.is_some()
            && !judged.decision.as_ref().is_some_and(known)
        {
            judged.standing = Standing::NeedsApproval;
            judged.reasons = judged.warning(self).into_iter().collect();
            judged.decision = None;
        }
        Ok(judged)
    }

    pub fn document(&self, judged: &Judged) -> Value {
        let contents = &self.resolved.contents;
        let facts = &self.resolved.facts;
        let next = match judged.standing {
            Standing::Allowed => json!(format!("nodget apply {}", self.id)),
            Standing::NeedsApproval => json!(format!("nodget approve {}", self.id)),
            Standing::Refused => Value::Null,
        };
        json!({
            "schema": "nodget.plan/1",
            "plan": self.id,
            "action": self.action,
            "tool": contents.tool,
            "version": contents.version,
            "command": self.resolved.command,
            "installed_as": self.name,
            "hides": judged.hides,
            "commands": contents.commands,
            "args": self.args,
            "answer": judged.standing,
            "reasons": judged.reasons,
            "next": next,
            "who_can_approve": "a person at a terminal, or a rule they wrote",
            "tool_id": contents.id(),
            "first_time": self.since.is_none() && judged.decision.is_none(),
            "compared_with": self.since,
            "changes": self.changes,
            "notices": facts.notices,
            "publisher": facts.publisher,
            "published_at": facts.published_at.map(time::rfc3339),
            "description": facts.description.as_deref().map(crate::display::terminal_safe),
            "description_by": "the package author, not checked",
            "licence": facts.licence,
            "repository": facts.repository,
            "source_readable": facts.readable,
            "download_bytes": facts.download_bytes,
            "packages": contents.packages.len().max(1),
            "package_list": contents
                .packages
                .iter()
                .map(|package| format!("{}@{}", package.name, package.version))
                .collect::<Vec<_>>(),
            "runtime": contents.runtime,
            "platform": contents.platform,
            "runs_code_to_fetch": contents.builds,
            "runs_install_scripts": contents.scripts,
            "reach": self.reach(),
            "sandbox": self.sandbox,
            "limits": facts.limits,
            "facts_read_at": time::rfc3339(facts.read_at),
            "expires_at": time::rfc3339(self.created_at + LIFETIME),
        })
    }
}

pub fn tool_of(resolved: &Resolved) -> Result<ToolRef> {
    match super::spec::parse(&resolved.contents.tool)? {
        super::spec::Parsed::Tool(tool) => Ok(tool),
        _ => stop(
            StopCode::Changed,
            format!("`{}` is not a tool Nodget saved", resolved.contents.tool),
        ),
    }
}

pub fn judge(home: &Home, rules: &Rules, resolved: &Resolved) -> Result<Judged> {
    let contents = &resolved.contents;
    let verdict = rules.verdict(&contents.tool, Some(contents), &resolved.facts);
    if verdict.answer == Answer::Deny {
        return Ok(Judged {
            standing: Standing::Refused,
            reasons: verdict.reasons,
            decision: None,
            hides: None,
        });
    }
    let routine = !rules.always_asks(&contents.tool);
    if let Some((decision, sentence)) = decisions::covering(home, resolved, routine)? {
        return Ok(Judged {
            standing: Standing::Allowed,
            reasons: vec![sentence],
            decision: Some(decision),
            hides: None,
        });
    }
    let mut reasons = verdict.reasons;
    let standing = if verdict.answer == Answer::Allow {
        Standing::Allowed
    } else {
        if reasons.is_empty() {
            reasons.push("no yes covers these exact files".to_string());
        }
        Standing::NeedsApproval
    };
    Ok(Judged {
        standing,
        reasons,
        decision: None,
        hides: None,
    })
}

/// Clear away files from more than a day ago.
pub fn sweep(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|time| time.elapsed().is_ok_and(|age| age.as_secs() > LIFETIME));
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}
