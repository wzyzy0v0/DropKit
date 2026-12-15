//! DropKit packaging CLI: init / validate / build / inspect.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use engine::{
    build_package_with_frontend, collect_files, collect_frontend_files, read_app_icon,
    read_license_text, FrontendSource, InstallerSpec, Package,
};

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
