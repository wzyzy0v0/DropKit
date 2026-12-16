//! DropKit packaging CLI: init / validate / build / inspect / feed / sign.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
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
    Validate { config: PathBuf },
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
    },
    /// Sign a built package with signtool (Authenticode)
    Sign {
        package: PathBuf,
        #[command(flatten)]
        signing: SigningArgs,
    },
    /// Show what is inside a packaged setup executable
    Inspect {
        package: PathBuf,
        #[arg(long)]
        json: bool,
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
# Incremental updates: publish feed.json (dropkit feed) plus the
# release files; the installed setup updates with /update.
# [update]
# feed_url = "https://example.com/my-app/feed.json"
# channel = "stable"
#
# Authenticode signing after packaging (external signtool; the
# certificate is yours to supply). Password via DROPKIT_CERT_PASSWORD.
# [signing]
# cert_thumbprint = "0000000000000000000000000000000000000000"
# timestamp_url = "https://timestamp.example.com"
"#;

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
        Command::Validate { config } => {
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
        } => {
            let (spec, base) = load_spec(&config)?;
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
            feed.releases[0].notes_url = notes_url;
            let json = serde_json::to_string_pretty(&feed).map_err(|e| e.to_string())?;
            if let Some(parent) = out.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
                }
            }
            std::fs::write(&out, json)
                .map_err(|e| format!("cannot write {}: {e}", out.display()))?;
            println!(
                "wrote {} ({} {}, {} file(s))",
                out.display(),
                spec.app.id,
                spec.app.version,
                feed.releases[0].files.len()
            );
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
        Command::Inspect { package, json } => {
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
