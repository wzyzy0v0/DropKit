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
    HKEY_USERS, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW,
    WaitForSingleObject, INFINITE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_ProgramFiles, FOLDERID_PublicDesktop, IShellLinkW,
    IsUserAnAdmin, SHGetKnownFolderPath, ShellExecuteExW, ShellLink, KF_FLAG_DEFAULT,
    SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::config::ShortcutLocation;
use crate::error::{Error, Result};
use crate::platform::{Platform, UninstallInfo, UserRegistryCleanup};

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
        let matches = |name: &str| -> bool {
            if name.starts_with("Microsoft.WindowsAppRuntime.CBS.") {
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
        let dir = match location {
            ShortcutLocation::Desktop => self.known_folder(&FOLDERID_PublicDesktop),
            ShortcutLocation::StartMenu => self.known_folder(&FOLDERID_CommonPrograms),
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
        let key = format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
            info.app_id
        );
        self.set_registry_value(&key, "DisplayName", &info.display_name)?;
        self.set_registry_value(&key, "DisplayVersion", &info.display_version)?;
        self.set_registry_value(&key, "Publisher", &info.publisher)?;
        self.set_registry_value(
            &key,
            "InstallLocation",
            &info.install_location.to_string_lossy(),
        )?;
        if let Some(icon) = &info.display_icon {
            self.set_registry_value(&key, "DisplayIcon", icon)?;
        }
        self.set_registry_value(&key, "UninstallString", &info.uninstall_command)?;
        self.set_registry_value(&key, "QuietUninstallString", &info.quiet_uninstall_command)?;
        // EstimatedSize is a DWORD in KB.
        let handle = self.open_key(&key)?;
        let name_w = wide("EstimatedSize");
        let size = info.estimated_size_kb.min(u32::MAX as u64) as u32;
        let status = unsafe {
            windows::Win32::System::Registry::RegSetValueExW(
                handle,
                PCWSTR(name_w.as_ptr()),
                0,
                windows::Win32::System::Registry::REG_DWORD,
                Some(&size.to_le_bytes()),
            )
        };
        unsafe {
            let _ = RegCloseKey(handle);
        }
        if status.0 != 0 {
            return Err(Error::Install(format!(
                "writing EstimatedSize failed: {status:?}"
            )));
        }
        Ok(key)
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

    fn unregister_uninstall(&self, app_id: &str) -> Result<()> {
        self.delete_registry_key(&format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{app_id}"
        ))
    }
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

    // Per-user uninstall entry (DropKit registers HKLM only, but
    // other tools / earlier versions may have left one here).
    reg_delete_tree(
        root,
        &key(&format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
            cleanup.app_id
        )),
    );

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
            for arch in ["x64", "arm64"] {
                let key =
                    format!(r"SOFTWARE\dotnet\Setup\InstalledVersions\{arch}\sharedfx\{framework}");
                versions.extend(reg_value_names_read(HKEY_LOCAL_MACHINE, &key));
            }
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
            const KEY: &str = r"SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64";
            let installed = reg_dword_read(HKEY_LOCAL_MACHINE, KEY, "Installed") == Some(1);
            let version = reg_string_read(HKEY_LOCAL_MACHINE, KEY, "Version")
                .map(|v| v.trim().trim_start_matches(['v', 'V']).to_string());
            let system32 = std::env::var_os("SystemRoot")
                .map(|root| PathBuf::from(root).join("System32"))
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32"));
            let dlls_present = system32.join("vcruntime140.dll").exists()
                && system32.join("msvcp140.dll").exists();
            if !installed || !dlls_present {
                return DependencyStatus::Unsatisfied {
                    reason: "Microsoft Visual C++ 2015-2022 Redistributable (x64) is not installed"
                        .into(),
                };
            }
            satisfied_if(
                version.or_else(|| Some("14.0".into())),
                dep,
                "Microsoft Visual C++ Redistributable (x64)",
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
