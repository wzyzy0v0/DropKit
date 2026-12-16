//! Repair and verify: compare the installed state against disk
//! and system integration, report drift, and restore from the
//! package payload. Verify is read-only and never elevates.

use std::path::{Path, PathBuf};

use crate::audit::DriftItem;
use crate::config::{compare_versions, InstallerSpec};
use crate::error::{Error, Result};
use crate::hooks::{LogCallback, ProgressCallback};
use crate::install::{install_with_progress, InstallOptions};
use crate::journal::InstalledState;
use crate::package::Package;
use crate::platform::Platform;

fn drift(kind: &str, target: String) -> DriftItem {
    DriftItem {
        kind: kind.to_string(),
        target,
        repaired: false,
    }
}

/// Read-only drift detection against `state.json` accounting.
pub fn verify_install(
    install_dir: &Path,
    platform: &dyn Platform,
) -> Result<(InstalledState, Vec<DriftItem>)> {
    let state = InstalledState::load(install_dir).ok_or_else(|| {
        Error::InvalidArgs(format!(
            "no DropKit install found at {} (missing .dropkit/state.json)",
            install_dir.display()
        ))
    })?;
    let mut items = Vec::new();
    if crate::install::pending_journal_header(install_dir).is_some() {
        items.push(drift(
            "pending_journal",
            "interrupted transaction awaiting recovery (/recover)".to_string(),
        ));
    }
    for file in &state.files {
        if file == "uninstall.exe" {
            continue;
        }
        let target = install_dir.join(file.replace('/', std::path::MAIN_SEPARATOR_STR));
        if !target.exists() {
            items.push(drift("file_missing", file.clone()));
            continue;
        }
        if let Some(expected) = state.file_hashes.get(file) {
            if let Ok(data) = std::fs::read(&target) {
                if !crate::package::sha256_hex(&data).eq_ignore_ascii_case(expected) {
                    items.push(drift("file_corrupt", file.clone()));
                }
            }
        }
    }
    for shortcut in &state.shortcuts {
        if !shortcut.exists() {
            items.push(drift(
                "shortcut_missing",
                shortcut.to_string_lossy().into_owned(),
            ));
        }
    }
    for record in &state.integration.environment {
        let current = platform.env_get(record.scope, &record.name);
        let present = match record.action.as_str() {
            "set" => current.as_ref().map(|v| v.value.as_str()) == Some(record.segment.as_str()),
            _ => current
                .as_ref()
                .map(|v| {
                    v.value
                        .split(';')
                        .any(|part| part.eq_ignore_ascii_case(&record.segment))
                })
                .unwrap_or(false),
        };
        if record.added && !present {
            items.push(drift("env_missing", record.name.clone()));
        }
    }
    for record in &state.integration.services {
        match platform.service_query(&record.name) {
            None => items.push(drift("service_missing", record.name.clone())),
            Some(snapshot) => {
                if snapshot.account != record.account {
                    items.push(drift(
                        "service_missing",
                        format!("{} (account drift)", record.name),
                    ));
                }
            }
        }
    }
    for record in &state.integration.firewall_rules {
        if platform.firewall_query(&record.registered_name).is_none() {
            items.push(drift("firewall_missing", record.declared_name.clone()));
        }
    }
    for recorded in &state.registry_keys {
        let (scope, key) = if let Some(rest) = recorded.strip_prefix("HKCU\\") {
            (crate::config::InstallScope::User, rest)
        } else if let Some(rest) = recorded.strip_prefix("HKLM\\") {
            (crate::config::InstallScope::Machine, rest)
        } else {
            (crate::config::InstallScope::Machine, recorded.as_str())
        };
        // Only checkable where the platform can read values back;
        // the uninstall key carries DisplayName.
        if key.contains("CurrentVersion\\Uninstall\\")
            && platform
                .get_registry_value_scoped(scope, key, "DisplayName")
                .is_none()
            && cfg!(windows)
        {
            items.push(drift("registry_missing", recorded.clone()));
        }
    }
    Ok((state, items))
}

pub struct RepairOutcome {
    pub drift: Vec<DriftItem>,
    pub state_rebuilt: bool,
    pub previous_version: String,
}

/// Repair from the calling package's payload. Equal version
/// repairs, newer upgrades, older is refused without
/// `/allow-downgrade`. A corrupt state file degrades to a full
/// same-version reinstall and is reported as `state_rebuilt`.
#[allow(clippy::too_many_arguments)]
pub fn repair_install(
    package: &mut Package,
    install_dir: &Path,
    platform: &dyn Platform,
    options: &InstallOptions,
    log: &mut LogCallback,
    progress: &mut ProgressCallback,
) -> Result<RepairOutcome> {
    let spec: InstallerSpec = package.manifest.spec.clone();
    let state_path = InstalledState::state_dir(install_dir).join("state.json");
    let state = InstalledState::load(install_dir);
    let state_rebuilt = state.is_none() && state_path.exists();
    if state.is_none() && !state_rebuilt {
        return Err(Error::InvalidArgs(format!(
            "no DropKit install found at {}; install first, then repair",
            install_dir.display()
        )));
    }
    let previous_version = state
        .as_ref()
        .map(|s| s.version.clone())
        .unwrap_or_default();
    if let Some(state) = &state {
        if state.app_id != spec.app.id {
            return Err(Error::InvalidArgs(format!(
                "installed app at {} is '{}', this package is '{}'",
                install_dir.display(),
                state.app_id,
                spec.app.id
            )));
        }
        if compare_versions(&spec.app.version, &state.version) == Some(std::cmp::Ordering::Less)
            && !options.allow_downgrade
        {
            return Err(Error::Downgrade {
                installed: state.version.clone(),
                offered: spec.app.version.clone(),
            });
        }
        if compare_versions(&spec.app.version, &state.version) == Some(std::cmp::Ordering::Greater)
        {
            log(&format!(
                "repair payload {} is newer than installed {}; upgrading",
                spec.app.version, state.version
            ));
        }
    }
    // Dependency drift is reported, never downloaded during repair.
    let checker = crate::dependencies::SystemDependencyChecker { platform };
    for dep in &spec.dependencies {
        if let crate::dependencies::DependencyStatus::Unsatisfied { reason } =
            crate::dependencies::DependencyChecker::check(&checker, dep)
        {
            if dep.required {
                return Err(Error::Dependency(format!(
                    "'{}' is not satisfied: {reason}. Repair does not download dependencies; run the full installer",
                    dep.name
                )));
            }
        }
    }

    let mut drift_items = if state_rebuilt {
        log("state.json is unreadable; rebuilding by full reinstall");
        Vec::new()
    } else {
        verify_install(install_dir, platform)?.1
    };

    // Back up files that will be replaced, inside .dropkit, until
    // the repair commits (the install journal covers rollback).
    let backup_dir = InstalledState::state_dir(install_dir)
        .join("repair-backup")
        .join(crate::protocol::random_hex(6));
    for item in &drift_items {
        if item.kind == "file_corrupt" {
            let source = install_dir.join(item.target.replace('/', std::path::MAIN_SEPARATOR_STR));
            let dest = backup_dir.join(item.target.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::copy(&source, &dest);
        }
    }

    let mut repair_options = options.clone();
    repair_options.dir_override = Some(install_dir.to_path_buf());
    repair_options.repair = true;
    if repair_options.scope.is_none() {
        repair_options.scope = state.as_ref().map(|s| s.scope);
    }
    if repair_options.components.is_none() {
        repair_options.components = state.as_ref().map(|s| s.components.clone());
    }
    if repair_options.answers.is_none() {
        repair_options.answers = state.as_ref().map(|s| s.answers.clone());
    }
    let result = install_with_progress(package, platform, &repair_options, log, progress);
    match result {
        Ok(_) => {
            let _ = std::fs::remove_dir_all(
                InstalledState::state_dir(install_dir).join("repair-backup"),
            );
            // Re-verify: whatever still drifts was not repairable.
            let remaining = verify_install(install_dir, platform)
                .map(|(_, items)| items)
                .unwrap_or_default();
            for item in drift_items.iter_mut() {
                item.repaired = !remaining
                    .iter()
                    .any(|r| r.kind == item.kind && r.target == item.target);
            }
            for item in remaining {
                if !drift_items
                    .iter()
                    .any(|d| d.kind == item.kind && d.target == item.target)
                {
                    drift_items.push(item);
                }
            }
            if drift_items.iter().any(|d| !d.repaired) {
                return Err(Error::Drift(format!(
                    "{} item(s) could not be repaired",
                    drift_items.iter().filter(|d| !d.repaired).count()
                )));
            }
            Ok(RepairOutcome {
                drift: drift_items,
                state_rebuilt,
                previous_version,
            })
        }
        Err(e) => Err(e),
    }
}

/// Locate an install for repair/verify: explicit dir, the folder
/// this exe lives in, or the registered/default location.
pub fn locate_install(
    spec: &InstallerSpec,
    platform: &dyn Platform,
    dir_override: Option<&Path>,
    self_exe: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = dir_override {
        return dir.to_path_buf();
    }
    if let Some(exe) = self_exe {
        if exe.file_stem().map(|s| s == "uninstall").unwrap_or(false) {
            if let Some(parent) = exe.parent() {
                return parent.to_path_buf();
            }
        }
    }
    crate::install::resolve_install_dir(spec, platform, None)
}
