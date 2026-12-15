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
#[serde(deny_unknown_fields)]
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
    /// `[update]` feed reservation (Phase 4). Parsed and validated now,
    /// not acted on yet.
    #[serde(default)]
    pub update: Option<UpdateConfig>,
    /// `[extensions]` free-form namespace for future/third-party fields.
    /// Unlike the rest of the schema (unknown fields are errors, to catch
    /// typos), anything under `[extensions]` is accepted and carried
    /// into the manifest verbatim.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

/// Highest config `schema_version` this engine understands.
pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;

fn default_schema_version() -> u32 {
    1
}

/// `[update]` section: reserved for the Phase 4 update feed. Nothing
/// downloads or checks anything yet; the fields exist so configs can
/// start carrying them and the schema does not change later.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UpdateConfig {
    /// HTTPS URL of the update feed manifest (see engine::update).
    #[serde(default)]
    pub feed_url: Option<String>,
    /// Release channel, e.g. "stable" (default) or "beta".
    #[serde(default)]
    pub channel: Option<String>,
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
#[serde(deny_unknown_fields)]
pub struct UiConfig {
    #[serde(default)]
    pub mode: UiMode,
    /// License text file, relative to the config file directory. Read at
    /// pack time into the manifest (`license_text`) for the wizard's
    /// license page; the path itself is not needed at install time.
    #[serde(default)]
    pub license: Option<String>,
    /// Minimum progress-page display time in the GUI front ends
    /// (smooth percent sweep + delayed done page). Default
    /// [`DEFAULT_MIN_PROGRESS_MS`]; `0` disables. Capped at 30000 by
    /// validation so a typo cannot wedge the wizard.
    #[serde(default = "default_min_progress_ms")]
    pub min_progress_ms: u32,
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            mode: UiMode::default(),
            license: None,
            min_progress_ms: DEFAULT_MIN_PROGRESS_MS,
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
#[serde(deny_unknown_fields)]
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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct ComponentDef {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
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
#[serde(deny_unknown_fields)]
pub struct Shortcut {
    pub name: String,
    /// Target relative to the install dir.
    pub target: String,
    pub location: ShortcutLocation,
    #[serde(default)]
    pub args: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Association {
    /// Extension including the dot, e.g. ".txt".
    pub extension: String,
    pub prog_id: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Protocol {
    pub scheme: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Autostart {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub name: String,
    /// Target relative to the install dir.
    pub target: String,
    #[serde(default)]
    pub args: Option<String>,
}

/// Phase 1: schema only. Detection/download lands in Phase 5.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub silent_args: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

impl InstallerSpec {
    pub fn from_toml(text: &str) -> Result<Self> {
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
                if !url.starts_with("https://") {
                    errs.push("update.feed_url must be an https:// URL".into());
                }
            }
            if let Some(channel) = &update.channel {
                if !is_slug(channel) {
                    errs.push(format!("update.channel '{channel}' must be a slug"));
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
            if s.name.trim().is_empty() {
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
            if !is_safe_relative(license) {
                errs.push(format!(
                    "ui.license '{license}' must be a safe relative path (relative to the config file, no '..', no absolute paths)"
                ));
            }
        }
        for d in &self.dependencies {
            if !is_slug(&d.id) {
                errs.push(format!("dependency id '{}' must be a slug", d.id));
            }
            if let Some(sha) = &d.sha256 {
                if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
                    errs.push(format!("dependency '{}' sha256 must be 64 hex chars", d.id));
                }
            }
        }

        if errs.is_empty() {
            Ok(())
        } else {
            Err(Error::Config(errs))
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
            assert_eq!(spec.ui.license.as_deref(), Some("license.txt"));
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
    fn version_compare() {
        assert_eq!(compare_versions("1.2.3", "1.2.4"), Some(Ordering::Less));
        assert_eq!(compare_versions("1.2", "1.2.0"), Some(Ordering::Equal));
        assert_eq!(compare_versions("2.0", "1.9.9"), Some(Ordering::Greater));
        assert_eq!(compare_versions("1.x", "1.0"), None);
    }
}
