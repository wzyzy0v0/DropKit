//! Incremental updates from a JSON feed.
//!
//! The feed lists complete releases (version + every file with its
//! size and sha256). The client compares the newest release newer
//! than the installed version against `state.json` file hashes,
//! downloads only changed/new files, verifies each sha256 before
//! touching the install directory, then applies the change as a
//! journal transaction: changed files written, removed files
//! deleted, state and uninstall registration moved to the new
//! version, full rollback on any failure. Feed and file sources
//! may be `https://` URLs, `file://` URLs or local paths (relative
//! file references resolve against the feed location).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{compare_versions, is_safe_relative, parse_version, InstallerSpec};
use crate::error::{Error, Result};
use crate::hooks::LogCallback;
use crate::journal::{InstalledState, Journal, Undo};
use crate::platform::{Platform, UninstallInfo};

/// Top level of the feed document served at `[update] feed_url`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateFeed {
    /// Feed schema version; absent means 1.
    #[serde(default = "default_feed_schema_version")]
    pub schema_version: u32,
    /// Must match the installed app's `app.id`.
    pub app_id: String,
    /// Channel this feed serves, e.g. "stable".
    #[serde(default)]
    pub channel: String,
    /// Available releases, newest first by convention.
    #[serde(default)]
    pub releases: Vec<FeedRelease>,
}

fn default_feed_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeedRelease {
    /// `x.y.z` version, compared like config versions.
    pub version: String,
    /// Optional release-notes page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_url: Option<String>,
    /// Files that make up this release (the full set; the client
    /// diffs against the installed state to find what to fetch).
    #[serde(default)]
    pub files: Vec<FeedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeedFile {
    /// Destination relative to the install dir, '/' separated.
    pub path: String,
    pub size: u64,
    /// Whole-file sha256, hex.
    pub sha256: String,
    /// Download source for the whole file: absolute `https://` /
    /// `file://` / local path, or relative to the feed location.
    /// Absent means the file sits next to the feed at `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional fixed-size chunk hashes, reserved for delta
    /// download of large files; validated, not yet fetched by chunk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chunks: Vec<FeedChunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeedChunk {
    pub offset: u64,
    pub size: u64,
    /// Chunk sha256, hex.
    pub sha256: String,
}

/// Highest feed `schema_version` this engine understands.
pub const SUPPORTED_FEED_SCHEMA_VERSION: u32 = 1;

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// Validate a parsed feed against the installed app. Anything
/// malformed is a payload error: a bad feed must never half-apply.
pub fn validate_feed(feed: &UpdateFeed, app_id: &str, channel: &str) -> Result<()> {
    let bad = |message: String| Error::Payload(format!("update feed: {message}"));
    if feed.schema_version == 0 || feed.schema_version > SUPPORTED_FEED_SCHEMA_VERSION {
        return Err(bad(format!(
            "schema_version {} is not supported (supported: 1..={SUPPORTED_FEED_SCHEMA_VERSION})",
            feed.schema_version
        )));
    }
    if feed.app_id != app_id {
        return Err(bad(format!(
            "app_id '{}' does not match installed app '{app_id}'",
            feed.app_id
        )));
    }
    if !feed.channel.is_empty() && feed.channel != channel {
        return Err(bad(format!(
            "channel '{}' does not match configured channel '{channel}'",
            feed.channel
        )));
    }
    let mut versions = HashSet::new();
    for release in &feed.releases {
        if parse_version(&release.version).is_none() {
            return Err(bad(format!(
                "release version '{}' is not a dotted numeric version",
                release.version
            )));
        }
        if !versions.insert(release.version.clone()) {
            return Err(bad(format!("duplicate release {}", release.version)));
        }
        if release.files.is_empty() {
            return Err(bad(format!("release {} lists no files", release.version)));
        }
        let mut paths = HashSet::new();
        for file in &release.files {
            if !is_safe_relative(&file.path) || file.path.starts_with(".dropkit/") {
                return Err(bad(format!(
                    "release {} file path '{}' is not a safe relative path",
                    release.version, file.path
                )));
            }
            if file.path == "uninstall.exe" {
                return Err(bad(
                    "release must not replace uninstall.exe; it is managed by the installer".into(),
                ));
            }
            if !paths.insert(file.path.to_lowercase()) {
                return Err(bad(format!(
                    "release {} lists '{}' twice",
                    release.version, file.path
                )));
            }
            if !is_sha256(&file.sha256) {
                return Err(bad(format!(
                    "release {} file '{}' sha256 is not 64 hex chars",
                    release.version, file.path
                )));
            }
            if let Some(url) = &file.url {
                if !crate::config::is_valid_source(url) && url.contains("://") {
                    return Err(bad(format!(
                        "release {} file '{}' url must be https://, file:// or a local/relative path",
                        release.version, file.path
                    )));
                }
            }
            for chunk in &file.chunks {
                if !is_sha256(&chunk.sha256) {
                    return Err(bad(format!(
                        "release {} file '{}' chunk sha256 is not 64 hex chars",
                        release.version, file.path
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Newest release strictly newer than the installed version.
pub fn select_release(feed: &UpdateFeed, installed_version: &str) -> Option<FeedRelease> {
    feed.releases
        .iter()
        .filter(|release| {
            compare_versions(&release.version, installed_version)
                == Some(std::cmp::Ordering::Greater)
        })
        .max_by(|a, b| {
            compare_versions(&a.version, &b.version).unwrap_or(std::cmp::Ordering::Equal)
        })
        .cloned()
}

/// What applying a release would do, diffed against installed state.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdatePlan {
    pub release: FeedRelease,
    /// Changed or new files to download.
    pub download: Vec<FeedFile>,
    /// Installed files the release no longer contains.
    pub delete: Vec<String>,
    /// Files already byte-identical.
    pub unchanged: Vec<String>,
}

/// Diff a release against the installed state. Hashes come from
/// `state.json`; state files from older versions without hashes
/// fall back to hashing the files on disk.
pub fn plan_update(state: &InstalledState, install_dir: &Path, release: FeedRelease) -> UpdatePlan {
    let mut download = Vec::new();
    let mut unchanged = Vec::new();
    for file in &release.files {
        let installed_hash = state.file_hashes.get(&file.path).cloned().or_else(|| {
            let target = install_dir.join(file.path.replace('/', std::path::MAIN_SEPARATOR_STR));
            std::fs::read(&target)
                .ok()
                .map(|data| crate::package::sha256_hex(&data))
        });
        match installed_hash {
            Some(hash) if hash.eq_ignore_ascii_case(&file.sha256) => {
                unchanged.push(file.path.clone())
            }
            _ => download.push(file.clone()),
        }
    }
    let release_paths: HashSet<&str> = release.files.iter().map(|f| f.path.as_str()).collect();
    let delete = state
        .files
        .iter()
        .filter(|path| {
            !release_paths.contains(path.as_str())
                && path.as_str() != "uninstall.exe"
                && !path.starts_with(".dropkit/")
        })
        .cloned()
        .collect();
    UpdatePlan {
        release,
        download,
        delete,
        unchanged,
    }
}

/// Result of an update check.
#[derive(Debug, Clone)]
pub struct UpdateCheck {
    pub installed_version: String,
    pub feed_source: String,
    /// Newest available release, when newer than installed.
    pub available: Option<FeedRelease>,
    pub state: InstalledState,
}

fn resolve_feed_source(spec: &InstallerSpec, feed_override: Option<&str>) -> Result<String> {
    if let Some(update) = &spec.update {
        if !update.enabled {
            return Err(Error::InvalidArgs(
                "updates are disabled in this package ([update] enabled = false)".into(),
            ));
        }
    }
    if let Some(source) = feed_override {
        if !crate::config::is_valid_source(source) {
            return Err(Error::InvalidArgs(format!(
                "feed source '{source}' must be an https:// URL, a file:// URL or a local path"
            )));
        }
        return Ok(source.to_string());
    }
    spec.update
        .as_ref()
        .and_then(|update| update.feed_url.clone())
        .ok_or_else(|| {
            Error::InvalidArgs(
                "no update feed configured ([update] feed_url) and no /feed= given".into(),
            )
        })
}

fn load_state(spec: &InstallerSpec, install_dir: &Path) -> Result<InstalledState> {
    let state = InstalledState::load(install_dir).ok_or_else(|| {
        Error::InvalidArgs(format!(
            "no DropKit install found at {} (missing .dropkit/state.json)",
            install_dir.display()
        ))
    })?;
    if state.app_id != spec.app.id {
        return Err(Error::InvalidArgs(format!(
            "installed app at {} is '{}', this package is '{}'",
            install_dir.display(),
            state.app_id,
            spec.app.id
        )));
    }
    Ok(state)
}

/// Fetch and validate the feed; report whether a newer release
/// exists. Read-only: nothing on disk changes.
pub fn check_update(
    spec: &InstallerSpec,
    install_dir: &Path,
    feed_override: Option<&str>,
    log: &mut LogCallback,
) -> Result<UpdateCheck> {
    let state = load_state(spec, install_dir)?;
    let feed_source = resolve_feed_source(spec, feed_override)?;
    let channel = spec
        .update
        .as_ref()
        .map(|update| update.channel().to_string())
        .unwrap_or_else(|| "stable".into());
    log(&format!("checking for updates: {feed_source}"));
    let bytes = crate::fetch::fetch_bytes(&feed_source)?;
    let feed: UpdateFeed = serde_json::from_slice(&bytes)
        .map_err(|e| Error::Payload(format!("update feed parse error: {e}")))?;
    validate_feed(&feed, &spec.app.id, &channel)?;
    let available = select_release(&feed, &state.version);
    match &available {
        Some(release) => log(&format!(
            "update available: {} -> {}",
            state.version, release.version
        )),
        None => log(&format!("up to date: {}", state.version)),
    }
    Ok(UpdateCheck {
        installed_version: state.version.clone(),
        feed_source,
        available,
        state,
    })
}

/// Result of applying an update.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateOutcome {
    pub from_version: String,
    pub to_version: String,
    pub downloaded: Vec<String>,
    pub deleted: Vec<String>,
    pub unchanged: Vec<String>,
    pub bytes_downloaded: u64,
}

/// Check, download changed files (sha256-verified before anything
/// is touched) and apply the release as a journal transaction.
/// No newer release is a successful no-op.
pub fn apply_update(
    spec: &InstallerSpec,
    install_dir: &Path,
    platform: &dyn Platform,
    feed_override: Option<&str>,
    log: &mut LogCallback,
) -> Result<UpdateOutcome> {
    let check = check_update(spec, install_dir, feed_override, log)?;
    let state = check.state.clone();
    let Some(release) = check.available.clone() else {
        return Ok(UpdateOutcome {
            from_version: state.version.clone(),
            to_version: state.version.clone(),
            downloaded: Vec::new(),
            deleted: Vec::new(),
            unchanged: Vec::new(),
            bytes_downloaded: 0,
        });
    };
    let plan = plan_update(&state, install_dir, release);
    log(&format!(
        "updating {} {} -> {}: {} file(s) to download, {} unchanged, {} to remove",
        spec.app.name,
        state.version,
        plan.release.version,
        plan.download.len(),
        plan.unchanged.len(),
        plan.delete.len()
    ));

    // Stage downloads inside .dropkit so applying them is a local
    // copy; verify every hash before the transaction starts, so a
    // corrupt download leaves the install exactly as it was.
    let staging = InstalledState::state_dir(install_dir).join("update-staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let mut staged: Vec<(FeedFile, PathBuf)> = Vec::new();
    let mut bytes_downloaded: u64 = 0;
    let download_result = (|| -> Result<()> {
        for file in &plan.download {
            let reference = file.url.as_deref().unwrap_or(&file.path);
            let source = crate::fetch::resolve_source(&check.feed_source, reference);
            let dest = staging.join(file.path.replace('/', std::path::MAIN_SEPARATOR_STR));
            let fetched = crate::fetch::fetch_to_file(&source, &dest)?;
            let data = std::fs::read(&dest)?;
            if data.len() as u64 != file.size {
                return Err(Error::Payload(format!(
                    "update file '{}' size mismatch: feed {}, downloaded {}",
                    file.path,
                    file.size,
                    data.len()
                )));
            }
            let actual = crate::package::sha256_hex(&data);
            if !actual.eq_ignore_ascii_case(&file.sha256) {
                return Err(Error::Payload(format!(
                    "update file '{}' sha256 mismatch: feed {}, downloaded {actual}; update aborted, install unchanged",
                    file.path, file.sha256
                )));
            }
            bytes_downloaded += fetched;
            log(&format!("downloaded {} ({} bytes)", file.path, file.size));
            staged.push((file.clone(), dest));
        }
        Ok(())
    })();
    if let Err(e) = download_result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

    let result = apply_plan(spec, install_dir, platform, &state, &plan, &staged, log);
    let _ = std::fs::remove_dir_all(&staging);
    match result {
        Ok(()) => {
            log(&format!(
                "updated {} {} -> {}",
                spec.app.name, state.version, plan.release.version
            ));
            Ok(UpdateOutcome {
                from_version: state.version.clone(),
                to_version: plan.release.version.clone(),
                downloaded: plan.download.iter().map(|f| f.path.clone()).collect(),
                deleted: plan.delete.clone(),
                unchanged: plan.unchanged.clone(),
                bytes_downloaded,
            })
        }
        Err(e) => Err(e),
    }
}

fn apply_plan(
    spec: &InstallerSpec,
    install_dir: &Path,
    platform: &dyn Platform,
    state: &InstalledState,
    plan: &UpdatePlan,
    staged: &[(FeedFile, PathBuf)],
    log: &mut LogCallback,
) -> Result<()> {
    let state_dir = InstalledState::state_dir(install_dir);
    let journal = Journal::create(&state_dir)?;
    let mut txn = crate::install::Txn::new(journal, platform);
    let result = (|| -> Result<()> {
        // Back up state.json so rollback restores the old version.
        let state_path = state_dir.join("state.json");
        let backup = txn.journal.next_backup();
        std::fs::copy(&state_path, &backup)?;
        txn.journal.record(Undo::RestoreBackup {
            backup,
            target: state_path,
        })?;
        for (file, staged_path) in staged {
            let data = std::fs::read(staged_path)?;
            let target = install_dir.join(file.path.replace('/', std::path::MAIN_SEPARATOR_STR));
            txn.write_file(&target, &data)?;
            log(&format!("updated {}", file.path));
        }
        for path in &plan.delete {
            let target = install_dir.join(path.replace('/', std::path::MAIN_SEPARATOR_STR));
            txn.remove_file(&target)?;
            log(&format!("removed {path}"));
        }
        // New state: release files plus installer-managed entries
        // (uninstall.exe, .dropkit icon/answers) carried over.
        let mut files: Vec<String> = plan.release.files.iter().map(|f| f.path.clone()).collect();
        let mut file_hashes: BTreeMap<String, String> = plan
            .release
            .files
            .iter()
            .map(|f| (f.path.clone(), f.sha256.to_lowercase()))
            .collect();
        for path in &state.files {
            if (path == "uninstall.exe" || path.starts_with(".dropkit/")) && !files.contains(path) {
                files.push(path.clone());
                if let Some(hash) = state.file_hashes.get(path) {
                    file_hashes.insert(path.clone(), hash.clone());
                }
            }
        }
        let uninstaller = install_dir.join("uninstall.exe");
        let display_icon = [".dropkit/app.ico", ".dropkit/app.png"]
            .iter()
            .find(|rel| files.iter().any(|f| f == *rel))
            .map(|rel| {
                let path = install_dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
                if rel.ends_with(".ico") {
                    format!("{},0", path.display())
                } else {
                    path.display().to_string()
                }
            });
        let total_size: u64 = plan.release.files.iter().map(|f| f.size).sum();
        let info = UninstallInfo {
            app_id: spec.app.id.clone(),
            display_name: spec.app.name.clone(),
            display_version: plan.release.version.clone(),
            publisher: spec.app.publisher.clone(),
            install_location: install_dir.to_path_buf(),
            uninstall_command: format!("\"{}\" /uninstall", uninstaller.display()),
            quiet_uninstall_command: format!("\"{}\" /uninstall /silent", uninstaller.display()),
            estimated_size_kb: total_size / 1024,
            display_icon,
        };
        let uninstall_key = format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
            spec.app.id
        );
        txn.journal
            .record(Undo::DeleteRegistryKey { key: uninstall_key })?;
        platform.register_uninstall(&info)?;
        let new_state = InstalledState {
            app_id: state.app_id.clone(),
            name: spec.app.name.clone(),
            version: plan.release.version.clone(),
            publisher: spec.app.publisher.clone(),
            install_dir: install_dir.to_path_buf(),
            files,
            file_hashes,
            shortcuts: state.shortcuts.clone(),
            registry_keys: state.registry_keys.clone(),
            autostart_name: state.autostart_name.clone(),
            components: state.components.clone(),
            answers: state.answers.clone(),
        };
        new_state.save()?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            txn.journal.commit();
            Ok(())
        }
        Err(e) => {
            log(&format!("update failed, rolling back: {e}"));
            txn.rollback();
            // Rollback deleted the uninstall registration (journal
            // undo); restore it at the old version.
            let uninstaller = install_dir.join("uninstall.exe");
            let _ = platform.register_uninstall(&UninstallInfo {
                app_id: state.app_id.clone(),
                display_name: state.name.clone(),
                display_version: state.version.clone(),
                publisher: state.publisher.clone(),
                install_location: install_dir.to_path_buf(),
                uninstall_command: format!("\"{}\" /uninstall", uninstaller.display()),
                quiet_uninstall_command: format!(
                    "\"{}\" /uninstall /silent",
                    uninstaller.display()
                ),
                estimated_size_kb: 0,
                display_icon: None,
            });
            Err(match e {
                Error::Install(_) | Error::Payload(_) => e,
                other => Error::Install(other.to_string()),
            })
        }
    }
}

/// Build a feed document for one release from `(path, size, sha256)`
/// file entries. `base_url` prefixes each file's download source
/// (a URL or a relative directory such as `files`); without it the
/// files sit next to the feed at their install paths.
pub fn feed_for_release(
    spec: &InstallerSpec,
    files: Vec<(String, u64, String)>,
    base_url: Option<&str>,
) -> UpdateFeed {
    let channel = spec
        .update
        .as_ref()
        .map(|update| update.channel().to_string())
        .unwrap_or_else(|| "stable".into());
    UpdateFeed {
        schema_version: SUPPORTED_FEED_SCHEMA_VERSION,
        app_id: spec.app.id.clone(),
        channel,
        releases: vec![FeedRelease {
            version: spec.app.version.clone(),
            notes_url: None,
            files: files
                .into_iter()
                .map(|(path, size, sha256)| {
                    let url =
                        base_url.map(|base| format!("{}/{}", base.trim_end_matches('/'), path));
                    FeedFile {
                        path,
                        size,
                        sha256,
                        url,
                        chunks: Vec::new(),
                    }
                })
                .collect(),
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::{install, InstallOptions};
    use crate::package::{build_package, sha256_hex, Package};
    use crate::platform::default_platform;

    #[test]
    fn feed_manifest_parses() {
        let feed: UpdateFeed = serde_json::from_str(
            r#"{
              "app_id": "hello-app",
              "channel": "stable",
              "releases": [{
                "version": "1.1.0",
                "files": [{
                  "path": "hello.txt", "size": 5,
                  "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                  "chunks": [{"offset": 0, "size": 5,
                    "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}]
                }]
              }]
            }"#,
        )
        .unwrap();
        assert_eq!(feed.schema_version, 1);
        assert_eq!(feed.releases[0].version, "1.1.0");
        assert_eq!(feed.releases[0].files[0].chunks.len(), 1);
        assert!(validate_feed(&feed, "hello-app", "stable").is_ok());
        assert!(validate_feed(&feed, "other-app", "stable").is_err());
        assert!(validate_feed(&feed, "hello-app", "beta").is_err());
        assert_eq!(select_release(&feed, "1.0.0").unwrap().version, "1.1.0");
        assert!(select_release(&feed, "1.1.0").is_none());
        assert!(select_release(&feed, "2.0.0").is_none());
    }

    fn spec(version: &str) -> InstallerSpec {
        InstallerSpec::from_toml(&format!(
            r#"
[app]
name = "Hello"
version = "{version}"
id = "hello-app"
[[files]]
source = "hello.txt"
[[files]]
source = "keep.txt"
[[files]]
source = "old.txt"
[update]
feed_url = "https://example.com/feed.json"
"#
        ))
        .unwrap()
    }

    #[test]
    fn incremental_update_local_feed_and_bad_hash_rollback() {
        let root = std::env::temp_dir().join(format!("dropkit-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/hello.txt"), b"v1").unwrap();
        std::fs::write(root.join("src/keep.txt"), b"keep").unwrap();
        std::fs::write(root.join("src/old.txt"), b"old").unwrap();
        let spec_v1 = spec("1.0.0");
        let bytes = build_package(&spec_v1, &root.join("src"), b"STUB", 3).unwrap();
        let pkg_path = root.join("setup.exe");
        std::fs::write(&pkg_path, bytes).unwrap();
        let platform = default_platform();
        let install_dir = root.join("install");
        let options = InstallOptions {
            dir_override: Some(install_dir.clone()),
            ..Default::default()
        };
        let mut log_lines: Vec<String> = Vec::new();
        let mut package = Package::open(&pkg_path).unwrap();
        install(&mut package, platform.as_ref(), &options, &mut |line| {
            log_lines.push(line.to_string())
        })
        .unwrap();
        let state = InstalledState::load(&install_dir).unwrap();
        assert_eq!(state.file_hashes.len(), 3);

        // Feed v1.1.0: hello.txt changed, keep.txt same, new.txt
        // added, old.txt removed.
        let feed_dir = root.join("feed");
        std::fs::create_dir_all(feed_dir.join("files")).unwrap();
        let v2_files: Vec<(&str, &[u8])> = vec![
            ("hello.txt", b"v2 changed"),
            ("keep.txt", b"keep"),
            ("new.txt", b"brand new"),
        ];
        let mut entries = Vec::new();
        for (path, data) in &v2_files {
            std::fs::write(feed_dir.join("files").join(path), data).unwrap();
            entries.push((path.to_string(), data.len() as u64, sha256_hex(data)));
        }
        let spec_v2 = spec("1.1.0");
        let feed = feed_for_release(&spec_v2, entries, Some("files"));
        let feed_path = feed_dir.join("feed.json");
        std::fs::write(&feed_path, serde_json::to_vec_pretty(&feed).unwrap()).unwrap();
        let feed_source = feed_path.to_string_lossy().into_owned();

        let check = check_update(&spec_v1, &install_dir, Some(&feed_source), &mut |line| {
            log_lines.push(line.to_string())
        })
        .unwrap();
        assert_eq!(check.available.unwrap().version, "1.1.0");

        let outcome = apply_update(
            &spec_v1,
            &install_dir,
            platform.as_ref(),
            Some(&feed_source),
            &mut |line| log_lines.push(line.to_string()),
        )
        .unwrap();
        assert_eq!(outcome.from_version, "1.0.0");
        assert_eq!(outcome.to_version, "1.1.0");
        assert_eq!(outcome.downloaded, vec!["hello.txt", "new.txt"]);
        assert_eq!(outcome.deleted, vec!["old.txt"]);
        assert_eq!(outcome.unchanged, vec!["keep.txt"]);
        assert_eq!(
            std::fs::read(install_dir.join("hello.txt")).unwrap(),
            b"v2 changed"
        );
        assert_eq!(
            std::fs::read(install_dir.join("new.txt")).unwrap(),
            b"brand new"
        );
        assert!(!install_dir.join("old.txt").exists());
        let state = InstalledState::load(&install_dir).unwrap();
        assert_eq!(state.version, "1.1.0");
        assert!(state.files.contains(&"new.txt".to_string()));
        assert!(!state.files.contains(&"old.txt".to_string()));

        // Up to date now: second apply is a no-op.
        let outcome = apply_update(
            &spec_v1,
            &install_dir,
            platform.as_ref(),
            Some(&feed_source),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(outcome.to_version, "1.1.0");
        assert!(outcome.downloaded.is_empty());

        // Bad hash in v1.2.0: aborted before touching the install.
        std::fs::write(feed_dir.join("files/hello.txt"), b"v3 tampered").unwrap();
        let spec_v3 = spec("1.2.0");
        let entries = vec![
            ("hello.txt".to_string(), 11u64, sha256_hex(b"v3 expected")),
            ("keep.txt".to_string(), 4u64, sha256_hex(b"keep")),
            ("new.txt".to_string(), 9u64, sha256_hex(b"brand new")),
        ];
        let feed = feed_for_release(&spec_v3, entries, Some("files"));
        std::fs::write(&feed_path, serde_json::to_vec_pretty(&feed).unwrap()).unwrap();
        let err = apply_update(
            &spec_v1,
            &install_dir,
            platform.as_ref(),
            Some(&feed_source),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), crate::error::ExitCode::PayloadCorrupt);
        assert_eq!(
            std::fs::read(install_dir.join("hello.txt")).unwrap(),
            b"v2 changed"
        );
        assert_eq!(InstalledState::load(&install_dir).unwrap().version, "1.1.0");
        let _ = std::fs::remove_dir_all(&root);
    }
}
