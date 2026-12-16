//! DropKit setup stub: thin shell over the engine.
//!
//! Dispatch:
//! - `/worker` (internal): elevated worker for the GUI coordinator.
//! - `/silent`, `/verysilent`: Phase 1 console path, unchanged
//!   behaviour and exit codes.
//! - `/uninstall` without `/silent`: graphical uninstall wizard
//!   (confirm -> progress -> done), same skeleton as install.
//! - otherwise: graphical wizard (WinUI front end if packed and the
//!   Windows App Runtime is present, native fallback wizard otherwise),
//!   unless `[ui] mode = "none"`. Off Windows the GUI path degrades to
//!   the console install so Linux tests keep working.
//!
//! Windows subsystem is `windows`, not `console`: a console-subsystem
//! stub makes Windows create a black console window on every
//! double-click / Settings-uninstall / elevated-worker launch, which
//! then has to be hidden after the fact (the flash users saw). GUI
//! paths now never get a console. CLI paths (`/silent`, `/help`,
//! console install/uninstall) call `attach_parent_console` first so
//! output still lands in the invoking terminal; when stdout is
//! already redirected (CI capture) it is left untouched.

#![cfg_attr(windows, windows_subsystem = "windows")]

// Used by the Windows fallback wizard; on other platforms only its
// unit tests exercise it.
#[cfg_attr(not(windows), allow(dead_code))]
mod strings;

#[cfg(windows)]
mod coordinator;
#[cfg(windows)]
mod fallback;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod worker;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode as ProcExit;

#[cfg(windows)]
use engine::InstalledState;
use engine::{
    apply_update, check_update, default_platform, install, parse_args, resolve_install_dir,
    run_cleanup, uninstall, Error, ExitCode, InstallOptions, InstallerArgs, Package, Platform,
    UiMode, HELP,
};
#[cfg(windows)]
use engine::{check_update_with_timeout, detect_existing_install, main_process_running};

/// Attach to the parent process console for CLI output. No-op when
/// stdout is already a valid handle (terminal inherited it, or it is
/// redirected to a pipe/file by CI) and off Windows. When the stub
/// was double-clicked there is no parent console and this fails
/// quietly, which is fine: GUI paths never call it.
#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_OUTPUT_HANDLE,
    };
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE).unwrap_or(HANDLE::default());
        if !out.is_invalid() && !out.0.is_null() {
            return; // already have somewhere to print
        }
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        // AttachConsole fills in std handles that were null; make
        // sure both output handles point at the console.
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let handle = GetStdHandle(which).unwrap_or(HANDLE::default());
            if handle.is_invalid() || handle.0.is_null() {
                let conout: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
                let file = windows::Win32::Storage::FileSystem::CreateFileW(
                    windows::core::PCWSTR(conout.as_ptr()),
                    windows::Win32::Storage::FileSystem::FILE_GENERIC_WRITE.0,
                    windows::Win32::Storage::FileSystem::FILE_SHARE_WRITE,
                    None,
                    windows::Win32::Storage::FileSystem::OPEN_EXISTING,
                    windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                );
                if let Ok(file) = file {
                    let _ = SetStdHandle(which, file);
                }
            }
        }
    }
}

#[cfg(not(windows))]
fn attach_parent_console() {}

fn main() -> ProcExit {
    let platform = default_platform();
    platform.harden_dll_search();

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut args = match parse_args(raw_args) {
        Ok(a) => a,
        Err(e) => {
            attach_parent_console();
            eprintln!("{e}");
            return ProcExit::from(e.exit_code() as u8);
        }
    };
    // Running as uninstall.exe (the copy placed in the install dir)
    // implies uninstall mode, matching user expectations. The worker
    // copy is never named uninstall.exe, but guard anyway.
    if !args.uninstall && !args.worker && !args.update && !args.check_update {
        if let Ok(exe) = std::env::current_exe() {
            if exe.file_stem().map(|s| s == "uninstall").unwrap_or(false) {
                args.uninstall = true;
            }
        }
    }
    if let Some(sid) = &args.user_sid {
        std::env::set_var("DROPKIT_USER_SID", sid);
    }
    if args.help {
        attach_parent_console();
        print!("{HELP}");
        return ProcExit::SUCCESS;
    }

    // Detached post-uninstall cleanup helper (copy of this exe in
    // %TEMP%): waits for the uninstaller to exit, then removes the
    // install directory tree with retries. No payload, no GUI, no
    // elevation prompt (inherits the uninstaller's token).
    if let Some(dir) = &args.cleanup_dir {
        let code = run_cleanup(dir, args.wait_pid.unwrap_or(0), args.cleanup_keep);
        std::process::exit(code);
    }

    if args.worker {
        return run_worker_mode(&args, platform.as_ref());
    }

    if args.check_update {
        // Read-only query: no elevation, no GUI, always prints.
        return run_check_update(&args, platform.as_ref());
    }
    if (args.update && args.uninstall) || (args.check_update && args.uninstall) {
        attach_parent_console();
        eprintln!("invalid arguments: /update and /check-update cannot combine with /uninstall");
        return ProcExit::from(ExitCode::InvalidArgs as u8);
    }

    if !args.silent {
        // Graphical path candidate (install, or uninstall wizard when
        // /uninstall came from Settings / uninstall.exe double-click).
        // The manifest decides: `[ui] mode = "none"` means console.
        // Reading the package first also means an unpackaged stub
        // errors before any UAC prompt.
        match std::env::current_exe()
            .map_err(Error::from)
            .and_then(|exe| Package::open(&exe))
        {
            Ok(package) => {
                if package.manifest.spec.ui.mode != UiMode::None {
                    #[cfg(windows)]
                    {
                        let mode = if args.uninstall {
                            let dir = uninstall_dir(&args);
                            match dir
                                .as_ref()
                                .and_then(|d| InstalledState::load(d).map(|s| (d.clone(), s)))
                            {
                                Some((dir, state)) => {
                                    // No process may sit inside the
                                    // install directory while it is
                                    // deleted: relaunch the coordinator
                                    // from %TEMP% (NSIS-style) and let
                                    // this copy exit. The worker then
                                    // also runs from %TEMP%, and the
                                    // cleanup helper can remove the
                                    // whole tree, folder-open included.
                                    if !args.gui_relocated {
                                        if let Some(code) = relocate_gui_uninstall(&args, &dir) {
                                            std::process::exit(code);
                                        }
                                    }
                                    coordinator::GuiMode::Uninstall { dir, state }
                                }
                                // No install state: fall through to the
                                // console path for the same error/exit
                                // code as before.
                                None => {
                                    drop(package);
                                    return run_console(&args, platform.as_ref());
                                }
                            }
                        } else if args.update {
                            // Explicit GUI update: check the feed
                            // first; a failed check is reported on
                            // the console with its exit code, an
                            // up-to-date install still opens the
                            // wizard saying so.
                            match gui_update_mode(&args, &package, platform.as_ref(), false) {
                                Ok(mode) => mode,
                                Err(e) => {
                                    attach_parent_console();
                                    eprintln!("error: {e}");
                                    std::process::exit(e.exit_code() as i32);
                                }
                            }
                        } else {
                            // Existing install: locate it (registry
                            // InstallLocation, then default dir) so
                            // the wizard defaults to the old
                            // directory, and offer a feed update
                            // in the wizard when one is newer.
                            // The opportunistic check is time-boxed
                            // and never blocks the install wizard.
                            let spec = &package.manifest.spec;
                            let existing = match &args.dir {
                                Some(dir) => InstalledState::load(dir)
                                    .filter(|state| state.app_id == spec.app.id)
                                    .map(|state| engine::ExistingInstall {
                                        dir: dir.clone(),
                                        version: state.version,
                                    }),
                                None => detect_existing_install(spec, platform.as_ref()),
                            };
                            let mut mode = coordinator::GuiMode::Install {
                                existing_version: existing.as_ref().map(|e| e.version.clone()),
                            };
                            if existing.is_some()
                                && spec
                                    .update
                                    .as_ref()
                                    .map(|u| u.enabled && u.feed_url.is_some())
                                    .unwrap_or(false)
                            {
                                if let Ok(update_mode) =
                                    gui_update_mode(&args, &package, platform.as_ref(), true)
                                {
                                    if matches!(
                                        &update_mode,
                                        coordinator::GuiMode::Update { update, .. }
                                            if update.new_version != update.installed_version
                                    ) {
                                        mode = update_mode;
                                    }
                                }
                            }
                            mode
                        };
                        let code = coordinator::run_gui(package, platform.as_ref(), &args, mode);
                        std::process::exit(code);
                    }
                    #[cfg(not(windows))]
                    {
                        drop(package);
                        // Fall through to the console path below.
                    }
                }
            }
            Err(e) => {
                if args.uninstall {
                    // Uninstall must work even if the payload is
                    // damaged: the console path only needs state.json.
                    return run_console(&args, platform.as_ref());
                }
                attach_parent_console();
                eprintln!("error: {e}");
                std::process::exit(e.exit_code() as i32);
            }
        }
    }

    run_console(&args, platform.as_ref())
}

fn run_worker_mode(args: &InstallerArgs, platform: &dyn Platform) -> ProcExit {
    let (Some(pipe), Some(token)) = (&args.pipe, &args.token) else {
        eprintln!("invalid arguments: /worker requires /pipe=NAME and /token=HEX");
        return ProcExit::from(ExitCode::InvalidArgs as u8);
    };
    #[cfg(windows)]
    {
        let code = worker::run_worker(pipe, token, platform);
        std::process::exit(code);
    }
    #[cfg(not(windows))]
    {
        let _ = (pipe, token, platform);
        eprintln!("worker mode is only supported on Windows");
        ProcExit::from(ExitCode::InvalidArgs as u8)
    }
}

/// Install directory for uninstall: explicit /dir, or the directory
/// this uninstall.exe lives in.
#[cfg(windows)]
fn uninstall_dir(args: &InstallerArgs) -> Option<PathBuf> {
    match &args.dir {
        Some(d) => Some(d.clone()),
        None => std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf())),
    }
}

/// Copy this exe to %TEMP% and relaunch the GUI uninstall from
/// there. Returns Some(exit code) when the relaunch was spawned
/// (this process should exit), None to run in place (copy/spawn
/// failed; the cleanup helper retry loop still covers deletion).
#[cfg(windows)]
fn relocate_gui_uninstall(args: &InstallerArgs, dir: &std::path::Path) -> Option<i32> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe().ok()?;
    // Only needed when we actually live inside the install dir.
    let parent = exe.parent()?;
    let same = parent
        .canonicalize()
        .ok()
        .zip(dir.canonicalize().ok())
        .map(|(a, b)| a == b)
        .unwrap_or(false);
    if !same {
        return None;
    }
    let temp_dir = std::env::temp_dir()
        .join("DropKit")
        .join(format!("gui-uninstall-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).ok()?;
    let copy = temp_dir.join("uninstall.exe");
    std::fs::copy(&exe, &copy).ok()?;
    let mut cmd = std::process::Command::new(&copy);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .arg("/uninstall")
        .arg(format!("/dir={}", dir.display()))
        .arg("/gui-relocated")
        .current_dir(&temp_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(log) = &args.log {
        cmd.arg(format!("/log={}", log.display()));
    }
    cmd.spawn().ok()?;
    Some(0)
}

/// Install directory for update modes: explicit /dir, the folder
/// this exe lives in when it is the installed uninstall.exe, or the
/// package's default install directory.
/// Build the GUI update mode: locate the install, check the feed
/// (time-boxed when `opportunistic`, i.e. the wizard-open check),
/// and package the offer for the wizard.
#[cfg(windows)]
fn gui_update_mode(
    args: &InstallerArgs,
    package: &Package,
    platform: &dyn Platform,
    opportunistic: bool,
) -> engine::Result<coordinator::GuiMode> {
    let spec = &package.manifest.spec;
    let exe = std::env::current_exe().ok();
    let dir = update_install_dir(args, spec, platform, exe.as_deref());
    let state = InstalledState::load(&dir).ok_or_else(|| {
        Error::InvalidArgs(format!(
            "no DropKit install found at {} (missing .dropkit/state.json)",
            dir.display()
        ))
    })?;
    let mut log = |_: &str| {};
    let check = if opportunistic {
        check_update_with_timeout(spec, &dir, args.feed.as_deref(), 6, &mut log)?
    } else {
        check_update(spec, &dir, args.feed.as_deref(), &mut log)?
    };
    let (new_version, notes_url) = match &check.available {
        Some(release) => (
            release.version.clone(),
            release.notes_url.clone().unwrap_or_default(),
        ),
        None => (state.version.clone(), String::new()),
    };
    let running_app = main_process_running(&dir, spec.app.main_exe.as_deref());
    Ok(coordinator::GuiMode::Update {
        dir,
        state: state.clone(),
        feed: args.feed.clone(),
        update: engine::protocol::InitUpdate {
            installed_version: state.version.clone(),
            new_version,
            notes_url,
            running_app,
        },
    })
}

fn update_install_dir(
    args: &InstallerArgs,
    spec: &engine::InstallerSpec,
    platform: &dyn Platform,
    self_exe: Option<&std::path::Path>,
) -> PathBuf {
    if let Some(dir) = &args.dir {
        return dir.clone();
    }
    if let Some(exe) = self_exe {
        if exe.file_stem().map(|s| s == "uninstall").unwrap_or(false) {
            if let Some(parent) = exe.parent() {
                return parent.to_path_buf();
            }
        }
    }
    // Existing install location (registry, then default dir),
    // so /update finds a non-default install on its own.
    resolve_install_dir(spec, platform, None)
}

fn run_check_update(args: &InstallerArgs, platform: &dyn Platform) -> ProcExit {
    attach_parent_console();
    let result: engine::Result<()> = (|| {
        if args.uninstall {
            return Err(Error::InvalidArgs(
                "/check-update cannot combine with /uninstall".into(),
            ));
        }
        let exe = std::env::current_exe().map_err(Error::from)?;
        let package = Package::open(&exe)?;
        let spec = &package.manifest.spec;
        let dir = update_install_dir(args, spec, platform, Some(&exe));
        let mut log_file: Option<std::fs::File> = None;
        if let Some(log_path) = &args.log {
            log_file = Some(std::fs::File::create(log_path)?);
        }
        let mut log = |msg: &str| {
            println!("{msg}");
            if let Some(f) = log_file.as_mut() {
                let _ = writeln!(f, "{msg}");
            }
        };
        check_update(spec, &dir, args.feed.as_deref(), &mut log).map(|_| ())
    })();
    match result {
        Ok(()) => ProcExit::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(e.exit_code() as i32);
        }
    }
}

/// Phase 1 path: elevate if needed, then install/uninstall with
/// console (or silent) logging. Behaviour and exit codes unchanged.
fn run_console(args: &InstallerArgs, platform: &dyn Platform) -> ProcExit {
    attach_parent_console();
    // Per-machine install: elevate first, before touching anything.
    // The /elevated marker prevents an elevation loop if the relaunched
    // process still reports non-admin.
    if !platform.is_admin() {
        if args.elevated {
            eprintln!("still not running as administrator after elevation");
            return ProcExit::from(ExitCode::ElevationFailed as u8);
        }
        return match platform.elevate_and_rerun() {
            Ok(code) => ProcExit::from(code.clamp(0, 255) as u8),
            Err(e) => {
                eprintln!("{e}");
                ProcExit::from(e.exit_code() as u8)
            }
        };
    }

    let mut log_file: Option<std::fs::File> = None;
    if let Some(log_path) = &args.log {
        match std::fs::File::create(log_path) {
            Ok(f) => log_file = Some(f),
            Err(e) => {
                eprintln!("cannot create log file {}: {e}", log_path.display());
                return ProcExit::from(ExitCode::GenericFailure as u8);
            }
        }
    }
    let silent = args.silent;
    let mut log = |msg: &str| {
        if !silent {
            println!("{msg}");
        }
        if let Some(f) = log_file.as_mut() {
            let _ = writeln!(f, "{msg}");
        }
    };

    let self_exe = std::env::current_exe().ok();
    let result: engine::Result<()> = (|| {
        if args.update {
            let exe = self_exe
                .clone()
                .ok_or_else(|| Error::Payload("cannot locate own executable".into()))?;
            let package = Package::open(&exe)?;
            let spec = &package.manifest.spec;
            let dir = update_install_dir(args, spec, platform, self_exe.as_deref());
            apply_update(spec, &dir, platform, args.feed.as_deref(), &mut log).map(|_| ())
        } else if args.uninstall {
            // Uninstall needs the install dir: explicit /dir, or the
            // directory this uninstall.exe lives in.
            let dir: PathBuf = match &args.dir {
                Some(d) => d.clone(),
                None => self_exe
                    .as_ref()
                    .and_then(|p| p.parent().map(|p| p.to_path_buf()))
                    .ok_or_else(|| {
                        Error::InvalidArgs("cannot determine install directory".into())
                    })?,
            };
            uninstall(&dir, platform, &mut log)
        } else {
            let exe = self_exe
                .clone()
                .ok_or_else(|| Error::Payload("cannot locate own executable".into()))?;
            let mut package = Package::open(&exe)?;
            let options = InstallOptions {
                dir_override: args.dir.clone(),
                components: args.components.clone(),
                allow_downgrade: args.allow_downgrade,
                self_exe: self_exe.clone(),
                fail_after_steps: None,
                desktop_shortcut: None,
                start_menu_shortcut: None,
                answers: None,
            };
            install(&mut package, platform, &options, &mut log).map(|_| ())
        }
    })();

    match result {
        Ok(()) => ProcExit::SUCCESS,
        Err(e) => {
            log(&format!("error: {e}"));
            if !silent {
                eprintln!("error: {e}");
            }
            // Exit codes above 255 (3010) cannot pass through
            // std::process::ExitCode; use process::exit for exactness.
            std::process::exit(e.exit_code() as i32);
        }
    }
}
