use crate::display::terminal_safe;

/// How much a preflight warning should weigh on the decision to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Severity {
    /// Worth knowing before running, such as a mutable ref.
    Caution,
    /// Gives the tool more reach, such as a shell entrypoint or a secret.
    Elevated,
    /// A deny-level finding the caller explicitly overrode.
    High,
    /// Refused unless overridden, such as a package that excludes this host.
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Warning {
    pub(crate) severity: Severity,
    pub(crate) text: String,
}

impl Warning {
    pub(crate) fn new(severity: Severity, text: impl Into<String>) -> Self {
        Self {
            severity,
            text: text.into(),
        }
    }

    pub(crate) fn caution(text: impl Into<String>) -> Self {
        Self::new(Severity::Caution, text)
    }

    pub(crate) fn elevated(text: impl Into<String>) -> Self {
        Self::new(Severity::Elevated, text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Risk {
    Low,
    Unknown,
    Medium,
    High,
}

impl Risk {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Unknown => "unknown",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Policy {
    Allow,
    Ask,
    Deny,
}

impl Policy {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

pub(crate) fn risk(warnings: &[Warning]) -> Risk {
    match warnings.iter().map(|warning| warning.severity).max() {
        None => Risk::Low,
        Some(Severity::Caution) => Risk::Unknown,
        Some(Severity::Elevated) => Risk::Medium,
        Some(Severity::High | Severity::Deny) => Risk::High,
    }
}

pub(crate) fn policy(warnings: &[Warning]) -> Policy {
    if warnings
        .iter()
        .any(|warning| warning.severity == Severity::Deny)
    {
        Policy::Deny
    } else if warnings.is_empty() {
        Policy::Allow
    } else {
        Policy::Ask
    }
}

/// Sort by text and drop repeats, so the same finding from two packages or
/// two sources is listed once.
pub(crate) fn normalize(warnings: &mut Vec<Warning>) {
    warnings.sort_by(|left, right| left.text.cmp(&right.text));
    warnings.dedup_by(|left, right| left.text == right.text);
}

/// The risk, policy and warning lines every preflight ends with: run, exec,
/// inspect, install and update.
pub(crate) fn render(warnings: &[Warning]) -> Vec<String> {
    let mut lines = vec![
        format!("Risk: {}", risk(warnings).as_str()),
        format!("Policy: {}", policy(warnings).as_str()),
    ];
    if warnings.is_empty() {
        lines.push("Warnings: none".to_string());
    } else {
        lines.push("Warnings:".to_string());
        lines.extend(
            warnings
                .iter()
                .map(|warning| format!("  - {}", terminal_safe(&warning.text))),
        );
    }
    lines
}

pub(crate) fn print(warnings: &[Warning]) {
    for line in render(warnings) {
        eprintln!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::{Policy, Risk, Severity, Warning, policy, risk};

    #[test]
    fn risk_and_policy_follow_the_strongest_warning() {
        let decide = |severities: &[Severity]| {
            let warnings: Vec<_> = severities
                .iter()
                .map(|severity| Warning::new(*severity, "finding"))
                .collect();
            (risk(&warnings), policy(&warnings))
        };

        assert_eq!(decide(&[]), (Risk::Low, Policy::Allow));
        assert_eq!(decide(&[Severity::Caution]), (Risk::Unknown, Policy::Ask));
        assert_eq!(
            decide(&[Severity::Caution, Severity::Elevated]),
            (Risk::Medium, Policy::Ask)
        );
        // an overridden deny finding stays high risk but only asks
        assert_eq!(decide(&[Severity::High]), (Risk::High, Policy::Ask));
        assert_eq!(
            decide(&[Severity::Caution, Severity::Deny]),
            (Risk::High, Policy::Deny)
        );
    }
}
