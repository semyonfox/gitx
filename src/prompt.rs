use std::io::{self, IsTerminal, Write};

use crate::{
    error::{GitxError, Result},
    preflight::Warning,
};

/// Ask for confirmation when a preflight produced warnings.
/// Non-interactive sessions must opt in with --yes instead.
pub fn confirm_if_needed(warnings: &[Warning], yes: bool) -> Result<()> {
    if warnings.is_empty() || yes {
        return Ok(());
    }

    if crate::contract::json_mode() || !io::stdin().is_terminal() {
        return crate::contract::stop(
            crate::contract::StopCode::NeedsApproval,
            "refusing to run without confirmation; pass --yes to run non-interactively",
        );
    }

    eprint!("Run? [y/N] ");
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
        Err(GitxError::Message("run cancelled".to_string()))
    }
}
