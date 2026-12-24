use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

use crate::{
    contract::StopCode,
    error::Result,
    run::{self, RunRequest},
    source::Source,
    tool::{
        self, Action, Answer, Options, Request, UpdateRequest, manage, project, sandbox::Limits,
        skill, system,
    },
};

#[derive(Debug, Subcommand)]
pub(super) enum ToolCommand {
    /// Run a tool once, leaving nothing on your PATH.
    #[command(
        after_help = "Examples:\n  gitx run npm:prettier -- --check README.md\n  gitx run pypi:ruff@0.14.0 -- check .\n  gitx run github:owner/repo@v1.0.0 -- --check\n  gitx run ./my-tool -- --fix\n\nThe first run asks. After that the same files start without a question or a network. Add @latest to look for a newer version. A name with no source means a tool you installed."
    )]
    Run(RunArgs),

    /// Work out exactly what would run, without running it.
    #[command(
        after_help = "Examples:\n  gitx plan run npm:prettier --json -- --check README.md\n  gitx plan install pypi:ruff\n\nExit code 0 means it is already allowed, 10 that a person has to approve it, 11 that a rule refuses it."
    )]
    Plan(PlanArgs),

    /// Say yes to a plan. Needs a person at a terminal.
    Approve {
        /// The plan number, such as p_0123456789abcdef. Several are asked one by one.
        #[arg(required = true, value_name = "PLAN")]
        plans: Vec<String>,
        /// Also cover later versions while nothing risky changes.
        #[arg(long)]
        safe_updates: bool,
    },

    /// Do exactly what an approved plan says.
    Apply {
        /// The plan number, such as p_0123456789abcdef.
        plan: String,
        /// Write a JSON report that says who ended the run and why.
        #[arg(long, value_name = "FILE")]
        report: Option<PathBuf>,
    },

    /// Install a tool as a command you keep.
    #[command(
        after_help = "Examples:\n  gitx install npm:prettier\n  gitx install pypi:ruff --as ruff\n  gitx install github:owner/repo@v1.0.0\n  gitx install brew:ripgrep\n\nHomebrew, apt, dnf, pacman and winget install for the whole computer, so GitX shows what they would do and hands over."
    )]
    Install(InstallArgs),

    /// Move installed tools to a newer version and show what changed.
    #[command(
        after_help = "Examples:\n  gitx update prettier\n  gitx update --all --check\n\nAsks first when there is a new publisher or install script, or a package nobody has had for three months. The old version is kept, so `gitx undo` works offline."
    )]
    Update(UpdateArgs),

    /// Go back to the version before the last update.
    Undo {
        /// Name of the installed tool.
        tool: String,
    },

    /// List installed tools.
    List,

    /// Remove an installed tool.
    Remove {
        /// Name of the installed tool.
        tool: String,
    },

    /// Rebuild a tool's folder from the files you approved.
    Repair {
        /// An installed name, or a tool such as npm:prettier.
        tool: String,
    },

    /// See or take back what you approved.
    Approvals {
        /// Forget every approval of this tool.
        #[arg(long, value_name = "TOOL")]
        forget: Option<String>,
    },

    /// See or change what may run without asking.
    #[command(
        after_help = "Examples:\n  gitx rules\n  gitx rules allow \"npm:@acme/*\" --reason \"our own tools\"\n  gitx rules refuse npm:left-pad\n  gitx rules forget npm:left-pad\n  gitx rules set wait-hours 72\n\nRules cover what GitX fetches. A project's own tasks and your own folders run as they are."
    )]
    Rules {
        #[command(subcommand)]
        command: Option<RulesCommand>,
    },

    /// Say which registry your private packages come from.
    #[command(
        after_help = "Examples:\n  gitx source add acme https://npm.acme.example --token-env ACME_TOKEN\n  gitx source bind \"@acme/*\" acme\n  gitx source remove acme"
    )]
    Source {
        #[command(subcommand)]
        command: SourceCommand,
    },

    /// Add a package to the project you are in, with the manager it already uses.
    #[command(
        after_help = "Examples:\n  gitx add zod\n  gitx add --dev npm:vitest\n  gitx add pypi:httpx --preview\n\nNever changes the manager or converts a lockfile. The package becomes part of the project, so its manager runs it from then on."
    )]
    Add(AddArgs),

    /// Run one of the project's own tasks, or list them.
    #[command(
        after_help = "Examples:\n  gitx task\n  gitx task dev\n  gitx task test -- --watch\n\nReads package.json, deno.json, justfile and Makefile."
    )]
    Task {
        /// Name of the task. Lists them all when left out.
        name: Option<String>,
        /// Passed to the task.
        #[arg(last = true)]
        args: Vec<String>,
    },

    /// Get every tool a skill or project lists ready to run.
    #[command(
        after_help = "Examples:\n  gitx prepare ./my-skill --add npm:prettier --add pypi:ruff\n  gitx prepare ./my-skill\n\nThe list is gitx.tools.json. It fixes exact files, so another computer gets the same tools or an error."
    )]
    Prepare {
        /// Folder with the list, such as the one with SKILL.md.
        #[arg(default_value = ".")]
        folder: PathBuf,
        /// Put a tool on the list, or bring it up to date there.
        #[arg(long, value_name = "TOOL")]
        add: Vec<String>,
        /// Include npm install scripts in what is approved.
        #[arg(long, requires = "add")]
        allow_scripts: bool,
        /// Approve it without asking. Needs `yes-flag` on in your rules.
        #[arg(short = 'y', long)]
        yes: bool,
    },

    /// List what this GitX can do on this computer, as JSON.
    Capabilities,

    /// What installed shortcuts call.
    #[command(hide = true)]
    Start {
        name: String,
        #[arg(last = true)]
        args: Vec<String>,
    },

    /// What a search starts to bring its lists up to date.
    #[command(hide = true)]
    RefreshLists,

    /// What a run starts to learn whether a tool was withdrawn.
    #[command(hide = true)]
    RefreshRecall { id: String },

    /// What a run starts to find the fastest engine.
    #[command(hide = true)]
    RefreshEngines,
}

#[derive(Debug, Args)]
pub(super) struct ToolOptions {
    /// Which of the tool's commands to use, when it has several.
    #[arg(long, value_name = "NAME")]
    command: Option<String>,

    /// Include npm install scripts in what is approved.
    #[arg(long)]
    allow_scripts: bool,

    /// npm, bun or pnpm. The fastest that fits is used otherwise.
    #[arg(long, value_name = "NAME")]
    engine: Option<String>,
}

impl From<ToolOptions> for Options {
    fn from(value: ToolOptions) -> Self {
        Self {
            command: value.command,
            allow_scripts: value.allow_scripts,
            engine: value.engine,
            ..Self::default()
        }
    }
}

#[derive(Debug, Args)]
pub(super) struct RunArgs {
    /// Such as npm:prettier, pypi:ruff, github:owner/repo or ./folder.
    tool: String,

    /// Approve it without asking. Needs `yes-flag` on in your rules.
    #[arg(short = 'y', long)]
    yes: bool,

    /// Show what would run and stop.
    #[arg(short = 'n', long)]
    preview: bool,

    /// Write a JSON report that says who ended the run and why.
    #[arg(long, value_name = "FILE")]
    report: Option<PathBuf>,

    #[command(flatten)]
    sandbox: SandboxArgs,

    #[command(flatten)]
    options: ToolOptions,

    /// Passed to the tool.
    #[arg(last = true)]
    args: Vec<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PlanAction {
    Run,
    Install,
}

#[derive(Debug, Args)]
struct SandboxArgs {
    /// Let the tool see only this folder and the system. Linux, with bubblewrap.
    #[arg(long)]
    sandbox: bool,

    /// A sandbox with no network either. Both need Linux and `bwrap`.
    #[arg(long)]
    no_network: bool,
}

impl SandboxArgs {
    fn limits(&self) -> Option<Limits> {
        (self.sandbox || self.no_network).then_some(Limits {
            network: !self.no_network,
        })
    }
}

#[derive(Debug, Args)]
pub(super) struct PlanArgs {
    /// What the plan is for.
    #[arg(value_enum)]
    action: PlanAction,

    /// Such as npm:prettier, pypi:ruff or github:owner/repo.
    tool: String,

    /// Name for an installed command.
    #[arg(long = "as", value_name = "NAME")]
    name: Option<String>,

    #[command(flatten)]
    options: ToolOptions,

    #[command(flatten)]
    sandbox: SandboxArgs,

    /// Passed to the tool.
    #[arg(last = true)]
    args: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct AddArgs {
    /// Such as zod, npm:zod@4 or pypi:httpx.
    #[arg(required = true)]
    packages: Vec<String>,

    /// Only needed to work on the project.
    #[arg(short = 'D', long)]
    dev: bool,

    /// Which manager to use when the project does not say.
    #[arg(long, value_name = "NAME")]
    with: Option<String>,

    /// Show the command and stop.
    #[arg(short = 'n', long)]
    preview: bool,

    /// Accept a name close to a better known one. Needs `yes-flag` on in your rules.
    #[arg(short = 'y', long)]
    yes: bool,
}

#[derive(Debug, Args)]
pub(super) struct InstallArgs {
    /// Such as npm:prettier, pypi:ruff or github:owner/repo.
    tool: String,

    /// Name of the command, when the tool's own does not suit you.
    #[arg(long = "as", value_name = "NAME")]
    name: Option<String>,

    /// Approve it and its routine updates without asking. Needs `yes-flag` on in your rules.
    #[arg(short = 'y', long)]
    yes: bool,

    #[command(flatten)]
    options: ToolOptions,
}

#[derive(Debug, Args)]
pub(super) struct UpdateArgs {
    /// Name of the installed tool to update.
    #[arg(required_unless_present = "all", group = "target")]
    tool: Option<String>,

    /// Update every installed tool, carrying on past failures.
    #[arg(long, group = "target")]
    all: bool,

    /// Show what is newer and change nothing.
    #[arg(long)]
    check: bool,

    /// Approve it without asking. Needs `yes-flag` on in your rules.
    #[arg(short = 'y', long)]
    yes: bool,
}

#[derive(Debug, Subcommand)]
pub(super) enum RulesCommand {
    /// Run these without asking.
    Allow(RuleArgs),
    /// Always ask about these.
    Ask(RuleArgs),
    /// Never run these.
    Refuse(RuleArgs),
    /// Take back a rule.
    Forget {
        /// As `gitx rules` shows it.
        #[arg(required = true)]
        tools: Vec<String>,
    },
    /// Change a setting: default, wait-hours, yes-flag, cache-limit-mb, engine, shared-cache, off or on.
    Set { setting: String, value: String },
}

#[derive(Debug, Args)]
pub(super) struct RuleArgs {
    /// Such as npm:prettier or "npm:@acme/*".
    #[arg(required = true)]
    tools: Vec<String>,
    /// Shown whenever the rule applies.
    #[arg(long)]
    reason: Option<String>,
}

#[derive(Debug, Subcommand)]
pub(super) enum SourceCommand {
    /// Take `gitx:` names from this GitX registry. Reading public packages needs no account.
    Use { url: String },
    /// Name a private registry.
    Add {
        name: String,
        url: String,
        /// Environment variable that holds the token. The token itself is never saved.
        #[arg(long, value_name = "NAME")]
        token_env: Option<String>,
    },
    /// Take a name or pattern from one source only.
    Bind { pattern: String, source: String },
    /// Remove a source, or free a bound name.
    Remove { name: String },
}

impl ToolCommand {
    pub(super) fn execute(self) -> Result<Option<String>> {
        match self {
            Self::Run(command) => command.execute(),
            Self::Plan(command) => {
                let limits = command.sandbox.limits();
                if limits.is_some() && matches!(command.action, PlanAction::Install) {
                    return crate::contract::stop(
                        StopCode::CannotRunHere,
                        "a sandbox is for one run. Use `gitx plan run --sandbox`",
                    );
                }
                if matches!(command.action, PlanAction::Install)
                    && let Some(tool) = system::tool(&command.tool)
                {
                    return system::install(&tool, false, true).map(Some);
                }
                let action = match command.action {
                    PlanAction::Run => Action::Run,
                    PlanAction::Install => Action::Install,
                };
                let code = tool::show_plan(
                    action,
                    Request {
                        tool: command.tool,
                        args: command.args,
                        name: command.name,
                        yes: false,
                        options: Options {
                            limits,
                            ..command.options.into()
                        },
                        report: None,
                    },
                )?;
                if code == 0 {
                    Ok(None)
                } else {
                    // the answer is already printed, only the code is left
                    std::process::exit(code)
                }
            }
            Self::Approve {
                plans,
                safe_updates,
            } => tool::approve(&plans, safe_updates).map(Some),
            Self::Apply { plan, report } => tool::apply(&plan, report),
            Self::Install(command) => match system::tool(&command.tool) {
                Some(tool) => system::install(&tool, command.yes, false),
                None => tool::install(Request {
                    tool: command.tool,
                    args: Vec::new(),
                    name: command.name,
                    yes: command.yes,
                    options: command.options.into(),
                    report: None,
                }),
            }
            .map(Some),
            Self::Update(command) => tool::update(UpdateRequest {
                name: command.tool,
                check: command.check,
                yes: command.yes,
            })
            .map(Some),
            Self::Add(command) => project::add(&project::Add {
                packages: command.packages,
                dev: command.dev,
                with: command.with,
                preview: command.preview,
                yes: command.yes,
            }),
            Self::Task { name: None, .. } => project::tasks().map(Some),
            Self::Task {
                name: Some(name),
                args,
            } => project::task(&name, &args).map(|()| None),
            Self::Prepare {
                folder,
                add,
                allow_scripts,
                yes,
            } => if add.is_empty() {
                skill::prepare(&folder, yes)
            } else {
                skill::add(&folder, &add, allow_scripts, yes)
            }
            .map(Some),
            Self::Undo { tool } => tool::undo(&tool).map(Some),
            Self::List => tool::list().map(Some),
            Self::Remove { tool } => tool::remove(&tool).map(Some),
            Self::Repair { tool } => manage::repair(&tool).map(Some),
            Self::Approvals { forget: None } => manage::approvals().map(Some),
            Self::Approvals { forget: Some(tool) } => manage::forget(&tool).map(Some),
            Self::Rules { command } => match command {
                None => manage::show_rules(),
                Some(RulesCommand::Allow(rule)) => {
                    manage::add_rule(rule.tools, Answer::Allow, rule.reason)
                }
                Some(RulesCommand::Ask(rule)) => {
                    manage::add_rule(rule.tools, Answer::Ask, rule.reason)
                }
                Some(RulesCommand::Refuse(rule)) => {
                    manage::add_rule(rule.tools, Answer::Deny, rule.reason)
                }
                Some(RulesCommand::Forget { tools }) => manage::forget_rule(&tools),
                Some(RulesCommand::Set { setting, value }) => manage::set_rule(&setting, &value),
            }
            .map(Some),
            Self::Source { command } => match command {
                SourceCommand::Add {
                    name,
                    url,
                    token_env,
                } => manage::add_source(&name, &url, token_env),
                SourceCommand::Use { url } => tool::use_registry(&url),
                SourceCommand::Bind { pattern, source } => manage::bind_source(&pattern, &source),
                SourceCommand::Remove { name } => manage::remove_source(&name),
            }
            .map(Some),
            Self::Capabilities => manage::capabilities().map(Some),
            Self::RefreshRecall { id } => tool::refresh_recall(&id).map(|()| None),
            Self::RefreshEngines => tool::npm::timing::refresh().map(|()| None),
            Self::RefreshLists => crate::find::refresh_lists().map(|()| None),
            Self::Start { name, args } => tool::start(&name, &args).map(|()| None),
        }
    }
}

impl RunArgs {
    fn execute(self) -> Result<Option<String>> {
        // a folder you own is run as it is, so there is nothing to fix or fetch
        let limits = self.sandbox.limits();
        if let Ok(source @ Source::Local { .. }) = Source::parse(&self.tool) {
            if limits.is_some() {
                return crate::contract::stop(
                    StopCode::CannotRunHere,
                    "--sandbox is for tools GitX fetched. A folder of yours runs as it is",
                );
            }
            return run::run_folder(&RunRequest {
                source,
                args: self.args,
                yes: self.yes,
                preview: self.preview,
            })
            .map(|()| None);
        }
        let request = Request {
            tool: self.tool,
            args: self.args,
            name: None,
            yes: self.yes,
            options: Options {
                limits,
                ..self.options.into()
            },
            report: self.report,
        };
        if self.preview {
            tool::show_plan(Action::Run, request)?;
            return Ok(None);
        }
        tool::run(request).map(|()| None)
    }
}
