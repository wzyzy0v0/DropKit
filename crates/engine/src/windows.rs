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
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_ProgramFiles, FOLDERID_PublicDesktop, IShellLinkW,
    IsUserAnAdmin, SHGetKnownFolderPath, ShellExecuteExW, ShellLink, KF_FLAG_DEFAULT,
    SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::config::ShortcutLocation;
use crate::error::{Error, Result};
use crate::platform::{Platform, UninstallInfo};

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

    fn unregister_uninstall(&self, app_id: &str) -> Result<()> {
        self.delete_registry_key(&format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{app_id}"
        ))
    }
}
