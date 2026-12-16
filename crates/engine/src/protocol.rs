//! Named-pipe JSON-lines protocol between the coordinator process, the
//! WinUI front end, the native fallback wizard and the elevated worker.
//! The wire format is fixed by docs/前端协议.md; this module is the Rust
//! side of it and is platform-independent so it can be unit-tested on
//! Linux. One message per line, UTF-8 JSON, tagged with `type`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::config::{AnswerValue, CustomPageKind};
use crate::error::{Error, Result};
use crate::package::Manifest;

pub const PROTOCOL_VERSION: u32 = 1;

/// Capabilities this coordinator/worker understands. Front ends declare
/// theirs in `hello`, the coordinator answers with the intersection in
/// `init`; unknown capabilities are ignored on both sides so newer and
/// older front ends/workers can be mixed without breaking.
pub const KNOWN_CAPABILITIES: [&str; 11] = [
    "components",
    "license",
    "shortcuts",
    "progress",
    "log",
    "custom-pages",
    "update",
    "scope",
    "repair",
    "i18n",
    "passive",
];

/// Intersection of two capability lists, in [`KNOWN_CAPABILITIES`]
/// order, unknown names dropped.
pub fn negotiate_capabilities(ours: &[String], theirs: &[String]) -> Vec<String> {
    KNOWN_CAPABILITIES
        .iter()
        .filter(|cap| ours.iter().any(|c| c == *cap) && theirs.iter().any(|c| c == *cap))
        .map(|cap| cap.to_string())
        .collect()
}

/// Capabilities the coordinator advertises in `init` (before
/// intersecting with the front end's hello list).
pub fn coordinator_capabilities() -> Vec<String> {
    KNOWN_CAPABILITIES.iter().map(|c| c.to_string()).collect()
}

/// Options the user picked in the wizard. The front end sends this inside
/// `install`; the coordinator forwards it to the worker with
/// `allow_downgrade` filled in from its own command line.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstallRequest {
    pub dir: String,
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub desktop_shortcut: bool,
    #[serde(default)]
    pub start_menu_shortcut: bool,
    /// Coordinator -> worker only; front ends omit it (defaults false).
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_downgrade: bool,
    /// Custom-page answers keyed by page id: string for text/radio
    /// pages, selected option ids for checkbox pages. Absent from
    /// older front ends; the engine then uses page defaults.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: BTreeMap<String, AnswerValue>,
    /// Chosen install scope ("user"/"machine"); empty from older
    /// front ends, coordinator then resolves the default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scope: String,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Front end -> coordinator, and worker -> coordinator (hello only).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Inbound {
    Hello {
        protocol: u32,
        token: String,
        /// `"winui"` for the front end, `"worker"` for the worker.
        frontend: String,
        /// Capabilities the sender supports; absent in older senders.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
    },
    Install {
        options: InstallRequest,
    },
    /// Front end -> coordinator (confirm page confirmed) and
    /// coordinator -> worker (dir filled in authoritatively).
    Uninstall {
        #[serde(default)]
        dir: String,
        #[serde(default)]
        keep_user_data: bool,
    },
    /// Front end -> coordinator (update page confirmed) and
    /// coordinator -> worker (dir/feed filled in authoritatively).
    Update {
        #[serde(default)]
        dir: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feed: Option<String>,
    },
    Repair {
        #[serde(default)]
        dir: String,
    },
    Cancel,
    /// A message type this version does not know. Ignored by receivers
    /// (forward compatibility), never sent by this implementation.
    #[serde(skip_serializing)]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InitApp {
    pub name: String,
    pub version: String,
    pub publisher: String,
    /// Main executable relative to the install dir (config
    /// `app.main_exe`), for the finish page "launch" option.
    /// Additive optional field: older front ends ignore it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub main_exe: String,
    /// Application icon file the coordinator extracted for this
    /// session (config `[app] icon`), for the window/taskbar icon
    /// and header. Additive optional field; empty when the package
    /// carries no icon or the coordinator is older. Filled in by
    /// the coordinator, which owns the temp directory.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon_path: String,
    /// High-resolution display PNG of the application icon
    /// (largest frame, no badge) for the wizard header. Rendering
    /// the `.ico` directly let decoders pick a small frame and
    /// scale it up (blurry welcome icon). Empty from older
    /// coordinators; front ends fall back to `icon_path`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon_display_path: String,
}

/// Update offer carried in `init` when mode is `"update"`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InitUpdate {
    /// Version currently installed.
    pub installed_version: String,
    /// Newest version in the feed; equal to `installed_version`
    /// when already up to date.
    pub new_version: String,
    /// Release-notes page, when the feed provides one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes_url: String,
    /// The app's main process is running; the wizard prompts the
    /// user to close it before updating.
    #[serde(default, skip_serializing_if = "is_false")]
    pub running_app: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mandatory: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub channel: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InitComponent {
    pub id: String,
    pub title: String,
    pub description: String,
    pub required: bool,
    pub default: bool,
    /// Uncompressed bytes this component's files occupy once
    /// installed. Additive optional field (0 from older coordinators).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub size_bytes: u64,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_install_mode(v: &str) -> bool {
    v.is_empty() || v == "install"
}

/// One custom wizard page (config `[[ui.pages]]`, see
/// docs/前端协议.md). Kinds: `info` (text only), `text`
/// (single-line input), `checkbox` (multi-select options) and
/// `radio` (single-select options). Front ends skip kinds they do
/// not know; answers come back in `install.options.answers`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CustomPage {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub kind: String,
    /// Text/radio: the answer must be non-empty/selected.
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,
    /// Text input placeholder.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub placeholder: String,
    /// Text default value, or the default radio option id.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default_value: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<CustomPageOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CustomPageOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Initially selected (checkbox; radio at most one).
    #[serde(default, skip_serializing_if = "is_false")]
    pub default: bool,
}

/// Coordinator -> front end, and worker -> coordinator (all but `init`).
/// `Init` is much larger than the other variants; it is sent once per
/// session, so the size difference does not matter and boxing fields
/// would only complicate every construction site.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outbound {
    Init {
        protocol: u32,
        /// Intersection of coordinator and front-end capabilities.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
        app: InitApp,
        /// Empty string when the package carries no license text.
        license_text: String,
        components: Vec<InitComponent>,
        default_dir: String,
        /// Total uncompressed bytes of all application files in the
        /// package (front-end files excluded). Additive optional field.
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        install_size_bytes: u64,
        strings: BTreeMap<String, BTreeMap<String, String>>,
        /// Custom wizard pages; empty until config `[[ui.pages]]` lands.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        custom_pages: Vec<CustomPage>,
        /// Minimum GUI progress-page display time (config
        /// `[ui] min_progress_ms`). Always sent (0 = disabled is a
        /// real value, distinct from absent); older front ends ignore
        /// it, newer ones default when absent.
        #[serde(default = "crate::config::default_min_progress_ms")]
        min_progress_ms: u32,
        /// `"install"` (default, omitted on the wire) or
        /// `"uninstall"`: the wizard shows confirm -> progress ->
        /// done instead of the install pages. Additive field; older
        /// front ends never receive uninstall init because the
        /// coordinator only sends it to a front end it launched for
        /// uninstall, and unknown values are treated as install.
        #[serde(default, skip_serializing_if = "is_install_mode")]
        mode: String,
        /// Version of an existing install found on this machine
        /// (install mode): the wizard shows it and `default_dir`
        /// already points at the existing install directory.
        /// Empty when nothing is installed.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        existing_version: String,
        /// Update offer (mode `"update"` only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        update: Option<InitUpdate>,
        /// Package scope policy: machine/user/both.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        scope_policy: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        default_scope: String,
        /// Scopes with an existing install, e.g. ["machine","user"].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        existing_scopes: Vec<String>,
        /// Default directories per scope for the scope page.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        machine_dir: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        user_dir: String,
        /// Resolved wizard language (BCP 47) and direction.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        language: String,
        #[serde(default, skip_serializing_if = "is_false")]
        rtl: bool,
        /// Passive mode: progress only, auto-start, no finish page.
        #[serde(default, skip_serializing_if = "is_false")]
        passive: bool,
    },
    Progress {
        percent: u8,
        stage: String,
        message: String,
    },
    Log {
        message: String,
    },
    Done {
        exit_code: i32,
        installed_dir: String,
    },
    Error {
        exit_code: i32,
        message: String,
    },
    /// A message type this version does not know; ignored by receivers.
    #[serde(skip_serializing)]
    Unknown,
}

impl Inbound {
    pub fn to_json_line(&self) -> String {
        serde_json::to_string(self).expect("inbound message serializes")
    }
    pub fn from_json_line(line: &str) -> Result<Self> {
        // Unknown message types are ignored, not fatal, so a newer
        // front end can talk to an older coordinator. Unknown fields
        // inside known messages are ignored by serde as usual.
        let value: serde_json::Value = serde_json::from_str(line.trim())
            .map_err(|e| Error::InvalidArgs(format!("bad protocol message: {e}")))?;
        match value.get("type").and_then(|t| t.as_str()) {
            Some("hello" | "install" | "uninstall" | "update" | "repair" | "cancel") => {
                serde_json::from_value(value)
                    .map_err(|e| Error::InvalidArgs(format!("bad protocol message: {e}")))
            }
            Some(_) => Ok(Inbound::Unknown),
            None => Err(Error::InvalidArgs(
                "protocol message without a type field".into(),
            )),
        }
    }
    /// Check a hello against the session token and protocol version.
    /// `expected_frontend` is `"winui"` or `"worker"`.
    pub fn check_hello(&self, token: &str, expected_frontend: &str) -> Result<()> {
        match self {
            Inbound::Hello {
                protocol,
                token: got,
                frontend,
                capabilities: _,
            } => {
                if *protocol != PROTOCOL_VERSION {
                    return Err(Error::InvalidArgs(format!(
                        "protocol version {protocol}, expected {PROTOCOL_VERSION}"
                    )));
                }
                if got != token {
                    return Err(Error::InvalidArgs("session token mismatch".into()));
                }
                if frontend != expected_frontend {
                    return Err(Error::InvalidArgs(format!(
                        "expected {expected_frontend} hello, got {frontend}"
                    )));
                }
                Ok(())
            }
            _ => Err(Error::InvalidArgs("first message was not hello".into())),
        }
    }
}

impl Outbound {
    pub fn to_json_line(&self) -> String {
        serde_json::to_string(self).expect("outbound message serializes")
    }
    pub fn from_json_line(line: &str) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_str(line.trim())
            .map_err(|e| Error::InvalidArgs(format!("bad protocol message: {e}")))?;
        match value.get("type").and_then(|t| t.as_str()) {
            Some("init" | "progress" | "log" | "done" | "error") => serde_json::from_value(value)
                .map_err(|e| Error::InvalidArgs(format!("bad protocol message: {e}"))),
            Some(_) => Ok(Outbound::Unknown),
            None => Err(Error::InvalidArgs(
                "protocol message without a type field".into(),
            )),
        }
    }
    /// Exit code carried by `done`/`error`, if this is a terminal message.
    pub fn terminal_exit_code(&self) -> Option<i32> {
        match self {
            Outbound::Done { exit_code, .. } | Outbound::Error { exit_code, .. } => {
                Some(*exit_code)
            }
            _ => None,
        }
    }
}

impl Inbound {
    /// Capabilities declared in a hello (empty for other messages and
    /// for older senders that do not send the field).
    pub fn hello_capabilities(&self) -> Vec<String> {
        match self {
            Inbound::Hello { capabilities, .. } => capabilities.clone(),
            _ => Vec::new(),
        }
    }
}

/// Build the `init` message the coordinator sends right after hello:
/// everything the wizard needs, so the front end never touches the
/// package format itself.
pub fn init_message(manifest: &Manifest, default_dir: &Path) -> Outbound {
    init_message_with_capabilities(manifest, default_dir, &coordinator_capabilities())
}

/// Like [`init_message`], with the negotiated capability intersection
/// (coordinator capabilities ∩ front-end hello capabilities) filled in.
pub fn init_message_with_capabilities(
    manifest: &Manifest,
    default_dir: &Path,
    capabilities: &[String],
) -> Outbound {
    let spec = &manifest.spec;
    Outbound::Init {
        protocol: PROTOCOL_VERSION,
        capabilities: capabilities.to_vec(),
        app: InitApp {
            name: spec.app.name.clone(),
            version: spec.app.version.clone(),
            publisher: spec.app.publisher.clone(),
            main_exe: spec.app.main_exe.clone().unwrap_or_default(),
            icon_path: String::new(),
            icon_display_path: String::new(),
        },
        license_text: manifest.license_text.clone().unwrap_or_default(),
        components: {
            // A dependency of a default-selected component is itself
            // default-selected, so the wizard checkboxes start honest.
            let defaults = spec.default_components();
            spec.components
                .iter()
                .map(|c| InitComponent {
                    id: c.id.clone(),
                    title: if c.title.is_empty() {
                        c.id.clone()
                    } else {
                        c.title.default_text().to_string()
                    },
                    description: c.description.default_text().to_string(),
                    required: c.required,
                    default: defaults.contains(&c.id),
                    size_bytes: manifest
                        .files
                        .iter()
                        .filter(|f| f.component.as_deref() == Some(c.id.as_str()))
                        .map(|f| f.size)
                        .sum(),
                })
                .collect()
        },
        default_dir: default_dir.to_string_lossy().into_owned(),
        install_size_bytes: manifest.files.iter().map(|f| f.size).sum(),
        strings: {
            let mut merged = manifest.locales.clone();
            for (lang, table) in &spec.strings {
                merged
                    .entry(lang.clone())
                    .or_default()
                    .extend(table.clone());
            }
            merged
        },
        custom_pages: spec
            .ui
            .pages
            .iter()
            .map(|page| CustomPage {
                id: page.id.clone(),
                title: if page.title.is_empty() {
                    page.id.clone()
                } else {
                    page.title.default_text().to_string()
                },
                body: page.body.default_text().to_string(),
                kind: match page.kind {
                    CustomPageKind::Info => "info",
                    CustomPageKind::Text => "text",
                    CustomPageKind::Checkbox => "checkbox",
                    CustomPageKind::Radio => "radio",
                }
                .to_string(),
                required: page.required,
                placeholder: page
                    .placeholder
                    .as_ref()
                    .map(|p| p.default_text().to_string())
                    .unwrap_or_default(),
                default_value: page.default.clone().unwrap_or_default(),
                options: page
                    .options
                    .iter()
                    .map(|option| CustomPageOption {
                        id: option.id.clone(),
                        label: if option.label.is_empty() {
                            option.id.clone()
                        } else {
                            option.label.default_text().to_string()
                        },
                        description: option.description.default_text().to_string(),
                        default: option.default,
                    })
                    .collect(),
            })
            .collect(),
        min_progress_ms: spec.ui.min_progress_ms,
        mode: "install".into(),
        existing_version: String::new(),
        update: None,
        scope_policy: match spec.app.scope {
            crate::config::ScopePolicy::Machine => "machine",
            crate::config::ScopePolicy::User => "user",
            crate::config::ScopePolicy::Both => "both",
        }
        .to_string(),
        default_scope: spec
            .app
            .default_scope
            .unwrap_or(crate::config::InstallScope::User)
            .as_str()
            .to_string(),
        existing_scopes: Vec::new(),
        machine_dir: String::new(),
        user_dir: String::new(),
        language: String::new(),
        rtl: false,
        passive: false,
    }
}

/// Like [`init_message_with_capabilities`], with an existing
/// install located on this machine: `default_dir` is the existing
/// install directory and the wizard shows the installed version.
pub fn install_init_message(
    manifest: &Manifest,
    default_dir: &Path,
    capabilities: &[String],
    existing_version: Option<&str>,
) -> Outbound {
    let mut init = init_message_with_capabilities(manifest, default_dir, capabilities);
    if let Outbound::Init {
        existing_version: field,
        ..
    } = &mut init
    {
        *field = existing_version.unwrap_or_default().to_string();
    }
    init
}

/// Build the `init` message for the update wizard: confirm ->
/// progress -> done, like uninstall. App identity comes from the
/// installed state; the offer from the feed check.
pub fn update_init_message(
    manifest: &Manifest,
    state: &crate::journal::InstalledState,
    install_dir: &Path,
    capabilities: &[String],
    update: InitUpdate,
) -> Outbound {
    let mut init = uninstall_init_message(manifest, state, install_dir, capabilities);
    if let Outbound::Init {
        mode,
        update: field,
        app,
        ..
    } = &mut init
    {
        *mode = "update".into();
        app.main_exe = manifest.spec.app.main_exe.clone().unwrap_or_default();
        *field = Some(update);
    }
    init
}

/// Build the `init` message for the uninstall wizard: app identity
/// comes from the installed state (what is actually on disk), the
/// rest (strings, min progress) from the package manifest.
pub fn uninstall_init_message(
    manifest: &Manifest,
    state: &crate::journal::InstalledState,
    install_dir: &Path,
    capabilities: &[String],
) -> Outbound {
    let spec = &manifest.spec;
    let install_size_bytes = state
        .files
        .iter()
        .filter_map(|f| {
            std::fs::metadata(install_dir.join(f.replace('/', std::path::MAIN_SEPARATOR_STR))).ok()
        })
        .map(|m| m.len())
        .sum();
    Outbound::Init {
        protocol: PROTOCOL_VERSION,
        capabilities: capabilities.to_vec(),
        app: InitApp {
            name: state.name.clone(),
            version: state.version.clone(),
            publisher: state.publisher.clone(),
            main_exe: String::new(),
            icon_path: String::new(),
            icon_display_path: String::new(),
        },
        license_text: String::new(),
        components: Vec::new(),
        default_dir: install_dir.to_string_lossy().into_owned(),
        install_size_bytes,
        strings: {
            let mut merged = manifest.locales.clone();
            for (lang, table) in &spec.strings {
                merged
                    .entry(lang.clone())
                    .or_default()
                    .extend(table.clone());
            }
            merged
        },
        custom_pages: Vec::new(),
        min_progress_ms: spec.ui.min_progress_ms,
        mode: "uninstall".into(),
        existing_version: String::new(),
        update: None,
        scope_policy: match spec.app.scope {
            crate::config::ScopePolicy::Machine => "machine",
            crate::config::ScopePolicy::User => "user",
            crate::config::ScopePolicy::Both => "both",
        }
        .to_string(),
        default_scope: state.scope.as_str().to_string(),
        existing_scopes: vec![state.scope.as_str().to_string()],
        machine_dir: String::new(),
        user_dir: String::new(),
        language: state.language.clone(),
        rtl: crate::i18n::is_rtl(&state.language),
        passive: false,
    }
}

/// Init message for the repair wizard (confirm -> progress -> done).
pub fn repair_init_message(
    manifest: &Manifest,
    state: &crate::journal::InstalledState,
    install_dir: &Path,
    capabilities: &[String],
) -> Outbound {
    let mut init = uninstall_init_message(manifest, state, install_dir, capabilities);
    if let Outbound::Init { mode, app, .. } = &mut init {
        *mode = "repair".into();
        app.version = manifest.spec.app.version.clone();
        app.main_exe = manifest.spec.app.main_exe.clone().unwrap_or_default();
    }
    init
}

/// Apply the resolved language to an init message: localized
/// component/page text and the per-language license.
pub fn apply_init_language(manifest: &Manifest, init: &mut Outbound, language: &str) {
    let spec = &manifest.spec;
    if let Outbound::Init {
        components,
        custom_pages,
        license_text,
        language: field,
        rtl,
        ..
    } = init
    {
        *field = language.to_string();
        *rtl = crate::i18n::is_rtl(language);
        for component in components.iter_mut() {
            if let Some(def) = spec.components.iter().find(|c| c.id == component.id) {
                if !def.title.is_empty() {
                    component.title = def.title.resolve(language).to_string();
                }
                component.description = def.description.resolve(language).to_string();
            }
        }
        for page in custom_pages.iter_mut() {
            if let Some(def) = spec.ui.pages.iter().find(|p| p.id == page.id) {
                if !def.title.is_empty() {
                    page.title = def.title.resolve(language).to_string();
                }
                page.body = def.body.resolve(language).to_string();
                if let Some(placeholder) = &def.placeholder {
                    page.placeholder = placeholder.resolve(language).to_string();
                }
                for option in page.options.iter_mut() {
                    if let Some(def_option) = def.options.iter().find(|o| o.id == option.id) {
                        if !def_option.label.is_empty() {
                            option.label = def_option.label.resolve(language).to_string();
                        }
                        option.description = def_option.description.resolve(language).to_string();
                    }
                }
            }
        }
        if let Some(text) = manifest.license_texts.get(language).or_else(|| {
            let primary = language.split('-').next().unwrap_or(language);
            manifest
                .license_texts
                .iter()
                .find(|(k, _)| k.split('-').next() == Some(primary))
                .map(|(_, v)| v)
        }) {
            *license_text = text.clone();
        }
    }
}

/// Fill in `app.icon_path` on an `init` message. The coordinator
/// extracts the packed icon into its session temp directory and
/// tells the front end where it is; the protocol builders cannot
/// know that path.
pub fn set_init_icon_path(init: &mut Outbound, icon_path: &Path) {
    if let Outbound::Init { app, .. } = init {
        app.icon_path = icon_path.to_string_lossy().into_owned();
    }
}

/// Fill in `app.icon_display_path` (high-resolution header PNG).
pub fn set_init_icon_display_path(init: &mut Outbound, icon_path: &Path) {
    if let Outbound::Init { app, .. } = init {
        app.icon_display_path = icon_path.to_string_lossy().into_owned();
    }
}

/// Random hex session token / pipe suffix. Uses the OS RNG where it is
/// trivially reachable (`/dev/urandom`); on Windows it falls back to a
/// time+pid seeded xorshift, which is enough to stop another local
/// process from guessing the pipe name/token pair in the short window
/// the pipe exists (the pipe DACL still applies on top of this).
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            if f.read_exact(&mut buf).is_ok() {
                return hex(&buf);
            }
        }
    }
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15)
        ^ ((std::process::id() as u64) << 32)
        ^ (buf.as_ptr() as u64);
    let mut state = seed | 1;
    for b in buf.iter_mut() {
        // xorshift64*
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *b = (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 56) as u8;
    }
    hex(&buf)
}

fn hex(buf: &[u8]) -> String {
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// Pipe name for this coordinator session: `\\.\pipe\dropkit-<pid>-<rand>`
/// (worker pipe gets a `-worker` suffix), per docs/前端协议.md.
pub fn pipe_name(suffix: &str, worker: bool) -> String {
    format!(
        r"\\.\pipe\dropkit-{}-{}{}",
        std::process::id(),
        suffix,
        if worker { "-worker" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbound_roundtrip_and_wire_shape() {
        let hello = Inbound::Hello {
            protocol: 1,
            token: "abc".into(),
            frontend: "winui".into(),
            capabilities: vec!["components".into(), "license".into()],
        };
        let line = hello.to_json_line();
        assert_eq!(
            line,
            r#"{"type":"hello","protocol":1,"token":"abc","frontend":"winui","capabilities":["components","license"]}"#
        );
        // Older sender without capabilities still parses.
        let old = Inbound::from_json_line(
            r#"{"type":"hello","protocol":1,"token":"abc","frontend":"winui"}"#,
        )
        .unwrap();
        assert!(old.hello_capabilities().is_empty());
        assert_eq!(Inbound::from_json_line(&line).unwrap(), hello);
        hello.check_hello("abc", "winui").unwrap();
        assert!(hello.check_hello("nope", "winui").is_err());
        assert!(hello.check_hello("abc", "worker").is_err());

        let install = Inbound::from_json_line(
            r#"{"type":"install","options":{"dir":"C:\\Program Files\\Hello","components":["core"],"desktop_shortcut":true,"start_menu_shortcut":false}}"#,
        )
        .unwrap();
        match &install {
            Inbound::Install { options } => {
                assert_eq!(options.components, vec!["core"]);
                assert!(options.desktop_shortcut);
                assert!(!options.allow_downgrade);
            }
            other => panic!("wrong message: {other:?}"),
        }
        // allow_downgrade only appears on the coordinator->worker hop.
        assert!(!install.to_json_line().contains("allow_downgrade"));

        assert_eq!(
            Inbound::from_json_line(r#"{"type":"cancel"}"#).unwrap(),
            Inbound::Cancel
        );
        // Unknown types are ignored (forward compatibility), unknown
        // fields inside known messages too.
        assert_eq!(
            Inbound::from_json_line(r#"{"type":"future_thing","x":1}"#).unwrap(),
            Inbound::Unknown
        );
        assert_eq!(
            Inbound::from_json_line(r#"{"type":"cancel","reason":"user"}"#).unwrap(),
            Inbound::Cancel
        );
        assert!(Inbound::from_json_line(r#"{"no_type":true}"#).is_err());
        assert!(Inbound::from_json_line("not json").is_err());
    }

    #[test]
    fn outbound_roundtrip_and_wire_shape() {
        let progress = Outbound::Progress {
            percent: 42,
            stage: "files".into(),
            message: "installed hello.txt".into(),
        };
        assert_eq!(
            progress.to_json_line(),
            r#"{"type":"progress","percent":42,"stage":"files","message":"installed hello.txt"}"#
        );
        assert_eq!(
            Outbound::from_json_line(&progress.to_json_line()).unwrap(),
            progress
        );
        assert_eq!(progress.terminal_exit_code(), None);

        let done = Outbound::Done {
            exit_code: 0,
            installed_dir: r"C:\Program Files\Hello".into(),
        };
        assert_eq!(done.terminal_exit_code(), Some(0));
        assert_eq!(
            Outbound::from_json_line(&done.to_json_line()).unwrap(),
            done
        );

        let error = Outbound::Error {
            exit_code: 5,
            message: "rolled back".into(),
        };
        assert_eq!(error.terminal_exit_code(), Some(5));
        assert_eq!(
            Outbound::from_json_line(&error.to_json_line()).unwrap(),
            error
        );
    }

    #[test]
    fn init_message_carries_wizard_data() {
        let spec = crate::config::InstallerSpec::from_toml(
            r#"
[app]
name = "Hello"
version = "1.2.3"
publisher = "Example"
id = "hello-app"
[[components]]
id = "core"
title = "Core"
required = true
default = false
[[files]]
source = "a.txt"
[strings.zh-CN]
welcome_title = "欢迎"
"#,
        )
        .unwrap();
        let manifest = Manifest {
            format_version: 1,
            spec,
            payload_offset: 0,
            files: vec![],
            frontend: None,
            license_text: Some("license body".into()),
            icon: None,
            uninstaller_stub: None,
            license_texts: Default::default(),
            locales: Default::default(),
        };
        let init = init_message(&manifest, Path::new(r"C:\Program Files\Hello"));
        let line = init.to_json_line();
        let parsed = Outbound::from_json_line(&line).unwrap();
        match parsed {
            Outbound::Init {
                protocol,
                capabilities,
                app,
                license_text,
                components,
                default_dir,
                install_size_bytes,
                strings,
                custom_pages,
                min_progress_ms,
                mode,
                existing_version,
                update,
                ..
            } => {
                assert!(existing_version.is_empty());
                assert!(update.is_none());
                assert!(custom_pages.is_empty());
                assert!(is_install_mode(&mode), "mode={mode:?}");
                assert_eq!(min_progress_ms, crate::config::DEFAULT_MIN_PROGRESS_MS);
                assert_eq!(protocol, PROTOCOL_VERSION);
                assert!(capabilities.contains(&"components".to_string()));
                assert_eq!(app.version, "1.2.3");
                assert_eq!(license_text, "license body");
                assert_eq!(components.len(), 1);
                // required forces default on, whatever the config said.
                assert!(components[0].required && components[0].default);
                assert_eq!(default_dir, r"C:\Program Files\Hello");
                assert_eq!(install_size_bytes, 0);
                assert_eq!(strings["zh-CN"]["welcome_title"], "欢迎");
            }
            other => panic!("wrong message: {other:?}"),
        }
    }

    #[test]
    fn capability_negotiation_intersects_and_drops_unknown() {
        let ours = coordinator_capabilities();
        let theirs = vec![
            "license".to_string(),
            "components".to_string(),
            "telepathy".to_string(),
        ];
        assert_eq!(
            negotiate_capabilities(&ours, &theirs),
            vec!["components", "license"]
        );
        assert!(negotiate_capabilities(&ours, &[]).is_empty());
        assert_eq!(
            Outbound::from_json_line(r#"{"type":"hologram"}"#).unwrap(),
            Outbound::Unknown
        );
    }

    #[test]
    fn tokens_and_pipe_names() {
        let token = random_hex(16);
        assert_eq!(token.len(), 32);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(random_hex(16), random_hex(16));
        let name = pipe_name("deadbeef", false);
        assert!(name.starts_with(r"\\.\pipe\dropkit-"));
        assert!(name.ends_with("-deadbeef"));
        assert!(pipe_name("deadbeef", true).ends_with("-deadbeef-worker"));
    }
}
