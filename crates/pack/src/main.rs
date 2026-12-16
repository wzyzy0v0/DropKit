//! DropKit packaging CLI: init / validate / build / inspect / feed / sign.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use engine::feed_signing;
use engine::{
    build_package_with_frontend, collect_files, collect_frontend_files, feed_for_release_with_data,
    read_app_icon, read_license_text, FrontendSource, InstallerSpec, Package, Signer,
    SigntoolSigner,
};

/// Authenticode signing options, shared by `build` and `sign`.
/// Resolution order: these flags, then DROPKIT_* environment
/// variables, then the config `[signing]` section (build only).
/// The .pfx password is read from DROPKIT_CERT_PASSWORD only.
#[derive(Args, Clone, Default)]
struct SigningArgs {
    /// Path to signtool.exe
    #[arg(long)]
    signtool: Option<PathBuf>,
    /// SHA-1 thumbprint of a code-signing certificate in the
    /// current user's certificate store
    #[arg(long)]
    cert_thumbprint: Option<String>,
    /// Path to a .pfx certificate file
    #[arg(long)]
    cert_file: Option<PathBuf>,
    /// RFC 3161 timestamp server URL (https://)
    #[arg(long)]
    timestamp_url: Option<String>,
    /// Do not sign, even when a certificate is configured
    #[arg(long)]
    no_sign: bool,
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Resolve signing options; `Ok(None)` means do not sign.
fn resolve_signer(
    args: &SigningArgs,
    spec: Option<&InstallerSpec>,
    config_dir: Option<&Path>,
) -> Result<Option<SigntoolSigner>, String> {
    if args.no_sign {
        return Ok(None);
    }
    let config = spec.and_then(|spec| spec.signing.clone());
    if let Some(config) = &config {
        if config.enabled == Some(false)
            && args.cert_thumbprint.is_none()
            && args.cert_file.is_none()
        {
            return Ok(None);
        }
    }
    let thumbprint = args
        .cert_thumbprint
        .clone()
        .or_else(|| env_var("DROPKIT_CERT_THUMBPRINT"))
        .or_else(|| config.as_ref().and_then(|c| c.cert_thumbprint.clone()));
    let cert_file = args
        .cert_file
        .clone()
        .or_else(|| env_var("DROPKIT_CERT_FILE").map(PathBuf::from))
        .or_else(|| {
            config.as_ref().and_then(|c| {
                c.cert_file.as_ref().map(|file| {
                    let path = PathBuf::from(file);
                    match config_dir {
                        Some(dir) if path.is_relative() => dir.join(path),
                        _ => path,
                    }
                })
            })
        });
    if thumbprint.is_none() && cert_file.is_none() {
        // Signing was explicitly requested in config but no
        // certificate is available: fail loudly instead of
        // shipping an unsigned package by accident.
        if config.as_ref().and_then(|c| c.enabled) == Some(true) {
            return Err(
                "[signing] enabled = true but no certificate configured (cert_thumbprint, cert_file, or DROPKIT_CERT_* environment)"
                    .into(),
            );
        }
        return Ok(None);
    }
    let signtool = args
        .signtool
        .clone()
        .or_else(|| env_var("DROPKIT_SIGNTOOL").map(PathBuf::from))
        .or_else(|| {
            config
                .as_ref()
                .and_then(|c| c.signtool.clone())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| {
            PathBuf::from(if cfg!(windows) {
                "signtool.exe"
            } else {
                "signtool"
            })
        });
    let timestamp_url = args
        .timestamp_url
        .clone()
        .or_else(|| env_var("DROPKIT_TIMESTAMP_URL"))
        .or_else(|| config.as_ref().and_then(|c| c.timestamp_url.clone()));
    Ok(Some(SigntoolSigner {
        signtool,
        cert_thumbprint: thumbprint,
        cert_file,
        cert_password_env: "DROPKIT_CERT_PASSWORD".into(),
        timestamp_url,
        description: spec.map(|spec| spec.app.name.clone()),
    }))
}

#[derive(Parser)]
#[command(name = "dropkit", about = "DropKit packaging tool", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write a starter installer.toml
    Init {
        /// Where to write it
        #[arg(default_value = "installer.toml")]
        path: PathBuf,
    },
    /// Check a config file (schema + source files exist)
    Validate {
        config: PathBuf,
        /// Fail when a declared language misses wizard string keys
        #[arg(long)]
        strict_i18n: bool,
    },
    /// Build a single-file setup executable
    Build {
        config: PathBuf,
        /// Stub executable to append the payload to
        #[arg(long)]
        stub: PathBuf,
        /// Output setup executable
        #[arg(long)]
        out: PathBuf,
        /// zstd compression level (1-22)
        #[arg(long, default_value_t = 19)]
        level: i32,
        /// WinUI front-end publish directory to pack into the package.
        /// Without it the package is silent-only (double-click shows the
        /// native fallback wizard).
        #[arg(long)]
        ui_dir: Option<PathBuf>,
        /// Front-end executable name inside --ui-dir
        #[arg(long, default_value = "DropKit.UI.exe")]
        ui_exe: String,
        /// Windows App SDK major.minor the front end was built against;
        /// the stub only launches it when that framework package exists
        #[arg(long, default_value = "2.7")]
        ui_runtime_version: String,
        #[command(flatten)]
        signing: SigningArgs,
    },
    /// Write an update feed (feed.json) for this config's release
    Feed {
        config: PathBuf,
        /// Where to write the feed JSON
        #[arg(long)]
        out: PathBuf,
        /// Prefix for each file's download source: an https://
        /// base URL or a relative directory (e.g. "files").
        /// Without it, files sit next to the feed at their
        /// install paths.
        #[arg(long)]
        base_url: Option<String>,
        /// Also copy the release files into this directory
        /// (mirroring install paths) for upload next to the feed
        #[arg(long)]
        copy_to: Option<PathBuf>,
        /// Release-notes page recorded in the feed (shown by the
        /// update wizard as "view release notes")
        #[arg(long)]
        notes_url: Option<String>,
        /// Ed25519 signing key file from `dropkit keygen` (repeatable).
        /// Also DROPKIT_UPDATE_KEY_FILE / DROPKIT_UPDATE_PRIVATE_KEY.
        #[arg(long = "sign-key")]
        sign_keys: Vec<PathBuf>,
        /// Channel to publish (default: config channel)
        #[arg(long)]
        channel: Option<String>,
        /// Payload architecture: x64, arm64 or any
        #[arg(long)]
        arch: Option<String>,
        /// Rollout percentage 0-100
        #[arg(long)]
        rollout_percent: Option<u8>,
        /// Mark the release mandatory (bypasses rollout)
        #[arg(long)]
        mandatory: bool,
        /// Installs older than this must take the release
        #[arg(long)]
        min_supported_version: Option<String>,
        /// Feed sequence (default: previous + 1 when merging)
        #[arg(long)]
        sequence: Option<u64>,
        /// Days until the feed expires (0 = no expiry, not advised)
        #[arg(long, default_value_t = 90)]
        expires_days: u64,
        /// Do not merge with the existing feed at --out
        #[arg(long)]
        no_merge: bool,
        /// Releases to keep when merging
        #[arg(long, default_value_t = 3)]
        keep_releases: usize,
        /// Publish unsigned even when the config requires signatures
        #[arg(long)]
        allow_unsigned: bool,
        /// Feed schema version to write (1 = legacy, 2 = current)
        #[arg(long, default_value_t = 2)]
        feed_schema_version: u32,
    },
    /// Generate an Ed25519 update-feed signing key
    Keygen {
        /// Where to write the key file (JSON, keep it secret)
        #[arg(long)]
        out: PathBuf,
        /// Overwrite an existing key file
        #[arg(long)]
        force: bool,
    },
    /// Verify a feed against a config's trust keys
    VerifyFeed {
        feed: PathBuf,
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        channel: Option<String>,
    },
    /// Generate winget manifests for a built installer
    Winget {
        config: PathBuf,
        /// Built setup executable (hashed for the manifest)
        #[arg(long)]
        installer: PathBuf,
        /// Public download URL of the installer
        #[arg(long)]
        installer_url: String,
        /// Expected installer SHA-256 (cross-checked)
        #[arg(long)]
        installer_sha256: Option<String>,
        #[arg(long, default_value = "x64")]
        arch: String,
        /// Output directory for the three manifest files
        #[arg(long)]
        out: PathBuf,
        /// Lay out as manifests/<letter>/<Publisher>/<Package>/<version>
        #[arg(long)]
        repo_layout: bool,
        #[arg(long, default_value = "1.6.0")]
        manifest_version: String,
        #[arg(long)]
        release_notes_url: Option<String>,
        /// Release date YYYY-MM-DD (default: today, UTC)
        #[arg(long)]
        release_date: Option<String>,
        #[arg(long)]
        no_release_date: bool,
        #[arg(long)]
        package_id: Option<String>,
        /// For scope=both packages: emit only this scope's node
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        require_explicit_upgrade: bool,
        #[arg(long)]
        no_require_explicit_upgrade: bool,
        /// Overwrite existing manifest files
        #[arg(long)]
        force: bool,
    },
    /// Sign a built package with signtool (Authenticode)
    Sign {
        package: PathBuf,
        #[command(flatten)]
        signing: SigningArgs,
    },
    /// Show what is inside a packaged setup executable, or with
    /// --installed an installed app's state and audit tail
    Inspect {
        package: Option<PathBuf>,
        #[arg(long)]
        json: bool,
        /// App id of an installed application to inspect
        #[arg(long)]
        installed: Option<String>,
    },
}

const TEMPLATE: &str = r#"# DropKit installer configuration
# Full field reference: docs/配置schema.md

[app]
name = "My App"
version = "1.0.0"
publisher = "Your Name"
id = "my-app"
# install_dir = "{ProgramFiles}\\My App"
main_exe = "MyApp.exe"
# icon = "app.ico"

[[files]]
source = "app"

# Graphical wizard. mode: auto (WinUI if packed + runtime
# present, else native fallback), fallback, or none.
# Pack a front end with: dropkit build ... --ui-dir <publish-dir>
# [ui]
# mode = "auto"
# license = "license.txt"
#
# Custom wizard page (info / text / checkbox / radio):
# [[ui.pages]]
# id = "extras"
# kind = "checkbox"
# title = "Optional content"
# [[ui.pages.options]]
# id = "docs"
# label = "Documentation"
# default = true
# component = "docs"
#
# Dependencies detected before install (kind: windows-app-runtime,
# dotnet, webview2, vcredist, custom). action: prompt (stop, exit 7),
# install (download, verify sha256, silent-install), warn.
# [[dependencies]]
# id = "webview2"
# name = "Microsoft Edge WebView2 Runtime"
# kind = "webview2"
# action = "install"
# url = "https://example.com/webview2-setup.exe"
# silent_args = "/silent /install"
# sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
#
# Install scope: machine (all users, administrator), user (current
# user only, no administrator), or both (wizard/CLI chooses).
# scope = "both"
# default_scope = "user"
# arch = "x64"            # x64, arm64 or any
#
# System integration (machine scope): environment variables,
# Windows services and firewall rules are journaled and removed
# on uninstall. Restricted hooks run packaged programs only.
# [[environment]]
# name = "PATH"
# action = "append"
# value = "{install_dir}"
# [[services]]
# name = "MyAppService"
# binary = "service.exe"
# start = "auto"
# [[firewall_rules]]
# name = "My App"
# direction = "in"
# protocol = "tcp"
# local_ports = "8080"
# [[hooks]]
# phase = "post_install"
# action = "run"
# program = "init.exe"
# timeout_ms = 30000
#
# Incremental updates: publish feed.json (dropkit feed) plus the
# release files; the installed setup updates with /update.
# Sign the feed: dropkit keygen --out update-key.json, put the
# printed public_key here, publish with dropkit feed --sign-key.
# [update]
# feed_url = "https://example.com/my-app/{channel}/{arch}/feed.json"
# channel = "stable"
# public_key = "<64 hex chars from dropkit keygen>"
# require_signature = true
#
# winget manifests: dropkit winget installer.toml --installer
# MyAppSetup.exe --installer-url https://... --out manifests
# [winget]
# package_identifier = "Publisher.MyApp"
# license = "MIT"
# short_description = "My App"
#
# Authenticode signing after packaging (external signtool; the
# certificate is yours to supply). Password via DROPKIT_CERT_PASSWORD.
# [signing]
# cert_thumbprint = "0000000000000000000000000000000000000000"
# timestamp_url = "https://timestamp.example.com"
"#;

/// Load Ed25519 signing seeds from key files / environment.
/// Private material is never printed.
fn load_signing_seeds(paths: &[PathBuf]) -> Result<Vec<[u8; 32]>, String> {
    let mut files: Vec<PathBuf> = paths.to_vec();
    if let Some(env_file) = env_var("DROPKIT_UPDATE_KEY_FILE") {
        files.push(PathBuf::from(env_file));
    }
    let mut seeds = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file)
            .map_err(|e| format!("cannot read key file {}: {e}", file.display()))?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("key file {} is not valid JSON: {e}", file.display()))?;
        let private = value
            .get("private_key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("key file {} has no private_key", file.display()))?;
        let bytes = feed_signing::hex_decode(private)
            .filter(|b| b.len() == 32)
            .ok_or_else(|| {
                format!(
                    "key file {} private_key must be 64 hex chars",
                    file.display()
                )
            })?;
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&bytes);
        seeds.push(seed);
    }
    if let Some(private) = env_var("DROPKIT_UPDATE_PRIVATE_KEY") {
        let bytes = feed_signing::hex_decode(&private)
            .filter(|b| b.len() == 32)
            .ok_or("DROPKIT_UPDATE_PRIVATE_KEY must be 64 hex chars")?;
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&bytes);
        seeds.push(seed);
    }
    Ok(seeds)
}

fn in_git_worktree(path: &Path) -> bool {
    let mut dir = path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    if dir.as_os_str().is_empty() {
        dir = PathBuf::from(".");
    }
    let mut current = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(dir);
    loop {
        if current.join(".git").exists() {
            return true;
        }
        if !current.pop() {
            return false;
        }
    }
}

fn load_spec(config: &Path) -> Result<(InstallerSpec, PathBuf), String> {
    let text = std::fs::read_to_string(config)
        .map_err(|e| format!("cannot read {}: {e}", config.display()))?;
    let spec = InstallerSpec::from_toml(&text).map_err(|e| e.to_string())?;
    let base = config
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    Ok((spec, base))
}

/// `inspect --installed <app-id>`: read-only state + audit tail.
fn inspect_installed(app_id: &str, json: bool) -> Result<(), String> {
    let platform = engine::default_platform();
    let mut found = Vec::new();
    for scope in [engine::InstallScope::Machine, engine::InstallScope::User] {
        if let Some(dir) = platform.registered_install_location_scoped(app_id, scope) {
            if let Some(state) = engine::InstalledState::load(&dir) {
                found.push((scope, dir, state));
            }
        }
    }
    if found.is_empty() {
        return Err(format!("no installed app with id '{app_id}' found"));
    }
    for (scope, dir, state) in &found {
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "app_id": state.app_id,
                    "version": state.version,
                    "scope": scope.as_str(),
                    "arch": state.arch,
                    "install_dir": dir.to_string_lossy(),
                    "language": state.language,
                    "channel": state.channel,
                    "feed_sequence": state.feed_sequence,
                    "components": state.components,
                })
            );
        } else {
            println!(
                "{} {} ({}, {}) at {}",
                state.name,
                state.version,
                scope.as_str(),
                state.arch,
                dir.display()
            );
            println!(
                "language: {}, channel: {}, feed sequence: {}",
                state.language, state.channel, state.feed_sequence
            );
            let audit = platform.audit_dir(*scope).join(format!("{app_id}.jsonl"));
            if let Ok(text) = std::fs::read_to_string(&audit) {
                println!("audit tail ({}):", audit.display());
                for line in text.lines().rev().take(5).collect::<Vec<_>>().iter().rev() {
                    println!("  {line}");
                }
            }
        }
    }
    Ok(())
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Command::Init { path } => {
            if path.exists() {
                return Err(format!(
                    "{} already exists, not overwriting",
                    path.display()
                ));
            }
            std::fs::write(&path, TEMPLATE)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            println!("wrote {}", path.display());
            Ok(())
        }
        Command::Validate {
            config,
            strict_i18n,
        } => {
            let (spec, base) = load_spec(&config)?;
            let files = collect_files(&spec, &base).map_err(|e| e.to_string())?;
            // A configured license file must exist now, not at build time
            // on another machine.
            let license = read_license_text(&spec, &base).map_err(|e| e.to_string())?;
            // A configured icon must exist and parse now, not at
            // build time on another machine.
            let icon = read_app_icon(&spec, &base).map_err(|e| e.to_string())?;
            println!(
                "ok: {} {} ({}), {} file(s) to package, ui mode {:?}{}{}",
                spec.app.name,
                spec.app.version,
                spec.app.id,
                files.len(),
                spec.ui.mode,
                if license.is_some() {
                    ", license ok"
                } else {
                    ""
                },
                match &icon {
                    Some((name, data)) => format!(", icon {name} ({} bytes)", data.len()),
                    None => String::new(),
                }
            );
            if !spec.ui.pages.is_empty() {
                println!("custom pages: {}", spec.ui.pages.len());
            }
            if !spec.dependencies.is_empty() {
                println!("dependencies: {}", spec.dependencies.len());
            }
            if let Some(update) = &spec.update {
                println!(
                    "update feed: {} (channel {}, enabled {})",
                    update.feed_url.as_deref().unwrap_or("not set"),
                    update.channel(),
                    update.enabled
                );
                for key in update.trust_keys() {
                    let public = feed_signing::hex_decode(&key.public_key).unwrap_or_default();
                    println!(
                        "update trust key: {} (channels {})",
                        feed_signing::key_id_for(&public),
                        if key.channels.is_empty() {
                            "all".to_string()
                        } else {
                            key.channels.join(",")
                        }
                    );
                }
            }
            for warning in spec.warnings() {
                println!("warning: {warning}");
            }
            // Language coverage over shipped locale tables.
            let locales = engine::read_locales(&spec, &base).map_err(|e| e.to_string())?;
            let mut tables = locales.clone();
            for (lang, table) in &spec.strings {
                tables
                    .entry(lang.clone())
                    .or_default()
                    .extend(table.clone());
            }
            let mut strict_failed = false;
            for (lang, present, missing) in engine::i18n::coverage(&tables) {
                println!(
                    "language {lang}: {present}/{} strings",
                    engine::i18n::STRING_KEYS.len()
                );
                if !missing.is_empty() {
                    println!("  missing: {}", missing.join(", "));
                    if strict_i18n {
                        strict_failed = true;
                    }
                }
            }
            if strict_failed {
                return Err("strict i18n: declared languages miss wizard string keys".into());
            }
            Ok(())
        }
        Command::Build {
            config,
            stub,
            out,
            level,
            ui_dir,
            ui_exe,
            ui_runtime_version,
            signing,
        } => {
            if !(1..=22).contains(&level) {
                return Err("zstd level must be between 1 and 22".into());
            }
            let (spec, base) = load_spec(&config)?;
            let stub_bytes = std::fs::read(&stub)
                .map_err(|e| format!("cannot read stub {}: {e}", stub.display()))?;
            let frontend = ui_dir.map(|dir| FrontendSource {
                dir,
                exe: ui_exe,
                runtime_version: ui_runtime_version,
            });
            if let Some(source) = &frontend {
                // Fail before compressing anything if the publish
                // directory is wrong (missing exe, empty, ...).
                let ui_files = collect_frontend_files(source).map_err(|e| e.to_string())?;
                println!(
                    "front end: {} ({} file(s) from {})",
                    source.exe,
                    ui_files.len(),
                    source.dir.display()
                );
            }
            let package =
                build_package_with_frontend(&spec, &base, &stub_bytes, level, frontend.as_ref())
                    .map_err(|e| e.to_string())?;
            std::fs::write(&out, &package)
                .map_err(|e| format!("cannot write {}: {e}", out.display()))?;
            println!(
                "built {} ({} bytes, stub {} + payload {})",
                out.display(),
                package.len(),
                stub_bytes.len(),
                package.len() - stub_bytes.len()
            );
            if let Some(signer) = resolve_signer(&signing, Some(&spec), Some(&base))? {
                signer.sign(&out).map_err(|e| e.to_string())?;
                let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                println!("signed {} ({size} bytes)", out.display());
            }
            Ok(())
        }
        Command::Feed {
            config,
            out,
            base_url,
            copy_to,
            notes_url,
            sign_keys,
            channel,
            arch,
            rollout_percent,
            mandatory,
            min_supported_version,
            sequence,
            expires_days,
            no_merge,
            keep_releases,
            allow_unsigned,
            feed_schema_version,
        } => {
            let (spec, base) = load_spec(&config)?;
            let channel = channel.unwrap_or_else(|| {
                spec.update
                    .as_ref()
                    .map(|u| u.channel().to_string())
                    .unwrap_or_else(|| "stable".into())
            });
            let collected = collect_files(&spec, &base).map_err(|e| e.to_string())?;
            let mut entries = Vec::new();
            for (disk, dest, _component) in &collected {
                let data = std::fs::read(disk)
                    .map_err(|e| format!("cannot read {}: {e}", disk.display()))?;
                entries.push((dest.clone(), data.clone()));
                if let Some(copy_to) = &copy_to {
                    let target = copy_to.join(dest.replace('/', std::path::MAIN_SEPARATOR_STR));
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
                    }
                    std::fs::write(&target, &data)
                        .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
                }
            }
            let mut feed = feed_for_release_with_data(&spec, entries, base_url.as_deref());
            feed.channel = channel.clone();
            feed.schema_version = feed_schema_version;
            feed.releases[0].notes_url = notes_url;
            if let Some(arch) = arch {
                feed.releases[0].arch = arch;
            }
            if let Some(rollout) = rollout_percent {
                if rollout > 100 {
                    return Err("--rollout-percent must be 0-100".into());
                }
                feed.releases[0].rollout_percent = rollout;
            }
            feed.releases[0].mandatory = mandatory;
            feed.releases[0].min_supported_version = min_supported_version;

            // Merge with the existing feed at --out: verify it first
            // when trust keys are configured, keep older releases.
            let mut previous_sequence = 0u64;
            if !no_merge && out.exists() {
                let old_bytes = std::fs::read(&out)
                    .map_err(|e| format!("cannot read {}: {e}", out.display()))?;
                let (trust_keys, require) = match &spec.update {
                    Some(update) => (update.trust_keys(), update.signature_required()),
                    None => (Vec::new(), false),
                };
                let (old_value, verification) = feed_signing::verify_feed_bytes(
                    &old_bytes,
                    &trust_keys,
                    &channel,
                    require,
                    0,
                    "",
                    engine::timeutil::now_unix(),
                )
                .map_err(|e| format!("existing feed {} does not verify: {e}", out.display()))?;
                let old: engine::UpdateFeed = serde_json::from_value(old_value)
                    .map_err(|e| format!("existing feed {} is invalid: {e}", out.display()))?;
                if old.app_id != spec.app.id {
                    return Err(format!(
                        "existing feed is for app '{}', config is '{}'",
                        old.app_id, spec.app.id
                    ));
                }
                if old.channel != channel {
                    return Err(format!(
                        "existing feed channel is '{}', publishing '{}'",
                        old.channel, channel
                    ));
                }
                previous_sequence = verification.sequence.max(old.sequence);
                for release in old.releases {
                    if release.version != feed.releases[0].version
                        || release.arch != feed.releases[0].arch
                    {
                        feed.releases.push(release);
                    }
                }
                feed.releases.truncate(keep_releases.max(1));
            }
            let now = engine::timeutil::now_unix();
            feed.sequence = sequence.unwrap_or(previous_sequence + 1);
            feed.issued_at = Some(engine::timeutil::format_rfc3339_utc(now));
            if expires_days == 0 {
                println!("warning: feed has no expiry; a replayed old feed stays valid");
                feed.expires_at = None;
            } else {
                feed.expires_at = Some(engine::timeutil::format_rfc3339_utc(
                    now + (expires_days as i64) * 86_400,
                ));
            }

            let seeds = load_signing_seeds(&sign_keys)?;
            let (trust_keys, require) = match &spec.update {
                Some(update) => (update.trust_keys(), update.signature_required()),
                None => (Vec::new(), false),
            };
            if seeds.is_empty() {
                if require && !allow_unsigned {
                    return Err(
                        "config requires signed feeds but no signing key given (--sign-key, DROPKIT_UPDATE_KEY_FILE or DROPKIT_UPDATE_PRIVATE_KEY); pass --allow-unsigned to override"
                            .into(),
                    );
                }
                if require {
                    println!("warning: publishing an unsigned feed (--allow-unsigned)");
                }
            } else {
                for seed in &seeds {
                    let public = feed_signing::public_key_hex(seed);
                    if trust_keys.is_empty() {
                        println!(
                            "warning: signing key {public} is not in the config; add public_key = \"{public}\" to [update] or clients will reject this feed"
                        );
                    } else if !trust_keys
                        .iter()
                        .any(|key| key.public_key.eq_ignore_ascii_case(&public))
                    {
                        return Err(format!(
                            "signing key {public} is not in the config trust set; clients would reject this feed"
                        ));
                    }
                }
            }
            let mut value = serde_json::to_value(&feed).map_err(|e| e.to_string())?;
            if !seeds.is_empty() {
                let signatures =
                    feed_signing::signatures_for(&value, &seeds).map_err(|e| e.to_string())?;
                value["signatures"] = signatures;
            }
            let json = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
            if let Some(parent) = out.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
                }
            }
            std::fs::write(&out, json)
                .map_err(|e| format!("cannot write {}: {e}", out.display()))?;
            println!(
                "wrote {} ({} {}, channel {}, sequence {}, {} release(s), {})",
                out.display(),
                spec.app.id,
                spec.app.version,
                channel,
                feed.sequence,
                feed.releases.len(),
                if seeds.is_empty() {
                    "unsigned"
                } else {
                    "signed"
                }
            );
            Ok(())
        }
        Command::Keygen { out, force } => {
            if out.exists() && !force {
                return Err(format!(
                    "{} already exists; pass --force to replace the key",
                    out.display()
                ));
            }
            let mut seed = [0u8; 32];
            getrandom::getrandom(&mut seed).map_err(|e| format!("random source failed: {e}"))?;
            let public = feed_signing::public_key_hex(&seed);
            let public_bytes = feed_signing::hex_decode(&public).unwrap_or_default();
            let key_id = feed_signing::key_id_for(&public_bytes);
            let document = serde_json::json!({
                "algorithm": "ed25519",
                "key_id": key_id,
                "public_key": public,
                "private_key": feed_signing::hex_encode(&seed),
                "created_at": engine::timeutil::format_rfc3339_utc(engine::timeutil::now_unix()),
            });
            if let Some(parent) = out.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
                }
            }
            std::fs::write(
                &out,
                serde_json::to_string_pretty(&document).map_err(|e| e.to_string())?,
            )
            .map_err(|e| format!("cannot write {}: {e}", out.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o600));
            }
            if in_git_worktree(&out) {
                println!(
                    "warning: {} is inside a git worktree; do not commit the private key",
                    out.display()
                );
            }
            println!("wrote signing key {}", out.display());
            println!("key_id: {key_id}");
            println!("public_key: {public}");
            println!("add to installer.toml:");
            println!("[update]");
            println!("public_key = \"{public}\"");
            println!("require_signature = true");
            Ok(())
        }
        Command::VerifyFeed {
            feed,
            config,
            channel,
        } => {
            let (spec, _base) = load_spec(&config)?;
            let channel = channel.unwrap_or_else(|| {
                spec.update
                    .as_ref()
                    .map(|u| u.channel().to_string())
                    .unwrap_or_else(|| "stable".into())
            });
            let bytes =
                std::fs::read(&feed).map_err(|e| format!("cannot read {}: {e}", feed.display()))?;
            let (trust_keys, require) = match &spec.update {
                Some(update) => (update.trust_keys(), update.signature_required()),
                None => (Vec::new(), false),
            };
            let (value, verification) = feed_signing::verify_feed_bytes(
                &bytes,
                &trust_keys,
                &channel,
                require,
                0,
                "",
                engine::timeutil::now_unix(),
            )
            .map_err(|e| e.to_string())?;
            let parsed: engine::UpdateFeed =
                serde_json::from_value(value).map_err(|e| e.to_string())?;
            if parsed.app_id != spec.app.id {
                return Err(format!(
                    "feed is for app '{}', config is '{}'",
                    parsed.app_id, spec.app.id
                ));
            }
            println!(
                "ok: {} channel {} sequence {} ({}), {} release(s)",
                parsed.app_id,
                parsed.channel,
                verification.sequence,
                if verification.signed {
                    format!(
                        "signed, key {}",
                        verification.key_id.as_deref().unwrap_or("")
                    )
                } else {
                    "unsigned legacy".to_string()
                },
                parsed.releases.len()
            );
            Ok(())
        }
        Command::Winget {
            config,
            installer,
            installer_url,
            installer_sha256,
            arch,
            out,
            repo_layout,
            manifest_version,
            release_notes_url,
            release_date,
            no_release_date,
            package_id,
            scope,
            require_explicit_upgrade,
            no_require_explicit_upgrade,
            force,
        } => {
            let (spec, _base) = load_spec(&config)?;
            if let Some(expected) = &installer_sha256 {
                let data = std::fs::read(&installer)
                    .map_err(|e| format!("cannot read {}: {e}", installer.display()))?;
                let actual = engine::package::sha256_hex(&data);
                if !actual.eq_ignore_ascii_case(expected) {
                    return Err(format!(
                        "installer sha256 mismatch: expected {expected}, actual {actual}"
                    ));
                }
            }
            let options = engine::winget::WingetOptions {
                package_id,
                arch,
                manifest_version,
                release_notes_url,
                release_date: if no_release_date {
                    None
                } else {
                    Some(release_date.unwrap_or_else(|| {
                        engine::timeutil::format_rfc3339_utc(engine::timeutil::now_unix())[..10]
                            .to_string()
                    }))
                },
                require_explicit_upgrade: if require_explicit_upgrade {
                    Some(true)
                } else if no_require_explicit_upgrade {
                    Some(false)
                } else {
                    None
                },
                scope,
            };
            let (files, warnings) =
                engine::winget::generate_manifests(&spec, &installer, &installer_url, &options)
                    .map_err(|e| e.to_string())?;
            let identifier = spec
                .winget
                .as_ref()
                .and_then(|w| w.package_identifier.clone())
                .or_else(|| options.package_id.clone())
                .unwrap_or_default();
            let out_dir = if repo_layout {
                out.join(engine::winget::repo_layout_dir(
                    &identifier,
                    &spec.app.version,
                ))
            } else {
                out.clone()
            };
            std::fs::create_dir_all(&out_dir)
                .map_err(|e| format!("cannot create {}: {e}", out_dir.display()))?;
            for (name, content) in &files {
                let target = out_dir.join(name);
                if target.exists() && !force {
                    return Err(format!(
                        "{} already exists; pass --force to overwrite",
                        target.display()
                    ));
                }
                std::fs::write(&target, content)
                    .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
                println!("wrote {}", target.display());
            }
            for warning in warnings {
                println!("warning: {warning}");
            }
            println!("next: winget validate --manifest {}", out_dir.display());
            println!("then test in Windows Sandbox and open a PR to microsoft/winget-pkgs");
            Ok(())
        }
        Command::Sign { package, signing } => {
            let opened = Package::open(&package).map_err(|e| e.to_string())?;
            let spec = opened.manifest.spec.clone();
            drop(opened);
            let signer = resolve_signer(&signing, Some(&spec), None)?.ok_or_else(|| {
                "no certificate configured: pass --cert-thumbprint or --cert-file, or set DROPKIT_CERT_THUMBPRINT / DROPKIT_CERT_FILE"
                    .to_string()
            })?;
            signer.sign(&package).map_err(|e| e.to_string())?;
            let size = std::fs::metadata(&package).map(|m| m.len()).unwrap_or(0);
            println!("signed {} ({size} bytes)", package.display());
            Ok(())
        }
        Command::Inspect {
            package,
            json,
            installed,
        } => {
            if let Some(app_id) = installed {
                return inspect_installed(&app_id, json);
            }
            let package = package.ok_or("inspect needs a package path or --installed <app-id>")?;
            let opened = Package::open(&package).map_err(|e| e.to_string())?;
            let manifest = &opened.manifest;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(manifest).map_err(|e| e.to_string())?
                );
            } else {
                let spec = &manifest.spec;
                println!(
                    "{} {} by {}",
                    spec.app.name, spec.app.version, spec.app.publisher
                );
                println!("id: {}", spec.app.id);
                println!("format version: {}", manifest.format_version);
                println!("ui mode: {:?}", spec.ui.mode);
                match &manifest.frontend {
                    Some(frontend) => println!(
                        "front end: {} ({} file(s), {} bytes raw, {} bytes compressed)",
                        frontend.exe,
                        frontend.files.len(),
                        frontend.raw_size(),
                        frontend.compressed_size()
                    ),
                    None => println!("front end: none (silent/fallback only)"),
                }
                println!(
                    "license text: {}",
                    if manifest.license_text.is_some() {
                        "embedded"
                    } else {
                        "none"
                    }
                );
                match &manifest.icon {
                    Some(icon) => println!("icon: {} ({} bytes)", icon.file.path, icon.file.size),
                    None => println!("icon: none"),
                }
                println!("custom pages: {}", spec.ui.pages.len());
                println!(
                    "scope: {:?}, arch: {}",
                    spec.app.scope,
                    spec.app.arch.as_str()
                );
                println!(
                    "integration: {} environment, {} service(s), {} firewall rule(s), {} hook(s)",
                    spec.environment.len(),
                    spec.services.len(),
                    spec.firewall_rules.len(),
                    spec.hooks.len()
                );
                println!(
                    "locales: {}",
                    manifest
                        .locales
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                println!(
                    "scope: {:?}, arch: {}",
                    spec.app.scope,
                    spec.app.arch.as_str()
                );
                println!(
                    "integration: {} environment, {} service(s), {} firewall rule(s), {} hook(s)",
                    spec.environment.len(),
                    spec.services.len(),
                    spec.firewall_rules.len(),
                    spec.hooks.len()
                );
                println!(
                    "locales: {}",
                    manifest
                        .locales
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                match opened.authenticode {
                    Some((offset, size)) => {
                        println!("signed: yes (certificate table {size} bytes at offset {offset})")
                    }
                    None => println!("signed: no"),
                }
                println!("dependencies: {}", spec.dependencies.len());
                match &spec.update {
                    Some(update) => println!(
                        "update feed: {} (channel {}, enabled {})",
                        update.feed_url.as_deref().unwrap_or("not set"),
                        update.channel(),
                        update.enabled
                    ),
                    None => println!("update feed: none"),
                }
                println!("files: {}", manifest.files.len());
                for f in &manifest.files {
                    println!(
                        "  {} ({} bytes, compressed {}, sha256 {}…)",
                        f.path,
                        f.size,
                        f.compressed_size,
                        &f.sha256[..12]
                    );
                }
            }
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}
