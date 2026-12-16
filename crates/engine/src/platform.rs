//! Platform abstraction: everything that touches the OS outside the install
//! directory (registry, shortcuts, autostart, elevation) goes through here.
//! Windows is the real target; the non-Windows implementation exists so the
//! engine core can be tested end to end on Linux CI.

use std::path::{Path, PathBuf};

use crate::config::ShortcutLocation;
use crate::error::Result;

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
}

/// Send + Sync: the GUI coordinator calls elevation on a thread while
/// it keeps serving the front-end pipe on the main thread.
pub trait Platform: Send + Sync {
    fn is_admin(&self) -> bool;
    /// Relaunch the current executable elevated with the same arguments and
    /// wait for it, returning its exit code.
    fn elevate_and_rerun(&self) -> Result<i32>;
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
    fn register_uninstall(&self, info: &UninstallInfo) -> Result<String> {
        Ok(format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{}",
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
