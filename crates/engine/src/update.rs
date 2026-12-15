//! Update feed manifest types (reserved for Phase 4).
//!
//! The `[update] feed_url` in the config will point at a JSON document
//! of this shape. Only the types are defined now — nothing fetches,
//! parses feeds from the network, or downloads updates yet. The shape
//! mirrors the package format: per-file entries with sha256, and
//! optional chunk hashes so a future delta updater can fetch only the
//! changed chunks of a large file.

use serde::{Deserialize, Serialize};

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
    /// Files that make up this release (full set, not a delta list;
    /// chunk hashes let the client skip unchanged parts).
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
    /// Download URL for the whole file, if served directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional fixed-size chunk hashes for delta download.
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

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
