use clap::{Subcommand, ValueEnum};

use crate::{compare, error::Result, inspect, report};

#[derive(Debug, Subcommand)]
pub(super) enum ReviewCommand {
    /// Inspect a source without running it.
    #[command(
        after_help = "Examples:\n  nodget inspect ./my-tool\n  nodget inspect github:owner/repo@v1.0.0\n  nodget inspect npm:prettier\n  nodget inspect pypi:ruff --json"
    )]
    Inspect {
        /// Source to inspect, such as github:owner/repo@main or ./local-tool.
        source: String,

        /// Output format for people (`text`) or scripts (`json`).
        #[arg(long, value_enum, default_value_t = InspectFormat::Text)]
        format: InspectFormat,
    },

    /// Compare two Git or npm tools without installing or running them.
    #[command(
        after_help = "Examples:\n  nodget compare npm:demo@1.0.0 npm:demo@latest --format json\n  nodget compare github:owner/repo@v1 github:owner/repo@v2\n\nMay fetch and cache Git snapshots and npm tarballs. No approval is recorded."
    )]
    Compare {
        before: String,
        after: String,
        #[arg(long, value_enum, default_value_t = InspectFormat::Text)]
        format: InspectFormat,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum InspectFormat {
    Text,
    Json,
}

impl InspectFormat {
    fn is_json(self) -> bool {
        self == Self::Json || crate::contract::json_mode()
    }
}

impl ReviewCommand {
    pub(super) fn execute(self) -> Result<String> {
        match self {
            Self::Inspect { source, format } => {
                report::step(format!("Inspecting {source}"));
                let older = format == InspectFormat::Json
                    || matches!(crate::source::Source::parse(&source), Ok(source) if !matches!(source, crate::source::Source::Npm { .. }));
                if !older {
                    return crate::tool::look(&source);
                }
                inspect::inspect_source(&source, format.is_json())
            }
            Self::Compare {
                before,
                after,
                format,
            } => compare::compare(&before, &after, format.is_json()),
        }
    }
}
