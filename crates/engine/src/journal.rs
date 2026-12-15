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
    DeleteRegistryKey { key: String },
    /// Delete one registry value we created (Windows; no-op elsewhere).
    DeleteRegistryValue { key: String, name: String },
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
        std::fs::write(dir.join("state.json"), json)?;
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
