//! Find the exact tool, decide, prepare, start.

use std::{fs::File, path::PathBuf};

use serde_json::json;

use crate::{
    contract::{Stop, StopCode, json_mode, stop},
    display::shell_quote,
    error::{GitxError, Result},
    report, time,
};

use super::{
    adapter::{self, Options},
    ask,
    child::{exit_code, finish, replace_with},
    decisions::{self, Decision, Scope, Via},
    folder::{self, Folder},
    home::{self, Home},
    installed,
    model::{Resolved, platform},
    plan::{Action, Judged, Plan, Standing, tool_of},
    recall,
    rules::Rules,
    sandbox::{self, Limits},
    seen,
    spec::{Origin, Parsed, ToolRef, parse, plain},
};

pub struct Request {
    pub tool: String,
    pub args: Vec<String>,
    pub name: Option<String>,
    pub yes: bool,
    pub options: Options,
    pub report: Option<PathBuf>,
}

pub struct Session {
    /// for the one run that asked for them
    pub limits: Option<Limits>,
    pub home: Home,
    pub rules: Rules,
}

impl Session {
    pub fn open() -> Result<Self> {
        Ok(Self {
            limits: None,
            home: Home::open()?,
            rules: Rules::load()?,
        })
    }

    /// Fill in what the rules decide, unless it was given.
    fn options(&self, mut options: Options) -> Options {
        options.min_age = self.rules.min_age_seconds();
        options
    }

    /// A tool with its source, or a stop that lists the choices.
    pub fn exact_tool(&self, input: &str, action: Action) -> Result<ToolRef> {
        match parse(input)? {
            Parsed::Tool(tool) => Ok(tool),
            Parsed::Local(path) => stop(
                StopCode::CannotRunHere,
                format!(
                    "`{path}` is a folder on this computer. `gitx run {path}` starts it as it is"
                ),
            ),
            // a private name you tied to one source can only mean that one
            Parsed::Bare(name)
                if self
                    .rules
                    .bound_source(&ToolRef::new(Origin::Npm, plain(&name), None))?
                    .is_some() =>
            {
                self.exact_tool(&format!("npm:{name}"), action)
            }
            Parsed::Bare(name) => {
                let mut stop = Stop::new(
                    StopCode::NotFound,
                    format!("`{name}` does not say where it comes from, so pick a source"),
                );
                let ours = name
                    .strip_prefix('@')
                    .filter(|_| super::logins::default_url(&self.home).is_ok());
                if let Some(ours) = ours {
                    stop = stop.next(format!("gitx {} gitx:{ours}", action.as_str()));
                }
                for prefix in ["npm", "pypi"] {
                    stop = stop.next(format!(
                        "gitx {} {}",
                        action.as_str(),
                        shell_quote(&format!("{prefix}:{name}"))
                    ));
                }
                Err(stop
                    .next(format!("gitx search {}", shell_quote(plain(&name))))
                    .into())
            }
        }
    }

    /// What you approved before, when nothing newer was asked for. Needs no
    /// network.
    fn approved_before(&self, tool: &ToolRef, options: &Options) -> Result<Option<Decision>> {
        let Some(decision) = decisions::latest_matching(&self.home, tool)? else {
            return Ok(None);
        };
        let contents = &decision.resolved.contents;
        let fits = (contents.platform == "any" || contents.platform == platform())
            && (contents.scripts || !options.allow_scripts);
        Ok(fits.then_some(decision))
    }

    pub fn plan(
        &self,
        action: Action,
        tool: &ToolRef,
        args: Vec<String>,
        name: Option<String>,
        options: Options,
    ) -> Result<Plan> {
        let plan = self.work_out(action, tool, args, name, options)?;
        plan.save(&self.home)?;
        Ok(plan)
    }

    /// A plan nobody can apply yet, because it is not saved.
    pub fn work_out(
        &self,
        action: Action,
        tool: &ToolRef,
        args: Vec<String>,
        name: Option<String>,
        options: Options,
    ) -> Result<Plan> {
        let options = self.options(options);
        if options.limits.is_some() {
            sandbox::helper()?;
        }
        let before = self
            .approved_before(tool, &options)?
            .map(|decision| {
                let mut resolved = decision.resolved;
                resolved.command = adapter::choose_command(
                    tool,
                    &resolved.contents.commands,
                    &resolved.command,
                    options.command.as_deref(),
                )?;
                Ok::<_, GitxError>(resolved)
            })
            .transpose()?;
        // installing without a version means the newest, running means the
        // one you already said yes to
        let look = action == Action::Install && tool.requested.is_none();
        let resolved = match before {
            Some(resolved) if !look => resolved,
            before => match (seen::resolve(self, action, tool, &options), before) {
                (Ok(resolved), _) => resolved,
                (Err(error), Some(resolved)) if adapter::unreachable(&error) => {
                    eprintln!(
                        "note: {}. Using {}, which you approved",
                        crate::render_error(&error),
                        ask::short_version(&resolved.contents.version)
                    );
                    resolved
                }
                (Err(error), _) => return Err(self.offline_help(tool, error)),
            },
        };
        Plan::new(&self.home, action, resolved, args, name, &options)
            .map(|plan| plan.asked_for(tool.requested.clone()))
    }

    /// Offline is easier to bear with the name of something that works.
    fn offline_help(&self, tool: &ToolRef, error: GitxError) -> GitxError {
        if !adapter::unreachable(&error) {
            return error;
        }
        let mut stop = Stop::new(
            StopCode::SourceUnreachable,
            format!("{}. Nothing was changed", crate::render_error(&error)),
        );
        if let Ok(Some(decision)) = decisions::latest_for(&self.home, &tool.id()) {
            stop = stop
                .with("approved_version", &decision.version)
                .next(format!(
                    "gitx run {}",
                    shell_quote(&tool.at(&decision.version))
                ));
        } else if let Ok(known) = decisions::all(&self.home) {
            let words: Vec<&str> = tool
                .name
                .split(|character: char| !character.is_alphanumeric())
                .filter(|word| word.len() > 2)
                .collect();
            let similar: Vec<_> = known
                .iter()
                .filter(|decision| {
                    let text = format!(
                        "{} {}",
                        decision.tool,
                        decision.resolved.facts.description.as_deref().unwrap_or("")
                    )
                    .to_ascii_lowercase();
                    words
                        .iter()
                        .any(|word| text.contains(&word.to_ascii_lowercase()))
                })
                .map(|decision| decision.tool.clone())
                .take(3)
                .collect();
            if !similar.is_empty() {
                stop = stop.with("similar_here", similar);
            }
        }
        stop.into()
    }

    /// Get a yes, from the record, a person or the rules, or stop.
    pub fn permit(&self, plan: &Plan, yes: bool) -> Result<(Judged, Resolved)> {
        let judged = plan.judge(&self.home, &self.rules)?;
        match judged.standing {
            Standing::Allowed => {
                if let Some(earlier) = &judged.decision
                    && earlier.tool_id != plan.resolved.contents.id()
                {
                    decisions::record(
                        &self.home,
                        &Decision::new(plan, Scope::SafeUpdates, Via::SafeUpdate),
                    )?;
                }
                Ok((judged, plan.resolved.clone()))
            }
            Standing::Refused => Err(self.refusal(plan, &judged)),
            Standing::NeedsApproval => {
                let (scope, via) = if yes {
                    if !self.rules.yes_flag() {
                        return Err(Stop::new(
                            StopCode::NeedsApproval,
                            "your rules say --yes is not enough. A person has to approve this",
                        )
                        .with("plan", &plan.id)
                        .next(format!("gitx approve {}", plan.id))
                        .into());
                    }
                    if !json_mode() {
                        eprintln!("{}", ask::card(plan, &judged));
                    }
                    (default_scope(plan.action), Via::Flag)
                } else if ask::at_terminal() {
                    (ask::ask(plan, &judged)?, Via::Terminal)
                } else {
                    return Err(ask::needs_approval(plan, &judged));
                };
                let decision = Decision::new(plan, scope, via);
                decisions::record(&self.home, &decision)?;
                // a refusal written while the question was open still counts
                let judged = plan.judge(&self.home, &Rules::load()?)?;
                if judged.standing == Standing::Refused {
                    return Err(self.refusal(plan, &judged));
                }
                Ok((judged, plan.resolved.clone()))
            }
        }
    }

    pub(super) fn refusal(&self, plan: &Plan, judged: &Judged) -> GitxError {
        Stop::new(
            StopCode::Refused,
            format!(
                "{} is refused: {}",
                plan.pinned(),
                judged.reasons.join(". ")
            ),
        )
        .with("plan", &plan.id)
        .with("reasons", &judged.reasons)
        .into()
    }

    /// The prepared folder, made now if it is not there yet.
    pub fn folder(&self, resolved: &Resolved, engine: Option<&str>) -> Result<(Folder, File)> {
        let id = resolved.contents.id();
        let in_use = folder::in_use(&self.home, &id)?;
        if let Some(folder) = folder::open(&self.home, &id)?
            && engine.is_none_or(|engine| engine == folder.built.engine)
            && !self.needs_rebuild(&folder, resolved)?
        {
            return Ok((folder, in_use));
        }
        drop(in_use);
        let _lock = self.home.lock(&resolved.contents.tool)?;
        let folder = match folder::open(&self.home, &id) {
            // someone else finished it while this one waited
            Ok(Some(folder)) if engine.is_none() && !folder.built.runtime_moved() => folder,
            Err(error) => return Err(error),
            _ => self.build(resolved, engine)?,
        };
        Ok((folder, folder::in_use(&self.home, &id)?))
    }

    /// Takes the place of the folder that is there only once it is complete.
    pub fn build(&self, resolved: &Resolved, engine: Option<&str>) -> Result<Folder> {
        let tool = tool_of(resolved)?;
        let options = Options {
            engine: engine.map(str::to_string),
            allow_scripts: resolved.contents.scripts,
            ..Options::default()
        };
        folder::build(&self.home, &resolved.contents, |root| {
            adapter::prepare(&tool, resolved, &options, &self.rules, root)
        })
    }

    fn needs_rebuild(&self, folder: &Folder, resolved: &Resolved) -> Result<bool> {
        if !folder.built.runtime_moved() {
            return Ok(false);
        }
        let wanted = resolved.contents.runtime.as_ref();
        if let Some(wanted) = wanted.filter(|runtime| runtime.name == "node") {
            let now = super::npm::node_version()?;
            if now.split('.').next() != Some(&wanted.version) {
                return Err(Stop::new(
                    StopCode::Changed,
                    format!(
                        "you approved this tool for Node {}, and this computer now has Node {now}",
                        wanted.version
                    ),
                )
                .next(format!(
                    "gitx plan run {}",
                    shell_quote(&tool_of(resolved)?.at(&resolved.contents.version))
                ))
                .into());
            }
        }
        Ok(true)
    }

    /// Start a tool and take its exit code as our own.
    pub fn start(
        &self,
        resolved: &Resolved,
        args: &[String],
        engine: Option<&str>,
        judged: &Judged,
        report_file: Option<&PathBuf>,
        plan: Option<&str>,
    ) -> Result<()> {
        recall::check(&self.home, resolved)?;
        let (folder, in_use) = self.folder(resolved, engine)?;
        let mut command = folder.command(&resolved.command)?;
        command.args(args);
        if let Some(limits) = self.limits {
            command = sandbox::wrap(&command, &folder.path, limits)?;
        }
        report::step(format!("Starting {}", resolved.contents.tool));
        let Some(path) = report_file else {
            return replace_with(command, in_use, &resolved.command);
        };
        let started = std::time::Instant::now();
        let started_at = time::unix_now();
        let status = command.status();
        drop(in_use);
        let status = status.map_err(home::io(&folder.path, "starting the tool in"))?;
        let code = exit_code(status);
        let body = json!({
            "schema": "gitx.report/1",
            "ended_by": "tool",
            "code": code,
            "tool": resolved.contents.tool,
            "version": resolved.contents.version,
            "command": resolved.command,
            "tool_id": resolved.contents.id(),
            "plan": plan,
            "allowed_because": judged.reasons,
            "engine": folder.built.engine,
            "started_at": time::rfc3339(started_at),
            "took_ms": started.elapsed().as_millis() as u64,
        });
        home::write_json(path, &body)?;
        finish(code, &resolved.command)
    }
}

fn default_scope(action: Action) -> Scope {
    match action {
        Action::Run => Scope::Exact,
        // `gitx update` is itself a request, and still stops for risky changes
        Action::Install => Scope::SafeUpdates,
    }
}

/// A failure before the tool started also belongs in the report file.
pub fn reported(path: Option<&PathBuf>, result: Result<()>) -> Result<()> {
    if let (Some(path), Err(error)) = (path, &result)
        && !matches!(error, GitxError::ToolExit { .. })
    {
        let mut body = crate::contract::error_document(error);
        body["schema"] = json!("gitx.report/1");
        home::write_json(path, &body)?;
    }
    result
}

pub fn run(request: Request) -> Result<()> {
    let report = request.report.clone();
    reported(report.as_ref(), run_inner(request))
}

fn run_inner(request: Request) -> Result<()> {
    let mut session = Session::open()?;
    session.limits = request.options.limits;
    // a bare name means a tool you already have
    if let Ok(Parsed::Bare(name)) = parse(&request.tool)
        && installed::read(&session.home, &name)?.is_some()
    {
        return installed::start(&session, &name, &request.args, request.report.as_ref());
    }
    let tool = session.exact_tool(&request.tool, Action::Run)?;
    let engine = request.options.engine.clone();
    let plan = session.plan(Action::Run, &tool, request.args, None, request.options)?;
    let (judged, resolved) = session.permit(&plan, request.yes)?;
    session.start(
        &resolved,
        &plan.args,
        engine.as_deref(),
        &judged,
        request.report.as_ref(),
        Some(&plan.id),
    )
}

/// `gitx plan`: everything up to the question, and exit code 10 when a person
/// has to answer it.
pub fn show_plan(action: Action, request: Request) -> Result<i32> {
    let session = Session::open()?;
    let tool = session.exact_tool(&request.tool, action)?;
    let plan = session.plan(action, &tool, request.args, request.name, request.options)?;
    let judged = plan.judge(&session.home, &session.rules)?;
    let (code, next) = match judged.standing {
        Standing::Allowed => (
            0,
            format!(
                "Allowed: {}\nNext: gitx apply {}",
                judged.reasons.join(". "),
                plan.id
            ),
        ),
        Standing::NeedsApproval => (
            StopCode::NeedsApproval.exit_code(),
            format!(
                "Needs approval. Nothing ran.\nNext: gitx approve {}",
                plan.id
            ),
        ),
        Standing::Refused => (
            StopCode::Refused.exit_code(),
            format!("Refused: {}", judged.reasons.join(". ")),
        ),
    };
    let text = crate::contract::answer(&plan.document(&judged), || {
        format!("{}\nPlan {}\n{next}", ask::card(&plan, &judged), plan.id)
    })?;
    crate::display::write_stdout(&format!("{text}\n"))?;
    Ok(code)
}

pub(super) fn approved(id: &str, because: &str) -> Result<String> {
    let next = format!("gitx apply {id}");
    crate::contract::answer(
        &json!({"schema": "gitx.approval/1", "plan": id, "because": because, "next": [next]}),
        || format!("Allowed: {because}\nNext: {next}"),
    )
}

pub fn apply(id: &str, report: Option<PathBuf>) -> Result<Option<String>> {
    let result = apply_inner(id, report.as_ref());
    match result {
        Ok(text) => Ok(text),
        Err(error) => reported(report.as_ref(), Err(error)).map(|()| None),
    }
}

fn apply_inner(id: &str, report: Option<&PathBuf>) -> Result<Option<String>> {
    let mut session = Session::open()?;
    let plan = Plan::load(&session.home, id)?;
    session.limits = plan.sandbox;
    let judged = plan.judge(&session.home, &session.rules)?;
    match judged.standing {
        Standing::Allowed => {}
        Standing::NeedsApproval => return Err(ask::needs_approval(&plan, &judged)),
        Standing::Refused => return Err(session.refusal(&plan, &judged)),
    }
    if plan.action == Action::Install {
        return installed::finish_install(&session, &plan).map(Some);
    }
    session.start(
        &plan.resolved,
        &plan.args,
        plan.engine.as_deref(),
        &judged,
        report,
        Some(id),
    )?;
    Ok(None)
}

pub fn start(name: &str, args: &[String]) -> Result<()> {
    installed::start(&Session::open()?, name, args, None)
}
