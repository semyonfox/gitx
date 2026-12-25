use clap::{ArgAction, Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{Shell, generate};

mod exec;
mod review;
mod search;
mod share;
mod tools;

use exec::ExecCommand;
use search::SearchCommand;

use crate::{
    cache, contract,
    display::{self, ColorMode},
    error::{NodgetError, Result},
    npm,
    report::{self, ProgressMode},
    tool, toolchain,
};

#[derive(Debug, Parser)]
#[command(name = "nodget")]
#[command(version)]
#[command(
    about = "Find, check and run developer tools from npm, PyPI and Git. You approve exact files once."
)]
#[command(
    after_help = "Start here:\n  nodget search \"pdf to markdown\"\n  nodget run npm:prettier -- --check README.md\n  nodget run pypi:ruff -- check .\n  nodget run github:owner/repo@v1.0.0\n  nodget install npm:prettier\n\nFor agents and scripts:\n  nodget plan run npm:prettier --json -- --check README.md\n  nodget apply p_0123456789abcdef\n  nodget capabilities\n\nExit codes: 10 needs a person's approval, 11 refused by a rule, 12 name not found or unclear, 13 cannot run here, 14 changed since the plan, or the plan is over a day old, 15 source unreachable, 16 wrong hash, 17 busy."
)]
pub struct Cli {
    /// Answer with one JSON document on standard output and never ask a question. What a tool prints stays as it is.
    #[arg(long, global = true)]
    json: bool,

    /// Control ANSI colour in human-readable terminal output.
    #[arg(long, global = true, value_enum, default_value_t = ColorModeArg::Auto)]
    color: ColorModeArg,

    /// Print resolution, safety-check, and backend hand-off steps to standard error. Repeat for source-level detail.
    #[arg(short = 'v', long, global = true, action = ArgAction::Count)]
    verbose: u8,

    /// Render transfer and Git activity on standard error: auto, always, or never.
    #[arg(long, global = true, value_enum, default_value_t = ProgressModeArg::Auto)]
    progress: ProgressModeArg,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ColorModeArg {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ProgressModeArg {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(flatten)]
    Review(review::ReviewCommand),

    #[command(flatten)]
    Tools(tools::ToolCommand),

    #[command(flatten)]
    Share(share::ShareCommand),

    /// Run an npm command through the package manager, as older Nodget did.
    #[command(
        after_help = "Examples:\n  nodget exec prettier@3.6.2 -- --check README.md\n  nodget exec --package @angular/cli@20.0.0 --bin ng -- new app\n  nodget exec vite --preview\n\n`nodget run npm:NAME` is the newer way. It remembers what you approved and starts faster."
    )]
    Exec(ExecCommand),

    /// Find tools by what they do, by name or by author.
    #[command(
        after_help = "Examples:\n  nodget search \"pdf to markdown\"\n  nodget search formatter --interactive\n  nodget search formatter --source npm,github --details 1\n  nodget search formatter --device\n  nodget search formatter --catalog company-tools\n  nodget search formatter --offline --source installed,cache\n\nSearch never runs anything."
    )]
    Search(SearchCommand),

    /// Manage the Nodget local cache.
    Cache(CacheCommand),

    /// Serve Nodget to an agent over MCP, on standard input and output.
    #[command(
        after_help = "Add it to an agent:\n  claude mcp add nodget -- nodget mcp\n  codex mcp add nodget -- nodget mcp\n\nIt offers the same commands with the same answers. It cannot approve anything."
    )]
    Mcp,

    /// Open your tools, approvals and settings in a browser, on this computer only.
    Page {
        /// Print the link and leave opening it to you.
        #[arg(long)]
        no_browser: bool,
    },

    /// Check the local runtimes Nodget can use.
    Doctor {
        /// Time npm, Bun and pnpm on made-up packages, then use the fastest.
        #[arg(long)]
        time_engines: bool,
    },

    /// Generate a shell completion script to standard output.
    #[command(
        after_help = "Examples:\n  nodget completion bash > ~/.local/share/bash-completion/completions/nodget\n  nodget completion zsh > ~/.zfunc/_nodget"
    )]
    Completion(CompletionCommand),
}

#[derive(Debug, Args)]
struct CompletionCommand {
    /// Shell to generate completions for.
    #[arg(value_enum)]
    shell: Shell,
}

#[derive(Debug, Args)]
struct CacheCommand {
    #[command(subcommand)]
    command: CacheSubcommand,
}

#[derive(Debug, Subcommand)]
enum CacheSubcommand {
    /// List cached artifacts.
    List,

    /// Clear the local cache.
    Clear,

    /// Remove what no installed tool needs.
    Prune {
        /// Show what would go, and remove nothing.
        #[arg(short = 'n', long)]
        dry_run: bool,
    },

    /// Remove one cached artifact.
    Remove {
        /// Commit, package, or tool cache key to remove.
        key: String,
    },

    /// Import a verified package artifact from existing local package-manager caches.
    Import {
        /// Package artifact to import, such as cowsay@1.6.0.
        package: String,

        /// Existing package-manager cache to read from.
        #[arg(long, default_value = "auto")]
        from: CacheImportSource,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CacheImportSource {
    Auto,
    All,
    Npm,
    Pnpm,
    Bun,
}

pub fn run() -> Result<()> {
    let cli = Cli::try_parse().unwrap_or_else(|error| usage_error(&error));
    contract::set_json(cli.json);
    display::set_color_mode(cli.color.into());
    report::set_verbosity(cli.verbose);
    report::set_progress_mode(cli.progress.into());
    let output = execute(cli)?;

    if let Some(output) = output {
        display::outln!("{output}")?;
    }

    Ok(())
}

impl From<ProgressModeArg> for ProgressMode {
    fn from(value: ProgressModeArg) -> Self {
        match value {
            ProgressModeArg::Auto => Self::Auto,
            ProgressModeArg::Always => Self::Always,
            ProgressModeArg::Never => Self::Never,
        }
    }
}

impl From<ColorModeArg> for ColorMode {
    fn from(value: ColorModeArg) -> Self {
        match value {
            ColorModeArg::Auto => Self::Auto,
            ColorModeArg::Always => Self::Always,
            ColorModeArg::Never => Self::Never,
        }
    }
}

/// A program that asked for JSON also gets its typing mistakes that way.
fn usage_error(error: &clap::Error) -> ! {
    let wants_json = std::env::args()
        .take_while(|argument| argument != "--")
        .any(|argument| argument == "--json");
    if !error.use_stderr() || !wants_json {
        error.exit();
    }
    let document = serde_json::json!({
        "schema": "nodget.error/1",
        "ended_by": "nodget",
        "code": 2,
        "reason": "usage",
        "message": error.to_string().trim(),
    });
    let _ = display::outln!("{document:#}");
    std::process::exit(2)
}

fn execute(cli: Cli) -> Result<Option<String>> {
    let Some(command) = cli.command else {
        return Ok(Some(Cli::command().render_help().to_string()));
    };

    match command {
        Command::Review(command) => command.execute().map(Some),
        Command::Tools(command) => command.execute(),
        Command::Share(command) => command.execute(),
        Command::Exec(command) => command.execute().map(|()| None),
        Command::Search(command) => command.execute().map(Some),
        Command::Cache(command) => {
            report::step("Reading Nodget cache");
            match command.command {
                CacheSubcommand::Prune { dry_run } => tool::prune(dry_run),
                other => run_cache(other).and_then(contract::say),
            }
            .map(Some)
        }
        Command::Page { no_browser } => crate::page::serve(no_browser).map(|()| None),
        Command::Mcp => crate::agent::serve().map(|()| None),
        Command::Doctor { time_engines: true } => tool::npm::timing::measure().map(Some),
        Command::Doctor { .. } => {
            report::step("Checking available runtimes");
            let found: Vec<_> = toolchain::detect_all()
                .into_iter()
                .map(|tool| serde_json::json!({"name": tool.name, "version": tool.version}))
                .collect();
            contract::answer(
                &serde_json::json!({"schema": "nodget.doctor/1", "programs": found}),
                toolchain::render_doctor,
            )
            .map(Some)
        }
        Command::Completion(command) => {
            let mut cli = Cli::command();
            let mut script = Vec::new();
            generate(command.shell, &mut cli, "nodget", &mut script);
            Ok(Some(
                String::from_utf8_lossy(&script).trim_end().to_string(),
            ))
        }
    }
}

fn run_cache(command: CacheSubcommand) -> Result<String> {
    match command {
        CacheSubcommand::List => cache::list_cache(),
        CacheSubcommand::Clear => cache::clear_cache(),
        CacheSubcommand::Prune { dry_run } => tool::prune(dry_run),
        CacheSubcommand::Remove { key } => cache::remove_cache_key(&key),
        CacheSubcommand::Import { package, from } => {
            let inspection = npm::inspect_package_spec(&package)?;
            let integrity = inspection.integrity.ok_or_else(|| {
                NodgetError::Message(format!(
                    "package {}@{} does not expose an npm integrity hash",
                    inspection.package, inspection.version
                ))
            })?;

            cache::import_package_artifact(cache::PackageArtifactImportRequest {
                package: inspection.package,
                version: inspection.version,
                integrity,
                sources: from.sources(),
                stop_after_first_import: from.stop_after_first_import(),
            })
        }
    }
}

impl CacheImportSource {
    fn sources(self) -> Vec<cache::ExternalCacheKind> {
        match self {
            Self::Auto => cache::ExternalCacheKind::fastest_first(),
            Self::All => cache::ExternalCacheKind::all(),
            Self::Npm => vec![cache::ExternalCacheKind::Npm],
            Self::Pnpm => vec![cache::ExternalCacheKind::Pnpm],
            Self::Bun => vec![cache::ExternalCacheKind::Bun],
        }
    }

    fn stop_after_first_import(self) -> bool {
        matches!(self, Self::Auto)
    }
}
