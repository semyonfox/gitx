//! What a tool's exact files were, for as long as that answer stays good.

use std::{env, path::PathBuf, time::Duration};

use super::{
    adapter::{self, Options},
    flow::Session,
    home::{self, Home},
    model::{Resolved, digest_of, platform},
    plan::{self, Action},
    spec::{Origin, ToolRef},
};
use crate::error::Result;

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Find the exact files, or say again what was found a moment ago. A tool a
/// rule allows has no yes to remember them by, and working them out takes
/// longer than most tools run. The rules still judge every start.
pub fn resolve(
    session: &Session,
    action: Action,
    tool: &ToolRef,
    options: &Options,
) -> Result<Resolved> {
    let rules = &session.rules;
    rules.forbid(tool)?;
    // a registry that can take a release back is asked every time
    let ours = tool.origin == Origin::Nodget || rules.bound_source(tool)?.is_some();
    if ours || action != Action::Run {
        return adapter::resolve(tool, options, rules);
    }
    let seen = open(&session.home, tool, options);
    if let Some(mut resolved) = seen.read() {
        resolved.command = adapter::choose_command(
            tool,
            &resolved.contents.commands,
            &resolved.command,
            options.command.as_deref(),
        )?;
        return Ok(resolved);
    }
    let resolved = adapter::resolve(tool, options, rules)?;
    seen.keep(&resolved);
    Ok(resolved)
}

struct Seen {
    path: PathBuf,
    requested: Option<String>,
}

/// Everything that can change the answer is part of its name.
fn open(home: &Home, tool: &ToolRef, options: &Options) -> Seen {
    let sources: Vec<_> = env::vars()
        .filter(|(name, _)| {
            (name.starts_with("NODGET_") && name != "NODGET_TOKEN") || name == "GOPROXY"
        })
        .collect();
    let key = digest_of(&(
        tool.to_string(),
        options.allow_scripts,
        options.min_age,
        platform(),
        env!("CARGO_PKG_VERSION"),
        sources,
        env::var_os("PATH").map(|path| path.to_string_lossy().into_owned()),
    ));
    Seen {
        path: home.seen_dir().join(format!("{}.json", &key[..32])),
        requested: tool.requested.clone(),
    }
}

impl Seen {
    fn read(&self) -> Option<Resolved> {
        let age = self.path.metadata().ok()?.modified().ok()?.elapsed().ok()?;
        let resolved: Resolved = home::read_json(&self.path, "a saved answer").ok()??;
        // an exact version stays what it is, `latest` moves on
        let exact = self.requested.as_deref() == Some(&resolved.contents.version);
        (age < if exact { DAY } else { HOUR }).then_some(resolved)
    }

    fn keep(&self, resolved: &Resolved) {
        if let Some(dir) = self.path.parent() {
            plan::sweep(dir);
        }
        let _ = home::write_json(&self.path, resolved);
    }
}
