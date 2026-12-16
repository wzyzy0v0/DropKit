//! DropKit engine: configuration schema, package format, and the
//! journaled install/upgrade/uninstall core.
//!
//! Two ways in:
//! - Config file: parse TOML into [`InstallerSpec`], pack with the CLI.
//! - Code embedding: build an [`InstallerSpec`] in Rust and drive
//!   [`install`] / [`uninstall`] directly from your own stub binary.

pub mod args;
pub mod cleanup;
pub mod config;
pub mod dependencies;
pub mod error;
pub mod fetch;
pub mod hooks;
pub mod icon;
pub mod install;
pub mod journal;
pub mod package;
pub mod pe_icon;
pub mod platform;
pub mod protocol;
pub mod signing;
pub mod update;
#[cfg(windows)]
pub mod windows;

pub use args::{parse_args, InstallerArgs, HELP};
pub use cleanup::run_cleanup;
pub use config::{
    default_min_progress_ms, AnswerValue, CustomPageDef, CustomPageKind, CustomPageOption,
    Dependency, DependencyAction, DependencyKind, InstallerSpec, SigningConfig, UiConfig, UiMode,
    UpdateConfig, DEFAULT_MIN_PROGRESS_MS,
};
pub use dependencies::{
    ensure_dependencies, DependencyChecker, DependencyStatus, SystemDependencyChecker,
    UnknownDependencyChecker,
};
pub use error::{Error, ExitCode, Result};
pub use hooks::{HookContext, InstallHook, LogCallback, NoopHook, ProgressCallback};
pub use install::{
    default_install_dir, detect_existing_install, install, install_with_hooks,
    install_with_progress, resolve_install_dir, uninstall, uninstall_with_hooks,
    uninstall_with_progress, ExistingInstall, InstallOptions, Progress,
};
pub use journal::InstalledState;
pub use package::{
    build_package, build_package_with_frontend, collect_files, collect_frontend_files,
    read_app_icon, read_license_text, FrontendSource, Manifest, ManifestFrontend, ManifestIcon,
    Package,
};
pub use pe_icon::{parse_ico, replace_pe_icon};
pub use platform::{default_platform, Platform, UninstallInfo};
pub use signing::{authenticode_table, NoopSigner, Signer, SigntoolSigner};
pub use update::{
    apply_update, apply_update_with_progress, check_update, check_update_with_timeout,
    feed_for_release, feed_for_release_with_data, main_process_running, FeedChunk, FeedFile,
    FeedRelease, UpdateCheck, UpdateFeed, UpdateOutcome, UPDATE_CHUNK_SIZE,
};
