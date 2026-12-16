//! Fetching update feeds, update files and dependency installers.
//!
//! Sources are `https://` URLs, `file://` URLs or plain local paths
//! (local sources keep offline media and tests working; plain
//! `http://` is rejected by config validation and here). HTTPS goes
//! through the system `curl` (ships with Windows 10 1803+ in
//! System32) instead of a TLS stack crate: the stub stays small and
//! certificate validation is the operating system's. Callers verify
//! sha256 of everything fetched before using it.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

fn fetch_err(source: &str, message: String) -> Error {
    Error::Io(std::io::Error::other(format!(
        "cannot fetch {source}: {message}"
    )))
}

/// Local path for a `file://` URL or plain path source; `None` for
/// remote sources.
pub fn local_path(source: &str) -> Option<PathBuf> {
    let lower = source.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("file://") {
        let rest = &source[source.len() - rest.len()..];
        // file:///C:/path, file://localhost/C:/path, file:///path
        let path = if let Some(stripped) = rest.strip_prefix("localhost") {
            stripped
        } else if rest.starts_with('/') {
            rest
        } else {
            // file://host/path is a network share; not supported.
            return None;
        };
        let decoded = percent_decode(path);
        // /C:/path -> C:/path on Windows; a leading slash is kept
        // for POSIX paths (no drive letter follows it there).
        #[cfg(windows)]
        let decoded = match decoded.as_bytes() {
            [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => decoded[1..].to_string(),
            _ => decoded,
        };
        return Some(PathBuf::from(decoded));
    }
    if source.contains("://") {
        return None;
    }
    Some(PathBuf::from(source))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn curl_program() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("SystemRoot") {
            let candidate = PathBuf::from(root).join(r"System32\curl.exe");
            if candidate.exists() {
                return candidate;
            }
        }
        PathBuf::from("curl.exe")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("curl")
    }
}

/// Download/copy `source` to `dest` (parent created). Returns the
/// byte count. Does not verify content; callers check sha256.
pub fn fetch_to_file(source: &str, dest: &Path) -> Result<u64> {
    fetch_to_file_inner(source, dest, None, 900)
}

/// Fetch only `size` bytes starting at `offset` (HTTP Range for
/// https sources, seek+read for local ones) into `dest`. Returns
/// the byte count actually written; a server that ignores Range
/// returns the whole file, which the caller detects by size and
/// falls back to a whole-file download.
pub fn fetch_range_to_file(source: &str, offset: u64, size: u64, dest: &Path) -> Result<u64> {
    fetch_to_file_inner(source, dest, Some((offset, size)), 900)
}

fn fetch_to_file_inner(
    source: &str,
    dest: &Path,
    range: Option<(u64, u64)>,
    max_time_secs: u64,
) -> Result<u64> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    if let Some(local) = local_path(source) {
        let map = |e: std::io::Error| fetch_err(source, format!("{}: {e}", local.display()));
        return match range {
            None => std::fs::copy(&local, dest).map_err(map),
            Some((offset, size)) => {
                use std::io::{Read, Seek, SeekFrom, Write};
                let mut file = std::fs::File::open(&local).map_err(map)?;
                file.seek(SeekFrom::Start(offset)).map_err(map)?;
                let mut buf = vec![0u8; size as usize];
                file.read_exact(&mut buf).map_err(map)?;
                let mut out = std::fs::File::create(dest).map_err(map)?;
                out.write_all(&buf).map_err(map)?;
                Ok(size)
            }
        };
    }
    if !source.to_ascii_lowercase().starts_with("https://") {
        return Err(fetch_err(
            source,
            "only https:// URLs, file:// URLs and local paths are supported".into(),
        ));
    }
    let mut cmd = std::process::Command::new(curl_program());
    cmd.args([
        "-f",
        "-s",
        "-S",
        "-L",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--connect-timeout",
        "20",
        "--max-time",
    ])
    .arg(max_time_secs.to_string());
    if let Some((offset, size)) = range {
        if size > 0 {
            cmd.arg("-r").arg(format!("{offset}-{}", offset + size - 1));
        }
    }
    let output = cmd
        .arg("-o")
        .arg(dest)
        .arg(source)
        .output()
        .map_err(|e| fetch_err(source, format!("cannot run curl: {e}")))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(dest);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(fetch_err(
            source,
            format!(
                "curl exited with {}: {}",
                output.status,
                stderr.trim().lines().last().unwrap_or("")
            ),
        ));
    }
    Ok(std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0))
}

/// Fetch a small document (the update feed) into memory.
pub fn fetch_bytes(source: &str) -> Result<Vec<u8>> {
    fetch_bytes_with_timeout(source, 900)
}

/// Like [`fetch_bytes`], with a caller-chosen overall timeout in
/// seconds (the GUI update check must not stall the wizard on a
/// slow feed; local sources ignore it).
pub fn fetch_bytes_with_timeout(source: &str, max_time_secs: u64) -> Result<Vec<u8>> {
    if let Some(local) = local_path(source) {
        return std::fs::read(&local)
            .map_err(|e| fetch_err(source, format!("{}: {e}", local.display())));
    }
    let temp = std::env::temp_dir().join(format!(
        "dropkit-fetch-{}-{}",
        std::process::id(),
        crate::protocol::random_hex(4)
    ));
    let result = fetch_to_file_inner(source, &temp, None, max_time_secs)
        .and_then(|_| std::fs::read(&temp).map_err(Error::from));
    let _ = std::fs::remove_file(&temp);
    result
}

/// Resolve a possibly-relative file reference against the feed
/// source it came from. Absolute URLs/paths pass through.
pub fn resolve_source(base: &str, reference: &str) -> String {
    let lower = reference.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("file://") {
        return reference.to_string();
    }
    // Absolute local path: /path, C:\path, C:/path, \\share\path
    let bytes = reference.as_bytes();
    if reference.starts_with('/')
        || reference.starts_with('\\')
        || (bytes.len() > 2 && bytes[1] == b':' && (bytes[2] == b'/' || bytes[2] == b'\\'))
    {
        return reference.to_string();
    }
    if base.to_ascii_lowercase().starts_with("https://") {
        let clean = base.split(['?', '#']).next().unwrap_or(base);
        let dir = match clean.rfind('/') {
            Some(index) if index > "https://".len() => &clean[..=index],
            _ => return format!("{clean}/{reference}"),
        };
        return format!("{dir}{}", reference.replace('\\', "/"));
    }
    if let Some(base_path) = local_path(base) {
        if let Some(parent) = base_path.parent() {
            return parent
                .join(reference.replace('/', std::path::MAIN_SEPARATOR_STR))
                .to_string_lossy()
                .into_owned();
        }
    }
    reference.to_string()
}

/// File name component of a source, for staging downloads.
pub fn source_file_name(source: &str, fallback: &str) -> String {
    let clean = source.split(['?', '#']).next().unwrap_or(source);
    let name = clean.rsplit(['/', '\\']).next().unwrap_or("");
    if name.is_empty() || name == "." || name == ".." {
        fallback.to_string()
    } else {
        percent_decode(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_references() {
        assert_eq!(
            resolve_source("https://example.com/app/feed.json", "files/a.txt"),
            "https://example.com/app/files/a.txt"
        );
        assert_eq!(
            resolve_source(
                "https://example.com/feed.json",
                "https://cdn.example.com/a.txt"
            ),
            "https://cdn.example.com/a.txt"
        );
        let local = resolve_source("/tmp/feed/feed.json", "files/a.txt");
        assert!(
            local.ends_with("a.txt") && local.contains("files"),
            "{local}"
        );
        assert_eq!(
            resolve_source("/tmp/feed.json", "/elsewhere/a.txt"),
            "/elsewhere/a.txt"
        );
    }

    #[test]
    fn local_sources_and_http_rejection() {
        let dir = std::env::temp_dir().join(format!("dropkit-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.txt");
        std::fs::write(&src, b"data").unwrap();
        assert_eq!(fetch_bytes(&src.to_string_lossy()).unwrap(), b"data");
        #[cfg(not(windows))]
        let file_url = format!("file://{}", src.to_string_lossy().replace('\\', "/"));
        // POSIX: file:///tmp/... ; the helper strips one slash.
        #[cfg(not(windows))]
        assert_eq!(fetch_bytes(&file_url).unwrap(), b"data");
        assert!(fetch_bytes("http://example.com/feed.json").is_err());
        let part = dir.join("part.bin");
        assert_eq!(
            fetch_range_to_file(&src.to_string_lossy(), 1, 2, &part).unwrap(),
            2
        );
        assert_eq!(std::fs::read(&part).unwrap(), b"at");
        assert!(fetch_range_to_file(&src.to_string_lossy(), 3, 9, &part).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
