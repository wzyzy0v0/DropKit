//! Setup.exe command-line arguments. Slash style is canonical; `--` aliases
//! are accepted. Parsing is hand-written on purpose: the stub must stay
//! small and dependency-light.

use std::path::PathBuf;

use crate::error::{Error, Result};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct InstallerArgs {
    pub silent: bool,
    pub dir: Option<PathBuf>,
    pub log: Option<PathBuf>,
    /// None = use component defaults. Some(list) = exactly these (+ required).
    pub components: Option<Vec<String>>,
    pub uninstall: bool,
    pub allow_downgrade: bool,
    /// Check the update feed and report; read-only, no elevation.
    pub check_update: bool,
    /// Download and apply the newest feed release incrementally.
    pub update: bool,
    /// Update feed source override (https://, file:// or local path).
    pub feed: Option<String>,
    /// Internal: set on the elevated relaunch to prevent elevation loops.
    pub elevated: bool,
    /// Internal: elevated worker mode driven by the GUI coordinator over
    /// a named pipe. Requires `pipe` and `token`; not for direct use.
    pub worker: bool,
    pub pipe: Option<String>,
    pub token: Option<String>,
    /// Internal: detached post-uninstall cleanup helper mode. The
    /// uninstaller copies itself to %TEMP% and relaunches with this
    /// set; the helper waits for `wait_pid`, then deletes the whole
    /// install directory tree with retries.
    pub cleanup_dir: Option<PathBuf>,
    pub wait_pid: Option<u32>,
    /// Internal: cleanup helper keeps user files in the install dir
    /// (only uninstall.exe + .dropkit state are removed).
    pub cleanup_keep: bool,
    /// Internal: GUI uninstall coordinator already relaunched itself
    /// from %TEMP% so no process sits inside the install directory.
    pub gui_relocated: bool,
    /// Internal: SID of the user who launched the installer before
    /// elevation, so uninstall can clean that user's HKCU hive even
    /// when UAC switched to a different admin account.
    pub user_sid: Option<String>,
    pub help: bool,
}

pub const HELP: &str = "\
DropKit installer

Usage: setup.exe [options]

  /silent            install without interaction
  /verysilent        same as /silent
  /dir=PATH          install directory (default: Program Files)
  /log=PATH          write install log to PATH
  /components=a,b    install only these components (plus required ones)
  /uninstall         uninstall instead of install
  /allow-downgrade   allow installing an older version over a newer one
  /check-update      check the update feed and report (no changes)
  /update            download and apply the newest update
  /feed=URL_OR_PATH  update feed source (overrides [update] feed_url)
  /help              show this help
  /worker /pipe=NAME /token=HEX
                     internal: elevated worker for the graphical wizard,
                     started by the installer itself; do not use directly
  /cleanup-dir=PATH /wait-pid=PID
                     internal: post-uninstall cleanup helper run from
                     %TEMP%; do not use directly

Exit codes: 0 ok, 1 generic failure, 2 invalid arguments,
3 elevation failed, 4 payload corrupt, 5 failed and rolled back,
6 downgrade refused, 7 dependency unmet, 3010 restart required.
";

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<InstallerArgs> {
    let mut out = InstallerArgs::default();
    for raw in args {
        let arg = raw.trim();
        let body = arg
            .strip_prefix('/')
            .or_else(|| arg.strip_prefix("--"))
            .ok_or_else(|| Error::InvalidArgs(format!("unexpected argument '{raw}'")))?;
        let (key, value) = match body.split_once('=') {
            Some((k, v)) => (k.to_ascii_lowercase(), Some(v.to_string())),
            None => (body.to_ascii_lowercase(), None),
        };
        let need_value = |key: &str, value: &Option<String>| -> Result<String> {
            value.clone().filter(|v| !v.is_empty()).ok_or_else(|| {
                Error::InvalidArgs(format!("/{key} requires a value, e.g. /{key}=PATH"))
            })
        };
        match key.as_str() {
            "silent" | "verysilent" | "quiet" | "s" => out.silent = true,
            "dir" | "install-dir" | "location" => {
                out.dir = Some(PathBuf::from(need_value(&key, &value)?))
            }
            "log" => out.log = Some(PathBuf::from(need_value(&key, &value)?)),
            "components" => {
                let v = need_value(&key, &value)?;
                out.components = Some(
                    v.split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect(),
                );
            }
            "uninstall" => out.uninstall = true,
            "allow-downgrade" => out.allow_downgrade = true,
            "check-update" => out.check_update = true,
            "update" => out.update = true,
            "feed" => out.feed = Some(need_value(&key, &value)?),
            "elevated" => out.elevated = true,
            "worker" => out.worker = true,
            "pipe" => out.pipe = Some(need_value(&key, &value)?),
            "token" => out.token = Some(need_value(&key, &value)?),
            "cleanup-dir" => out.cleanup_dir = Some(PathBuf::from(need_value(&key, &value)?)),
            "cleanup-keep" => out.cleanup_keep = true,
            "gui-relocated" => out.gui_relocated = true,
            "user-sid" => out.user_sid = Some(need_value(&key, &value)?),
            "wait-pid" => {
                let v = need_value(&key, &value)?;
                out.wait_pid = Some(v.parse().map_err(|_| {
                    Error::InvalidArgs(format!("/wait-pid expects a process id, got '{v}'"))
                })?);
            }
            "help" | "?" | "h" => out.help = true,
            other => {
                return Err(Error::InvalidArgs(format!(
                    "unknown option '/{other}' (try /help)"
                )))
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_slash_args() {
        let args = parse_args([
            "/silent".into(),
            "/dir=C:\\Program Files\\Hello".into(),
            "/components=core,docs".into(),
            "/log=install.log".into(),
        ])
        .unwrap();
        assert!(args.silent);
        assert_eq!(args.dir, Some(PathBuf::from("C:\\Program Files\\Hello")));
        assert_eq!(args.components, Some(vec!["core".into(), "docs".into()]));
    }

    #[test]
    fn parses_worker_args() {
        let args = parse_args([
            "/worker".into(),
            r"/pipe=\\.\pipe\dropkit-1-ab-worker".into(),
            "/token=deadbeef".into(),
            "/elevated".into(),
        ])
        .unwrap();
        assert!(args.worker && args.elevated);
        assert_eq!(args.pipe.as_deref(), Some(r"\\.\pipe\dropkit-1-ab-worker"));
        assert_eq!(args.token.as_deref(), Some("deadbeef"));
        assert!(parse_args(["/pipe".into()]).is_err());
    }

    #[test]
    fn parses_update_args() {
        let args = parse_args([
            "/update".into(),
            "/silent".into(),
            "/feed=https://example.com/feed.json".into(),
        ])
        .unwrap();
        assert!(args.update && args.silent);
        assert_eq!(args.feed.as_deref(), Some("https://example.com/feed.json"));
        assert!(parse_args(["/check-update".into()]).unwrap().check_update);
        assert!(parse_args(["/feed".into()]).is_err());
    }

    #[test]
    fn rejects_unknown_and_missing_value() {
        assert!(parse_args(["/bogus".into()]).is_err());
        assert!(parse_args(["/dir".into()]).is_err());
        assert!(parse_args(["positional".into()]).is_err());
    }
}
