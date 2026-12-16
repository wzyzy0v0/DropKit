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
//!
//! Large files carry fixed-size chunk hashes in the feed. When the
//! installed copy exists, only chunks whose hash differs are
//! downloaded (HTTP Range / local seek), each chunk and the
//! reassembled file are sha256-verified, and a server that ignores
//! Range falls back to a whole-file download. Feeds without chunk
//! data (older feeds) download whole files as before, and older
//! clients reading a chunked feed ignore the chunk list and also
//! download whole files, so the feed schema stays at version 1.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{compare_versions, is_safe_relative, parse_version, InstallerSpec};
use crate::error::{Error, Result};
use crate::hooks::{LogCallback, ProgressCallback};
use crate::install::Progress;
use crate::journal::{InstalledState, Journal, JournalHeader, Undo};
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
    /// Monotonic per-channel sequence (signed feeds).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Ed25519 signatures over the canonical feed (see feed_signing).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signatures: Vec<FeedSignature>,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}
fn default_rollout() -> u8 {
    100
}
fn is_full_rollout(v: &u8) -> bool {
    *v == 100
}
fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeedSignature {
    pub algorithm: String,
    pub key_id: String,
    pub value: String,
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
    /// Payload architecture: x64 (default), arm64 or any.
    #[serde(default = "default_release_arch", skip_serializing_if = "is_x64")]
    pub arch: String,
    /// Rollout percentage 0-100 (default 100).
    #[serde(default = "default_rollout", skip_serializing_if = "is_full_rollout")]
    pub rollout_percent: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mandatory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_supported_version: Option<String>,
}

fn default_release_arch() -> String {
    "x64".to_string()
}
fn is_x64(v: &String) -> bool {
    v == "x64"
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
    /// Optional fixed-size chunk hashes for delta download of
    /// large files. When present they tile the whole file
    /// (contiguous, sizes summing to `size`); absent in older
    /// feeds, which download the whole file.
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
pub const SUPPORTED_FEED_SCHEMA_VERSION: u32 = 2;

/// Chunk size for delta downloads. Files larger than one chunk get
/// chunk hashes in the feed; smaller files download whole.
pub const UPDATE_CHUNK_SIZE: u64 = 256 * 1024;

/// Chunk hashes tiling `data`, or empty when the file fits in one
/// chunk (whole-file download is then already minimal).
pub fn chunk_hashes(data: &[u8]) -> Vec<FeedChunk> {
    if data.len() as u64 <= UPDATE_CHUNK_SIZE {
        return Vec::new();
    }
    data.chunks(UPDATE_CHUNK_SIZE as usize)
        .enumerate()
        .map(|(index, chunk)| FeedChunk {
            offset: index as u64 * UPDATE_CHUNK_SIZE,
            size: chunk.len() as u64,
            sha256: crate::package::sha256_hex(chunk),
        })
        .collect()
}

/// Chunks of `file` whose bytes differ from the installed copy.
/// `None` when delta download does not apply (no chunk data, or no
/// installed copy to reuse); the caller downloads the whole file.
fn needed_chunks(file: &FeedFile, installed: Option<&[u8]>) -> Option<Vec<FeedChunk>> {
    let installed = installed?;
    if file.chunks.is_empty() {
        return None;
    }
    let needed: Vec<FeedChunk> = file
        .chunks
        .iter()
        .filter(|chunk| {
            let start = chunk.offset as usize;
            let end = start + chunk.size as usize;
            match installed.get(start..end) {
                Some(slice) => {
                    !crate::package::sha256_hex(slice).eq_ignore_ascii_case(&chunk.sha256)
                }
                None => true,
            }
        })
        .cloned()
        .collect();
    // Reusing nothing is a whole-file download with extra requests.
    if needed.iter().map(|c| c.size).sum::<u64>() >= file.size {
        return None;
    }
    Some(needed)
}

/// Is the app's main process running from the install directory?
/// The GUI update wizard prompts the user to close it first; the
/// silent path does not consult this. Off Windows: always false.
/// With no `main_exe`, any executable under the install directory
/// (except the uninstaller) counts.
pub fn main_process_running(install_dir: &Path, main_exe: Option<&str>) -> bool {
    #[cfg(windows)]
    {
        crate::windows::process_running_from(install_dir, main_exe)
    }
    #[cfg(not(windows))]
    {
        let _ = (install_dir, main_exe);
        false
    }
}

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
        if !matches!(release.arch.as_str(), "x64" | "arm64" | "any") {
            return Err(bad(format!(
                "release {} arch '{}' must be x64, arm64 or any",
                release.version, release.arch
            )));
        }
        if release.rollout_percent > 100 {
            return Err(bad(format!(
                "release {} rollout_percent {} is over 100",
                release.version, release.rollout_percent
            )));
        }
        if let Some(min) = &release.min_supported_version {
            if parse_version(min).is_none() {
                return Err(bad(format!(
                    "release {} min_supported_version '{min}' is not a dotted numeric version",
                    release.version
                )));
            }
        }
        if release.files.is_empty() {
            return Err(bad(format!("release {} lists no files", release.version)));
        }
        if let Some(notes) = &release.notes_url {
            if !crate::config::is_valid_source(notes) {
                return Err(bad(format!(
                    "release {} notes_url must be https://, file:// or a local path",
                    release.version
                )));
            }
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
            let mut expect_offset = 0u64;
            for chunk in &file.chunks {
                if !is_sha256(&chunk.sha256) {
                    return Err(bad(format!(
                        "release {} file '{}' chunk sha256 is not 64 hex chars",
                        release.version, file.path
                    )));
                }
                if chunk.size == 0 || chunk.offset != expect_offset {
                    return Err(bad(format!(
                        "release {} file '{}' chunks do not tile the file at offset {}",
                        release.version, file.path, expect_offset
                    )));
                }
                expect_offset += chunk.size;
            }
            if !file.chunks.is_empty() && expect_offset != file.size {
                return Err(bad(format!(
                    "release {} file '{}' chunks cover {expect_offset} of {} bytes",
                    release.version, file.path, file.size
                )));
            }
        }
    }
    Ok(())
}

/// Newest release strictly newer than the installed version.
pub fn select_release(feed: &UpdateFeed, installed_version: &str) -> Option<FeedRelease> {
    select_release_for(feed, installed_version, &SelectOptions::default())
}

#[derive(Debug, Clone, Default)]
pub struct SelectOptions {
    pub channel: String,
    pub install_id: String,
    pub app_id: String,
    pub install_dir: String,
    pub native_arch: String,
    pub ignore_rollout: bool,
}

/// Stable rollout bucket 0-99 for one install/version/channel.
pub fn rollout_bucket(app_id: &str, channel: &str, version: &str, install_id: &str) -> u64 {
    let material = format!("dropkit-rollout-v1\0{app_id}\0{channel}\0{version}\0{install_id}");
    let digest = crate::package::sha256_hex(material.as_bytes());
    let bytes = crate::feed_signing::hex_decode(&digest[..16]).unwrap_or_default();
    let mut value = 0u64;
    for (i, b) in bytes.iter().enumerate() {
        value |= (*b as u64) << (8 * i);
    }
    value % 100
}

pub fn release_is_mandatory(release: &FeedRelease, installed_version: &str) -> bool {
    if release.mandatory {
        return true;
    }
    match &release.min_supported_version {
        Some(min) => compare_versions(installed_version, min) == Some(std::cmp::Ordering::Less),
        None => false,
    }
}

/// Newest eligible release: newer than installed, matching native
/// architecture, and inside the rollout bucket (mandatory releases
/// bypass rollout). A blocked newest release falls back to the
/// next eligible one.
pub fn select_release_for(
    feed: &UpdateFeed,
    installed_version: &str,
    options: &SelectOptions,
) -> Option<FeedRelease> {
    let install_id = if options.install_id.is_empty() {
        crate::package::sha256_hex(
            format!("{}\0{}", options.app_id, options.install_dir.to_lowercase()).as_bytes(),
        )
    } else {
        options.install_id.clone()
    };
    feed.releases
        .iter()
        .filter(|release| {
            compare_versions(&release.version, installed_version)
                == Some(std::cmp::Ordering::Greater)
        })
        .filter(|release| {
            options.native_arch.is_empty()
                || release.arch == "any"
                || release.arch == options.native_arch
        })
        .filter(|release| {
            options.ignore_rollout
                || release_is_mandatory(release, installed_version)
                || rollout_bucket(
                    &options.app_id,
                    &options.channel,
                    &release.version,
                    &install_id,
                ) < release.rollout_percent as u64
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
    pub channel: String,
    pub signature_verified: bool,
    pub signature_key_id: Option<String>,
    pub feed_sequence: u64,
    pub feed_sha256: String,
    /// Newest release exists but rollout deferred it for this install.
    pub deferred: Option<FeedRelease>,
}

/// Options for one update check/apply.
#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    pub feed_override: Option<String>,
    pub channel: Option<String>,
    pub ignore_rollout: bool,
    pub native_arch: String,
    pub disable_hooks: bool,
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
    let url = spec
        .update
        .as_ref()
        .and_then(|update| update.feed_url.clone())
        .ok_or_else(|| {
            Error::InvalidArgs(
                "no update feed configured ([update] feed_url) and no /feed= given".into(),
            )
        })?;
    Ok(url)
}

fn expand_feed_url(url: &str, channel: &str, arch: &str) -> String {
    url.replace("{channel}", channel).replace("{arch}", arch)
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
    check_update_with_timeout(spec, install_dir, feed_override, 900, log)
}

/// Like [`check_update`], bounding the feed fetch to
/// `timeout_secs` (the GUI's opportunistic check on wizard open).
pub fn check_update_with_timeout(
    spec: &InstallerSpec,
    install_dir: &Path,
    feed_override: Option<&str>,
    timeout_secs: u64,
    log: &mut LogCallback,
) -> Result<UpdateCheck> {
    check_update_options(
        spec,
        install_dir,
        &UpdateOptions {
            feed_override: feed_override.map(|s| s.to_string()),
            ..Default::default()
        },
        timeout_secs,
        log,
    )
}

pub fn check_update_options(
    spec: &InstallerSpec,
    install_dir: &Path,
    options: &UpdateOptions,
    timeout_secs: u64,
    log: &mut LogCallback,
) -> Result<UpdateCheck> {
    if crate::install::pending_journal_header(install_dir).is_some() {
        log("warning: an interrupted transaction is pending recovery;              run /recover, /update, /repair or reinstall to roll it back");
    }
    let state = load_state(spec, install_dir)?;
    let channel = options
        .channel
        .clone()
        .or_else(|| {
            if state.channel.is_empty() {
                None
            } else {
                Some(state.channel.clone())
            }
        })
        .unwrap_or_else(|| {
            spec.update
                .as_ref()
                .map(|update| update.channel().to_string())
                .unwrap_or_else(|| "stable".into())
        });
    // The installed payload architecture wins over the machine's:
    // an x64 install on ARM64 keeps receiving x64 releases.
    let native_arch = if !state.arch.is_empty() && state.arch != "any" {
        state.arch.clone()
    } else if options.native_arch.is_empty() {
        match std::env::consts::ARCH {
            "x86_64" => "x64".to_string(),
            "aarch64" => "arm64".to_string(),
            other => other.to_string(),
        }
    } else {
        options.native_arch.clone()
    };
    let raw_source = resolve_feed_source(spec, options.feed_override.as_deref())?;
    let feed_source = expand_feed_url(&raw_source, &channel, &native_arch);
    if !raw_source.contains("{channel}")
        && channel
            != spec
                .update
                .as_ref()
                .map(|u| u.channel().to_string())
                .unwrap_or_else(|| "stable".into())
    {
        log("warning: feed_url has no {channel} placeholder; channel switching needs a placeholder URL or /feed=");
    }
    log(&format!(
        "checking for updates: {} (channel {channel})",
        crate::audit::feed_host(&feed_source)
    ));
    let bytes = crate::fetch::fetch_bytes_with_timeout(&feed_source, timeout_secs)?;
    // Verify the signature before trusting any feed field.
    let (trust_keys, require_signature) = match &spec.update {
        Some(update) => (update.trust_keys(), update.signature_required()),
        None => (Vec::new(), false),
    };
    let same_channel = channel
        == if state.channel.is_empty() {
            spec.update
                .as_ref()
                .map(|u| u.channel().to_string())
                .unwrap_or_else(|| "stable".into())
        } else {
            state.channel.clone()
        };
    let (feed_value, verification) = crate::feed_signing::verify_feed_bytes(
        &bytes,
        &trust_keys,
        &channel,
        require_signature,
        if same_channel { state.feed_sequence } else { 0 },
        if same_channel { &state.feed_sha256 } else { "" },
        crate::timeutil::now_unix(),
    )?;
    if verification.signed {
        log(&format!(
            "feed signature: verified (key {})",
            verification.key_id.as_deref().unwrap_or("")
        ));
    } else if !trust_keys.is_empty() {
        log("warning: feed is unsigned (legacy); this package trusts a signing key");
    } else {
        log("feed signature: unsigned (legacy)");
    }
    let feed: UpdateFeed = serde_json::from_value(feed_value)
        .map_err(|e| Error::Payload(format!("update feed parse error: {e}")))?;
    validate_feed(&feed, &spec.app.id, &channel)?;
    let select_options = SelectOptions {
        channel: channel.clone(),
        install_id: state.install_id.clone(),
        app_id: spec.app.id.clone(),
        install_dir: install_dir.to_string_lossy().into_owned(),
        native_arch: native_arch.clone(),
        ignore_rollout: options.ignore_rollout,
    };
    let available = select_release_for(&feed, &state.version, &select_options);
    // Deferred: a newer release exists but rollout/arch held it back.
    let newest = select_release_for(
        &feed,
        &state.version,
        &SelectOptions {
            ignore_rollout: true,
            ..select_options.clone()
        },
    );
    let deferred = match (&newest, &available) {
        (Some(newest), Some(available)) if newest.version != available.version => {
            Some(newest.clone())
        }
        (Some(newest), None) => Some(newest.clone()),
        _ => None,
    };
    if let Some(deferred) = &deferred {
        let fallback_id = crate::package::sha256_hex(
            format!(
                "{}\0{}",
                spec.app.id,
                install_dir.to_string_lossy().to_lowercase()
            )
            .as_bytes(),
        );
        let bucket = rollout_bucket(
            &spec.app.id,
            &channel,
            &deferred.version,
            if state.install_id.is_empty() {
                &fallback_id
            } else {
                &state.install_id
            },
        );
        log(&format!(
            "release {} rollout {}%, bucket {bucket}, deferred",
            deferred.version, deferred.rollout_percent
        ));
    }
    match &available {
        Some(release) => log(&format!(
            "update available: {} -> {}{}",
            state.version,
            release.version,
            if release_is_mandatory(release, &state.version) {
                " (mandatory)"
            } else {
                ""
            }
        )),
        None => log(&format!("up to date: {}", state.version)),
    }
    // Record the verified sequence (best effort on read-only checks;
    // apply_update persists it with the new state).
    if verification.signed && verification.sequence > state.feed_sequence {
        let mut recorded = state.clone();
        recorded.feed_sequence = verification.sequence;
        recorded.feed_sha256 = verification.canonical_sha256.clone();
        if recorded.save().is_err() {
            log("warning: could not record feed sequence (install dir not writable)");
        }
    }
    Ok(UpdateCheck {
        installed_version: state.version.clone(),
        feed_source,
        available,
        state,
        channel,
        signature_verified: verification.signed,
        signature_key_id: verification.key_id,
        feed_sequence: verification.sequence,
        feed_sha256: verification.canonical_sha256,
        deferred,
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
    apply_update_with_progress(spec, install_dir, platform, feed_override, log, &mut |_| {})
}

/// Like [`apply_update`], reporting download/apply progress for
/// the GUI wizard (percent is monotonic, stage "update").
pub fn apply_update_with_progress(
    spec: &InstallerSpec,
    install_dir: &Path,
    platform: &dyn Platform,
    feed_override: Option<&str>,
    log: &mut LogCallback,
    progress: &mut ProgressCallback,
) -> Result<UpdateOutcome> {
    apply_update_options(
        spec,
        install_dir,
        platform,
        &UpdateOptions {
            feed_override: feed_override.map(|s| s.to_string()),
            native_arch: platform.native_arch(),
            ..Default::default()
        },
        log,
        progress,
    )
}

pub fn apply_update_options(
    spec: &InstallerSpec,
    install_dir: &Path,
    platform: &dyn Platform,
    options: &UpdateOptions,
    log: &mut LogCallback,
    progress: &mut ProgressCallback,
) -> Result<UpdateOutcome> {
    let report = |percent: u8, message: String, progress: &mut ProgressCallback| {
        progress(&Progress {
            percent,
            stage: "update".into(),
            message,
        });
    };
    // Roll back an interrupted install/update before reading state.
    crate::install::recover_pending(install_dir, platform, log)?;
    report(2, "checking for updates".into(), progress);
    let check = check_update_options(spec, install_dir, options, 900, log)?;
    let state = check.state.clone();
    let Some(release) = check.available.clone() else {
        // A confirmed up-to-date check also confirms the channel.
        if let Some(channel) = &options.channel {
            if state.channel != *channel {
                let mut recorded = state.clone();
                recorded.channel = channel.clone();
                recorded.feed_sequence = check.feed_sequence;
                recorded.feed_sha256 = check.feed_sha256.clone();
                let _ = recorded.save();
            }
        }
        report(100, "up to date".into(), progress);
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
    // Planned download bytes (delta chunks where reusable) drive
    // the progress percent; whole files count their full size.
    let installed_bytes = |file: &FeedFile| -> Option<Vec<u8>> {
        let target = install_dir.join(file.path.replace('/', std::path::MAIN_SEPARATOR_STR));
        std::fs::read(target).ok()
    };
    let planned: u64 = plan
        .download
        .iter()
        .map(|file| {
            let local = installed_bytes(file);
            match needed_chunks(file, local.as_deref()) {
                Some(chunks) => chunks.iter().map(|c| c.size).sum(),
                None => file.size,
            }
        })
        .sum();
    let download_result = (|| -> Result<()> {
        for file in &plan.download {
            let reference = file.url.as_deref().unwrap_or(&file.path);
            let source = crate::fetch::resolve_source(&check.feed_source, reference);
            let dest = staging.join(file.path.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let local = installed_bytes(file);
            let fetched = match needed_chunks(file, local.as_deref()) {
                Some(chunks) => download_delta(
                    file,
                    &chunks,
                    local.as_deref().unwrap_or_default(),
                    &source,
                    &dest,
                    &staging,
                    log,
                )?,
                None => {
                    let fetched = download_whole(file, &source, &dest)?;
                    log(&format!("downloaded {} ({} bytes)", file.path, file.size));
                    fetched
                }
            };
            bytes_downloaded += fetched;
            let percent = if planned == 0 {
                80
            } else {
                5 + ((bytes_downloaded.min(planned) as f64 / planned as f64) * 75.0) as u8
            };
            report(percent, format!("downloaded {}", file.path), progress);
            staged.push((file.clone(), dest));
        }
        Ok(())
    })();
    if let Err(e) = download_result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    log(&format!("update download total: {bytes_downloaded} bytes"));
    report(85, "applying update".into(), progress);

    let result = apply_plan(
        spec,
        install_dir,
        platform,
        &state,
        &plan,
        &staged,
        &check,
        options,
        log,
    );
    let _ = std::fs::remove_dir_all(&staging);
    match result {
        Ok(()) => {
            report(100, "update complete".into(), progress);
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

/// Download a whole file into staging and verify size + sha256.
/// Returns bytes fetched.
fn download_whole(file: &FeedFile, source: &str, dest: &Path) -> Result<u64> {
    let fetched = crate::fetch::fetch_to_file(source, dest)?;
    let data = std::fs::read(dest)?;
    verify_file(file, &data)?;
    Ok(fetched)
}

fn verify_file(file: &FeedFile, data: &[u8]) -> Result<()> {
    if data.len() as u64 != file.size {
        return Err(Error::Payload(format!(
            "update file '{}' size mismatch: feed {}, downloaded {}",
            file.path,
            file.size,
            data.len()
        )));
    }
    let actual = crate::package::sha256_hex(data);
    if !actual.eq_ignore_ascii_case(&file.sha256) {
        return Err(Error::Payload(format!(
            "update file '{}' sha256 mismatch: feed {}, downloaded {actual}; update aborted, install unchanged",
            file.path, file.sha256
        )));
    }
    Ok(())
}

/// Delta download: fetch only `chunks`, splice them into the
/// installed copy, verify every chunk and the reassembled file.
/// A source that ignores Range (returns the whole file for a chunk
/// request) falls back to a whole-file download. Returns bytes
/// actually fetched.
fn download_delta(
    file: &FeedFile,
    chunks: &[FeedChunk],
    installed: &[u8],
    source: &str,
    dest: &Path,
    staging: &Path,
    log: &mut LogCallback,
) -> Result<u64> {
    let mut data = installed.to_vec();
    data.resize(file.size as usize, 0);
    let mut fetched: u64 = 0;
    for chunk in chunks {
        let part = staging.join("chunk.part");
        let got = crate::fetch::fetch_range_to_file(source, chunk.offset, chunk.size, &part)?;
        let part_data = std::fs::read(&part)?;
        if got != chunk.size || part_data.len() as u64 != chunk.size {
            // Range ignored (whole file came back) or truncated:
            // one whole-file download is the honest fallback.
            log(&format!(
                "delta download for {} not honoured by source; downloading whole file",
                file.path
            ));
            let whole = download_whole(file, source, dest)?;
            log(&format!("downloaded {} ({} bytes)", file.path, file.size));
            return Ok(fetched + whole);
        }
        let actual = crate::package::sha256_hex(&part_data);
        if !actual.eq_ignore_ascii_case(&chunk.sha256) {
            return Err(Error::Payload(format!(
                "update file '{}' chunk at {} sha256 mismatch: feed {}, downloaded {actual}; update aborted, install unchanged",
                file.path, chunk.offset, chunk.sha256
            )));
        }
        let start = chunk.offset as usize;
        data[start..start + chunk.size as usize].copy_from_slice(&part_data);
        fetched += got;
    }
    verify_file(file, &data)?;
    std::fs::write(dest, &data)?;
    log(&format!(
        "downloaded {} ({fetched} of {} bytes, {} chunk(s))",
        file.path,
        file.size,
        chunks.len()
    ));
    Ok(fetched)
}

#[allow(clippy::too_many_arguments)]
fn apply_plan(
    spec: &InstallerSpec,
    install_dir: &Path,
    platform: &dyn Platform,
    state: &InstalledState,
    plan: &UpdatePlan,
    staged: &[(FeedFile, PathBuf)],
    check: &UpdateCheck,
    options: &UpdateOptions,
    log: &mut LogCallback,
) -> Result<()> {
    let state_dir = InstalledState::state_dir(install_dir);
    let journal = Journal::create_with_header(
        &state_dir,
        JournalHeader {
            operation: "update".to_string(),
            app_id: spec.app.id.clone(),
            scope: Some(state.scope),
            from_version: state.version.clone(),
            to_version: plan.release.version.clone(),
            install_dir_created: false,
            ..Default::default()
        },
    )?;
    let mut txn = crate::install::Txn::new(journal, platform);
    let selected: std::collections::HashSet<String> = state.components.iter().cloned().collect();
    let empty_accounts = std::collections::BTreeMap::new();
    let empty_passwords = std::collections::BTreeMap::new();
    let no_adopt: Vec<String> = Vec::new();
    let integration_ctx = crate::integration::IntegrationContext {
        spec,
        install_dir,
        scope: state.scope,
        selected: &selected,
        answers: &state.answers,
        language: &state.language,
        previous_version: &state.version,
        disable_hooks: options.disable_hooks,
        force_adopt_services: &no_adopt,
        service_accounts: &empty_accounts,
        service_passwords: &empty_passwords,
        audit_dir: Some(platform.audit_dir(state.scope)),
        audit: Some(crate::audit::AuditContext::new(
            &spec.app.id,
            &plan.release.version,
            "update",
            state.scope,
        )),
    };
    let result = (|| -> Result<()> {
        let mut registry_records = state.integration.registry_values.clone();
        crate::integration::run_config_hooks(
            &integration_ctx,
            platform,
            crate::config::HookPhase::PreUpdate,
            Some(&mut txn),
            &mut registry_records,
            log,
        )?;
        // Stop owned services before replacing their binaries.
        let _running =
            crate::integration::stop_services(&integration_ctx, platform, &state.integration, log);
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
        // Integration follows the new manifest; services restart.
        let mut integration = crate::integration::apply_integration(
            &integration_ctx,
            &mut txn,
            &state.integration,
            log,
        )?;
        crate::integration::run_config_hooks(
            &integration_ctx,
            platform,
            crate::config::HookPhase::PostUpdate,
            Some(&mut txn),
            &mut registry_records,
            log,
        )?;
        integration.registry_values = registry_records;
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
            scope: state.scope,
            url: spec.app.url.clone().unwrap_or_default(),
        };
        let uninstall_key = format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{}",
            spec.app.id
        );
        txn.journal.record(Undo::DeleteRegistryKey {
            key: uninstall_key,
            hive: state.scope.hive().to_string(),
        })?;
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
            state_schema: 2,
            scope: state.scope,
            arch: state.arch.clone(),
            owner_sid: state.owner_sid.clone(),
            language: state.language.clone(),
            install_id: if state.install_id.is_empty() {
                crate::protocol::random_hex(16)
            } else {
                state.install_id.clone()
            },
            channel: check.channel.clone(),
            feed_sequence: check.feed_sequence,
            feed_sha256: check.feed_sha256.clone(),
            integration,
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
                scope: state.scope,
                url: String::new(),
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
/// Like [`feed_for_release`], from file contents: size, sha256
/// and (for files larger than one chunk) chunk hashes are
/// computed here, which is what `dropkit feed` publishes.
pub fn feed_for_release_with_data(
    spec: &InstallerSpec,
    files: Vec<(String, Vec<u8>)>,
    base_url: Option<&str>,
) -> UpdateFeed {
    let entries: Vec<(String, u64, String, Vec<FeedChunk>)> = files
        .into_iter()
        .map(|(path, data)| {
            (
                path,
                data.len() as u64,
                crate::package::sha256_hex(&data),
                chunk_hashes(&data),
            )
        })
        .collect();
    feed_for_release_entries(spec, entries, base_url)
}

pub fn feed_for_release(
    spec: &InstallerSpec,
    files: Vec<(String, u64, String)>,
    base_url: Option<&str>,
) -> UpdateFeed {
    let entries = files
        .into_iter()
        .map(|(path, size, sha256)| (path, size, sha256, Vec::new()))
        .collect();
    feed_for_release_entries(spec, entries, base_url)
}

fn feed_for_release_entries(
    spec: &InstallerSpec,
    files: Vec<(String, u64, String, Vec<FeedChunk>)>,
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
        sequence: 0,
        issued_at: None,
        expires_at: None,
        signatures: Vec::new(),
        releases: vec![FeedRelease {
            version: spec.app.version.clone(),
            notes_url: None,
            arch: spec.app.arch.as_str().to_string(),
            rollout_percent: 100,
            mandatory: false,
            min_supported_version: None,
            files: files
                .into_iter()
                .map(|(path, size, sha256, chunks)| {
                    let url =
                        base_url.map(|base| format!("{}/{}", base.trim_end_matches('/'), path));
                    FeedFile {
                        path,
                        size,
                        sha256,
                        url,
                        chunks,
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
    #[test]
    fn chunk_delta_downloads_only_changed_chunks_and_old_feed_still_works() {
        let root = std::env::temp_dir().join(format!("dropkit-delta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        // 2 MiB + tail, deterministic non-repeating-ish pattern.
        let mut v1: Vec<u8> = (0..(2 * 1024 * 1024 + 12345u32))
            .map(|i| ((i * 31 + (i >> 8)) % 251) as u8)
            .collect();
        std::fs::write(root.join("src/big.bin"), &v1).unwrap();
        std::fs::write(root.join("src/keep.txt"), b"keep").unwrap();
        std::fs::write(root.join("src/old.txt"), b"old").unwrap();
        let spec_v1 = InstallerSpec::from_toml(
            r#"
[app]
name = "Hello"
version = "1.0.0"
id = "hello-app"
[[files]]
source = "big.bin"
[[files]]
source = "keep.txt"
[[files]]
source = "old.txt"
[update]
feed_url = "https://example.com/feed.json"
"#,
        )
        .unwrap();
        let bytes = build_package(&spec_v1, &root.join("src"), b"STUB", 3).unwrap();
        let pkg_path = root.join("setup.exe");
        std::fs::write(&pkg_path, bytes).unwrap();
        let platform = default_platform();
        let install_dir = root.join("install");
        let options = InstallOptions {
            dir_override: Some(install_dir.clone()),
            ..Default::default()
        };
        let mut package = Package::open(&pkg_path).unwrap();
        install(&mut package, platform.as_ref(), &options, &mut |_| {}).unwrap();

        // v1.1.0 changes a few bytes inside one chunk of big.bin.
        let mut v2 = v1.clone();
        for i in 0..16 {
            v2[UPDATE_CHUNK_SIZE as usize + 100 + i] ^= 0xff;
        }
        let feed_dir = root.join("feed");
        std::fs::create_dir_all(feed_dir.join("files")).unwrap();
        std::fs::write(feed_dir.join("files/big.bin"), &v2).unwrap();
        std::fs::write(feed_dir.join("files/keep.txt"), b"keep").unwrap();
        std::fs::write(feed_dir.join("files/old.txt"), b"old").unwrap();
        let spec_v2 = spec("1.1.0");
        let feed = feed_for_release_with_data(
            &spec_v2,
            vec![
                ("big.bin".into(), v2.clone()),
                ("keep.txt".into(), b"keep".to_vec()),
                ("old.txt".into(), b"old".to_vec()),
            ],
            Some("files"),
        );
        assert_eq!(
            feed.releases[0].files[0].chunks.len(),
            (v2.len() as u64).div_ceil(UPDATE_CHUNK_SIZE) as usize
        );
        let feed_path = feed_dir.join("feed.json");
        std::fs::write(&feed_path, serde_json::to_vec_pretty(&feed).unwrap()).unwrap();
        let feed_source = feed_path.to_string_lossy().into_owned();
        let mut percents = Vec::new();
        let outcome = apply_update_with_progress(
            &spec_v1,
            &install_dir,
            platform.as_ref(),
            Some(&feed_source),
            &mut |_| {},
            &mut |p| percents.push(p.percent),
        )
        .unwrap();
        assert_eq!(outcome.downloaded, vec!["big.bin"]);
        // One 256 KiB chunk out of a 2 MiB+ file.
        assert_eq!(outcome.bytes_downloaded, UPDATE_CHUNK_SIZE);
        assert!(outcome.bytes_downloaded * 8 < v2.len() as u64);
        assert_eq!(std::fs::read(install_dir.join("big.bin")).unwrap(), v2);
        assert_eq!(percents.last(), Some(&100));
        assert!(percents.windows(2).all(|w| w[0] <= w[1]));

        // Old feed without chunk data: whole-file download, same result.
        let mut v3 = v2.clone();
        v3[10] ^= 0xff;
        std::fs::write(feed_dir.join("files/big.bin"), &v3).unwrap();
        let spec_v3 = spec("1.2.0");
        let feed = feed_for_release(
            &spec_v3,
            vec![
                ("big.bin".into(), v3.len() as u64, sha256_hex(&v3)),
                ("keep.txt".into(), 4, sha256_hex(b"keep")),
                ("old.txt".into(), 3, sha256_hex(b"old")),
            ],
            Some("files"),
        );
        std::fs::write(&feed_path, serde_json::to_vec_pretty(&feed).unwrap()).unwrap();
        let outcome = apply_update(
            &spec_v1,
            &install_dir,
            platform.as_ref(),
            Some(&feed_source),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(outcome.bytes_downloaded, v3.len() as u64);
        assert_eq!(std::fs::read(install_dir.join("big.bin")).unwrap(), v3);

        // Tampered chunk payload: chunk hash check aborts, install intact.
        let mut v4 = v3.clone();
        v4[UPDATE_CHUNK_SIZE as usize + 5] ^= 0xff;
        let spec_v4 = spec("1.3.0");
        let feed = feed_for_release_with_data(
            &spec_v4,
            vec![
                ("big.bin".into(), v4),
                ("keep.txt".into(), b"keep".to_vec()),
                ("old.txt".into(), b"old".to_vec()),
            ],
            Some("files"),
        );
        std::fs::write(&feed_path, serde_json::to_vec_pretty(&feed).unwrap()).unwrap();
        // Feed-side file does not match the feed chunk hashes.
        let mut tampered = std::fs::read(feed_dir.join("files/big.bin")).unwrap();
        tampered[UPDATE_CHUNK_SIZE as usize + 5] ^= 0x0f;
        std::fs::write(feed_dir.join("files/big.bin"), &tampered).unwrap();
        let err = apply_update(
            &spec_v1,
            &install_dir,
            platform.as_ref(),
            Some(&feed_source),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), crate::error::ExitCode::PayloadCorrupt);
        assert_eq!(std::fs::read(install_dir.join("big.bin")).unwrap(), v3);
        assert_eq!(InstalledState::load(&install_dir).unwrap().version, "1.2.0");
        v1.clear();
        let _ = std::fs::remove_dir_all(&root);
    }
}
