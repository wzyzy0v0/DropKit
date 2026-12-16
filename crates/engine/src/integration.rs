//! System integration (environment / services / firewall) and
//! restricted declarative hooks. Everything written outside the
//! install directory is journaled before it happens and recorded
//! in `state.json`; uninstall removes exactly what was recorded.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::audit::{append_audit, AuditContext};
use crate::config::{
    condition_matches_on, AnswerValue, EnvAction, HookAction, HookEntry, HookPhase, HookRunAs,
    HookValue, HookValueType, InstallScope, InstallerSpec,
};
use crate::error::{Error, Result};
use crate::hooks::LogCallback;
use crate::install::Txn;
use crate::journal::{
    EnvRecord, FirewallRecord, FirewallSnapshot, IntegrationState, RegistryRecord, ServiceRecord,
    ServiceSnapshot, Undo,
};
use crate::platform::{EnvValue, Platform};

pub struct IntegrationContext<'a> {
    pub spec: &'a InstallerSpec,
    pub install_dir: &'a Path,
    pub scope: InstallScope,
    pub selected: &'a HashSet<String>,
    pub answers: &'a std::collections::BTreeMap<String, AnswerValue>,
    pub language: &'a str,
    pub previous_version: &'a str,
    pub disable_hooks: bool,
    pub force_adopt_services: &'a [String],
    /// service name -> account (enterprise injection)
    pub service_accounts: &'a std::collections::BTreeMap<String, String>,
    /// service name -> password (read from env by the caller, never logged)
    pub service_passwords: &'a std::collections::BTreeMap<String, String>,
    pub audit_dir: Option<PathBuf>,
    pub audit: Option<AuditContext>,
}

impl IntegrationContext<'_> {
    fn audit(&self, event: &str, extra: serde_json::Value) {
        if let (Some(dir), Some(ctx)) = (&self.audit_dir, &self.audit) {
            let _ = append_audit(dir, ctx, event, extra);
        }
    }
    fn wanted(
        &self,
        platform: &dyn Platform,
        component: &Option<String>,
        condition: &Option<String>,
    ) -> bool {
        if let Some(component) = component {
            if !self.selected.contains(component) {
                return false;
            }
        }
        match condition {
            Some(condition) => {
                condition_matches_on(condition, std::env::consts::OS, &platform.native_arch())
            }
            None => true,
        }
    }
    pub fn expand(&self, text: &str) -> String {
        expand_placeholders(
            text,
            self.install_dir,
            &self.spec.app.id,
            &self.spec.app.version,
            self.previous_version,
            self.answers,
            self.selected,
        )
    }
}

pub fn expand_placeholders(
    text: &str,
    install_dir: &Path,
    app_id: &str,
    version: &str,
    previous_version: &str,
    answers: &std::collections::BTreeMap<String, AnswerValue>,
    selected: &HashSet<String>,
) -> String {
    let mut out = text
        .replace("{install_dir}", &install_dir.to_string_lossy())
        .replace("{app_id}", app_id)
        .replace("{version}", version)
        .replace("{previous_version}", previous_version);
    for (id, answer) in answers {
        let value = match answer {
            AnswerValue::Text(v) => v.clone(),
            AnswerValue::Choices(v) => v.join(","),
        };
        out = out.replace(&format!("{{answer:{id}}}"), &value);
    }
    // {component:<id>} placeholders for any id.
    while let Some(start) = out.find("{component:") {
        let Some(end) = out[start..].find('}') else {
            break;
        };
        let id = out[start + 11..start + end].to_string();
        let value = if selected.contains(&id) {
            "true"
        } else {
            "false"
        };
        out = format!("{}{value}{}", &out[..start], &out[start + end + 1..]);
    }
    out
}

fn integration_err(message: String) -> Error {
    Error::Integration(message)
}

/// Stop declared/recorded services before files are replaced.
/// Returns snapshots of services that were running.
pub(crate) fn stop_services(
    ctx: &IntegrationContext,
    platform: &dyn Platform,
    previous: &IntegrationState,
    log: &mut LogCallback,
) -> Vec<ServiceSnapshot> {
    let mut names: Vec<String> = previous.services.iter().map(|s| s.name.clone()).collect();
    // Declared-but-unrecorded services only belong to a machine
    // install; a user-scope operation must not stop the coexisting
    // machine install's service.
    let declared: &[crate::config::ServiceEntry] = if ctx.scope == InstallScope::Machine {
        &ctx.spec.services
    } else {
        &[]
    };
    for svc in declared {
        if !names.contains(&svc.name) {
            names.push(svc.name.clone());
        }
    }
    let mut running = Vec::new();
    for name in names {
        if let Some(snapshot) = platform.service_query(&name) {
            if snapshot.running {
                let timeout = ctx
                    .spec
                    .services
                    .iter()
                    .find(|s| s.name == name)
                    .map(|s| s.stop_timeout_ms)
                    .unwrap_or(30_000);
                match platform.service_stop(&name, timeout) {
                    Ok(()) => {
                        log(&format!("stopped service {name}"));
                        running.push(snapshot);
                    }
                    Err(e) => log(&format!("warning: stopping service {name} failed: {e}")),
                }
            }
        }
    }
    running
}

/// Apply environment, firewall and service integration inside the
/// install transaction. Returns the ownership ledger to store.
pub(crate) fn apply_integration(
    ctx: &IntegrationContext,
    txn: &mut Txn,
    previous: &IntegrationState,
    log: &mut LogCallback,
) -> Result<IntegrationState> {
    let platform = txn.platform;
    let mut state = IntegrationState::default();

    // --- environment variables ---
    for entry in &ctx.spec.environment {
        if !ctx.wanted(platform, &entry.component, &entry.condition) {
            continue;
        }
        let scope = entry.scope.unwrap_or(ctx.scope);
        if scope == InstallScope::Machine && ctx.scope == InstallScope::User {
            log(&format!(
                "warning: environment {} is machine-scoped; skipped in user install",
                entry.name
            ));
            ctx.audit("integration_applied", serde_json::json!({"kind":"environment","target":entry.name,"action":"skipped_scope"}));
            continue;
        }
        let segment = ctx.expand(&entry.value);
        let current = platform.env_get(scope, &entry.name);
        let (new_value, added) = match entry.action {
            EnvAction::Set => (segment.clone(), true),
            EnvAction::Append | EnvAction::Prepend => {
                let existing = current
                    .as_ref()
                    .map(|v| v.value.clone())
                    .unwrap_or_default();
                let present = existing
                    .split(';')
                    .any(|part| part.eq_ignore_ascii_case(&segment));
                if present {
                    (existing, false)
                } else if existing.is_empty() {
                    (segment.clone(), true)
                } else if entry.action == EnvAction::Append {
                    (format!("{existing};{segment}"), true)
                } else {
                    (format!("{segment};{existing}"), true)
                }
            }
        };
        txn.journal.record(Undo::RestoreEnvironment {
            scope,
            name: entry.name.clone(),
            previous: current.as_ref().map(|v| v.value.clone()),
            expand: current.as_ref().map(|v| v.expand).unwrap_or(true),
        })?;
        let expand = current.as_ref().map(|v| v.expand).unwrap_or(true) || segment.contains('%');
        platform
            .env_set(
                scope,
                &entry.name,
                Some(&EnvValue {
                    value: new_value,
                    expand,
                }),
            )
            .map_err(|e| integration_err(format!("environment {}: {e}", entry.name)))?;
        txn.step()?;
        state.environment.push(EnvRecord {
            name: entry.name.clone(),
            scope,
            action: match entry.action {
                EnvAction::Append => "append",
                EnvAction::Prepend => "prepend",
                EnvAction::Set => "set",
            }
            .to_string(),
            segment,
            added,
            previous_value: current.as_ref().map(|v| v.value.clone()),
            previous_expand: current.as_ref().map(|v| v.expand).unwrap_or(true),
        });
        ctx.audit(
            "integration_applied",
            serde_json::json!({"kind":"environment","target":entry.name,"action":"created"}),
        );
        log(&format!(
            "environment {} updated ({})",
            entry.name,
            scope.as_str()
        ));
    }

    // --- firewall rules ---
    for rule in &ctx.spec.firewall_rules {
        if !ctx.wanted(platform, &rule.component, &rule.condition) {
            continue;
        }
        if ctx.scope == InstallScope::User {
            log(&format!(
                "warning: firewall rule {} skipped in user install (machine scope only)",
                rule.name.resolve(ctx.language)
            ));
            ctx.audit("integration_applied", serde_json::json!({"kind":"firewall","target":rule.name.default_text(),"action":"skipped_scope"}));
            continue;
        }
        let declared = rule.name.resolve(ctx.language).to_string();
        let registered = format!("DropKit:{}:{}", ctx.spec.app.id, declared);
        let snapshot = FirewallSnapshot {
            registered_name: registered.clone(),
            direction: rule.direction.clone(),
            action: rule.action.clone(),
            protocol: rule.protocol.clone(),
            local_ports: rule.local_ports.clone(),
            program: rule.program.as_ref().map(|p| {
                ctx.install_dir
                    .join(p.replace('/', std::path::MAIN_SEPARATOR_STR))
                    .to_string_lossy()
                    .into_owned()
            }),
            profile: rule.profile.clone(),
            enabled: rule.enabled,
        };
        match platform.firewall_query(&registered) {
            Some(existing) => txn
                .journal
                .record(Undo::RestoreFirewallRule { snapshot: existing })?,
            None => txn.journal.record(Undo::DeleteFirewallRule {
                registered_name: registered.clone(),
            })?,
        }
        platform
            .firewall_create(&snapshot)
            .map_err(|e| integration_err(format!("firewall rule {declared}: {e}")))?;
        txn.step()?;
        state.firewall_rules.push(FirewallRecord {
            registered_name: registered,
            declared_name: declared.clone(),
            component: rule.component.clone(),
            snapshot: Some(snapshot),
        });
        ctx.audit(
            "integration_applied",
            serde_json::json!({"kind":"firewall","target":declared,"action":"created"}),
        );
        log(&format!("firewall rule {declared} registered"));
    }

    // --- services ---
    for svc in &ctx.spec.services {
        if !ctx.wanted(platform, &svc.component, &svc.condition) {
            continue;
        }
        if ctx.scope == InstallScope::User {
            log(&format!(
                "warning: service {} skipped in user install (machine scope only)",
                svc.name
            ));
            ctx.audit(
                "integration_applied",
                serde_json::json!({"kind":"service","target":svc.name,"action":"skipped_scope"}),
            );
            continue;
        }
        let binary_abs = ctx
            .install_dir
            .join(svc.binary.replace('/', std::path::MAIN_SEPARATOR_STR));
        let mut binary_path = format!("\"{}\"", binary_abs.display());
        for arg in &svc.args {
            binary_path.push(' ');
            binary_path.push_str(&quote_arg(&ctx.expand(arg)));
        }
        let account = ctx
            .service_accounts
            .get(&svc.name)
            .cloned()
            .or_else(|| svc.account.clone())
            .unwrap_or_else(|| "LocalSystem".to_string());
        let snapshot = ServiceSnapshot {
            name: svc.name.clone(),
            display_name: {
                let name = svc.display_name.resolve(ctx.language);
                if name.is_empty() {
                    svc.name.clone()
                } else {
                    name.to_string()
                }
            },
            description: svc.description.resolve(ctx.language).to_string(),
            binary_path,
            start: svc.start.as_str().to_string(),
            account: account.clone(),
            depends_on: svc.depends_on.clone(),
            failure_restart_ms: svc.failure_restart_ms,
            running: false,
        };
        let existing = platform.service_query(&svc.name);
        let owned_before = previous.services.iter().any(|s| s.name == svc.name);
        let adopt = ctx.force_adopt_services.iter().any(|n| n == &svc.name);
        if existing.is_some() && !owned_before && !adopt {
            return Err(integration_err(format!(
                "service conflict: '{}' already exists and is not owned by this install (use /force-adopt-service={} to take it over)",
                svc.name, svc.name
            )));
        }
        if adopt && existing.is_some() && !owned_before {
            ctx.audit("service_adopted", serde_json::json!({"target": svc.name}));
            log(&format!("adopting existing service {}", svc.name));
        }
        match &existing {
            Some(old) => txn.journal.record(Undo::RestoreService {
                snapshot: old.clone(),
            })?,
            None => txn.journal.record(Undo::DeleteService {
                name: svc.name.clone(),
            })?,
        }
        let password = ctx.service_passwords.get(&svc.name).map(|s| s.as_str());
        let result = if existing.is_some() {
            platform.service_update(&snapshot, password)
        } else {
            platform.service_create(&snapshot, password)
        };
        result.map_err(|e| integration_err(format!("service {}: {e}", svc.name)))?;
        txn.step()?;
        if svc.start_after_install && svc.start != crate::config::ServiceStart::Disabled {
            platform
                .service_start(&svc.name)
                .map_err(|e| integration_err(format!("starting service {}: {e}", svc.name)))?;
            log(&format!("service {} registered and started", svc.name));
        } else {
            log(&format!("service {} registered", svc.name));
        }
        state.services.push(ServiceRecord {
            name: svc.name.clone(),
            created: existing.is_none()
                || previous
                    .services
                    .iter()
                    .any(|s| s.name == svc.name && s.created),
            account,
            start: svc.start.as_str().to_string(),
            binary: svc.binary.clone(),
            component: svc.component.clone(),
            snapshot: Some(snapshot),
        });
        ctx.audit("integration_applied", serde_json::json!({"kind":"service","target":svc.name,"action": if existing.is_some() {"updated"} else {"created"}}));
    }

    // Integration entries from the previous install whose component
    // was deselected (or declaration removed) are cleaned up.
    let mut reboot = false;
    let stale = IntegrationState {
        environment: previous
            .environment
            .iter()
            .filter(|r| {
                !state
                    .environment
                    .iter()
                    .any(|n| n.name == r.name && n.scope == r.scope)
            })
            .cloned()
            .collect(),
        services: previous
            .services
            .iter()
            .filter(|r| !state.services.iter().any(|n| n.name == r.name))
            .cloned()
            .collect(),
        firewall_rules: previous
            .firewall_rules
            .iter()
            .filter(|r| {
                !state
                    .firewall_rules
                    .iter()
                    .any(|n| n.registered_name == r.registered_name)
            })
            .cloned()
            .collect(),
        registry_values: Vec::new(),
    };
    if !stale.is_empty() {
        remove_integration(ctx, platform, &stale, log, &mut reboot)?;
    }
    Ok(state)
}

/// Remove recorded integration (uninstall / deselected upgrade).
/// Sets `reboot_required` when a service deletion is pending.
pub(crate) fn remove_integration(
    ctx: &IntegrationContext,
    platform: &dyn Platform,
    recorded: &IntegrationState,
    log: &mut LogCallback,
    reboot_required: &mut bool,
) -> Result<()> {
    let mut failures = Vec::new();
    for record in recorded.environment.iter().rev() {
        let current = platform.env_get(record.scope, &record.name);
        let result = (|| -> Result<()> {
            match record.action.as_str() {
                "set" => {
                    if current.as_ref().map(|v| v.value.as_str()) == Some(record.segment.as_str()) {
                        platform.env_set(
                            record.scope,
                            &record.name,
                            record
                                .previous_value
                                .as_ref()
                                .map(|v| EnvValue {
                                    value: v.clone(),
                                    expand: record.previous_expand,
                                })
                                .as_ref(),
                        )
                    } else {
                        log(&format!(
                            "warning: environment {} was changed by another program; leaving it",
                            record.name
                        ));
                        Ok(())
                    }
                }
                _ => {
                    if !record.added {
                        return Ok(());
                    }
                    let Some(current) = current else {
                        return Ok(());
                    };
                    let kept: Vec<&str> = current
                        .value
                        .split(';')
                        .filter(|part| !part.eq_ignore_ascii_case(&record.segment))
                        .collect();
                    let joined = kept.join(";");
                    if Some(joined.as_str()) == record.previous_value.as_deref() {
                        platform.env_set(
                            record.scope,
                            &record.name,
                            record
                                .previous_value
                                .as_ref()
                                .map(|v| EnvValue {
                                    value: v.clone(),
                                    expand: record.previous_expand,
                                })
                                .as_ref(),
                        )
                    } else if joined.is_empty() {
                        platform.env_set(record.scope, &record.name, None)
                    } else {
                        platform.env_set(
                            record.scope,
                            &record.name,
                            Some(&EnvValue {
                                value: joined,
                                expand: current.expand,
                            }),
                        )
                    }
                }
            }
        })();
        match result {
            Ok(()) => {
                ctx.audit(
                    "integration_removed",
                    serde_json::json!({"kind":"environment","target":record.name}),
                );
                log(&format!("environment {} cleaned", record.name));
            }
            Err(e) => failures.push(format!("environment {}: {e}", record.name)),
        }
    }
    for record in recorded.services.iter().rev() {
        let timeout = ctx
            .spec
            .services
            .iter()
            .find(|s| s.name == record.name)
            .map(|s| s.stop_timeout_ms)
            .unwrap_or(30_000);
        match platform.service_delete(&record.name, timeout) {
            Ok(pending) => {
                if pending {
                    *reboot_required = true;
                    log(&format!(
                        "service {} deletion pending until reboot",
                        record.name
                    ));
                } else {
                    log(&format!("service {} removed", record.name));
                }
                ctx.audit(
                    "integration_removed",
                    serde_json::json!({"kind":"service","target":record.name}),
                );
            }
            Err(e) => failures.push(format!("service {}: {e}", record.name)),
        }
    }
    for record in recorded.firewall_rules.iter().rev() {
        match platform.firewall_delete(&record.registered_name) {
            Ok(()) => {
                ctx.audit(
                    "integration_removed",
                    serde_json::json!({"kind":"firewall","target":record.declared_name}),
                );
                log(&format!("firewall rule {} removed", record.declared_name));
            }
            Err(e) => failures.push(format!("firewall {}: {e}", record.declared_name)),
        }
    }
    for record in recorded.registry_values.iter().rev() {
        let scope = if record.hive == "HKCU" {
            InstallScope::User
        } else {
            InstallScope::Machine
        };
        let result = match &record.previous_value {
            Some(value) => platform.set_registry_typed_scoped(
                scope,
                &record.key,
                &record.value_name,
                value,
                record.previous_expand,
            ),
            None => platform.delete_registry_value_scoped(scope, &record.key, &record.value_name),
        };
        if let Err(e) = result {
            failures.push(format!(
                "registry {}\\{}: {e}",
                record.key, record.value_name
            ));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(integration_err(failures.join("; ")))
    }
}

pub fn quote_arg(arg: &str) -> String {
    if arg.is_empty() || arg.contains([' ', '"']) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

/// Run configured hooks for one phase. Registry writes are
/// journaled (when `txn` is present) and recorded into
/// `registry_records`; run hooks execute a packaged file with a
/// timeout and no shell.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_config_hooks(
    ctx: &IntegrationContext,
    platform: &dyn Platform,
    phase: HookPhase,
    mut txn: Option<&mut Txn>,
    registry_records: &mut Vec<RegistryRecord>,
    log: &mut LogCallback,
) -> Result<()> {
    let hooks: Vec<&HookEntry> = ctx
        .spec
        .hooks
        .iter()
        .filter(|h| h.phase == phase && ctx.wanted(platform, &h.component, &h.condition))
        .collect();
    if ctx.disable_hooks {
        for hook in &hooks {
            ctx.audit(
                "hook_skipped",
                serde_json::json!({"hook_id":hook.id,"phase":phase.as_str()}),
            );
            log(&format!("hook {} skipped (/disable-hooks)", hook.id));
        }
        if let Some(required) = hooks.iter().find(|h| !h.ignore_failure) {
            return Err(Error::Hook {
                code: "hook_disabled".into(),
                message: format!(
                    "hook '{}' is required but /disable-hooks was given",
                    required.id
                ),
            });
        }
        return Ok(());
    }
    for hook in hooks {
        let started = std::time::Instant::now();
        ctx.audit(
            "hook_started",
            serde_json::json!({"hook_id":hook.id,"phase":phase.as_str()}),
        );
        let result = run_one_hook(
            ctx,
            platform,
            hook,
            txn.as_deref_mut(),
            registry_records,
            log,
        );
        match result {
            Ok(true) => {
                ctx.audit(
                    "hook_completed",
                    serde_json::json!({"hook_id":hook.id,"phase":phase.as_str(),"duration_ms":started.elapsed().as_millis() as u64,"hook_exit_code":0}),
                );
                log(&format!("hook {} completed", hook.id));
            }
            Ok(false) => {
                ctx.audit(
                    "hook_skipped",
                    serde_json::json!({"hook_id":hook.id,"phase":phase.as_str()}),
                );
            }
            Err(e) => {
                let timed_out = e.to_string().contains("timed out");
                ctx.audit(
                    if timed_out { "hook_timeout" } else { "hook_failed" },
                    serde_json::json!({"hook_id":hook.id,"phase":phase.as_str(),"duration_ms":started.elapsed().as_millis() as u64}),
                );
                if hook.ignore_failure || phase == HookPhase::PostUninstall {
                    log(&format!("warning: hook {} failed (ignored): {e}", hook.id));
                } else {
                    return Err(match e {
                        Error::Hook { .. } => e,
                        other => Error::Hook {
                            code: if timed_out {
                                "hook_timeout".into()
                            } else {
                                "hook_failed".into()
                            },
                            message: format!("hook '{}' ({}): {other}", hook.id, phase.as_str()),
                        },
                    });
                }
            }
        }
    }
    Ok(())
}

/// Returns false when the hook was skipped (run_as=user with no
/// interactive user session available to this process).
fn run_one_hook(
    ctx: &IntegrationContext,
    platform: &dyn Platform,
    hook: &HookEntry,
    txn: Option<&mut Txn>,
    registry_records: &mut Vec<RegistryRecord>,
    log: &mut LogCallback,
) -> Result<bool> {
    match hook.action {
        HookAction::RegistrySet => {
            let key = hook.key.clone().unwrap_or_default();
            let value_name = hook.value_name.clone().unwrap_or_default();
            let previous = platform.get_registry_value_scoped(ctx.scope, &key, &value_name);
            if let Some(txn) = txn {
                txn.journal.record(Undo::RestoreRegistryValue {
                    hive: ctx.scope.hive().to_string(),
                    key: key.clone(),
                    name: value_name.clone(),
                    previous: previous.as_ref().map(|v| v.value.clone()),
                    expand: previous.as_ref().map(|v| v.expand).unwrap_or(false),
                })?;
            }
            let value = match &hook.value {
                Some(HookValue::Text(text)) => ctx.expand(text),
                Some(HookValue::Int(n)) => n.to_string(),
                None => String::new(),
            };
            let expand = hook.value_type == HookValueType::ExpandString;
            platform
                .set_registry_typed_scoped(ctx.scope, &key, &value_name, &value, expand)
                .map_err(|e| integration_err(format!("hook {} registry: {e}", hook.id)))?;
            if !registry_records
                .iter()
                .any(|r| r.key == key && r.value_name == value_name && r.hive == ctx.scope.hive())
            {
                registry_records.push(RegistryRecord {
                    hive: ctx.scope.hive().to_string(),
                    key,
                    value_name,
                    previous_value: previous.as_ref().map(|v| v.value.clone()),
                    previous_expand: previous.as_ref().map(|v| v.expand).unwrap_or(false),
                });
            }
            Ok(true)
        }
        HookAction::RegistryDelete => {
            let key = hook.key.clone().unwrap_or_default();
            let recorded = registry_records.iter().any(|r| r.key == key);
            if !recorded {
                log(&format!(
                    "warning: hook {} deletes registry key it did not record; skipped",
                    hook.id
                ));
                return Ok(false);
            }
            match &hook.value_name {
                Some(name) => platform.delete_registry_value_scoped(ctx.scope, &key, name)?,
                None => platform.delete_registry_key_scoped(ctx.scope, &key)?,
            }
            Ok(true)
        }
        HookAction::Run => {
            if hook.run_as == HookRunAs::User
                && (crate::audit::actor_name()
                    .to_ascii_uppercase()
                    .ends_with("\\SYSTEM")
                    || platform.is_admin() && ctx.scope == InstallScope::Machine)
            {
                // The elevated worker cannot drop to the interactive
                // user's token; skipping with an audit record is the
                // honest behaviour (SYSTEM/Intune has no user at all).
                log(&format!(
                    "warning: hook {} run_as=user skipped (no interactive user token in this process)",
                    hook.id
                ));
                return Ok(false);
            }
            let program_rel = hook.program.clone().unwrap_or_default();
            let program = ctx
                .install_dir
                .join(program_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            if !program.exists() {
                return Err(Error::Hook {
                    code: "hook_failed".into(),
                    message: format!("hook '{}' program {} not found", hook.id, program.display()),
                });
            }
            let args: Vec<String> = hook.args.iter().map(|a| ctx.expand(a)).collect();
            run_program(&program, &args, ctx.install_dir, hook.timeout_ms, log).map(|()| true)
        }
    }
}

fn run_program(
    program: &Path,
    args: &[String],
    cwd: &Path,
    timeout_ms: u64,
    log: &mut LogCallback,
) -> Result<()> {
    use std::io::Read;
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|e| Error::Hook {
        code: "hook_failed".into(),
        message: format!("cannot start {}: {e}", program.display()),
    })?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout_pipe.as_mut() {
            let _ = pipe.take(64 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = pipe.take(64 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => {
                if std::time::Instant::now() >= deadline {
                    kill_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Hook {
                        code: "hook_timeout".into(),
                        message: format!(
                            "{} timed out after {timeout_ms} ms and was terminated",
                            program.display()
                        ),
                    });
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    };
    for buf in [
        stdout_thread.join().unwrap_or_default(),
        stderr_thread.join().unwrap_or_default(),
    ] {
        let text = String::from_utf8_lossy(&buf);
        for line in text.lines().take(50) {
            log(&format!("hook output: {line}"));
        }
    }
    if status.success() {
        Ok(())
    } else {
        Err(Error::Hook {
            code: "hook_failed".into(),
            message: format!(
                "{} exited with {}",
                program.display(),
                status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".into())
            ),
        })
    }
}

fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        let taskkill = std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join(r"System32\taskkill.exe"))
            .unwrap_or_else(|| PathBuf::from("taskkill.exe"));
        let _ = std::process::Command::new(taskkill)
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
    }
}
