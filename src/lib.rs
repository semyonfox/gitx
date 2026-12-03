mod artifact;
mod cache;
mod catalog;
mod catalog_config;
mod catalog_local;
mod catalog_providers;
pub mod cli;
mod display;
pub mod error;
mod git;
mod http;
mod inspect;
mod install;
mod manifest;
mod npm;
mod preflight;
mod prompt;
mod report;
mod run;
mod scanner;
mod search;
mod selector;
mod source;
mod toolchain;

/// Render an error without allowing untrusted source, path, or subprocess text
/// to inject terminal control sequences into the CLI's stderr output.
pub fn render_error(error: &error::GitxError) -> String {
    display::terminal_safe(&error.to_string())
}
