//! Becoming a tool, and passing on how it ended.

use std::{fs::File, process::Command};

use super::home;
use crate::error::{NodgetError, Result};

pub(super) fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

pub(super) fn finish(code: i32, name: &str) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(NodgetError::ToolExit {
            command: name.to_string(),
            code,
        })
    }
}

/// Become the tool, so signals, job control and exit codes are its own. The
/// open lock goes with it and lets go when it ends.
#[cfg(unix)]
pub(super) fn replace_with(mut command: Command, in_use: File, name: &str) -> Result<()> {
    use std::os::unix::process::CommandExt;
    rustix::io::fcntl_setfd(&in_use, rustix::io::FdFlags::empty())
        .map_err(|error| home::io(name.as_ref(), "starting")(error.into()))?;
    let error = command.exec();
    Err(home::io(name.as_ref(), "starting")(error))
}

#[cfg(not(unix))]
pub(super) fn replace_with(mut command: Command, in_use: File, name: &str) -> Result<()> {
    let status = command
        .status()
        .map_err(home::io(name.as_ref(), "starting"))?;
    drop(in_use);
    finish(exit_code(status), name)
}
