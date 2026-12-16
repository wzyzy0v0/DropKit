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

use engine::InstalledState;
#[cfg(windows)]
use engine::{
    check_update, check_update_with_timeout, detect_existing_install, main_process_running,
};
use engine::{
    check_update_options, default_platform, install, parse_args, repair_install,
    resolve_install_dir, resolve_scope, run_cleanup, uninstall_with_options, verify_install, Error,
    ExitCode, InstallOptions, InstallScope, InstallerArgs, Package, Platform, UiMode,
    UninstallOptions, UpdateOptions, HELP,
};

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
    if !args.uninstall
        && !args.worker
        && !args.update
        && !args.check_update
        && !args.repair
        && !args.verify
        && !args.recover
    {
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

    if args.verify {
        return run_verify(&args, platform.as_ref());
    }
    if args.recover {
        return run_console(&args, platform.as_ref());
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
        // Graphical path candidate (passive included: progress only) (install, or uninstall wizard when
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
                        let mode = if args.repair {
                            let spec = &package.manifest.spec;
                            let dir = update_install_dir(
                                &args,
                                spec,
                                platform.as_ref(),
                                std::env::current_exe().ok().as_deref(),
                            );
                            match InstalledState::load(&dir) {
                                Some(state) => coordinator::GuiMode::Repair { dir, state },
                                None => {
                                    drop(package);
                                    return run_console(&args, platform.as_ref());
                                }
                            }
                        } else if args.uninstall {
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
                                        version: state.version.clone(),
                                        scope: state.scope,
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
            mandatory: check
                .available
                .as_ref()
                .map(|r| engine::release_is_mandatory(r, &state.version))
                .unwrap_or(false),
            channel: check.channel.clone(),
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

fn absolutize(path: &std::path::Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn operation_name(args: &InstallerArgs) -> &'static str {
    if args.uninstall {
        "uninstall"
    } else if args.update {
        "update"
    } else if args.repair {
        "repair"
    } else if args.verify {
        "verify"
    } else if args.recover {
        "recover"
    } else if args.check_update {
        "check-update"
    } else {
        "install"
    }
}

/// Default log: %TEMP%\DropKit\<app-id>-<op>-<stamp>-<pid>.log
fn default_log_path(app_id: &str, operation: &str) -> PathBuf {
    std::env::temp_dir().join("DropKit").join(format!(
        "{app_id}-{operation}-{}-{}.log",
        engine::timeutil::format_stamp(engine::timeutil::now_unix()),
        std::process::id()
    ))
}

struct OpLog {
    file: Option<std::fs::File>,
    path: PathBuf,
    quiet: bool,
}

impl OpLog {
    fn open(args: &InstallerArgs, app_id: &str, operation: &str) -> OpLog {
        let path = match &args.log {
            Some(path) => absolutize(path),
            None => default_log_path(app_id, operation),
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = if args.log_append {
            std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&path)
        } else {
            std::fs::File::create(&path)
        }
        .ok();
        OpLog {
            file,
            path,
            quiet: args.silent,
        }
    }
    fn line(&mut self, msg: &str) {
        if !self.quiet {
            println!("{msg}");
        }
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "{msg}");
        }
    }
}

fn load_answers(
    args: &InstallerArgs,
    spec: &engine::InstallerSpec,
) -> engine::Result<Option<std::collections::BTreeMap<String, engine::AnswerValue>>> {
    match &args.answers {
        Some(path) => Ok(Some(engine::load_answers_file(&absolutize(path), spec)?)),
        None => Ok(None),
    }
}

/// Service account passwords come only from environment variables;
/// the process copy is cleared after reading.
fn service_passwords(
    args: &InstallerArgs,
) -> engine::Result<std::collections::BTreeMap<String, String>> {
    let mut out = std::collections::BTreeMap::new();
    for (service, env_name) in &args.service_password_envs {
        let value = std::env::var(env_name).map_err(|_| {
            Error::InvalidArgs(format!(
                "environment variable {env_name} for service {service} is not set"
            ))
        })?;
        std::env::remove_var(env_name);
        out.insert(service.clone(), value);
    }
    Ok(out)
}

fn write_result(args: &InstallerArgs, result: &engine::audit::OperationResult) {
    if let Some(path) = &args.result_json {
        let path = absolutize(path);
        if let Err(e) = engine::audit::write_result_json(&path, result) {
            eprintln!("warning: cannot write result json {}: {e}", path.display());
        }
    }
}

fn run_verify(args: &InstallerArgs, platform: &dyn Platform) -> ProcExit {
    attach_parent_console();
    let started = std::time::Instant::now();
    let self_exe = std::env::current_exe().ok();
    let result: engine::Result<(String, String, PathBuf, Vec<engine::audit::DriftItem>)> = (|| {
        let exe = self_exe
            .clone()
            .ok_or_else(|| Error::Payload("cannot locate own executable".into()))?;
        let package = Package::open(&exe)?;
        let spec = &package.manifest.spec;
        let dir = update_install_dir(args, spec, platform, self_exe.as_deref());
        let (state, drift) = verify_install(&dir, platform)?;
        Ok((spec.app.id.clone(), state.version.clone(), dir, drift))
    })();
    match result {
        Ok((app_id, version, dir, drift)) => {
            for item in &drift {
                println!("drift: {} {}", item.kind, item.target);
            }
            if drift.is_empty() {
                println!("verify: no drift");
            }
            let exit = if drift.is_empty() { 0 } else { 8 };
            write_result(
                args,
                &engine::audit::OperationResult {
                    schema: 1,
                    app_id,
                    app_version: version,
                    operation: "verify".into(),
                    scope: String::new(),
                    exit_code: exit,
                    success: drift.is_empty(),
                    reboot_required: false,
                    install_dir: dir.to_string_lossy().into_owned(),
                    previous_version: None,
                    duration_ms: started.elapsed().as_millis() as u64,
                    log_path: String::new(),
                    error: None,
                    warnings: Vec::new(),
                    drift,
                    state_rebuilt: false,
                },
            );
            std::process::exit(exit);
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(e.exit_code() as i32);
        }
    }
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
        let mut oplog = OpLog::open(args, &spec.app.id, "check-update");
        let mut log = |msg: &str| oplog.line(msg);
        let options = UpdateOptions {
            feed_override: args.feed.clone(),
            channel: args.channel.clone(),
            ignore_rollout: args.ignore_rollout,
            native_arch: platform.native_arch(),
            disable_hooks: args.disable_hooks,
        };
        check_update_options(spec, &dir, &options, 900, &mut log).map(|_| ())
    })();
    match result {
        Ok(()) => ProcExit::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(e.exit_code() as i32);
        }
    }
}

/// Console path: scope decides elevation. User-scope operations
/// never prompt; machine-scope elevates first (UAC refusal is
/// exit 3). Silent/passive failures always exit non-zero, and
/// `/result-json` is written on success and failure alike.
fn run_console(args: &InstallerArgs, platform: &dyn Platform) -> ProcExit {
    attach_parent_console();
    let started = std::time::Instant::now();
    let operation = operation_name(args);
    let self_exe = std::env::current_exe().ok();

    // Resolve what we can before elevation: package spec (install,
    // update, repair), install state (uninstall, update, repair).
    let package = self_exe.as_ref().and_then(|exe| Package::open(exe).ok());
    let spec = package.as_ref().map(|p| p.manifest.spec.clone());
    let app_id = spec
        .as_ref()
        .map(|s| s.app.id.clone())
        .unwrap_or_else(|| "dropkit".to_string());
    let app_version = spec
        .as_ref()
        .map(|s| s.app.version.clone())
        .unwrap_or_default();
    let target_dir: Option<PathBuf> = if args.uninstall
        || (args.recover
            && self_exe
                .as_ref()
                .and_then(|p| p.file_stem().map(|s| s == "uninstall"))
                .unwrap_or(false))
    {
        args.dir.clone().or_else(|| {
            self_exe
                .as_ref()
                .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        })
    } else if let Some(spec) = &spec {
        Some(update_install_dir(
            args,
            spec,
            platform,
            self_exe.as_deref(),
        ))
    } else {
        args.dir.clone()
    };
    let state = target_dir
        .as_ref()
        .and_then(|dir| InstalledState::load(dir));

    // Scope resolution for the elevation decision.
    let scope: Option<InstallScope> = if args.recover {
        state
            .as_ref()
            .map(|s| s.scope)
            .or_else(|| {
                target_dir
                    .as_ref()
                    .and_then(|dir| engine::pending_journal_header(dir))
                    .and_then(|header| header.scope)
            })
            .or(args.scope)
    } else if args.uninstall || args.update || args.repair {
        state.as_ref().map(|s| s.scope).or(args.scope)
    } else if let Some(spec) = &spec {
        match resolve_scope(
            spec,
            args.scope,
            &engine::detect_existing_installs(spec, platform),
            false,
        ) {
            Ok(scope) => Some(scope),
            Err(e) => {
                // Surface scope errors (e.g. both scopes exist and
                // silent without /scope) without a UAC prompt.
                let mut oplog = OpLog::open(args, &app_id, operation);
                oplog.line(&format!("error: {e}"));
                write_result(
                    args,
                    &engine::audit::OperationResult {
                        schema: 1,
                        app_id: app_id.clone(),
                        app_version: app_version.clone(),
                        operation: operation.to_string(),
                        scope: String::new(),
                        exit_code: e.exit_code() as i32,
                        success: false,
                        reboot_required: false,
                        install_dir: target_dir
                            .as_ref()
                            .map(|d| d.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        previous_version: state.as_ref().map(|s| s.version.clone()),
                        duration_ms: started.elapsed().as_millis() as u64,
                        log_path: oplog.path.to_string_lossy().into_owned(),
                        error: Some(engine::audit::ResultError {
                            code: engine::audit::error_code(&e),
                            message: e.to_string(),
                            phase: "scope".into(),
                        }),
                        warnings: Vec::new(),
                        drift: Vec::new(),
                        state_rebuilt: false,
                    },
                );
                std::process::exit(e.exit_code() as i32);
            }
        }
    } else {
        args.scope
    };

    if scope != Some(InstallScope::User) && !platform.is_admin() {
        if args.elevated {
            eprintln!("still not running as administrator after elevation");
            return ProcExit::from(ExitCode::ElevationFailed as u8);
        }
        match platform.elevate_and_rerun() {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(e.exit_code() as i32);
            }
        }
    }

    let mut oplog = OpLog::open(args, &app_id, operation);
    oplog.line(&format!(
        "dropkit {operation} app={app_id} version={app_version} scope={} lang={} txn={}",
        scope.map(|s| s.as_str()).unwrap_or(""),
        args.lang.as_deref().unwrap_or(""),
        engine::protocol::random_hex(6)
    ));
    let reboot_required = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let warnings = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut drift: Vec<engine::audit::DriftItem> = Vec::new();
    let mut state_rebuilt = false;
    let previous_version = state.as_ref().map(|s| s.version.clone());

    let result: engine::Result<PathBuf> = (|| {
        if args.recover {
            let dir = target_dir
                .clone()
                .ok_or_else(|| Error::InvalidArgs("cannot determine install directory".into()))?;
            let mut log = |msg: &str| oplog.line(msg);
            match engine::recover_pending(&dir, platform, &mut log)? {
                Some(report) => {
                    oplog.line(&format!(
                        "recovered interrupted {} ({} step(s) replayed)",
                        report.operation, report.entries_replayed
                    ));
                }
                None => oplog.line("no interrupted transaction to recover"),
            }
            Ok(dir)
        } else if args.update {
            let spec = spec
                .clone()
                .ok_or_else(|| Error::Payload("update needs a packaged installer".into()))?;
            let dir = target_dir
                .clone()
                .ok_or_else(|| Error::InvalidArgs("cannot determine install directory".into()))?;
            let options = UpdateOptions {
                feed_override: args.feed.clone(),
                channel: args.channel.clone(),
                ignore_rollout: args.ignore_rollout,
                native_arch: platform.native_arch(),
                disable_hooks: args.disable_hooks,
            };
            let mut log = |msg: &str| oplog.line(msg);
            engine::apply_update_options(&spec, &dir, platform, &options, &mut log, &mut |_| {})?;
            Ok(dir)
        } else if args.uninstall {
            let dir = target_dir
                .clone()
                .ok_or_else(|| Error::InvalidArgs("cannot determine install directory".into()))?;
            let options = UninstallOptions {
                keep_user_data: args.keep_user_data,
                spec: spec.clone(),
                disable_hooks: args.disable_hooks,
                language: args.lang.clone(),
                audit_dir: None,
                reboot_required: reboot_required.clone(),
            };
            let mut log = |msg: &str| oplog.line(msg);
            uninstall_with_options(&dir, platform, &options, &mut log, &mut |_| {})?;
            Ok(dir)
        } else {
            let exe = self_exe
                .clone()
                .ok_or_else(|| Error::Payload("cannot locate own executable".into()))?;
            let mut package = Package::open(&exe)?;
            let answers = load_answers(args, &package.manifest.spec)?;
            let options = InstallOptions {
                dir_override: if args.repair {
                    target_dir.clone()
                } else {
                    args.dir.clone()
                },
                components: args.components.clone(),
                allow_downgrade: args.allow_downgrade,
                self_exe: self_exe.clone(),
                answers,
                scope,
                interactive: false,
                language: args.lang.clone(),
                system_language: platform.system_language(),
                disable_hooks: args.disable_hooks,
                force_adopt_services: args.force_adopt_services.clone(),
                service_accounts: args.service_accounts.iter().cloned().collect(),
                service_passwords: service_passwords(args)?,
                repair: args.repair,
                reboot_required: reboot_required.clone(),
                warnings: warnings.clone(),
                ..Default::default()
            };
            let mut log = |msg: &str| oplog.line(msg);
            if args.repair {
                let dir = target_dir.clone().ok_or_else(|| {
                    Error::InvalidArgs("cannot determine install directory".into())
                })?;
                let outcome = repair_install(
                    &mut package,
                    &dir,
                    platform,
                    &options,
                    &mut log,
                    &mut |_| {},
                )?;
                drift = outcome.drift;
                state_rebuilt = outcome.state_rebuilt;
                Ok(dir)
            } else {
                let installed = install(&mut package, platform, &options, &mut log)?;
                Ok(installed.install_dir.clone())
            }
        }
    })();

    let reboot = reboot_required.load(std::sync::atomic::Ordering::SeqCst);
    let warning_list = warnings.lock().map(|w| w.clone()).unwrap_or_default();
    let (exit_code, error) = match &result {
        Ok(_) => (
            if reboot && !args.forcerestart {
                3010
            } else {
                0
            },
            None,
        ),
        Err(e) => (
            e.exit_code() as i32,
            Some(engine::audit::ResultError {
                code: engine::audit::error_code(e),
                message: e.to_string(),
                phase: operation.to_string(),
            }),
        ),
    };
    oplog.line(&format!(
        "exit={exit_code} duration_ms={}",
        started.elapsed().as_millis()
    ));
    write_result(
        args,
        &engine::audit::OperationResult {
            schema: 1,
            app_id: app_id.clone(),
            app_version: app_version.clone(),
            operation: operation.to_string(),
            scope: scope.map(|s| s.as_str().to_string()).unwrap_or_default(),
            exit_code,
            success: result.is_ok(),
            reboot_required: reboot,
            install_dir: result
                .as_ref()
                .map(|d| d.to_string_lossy().into_owned())
                .unwrap_or_else(|_| {
                    target_dir
                        .as_ref()
                        .map(|d| d.to_string_lossy().into_owned())
                        .unwrap_or_default()
                }),
            previous_version,
            duration_ms: started.elapsed().as_millis() as u64,
            log_path: oplog.path.to_string_lossy().into_owned(),
            error,
            warnings: warning_list,
            drift,
            state_rebuilt,
        },
    );
    match result {
        Ok(_) => {
            if reboot && args.forcerestart && (args.silent || args.passive) {
                platform.request_restart();
            }
            std::process::exit(exit_code);
        }
        Err(e) => {
            if !args.silent {
                eprintln!("error: {e}");
            }
            std::process::exit(e.exit_code() as i32);
        }
    }
}
