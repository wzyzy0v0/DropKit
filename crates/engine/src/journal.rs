//! Write-ahead journal for install transactions and the installed-state file.
//!
//! Rule: record the undo step to disk *before* performing the action.
//! If anything fails (or the process dies), replaying the journal in
//! reverse restores the previous state instead of leaving a half install.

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

#[derive(Debug, Serialize, Deserialize)]
pub struct Journal {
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
        std::fs::create_dir_all(dir)?;
        let backup_dir = dir.join("backup");
        std::fs::create_dir_all(&backup_dir)?;
        let journal = Journal {
            entries: Vec::new(),
            path: dir.join("journal.json"),
            backup_dir,
            counter: 0,
        };
        journal.persist()?;
        Ok(journal)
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
        std::fs::write(&self.path, json)?;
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
}
