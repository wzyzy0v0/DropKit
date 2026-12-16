//! Journaled install / upgrade / uninstall.
//!
//! Every mutation records its undo step in the journal before it happens.
//! Any failure replays the journal in reverse, so the machine is left
//! either fully installed or exactly as it was — never half installed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::audit::{append_audit, AuditContext};
use crate::config::{
    compare_versions, condition_matches_on, AnswerValue, CustomPageKind, HookPhase, InstallScope,
    InstallerSpec, ScopePolicy,
};
use crate::dependencies::{ensure_dependencies_scoped, DependencyChecker, SystemDependencyChecker};
use crate::error::{Error, Result};
use crate::hooks::{HookContext, InstallHook, LogCallback, NoopHook, ProgressCallback};
use crate::integration::{
    apply_integration, remove_integration, run_config_hooks, stop_services, IntegrationContext,
};
use crate::journal::{InstalledState, Journal, JournalHeader, Undo};
use crate::package::Package;
use crate::platform::{Platform, UninstallInfo, UserRegistryCleanup};

#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    pub dir_override: Option<PathBuf>,
    pub components: Option<Vec<String>>,
    pub allow_downgrade: bool,
    /// Path of the running setup exe, copied in as uninstall.exe.
    pub self_exe: Option<PathBuf>,
    /// Test hook: fail after N journaled steps to exercise rollback.
    pub fail_after_steps: Option<usize>,
    /// Wizard shortcut choices. `None` (silent installs) follows the
    /// config as written; `Some(false)` skips that location's shortcuts.
    pub desktop_shortcut: Option<bool>,
    pub start_menu_shortcut: Option<bool>,
    /// Custom-page answers from the wizard. `None` (silent
    /// installs) uses the page defaults from the config.
    pub answers: Option<std::collections::BTreeMap<String, AnswerValue>>,
    /// Explicit scope (`/scope=` or wizard choice). None resolves
    /// from the package policy and existing installs.
    pub scope: Option<InstallScope>,
    /// True for wizard installs (both-scopes-exist is then a choice,
    /// not an error).
    pub interactive: bool,
    pub language: Option<String>,
    pub system_language: Option<String>,
    pub disable_hooks: bool,
    pub force_adopt_services: Vec<String>,
    pub service_accounts: std::collections::BTreeMap<String, String>,
    pub service_passwords: std::collections::BTreeMap<String, String>,
    pub audit_dir: Option<PathBuf>,
    /// Repair runs pre/post_repair hooks instead of install hooks.
    pub repair: bool,
    /// Set when a dependency/service asked for a restart.
    pub reboot_required: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub warnings: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl InstallOptions {
    pub fn warn(&self, message: String) {
        if let Ok(mut warnings) = self.warnings.lock() {
            warnings.push(message);
        }
    }
    pub fn set_reboot_required(&self) {
        self.reboot_required
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One progress update for wizard front ends. `percent` is monotonic
/// 0-100; `stage` is a stable machine-readable tag (`prepare`, `files`,
/// `registry`, `shortcuts`, `finish`), `message` is human-readable.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub percent: u8,
    pub stage: String,
    pub message: String,
}

/// An existing install of this app found on the machine.
#[derive(Debug, Clone, PartialEq)]
pub struct ExistingInstall {
    pub dir: PathBuf,
    pub version: String,
    pub scope: InstallScope,
}

/// Locate existing installs in both scopes: each scope's uninstall
/// registration first, then its default directory. A candidate only
/// counts when its `.dropkit/state.json` names this app id.
pub fn detect_existing_installs(
    spec: &InstallerSpec,
    platform: &dyn Platform,
) -> Vec<ExistingInstall> {
    let mut out: Vec<ExistingInstall> = Vec::new();
    for scope in [InstallScope::Machine, InstallScope::User] {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(dir) = platform.registered_install_location_scoped(&spec.app.id, scope) {
            candidates.push(dir);
        }
        let default_dir = default_install_dir_for_scope(spec, platform, scope);
        if !candidates.contains(&default_dir) {
            candidates.push(default_dir);
        }
        for dir in candidates {
            if out.iter().any(|e| e.dir == dir) {
                continue;
            }
            if let Some(state) = InstalledState::load(&dir) {
                if state.app_id == spec.app.id {
                    out.push(ExistingInstall {
                        dir,
                        version: state.version,
                        scope: state.scope,
                    });
                    break;
                }
            }
        }
    }
    out
}

pub fn detect_existing_install(
    spec: &InstallerSpec,
    platform: &dyn Platform,
) -> Option<ExistingInstall> {
    let installs = detect_existing_installs(spec, platform);
    let preferred = spec.app.default_scope.unwrap_or(InstallScope::User);
    installs
        .iter()
        .find(|e| e.scope == preferred)
        .cloned()
        .or_else(|| installs.into_iter().next())
}

/// Resolve the scope for one run. Explicit `/scope=` must fit the
/// package policy; one existing install is upgraded in its scope;
/// two existing installs need an explicit choice in silent mode.
pub fn resolve_scope(
    spec: &InstallerSpec,
    requested: Option<InstallScope>,
    existing: &[ExistingInstall],
    interactive: bool,
) -> Result<InstallScope> {
    let policy = spec.app.scope;
    if let Some(scope) = requested {
        let allowed = match policy {
            ScopePolicy::Machine => scope == InstallScope::Machine,
            ScopePolicy::User => scope == InstallScope::User,
            ScopePolicy::Both => true,
        };
        if !allowed {
            return Err(Error::InvalidArgs(format!(
                "/scope={} is not allowed by this package (scope policy: {:?})",
                scope.as_str(),
                policy
            )));
        }
        return Ok(scope);
    }
    match existing.len() {
        1 => {
            let scope = existing[0].scope;
            let allowed = match policy {
                ScopePolicy::Machine => scope == InstallScope::Machine,
                ScopePolicy::User => scope == InstallScope::User,
                ScopePolicy::Both => true,
            };
            // A policy change does not migrate the existing install;
            // the new policy's scope installs alongside it.
            if allowed {
                return Ok(scope);
            }
        }
        n if n > 1 && !interactive => {
            return Err(Error::InvalidArgs(
                "both machine and user installs exist; pass /scope=user or /scope=machine".into(),
            ));
        }
        _ => {}
    }
    Ok(match policy {
        ScopePolicy::Machine => InstallScope::Machine,
        ScopePolicy::User => InstallScope::User,
        ScopePolicy::Both => spec.app.default_scope.unwrap_or(InstallScope::User),
    })
}

/// The configured default install directory for one scope.
pub fn default_install_dir_for_scope(
    spec: &InstallerSpec,
    platform: &dyn Platform,
    scope: InstallScope,
) -> PathBuf {
    let template = match scope {
        InstallScope::Machine => spec
            .app
            .install_dir
            .clone()
            .unwrap_or_else(|| format!("{{ProgramFiles}}\\{}", spec.app.name)),
        InstallScope::User => spec
            .app
            .user_install_dir
            .clone()
            .unwrap_or_else(|| format!("{{LocalAppData}}\\Programs\\{}", spec.app.name)),
    };
    let replaced = template
        .replace(
            "{ProgramFiles}",
            &platform.program_files_dir().to_string_lossy(),
        )
        .replace(
            "{LocalAppData}",
            &platform.local_app_data_dir().to_string_lossy(),
        )
        .replace("{AppData}", &platform.app_data_dir().to_string_lossy());
    PathBuf::from(replaced.replace('\\', std::path::MAIN_SEPARATOR_STR))
}

/// The configured default install directory, ignoring any
/// existing install (the package's default scope).
pub fn default_install_dir(spec: &InstallerSpec, platform: &dyn Platform) -> PathBuf {
    let scope = match spec.app.scope {
        ScopePolicy::User => InstallScope::User,
        ScopePolicy::Both => spec.app.default_scope.unwrap_or(InstallScope::User),
        ScopePolicy::Machine => InstallScope::Machine,
    };
    default_install_dir_for_scope(spec, platform, scope)
}

/// Where an install goes: explicit override first, then the
/// existing install's directory (upgrades stay where the old
/// version lives), then the configured default.
pub fn resolve_install_dir(
    spec: &InstallerSpec,
    platform: &dyn Platform,
    dir_override: Option<&Path>,
) -> PathBuf {
    resolve_install_dir_for_scope(spec, platform, dir_override, None)
}

pub fn resolve_install_dir_for_scope(
    spec: &InstallerSpec,
    platform: &dyn Platform,
    dir_override: Option<&Path>,
    scope: Option<InstallScope>,
) -> PathBuf {
    if let Some(dir) = dir_override {
        return dir.to_path_buf();
    }
    let installs = detect_existing_installs(spec, platform);
    if let Some(scope) = scope {
        if let Some(existing) = installs.iter().find(|e| e.scope == scope) {
            return existing.dir.clone();
        }
        return default_install_dir_for_scope(spec, platform, scope);
    }
    if let Some(existing) = detect_existing_install(spec, platform) {
        return existing.dir;
    }
    default_install_dir(spec, platform)
}

fn selected_components(
    spec: &InstallerSpec,
    requested: &Option<Vec<String>>,
    answers: &std::collections::BTreeMap<String, AnswerValue>,
    native_arch: &str,
) -> Result<HashSet<String>> {
    let known: HashSet<&str> = spec.components.iter().map(|c| c.id.as_str()).collect();
    let mut selected: HashSet<String> = match requested {
        Some(list) => {
            for id in list {
                if !known.contains(id.as_str()) {
                    return Err(Error::InvalidArgs(format!(
                        "unknown component '{id}' (known: {})",
                        spec.components
                            .iter()
                            .map(|c| c.id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
            }
            list.iter().cloned().collect()
        }
        None => spec.default_components().into_iter().collect(),
    };
    // Custom-page options linked to a component are authoritative
    // for it: any selected linked option selects the component,
    // none selected deselects it (required components stay, and a
    // depends_on from another selected component can still pull
    // it back in below).
    for page in &spec.ui.pages {
        let selected_options: Vec<&str> = match (page.kind, answers.get(&page.id)) {
            (CustomPageKind::Checkbox, Some(AnswerValue::Choices(choices))) => {
                choices.iter().map(|c| c.as_str()).collect()
            }
            (CustomPageKind::Radio, Some(AnswerValue::Text(choice))) if !choice.is_empty() => {
                vec![choice.as_str()]
            }
            _ => continue,
        };
        let mut linked: Vec<&str> = Vec::new();
        for option in &page.options {
            if let Some(component) = &option.component {
                if !linked.contains(&component.as_str()) {
                    linked.push(component.as_str());
                }
            }
        }
        for component in linked {
            let wanted = page.options.iter().any(|o| {
                o.component.as_deref() == Some(component)
                    && selected_options.contains(&o.id.as_str())
            });
            if wanted {
                selected.insert(component.to_string());
            } else {
                selected.remove(component);
            }
        }
    }
    for c in &spec.components {
        if c.required {
            selected.insert(c.id.clone());
        }
    }
    // depends_on: selecting a component selects its dependencies too.
    let mut expanded: Vec<String> = selected.iter().cloned().collect();
    spec.expand_dependencies(&mut expanded);
    selected = expanded.into_iter().collect();
    // condition: a component that does not match this machine
    // (arch/os) is not installed even if selected or required.
    selected.retain(|id| {
        spec.components
            .iter()
            .find(|c| &c.id == id)
            .map(|c| match &c.condition {
                Some(condition) => {
                    condition_matches_on(condition, std::env::consts::OS, native_arch)
                }
                None => true,
            })
            .unwrap_or(false)
    });
    Ok(selected)
}

pub(crate) struct Txn<'a> {
    pub(crate) journal: Journal,
    pub(crate) platform: &'a dyn Platform,
    steps: usize,
    fail_after_steps: Option<usize>,
}

impl<'a> Txn<'a> {
    pub(crate) fn new(journal: Journal, platform: &'a dyn Platform) -> Self {
        Txn {
            journal,
            platform,
            steps: 0,
            fail_after_steps: None,
        }
    }

    pub(crate) fn step(&mut self) -> Result<()> {
        self.steps += 1;
        // Test hook (CI interruption-recovery cases): die abruptly
        // mid-transaction, exactly like a kill / crash / power loss,
        // leaving the journal behind for the next run to recover.
        // Never set in production.
        if let Ok(n) = std::env::var("DROPKIT_TEST_CRASH_AFTER_STEPS") {
            if n.parse::<usize>() == Ok(self.steps) {
                std::process::exit(101);
            }
        }
        if self.fail_after_steps == Some(self.steps) {
            return Err(Error::Install(format!(
                "injected failure after {} steps (test hook)",
                self.steps
            )));
        }
        Ok(())
    }

    pub(crate) fn ensure_dir(&mut self, dir: &Path) -> Result<()> {
        if dir.exists() {
            return Ok(());
        }
        // Record each directory we are about to create, deepest last so
        // reverse replay removes children before parents.
        let mut missing = Vec::new();
        let mut cur = Some(dir);
        while let Some(p) = cur {
            if p.exists() {
                break;
            }
            missing.push(p.to_path_buf());
            cur = p.parent();
        }
        for p in missing.iter().rev() {
            self.journal.record(Undo::RemovePath { path: p.clone() })?;
        }
        std::fs::create_dir_all(dir)?;
        self.step()
    }

    /// Journal-aware file write: existing files are backed up first.
    pub(crate) fn write_file(&mut self, target: &Path, data: &[u8]) -> Result<()> {
        if let Some(parent) = target.parent() {
            self.ensure_dir(parent)?;
        }
        if target.exists() {
            let backup = self.journal.next_backup();
            std::fs::copy(target, &backup)?;
            self.journal.record(Undo::RestoreBackup {
                backup,
                target: target.to_path_buf(),
            })?;
        } else {
            self.journal.record(Undo::RemovePath {
                path: target.to_path_buf(),
            })?;
        }
        std::fs::write(target, data)?;
        self.step()
    }

    pub(crate) fn remove_file(&mut self, target: &Path) -> Result<()> {
        if !target.exists() {
            return Ok(());
        }
        let backup = self.journal.next_backup();
        std::fs::copy(target, &backup)?;
        self.journal.record(Undo::RestoreBackup {
            backup,
            target: target.to_path_buf(),
        })?;
        std::fs::remove_file(target)?;
        self.step()
    }

    fn set_registry(
        &mut self,
        scope: InstallScope,
        key: &str,
        name: &str,
        value: &str,
        created_keys: &mut Vec<String>,
    ) -> Result<()> {
        let recorded = format!("{}\\{key}", scope.hive());
        if !created_keys.iter().any(|k| k == &recorded) {
            self.journal.record(Undo::DeleteRegistryKey {
                key: key.to_string(),
                hive: scope.hive().to_string(),
            })?;
            created_keys.push(recorded);
        }
        self.platform
            .set_registry_value_scoped(scope, key, name, value)?;
        self.step()
    }

    pub(crate) fn rollback(self) {
        replay_undo(&self.journal.entries, self.platform);
        // Journal + backups live inside the install dir; clean them up so a
        // rolled-back fresh install leaves nothing behind. On upgrade the
        // restored state.json must survive, so only remove journal files.
        let journal = self.journal;
        journal.commit();
    }
}

/// Replay journal undo steps in reverse. Shared by in-process
/// rollback and by interruption recovery in a later process; every
/// step is idempotent, so a recovery that is itself interrupted can
/// simply be replayed again by the next run.
pub(crate) fn replay_undo(entries: &[Undo], platform: &dyn Platform) {
    for undo in entries.iter().rev() {
        match undo {
            Undo::RemovePath { path } => {
                if path.is_dir() {
                    let _ = std::fs::remove_dir(path);
                } else {
                    let _ = std::fs::remove_file(path);
                }
            }
            Undo::RestoreBackup { backup, target } => {
                if let Some(parent) = target.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::copy(backup, target);
            }
            Undo::DeleteRegistryKey { key, hive } => {
                let scope = if hive == "HKCU" {
                    InstallScope::User
                } else {
                    InstallScope::Machine
                };
                let _ = platform.delete_registry_key_scoped(scope, key);
            }
            Undo::DeleteRegistryValue { key, name, hive } => {
                let scope = if hive == "HKCU" {
                    InstallScope::User
                } else {
                    InstallScope::Machine
                };
                let _ = platform.delete_registry_value_scoped(scope, key, name);
            }
            Undo::RestoreRegistryValue {
                hive,
                key,
                name,
                previous,
                expand,
            } => {
                let scope = if hive == "HKCU" {
                    InstallScope::User
                } else {
                    InstallScope::Machine
                };
                match previous {
                    Some(value) => {
                        let _ =
                            platform.set_registry_typed_scoped(scope, key, name, value, *expand);
                    }
                    None => {
                        let _ = platform.delete_registry_value_scoped(scope, key, name);
                    }
                }
            }
            Undo::RestoreEnvironment {
                scope,
                name,
                previous,
                expand,
            } => {
                let value = previous.as_ref().map(|v| crate::platform::EnvValue {
                    value: v.clone(),
                    expand: *expand,
                });
                let _ = platform.env_set(*scope, name, value.as_ref());
            }
            Undo::DeleteService { name } => {
                let _ = platform.service_delete(name, 30_000);
            }
            Undo::RestoreService { snapshot } => {
                let _ = platform.service_update(snapshot, None);
                if snapshot.running {
                    let _ = platform.service_start(&snapshot.name);
                }
            }
            Undo::DeleteFirewallRule { registered_name } => {
                let _ = platform.firewall_delete(registered_name);
            }
            Undo::RestoreFirewallRule { snapshot } => {
                let _ = platform.firewall_create(snapshot);
            }
        }
    }
}

/// Outcome of replaying an interrupted transaction's journal.
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveryReport {
    /// Operation that was interrupted (`install`/`repair`/`update`,
    /// empty for pre-1.0 journals).
    pub operation: String,
    pub from_version: String,
    pub to_version: String,
    pub entries_replayed: usize,
    /// Version restored on disk; `None` when a fresh install was
    /// rolled back to nothing.
    pub restored_version: Option<String>,
    /// True when the rolled-back fresh install's directory is gone.
    pub removed_install: bool,
}

/// Header of a pending (interrupted) transaction in `install_dir`,
/// when one exists. An unreadable journal still counts as pending
/// (default header) so callers elevate / error instead of ignoring it.
pub fn pending_journal_header(install_dir: &Path) -> Option<JournalHeader> {
    match Journal::load_pending(install_dir) {
        Ok(Some(journal)) => Some(journal.header),
        Ok(None) => None,
        Err(_) => Some(JournalHeader::default()),
    }
}

/// Recover an interrupted install / repair / update in
/// `install_dir`: replay the leftover journal in reverse so the
/// machine returns to the pre-transaction state (previous version
/// fully restored, or a fresh install removed entirely), then clear
/// the journal. Returns `Ok(None)` when nothing was pending.
///
/// Every operation that mutates an install (install, update,
/// uninstall, repair) runs this first, so a kill / crash / power
/// loss mid-transaction is healed by the next run; `/recover` calls
/// it explicitly. Recovery itself is idempotent: if it is
/// interrupted too, the journal is still there and the next run
/// replays it again.
pub fn recover_pending(
    install_dir: &Path,
    platform: &dyn Platform,
    log: &mut LogCallback,
) -> Result<Option<RecoveryReport>> {
    let Some(journal) = Journal::load_pending(install_dir)? else {
        return Ok(None);
    };
    let state = InstalledState::load(install_dir);
    let app_id = if !journal.header.app_id.is_empty() {
        journal.header.app_id.clone()
    } else {
        state
            .as_ref()
            .map(|s| s.app_id.clone())
            .unwrap_or_else(|| "dropkit".to_string())
    };
    let scope = journal
        .header
        .scope
        .or_else(|| state.as_ref().map(|s| s.scope))
        .unwrap_or_default();
    let _lock = platform
        .acquire_operation_lock(&app_id, scope)
        .ok_or_else(|| {
            Error::Install(format!(
                "another operation is running for {app_id} ({}); cannot recover yet",
                scope.as_str()
            ))
        })?;
    // Re-read under the lock: the holder we waited for may have
    // finished (and cleared) the transaction meanwhile.
    let Some(journal) = Journal::load_pending(install_dir)? else {
        return Ok(None);
    };
    let header = journal.header.clone();
    let entries = journal.entries.len();
    log(&format!(
        "recovering interrupted {} ({} -> {}): replaying {entries} journal step(s) in {}",
        if header.operation.is_empty() {
            "operation"
        } else {
            &header.operation
        },
        if header.from_version.is_empty() {
            "not installed"
        } else {
            &header.from_version
        },
        header.to_version,
        install_dir.display()
    ));
    replay_undo(&journal.entries, platform);
    let state_dir = InstalledState::state_dir(install_dir);
    let _ = std::fs::remove_dir_all(state_dir.join("update-staging"));
    journal.commit();
    let restored = InstalledState::load(install_dir);
    let mut removed_install = false;
    match &restored {
        Some(state) => {
            // Journal replay may have deleted the uninstall
            // registration (it is journaled as a key deletion);
            // restore it at the rolled-back version.
            let uninstaller = install_dir.join("uninstall.exe");
            let info = UninstallInfo {
                app_id: state.app_id.clone(),
                display_name: state.name.clone(),
                display_version: state.version.clone(),
                publisher: state.publisher.clone(),
                install_location: install_dir.to_path_buf(),
                uninstall_command: format!("\"{}\" /uninstall", uninstaller.display()),
                quiet_uninstall_command: format!(
                    "\"{}\" /uninstall /silent",
                    uninstaller.display()
                ),
                estimated_size_kb: 0,
                display_icon: None,
                scope: state.scope,
                url: String::new(),
            };
            if let Err(e) = platform.register_uninstall(&info) {
                log(&format!(
                    "warning: recovery could not restore the uninstall registration: {e}"
                ));
            }
        }
        None => {
            // Fresh install rolled back to nothing: drop the state
            // directory, and the install directory itself when the
            // transaction created it and it is empty again (user
            // files placed there meanwhile keep it alive).
            let _ = std::fs::remove_dir_all(&state_dir);
            if header.install_dir_created || header.journal_schema == 0 {
                let _ = std::fs::remove_dir(install_dir);
            }
            removed_install = !install_dir.exists();
        }
    }
    let report = RecoveryReport {
        operation: header.operation.clone(),
        from_version: header.from_version.clone(),
        to_version: header.to_version.clone(),
        entries_replayed: entries,
        restored_version: restored.as_ref().map(|s| s.version.clone()),
        removed_install,
    };
    let audit_ctx = AuditContext::new(
        &app_id,
        restored
            .as_ref()
            .map(|s| s.version.as_str())
            .unwrap_or(&header.from_version),
        "recover",
        scope,
    );
    let _ = append_audit(
        &platform.audit_dir(scope),
        &audit_ctx,
        "recovery_completed",
        serde_json::json!({
            "install_dir": install_dir.to_string_lossy(),
            "interrupted_operation": header.operation,
            "from_version": header.from_version,
            "to_version": header.to_version,
            "entries_replayed": entries,
            "restored_version": report.restored_version,
            "removed_install": removed_install,
        }),
    );
    log(&match &report.restored_version {
        Some(version) => format!("recovery complete: restored version {version}"),
        None => "recovery complete: interrupted fresh install removed".to_string(),
    });
    Ok(Some(report))
}

pub fn install(
    package: &mut Package,
    platform: &dyn Platform,
    options: &InstallOptions,
    log: &mut LogCallback,
) -> Result<InstalledState> {
    install_with_progress(package, platform, options, log, &mut |_| {})
}

/// Like [`install`], additionally reporting wizard progress. The worker
/// process forwards these over the pipe; silent installs use [`install`]
/// and see no behaviour change.
pub fn install_with_progress(
    package: &mut Package,
    platform: &dyn Platform,
    options: &InstallOptions,
    log: &mut LogCallback,
    progress: &mut ProgressCallback,
) -> Result<InstalledState> {
    install_with_hooks(
        package,
        platform,
        options,
        log,
        progress,
        &NoopHook,
        &SystemDependencyChecker { platform },
    )
}

/// Full install entry point with the reserved extension points wired:
/// an [`InstallHook`] for custom actions and a [`DependencyChecker`]
/// for `[[dependencies]]` detection. [`install`] uses real
/// platform detection ([`SystemDependencyChecker`]); embedders may
/// pass [`UnknownDependencyChecker`] to opt out.
pub fn install_with_hooks(
    package: &mut Package,
    platform: &dyn Platform,
    options: &InstallOptions,
    log: &mut LogCallback,
    progress: &mut ProgressCallback,
    hook: &dyn InstallHook,
    dependency_checker: &dyn DependencyChecker,
) -> Result<InstalledState> {
    let spec = package.manifest.spec.clone();
    // Interruption recovery: replay a leftover journal in the
    // directory this operation will touch — never in other installs
    // of the same app. With an explicit target that is known up
    // front; otherwise resolve scope/dir first, recover there, and
    // re-resolve once if recovery removed a fresh install (the
    // scope/dir derived from its uncommitted state no longer apply).
    if let Some(dir) = &options.dir_override {
        recover_pending(dir, platform, log)?;
    }
    let mut existing_installs = detect_existing_installs(&spec, platform);
    let mut scope = resolve_scope(
        &spec,
        options.scope,
        &existing_installs,
        options.interactive,
    )?;
    let mut install_dir = resolve_install_dir_for_scope(
        &spec,
        platform,
        options.dir_override.as_deref(),
        Some(scope),
    );
    if options.dir_override.is_none() {
        if let Some(report) = recover_pending(&install_dir, platform, log)? {
            if report.restored_version.is_none() {
                existing_installs = detect_existing_installs(&spec, platform);
                scope = resolve_scope(
                    &spec,
                    options.scope,
                    &existing_installs,
                    options.interactive,
                )?;
                install_dir = resolve_install_dir_for_scope(&spec, platform, None, Some(scope));
            }
        }
    }
    // A user-scope install must not target a system directory.
    if scope == InstallScope::User && !platform.is_admin() {
        let pf = platform.program_files_dir();
        if install_dir.starts_with(&pf) {
            return Err(Error::InvalidArgs(format!(
                "user-scope install cannot target the system directory {}",
                install_dir.display()
            )));
        }
    }
    if scope == InstallScope::User && platform.is_admin() {
        log(&format!(
            "warning: user-scope install is running elevated; it will install for {} into {}",
            crate::audit::actor_name(),
            install_dir.display()
        ));
        options.warn("user-scope install ran elevated".into());
    }
    for other in existing_installs.iter().filter(|e| e.scope != scope) {
        log(&format!(
            "warning: a {}-scope install of {} {} exists at {}; this {}-scope install is separate and the other copy is kept",
            other.scope.as_str(),
            spec.app.name,
            other.version,
            other.dir.display(),
            scope.as_str()
        ));
    }
    let answers = spec.resolve_answers(options.answers.as_ref())?;
    let selected = selected_components(
        &spec,
        &options.components,
        &answers,
        &platform.native_arch(),
    )?;

    let existing = InstalledState::load(&install_dir).filter(|state| state.app_id == spec.app.id);
    if let Some(old) = &existing {
        if old.scope != scope {
            return Err(Error::InvalidArgs(format!(
                "{} already contains a {}-scope install; choose another directory or /scope={}",
                install_dir.display(),
                old.scope.as_str(),
                old.scope.as_str()
            )));
        }
        if !options.allow_downgrade
            && compare_versions(&spec.app.version, &old.version) == Some(std::cmp::Ordering::Less)
        {
            return Err(Error::Downgrade {
                installed: old.version.clone(),
                offered: spec.app.version.clone(),
            });
        }
        log(&format!(
            "existing install detected: {} {} at {}; upgrading to {}",
            spec.app.name,
            old.version,
            install_dir.display(),
            spec.app.version
        ));
    }
    if (!spec.associations.is_empty() || !spec.protocols.is_empty()) && spec.app.main_exe.is_none()
    {
        return Err(Error::Config(vec![
            "app.main_exe is required when associations or protocols are declared".into(),
        ]));
    }
    let _lock = platform
        .acquire_operation_lock(&spec.app.id, scope)
        .ok_or_else(|| {
            Error::Install(format!(
                "another operation is running for {} ({})",
                spec.app.id,
                scope.as_str()
            ))
        })?;
    let language = crate::i18n::select_language(
        options.language.as_deref(),
        existing
            .as_ref()
            .map(|s| s.language.as_str())
            .filter(|s| !s.is_empty()),
        options.system_language.as_deref(),
        spec.ui.default_language.as_deref(),
        &spec
            .ui
            .languages
            .iter()
            .cloned()
            .chain(spec.strings.keys().cloned())
            .chain(package.manifest.locales.keys().cloned())
            .collect::<Vec<_>>(),
    );
    let audit_dir = options
        .audit_dir
        .clone()
        .unwrap_or_else(|| platform.audit_dir(scope));
    let mut audit_ctx = AuditContext::new(
        &spec.app.id,
        &spec.app.version,
        if options.repair { "repair" } else { "install" },
        scope,
    );
    audit_ctx.language = language.clone();
    audit_ctx.hash_chain = spec.app.audit_hash_chain;
    audit_ctx.silent = !options.interactive;
    let audit_event = |event: &str, extra: serde_json::Value| -> Result<()> {
        match append_audit(&audit_dir, &audit_ctx, event, extra) {
            Ok(()) => Ok(()),
            Err(e) if spec.app.audit_required => Err(Error::Install(format!(
                "audit log is required but cannot be written: {e}"
            ))),
            Err(_) => Ok(()),
        }
    };
    audit_event(
        if options.repair {
            "repair_started"
        } else {
            "install_started"
        },
        serde_json::json!({"install_dir": install_dir.to_string_lossy(), "previous_version": existing.as_ref().map(|s| s.version.clone())}),
    )?;

    let dependency_reboot = ensure_dependencies_scoped(
        &spec.dependencies,
        dependency_checker,
        scope,
        &platform.native_arch(),
        log,
    )
    .inspect_err(|_| {
        let _ = audit_event("dependency_missing", serde_json::json!({}));
    })?;
    if dependency_reboot {
        options.set_reboot_required();
        let _ = audit_event(
            "dependency_installed",
            serde_json::json!({"reboot_required": true}),
        );
    }

    let hook_ctx = HookContext {
        app_id: spec.app.id.clone(),
        app_name: spec.app.name.clone(),
        version: spec.app.version.clone(),
        install_dir: install_dir.clone(),
    };
    // Pre-install hook: before the journal exists, nothing touched yet.
    hook.pre_install(&hook_ctx)?;

    let state_dir = InstalledState::state_dir(&install_dir);
    let fresh_install = existing.is_none();
    // The state dir itself is created before the journal exists; if this is a
    // fresh install and we roll back, remove it (and the install dir if we
    // created it and it ends up empty).
    let install_dir_existed = install_dir.exists();
    let journal = Journal::create_with_header(
        &state_dir,
        JournalHeader {
            operation: if options.repair { "repair" } else { "install" }.to_string(),
            app_id: spec.app.id.clone(),
            scope: Some(scope),
            from_version: existing
                .as_ref()
                .map(|s| s.version.clone())
                .unwrap_or_default(),
            to_version: spec.app.version.clone(),
            install_dir_created: !install_dir_existed,
            ..Default::default()
        },
    )?;
    let mut txn = Txn {
        journal,
        platform,
        steps: 0,
        fail_after_steps: options.fail_after_steps,
    };

    progress(&Progress {
        percent: 2,
        stage: "prepare".into(),
        message: format!("installing {} {}", spec.app.name, spec.app.version),
    });
    let previous_integration = existing
        .as_ref()
        .map(|s| s.integration.clone())
        .unwrap_or_default();
    let integration_ctx = IntegrationContext {
        spec: &spec,
        install_dir: &install_dir,
        scope,
        selected: &selected,
        answers: &answers,
        language: &language,
        previous_version: existing.as_ref().map(|s| s.version.as_str()).unwrap_or(""),
        disable_hooks: options.disable_hooks,
        force_adopt_services: &options.force_adopt_services,
        service_accounts: &options.service_accounts,
        service_passwords: &options.service_passwords,
        audit_dir: Some(audit_dir.clone()),
        audit: Some(audit_ctx.clone()),
    };
    let result = install_inner(
        package,
        &spec,
        &install_dir,
        &selected,
        &answers,
        existing.as_ref(),
        options,
        &integration_ctx,
        &previous_integration,
        &language,
        &mut txn,
        log,
        progress,
    );

    match result {
        Ok(state) => {
            txn.journal.commit();
            progress(&Progress {
                percent: 100,
                stage: "finish".into(),
                message: format!("installed {} {}", spec.app.name, spec.app.version),
            });
            log(&format!(
                "installed {} {} to {}",
                spec.app.name,
                spec.app.version,
                install_dir.display()
            ));
            let _ = audit_event(
                if options.repair {
                    "repair_completed"
                } else {
                    "install_completed"
                },
                serde_json::json!({"exit_code": 0, "install_dir": install_dir.to_string_lossy(), "previous_version": existing.as_ref().map(|s| s.version.clone())}),
            );
            // Post-install hook: transaction already committed; an
            // error here is reported but does not roll back.
            hook.post_install(&hook_ctx)?;
            Ok(state)
        }
        Err(e) => {
            log(&format!("install failed, rolling back: {e}"));
            let _ = audit_event("rollback_started", serde_json::json!({}));
            txn.rollback();
            let _ = audit_event("rollback_completed", serde_json::json!({}));
            if fresh_install {
                let _ = std::fs::remove_dir_all(&state_dir);
                if !install_dir_existed {
                    let _ = std::fs::remove_dir(&install_dir);
                }
            }
            let _ = audit_event(
                if options.repair {
                    "repair_failed"
                } else {
                    "install_failed"
                },
                serde_json::json!({"exit_code": e.exit_code() as i32}),
            );
            Err(match e {
                Error::Install(_)
                | Error::Hook { .. }
                | Error::Integration(_)
                | Error::Downgrade { .. }
                | Error::Dependency(_)
                | Error::Payload(_) => e,
                other => Error::Install(other.to_string()),
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn install_inner(
    package: &mut Package,
    spec: &InstallerSpec,
    install_dir: &Path,
    selected: &HashSet<String>,
    answers: &std::collections::BTreeMap<String, AnswerValue>,
    existing: Option<&InstalledState>,
    options: &InstallOptions,
    integration_ctx: &IntegrationContext,
    previous_integration: &crate::journal::IntegrationState,
    language: &str,
    txn: &mut Txn,
    log: &mut LogCallback,
    progress: &mut ProgressCallback,
) -> Result<InstalledState> {
    txn.ensure_dir(install_dir)?;
    let scope = integration_ctx.scope;
    let mut registry_records = previous_integration.registry_values.clone();
    // Configured pre-install/pre-repair hooks (registry actions only;
    // run hooks are rejected there at pack time).
    run_config_hooks(
        integration_ctx,
        txn.platform,
        if options.repair {
            HookPhase::PreRepair
        } else {
            HookPhase::PreInstall
        },
        Some(txn),
        &mut registry_records,
        log,
    )?;
    // Stop services before replacing their binaries.
    let _running_services = stop_services(integration_ctx, txn.platform, previous_integration, log);

    // Back up the previous state file so a failed upgrade restores it.
    let state_path = InstalledState::state_dir(install_dir).join("state.json");
    if state_path.exists() {
        let backup = txn.journal.next_backup();
        std::fs::copy(&state_path, &backup)?;
        txn.journal.record(Undo::RestoreBackup {
            backup,
            target: state_path.clone(),
        })?;
    } else {
        txn.journal.record(Undo::RemovePath { path: state_path })?;
    }

    let mut installed_files: Vec<String> = Vec::new();
    let mut file_hashes: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let mut total_size: u64 = 0;
    let entries: Vec<_> = package
        .manifest
        .files
        .iter()
        .filter(|f| match &f.component {
            None => true,
            Some(c) => selected.contains(c),
        })
        .cloned()
        .collect();
    // File copying owns 5-85% of the bar, weighted by bytes so one big
    // file does not look stuck at the same percent as ten small ones.
    let entries_total: u64 = entries.iter().map(|e| e.size).sum();
    let mut entries_done: u64 = 0;
    for entry in &entries {
        let data = package.read_file(entry)?; // hash-verified
        let target = install_dir.join(entry.path.replace('/', std::path::MAIN_SEPARATOR_STR));
        txn.write_file(&target, &data)?;
        total_size += entry.size;
        entries_done += entry.size;
        installed_files.push(entry.path.clone());
        file_hashes.insert(entry.path.clone(), entry.sha256.clone());
        log(&format!("installed {}", entry.path));
        let percent = match (entries_done * 80).checked_div(entries_total) {
            Some(done) => 5 + done as u8,
            None => 85,
        };
        progress(&Progress {
            percent,
            stage: "files".into(),
            message: format!("installed {}", entry.path),
        });
    }

    // Upgrade: remove files the old version had that the new one does not.
    if let Some(old) = existing {
        let new_set: HashSet<&str> = installed_files.iter().map(|s| s.as_str()).collect();
        for old_file in &old.files {
            if !new_set.contains(old_file.as_str()) && old_file != "uninstall.exe" {
                let target = install_dir.join(old_file.replace('/', std::path::MAIN_SEPARATOR_STR));
                txn.remove_file(&target)?;
                log(&format!("removed obsolete {old_file}"));
            }
        }
    }

    // Uninstaller: the uninstaller stub variant (uninstall-badge
    // file icon) plus this package's payload tail when the
    // package carries one, otherwise a plain copy of the setup
    // exe itself. The assembled uninstall.exe is not
    // Authenticode-signed even when setup is (it is assembled at
    // install time); the plain-copy path keeps the signature.
    if let Some(self_exe) = &options.self_exe {
        let uninstaller = install_dir.join("uninstall.exe");
        if self_exe != &uninstaller {
            let data = match package.manifest.uninstaller_stub.clone() {
                Some(entry) => {
                    let stub = package.read_file(&entry)?;
                    let tail = package.payload_tail(self_exe)?;
                    let mut assembled = stub;
                    assembled.extend_from_slice(&tail);
                    assembled
                }
                None => std::fs::read(self_exe)?,
            };
            txn.write_file(&uninstaller, &data)?;
        }
        if !installed_files.iter().any(|f| f == "uninstall.exe") {
            installed_files.push("uninstall.exe".to_string());
        }
    }

    // Application icon file for the uninstall DisplayIcon entry.
    // It lives in .dropkit so uninstall/keep-user-data cleanup
    // removes it with the rest of the state.
    let mut display_icon = None;
    if let Some(icon) = package.manifest.icon.clone() {
        let data = package.read_file(&icon.file)?; // hash-verified
        let rel = format!(".dropkit/{}", icon.file.path);
        let target = install_dir.join(".dropkit").join(&icon.file.path);
        txn.write_file(&target, &data)?;
        file_hashes.insert(rel.clone(), icon.file.sha256.clone());
        if !installed_files.contains(&rel) {
            installed_files.push(rel);
        }
        display_icon = Some(if icon.is_ico() {
            format!("{},0", target.display())
        } else {
            target.display().to_string()
        });
    }
    // Custom-page answers, next to state.json (which carries the
    // same map) for tools that only want the answers.
    if !spec.ui.pages.is_empty() {
        let json = serde_json::to_vec_pretty(answers)
            .map_err(|e| Error::Install(format!("answers serialize: {e}")))?;
        let target = InstalledState::state_dir(install_dir).join("answers.json");
        txn.write_file(&target, &json)?;
        let rel = ".dropkit/answers.json".to_string();
        if !installed_files.contains(&rel) {
            installed_files.push(rel);
        }
    }

    progress(&Progress {
        percent: 88,
        stage: "registry".into(),
        message: "registering file associations and protocols".into(),
    });
    let mut registry_keys: Vec<String> = Vec::new();
    let main_exe_path = spec
        .app
        .main_exe
        .as_ref()
        .map(|e| install_dir.join(e.replace('/', std::path::MAIN_SEPARATOR_STR)));

    for assoc in &spec.associations {
        let ext_key = format!(r"Software\Classes\{}", assoc.extension);
        txn.set_registry(scope, &ext_key, "", &assoc.prog_id, &mut registry_keys)?;
        let prog_key = format!(r"Software\Classes\{}", assoc.prog_id);
        txn.set_registry(
            scope,
            &prog_key,
            "",
            assoc.description.resolve(language),
            &mut registry_keys,
        )?;
        if let Some(exe) = &main_exe_path {
            let cmd_key = format!(r"{prog_key}\shell\open\command");
            txn.set_registry(
                scope,
                &cmd_key,
                "",
                &format!("\"{}\" \"%1\"", exe.display()),
                &mut registry_keys,
            )?;
        }
    }
    for proto in &spec.protocols {
        let key = format!(r"Software\Classes\{}", proto.scheme);
        txn.set_registry(
            scope,
            &key,
            "",
            &format!("URL:{} Protocol", proto.description.resolve(language)),
            &mut registry_keys,
        )?;
        txn.set_registry(scope, &key, "URL Protocol", "", &mut registry_keys)?;
        if let Some(exe) = &main_exe_path {
            let cmd_key = format!(r"{key}\shell\open\command");
            txn.set_registry(
                scope,
                &cmd_key,
                "",
                &format!("\"{}\" \"%1\"", exe.display()),
                &mut registry_keys,
            )?;
        }
    }

    progress(&Progress {
        percent: 94,
        stage: "shortcuts".into(),
        message: "creating shortcuts".into(),
    });
    let mut shortcuts: Vec<PathBuf> = Vec::new();
    for shortcut in &spec.shortcuts {
        if let Some(component) = &shortcut.component {
            if !selected.contains(component) {
                continue;
            }
        }
        if let Some(condition) = &shortcut.condition {
            if !condition_matches_on(condition, std::env::consts::OS, &txn.platform.native_arch()) {
                continue;
            }
        }
        // Wizard choices: Some(false) skips that location; silent
        // installs pass None and get exactly what the config declares.
        let wanted = match shortcut.location {
            crate::config::ShortcutLocation::Desktop => options.desktop_shortcut,
            crate::config::ShortcutLocation::StartMenu => options.start_menu_shortcut,
        };
        if wanted == Some(false) {
            continue;
        }
        let target = install_dir.join(shortcut.target.replace('/', std::path::MAIN_SEPARATOR_STR));
        // Record removal before creation; on upgrade this also covers
        // overwriting the previous shortcut at the same path.
        // The exact path is only known after creation on some platforms, so
        // create first into a temp record then journal the real path before
        // any later step can fail. Shortcut creation itself is idempotent.
        let path = txn.platform.create_shortcut_scoped(
            scope,
            shortcut.name.resolve(language),
            &target,
            shortcut.args.as_deref(),
            shortcut.location,
        )?;
        txn.journal
            .record(Undo::RemovePath { path: path.clone() })?;
        shortcuts.push(path);
        txn.step()?;
    }

    let mut autostart_name = None;
    if let Some(auto) = &spec.autostart {
        if auto.enabled {
            let target = install_dir.join(auto.target.replace('/', std::path::MAIN_SEPARATOR_STR));
            let command = match &auto.args {
                Some(a) => format!("\"{}\" {}", target.display(), a),
                None => format!("\"{}\"", target.display()),
            };
            txn.journal.record(Undo::DeleteRegistryValue {
                key: r"Software\Microsoft\Windows\CurrentVersion\Run".to_string(),
                name: auto.name.clone(),
                hive: scope.hive().to_string(),
            })?;
            txn.platform
                .set_autostart_scoped(scope, &auto.name, &command)?;
            autostart_name = Some(auto.name.clone());
            txn.step()?;
        }
    }

    progress(&Progress {
        percent: 96,
        stage: "integration".into(),
        message: "applying system integration".into(),
    });
    let mut integration = apply_integration(integration_ctx, txn, previous_integration, log)?;
    // Post-install/post-repair hooks run inside the transaction: a
    // failing initialization rolls the whole install back.
    run_config_hooks(
        integration_ctx,
        txn.platform,
        if options.repair {
            HookPhase::PostRepair
        } else {
            HookPhase::PostInstall
        },
        Some(txn),
        &mut registry_records,
        log,
    )?;
    integration.registry_values = registry_records;

    let uninstaller = install_dir.join("uninstall.exe");
    let info = UninstallInfo {
        app_id: spec.app.id.clone(),
        display_name: spec.app.name.clone(),
        display_version: spec.app.version.clone(),
        publisher: spec.app.publisher.clone(),
        install_location: install_dir.to_path_buf(),
        uninstall_command: format!("\"{}\" /uninstall", uninstaller.display()),
        quiet_uninstall_command: format!("\"{}\" /uninstall /silent", uninstaller.display()),
        estimated_size_kb: total_size / 1024,
        display_icon,
        scope,
        url: spec.app.url.clone().unwrap_or_default(),
    };
    let uninstall_key = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
        spec.app.id
    );
    txn.journal.record(Undo::DeleteRegistryKey {
        key: uninstall_key,
        hive: scope.hive().to_string(),
    })?;
    let key = txn.platform.register_uninstall(&info)?;
    if !registry_keys.contains(&key) {
        registry_keys.push(key);
    }
    txn.step()?;

    let state = InstalledState {
        app_id: spec.app.id.clone(),
        name: spec.app.name.clone(),
        version: spec.app.version.clone(),
        publisher: spec.app.publisher.clone(),
        install_dir: install_dir.to_path_buf(),
        files: installed_files,
        file_hashes,
        shortcuts,
        registry_keys,
        autostart_name,
        components: selected.iter().cloned().collect(),
        answers: answers.clone(),
        state_schema: 2,
        scope,
        arch: if spec.app.arch == crate::config::AppArch::Any {
            txn.platform.native_arch()
        } else {
            spec.app.arch.as_str().to_string()
        },
        owner_sid: if scope == InstallScope::User {
            txn.platform.current_user_sid().unwrap_or_default()
        } else {
            String::new()
        },
        language: language.to_string(),
        install_id: existing
            .map(|s| s.install_id.clone())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| crate::protocol::random_hex(16)),
        channel: existing.map(|s| s.channel.clone()).unwrap_or_default(),
        feed_sequence: existing.map(|s| s.feed_sequence).unwrap_or(0),
        feed_sha256: existing.map(|s| s.feed_sha256.clone()).unwrap_or_default(),
        integration,
    };
    state.save()?;
    Ok(state)
}

#[derive(Debug, Clone, Default)]
pub struct UninstallOptions {
    pub keep_user_data: bool,
    /// Package spec when available (configured hooks, audit policy).
    pub spec: Option<InstallerSpec>,
    pub disable_hooks: bool,
    pub language: Option<String>,
    pub audit_dir: Option<PathBuf>,
    pub reboot_required: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub fn uninstall(install_dir: &Path, platform: &dyn Platform, log: &mut LogCallback) -> Result<()> {
    uninstall_with_hooks(install_dir, platform, log, &NoopHook)
}

pub fn uninstall_with_options(
    install_dir: &Path,
    platform: &dyn Platform,
    options: &UninstallOptions,
    log: &mut LogCallback,
    progress: &mut ProgressCallback,
) -> Result<()> {
    uninstall_inner(install_dir, platform, log, &NoopHook, progress, options)
}

/// Like [`uninstall`], with [`InstallHook`] call points around the
/// removal (see the trait docs for error semantics).
pub fn uninstall_with_hooks(
    install_dir: &Path,
    platform: &dyn Platform,
    log: &mut LogCallback,
    hook: &dyn InstallHook,
) -> Result<()> {
    uninstall_inner(
        install_dir,
        platform,
        log,
        hook,
        &mut |_| {},
        &UninstallOptions::default(),
    )
}

/// Uninstall with progress events for the GUI wizard.
/// `keep_user_data` leaves files in the install folder that DropKit
/// did not install (user data) in place; only installed files,
/// shortcuts, registry entries and the uninstaller itself go.
pub fn uninstall_with_progress(
    install_dir: &Path,
    platform: &dyn Platform,
    log: &mut LogCallback,
    progress: &mut ProgressCallback,
    keep_user_data: bool,
) -> Result<()> {
    uninstall_inner(
        install_dir,
        platform,
        log,
        &NoopHook,
        progress,
        &UninstallOptions {
            keep_user_data,
            ..Default::default()
        },
    )
}

fn uninstall_inner(
    install_dir: &Path,
    platform: &dyn Platform,
    log: &mut LogCallback,
    hook: &dyn InstallHook,
    progress: &mut ProgressCallback,
    options: &UninstallOptions,
) -> Result<()> {
    let keep_user_data = options.keep_user_data;
    // An interrupted install/update is rolled back first; if that
    // removed a fresh install entirely, there is nothing to uninstall.
    if let Some(report) = recover_pending(install_dir, platform, log)? {
        if report.restored_version.is_none() {
            log("interrupted install was rolled back; nothing left to uninstall");
            return Ok(());
        }
    }
    let state = InstalledState::load(install_dir).ok_or_else(|| {
        Error::InvalidArgs(format!(
            "no DropKit install found at {} (missing .dropkit/state.json)",
            install_dir.display()
        ))
    })?;
    let scope = state.scope;
    if scope == InstallScope::User
        && !state.owner_sid.is_empty()
        && platform
            .current_user_sid()
            .map(|sid| sid != state.owner_sid)
            .unwrap_or(false)
    {
        return Err(Error::InvalidArgs(
            "this is a user-scope install owned by another user; run the uninstaller as that user"
                .into(),
        ));
    }
    let _lock = platform
        .acquire_operation_lock(&state.app_id, scope)
        .ok_or_else(|| {
            Error::Install(format!(
                "another operation is running for {} ({})",
                state.app_id,
                scope.as_str()
            ))
        })?;
    let audit_dir = options
        .audit_dir
        .clone()
        .unwrap_or_else(|| platform.audit_dir(scope));
    let mut audit_ctx = AuditContext::new(&state.app_id, &state.version, "uninstall", scope);
    audit_ctx.language = if state.language.is_empty() {
        options.language.clone().unwrap_or_default()
    } else {
        state.language.clone()
    };
    audit_ctx.hash_chain = options
        .spec
        .as_ref()
        .map(|s| s.app.audit_hash_chain)
        .unwrap_or(false);
    let _ = append_audit(
        &audit_dir,
        &audit_ctx,
        "uninstall_started",
        serde_json::json!({"install_dir": install_dir.to_string_lossy()}),
    );
    let hook_ctx = HookContext {
        app_id: state.app_id.clone(),
        app_name: state.name.clone(),
        version: state.version.clone(),
        install_dir: install_dir.to_path_buf(),
    };
    hook.pre_uninstall(&hook_ctx)?;
    // Configured pre-uninstall hooks (files are still present).
    let selected: HashSet<String> = state.components.iter().cloned().collect();
    let empty_accounts = std::collections::BTreeMap::new();
    let empty_passwords = std::collections::BTreeMap::new();
    let no_adopt: Vec<String> = Vec::new();
    let integration_ctx = options.spec.as_ref().map(|spec| IntegrationContext {
        spec,
        install_dir,
        scope,
        selected: &selected,
        answers: &state.answers,
        language: &audit_ctx.language,
        previous_version: &state.version,
        disable_hooks: options.disable_hooks,
        force_adopt_services: &no_adopt,
        service_accounts: &empty_accounts,
        service_passwords: &empty_passwords,
        audit_dir: Some(audit_dir.clone()),
        audit: Some(audit_ctx.clone()),
    });
    if let Some(ctx) = &integration_ctx {
        let mut records = state.integration.registry_values.clone();
        run_config_hooks(
            ctx,
            platform,
            HookPhase::PreUninstall,
            None,
            &mut records,
            log,
        )?;
    }
    let mut emit = |percent: u8, stage: &str, message: String| {
        progress(&Progress {
            percent,
            stage: stage.to_string(),
            message,
        });
    };
    emit(5, "shortcuts", "removing shortcuts".into());

    let mut failures: Vec<String> = Vec::new();
    for shortcut in &state.shortcuts {
        if let Err(e) = std::fs::remove_file(shortcut) {
            if shortcut.exists() {
                failures.push(format!("shortcut {}: {e}", shortcut.display()));
            }
        }
    }
    if let Some(name) = &state.autostart_name {
        if let Err(e) = platform.delete_autostart_scoped(scope, name) {
            failures.push(format!("autostart {name}: {e}"));
        }
    }
    // System integration ledger: env segments, services, firewall
    // rules and hook registry values recorded at install time.
    {
        let mut reboot = false;
        let fallback_spec;
        let ctx = match &integration_ctx {
            Some(ctx) => Some(ctx),
            None => {
                fallback_spec = InstallerSpec::from_toml(&format!(
                    "[app]\nname = \"{}\"\nversion = \"{}\"\nid = \"{}\"\n[[files]]\nsource = \"x\"\n",
                    state.name.replace('"', ""),
                    state.version,
                    state.app_id
                ))
                .ok();
                // Leak-free path: build the context inline below.
                let _ = fallback_spec;
                None
            }
        };
        if let Some(ctx) = ctx {
            if let Err(e) = remove_integration(ctx, platform, &state.integration, log, &mut reboot)
            {
                failures.push(format!("system integration: {e}"));
            }
        } else if !state.integration.is_empty() {
            // No package spec (damaged payload): still remove the
            // recorded integration with a minimal context.
            if let Ok(spec) = InstallerSpec::from_toml(&format!(
                "[app]\nname = \"app\"\nversion = \"{}\"\nid = \"{}\"\n[[files]]\nsource = \"x\"\n",
                state.version, state.app_id
            )) {
                let ctx = IntegrationContext {
                    spec: &spec,
                    install_dir,
                    scope,
                    selected: &selected,
                    answers: &state.answers,
                    language: &audit_ctx.language,
                    previous_version: &state.version,
                    disable_hooks: true,
                    force_adopt_services: &no_adopt,
                    service_accounts: &empty_accounts,
                    service_passwords: &empty_passwords,
                    audit_dir: Some(audit_dir.clone()),
                    audit: Some(audit_ctx.clone()),
                };
                if let Err(e) =
                    remove_integration(&ctx, platform, &state.integration, log, &mut reboot)
                {
                    failures.push(format!("system integration: {e}"));
                }
            }
        }
        if reboot {
            options
                .reboot_required
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    for recorded in &state.registry_keys {
        // New records carry a hive prefix; old ones are HKLM-relative.
        let (key_scope, key) = if let Some(rest) = recorded.strip_prefix("HKCU\\") {
            (InstallScope::User, rest)
        } else if let Some(rest) = recorded.strip_prefix("HKLM\\") {
            (InstallScope::Machine, rest)
        } else {
            (InstallScope::Machine, recorded.as_str())
        };
        if let Err(e) = platform.delete_registry_key_scoped(key_scope, key) {
            failures.push(format!("registry {recorded}: {e}"));
        }
    }
    if let Err(e) = platform.unregister_uninstall_scoped(&state.app_id, scope) {
        failures.push(format!("uninstall registration: {e}"));
    }
    // Explorer's per-user traces (HKCU FileExts/OpenWith, MuiCache,
    // AppCompat store, FeatureUsage, per-user Run/Uninstall) are not
    // written by DropKit but point at the install dir; remove them
    // too or uninstall scanners report registry leftovers.
    if let Err(e) = platform.cleanup_user_registry(&UserRegistryCleanup {
        app_id: state.app_id.clone(),
        install_dir: install_dir.to_path_buf(),
        registry_keys: state.registry_keys.clone(),
        autostart_name: state.autostart_name.clone(),
        files: state.files.clone(),
        scope,
    }) {
        failures.push(format!("user registry cleanup: {e}"));
    }
    emit(15, "registry", "removing registry entries".into());

    // Remove files deepest-first, then prune now-empty directories.
    // File failures are tracked separately: a transiently locked file
    // (Explorer/AV) is exactly what the cleanup helper retries after
    // we exit, so it must not fail the uninstall when the helper has
    // taken over the tree. Registry/shortcut failures above still do.
    let mut file_failures: Vec<String> = Vec::new();
    let mut files: Vec<&String> = state.files.iter().collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.matches('/').count()));
    let total_files = files.len().max(1);
    for (index, file) in files.into_iter().enumerate() {
        emit(
            (20 + (index * 70 / total_files)) as u8,
            "files",
            format!("removing {file}"),
        );
        let target = install_dir.join(file.replace('/', std::path::MAIN_SEPARATOR_STR));
        match std::fs::remove_file(&target) {
            Ok(()) => log(&format!("removed {file}")),
            Err(e) => {
                let is_self = std::env::current_exe()
                    .map(|exe| exe == target)
                    .unwrap_or(false);
                if is_self {
                    // The directory cleanup helper below removes the
                    // whole tree (including this exe) after we exit;
                    // a one-shot self-delete here is what used to
                    // leave the folder behind in the field.
                    log(&format!("{file} will be removed by the cleanup helper"));
                } else if target.exists() {
                    file_failures.push(format!("file {file}: {e}"));
                }
            }
        }
    }
    emit(95, "cleanup", "cleaning up".into());
    let _ = std::fs::remove_dir_all(InstalledState::state_dir(install_dir));
    prune_empty_dirs(install_dir);
    let _ = std::fs::remove_dir(install_dir);
    if install_dir.exists() {
        // Something is still in there: the running uninstall.exe,
        // a file Explorer/AV is holding, or the folder itself being
        // a process's current directory. Hand the whole tree to the
        // detached cleanup helper (temp copy, waits for us to exit,
        // retries, delete-on-reboot as last resort) instead of
        // reporting success and leaving the folder behind.
        if platform.schedule_dir_cleanup_keep(install_dir, keep_user_data) {
            log(r"install folder cleanup scheduled (helper in %TEMP%\DropKit)");
            if !keep_user_data {
                // Whole-tree helper retries locked files too; the
                // keep-data helper only removes uninstall.exe and
                // .dropkit, so known-file failures stay failures.
                for failure in file_failures.drain(..) {
                    log(&format!("deferred to cleanup helper: {failure}"));
                }
            }
        } else {
            failures.push(format!(
                "install folder {} could not be removed or scheduled for cleanup",
                install_dir.display()
            ));
        }
    }

    failures.extend(file_failures);
    if failures.is_empty() {
        emit(100, "done", "uninstall complete".into());
        log(&format!("uninstalled {} {}", state.name, state.version));
        if let Some(ctx) = &integration_ctx {
            let mut records = state.integration.registry_values.clone();
            // Post-uninstall hook failure never changes the result.
            let _ = run_config_hooks(
                ctx,
                platform,
                HookPhase::PostUninstall,
                None,
                &mut records,
                log,
            );
        }
        let _ = append_audit(
            &audit_dir,
            &audit_ctx,
            "uninstall_completed",
            serde_json::json!({"exit_code": 0}),
        );
        hook.post_uninstall(&hook_ctx)?;
        Ok(())
    } else {
        let _ = append_audit(
            &audit_dir,
            &audit_ctx,
            "uninstall_failed",
            serde_json::json!({"exit_code": 5}),
        );
        for failure in &failures {
            log(&format!("uninstall failure: {failure}"));
        }
        Err(Error::Install(format!(
            "uninstall incomplete: {}",
            failures.join("; ")
        )))
    }
}

fn prune_empty_dirs(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                prune_empty_dirs(&path);
                let _ = std::fs::remove_dir(&path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dependencies::{DependencyStatus, UnknownDependencyChecker};
    use crate::package::build_package;
    use crate::platform::default_platform;

    #[test]
    fn progress_is_monotonic_and_ends_at_100() {
        let root = std::env::temp_dir().join(format!("dropkit-progress-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/big.bin"), vec![1u8; 10_000]).unwrap();
        std::fs::write(root.join("src/small.txt"), b"hi").unwrap();
        let spec = InstallerSpec::from_toml(
            r#"
[app]
name = "Hello"
version = "1.0.0"
id = "hello-app"
[[files]]
source = "big.bin"
[[files]]
source = "small.txt"
"#,
        )
        .unwrap();
        let bytes = build_package(&spec, &root.join("src"), b"STUB", 3).unwrap();
        let pkg_path = root.join("setup.exe");
        std::fs::write(&pkg_path, bytes).unwrap();
        let mut package = Package::open(&pkg_path).unwrap();
        let platform = default_platform();
        let options = InstallOptions {
            dir_override: Some(root.join("install")),
            desktop_shortcut: Some(false),
            start_menu_shortcut: Some(false),
            ..Default::default()
        };
        let mut seen: Vec<Progress> = Vec::new();
        let mut log = |_: &str| {};
        install_with_progress(
            &mut package,
            platform.as_ref(),
            &options,
            &mut log,
            &mut |p| seen.push(p.clone()),
        )
        .unwrap();
        assert!(!seen.is_empty());
        assert!(
            seen.windows(2).all(|w| w[0].percent <= w[1].percent),
            "percents must be monotonic: {seen:?}"
        );
        assert_eq!(seen.first().unwrap().stage, "prepare");
        assert_eq!(seen.last().unwrap().percent, 100);
        assert_eq!(seen.last().unwrap().stage, "finish");
        assert!(seen.iter().any(|p| p.stage == "files"));
        let _ = std::fs::remove_dir_all(&root);
    }

    struct FailPreHook;
    impl InstallHook for FailPreHook {
        fn pre_install(&self, _ctx: &HookContext) -> Result<()> {
            Err(Error::Install("hook says no".into()))
        }
    }

    struct UnsatisfiedChecker;
    impl DependencyChecker for UnsatisfiedChecker {
        fn check(&self, _dep: &crate::config::Dependency) -> DependencyStatus {
            DependencyStatus::Unsatisfied {
                reason: "missing".into(),
            }
        }
    }

    #[test]
    fn hooks_and_dependency_checker_are_wired() {
        let root = std::env::temp_dir().join(format!("dropkit-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), b"hi").unwrap();
        let spec = InstallerSpec::from_toml(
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
"#,
        )
        .unwrap();
        let bytes = build_package(&spec, &root.join("src"), b"STUB", 3).unwrap();
        let pkg_path = root.join("setup.exe");
        std::fs::write(&pkg_path, bytes).unwrap();
        let platform = default_platform();
        let options = InstallOptions {
            dir_override: Some(root.join("install")),
            ..Default::default()
        };
        let mut log = |_: &str| {};

        // Unsatisfied dependency: exit code 7, nothing installed.
        let mut package = Package::open(&pkg_path).unwrap();
        let err = install_with_hooks(
            &mut package,
            platform.as_ref(),
            &options,
            &mut log,
            &mut |_| {},
            &NoopHook,
            &UnsatisfiedChecker,
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), crate::error::ExitCode::DependencyUnmet);
        assert!(!root.join("install").exists());

        // Failing pre_install hook: aborts before touching the disk.
        let mut package = Package::open(&pkg_path).unwrap();
        assert!(install_with_hooks(
            &mut package,
            platform.as_ref(),
            &options,
            &mut log,
            &mut |_| {},
            &FailPreHook,
            &UnknownDependencyChecker,
        )
        .is_err());
        assert!(!root.join("install").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
