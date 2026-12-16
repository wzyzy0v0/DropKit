//! Write-ahead journal for install transactions and the installed-state file.
//!
//! Rule: record the undo step to disk *before* performing the action.
//! If anything fails, replaying the journal in reverse restores the
//! previous state instead of leaving a half install. If the process
//! itself dies mid-transaction (killed, crash, power loss), the journal
//! file stays behind; the next install / update / uninstall / repair
//! run — or an explicit `/recover` — replays it before doing anything
//! else (see `install::recover_pending`). Journal writes are atomic
//! (temp file + rename) so a kill during a journal write cannot tear it.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::error::Result;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "undo", rename_all = "snake_case")]
pub enum Undo {
    /// Delete a file or empty directory we created.
    RemovePath { path: PathBuf },
    /// Move a backed-up file back over `target` (upgrade overwrite).
    RestoreBackup { backup: PathBuf, target: PathBuf },
    /// Delete a registry key tree we created (Windows; no-op elsewhere).
    DeleteRegistryKey {
        key: String,
        /// Hive the key lives in; absent in old journals = HKLM.
        #[serde(default = "default_hive")]
        hive: String,
    },
    /// Delete one registry value we created (Windows; no-op elsewhere).
    DeleteRegistryValue {
        key: String,
        name: String,
        #[serde(default = "default_hive")]
        hive: String,
    },
    /// Restore a registry value to its previous content (None = the
    /// value did not exist and is deleted).
    RestoreRegistryValue {
        hive: String,
        key: String,
        name: String,
        previous: Option<String>,
        expand: bool,
    },
    /// Restore an environment variable to its previous value/type.
    RestoreEnvironment {
        scope: crate::config::InstallScope,
        name: String,
        previous: Option<String>,
        expand: bool,
    },
    /// Delete a service this transaction created.
    DeleteService { name: String },
    /// Restore a service configuration snapshot.
    RestoreService { snapshot: ServiceSnapshot },
    /// Delete a firewall rule this transaction created.
    DeleteFirewallRule { registered_name: String },
    /// Restore a firewall rule snapshot.
    RestoreFirewallRule { snapshot: FirewallSnapshot },
}

pub fn default_hive() -> String {
    "HKLM".to_string()
}

/// Service configuration snapshot for journal rollback / repair.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ServiceSnapshot {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub binary_path: String,
    pub start: String,
    pub account: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub failure_restart_ms: Option<u64>,
    #[serde(default)]
    pub running: bool,
}

/// Firewall rule snapshot for journal rollback / repair.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct FirewallSnapshot {
    pub registered_name: String,
    pub direction: String,
    pub action: String,
    pub protocol: String,
    #[serde(default)]
    pub local_ports: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    pub profile: String,
    pub enabled: bool,
}

/// Ownership ledger for everything written outside the install dir.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct IntegrationState {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<EnvRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ServiceRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub firewall_rules: Vec<FirewallRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registry_values: Vec<RegistryRecord>,
}

impl IntegrationState {
    pub fn is_empty(&self) -> bool {
        self.environment.is_empty()
            && self.services.is_empty()
            && self.firewall_rules.is_empty()
            && self.registry_values.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EnvRecord {
    pub name: String,
    pub scope: crate::config::InstallScope,
    pub action: String,
    pub segment: String,
    pub added: bool,
    #[serde(default)]
    pub previous_value: Option<String>,
    #[serde(default)]
    pub previous_expand: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServiceRecord {
    pub name: String,
    pub created: bool,
    pub account: String,
    pub start: String,
    pub binary: String,
    #[serde(default)]
    pub component: Option<String>,
    #[serde(default)]
    pub snapshot: Option<ServiceSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FirewallRecord {
    pub registered_name: String,
    pub declared_name: String,
    #[serde(default)]
    pub component: Option<String>,
    #[serde(default)]
    pub snapshot: Option<FirewallSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RegistryRecord {
    pub hive: String,
    pub key: String,
    pub value_name: String,
    #[serde(default)]
    pub previous_value: Option<String>,
    #[serde(default)]
    pub previous_expand: bool,
}

/// Transaction header recorded in the journal from v1.0
/// (`journal_schema` 2). Journals written by older versions carry no
/// header; recovery then infers scope/app from `state.json` when it
/// exists and defaults to machine scope otherwise.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct JournalHeader {
    /// Journal format version; absent/0 in pre-1.0 journals, 2 now.
    #[serde(default)]
    pub journal_schema: u32,
    /// `install`, `repair` or `update`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub operation: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<crate::config::InstallScope>,
    /// Version installed before the transaction; empty = fresh install.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from_version: String,
    /// Version the transaction was installing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub to_version: String,
    /// True when the install directory did not exist before the
    /// transaction, so recovery may remove it once it is empty again.
    #[serde(default)]
    pub install_dir_created: bool,
}

/// Current journal format version written by this engine.
pub const JOURNAL_SCHEMA: u32 = 2;

#[derive(Debug, Serialize, Deserialize)]
pub struct Journal {
    #[serde(flatten)]
    pub header: JournalHeader,
    pub entries: Vec<Undo>,
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip)]
    backup_dir: PathBuf,
    #[serde(skip)]
    counter: u64,
}

impl Journal {
    pub fn create(dir: &Path) -> Result<Self> {
        Self::create_with_header(dir, JournalHeader::default())
    }

    pub fn create_with_header(dir: &Path, mut header: JournalHeader) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let backup_dir = dir.join("backup");
        std::fs::create_dir_all(&backup_dir)?;
        header.journal_schema = JOURNAL_SCHEMA;
        let journal = Journal {
            header,
            entries: Vec::new(),
            path: dir.join("journal.json"),
            backup_dir,
            counter: 0,
        };
        journal.persist()?;
        Ok(journal)
    }

    /// Path of the journal file for an install directory.
    pub fn journal_path(install_dir: &Path) -> PathBuf {
        InstalledState::state_dir(install_dir).join("journal.json")
    }

    /// Read a leftover journal without touching anything. `Ok(None)`
    /// means no interrupted transaction is pending. A journal that
    /// exists but cannot be parsed is an error: recovery must never
    /// silently discard the only record of a half-finished install.
    pub fn load_pending(install_dir: &Path) -> Result<Option<Journal>> {
        let path = Self::journal_path(install_dir);
        let data = match std::fs::read(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut journal: Journal = serde_json::from_slice(&data).map_err(|e| {
            crate::error::Error::Install(format!(
                "pending transaction journal {} is unreadable ({e});                  refusing to continue over a half-finished install —                  inspect or remove the journal manually, then retry",
                path.display()
            ))
        })?;
        journal.path = path;
        journal.backup_dir = InstalledState::state_dir(install_dir).join("backup");
        Ok(Some(journal))
    }

    pub fn backup_dir(&self) -> &Path {
        &self.backup_dir
    }

    /// Allocate a fresh backup slot path.
    pub fn next_backup(&mut self) -> PathBuf {
        self.counter += 1;
        self.backup_dir.join(format!("{:06}.bak", self.counter))
    }

    /// Record an undo step and flush it to disk before the action runs.
    pub fn record(&mut self, undo: Undo) -> Result<()> {
        self.entries.push(undo);
        self.persist()
    }

    fn persist(&self) -> Result<()> {
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| crate::error::Error::Install(format!("journal serialize: {e}")))?;
        // Atomic replace: a kill mid-write leaves either the old or
        // the new journal, never a torn one.
        let tmp = self
            .path
            .with_file_name(format!("journal.json.tmp-{}", std::process::id()));
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&json)?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Successful commit: journal and backups are no longer needed.
    pub fn commit(self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir_all(&self.backup_dir);
    }
}

/// What a finished install left behind; drives uninstall and upgrade.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstalledState {
    pub app_id: String,
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub install_dir: PathBuf,
    /// Files relative to install_dir ('/' separated).
    pub files: Vec<String>,
    /// sha256 of each installed file, keyed by the same relative
    /// path. Incremental updates compare the feed against this map
    /// and download only changed files. Absent in state files from
    /// older versions (the updater then hashes the files on disk).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub file_hashes: std::collections::BTreeMap<String, String>,
    /// Absolute shortcut paths created outside the install dir.
    pub shortcuts: Vec<PathBuf>,
    /// Registry keys created (HKLM-relative on Windows).
    pub registry_keys: Vec<String>,
    pub autostart_name: Option<String>,
    pub components: Vec<String>,
    /// Custom-page answers as resolved at install time (defaults
    /// merged). Also written to `.dropkit/answers.json`. Absent in
    /// state files from older versions.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub answers: std::collections::BTreeMap<String, crate::config::AnswerValue>,
    /// State schema; absent/0 in old state files, 2 from v0.5.
    #[serde(default)]
    pub state_schema: u32,
    /// Install scope; absent in old state files = machine.
    #[serde(default)]
    pub scope: crate::config::InstallScope,
    /// Payload architecture; absent in old state files = x64.
    #[serde(default = "default_arch")]
    pub arch: String,
    /// SID of the installing user for user-scope installs.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner_sid: String,
    /// Wizard language chosen at install time.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// Random per-install id for update rollout bucketing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install_id: String,
    /// Preferred update channel; empty = the package default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub channel: String,
    /// Highest verified signed-feed sequence for the channel.
    #[serde(default)]
    pub feed_sequence: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub feed_sha256: String,
    /// System-integration ownership ledger.
    #[serde(default, skip_serializing_if = "IntegrationState::is_empty")]
    pub integration: IntegrationState,
}

fn default_arch() -> String {
    "x64".to_string()
}

impl InstalledState {
    pub fn state_dir(install_dir: &Path) -> PathBuf {
        install_dir.join(".dropkit")
    }

    pub fn save(&self) -> Result<()> {
        let dir = Self::state_dir(&self.install_dir);
        std::fs::create_dir_all(&dir)?;
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| crate::error::Error::Install(format!("state serialize: {e}")))?;
        let tmp = dir.join(format!("state.json.tmp-{}", std::process::id()));
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, dir.join("state.json"))?;
        Ok(())
    }

    pub fn load(install_dir: &Path) -> Option<Self> {
        let path = Self::state_dir(install_dir).join("state.json");
        let data = std::fs::read(path).ok()?;
        serde_json::from_slice(&data).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_persists_entries() {
        let dir = std::env::temp_dir().join(format!("dropkit-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut journal = Journal::create(&dir).unwrap();
        journal
            .record(Undo::RemovePath {
                path: PathBuf::from("/tmp/example.txt"),
            })
            .unwrap();
        let text = std::fs::read_to_string(dir.join("journal.json")).unwrap();
        assert!(text.contains("remove_path"));
        journal.commit();
        assert!(!dir.join("journal.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_journal_roundtrip_and_old_format() {
        let root = std::env::temp_dir().join(format!("dropkit-journal2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install_dir = root.join("app");
        let state_dir = InstalledState::state_dir(&install_dir);
        // No journal: nothing pending.
        assert!(Journal::load_pending(&install_dir).unwrap().is_none());
        // Pre-1.0 journal: entries only, no header.
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(
            state_dir.join("journal.json"),
            r#"{"entries":[{"undo":"remove_path","path":"/tmp/x"}]}"#,
        )
        .unwrap();
        let old = Journal::load_pending(&install_dir).unwrap().unwrap();
        assert_eq!(old.header.journal_schema, 0);
        assert_eq!(old.entries.len(), 1);
        // Current journal: header survives the round trip.
        let mut journal = Journal::create_with_header(
            &state_dir,
            JournalHeader {
                operation: "install".into(),
                app_id: "hello-app".into(),
                scope: Some(crate::config::InstallScope::User),
                from_version: "1.0.0".into(),
                to_version: "1.1.0".into(),
                install_dir_created: false,
                ..Default::default()
            },
        )
        .unwrap();
        journal
            .record(Undo::RemovePath {
                path: PathBuf::from("/tmp/y"),
            })
            .unwrap();
        let loaded = Journal::load_pending(&install_dir).unwrap().unwrap();
        assert_eq!(loaded.header.journal_schema, JOURNAL_SCHEMA);
        assert_eq!(loaded.header.operation, "install");
        assert_eq!(loaded.header.from_version, "1.0.0");
        assert_eq!(loaded.header.scope, Some(crate::config::InstallScope::User));
        // A torn journal is an error, never silently discarded.
        std::fs::write(state_dir.join("journal.json"), b"{not json").unwrap();
        assert!(Journal::load_pending(&install_dir).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
