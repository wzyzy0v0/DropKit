//! DropKit engine: configuration schema, package format, and the
//! journaled install/upgrade/uninstall core.
//!
//! Two ways in:
//! - Config file: parse TOML into [`InstallerSpec`], pack with the CLI.
//! - Code embedding: build an [`InstallerSpec`] in Rust and drive
//!   [`install`] / [`uninstall`] directly from your own stub binary.

pub mod args;
pub mod audit;
pub mod cleanup;
pub mod config;
pub mod dependencies;
pub mod error;
pub mod feed_signing;
pub mod fetch;
pub mod hooks;
pub mod i18n;
pub mod icon;
pub mod install;
pub mod integration;
pub mod journal;
pub mod package;
pub mod pe_icon;
pub mod platform;
pub mod protocol;
pub mod repair;
pub mod signing;
pub mod timeutil;
pub mod update;
#[cfg(windows)]
pub mod windows;
pub mod winget;

pub use args::{load_answers_file, parse_args, InstallerArgs, HELP};
pub use cleanup::run_cleanup;
pub use config::{
    default_min_progress_ms, AnswerValue, AppArch, CustomPageDef, CustomPageKind, CustomPageOption,
    Dependency, DependencyAction, DependencyKind, InstallScope, InstallerSpec, LocalizedText,
    ScopePolicy, SigningConfig, UiConfig, UiMode, UpdateConfig, DEFAULT_MIN_PROGRESS_MS,
};
pub use dependencies::{
    ensure_dependencies, DependencyChecker, DependencyStatus, SystemDependencyChecker,
    UnknownDependencyChecker,
};
pub use error::{Error, ExitCode, Result};
pub use hooks::{HookContext, InstallHook, LogCallback, NoopHook, ProgressCallback};
pub use install::{
    default_install_dir, default_install_dir_for_scope, detect_existing_install,
    detect_existing_installs, install, install_with_hooks, install_with_progress,
    pending_journal_header, recover_pending, resolve_install_dir, resolve_install_dir_for_scope,
    resolve_scope, uninstall, uninstall_with_hooks, uninstall_with_options,
    uninstall_with_progress, ExistingInstall, InstallOptions, Progress, RecoveryReport,
    UninstallOptions,
};
pub use journal::{InstalledState, JournalHeader, JOURNAL_SCHEMA};
pub use package::{
    build_package, build_package_with_frontend, collect_files, collect_frontend_files,
    pe_machine_arch, read_app_icon, read_license_text, read_license_texts, read_locales,
    FrontendSource, Manifest, ManifestFrontend, ManifestIcon, Package,
};
pub use pe_icon::{parse_ico, replace_pe_icon};
pub use platform::{default_platform, Platform, UninstallInfo};
pub use repair::{locate_install, repair_install, verify_install, RepairOutcome};
pub use signing::{authenticode_table, NoopSigner, Signer, SigntoolSigner};
pub use update::{
    apply_update, apply_update_options, apply_update_with_progress, check_update,
    check_update_options, check_update_with_timeout, feed_for_release, feed_for_release_with_data,
    main_process_running, release_is_mandatory, rollout_bucket, select_release, select_release_for,
    FeedChunk, FeedFile, FeedRelease, FeedSignature, SelectOptions, UpdateCheck, UpdateFeed,
    UpdateOptions, UpdateOutcome, UPDATE_CHUNK_SIZE,
};
