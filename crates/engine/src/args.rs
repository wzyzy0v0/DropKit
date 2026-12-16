//! Setup.exe command-line arguments. Slash style is canonical; `--` aliases
//! are accepted. Parsing is hand-written on purpose: the stub must stay
//! small and dependency-light.

use std::path::PathBuf;

use crate::config::InstallScope;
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
    /// Install scope for this run (`/scope=user|machine`).
    pub scope: Option<InstallScope>,
    /// Progress-only wizard, no interaction (`/passive`).
    pub passive: bool,
    pub norestart: bool,
    pub forcerestart: bool,
    pub result_json: Option<PathBuf>,
    pub log_append: bool,
    pub lang: Option<String>,
    pub repair: bool,
    pub verify: bool,
    /// Roll back an interrupted install/update transaction.
    pub recover: bool,
    pub keep_user_data: bool,
    pub answers: Option<PathBuf>,
    pub disable_hooks: bool,
    pub force_adopt_services: Vec<String>,
    /// service name -> account (`/service-account=name=account`)
    pub service_accounts: Vec<(String, String)>,
    /// service name -> environment variable holding the password
    pub service_password_envs: Vec<(String, String)>,
    /// Update channel for this check/update (`/channel=beta`).
    pub channel: Option<String>,
    pub ignore_rollout: bool,
}

pub const HELP: &str = "\
DropKit installer

Usage: setup.exe [options]

  /silent            install without interaction
  /verysilent        same as /silent
  /quiet             same as /silent
  /passive           progress only, no interaction, no finish page
  /scope=user|machine
                     install for the current user (no administrator
                     rights) or for all users, when the package allows both
  /dir=PATH          install directory
  /log=PATH          write install log to PATH (default: %TEMP%\\DropKit)
  /log-append        append to the log instead of overwriting
  /result-json=PATH  write the structured operation result to PATH
  /lang=xx-YY        wizard language
  /components=a,b    install only these components (plus required ones)
  /answers=PATH      custom-page answers from a JSON file
  /uninstall         uninstall instead of install
  /keep-user-data    with /uninstall: keep user files in the folder
  /repair            repair the installed application
  /verify            check installed files/integration, report drift
  /recover           roll back an interrupted install/update
                     (also runs automatically before install,
                     update, repair and uninstall)
  /allow-downgrade   allow installing an older version over a newer one
  /check-update      check the update feed and report (no changes)
  /update            download and apply the newest update
  /feed=URL_OR_PATH  update feed source (overrides [update] feed_url)
  /channel=NAME      update channel for this check/update
  /ignore-rollout    bypass update rollout bucketing (support/testing)
  /norestart         never restart; report 3010 when a restart is needed
  /forcerestart      restart after a successful silent/passive operation
  /disable-hooks     skip configured hooks (required hooks then fail)
  /force-adopt-service=NAME
                     take over an existing same-name service
  /service-account=NAME=ACCOUNT
                     run a declared service as ACCOUNT
  /service-password-env=NAME=ENVVAR
                     read that service account password from ENVVAR
  /help              show this help
  /worker /pipe=NAME /token=HEX
                     internal: elevated worker for the graphical wizard,
                     started by the installer itself; do not use directly
  /cleanup-dir=PATH /wait-pid=PID
                     internal: post-uninstall cleanup helper run from
                     %TEMP%; do not use directly

Exit codes: 0 ok, 1 generic failure, 2 invalid arguments,
3 elevation failed, 4 payload corrupt, 5 failed and rolled back,
6 downgrade refused, 7 dependency unmet, 8 drift detected,
9 hook failed, 10 system integration failed, 3010 restart required.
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
            "passive" => out.passive = true,
            "scope" => {
                let v = need_value(&key, &value)?;
                out.scope = Some(InstallScope::parse(&v).ok_or_else(|| {
                    Error::InvalidArgs(format!("/scope must be user or machine, got '{v}'"))
                })?);
            }
            "norestart" => out.norestart = true,
            "forcerestart" => out.forcerestart = true,
            "result-json" => out.result_json = Some(PathBuf::from(need_value(&key, &value)?)),
            "log-append" => out.log_append = true,
            "lang" => out.lang = Some(need_value(&key, &value)?),
            "repair" => out.repair = true,
            "verify" => out.verify = true,
            "recover" => out.recover = true,
            "keep-user-data" => out.keep_user_data = true,
            "answers" => out.answers = Some(PathBuf::from(need_value(&key, &value)?)),
            "disable-hooks" => out.disable_hooks = true,
            "force-adopt-service" => out.force_adopt_services.push(need_value(&key, &value)?),
            "service-account" => {
                let v = need_value(&key, &value)?;
                let (name, account) = v.split_once('=').ok_or_else(|| {
                    Error::InvalidArgs("/service-account expects NAME=ACCOUNT".into())
                })?;
                out.service_accounts
                    .push((name.to_string(), account.to_string()));
            }
            "service-password-env" => {
                let v = need_value(&key, &value)?;
                let (name, env) = v.split_once('=').ok_or_else(|| {
                    Error::InvalidArgs("/service-password-env expects NAME=ENVVAR".into())
                })?;
                out.service_password_envs
                    .push((name.to_string(), env.to_string()));
            }
            "channel" => {
                let v = need_value(&key, &value)?;
                if !crate::config::is_slug(&v) {
                    return Err(Error::InvalidArgs(format!("/channel '{v}' must be a slug")));
                }
                out.channel = Some(v);
            }
            "ignore-rollout" => out.ignore_rollout = true,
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
    // Conflicts are argument errors, never silently resolved.
    let modes = [
        out.uninstall,
        out.update,
        out.check_update,
        out.repair,
        out.verify,
        out.recover,
    ]
    .iter()
    .filter(|m| **m)
    .count();
    if modes > 1 {
        return Err(Error::InvalidArgs(
            "/uninstall, /update, /check-update, /repair, /verify and /recover are mutually exclusive".into(),
        ));
    }
    if out.norestart && out.forcerestart {
        return Err(Error::InvalidArgs(
            "/norestart and /forcerestart conflict".into(),
        ));
    }
    if out.keep_user_data && !out.uninstall {
        return Err(Error::InvalidArgs(
            "/keep-user-data is only valid with /uninstall".into(),
        ));
    }
    if (out.channel.is_some() || out.ignore_rollout) && out.uninstall {
        return Err(Error::InvalidArgs(
            "/channel and /ignore-rollout cannot combine with /uninstall".into(),
        ));
    }
    if out.passive && out.silent {
        out.passive = false; // the quieter mode wins
    }
    Ok(out)
}

/// Load `/answers=PATH` JSON, validating page ids against the spec.
pub fn load_answers_file(
    path: &std::path::Path,
    spec: &crate::config::InstallerSpec,
) -> Result<std::collections::BTreeMap<String, crate::config::AnswerValue>> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        Error::InvalidArgs(format!("cannot read answers file {}: {e}", path.display()))
    })?;
    let answers: std::collections::BTreeMap<String, crate::config::AnswerValue> =
        serde_json::from_str(&text).map_err(|e| {
            Error::InvalidArgs(format!("answers file {} is not valid: {e}", path.display()))
        })?;
    for id in answers.keys() {
        if !spec.ui.pages.iter().any(|page| &page.id == id) {
            return Err(Error::InvalidArgs(format!(
                "answers file names unknown page '{id}'"
            )));
        }
    }
    Ok(answers)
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
