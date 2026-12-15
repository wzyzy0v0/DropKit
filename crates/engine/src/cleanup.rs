//! Post-uninstall directory cleanup helper.
//!
//! The running `uninstall.exe` lives inside the install directory, so
//! it cannot delete itself or its folder on Windows. The old approach
//! (a detached `cmd` running one `del` + one `rmdir`) failed in the
//! field: Explorer holding the folder open, the shell's current
//! directory being the install dir, or an antivirus scan locking the
//! exe for a few seconds each made the single attempt miss, and the
//! empty folder (or the exe) stayed behind forever while uninstall
//! reported success.
//!
//! The robust path: the uninstaller copies itself to `%TEMP%\DropKit`,
//! spawns that copy detached with `/cleanup-dir=<dir> /wait-pid=<pid>`
//! (see `Platform::schedule_dir_cleanup`), and exits. The helper waits
//! for the parent to die, then retries deleting the whole tree for up
//! to a minute (handles and AV locks are transient). If something is
//! still locked after that, every remaining file and directory is
//! registered with `MoveFileEx(MOVEFILE_DELAY_UNTIL_REBOOT)` so
//! Windows removes it at next boot, and the outcome is written to
//! `%TEMP%\DropKit\cleanup.log` instead of being silently dropped.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long the helper keeps retrying before falling back to
/// delete-on-reboot registration.
const RETRY_BUDGET: Duration = Duration::from_secs(60);
const RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Refuse obviously wrong targets: a drive root, a top-level folder,
/// or well-known system locations. The helper only ever receives the
/// install directory the uninstaller just emptied, but it runs
/// elevated, so it re-checks rather than trusting its command line.
pub fn is_safe_cleanup_dir(dir: &Path) -> bool {
    // String-based so the guard behaves the same in Linux unit tests
    // (where Path does not split on backslashes) as on Windows.
    let text = dir.to_string_lossy().replace('/', "\\");
    let is_absolute = text.starts_with("\\\\")
        || (text.len() >= 3 && text.as_bytes()[1] == b':' && text.as_bytes()[2] == b'\\')
        || text.starts_with('\\');
    if !is_absolute {
        return false;
    }
    let components: Vec<String> = text
        .split('\\')
        .filter(|c| !c.is_empty())
        .map(|c| c.to_lowercase())
        .collect();
    // Need at least <root>\\<parent>\\<dir>: never a drive root or a
    // direct child of one (e.g. C:\\Program Files itself).
    if components.len() < 3 {
        return false;
    }
    const FORBIDDEN: &[&str] = &[
        "windows",
        "program files",
        "program files (x86)",
        "programdata",
        "users",
        "system32",
    ];
    let last = components.last().map(String::as_str).unwrap_or("");
    if FORBIDDEN.contains(&last) {
        return false;
    }
    let joined = components.join("\\");
    !joined.contains("windows\\system32")
}

fn clear_readonly(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
    if path.is_dir() {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                clear_readonly(&entry.path());
            }
        }
    }
}

/// One deletion attempt: clear readonly flags, remove the tree, and
/// report whether the directory is actually gone (not just whether
/// the call returned Ok).
fn try_remove_tree(dir: &Path) -> bool {
    if !dir.exists() {
        return true;
    }
    clear_readonly(dir);
    let _ = std::fs::remove_dir_all(dir);
    if !dir.exists() {
        return true;
    }
    // remove_dir_all stops at the first locked file; delete what we
    // can file by file so a single locked exe does not protect the
    // rest of the tree, then prune empty directories deepest-first.
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    collect_tree(dir, &mut files, &mut dirs);
    for file in &files {
        clear_readonly(file);
        let _ = std::fs::remove_file(file);
    }
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in &dirs {
        let _ = std::fs::remove_dir(d);
    }
    let _ = std::fs::remove_dir(dir);
    !dir.exists()
}

fn collect_tree(dir: &Path, files: &mut Vec<PathBuf>, dirs: &mut Vec<PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path.clone());
                collect_tree(&path, files, dirs);
            } else {
                files.push(path);
            }
        }
    }
}

/// Register every remaining path for deletion at next reboot.
/// Returns how many paths were registered. Windows only; elsewhere
/// this is a no-op (the retry loop is the whole story off Windows).
fn schedule_delete_on_reboot(dir: &Path) -> usize {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        collect_tree(dir, &mut files, &mut dirs);
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        let mut count = 0;
        for path in files
            .iter()
            .chain(dirs.iter())
            .chain([dir.to_path_buf()].iter())
        {
            let wide: Vec<u16> = OsString::from(path).encode_wide().chain([0]).collect();
            let ok = unsafe {
                MoveFileExW(
                    PCWSTR(wide.as_ptr()),
                    PCWSTR::null(),
                    MOVEFILE_DELAY_UNTIL_REBOOT,
                )
            }
            .is_ok();
            if ok {
                count += 1;
            }
        }
        count
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        0
    }
}

/// Register specific paths for deletion at next reboot (keep-data
/// cleanup fallback). Windows only; elsewhere a no-op.
fn schedule_delete_paths(paths: &[PathBuf]) -> usize {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
        let mut count = 0;
        for path in paths.iter().filter(|p| p.exists()) {
            let wide: Vec<u16> = OsString::from(path).encode_wide().chain([0]).collect();
            let ok = unsafe {
                MoveFileExW(
                    PCWSTR(wide.as_ptr()),
                    PCWSTR::null(),
                    MOVEFILE_DELAY_UNTIL_REBOOT,
                )
            }
            .is_ok();
            if ok {
                count += 1;
            }
        }
        count
    }
    #[cfg(not(windows))]
    {
        let _ = paths;
        0
    }
}

fn wait_for_pid(pid: u32) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                // Parent should exit within seconds; cap the wait so a
                // reused PID cannot hang the helper forever.
                let _ = WaitForSingleObject(handle, 30_000);
                let _ = CloseHandle(handle);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if !Path::new(&format!("/proc/{pid}")).exists() {
                return;
            }
            std::thread::sleep(RETRY_INTERVAL);
        }
    }
}

fn log_line(message: &str) {
    let dir = std::env::temp_dir().join("DropKit");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("cleanup.log"))
    {
        use std::io::Write;
        let _ = writeln!(file, "{message}");
    }
}

/// Keep-user-data variant: remove only the uninstaller itself and
/// the `.dropkit` state dir, prune directories that become empty,
/// and leave every other file (user data) untouched. Success means
/// uninstall.exe and .dropkit are gone; the folder itself may stay.
fn try_remove_known(dir: &Path) -> bool {
    let exe = dir.join("uninstall.exe");
    let state = dir.join(".dropkit");
    clear_readonly(&exe);
    let _ = std::fs::remove_file(&exe);
    if state.exists() {
        clear_readonly(&state);
        let _ = std::fs::remove_dir_all(&state);
    }
    fn prune(dir: &Path) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    prune(&path);
                    let _ = std::fs::remove_dir(&path);
                }
            }
        }
    }
    prune(dir);
    let _ = std::fs::remove_dir(dir);
    !exe.exists() && !state.exists()
}

/// Entry point for the detached helper (`/cleanup-dir=... /wait-pid=...`).
/// Returns 0 when the directory is gone, 3010 when deletion was
/// registered for next reboot, 1 when the target was refused.
/// With `keep_user_data`, only uninstall.exe + .dropkit are removed.
pub fn run_cleanup(dir: &Path, wait_pid: u32, keep_user_data: bool) -> i32 {
    if !is_safe_cleanup_dir(dir) {
        log_line(&format!("cleanup refused unsafe dir: {}", dir.display()));
        return 1;
    }
    wait_for_pid(wait_pid);
    let deadline = Instant::now() + RETRY_BUDGET;
    loop {
        let done = if keep_user_data {
            try_remove_known(dir)
        } else {
            try_remove_tree(dir)
        };
        if done {
            log_line(&format!("cleanup removed {}", dir.display()));
            return 0;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(RETRY_INTERVAL);
    }
    let registered = if keep_user_data {
        // Only register our own leftovers, never user files.
        schedule_delete_paths(&[dir.join("uninstall.exe"), dir.join(".dropkit")])
    } else {
        schedule_delete_on_reboot(dir)
    };
    log_line(&format!(
        "cleanup could not remove {} after retries; registered {registered} path(s) for delete-on-reboot",
        dir.display()
    ));
    if registered > 0 {
        3010
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_dir_guard() {
        assert!(is_safe_cleanup_dir(Path::new(
            r"C:\Program Files\Hello App"
        )));
        assert!(!is_safe_cleanup_dir(Path::new(r"C:\")));
        assert!(!is_safe_cleanup_dir(Path::new(r"C:\Program Files")));
        assert!(!is_safe_cleanup_dir(Path::new(r"C:\Windows")));
        assert!(!is_safe_cleanup_dir(Path::new("relative\\dir")));
    }

    #[test]
    fn cleanup_removes_tree() {
        let root =
            std::env::temp_dir().join(format!("dropkit-cleanup-test-{}", std::process::id()));
        let dir = root.join("app");
        std::fs::create_dir_all(dir.join(".dropkit")).unwrap();
        std::fs::write(dir.join("uninstall.exe"), b"x").unwrap();
        std::fs::write(dir.join(".dropkit/state.json"), b"{}").unwrap();
        assert_eq!(run_cleanup(&dir, 0, false), 0);
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
