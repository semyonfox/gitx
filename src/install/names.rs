use std::{env, path::PathBuf};

use crate::{
    contract::{StopCode, stop},
    display::terminal_safe,
    error::{NodgetError, Result},
    toolchain,
};

/// Keep a matching link on PATH, so shortcuts survive an upgrade that
/// replaces what it points at.
pub(crate) fn nodget_executable() -> Result<PathBuf> {
    let exe = env::current_exe().map_err(|source| NodgetError::Io {
        context: "finding the nodget program".to_string(),
        source,
    })?;
    match toolchain::find_on_path("nodget") {
        Some(on_path)
            if on_path.is_absolute()
                && matches!((on_path.canonicalize(), exe.canonicalize()), (Ok(left), Ok(right)) if left == right) =>
        {
            Ok(on_path)
        }
        _ => Ok(exe),
    }
}

pub(crate) fn validate_tool_name(name: &str) -> Result<()> {
    if name == "nodget" {
        return stop(
            StopCode::Refused,
            "`nodget` is reserved for Nodget itself. Pick another name with --as",
        );
    }
    let valid = !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.starts_with('-')
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_' | '+' | '=')
        });
    if valid {
        return Ok(());
    }
    stop(
        StopCode::NotFound,
        format!(
            "`{}` cannot be the name of an installed tool. Use letters, numbers, `.`, `-`, `_`, `+` or `=`",
            terminal_safe(name)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::validate_tool_name;

    #[test]
    fn installed_names_cannot_leave_their_folder() {
        for invalid in [
            "",
            ".",
            "..",
            "../tool",
            "/tmp/tool",
            "tool/name",
            "nodget",
            "-rf",
        ] {
            assert!(validate_tool_name(invalid).is_err(), "accepted {invalid:?}");
        }
        for valid in ["prettier", "+eslint=js", "tool-1.0"] {
            assert!(validate_tool_name(valid).is_ok(), "rejected {valid:?}");
        }
    }
}
