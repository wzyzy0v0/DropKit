//! Dependency detection interface (reserved).
//!
//! `[[dependencies]]` in the config is schema-only so far. This trait
//! fixes how detection will plug in: the install flow already asks a
//! checker about every declared dependency before touching the disk.
//! The default checker answers `Unknown`, which logs a warning and
//! never blocks the install — exactly the Phase 1/2 behaviour.

use crate::config::Dependency;

#[derive(Debug, Clone, PartialEq)]
pub enum DependencyStatus {
    /// Present and new enough; install proceeds silently.
    Satisfied,
    /// Missing/outdated. The install aborts before touching the disk
    /// with exit code 7 (dependency unmet).
    Unsatisfied { reason: String },
    /// Cannot tell on this machine / not implemented yet. The install
    /// proceeds with a warning log line.
    Unknown,
}

pub trait DependencyChecker {
    fn check(&self, dependency: &Dependency) -> DependencyStatus;
}

/// Default checker: everything is `Unknown`, nothing is blocked.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnknownDependencyChecker;

impl DependencyChecker for UnknownDependencyChecker {
    fn check(&self, _dependency: &Dependency) -> DependencyStatus {
        DependencyStatus::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_checker_never_blocks() {
        let dep = Dependency {
            id: "webview2".into(),
            name: "WebView2".into(),
            url: None,
            silent_args: None,
            sha256: None,
        };
        assert_eq!(
            UnknownDependencyChecker.check(&dep),
            DependencyStatus::Unknown
        );
    }
}
