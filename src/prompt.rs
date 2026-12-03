use std::io::{self, IsTerminal, Write};

use crate::{
    error::{GitxError, Result},
    preflight::Warning,
};

/// What the user is consenting to when a preflight produced warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    Run,
    Install,
    Update,
}

impl ConfirmAction {
    fn verb(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Install => "install",
            Self::Update => "update",
        }
    }

    fn question(self) -> &'static str {
        match self {
            Self::Run => "Run? [y/N] ",
            Self::Install => "Install? [y/N] ",
            Self::Update => "Update? [y/N] ",
        }
    }
}

/// Ask for confirmation when a preflight produced warnings.
/// Non-interactive sessions must opt in with --yes instead.
pub fn confirm_if_needed(warnings: &[Warning], yes: bool, action: ConfirmAction) -> Result<()> {
    if warnings.is_empty() || yes {
        return Ok(());
    }

    let verb = action.verb();
    if !io::stdin().is_terminal() {
        return Err(GitxError::Message(format!(
            "refusing to {verb} without confirmation; pass --yes to {verb} non-interactively"
        )));
    }

    eprint!("{}", action.question());
    io::stderr().flush().map_err(|source| GitxError::Io {
        context: "flushing confirmation prompt".to_string(),
        source,
    })?;

    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|source| GitxError::Io {
            context: "reading confirmation prompt".to_string(),
            source,
        })?;

    if matches!(line.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
        Ok(())
    } else {
        Err(GitxError::Message(format!("{verb} cancelled")))
    }
}
