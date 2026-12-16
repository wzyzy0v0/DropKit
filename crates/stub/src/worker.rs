//! Elevated worker mode: `Setup.exe /worker /pipe=<name> /token=<hex>`.
//! Started by the GUI coordinator via UAC; connects back over the named
//! pipe, waits for the `install` command, runs the engine install and
//! streams progress/log/done/error back. Never shows UI itself.

#![cfg(windows)]

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use engine::protocol::{Inbound, Outbound, PROTOCOL_VERSION};
use engine::{
    apply_update_with_progress, install_with_progress, main_process_running,
    uninstall_with_progress, Error, ExitCode, InstallOptions, Package, Platform,
};

use crate::pipe::PipeConn;

pub fn run_worker(pipe_name: &str, token: &str, platform: &dyn Platform) -> i32 {
    let conn = match PipeConn::connect_client(pipe_name, Duration::from_secs(30)) {
        Ok(c) => RefCell::new(c),
        Err(e) => {
            eprintln!("worker: cannot connect to coordinator pipe: {e}");
            return ExitCode::GenericFailure as i32;
        }
    };
    let send = |msg: &Outbound| {
        // A dead coordinator must not abort the install mid-transaction:
        // the engine either completes or rolls back, and the exit code
        // still reaches the coordinator through the elevation wait.
        let _ = conn.borrow_mut().write_line(&msg.to_json_line());
    };

    run_worker_inner(&conn, token, platform, &send)
}

fn run_worker_inner(
    conn: &RefCell<PipeConn>,
    token: &str,
    platform: &dyn Platform,
    send: &dyn Fn(&Outbound),
) -> i32 {
    // Hello is the first message on the pipe, per protocol.
    let hello = Inbound::Hello {
        protocol: PROTOCOL_VERSION,
        token: token.to_string(),
        frontend: "worker".into(),
        capabilities: vec!["progress".into(), "log".into()],
    };
    if conn.borrow_mut().write_line(&hello.to_json_line()).is_err() {
        return ExitCode::GenericFailure as i32;
    }

    let line = match conn
        .borrow_mut()
        .read_line(Some(Duration::from_secs(300)), None)
    {
        Ok(Some(line)) => line,
        _ => return ExitCode::GenericFailure as i32,
    };
    enum Command {
        Install(engine::protocol::InstallRequest),
        Uninstall { dir: String, keep_user_data: bool },
        Update { dir: String, feed: Option<String> },
    }
    let command = match Inbound::from_json_line(&line) {
        Ok(Inbound::Install { options }) => Command::Install(options),
        Ok(Inbound::Uninstall {
            dir,
            keep_user_data,
        }) => Command::Uninstall {
            dir,
            keep_user_data,
        },
        Ok(Inbound::Update { dir, feed }) => Command::Update { dir, feed },
        Ok(_) => {
            send(&Outbound::Error {
                exit_code: ExitCode::InvalidArgs as i32,
                message: "worker expected an install or uninstall command".into(),
            });
            return ExitCode::InvalidArgs as i32;
        }
        Err(e) => {
            send(&Outbound::Error {
                exit_code: e.exit_code() as i32,
                message: e.to_string(),
            });
            return e.exit_code() as i32;
        }
    };

    if !platform.is_admin() {
        let err = Error::Elevation("worker is not running as administrator".into());
        send(&Outbound::Error {
            exit_code: err.exit_code() as i32,
            message: err.to_string(),
        });
        return err.exit_code() as i32;
    }

    let result = (|| -> engine::Result<PathBuf> {
        let mut log = |msg: &str| {
            send(&Outbound::Log {
                message: msg.to_string(),
            });
        };
        let mut progress = |p: &engine::Progress| {
            send(&Outbound::Progress {
                percent: p.percent,
                stage: p.stage.clone(),
                message: p.message.clone(),
            });
        };
        match &command {
            Command::Install(options) => {
                let exe = std::env::current_exe()
                    .map_err(|e| Error::Payload(format!("cannot locate own executable: {e}")))?;
                let mut package = Package::open(&exe)?;
                let install_options = InstallOptions {
                    dir_override: Some(PathBuf::from(&options.dir)),
                    components: Some(options.components.clone()),
                    allow_downgrade: options.allow_downgrade,
                    self_exe: Some(exe),
                    fail_after_steps: None,
                    desktop_shortcut: Some(options.desktop_shortcut),
                    start_menu_shortcut: Some(options.start_menu_shortcut),
                    answers: Some(options.answers.clone()),
                };
                let state = install_with_progress(
                    &mut package,
                    platform,
                    &install_options,
                    &mut log,
                    &mut progress,
                )?;
                Ok(state.install_dir)
            }
            Command::Uninstall {
                dir,
                keep_user_data,
            } => {
                let dir = PathBuf::from(dir);
                uninstall_with_progress(&dir, platform, &mut log, &mut progress, *keep_user_data)?;
                Ok(dir)
            }
            Command::Update { dir, feed } => {
                let dir = PathBuf::from(dir);
                let exe = std::env::current_exe()
                    .map_err(|e| Error::Payload(format!("cannot locate own executable: {e}")))?;
                let package = Package::open(&exe)?;
                let spec = &package.manifest.spec;
                // Final guard behind the wizard's prompt: never
                // replace files under a running main process.
                if main_process_running(&dir, spec.app.main_exe.as_deref()) {
                    return Err(Error::Install(format!(
                        "{} is still running; close it and try the update again",
                        spec.app.name
                    )));
                }
                apply_update_with_progress(
                    spec,
                    &dir,
                    platform,
                    feed.as_deref(),
                    &mut log,
                    &mut progress,
                )?;
                Ok(dir)
            }
        }
    })();

    match result {
        Ok(installed_dir) => {
            send(&Outbound::Done {
                exit_code: 0,
                installed_dir: installed_dir.to_string_lossy().into_owned(),
            });
            0
        }
        Err(e) => {
            let code = e.exit_code() as i32;
            send(&Outbound::Error {
                exit_code: code,
                message: e.to_string(),
            });
            code
        }
    }
}
