//! Journaled install / upgrade / uninstall.
//!
//! Every mutation records its undo step in the journal before it happens.
//! Any failure replays the journal in reverse, so the machine is left
//! either fully installed or exactly as it was — never half installed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::{
    compare_versions, condition_matches, AnswerValue, CustomPageKind, InstallerSpec,
};
use crate::dependencies::{ensure_dependencies, DependencyChecker, SystemDependencyChecker};
use crate::error::{Error, Result};
use crate::hooks::{HookContext, InstallHook, LogCallback, NoopHook, ProgressCallback};
use crate::journal::{InstalledState, Journal, Undo};
use crate::package::Package;
use crate::platform::{Platform, UninstallInfo};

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
}

/// Locate an existing install of this app: the location recorded
/// in the system uninstall list first (covers non-default
/// directories), then the default install directory. A candidate
/// only counts when its `.dropkit/state.json` exists and names
/// this app id, so a stale registry entry never redirects an
/// install into an unrelated folder.
pub fn detect_existing_install(
    spec: &InstallerSpec,
    platform: &dyn Platform,
) -> Option<ExistingInstall> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = platform.registered_install_location(&spec.app.id) {
        candidates.push(dir);
    }
    let default_dir = default_install_dir(spec, platform);
    if !candidates.contains(&default_dir) {
        candidates.push(default_dir);
    }
    for dir in candidates {
        if let Some(state) = InstalledState::load(&dir) {
            if state.app_id == spec.app.id {
                return Some(ExistingInstall {
                    dir,
                    version: state.version,
                });
            }
        }
    }
    None
}

/// The configured default install directory, ignoring any
/// existing install.
pub fn default_install_dir(spec: &InstallerSpec, platform: &dyn Platform) -> PathBuf {
    let template = spec
        .app
        .install_dir
        .clone()
        .unwrap_or_else(|| format!("{{ProgramFiles}}\\{}", spec.app.name));
    let program_files = platform.program_files_dir();
    let replaced = template.replace("{ProgramFiles}", &program_files.to_string_lossy());
    PathBuf::from(replaced.replace('\\', std::path::MAIN_SEPARATOR_STR))
}

/// Where an install goes: explicit override first, then the
/// existing install's directory (upgrades stay where the old
/// version lives), then the configured default.
pub fn resolve_install_dir(
    spec: &InstallerSpec,
    platform: &dyn Platform,
    dir_override: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = dir_override {
        return dir.to_path_buf();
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
                Some(condition) => condition_matches(condition),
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

    fn step(&mut self) -> Result<()> {
        self.steps += 1;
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
        key: &str,
        name: &str,
        value: &str,
        created_keys: &mut Vec<String>,
    ) -> Result<()> {
        if !created_keys.iter().any(|k| k == key) {
            self.journal.record(Undo::DeleteRegistryKey {
                key: key.to_string(),
            })?;
            created_keys.push(key.to_string());
        }
        self.platform.set_registry_value(key, name, value)?;
        self.step()
    }

    pub(crate) fn rollback(self) {
        for undo in self.journal.entries.iter().rev() {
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
                Undo::DeleteRegistryKey { key } => {
                    let _ = self.platform.delete_registry_key(key);
                }
                Undo::DeleteRegistryValue { key, name } => {
                    let _ = self.platform.delete_registry_value(key, name);
                }
            }
        }
        // Journal + backups live inside the install dir; clean them up so a
        // rolled-back fresh install leaves nothing behind. On upgrade the
        // restored state.json must survive, so only remove journal files.
        let journal = self.journal;
        journal.commit();
    }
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
    let install_dir = resolve_install_dir(&spec, platform, options.dir_override.as_deref());
    let answers = spec.resolve_answers(options.answers.as_ref())?;
    let selected = selected_components(&spec, &options.components, &answers)?;

    let existing = InstalledState::load(&install_dir);
    if let Some(old) = &existing {
        if old.app_id == spec.app.id
            && !options.allow_downgrade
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
    ensure_dependencies(&spec.dependencies, dependency_checker, log)?;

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
    let journal = Journal::create(&state_dir)?;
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
    let result = install_inner(
        package,
        &spec,
        &install_dir,
        &selected,
        &answers,
        existing.as_ref(),
        options,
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
            // Post-install hook: transaction already committed; an
            // error here is reported but does not roll back.
            hook.post_install(&hook_ctx)?;
            Ok(state)
        }
        Err(e) => {
            log(&format!("install failed, rolling back: {e}"));
            txn.rollback();
            if fresh_install {
                let _ = std::fs::remove_dir_all(&state_dir);
                if !install_dir_existed {
                    let _ = std::fs::remove_dir(&install_dir);
                }
            }
            Err(match e {
                Error::Install(_) => e,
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
    txn: &mut Txn,
    log: &mut LogCallback,
    progress: &mut ProgressCallback,
) -> Result<InstalledState> {
    txn.ensure_dir(install_dir)?;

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
        txn.set_registry(&ext_key, "", &assoc.prog_id, &mut registry_keys)?;
        let prog_key = format!(r"Software\Classes\{}", assoc.prog_id);
        txn.set_registry(&prog_key, "", &assoc.description, &mut registry_keys)?;
        if let Some(exe) = &main_exe_path {
            let cmd_key = format!(r"{prog_key}\shell\open\command");
            txn.set_registry(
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
            &key,
            "",
            &format!("URL:{} Protocol", proto.description),
            &mut registry_keys,
        )?;
        txn.set_registry(&key, "URL Protocol", "", &mut registry_keys)?;
        if let Some(exe) = &main_exe_path {
            let cmd_key = format!(r"{key}\shell\open\command");
            txn.set_registry(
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
        let path = txn.platform.create_shortcut(
            &shortcut.name,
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
            })?;
            txn.platform.set_autostart(&auto.name, &command)?;
            autostart_name = Some(auto.name.clone());
            txn.step()?;
        }
    }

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
    };
    let uninstall_key = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
        spec.app.id
    );
    txn.journal
        .record(Undo::DeleteRegistryKey { key: uninstall_key })?;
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
    };
    state.save()?;
    Ok(state)
}

pub fn uninstall(install_dir: &Path, platform: &dyn Platform, log: &mut LogCallback) -> Result<()> {
    uninstall_with_hooks(install_dir, platform, log, &NoopHook)
}

/// Like [`uninstall`], with [`InstallHook`] call points around the
/// removal (see the trait docs for error semantics).
pub fn uninstall_with_hooks(
    install_dir: &Path,
    platform: &dyn Platform,
    log: &mut LogCallback,
    hook: &dyn InstallHook,
) -> Result<()> {
    uninstall_inner(install_dir, platform, log, hook, &mut |_| {}, false)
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
        keep_user_data,
    )
}

fn uninstall_inner(
    install_dir: &Path,
    platform: &dyn Platform,
    log: &mut LogCallback,
    hook: &dyn InstallHook,
    progress: &mut ProgressCallback,
    keep_user_data: bool,
) -> Result<()> {
    let state = InstalledState::load(install_dir).ok_or_else(|| {
        Error::InvalidArgs(format!(
            "no DropKit install found at {} (missing .dropkit/state.json)",
            install_dir.display()
        ))
    })?;
    let hook_ctx = HookContext {
        app_id: state.app_id.clone(),
        app_name: state.name.clone(),
        version: state.version.clone(),
        install_dir: install_dir.to_path_buf(),
    };
    hook.pre_uninstall(&hook_ctx)?;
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
        if let Err(e) = platform.delete_autostart(name) {
            failures.push(format!("autostart {name}: {e}"));
        }
    }
    for key in &state.registry_keys {
        if let Err(e) = platform.delete_registry_key(key) {
            failures.push(format!("registry {key}: {e}"));
        }
    }
    if let Err(e) = platform.unregister_uninstall(&state.app_id) {
        failures.push(format!("uninstall registration: {e}"));
    }
    // Explorer's per-user traces (HKCU FileExts/OpenWith, MuiCache,
    // AppCompat store, FeatureUsage, per-user Run/Uninstall) are not
    // written by DropKit but point at the install dir; remove them
    // too or uninstall scanners report registry leftovers.
    if let Err(e) = platform.cleanup_user_registry(&crate::platform::UserRegistryCleanup {
        app_id: state.app_id.clone(),
        install_dir: install_dir.to_path_buf(),
        registry_keys: state.registry_keys.clone(),
        autostart_name: state.autostart_name.clone(),
        files: state.files.clone(),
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
        hook.post_uninstall(&hook_ctx)?;
        Ok(())
    } else {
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
