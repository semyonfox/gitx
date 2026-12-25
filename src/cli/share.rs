use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

use crate::{
    error::Result,
    share::{self, LoginRequest, PublishRequest, Where},
};

#[derive(Debug, Subcommand)]
pub(super) enum ShareCommand {
    /// Sign in to a Nodget registry, once. Needed only to publish or for private packages.
    Login {
        /// Address of the registry.
        url: Option<String>,
        /// Read your account key from standard input instead of opening a page.
        #[arg(long, value_name = "ACCOUNT")]
        key_stdin: Option<String>,
        /// Print the address without opening it.
        #[arg(long)]
        no_browser: bool,
    },

    /// Forget a registry and end the token it gave this computer.
    Logout {
        /// Address of the registry.
        url: Option<String>,
    },

    /// Share a package or a single script.
    #[command(
        after_help = "Examples:\n  nodget publish --dry-run\n  nodget publish --public\n  nodget publish ./tidy-logs.sh --private\n  nodget publish --to both\n\nShows the files, anything that looks like a secret and what changed since the last release, then asks. Without a terminal it needs --yes, `yes-flag` on in your rules, and --public or --private for a first release and for --to both."
    )]
    Publish(PublishArgs),

    /// Take back a release. Later or widely used ones get a warning instead.
    Unpublish {
        /// One release, such as nodget:mira/shipit@1.0.0.
        release: String,
        /// Why, for the people who have it.
        #[arg(long, default_value = "")]
        reason: String,
        /// Make a release you took back available again.
        #[arg(long)]
        undo: bool,
        /// Skip the question, where your own rules set `yes-flag` to on.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub(super) struct PublishArgs {
    /// A folder with a package.json, one script, or a finished .tgz. This folder when left out.
    path: Option<PathBuf>,
    /// Where it goes.
    #[arg(long, value_enum, default_value_t = To::Nodget)]
    to: To,
    /// Anyone can see and install it.
    #[arg(long, conflicts_with = "private")]
    public: bool,
    /// Only your team can.
    #[arg(long)]
    private: bool,
    /// Another name than the one in package.json.
    #[arg(long)]
    name: Option<String>,
    /// Another version than the one in package.json.
    #[arg(long)]
    version: Option<String>,
    /// One line about a script.
    #[arg(long)]
    description: Option<String>,
    /// The name people ask for to get it.
    #[arg(long, default_value = "latest")]
    tag: String,
    /// Show what would be sent, and send nothing.
    #[arg(short = 'n', long)]
    dry_run: bool,
    /// Send it without asking. Needs `yes-flag` on in your rules.
    #[arg(short = 'y', long)]
    yes: bool,
    /// Send it although something looks like a secret.
    #[arg(long)]
    share_secrets: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum To {
    Nodget,
    Npm,
    Both,
}

impl ShareCommand {
    pub(super) fn execute(self) -> Result<Option<String>> {
        match self {
            Self::Login {
                url,
                key_stdin,
                no_browser,
            } => share::login(&LoginRequest {
                url,
                key_from_input: key_stdin,
                no_browser,
            }),
            Self::Logout { url } => share::logout(url.as_deref()),
            Self::Publish(args) => share::publish(&PublishRequest {
                path: args.path,
                to: match args.to {
                    To::Nodget => Where::Nodget,
                    To::Npm => Where::Npm,
                    To::Both => Where::Both,
                },
                private: (args.public || args.private).then_some(args.private),
                name: args.name,
                version: args.version,
                description: args.description,
                tag: args.tag,
                dry_run: args.dry_run,
                yes: args.yes,
                share_secrets: args.share_secrets,
            }),
            Self::Unpublish {
                release,
                reason,
                undo,
                yes,
            } => share::unpublish(&release, &reason, undo, yes),
        }
        .map(Some)
    }
}
