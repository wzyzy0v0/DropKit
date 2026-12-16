//! Audit log (JSON Lines) and the enterprise result-JSON document.
//! Both are observation channels: write failures warn instead of
//! failing the operation, unless `[app] audit_required = true`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::InstallScope;
use crate::error::{Error, Result};

pub const AUDIT_ROTATE_BYTES: u64 = 5 * 1024 * 1024;
pub const AUDIT_ROTATE_AGE_SECS: i64 = 90 * 24 * 3600;

#[derive(Debug, Clone)]
pub struct AuditContext {
    pub app_id: String,
    pub app_version: String,
    pub operation: String,
    pub scope: InstallScope,
    pub txn_id: String,
    pub silent: bool,
    pub language: String,
    pub hash_chain: bool,
}

impl AuditContext {
    pub fn new(app_id: &str, app_version: &str, operation: &str, scope: InstallScope) -> Self {
        AuditContext {
            app_id: app_id.to_string(),
            app_version: app_version.to_string(),
            operation: operation.to_string(),
            scope,
            txn_id: crate::protocol::random_hex(16),
            silent: false,
            language: String::new(),
            hash_chain: false,
        }
    }
}

pub fn actor_name() -> String {
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() && !user.is_empty() => format!("{domain}\\{user}"),
        _ => user,
    }
}

/// Append one audit event. `extra` fields merge into the line;
/// callers must pass already-redacted values (no answers, no hook
/// argument values, no credentials, feed host only).
pub fn append_audit(
    audit_dir: &Path,
    ctx: &AuditContext,
    event: &str,
    extra: serde_json::Value,
) -> std::io::Result<()> {
    std::fs::create_dir_all(audit_dir)?;
    let path = audit_dir.join(format!("{}.jsonl", ctx.app_id));
    // Rotation: one generation, checked on write.
    if let Ok(meta) = std::fs::metadata(&path) {
        let age = meta
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        if meta.len() > AUDIT_ROTATE_BYTES || age > AUDIT_ROTATE_AGE_SECS {
            let rotated = audit_dir.join(format!("{}.1.jsonl", ctx.app_id));
            let _ = std::fs::remove_file(&rotated);
            let _ = std::fs::rename(&path, &rotated);
        }
    }
    let mut line = serde_json::json!({
        "ts": crate::timeutil::format_rfc3339_utc(crate::timeutil::now_unix()),
        "schema": 1,
        "event": event,
        "txn_id": ctx.txn_id,
        "app_id": ctx.app_id,
        "app_version": ctx.app_version,
        "operation": ctx.operation,
        "scope": ctx.scope.as_str(),
        "actor": actor_name(),
        "silent": ctx.silent,
    });
    if !ctx.language.is_empty() {
        line["language"] = serde_json::Value::String(ctx.language.clone());
    }
    if let (serde_json::Value::Object(base), serde_json::Value::Object(extra)) = (&mut line, extra)
    {
        for (k, v) in extra {
            base.insert(k, v);
        }
    }
    if ctx.hash_chain {
        let prev = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| {
                text.lines()
                    .last()
                    .map(|l| crate::package::sha256_hex(l.as_bytes()))
            })
            .unwrap_or_else(|| "0".repeat(64));
        line["prev_hash"] = serde_json::Value::String(prev);
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(file, "{}", serde_json::to_string(&line).unwrap_or_default())
}

/// Host part of a feed source for logs (query strings may carry
/// tokens and must never be logged).
pub fn feed_host(source: &str) -> String {
    if let Some(rest) = source.strip_prefix("https://") {
        rest.split(['/', '?', '#']).next().unwrap_or("").to_string()
    } else {
        "local".to_string()
    }
}

/// Structured operation result (`/result-json=`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OperationResult {
    pub schema: u32,
    pub app_id: String,
    pub app_version: String,
    pub operation: String,
    pub scope: String,
    pub exit_code: i32,
    pub success: bool,
    pub reboot_required: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub log_path: String,
    pub error: Option<ResultError>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub drift: Vec<DriftItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub state_rebuilt: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResultError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phase: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DriftItem {
    pub kind: String,
    pub target: String,
    pub repaired: bool,
}

impl OperationResult {
    pub fn new(app_id: &str, app_version: &str, operation: &str, scope: InstallScope) -> Self {
        OperationResult {
            schema: 1,
            app_id: app_id.to_string(),
            app_version: app_version.to_string(),
            operation: operation.to_string(),
            scope: scope.as_str().to_string(),
            exit_code: 0,
            success: true,
            reboot_required: false,
            install_dir: String::new(),
            previous_version: None,
            duration_ms: 0,
            log_path: String::new(),
            error: None,
            warnings: Vec::new(),
            drift: Vec::new(),
            state_rebuilt: false,
        }
    }

    pub fn fail(&mut self, error: &Error) {
        self.exit_code = error.exit_code() as i32;
        self.success = false;
        self.error = Some(ResultError {
            code: error_code(error),
            message: error.to_string(),
            phase: String::new(),
        });
    }

    /// Atomic write (temp file + rename in the same directory).
    pub fn write_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let tmp: PathBuf = path.with_extension(format!("tmp-{}", std::process::id()));
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| Error::Install(format!("result json serialize: {e}")))?;
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Stable snake_case error codes for enterprise scripts.
pub fn error_code(error: &Error) -> String {
    match error {
        Error::InvalidArgs(_) => "invalid_arguments".into(),
        Error::Config(_) => "invalid_configuration".into(),
        Error::Elevation(_) => "elevation_failed".into(),
        Error::Payload(_) => "payload_corrupt".into(),
        Error::Install(message) => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("service") && lower.contains("conflict") {
                "service_conflict".into()
            } else if lower.contains("another operation") {
                "another_operation_running".into()
            } else {
                "install_failed".into()
            }
        }
        Error::Downgrade { .. } => "downgrade_refused".into(),
        Error::Dependency(_) => "dependency_unmet".into(),
        Error::Drift(_) => "drift_detected".into(),
        Error::Hook { code, .. } => code.clone(),
        Error::Integration(_) => "integration_failed".into(),
        Error::Io(_) => "io_error".into(),
    }
}

/// Atomically write the structured operation result (`/result-json`).
pub fn write_result_json(path: &std::path::Path, result: &OperationResult) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let text = serde_json::to_string_pretty(result)
        .map_err(|e| Error::Install(format!("result json: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_appends_jsonl_with_chain() {
        let dir = std::env::temp_dir().join(format!("dropkit-audit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut ctx = AuditContext::new("hello-app", "1.0.0", "install", InstallScope::User);
        ctx.hash_chain = true;
        append_audit(&dir, &ctx, "install_started", serde_json::json!({})).unwrap();
        append_audit(
            &dir,
            &ctx,
            "install_completed",
            serde_json::json!({"exit_code": 0}),
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.join("hello-app.jsonl")).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["prev_hash"], "0".repeat(64));
        assert_eq!(
            lines[1]["prev_hash"],
            crate::package::sha256_hex(text.lines().next().unwrap().as_bytes())
        );
        assert_eq!(
            feed_host("https://example.com/feed.json?token=x"),
            "example.com"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
