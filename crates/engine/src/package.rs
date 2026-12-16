//! Package format: stub executable + payload + manifest + footer.
//!
//! Layout:
//! ```text
//! [ stub exe ][ per-file zstd blobs ][ manifest JSON ][ 32-byte footer ]
//! footer = magic "DROPKIT!" (8) | manifest_offset u64 LE | manifest_len u64 LE
//!          | format_version u32 LE | reserved u32
//! ```
//! Each file is compressed independently (never solid) so Phase 4 delta
//! updates can reuse/replace individual files.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::config::InstallerSpec;
use crate::error::{Error, Result};

pub const MAGIC: &[u8; 8] = b"DROPKIT!";
pub const FOOTER_LEN: u64 = 32;
pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManifestFile {
    /// Destination path relative to the install dir, '/' separated.
    pub path: String,
    pub size: u64,
    pub sha256: String,
    /// Offset relative to `payload_offset`.
    pub offset: u64,
    pub compressed_size: u64,
    #[serde(default)]
    pub component: Option<String>,
}

/// WinUI front end packed alongside the payload (Phase 2). Files use the
/// same per-file zstd + sha256 format as application files and share the
/// payload area; `offset` is relative to `payload_offset` as usual.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManifestFrontend {
    /// Front-end executable relative to the extracted UI directory,
    /// e.g. `DropKit.UI.exe`.
    pub exe: String,
    /// Windows App SDK major.minor the front end was built against
    /// (e.g. `2.7`); the coordinator only launches it when the matching
    /// framework package is registered. Empty in older packages.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub runtime_version: String,
    pub files: Vec<ManifestFile>,
}

impl ManifestFrontend {
    pub fn raw_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
    pub fn compressed_size(&self) -> u64 {
        self.files.iter().map(|f| f.compressed_size).sum()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub format_version: u32,
    pub spec: InstallerSpec,
    pub payload_offset: u64,
    pub files: Vec<ManifestFile>,
    /// Absent in Phase 1 packages and in pure-silent packages; a new stub
    /// reading an old package simply sees `None` and uses the fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontend: Option<ManifestFrontend>,
    /// License text read at pack time from `[ui] license`, for the
    /// wizard license page. Absent when no license was configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_text: Option<String>,
    /// Application icon (`[app] icon`) packed as a payload blob,
    /// for the wizard window icon and the uninstall `DisplayIcon`
    /// file. Absent when no icon was configured; old packages
    /// simply have no icon and keep the DropKit default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<ManifestIcon>,
    /// Uninstaller stub variant (same byte length as the setup
    /// stub, uninstall-badge icon resources), packed as a payload
    /// blob. Install assembles `uninstall.exe` from it plus this
    /// package's payload tail, so the uninstaller file icon
    /// differs from the setup file icon. Absent when no icon is
    /// configured (uninstall.exe is then a plain copy of setup,
    /// keeping any Authenticode signature) and in old packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uninstaller_stub: Option<ManifestFile>,
    /// Per-language license texts; `license_text` remains the
    /// default-language text for older stubs.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub license_texts: std::collections::BTreeMap<String, String>,
    /// Shipped locale tables: language -> key -> text.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub locales: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}

/// Packed application icon. `file.path` is the name it is written
/// under (`.dropkit/app.ico` / `app.png` in the install dir, a
/// temp file for the wizard); the blob itself uses the same
/// zstd + sha256 format as every other payload file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManifestIcon {
    pub file: ManifestFile,
}

impl ManifestIcon {
    pub fn is_ico(&self) -> bool {
        self.file.path.to_lowercase().ends_with(".ico")
    }
}

/// Where the pack CLI found the front-end publish directory.
#[derive(Debug, Clone)]
pub struct FrontendSource {
    pub dir: PathBuf,
    /// Executable name inside `dir`, e.g. `DropKit.UI.exe`.
    pub exe: String,
    /// Windows App SDK major.minor, e.g. `2.7`.
    pub runtime_version: String,
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Expand config file entries into (source path on disk, dest relative path,
/// component). Directory sources are walked recursively, sorted for
/// reproducible packages.
pub fn collect_files(
    spec: &InstallerSpec,
    base_dir: &Path,
) -> Result<Vec<(PathBuf, String, Option<String>)>> {
    let mut out = Vec::new();
    for entry in &spec.files {
        let source = base_dir.join(&entry.source);
        if !source.exists() {
            return Err(Error::Config(vec![format!(
                "files.source '{}' does not exist (looked at {})",
                entry.source,
                source.display()
            )]));
        }
        if source.is_file() {
            let dest = match &entry.dest {
                Some(d) => normalize_rel(d),
                None => source
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            };
            out.push((source, dest, entry.component.clone()));
        } else {
            let dest_root = entry.dest.as_deref().map(normalize_rel).unwrap_or_default();
            let mut found = Vec::new();
            walk_dir(&source, &source, &mut found)?;
            found.sort();
            for (disk, rel) in found {
                let dest = if dest_root.is_empty() {
                    rel
                } else {
                    format!("{dest_root}/{rel}")
                };
                out.push((disk, dest, entry.component.clone()));
            }
        }
    }
    // Duplicate destinations would make install/rollback ambiguous.
    let mut seen = std::collections::HashSet::new();
    for (_, dest, _) in &out {
        if !seen.insert(dest.to_lowercase()) {
            return Err(Error::Config(vec![format!(
                "duplicate destination path '{dest}' in package"
            )]));
        }
        if !crate::config::is_safe_relative(dest) {
            return Err(Error::Config(vec![format!(
                "destination path '{dest}' is not a safe relative path"
            )]));
        }
    }
    Ok(out)
}

fn walk_dir(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, String)>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            walk_dir(root, &path, out)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((path, rel));
        }
        // Symlinks are skipped on purpose: an installer payload should be
        // plain files, and following links invites path escapes at pack time.
    }
    Ok(())
}

pub fn normalize_rel(p: &str) -> String {
    p.replace('\\', "/").trim_matches('/').to_string()
}

/// Expand a front-end publish directory into (source path, relative path)
/// pairs, sorted for reproducible packages. The executable must be one of
/// the collected files so a typo'd `--ui-exe` fails at pack time, not on
/// the user's machine.
pub fn collect_frontend_files(source: &FrontendSource) -> Result<Vec<(PathBuf, String)>> {
    if !source.dir.is_dir() {
        return Err(Error::Config(vec![format!(
            "ui directory '{}' does not exist or is not a directory",
            source.dir.display()
        )]));
    }
    let exe = normalize_rel(&source.exe);
    if !crate::config::is_safe_relative(&exe) {
        return Err(Error::Config(vec![format!(
            "ui executable '{}' must be a safe relative path",
            source.exe
        )]));
    }
    let mut found = Vec::new();
    walk_dir(&source.dir, &source.dir, &mut found)?;
    found.sort();
    if found.is_empty() {
        return Err(Error::Config(vec![format!(
            "ui directory '{}' contains no files",
            source.dir.display()
        )]));
    }
    let mut seen = std::collections::HashSet::new();
    for (_, rel) in &found {
        if !seen.insert(rel.to_lowercase()) {
            return Err(Error::Config(vec![format!(
                "duplicate front-end path '{rel}' (case-insensitive)"
            )]));
        }
        if !crate::config::is_safe_relative(rel) {
            return Err(Error::Config(vec![format!(
                "front-end path '{rel}' is not a safe relative path"
            )]));
        }
    }
    if !found.iter().any(|(_, rel)| rel == &exe) {
        return Err(Error::Config(vec![format!(
            "ui executable '{exe}' not found in '{}' ({} file(s) present)",
            source.dir.display(),
            found.len()
        )]));
    }
    Ok(found)
}

/// Read the `[ui] license` text (relative to the config directory) so it
/// can be embedded in the manifest. `Ok(None)` when not configured.
pub fn read_license_text(spec: &InstallerSpec, base_dir: &Path) -> Result<Option<String>> {
    let texts = read_license_texts(spec, base_dir)?;
    if texts.is_empty() {
        return Ok(None);
    }
    let default_lang = spec.ui.default_language.as_deref().unwrap_or("default");
    Ok(texts
        .get(default_lang)
        .or_else(|| texts.get("default"))
        .or_else(|| texts.get("en-US"))
        .or_else(|| texts.values().next())
        .cloned())
}

/// All configured license texts keyed by language ("default" = the
/// plain single-file form).
pub fn read_license_texts(
    spec: &InstallerSpec,
    base_dir: &Path,
) -> Result<std::collections::BTreeMap<String, String>> {
    let mut out = std::collections::BTreeMap::new();
    if let Some(license) = &spec.ui.license {
        for (lang, rel) in license.entries() {
            let path = base_dir.join(rel);
            let text = std::fs::read_to_string(&path).map_err(|e| {
                Error::Config(vec![format!(
                    "ui.license '{rel}' cannot be read ({}): {e}",
                    path.display()
                )])
            })?;
            let key = if lang.is_empty() { "default" } else { lang };
            out.insert(key.to_string(), text);
        }
    }
    Ok(out)
}

/// Locale tables shipped with the package: `[ui] locale_files`
/// (explicit JSON files) plus `[ui] languages` resolved from a
/// `locales/` directory next to the config, then the repository
/// `locales/` layout relative to the config's ancestors. Built-in
/// zh-CN/en-US need no file.
pub fn read_locales(
    spec: &InstallerSpec,
    base_dir: &Path,
) -> Result<std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>> {
    let mut out = std::collections::BTreeMap::new();
    let load = |path: &Path,
                out: &mut std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, String>,
    >|
     -> Result<()> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            Error::Config(vec![format!(
                "locale file {} cannot be read: {e}",
                path.display()
            )])
        })?;
        let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
            Error::Config(vec![format!(
                "locale file {} is not valid JSON: {e}",
                path.display()
            )])
        })?;
        let lang = value
            .get("lang")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                Error::Config(vec![format!("locale file {} has no lang", path.display())])
            })?
            .to_string();
        let strings = value
            .get("strings")
            .and_then(|v| v.as_object())
            .ok_or_else(|| {
                Error::Config(vec![format!(
                    "locale file {} has no strings",
                    path.display()
                )])
            })?;
        let table: std::collections::BTreeMap<String, String> = strings
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
            .collect();
        out.insert(lang, table);
        Ok(())
    };
    for file in &spec.ui.locale_files {
        load(&base_dir.join(file), &mut out)?;
    }
    for lang in &spec.ui.languages {
        if lang == "zh-CN" || lang == "en-US" || out.contains_key(lang) {
            continue;
        }
        let candidates = [
            base_dir.join("locales").join(format!("{lang}.json")),
            base_dir.join(format!("{lang}.json")),
        ];
        match candidates.iter().find(|p| p.exists()) {
            Some(path) => load(path, &mut out)?,
            None => {
                return Err(Error::Config(vec![format!(
                    "ui.languages includes '{lang}' but no locales/{lang}.json was found next to the config"
                )]))
            }
        }
    }
    Ok(out)
}

/// PE Machine field in installer spelling, when `bytes` is a PE.
pub fn pe_machine_arch(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return None;
    }
    let pe_offset = u32::from_le_bytes(bytes[0x3c..0x40].try_into().ok()?) as usize;
    if pe_offset + 6 > bytes.len() || &bytes[pe_offset..pe_offset + 4] != b"PE\0\0" {
        return None;
    }
    let machine = u16::from_le_bytes(bytes[pe_offset + 4..pe_offset + 6].try_into().ok()?);
    match machine {
        0x8664 => Some("x64"),
        0xaa64 => Some("arm64"),
        0x14c => Some("x86"),
        _ => None,
    }
}

/// Read and validate one configured icon file (relative to the
/// config directory). Returns the packed file name
/// (`app.ico`/`app.png`) and the raw bytes.
fn read_icon_file(rel: &str, field: &str, base_dir: &Path) -> Result<(String, Vec<u8>)> {
    let path = base_dir.join(rel);
    let data = std::fs::read(&path).map_err(|e| {
        Error::Config(vec![format!(
            "{field} '{rel}' cannot be read ({}): {e}",
            path.display()
        )])
    })?;
    if data.len() > 2 * 1024 * 1024 {
        return Err(Error::Config(vec![format!(
            "{field} '{rel}' is {} bytes; icons are capped at 2 MiB",
            data.len()
        )]));
    }
    let lower = rel.to_lowercase();
    if lower.ends_with(".ico") {
        crate::pe_icon::parse_ico(&data)?;
        // Frames must decode: badge synthesis and the display
        // image are built from them at pack time.
        crate::icon::decode_ico(&data)?;
        Ok(("app.ico".to_string(), data))
    } else if lower.ends_with(".png") {
        if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(Error::Config(vec![format!(
                "{field} '{rel}' does not start with a PNG signature"
            )]));
        }
        crate::icon::decode_png(&data)?;
        Ok(("app.png".to_string(), data))
    } else {
        Err(Error::Config(vec![format!(
            "{field} '{rel}' must be a .ico or .png file"
        )]))
    }
}

/// Read the `[app] icon` file; `Ok(None)` when not configured.
pub fn read_app_icon(spec: &InstallerSpec, base_dir: &Path) -> Result<Option<(String, Vec<u8>)>> {
    match spec.app_icon_path() {
        None => Ok(None),
        Some(rel) => Ok(Some(read_icon_file(rel, "app.icon", base_dir)?)),
    }
}

/// Build a complete setup package: stub bytes with payload appended.
pub fn build_package(
    spec: &InstallerSpec,
    base_dir: &Path,
    stub_bytes: &[u8],
    zstd_level: i32,
) -> Result<Vec<u8>> {
    build_package_with_frontend(spec, base_dir, stub_bytes, zstd_level, None)
}

/// Like [`build_package`], optionally packing a WinUI front end from a
/// publish directory into the manifest `frontend` section.
pub fn build_package_with_frontend(
    spec: &InstallerSpec,
    base_dir: &Path,
    stub_bytes: &[u8],
    zstd_level: i32,
    frontend: Option<&FrontendSource>,
) -> Result<Vec<u8>> {
    spec.validate()?;
    let collected = collect_files(spec, base_dir)?;
    spec.validate_collected(
        &collected
            .iter()
            .map(|(_, dest, _)| dest.clone())
            .collect::<Vec<_>>(),
    )?;
    // The stub PE architecture must match the declared payload arch.
    if spec.app.arch != crate::config::AppArch::Any {
        if let Some(stub_arch) = pe_machine_arch(stub_bytes) {
            if stub_arch != spec.app.arch.as_str() {
                return Err(Error::Config(vec![format!(
                    "app.arch is {} but the stub is a {stub_arch} PE",
                    spec.app.arch.as_str()
                )]));
            }
        }
    }
    if let Some(source) = frontend {
        if let Some(stub_arch) = pe_machine_arch(stub_bytes) {
            let exe_path = source.dir.join(&source.exe);
            if let Ok(exe_bytes) = std::fs::read(&exe_path) {
                if let Some(ui_arch) = pe_machine_arch(&exe_bytes) {
                    if ui_arch != stub_arch {
                        return Err(Error::Config(vec![format!(
                            "front-end exe is {ui_arch} but the stub is {stub_arch}"
                        )]));
                    }
                }
            }
        }
    }
    let license_text = read_license_text(spec, base_dir)?;
    let license_texts = read_license_texts(spec, base_dir)?;
    let locales = read_locales(spec, base_dir)?;
    let app_icon = read_app_icon(spec, base_dir)?;
    let installer_custom = match &spec.app.installer_icon {
        None => None,
        Some(rel) => Some(read_icon_file(rel, "app.installer_icon", base_dir)?),
    };
    let uninstaller_custom = match &spec.app.uninstaller_icon {
        None => None,
        Some(rel) => Some(read_icon_file(rel, "app.uninstaller_icon", base_dir)?),
    };
    // Setup/uninstaller file icons: custom icons as-is, otherwise
    // synthesized from the software icon with a corner badge
    // (download arrow / close cross). The wizard header keeps the
    // software icon unchanged. Both synthesized/custom icons are
    // re-framed at standard sizes and padded to identical frame
    // lengths, so the installer and uninstaller stubs have the
    // same byte length and share one payload; the uninstaller
    // stub travels as a payload blob and install assembles
    // uninstall.exe from it plus the payload tail. This needs a
    // real PE stub and fails loudly otherwise (see pe_icon).
    let synthesize = |custom: &Option<(String, Vec<u8>)>,
                      badge: crate::icon::IconBadge|
     -> Result<Option<Vec<u8>>> {
        match custom {
            Some((name, data)) => Ok(Some(crate::icon::synthesize_ico(
                data,
                name.ends_with(".png"),
                None,
            )?)),
            None => match &app_icon {
                Some((name, data)) => Ok(Some(crate::icon::synthesize_ico(
                    data,
                    name.ends_with(".png"),
                    Some(badge),
                )?)),
                None => Ok(None),
            },
        }
    };
    let installer_ico = synthesize(&installer_custom, crate::icon::IconBadge::Install)?;
    let uninstaller_ico = synthesize(&uninstaller_custom, crate::icon::IconBadge::Uninstall)?;
    let (installer_ico, uninstaller_ico) = match (installer_ico, uninstaller_ico) {
        (Some(a), Some(b)) => {
            let (a, b) = crate::icon::equalize_ico_pair(&a, &b)?;
            (Some(a), Some(b))
        }
        pair => pair,
    };
    let stub_owned;
    let stub_bytes = match &installer_ico {
        Some(ico) => {
            stub_owned = crate::pe_icon::replace_pe_icon(stub_bytes, ico)?;
            &stub_owned
        }
        None => stub_bytes,
    };
    let uninstaller_stub_bytes: Option<Vec<u8>> = match &uninstaller_ico {
        Some(ico) => {
            let mut bytes = crate::pe_icon::replace_pe_icon(stub_bytes, ico)?;
            // Same length as the setup stub so payload offsets in
            // the manifest stay valid for the assembled
            // uninstall.exe; zero padding sits between the PE and
            // the payload, which the footer search tolerates.
            if bytes.len() < stub_bytes.len() {
                bytes.resize(stub_bytes.len(), 0);
            }
            Some(bytes)
        }
        None => None,
    };
    let payload_offset = stub_bytes.len() as u64;
    let mut out = Vec::with_capacity(stub_bytes.len() + 64 * 1024);
    out.extend_from_slice(stub_bytes);

    let mut files = Vec::new();
    let mut offset: u64 = 0;
    for (disk, dest, component) in collected {
        let data = std::fs::read(&disk)?;
        let compressed = zstd::encode_all(&data[..], zstd_level)
            .map_err(|e| Error::Payload(format!("zstd compress {}: {e}", disk.display())))?;
        files.push(ManifestFile {
            path: dest,
            size: data.len() as u64,
            sha256: sha256_hex(&data),
            offset,
            compressed_size: compressed.len() as u64,
            component,
        });
        offset += compressed.len() as u64;
        out.extend_from_slice(&compressed);
    }

    // Welcome/display icon: the software icon as uploaded, or the
    // custom installer icon when no software icon was given.
    let display_icon = app_icon.as_ref().or(installer_custom.as_ref());
    let icon = match display_icon {
        None => None,
        Some((name, data)) => {
            let compressed = zstd::encode_all(&data[..], zstd_level)
                .map_err(|e| Error::Payload(format!("zstd compress icon: {e}")))?;
            let file = ManifestFile {
                path: name.clone(),
                size: data.len() as u64,
                sha256: sha256_hex(data),
                offset,
                compressed_size: compressed.len() as u64,
                component: None,
            };
            offset += compressed.len() as u64;
            out.extend_from_slice(&compressed);
            Some(ManifestIcon { file })
        }
    };

    let uninstaller_stub = match &uninstaller_stub_bytes {
        None => None,
        Some(data) => {
            let compressed = zstd::encode_all(&data[..], zstd_level)
                .map_err(|e| Error::Payload(format!("zstd compress uninstaller stub: {e}")))?;
            let file = ManifestFile {
                path: "uninstaller-stub.exe".to_string(),
                size: data.len() as u64,
                sha256: sha256_hex(data),
                offset,
                compressed_size: compressed.len() as u64,
                component: None,
            };
            offset += compressed.len() as u64;
            out.extend_from_slice(&compressed);
            Some(file)
        }
    };

    let frontend = match frontend {
        None => None,
        Some(source) => {
            let mut ui_files = Vec::new();
            for (disk, rel) in collect_frontend_files(source)? {
                let data = std::fs::read(&disk)?;
                let compressed = zstd::encode_all(&data[..], zstd_level).map_err(|e| {
                    Error::Payload(format!("zstd compress {}: {e}", disk.display()))
                })?;
                ui_files.push(ManifestFile {
                    path: rel,
                    size: data.len() as u64,
                    sha256: sha256_hex(&data),
                    offset,
                    compressed_size: compressed.len() as u64,
                    component: None,
                });
                offset += compressed.len() as u64;
                out.extend_from_slice(&compressed);
            }
            Some(ManifestFrontend {
                exe: normalize_rel(&source.exe),
                runtime_version: source.runtime_version.clone(),
                files: ui_files,
            })
        }
    };

    // Pack-time-only settings never enter the package: the
    // [signing] section names certificate material locations.
    let mut manifest_spec = spec.clone();
    manifest_spec.signing = None;
    manifest_spec.winget = None;
    let manifest = Manifest {
        format_version: FORMAT_VERSION,
        spec: manifest_spec,
        payload_offset,
        files,
        frontend,
        license_text,
        icon,
        uninstaller_stub,
        license_texts,
        locales,
    };
    let manifest_json = serde_json::to_vec(&manifest)
        .map_err(|e| Error::Payload(format!("manifest serialize: {e}")))?;
    let manifest_offset = out.len() as u64;
    out.extend_from_slice(&manifest_json);

    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&manifest_offset.to_le_bytes());
    out.extend_from_slice(&(manifest_json.len() as u64).to_le_bytes());
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    Ok(out)
}

/// An opened package file (usually the running setup executable itself).
pub struct Package {
    pub manifest: Manifest,
    /// Authenticode certificate table `(offset, size)` when the
    /// package is signed; the footer then sits before it instead
    /// of at the file end.
    pub authenticode: Option<(u64, u64)>,
    file: File,
}

/// Locate the 32-byte footer. Unsigned: at the file end. Signed:
/// immediately before the certificate table, allowing the up-to-7
/// alignment padding bytes signtool inserts, so a short backward
/// scan from the table start. A candidate only counts when its
/// manifest bounds end exactly at the footer position.
fn find_footer(
    file: &mut File,
    total: u64,
    authenticode: Option<(u64, u64)>,
) -> Result<(u64, [u8; 32])> {
    let mut candidates: Vec<u64> = Vec::new();
    if let Some((cert_offset, _)) = authenticode {
        if cert_offset >= FOOTER_LEN {
            let earliest = cert_offset.saturating_sub(FOOTER_LEN + 64);
            let mut pos = cert_offset - FOOTER_LEN;
            loop {
                candidates.push(pos);
                if pos <= earliest {
                    break;
                }
                pos -= 1;
            }
        }
    }
    candidates.push(total - FOOTER_LEN);
    for pos in candidates {
        let mut footer = [0u8; 32];
        file.seek(SeekFrom::Start(pos))?;
        if file.read_exact(&mut footer).is_err() {
            continue;
        }
        if &footer[0..8] != MAGIC {
            continue;
        }
        let manifest_offset = u64::from_le_bytes(footer[8..16].try_into().unwrap());
        let manifest_len = u64::from_le_bytes(footer[16..24].try_into().unwrap());
        if manifest_offset.checked_add(manifest_len) == Some(pos) {
            return Ok((pos, footer));
        }
    }
    Err(Error::Payload(
        "no DropKit payload found (bad footer magic); this stub was not packaged".into(),
    ))
}

impl Package {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)
            .map_err(|e| Error::Payload(format!("cannot open package {}: {e}", path.display())))?;
        let total = file.metadata()?.len();
        if total < FOOTER_LEN {
            return Err(Error::Payload(
                "file too small to contain a DropKit payload".into(),
            ));
        }
        // A signed package carries its Authenticode certificate
        // table after the footer (signtool appends it, padding to
        // an 8-byte boundary first), so the footer is located
        // relative to the PE security directory when present and
        // at the file end otherwise.
        let header_len = total.min(64 * 1024) as usize;
        let mut header = vec![0u8; header_len];
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut header)?;
        let authenticode = crate::signing::authenticode_table(&header, total);
        let (footer_pos, footer) = find_footer(&mut file, total, authenticode)?;
        let manifest_offset = u64::from_le_bytes(footer[8..16].try_into().unwrap());
        let manifest_len = u64::from_le_bytes(footer[16..24].try_into().unwrap());
        let format_version = u32::from_le_bytes(footer[24..28].try_into().unwrap());
        if format_version != FORMAT_VERSION {
            return Err(Error::Payload(format!(
                "unsupported package format version {format_version} (this installer understands {FORMAT_VERSION})"
            )));
        }
        let manifest_end = manifest_offset
            .checked_add(manifest_len)
            .ok_or_else(|| Error::Payload("manifest bounds overflow".into()))?;
        if manifest_end != footer_pos {
            return Err(Error::Payload(
                "manifest does not end where the footer starts".into(),
            ));
        }
        file.seek(SeekFrom::Start(manifest_offset))?;
        let mut buf = vec![0u8; manifest_len as usize];
        file.read_exact(&mut buf)?;
        let manifest: Manifest = serde_json::from_slice(&buf)
            .map_err(|e| Error::Payload(format!("manifest parse error: {e}")))?;
        if manifest.payload_offset > manifest_offset {
            return Err(Error::Payload("payload offset out of bounds".into()));
        }
        manifest.spec.validate()?;
        if let Some(icon) = &manifest.icon {
            if icon.file.path != "app.ico" && icon.file.path != "app.png" {
                return Err(Error::Payload(format!(
                    "manifest icon path '{}' is not app.ico/app.png",
                    icon.file.path
                )));
            }
        }
        if let Some(frontend) = &manifest.frontend {
            // A tampered manifest must not be able to make the coordinator
            // extract front-end files outside the temp UI directory.
            if !crate::config::is_safe_relative(&frontend.exe)
                || !frontend.files.iter().any(|f| f.path == frontend.exe)
            {
                return Err(Error::Payload(format!(
                    "manifest frontend.exe '{}' is not one of the packed front-end files",
                    frontend.exe
                )));
            }
            let mut seen = std::collections::HashSet::new();
            for f in &frontend.files {
                if !crate::config::is_safe_relative(&f.path) || !seen.insert(f.path.to_lowercase())
                {
                    return Err(Error::Payload(format!(
                        "manifest frontend file '{}' is unsafe or duplicated",
                        f.path
                    )));
                }
            }
        }
        Ok(Package {
            manifest,
            authenticode,
            file,
        })
    }

    /// Read, decompress and hash-verify one payload file.
    pub fn read_file(&mut self, entry: &ManifestFile) -> Result<Vec<u8>> {
        let start = self
            .manifest
            .payload_offset
            .checked_add(entry.offset)
            .ok_or_else(|| Error::Payload("file offset overflow".into()))?;
        self.file.seek(SeekFrom::Start(start))?;
        let mut compressed = vec![0u8; entry.compressed_size as usize];
        self.file
            .read_exact(&mut compressed)
            .map_err(|e| Error::Payload(format!("cannot read payload for {}: {e}", entry.path)))?;
        let data = zstd::decode_all(&compressed[..])
            .map_err(|e| Error::Payload(format!("zstd decompress {}: {e}", entry.path)))?;
        if data.len() as u64 != entry.size {
            return Err(Error::Payload(format!(
                "{} size mismatch: manifest {}, actual {}",
                entry.path,
                entry.size,
                data.len()
            )));
        }
        let actual = sha256_hex(&data);
        if actual != entry.sha256 {
            return Err(Error::Payload(format!(
                "{} sha256 mismatch: manifest {}, actual {}",
                entry.path, entry.sha256, actual
            )));
        }
        Ok(data)
    }

    /// Extract the packed application icon into `dest_dir`
    /// (created if needed), hash-verified. Returns the icon file
    /// path, or `None` when the package carries no icon. The
    /// coordinator hands this to the front ends as the window icon.
    pub fn extract_icon(&mut self, dest_dir: &Path) -> Result<Option<PathBuf>> {
        let Some(icon) = self.manifest.icon.clone() else {
            return Ok(None);
        };
        let data = self.read_file(&icon.file)?;
        std::fs::create_dir_all(dest_dir)?;
        let target = dest_dir.join(&icon.file.path);
        std::fs::write(&target, &data)?;
        Ok(Some(target))
    }

    /// Extract a high-resolution display PNG of the application
    /// icon (largest frame, no badge) into `dest_dir` as
    /// `app-display.png`, for the wizard header. Rendering the
    /// `.ico` directly let decoders pick a small frame and scale
    /// it up, which is what made the welcome icon blurry.
    pub fn extract_display_icon(&mut self, dest_dir: &Path) -> Result<Option<PathBuf>> {
        let Some(icon) = self.manifest.icon.clone() else {
            return Ok(None);
        };
        let data = self.read_file(&icon.file)?;
        let png = crate::icon::display_png(&data, !icon.is_ico())?;
        std::fs::create_dir_all(dest_dir)?;
        let target = dest_dir.join("app-display.png");
        std::fs::write(&target, &png)?;
        Ok(Some(target))
    }

    /// The payload tail of the running setup file (payload +
    /// manifest + footer, certificate table excluded), for
    /// assembling uninstall.exe from the uninstaller stub variant
    /// plus this tail. Offsets stay valid because both stubs have
    /// the same byte length.
    pub fn payload_tail(&self, self_exe: &Path) -> Result<Vec<u8>> {
        let mut file = File::open(self_exe)?;
        let total = file.metadata()?.len();
        let header_len = total.min(64 * 1024) as usize;
        let mut header = vec![0u8; header_len];
        file.read_exact(&mut header)?;
        let authenticode = crate::signing::authenticode_table(&header, total);
        let (footer_pos, _) = find_footer(&mut file, total, authenticode)?;
        let start = self.manifest.payload_offset;
        let end = footer_pos + FOOTER_LEN;
        if end <= start || end > total {
            return Err(Error::Payload("payload tail bounds are invalid".into()));
        }
        file.seek(SeekFrom::Start(start))?;
        let mut tail = vec![0u8; (end - start) as usize];
        file.read_exact(&mut tail)?;
        Ok(tail)
    }

    /// Extract the packed front end into `dest_dir` (created if needed),
    /// verifying each file's sha256 via [`Package::read_file`]. Returns
    /// the front-end executable path. The coordinator extracts into a
    /// fresh `%TEMP%\DropKit\<random>\ui` directory per run.
    pub fn extract_frontend(&mut self, dest_dir: &Path) -> Result<PathBuf> {
        let frontend = self
            .manifest
            .frontend
            .clone()
            .ok_or_else(|| Error::Payload("package carries no front end to extract".into()))?;
        std::fs::create_dir_all(dest_dir)?;
        for entry in &frontend.files {
            if !crate::config::is_safe_relative(&entry.path) {
                return Err(Error::Payload(format!(
                    "front-end path '{}' is not a safe relative path",
                    entry.path
                )));
            }
            let data = self.read_file(entry)?; // hash-verified
            let target = dest_dir.join(entry.path.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, &data)?;
        }
        Ok(dest_dir.join(frontend.exe.replace('/', std::path::MAIN_SEPARATOR_STR)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InstallerSpec;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dropkit-test-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn build_and_read_roundtrip() {
        let dir = temp_dir("roundtrip");
        std::fs::create_dir_all(dir.join("app/sub")).unwrap();
        std::fs::write(dir.join("app/hello.txt"), b"hello world").unwrap();
        std::fs::write(dir.join("app/sub/data.bin"), vec![7u8; 5000]).unwrap();
        let spec = InstallerSpec::from_toml(
            r#"
[app]
name = "Hello"
version = "1.0.0"
publisher = "wzyzy0v0"
id = "hello-app"
[[files]]
source = "app"
"#,
        )
        .unwrap();
        let stub = b"FAKE-STUB-EXE-BYTES";
        let package = build_package(&spec, &dir, stub, 3).unwrap();
        let pkg_path = dir.join("setup.exe");
        std::fs::File::create(&pkg_path)
            .unwrap()
            .write_all(&package)
            .unwrap();

        let mut opened = Package::open(&pkg_path).unwrap();
        assert_eq!(opened.manifest.files.len(), 2);
        assert_eq!(opened.manifest.payload_offset, stub.len() as u64);
        let hello = opened
            .manifest
            .files
            .iter()
            .find(|f| f.path == "hello.txt")
            .unwrap()
            .clone();
        assert_eq!(opened.read_file(&hello).unwrap(), b"hello world");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn hello_spec(extra: &str) -> InstallerSpec {
        InstallerSpec::from_toml(&format!(
            r#"
[app]
name = "Hello"
version = "1.0.0"
id = "hello-app"
[[files]]
source = "a.txt"
{extra}
"#
        ))
        .unwrap()
    }

    #[test]
    fn frontend_roundtrip_and_extract() {
        let dir = temp_dir("frontend");
        std::fs::write(dir.join("a.txt"), b"app").unwrap();
        std::fs::create_dir_all(dir.join("ui/sub")).unwrap();
        std::fs::write(dir.join("ui/DropKit.UI.exe"), b"fake-ui-exe").unwrap();
        std::fs::write(dir.join("ui/sub/app.dll"), vec![3u8; 2000]).unwrap();
        std::fs::write(dir.join("license.txt"), "MIT-ish license text").unwrap();
        let spec = hello_spec("[ui]\nmode = \"auto\"\nlicense = \"license.txt\"\n");
        let source = FrontendSource {
            dir: dir.join("ui"),
            exe: "DropKit.UI.exe".into(),
            runtime_version: "2.7".into(),
        };
        let package = build_package_with_frontend(&spec, &dir, b"STUB", 3, Some(&source)).unwrap();
        let pkg_path = dir.join("setup.exe");
        std::fs::write(&pkg_path, &package).unwrap();

        let mut opened = Package::open(&pkg_path).unwrap();
        let frontend = opened.manifest.frontend.clone().unwrap();
        assert_eq!(frontend.exe, "DropKit.UI.exe");
        assert_eq!(frontend.files.len(), 2);
        assert!(frontend.compressed_size() > 0);
        assert_eq!(
            opened.manifest.license_text.as_deref(),
            Some("MIT-ish license text")
        );
        let exe = opened.extract_frontend(&dir.join("extracted")).unwrap();
        assert_eq!(exe, dir.join("extracted").join("DropKit.UI.exe"));
        assert_eq!(std::fs::read(&exe).unwrap(), b"fake-ui-exe");
        assert_eq!(
            std::fs::read(dir.join("extracted/sub/app.dll")).unwrap(),
            vec![3u8; 2000]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frontend_missing_exe_and_missing_license_fail_at_pack_time() {
        let dir = temp_dir("frontend-bad");
        std::fs::write(dir.join("a.txt"), b"app").unwrap();
        std::fs::create_dir_all(dir.join("ui")).unwrap();
        std::fs::write(dir.join("ui/other.exe"), b"x").unwrap();
        let spec = hello_spec("");
        let source = FrontendSource {
            dir: dir.join("ui"),
            exe: "DropKit.UI.exe".into(),
            runtime_version: "2.7".into(),
        };
        assert!(build_package_with_frontend(&spec, &dir, b"STUB", 3, Some(&source)).is_err());
        let spec = hello_spec("[ui]\nlicense = \"nope.txt\"\n");
        assert!(build_package(&spec, &dir, b"STUB", 3).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_manifest_without_frontend_or_ui_still_parses() {
        // Phase 1 manifest shape: no frontend, no license_text, and the
        // embedded spec has no [ui] section.
        let json = serde_json::json!({
            "format_version": 1,
            "spec": {
                "app": {"name": "Hello", "version": "1.0.0", "publisher": "",
                        "id": "hello-app", "install_dir": null, "main_exe": null},
                "files": [{"source": "a.txt", "dest": null, "component": null}],
                "components": [], "shortcuts": [], "associations": [],
                "protocols": [], "autostart": null, "dependencies": [],
                "strings": {}
            },
            "payload_offset": 4,
            "files": []
        });
        let manifest: Manifest = serde_json::from_value(json).unwrap();
        assert!(manifest.frontend.is_none());
        assert!(manifest.license_text.is_none());
        assert_eq!(manifest.spec.ui.mode, crate::config::UiMode::Auto);
        // And a package built without a front end omits the keys entirely.
        let dir = temp_dir("no-frontend");
        std::fs::write(dir.join("a.txt"), b"app").unwrap();
        let package = build_package(&hello_spec(""), &dir, b"STUB", 3).unwrap();
        let text = String::from_utf8_lossy(&package);
        assert!(
            !text.contains("\"frontend\""),
            "frontend key must be omitted"
        );
        assert!(!text.contains("\"license_text\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unpackaged_stub() {
        let dir = temp_dir("badmagic");
        let path = dir.join("stub.exe");
        std::fs::write(&path, vec![0u8; 128]).unwrap();
        match Package::open(&path) {
            Err(Error::Payload(_)) => {}
            Err(e) => panic!("wrong error: {e}"),
            Ok(_) => panic!("should have rejected"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signed_package_footer_before_certificate_table() {
        // Minimal PE32+ stub, packaged, then "signed": alignment
        // padding + a fake certificate table appended and the PE
        // security directory pointed at it, as signtool leaves it.
        let dir = temp_dir("signed");
        std::fs::write(dir.join("a.txt"), b"signed hello").unwrap();
        let mut stub = vec![0u8; 0x400];
        stub[0..2].copy_from_slice(b"MZ");
        stub[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        stub[0x80..0x84].copy_from_slice(b"PE\0\0");
        let optional = 0x80 + 4 + 20;
        stub[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        let spec = hello_spec("");
        let mut package = build_package(&spec, &dir, &stub, 3).unwrap();
        // Pad to an 8-byte boundary, append the certificate table.
        while !package.len().is_multiple_of(8) {
            package.push(0);
        }
        let cert_offset = package.len() as u32;
        let cert = vec![0xABu8; 512];
        package.extend_from_slice(&cert);
        let security = optional + 112 + 4 * 8;
        package[security..security + 4].copy_from_slice(&cert_offset.to_le_bytes());
        package[security + 4..security + 8].copy_from_slice(&(cert.len() as u32).to_le_bytes());
        let pkg_path = dir.join("setup.exe");
        std::fs::write(&pkg_path, &package).unwrap();
        let mut opened = Package::open(&pkg_path).unwrap();
        assert_eq!(
            opened.authenticode,
            Some((cert_offset as u64, cert.len() as u64))
        );
        let entry = opened.manifest.files[0].clone();
        assert_eq!(opened.read_file(&entry).unwrap(), b"signed hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_tampered_payload() {
        let dir = temp_dir("tamper");
        std::fs::write(dir.join("a.txt"), b"original content here").unwrap();
        let spec = InstallerSpec::from_toml(
            r#"
[app]
name = "Hello"
version = "1.0.0"
id = "hello-app"
[[files]]
source = "a.txt"
"#,
        )
        .unwrap();
        let mut package = build_package(&spec, &dir, b"STUB", 3).unwrap();
        // Flip a byte inside the compressed blob.
        package[10] ^= 0xFF;
        let pkg_path = dir.join("setup.exe");
        std::fs::write(&pkg_path, &package).unwrap();
        let mut opened = Package::open(&pkg_path).unwrap();
        let entry = opened.manifest.files[0].clone();
        assert!(opened.read_file(&entry).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
