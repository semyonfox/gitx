use clap::{Args, ValueEnum};

use crate::{
    error::{NodgetError, Result},
    install::legacy,
    npm::{self, PackageBackend, PackageRunRequest},
    report, tool,
};

#[derive(Debug, Args)]
pub(super) struct ExecCommand {
    /// Package to run, or a binary name when --package is supplied.
    target: Option<String>,

    /// Repeatable package to make available when the binary differs from the package name.
    #[arg(short = 'p', long = "package", value_name = "PACKAGE")]
    packages: Vec<String>,

    /// Explicit binary name; use with one or more --package options.
    #[arg(long, value_name = "BIN", conflicts_with = "target")]
    bin: Option<String>,

    /// Package manager backend used after Nodget preflight checks.
    #[arg(long, default_value = "auto")]
    backend: Backend,

    /// Arguments forwarded to the package binary after `--`.
    #[arg(last = true)]
    args: Vec<String>,

    /// Run it without asking. Needs `yes-flag` on in your rules.
    #[arg(short = 'y', long)]
    yes: bool,

    /// Run install lifecycle scripts. Without it they are skipped, and a
    /// package with its own is refused.
    #[arg(long)]
    allow_scripts: bool,

    /// Override deny-level findings in install lifecycle scripts.
    #[arg(long, requires = "allow_scripts")]
    allow_dangerous_scripts: bool,

    /// Resolve and show the preflight card without executing.
    #[arg(short = 'n', long)]
    preview: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Backend {
    Auto,
    Bun,
    Npm,
    Pnpm,
}

impl From<Backend> for PackageBackend {
    fn from(value: Backend) -> Self {
        match value {
            Backend::Auto => PackageBackend::Auto,
            Backend::Bun => PackageBackend::Bun,
            Backend::Npm => PackageBackend::Npm,
            Backend::Pnpm => PackageBackend::Pnpm,
        }
    }
}

impl ExecCommand {
    pub(super) fn execute(self) -> Result<()> {
        if self.bin.is_some() && self.packages.is_empty() {
            return Err(NodgetError::Message(
                "--bin requires at least one --package option".to_string(),
            ));
        }
        let target = self.target.or(self.bin).ok_or_else(|| {
            NodgetError::Message(
                "nodget exec requires a package target, or --bin together with --package"
                    .to_string(),
            )
        })?;
        let first = [&target].into_iter().filter(|_| self.packages.is_empty());
        for package in first.chain(&self.packages) {
            tool::forbid_npm(package)?;
        }
        let agreed = self.yes && tool::yes_counts()?;
        // a command installed by an older Nodget starts itself with exactly this
        let as_installed = self.yes
            && !agreed
            && self.packages.is_empty()
            && matches!(self.backend, Backend::Auto)
            && !self.allow_scripts
            && !self.allow_dangerous_scripts;
        let agreed_file = if as_installed {
            legacy::installed_file(&format!("npm:{target}"))?
        } else {
            None
        };
        report::step(format!("Preparing package command {target}"));
        npm::run_package(PackageRunRequest {
            target,
            packages: self.packages,
            args: self.args,
            backend: self.backend.into(),
            agreed,
            agreed_file,
            allow_scripts: self.allow_scripts,
            allow_dangerous_scripts: self.allow_dangerous_scripts,
            preview: self.preview,
        })
    }
}
