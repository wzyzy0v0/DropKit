//! Installer configuration schema.
//!
//! The same `InstallerSpec` is used three ways:
//! - parsed from a TOML file by the packaging CLI,
//! - embedded in the package manifest,
//! - constructed in code by applications that embed the engine crate.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstallerSpec {
    /// Config schema version. Absent means 1 (Phase 1 configs/packages).
    /// A config newer than this engine understands is rejected outright
    /// instead of being half-parsed.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub app: App,
    #[serde(default)]
    pub files: Vec<FileEntry>,
    #[serde(default)]
    pub components: Vec<ComponentDef>,
    #[serde(default)]
    pub shortcuts: Vec<Shortcut>,
    #[serde(default)]
    pub associations: Vec<Association>,
    #[serde(default)]
    pub protocols: Vec<Protocol>,
    #[serde(default)]
    pub autostart: Option<Autostart>,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
    /// Wizard behaviour (Phase 2). Absent in Phase 1 configs/packages,
    /// which therefore keep the `auto` default.
    #[serde(default)]
    pub ui: UiConfig,
    /// Localized UI strings: language tag -> key -> text. Keys are fixed
    /// by docs/前端协议.md; missing keys fall back to built-in text.
    #[serde(default)]
    pub strings: BTreeMap<String, BTreeMap<String, String>>,
    /// `[update]` incremental-update feed.
    #[serde(default)]
    pub update: Option<UpdateConfig>,
    /// `[signing]` pack-time Authenticode signing. Used by the
    /// packaging CLI only; stripped from the package manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing: Option<SigningConfig>,
    /// `[extensions]` free-form namespace for future/third-party fields:
    /// anything under it is accepted and carried into the manifest
    /// verbatim. Elsewhere, unknown keys in a TOML config are errors
    /// (typo protection, see `check_unknown_config_keys`), while
    /// unknown fields in a package manifest are ignored so a 1.0 stub
    /// can install packages built by newer 1.x tools (format freeze,
    /// docs/兼容承诺.md).
    /// `[[environment]]` environment-variable integration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<EnvironmentEntry>,
    /// `[[services]]` Windows service integration (machine scope).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ServiceEntry>,
    /// `[[firewall_rules]]` Windows Firewall integration (machine).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub firewall_rules: Vec<FirewallRule>,
    /// `[[hooks]]` restricted declarative hooks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookEntry>,
    /// `[winget]` pack-time manifest metadata; stripped from packages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winget: Option<WingetConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

/// Install-scope policy declared by the package (`[app] scope`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ScopePolicy {
    #[default]
    Machine,
    User,
    Both,
}

/// The scope one run actually installs to, resolved before any write.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, Hash)]
#[serde(rename_all = "lowercase")]
pub enum InstallScope {
    #[default]
    Machine,
    User,
}

impl InstallScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            InstallScope::Machine => "machine",
            InstallScope::User => "user",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "machine" => Some(InstallScope::Machine),
            "user" => Some(InstallScope::User),
            _ => None,
        }
    }
    pub fn hive(&self) -> &'static str {
        match self {
            InstallScope::Machine => "HKLM",
            InstallScope::User => "HKCU",
        }
    }
}

/// Payload architecture declaration (`[app] arch`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AppArch {
    #[default]
    X64,
    Arm64,
    Any,
}

impl AppArch {
    pub fn as_str(&self) -> &'static str {
        match self {
            AppArch::X64 => "x64",
            AppArch::Arm64 => "arm64",
            AppArch::Any => "any",
        }
    }
}

/// Publisher text that may be one string for every language or an
/// inline table keyed by BCP 47 tag:
/// `title = { "zh-CN" = "...", "en-US" = "..." }`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum LocalizedText {
    Text(String),
    Map(BTreeMap<String, String>),
}

impl Default for LocalizedText {
    fn default() -> Self {
        LocalizedText::Text(String::new())
    }
}
impl From<&str> for LocalizedText {
    fn from(v: &str) -> Self {
        LocalizedText::Text(v.to_string())
    }
}
impl From<String> for LocalizedText {
    fn from(v: String) -> Self {
        LocalizedText::Text(v)
    }
}
impl LocalizedText {
    pub fn is_empty(&self) -> bool {
        match self {
            LocalizedText::Text(v) => v.is_empty(),
            LocalizedText::Map(m) => m.values().all(|v| v.is_empty()),
        }
    }
    /// Language-neutral text: the plain string, or en-US / first entry.
    pub fn default_text(&self) -> &str {
        match self {
            LocalizedText::Text(v) => v,
            LocalizedText::Map(m) => m
                .get("en-US")
                .or_else(|| m.values().next())
                .map(|v| v.as_str())
                .unwrap_or(""),
        }
    }
    pub fn resolve(&self, lang: &str) -> &str {
        match self {
            LocalizedText::Text(v) => v,
            LocalizedText::Map(m) => {
                if let Some(v) = m.get(lang) {
                    return v;
                }
                let primary = lang.split('-').next().unwrap_or(lang);
                if let Some((_, v)) = m.iter().find(|(k, _)| k.split('-').next() == Some(primary)) {
                    return v;
                }
                self.default_text()
            }
        }
    }
    pub fn entries(&self) -> Vec<(&str, &str)> {
        match self {
            LocalizedText::Text(v) => vec![("", v.as_str())],
            LocalizedText::Map(m) => m.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect(),
        }
    }
}
impl std::fmt::Display for LocalizedText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.default_text())
    }
}

/// Highest config `schema_version` this engine understands.
pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;

fn default_schema_version() -> u32 {
    1
}

/// `[update]` section: incremental updates from a JSON feed
/// (see engine::update). The installed setup checks/applies updates
/// with `/check-update` and `/update`; `/feed=` overrides the source.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateConfig {
    /// Master switch. `false` disables update checks entirely.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Feed manifest location: an `https://` URL, a `file://` URL or
    /// a local path (local sources exist for testing/offline media;
    /// plain `http://` is rejected).
    #[serde(default)]
    pub feed_url: Option<String>,
    /// Release channel, e.g. "stable" (default) or "beta".
    #[serde(default)]
    pub channel: Option<String>,
    /// Require an Ed25519-signed feed. Default: true when any public
    /// key is configured, false otherwise (legacy behaviour).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_signature: Option<bool>,
    /// Main Ed25519 trust anchor, 64 lowercase hex chars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    /// Additional trust anchors (key rotation / per-channel keys).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<UpdateKey>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateKey {
    pub public_key: String,
    /// Channels this key may sign; empty means every channel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
}

impl UpdateConfig {
    pub fn channel(&self) -> &str {
        self.channel.as_deref().unwrap_or("stable")
    }
    pub fn trust_keys(&self) -> Vec<UpdateKey> {
        let mut keys = Vec::new();
        if let Some(public_key) = &self.public_key {
            keys.push(UpdateKey {
                public_key: public_key.clone(),
                channels: Vec::new(),
            });
        }
        keys.extend(self.keys.iter().cloned());
        keys
    }
    pub fn signature_required(&self) -> bool {
        self.require_signature
            .unwrap_or_else(|| !self.trust_keys().is_empty())
    }
}

/// `[signing]` section: pack-time Authenticode signing via an
/// external signtool. No certificate is bundled and nothing is
/// signed unless a certificate is configured here, on the pack CLI
/// or through the environment (see docs/包格式.md). The section is
/// stripped from the package manifest at build time.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SigningConfig {
    /// Sign after packaging. Defaults to true when a certificate
    /// (thumbprint or file) is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Path to signtool.exe. Default: `signtool.exe` on PATH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signtool: Option<String>,
    /// SHA-1 thumbprint of a code-signing certificate in the
    /// current user's certificate store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_thumbprint: Option<String>,
    /// Path to a `.pfx` certificate file (relative to the config
    /// file). Its password comes from the `DROPKIT_CERT_PASSWORD`
    /// environment variable, never from the config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_file: Option<String>,
    /// RFC 3161 timestamp server URL (`https://`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_url: Option<String>,
}

/// Default minimum time the GUI progress page stays up (ms). Small
/// packages install in well under a second; without this the progress
/// page flashes past unread. Presentation only: the engine and the
/// silent path never wait, and a real install longer than this adds
/// no extra delay. `0` in config disables it.
pub const DEFAULT_MIN_PROGRESS_MS: u32 = 3500;

pub fn default_min_progress_ms() -> u32 {
    DEFAULT_MIN_PROGRESS_MS
}

/// `[ui]` section: which front end a double-clicked setup shows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UiConfig {
    #[serde(default)]
    pub mode: UiMode,
    /// License text file, relative to the config file directory. Read at
    /// pack time into the manifest (`license_text`) for the wizard's
    /// license page; the path itself is not needed at install time.
    /// License file path, or a per-language table of paths.
    #[serde(default)]
    pub license: Option<LocalizedText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_language: Option<String>,
    /// Languages shipped with the package (from `locales/` or
    /// `locale_files`); zh-CN/en-US are always built in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locale_files: Vec<String>,
    /// Minimum progress-page display time in the GUI front ends
    /// (smooth percent sweep + delayed done page). Default
    /// [`DEFAULT_MIN_PROGRESS_MS`]; `0` disables. Capped at 30000 by
    /// validation so a typo cannot wedge the wizard.
    #[serde(default = "default_min_progress_ms")]
    pub min_progress_ms: u32,
    /// Custom wizard pages (`[[ui.pages]]`), shown after the
    /// components page in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<CustomPageDef>,
}

/// One `[[ui.pages]]` custom wizard page. `kind` decides the
/// control: `info` (text only), `text` (single-line input),
/// `checkbox` (multi-select options) or `radio` (single-select
/// options). Answers travel back in `install.options.answers`
/// keyed by page `id`: a string for text/radio, a list of option
/// ids for checkbox. An option may name a `component`; selecting
/// it selects that component, leaving every option linked to a
/// component unselected deselects it (required components stay).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CustomPageDef {
    pub id: String,
    #[serde(default)]
    pub kind: CustomPageKind,
    #[serde(default)]
    pub title: LocalizedText,
    #[serde(default)]
    pub body: LocalizedText,
    /// Text pages must be non-empty; radio pages must have a
    /// selection. Checkbox/info pages ignore it.
    #[serde(default)]
    pub required: bool,
    /// Text input placeholder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<LocalizedText>,
    /// Text default value, or the default radio option id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<CustomPageOption>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum CustomPageKind {
    #[default]
    Info,
    Text,
    Checkbox,
    Radio,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CustomPageOption {
    pub id: String,
    #[serde(default)]
    pub label: LocalizedText,
    #[serde(default)]
    pub description: LocalizedText,
    /// Initially selected (checkbox; for radio at most one).
    #[serde(default)]
    pub default: bool,
    /// Component this option controls, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
}

/// A custom-page answer: text/radio pages answer a string,
/// checkbox pages answer the selected option ids.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum AnswerValue {
    Text(String),
    Choices(Vec<String>),
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            mode: UiMode::default(),
            license: None,
            default_language: None,
            languages: Vec::new(),
            locale_files: Vec::new(),
            min_progress_ms: DEFAULT_MIN_PROGRESS_MS,
            pages: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum UiMode {
    /// WinUI front end when the package carries one and the Windows App
    /// Runtime is present; native fallback wizard otherwise.
    #[default]
    Auto,
    /// Always the native fallback wizard, even if a front end is packed.
    Fallback,
    /// No wizard: double-click behaves like a console install.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct App {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub publisher: String,
    /// Stable slug used for the uninstall registry key and state identity.
    pub id: String,
    /// May contain `{ProgramFiles}`. Default: `{ProgramFiles}\<name>`.
    #[serde(default)]
    pub install_dir: Option<String>,
    /// Main executable relative to the install dir, if any.
    #[serde(default)]
    pub main_exe: Option<String>,
    /// Application (software) icon file (`.ico` or `.png`),
    /// relative to the config file. Embedded in the package as
    /// uploaded: the wizard header/welcome icon and the uninstall
    /// list `DisplayIcon` show it unchanged. The setup and
    /// uninstaller file icons are synthesized from it with a
    /// corner badge (download arrow / close cross) unless
    /// `installer_icon` / `uninstaller_icon` override them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Custom setup file icon (`.ico` or `.png`), used as-is with
    /// no badge. Absent: synthesized from `icon` with a download
    /// badge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installer_icon: Option<String>,
    /// Custom uninstaller file icon (`.ico` or `.png`), used
    /// as-is with no badge. Absent: synthesized from `icon` with
    /// a close badge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uninstaller_icon: Option<String>,
    /// Install scope policy: machine (default), user, or both.
    #[serde(default)]
    pub scope: ScopePolicy,
    /// Default choice when scope = "both" (default: user).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_scope: Option<InstallScope>,
    /// User-scope install directory template; may contain
    /// `{LocalAppData}` / `{AppData}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_install_dir: Option<String>,
    /// Payload architecture: x64 (default), arm64, or any.
    #[serde(default)]
    pub arch: AppArch,
    /// Product URL, shown in the uninstall list (URLInfoAbout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Fail the operation when the audit log cannot be written.
    #[serde(default)]
    pub audit_required: bool,
    /// Chain audit lines with prev_hash for tamper evidence.
    #[serde(default)]
    pub audit_hash_chain: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileEntry {
    /// Source path relative to the config file (file or directory).
    pub source: String,
    /// Destination relative to the install dir. Default: source file name,
    /// or for a directory source, its contents land at the install root.
    #[serde(default)]
    pub dest: Option<String>,
    #[serde(default)]
    pub component: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ComponentDef {
    pub id: String,
    #[serde(default)]
    pub title: LocalizedText,
    #[serde(default)]
    pub description: LocalizedText,
    #[serde(default)]
    pub required: bool,
    #[serde(default = "default_true")]
    pub default: bool,
    /// Other component ids this one needs. Selecting this component
    /// automatically selects its dependencies (transitively).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Simple condition, `arch=x64` / `arch=arm64` / `os=windows`.
    /// A component whose condition does not match the machine is not
    /// installed even if selected. Richer expressions are future work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutLocation {
    Desktop,
    StartMenu,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Shortcut {
    pub name: LocalizedText,
    /// Target relative to the install dir.
    pub target: String,
    pub location: ShortcutLocation,
    #[serde(default)]
    pub args: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Association {
    /// Extension including the dot, e.g. ".txt".
    pub extension: String,
    pub prog_id: String,
    #[serde(default)]
    pub description: LocalizedText,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Protocol {
    pub scheme: String,
    #[serde(default)]
    pub description: LocalizedText,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Autostart {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub name: String,
    /// Target relative to the install dir.
    pub target: String,
    #[serde(default)]
    pub args: Option<String>,
}

/// One `[[dependencies]]` entry: a runtime the application needs.
/// Detected before install; when missing, `action` decides whether
/// the installer downloads and silently installs it (`install`),
/// stops with exit code 7 and a message (`prompt`), or logs a
/// warning and continues (`warn`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Dependency {
    pub id: String,
    pub name: LocalizedText,
    /// What to detect. Absent means `custom`, unless `id` is a
    /// known alias (`webview2`, `dotnet`, `windows-app-runtime`,
    /// `vcredist`).
    #[serde(default)]
    pub kind: DependencyKind,
    /// Minimum acceptable version, dotted numeric (e.g. `2.7`,
    /// `10.0`, `14.40`). Absent means any installed version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    /// Missing-dependency action. Default: `install` when both
    /// `url` and `sha256` are configured, otherwise `prompt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<DependencyAction>,
    /// Required dependencies block the install when unmet;
    /// optional ones only warn. Default true.
    #[serde(default = "default_true")]
    pub required: bool,
    /// Download source for the dependency installer: `https://`
    /// URL, `file://` URL or local path. Plain `http://` is
    /// rejected.
    #[serde(default)]
    pub url: Option<String>,
    /// Silent-install arguments for the dependency installer.
    #[serde(default)]
    pub silent_args: Option<String>,
    /// sha256 of the dependency installer, verified before it is
    /// run. Required for `action = "install"`.
    #[serde(default)]
    pub sha256: Option<String>,
    /// .NET shared framework name for `kind = "dotnet"`, e.g.
    /// `Microsoft.WindowsDesktop.App`. Default
    /// `Microsoft.NETCore.App`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    /// `custom` detection: registry key, optionally prefixed with
    /// `HKLM\\` or `HKCU\\` (default HKLM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_key: Option<String>,
    /// `custom` detection: value name under `registry_key`
    /// (default: the key's default value).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_value_name: Option<String>,
    /// `custom` detection: substring the registry value must
    /// contain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_value_contains: Option<String>,
    /// `custom` detection: file that must exist. `%VAR%` and
    /// `{ProgramFiles}` are expanded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// Installing this dependency needs administrator rights. In a
    /// user-scope install it is then reported (exit 7), not run.
    #[serde(default)]
    pub requires_admin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_arm64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256_arm64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_args_arm64: Option<String>,
}

impl Dependency {
    /// (url, sha256, silent_args) for a native architecture, falling
    /// back to the unsuffixed fields.
    pub fn source_for_arch(&self, arch: &str) -> (Option<&str>, Option<&str>, Option<&str>) {
        if arch == "arm64" {
            (
                self.url_arm64.as_deref().or(self.url.as_deref()),
                self.sha256_arm64.as_deref().or(self.sha256.as_deref()),
                self.silent_args_arm64
                    .as_deref()
                    .or(self.silent_args.as_deref()),
            )
        } else {
            (
                self.url.as_deref(),
                self.sha256.as_deref(),
                self.silent_args.as_deref(),
            )
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DependencyKind {
    WindowsAppRuntime,
    Dotnet,
    Webview2,
    Vcredist,
    #[default]
    Custom,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DependencyAction {
    /// Stop before touching the disk, exit code 7, naming the
    /// missing dependency.
    Prompt,
    /// Download (hash-verified) and silently install it, then
    /// detect again.
    Install,
    /// Log a warning and install anyway.
    Warn,
}

impl Dependency {
    /// Declared kind, or the kind inferred from a known `id` alias.
    pub fn effective_kind(&self) -> DependencyKind {
        if self.kind != DependencyKind::Custom {
            return self.kind;
        }
        match self.id.to_ascii_lowercase().as_str() {
            "webview2" | "edge-webview2" => DependencyKind::Webview2,
            "dotnet" | ".net" | "net-runtime" => DependencyKind::Dotnet,
            "windows-app-runtime" | "windowsappsdk" | "winapp-runtime" => {
                DependencyKind::WindowsAppRuntime
            }
            "vcredist" | "vc-redist" | "vcruntime" | "visual-cpp" => DependencyKind::Vcredist,
            _ => DependencyKind::Custom,
        }
    }

    pub fn effective_action(&self) -> DependencyAction {
        self.action
            .unwrap_or(if self.url.is_some() && self.sha256.is_some() {
                DependencyAction::Install
            } else {
                DependencyAction::Prompt
            })
    }
}

/// One `[[environment]]` entry: an environment-variable action.
/// `append`/`prepend` treat the value as one `;`-separated segment
/// (PATH-style); `set` replaces the whole value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EnvironmentEntry {
    pub name: String,
    /// Segment/value; `{install_dir}` expands at install time,
    /// `%VAR%` references are kept verbatim (REG_EXPAND_SZ).
    pub value: String,
    #[serde(default)]
    pub action: EnvAction,
    /// machine/user; absent follows the install scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<InstallScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum EnvAction {
    #[default]
    Append,
    Prepend,
    Set,
}

/// One `[[services]]` entry (machine scope only).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServiceEntry {
    pub name: String,
    #[serde(default)]
    pub display_name: LocalizedText,
    #[serde(default)]
    pub description: LocalizedText,
    /// Service binary relative to the install dir; must be a
    /// packaged file.
    pub binary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default)]
    pub start: ServiceStart,
    /// LocalSystem (default), LocalService or NetworkService.
    /// Custom accounts are injected at install time, never in config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_restart_ms: Option<u64>,
    #[serde(default = "default_true")]
    pub start_after_install: bool,
    #[serde(default = "default_stop_timeout_ms")]
    pub stop_timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

fn default_stop_timeout_ms() -> u64 {
    30_000
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceStart {
    #[default]
    Auto,
    DelayedAuto,
    Manual,
    Disabled,
}

impl ServiceStart {
    pub fn as_str(&self) -> &'static str {
        match self {
            ServiceStart::Auto => "auto",
            ServiceStart::DelayedAuto => "delayed-auto",
            ServiceStart::Manual => "manual",
            ServiceStart::Disabled => "disabled",
        }
    }
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "auto" => Some(ServiceStart::Auto),
            "delayed-auto" => Some(ServiceStart::DelayedAuto),
            "manual" => Some(ServiceStart::Manual),
            "disabled" => Some(ServiceStart::Disabled),
            _ => None,
        }
    }
}

/// One `[[firewall_rules]]` entry (machine scope only). The
/// registered rule name is `DropKit:<app-id>:<name>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FirewallRule {
    pub name: LocalizedText,
    #[serde(default = "default_direction")]
    pub direction: String,
    #[serde(default = "default_allow")]
    pub action: String,
    #[serde(default = "default_tcp")]
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_ports: Option<String>,
    /// Program relative to the install dir; must be packaged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default = "default_profile")]
    pub profile: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

fn default_direction() -> String {
    "in".into()
}
fn default_allow() -> String {
    "allow".into()
}
fn default_tcp() -> String {
    "tcp".into()
}
fn default_profile() -> String {
    "any".into()
}

/// One `[[hooks]]` restricted declarative hook. `run` may only
/// execute a packaged file; `registry_set`/`registry_delete` are
/// confined to `Software\...` under the install scope's hive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HookEntry {
    pub id: String,
    pub phase: HookPhase,
    pub action: HookAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub run_as: HookRunAs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_name: Option<String>,
    #[serde(default)]
    pub value_type: HookValueType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<HookValue>,
    #[serde(default)]
    pub ignore_failure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

fn default_hook_timeout_ms() -> u64 {
    30_000
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HookPhase {
    PreInstall,
    PostInstall,
    PreUninstall,
    PostUninstall,
    PreUpdate,
    PostUpdate,
    PreRepair,
    PostRepair,
}

impl HookPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            HookPhase::PreInstall => "pre_install",
            HookPhase::PostInstall => "post_install",
            HookPhase::PreUninstall => "pre_uninstall",
            HookPhase::PostUninstall => "post_uninstall",
            HookPhase::PreUpdate => "pre_update",
            HookPhase::PostUpdate => "post_update",
            HookPhase::PreRepair => "pre_repair",
            HookPhase::PostRepair => "post_repair",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HookAction {
    Run,
    RegistrySet,
    RegistryDelete,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum HookRunAs {
    #[default]
    Elevated,
    User,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum HookValueType {
    #[default]
    String,
    ExpandString,
    Dword,
    Qword,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum HookValue {
    Text(String),
    Int(i64),
}

/// `[winget]` pack-time metadata for `dropkit winget`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WingetConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_identifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_support_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copyright: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copyright_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moniker: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_explicit_upgrade: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<WingetDependency>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WingetDependency {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_version: Option<String>,
}

/// A download/feed source is acceptable when it is HTTPS, a
/// `file://` URL or a plain local path. Plain HTTP is rejected so
/// updates and dependency installers are never fetched in clear.
pub fn is_valid_source(source: &str) -> bool {
    let lower = source.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("file://") {
        return source.len() > lower.find("://").unwrap() + 3;
    }
    !source.contains("://") && !source.trim().is_empty()
}

/// Known config keys per section, for TOML typo protection.
/// Manifest JSON parsing deliberately does *not* use this table:
/// unknown manifest fields are ignored (1.x forward compatibility).
/// When adding a config field, add its key here too — forgetting is
/// a loud error the first time a config uses the new field.
const CONFIG_KEYS: &[(&str, &[&str])] = &[
    (
        "",
        &[
            "schema_version",
            "app",
            "files",
            "components",
            "shortcuts",
            "associations",
            "protocols",
            "autostart",
            "dependencies",
            "ui",
            "strings",
            "update",
            "signing",
            "environment",
            "services",
            "firewall_rules",
            "hooks",
            "winget",
            "extensions",
        ],
    ),
    (
        "app",
        &[
            "name",
            "version",
            "publisher",
            "id",
            "install_dir",
            "main_exe",
            "icon",
            "installer_icon",
            "uninstaller_icon",
            "scope",
            "default_scope",
            "user_install_dir",
            "arch",
            "url",
            "audit_required",
            "audit_hash_chain",
        ],
    ),
    ("files", &["source", "dest", "component"]),
    (
        "components",
        &[
            "id",
            "title",
            "description",
            "required",
            "default",
            "depends_on",
            "condition",
        ],
    ),
    (
        "shortcuts",
        &[
            "name",
            "target",
            "location",
            "args",
            "component",
            "condition",
        ],
    ),
    ("associations", &["extension", "prog_id", "description"]),
    ("protocols", &["scheme", "description"]),
    ("autostart", &["enabled", "name", "target", "args"]),
    (
        "dependencies",
        &[
            "id",
            "name",
            "kind",
            "min_version",
            "action",
            "required",
            "url",
            "silent_args",
            "sha256",
            "framework",
            "registry_key",
            "registry_value_name",
            "registry_value_contains",
            "file_path",
            "requires_admin",
            "url_arm64",
            "sha256_arm64",
            "silent_args_arm64",
        ],
    ),
    (
        "ui",
        &[
            "mode",
            "license",
            "default_language",
            "languages",
            "locale_files",
            "min_progress_ms",
            "pages",
        ],
    ),
    (
        "ui.pages",
        &[
            "id",
            "kind",
            "title",
            "body",
            "required",
            "placeholder",
            "default",
            "options",
        ],
    ),
    (
        "ui.pages.options",
        &["id", "label", "description", "default", "component"],
    ),
    (
        "update",
        &[
            "enabled",
            "feed_url",
            "channel",
            "require_signature",
            "public_key",
            "keys",
        ],
    ),
    ("update.keys", &["public_key", "channels"]),
    (
        "signing",
        &[
            "enabled",
            "signtool",
            "cert_thumbprint",
            "cert_file",
            "timestamp_url",
        ],
    ),
    (
        "environment",
        &["name", "value", "action", "scope", "component", "condition"],
    ),
    (
        "services",
        &[
            "name",
            "display_name",
            "description",
            "binary",
            "args",
            "start",
            "account",
            "depends_on",
            "failure_restart_ms",
            "start_after_install",
            "stop_timeout_ms",
            "component",
            "condition",
        ],
    ),
    (
        "firewall_rules",
        &[
            "name",
            "direction",
            "action",
            "protocol",
            "local_ports",
            "program",
            "profile",
            "enabled",
            "component",
            "condition",
        ],
    ),
    (
        "hooks",
        &[
            "id",
            "phase",
            "action",
            "program",
            "args",
            "timeout_ms",
            "run_as",
            "key",
            "value_name",
            "value_type",
            "value",
            "ignore_failure",
            "component",
            "condition",
        ],
    ),
    (
        "winget",
        &[
            "package_identifier",
            "publisher_url",
            "publisher_support_url",
            "author",
            "package_url",
            "license",
            "license_url",
            "copyright",
            "copyright_url",
            "short_description",
            "description",
            "moniker",
            "tags",
            "locale",
            "commands",
            "require_explicit_upgrade",
            "dependencies",
        ],
    ),
    ("winget.dependencies", &["id", "minimum_version"]),
];

fn check_table_keys(path: &str, table: &toml::Table, errors: &mut Vec<String>) {
    let Some((_, known)) = CONFIG_KEYS.iter().find(|(name, _)| *name == path) else {
        return;
    };
    for key in table.keys() {
        if !known.contains(&key.as_str()) {
            let shown = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            errors.push(format!(
                "unknown config key '{shown}' (typo? free-form data belongs under [extensions])"
            ));
        }
    }
}

/// Reject unknown keys in a TOML config (typo protection). Nested
/// localized-text tables and the free-form `[strings]` /
/// `[extensions]` sections are not key-checked.
pub fn check_unknown_config_keys(text: &str) -> Vec<String> {
    let Ok(value) = text.parse::<toml::Table>() else {
        return Vec::new(); // syntax errors are reported by the parser
    };
    let mut errors = Vec::new();
    check_table_keys("", &value, &mut errors);
    for section in ["app", "autostart", "ui", "update", "signing", "winget"] {
        if let Some(table) = value.get(section).and_then(|v| v.as_table()) {
            check_table_keys(section, table, &mut errors);
        }
    }
    for section in [
        "files",
        "components",
        "shortcuts",
        "associations",
        "protocols",
        "dependencies",
        "environment",
        "services",
        "firewall_rules",
        "hooks",
    ] {
        if let Some(items) = value.get(section).and_then(|v| v.as_array()) {
            for item in items {
                if let Some(table) = item.as_table() {
                    check_table_keys(section, table, &mut errors);
                }
            }
        }
    }
    if let Some(pages) = value
        .get("ui")
        .and_then(|v| v.as_table())
        .and_then(|ui| ui.get("pages"))
        .and_then(|v| v.as_array())
    {
        for page in pages {
            if let Some(table) = page.as_table() {
                check_table_keys("ui.pages", table, &mut errors);
                if let Some(options) = table.get("options").and_then(|v| v.as_array()) {
                    for option in options {
                        if let Some(option) = option.as_table() {
                            check_table_keys("ui.pages.options", option, &mut errors);
                        }
                    }
                }
            }
        }
    }
    if let Some(keys) = value
        .get("update")
        .and_then(|v| v.as_table())
        .and_then(|update| update.get("keys"))
        .and_then(|v| v.as_array())
    {
        for key in keys {
            if let Some(table) = key.as_table() {
                check_table_keys("update.keys", table, &mut errors);
            }
        }
    }
    if let Some(deps) = value
        .get("winget")
        .and_then(|v| v.as_table())
        .and_then(|winget| winget.get("dependencies"))
        .and_then(|v| v.as_array())
    {
        for dep in deps {
            if let Some(table) = dep.as_table() {
                check_table_keys("winget.dependencies", table, &mut errors);
            }
        }
    }
    errors
}

impl InstallerSpec {
    pub fn from_toml(text: &str) -> Result<Self> {
        let unknown = check_unknown_config_keys(text);
        if !unknown.is_empty() {
            return Err(Error::Config(unknown));
        }
        let spec: InstallerSpec = toml::from_str(text)
            .map_err(|e| Error::Config(vec![format!("TOML parse error: {e}")]))?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> Result<()> {
        let mut errs: Vec<String> = Vec::new();
        if self.schema_version == 0 || self.schema_version > SUPPORTED_SCHEMA_VERSION {
            errs.push(format!(
                "schema_version {} is not supported by this DropKit (supported: 1..={SUPPORTED_SCHEMA_VERSION}); upgrade the packaging tool",
                self.schema_version
            ));
        }
        let app = &self.app;
        if app.name.trim().is_empty() {
            errs.push("app.name must not be empty".into());
        }
        if parse_version(&app.version).is_none() {
            errs.push(format!(
                "app.version '{}' is not a numeric dotted version like 1.2.3",
                app.version
            ));
        }
        if !is_slug(&app.id) {
            errs.push(format!(
                "app.id '{}' must be a slug (lowercase letters, digits, '-', '_' and '.')",
                app.id
            ));
        }
        if let Some(dir) = &app.install_dir {
            if dir.trim().is_empty() {
                errs.push("app.install_dir must not be empty".into());
            }
        }
        if let Some(exe) = &app.main_exe {
            if !is_safe_relative(exe) {
                errs.push(format!("app.main_exe '{exe}' must be a safe relative path"));
            }
        }
        if self.files.is_empty() {
            errs.push("at least one [[files]] entry is required".into());
        }

        let mut component_ids = HashSet::new();
        for c in &self.components {
            if !is_slug(&c.id) {
                errs.push(format!("component id '{}' must be a slug", c.id));
            }
            if !component_ids.insert(c.id.clone()) {
                errs.push(format!("duplicate component id '{}'", c.id));
            }
        }
        for c in &self.components {
            for dep in &c.depends_on {
                if dep == &c.id {
                    errs.push(format!("component '{}' depends on itself", c.id));
                } else if !component_ids.contains(dep) {
                    errs.push(format!(
                        "component '{}' depends_on unknown component '{dep}'",
                        c.id
                    ));
                }
            }
            if let Some(condition) = &c.condition {
                if parse_condition(condition).is_none() {
                    errs.push(format!(
                        "component '{}' condition '{condition}' must look like 'arch=x64' or 'os=windows'",
                        c.id
                    ));
                }
            }
        }
        if let Some(cycle) = find_component_cycle(&self.components) {
            errs.push(format!(
                "component dependency cycle: {}",
                cycle.join(" -> ")
            ));
        }
        if let Some(update) = &self.update {
            if let Some(url) = &update.feed_url {
                if !is_valid_source(url) {
                    errs.push(
                        "update.feed_url must be an https:// URL, a file:// URL or a local path"
                            .into(),
                    );
                }
            }
            if let Some(channel) = &update.channel {
                if !is_slug(channel) {
                    errs.push(format!("update.channel '{channel}' must be a slug"));
                }
            }
        }
        if let Some(signing) = &self.signing {
            if let Some(thumb) = &signing.cert_thumbprint {
                let hex: String = thumb.chars().filter(|c| !c.is_whitespace()).collect();
                if hex.len() != 40 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    errs.push(
                        "signing.cert_thumbprint must be a 40-character hex SHA-1 thumbprint"
                            .into(),
                    );
                }
            }
            if let Some(url) = &signing.timestamp_url {
                if !url.starts_with("https://") {
                    errs.push("signing.timestamp_url must be an https:// URL".into());
                }
            }
            for (field, value) in [
                ("signing.signtool", &signing.signtool),
                ("signing.cert_file", &signing.cert_file),
            ] {
                if let Some(value) = value {
                    if value.trim().is_empty() {
                        errs.push(format!("{field} must not be empty"));
                    }
                }
            }
        }
        for f in &self.files {
            if f.source.trim().is_empty() {
                errs.push("files.source must not be empty".into());
            }
            if let Some(dest) = &f.dest {
                if !is_safe_relative(dest) {
                    errs.push(format!(
                        "files.dest '{dest}' must be a safe relative path (no '..', no absolute paths)"
                    ));
                }
            }
            if let Some(comp) = &f.component {
                if !component_ids.contains(comp) {
                    errs.push(format!(
                        "files entry '{}' references unknown component '{comp}'",
                        f.source
                    ));
                }
            }
        }
        for s in &self.shortcuts {
            if s.name.default_text().trim().is_empty() {
                errs.push("shortcuts.name must not be empty".into());
            }
            if !is_safe_relative(&s.target) {
                errs.push(format!(
                    "shortcuts.target '{}' must be a safe relative path",
                    s.target
                ));
            }
        }
        for a in &self.associations {
            if !a.extension.starts_with('.')
                || a.extension.len() < 2
                || a.extension.contains(['/', '\\', ' '])
            {
                errs.push(format!(
                    "associations.extension '{}' must look like '.txt'",
                    a.extension
                ));
            }
            if a.prog_id.trim().is_empty() {
                errs.push("associations.prog_id must not be empty".into());
            }
        }
        for p in &self.protocols {
            if p.scheme.is_empty()
                || !p
                    .scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
            {
                errs.push(format!(
                    "protocols.scheme '{}' is not a valid URL scheme",
                    p.scheme
                ));
            }
        }
        if let Some(auto) = &self.autostart {
            if auto.name.trim().is_empty() {
                errs.push("autostart.name must not be empty".into());
            }
            if !is_safe_relative(&auto.target) {
                errs.push(format!(
                    "autostart.target '{}' must be a safe relative path",
                    auto.target
                ));
            }
        }
        if self.ui.min_progress_ms > 30_000 {
            errs.push(format!(
                "ui.min_progress_ms {} is over the 30000 cap",
                self.ui.min_progress_ms
            ));
        }
        if let Some(license) = &self.ui.license {
            for (_, path) in license.entries() {
                if !is_safe_relative(path) {
                    errs.push(format!(
                        "ui.license '{path}' must be a safe relative path (relative to the config file, no '..', no absolute paths)"
                    ));
                }
            }
        }
        for (field, icon) in [
            ("app.icon", self.app_icon_path()),
            ("app.installer_icon", self.app.installer_icon.as_deref()),
            ("app.uninstaller_icon", self.app.uninstaller_icon.as_deref()),
        ] {
            if let Some(icon) = icon {
                let lower = icon.to_lowercase();
                if !is_safe_relative(icon) || !(lower.ends_with(".ico") || lower.ends_with(".png"))
                {
                    errs.push(format!(
                        "{field} '{icon}' must be a safe relative .ico or .png path (relative to the config file)"
                    ));
                }
            }
        }
        if self.ui.pages.len() > 16 {
            errs.push("ui.pages has more than 16 pages".into());
        }
        let mut page_ids = HashSet::new();
        for page in &self.ui.pages {
            if !is_slug(&page.id) {
                errs.push(format!("ui.pages id '{}' must be a slug", page.id));
            }
            if !page_ids.insert(page.id.clone()) {
                errs.push(format!("duplicate ui.pages id '{}'", page.id));
            }
            if page.options.len() > 6 {
                errs.push(format!("ui.pages '{}' has more than 6 options", page.id));
            }
            match page.kind {
                CustomPageKind::Info | CustomPageKind::Text => {
                    if !page.options.is_empty() {
                        errs.push(format!(
                            "ui.pages '{}' is {:?} and must not declare options",
                            page.id, page.kind
                        ));
                    }
                }
                CustomPageKind::Checkbox | CustomPageKind::Radio => {
                    if page.options.is_empty() {
                        errs.push(format!(
                            "ui.pages '{}' needs at least one [[ui.pages.options]]",
                            page.id
                        ));
                    }
                }
            }
            if page.kind == CustomPageKind::Checkbox && page.default.is_some() {
                errs.push(format!(
                    "ui.pages '{}' is checkbox; set default on its options, not the page",
                    page.id
                ));
            }
            let mut option_ids = HashSet::new();
            for option in &page.options {
                if !is_slug(&option.id) {
                    errs.push(format!(
                        "ui.pages '{}' option id '{}' must be a slug",
                        page.id, option.id
                    ));
                }
                if !option_ids.insert(option.id.clone()) {
                    errs.push(format!(
                        "ui.pages '{}' has duplicate option id '{}'",
                        page.id, option.id
                    ));
                }
                if let Some(component) = &option.component {
                    if !component_ids.contains(component) {
                        errs.push(format!(
                            "ui.pages '{}' option '{}' references unknown component '{component}'",
                            page.id, option.id
                        ));
                    }
                }
            }
            if page.kind == CustomPageKind::Radio {
                if page.options.iter().filter(|o| o.default).count() > 1 {
                    errs.push(format!(
                        "ui.pages '{}' is radio; at most one option may be default",
                        page.id
                    ));
                }
                if let Some(default) = &page.default {
                    if !option_ids.contains(default) {
                        errs.push(format!(
                            "ui.pages '{}' default '{default}' is not one of its options",
                            page.id
                        ));
                    }
                }
            }
        }
        let mut dependency_ids = HashSet::new();
        for d in &self.dependencies {
            if !is_slug(&d.id) {
                errs.push(format!("dependency id '{}' must be a slug", d.id));
            }
            if !dependency_ids.insert(d.id.clone()) {
                errs.push(format!("duplicate dependency id '{}'", d.id));
            }
            if d.name.default_text().trim().is_empty() {
                errs.push(format!("dependency '{}' name must not be empty", d.id));
            }
            if let Some(min) = &d.min_version {
                if parse_version(min).is_none() {
                    errs.push(format!(
                        "dependency '{}' min_version '{min}' is not a dotted numeric version",
                        d.id
                    ));
                }
            }
            if let Some(url) = &d.url {
                if !is_valid_source(url) {
                    errs.push(format!(
                        "dependency '{}' url must be an https:// URL, a file:// URL or a local path",
                        d.id
                    ));
                }
            }
            if let Some(sha) = &d.sha256 {
                if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
                    errs.push(format!("dependency '{}' sha256 must be 64 hex chars", d.id));
                }
            }
            if d.effective_action() == DependencyAction::Install
                && (d.url.is_none() || d.sha256.is_none())
            {
                errs.push(format!(
                    "dependency '{}' action=install requires both url and sha256 (the installer is hash-verified before it runs)",
                    d.id
                ));
            }
            if let Some(framework) = &d.framework {
                if framework.trim().is_empty()
                    || !framework
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
                {
                    errs.push(format!(
                        "dependency '{}' framework '{framework}' is not a framework name",
                        d.id
                    ));
                }
            }
            for (field, value) in [
                ("registry_key", &d.registry_key),
                ("file_path", &d.file_path),
            ] {
                if let Some(value) = value {
                    if value.trim().is_empty() {
                        errs.push(format!("dependency '{}' {field} must not be empty", d.id));
                    }
                }
            }
        }

        self.validate_v05(&mut errs, &component_ids);
        if errs.is_empty() {
            Ok(())
        } else {
            Err(Error::Config(errs))
        }
    }

    /// Warnings that do not block packaging (validate prints them).
    pub fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for env in &self.environment {
            if env.action == EnvAction::Set && env.name.eq_ignore_ascii_case("PATH") {
                out.push("environment PATH action=set replaces the whole PATH".into());
            }
        }
        if self.app.scope != ScopePolicy::Machine
            && self
                .dependencies
                .iter()
                .any(|d| d.effective_action() == DependencyAction::Install)
        {
            out.push("user-scope installs run dependency installers without elevation; they must support per-user install".into());
        }
        for (lang, table) in &self.strings {
            for key in table.keys() {
                if !crate::i18n::STRING_KEYS.contains(&key.as_str()) {
                    out.push(format!(
                        "strings.{lang} key '{key}' is not a known wizard string key"
                    ));
                }
            }
        }
        out
    }

    /// Check service/firewall/hook programs against the collected
    /// destination set (pack time, when the file list is known).
    pub fn validate_collected(&self, dests: &[String]) -> Result<()> {
        let has = |rel: &str| {
            let norm = rel.replace('\\', "/");
            dests.iter().any(|d| d.eq_ignore_ascii_case(&norm))
        };
        let mut errs = Vec::new();
        for svc in &self.services {
            if !has(&svc.binary) {
                errs.push(format!(
                    "services '{}' binary '{}' is not a packaged file",
                    svc.name, svc.binary
                ));
            }
        }
        for rule in &self.firewall_rules {
            if let Some(program) = &rule.program {
                if !has(program) {
                    errs.push(format!(
                        "firewall_rules '{}' program '{program}' is not a packaged file",
                        rule.name
                    ));
                }
            }
        }
        for hook in &self.hooks {
            if let Some(program) = &hook.program {
                if !has(program) {
                    errs.push(format!(
                        "hooks '{}' program '{program}' is not a packaged file",
                        hook.id
                    ));
                }
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(Error::Config(errs))
        }
    }

    fn validate_v05(&self, errs: &mut Vec<String>, component_ids: &HashSet<String>) {
        let app = &self.app;
        if app.default_scope.is_some() && app.scope != ScopePolicy::Both {
            errs.push("app.default_scope is only meaningful with scope = \"both\"".into());
        }
        if let Some(dir) = &app.install_dir {
            if dir.contains("{LocalAppData}") || dir.contains("{AppData}") {
                errs.push("app.install_dir must not contain {LocalAppData}/{AppData}; use user_install_dir".into());
            }
            if app.scope == ScopePolicy::User && dir.contains("{ProgramFiles}") {
                errs.push("app.scope = \"user\" but install_dir contains {ProgramFiles}; use user_install_dir".into());
            }
        }
        if let Some(dir) = &app.user_install_dir {
            if dir.trim().is_empty() || dir.contains("{ProgramFiles}") {
                errs.push(
                    "app.user_install_dir must not be empty or contain {ProgramFiles}".into(),
                );
            }
        }
        if let Some(url) = &app.url {
            if !url.starts_with("https://") {
                errs.push("app.url must be an https:// URL".into());
            }
        }
        let check_component = |errs: &mut Vec<String>,
                               what: &str,
                               component: &Option<String>,
                               condition: &Option<String>| {
            if let Some(c) = component {
                if !component_ids.contains(c) {
                    errs.push(format!("{what} references unknown component '{c}'"));
                }
            }
            if let Some(condition) = condition {
                if parse_condition(condition).is_none() {
                    errs.push(format!(
                        "{what} condition '{condition}' must look like 'arch=x64' or 'os=windows'"
                    ));
                }
            }
        };
        // environment
        let mut env_sets: HashSet<String> = HashSet::new();
        for env in &self.environment {
            if env.name.trim().is_empty() || env.name.contains('=') {
                errs.push(format!("environment name '{}' is invalid", env.name));
            }
            if env.value.contains(';') {
                errs.push(format!(
                    "environment '{}' value must not contain ';'",
                    env.name
                ));
            }
            if env.action == EnvAction::Set
                && !env_sets.insert(format!("{:?}:{}", env.scope, env.name.to_ascii_lowercase()))
            {
                errs.push(format!(
                    "environment '{}' has two set actions for one scope",
                    env.name
                ));
            }
            check_component(errs, "environment entry", &env.component, &env.condition);
        }
        // services / firewall: machine only
        if app.scope == ScopePolicy::User
            && (!self.services.is_empty() || !self.firewall_rules.is_empty())
        {
            errs.push("[[services]]/[[firewall_rules]] require machine scope; app.scope = \"user\" cannot declare them".into());
        }
        let mut svc_names = HashSet::new();
        for svc in &self.services {
            if svc.name.is_empty()
                || !svc
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            {
                errs.push(format!(
                    "services name '{}' may only contain letters, digits, '-', '_' and '.'",
                    svc.name
                ));
            }
            if !svc_names.insert(svc.name.to_ascii_lowercase()) {
                errs.push(format!("duplicate service name '{}'", svc.name));
            }
            if !is_safe_relative(&svc.binary) {
                errs.push(format!(
                    "services '{}' binary must be a safe relative path",
                    svc.name
                ));
            }
            if let Some(account) = &svc.account {
                if !matches!(
                    account.as_str(),
                    "LocalSystem" | "LocalService" | "NetworkService"
                ) {
                    errs.push(format!("services '{}' account '{account}' is not a built-in account; inject custom accounts with /service-account", svc.name));
                }
            }
            if !(1000..=120_000).contains(&svc.stop_timeout_ms) {
                errs.push(format!(
                    "services '{}' stop_timeout_ms must be 1000..=120000",
                    svc.name
                ));
            }
            check_component(errs, "service entry", &svc.component, &svc.condition);
        }
        let mut fw_names = HashSet::new();
        for rule in &self.firewall_rules {
            let name = rule.name.default_text();
            if name.trim().is_empty() {
                errs.push("firewall_rules name must not be empty".into());
            }
            if !fw_names.insert(name.to_ascii_lowercase()) {
                errs.push(format!("duplicate firewall rule name '{name}'"));
            }
            if !matches!(rule.direction.as_str(), "in" | "out")
                || !matches!(rule.action.as_str(), "allow" | "block")
                || !matches!(rule.protocol.as_str(), "tcp" | "udp" | "any")
                || !matches!(
                    rule.profile.as_str(),
                    "domain" | "private" | "public" | "any"
                )
            {
                errs.push(format!(
                    "firewall_rules '{name}' has an invalid direction/action/protocol/profile"
                ));
            }
            if rule.program.is_none() && rule.local_ports.is_none() {
                errs.push(format!(
                    "firewall_rules '{name}' needs program and/or local_ports"
                ));
            }
            if rule.protocol == "any" && rule.local_ports.is_some() {
                errs.push(format!(
                    "firewall_rules '{name}' protocol=any must not set local_ports"
                ));
            }
            if let Some(ports) = &rule.local_ports {
                for part in ports.split(',') {
                    let valid = match part.trim().split_once('-') {
                        Some((a, b)) => {
                            matches!((a.parse::<u32>(), b.parse::<u32>()), (Ok(a), Ok(b)) if (1..=65535).contains(&a) && a <= b && b <= 65535)
                        }
                        None => part
                            .trim()
                            .parse::<u32>()
                            .map(|v| (1..=65535).contains(&v))
                            .unwrap_or(false),
                    };
                    if !valid {
                        errs.push(format!(
                            "firewall_rules '{name}' local_ports '{ports}' is invalid"
                        ));
                    }
                }
            }
            if let Some(program) = &rule.program {
                if !is_safe_relative(program) {
                    errs.push(format!(
                        "firewall_rules '{name}' program must be a safe relative path"
                    ));
                }
            }
            check_component(errs, "firewall rule", &rule.component, &rule.condition);
        }
        // hooks
        let mut hook_ids = HashSet::new();
        for hook in &self.hooks {
            if !is_slug(&hook.id) || !hook_ids.insert(hook.id.clone()) {
                errs.push(format!("hooks id '{}' must be a unique slug", hook.id));
            }
            if !(1000..=300_000).contains(&hook.timeout_ms) {
                errs.push(format!(
                    "hooks '{}' timeout_ms must be 1000..=300000",
                    hook.id
                ));
            }
            match hook.action {
                HookAction::Run => {
                    match &hook.program {
                        None => errs.push(format!("hooks '{}' action=run requires program", hook.id)),
                        Some(program) if !is_safe_relative(program) => {
                            errs.push(format!("hooks '{}' program must be a packaged relative path (no absolute paths or interpreters)", hook.id))
                        }
                        _ => {}
                    }
                    if matches!(hook.phase, HookPhase::PreInstall | HookPhase::PreUpdate) {
                        errs.push(format!("hooks '{}' run hooks cannot run in pre_install/pre_update (files are not on disk yet)", hook.id));
                    }
                    if hook.run_as == HookRunAs::User
                        && !matches!(
                            hook.phase,
                            HookPhase::PostInstall | HookPhase::PostUpdate | HookPhase::PostRepair
                        )
                    {
                        errs.push(format!("hooks '{}' run_as=user is only allowed in post_install/post_update/post_repair", hook.id));
                    }
                }
                HookAction::RegistrySet | HookAction::RegistryDelete => {
                    match &hook.key {
                        None => {
                            errs.push(format!("hooks '{}' registry action requires key", hook.id))
                        }
                        Some(key) => {
                            let lower = key.to_ascii_lowercase();
                            if !lower.starts_with("software\\")
                                || lower.starts_with("software\\policies\\")
                                || lower.contains("currentversion\\run")
                            {
                                errs.push(format!("hooks '{}' key must be under Software\\ and outside Policies/Run", hook.id));
                            }
                        }
                    }
                    if hook.action == HookAction::RegistrySet && hook.value.is_none() {
                        errs.push(format!("hooks '{}' registry_set requires value", hook.id));
                    }
                }
            }
            for arg in hook
                .args
                .iter()
                .map(|a| a.as_str())
                .chain(match &hook.value {
                    Some(HookValue::Text(v)) => Some(v.as_str()),
                    _ => None,
                })
            {
                for placeholder in placeholders_in(arg) {
                    let known = matches!(
                        placeholder.as_str(),
                        "install_dir" | "app_id" | "version" | "previous_version"
                    ) || placeholder
                        .strip_prefix("answer:")
                        .map(|id| self.ui.pages.iter().any(|p| p.id == id))
                        .unwrap_or(false)
                        || placeholder
                            .strip_prefix("component:")
                            .map(|id| component_ids.contains(id))
                            .unwrap_or(false);
                    if !known {
                        errs.push(format!(
                            "hooks '{}' uses unknown placeholder '{{{placeholder}}}'",
                            hook.id
                        ));
                    }
                }
            }
            check_component(errs, "hook entry", &hook.component, &hook.condition);
        }
        // update trust anchors
        if let Some(update) = &self.update {
            let keys = update.trust_keys();
            if update.require_signature == Some(true) && keys.is_empty() {
                errs.push(
                    "update.require_signature = true requires public_key or [[update.keys]]".into(),
                );
            }
            let mut seen = HashSet::new();
            for key in &keys {
                if !crate::feed_signing::is_valid_public_key_hex(&key.public_key) {
                    errs.push(
                        "update public_key must be 64 hex chars encoding a non-weak Ed25519 key"
                            .into(),
                    );
                }
                if !seen.insert(key.public_key.to_ascii_lowercase()) {
                    errs.push("update trust keys must not repeat a public key".into());
                }
                for channel in &key.channels {
                    if !is_slug(channel) {
                        errs.push(format!("update.keys channel '{channel}' must be a slug"));
                    }
                }
            }
            if let Some(url) = &update.feed_url {
                let expanded = url.replace("{channel}", "stable").replace("{arch}", "x64");
                if expanded.contains('{') || expanded.contains('}') {
                    errs.push(
                        "update.feed_url placeholders are limited to {channel} and {arch}".into(),
                    );
                } else if !is_valid_source(&expanded) {
                    errs.push(
                        "update.feed_url must be an https:// URL, a file:// URL or a local path"
                            .into(),
                    );
                }
            }
        }
        // dependencies arch variants
        for dep in &self.dependencies {
            if let Some(url) = &dep.url_arm64 {
                if !is_valid_source(url) {
                    errs.push(format!(
                        "dependency '{}' url_arm64 must be https://, file:// or a local path",
                        dep.id
                    ));
                }
            }
            if let Some(sha) = &dep.sha256_arm64 {
                if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
                    errs.push(format!(
                        "dependency '{}' sha256_arm64 must be 64 hex chars",
                        dep.id
                    ));
                }
            }
            if dep.effective_action() == DependencyAction::Install {
                for arch in ["x64", "arm64"] {
                    let (url, sha, _) = dep.source_for_arch(arch);
                    // Only require the arm64 pair when an arm64 variant
                    // is partially declared; otherwise it falls back.
                    let partial_arm =
                        arch == "arm64" && (dep.url_arm64.is_some() ^ dep.sha256_arm64.is_some());
                    if partial_arm || (arch == "x64" && (url.is_none() || sha.is_none())) {
                        errs.push(format!(
                            "dependency '{}' action=install requires url+sha256 for {arch}",
                            dep.id
                        ));
                    }
                }
            }
        }
        // ui languages
        for lang in self
            .ui
            .languages
            .iter()
            .chain(self.ui.default_language.iter())
        {
            if lang.is_empty() || !lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                errs.push(format!("ui language '{lang}' is not a BCP 47 tag"));
            }
        }
        for file in &self.ui.locale_files {
            if !is_safe_relative(file) {
                errs.push(format!(
                    "ui.locale_files '{file}' must be a safe relative path"
                ));
            }
        }
        // winget
        if let Some(winget) = &self.winget {
            if let Some(id) = &winget.package_identifier {
                if !crate::winget::is_valid_package_identifier(id) {
                    errs.push(format!(
                        "winget.package_identifier '{id}' must look like Publisher.Package"
                    ));
                }
            }
            for (field, value) in [
                ("publisher_url", &winget.publisher_url),
                ("publisher_support_url", &winget.publisher_support_url),
                ("package_url", &winget.package_url),
                ("license_url", &winget.license_url),
                ("copyright_url", &winget.copyright_url),
            ] {
                if let Some(url) = value {
                    if !url.starts_with("https://") {
                        errs.push(format!("winget.{field} must be an https:// URL"));
                    }
                }
            }
            if let Some(desc) = &winget.short_description {
                if desc.contains('\n') {
                    errs.push("winget.short_description must be one line".into());
                }
            }
        }
    }

    /// Component ids selected by default (required + default=true),
    /// expanded with their transitive `depends_on` dependencies.
    pub fn default_components(&self) -> Vec<String> {
        let mut selected: Vec<String> = self
            .components
            .iter()
            .filter(|c| c.required || c.default)
            .map(|c| c.id.clone())
            .collect();
        self.expand_dependencies(&mut selected);
        selected
    }

    /// Add transitive `depends_on` dependencies of the listed
    /// components (in place, de-duplicated, config order preserved for
    /// the additions). Unknown ids are left alone; validation and
    /// selection reject them earlier.
    pub fn expand_dependencies(&self, selected: &mut Vec<String>) {
        let mut i = 0;
        while i < selected.len() {
            let id = selected[i].clone();
            if let Some(c) = self.components.iter().find(|c| c.id == id) {
                for dep in &c.depends_on {
                    if !selected.contains(dep) {
                        selected.push(dep.clone());
                    }
                }
            }
            i += 1;
        }
    }

    /// Icon path from `[app] icon`, falling back to the builder's
    /// earlier `[extensions] icon` spelling so existing configs
    /// keep working.
    pub fn app_icon_path(&self) -> Option<&str> {
        if let Some(icon) = &self.app.icon {
            return Some(icon);
        }
        self.extensions.get("icon").and_then(|v| v.as_str())
    }

    /// Answers implied by page defaults (silent installs, and the
    /// starting point the wizard pre-fills).
    pub fn default_answers(&self) -> BTreeMap<String, AnswerValue> {
        let mut answers = BTreeMap::new();
        for page in &self.ui.pages {
            match page.kind {
                CustomPageKind::Info => {}
                CustomPageKind::Text => {
                    answers.insert(
                        page.id.clone(),
                        AnswerValue::Text(page.default.clone().unwrap_or_default()),
                    );
                }
                CustomPageKind::Checkbox => {
                    answers.insert(
                        page.id.clone(),
                        AnswerValue::Choices(
                            page.options
                                .iter()
                                .filter(|o| o.default)
                                .map(|o| o.id.clone())
                                .collect(),
                        ),
                    );
                }
                CustomPageKind::Radio => {
                    let selected = page.default.clone().or_else(|| {
                        page.options
                            .iter()
                            .find(|o| o.default)
                            .map(|o| o.id.clone())
                    });
                    if let Some(selected) = selected {
                        answers.insert(page.id.clone(), AnswerValue::Text(selected));
                    }
                }
            }
        }
        answers
    }

    /// Merge wizard answers over the defaults and validate them
    /// against the declared pages. Unknown pages/options and type
    /// mismatches are config errors (exit code 2), never ignored:
    /// a silently dropped answer could install the wrong thing.
    pub fn resolve_answers(
        &self,
        provided: Option<&BTreeMap<String, AnswerValue>>,
    ) -> Result<BTreeMap<String, AnswerValue>> {
        let mut answers = self.default_answers();
        if let Some(provided) = provided {
            for (id, value) in provided {
                let Some(page) = self.ui.pages.iter().find(|p| &p.id == id) else {
                    return Err(Error::InvalidArgs(format!(
                        "answer for unknown custom page '{id}'"
                    )));
                };
                match (page.kind, value) {
                    (CustomPageKind::Text, AnswerValue::Text(_)) => {}
                    (CustomPageKind::Radio, AnswerValue::Text(selected)) => {
                        if !selected.is_empty() && !page.options.iter().any(|o| &o.id == selected) {
                            return Err(Error::InvalidArgs(format!(
                                "custom page '{id}' answer '{selected}' is not one of its options"
                            )));
                        }
                    }
                    (CustomPageKind::Checkbox, AnswerValue::Choices(selected)) => {
                        let mut seen = HashSet::new();
                        for option in selected {
                            if !page.options.iter().any(|o| &o.id == option) {
                                return Err(Error::InvalidArgs(format!(
                                    "custom page '{id}' answer '{option}' is not one of its options"
                                )));
                            }
                            if !seen.insert(option.clone()) {
                                return Err(Error::InvalidArgs(format!(
                                    "custom page '{id}' answer repeats option '{option}'"
                                )));
                            }
                        }
                    }
                    _ => {
                        return Err(Error::InvalidArgs(format!(
                            "custom page '{id}' answer has the wrong type for a {:?} page",
                            page.kind
                        )));
                    }
                }
                answers.insert(id.clone(), value.clone());
            }
        }
        for page in &self.ui.pages {
            if !page.required {
                continue;
            }
            let satisfied = match answers.get(&page.id) {
                Some(AnswerValue::Text(text)) => !text.trim().is_empty(),
                Some(AnswerValue::Choices(selected)) => !selected.is_empty(),
                None => false,
            };
            if !satisfied {
                return Err(Error::InvalidArgs(format!(
                    "custom page '{}' requires an answer",
                    page.id
                )));
            }
        }
        Ok(answers)
    }
}

pub fn placeholders_in(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        out.push(rest[start + 1..start + end].to_string());
        rest = &rest[start + end + 1..];
    }
    out
}

/// Parse a component condition `key=value`; only `arch` and `os` keys
/// exist so far.
pub fn parse_condition(condition: &str) -> Option<(&str, &str)> {
    let (key, value) = condition.split_once('=')?;
    if !matches!(key, "arch" | "os")
        || value.is_empty()
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some((key, value))
}

/// Does a component condition match this machine? `arch` values use
/// installer spelling (`x64`, `arm64`, `x86`); `os` compares against
/// `std::env::consts::OS` (`windows`, `linux`, ...). An unparseable
/// condition never matches (validation rejects it earlier anyway).
pub fn condition_matches(condition: &str) -> bool {
    condition_matches_on(condition, std::env::consts::OS, std::env::consts::ARCH)
}

pub fn condition_matches_on(condition: &str, os: &str, arch: &str) -> bool {
    let Some((key, value)) = parse_condition(condition) else {
        return false;
    };
    match key {
        "os" => value == os,
        "arch" => {
            let normalized = match arch {
                "x86_64" => "x64",
                "aarch64" => "arm64",
                "x86" => "x86",
                other => other,
            };
            value == normalized
        }
        _ => false,
    }
}

/// Depth-first search for a `depends_on` cycle; returns the cycle path.
fn find_component_cycle(components: &[ComponentDef]) -> Option<Vec<String>> {
    fn visit(
        id: &str,
        components: &[ComponentDef],
        state: &mut std::collections::HashMap<String, u8>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        state.insert(id.to_string(), 1);
        stack.push(id.to_string());
        if let Some(c) = components.iter().find(|c| c.id == id) {
            for dep in &c.depends_on {
                match state.get(dep).copied().unwrap_or(0) {
                    1 => {
                        let start = stack.iter().position(|s| s == dep).unwrap_or(0);
                        let mut cycle = stack[start..].to_vec();
                        cycle.push(dep.clone());
                        return Some(cycle);
                    }
                    0 if components.iter().any(|c| &c.id == dep) => {
                        if let Some(cycle) = visit(dep, components, state, stack) {
                            return Some(cycle);
                        }
                    }
                    0 => {}
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(id.to_string(), 2);
        None
    }
    let mut state = std::collections::HashMap::new();
    let mut stack = Vec::new();
    for c in components {
        if state.get(&c.id).copied().unwrap_or(0) == 0 {
            if let Some(cycle) = visit(&c.id, components, &mut state, &mut stack) {
                return Some(cycle);
            }
        }
    }
    None
}

pub fn is_slug(s: &str) -> bool {
    // Dots allowed so reverse-domain ids like com.example.app work.
    !s.is_empty()
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' || c == '.'
        })
}

/// Relative path with no `..`, no root/prefix, no empty components.
pub fn is_safe_relative(p: &str) -> bool {
    if p.trim().is_empty() {
        return false;
    }
    let normalized = p.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains(':') {
        return false;
    }
    Path::new(&normalized).components().all(|c| match c {
        Component::Normal(part) => !part.is_empty(),
        Component::CurDir => true,
        _ => false,
    })
}

/// Parse "1.2.3" into comparable numeric parts. Suffixes like "-beta" are
/// rejected in Phase 1 to keep upgrade/downgrade comparison unambiguous.
pub fn parse_version(v: &str) -> Option<Vec<u64>> {
    if v.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for part in v.split('.') {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        parts.push(part.parse::<u64>().ok()?);
    }
    Some(parts)
}

/// Negative if a < b, zero if equal, positive if a > b.
pub fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let pa = parse_version(a)?;
    let pb = parse_version(b)?;
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => continue,
            other => return Some(other),
        }
    }
    Some(std::cmp::Ordering::Equal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    const GOOD: &str = r#"
[app]
name = "Hello"
version = "1.2.3"
publisher = "wzyzy0v0"
id = "hello-app"

[[files]]
source = "app/hello.txt"
"#;

    #[test]
    fn parses_good_config() {
        let spec = InstallerSpec::from_toml(GOOD).unwrap();
        assert_eq!(spec.app.name, "Hello");
        assert_eq!(spec.files.len(), 1);
    }

    #[test]
    fn rejects_bad_version_and_slug() {
        let bad = GOOD
            .replace("1.2.3", "v1")
            .replace("hello-app", "Hello App");
        match InstallerSpec::from_toml(&bad) {
            Err(Error::Config(errs)) => assert_eq!(errs.len(), 2, "{errs:?}"),
            other => panic!("expected config errors, got {other:?}"),
        }
    }

    #[test]
    fn rejects_path_traversal_dest() {
        let bad = format!("{GOOD}dest = \"../evil.txt\"\n");
        assert!(InstallerSpec::from_toml(&bad).is_err());
    }

    #[test]
    fn rejects_unknown_component() {
        let bad = format!("{GOOD}component = \"nope\"\n");
        assert!(InstallerSpec::from_toml(&bad).is_err());
    }

    #[test]
    fn ui_defaults_to_auto_without_section() {
        let spec = InstallerSpec::from_toml(GOOD).unwrap();
        assert_eq!(spec.ui.mode, UiMode::Auto);
        assert_eq!(spec.ui.license, None);
        assert_eq!(spec.ui.min_progress_ms, DEFAULT_MIN_PROGRESS_MS);
        let cfg = format!("{GOOD}\n[ui]\nmin_progress_ms = 0\n");
        assert_eq!(
            InstallerSpec::from_toml(&cfg).unwrap().ui.min_progress_ms,
            0
        );
        let cfg = format!("{GOOD}\n[ui]\nmin_progress_ms = 30001\n");
        assert!(InstallerSpec::from_toml(&cfg).is_err());
    }

    #[test]
    fn ui_mode_and_license_parse() {
        for (text, mode) in [
            ("auto", UiMode::Auto),
            ("fallback", UiMode::Fallback),
            ("none", UiMode::None),
        ] {
            let cfg = format!("{GOOD}\n[ui]\nmode = \"{text}\"\nlicense = \"license.txt\"\n");
            let spec = InstallerSpec::from_toml(&cfg).unwrap();
            assert_eq!(spec.ui.mode, mode);
            assert_eq!(
                spec.ui.license.as_ref().map(|l| l.default_text()),
                Some("license.txt")
            );
        }
    }

    #[test]
    fn ui_rejects_bad_mode_unknown_field_and_traversal() {
        assert!(InstallerSpec::from_toml(&format!("{GOOD}\n[ui]\nmode = \"winui\"\n")).is_err());
        assert!(InstallerSpec::from_toml(&format!("{GOOD}\n[ui]\ntheme = \"dark\"\n")).is_err());
        assert!(
            InstallerSpec::from_toml(&format!("{GOOD}\n[ui]\nlicense = \"../secret.txt\"\n"))
                .is_err()
        );
        assert!(
            InstallerSpec::from_toml(&format!("{GOOD}\n[ui]\nlicense = \"/etc/passwd\"\n"))
                .is_err()
        );
    }

    #[test]
    fn schema_version_defaults_and_rejects_newer() {
        assert_eq!(InstallerSpec::from_toml(GOOD).unwrap().schema_version, 1);
        let ok = format!("schema_version = 1\n{GOOD}");
        assert!(InstallerSpec::from_toml(&ok).is_ok());
        let newer = format!("schema_version = 99\n{GOOD}");
        match InstallerSpec::from_toml(&newer) {
            Err(Error::Config(errs)) => {
                assert!(
                    errs.iter().any(|e| e.contains("schema_version")),
                    "{errs:?}"
                )
            }
            other => panic!("expected config error, got {other:?}"),
        }
    }

    #[test]
    fn extensions_namespace_accepts_anything_and_roundtrips() {
        let cfg = format!(
            "{GOOD}\n[extensions]\nvendor_flag = true\n[extensions.acme]\nlevel = 3\ntags = [\"a\", \"b\"]\n"
        );
        let spec = InstallerSpec::from_toml(&cfg).unwrap();
        assert_eq!(spec.extensions["vendor_flag"], serde_json::json!(true));
        assert_eq!(spec.extensions["acme"]["level"], serde_json::json!(3));
        // Manifest roundtrip: spec -> JSON -> spec keeps extensions.
        let json = serde_json::to_string(&spec).unwrap();
        let back: InstallerSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(back.extensions, spec.extensions);
        // Unknown fields outside [extensions] are still errors (typos).
        assert!(InstallerSpec::from_toml(&format!("{GOOD}\n[app2]\nx = 1\n")).is_err());
    }

    #[test]
    fn update_section_parses_and_validates() {
        let cfg = format!(
            "{GOOD}\n[update]\nfeed_url = \"https://example.com/feed.json\"\nchannel = \"beta\"\n"
        );
        let spec = InstallerSpec::from_toml(&cfg).unwrap();
        let update = spec.update.unwrap();
        assert_eq!(update.channel.as_deref(), Some("beta"));
        assert!(InstallerSpec::from_toml(&format!(
            "{GOOD}\n[update]\nfeed_url = \"http://example.com/f\"\n"
        ))
        .is_err());
        assert!(InstallerSpec::from_toml(&format!("{GOOD}\n[update]\ntypo = 1\n")).is_err());
        // Local feed sources are allowed for testing/offline media.
        let spec = InstallerSpec::from_toml(&format!(
            "{GOOD}\n[update]\nfeed_url = \"file:///tmp/feed.json\"\nenabled = false\n"
        ))
        .unwrap();
        assert!(!spec.update.unwrap().enabled);
    }

    #[test]
    fn dependencies_and_signing_parse_and_validate() {
        let cfg = format!(
            "{GOOD}\n[[dependencies]]\nid = \"webview2\"\nname = \"WebView2\"\nkind = \"webview2\"\nmin_version = \"120.0\"\naction = \"install\"\nurl = \"https://example.com/setup.exe\"\nsha256 = \"{}\"\n[signing]\ncert_thumbprint = \"{}\"\ntimestamp_url = \"https://timestamp.example.com\"\n",
            "a".repeat(64),
            "b".repeat(40)
        );
        let spec = InstallerSpec::from_toml(&cfg).unwrap();
        assert_eq!(
            spec.dependencies[0].effective_kind(),
            DependencyKind::Webview2
        );
        assert_eq!(
            spec.dependencies[0].effective_action(),
            DependencyAction::Install
        );
        assert!(spec.signing.is_some());
        // install action without sha256, http url, bad thumbprint.
        assert!(InstallerSpec::from_toml(&format!(
            "{GOOD}\n[[dependencies]]\nid = \"x\"\nname = \"X\"\naction = \"install\"\nurl = \"https://example.com/s.exe\"\n"
        ))
        .is_err());
        assert!(InstallerSpec::from_toml(&format!(
            "{GOOD}\n[[dependencies]]\nid = \"x\"\nname = \"X\"\nurl = \"http://example.com/s.exe\"\n"
        ))
        .is_err());
        assert!(InstallerSpec::from_toml(&format!(
            "{GOOD}\n[signing]\ncert_thumbprint = \"xyz\"\n"
        ))
        .is_err());
    }

    #[test]
    fn component_depends_on_and_condition() {
        let cfg = format!(
            "{GOOD}\n[[components]]\nid = \"core\"\ntitle = \"Core\"\n[[components]]\nid = \"extra\"\ntitle = \"Extra\"\ndefault = false\ndepends_on = [\"core\"]\ncondition = \"arch=x64\"\n"
        );
        let spec = InstallerSpec::from_toml(&cfg).unwrap();
        // extra is not default, core is: defaults stay [core].
        assert_eq!(spec.default_components(), vec!["core"]);
        let mut selected = vec!["extra".to_string()];
        spec.expand_dependencies(&mut selected);
        assert_eq!(selected, vec!["extra", "core"]);

        // Unknown dependency, self-dependency and cycles are errors.
        let bad = cfg.replace("depends_on = [\"core\"]", "depends_on = [\"nope\"]");
        assert!(InstallerSpec::from_toml(&bad).is_err());
        let cycle = format!(
            "{GOOD}\n[[components]]\nid = \"a\"\ndepends_on = [\"b\"]\n[[components]]\nid = \"b\"\ndepends_on = [\"a\"]\n"
        );
        match InstallerSpec::from_toml(&cycle) {
            Err(Error::Config(errs)) => {
                assert!(errs.iter().any(|e| e.contains("cycle")), "{errs:?}")
            }
            other => panic!("expected cycle error, got {other:?}"),
        }
        assert!(InstallerSpec::from_toml(&format!(
            "{GOOD}\n[[components]]\nid = \"a\"\ncondition = \"cpu=fast\"\n"
        ))
        .is_err());
        assert!(condition_matches_on("arch=x64", "windows", "x86_64"));
        assert!(condition_matches_on("arch=arm64", "windows", "aarch64"));
        assert!(!condition_matches_on("arch=x64", "windows", "aarch64"));
        assert!(condition_matches_on("os=windows", "windows", "x86_64"));
        assert!(!condition_matches_on("os=windows", "linux", "x86_64"));
    }

    #[test]
    fn custom_pages_parse_validate_and_resolve_answers() {
        let cfg = format!(
            "{GOOD}\n[[components]]\nid = \"docs\"\ntitle = \"Docs\"\n[ui]\n[[ui.pages]]\nid = \"extras\"\nkind = \"checkbox\"\ntitle = \"Extras\"\n[[ui.pages.options]]\nid = \"docs\"\nlabel = \"Docs\"\ndefault = true\ncomponent = \"docs\"\n[[ui.pages]]\nid = \"owner\"\nkind = \"text\"\nrequired = true\ndefault = \"me\"\n[[ui.pages]]\nid = \"edition\"\nkind = \"radio\"\ndefault = \"std\"\n[[ui.pages.options]]\nid = \"std\"\nlabel = \"Standard\"\n[[ui.pages.options]]\nid = \"full\"\nlabel = \"Full\"\n"
        );
        let spec = InstallerSpec::from_toml(&cfg).unwrap();
        assert_eq!(spec.ui.pages.len(), 3);
        let defaults = spec.resolve_answers(None).unwrap();
        assert_eq!(
            defaults["extras"],
            AnswerValue::Choices(vec!["docs".to_string()])
        );
        assert_eq!(defaults["owner"], AnswerValue::Text("me".into()));
        assert_eq!(defaults["edition"], AnswerValue::Text("std".into()));
        // Wizard answers override defaults; unknown pages/options,
        // wrong types and missing required answers are errors.
        let mut provided = BTreeMap::new();
        provided.insert("extras".to_string(), AnswerValue::Choices(vec![]));
        provided.insert("owner".to_string(), AnswerValue::Text("ci".into()));
        let resolved = spec.resolve_answers(Some(&provided)).unwrap();
        assert_eq!(resolved["extras"], AnswerValue::Choices(vec![]));
        let mut bad = BTreeMap::new();
        bad.insert("nope".to_string(), AnswerValue::Text("x".into()));
        assert!(spec.resolve_answers(Some(&bad)).is_err());
        let mut bad = BTreeMap::new();
        bad.insert("edition".to_string(), AnswerValue::Text("deluxe".into()));
        assert!(spec.resolve_answers(Some(&bad)).is_err());
        let mut bad = BTreeMap::new();
        bad.insert("owner".to_string(), AnswerValue::Text("  ".into()));
        assert!(spec.resolve_answers(Some(&bad)).is_err());
        // Bad declarations: unknown component, duplicate page id,
        // options on a text page, radio default not an option.
        assert!(InstallerSpec::from_toml(
            &cfg.replace("component = \"docs\"", "component = \"nope\"")
        )
        .is_err());
        assert!(InstallerSpec::from_toml(&format!(
            "{cfg}\n[[ui.pages]]\nid = \"extras\"\nkind = \"info\"\n"
        ))
        .is_err());
        assert!(InstallerSpec::from_toml(&format!(
            "{GOOD}\n[ui]\n[[ui.pages]]\nid = \"t\"\nkind = \"text\"\n[[ui.pages.options]]\nid = \"a\"\n"
        ))
        .is_err());
        assert!(InstallerSpec::from_toml(
            &cfg.replace("default = \"std\"", "default = \"deluxe\"")
        )
        .is_err());
    }

    #[test]
    fn app_icon_field_and_legacy_extensions_spelling() {
        let cfg = GOOD.replace(
            "id = \"hello-app\"",
            "id = \"hello-app\"\nicon = \"app.ico\"",
        );
        let spec = InstallerSpec::from_toml(&cfg).unwrap();
        assert_eq!(spec.app_icon_path(), Some("app.ico"));
        let legacy = format!("{GOOD}\n[extensions]\nicon = \"old.png\"\n");
        let spec = InstallerSpec::from_toml(&legacy).unwrap();
        assert_eq!(spec.app_icon_path(), Some("old.png"));
        let bad = GOOD.replace(
            "id = \"hello-app\"",
            "id = \"hello-app\"\nicon = \"../app.gif\"",
        );
        assert!(InstallerSpec::from_toml(&bad).is_err());
    }

    #[test]
    fn version_compare() {
        assert_eq!(compare_versions("1.2.3", "1.2.4"), Some(Ordering::Less));
        assert_eq!(compare_versions("1.2", "1.2.0"), Some(Ordering::Equal));
        assert_eq!(compare_versions("2.0", "1.9.9"), Some(Ordering::Greater));
        assert_eq!(compare_versions("1.x", "1.0"), None);
    }
}
