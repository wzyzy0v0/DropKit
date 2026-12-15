//! Public callback types and install/uninstall hooks for code
//! embedding the engine (`InstallerSpec` built in Rust, custom stub).
//!
//! These are reserved extension points: every hook method has an empty
//! default implementation, the engine calls them at fixed points in the
//! install/uninstall flow, and running without a hook (the default) is
//! zero behaviour change.

use std::path::PathBuf;

use crate::error::Result;
use crate::install::Progress;

/// Log line callback: human-readable install/uninstall log lines.
pub type LogCallback<'a> = dyn FnMut(&str) + 'a;

/// Progress callback: monotonic 0-100 percent with stage/message,
/// for wizard front ends. See [`Progress`].
pub type ProgressCallback<'a> = dyn FnMut(&Progress) + 'a;

/// What a hook is told about the operation it wraps.
#[derive(Debug, Clone)]
pub struct HookContext {
    pub app_id: String,
    pub app_name: String,
    pub version: String,
    pub install_dir: PathBuf,
}

/// Custom install/uninstall actions. Implement only the points you
/// need; the rest default to doing nothing.
///
/// Call points and error semantics:
/// - `pre_install`: after validation/downgrade checks, before the
///   journal is created or anything on disk changes. Returning `Err`
///   aborts the install with nothing touched.
/// - `post_install`: after the transaction commits. Returning `Err`
///   is reported to the caller but does **not** roll back — the app
///   is installed at that point.
/// - `pre_uninstall`: after the installed state is loaded, before any
///   file/registry removal. `Err` aborts the uninstall untouched.
/// - `post_uninstall`: after removal completes; `Err` is reported but
///   the uninstall already happened.
pub trait InstallHook {
    fn pre_install(&self, _ctx: &HookContext) -> Result<()> {
        Ok(())
    }
    fn post_install(&self, _ctx: &HookContext) -> Result<()> {
        Ok(())
    }
    fn pre_uninstall(&self, _ctx: &HookContext) -> Result<()> {
        Ok(())
    }
    fn post_uninstall(&self, _ctx: &HookContext) -> Result<()> {
        Ok(())
    }
}

/// The default hook: does nothing at every point.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopHook;

impl InstallHook for NoopHook {}
