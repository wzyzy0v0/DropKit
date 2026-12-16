//! Windows platform implementation. Only compiled on Windows; exercised by
//! the windows-test GitHub Actions workflow, not by Linux CI.

#![cfg(windows)]

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, SetDllDirectoryW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    HKEY_USERS, KEY_READ, KEY_WRITE, REG_DWORD, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_QWORD,
    REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW,
    WaitForSingleObject, INFINITE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_ProgramData,
    FOLDERID_ProgramFiles, FOLDERID_Programs, FOLDERID_PublicDesktop, FOLDERID_RoamingAppData,
    IShellLinkW, IsUserAnAdmin, SHGetKnownFolderPath, ShellExecuteExW, ShellLink, KF_FLAG_DEFAULT,
    SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::config::{InstallScope, ShortcutLocation};
use crate::error::{Error, Result};
use crate::journal::{FirewallSnapshot, ServiceSnapshot};
use crate::platform::{EnvValue, Platform, UninstallInfo, UserRegistryCleanup};

fn hive(scope: InstallScope) -> HKEY {
    match scope {
        InstallScope::Machine => HKEY_LOCAL_MACHINE,
        InstallScope::User => HKEY_CURRENT_USER,
    }
}

fn system32(exe: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join(exe))
        .unwrap_or_else(|| PathBuf::from(exe))
}

/// Run a System32 tool, capturing output. Never logs arguments
/// (service passwords travel this way).
fn run_tool(exe: &str, args: &[String]) -> (bool, String) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    match std::process::Command::new(system32(exe))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            (output.status.success(), text)
        }
        Err(e) => (false, e.to_string()),
    }
}

struct MutexGuard(windows::Win32::Foundation::HANDLE);
unsafe impl Send for MutexGuard {}
impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct WindowsPlatform;

fn wide(s: &str) -> Vec<u16> {
    OsString::from(s).encode_wide().chain([0]).collect()
}

fn wide_path(p: &std::path::Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

fn win_err(context: &str, e: windows::core::Error) -> Error {
    Error::Install(format!("{context}: {e}"))
}

impl WindowsPlatform {
    fn known_folder(&self, id: &windows::core::GUID) -> PathBuf {
        unsafe {
            match SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) {
                Ok(pwstr) => {
                    let path = pwstr_to_path(pwstr);
                    CoTaskMemFree(Some(pwstr.0 as *const _));
                    path
                }
                Err(_) => PathBuf::from(r"C:\Program Files"),
            }
        }
    }

    fn open_key_hive(&self, root: HKEY, key: &str) -> Result<HKEY> {
        let key_w = wide(key);
        let mut handle = HKEY::default();
        let status = unsafe {
            RegCreateKeyExW(
                root,
                PCWSTR(key_w.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut handle,
                None,
            )
        };
        if status.0 != 0 {
            return Err(Error::Install(format!(
                "RegCreateKeyExW \\{key} failed: {status:?}"
            )));
        }
        Ok(handle)
    }

    fn set_value_hive(
        &self,
        root: HKEY,
        key: &str,
        name: &str,
        value: &str,
        expand: bool,
    ) -> Result<()> {
        let handle = self.open_key_hive(root, key)?;
        let name_w = wide(name);
        let value_w = wide(value);
        let bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(value_w.as_ptr() as *const u8, value_w.len() * 2) };
        let status = unsafe {
            RegSetValueExW(
                handle,
                PCWSTR(name_w.as_ptr()),
                0,
                if expand { REG_EXPAND_SZ } else { REG_SZ },
                Some(bytes),
            )
        };
        unsafe {
            let _ = RegCloseKey(handle);
        }
        if status.0 != 0 {
            return Err(Error::Install(format!(
                "RegSetValueExW \\{key} [{name}] failed: {status:?}"
            )));
        }
        Ok(())
    }

    fn open_key(&self, key: &str) -> Result<HKEY> {
        let key_w = wide(key);
        let mut handle = HKEY::default();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key_w.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut handle,
                None,
            )
        };
        if status.0 != 0 {
            return Err(Error::Install(format!(
                "RegCreateKeyExW HKLM\\{key} failed: {status:?}"
            )));
        }
        Ok(handle)
    }
}

fn pwstr_to_path(pwstr: PWSTR) -> PathBuf {
    unsafe {
        let mut len = 0usize;
        while *pwstr.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(pwstr.0, len);
        PathBuf::from(OsString::from_wide(slice))
    }
}

impl Platform for WindowsPlatform {
    fn is_admin(&self) -> bool {
        unsafe { IsUserAnAdmin().as_bool() }
    }

    fn elevate_and_rerun(&self) -> Result<i32> {
        let mut params: Vec<String> = std::env::args().skip(1).collect();
        params.push("/elevated".to_string());
        if let Some(sid) = self.current_user_sid() {
            params.push(format!("/user-sid={sid}"));
        }
        self.elevate_with_args(&params)
    }

    fn elevate_with_args(&self, args: &[String]) -> Result<i32> {
        let exe = std::env::current_exe()?;
        let params = args
            .iter()
            .map(|a| {
                if a.contains(' ') {
                    format!("\"{a}\"")
                } else {
                    a.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let verb = wide("runas");
        let file = wide_path(&exe);
        let params_w = wide(&params);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            hwnd: HWND::default(),
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params_w.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        unsafe {
            ShellExecuteExW(&mut info).map_err(|e| {
                Error::Elevation(format!("UAC elevation was refused or failed: {e}"))
            })?;
            if info.hProcess.is_invalid() {
                return Err(Error::Elevation("elevated process did not start".into()));
            }
            WaitForSingleObject(info.hProcess, INFINITE);
            let mut code: u32 = 1;
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
            Ok(code as i32)
        }
    }

    fn windows_app_runtime_present(&self, version: &str) -> bool {
        // Advisory probe only: the coordinator tries to launch the front
        // end either way and falls back on hello timeout, because where
        // framework packages register varies (machine store vs per-user
        // AppModel repository) and a false negative here must not cost
        // the user the WinUI wizard. Package full names look like
        // Microsoft.WindowsAppRuntime.2_2.7.2.0_x64__8wekyb3d8bbwe
        // (name carries the major, version field major.minor.patch.0);
        // older 1.x packages are Microsoft.WindowsAppRuntime.1.8_... .
        // The Bootstrapper binds one exact major.minor, so only a
        // matching name counts; CBS system packages never count.
        let arch_suffix = format!("_{}__", self.native_arch());
        let matches = |name: &str| -> bool {
            if name.starts_with("Microsoft.WindowsAppRuntime.CBS.") {
                return false;
            }
            if !name.contains(&arch_suffix) {
                return false;
            }
            if version.is_empty() {
                return name.starts_with("Microsoft.WindowsAppRuntime.");
            }
            if let Some((major, _)) = version.split_once('.') {
                if name.starts_with(&format!("Microsoft.WindowsAppRuntime.{major}_{version}.")) {
                    return true;
                }
            }
            name.starts_with(&format!("Microsoft.WindowsAppRuntime.{version}_"))
        };
        const KEYS: &[(HKEY, &str)] = &[
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Appx\AppxAllUserStore\Applications",
            ),
            (
                HKEY_CURRENT_USER,
                r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages",
            ),
        ];
        for (hive, key) in KEYS {
            let key_w = wide(key);
            let mut handle = HKEY::default();
            let status =
                unsafe { RegOpenKeyExW(*hive, PCWSTR(key_w.as_ptr()), 0, KEY_READ, &mut handle) };
            if status.0 != 0 {
                continue;
            }
            let mut index = 0u32;
            loop {
                let mut name = [0u16; 512];
                let mut name_len = name.len() as u32;
                let status = unsafe {
                    RegEnumKeyExW(
                        handle,
                        index,
                        PWSTR(name.as_mut_ptr()),
                        &mut name_len,
                        None,
                        PWSTR::null(),
                        None,
                        None,
                    )
                };
                if status.0 != 0 {
                    break;
                }
                let subkey = String::from_utf16_lossy(&name[..name_len as usize]);
                if matches(&subkey) {
                    unsafe {
                        let _ = RegCloseKey(handle);
                    }
                    return true;
                }
                index += 1;
            }
            unsafe {
                let _ = RegCloseKey(handle);
            }
        }
        // Last resort: the framework package directory itself. Listing
        // WindowsApps is often ACL-denied; failure just means unknown.
        if let Ok(entries) = std::fs::read_dir(r"C:\Program Files\WindowsApps") {
            for entry in entries.flatten() {
                if matches(&entry.file_name().to_string_lossy()) {
                    return true;
                }
            }
        }
        false
    }

    fn probe_dependency(
        &self,
        dependency: &crate::config::Dependency,
    ) -> crate::dependencies::DependencyStatus {
        probe_dependency(self, dependency)
    }

    fn harden_dll_search(&self) {
        unsafe {
            // Only load DLLs from System32 by default, and remove the
            // current directory from the search path. An installer running
            // elevated must never load a DLL planted next to the setup exe
            // or in the working directory.
            let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
            let empty = wide("");
            let _ = SetDllDirectoryW(PCWSTR(empty.as_ptr()));
        }
    }

    fn program_files_dir(&self) -> PathBuf {
        self.known_folder(&FOLDERID_ProgramFiles)
    }

    fn set_registry_value(&self, key: &str, name: &str, value: &str) -> Result<()> {
        let handle = self.open_key(key)?;
        let name_w = wide(name);
        let value_w = wide(value);
        let bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(value_w.as_ptr() as *const u8, value_w.len() * 2) };
        let status =
            unsafe { RegSetValueExW(handle, PCWSTR(name_w.as_ptr()), 0, REG_SZ, Some(bytes)) };
        unsafe {
            let _ = RegCloseKey(handle);
        }
        if status.0 != 0 {
            return Err(Error::Install(format!(
                "RegSetValueExW HKLM\\{key} [{name}] failed: {status:?}"
            )));
        }
        Ok(())
    }

    fn delete_registry_key(&self, key: &str) -> Result<()> {
        let key_w = wide(key);
        let status = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(key_w.as_ptr())) };
        // Missing key is fine: uninstall/rollback must be idempotent.
        if status.0 != 0 && status.0 != 2 {
            // 2 = ERROR_FILE_NOT_FOUND
            return Err(Error::Install(format!(
                "RegDeleteTreeW HKLM\\{key} failed: {status:?}"
            )));
        }
        Ok(())
    }

    fn delete_registry_value(&self, key: &str, name: &str) -> Result<()> {
        let handle = match self.open_key(key) {
            Ok(h) => h,
            Err(_) => return Ok(()),
        };
        let name_w = wide(name);
        unsafe {
            let _ = RegDeleteValueW(handle, PCWSTR(name_w.as_ptr()));
            let _ = RegCloseKey(handle);
        }
        Ok(())
    }

    fn create_shortcut(
        &self,
        name: &str,
        target: &Path,
        args: Option<&str>,
        location: ShortcutLocation,
    ) -> Result<PathBuf> {
        self.create_shortcut_scoped(InstallScope::Machine, name, target, args, location)
    }

    fn create_shortcut_scoped(
        &self,
        scope: InstallScope,
        name: &str,
        target: &Path,
        args: Option<&str>,
        location: ShortcutLocation,
    ) -> Result<PathBuf> {
        let dir = match (scope, location) {
            (InstallScope::Machine, ShortcutLocation::Desktop) => {
                self.known_folder(&FOLDERID_PublicDesktop)
            }
            (InstallScope::Machine, ShortcutLocation::StartMenu) => {
                self.known_folder(&FOLDERID_CommonPrograms)
            }
            (InstallScope::User, ShortcutLocation::Desktop) => self.known_folder(&FOLDERID_Desktop),
            (InstallScope::User, ShortcutLocation::StartMenu) => {
                self.known_folder(&FOLDERID_Programs)
            }
        };
        std::fs::create_dir_all(&dir)?;
        let link_path = dir.join(format!("{name}.lnk"));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| win_err("create ShellLink", e))?;
            let target_w = wide_path(target);
            link.SetPath(PCWSTR(target_w.as_ptr()))
                .map_err(|e| win_err("shortcut SetPath", e))?;
            if let Some(args) = args {
                let args_w = wide(args);
                link.SetArguments(PCWSTR(args_w.as_ptr()))
                    .map_err(|e| win_err("shortcut SetArguments", e))?;
            }
            if let Some(parent) = target.parent() {
                let parent_w = wide_path(parent);
                let _ = link.SetWorkingDirectory(PCWSTR(parent_w.as_ptr()));
            }
            let persist: IPersistFile = link
                .cast()
                .map_err(|e| win_err("shortcut IPersistFile", e))?;
            let link_w = wide_path(&link_path);
            persist
                .Save(PCWSTR(link_w.as_ptr()), true)
                .map_err(|e| win_err("shortcut save", e))?;
        }
        Ok(link_path)
    }

    fn set_autostart(&self, name: &str, command: &str) -> Result<()> {
        self.set_registry_value(
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            name,
            command,
        )
    }

    fn delete_autostart(&self, name: &str) -> Result<()> {
        self.delete_registry_value(r"Software\Microsoft\Windows\CurrentVersion\Run", name)
    }

    fn registered_install_location(&self, app_id: &str) -> Option<PathBuf> {
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{app_id}");
        reg_string_read(HKEY_LOCAL_MACHINE, &key, "InstallLocation")
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
    }

    fn register_uninstall(&self, info: &UninstallInfo) -> Result<String> {
        let root = hive(info.scope);
        let key = format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
            info.app_id
        );
        let set = |name: &str, value: &str| self.set_value_hive(root, &key, name, value, false);
        set("DisplayName", &info.display_name)?;
        set("DisplayVersion", &info.display_version)?;
        set("Publisher", &info.publisher)?;
        set("InstallLocation", &info.install_location.to_string_lossy())?;
        if let Some(icon) = &info.display_icon {
            set("DisplayIcon", icon)?;
        }
        set("UninstallString", &info.uninstall_command)?;
        set("QuietUninstallString", &info.quiet_uninstall_command)?;
        // ModifyPath drives the Settings "Modify" button into repair.
        set(
            "ModifyPath",
            &format!(
                "\"{}\" /repair",
                info.install_location.join("uninstall.exe").display()
            ),
        )?;
        if !info.url.is_empty() {
            set("URLInfoAbout", &info.url)?;
            set("HelpLink", &info.url)?;
        }
        set(
            "InstallDate",
            &crate::timeutil::format_yyyymmdd(crate::timeutil::now_unix()),
        )?;
        // EstimatedSize / NoModify / NoRepair are DWORDs.
        let handle = self.open_key_hive(root, &key)?;
        for (name, size) in [
            (
                "EstimatedSize",
                info.estimated_size_kb.min(u32::MAX as u64) as u32,
            ),
            ("NoModify", 0),
            ("NoRepair", 0),
        ] {
            let name_w = wide(name);
            let status = unsafe {
                RegSetValueExW(
                    handle,
                    PCWSTR(name_w.as_ptr()),
                    0,
                    REG_DWORD,
                    Some(&size.to_le_bytes()),
                )
            };
            if status.0 != 0 {
                unsafe {
                    let _ = RegCloseKey(handle);
                }
                return Err(Error::Install(format!("writing {name} failed: {status:?}")));
            }
        }
        unsafe {
            let _ = RegCloseKey(handle);
        }
        Ok(format!("{}\\{key}", info.scope.hive()))
    }

    fn schedule_delete(&self, path: &Path) {
        // Detached cmd waits for this process to exit, then deletes the
        // running uninstaller and its (by then empty) directory.
        let dir = path.parent().map(|d| d.to_path_buf());
        let script = match &dir {
            Some(d) => format!(
                "ping 127.0.0.1 -n 3 >nul & del /f /q \"{p}\" & ping 127.0.0.1 -n 2 >nul & del /f /q \"{p}\" & rmdir \"{d}\"",
                p = path.display(),
                d = d.display()
            ),
            None => format!(
                "ping 127.0.0.1 -n 3 >nul & del /f /q \"{p}\" & ping 127.0.0.1 -n 2 >nul & del /f /q \"{p}\"",
                p = path.display()
            ),
        };
        // raw_arg is essential: std's normal quoting backslash-escapes the
        // inner quotes around paths, which cmd.exe does not understand, so
        // the del silently targeted a mangled path (found on real Windows
        // CI: uninstall.exe survived). Full System32 path avoids PATH and
        // DLL-search-order surprises in the hardened process.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let cmd = std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join(r"System32\cmd.exe"))
            .unwrap_or_else(|| PathBuf::from("cmd.exe"));
        let _ = std::process::Command::new(cmd)
            .raw_arg("/C")
            .raw_arg(&script)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    fn schedule_dir_cleanup_keep(&self, dir: &Path, keep_user_data: bool) -> bool {
        // Copy this exe out of the install directory into %TEMP% and
        // run the copy detached as the cleanup helper. The helper is
        // not inside the tree it deletes, waits for this process to
        // exit, then retries the whole-tree removal (Explorer handle,
        // cwd lock and AV scans are transient) with a
        // delete-on-reboot fallback. It inherits our elevated token.
        // The old one-shot `cmd del + rmdir` missed whenever any of
        // those locks was present and left the folder behind.
        let Ok(self_exe) = std::env::current_exe() else {
            return false;
        };
        let temp_dir = std::env::temp_dir().join("DropKit");
        if std::fs::create_dir_all(&temp_dir).is_err() {
            return false;
        }
        let helper = temp_dir.join(format!(
            "dropkit-cleanup-{}-{}.exe",
            std::process::id(),
            crate::protocol::random_hex(4)
        ));
        if std::fs::copy(&self_exe, &helper).is_err() {
            return false;
        }
        // CreateProcessW with bInheritHandles=FALSE, not std::process:
        // std spawns with handle inheritance on, so any inheritable
        // handle the parent chain holds (e.g. a shell/Explorer lock
        // on a file in the install tree) would be inherited by the
        // helper and lock the very files it is trying to delete,
        // for its whole retry budget. Found on real Windows CI.
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
        };
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        let helper_w = wide_path(&helper);
        let mut cmdline = wide(&format!(
            "\"{}\" /cleanup-dir=\"{}\" /wait-pid={} /elevated{}",
            helper.display(),
            dir.display(),
            std::process::id(),
            if keep_user_data { " /cleanup-keep" } else { "" }
        ));
        let cwd_w = wide_path(&temp_dir);
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        let spawned = unsafe {
            CreateProcessW(
                PCWSTR(helper_w.as_ptr()),
                PWSTR(cmdline.as_mut_ptr()),
                None,
                None,
                false, // do not inherit handles
                PROCESS_CREATION_FLAGS(CREATE_NO_WINDOW | DETACHED_PROCESS),
                None,
                PCWSTR(cwd_w.as_ptr()),
                &startup,
                &mut info,
            )
        };
        match spawned {
            Ok(()) => {
                unsafe {
                    let _ = CloseHandle(info.hProcess);
                    let _ = CloseHandle(info.hThread);
                }
                true
            }
            Err(_) => false,
        }
    }

    fn current_user_sid(&self) -> Option<String> {
        current_user_sid()
    }

    fn cleanup_user_registry(&self, cleanup: &UserRegistryCleanup) -> Result<()> {
        cleanup_user_registry(cleanup);
        Ok(())
    }

    fn unregister_uninstall_scoped(&self, app_id: &str, scope: InstallScope) -> Result<()> {
        self.delete_registry_key_scoped(
            scope,
            &format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{app_id}"),
        )
    }

    fn native_arch(&self) -> String {
        // PROCESSOR_ARCHITEW6432 is set only for a 32-bit process on
        // 64-bit Windows and carries the native architecture; an
        // x64 process emulated on ARM64 reports ARM64 in
        // PROCESSOR_ARCHITECTURE on current Windows builds.
        let raw = std::env::var("PROCESSOR_ARCHITEW6432")
            .or_else(|_| std::env::var("PROCESSOR_ARCHITECTURE"))
            .unwrap_or_default();
        match raw.to_ascii_uppercase().as_str() {
            "AMD64" => "x64".into(),
            "ARM64" => "arm64".into(),
            _ => match std::env::consts::ARCH {
                "x86_64" => "x64".into(),
                "aarch64" => "arm64".into(),
                other => other.into(),
            },
        }
    }

    fn local_app_data_dir(&self) -> PathBuf {
        self.known_folder(&FOLDERID_LocalAppData)
    }

    fn app_data_dir(&self) -> PathBuf {
        self.known_folder(&FOLDERID_RoamingAppData)
    }

    fn program_data_dir(&self) -> PathBuf {
        self.known_folder(&FOLDERID_ProgramData)
    }

    fn audit_dir(&self, scope: InstallScope) -> PathBuf {
        let dir = match scope {
            InstallScope::Machine => self.program_data_dir().join("DropKit").join("audit"),
            InstallScope::User => self.local_app_data_dir().join("DropKit").join("audit"),
        };
        let _ = std::fs::create_dir_all(&dir);
        if scope == InstallScope::Machine {
            // Administrators + SYSTEM write; ordinary users read.
            let _ = run_tool(
                "icacls.exe",
                &[
                    dir.to_string_lossy().into_owned(),
                    "/inheritance:r".into(),
                    "/grant:r".into(),
                    "Administrators:(OI)(CI)F".into(),
                    "SYSTEM:(OI)(CI)F".into(),
                    "Users:(OI)(CI)R".into(),
                ],
            );
        }
        dir
    }

    fn request_restart(&self) {
        let _ = run_tool("shutdown.exe", &["/r".into(), "/t".into(), "5".into()]);
    }

    fn system_language(&self) -> Option<String> {
        use windows::Win32::Globalization::GetUserDefaultLocaleName;
        let mut buf = [0u16; 85];
        let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
        if len <= 1 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..(len as usize - 1)]))
    }

    fn set_registry_value_scoped(
        &self,
        scope: InstallScope,
        key: &str,
        name: &str,
        value: &str,
    ) -> Result<()> {
        self.set_value_hive(hive(scope), key, name, value, false)
    }

    fn set_registry_typed_scoped(
        &self,
        scope: InstallScope,
        key: &str,
        name: &str,
        value: &str,
        expand: bool,
    ) -> Result<()> {
        // Hook registry values may be DWORD/QWORD in decimal form.
        if let Some(number) = value.strip_prefix("dword:") {
            if let Ok(parsed) = number.parse::<u32>() {
                let handle = self.open_key_hive(hive(scope), key)?;
                let name_w = wide(name);
                let status = unsafe {
                    RegSetValueExW(
                        handle,
                        PCWSTR(name_w.as_ptr()),
                        0,
                        REG_DWORD,
                        Some(&parsed.to_le_bytes()),
                    )
                };
                unsafe {
                    let _ = RegCloseKey(handle);
                }
                if status.0 != 0 {
                    return Err(Error::Install(format!(
                        "writing DWORD {key} [{name}] failed"
                    )));
                }
                return Ok(());
            }
        }
        if let Some(number) = value.strip_prefix("qword:") {
            if let Ok(parsed) = number.parse::<u64>() {
                let handle = self.open_key_hive(hive(scope), key)?;
                let name_w = wide(name);
                let status = unsafe {
                    RegSetValueExW(
                        handle,
                        PCWSTR(name_w.as_ptr()),
                        0,
                        REG_QWORD,
                        Some(&parsed.to_le_bytes()),
                    )
                };
                unsafe {
                    let _ = RegCloseKey(handle);
                }
                if status.0 != 0 {
                    return Err(Error::Install(format!(
                        "writing QWORD {key} [{name}] failed"
                    )));
                }
                return Ok(());
            }
        }
        self.set_value_hive(hive(scope), key, name, value, expand)
    }

    fn get_registry_value_scoped(
        &self,
        scope: InstallScope,
        key: &str,
        name: &str,
    ) -> Option<EnvValue> {
        let handle = reg_open_read(hive(scope), key)?;
        let name_w = wide(name);
        let mut buf = vec![0u16; 8192];
        let mut len = (buf.len() * 2) as u32;
        let mut value_type = REG_VALUE_TYPE::default();
        let status = unsafe {
            RegQueryValueExW(
                handle,
                PCWSTR(name_w.as_ptr()),
                None,
                Some(&mut value_type),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut len),
            )
        };
        unsafe {
            let _ = RegCloseKey(handle);
        }
        if status.0 != 0 {
            return None;
        }
        if value_type == REG_DWORD && len >= 4 {
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, 4) };
            let number = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            return Some(EnvValue {
                value: format!("dword:{number}"),
                expand: false,
            });
        }
        if value_type == REG_QWORD && len >= 8 {
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, 8) };
            let mut raw = [0u8; 8];
            raw.copy_from_slice(bytes);
            return Some(EnvValue {
                value: format!("qword:{}", u64::from_le_bytes(raw)),
                expand: false,
            });
        }
        let units = (len as usize / 2).min(buf.len());
        Some(EnvValue {
            value: String::from_utf16_lossy(&buf[..units])
                .trim_end_matches('\0')
                .to_string(),
            expand: value_type == REG_EXPAND_SZ,
        })
    }

    fn delete_registry_key_scoped(&self, scope: InstallScope, key: &str) -> Result<()> {
        let key_w = wide(key);
        let status = unsafe { RegDeleteTreeW(hive(scope), PCWSTR(key_w.as_ptr())) };
        if status.0 != 0 && status.0 != 2 {
            return Err(Error::Install(format!(
                "RegDeleteTreeW {}\\\\{key} failed: {status:?}",
                scope.hive()
            )));
        }
        Ok(())
    }

    fn delete_registry_value_scoped(
        &self,
        scope: InstallScope,
        key: &str,
        name: &str,
    ) -> Result<()> {
        reg_delete_value(hive(scope), key, name);
        Ok(())
    }

    fn set_autostart_scoped(&self, scope: InstallScope, name: &str, command: &str) -> Result<()> {
        self.set_registry_value_scoped(
            scope,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            name,
            command,
        )
    }

    fn delete_autostart_scoped(&self, scope: InstallScope, name: &str) -> Result<()> {
        self.delete_registry_value_scoped(
            scope,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            name,
        )
    }

    fn registered_install_location_scoped(
        &self,
        app_id: &str,
        scope: InstallScope,
    ) -> Option<PathBuf> {
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{app_id}");
        reg_string_read(hive(scope), &key, "InstallLocation")
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
    }

    fn env_get(&self, scope: InstallScope, name: &str) -> Option<EnvValue> {
        let key = match scope {
            InstallScope::Machine => {
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"
            }
            InstallScope::User => "Environment",
        };
        self.get_registry_value_scoped(scope, key, name)
    }

    fn env_set(&self, scope: InstallScope, name: &str, value: Option<&EnvValue>) -> Result<()> {
        let key = match scope {
            InstallScope::Machine => {
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"
            }
            InstallScope::User => "Environment",
        };
        match value {
            Some(value) => {
                self.set_registry_typed_scoped(scope, key, name, &value.value, value.expand)?;
            }
            None => {
                self.delete_registry_value_scoped(scope, key, name)?;
            }
        }
        // Broadcast so new processes pick the change up.
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
        };
        let environment = wide("Environment");
        unsafe {
            let _ = SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(environment.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                5000,
                None,
            );
        }
        Ok(())
    }

    fn service_query(&self, name: &str) -> Option<ServiceSnapshot> {
        let (ok, query) = run_tool("sc.exe", &["query".into(), name.to_string()]);
        if !ok {
            return None;
        }
        let running = query.contains("RUNNING");
        let (_, qc) = run_tool("sc.exe", &["qc".into(), name.to_string()]);
        let field = |label: &str| -> String {
            qc.lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    if key.trim().eq_ignore_ascii_case(label) {
                        Some(value.trim().to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_default()
        };
        let start_raw = field("START_TYPE");
        let start = if start_raw.contains("DELAYED") {
            "delayed-auto"
        } else if start_raw.contains("AUTO_START") {
            "auto"
        } else if start_raw.contains("DISABLED") {
            "disabled"
        } else {
            "manual"
        }
        .to_string();
        let (_, qdesc) = run_tool("sc.exe", &["qdescription".into(), name.to_string()]);
        let description = qdesc
            .lines()
            .find_map(|line| line.split_once(':').map(|(_, v)| v.trim().to_string()))
            .unwrap_or_default();
        Some(ServiceSnapshot {
            name: name.to_string(),
            display_name: field("DISPLAY_NAME"),
            description,
            binary_path: field("BINARY_PATH_NAME"),
            start,
            account: field("SERVICE_START_NAME"),
            depends_on: field("DEPENDENCIES")
                .split_whitespace()
                .map(|s| s.to_string())
                .collect(),
            failure_restart_ms: None,
            running,
        })
    }

    fn service_create(&self, snapshot: &ServiceSnapshot, password: Option<&str>) -> Result<()> {
        service_write("create", snapshot, password)
    }

    fn service_update(&self, snapshot: &ServiceSnapshot, password: Option<&str>) -> Result<()> {
        service_write("config", snapshot, password)
    }

    fn service_delete(&self, name: &str, stop_timeout_ms: u64) -> Result<bool> {
        let _ = self.service_stop(name, stop_timeout_ms);
        let (ok, out) = run_tool("sc.exe", &["delete".into(), name.to_string()]);
        if ok {
            return Ok(false);
        }
        if out.contains("1072") {
            // Marked for deletion: completes on reboot.
            return Ok(true);
        }
        if out.contains("1060") {
            return Ok(false); // already gone
        }
        Err(Error::Integration(format!(
            "deleting service {name} failed: {out}"
        )))
    }

    fn service_start(&self, name: &str) -> Result<()> {
        let (ok, out) = run_tool("sc.exe", &["start".into(), name.to_string()]);
        if ok || out.contains("1056") {
            return Ok(()); // 1056: already running
        }
        Err(Error::Integration(format!(
            "starting service {name} failed: {out}"
        )))
    }

    fn service_stop(&self, name: &str, stop_timeout_ms: u64) -> Result<()> {
        let (ok, out) = run_tool("sc.exe", &["stop".into(), name.to_string()]);
        if !ok && !out.contains("1062") && !out.contains("1060") {
            return Err(Error::Integration(format!(
                "stopping service {name} failed: {out}"
            )));
        }
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(stop_timeout_ms.max(1));
        while std::time::Instant::now() < deadline {
            match self.service_query(name) {
                Some(snapshot) if snapshot.running => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                _ => return Ok(()),
            }
        }
        Ok(())
    }

    fn firewall_query(&self, registered_name: &str) -> Option<FirewallSnapshot> {
        let (ok, out) = run_tool(
            "netsh.exe",
            &[
                "advfirewall".into(),
                "firewall".into(),
                "show".into(),
                "rule".into(),
                format!("name={registered_name}"),
            ],
        );
        if !ok || out.contains("No rules match") {
            return None;
        }
        let field = |label: &str| -> String {
            out.lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    if key.trim().eq_ignore_ascii_case(label) {
                        Some(value.trim().to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_default()
        };
        let ports = field("LocalPort");
        let program = field("Program");
        Some(FirewallSnapshot {
            registered_name: registered_name.to_string(),
            direction: field("Direction").to_ascii_lowercase(),
            action: field("Action").to_ascii_lowercase(),
            protocol: field("Protocol").to_ascii_lowercase(),
            local_ports: if ports.is_empty() || ports == "Any" {
                None
            } else {
                Some(ports)
            },
            program: if program.is_empty() || program == "Any" {
                None
            } else {
                Some(program)
            },
            profile: field("Profiles").to_ascii_lowercase(),
            enabled: field("Enabled").eq_ignore_ascii_case("Yes"),
        })
    }

    fn firewall_create(&self, snapshot: &FirewallSnapshot) -> Result<()> {
        let mut args = vec![
            "advfirewall".to_string(),
            "firewall".into(),
            "add".into(),
            "rule".into(),
            format!("name={}", snapshot.registered_name),
            format!(
                "dir={}",
                if snapshot.direction == "out" {
                    "out"
                } else {
                    "in"
                }
            ),
            format!("action={}", snapshot.action),
            format!("protocol={}", snapshot.protocol),
            format!("profile={}", snapshot.profile),
            format!("enable={}", if snapshot.enabled { "yes" } else { "no" }),
        ];
        if let Some(ports) = &snapshot.local_ports {
            args.push(format!("localport={ports}"));
        }
        if let Some(program) = &snapshot.program {
            args.push(format!("program={program}"));
        }
        let (ok, out) = run_tool("netsh.exe", &args);
        if ok {
            Ok(())
        } else {
            Err(Error::Integration(format!(
                "creating firewall rule {} failed: {out}",
                snapshot.registered_name
            )))
        }
    }

    fn firewall_delete(&self, registered_name: &str) -> Result<()> {
        let (ok, out) = run_tool(
            "netsh.exe",
            &[
                "advfirewall".into(),
                "firewall".into(),
                "delete".into(),
                "rule".into(),
                format!("name={registered_name}"),
            ],
        );
        if ok || out.contains("No rules match") {
            Ok(())
        } else {
            Err(Error::Integration(format!(
                "deleting firewall rule {registered_name} failed: {out}"
            )))
        }
    }

    fn acquire_operation_lock(&self, app_id: &str, scope: InstallScope) -> Option<Box<dyn Send>> {
        use windows::Win32::System::Threading::CreateMutexW;
        let name = match scope {
            InstallScope::Machine => format!(r"Global\DropKit-{app_id}"),
            InstallScope::User => format!(r"Local\DropKit-{app_id}"),
        };
        let name_w = wide(&name);
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name_w.as_ptr())) }.ok()?;
        // Serialize concurrent operations for the same app+scope: wait
        // up to 120s for the current holder instead of failing fast.
        let wait =
            unsafe { windows::Win32::System::Threading::WaitForSingleObject(handle, 120_000) };
        if wait == windows::Win32::Foundation::WAIT_OBJECT_0
            || wait == windows::Win32::Foundation::WAIT_ABANDONED
        {
            Some(Box::new(MutexGuard(handle)))
        } else {
            unsafe {
                let _ = CloseHandle(handle);
            }
            None
        }
    }

    fn unregister_uninstall(&self, app_id: &str) -> Result<()> {
        self.delete_registry_key(&format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{app_id}"
        ))
    }
}

fn service_write(verb: &str, snapshot: &ServiceSnapshot, password: Option<&str>) -> Result<()> {
    let start = match snapshot.start.as_str() {
        "delayed-auto" => "delayed-auto",
        "manual" => "demand",
        "disabled" => "disabled",
        _ => "auto",
    };
    let mut args = vec![
        verb.to_string(),
        snapshot.name.clone(),
        "binPath=".into(),
        snapshot.binary_path.clone(),
        "start=".into(),
        start.into(),
        "DisplayName=".into(),
        snapshot.display_name.clone(),
    ];
    if !snapshot.account.is_empty() {
        args.push("obj=".into());
        args.push(snapshot.account.clone());
        if let Some(password) = password {
            args.push("password=".into());
            args.push(password.to_string());
        }
    }
    if !snapshot.depends_on.is_empty() {
        args.push("depend=".into());
        args.push(snapshot.depends_on.join("/"));
    }
    let (ok, out) = run_tool("sc.exe", &args);
    if !ok {
        return Err(Error::Integration(format!(
            "{verb} service {} failed: {out}",
            snapshot.name
        )));
    }
    if !snapshot.description.is_empty() {
        let _ = run_tool(
            "sc.exe",
            &[
                "description".into(),
                snapshot.name.clone(),
                snapshot.description.clone(),
            ],
        );
    }
    if let Some(ms) = snapshot.failure_restart_ms {
        let _ = run_tool(
            "sc.exe",
            &[
                "failure".into(),
                snapshot.name.clone(),
                "reset=".into(),
                "86400".into(),
                "actions=".into(),
                format!("restart/{ms}"),
            ],
        );
    }
    Ok(())
}

// ---- Per-user registry trace cleanup (uninstall) ----
//
// DropKit writes only HKLM entries, but Explorer/Windows create HKCU
// traces pointing at the install dir: FileExts OpenWith/UserChoice
// for associations, MuiCache and AppCompat store entries for launched
// executables, FeatureUsage counters, StartupApproved for autostart.
// Uninstall scanners report these as leftovers, so uninstall removes
// the ones that reference this app. When UAC elevation switched to a
// different admin account, HKCU is the admin's hive; the original
// user's SID travels through the relaunch arguments
// (DROPKIT_USER_SID) and that hive is cleaned via HKEY_USERS too.

fn open_reg(root: HKEY, subkey: &str) -> Option<HKEY> {
    let sub_w = wide(subkey);
    let mut handle = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(sub_w.as_ptr()),
            0,
            KEY_READ | KEY_WRITE,
            &mut handle,
        )
    };
    if status.0 == 0 {
        Some(handle)
    } else {
        None
    }
}

fn reg_string_value(root: HKEY, subkey: &str, name: &str) -> Option<String> {
    let handle = open_reg(root, subkey)?;
    let name_w = wide(name);
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegQueryValueExW(
            handle,
            PCWSTR(name_w.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut len),
        )
    };
    unsafe {
        let _ = RegCloseKey(handle);
    }
    if status.0 != 0 {
        return None;
    }
    let units = (len as usize / 2).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..units]);
    Some(text.trim_end_matches('\0').to_string())
}

fn reg_value_names(root: HKEY, subkey: &str) -> Vec<String> {
    let Some(handle) = open_reg(root, subkey) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut index = 0u32;
    loop {
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let status = unsafe {
            RegEnumValueW(
                handle,
                index,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if status.0 != 0 {
            break;
        }
        names.push(String::from_utf16_lossy(&buf[..len as usize]));
        index += 1;
    }
    unsafe {
        let _ = RegCloseKey(handle);
    }
    names
}

fn reg_delete_value(root: HKEY, subkey: &str, name: &str) {
    if let Some(handle) = open_reg(root, subkey) {
        let name_w = wide(name);
        unsafe {
            let _ = RegDeleteValueW(handle, PCWSTR(name_w.as_ptr()));
            let _ = RegCloseKey(handle);
        }
    }
}

fn reg_delete_tree(root: HKEY, subkey: &str) {
    let sub_w = wide(subkey);
    unsafe {
        let _ = RegDeleteTreeW(root, PCWSTR(sub_w.as_ptr()));
    }
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    !needle.is_empty() && haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn cleanup_user_hive(root: HKEY, prefix: &str, cleanup: &UserRegistryCleanup) {
    // prefix is "" for HKCU or "<SID>\" for HKEY_USERS.
    let key = |rel: &str| format!("{prefix}{rel}");
    let install_dir = cleanup.install_dir.to_string_lossy().to_string();

    // Per-user uninstall entry: only when it points at this install
    // directory, so a coexisting other-scope install keeps its
    // registration.
    let uninstall_key = key(&format!(
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
        cleanup.app_id
    ));
    match reg_string_value(root, &uninstall_key, "InstallLocation") {
        // Orphan entry with no location: a trace, not a live install.
        None => reg_delete_tree(root, &uninstall_key),
        Some(location) if location.trim().is_empty() => reg_delete_tree(root, &uninstall_key),
        Some(location)
            if contains_ci(&location, &install_dir)
                || contains_ci(&install_dir, location.trim_end_matches('\\')) =>
        {
            reg_delete_tree(root, &uninstall_key)
        }
        _ => {}
    }

    // Autostart: per-user Run + StartupApproved, only when the
    // command points into this install dir.
    if let Some(name) = &cleanup.autostart_name {
        let run_key = key(r"Software\Microsoft\Windows\CurrentVersion\Run");
        if let Some(cmd) = reg_string_value(root, &run_key, name) {
            if contains_ci(&cmd, &install_dir) {
                reg_delete_value(root, &run_key, name);
            }
        }
        reg_delete_value(
            root,
            &key(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"),
            name,
        );
    }

    // File associations / protocols recorded at install time:
    // Software\Classes\<ext|prog_id|scheme> under HKLM. Mirror them
    // in HKCU only when they reference this install.
    let mut extensions: Vec<String> = Vec::new();
    let mut prog_ids: Vec<String> = Vec::new();
    for recorded in &cleanup.registry_keys {
        let recorded = recorded
            .strip_prefix(r"HKCU\")
            .or_else(|| recorded.strip_prefix(r"HKLM\"))
            .unwrap_or(recorded);
        let Some(rest) = recorded.strip_prefix(r"Software\Classes\") else {
            continue;
        };
        if rest.contains('\\') {
            continue;
        }
        if rest.starts_with('.') {
            extensions.push(rest.to_string());
        } else {
            prog_ids.push(rest.to_string());
        }
    }
    for name in extensions.iter().chain(prog_ids.iter()) {
        let class_key = key(&format!(r"Software\Classes\{name}"));
        let command = reg_string_value(root, &format!(r"{class_key}\shell\open\command"), "");
        let default = reg_string_value(root, &class_key, "");
        let ours = command
            .as_deref()
            .map(|c| contains_ci(c, &install_dir))
            .unwrap_or(false)
            || default
                .as_deref()
                .map(|d| prog_ids.iter().any(|p| p.eq_ignore_ascii_case(d)))
                .unwrap_or(false);
        if ours {
            reg_delete_tree(root, &class_key);
        }
    }
    // Explorer per-extension traces.
    for ext in &extensions {
        let file_exts = key(&format!(
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}"
        ));
        let mut referenced = false;
        for prog in &prog_ids {
            let progids = format!(r"{file_exts}\OpenWithProgids");
            if reg_value_names(root, &progids)
                .iter()
                .any(|n| n.eq_ignore_ascii_case(prog))
            {
                reg_delete_value(root, &progids, prog);
                referenced = true;
            }
        }
        if let Some(choice) = reg_string_value(root, &format!(r"{file_exts}\UserChoice"), "ProgId")
        {
            if prog_ids.iter().any(|p| p.eq_ignore_ascii_case(&choice)) {
                reg_delete_tree(root, &format!(r"{file_exts}\UserChoice"));
                referenced = true;
            }
        }
        let open_with = format!(r"{file_exts}\OpenWithList");
        for name in reg_value_names(root, &open_with) {
            if let Some(value) = reg_string_value(root, &open_with, &name) {
                if prog_ids.iter().any(|p| p.eq_ignore_ascii_case(&value))
                    || contains_ci(&value, &install_dir)
                {
                    reg_delete_value(root, &open_with, &name);
                    referenced = true;
                }
            }
        }
        if referenced {
            // Nothing of ours left under FileExts\<ext>; remove the
            // shell of the key too when it holds no other choices.
            let remaining = reg_value_names(root, &format!(r"{file_exts}\OpenWithProgids")).len()
                + reg_value_names(root, &open_with).len();
            if remaining == 0 {
                reg_delete_tree(root, &file_exts);
            }
        }
    }

    // App Paths entries pointing into the install dir.
    for file in &cleanup.files {
        if let Some(exe) = file.rsplit('/').next() {
            if exe.to_lowercase().ends_with(".exe") {
                for rel in [format!(
                    r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}"
                )] {
                    let app_path = key(&rel);
                    if let Some(target) = reg_string_value(root, &app_path, "") {
                        if contains_ci(&target, &install_dir) {
                            reg_delete_tree(root, &app_path);
                        }
                    }
                }
            }
        }
    }

    // Usage traces keyed by executable path: delete values whose
    // name or data references the install dir.
    for rel in [
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
        r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Compatibility Assistant\Store",
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\AppSwitched",
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\ShowJumpView",
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\FeatureUsage\AppBadgeUpdated",
    ] {
        let trace_key = key(rel);
        for name in reg_value_names(root, &trace_key) {
            if contains_ci(&name, &install_dir) {
                reg_delete_value(root, &trace_key, &name);
            }
        }
    }
}

fn cleanup_user_registry(cleanup: &UserRegistryCleanup) {
    cleanup_user_hive(HKEY_CURRENT_USER, "", cleanup);
    if let Ok(sid) = std::env::var("DROPKIT_USER_SID") {
        if sid.starts_with("S-") {
            cleanup_user_hive(HKEY_USERS, &format!("{sid}\\"), cleanup);
        }
    }
    if cleanup.scope == InstallScope::User {
        return; // never touch the machine registration
    }
    // App Paths is also checked under HKLM (machine-wide entries
    // pointing into the install dir).
    let install_dir = cleanup.install_dir.to_string_lossy().to_string();
    for file in &cleanup.files {
        if let Some(exe) = file.rsplit('/').next() {
            if exe.to_lowercase().ends_with(".exe") {
                let app_path =
                    format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
                if let Some(target) = reg_string_value(HKEY_LOCAL_MACHINE, &app_path, "") {
                    if contains_ci(&target, &install_dir) {
                        reg_delete_tree(HKEY_LOCAL_MACHINE, &app_path);
                    }
                }
            }
        }
    }
}

fn current_user_sid() -> Option<String> {
    use windows::Win32::Foundation::{LocalFree, HANDLE};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return None;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut _),
            needed,
            &mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_text = PWSTR::null();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid_text).is_err() {
            return None;
        }
        let mut len = 0usize;
        while *sid_text.0.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(sid_text.0, len));
        let _ = LocalFree(windows::Win32::Foundation::HLOCAL(sid_text.0 as *mut _));
        Some(sid)
    }
}

// ---- Dependency detection ----
//
// Real probes for [[dependencies]]: framework-package registration
// for the Windows App Runtime, shared-framework directories and
// the dotnet setup registry for .NET, the EdgeUpdate client key
// for WebView2, the VC runtimes key plus System32 DLLs for the
// Visual C++ redistributable, and registry/file rules for custom
// dependencies. A custom dependency without a detection rule is
// Unknown and never blocks the install.

use crate::config::{Dependency, DependencyKind};
use crate::dependencies::{version_at_least, DependencyStatus};

fn reg_open_read(root: HKEY, subkey: &str) -> Option<HKEY> {
    let sub_w = wide(subkey);
    let mut handle = HKEY::default();
    let status = unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), 0, KEY_READ, &mut handle) };
    if status.0 == 0 {
        Some(handle)
    } else {
        None
    }
}

fn reg_string_read(root: HKEY, subkey: &str, name: &str) -> Option<String> {
    let handle = reg_open_read(root, subkey)?;
    let name_w = wide(name);
    let mut buf = vec![0u16; 2048];
    let mut len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegQueryValueExW(
            handle,
            PCWSTR(name_w.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut len),
        )
    };
    unsafe {
        let _ = RegCloseKey(handle);
    }
    if status.0 != 0 {
        return None;
    }
    let units = (len as usize / 2).min(buf.len());
    Some(
        String::from_utf16_lossy(&buf[..units])
            .trim_end_matches('\0')
            .to_string(),
    )
}

fn reg_dword_read(root: HKEY, subkey: &str, name: &str) -> Option<u32> {
    let handle = reg_open_read(root, subkey)?;
    let name_w = wide(name);
    let mut value = 0u32;
    let mut len = 4u32;
    let status = unsafe {
        RegQueryValueExW(
            handle,
            PCWSTR(name_w.as_ptr()),
            None,
            None,
            Some(&mut value as *mut u32 as *mut u8),
            Some(&mut len),
        )
    };
    unsafe {
        let _ = RegCloseKey(handle);
    }
    if status.0 == 0 && len >= 4 {
        Some(value)
    } else {
        None
    }
}

fn reg_subkey_names_read(root: HKEY, subkey: &str) -> Vec<String> {
    let Some(handle) = reg_open_read(root, subkey) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut index = 0u32;
    loop {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                handle,
                index,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };
        if status.0 != 0 {
            break;
        }
        names.push(String::from_utf16_lossy(&buf[..len as usize]));
        index += 1;
    }
    unsafe {
        let _ = RegCloseKey(handle);
    }
    names
}

fn reg_value_names_read(root: HKEY, subkey: &str) -> Vec<String> {
    let Some(handle) = reg_open_read(root, subkey) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut index = 0u32;
    loop {
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let status = unsafe {
            RegEnumValueW(
                handle,
                index,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if status.0 != 0 {
            break;
        }
        names.push(String::from_utf16_lossy(&buf[..len as usize]));
        index += 1;
    }
    unsafe {
        let _ = RegCloseKey(handle);
    }
    names
}

/// Registered Windows App Runtime framework package full names,
/// from both registration stores and the WindowsApps directory.
fn windows_app_runtime_packages() -> Vec<String> {
    let mut names = Vec::new();
    for (hive, key) in [
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Appx\AppxAllUserStore\Applications",
        ),
        (
            HKEY_CURRENT_USER,
            r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages",
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages",
        ),
    ] {
        names.extend(reg_subkey_names_read(hive, key));
    }
    if let Ok(entries) = std::fs::read_dir(r"C:\Program Files\WindowsApps") {
        for entry in entries.flatten() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names
        .into_iter()
        .filter(|name| {
            name.starts_with("Microsoft.WindowsAppRuntime.")
                && !name.starts_with("Microsoft.WindowsAppRuntime.CBS.")
        })
        .collect()
}

/// Version field of a framework package full name:
/// `Microsoft.WindowsAppRuntime.2_2.7.2.0_x64__8wekyb3d8bbwe` -> `2.7.2.0`,
/// older `Microsoft.WindowsAppRuntime.1.8_1.8.5.0_...` -> `1.8.5.0`.
fn framework_package_version(name: &str) -> Option<String> {
    let rest = name.strip_prefix("Microsoft.WindowsAppRuntime.")?;
    let (_name_part, rest) = rest.split_once('_')?;
    let (version, _arch) = rest.split_once('_')?;
    Some(version.to_string())
}

fn satisfied_if(found: Option<String>, dep: &Dependency, what: &str) -> DependencyStatus {
    match (found, &dep.min_version) {
        (Some(version), Some(min)) if !version_at_least(&version, min) => {
            DependencyStatus::Unsatisfied {
                reason: format!("{what} {version} is older than required {min}"),
            }
        }
        (Some(_), _) => DependencyStatus::Satisfied,
        (None, _) => DependencyStatus::Unsatisfied {
            reason: format!("{what} is not installed"),
        },
    }
}

fn expand_path_template(platform: &WindowsPlatform, text: &str) -> PathBuf {
    let mut expanded = text.replace(
        "{ProgramFiles}",
        &platform.program_files_dir().to_string_lossy(),
    );
    // %VAR% expansion against the process environment.
    loop {
        let Some(start) = expanded.find('%') else {
            break;
        };
        let Some(end_rel) = expanded[start + 1..].find('%') else {
            break;
        };
        let end = start + 1 + end_rel;
        let name = &expanded[start + 1..end];
        let value = std::env::var(name).unwrap_or_default();
        expanded = format!("{}{}{}", &expanded[..start], value, &expanded[end + 1..]);
    }
    PathBuf::from(expanded)
}

fn probe_dependency(platform: &WindowsPlatform, dep: &Dependency) -> DependencyStatus {
    match dep.effective_kind() {
        DependencyKind::WindowsAppRuntime => {
            // The Bootstrapper binds one major.minor; a package of
            // a different minor does not satisfy a 2.7 requirement
            // even when its version number is higher.
            let wanted_minor = dep.min_version.as_deref().map(|min| {
                let parts: Vec<&str> = min.split('.').collect();
                if parts.len() >= 2 {
                    format!("{}.{}", parts[0], parts[1])
                } else {
                    min.to_string()
                }
            });
            let found = windows_app_runtime_packages()
                .iter()
                .filter_map(|name| framework_package_version(name))
                .filter(|version| match &wanted_minor {
                    None => true,
                    Some(minor) => {
                        version == minor
                            || version
                                .strip_prefix(minor.as_str())
                                .map(|rest| rest.starts_with('.'))
                                .unwrap_or(false)
                    }
                })
                .max_by(|a, b| {
                    crate::config::compare_versions(a, b).unwrap_or(std::cmp::Ordering::Equal)
                });
            satisfied_if(found, dep, "Windows App Runtime")
        }
        DependencyKind::Dotnet => {
            let framework = dep.framework.as_deref().unwrap_or("Microsoft.NETCore.App");
            let mut versions: Vec<String> = Vec::new();
            let shared = platform
                .program_files_dir()
                .join("dotnet")
                .join("shared")
                .join(framework);
            if let Ok(entries) = std::fs::read_dir(&shared) {
                for entry in entries.flatten() {
                    if entry.path().is_dir() {
                        versions.push(entry.file_name().to_string_lossy().into_owned());
                    }
                }
            }
            let arch = platform.native_arch();
            let key =
                format!(r"SOFTWARE\dotnet\Setup\InstalledVersions\{arch}\sharedfx\{framework}");
            versions.extend(reg_value_names_read(HKEY_LOCAL_MACHINE, &key));
            let found = versions
                .into_iter()
                .filter(|v| crate::dependencies::parse_loose_version(v).is_some())
                .max_by(|a, b| {
                    crate::config::compare_versions(a, b).unwrap_or(std::cmp::Ordering::Equal)
                });
            satisfied_if(found, dep, &format!(".NET ({framework})"))
        }
        DependencyKind::Webview2 => {
            // Evergreen WebView2 runtime registers its version as
            // `pv` under the EdgeUpdate client key (32-bit view on
            // 64-bit Windows, per-machine or per-user).
            const CLIENT: &str =
                r"Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
            let mut found = None;
            for (hive, key) in [
                (
                    HKEY_LOCAL_MACHINE,
                    format!(r"SOFTWARE\WOW6432Node\{CLIENT}"),
                ),
                (HKEY_LOCAL_MACHINE, format!(r"SOFTWARE\{CLIENT}")),
                (HKEY_CURRENT_USER, format!(r"Software\{CLIENT}")),
            ] {
                if let Some(pv) = reg_string_read(hive, &key, "pv") {
                    if !pv.trim().is_empty() && pv.trim() != "0.0.0.0" {
                        found = Some(pv.trim().to_string());
                        break;
                    }
                }
            }
            satisfied_if(found, dep, "Microsoft Edge WebView2 Runtime")
        }
        DependencyKind::Vcredist => {
            let arch = platform.native_arch();
            let key = format!(r"SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\{arch}");
            let installed = reg_dword_read(HKEY_LOCAL_MACHINE, &key, "Installed") == Some(1);
            let version = reg_string_read(HKEY_LOCAL_MACHINE, &key, "Version")
                .map(|v| v.trim().trim_start_matches(['v', 'V']).to_string());
            let system32 = std::env::var_os("SystemRoot")
                .map(|root| PathBuf::from(root).join("System32"))
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32"));
            let dlls_present = system32.join("vcruntime140.dll").exists()
                && system32.join("msvcp140.dll").exists();
            if !installed || !dlls_present {
                return DependencyStatus::Unsatisfied {
                    reason: "Microsoft Visual C++ 2015-2022 Redistributable is not installed"
                        .into(),
                };
            }
            satisfied_if(
                version.or_else(|| Some("14.0".into())),
                dep,
                "Microsoft Visual C++ Redistributable",
            )
        }
        DependencyKind::Custom => {
            if dep.registry_key.is_none() && dep.file_path.is_none() {
                return DependencyStatus::Unknown;
            }
            if let Some(key) = &dep.registry_key {
                let (hive, subkey) = if let Some(rest) = key
                    .strip_prefix(r"HKCU\")
                    .or_else(|| key.strip_prefix(r"HKEY_CURRENT_USER\"))
                {
                    (HKEY_CURRENT_USER, rest)
                } else if let Some(rest) = key
                    .strip_prefix(r"HKLM\")
                    .or_else(|| key.strip_prefix(r"HKEY_LOCAL_MACHINE\"))
                {
                    (HKEY_LOCAL_MACHINE, rest)
                } else {
                    (HKEY_LOCAL_MACHINE, key.as_str())
                };
                let value_name = dep.registry_value_name.as_deref().unwrap_or("");
                match reg_string_read(hive, subkey, value_name) {
                    None => {
                        // A present key with a non-string value still
                        // counts when no content rule was declared.
                        if dep.registry_value_contains.is_none()
                            && dep.min_version.is_none()
                            && reg_open_read(hive, subkey)
                                .map(|handle| unsafe {
                                    let _ = RegCloseKey(handle);
                                })
                                .is_some()
                        {
                            // fall through to file check
                        } else {
                            return DependencyStatus::Unsatisfied {
                                reason: format!("registry value {key} [{value_name}] not found"),
                            };
                        }
                    }
                    Some(value) => {
                        if let Some(needle) = &dep.registry_value_contains {
                            if !value.contains(needle.as_str()) {
                                return DependencyStatus::Unsatisfied {
                                    reason: format!(
                                        "registry value {key} [{value_name}] does not contain '{needle}'"
                                    ),
                                };
                            }
                        }
                        if let Some(min) = &dep.min_version {
                            if !version_at_least(&value, min) {
                                return DependencyStatus::Unsatisfied {
                                    reason: format!(
                                        "registry value {key} [{value_name}] is '{value}', older than required {min}"
                                    ),
                                };
                            }
                        }
                    }
                }
            }
            if let Some(file_path) = &dep.file_path {
                let path = expand_path_template(platform, file_path);
                if !path.exists() {
                    return DependencyStatus::Unsatisfied {
                        reason: format!("required file {} not found", path.display()),
                    };
                }
            }
            DependencyStatus::Satisfied
        }
    }
}

/// Is a process running whose image is the app's main executable
/// (or, without `main_exe`, any executable under the install
/// directory except the uninstaller)? Used by the GUI update
/// wizard to prompt the user to close the app before updating.
/// Processes that cannot be queried (other users, protected) are
/// skipped, never treated as running.
pub fn process_running_from(install_dir: &Path, main_exe: Option<&str>) -> bool {
    let dir = install_dir
        .canonicalize()
        .unwrap_or_else(|_| install_dir.to_path_buf());
    let dir_text = dir.to_string_lossy().trim_end_matches('\\').to_lowercase();
    let main_text = main_exe.filter(|m| !m.trim().is_empty()).map(|m| {
        dir.join(m.replace('/', "\\"))
            .to_string_lossy()
            .to_lowercase()
    });
    let mut pids = vec![0u32; 4096];
    let mut needed = 0u32;
    let ok = unsafe {
        EnumProcesses(
            pids.as_mut_ptr(),
            (pids.len() * std::mem::size_of::<u32>()) as u32,
            &mut needed,
        )
    };
    if ok.is_err() {
        return false;
    }
    let count = (needed as usize / std::mem::size_of::<u32>()).min(pids.len());
    let own = unsafe { GetCurrentProcessId() };
    for &pid in &pids[..count] {
        if pid == 0 || pid == own {
            continue;
        }
        let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            Ok(handle) => handle,
            Err(_) => continue,
        };
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let queried = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        };
        unsafe {
            let _ = CloseHandle(handle);
        }
        if queried.is_err() {
            continue;
        }
        let image = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
        // canonicalize() yields \\?\ paths; process images do not.
        let image = image.strip_prefix(r"\\?\").unwrap_or(&image).to_string();
        let dir_plain = dir_text.strip_prefix(r"\\?\").unwrap_or(&dir_text);
        match &main_text {
            Some(main) => {
                let main_plain = main.strip_prefix(r"\\?\").unwrap_or(main);
                if image == main_plain {
                    return true;
                }
            }
            None => {
                if image.starts_with(&format!("{dir_plain}\\"))
                    && !image.ends_with(r"\uninstall.exe")
                {
                    return true;
                }
            }
        }
    }
    false
}
