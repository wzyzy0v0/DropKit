//! GUI coordinator process (not elevated).
//!
//! Double-click flow: read the manifest, decide WinUI front end vs
//! native fallback wizard, collect options, then elevate a `/worker`
//! copy of this exe and relay its progress/log/done/error messages to
//! whichever front end is showing. See docs/前端协议.md for the wire
//! protocol. Silent/uninstall paths never enter this module.

#![cfg(windows)]

use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use engine::config::{ShortcutLocation, UiMode};
use engine::protocol::{
    apply_init_language, coordinator_capabilities, install_init_message, negotiate_capabilities,
    pipe_name, random_hex, repair_init_message, set_init_icon_display_path, set_init_icon_path,
    uninstall_init_message, update_init_message, Inbound, InitUpdate, Outbound,
};
use engine::{
    default_install_dir_for_scope, detect_existing_installs, resolve_install_dir, resolve_scope,
    ExitCode, InstallScope, InstalledState, InstallerArgs, Package, Platform,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};

use crate::fallback::{run_wizard, WizardData, WizardMode, WizardRequest};
use crate::pipe::{PipeConn, PipeError};

const HELLO_TIMEOUT: Duration = Duration::from_secs(8);

/// Hide the console window when this process owns it (double-click
/// launch). When run from an existing terminal the console is shared
/// and must stay visible. The stub stays a console-subsystem binary so
/// `/silent` and `/help` keep working exactly as in Phase 1.
fn hide_own_console() {
    unsafe {
        let mut pids = [0u32; 2];
        let count = GetConsoleProcessList(&mut pids);
        if count == 1 {
            let hwnd = GetConsoleWindow();
            if !hwnd.is_invalid() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
}

struct Logger {
    file: Option<std::fs::File>,
}

impl Logger {
    fn log(&mut self, msg: &str) {
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "{msg}");
        }
    }
}

/// Which wizard the coordinator shows. Uninstall carries the
/// installed state read from the install directory.
pub enum GuiMode {
    Install {
        /// Version of an existing install located on this machine;
        /// `default_dir` already points at its directory.
        existing_version: Option<String>,
    },
    Uninstall {
        dir: std::path::PathBuf,
        state: InstalledState,
    },
    Update {
        dir: std::path::PathBuf,
        state: InstalledState,
        feed: Option<String>,
        update: InitUpdate,
    },
    Repair {
        dir: std::path::PathBuf,
        state: InstalledState,
    },
}

impl GuiMode {
    fn is_uninstall(&self) -> bool {
        matches!(self, GuiMode::Uninstall { .. })
    }
    fn is_update(&self) -> bool {
        matches!(self, GuiMode::Update { .. })
    }
    fn is_install(&self) -> bool {
        matches!(self, GuiMode::Install { .. })
    }
    fn is_repair(&self) -> bool {
        matches!(self, GuiMode::Repair { .. })
    }
    fn state(&self) -> Option<&InstalledState> {
        match self {
            GuiMode::Uninstall { state, .. }
            | GuiMode::Update { state, .. }
            | GuiMode::Repair { state, .. } => Some(state),
            GuiMode::Install { .. } => None,
        }
    }
}

/// Resolved wizard language: /lang > state > system > package
/// default > en-US, matched against built-ins + shipped locales.
fn wizard_language(
    package: &Package,
    platform: &dyn Platform,
    args: &InstallerArgs,
    mode: &GuiMode,
) -> String {
    let spec = &package.manifest.spec;
    let mut available = vec!["zh-CN".to_string(), "en-US".to_string()];
    for lang in package.manifest.locales.keys().chain(spec.strings.keys()) {
        if !available.contains(lang) {
            available.push(lang.clone());
        }
    }
    engine::i18n::select_language(
        args.lang.as_deref(),
        mode.state()
            .map(|s| s.language.as_str())
            .filter(|s| !s.is_empty()),
        platform.system_language().as_deref(),
        spec.ui.default_language.as_deref(),
        &available,
    )
}

/// Fill scope/language/passive fields on an init message.
fn enrich_init(
    package: &Package,
    platform: &dyn Platform,
    args: &InstallerArgs,
    mode: &GuiMode,
    init: &mut Outbound,
) {
    let spec = &package.manifest.spec;
    let language = wizard_language(package, platform, args, mode);
    apply_init_language(&package.manifest, init, &language);
    if let Outbound::Init {
        existing_scopes,
        machine_dir,
        user_dir,
        passive,
        default_scope,
        ..
    } = init
    {
        *passive = args.passive;
        *machine_dir = default_install_dir_for_scope(spec, platform, InstallScope::Machine)
            .to_string_lossy()
            .into_owned();
        *user_dir = default_install_dir_for_scope(spec, platform, InstallScope::User)
            .to_string_lossy()
            .into_owned();
        let existing = detect_existing_installs(spec, platform);
        *existing_scopes = existing
            .iter()
            .map(|e| e.scope.as_str().to_string())
            .collect();
        if let Some(scope) = args.scope {
            *default_scope = scope.as_str().to_string();
        } else if mode.is_install() {
            if let Ok(scope) = resolve_scope(spec, None, &existing, true) {
                *default_scope = scope.as_str().to_string();
            }
        }
    }
}

/// Scope a worker command runs under (elevation decision).
fn command_scope(
    package: &Package,
    platform: &dyn Platform,
    mode: &GuiMode,
    command: &Inbound,
) -> InstallScope {
    match command {
        Inbound::Install { options } => {
            if let Some(scope) = InstallScope::parse(&options.scope) {
                return scope;
            }
            let spec = &package.manifest.spec;
            resolve_scope(spec, None, &detect_existing_installs(spec, platform), true)
                .unwrap_or(InstallScope::Machine)
        }
        _ => mode
            .state()
            .map(|s| s.scope)
            .unwrap_or(InstallScope::Machine),
    }
}

/// Entry point for the graphical path. Returns the process exit code.
pub fn run_gui(
    mut package: Package,
    platform: &dyn Platform,
    args: &InstallerArgs,
    mode: GuiMode,
) -> i32 {
    hide_own_console();
    let mut logger = Logger { file: None };
    if let Some(log_path) = &args.log {
        match std::fs::File::create(log_path) {
            Ok(f) => logger.file = Some(f),
            Err(e) => {
                eprintln!("cannot create log file {}: {e}", log_path.display());
                return ExitCode::GenericFailure as i32;
            }
        }
    }

    let spec = package.manifest.spec.clone();
    let default_dir = match &mode {
        GuiMode::Uninstall { dir, .. }
        | GuiMode::Update { dir, .. }
        | GuiMode::Repair { dir, .. } => dir.clone(),
        GuiMode::Install { .. } => resolve_install_dir(&spec, platform, args.dir.as_deref()),
    };
    let force_fallback = std::env::var("DROPKIT_FORCE_FALLBACK")
        .map(|v| v == "1")
        .unwrap_or(false);
    // The registry probe is advisory: where framework packages register
    // varies, and a false negative must not cost the WinUI wizard. Try
    // launching the front end whenever the package carries one; the
    // hello handshake (8s) decides, with the fallback wizard behind it.
    let runtime_probe = package
        .manifest
        .frontend
        .as_ref()
        .map(|f| platform.windows_app_runtime_present(f.runtime_version.as_str()));
    if let Some(found) = runtime_probe {
        logger.log(&format!(
            "Windows App Runtime registry probe: {}",
            if found {
                "found"
            } else {
                "not found (trying anyway)"
            }
        ));
    }
    let want_winui =
        spec.ui.mode == UiMode::Auto && !force_fallback && package.manifest.frontend.is_some();

    if want_winui {
        match run_winui(
            &mut package,
            platform,
            args,
            &default_dir,
            &mode,
            &mut logger,
        ) {
            WinuiOutcome::Exit(code) => return code,
            WinuiOutcome::Fallback(reason) => {
                logger.log(&format!(
                    "WinUI front end unavailable ({reason}); using fallback wizard"
                ));
            }
        }
    }

    run_fallback(&mut package, platform, args, &default_dir, &mode, logger)
}

enum WinuiOutcome {
    Exit(i32),
    Fallback(String),
}

fn child_handle(child: &Child) -> HANDLE {
    HANDLE(child.as_raw_handle())
}

fn wait_child_exit(child: &mut Child, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return,
        }
    }
}

/// Try the WinUI front end. Any failure before the user confirms
/// installation falls back to the native wizard; once installation has
/// started, the outcome is reported through the front end (or, if it
/// died mid-install, through the exit code alone).
fn run_winui(
    package: &mut Package,
    platform: &dyn Platform,
    args: &InstallerArgs,
    default_dir: &Path,
    mode: &GuiMode,
    logger: &mut Logger,
) -> WinuiOutcome {
    let suffix = random_hex(8);
    let token = random_hex(16);
    let temp_root = std::env::temp_dir().join("DropKit").join(random_hex(8));
    let ui_dir = temp_root.join("ui");
    let cleanup = |temp_root: &Path| {
        let _ = std::fs::remove_dir_all(temp_root);
    };

    let exe = match package.extract_frontend(&ui_dir) {
        Ok(exe) => exe,
        Err(e) => {
            cleanup(&temp_root);
            return WinuiOutcome::Fallback(format!("extract front end: {e}"));
        }
    };

    // Application icon for the front-end window/taskbar; extracted
    // next to the front end and handed over in init.app.icon_path.
    let icon_path = package.extract_icon(&temp_root).ok().flatten();
    let icon_display_path = package.extract_display_icon(&temp_root).ok().flatten();

    let frontend_pipe = pipe_name(&suffix, false);
    let mut conn = match PipeConn::create_server(&frontend_pipe) {
        Ok(c) => c,
        Err(e) => {
            cleanup(&temp_root);
            return WinuiOutcome::Fallback(format!("create pipe: {e}"));
        }
    };

    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = match Command::new(&exe)
        .creation_flags(CREATE_NO_WINDOW)
        .arg("--pipe")
        .arg(&frontend_pipe)
        .arg("--token")
        .arg(&token)
        .current_dir(&ui_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            cleanup(&temp_root);
            return WinuiOutcome::Fallback(format!("launch {}: {e}", exe.display()));
        }
    };

    // Hello handshake with the 8-second budget covering connect+hello.
    let deadline = Instant::now() + HELLO_TIMEOUT;
    let hello = (|| -> Result<Inbound, String> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or("hello timeout")?;
        conn.wait_connect(remaining, Some(child_handle(&child)))
            .map_err(|e| e.to_string())?;
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or("hello timeout")?;
        let line = conn
            .read_line(Some(remaining), Some(child_handle(&child)))
            .map_err(|e| e.to_string())?
            .ok_or("front end closed the pipe before hello")?;
        let msg = Inbound::from_json_line(&line).map_err(|e| e.to_string())?;
        msg.check_hello(&token, "winui")
            .map_err(|e| e.to_string())?;
        Ok(msg)
    })();
    let hello = match hello {
        Ok(h) => h,
        Err(reason) => {
            let _ = child.kill();
            let _ = child.wait();
            conn.disconnect();
            cleanup(&temp_root);
            return WinuiOutcome::Fallback(reason);
        }
    };

    let capabilities =
        negotiate_capabilities(&coordinator_capabilities(), &hello.hello_capabilities());
    let mut init = match mode {
        GuiMode::Uninstall { dir, state } => {
            uninstall_init_message(&package.manifest, state, dir, &capabilities)
        }
        GuiMode::Update {
            dir, state, update, ..
        } => update_init_message(&package.manifest, state, dir, &capabilities, update.clone()),
        GuiMode::Repair { dir, state } => {
            repair_init_message(&package.manifest, state, dir, &capabilities)
        }
        GuiMode::Install { existing_version } => install_init_message(
            &package.manifest,
            default_dir,
            &capabilities,
            existing_version.as_deref(),
        ),
    };
    enrich_init(package, platform, args, mode, &mut init);
    apply_component_preselection(&mut init, args);
    if let Some(icon_path) = &icon_path {
        set_init_icon_path(&mut init, icon_path);
    }
    if let Some(icon_display_path) = &icon_display_path {
        set_init_icon_display_path(&mut init, icon_display_path);
    }
    if conn.write_line(&init.to_json_line()).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        cleanup(&temp_root);
        return WinuiOutcome::Fallback("front end pipe broke during init".into());
    }

    // Wait for install/uninstall/cancel. Unknown types are ignored.
    // The command forwarded to the worker is built here so the
    // uninstall dir is authoritative, not front-end supplied.
    let command = loop {
        match conn.read_line(None, Some(child_handle(&child))) {
            Ok(Some(line)) => match Inbound::from_json_line(&line) {
                Ok(Inbound::Install { mut options }) if mode.is_install() => {
                    options.allow_downgrade = args.allow_downgrade;
                    break Some(Inbound::Install { options });
                }
                Ok(Inbound::Uninstall { keep_user_data, .. }) if mode.is_uninstall() => {
                    break Some(Inbound::Uninstall {
                        dir: default_dir.to_string_lossy().into_owned(),
                        keep_user_data,
                    });
                }
                Ok(Inbound::Update { .. }) if mode.is_update() => {
                    let feed = match mode {
                        GuiMode::Update { feed, .. } => feed.clone(),
                        _ => None,
                    };
                    break Some(Inbound::Update {
                        dir: default_dir.to_string_lossy().into_owned(),
                        feed,
                    });
                }
                Ok(Inbound::Repair { .. }) if mode.is_repair() => {
                    break Some(Inbound::Repair {
                        dir: default_dir.to_string_lossy().into_owned(),
                    });
                }
                Ok(Inbound::Cancel) => break None,
                Ok(_) => continue,
                Err(_) => continue,
            },
            Ok(None) | Err(PipeError::ChildExited) => break None,
            Err(_) => break None,
        }
    };

    let Some(command) = command else {
        // Cancelled (or front end exited) before starting: exit 0,
        // nothing on disk was touched.
        logger.log("cancelled before start");
        wait_child_exit(&mut child, Duration::from_secs(3));
        conn.disconnect();
        cleanup(&temp_root);
        return WinuiOutcome::Exit(0);
    };

    let mut frontend_gone = false;
    let scope = command_scope(package, platform, mode, &command);
    let code = run_worker_command(platform, &command, scope, logger, &mut |event| {
        if !frontend_gone && conn.write_line(&event.to_json_line()).is_err() {
            frontend_gone = true;
        }
    });
    // The front end shows a result page after done/error and waits
    // for the user to click Finish; killing it seconds after the
    // worker finishes would yank the window away (large packages
    // can also take a while to drain progress/log messages before
    // the result page renders). Wait for the front end to exit on
    // its own, with a generous cap so a wedged front end cannot
    // hang the coordinator forever.
    wait_child_exit(
        &mut child,
        if frontend_gone {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(3600)
        },
    );
    conn.disconnect();
    cleanup(&temp_root);
    WinuiOutcome::Exit(code)
}

/// `/components=` on the command line preselects wizard checkboxes by
/// rewriting the `default` flags in `init`.
fn apply_component_preselection(init: &mut Outbound, args: &InstallerArgs) {
    if let (Outbound::Init { components, .. }, Some(selected)) = (init, &args.components) {
        for c in components.iter_mut() {
            c.default = c.required || selected.contains(&c.id);
        }
    }
}

fn run_fallback(
    package: &mut Package,
    platform: &dyn Platform,
    args: &InstallerArgs,
    default_dir: &Path,
    mode: &GuiMode,
    mut logger: Logger,
) -> i32 {
    let language = wizard_language(package, platform, args, mode);
    let lang = language.as_str();
    let mut init = match mode {
        GuiMode::Uninstall { dir, state } => {
            uninstall_init_message(&package.manifest, state, dir, &coordinator_capabilities())
        }
        GuiMode::Update {
            dir, state, update, ..
        } => update_init_message(
            &package.manifest,
            state,
            dir,
            &coordinator_capabilities(),
            update.clone(),
        ),
        GuiMode::Repair { dir, state } => {
            repair_init_message(&package.manifest, state, dir, &coordinator_capabilities())
        }
        GuiMode::Install { existing_version } => install_init_message(
            &package.manifest,
            default_dir,
            &coordinator_capabilities(),
            existing_version.as_deref(),
        ),
    };
    enrich_init(package, platform, args, mode, &mut init);
    let spec = package.manifest.spec.clone();
    apply_component_preselection(&mut init, args);
    let (components, license_text, install_size_bytes, custom_pages) = match &init {
        Outbound::Init {
            components,
            license_text,
            install_size_bytes,
            custom_pages,
            ..
        } => (
            components.clone(),
            license_text.clone(),
            *install_size_bytes,
            // Custom pages only in the install wizard.
            if !mode.is_install() {
                Vec::new()
            } else {
                custom_pages.clone()
            },
        ),
        _ => unreachable!(),
    };
    // Application icon for the fallback window/taskbar and header
    // tile; the temp directory lives until the wizard exits.
    let icon_temp = std::env::temp_dir().join("DropKit").join(random_hex(8));
    let icon_path = package.extract_icon(&icon_temp).ok().flatten();
    let (app_name, version, publisher) = match mode {
        GuiMode::Uninstall { state, .. }
        | GuiMode::Update { state, .. }
        | GuiMode::Repair { state, .. } => (
            state.name.clone(),
            state.version.clone(),
            state.publisher.clone(),
        ),
        GuiMode::Install { .. } => (
            spec.app.name.clone(),
            spec.app.version.clone(),
            spec.app.publisher.clone(),
        ),
    };
    let (existing_version, update_info) = match mode {
        GuiMode::Install { existing_version } => {
            (existing_version.clone().unwrap_or_default(), None)
        }
        GuiMode::Update { update, .. } => (String::new(), Some(update.clone())),
        GuiMode::Uninstall { .. } | GuiMode::Repair { .. } => (String::new(), None),
    };
    let data = WizardData {
        app_name,
        version,
        publisher,
        license_text,
        components,
        default_dir: default_dir.to_string_lossy().into_owned(),
        install_size_bytes,
        main_exe: spec.app.main_exe.clone().unwrap_or_default(),
        strings: crate::strings::resolve(
            &match &init {
                Outbound::Init { strings, .. } => strings.clone(),
                _ => spec.strings.clone(),
            },
            lang,
        ),
        lang: lang.to_string(),
        has_desktop_shortcut: spec
            .shortcuts
            .iter()
            .any(|s| s.location == ShortcutLocation::Desktop),
        has_start_menu_shortcut: spec
            .shortcuts
            .iter()
            .any(|s| s.location == ShortcutLocation::StartMenu),
        min_progress_ms: spec.ui.min_progress_ms,
        custom_pages,
        icon_path,
        existing_version,
        update: update_info,
        mode: match mode {
            GuiMode::Uninstall { .. } => WizardMode::Uninstall,
            GuiMode::Update { .. } => WizardMode::Update,
            GuiMode::Repair { .. } => WizardMode::Repair,
            GuiMode::Install { .. } => WizardMode::Install,
        },
        scope_policy: match &init {
            Outbound::Init { scope_policy, .. } => scope_policy.clone(),
            _ => String::new(),
        },
        default_scope: match &init {
            Outbound::Init { default_scope, .. } => default_scope.clone(),
            _ => String::new(),
        },
        machine_dir: default_install_dir_for_scope(&spec, platform, InstallScope::Machine)
            .to_string_lossy()
            .into_owned(),
        user_dir: default_install_dir_for_scope(&spec, platform, InstallScope::User)
            .to_string_lossy()
            .into_owned(),
        passive: args.passive,
        rtl: engine::i18n::is_rtl(lang),
    };
    let allow_downgrade = args.allow_downgrade;
    let uninstall_dir = default_dir.to_string_lossy().into_owned();
    let update_feed = match mode {
        GuiMode::Update { feed, .. } => feed.clone(),
        _ => None,
    };
    // The wizard runs the work closure on a thread, so the closure
    // captures owned data: a fresh platform handle and the log path.
    let log_path = args.log.clone();
    let fallback_scope = match mode {
        GuiMode::Install { .. } => None,
        _ => mode.state().map(|s| s.scope),
    };
    let code = run_wizard(
        data,
        Box::new(move |request: WizardRequest, tx: Sender<Outbound>| {
            let command = match request {
                WizardRequest::Install(mut options) => {
                    options.allow_downgrade = allow_downgrade;
                    Inbound::Install { options }
                }
                WizardRequest::Uninstall { keep_user_data } => Inbound::Uninstall {
                    dir: uninstall_dir.clone(),
                    keep_user_data,
                },
                WizardRequest::Update => Inbound::Update {
                    dir: uninstall_dir.clone(),
                    feed: update_feed.clone(),
                },
                WizardRequest::Repair => Inbound::Repair {
                    dir: uninstall_dir.clone(),
                },
            };
            let platform = engine::default_platform();
            let mut logger = Logger {
                file: log_path
                    .as_ref()
                    .and_then(|p| std::fs::OpenOptions::new().append(true).open(p).ok()),
            };
            let scope = fallback_scope
                .or_else(|| match &command {
                    Inbound::Install { options } => InstallScope::parse(&options.scope),
                    _ => None,
                })
                .unwrap_or(InstallScope::Machine);
            let code = run_worker_command(
                platform.as_ref(),
                &command,
                scope,
                &mut logger,
                &mut |event| {
                    let _ = tx.send(event.clone());
                },
            );
            let _ = code; // terminal event already carried the exit code
        }),
    );
    logger.log(&format!("fallback wizard exited with code {code}"));
    let _ = std::fs::remove_dir_all(&icon_temp);
    code
}

/// Elevate a `/worker` copy of this exe, hand it the install or
/// uninstall command, and relay every worker event to `on_event`.
/// Returns the exit code (from the worker's done/error, or
/// synthesized on failure).
fn run_worker_command(
    platform: &dyn Platform,
    command: &Inbound,
    scope: InstallScope,
    logger: &mut Logger,
    on_event: &mut dyn FnMut(&Outbound),
) -> i32 {
    let suffix = random_hex(8);
    let token = random_hex(16);
    let worker_pipe = pipe_name(&suffix, true);
    let mut conn = match PipeConn::create_server(&worker_pipe) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("cannot create worker pipe: {e}");
            logger.log(&msg);
            on_event(&Outbound::Error {
                exit_code: 1,
                message: msg,
            });
            return 1;
        }
    };

    let mut worker_args = vec![
        "/worker".to_string(),
        format!("/pipe={worker_pipe}"),
        format!("/token={token}"),
        "/elevated".to_string(),
    ];
    if let Some(sid) = platform.current_user_sid() {
        worker_args.push(format!("/user-sid={sid}"));
    }

    // Elevation blocks until the worker exits (UAC prompt included), so
    // it runs on a scoped thread while this thread serves the pipe.
    let (elevate_tx, elevate_rx) = std::sync::mpsc::channel::<engine::Result<i32>>();
    let elevate = scope == InstallScope::Machine && !platform.is_admin();
    let code = std::thread::scope(|thread_scope| {
        thread_scope.spawn(|| {
            // User scope (or already-admin) workers run as a plain
            // child process: no UAC prompt, same pipe protocol.
            let result = if elevate {
                platform.elevate_with_args(&worker_args)
            } else {
                match std::env::current_exe() {
                    Ok(exe) => {
                        use std::os::windows::process::CommandExt;
                        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                        Command::new(exe)
                            .args(&worker_args)
                            .creation_flags(CREATE_NO_WINDOW)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status()
                            .map(|status| status.code().unwrap_or(1))
                            .map_err(engine::Error::from)
                    }
                    Err(e) => Err(engine::Error::from(e)),
                }
            };
            let _ = elevate_tx.send(result);
        });

        // Wait for the worker hello, but notice a refused UAC prompt
        // (elevate thread finishing with an error) instead of hanging.
        let hello_deadline = Instant::now() + Duration::from_secs(300);
        let mut connected = false;
        while Instant::now() < hello_deadline {
            match conn.wait_connect(Duration::from_millis(500), None) {
                Ok(()) => {
                    connected = true;
                    break;
                }
                Err(PipeError::Timeout) => {
                    if let Ok(result) = elevate_rx.try_recv() {
                        let (code, msg) = match result {
                            Ok(code) => (code, "worker exited before connecting".to_string()),
                            Err(e) => (e.exit_code() as i32, e.to_string()),
                        };
                        logger.log(&msg);
                        on_event(&Outbound::Error {
                            exit_code: code,
                            message: msg,
                        });
                        return code;
                    }
                }
                Err(e) => {
                    let msg = format!("worker pipe failed: {e}");
                    logger.log(&msg);
                    on_event(&Outbound::Error {
                        exit_code: 1,
                        message: msg,
                    });
                    // The elevate thread may still be waiting on UAC;
                    // scope join will wait for it. That is the user's
                    // prompt to answer, so this is acceptable.
                    return 1;
                }
            }
        }
        if !connected {
            let msg = "timed out waiting for the elevated worker".to_string();
            logger.log(&msg);
            on_event(&Outbound::Error {
                exit_code: ExitCode::ElevationFailed as i32,
                message: msg,
            });
            return ExitCode::ElevationFailed as i32;
        }

        let hello_ok = (|| -> Result<(), String> {
            let line = conn
                .read_line(Some(Duration::from_secs(30)), None)
                .map_err(|e| e.to_string())?
                .ok_or("worker closed the pipe before hello")?;
            let msg = Inbound::from_json_line(&line).map_err(|e| e.to_string())?;
            msg.check_hello(&token, "worker").map_err(|e| e.to_string())
        })();
        if let Err(reason) = hello_ok {
            let msg = format!("worker handshake failed: {reason}");
            logger.log(&msg);
            on_event(&Outbound::Error {
                exit_code: 1,
                message: msg,
            });
            conn.disconnect();
            return 1;
        }

        if conn.write_line(&command.to_json_line()).is_err() {
            let msg = "cannot send command to worker".to_string();
            logger.log(&msg);
            on_event(&Outbound::Error {
                exit_code: 1,
                message: msg,
            });
            return 1;
        }

        // Relay worker events until done/error or pipe EOF.
        let mut terminal: Option<i32> = None;
        while let Ok(Some(line)) = conn.read_line(None, None) {
            let Ok(event) = Outbound::from_json_line(&line) else {
                continue; // malformed line: skip, keep relaying
            };
            match &event {
                Outbound::Log { message } => logger.log(message),
                Outbound::Progress { message, .. } => logger.log(message),
                Outbound::Done { .. } | Outbound::Error { .. } => {
                    terminal = event.terminal_exit_code();
                }
                _ => {}
            }
            let is_terminal = terminal.is_some();
            on_event(&event);
            if is_terminal {
                break;
            }
        }
        conn.disconnect();

        match terminal {
            Some(code) => code,
            None => {
                // Worker vanished without done/error. Its exit code
                // (via the elevation wait) is the best signal left.
                match elevate_rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(Ok(code)) if code != 0 => {
                        let msg = format!("worker exited with code {code} without reporting");
                        logger.log(&msg);
                        on_event(&Outbound::Error {
                            exit_code: code,
                            message: msg,
                        });
                        code
                    }
                    Ok(Err(e)) => {
                        let code = e.exit_code() as i32;
                        logger.log(&e.to_string());
                        on_event(&Outbound::Error {
                            exit_code: code,
                            message: e.to_string(),
                        });
                        code
                    }
                    _ => {
                        let msg = "worker ended without reporting a result".to_string();
                        logger.log(&msg);
                        on_event(&Outbound::Error {
                            exit_code: 1,
                            message: msg,
                        });
                        1
                    }
                }
            }
        }
    });
    code
}
