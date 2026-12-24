mod adapter;
mod ask;
mod cargo;
mod changes;
mod child;
mod clean;
mod decisions;
mod engine;
mod files;
mod flow;
mod folder;
mod git;
mod golang;
pub(crate) mod home;
mod installed;
pub(crate) mod logins;
pub mod manage;
mod model;
mod newcomers;
pub(crate) mod npm;
mod osv;
mod plan;
pub(crate) mod project;
mod pypi;
pub(crate) mod recall;
mod release;
mod rules;
pub(crate) mod sandbox;
mod seen;
pub(crate) mod skill;
pub(crate) mod source;
mod spec;
pub(crate) mod system;
pub(crate) mod waiting;
mod wheel;

pub use adapter::Options;
pub(crate) use adapter::shared_cache;
pub use ask::ROUTINE;
pub(crate) use ask::{at_terminal, page_is_open};
pub use clean::prune;
pub(crate) use files::{Hasher, digest_from_sri, sri_from_digest};
pub use flow::{Request, apply, run, show_plan, start};
pub use installed::{UpdateRequest, find as find_installed, install, list, remove, undo, update};
pub use logins::use_registry;
pub(crate) use model::{count, digest_of, one_line, size};
pub use plan::Action;
pub use recall::refresh as refresh_recall;
pub use rules::Answer;
pub(crate) use rules::Rules;
pub use waiting::approve;
pub use waiting::look;

/// `name` as an npm tool, when it could be one.
pub(crate) fn npm_name(name: &str) -> crate::error::Result<spec::ToolRef> {
    match spec::parse(&format!("npm:{name}"))? {
        spec::Parsed::Tool(tool) => Ok(tool),
        _ => crate::contract::stop(crate::contract::StopCode::NotFound, "not an npm name"),
    }
}

/// `gitx exec` hands over to a package manager, so your rules are asked here.
pub(crate) fn forbid_npm(package: &str) -> crate::error::Result<()> {
    let package = package.strip_prefix("npm:").unwrap_or(package);
    let tool =
        npm_name(package).unwrap_or_else(|_| spec::ToolRef::new(spec::Origin::Npm, package, None));
    let rules = Rules::load()?;
    if let Some((_, source)) = rules.bound_source(&tool)? {
        return Err(crate::contract::Stop::new(
            crate::contract::StopCode::Refused,
            format!(
                "{} only comes from {}, and `gitx exec` cannot ask there. `gitx run` can, with the same arguments",
                tool.id(),
                source.url
            ),
        )
        .next(format!(
            "gitx run {}",
            crate::display::shell_quote(&tool.to_string())
        ))
        .into());
    }
    rules.forbid(&tool)
}

pub(crate) fn yes_counts() -> crate::error::Result<bool> {
    Rules::load().map(|rules| rules.yes_flag())
}
