//! What a program can rely on: fixed exit codes, one JSON document on
//! standard output, and the next command to try.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{NodgetError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopCode {
    NeedsApproval,
    Refused,
    NotFound,
    CannotRunHere,
    Changed,
    SourceUnreachable,
    HashMismatch,
    Busy,
}

impl StopCode {
    pub const ALL: [Self; 8] = [
        Self::NeedsApproval,
        Self::Refused,
        Self::NotFound,
        Self::CannotRunHere,
        Self::Changed,
        Self::SourceUnreachable,
        Self::HashMismatch,
        Self::Busy,
    ];

    pub fn exit_code(self) -> i32 {
        match self {
            Self::NeedsApproval => 10,
            Self::Refused => 11,
            Self::NotFound => 12,
            Self::CannotRunHere => 13,
            Self::Changed => 14,
            Self::SourceUnreachable => 15,
            Self::HashMismatch => 16,
            Self::Busy => 17,
        }
    }

    pub fn meaning(self) -> &'static str {
        match self {
            Self::NeedsApproval => "a person has to approve this first",
            Self::Refused => "a rule refused this",
            Self::NotFound => "no such name, or it could mean several things",
            Self::CannotRunHere => "this computer cannot run it",
            Self::Changed => "something changed since the plan",
            Self::SourceUnreachable => "the source could not be reached",
            Self::HashMismatch => "a file does not match its hash",
            Self::Busy => "another Nodget is changing the same tool",
        }
    }
}

/// A stop Nodget chose, as opposed to a tool that failed.
#[derive(Debug, Clone)]
pub struct Stop {
    pub code: StopCode,
    pub message: String,
    pub next: Vec<String>,
    /// extra fields for the JSON answer, always an object
    pub detail: serde_json::Map<String, Value>,
}

impl Stop {
    pub fn new(code: StopCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            next: Vec::new(),
            detail: serde_json::Map::new(),
        }
    }

    pub fn next(mut self, command: impl Into<String>) -> Self {
        self.next.push(command.into());
        self
    }

    pub fn with(mut self, key: &str, value: impl Serialize) -> Self {
        if let Ok(value) = serde_json::to_value(value) {
            self.detail.insert(key.to_string(), value);
        }
        self
    }
}

impl From<Stop> for NodgetError {
    fn from(stop: Stop) -> Self {
        Self::Stop(Box::new(stop))
    }
}

pub fn stop<T>(code: StopCode, message: impl Into<String>) -> Result<T> {
    Err(Stop::new(code, message).into())
}

static JSON: AtomicBool = AtomicBool::new(false);

pub fn set_json(on: bool) {
    JSON.store(on, Ordering::Relaxed);
}

pub fn json_mode() -> bool {
    JSON.load(Ordering::Relaxed)
}

/// The same answer for a program or a person.
pub fn answer(document: &impl Serialize, text: impl FnOnce() -> String) -> Result<String> {
    if json_mode() {
        serde_json::to_string_pretty(document).map_err(|source| NodgetError::Json {
            context: "encoding the answer".to_string(),
            source,
        })
    } else {
        Ok(text())
    }
}

/// For commands whose whole answer is a sentence or two.
pub fn say(text: String) -> Result<String> {
    answer(
        &json!({"schema": "nodget.message/1", "message": text}),
        || text.clone(),
    )
}

pub fn exit_code(error: &NodgetError) -> i32 {
    match error {
        NodgetError::ToolExit { code, .. } => *code,
        other => stop_code(other).map_or(1, StopCode::exit_code),
    }
}

pub fn stop_code(error: &NodgetError) -> Option<StopCode> {
    match error {
        NodgetError::Stop(stop) => Some(stop.code),
        NodgetError::MissingToolchain(_) => Some(StopCode::CannotRunHere),
        NodgetError::Http { source, .. } => match source.status() {
            Some(status) if status == reqwest::StatusCode::NOT_FOUND => Some(StopCode::NotFound),
            _ => Some(StopCode::SourceUnreachable),
        },
        _ => None,
    }
}

pub fn error_document(error: &NodgetError) -> Value {
    let code = stop_code(error);
    let mut document = json!({
        "schema": "nodget.error/1",
        "ended_by": if matches!(error, NodgetError::ToolExit { .. }) { "tool" } else { "nodget" },
        "code": exit_code(error),
        "reason": code.map_or(json!("error"), |code| json!(code)),
        "message": crate::render_error(error),
    });
    if let NodgetError::Stop(stop) = error
        && let Some(fields) = document.as_object_mut()
    {
        if !stop.next.is_empty() {
            fields.insert("next".to_string(), json!(stop.next));
        }
        for (key, value) in &stop.detail {
            fields.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    document
}

/// Say why Nodget or the tool stopped, and return the process exit code.
pub fn report_error(error: &NodgetError) -> i32 {
    let is_tool = matches!(error, NodgetError::ToolExit { .. });
    // the tool owns standard output, so its failure only goes to `--report`
    if json_mode() && !is_tool {
        let _ = crate::display::write_stdout(&format!("{:#}\n", error_document(error)));
    } else if json_mode() {
        return exit_code(error);
    } else {
        eprintln!("error: {}", crate::render_error(error));
        if let NodgetError::Stop(stop) = error {
            for (index, next) in stop.next.iter().enumerate() {
                let label = if index == 0 { "Next:" } else { "  or:" };
                eprintln!("{label} {}", crate::display::terminal_safe(next));
            }
        }
    }
    exit_code(error)
}
