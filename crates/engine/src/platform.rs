//! Platform abstraction: everything that touches the OS outside the install
//! directory (registry, shortcuts, autostart, elevation) goes through here.
//! Windows is the real target; the non-Windows implementation exists so the
//! engine core can be tested end to end on Linux CI.

use std::path::{Path, PathBuf};

use crate::config::{InstallScope, ShortcutLocation};
use crate::error::Result;
use crate::journal::{FirewallSnapshot, ServiceSnapshot};

/// Per-user registry traces to remove on uninstall. DropKit writes
/// only HKLM entries itself, but Explorer creates HKCU traces for
/// file associations, shortcuts and launched executables
/// (FileExts/OpenWith, MuiCache, AppCompat store, FeatureUsage);
/// leaving them behind is what uninstall scanners report.
pub struct UserRegistryCleanup {
    pub app_id: String,
    pub install_dir: PathBuf,
    /// HKLM registry keys recorded at install time.
    pub registry_keys: Vec<String>,
    pub autostart_name: Option<String>,
    /// Installed files, relative to the install dir.
    pub files: Vec<String>,
    /// Scope of the install being removed. Cleanup must not delete
    /// the other scope's registration when both coexist.
    pub scope: InstallScope,
}

/// An environment variable's current value and registry type.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvValue {
    pub value: String,
    pub expand: bool,
}

pub struct UninstallInfo {
    pub app_id: String,
    pub display_name: String,
    pub display_version: String,
    pub publisher: String,
    pub install_location: PathBuf,
    pub uninstall_command: String,
    pub quiet_uninstall_command: String,
    pub estimated_size_kb: u64,
    /// `DisplayIcon` registry value (icon file path, `,0` suffix
    /// for .ico), when the package carries an application icon.
    pub display_icon: Option<String>,
    pub scope: InstallScope,
    /// Product URL for URLInfoAbout/HelpLink; empty = omit.
    pub url: String,
}

/// Send + Sync: the GUI coordinator calls elevation on a thread while
/// it keeps serving the front-end pipe on the main thread.
pub trait Platform: Send + Sync {
    fn is_admin(&self) -> bool;
    /// Relaunch the current executable elevated with the same arguments and
    /// wait for it, returning its exit code.
    fn elevate_and_rerun(&self) -> Result<i32>;
    /// Restart the machine (`/forcerestart` after success).
    fn request_restart(&self) {}
    /// System UI language as BCP 47, when detectable.
    fn system_language(&self) -> Option<String> {
        std::env::var("LANG").ok().and_then(|lang| {
            let lang = lang.split('.').next().unwrap_or("").replace('_', "-");
            if lang.is_empty() || lang == "C" || lang == "POSIX" {
                None
            } else {
                Some(lang)
            }
        })
    }
    /// Relaunch the current executable elevated with exactly `args`
    /// (the GUI coordinator starts its `/worker` this way) and wait for
    /// it, returning its exit code. Callers that must keep talking to
    /// other processes while the worker runs call this on a thread.
    fn elevate_with_args(&self, _args: &[String]) -> Result<i32> {
        Err(crate::error::Error::Elevation(
            "elevation is only supported on Windows".into(),
        ))
    }
    /// Is a Windows App Runtime framework package registered on this
    /// machine? Initial screen only: the front end can still fail to
    /// start (version mismatch, missing .NET), so the coordinator also
    /// relies on the hello timeout. Always false off Windows.
    fn windows_app_runtime_present(&self, _version: &str) -> bool {
        false
    }
    /// Probe one declared dependency on this machine. The default
    /// cannot tell (`Unknown`, never blocks); Windows implements
    /// real registry/framework-package/file detection.
    fn probe_dependency(
        &self,
        _dependency: &crate::config::Dependency,
    ) -> crate::dependencies::DependencyStatus {
        crate::dependencies::DependencyStatus::Unknown
    }
    /// Lock down DLL search paths before loading anything (Windows).
    fn harden_dll_search(&self);
    fn program_files_dir(&self) -> PathBuf;

    fn set_registry_value(&self, key: &str, name: &str, value: &str) -> Result<()>;
    fn delete_registry_key(&self, key: &str) -> Result<()>;
    fn delete_registry_value(&self, key: &str, name: &str) -> Result<()>;

    fn create_shortcut(
        &self,
        name: &str,
        target: &Path,
        args: Option<&str>,
        location: ShortcutLocation,
    ) -> Result<PathBuf>;

    fn set_autostart(&self, name: &str, command: &str) -> Result<()>;
    fn delete_autostart(&self, name: &str) -> Result<()>;

    /// Register in the system uninstall list; returns the registry key used.
    /// Remove per-user (HKCU) registry traces of this app. Windows
    /// implementation also cleans the original user's hive under
    /// HKEY_USERS when elevation switched accounts (the SID is
    /// passed through the relaunch arguments). Default: no-op.
    fn cleanup_user_registry(&self, _cleanup: &UserRegistryCleanup) -> Result<()> {
        Ok(())
    }
    /// Current user's SID string, for passing across elevation.
    fn current_user_sid(&self) -> Option<String> {
        None
    }
    /// Install location recorded in the system uninstall list for
    /// `app_id`, when registered. Used to locate an existing
    /// install that lives outside the default directory.
    fn registered_install_location(&self, _app_id: &str) -> Option<PathBuf> {
        None
    }
    fn register_uninstall(&self, info: &UninstallInfo) -> Result<String>;
    fn unregister_uninstall(&self, app_id: &str) -> Result<()>;
    fn unregister_uninstall_scoped(&self, app_id: &str, _scope: InstallScope) -> Result<()> {
        self.unregister_uninstall(app_id)
    }
    /// Native machine architecture in installer spelling
    /// (`x64`/`arm64`), not the process architecture: an x64 stub
    /// emulated on ARM64 still reports `arm64`.
    fn native_arch(&self) -> String {
        match std::env::consts::ARCH {
            "x86_64" => "x64".into(),
            "aarch64" => "arm64".into(),
            other => other.into(),
        }
    }
    fn local_app_data_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }
    fn app_data_dir(&self) -> PathBuf {
        self.local_app_data_dir()
    }
    fn program_data_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }
    /// Audit-log directory for a scope.
    fn audit_dir(&self, scope: InstallScope) -> PathBuf {
        match scope {
            InstallScope::Machine => self.program_data_dir().join("DropKit").join("audit"),
            InstallScope::User => self.local_app_data_dir().join("DropKit").join("audit"),
        }
    }
    // Scoped registry. Default delegates to the machine methods
    // (Posix no-ops); Windows selects HKLM/HKCU by scope.
    fn set_registry_value_scoped(
        &self,
        _scope: InstallScope,
        key: &str,
        name: &str,
        value: &str,
    ) -> Result<()> {
        self.set_registry_value(key, name, value)
    }
    fn set_registry_typed_scoped(
        &self,
        scope: InstallScope,
        key: &str,
        name: &str,
        value: &str,
        _expand: bool,
    ) -> Result<()> {
        self.set_registry_value_scoped(scope, key, name, value)
    }
    fn get_registry_value_scoped(
        &self,
        _scope: InstallScope,
        _key: &str,
        _name: &str,
    ) -> Option<EnvValue> {
        None
    }
    fn delete_registry_key_scoped(&self, _scope: InstallScope, key: &str) -> Result<()> {
        self.delete_registry_key(key)
    }
    fn delete_registry_value_scoped(
        &self,
        _scope: InstallScope,
        key: &str,
        name: &str,
    ) -> Result<()> {
        self.delete_registry_value(key, name)
    }
    fn create_shortcut_scoped(
        &self,
        _scope: InstallScope,
        name: &str,
        target: &Path,
        args: Option<&str>,
        location: ShortcutLocation,
    ) -> Result<PathBuf> {
        self.create_shortcut(name, target, args, location)
    }
    fn set_autostart_scoped(&self, _scope: InstallScope, name: &str, command: &str) -> Result<()> {
        self.set_autostart(name, command)
    }
    fn delete_autostart_scoped(&self, _scope: InstallScope, name: &str) -> Result<()> {
        self.delete_autostart(name)
    }
    fn registered_install_location_scoped(
        &self,
        app_id: &str,
        _scope: InstallScope,
    ) -> Option<PathBuf> {
        self.registered_install_location(app_id)
    }
    // Environment variables.
    fn env_get(&self, _scope: InstallScope, _name: &str) -> Option<EnvValue> {
        None
    }
    fn env_set(&self, _scope: InstallScope, _name: &str, _value: Option<&EnvValue>) -> Result<()> {
        Ok(())
    }
    // Windows services. Default: unsupported (integration is
    // machine/Windows only; Posix overrides with a file-backed
    // simulation so engine tests exercise the accounting).
    fn service_query(&self, _name: &str) -> Option<ServiceSnapshot> {
        None
    }
    fn service_create(&self, _snapshot: &ServiceSnapshot, _password: Option<&str>) -> Result<()> {
        Err(crate::error::Error::Integration(
            "services are only supported on Windows".into(),
        ))
    }
    fn service_update(&self, _snapshot: &ServiceSnapshot, _password: Option<&str>) -> Result<()> {
        Err(crate::error::Error::Integration(
            "services are only supported on Windows".into(),
        ))
    }
    /// Returns true when deletion is pending until reboot.
    fn service_delete(&self, _name: &str, _stop_timeout_ms: u64) -> Result<bool> {
        Ok(false)
    }
    fn service_start(&self, _name: &str) -> Result<()> {
        Ok(())
    }
    fn service_stop(&self, _name: &str, _stop_timeout_ms: u64) -> Result<()> {
        Ok(())
    }
    // Windows Firewall rules, by registered (prefixed) name.
    fn firewall_query(&self, _registered_name: &str) -> Option<FirewallSnapshot> {
        None
    }
    fn firewall_create(&self, _snapshot: &FirewallSnapshot) -> Result<()> {
        Err(crate::error::Error::Integration(
            "firewall rules are only supported on Windows".into(),
        ))
    }
    fn firewall_delete(&self, _registered_name: &str) -> Result<()> {
        Ok(())
    }
    /// Single-instance lock for one app id + scope. The returned
    /// guard releases on drop; `None` means another operation holds it.
    fn acquire_operation_lock(&self, _app_id: &str, _scope: InstallScope) -> Option<Box<dyn Send>> {
        Some(Box::new(()))
    }
    /// Delete a file after this process exits (running uninstall.exe
    /// cannot delete itself on Windows).
    fn schedule_delete(&self, path: &Path);
    /// Arrange for the whole install directory tree to be deleted
    /// after this process exits. Windows: copy this exe to %TEMP% and
    /// spawn it detached as the cleanup helper (retry loop +
    /// delete-on-reboot fallback, see engine::cleanup). Returns true
    /// when the helper was started. Default: try removing it now.
    fn schedule_dir_cleanup(&self, dir: &Path) -> bool {
        self.schedule_dir_cleanup_keep(dir, false)
    }
    /// Like [`Platform::schedule_dir_cleanup`]; with
    /// `keep_user_data` only uninstall.exe + .dropkit are removed
    /// after this process exits, user files in the folder stay.
    fn schedule_dir_cleanup_keep(&self, dir: &Path, keep_user_data: bool) -> bool {
        if keep_user_data {
            let _ = std::fs::remove_file(dir.join("uninstall.exe"));
            let _ = std::fs::remove_dir_all(dir.join(".dropkit"));
            !dir.join("uninstall.exe").exists()
        } else {
            let _ = std::fs::remove_dir_all(dir);
            !dir.exists()
        }
    }
}

pub fn default_platform() -> Box<dyn Platform> {
    #[cfg(windows)]
    {
        Box::new(crate::windows::WindowsPlatform)
    }
    #[cfg(not(windows))]
    {
        Box::new(PosixPlatform)
    }
}

/// Linux/macOS stand-in used for tests and development. Registry operations
/// are recorded by the engine in the state file but have no OS effect;
/// shortcuts/autostart become .desktop files so uninstall cleanup is real.
#[cfg(not(windows))]
pub struct PosixPlatform;

#[cfg(not(windows))]
impl PosixPlatform {
    fn shortcut_root(&self) -> Option<PathBuf> {
        std::env::var_os("DROPKIT_SHORTCUT_ROOT").map(PathBuf::from)
    }
    fn home(&self) -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
    }
}

#[cfg(not(windows))]
impl Platform for PosixPlatform {
    fn is_admin(&self) -> bool {
        true // Elevation is a Windows concept in this design.
    }
    fn elevate_and_rerun(&self) -> Result<i32> {
        Err(crate::error::Error::Elevation(
            "elevation is only supported on Windows".into(),
        ))
    }
    fn harden_dll_search(&self) {}
    fn program_files_dir(&self) -> PathBuf {
        PathBuf::from("/opt")
    }
    fn set_registry_value(&self, _key: &str, _name: &str, _value: &str) -> Result<()> {
        Ok(())
    }
    fn delete_registry_key(&self, _key: &str) -> Result<()> {
        Ok(())
    }
    fn delete_registry_value(&self, _key: &str, _name: &str) -> Result<()> {
        Ok(())
    }
    fn create_shortcut(
        &self,
        name: &str,
        target: &Path,
        args: Option<&str>,
        location: ShortcutLocation,
    ) -> Result<PathBuf> {
        let dir = match (self.shortcut_root(), location) {
            (Some(root), ShortcutLocation::Desktop) => root.join("desktop"),
            (Some(root), ShortcutLocation::StartMenu) => root.join("start_menu"),
            (None, ShortcutLocation::Desktop) => self.home().join("Desktop"),
            (None, ShortcutLocation::StartMenu) => self.home().join(".local/share/applications"),
        };
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{name}.desktop"));
        let exec = match args {
            Some(a) => format!("{} {}", target.display(), a),
            None => target.display().to_string(),
        };
        std::fs::write(
            &path,
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\n"),
        )?;
        Ok(path)
    }
    fn set_autostart(&self, name: &str, command: &str) -> Result<()> {
        let dir = match self.shortcut_root() {
            Some(root) => root.join("autostart"),
            None => self.home().join(".config/autostart"),
        };
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join(format!("{name}.desktop")),
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec={command}\nX-GNOME-Autostart-enabled=true\n"),
        )?;
        Ok(())
    }
    fn delete_autostart(&self, name: &str) -> Result<()> {
        let dir = match self.shortcut_root() {
            Some(root) => root.join("autostart"),
            None => self.home().join(".config/autostart"),
        };
        let _ = std::fs::remove_file(dir.join(format!("{name}.desktop")));
        Ok(())
    }
    fn local_app_data_dir(&self) -> PathBuf {
        match self.shortcut_root() {
            Some(root) => root.join("localappdata"),
            None => self.home().join(".local/share"),
        }
    }
    fn app_data_dir(&self) -> PathBuf {
        match self.shortcut_root() {
            Some(root) => root.join("appdata"),
            None => self.home().join(".config"),
        }
    }
    fn program_data_dir(&self) -> PathBuf {
        match self.shortcut_root() {
            Some(root) => root.join("programdata"),
            None => PathBuf::from("/tmp/dropkit-programdata"),
        }
    }
    fn env_get(&self, scope: InstallScope, name: &str) -> Option<EnvValue> {
        let state = posix_state_read(self);
        state
            .get("env")
            .and_then(|e| e.get(format!("{}:{name}", scope.as_str())))
            .and_then(|v| {
                Some(EnvValue {
                    value: v.get("value")?.as_str()?.to_string(),
                    expand: v.get("expand").and_then(|b| b.as_bool()).unwrap_or(false),
                })
            })
    }
    fn env_set(&self, scope: InstallScope, name: &str, value: Option<&EnvValue>) -> Result<()> {
        posix_state_update(self, |state| {
            let env = state.entry("env").or_insert_with(|| serde_json::json!({}));
            let key = format!("{}:{name}", scope.as_str());
            match value {
                Some(v) => {
                    env[key] = serde_json::json!({"value": v.value, "expand": v.expand});
                }
                None => {
                    if let Some(map) = env.as_object_mut() {
                        map.remove(&key);
                    }
                }
            }
        })
    }
    fn service_query(&self, name: &str) -> Option<ServiceSnapshot> {
        let state = posix_state_read(self);
        state
            .get("services")
            .and_then(|s| s.get(name))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }
    fn service_create(&self, snapshot: &ServiceSnapshot, _password: Option<&str>) -> Result<()> {
        posix_state_update(self, |state| {
            state
                .entry("services")
                .or_insert_with(|| serde_json::json!({}))[snapshot.name.clone()] =
                serde_json::to_value(snapshot).unwrap_or_default();
        })
    }
    fn service_update(&self, snapshot: &ServiceSnapshot, password: Option<&str>) -> Result<()> {
        self.service_create(snapshot, password)
    }
    fn service_delete(&self, name: &str, _stop_timeout_ms: u64) -> Result<bool> {
        posix_state_update(self, |state| {
            if let Some(map) = state.get_mut("services").and_then(|s| s.as_object_mut()) {
                map.remove(name);
            }
        })?;
        Ok(false)
    }
    fn service_start(&self, name: &str) -> Result<()> {
        if let Some(mut snapshot) = self.service_query(name) {
            snapshot.running = true;
            self.service_create(&snapshot, None)?;
        }
        Ok(())
    }
    fn service_stop(&self, name: &str, _stop_timeout_ms: u64) -> Result<()> {
        if let Some(mut snapshot) = self.service_query(name) {
            snapshot.running = false;
            self.service_create(&snapshot, None)?;
        }
        Ok(())
    }
    fn firewall_query(&self, registered_name: &str) -> Option<FirewallSnapshot> {
        let state = posix_state_read(self);
        state
            .get("firewall")
            .and_then(|s| s.get(registered_name))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }
    fn firewall_create(&self, snapshot: &FirewallSnapshot) -> Result<()> {
        posix_state_update(self, |state| {
            state
                .entry("firewall")
                .or_insert_with(|| serde_json::json!({}))[snapshot.registered_name.clone()] =
                serde_json::to_value(snapshot).unwrap_or_default();
        })
    }
    fn firewall_delete(&self, registered_name: &str) -> Result<()> {
        posix_state_update(self, |state| {
            if let Some(map) = state.get_mut("firewall").and_then(|s| s.as_object_mut()) {
                map.remove(registered_name);
            }
        })
    }
    fn acquire_operation_lock(&self, app_id: &str, scope: InstallScope) -> Option<Box<dyn Send>> {
        let dir = self.program_data_dir().join("DropKit").join("locks");
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join(format!("{app_id}-{}.lock", scope.as_str()));
        // Serialize like the Windows named mutex: wait up to 120s.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => return Some(Box::new(PosixLock { path, _file: file })),
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(_) => return None,
            }
        }
    }
    fn register_uninstall(&self, info: &UninstallInfo) -> Result<String> {
        Ok(format!(
            "{}\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{}",
            info.scope.hive(),
            info.app_id
        ))
    }
    fn unregister_uninstall(&self, _app_id: &str) -> Result<()> {
        Ok(())
    }
    fn schedule_delete(&self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(not(windows))]
struct PosixLock {
    path: PathBuf,
    _file: std::fs::File,
}

#[cfg(not(windows))]
impl Drop for PosixLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// File-backed simulation of registry-adjacent platform state
/// (environment, services, firewall) for Linux engine tests. Real
/// behaviour lives in the Windows implementation; this exists so
/// install/uninstall accounting and rollback are exercised in CI
/// without a Windows machine.
#[cfg(not(windows))]
fn posix_state_path(platform: &PosixPlatform) -> PathBuf {
    platform
        .program_data_dir()
        .join("DropKit")
        .join("posix-platform.json")
}

#[cfg(not(windows))]
fn posix_state_read(platform: &PosixPlatform) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(posix_state_path(platform))
        .ok()
        .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

#[cfg(not(windows))]
fn posix_state_update(
    platform: &PosixPlatform,
    update: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Result<()> {
    let path = posix_state_path(platform);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut state = posix_state_read(platform);
    update(&mut state);
    std::fs::write(&path, serde_json::to_vec_pretty(&state).unwrap_or_default())?;
    Ok(())
}
