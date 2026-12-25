/// a closed stderr, as in `gitx run x 2>&1 | head -1`, must not stop the work
macro_rules! eprintln {
    ($($text:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($text)*);
    }};
}

mod agent;
mod artifact;
mod cache;
mod catalog;
mod catalog_config;
mod catalog_local;
mod catalog_providers;
pub mod cli;
mod compare;
mod contract;
mod display;
pub mod error;
mod find;
mod git;
mod http;
mod inspect;
mod install;
mod manifest;
mod npm;
mod pack;
mod page;
mod preflight;
mod prompt;
pub mod registry;
mod report;
mod run;
mod scanner;
mod search;
mod selector;
mod share;
mod signatures;
mod source;
mod time;
mod tool;
mod toolchain;

/// Render an error without allowing untrusted source, path, or subprocess text
/// to inject terminal control sequences into the CLI's stderr output.
pub fn render_error(error: &error::GitxError) -> String {
    display::terminal_safe(&error.to_string())
}

pub fn report_error(error: &error::GitxError) -> i32 {
    contract::report_error(error)
}
