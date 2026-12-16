//! Dependency detection and remediation for `[[dependencies]]`.
//!
//! Before the install transaction starts, every declared dependency
//! is probed on the machine (registry, framework packages, files —
//! see `Platform::probe_dependency`). Satisfied dependencies pass
//! silently; a probe that cannot tell (`Unknown`) warns and never
//! blocks an unrelated install. A missing required dependency is
//! handled per its configured action: download and silently install
//! it (hash-verified first), stop with exit code 7 naming it, or
//! warn and continue.

use crate::config::{compare_versions, Dependency, DependencyAction};
use crate::error::{Error, Result};
use crate::hooks::LogCallback;
use crate::platform::Platform;

#[derive(Debug, Clone, PartialEq)]
pub enum DependencyStatus {
    /// Present and new enough; install proceeds silently.
    Satisfied,
    /// Missing or too old.
    Unsatisfied { reason: String },
    /// Cannot tell on this machine (custom dependency without a
    /// detection rule, non-Windows host, probe failure). The
    /// install proceeds with a warning log line.
    Unknown,
}

pub trait DependencyChecker {
    fn check(&self, dependency: &Dependency) -> DependencyStatus;
}

/// Checker that never blocks: everything is `Unknown`. Kept for
/// embedders that do their own dependency handling.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnknownDependencyChecker;

impl DependencyChecker for UnknownDependencyChecker {
    fn check(&self, _dependency: &Dependency) -> DependencyStatus {
        DependencyStatus::Unknown
    }
}

/// Real detection through the platform layer.
pub struct SystemDependencyChecker<'a> {
    pub platform: &'a dyn Platform,
}

impl DependencyChecker for SystemDependencyChecker<'_> {
    fn check(&self, dependency: &Dependency) -> DependencyStatus {
        self.platform.probe_dependency(dependency)
    }
}

/// Parse a version as found in the wild (`v14.40.33810.0`,
/// `2.7.2.0`, `131.0.2903.86`) into numeric parts, stopping at the
/// first non-numeric component.
pub fn parse_loose_version(text: &str) -> Option<Vec<u64>> {
    let text = text.trim().trim_start_matches(['v', 'V']);
    let mut parts = Vec::new();
    for part in text.split('.') {
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            break;
        }
        parts.push(digits.parse::<u64>().ok()?);
        if digits.len() != part.len() {
            break;
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

/// Is `found` at least `minimum`? Unparseable input is not.
pub fn version_at_least(found: &str, minimum: &str) -> bool {
    match (parse_loose_version(found), parse_loose_version(minimum)) {
        (Some(found), Some(minimum)) => {
            let len = found.len().max(minimum.len());
            for i in 0..len {
                let f = found.get(i).copied().unwrap_or(0);
                let m = minimum.get(i).copied().unwrap_or(0);
                if f != m {
                    return f > m;
                }
            }
            true
        }
        _ => {
            compare_versions(found, minimum) == Some(std::cmp::Ordering::Greater)
                || compare_versions(found, minimum) == Some(std::cmp::Ordering::Equal)
        }
    }
}

/// Split a silent-args string, honoring double quotes.
pub fn split_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for ch in text.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

/// Download (hash-verified) and silently run a dependency
/// installer. Exit code 0 or 3010 (restart required) counts as
/// success; anything else is a dependency error.
pub fn install_dependency(dependency: &Dependency, log: &mut LogCallback) -> Result<bool> {
    install_dependency_for_arch(dependency, "x64", log)
}

/// Like [`install_dependency`], selecting the architecture variant.
/// Returns true when the dependency installer asked for a restart.
pub fn install_dependency_for_arch(
    dependency: &Dependency,
    arch: &str,
    log: &mut LogCallback,
) -> Result<bool> {
    let (url, expected_sha, silent_args) = dependency.source_for_arch(arch);
    let url = url.ok_or_else(|| {
        Error::Dependency(format!(
            "'{}' has no download url configured",
            dependency.name
        ))
    })?;
    let expected = expected_sha.ok_or_else(|| {
        Error::Dependency(format!(
            "'{}' has no sha256 configured; refusing to run an unverified installer",
            dependency.name
        ))
    })?;
    let dir = std::env::temp_dir().join("DropKit").join(format!(
        "dependency-{}-{}",
        dependency.id,
        std::process::id()
    ));
    std::fs::create_dir_all(&dir)?;
    let file_name = crate::fetch::source_file_name(url, "dependency-setup.exe");
    let installer = dir.join(&file_name);
    log(&format!(
        "downloading dependency '{}' from {url}",
        dependency.name
    ));
    let result = (|| -> Result<bool> {
        crate::fetch::fetch_to_file(url, &installer).map_err(|e| {
            Error::Dependency(format!("downloading '{}' failed: {e}", dependency.name))
        })?;
        let data = std::fs::read(&installer)?;
        let actual = crate::package::sha256_hex(&data);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(Error::Dependency(format!(
                "'{}' installer sha256 mismatch: expected {expected}, got {actual}; not running it",
                dependency.name
            )));
        }
        log(&format!(
            "installing dependency '{}' ({file_name}, sha256 verified)",
            dependency.name
        ));
        let args = split_args(silent_args.unwrap_or(""));
        let lower = file_name.to_ascii_lowercase();
        let mut command = if lower.ends_with(".msi") {
            let mut cmd = std::process::Command::new("msiexec.exe");
            cmd.arg("/i").arg(&installer).args(&args);
            cmd
        } else if lower.ends_with(".bat") || lower.ends_with(".cmd") {
            #[cfg(windows)]
            {
                let mut cmd = std::process::Command::new("cmd.exe");
                cmd.arg("/C").arg(&installer).args(&args);
                cmd
            }
            #[cfg(not(windows))]
            {
                let mut cmd = std::process::Command::new("sh");
                cmd.arg(&installer).args(&args);
                cmd
            }
        } else {
            let mut cmd = std::process::Command::new(&installer);
            cmd.args(&args);
            cmd
        };
        let status = command.status().map_err(|e| {
            Error::Dependency(format!(
                "running '{}' installer failed: {e}",
                dependency.name
            ))
        })?;
        match status.code() {
            Some(0) => Ok(false),
            Some(3010) => Ok(true),
            other => Err(Error::Dependency(format!(
                "'{}' installer exited with {}",
                dependency.name,
                other
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "no exit code".into())
            ))),
        }
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Probe every dependency and apply the configured action for
/// missing ones. Runs before the install transaction; a failure
/// here leaves the machine untouched.
pub fn ensure_dependencies(
    dependencies: &[Dependency],
    checker: &dyn DependencyChecker,
    log: &mut LogCallback,
) -> Result<bool> {
    ensure_dependencies_scoped(
        dependencies,
        checker,
        crate::config::InstallScope::Machine,
        "x64",
        log,
    )
}

/// Scope/arch-aware dependency handling. Returns true when a
/// dependency installer reported restart-required (3010). In a
/// user-scope install, a missing `requires_admin` dependency with
/// action=install is reported (exit 7), never run unelevated.
pub fn ensure_dependencies_scoped(
    dependencies: &[Dependency],
    checker: &dyn DependencyChecker,
    scope: crate::config::InstallScope,
    arch: &str,
    log: &mut LogCallback,
) -> Result<bool> {
    let mut reboot_required = false;
    for dep in dependencies {
        match checker.check(dep) {
            DependencyStatus::Satisfied => {
                log(&format!("dependency '{}' satisfied", dep.name));
            }
            DependencyStatus::Unknown => {
                log(&format!(
                    "warning: could not detect dependency '{}'; continuing",
                    dep.name
                ));
            }
            DependencyStatus::Unsatisfied { reason } => {
                if !dep.required || dep.effective_action() == DependencyAction::Warn {
                    log(&format!(
                        "warning: dependency '{}' is not satisfied ({reason}); continuing",
                        dep.name
                    ));
                    continue;
                }
                match dep.effective_action() {
                    DependencyAction::Warn => unreachable!("handled above"),
                    DependencyAction::Prompt => {
                        return Err(Error::Dependency(format!(
                            "'{}' is not satisfied: {reason}. Install it and run setup again",
                            dep.name
                        )));
                    }
                    DependencyAction::Install => {
                        if scope == crate::config::InstallScope::User && dep.requires_admin {
                            return Err(Error::Dependency(format!(
                                "'{}' is not satisfied ({reason}) and needs administrator rights to install; install it separately or use a machine-scope install",
                                dep.name
                            )));
                        }
                        log(&format!(
                            "dependency '{}' is not satisfied ({reason}); installing it",
                            dep.name
                        ));
                        if install_dependency_for_arch(dep, arch, log)? {
                            reboot_required = true;
                            log(&format!("dependency '{}' requires a restart", dep.name));
                        }
                        match checker.check(dep) {
                            DependencyStatus::Satisfied => {
                                log(&format!("dependency '{}' satisfied", dep.name));
                            }
                            DependencyStatus::Unknown => {
                                log(&format!(
                                    "warning: dependency '{}' installer ran but detection is inconclusive; continuing",
                                    dep.name
                                ));
                            }
                            DependencyStatus::Unsatisfied { reason } => {
                                return Err(Error::Dependency(format!(
                                    "'{}' is still not satisfied after installing it: {reason}",
                                    dep.name
                                )));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(reboot_required)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DependencyKind, InstallerSpec};

    fn dep(extra: &str) -> Dependency {
        let spec = InstallerSpec::from_toml(&format!(
            r#"
[app]
name = "Hello"
version = "1.0.0"
id = "hello-app"
[[files]]
source = "a.txt"
[[dependencies]]
id = "webview2"
name = "WebView2"
{extra}
"#
        ))
        .unwrap();
        spec.dependencies.into_iter().next().unwrap()
    }

    struct Fixed(DependencyStatus);
    impl DependencyChecker for Fixed {
        fn check(&self, _dep: &Dependency) -> DependencyStatus {
            self.0.clone()
        }
    }

    #[test]
    fn unknown_checker_never_blocks() {
        let dep = dep("");
        assert_eq!(dep.effective_kind(), DependencyKind::Webview2);
        assert_eq!(
            UnknownDependencyChecker.check(&dep),
            DependencyStatus::Unknown
        );
        let mut log = |_: &str| {};
        ensure_dependencies(&[dep], &UnknownDependencyChecker, &mut log).unwrap();
    }

    #[test]
    fn version_and_args_helpers() {
        assert!(version_at_least("v14.40.33810.0", "14.40"));
        assert!(version_at_least("2.7.2.0", "2.7"));
        assert!(!version_at_least("1.8.5", "2.7"));
        assert!(version_at_least("10.0.1", "10.0"));
        assert!(!version_at_least("garbage", "1.0"));
        assert_eq!(
            split_args("/quiet \"a b\" /norestart"),
            vec!["/quiet", "a b", "/norestart"]
        );
        assert!(split_args("").is_empty());
    }

    #[test]
    fn prompt_warn_and_optional_actions() {
        let missing = Fixed(DependencyStatus::Unsatisfied {
            reason: "missing".into(),
        });
        let mut log = |_: &str| {};
        let err = ensure_dependencies(&[dep("")], &missing, &mut log).unwrap_err();
        assert_eq!(err.exit_code(), crate::error::ExitCode::DependencyUnmet);
        ensure_dependencies(&[dep("action = \"warn\"\n")], &missing, &mut log).unwrap();
        ensure_dependencies(&[dep("required = false\n")], &missing, &mut log).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn install_action_downloads_verifies_and_runs() {
        let dir = std::env::temp_dir().join(format!("dropkit-dep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("marker.txt");
        let script = dir.join("mock-setup.cmd");
        std::fs::write(&script, format!("echo done > {}\n", marker.display())).unwrap();
        let sha = crate::package::sha256_hex(&std::fs::read(&script).unwrap());
        let make = |sha: &str| {
            dep(&format!(
                "kind = \"custom\"\naction = \"install\"\nurl = \"{}\"\nsha256 = \"{sha}\"\nfile_path = \"{}\"\n",
                script.display(),
                marker.display()
            ))
        };
        struct MarkerChecker(std::path::PathBuf);
        impl DependencyChecker for MarkerChecker {
            fn check(&self, _dep: &Dependency) -> DependencyStatus {
                if self.0.exists() {
                    DependencyStatus::Satisfied
                } else {
                    DependencyStatus::Unsatisfied {
                        reason: "marker missing".into(),
                    }
                }
            }
        }
        let mut log = |_: &str| {};
        // Bad hash: installer must not run.
        let bad = "0".repeat(64);
        assert!(
            ensure_dependencies(&[make(&bad)], &MarkerChecker(marker.clone()), &mut log).is_err()
        );
        assert!(!marker.exists());
        // Good hash: runs, recheck passes.
        ensure_dependencies(&[make(&sha)], &MarkerChecker(marker.clone()), &mut log).unwrap();
        assert!(marker.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
