use std::io::{self, IsTerminal, Write};

use crate::{
    contract::{Stop, StopCode},
    error::{GitxError, Result},
};

/// Ask whoever is at the terminal, or stop with `otherwise`.
pub fn confirm(question: &str, otherwise: Stop) -> Result<()> {
    if crate::contract::json_mode() || !io::stdin().is_terminal() {
        return Err(otherwise.into());
    }

    eprint!("{question} [y/N] ");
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
        Err(Stop::new(StopCode::Refused, "you said no, so nothing was done").into())
    }
}
