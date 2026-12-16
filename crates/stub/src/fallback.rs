//! Native Win32 fallback wizard: same state machine as the WinUI front
//! end (welcome -> license -> components -> directory -> installing ->
//! done), used when the Windows App Runtime or the packed front end is
//! unavailable, or `[ui] mode = "fallback"` / `DROPKIT_FORCE_FALLBACK=1`.
//!
//! The wizard process is not elevated. It only collects options; the
//! coordinator's worker-install routine (passed in as a closure) does
//! the elevation + pipe work on a thread and streams protocol events
//! back through a channel, which a UI timer polls. The folder picker
//! therefore runs non-elevated, avoiding the known elevated-picker
//! problems.
//!
//! Styling follows the project UI rules: neutral colours with light /
//! dark variants (AppsUseLightTheme), Segoe UI type scale, fixed
//! spacing, left-aligned same-class elements, one Azure accent for the
//! primary action, no gradients/glow/emoji. Layout mirrors the WinUI
//! wizard's centred skeleton: app tile, name and a horizontal step
//! indicator centred at the top, one centred content card holding the
//! page title and controls, and a centred footer button group above a
//! small "Powered by DropKit" line. Control IDs are fixed
//! constants so CI can drive the wizard with UI automation; the
//! original IDs keep their values, new controls start at 1015.
//!
//! API signatures verified against the windows 0.58 crate sources.

#![cfg(windows)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

use engine::config::AnswerValue;
use engine::protocol::{CustomPage, InitComponent, InitUpdate, InstallRequest, Outbound};
use windows::core::{PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateBitmap, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject,
    DrawFocusRect, DrawTextW, Ellipse, EndPaint, FillRect, GetDC, GetDeviceCaps, InvalidateRect,
    LineTo, MoveToEx, RedrawWindow, ReleaseDC, RoundRect, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_CENTER, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT,
    HRGN, LOGPIXELSY, OPAQUE, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, RDW_ALLCHILDREN,
    RDW_ERASE, RDW_INVALIDATE, TRANSPARENT,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, BST_CHECKED, DRAWITEMSTRUCT, EM_REPLACESEL, EM_SETMARGINS, EM_SETSEL,
    ICC_PROGRESS_CLASS, INITCOMMONCONTROLSEX, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, PBM_SETPOS,
    PBM_SETRANGE32, PBS_SMOOTH,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, ShellExecuteW, BIF_NEWDIALOGSTYLE,
    BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// Fixed control IDs for CI automation. Component checkboxes are
// IDC_COMPONENT_BASE + index (config order). Values up to 1014 and
// 1100+ are unchanged from the first version; new controls use 1015+.
pub const IDC_BACK: i32 = 1001;
pub const IDC_NEXT: i32 = 1002;
pub const IDC_CANCEL: i32 = 1003;
pub const IDC_BROWSE: i32 = 1004;
pub const IDC_DIR_EDIT: i32 = 1005;
pub const IDC_LICENSE_EDIT: i32 = 1006;
pub const IDC_PROGRESS: i32 = 1007;
pub const IDC_STATUS: i32 = 1008;
pub const IDC_DESKTOP_SHORTCUT: i32 = 1010;
pub const IDC_START_MENU_SHORTCUT: i32 = 1011;
pub const IDC_TITLE: i32 = 1012;
pub const IDC_BODY: i32 = 1013;
pub const IDC_LOG_EDIT: i32 = 1014;
pub const IDC_LAUNCH_AFTER: i32 = 1015;

const IDC_SUBTITLE: i32 = 1016;
const IDC_PERCENT: i32 = 1017;
const IDC_DONE_ICON: i32 = 1018;
const IDC_HEADER_APP: i32 = 1019;
const IDC_HEADER_META: i32 = 1020;
const IDC_STEP_MARKER_BASE: i32 = 1030;
const IDC_STEP_LABEL_BASE: i32 = 1040;
const IDC_WELCOME_BODY: i32 = 1050;
const IDC_INFO_LABEL_BASE: i32 = 1051;
const IDC_INFO_VALUE_BASE: i32 = 1061;
const IDC_DIR_LABEL: i32 = 1070;
const IDC_DIR_SIZE: i32 = 1071;
const IDC_DIR_NOTE: i32 = 1072;
const IDC_SHORTCUT_LABEL: i32 = 1073;
const IDC_COMPONENTS_EMPTY: i32 = 1074;
const IDC_FOOTER_NOTE: i32 = 1075;
const IDC_KEEP_DATA: i32 = 1076;
const IDC_CUSTOM_BODY: i32 = 1077;
const IDC_CUSTOM_TEXT: i32 = 1078;
const IDC_AGREE: i32 = 1079;
const IDC_UPDATE_NOTES: i32 = 1080;
const IDC_SCOPE_USER: i32 = 1081;
const IDC_SCOPE_MACHINE: i32 = 1082;
const IDC_SCOPE_USER_BODY: i32 = 1083;
const IDC_SCOPE_MACHINE_BODY: i32 = 1084;
/// Custom-page option rows: IDC_CUSTOM_OPTION_BASE + index
/// (descriptions at IDC_CUSTOM_DESC_BASE + index).
pub const IDC_CUSTOM_OPTION_BASE: i32 = 1300;
const IDC_CUSTOM_DESC_BASE: i32 = 1310;
const MAX_CUSTOM_OPTIONS: usize = 6;
const IDC_COMPONENT_DESC_BASE: i32 = 1200;
const IDC_COMPONENT_SIZE_BASE: i32 = 1250;
pub const IDC_COMPONENT_BASE: i32 = 1100;

const TIMER_ID: usize = 1;
const MAX_COMPONENT_ROWS: usize = 10;

// Client-area layout (780x540), centred skeleton, height budget:
// header tile/name/meta/steps y=12..164, content card y=170..450
// (x=90, w=600, 32px inner padding), centred button group
// y=460..498, footer note y=504..522.
const CLIENT_W: i32 = 780;
const CLIENT_H: i32 = 540;
const CARD_X: i32 = 90;
const CARD_W: i32 = 600;
const CARD_Y: i32 = 170;
const CARD_H: i32 = 280;
const INNER_X: i32 = CARD_X + 32;
const INNER_W: i32 = CARD_W - 64;
// Page title/subtitle sit at the top of the card; page controls
// start below them and must end by CONTENT_BOTTOM (card bottom - 20).
const TITLE_Y: i32 = CARD_Y + 16;
const SUBTITLE_Y: i32 = CARD_Y + 42;
const CONTENT_TOP: i32 = CARD_Y + 68;
const CONTENT_BOTTOM: i32 = CARD_Y + CARD_H - 20;
// Header: 54px app tile, centred name/meta, then six step cells
// (100px each, 600 total, aligned with the card) with the marker
// circle above its label.
const TILE_SIZE: i32 = 54;
const TILE_X: i32 = (CLIENT_W - TILE_SIZE) / 2;
const TILE_Y: i32 = 12;
// Step row spans the card width (600); cell width depends on the
// step count (6 install, 3 uninstall), see State::step_cell_w.
const STEP_TOTAL_W: i32 = 600;
const STEP_X0: i32 = (CLIENT_W - STEP_TOTAL_W) / 2;
const STEP_MARKER_Y: i32 = 122;
const STEP_MARKER_SIZE: i32 = 24;
const STEP_LABEL_Y: i32 = STEP_MARKER_Y + STEP_MARKER_SIZE;
// Footer: centred button group (primary wider) + powered-by line.
const BUTTON_Y: i32 = 460;
const BUTTON_H: i32 = 38;
const PRIMARY_W: i32 = 168;
const SECONDARY_W: i32 = 116;
const CANCEL_W: i32 = 88;
const BUTTON_GAP: i32 = 10;
const FOOTER_NOTE_Y: i32 = 504;

// Segoe MDL2 Assets glyphs (linear icons, no emoji).
const GLYPH_DOWNLOAD: &str = "\u{E896}";
const GLYPH_CHECK: &str = "\u{E73E}";
const GLYPH_CLOSE: &str = "\u{E711}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Welcome,
    License,
    Scope,
    Components,
    /// Custom pages (`[[ui.pages]]`), one container reused per
    /// page; `State::custom_index` says which.
    Custom,
    Directory,
    Installing,
    Done,
}

impl Page {
    fn step_index(self) -> usize {
        match self {
            Page::Welcome => 0,
            Page::License | Page::Scope => 1,
            Page::Components | Page::Custom => 2,
            Page::Directory => 3,
            Page::Installing => 4,
            Page::Done => 5,
        }
    }
}

/// Everything the wizard displays, prepared by the coordinator from the
/// manifest (same data the WinUI front end gets in `init`).
pub struct WizardData {
    pub app_name: String,
    pub version: String,
    pub publisher: String,
    pub license_text: String,
    pub components: Vec<InitComponent>,
    pub default_dir: String,
    /// Total uncompressed install size from `init` (0 when unknown).
    pub install_size_bytes: u64,
    /// Main executable relative to the install dir ("" when none).
    pub main_exe: String,
    /// Resolved strings (built-ins merged with package overrides).
    pub strings: BTreeMap<String, String>,
    /// `"zh-CN"` or `"en-US"` (for labels without a protocol key).
    pub lang: String,
    pub has_desktop_shortcut: bool,
    pub has_start_menu_shortcut: bool,
    /// Minimum progress-page display time (config
    /// `[ui] min_progress_ms`); 0 disables. Presentation only.
    pub min_progress_ms: u32,
    /// Custom wizard pages in declaration order (install only).
    pub custom_pages: Vec<CustomPage>,
    /// Extracted application icon file, when the package has one.
    pub icon_path: Option<PathBuf>,
    /// Existing install version located on this machine (install
    /// mode); empty when nothing is installed.
    pub existing_version: String,
    /// Update offer (update mode only).
    pub update: Option<InitUpdate>,
    pub mode: WizardMode,
    /// Package scope policy: machine/user/both.
    pub scope_policy: String,
    pub default_scope: String,
    pub machine_dir: String,
    pub user_dir: String,
    /// Passive: progress only, auto-start, close when done.
    pub passive: bool,
    pub rtl: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardMode {
    Install,
    Uninstall,
    Update,
    Repair,
}

/// What the user confirmed in the wizard; the coordinator turns it
/// into the worker command.
pub enum WizardRequest {
    Install(InstallRequest),
    Uninstall { keep_user_data: bool },
    Update,
    Repair,
}

type InstallFn = Box<dyn FnOnce(WizardRequest, Sender<Outbound>) + Send>;

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

/// Neutral palette in light and dark variants. One accent (Azure);
/// text/background contrast carries the hierarchy.
struct Theme {
    bg: COLORREF,
    card: COLORREF,
    edit: COLORREF,
    border: COLORREF,
    border_strong: COLORREF,
    text: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    accent_text: COLORREF,
    accent_pressed: COLORREF,
    neutral_bg: COLORREF,
    neutral_pressed: COLORREF,
    disabled_bg: COLORREF,
    disabled_text: COLORREF,
    error: COLORREF,
    bg_brush: HBRUSH,
    accent_brush: HBRUSH,
    card_brush: HBRUSH,
    edit_brush: HBRUSH,
    border_brush: HBRUSH,
}

impl Theme {
    fn new(dark: bool) -> Theme {
        let (bg, card, edit, border, border_strong, text, muted) = if dark {
            (
                rgb(0x20, 0x20, 0x20),
                rgb(0x2B, 0x2B, 0x2B),
                rgb(0x2D, 0x2D, 0x2D),
                rgb(0x3B, 0x3B, 0x3B),
                rgb(0x5A, 0x5A, 0x5A),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0xA8, 0xA8, 0xA8),
            )
        } else {
            (
                rgb(0xF9, 0xF9, 0xF9),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0xFF, 0xFF, 0xFF),
                rgb(0xE1, 0xDF, 0xDD),
                rgb(0xC8, 0xC6, 0xC4),
                rgb(0x1B, 0x1B, 0x1B),
                rgb(0x60, 0x5E, 0x5C),
            )
        };
        let brush = |c: COLORREF| unsafe { CreateSolidBrush(c) };
        Theme {
            bg,
            card,
            edit,
            border,
            border_strong,
            text,
            muted,
            accent: rgb(0x00, 0x78, 0xD4),
            accent_text: if dark {
                rgb(0x4C, 0xC2, 0xFF)
            } else {
                rgb(0x00, 0x78, 0xD4)
            },
            accent_pressed: rgb(0x00, 0x5A, 0x9E),
            neutral_bg: if dark {
                rgb(0x2D, 0x2D, 0x2D)
            } else {
                rgb(0xFF, 0xFF, 0xFF)
            },
            neutral_pressed: if dark {
                rgb(0x38, 0x38, 0x38)
            } else {
                rgb(0xF3, 0xF2, 0xF1)
            },
            disabled_bg: if dark {
                rgb(0x2B, 0x2B, 0x2B)
            } else {
                rgb(0xF3, 0xF2, 0xF1)
            },
            disabled_text: if dark {
                rgb(0x6E, 0x6E, 0x6E)
            } else {
                rgb(0xA1, 0x9F, 0x9D)
            },
            error: if dark {
                rgb(0xFF, 0x99, 0xA4)
            } else {
                rgb(0xC4, 0x2B, 0x1C)
            },
            bg_brush: brush(bg),
            accent_brush: brush(rgb(0x00, 0x78, 0xD4)),
            card_brush: brush(card),
            edit_brush: brush(edit),
            border_brush: brush(border),
        }
    }

    fn cleanup(&mut self) {
        for brush in [
            &mut self.bg_brush,
            &mut self.accent_brush,
            &mut self.card_brush,
            &mut self.edit_brush,
            &mut self.border_brush,
        ] {
            if !brush.is_invalid() {
                unsafe {
                    let _ = DeleteObject(*brush);
                }
                *brush = HBRUSH::default();
            }
        }
    }
}

struct Fonts {
    title: HFONT,
    app: HFONT,
    body: HFONT,
    body_semibold: HFONT,
    small: HFONT,
    small_semibold: HFONT,
    percent: HFONT,
    icon_large: HFONT,
    icon_tile: HFONT,
    icon_small: HFONT,
    mono_small: HFONT,
}

#[derive(Clone, Copy)]
enum FontKind {
    Title,
    App,
    Body,
    BodySemibold,
    Small,
    SmallSemibold,
    Percent,
    IconLarge,
    IconTile,
    IconSmall,
    MonoSmall,
}

fn make_font(pt_tenths: i32, weight: u32, face: &str, dpi: i32) -> HFONT {
    // Negative height = character height in pixels at the given DPI.
    let height = -((pt_tenths * dpi + 360) / 720);
    let face_w = wide(face);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            ((FF_DONTCARE.0 as u32) << 4) | (DEFAULT_PITCH.0 as u32),
            PCWSTR(face_w.as_ptr()),
        )
    }
}

impl Fonts {
    fn new() -> Fonts {
        let dpi = unsafe {
            let dc = GetDC(HWND::default());
            let dpi = if dc.is_invalid() {
                96
            } else {
                GetDeviceCaps(dc, LOGPIXELSY)
            };
            if !dc.is_invalid() {
                let _ = ReleaseDC(HWND::default(), dc);
            }
            if dpi <= 0 {
                96
            } else {
                dpi
            }
        };
        Fonts {
            title: make_font(160, FW_SEMIBOLD.0, "Segoe UI", dpi),
            app: make_font(130, FW_SEMIBOLD.0, "Segoe UI", dpi),
            body: make_font(100, FW_NORMAL.0, "Segoe UI", dpi),
            body_semibold: make_font(100, FW_SEMIBOLD.0, "Segoe UI", dpi),
            small: make_font(90, FW_NORMAL.0, "Segoe UI", dpi),
            small_semibold: make_font(90, FW_SEMIBOLD.0, "Segoe UI", dpi),
            percent: make_font(310, FW_SEMIBOLD.0, "Segoe UI", dpi),
            icon_large: make_font(400, FW_NORMAL.0, "Segoe MDL2 Assets", dpi),
            icon_tile: make_font(300, FW_NORMAL.0, "Segoe MDL2 Assets", dpi),
            icon_small: make_font(100, FW_NORMAL.0, "Segoe MDL2 Assets", dpi),
            mono_small: make_font(90, FW_NORMAL.0, "Consolas", dpi),
        }
    }

    fn get(&self, kind: FontKind) -> HFONT {
        match kind {
            FontKind::Title => self.title,
            FontKind::App => self.app,
            FontKind::Body => self.body,
            FontKind::BodySemibold => self.body_semibold,
            FontKind::Small => self.small,
            FontKind::SmallSemibold => self.small_semibold,
            FontKind::Percent => self.percent,
            FontKind::IconLarge => self.icon_large,
            FontKind::IconTile => self.icon_tile,
            FontKind::IconSmall => self.icon_small,
            FontKind::MonoSmall => self.mono_small,
        }
    }

    fn cleanup(&mut self) {
        for font in [
            &mut self.title,
            &mut self.app,
            &mut self.body,
            &mut self.body_semibold,
            &mut self.small,
            &mut self.small_semibold,
            &mut self.percent,
            &mut self.icon_large,
            &mut self.icon_tile,
            &mut self.icon_small,
            &mut self.mono_small,
        ] {
            if !font.is_invalid() {
                unsafe {
                    let _ = DeleteObject(*font);
                }
                *font = HFONT::default();
            }
        }
    }
}

/// AppsUseLightTheme under HKCU\...\Themes\Personalize: 0 = dark apps,
/// 1 = light. The `Win32_System_Registry` feature is not enabled for
/// the stub (Cargo.toml is out of scope here), so resolve
/// RegGetValueW from advapi32 at runtime; any failure means light.
fn apps_use_light_theme() -> bool {
    type RegGetValueW = unsafe extern "system" fn(
        *mut core::ffi::c_void,
        PCWSTR,
        PCWSTR,
        u32,
        *mut u32,
        *mut core::ffi::c_void,
        *mut u32,
    ) -> i32;
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
    unsafe {
        let dll = wide("advapi32.dll");
        let Ok(module) = LoadLibraryW(PCWSTR(dll.as_ptr())) else {
            return true;
        };
        let Some(proc) = GetProcAddress(module, PCSTR(c"RegGetValueW".as_ptr().cast())) else {
            return true;
        };
        let reg_get_value: RegGetValueW = std::mem::transmute(proc);
        let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let value = wide("AppsUseLightTheme");
        let mut data: u32 = 1;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let rc = reg_get_value(
            HKEY_CURRENT_USER as *mut core::ffi::c_void,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut core::ffi::c_void,
            &mut size,
        );
        // advapi32 stays loaded for the process lifetime anyway.
        rc != 0 || data != 0
    }
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// `main_exe` must stay inside the install dir: relative, no `..`,
/// no root/prefix components.
fn is_safe_relative(path: &str) -> bool {
    !path.trim().is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

struct State {
    data: WizardData,
    theme: Theme,
    fonts: Fonts,
    install_fn: Option<InstallFn>,
    page: Page,
    main: HWND,
    controls: BTreeMap<i32, HWND>,
    page_controls: Vec<(Page, HWND)>,
    component_checks: Vec<(String, HWND)>,
    rx: Option<Receiver<Outbound>>,
    exit_code: i32,
    finished: bool,
    done_success: bool,
    installed_dir: String,
    def_id: i32,
    // Progress presentation smoothing: the engine may finish in well
    // under a second on small packages, so the displayed percent
    // sweeps toward the real target capped by elapsed/min_progress_ms
    // and the done page waits for both. Install itself never waits.
    custom_index: usize,
    answers: BTreeMap<String, AnswerValue>,
    icon_big: HICON,
    icon_small: HICON,
    progress_start: Option<std::time::Instant>,
    display_percent: f64,
    target_percent: u8,
    stage_queue: std::collections::VecDeque<(u8, String)>,
    pending_finish: bool,
    shown_percent: i32,
}

fn wide(s: &str) -> Vec<u16> {
    OsString::from(s).encode_wide().chain([0]).collect()
}

fn text_of(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }
}

fn set_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

fn set_font(hwnd: HWND, font: HFONT) {
    unsafe {
        SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
}

fn is_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == BST_CHECKED.0 as isize }
}

fn set_checked(hwnd: HWND, checked: bool) {
    unsafe {
        SendMessageW(
            hwnd,
            BM_SETCHECK,
            WPARAM(if checked { BST_CHECKED.0 as usize } else { 0 }),
            LPARAM(0),
        );
    }
}

impl State {
    fn s(&self, key: &str) -> String {
        self.data.strings.get(key).cloned().unwrap_or_default()
    }

    fn zh(&self) -> bool {
        self.data.lang.starts_with("zh")
    }

    fn fill(&self, template: &str, dir: &str) -> String {
        crate::strings::fill(template, &self.data.app_name, &self.data.version, dir)
    }

    fn control(&self, id: i32) -> HWND {
        self.controls.get(&id).copied().unwrap_or_default()
    }

    fn has_license(&self) -> bool {
        !self.data.license_text.trim().is_empty()
    }

    fn is_uninstall(&self) -> bool {
        self.data.mode == WizardMode::Uninstall
    }

    fn is_update(&self) -> bool {
        self.data.mode == WizardMode::Update
    }

    fn is_repair(&self) -> bool {
        self.data.mode == WizardMode::Repair
    }

    fn has_scope_page(&self) -> bool {
        self.data.mode == WizardMode::Install && self.data.scope_policy == "both"
    }

    fn chosen_scope(&self) -> String {
        if self.has_scope_page() {
            if is_checked(self.control(IDC_SCOPE_MACHINE)) {
                "machine".to_string()
            } else {
                "user".to_string()
            }
        } else if !self.data.default_scope.is_empty() {
            self.data.default_scope.clone()
        } else {
            self.data.scope_policy.clone()
        }
    }

    fn update_up_to_date(&self) -> bool {
        self.data
            .update
            .as_ref()
            .map(|u| u.new_version == u.installed_version)
            .unwrap_or(false)
    }

    /// Fill `{app}`/`{version}`/`{dir}` plus the update and
    /// existing-install version placeholders.
    fn fill_all(&self, template: &str, dir: &str) -> String {
        let new_version = self
            .data
            .update
            .as_ref()
            .map(|u| u.new_version.as_str())
            .unwrap_or_default();
        crate::strings::fill_versions(
            &self.fill(template, dir),
            new_version,
            &self.data.existing_version,
        )
    }

    fn step_names(&self) -> Vec<&'static str> {
        if self.is_repair() {
            return if self.zh() {
                vec!["确认", "修复", "完成"]
            } else {
                vec!["Confirm", "Repair", "Finish"]
            };
        }
        if self.is_update() {
            return if self.zh() {
                vec!["确认", "更新", "完成"]
            } else {
                vec!["Confirm", "Update", "Finish"]
            };
        }
        match (self.is_uninstall(), self.zh()) {
            (true, true) => vec!["确认", "卸载", "完成"],
            (true, false) => vec!["Confirm", "Uninstall", "Finish"],
            (false, true) => vec!["欢迎", "许可协议", "选择组件", "安装目录", "安装", "完成"],
            (false, false) => vec![
                "Welcome",
                "License",
                "Components",
                "Folder",
                "Installing",
                "Finish",
            ],
        }
    }

    fn step_count(&self) -> i32 {
        if self.is_uninstall() || self.is_update() || self.is_repair() {
            3
        } else {
            6
        }
    }

    fn step_cell_w(&self) -> i32 {
        STEP_TOTAL_W / self.step_count()
    }

    /// Current step for the indicator; a successful finish marks
    /// every step complete.
    fn current_step(&self) -> usize {
        if self.is_uninstall() || self.is_update() || self.is_repair() {
            match self.page {
                Page::Welcome => 0,
                Page::Installing => 1,
                Page::Done => {
                    if self.done_success {
                        3
                    } else {
                        1
                    }
                }
                _ => 0,
            }
        } else if self.page == Page::Done && self.done_success {
            6
        } else {
            self.page.step_index()
        }
    }

    /// Refresh the horizontal step indicator. The circles, connector
    /// line and the number/check glyph inside each circle are all
    /// drawn by paint() (draw_steps); the marker statics stay hidden
    /// (see create_controls) and only carry the glyph as their text
    /// for automation, so repainting means invalidating the step row
    /// on the parent window. The current step's label is semibold;
    /// label colours are applied in WM_CTLCOLORSTATIC by control ID.
    fn refresh_steps(&self) {
        let current = self.current_step();
        for i in 0..self.step_count() as usize {
            let marker = self.control(IDC_STEP_MARKER_BASE + i as i32);
            let label = self.control(IDC_STEP_LABEL_BASE + i as i32);
            if i < current {
                set_text(marker, GLYPH_CHECK);
            } else {
                set_text(marker, &(i + 1).to_string());
            }
            set_font(
                label,
                if i == current {
                    self.fonts.get(FontKind::SmallSemibold)
                } else {
                    self.fonts.small
                },
            );
            unsafe {
                let _ = InvalidateRect(label, None, true);
            }
        }
        // Step row on the parent: connector line + circles + glyphs.
        // One spare pixel top/bottom so the old circle outline is
        // fully repainted when a step changes state.
        let steps_rect = RECT {
            left: STEP_X0,
            top: STEP_MARKER_Y - 1,
            right: STEP_X0 + STEP_TOTAL_W,
            bottom: STEP_MARKER_Y + STEP_MARKER_SIZE + 1,
        };
        unsafe {
            let _ = InvalidateRect(self.main, Some(&steps_rect), true);
        }
    }

    fn show_page(&mut self, page: Page) {
        self.page = page;
        for (p, hwnd) in &self.page_controls {
            unsafe {
                let _ = ShowWindow(*hwnd, if *p == page { SW_SHOW } else { SW_HIDE });
            }
        }
        // Launch-after-finish only on a successful finish with a
        // main executable to launch; never on the failure page.
        let launch_visible = page == Page::Done
            && !self.is_uninstall()
            && !self.is_update()
            && self.done_success
            && is_safe_relative(&self.data.main_exe);
        unsafe {
            let _ = ShowWindow(
                self.control(IDC_LAUNCH_AFTER),
                if launch_visible { SW_SHOW } else { SW_HIDE },
            );
        }
        if page == Page::Done {
            set_text(
                self.control(IDC_DONE_ICON),
                if self.done_success {
                    GLYPH_CHECK
                } else {
                    GLYPH_CLOSE
                },
            );
        }

        let uninstall = self.is_uninstall();
        let update = self.is_update();
        let repair = self.is_repair();
        let title = match page {
            Page::Welcome if uninstall => self.fill(&self.s("uninstall_title"), ""),
            Page::Welcome if repair => self.fill(&self.s("repair_title"), ""),
            Page::Welcome if update => self.fill_all(&self.s("update_title"), ""),
            Page::Welcome => self.fill(&self.s("welcome_title"), ""),
            Page::License => self.s("license_title"),
            Page::Scope => self.s("scope_title"),
            Page::Components => self.s("components_title"),
            Page::Custom => self
                .data
                .custom_pages
                .get(self.custom_index)
                .map(|page| {
                    if page.title.is_empty() {
                        page.id.clone()
                    } else {
                        page.title.clone()
                    }
                })
                .unwrap_or_default(),
            Page::Directory => self.s("dir_title"),
            Page::Installing if uninstall => self.s("uninstalling_title"),
            Page::Installing if repair => self.s("repairing_title"),
            Page::Installing if update => self.s("updating_title"),
            Page::Installing => self.s("installing_title"),
            Page::Done => {
                if self.done_success && uninstall {
                    self.s("uninstall_done_title")
                } else if self.done_success && repair {
                    self.s("repair_done_title")
                } else if self.done_success && update {
                    self.s("update_done_title")
                } else if self.done_success {
                    self.s("done_title")
                } else if uninstall {
                    self.s("uninstall_failed_title")
                } else if update {
                    self.s("update_failed_title")
                } else if self.zh() {
                    "安装未完成".to_string()
                } else {
                    "Installation did not finish".to_string()
                }
            }
        };
        set_text(self.control(IDC_TITLE), &title);
        let subtitle = match (page, self.zh()) {
            (Page::Installing, true) => "请不要关闭窗口。",
            (Page::Installing, false) => "Do not close this window.",
            (Page::Done, true) if !self.done_success && uninstall => {
                "部分内容未能删除，详情见日志。"
            }
            (Page::Done, true) if !self.done_success && update => "已回滚。",
            (Page::Done, false) if !self.done_success && update => "Changes were rolled back.",
            (Page::Done, true) if !self.done_success => "已回滚。",
            (Page::Done, false) if !self.done_success && uninstall => {
                "Some items could not be removed; see the log."
            }
            (Page::Done, false) if !self.done_success => "Changes were rolled back.",
            _ => "",
        };
        set_text(self.control(IDC_SUBTITLE), subtitle);
        self.refresh_steps();

        let back = self.control(IDC_BACK);
        let next = self.control(IDC_NEXT);
        let cancel = self.control(IDC_CANCEL);
        unsafe {
            let _ = ShowWindow(
                back,
                match page {
                    Page::Welcome | Page::Installing | Page::Done => SW_HIDE,
                    _ => SW_SHOW,
                },
            );
            let _ = ShowWindow(
                cancel,
                match page {
                    Page::Installing | Page::Done => SW_HIDE,
                    _ => SW_SHOW,
                },
            );
            if self.data.passive {
                let _ = ShowWindow(back, SW_HIDE);
                let _ = ShowWindow(cancel, SW_HIDE);
                let _ = ShowWindow(next, SW_HIDE);
            }
            let _ = EnableWindow(
                next,
                page != Page::Installing
                    && (page != Page::License || is_checked(self.control(IDC_AGREE))),
            );
        }
        layout_footer(self, page);
        set_text(back, &self.s("back"));
        set_text(cancel, &self.s("cancel"));
        set_text(
            next,
            &match page {
                Page::Welcome if uninstall => self.s("uninstall"),
                Page::Welcome if repair => self.s("repair"),
                Page::Welcome if update && self.update_up_to_date() => self.s("finish"),
                Page::Welcome if update => self.s("update"),
                Page::Directory => self.s("install"),
                Page::Done => self.s("finish"),
                _ => self.s("next"),
            },
        );
        self.def_id = IDC_NEXT;
        if matches!(page, Page::Welcome | Page::Done) {
            unsafe {
                let _ = SetFocus(next);
            }
        }
        // Transparent statics need the parent background repainted
        // under them when the page (and its card) changes.
        unsafe {
            let _ = RedrawWindow(
                self.main,
                None,
                HRGN::default(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn next_page(&mut self) {
        match self.page {
            Page::Welcome if self.is_uninstall() => {
                let keep = is_checked(self.control(IDC_KEEP_DATA));
                self.start_work(WizardRequest::Uninstall {
                    keep_user_data: keep,
                });
            }
            Page::Welcome if self.is_update() => {
                if self.update_up_to_date() {
                    self.close();
                    return;
                }
                // Prompt to close the running app first; rechecked
                // here so closing it and clicking again proceeds.
                let main_exe = if self.data.main_exe.is_empty() {
                    None
                } else {
                    Some(self.data.main_exe.as_str())
                };
                if engine::main_process_running(
                    std::path::Path::new(&self.data.default_dir),
                    main_exe,
                ) {
                    let msg = if self.zh() {
                        format!("{} 正在运行，请先关闭它，再点击更新。", self.data.app_name)
                    } else {
                        format!(
                            "{} is running. Close it, then click Update again.",
                            self.data.app_name
                        )
                    };
                    let msg_w = wide(&msg);
                    let title_w = wide(&self.data.app_name);
                    unsafe {
                        MessageBoxW(
                            self.main,
                            PCWSTR(msg_w.as_ptr()),
                            PCWSTR(title_w.as_ptr()),
                            MB_OK | MB_ICONWARNING,
                        );
                    }
                    return;
                }
                self.start_work(WizardRequest::Update);
            }
            Page::Welcome if self.is_repair() => {
                self.start_work(WizardRequest::Repair);
            }
            Page::Welcome => {
                if self.has_license() {
                    self.show_page(Page::License);
                } else if self.has_scope_page() {
                    self.show_page(Page::Scope);
                } else {
                    self.show_page(Page::Components);
                }
            }
            Page::License => {
                if is_checked(self.control(IDC_AGREE)) {
                    if self.has_scope_page() {
                        self.show_page(Page::Scope);
                    } else {
                        self.show_page(Page::Components);
                    }
                }
            }
            Page::Scope => {
                // Directory follows the scope unless hand-edited.
                let dir_edit = self.control(IDC_DIR_EDIT);
                let current = text_of(dir_edit);
                let (from, to) = if self.chosen_scope() == "user" {
                    (&self.data.machine_dir, &self.data.user_dir)
                } else {
                    (&self.data.user_dir, &self.data.machine_dir)
                };
                if current == *from || current == self.data.default_dir {
                    if !to.is_empty() {
                        set_text(dir_edit, to);
                    }
                }
                self.show_page(Page::Components);
            }
            Page::Components => {
                if self.data.custom_pages.is_empty() {
                    self.show_page(Page::Directory);
                } else {
                    self.show_custom_page(0);
                }
            }
            Page::Custom => {
                if !self.capture_custom_answer(true) {
                    return;
                }
                if self.custom_index + 1 < self.data.custom_pages.len() {
                    self.show_custom_page(self.custom_index + 1);
                } else {
                    self.show_page(Page::Directory);
                }
            }
            Page::Directory => self.start_install(),
            Page::Installing => {}
            Page::Done => {
                self.launch_if_requested();
                self.close();
            }
        }
    }

    fn prev_page(&mut self) {
        match self.page {
            Page::License => self.show_page(Page::Welcome),
            Page::Scope => {
                if self.has_license() {
                    self.show_page(Page::License);
                } else {
                    self.show_page(Page::Welcome);
                }
            }
            Page::Components => {
                if self.has_scope_page() {
                    self.show_page(Page::Scope);
                } else if self.has_license() {
                    self.show_page(Page::License);
                } else {
                    self.show_page(Page::Welcome);
                }
            }
            Page::Custom => {
                self.capture_custom_answer(false);
                if self.custom_index > 0 {
                    self.show_custom_page(self.custom_index - 1);
                } else {
                    self.show_page(Page::Components);
                }
            }
            Page::Directory => {
                if self.data.custom_pages.is_empty() {
                    self.show_page(Page::Components);
                } else {
                    self.show_custom_page(self.data.custom_pages.len() - 1);
                }
            }
            _ => {}
        }
    }

    /// Show custom page `index`, filling the shared controls from
    /// the page declaration and any answer already given.
    fn show_custom_page(&mut self, index: usize) {
        let Some(page) = self.data.custom_pages.get(index).cloned() else {
            self.show_page(Page::Directory);
            return;
        };
        self.custom_index = index;
        set_text(self.control(IDC_CUSTOM_BODY), &page.body);
        let answer = self.answers.get(&page.id).cloned();
        if page.kind == "text" {
            let value = match &answer {
                Some(AnswerValue::Text(text)) => text.clone(),
                _ => page.default_value.clone(),
            };
            set_text(self.control(IDC_CUSTOM_TEXT), &value);
        }
        for i in 0..MAX_CUSTOM_OPTIONS {
            let option = page.options.get(i);
            let control = self.control(IDC_CUSTOM_OPTION_BASE + i as i32);
            let desc = self.control(IDC_CUSTOM_DESC_BASE + i as i32);
            if let Some(option) = option {
                set_text(control, &option.label);
                set_text(desc, &option.description);
                // Checkbox and radio rows share controls; swap the
                // button style per page kind. The first radio
                // starts the group so arrow keys move within it.
                unsafe {
                    let style = GetWindowLongPtrW(control, GWL_STYLE);
                    let kind_bits = if page.kind == "radio" {
                        BS_AUTORADIOBUTTON as isize
                    } else {
                        BS_AUTOCHECKBOX as isize
                    };
                    let group = if page.kind == "radio" && i == 0 {
                        WS_GROUP.0 as isize
                    } else {
                        0
                    };
                    SetWindowLongPtrW(
                        control,
                        GWL_STYLE,
                        (style & !0x0f & !(WS_GROUP.0 as isize)) | kind_bits | group,
                    );
                }
                let checked = match (&page.kind[..], &answer) {
                    ("checkbox", Some(AnswerValue::Choices(choices))) => {
                        choices.contains(&option.id)
                    }
                    ("radio", Some(AnswerValue::Text(choice))) => choice == &option.id,
                    ("checkbox", _) => option.default,
                    ("radio", _) => page.default_value == option.id || option.default,
                    _ => false,
                };
                set_checked(control, checked);
            }
        }
        self.show_page(Page::Custom);
        // show_page shows every Custom control; hide the rows this
        // page does not use.
        unsafe {
            let _ = ShowWindow(
                self.control(IDC_CUSTOM_TEXT),
                if page.kind == "text" {
                    SW_SHOW
                } else {
                    SW_HIDE
                },
            );
            // Rows share the card space under the body text;
            // descriptions only fit when rows are tall enough.
            let count = page.options.len().max(1) as i32;
            let row_h = ((CONTENT_BOTTOM - (CONTENT_TOP + 52)) / count).clamp(24, 38);
            for i in 0..MAX_CUSTOM_OPTIONS {
                let y = CONTENT_TOP + 52 + i as i32 * row_h;
                let _ = SetWindowPos(
                    self.control(IDC_CUSTOM_OPTION_BASE + i as i32),
                    HWND::default(),
                    INNER_X,
                    y,
                    INNER_W,
                    22,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = SetWindowPos(
                    self.control(IDC_CUSTOM_DESC_BASE + i as i32),
                    HWND::default(),
                    INNER_X + 24,
                    y + 22,
                    INNER_W - 24,
                    16,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let visible = page.options.get(i).is_some()
                    && matches!(page.kind.as_str(), "checkbox" | "radio");
                let _ = ShowWindow(
                    self.control(IDC_CUSTOM_OPTION_BASE + i as i32),
                    if visible { SW_SHOW } else { SW_HIDE },
                );
                let has_desc = visible
                    && row_h >= 36
                    && page
                        .options
                        .get(i)
                        .map(|o| !o.description.is_empty())
                        .unwrap_or(false);
                let _ = ShowWindow(
                    self.control(IDC_CUSTOM_DESC_BASE + i as i32),
                    if has_desc { SW_SHOW } else { SW_HIDE },
                );
            }
        }
    }

    /// Read the current custom page's controls into `answers`.
    /// With `validate`, a required text/radio page without an
    /// answer shows a message and returns false (stay on page).
    fn capture_custom_answer(&mut self, validate: bool) -> bool {
        let Some(page) = self.data.custom_pages.get(self.custom_index).cloned() else {
            return true;
        };
        let answer = match page.kind.as_str() {
            "text" => AnswerValue::Text(text_of(self.control(IDC_CUSTOM_TEXT)).trim().to_string()),
            "checkbox" => AnswerValue::Choices(
                page.options
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| is_checked(self.control(IDC_CUSTOM_OPTION_BASE + *i as i32)))
                    .map(|(_, option)| option.id.clone())
                    .collect(),
            ),
            "radio" => AnswerValue::Text(
                page.options
                    .iter()
                    .enumerate()
                    .find(|(i, _)| is_checked(self.control(IDC_CUSTOM_OPTION_BASE + *i as i32)))
                    .map(|(_, option)| option.id.clone())
                    .unwrap_or_default(),
            ),
            _ => return true, // info pages carry no answer
        };
        if validate && page.required {
            let satisfied = match &answer {
                AnswerValue::Text(text) => !text.trim().is_empty(),
                AnswerValue::Choices(choices) => !choices.is_empty(),
            };
            if !satisfied {
                let msg = if self.zh() {
                    "这一页需要填写后才能继续。"
                } else {
                    "This page needs an answer before continuing."
                };
                let msg_w = wide(msg);
                let title_w = wide(&self.data.app_name);
                unsafe {
                    MessageBoxW(
                        self.main,
                        PCWSTR(msg_w.as_ptr()),
                        PCWSTR(title_w.as_ptr()),
                        MB_OK | MB_ICONERROR,
                    );
                }
                return false;
            }
        }
        self.answers.insert(page.id.clone(), answer);
        true
    }

    fn cancel(&mut self) {
        if self.page != Page::Installing && self.page != Page::Done {
            self.exit_code = 0; // cancelled before install
            self.close();
        }
    }

    fn close(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.main);
        }
    }

    fn launch_if_requested(&self) {
        if !self.done_success
            || !is_safe_relative(&self.data.main_exe)
            || !is_checked(self.control(IDC_LAUNCH_AFTER))
        {
            return;
        }
        let exe = Path::new(&self.installed_dir).join(&self.data.main_exe);
        let exe_w = wide(&exe.to_string_lossy());
        let dir_w = wide(&self.installed_dir);
        let verb_w = wide("open");
        unsafe {
            let _ = ShellExecuteW(
                self.main,
                PCWSTR(verb_w.as_ptr()),
                PCWSTR(exe_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR(dir_w.as_ptr()),
                SW_SHOWNORMAL,
            );
        }
    }

    fn start_install(&mut self) {
        let dir = text_of(self.control(IDC_DIR_EDIT)).trim().to_string();
        let looks_absolute = (dir.len() >= 3
            && dir.as_bytes()[1] == b':'
            && (dir.as_bytes()[2] == b'\\' || dir.as_bytes()[2] == b'/'))
            || dir.starts_with("\\\\");
        if !looks_absolute {
            let msg = if self.zh() {
                "请输入完整的安装目录路径，例如 C:\\Program Files\\App。"
            } else {
                "Enter a full install folder path, e.g. C:\\Program Files\\App."
            };
            let msg_w = wide(msg);
            let title_w = wide(&self.data.app_name);
            unsafe {
                MessageBoxW(
                    self.main,
                    PCWSTR(msg_w.as_ptr()),
                    PCWSTR(title_w.as_ptr()),
                    MB_OK | MB_ICONERROR,
                );
            }
            return;
        }
        let mut components: Vec<String> = self
            .component_checks
            .iter()
            .filter(|(_, hwnd)| is_checked(*hwnd))
            .map(|(id, _)| id.clone())
            .collect();
        // Components beyond the visible rows keep their defaults.
        for c in self.data.components.iter().skip(MAX_COMPONENT_ROWS) {
            if (c.required || c.default) && !components.contains(&c.id) {
                components.push(c.id.clone());
            }
        }
        let request = InstallRequest {
            dir,
            components,
            desktop_shortcut: self.data.has_desktop_shortcut
                && is_checked(self.control(IDC_DESKTOP_SHORTCUT)),
            start_menu_shortcut: self.data.has_start_menu_shortcut
                && is_checked(self.control(IDC_START_MENU_SHORTCUT)),
            allow_downgrade: false, // coordinator fills this in
            answers: self.answers.clone(),
            scope: self.chosen_scope(),
        };
        self.start_work(WizardRequest::Install(request));
    }

    fn start_work(&mut self, request: WizardRequest) {
        self.show_page(Page::Installing);
        self.progress_start = Some(std::time::Instant::now());
        self.display_percent = 0.0;
        self.target_percent = 0;
        self.stage_queue.clear();
        self.pending_finish = false;
        self.shown_percent = -1;
        if let Some(install_fn) = self.install_fn.take() {
            let (tx, rx) = channel::<Outbound>();
            self.rx = Some(rx);
            std::thread::spawn(move || install_fn(request, tx));
            unsafe {
                SetTimer(self.main, TIMER_ID, 50, None);
            }
        }
    }

    fn poll_install_events(&mut self) {
        // Drain every queued event first: progress only moves the
        // target (display smoothing below decides what is shown),
        // log lines append immediately, done/error arm the pending
        // finish instead of jumping straight to the done page.
        if let Some(rx) = &self.rx {
            loop {
                match rx.try_recv() {
                    Ok(Outbound::Progress {
                        percent, message, ..
                    }) => {
                        let percent = percent.min(100);
                        self.target_percent = self.target_percent.max(percent);
                        if !message.trim().is_empty() {
                            self.stage_queue.push_back((percent, message));
                        }
                    }
                    Ok(Outbound::Log { message }) => {
                        let log = self.control(IDC_LOG_EDIT);
                        let line = wide(&format!("{message}\r\n"));
                        unsafe {
                            SendMessageW(log, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1));
                            SendMessageW(
                                log,
                                EM_REPLACESEL,
                                WPARAM(0),
                                LPARAM(line.as_ptr() as isize),
                            );
                        }
                    }
                    Ok(Outbound::Done {
                        exit_code,
                        installed_dir,
                    }) => {
                        self.exit_code = exit_code;
                        self.finished = true;
                        self.done_success = exit_code == 0;
                        self.installed_dir = installed_dir.clone();
                        if self.done_success {
                            self.target_percent = 100;
                        }
                        let key = if self.is_uninstall() {
                            "uninstall_done_body"
                        } else if self.is_repair() {
                            "done_body"
                        } else if self.is_update() {
                            "update_done_body"
                        } else {
                            "done_body"
                        };
                        let body = self.fill_all(&self.s(key), &installed_dir);
                        set_text(self.control(IDC_BODY), &body);
                        self.pending_finish = true;
                    }
                    Ok(Outbound::Error { exit_code, message }) => {
                        self.exit_code = exit_code;
                        self.finished = true;
                        self.done_success = false;
                        let body = if self.is_update() {
                            if self.zh() {
                                format!("更新失败（已回滚）：{message}")
                            } else {
                                format!("Update failed (rolled back): {message}")
                            }
                        } else {
                            match (self.is_uninstall(), self.zh()) {
                                (true, true) => format!("卸载失败：{message}"),
                                (true, false) => format!("Uninstall failed: {message}"),
                                (false, true) => format!("安装失败（已回滚）：{message}"),
                                (false, false) => {
                                    format!("Installation failed (rolled back): {message}")
                                }
                            }
                        };
                        set_text(self.control(IDC_BODY), &body);
                        self.pending_finish = true;
                    }
                    Ok(_) => {} // init/unknown: not expected here, ignore
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        if !self.finished {
                            self.exit_code = 1;
                            self.finished = true;
                            self.done_success = false;
                            let body = if self.zh() {
                                "安装进程意外结束。".to_string()
                            } else {
                                "The install process ended unexpectedly.".to_string()
                            };
                            set_text(self.control(IDC_BODY), &body);
                            self.pending_finish = true;
                        }
                        break;
                    }
                }
            }
        }
        self.advance_progress_display();
    }

    /// One smoothing tick (50ms timer): displayed percent moves
    /// toward the real target, capped by the time ceiling
    /// elapsed/min_progress_ms so a fast install still sweeps the
    /// full range over the minimum display time; a slow install is
    /// governed by real progress and adds no wait. Stage text follows
    /// the displayed percent so each file/stage line stays readable.
    fn advance_progress_display(&mut self) {
        let Some(start) = self.progress_start else {
            return;
        };
        let elapsed_ms = start.elapsed().as_millis() as f64;
        let min_ms = self.data.min_progress_ms as f64;
        let ceiling = if min_ms > 0.0 {
            (elapsed_ms / min_ms * 100.0).min(100.0)
        } else {
            100.0
        };
        let cap = (self.target_percent as f64).min(ceiling);
        if self.display_percent < cap {
            // Ease toward the cap, but never slower than the ceiling
            // sweep itself (cap grows ~1.4%/tick at 3500ms).
            let step = ((cap - self.display_percent) * 0.35).max(1.5);
            self.display_percent = (self.display_percent + step).min(cap);
        }
        let shown = self.display_percent.floor() as i32;
        if shown != self.shown_percent {
            self.shown_percent = shown;
            unsafe {
                SendMessageW(
                    self.control(IDC_PROGRESS),
                    PBM_SETPOS,
                    WPARAM(shown as usize),
                    LPARAM(0),
                );
            }
            set_text(self.control(IDC_PERCENT), &format!("{shown}%"));
            unsafe {
                let _ = InvalidateRect(self.control(IDC_PERCENT), None, true);
            }
        }
        let mut stage: Option<String> = None;
        while let Some((percent, _)) = self.stage_queue.front() {
            if (*percent as f64) <= self.display_percent + 0.5 {
                stage = self.stage_queue.pop_front().map(|(_, m)| m);
            } else {
                break;
            }
        }
        if let Some(message) = stage {
            set_text(self.control(IDC_STATUS), &message);
            unsafe {
                let _ = InvalidateRect(self.control(IDC_STATUS), None, true);
            }
        }
        if self.pending_finish
            && elapsed_ms >= min_ms
            && (!self.done_success || self.display_percent >= 99.5)
        {
            self.display_percent = 100.0;
            self.pending_finish = false;
            self.finish_installing();
        }
    }

    fn finish_installing(&mut self) {
        unsafe {
            let _ = KillTimer(self.main, TIMER_ID);
        }
        if self.data.passive {
            // No finish page in passive mode.
            self.close();
            return;
        }
        self.show_page(Page::Done);
    }

    fn open_update_notes(&mut self) {
        let Some(url) = self
            .data
            .update
            .as_ref()
            .map(|u| u.notes_url.clone())
            .filter(|u| !u.is_empty())
        else {
            return;
        };
        let url_w = wide(&url);
        let verb_w = wide("open");
        unsafe {
            let _ = ShellExecuteW(
                self.main,
                PCWSTR(verb_w.as_ptr()),
                PCWSTR(url_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn browse_for_folder(&mut self) {
        let title = self.s("dir_title");
        let title_w = wide(&title);
        let mut display = [0u16; 260];
        let info = BROWSEINFOW {
            hwndOwner: self.main,
            pszDisplayName: PWSTR(display.as_mut_ptr()),
            lpszTitle: PCWSTR(title_w.as_ptr()),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            ..Default::default()
        };
        unsafe {
            let pidl = SHBrowseForFolderW(&info);
            if !pidl.is_null() {
                let mut path = [0u16; 260];
                if SHGetPathFromIDListW(pidl, &mut path).as_bool() {
                    let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                    let chosen = String::from_utf16_lossy(&path[..len]);
                    // Append the app folder if the user picked a parent
                    // that does not already end with the app name.
                    let dir = if chosen
                        .trim_end_matches('\\')
                        .to_lowercase()
                        .ends_with(&self.data.app_name.to_lowercase())
                    {
                        chosen
                    } else {
                        format!("{}\\{}", chosen.trim_end_matches('\\'), self.data.app_name)
                    };
                    set_text(self.control(IDC_DIR_EDIT), &dir);
                }
                CoTaskMemFree(Some(pidl as *const _));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_control(
    state: &mut State,
    page: Option<Page>,
    class: &str,
    text: &str,
    style: WINDOW_STYLE,
    font: FontKind,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: i32,
) -> HWND {
    let class_w = wide(class);
    let text_w = wide(text);
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_w.as_ptr()),
            PCWSTR(text_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | style,
            x,
            y,
            w,
            h,
            state.main,
            HMENU(id as isize as *mut _),
            GetModuleHandleW(PCWSTR::null()).unwrap_or_default(),
            None,
        )
        .unwrap_or_default()
    };
    set_font(hwnd, state.fonts.get(font));
    state.controls.insert(id, hwnd);
    if let Some(page) = page {
        state.page_controls.push((page, hwnd));
    }
    hwnd
}

// STATIC alignment styles (not exported as constants by windows 0.58).
const SS_CENTER: u32 = 0x0000_0001;
const SS_RIGHT: u32 = 0x0000_0002;

fn set_edit_margins(hwnd: HWND, px: i32) {
    // EM_SETMARGINS: wParam EC_LEFTMARGIN|EC_RIGHTMARGIN (1|2),
    // lParam low word = left, high word = right.
    unsafe {
        SendMessageW(
            hwnd,
            EM_SETMARGINS,
            WPARAM(0x0001 | 0x0002),
            LPARAM(((px as isize) << 16) | (px as isize & 0xffff)),
        );
    }
}

fn create_controls(state: &mut State) {
    // Header: centred app name and version/publisher under the tile
    // paint() draws; then the horizontal step indicator (marker
    // circle above a small label, six 100px cells centred as a group).
    let app_name = state.data.app_name.clone();
    create_control(
        state,
        None,
        "STATIC",
        &app_name,
        WINDOW_STYLE(SS_CENTER),
        FontKind::Title,
        CARD_X,
        TILE_Y + TILE_SIZE + 4,
        CARD_W,
        30,
        IDC_HEADER_APP,
    );
    let meta = if state.data.publisher.is_empty() {
        state.data.version.clone()
    } else {
        format!("{} · {}", state.data.version, state.data.publisher)
    };
    create_control(
        state,
        None,
        "STATIC",
        &meta,
        WINDOW_STYLE(SS_CENTER),
        FontKind::Small,
        CARD_X,
        TILE_Y + TILE_SIZE + 34,
        CARD_W,
        18,
        IDC_HEADER_META,
    );
    let steps = state.step_names();
    let cell_w = state.step_cell_w();
    for (i, name) in steps.iter().enumerate() {
        let cell_x = STEP_X0 + i as i32 * cell_w;
        // Marker statics keep their IDs and glyph text for
        // automation but must not paint: the main window is
        // WS_CLIPCHILDREN, so a visible marker rectangle clips the
        // circle paint() draws underneath it, leaving only the arc
        // outside the rectangle (seen on real hardware). Zero size
        // at the circle centre plus SW_HIDE; draw_steps() paints
        // the number/check glyph itself.
        let marker = create_control(
            state,
            None,
            "STATIC",
            &(i + 1).to_string(),
            WINDOW_STYLE(SS_CENTER),
            FontKind::Small,
            cell_x + cell_w / 2,
            STEP_MARKER_Y + STEP_MARKER_SIZE / 2,
            0,
            0,
            IDC_STEP_MARKER_BASE + i as i32,
        );
        unsafe {
            let _ = ShowWindow(marker, SW_HIDE);
        }
        create_control(
            state,
            None,
            "STATIC",
            name,
            WINDOW_STYLE(SS_CENTER),
            FontKind::Small,
            cell_x,
            STEP_LABEL_Y,
            cell_w,
            18,
            IDC_STEP_LABEL_BASE + i as i32,
        );
    }

    // Card header: page title and subtitle inside the centred card.
    create_control(
        state,
        None,
        "STATIC",
        "",
        WINDOW_STYLE(0),
        FontKind::App,
        INNER_X,
        TITLE_Y,
        INNER_W,
        26,
        IDC_TITLE,
    );
    create_control(
        state,
        None,
        "STATIC",
        "",
        WINDOW_STYLE(0),
        FontKind::Small,
        INNER_X,
        SUBTITLE_Y,
        INNER_W,
        18,
        IDC_SUBTITLE,
    );

    // Welcome / uninstall confirm: body text + information rows,
    // all inside the card. Uninstall rows are tighter to leave room
    // for the keep-user-data checkbox under them.
    let uninstall = state.is_uninstall();
    let update = state.is_update();
    let repair = state.is_repair();
    let mut welcome = if repair {
        state.fill(&state.s("repair_body"), "")
    } else if update {
        if state.update_up_to_date() {
            if state.zh() {
                format!("已是最新版本 {}。", state.data.version)
            } else {
                format!("{} is already the latest version.", state.data.version)
            }
        } else {
            state.fill_all(&state.s("update_body"), "")
        }
    } else {
        state.fill(
            &state.s(if uninstall {
                "uninstall_body"
            } else {
                "welcome_body"
            }),
            "",
        )
    };
    if update
        && state
            .data
            .update
            .as_ref()
            .map(|u| u.running_app)
            .unwrap_or(false)
        && !state.update_up_to_date()
    {
        welcome.push_str(if state.zh() {
            "\n更新前请先关闭正在运行的应用。"
        } else {
            "\nClose the running app before updating."
        });
    }
    if update
        && state
            .data
            .update
            .as_ref()
            .map(|u| u.mandatory)
            .unwrap_or(false)
    {
        welcome.push('\n');
        welcome.push_str(&state.s("mandatory_update_body"));
    }
    if !update && !uninstall && !repair && !state.data.existing_version.is_empty() {
        welcome.push('\n');
        welcome.push_str(&state.fill_all(&state.s("existing_version"), ""));
    }
    create_control(
        state,
        Some(Page::Welcome),
        "STATIC",
        &welcome,
        WINDOW_STYLE(0),
        FontKind::Body,
        INNER_X,
        CONTENT_TOP,
        INNER_W,
        40,
        IDC_WELCOME_BODY,
    );
    let (labels, size_text) = if update {
        if state.zh() {
            (
                ["已安装版本", "新版本", "发布者", "安装目录"],
                String::new(),
            )
        } else {
            (
                ["Installed", "New version", "Publisher", "Install folder"],
                String::new(),
            )
        }
    } else if state.zh() {
        (
            ["版本", "发布者", "预计占用", "默认目录"],
            if state.data.install_size_bytes > 0 {
                format_size(state.data.install_size_bytes)
            } else {
                "—".to_string()
            },
        )
    } else {
        (
            ["Version", "Publisher", "Size on disk", "Default folder"],
            if state.data.install_size_bytes > 0 {
                format_size(state.data.install_size_bytes)
            } else {
                "—".to_string()
            },
        )
    };
    let values = if update {
        let new_version = state
            .data
            .update
            .as_ref()
            .map(|u| u.new_version.clone())
            .unwrap_or_default();
        [
            state.data.version.clone(),
            new_version,
            if state.data.publisher.is_empty() {
                "—".to_string()
            } else {
                state.data.publisher.clone()
            },
            state.data.default_dir.clone(),
        ]
    } else {
        [
            state.data.version.clone(),
            if state.data.publisher.is_empty() {
                "—".to_string()
            } else {
                state.data.publisher.clone()
            },
            size_text,
            state.data.default_dir.clone(),
        ]
    };
    let (row_start, row_step) = if uninstall || update || repair {
        (52, 30)
    } else {
        (52, 36)
    };
    for i in 0..4 {
        let y = CONTENT_TOP + row_start + i as i32 * row_step;
        create_control(
            state,
            Some(Page::Welcome),
            "STATIC",
            labels[i],
            WINDOW_STYLE(0),
            FontKind::Small,
            INNER_X,
            y + 2,
            104,
            20,
            IDC_INFO_LABEL_BASE + i as i32,
        );
        create_control(
            state,
            Some(Page::Welcome),
            "STATIC",
            &values[i],
            WINDOW_STYLE(0),
            FontKind::Body,
            INNER_X + 116,
            y,
            INNER_W - 116,
            28,
            IDC_INFO_VALUE_BASE + i as i32,
        );
    }

    if uninstall {
        let keep_label = state.s("keep_user_data");
        create_control(
            state,
            Some(Page::Welcome),
            "BUTTON",
            &keep_label,
            WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
            FontKind::Body,
            INNER_X,
            CONTENT_TOP + 46 + 4 * 30 + 2,
            INNER_W,
            22,
            IDC_KEEP_DATA,
        );
    }

    if update
        && state
            .data
            .update
            .as_ref()
            .map(|u| !u.notes_url.is_empty())
            .unwrap_or(false)
    {
        let notes_label = state.s("update_notes");
        create_control(
            state,
            Some(Page::Welcome),
            "BUTTON",
            &notes_label,
            WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP,
            FontKind::Body,
            INNER_X,
            CONTENT_TOP + 52 + 4 * 30 + 2,
            160,
            32,
            IDC_UPDATE_NOTES,
        );
    }

    // License: bordered text field plus an agree checkbox pinned
    // below it (same gate as the WinUI front end: Next stays
    // disabled until the box is checked, however long the text is).
    let license = state.data.license_text.replace('\n', "\r\n");
    let license_edit = create_control(
        state,
        Some(Page::License),
        "EDIT",
        &license,
        WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32)
            | WS_BORDER
            | WS_VSCROLL
            | WS_TABSTOP,
        FontKind::Body,
        INNER_X,
        CONTENT_TOP,
        INNER_W,
        CONTENT_BOTTOM - CONTENT_TOP - 34,
        IDC_LICENSE_EDIT,
    );
    set_edit_margins(license_edit, 12);
    let agree_label = if state.zh() {
        "我已阅读并同意上述许可协议"
    } else {
        "I have read and agree to the license agreement"
    };
    create_control(
        state,
        Some(Page::License),
        "BUTTON",
        agree_label,
        WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        FontKind::Body,
        INNER_X,
        CONTENT_BOTTOM - 22,
        INNER_W,
        22,
        IDC_AGREE,
    );

    // Scope page (both-policy packages): two radio choices with
    // plain-language consequences; directory follows the choice.
    if state.has_scope_page() {
        let user_label = state.s("scope_user");
        let user_body = state.s("scope_user_body");
        let machine_label = state.s("scope_machine");
        let machine_body = state.s("scope_machine_body");
        let user_radio = create_control(
            state,
            Some(Page::Scope),
            "BUTTON",
            &user_label,
            WINDOW_STYLE((0x0009) as u32) | WS_TABSTOP | WS_GROUP,
            FontKind::Body,
            INNER_X,
            CONTENT_TOP,
            INNER_W,
            24,
            IDC_SCOPE_USER,
        );
        create_control(
            state,
            Some(Page::Scope),
            "STATIC",
            &user_body,
            WINDOW_STYLE(0),
            FontKind::Small,
            INNER_X + 24,
            CONTENT_TOP + 26,
            INNER_W - 24,
            20,
            IDC_SCOPE_USER_BODY,
        );
        let machine_radio = create_control(
            state,
            Some(Page::Scope),
            "BUTTON",
            &machine_label,
            WINDOW_STYLE((0x0009) as u32) | WS_TABSTOP,
            FontKind::Body,
            INNER_X,
            CONTENT_TOP + 64,
            INNER_W,
            24,
            IDC_SCOPE_MACHINE,
        );
        create_control(
            state,
            Some(Page::Scope),
            "STATIC",
            &machine_body,
            WINDOW_STYLE(0),
            FontKind::Small,
            INNER_X + 24,
            CONTENT_TOP + 90,
            INNER_W - 24,
            20,
            IDC_SCOPE_MACHINE_BODY,
        );
        if state.data.default_scope == "machine" {
            set_checked(machine_radio, true);
        } else {
            set_checked(user_radio, true);
        }
    }

    // Components: one column for up to three, two columns beyond
    // that, so ten components plus the shortcut block still fit the
    // card. Title checkbox, muted description (only when rows are
    // tall enough), right-aligned size.
    let components = state.data.components.clone();
    let visible = components.len().min(MAX_COMPONENT_ROWS);
    let cols: i32 = if visible <= 3 { 1 } else { 2 };
    let rows = if visible == 0 {
        0
    } else {
        (visible as i32 + cols - 1) / cols
    };
    // Content area is 192 tall; the shortcut block needs 54 of it
    // (gap + label + one checkbox row), leaving 138 for the rows.
    let row_h = if rows == 0 {
        28
    } else {
        (138 / rows).clamp(24, 56)
    };
    let col_w = if cols == 1 {
        INNER_W
    } else {
        (INNER_W - 16) / 2
    };
    for (i, c) in components.iter().take(MAX_COMPONENT_ROWS).enumerate() {
        let col = i as i32 % cols;
        let row = i as i32 / cols;
        let x = INNER_X + col * (col_w + 16);
        let y = CONTENT_TOP + row * row_h;
        let check_w = if c.size_bytes > 0 { col_w - 68 } else { col_w };
        let hwnd = create_control(
            state,
            Some(Page::Components),
            "BUTTON",
            &c.title,
            WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
            FontKind::Body,
            x,
            y,
            check_w,
            22,
            IDC_COMPONENT_BASE + i as i32,
        );
        set_checked(hwnd, c.default);
        if c.required {
            unsafe {
                let _ = EnableWindow(hwnd, false);
            }
        }
        state.component_checks.push((c.id.clone(), hwnd));
        if row_h >= 40 && !c.description.is_empty() {
            create_control(
                state,
                Some(Page::Components),
                "STATIC",
                &c.description,
                WINDOW_STYLE(0),
                FontKind::Small,
                x + 24,
                y + 23,
                col_w - 24,
                16,
                IDC_COMPONENT_DESC_BASE + i as i32,
            );
        }
        if c.size_bytes > 0 {
            create_control(
                state,
                Some(Page::Components),
                "STATIC",
                &format_size(c.size_bytes),
                WINDOW_STYLE(SS_RIGHT),
                FontKind::Small,
                x + col_w - 64,
                y + 2,
                64,
                20,
                IDC_COMPONENT_SIZE_BASE + i as i32,
            );
        }
    }
    let mut y = CONTENT_TOP + rows * row_h;
    if components.is_empty() {
        let text = if state.zh() {
            "没有可选组件。"
        } else {
            "No optional components."
        };
        create_control(
            state,
            Some(Page::Components),
            "STATIC",
            text,
            WINDOW_STYLE(0),
            FontKind::Body,
            INNER_X,
            y,
            INNER_W,
            22,
            IDC_COMPONENTS_EMPTY,
        );
        y += 36;
    } else {
        y += 6;
    }
    let (shortcut_label, desktop_label, start_label) = if state.zh() {
        ("快捷方式", "创建桌面快捷方式", "创建开始菜单快捷方式")
    } else {
        (
            "Shortcuts",
            "Create desktop shortcut",
            "Create Start menu shortcut",
        )
    };
    create_control(
        state,
        Some(Page::Components),
        "STATIC",
        shortcut_label,
        WINDOW_STYLE(0),
        FontKind::BodySemibold,
        INNER_X,
        y,
        INNER_W,
        20,
        IDC_SHORTCUT_LABEL,
    );
    let shortcut_w = (INNER_W - 16) / 2;
    let desktop = create_control(
        state,
        Some(Page::Components),
        "BUTTON",
        desktop_label,
        WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        FontKind::Body,
        INNER_X,
        y + 24,
        shortcut_w,
        22,
        IDC_DESKTOP_SHORTCUT,
    );
    set_checked(desktop, state.data.has_desktop_shortcut);
    unsafe {
        let _ = EnableWindow(desktop, state.data.has_desktop_shortcut);
    }
    let start_menu = create_control(
        state,
        Some(Page::Components),
        "BUTTON",
        start_label,
        WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        FontKind::Body,
        INNER_X + shortcut_w + 16,
        y + 24,
        shortcut_w,
        22,
        IDC_START_MENU_SHORTCUT,
    );
    set_checked(start_menu, state.data.has_start_menu_shortcut);
    unsafe {
        let _ = EnableWindow(start_menu, state.data.has_start_menu_shortcut);
    }

    // Custom pages: body text, a text field and up to
    // MAX_CUSTOM_OPTIONS option rows, shared by every page and
    // filled in show_custom_page.
    create_control(
        state,
        Some(Page::Custom),
        "STATIC",
        "",
        WINDOW_STYLE(0),
        FontKind::Body,
        INNER_X,
        CONTENT_TOP,
        INNER_W,
        44,
        IDC_CUSTOM_BODY,
    );
    let custom_text = create_control(
        state,
        Some(Page::Custom),
        "EDIT",
        "",
        WS_BORDER | WS_TABSTOP,
        FontKind::Body,
        INNER_X,
        CONTENT_TOP + 56,
        INNER_W,
        34,
        IDC_CUSTOM_TEXT,
    );
    set_edit_margins(custom_text, 8);
    for i in 0..MAX_CUSTOM_OPTIONS {
        let y = CONTENT_TOP + 52 + i as i32 * 34;
        create_control(
            state,
            Some(Page::Custom),
            "BUTTON",
            "",
            WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
            FontKind::Body,
            INNER_X,
            y,
            INNER_W,
            22,
            IDC_CUSTOM_OPTION_BASE + i as i32,
        );
        create_control(
            state,
            Some(Page::Custom),
            "STATIC",
            "",
            WINDOW_STYLE(0),
            FontKind::Small,
            INNER_X + 24,
            y + 22,
            INNER_W - 24,
            16,
            IDC_CUSTOM_DESC_BASE + i as i32,
        );
    }

    // Directory: label, path field + browse, size and note below a
    // divider paint() draws inside the card.
    let dir_label = if state.zh() {
        "安装位置"
    } else {
        "Install location"
    };
    create_control(
        state,
        Some(Page::Directory),
        "STATIC",
        dir_label,
        WINDOW_STYLE(0),
        FontKind::Small,
        INNER_X,
        CONTENT_TOP,
        INNER_W,
        18,
        IDC_DIR_LABEL,
    );
    let default_dir = state.data.default_dir.clone();
    let dir_edit = create_control(
        state,
        Some(Page::Directory),
        "EDIT",
        &default_dir,
        WS_BORDER | WS_TABSTOP,
        FontKind::Body,
        INNER_X,
        CONTENT_TOP + 24,
        INNER_W - 120,
        34,
        IDC_DIR_EDIT,
    );
    set_edit_margins(dir_edit, 8);
    let browse = state.s("browse");
    create_control(
        state,
        Some(Page::Directory),
        "BUTTON",
        &browse,
        WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP,
        FontKind::Body,
        INNER_X + INNER_W - 108,
        CONTENT_TOP + 24,
        108,
        34,
        IDC_BROWSE,
    );
    let size_line = if state.data.install_size_bytes > 0 {
        if state.zh() {
            format!("预计占用：{}", format_size(state.data.install_size_bytes))
        } else {
            format!(
                "Size on disk: {}",
                format_size(state.data.install_size_bytes)
            )
        }
    } else if state.zh() {
        "预计占用：—".to_string()
    } else {
        "Size on disk: —".to_string()
    };
    create_control(
        state,
        Some(Page::Directory),
        "STATIC",
        &size_line,
        WINDOW_STYLE(0),
        FontKind::Body,
        INNER_X,
        CONTENT_TOP + 84,
        INNER_W,
        22,
        IDC_DIR_SIZE,
    );

    if !state.data.existing_version.is_empty() {
        let note = state.fill_all(&state.s("existing_version"), "");
        create_control(
            state,
            Some(Page::Directory),
            "STATIC",
            &note,
            WINDOW_STYLE(0),
            FontKind::Small,
            INNER_X,
            CONTENT_TOP + 112,
            INNER_W,
            20,
            IDC_DIR_NOTE,
        );
    }

    // Installing: big centred percent, centred status, progress
    // bar, log field filling the rest of the card.
    create_control(
        state,
        Some(Page::Installing),
        "STATIC",
        "0%",
        WINDOW_STYLE(SS_CENTER),
        FontKind::Percent,
        INNER_X,
        CONTENT_TOP,
        INNER_W,
        48,
        IDC_PERCENT,
    );
    create_control(
        state,
        Some(Page::Installing),
        "STATIC",
        "",
        WINDOW_STYLE(SS_CENTER),
        FontKind::BodySemibold,
        INNER_X,
        CONTENT_TOP + 52,
        INNER_W,
        20,
        IDC_STATUS,
    );
    let progress = create_control(
        state,
        Some(Page::Installing),
        "msctls_progress32",
        "",
        WINDOW_STYLE(PBS_SMOOTH),
        FontKind::Body,
        INNER_X,
        CONTENT_TOP + 82,
        INNER_W,
        14,
        IDC_PROGRESS,
    );
    unsafe {
        SendMessageW(progress, PBM_SETRANGE32, WPARAM(0), LPARAM(100));
        SendMessageW(progress, PBM_SETPOS, WPARAM(0), LPARAM(0));
    }
    let log_edit = create_control(
        state,
        Some(Page::Installing),
        "EDIT",
        "",
        WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32) | WS_BORDER | WS_VSCROLL,
        FontKind::MonoSmall,
        INNER_X,
        CONTENT_TOP + 106,
        INNER_W,
        CONTENT_BOTTOM - (CONTENT_TOP + 106),
        IDC_LOG_EDIT,
    );
    set_edit_margins(log_edit, 10);

    // Done: large linear check (or close glyph on failure) centred,
    // centred body, launch checkbox centred as a block (visibility
    // decided in show_page).
    create_control(
        state,
        Some(Page::Done),
        "STATIC",
        GLYPH_CHECK,
        WINDOW_STYLE(SS_CENTER),
        FontKind::IconLarge,
        (CLIENT_W - 72) / 2,
        CONTENT_TOP,
        72,
        64,
        IDC_DONE_ICON,
    );
    create_control(
        state,
        Some(Page::Done),
        "STATIC",
        "",
        WINDOW_STYLE(SS_CENTER),
        FontKind::Body,
        INNER_X,
        CONTENT_TOP + 76,
        INNER_W,
        48,
        IDC_BODY,
    );
    let launch_label = if state.zh() {
        format!("完成后启动 {}", state.data.app_name)
    } else {
        format!("Launch {} when finished", state.data.app_name)
    };
    // Estimate the label width so the checkbox block sits centred;
    // exact text metrics are not worth a DC round-trip here.
    let launch_w: i32 = (launch_label
        .chars()
        .map(|c| if (c as u32) > 0x2e7f { 16 } else { 8 })
        .sum::<i32>()
        + 28)
        .clamp(160, INNER_W);
    let launch = create_control(
        state,
        Some(Page::Done),
        "BUTTON",
        &launch_label,
        WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
        FontKind::Body,
        (CLIENT_W - launch_w) / 2,
        CONTENT_TOP + 140,
        launch_w,
        24,
        IDC_LAUNCH_AFTER,
    );
    set_checked(launch, false);

    // Footer actions: one centred group, all owner-drawn so the
    // primary can carry the accent and cancel can stay weak.
    // layout_footer() re-centres the group per page; these initial
    // positions are replaced by the first show_page call.
    create_control(
        state,
        None,
        "BUTTON",
        "",
        WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP,
        FontKind::Body,
        0,
        BUTTON_Y,
        CANCEL_W,
        BUTTON_H,
        IDC_CANCEL,
    );
    create_control(
        state,
        None,
        "BUTTON",
        "",
        WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP,
        FontKind::Body,
        0,
        BUTTON_Y,
        SECONDARY_W,
        BUTTON_H,
        IDC_BACK,
    );
    create_control(
        state,
        None,
        "BUTTON",
        "",
        WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP,
        FontKind::BodySemibold,
        0,
        BUTTON_Y,
        PRIMARY_W,
        BUTTON_H,
        IDC_NEXT,
    );
    create_control(
        state,
        None,
        "STATIC",
        "Powered by DropKit",
        WINDOW_STYLE(SS_CENTER),
        FontKind::Small,
        CARD_X,
        FOOTER_NOTE_Y,
        CARD_W,
        18,
        IDC_FOOTER_NOTE,
    );
}

/// Centre the footer button group for the page's visible set:
/// cancel (weak) + back (neutral) + primary, in that order;
/// installing/done show the primary alone, centred.
fn layout_footer(state: &State, page: Page) {
    let items: &[(i32, i32)] = match page {
        Page::Welcome => &[(IDC_CANCEL, CANCEL_W), (IDC_NEXT, PRIMARY_W)],
        Page::License | Page::Scope | Page::Components | Page::Custom | Page::Directory => &[
            (IDC_CANCEL, CANCEL_W),
            (IDC_BACK, SECONDARY_W),
            (IDC_NEXT, PRIMARY_W),
        ],
        Page::Installing | Page::Done => &[(IDC_NEXT, PRIMARY_W)],
    };
    let total: i32 =
        items.iter().map(|(_, w)| w).sum::<i32>() + BUTTON_GAP * (items.len() as i32 - 1);
    let mut x = (CLIENT_W - total) / 2;
    for (id, w) in items {
        unsafe {
            let _ = SetWindowPos(
                state.control(*id),
                HWND::default(),
                x,
                BUTTON_Y,
                *w,
                BUTTON_H,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        x += w + BUTTON_GAP;
    }
}

fn fill_rect(dc: HDC, left: i32, top: i32, right: i32, bottom: i32, brush: HBRUSH) {
    let rect = RECT {
        left,
        top,
        right,
        bottom,
    };
    unsafe {
        FillRect(dc, &rect, brush);
    }
}

fn draw_card(state: &State, dc: HDC, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, state.theme.border);
        let old_brush = SelectObject(dc, state.theme.card_brush);
        let old_pen = SelectObject(dc, pen);
        let _ = RoundRect(dc, x, y, x + w, y + h, 16, 16);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(pen);
    }
}

/// Header app tile: Azure rounded square with a white linear
/// download glyph (Segoe MDL2 Assets), centred above the app name.
fn draw_header_tile(state: &State, dc: HDC) {
    // Application icon when the package carries one; the Azure
    // download tile is the no-icon default.
    if !state.icon_big.is_invalid() {
        unsafe {
            let _ = DrawIconEx(
                dc,
                TILE_X,
                TILE_Y,
                state.icon_big,
                TILE_SIZE,
                TILE_SIZE,
                0,
                HBRUSH::default(),
                DI_NORMAL,
            );
        }
        return;
    }
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, state.theme.accent);
        let old_brush = SelectObject(dc, state.theme.accent_brush);
        let old_pen = SelectObject(dc, pen);
        let _ = RoundRect(
            dc,
            TILE_X,
            TILE_Y,
            TILE_X + TILE_SIZE,
            TILE_Y + TILE_SIZE,
            16,
            16,
        );
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(pen);

        let old_font = SelectObject(dc, state.fonts.icon_tile);
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, rgb(0xFF, 0xFF, 0xFF));
        let mut glyph: Vec<u16> = wide(GLYPH_DOWNLOAD);
        glyph.pop(); // DrawTextW takes the slice length, no NUL needed
        let mut rect = RECT {
            left: TILE_X,
            top: TILE_Y,
            right: TILE_X + TILE_SIZE,
            bottom: TILE_Y + TILE_SIZE,
        };
        DrawTextW(
            dc,
            &mut glyph,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(dc, old_font);
    }
}

/// Step indicator: connector line through the marker centres
/// (accent up to the current step, border colour beyond), one
/// circle per step, and the number/check glyph centred in each
/// circle. Everything is painted here on the parent DC: a visible
/// marker static would clip the circle under WS_CLIPCHILDREN, so
/// the markers stay hidden (see create_controls). Reached steps
/// (completed + current) are solid Azure with a white glyph —
/// check when completed, semibold number when current; steps not
/// yet reached are an outlined circle with a muted number. The
/// Azure fill and white glyph hold in both themes; the outline
/// and muted text come from the theme.
fn draw_steps(state: &State, dc: HDC) {
    let count = state.step_count();
    let current = (state.current_step() as i32).min(count - 1);
    let cell_w = state.step_cell_w();
    let centre_y = STEP_MARKER_Y + STEP_MARKER_SIZE / 2;
    let centre_x = |i: i32| STEP_X0 + i * cell_w + cell_w / 2;
    unsafe {
        for (from, to, colour) in [
            (centre_x(0), centre_x(current), state.theme.accent),
            (
                centre_x(current),
                centre_x(count - 1),
                state.theme.border_strong,
            ),
        ] {
            if from < to {
                let pen = CreatePen(PS_SOLID, 2, colour);
                let old_pen = SelectObject(dc, pen);
                let _ = MoveToEx(dc, from, centre_y, None);
                let _ = LineTo(dc, to, centre_y);
                SelectObject(dc, old_pen);
                let _ = DeleteObject(pen);
            }
        }
        SetBkMode(dc, TRANSPARENT);
        let old_font = SelectObject(dc, state.fonts.small);
        for i in 0..count {
            let reached = i <= current;
            let pen = CreatePen(
                PS_SOLID,
                1,
                if reached {
                    state.theme.accent
                } else {
                    state.theme.border_strong
                },
            );
            let old_brush = SelectObject(
                dc,
                if reached {
                    state.theme.accent_brush
                } else {
                    state.theme.card_brush
                },
            );
            let old_pen = SelectObject(dc, pen);
            let cx = centre_x(i);
            let _ = Ellipse(
                dc,
                cx - STEP_MARKER_SIZE / 2,
                STEP_MARKER_Y,
                cx + STEP_MARKER_SIZE / 2,
                STEP_MARKER_Y + STEP_MARKER_SIZE,
            );
            SelectObject(dc, old_brush);
            SelectObject(dc, old_pen);
            let _ = DeleteObject(pen);

            // Glyph centred on the circle: check once completed,
            // otherwise the step number (semibold on the current
            // step). White on the Azure fill, muted on the outline.
            let (glyph, font, colour) = if i < current {
                (
                    GLYPH_CHECK.to_string(),
                    state.fonts.get(FontKind::IconSmall),
                    rgb(0xFF, 0xFF, 0xFF),
                )
            } else if i == current {
                (
                    (i + 1).to_string(),
                    state.fonts.get(FontKind::SmallSemibold),
                    rgb(0xFF, 0xFF, 0xFF),
                )
            } else {
                ((i + 1).to_string(), state.fonts.small, state.theme.muted)
            };
            SelectObject(dc, font);
            SetTextColor(dc, colour);
            let mut glyph_w: Vec<u16> = wide(&glyph);
            glyph_w.pop(); // DrawTextW takes the slice length, no NUL
            let mut rect = RECT {
                left: cx - STEP_MARKER_SIZE / 2,
                top: STEP_MARKER_Y,
                right: cx + STEP_MARKER_SIZE / 2,
                bottom: STEP_MARKER_Y + STEP_MARKER_SIZE,
            };
            DrawTextW(
                dc,
                &mut glyph_w,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        SelectObject(dc, old_font);
    }
}

/// Parent background: window, header tile, step indicator and the
/// centred content card (plus in-card dividers on welcome/directory).
/// WM_ERASEBKGND is suppressed so this is the only background paint
/// (no grey bands, no flicker).
fn paint(state: &State, hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        if dc.is_invalid() {
            return;
        }
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        fill_rect(
            dc,
            client.left,
            client.top,
            client.right,
            client.bottom,
            state.theme.bg_brush,
        );
        draw_header_tile(state, dc);
        draw_steps(state, dc);
        draw_card(state, dc, CARD_X, CARD_Y, CARD_W, CARD_H);
        match state.page {
            Page::Welcome => {
                // Divider above the info rows and between them.
                let (div_start, div_step) = if state.is_uninstall() {
                    (40, 30)
                } else {
                    (46, 36)
                };
                for i in 0..4 {
                    let y = CONTENT_TOP + div_start + i * div_step;
                    fill_rect(
                        dc,
                        INNER_X,
                        y,
                        INNER_X + INNER_W,
                        y + 1,
                        state.theme.border_brush,
                    );
                }
            }
            Page::Directory => {
                let y = CONTENT_TOP + 72;
                fill_rect(
                    dc,
                    INNER_X,
                    y,
                    INNER_X + INNER_W,
                    y + 1,
                    state.theme.border_brush,
                );
            }
            _ => {}
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

/// WM_CTLCOLOR*: header/footer statics blend into the window
/// background, page controls into the card, edits get the edit
/// surface. Text colour follows the control's role, decided by ID.
/// (Step markers never reach here: they are hidden and paint()
/// draws their glyphs.)
fn ctl_color(state: &State, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let dc = HDC(wparam.0 as *mut core::ffi::c_void);
    let hwnd = HWND(lparam.0 as *mut core::ffi::c_void);
    let id = unsafe { GetDlgCtrlID(hwnd) };
    let theme = &state.theme;

    let (brush, text_color, bk) = if id == IDC_DIR_EDIT
        || id == IDC_LICENSE_EDIT
        || id == IDC_LOG_EDIT
        || id == IDC_CUSTOM_TEXT
    {
        (theme.edit_brush, theme.text, theme.edit)
    } else if id == IDC_HEADER_APP {
        (theme.bg_brush, theme.text, theme.bg)
    } else if id == IDC_HEADER_META || id == IDC_FOOTER_NOTE {
        (theme.bg_brush, theme.muted, theme.bg)
    } else if (IDC_STEP_LABEL_BASE..IDC_STEP_LABEL_BASE + 6).contains(&id) {
        let step = (id - IDC_STEP_LABEL_BASE) as usize;
        let current = state.current_step();
        let colour = if step == current {
            theme.accent_text
        } else if step < current {
            theme.text
        } else {
            theme.muted
        };
        (theme.bg_brush, colour, theme.bg)
    } else if id == IDC_PERCENT {
        (theme.card_brush, theme.accent_text, theme.card)
    } else if id == IDC_DONE_ICON {
        let colour = if state.done_success {
            theme.accent_text
        } else {
            theme.error
        };
        (theme.card_brush, colour, theme.card)
    } else if id == IDC_SUBTITLE
        || (IDC_INFO_LABEL_BASE..IDC_INFO_LABEL_BASE + 4).contains(&id)
        || (IDC_COMPONENT_DESC_BASE..IDC_COMPONENT_DESC_BASE + MAX_COMPONENT_ROWS as i32)
            .contains(&id)
        || (IDC_COMPONENT_SIZE_BASE..IDC_COMPONENT_SIZE_BASE + MAX_COMPONENT_ROWS as i32)
            .contains(&id)
        || (IDC_CUSTOM_DESC_BASE..IDC_CUSTOM_DESC_BASE + MAX_CUSTOM_OPTIONS as i32).contains(&id)
        || id == IDC_DIR_LABEL
        || id == IDC_DIR_NOTE
    {
        (theme.card_brush, theme.muted, theme.card)
    } else {
        // Everything else lives inside the card; disabled checkboxes
        // read as muted.
        let disabled = !unsafe { IsWindowEnabled(hwnd) }.as_bool();
        let colour = if disabled { theme.muted } else { theme.text };
        (theme.card_brush, colour, theme.card)
    };

    unsafe {
        SetTextColor(dc, text_color);
        if id == IDC_DIR_EDIT
            || id == IDC_LICENSE_EDIT
            || id == IDC_LOG_EDIT
            || id == IDC_CUSTOM_TEXT
        {
            SetBkColor(dc, bk);
            SetBkMode(dc, OPAQUE);
        } else {
            SetBkMode(dc, TRANSPARENT);
        }
    }
    LRESULT(brush.0 as isize)
}

/// Owner-drawn buttons: primary (IDC_NEXT) is Azure with white text,
/// back/browse are neutral bordered surfaces, cancel is weak (no
/// border, muted text on the window background). Text is read back
/// from the control so per-page labels (next/install/finish) work.
fn draw_button(state: &State, dis: &DRAWITEMSTRUCT) {
    let theme = &state.theme;
    let dc = dis.hDC;
    let rect = dis.rcItem;
    let disabled = dis.itemState.0 & ODS_DISABLED.0 != 0;
    let pressed = dis.itemState.0 & ODS_SELECTED.0 != 0;
    let focused = dis.itemState.0 & ODS_FOCUS.0 != 0;
    let primary = dis.CtlID as i32 == IDC_NEXT;
    let cancel = dis.CtlID as i32 == IDC_CANCEL;

    let (fill, border, text_color) = if cancel {
        if disabled {
            (theme.bg, theme.bg, theme.disabled_text)
        } else if pressed {
            (theme.neutral_pressed, theme.neutral_pressed, theme.text)
        } else {
            (theme.bg, theme.bg, theme.muted)
        }
    } else if primary {
        if disabled {
            (theme.disabled_bg, theme.disabled_bg, theme.disabled_text)
        } else if pressed {
            (
                theme.accent_pressed,
                theme.accent_pressed,
                rgb(0xFF, 0xFF, 0xFF),
            )
        } else {
            (theme.accent, theme.accent, rgb(0xFF, 0xFF, 0xFF))
        }
    } else if disabled {
        (theme.disabled_bg, theme.border, theme.disabled_text)
    } else if pressed {
        (theme.neutral_pressed, theme.border_strong, theme.text)
    } else {
        (theme.neutral_bg, theme.border_strong, theme.text)
    };

    unsafe {
        // Corners outside the rounded rect show whatever is behind:
        // the card for browse, the window background for the footer.
        FillRect(
            dc,
            &rect,
            if dis.CtlID as i32 == IDC_BROWSE {
                theme.card_brush
            } else {
                theme.bg_brush
            },
        );
        let brush = CreateSolidBrush(fill);
        let pen = CreatePen(PS_SOLID, 1, border);
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, pen);
        let _ = RoundRect(dc, rect.left, rect.top, rect.right, rect.bottom, 8, 8);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(brush);
        let _ = DeleteObject(pen);

        let font = if primary {
            state.fonts.body_semibold
        } else {
            state.fonts.body
        };
        let old_font = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, text_color);
        let mut text: Vec<u16> = wide(&text_of(dis.hwndItem));
        text.pop(); // DrawTextW takes the slice length, no NUL needed
        let mut text_rect = rect;
        DrawTextW(
            dc,
            &mut text,
            &mut text_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if focused {
            let focus_rect = RECT {
                left: rect.left + 4,
                top: rect.top + 3,
                right: rect.right - 4,
                bottom: rect.bottom - 3,
            };
            let _ = DrawFocusRect(dc, &focus_rect);
        }
        SelectObject(dc, old_font);
    }
}

fn state_ptr(hwnd: HWND) -> *mut State {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let create = &*(lparam.0 as *const CREATESTRUCTW);
            let state = &mut *(create.lpCreateParams as *mut State);
            state.main = hwnd;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as *mut State as isize);
            create_controls(state);
            state.show_page(Page::Welcome);
            LRESULT(0)
        }
        WM_COMMAND => {
            let ptr = state_ptr(hwnd);
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let state = &mut *ptr;
            match (wparam.0 & 0xffff) as i32 {
                IDC_NEXT => state.next_page(),
                IDC_BACK => state.prev_page(),
                IDC_CANCEL => state.cancel(),
                // Esc via the dialog manager.
                2 => state.cancel(),
                IDC_BROWSE => state.browse_for_folder(),
                IDC_UPDATE_NOTES => state.open_update_notes(),
                IDC_AGREE => {
                    let enabled = is_checked(state.control(IDC_AGREE));
                    unsafe {
                        let _ = EnableWindow(state.control(IDC_NEXT), enabled);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let ptr = state_ptr(hwnd);
            if !ptr.is_null() {
                (*ptr).poll_install_events();
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let ptr = state_ptr(hwnd);
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            paint(&*ptr, hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1), // WM_PAINT fills the background
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN => {
            let ptr = state_ptr(hwnd);
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            ctl_color(&*ptr, wparam, lparam)
        }
        WM_DRAWITEM => {
            let ptr = state_ptr(hwnd);
            if ptr.is_null() || lparam.0 == 0 {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            draw_button(&*ptr, dis);
            LRESULT(1)
        }
        // Default-button bookkeeping for IsDialogMessage: Enter
        // activates IDC_NEXT even though it is owner-drawn.
        DM_GETDEFID => {
            let ptr = state_ptr(hwnd);
            if ptr.is_null() {
                return LRESULT(0);
            }
            LRESULT(((*ptr).def_id as isize) | ((DC_HASDEFID as isize) << 16))
        }
        DM_SETDEFID => {
            let ptr = state_ptr(hwnd);
            if !ptr.is_null() {
                (*ptr).def_id = wparam.0 as i32;
            }
            LRESULT(1)
        }
        WM_CLOSE => {
            let ptr = state_ptr(hwnd);
            if !ptr.is_null() && (*ptr).page == Page::Installing {
                // No cancel mid-install: the transaction either
                // completes or rolls back.
                return LRESULT(0);
            }
            DestroyWindow(hwnd).ok();
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr = state_ptr(hwnd);
            if !ptr.is_null() {
                (*ptr).fonts.cleanup();
                (*ptr).theme.cleanup();
                if !(*ptr).icon_big.is_invalid() {
                    let _ = DestroyIcon((*ptr).icon_big);
                }
                if !(*ptr).icon_small.is_invalid() {
                    let _ = DestroyIcon((*ptr).icon_small);
                }
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// UI language tag for string resolution: zh-CN for Chinese UI
/// languages, en-US otherwise.
pub fn system_lang() -> &'static str {
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    // Primary language id is the low 10 bits; 0x04 is Chinese.
    if lang_id & 0x3ff == 0x04 {
        "zh-CN"
    } else {
        "en-US"
    }
}

/// Blend the caption bar into the window body (Win11 DWM attributes):
/// caption colour = body background, caption text = theme text, border
/// = divider colour, immersive dark mode follows the app theme. Loaded
/// dynamically from dwmapi.dll so older Windows simply keeps the
/// classic title bar. Best effort: any failure is ignored.
fn apply_titlebar_theme(hwnd: HWND, theme: &Theme, dark: bool) {
    type DwmSetWindowAttribute =
        unsafe extern "system" fn(HWND, u32, *const std::ffi::c_void, u32) -> i32;
    unsafe {
        let dll = wide("dwmapi.dll");
        let Ok(dwmapi) = LoadLibraryW(PCWSTR(dll.as_ptr())) else {
            return;
        };
        let Some(proc) = GetProcAddress(dwmapi, PCSTR(c"DwmSetWindowAttribute".as_ptr().cast()))
        else {
            return;
        };
        let set_attr: DwmSetWindowAttribute = std::mem::transmute(proc);
        let dark_flag: i32 = if dark { 1 } else { 0 };
        // DWMWA_USE_IMMERSIVE_DARK_MODE
        set_attr(hwnd, 20, &dark_flag as *const _ as *const _, 4);
        // DWMWA_BORDER_COLOR / CAPTION_COLOR / TEXT_COLOR (Win11)
        for (attr, color) in [(34, theme.border), (35, theme.bg), (36, theme.text)] {
            let value = color.0;
            set_attr(hwnd, attr, &value as *const _ as *const _, 4);
        }
    }
}

/// Run the wizard modally. Returns the process exit code: 0 on cancel
/// (before install) or successful install, otherwise the worker's
/// done/error exit code.
pub fn run_wizard(data: WizardData, install_fn: InstallFn) -> i32 {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS,
        };
        let _ = InitCommonControlsEx(&icc);

        // Pre-fill answers from page defaults; show_custom_page
        // reads them back so back/next preserves edits.
        let mut answers: BTreeMap<String, AnswerValue> = BTreeMap::new();
        for page in &data.custom_pages {
            match page.kind.as_str() {
                "text" => {
                    answers.insert(
                        page.id.clone(),
                        AnswerValue::Text(page.default_value.clone()),
                    );
                }
                "checkbox" => {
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
                "radio" => {
                    let selected = if !page.default_value.is_empty() {
                        page.default_value.clone()
                    } else {
                        page.options
                            .iter()
                            .find(|o| o.default)
                            .map(|o| o.id.clone())
                            .unwrap_or_default()
                    };
                    answers.insert(page.id.clone(), AnswerValue::Text(selected));
                }
                _ => {}
            }
        }
        // Header/window icons rendered from the largest icon
        // frame at the exact display size (tile size scaled by
        // DPI): loading a 48px frame and stretching it to the
        // 54px tile is what made the welcome icon blurry, and a
        // .png icon could not load through LoadImage at all.
        let dpi = unsafe {
            let dc = GetDC(HWND::default());
            let dpi = if dc.is_invalid() {
                96
            } else {
                let value = GetDeviceCaps(dc, LOGPIXELSY);
                let _ = ReleaseDC(HWND::default(), dc);
                if value <= 0 {
                    96
                } else {
                    value
                }
            };
            dpi
        };
        let tile_px = ((TILE_SIZE * dpi + 95) / 96).max(TILE_SIZE);
        let make_icon = |size: i32| -> HICON {
            let Some(path) = &data.icon_path else {
                return HICON::default();
            };
            let Ok(bytes) = std::fs::read(path) else {
                return HICON::default();
            };
            let is_png = path
                .extension()
                .map(|e| e.eq_ignore_ascii_case("png"))
                .unwrap_or(false);
            let Ok(image) = engine::icon::icon_rgba_at(&bytes, is_png, size as u32) else {
                return HICON::default();
            };
            // RGBA -> BGRA for the colour bitmap.
            let mut bgra = image.pixels.clone();
            for px in bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            unsafe {
                let color = CreateBitmap(
                    size,
                    size,
                    1,
                    32,
                    Some(bgra.as_ptr() as *const std::ffi::c_void),
                );
                let mask_bits = vec![0u8; ((size as usize).div_ceil(16) * 2) * size as usize];
                let mask = CreateBitmap(
                    size,
                    size,
                    1,
                    1,
                    Some(mask_bits.as_ptr() as *const std::ffi::c_void),
                );
                let info = ICONINFO {
                    fIcon: true.into(),
                    xHotspot: 0,
                    yHotspot: 0,
                    hbmMask: mask,
                    hbmColor: color,
                };
                let icon = CreateIconIndirect(&info).unwrap_or_default();
                let _ = DeleteObject(color);
                let _ = DeleteObject(mask);
                icon
            }
        };
        let icon_big = make_icon(tile_px);
        let icon_small = make_icon(16);

        let mut state = Box::new(State {
            data,
            theme: Theme::new(!apps_use_light_theme()),
            fonts: Fonts::new(),
            install_fn: Some(install_fn),
            page: Page::Welcome,
            main: HWND::default(),
            controls: BTreeMap::new(),
            page_controls: Vec::new(),
            component_checks: Vec::new(),
            rx: None,
            exit_code: 0,
            finished: false,
            done_success: false,
            installed_dir: String::new(),
            def_id: IDC_NEXT,
            custom_index: 0,
            answers,
            icon_big,
            icon_small,
            progress_start: None,
            display_percent: 0.0,
            target_percent: 0,
            stage_queue: std::collections::VecDeque::new(),
            pending_finish: false,
            shown_percent: -1,
        });

        let class_name = wide("DropKitFallbackWizard");
        let instance = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: state.theme.bg_brush,
            hIcon: state.icon_big,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&class); // 0 if already registered: fine

        let title = wide(&format!(
            "{} {}",
            state.data.app_name,
            match (state.is_uninstall(), state.zh()) {
                (true, true) => "卸载程序",
                (true, false) => "Uninstall",
                (false, true) => "安装程序",
                (false, false) => "Setup",
            }
        ));
        // 780x540 is the client size; grow the outer rect for the frame.
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: CLIENT_W,
            bottom: CLIENT_H,
        };
        let _ = AdjustWindowRectEx(&mut rect, style, false, WINDOW_EX_STYLE(0));
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let screen_h = GetSystemMetrics(SM_CYSCREEN);
        let hwnd = CreateWindowExW(
            if state.data.rtl {
                WINDOW_EX_STYLE(0x0040_0000) // WS_EX_LAYOUTRTL
            } else {
                WINDOW_EX_STYLE(0)
            },
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            style,
            (screen_w - w) / 2,
            (screen_h - h) / 2,
            w,
            h,
            None,
            None,
            instance,
            Some(&mut *state as *mut State as *const _),
        );
        let hwnd = match hwnd {
            Ok(hwnd) => hwnd,
            Err(_) => {
                state.fonts.cleanup();
                state.theme.cleanup();
                return 1;
            }
        };
        apply_titlebar_theme(hwnd, &state.theme, !apps_use_light_theme());
        if !state.icon_big.is_invalid() {
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(state.icon_big.0 as isize),
            );
        }
        if !state.icon_small.is_invalid() {
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(state.icon_small.0 as isize),
            );
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        if state.data.passive {
            // Progress only: start immediately with defaults.
            let request = match state.data.mode {
                WizardMode::Uninstall => WizardRequest::Uninstall {
                    keep_user_data: false,
                },
                WizardMode::Update => WizardRequest::Update,
                WizardMode::Repair => WizardRequest::Repair,
                WizardMode::Install => WizardRequest::Install(InstallRequest {
                    dir: state.data.default_dir.clone(),
                    components: state
                        .data
                        .components
                        .iter()
                        .filter(|c| c.required || c.default)
                        .map(|c| c.id.clone())
                        .collect(),
                    desktop_shortcut: state.data.has_desktop_shortcut,
                    start_menu_shortcut: state.data.has_start_menu_shortcut,
                    allow_downgrade: false,
                    answers: state.answers.clone(),
                    scope: state.chosen_scope(),
                }),
            };
            state.start_work(request);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // Dialog keyboard handling: Tab order, Enter = default
            // button (IDC_NEXT), Esc = cancel.
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        state.exit_code
    }
}
