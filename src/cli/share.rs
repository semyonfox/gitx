use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

use crate::{
    error::Result,
    registry::{self, AuditRequest, Init},
    share::{self, LoginRequest, PublishRequest, Where},
};

#[derive(Debug, Subcommand)]
pub(super) enum ShareCommand {
    /// Sign in to a GitX registry, once. Needed only to publish or for private packages.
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
        after_help = "Examples:\n  gitx publish --dry-run\n  gitx publish --public\n  gitx publish ./tidy-logs.sh --private\n  gitx publish --to both\n\nShows the files, anything that looks like a secret and what changed since the last release, then asks. Without a terminal it needs --yes, `yes-flag` on in your rules, and --public or --private for a first release and for --to both."
    )]
    Publish(PublishArgs),

    /// Take back a release. Later or widely used ones get a warning instead.
    Unpublish {
        /// One release, such as gitx:mira/shipit@1.0.0.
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

    /// Run a registry of your own.
    #[command(subcommand)]
    Registry(RegistryCommand),
}

#[derive(Debug, Args)]
pub(super) struct PublishArgs {
    /// A folder with a package.json, one script, or a finished .tgz. This folder when left out.
    path: Option<PathBuf>,
    /// Where it goes.
    #[arg(long, value_enum, default_value_t = To::Gitx)]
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
    Gitx,
    Npm,
    Both,
}

#[derive(Debug, Subcommand)]
pub(super) enum RegistryCommand {
    /// Set up a registry in a folder.
    Init {
        dir: PathBuf,
        /// Name of the first account, which runs the registry.
        #[arg(long)]
        owner: String,
        /// The address people will use, when it is not the one below.
        #[arg(long)]
        url: Option<String>,
        /// Address and port to listen on.
        #[arg(long, default_value = "127.0.0.1:4873")]
        listen: std::net::SocketAddr,
        /// Hold only your own packages, and nothing from npm.
        #[arg(long)]
        without_npm: bool,
        /// Ask for an account before showing anything.
        #[arg(long)]
        private: bool,
        /// Let anyone make an account.
        #[arg(long, conflicts_with = "private")]
        open: bool,
    },
    /// Run it until it is stopped.
    Serve { dir: PathBuf },
    /// Make an account for someone and print its key.
    Invite {
        dir: PathBuf,
        name: String,
        #[arg(long, default_value = "")]
        contact: String,
        /// They can also answer reports and block packages.
        #[arg(long)]
        admin: bool,
    },
    /// Copy everything to another folder, which can be served as it is.
    Backup { dir: PathBuf, to: PathBuf },
    /// Read every stored file and compare it with its hash.
    Check { dir: PathBuf },
    /// Check one release and sign the result.
    #[command(
        after_help = "Examples:\n  gitx registry audit ./registry @mira/shipit@1.0.0 --by \"Ada Byron\" --what \"read the code\" --result clear --summary \"No network or file access\"\n  gitx registry audit ./registry chalk@5.6.2 --by \"Ada Byron\" --what semgrep -- semgrep scan --error\n\nA command runs inside the unpacked package. Exit code 0 means clear and 1 means concerns."
    )]
    Audit {
        dir: PathBuf,
        release: String,
        /// Who stands behind the result.
        #[arg(long)]
        by: String,
        /// What was checked.
        #[arg(long)]
        what: String,
        /// clear, concerns or bad.
        #[arg(long, required_unless_present = "command")]
        result: Option<String>,
        #[arg(long, default_value = "")]
        summary: String,
        #[arg(last = true)]
        command: Vec<String>,
    },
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
                    To::Gitx => Where::Gitx,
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
            Self::Registry(command) => return command.execute(),
        }
        .map(Some)
    }
}

impl RegistryCommand {
    fn execute(self) -> Result<Option<String>> {
        match self {
            Self::Init {
                dir,
                owner,
                url,
                listen,
                without_npm,
                private,
                open,
            } => registry::init(Init {
                dir,
                url,
                listen,
                without_npm,
                private,
                open,
                owner,
            }),
            Self::Serve { dir } => return registry::serve(&dir).map(|()| None),
            Self::Invite {
                dir,
                name,
                contact,
                admin,
            } => registry::invite(&dir, &name, &contact, admin),
            Self::Backup { dir, to } => registry::backup(&dir, &to),
            Self::Check { dir } => registry::check(&dir),
            Self::Audit {
                dir,
                release,
                by,
                what,
                result,
                summary,
                command,
            } => registry::audit(&AuditRequest {
                dir,
                release,
                by,
                what,
                result,
                summary,
                command,
            }),
        }
        .map(Some)
    }
}
