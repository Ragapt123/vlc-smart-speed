//! Interactive, sleek dark-glass Win32 HUD overlay for VLC Smart Speed.
//!
//! Pure Win32 (`user32` + `gdi32` + `dwmapi`), zero external crates:
//! - Double-buffered rendering with ClearType Segoe UI typography (zero flicker).
//! - `WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`:
//!   floats cleanly above VLC (even in fullscreen) and never steals keyboard focus.
//! - Global hotkeys:
//!     * `Ctrl+Shift+S` (fallback `Alt+Shift+S`) — Show / Hide stats & control overlay
//!     * `Ctrl+Shift+D` (fallback `Alt+Shift+D`) — Toggle Smart Speed ON / OFF
//! - Interactive controls inside the overlay:
//!     * ON / OFF toggle pill
//!     * Pace mode pills (`Relaxed`, `Balanced`, `Turbo`, `Custom`)
//!     * Live draggable sliders when `Custom` mode is selected
//!     * Drag header to reposition anywhere on screen

#![allow(non_snake_case, dead_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use crate::controller::{format_duration, format_finish_clock, PaceMode, SpeedConfig, SpeedMode};
use crate::feedback::FeedbackReason;
use crate::segments::SegmentKind;
use crate::shared::shared;
use crate::timeline::TimelineStrip;

// --- Win32 constants ---
const WS_POPUP: u32 = 0x8000_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

const LWA_ALPHA: u32 = 0x0000_0002;
const SW_HIDE: i32 = 0;
const SW_SHOWNOACTIVATE: i32 = 4;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_HIDEWINDOW: u32 = 0x0080;
const HWND_TOPMOST: isize = -1;
const HWND_NOTOPMOST: isize = -2;

const WM_DESTROY: u32 = 0x0002;
const WM_PAINT: u32 = 0x000F;
const WM_CLOSE: u32 = 0x0010;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_TIMER: u32 = 0x0113;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_HOTKEY: u32 = 0x0312;
const WM_APP_QUIT: u32 = 0x8001;
const WM_APP_TOGGLE_OVERLAY: u32 = 0x8002;
const WM_APP_FOCUS_CHANGED: u32 = 0x8003;
const WM_APP_TOGGLE_ENABLED: u32 = 0x8004;

const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;

const MOD_ALT: u32 = 0x0001;
const MOD_CONTROL: u32 = 0x0002;
const MOD_SHIFT: u32 = 0x0004;
const MOD_NOREPEAT: u32 = 0x4000;
const VK_S: u32 = 0x53;
const VK_D: u32 = 0x44;

const HOTKEY_OVERLAY_ID: i32 = 1;
const HOTKEY_TOGGLE_ID: i32 = 2;
const TIMER_REFRESH_ID: usize = 1;
const TIMER_FOCUS_ID: usize = 2;

const SM_CXSCREEN: i32 = 0;
const SM_CYSCREEN: i32 = 1;
const TRANSPARENT: i32 = 1;
const DT_LEFT: u32 = 0x0000;
const DT_CENTER: u32 = 0x0001;
const DT_RIGHT: u32 = 0x0002;
const DT_VCENTER: u32 = 0x0004;
const DT_SINGLELINE: u32 = 0x0020;
const DT_NOPREFIX: u32 = 0x0800;

const FW_NORMAL: i32 = 400;
const FW_SEMIBOLD: i32 = 600;
const FW_BOLD: i32 = 700;
const DEFAULT_CHARSET: u32 = 1;
const CLEARTYPE_QUALITY: u32 = 5;
const SRCCOPY: u32 = 0x00CC_0020;
const PS_SOLID: i32 = 0;
const NULL_BRUSH: i32 = 5;

const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWCP_ROUND: i32 = 2;

const PANEL_W: i32 = 344;
const PANEL_H_COMPACT: i32 = 346;
const PANEL_H_CUSTOM: i32 = 488;
const FEEDBACK_H: i32 = 88;

const STRIP_W: i32 = 182;
const STRIP_H: i32 = 36;
const RECT_STRIP_POWER: RECT = RECT::new(88, 6, 112, 30);
const RECT_EXPAND: RECT = RECT::new(118, 6, 142, 30);
const RECT_STRIP_CLOSE: RECT = RECT::new(148, 6, 172, 30);

// --- Win32 structs ---
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl RECT {
    const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }
    fn width(&self) -> i32 {
        self.right - self.left
    }
    fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

#[repr(C)]
struct MSG {
    hwnd: isize,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: POINT,
}

#[repr(C)]
struct PAINTSTRUCT {
    hdc: isize,
    f_erase: i32,
    rc_paint: RECT,
    f_restore: i32,
    f_inc_update: i32,
    rgb_reserved: [u8; 32],
}

#[repr(C)]
struct TRACKMOUSEEVENT {
    cb_size: u32,
    dw_flags: u32,
    hwnd_track: isize,
    dw_hover_time: u32,
}

type WNDPROC = unsafe extern "system" fn(isize, u32, usize, isize) -> isize;

#[repr(C)]
struct WNDCLASSEXW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: WNDPROC,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: isize,
    h_icon: isize,
    h_cursor: isize,
    hbr_background: isize,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: isize,
}

// --- Win32 imports ---
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
    fn GetModuleHandleA(lp_module_name: *const std::ffi::c_char) -> *mut c_void;
    fn GetProcAddress(h_mod: *mut c_void, lp_proc_name: *const std::ffi::c_char) -> *mut c_void;
    fn GetCurrentProcessId() -> u32;
    fn GetCurrentThreadId() -> u32;
}

unsafe fn query_dpi_scale(hwnd: isize) -> f32 {
    let h = GetModuleHandleA(c"user32.dll".as_ptr());
    if h.is_null() {
        return 1.0;
    }
    let p = GetProcAddress(h, c"GetDpiForWindow".as_ptr());
    if p.is_null() {
        return 1.0;
    }
    let get_dpi: unsafe extern "system" fn(isize) -> u32 = core::mem::transmute(p);
    let dpi = get_dpi(hwnd);
    if dpi == 0 { 1.0 } else { (dpi as f32 / 96.0).clamp(1.0, 2.25) }
}

const GM_ADVANCED: i32 = 2;
const MWT_IDENTITY: u32 = 1;

#[repr(C)]
struct XFORM {
    e_m11: f32,
    e_m12: f32,
    e_m21: f32,
    e_m22: f32,
    e_dx: f32,
    e_dy: f32,
}

type WINEVENTPROC = unsafe extern "system" fn(
    h_win_event_hook: isize,
    event: u32,
    hwnd: isize,
    id_object: i32,
    id_child: i32,
    id_event_thread: u32,
    dwms_event_time: u32,
);

#[repr(C)]
struct MONITORINFO {
    cb_size: u32,
    rc_monitor: RECT,
    rc_work: RECT,
    dw_flags: u32,
}

const MONITOR_DEFAULTTONEAREST: u32 = 2;

#[link(name = "user32")]
extern "system" {
    fn MonitorFromWindow(hwnd: isize, dw_flags: u32) -> isize;
    fn GetMonitorInfoW(h_monitor: isize, lpmi: *mut MONITORINFO) -> i32;
    fn RegisterClassExW(lpwcx: *const WNDCLASSEXW) -> u16;
    fn UnregisterClassW(lp_class_name: *const u16, h_instance: isize) -> i32;
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        h_wnd_parent: isize,
        h_menu: isize,
        h_instance: isize,
        lp_param: *mut c_void,
    ) -> isize;
    fn DestroyWindow(h_wnd: isize) -> i32;
    fn DefWindowProcW(h_wnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize;
    fn ShowWindow(h_wnd: isize, n_cmd_show: i32) -> i32;
    fn UpdateWindow(h_wnd: isize) -> i32;
    fn SetLayeredWindowAttributes(hwnd: isize, cr_key: u32, b_alpha: u8, dw_flags: u32) -> i32;
    fn SetWindowPos(hwnd: isize, h_wnd_insert_after: isize, x: i32, y: i32, cx: i32, cy: i32, u_flags: u32) -> i32;
    fn SetWindowRgn(h_wnd: isize, h_rgn: isize, b_redraw: i32) -> i32;
    fn GetWindowRect(h_wnd: isize, lp_rect: *mut RECT) -> i32;
    fn GetClientRect(h_wnd: isize, lp_rect: *mut RECT) -> i32;
    fn GetCursorPos(lp_point: *mut POINT) -> i32;
    fn GetForegroundWindow() -> isize;
    fn GetWindowThreadProcessId(h_wnd: isize, lpdw_process_id: *mut u32) -> u32;
    fn IsIconic(h_wnd: isize) -> i32;
    fn IsWindow(h_wnd: isize) -> i32;
    fn IsWindowVisible(h_wnd: isize) -> i32;
    fn SetWinEventHook(
        event_min: u32,
        event_max: u32,
        hmod_win_event_proc: isize,
        pfn_win_event_proc: WINEVENTPROC,
        id_process: u32,
        id_thread: u32,
        dw_flags: u32,
    ) -> isize;
    fn UnhookWinEvent(h_win_event_hook: isize) -> i32;
    fn SetCapture(h_wnd: isize) -> isize;
    fn ReleaseCapture() -> i32;
    fn InvalidateRect(h_wnd: isize, lp_rect: *const RECT, b_erase: i32) -> i32;
    fn BeginPaint(h_wnd: isize, lp_paint: *mut PAINTSTRUCT) -> isize;
    fn EndPaint(h_wnd: isize, lp_paint: *const PAINTSTRUCT) -> i32;
    fn GetMessageW(lp_msg: *mut MSG, h_wnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(lp_msg: *const MSG) -> i32;
    fn DispatchMessageW(lp_msg: *const MSG) -> isize;
    fn PostMessageW(h_wnd: isize, msg: u32, w_param: usize, l_param: isize) -> i32;
    fn PostThreadMessageW(id_thread: u32, msg: u32, w_param: usize, l_param: isize) -> i32;
    fn PostQuitMessage(n_exit_code: i32);
    fn SetTimer(h_wnd: isize, n_id: usize, u_elapse: u32, lp_timer_func: *const c_void) -> usize;
    fn KillTimer(h_wnd: isize, u_id: usize) -> i32;
    fn RegisterHotKey(h_wnd: isize, id: i32, fs_modifiers: u32, vk: u32) -> i32;
    fn UnregisterHotKey(h_wnd: isize, id: i32) -> i32;
    fn GetSystemMetrics(n_index: i32) -> i32;
    fn DrawTextW(hdc: isize, lpch_text: *const u16, cch_text: i32, lprc: *mut RECT, format: u32) -> i32;
    fn FillRect(hdc: isize, lprc: *const RECT, hbr: isize) -> i32;
    fn LoadCursorW(h_instance: isize, lp_cursor_name: *const u16) -> isize;
    fn TrackMouseEvent(lp_event_track: *mut TRACKMOUSEEVENT) -> i32;
    fn GetDC(h_wnd: isize) -> isize;
    fn ReleaseDC(h_wnd: isize, hdc: isize) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn DeleteDC(hdc: isize) -> i32;
    fn CreateCompatibleBitmap(hdc: isize, cx: i32, cy: i32) -> isize;
    fn SelectObject(hdc: isize, h: isize) -> isize;
    fn DeleteObject(ho: isize) -> i32;
    fn BitBlt(hdc: isize, x: i32, y: i32, cx: i32, cy: i32, hdc_src: isize, x1: i32, y1: i32, rop: u32) -> i32;
    fn CreateSolidBrush(color: u32) -> isize;
    fn CreatePen(i_style: i32, c_width: i32, color: u32) -> isize;
    fn GetStockObject(i: i32) -> isize;
    fn RoundRect(hdc: isize, left: i32, top: i32, right: i32, bottom: i32, w: i32, h: i32) -> i32;
    fn Ellipse(hdc: isize, left: i32, top: i32, right: i32, bottom: i32) -> i32;
    fn Arc(hdc: isize, x1: i32, y1: i32, x2: i32, y2: i32, x3: i32, y3: i32, x4: i32, y4: i32) -> i32;
    fn Polygon(hdc: isize, apt: *const POINT, cpt: i32) -> i32;
    fn Rectangle(hdc: isize, left: i32, top: i32, right: i32, bottom: i32) -> i32;
    fn MoveToEx(hdc: isize, x: i32, y: i32, lppt: *mut POINT) -> i32;
    fn LineTo(hdc: isize, x: i32, y: i32) -> i32;
    fn EnumFontFamiliesExW(hdc: isize, lp_logfont: *mut LOGFONTW, lp_proc: FONTENUMPROCW, l_param: isize, dw_flags: u32) -> i32;
    fn SetGraphicsMode(hdc: isize, i_mode: i32) -> i32;
    fn SetWorldTransform(hdc: isize, lpxf: *const XFORM) -> i32;
    fn ModifyWorldTransform(hdc: isize, lpxf: *const XFORM, mode: u32) -> i32;
    fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> isize;
    fn SetBkMode(hdc: isize, mode: i32) -> i32;
    fn SetTextColor(hdc: isize, color: u32) -> u32;
    fn CreateFontW(
        c_height: i32,
        c_width: i32,
        c_escapement: i32,
        c_orientation: i32,
        c_weight: i32,
        b_italic: u32,
        b_underline: u32,
        b_strike_out: u32,
        i_char_set: u32,
        i_out_precision: u32,
        i_clip_precision: u32,
        i_quality: u32,
        i_pitch_and_family: u32,
        psz_face_name: *const u16,
    ) -> isize;
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(hwnd: isize, dw_attribute: u32, pv_attribute: *const c_void, cb_attribute: u32) -> i32;
}

// --- Color helper (COLORREF is 0x00BBGGRR) ---
const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

// Neutral Adobe/Fluent graphite palette (zero neon soup, one restrained steel-blue accent)
const COL_BG: u32 = rgb(28, 28, 30);          // #1C1C1E
const COL_CARD: u32 = rgb(37, 37, 39);        // #252527
const COL_CARD_BORDER: u32 = rgb(62, 62, 66); // #3E3E42
const COL_CARD_HILITE: u32 = rgb(92, 92, 98); // #5C5C62
const COL_TRACK: u32 = rgb(54, 54, 58);       // #36363A
const COL_TEXT: u32 = rgb(238, 238, 240);     // #EEEEF0
const COL_MUTED: u32 = rgb(156, 160, 168);    // #9CA0A8
const COL_ACCENT: u32 = rgb(59, 130, 246);    // #3B82F6 (single restrained accent)
const COL_GREEN: u32 = rgb(34, 197, 94);      // #22C55E (status dot / 1x detent / saved %)
const COL_AMBER: u32 = rgb(217, 155, 38);     // #D99B26 (alerts only)
const COL_OFF: u32 = rgb(118, 120, 126);      // #76787E
const COL_PILL_BG: u32 = rgb(44, 44, 47);     // #2C2C2F
const COL_PILL_HOVER: u32 = rgb(56, 56, 60);  // #38383C
const COL_PILL_ACTIVE: u32 = rgb(38, 60, 92); // #263C5C

const COL_MONTAGE: u32 = rgb(217, 155, 38);
const COL_SONG: u32 = rgb(192, 132, 252);

#[repr(C)]
struct LOGFONTW {
    lf_height: i32,
    lf_width: i32,
    lf_escapement: i32,
    lf_orientation: i32,
    lf_weight: i32,
    lf_italic: u8,
    lf_underline: u8,
    lf_strike_out: u8,
    lf_char_set: u8,
    lf_out_precision: u8,
    lf_clip_precision: u8,
    lf_quality: u8,
    lf_pitch_and_family: u8,
    lf_face_name: [u16; 32],
}

type FONTENUMPROCW = unsafe extern "system" fn(*const LOGFONTW, *const c_void, u32, isize) -> i32;

unsafe extern "system" fn font_found_cb(_lf: *const LOGFONTW, _tm: *const c_void, _ft: u32, l_param: isize) -> i32 {
    if l_param != 0 {
        *(l_param as *mut bool) = true;
    }
    0 // stop on first match
}

unsafe fn font_exists(hdc: isize, name: &str) -> bool {
    let mut lf = core::mem::zeroed::<LOGFONTW>();
    lf.lf_char_set = DEFAULT_CHARSET as u8;
    let wide = to_wide(name);
    let len = wide.len().min(32);
    lf.lf_face_name[..len].copy_from_slice(&wide[..len]);
    let mut found = false;
    EnumFontFamiliesExW(hdc, &mut lf, font_found_cb, &mut found as *mut bool as isize, 0);
    found
}

/// Prefers **Adobe Clean** when installed, then **Segoe UI Variable Text** (Win11), then **Segoe UI**.
unsafe fn pick_ui_font(hwnd: isize) -> &'static str {
    let hdc = GetDC(hwnd);
    if hdc == 0 {
        return "Segoe UI";
    }
    let choice = if font_exists(hdc, "Adobe Clean") {
        "Adobe Clean"
    } else if font_exists(hdc, "Segoe UI Variable Text") {
        "Segoe UI Variable Text"
    } else {
        "Segoe UI"
    };
    ReleaseDC(hwnd, hdc);
    choice
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// --- Layout rectangles (computed cleanly from panel width) ---
const PAD: i32 = 14;
const RECT_HEADER: RECT = RECT::new(0, 0, PANEL_W, 44);
const RECT_THUMBS_UP: RECT = RECT::new(152, 11, 178, 33);
const RECT_THUMBS_DOWN: RECT = RECT::new(182, 11, 208, 33);
const RECT_POWER: RECT = RECT::new(216, 10, 268, 34);
const RECT_COMPACT: RECT = RECT::new(278, 10, 302, 34);
const RECT_CLOSE: RECT = RECT::new(308, 10, 332, 34);

const RECT_HERO: RECT = RECT::new(PAD, 48, PANEL_W - PAD, 104);
const RECT_STATS: RECT = RECT::new(PAD, 112, PANEL_W - PAD, 186);

const PILL_TOP: i32 = 196;
const PILL_BOT: i32 = 226;
fn pace_pill_rect(idx: usize) -> RECT {
    let total_w = PANEL_W - PAD * 2;
    let gap = 6;
    let w = (total_w - gap * 3) / 4;
    let x = PAD + idx as i32 * (w + gap);
    RECT::new(x, PILL_TOP, x + w, PILL_BOT)
}

const SKIP_TOP: i32 = 234;
const SKIP_BOT: i32 = 264;
const ROW2_TOP: i32 = 270;
const ROW2_BOT: i32 = 300;
/// 2x2 clean action pill grid:
/// - Row 1: `[0] Skip Montage` | `[1] Skip Songs`
/// - Row 2: `[2] Subs Synced`  | `[3] Scan Movie`
fn skip_pill_rect(idx: usize) -> RECT {
    let total_w = PANEL_W - PAD * 2;
    let gap = 8;
    let w = (total_w - gap) / 2;
    let col = (idx % 2) as i32;
    let x = PAD + col * (w + gap);
    if idx < 2 {
        RECT::new(x, SKIP_TOP, x + w, SKIP_BOT)
    } else {
        RECT::new(x, ROW2_TOP, x + w, ROW2_BOT)
    }
}

fn feedback_base_y(is_custom: bool) -> i32 {
    if is_custom { 454 } else { 310 }
}

/// Spacious 3x2 grid of feedback issue pills (each ~101px wide — zero label clipping!)
fn feedback_btn_rect(idx: usize, base_y: i32) -> RECT {
    let total_w = PANEL_W - PAD * 2;
    let gap = 6;
    let w = (total_w - gap * 2) / 3;
    let col = (idx % 3) as i32;
    let row = (idx / 3) as i32;
    let x = PAD + col * (w + gap);
    let y = base_y + 20 + row * 32;
    RECT::new(x, y, x + w, y + 26)
}

fn target_panel_height(is_custom: bool, show_feedback: bool) -> i32 {
    let base = if is_custom { PANEL_H_CUSTOM } else { PANEL_H_COMPACT };
    if show_feedback { base + FEEDBACK_H } else { base }
}

fn dialogue_1x_pill_rect() -> RECT {
    let (lbl_r, _) = slider_row_rect(0);
    RECT::new(lbl_r.right - 74, lbl_r.top, lbl_r.right - 46, lbl_r.bottom)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverTarget {
    ThumbsUp,
    ThumbsDown,
    Power,
    Compact,
    Expand,
    Close,
    Pace(PaceMode),
    Action(usize),
    FeedbackIssue(usize),
    Reset1x,
}

fn hit_test_hover(x: i32, y: i32, is_custom: bool, show_feedback: bool, compact_mode: bool) -> Option<HoverTarget> {
    if compact_mode {
        if RECT_STRIP_CLOSE.contains(x, y) {
            return Some(HoverTarget::Close);
        }
        if RECT_EXPAND.contains(x, y) {
            return Some(HoverTarget::Expand);
        }
        if RECT_STRIP_POWER.contains(x, y) {
            return Some(HoverTarget::Power);
        }
        return None;
    }
    if RECT_CLOSE.contains(x, y) {
        return Some(HoverTarget::Close);
    }
    if RECT_COMPACT.contains(x, y) {
        return Some(HoverTarget::Compact);
    }
    if RECT_POWER.contains(x, y) {
        return Some(HoverTarget::Power);
    }
    if RECT_THUMBS_UP.contains(x, y) {
        return Some(HoverTarget::ThumbsUp);
    }
    if RECT_THUMBS_DOWN.contains(x, y) {
        return Some(HoverTarget::ThumbsDown);
    }
    let modes = [PaceMode::Relaxed, PaceMode::Balanced, PaceMode::Turbo, PaceMode::Custom];
    for (idx, m) in modes.iter().enumerate() {
        if pace_pill_rect(idx).contains(x, y) {
            return Some(HoverTarget::Pace(*m));
        }
    }
    for idx in 0..4 {
        if skip_pill_rect(idx).contains(x, y) {
            return Some(HoverTarget::Action(idx));
        }
    }
    if is_custom && dialogue_1x_pill_rect().contains(x, y) {
        return Some(HoverTarget::Reset1x);
    }
    if show_feedback {
        let by = feedback_base_y(is_custom);
        for idx in 0..FeedbackReason::ISSUES.len() {
            if feedback_btn_rect(idx, by).contains(x, y) {
                return Some(HoverTarget::FeedbackIssue(idx));
            }
        }
    }
    None
}

fn hover_tooltip(target: HoverTarget) -> (&'static str, u32, u32) {
    // Returns (tooltip_text, border_accent, bg_fill)
    match target {
        HoverTarget::Pace(PaceMode::Relaxed) => (
            "1.0x dialogue · Max 2.0x · Gentlest & cleanest audio",
            COL_GREEN,
            rgb(16, 44, 39),
        ),
        HoverTarget::Pace(PaceMode::Balanced) => (
            "1.0x dialogue · Smooth 4.0x curve · Best pace & clarity",
            COL_ACCENT,
            rgb(16, 42, 62),
        ),
        HoverTarget::Pace(PaceMode::Turbo) => (
            "Alert: Fastest 4.0x ramps · Slight audio edge possible",
            COL_AMBER,
            rgb(54, 38, 14),
        ),
        HoverTarget::Pace(PaceMode::Custom) => (
            "Custom: Tune dialogue boost, max speed, sens & hold",
            COL_ACCENT,
            rgb(24, 36, 56),
        ),
        HoverTarget::Action(0) => (
            "Auto-skips opening Indian-movie title montage",
            COL_MONTAGE,
            rgb(50, 36, 14),
        ),
        HoverTarget::Action(1) => (
            "Skips detected song blocks (magenta on heat bar)",
            COL_SONG,
            rgb(50, 22, 58),
        ),
        HoverTarget::Action(2) => (
            "Fuses .srt/.vtt or embedded MKV subs with AI VAD",
            COL_GREEN,
            rgb(16, 44, 39),
        ),
        HoverTarget::Action(3) => (
            "Scan, Pause/Resume, or Rescan movie for 4x heat map",
            COL_ACCENT,
            rgb(16, 42, 62),
        ),
        HoverTarget::Action(_) => (
            "Click to toggle this smart pacing option",
            COL_CARD_HILITE,
            rgb(30, 36, 50),
        ),
        HoverTarget::ThumbsUp => (
            FeedbackReason::Good.hint(),
            COL_GREEN,
            rgb(16, 44, 39),
        ),
        HoverTarget::ThumbsDown => (
            "Thumbs down: open issue tags to auto-improve",
            COL_AMBER,
            rgb(54, 38, 14),
        ),
        HoverTarget::FeedbackIssue(idx) => {
            let reason = FeedbackReason::ISSUES.get(idx).copied().unwrap_or(FeedbackReason::TooFast);
            (reason.hint(), COL_AMBER, rgb(52, 38, 18))
        }
        HoverTarget::Power => (
            "Toggle Smart Speed ON / OFF (Ctrl+Shift+D)",
            COL_GREEN,
            rgb(16, 40, 36),
        ),
        HoverTarget::Reset1x => (
            "Snap dialogue speed back to exact 1.00x",
            COL_GREEN,
            rgb(16, 44, 39),
        ),
        HoverTarget::Compact => (
            "Compact strip (hides heat bar)",
            COL_ACCENT,
            rgb(24, 36, 56),
        ),
        HoverTarget::Expand => (
            "Expand full overlay & heat bar",
            COL_ACCENT,
            rgb(24, 36, 56),
        ),
        HoverTarget::Close => (
            "Hide overlay & heat bar (Ctrl+Shift+S to reopen)",
            COL_CARD_HILITE,
            rgb(30, 36, 50),
        ),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Dialogue,
    Fast,
    Sensitivity,
    HoldMs,
}

fn slider_row_rect(idx: usize) -> (RECT, RECT) {
    let y = 314 + idx as i32 * 34;
    let label = RECT::new(PAD + 4, y, PANEL_W - PAD - 4, y + 16);
    let track = RECT::new(PAD + 6, y + 19, PANEL_W - PAD - 6, y + 25);
    (label, track)
}

fn slider_hit_rect(idx: usize) -> RECT {
    let (_, tr) = slider_row_rect(idx);
    RECT::new(tr.left - 8, tr.top - 8, tr.right + 8, tr.bottom + 8)
}

fn slider_norm(cfg: &SpeedConfig, kind: SliderKind) -> f32 {
    match kind {
        SliderKind::Dialogue => ((cfg.dialogue_speed - 0.75) / (2.0 - 0.75)).clamp(0.0, 1.0),
        SliderKind::Fast => ((cfg.fast_speed - 1.25) / (4.0 - 1.25)).clamp(0.0, 1.0),
        SliderKind::Sensitivity => ((cfg.sensitivity - 0.1) / 0.9).clamp(0.0, 1.0),
        SliderKind::HoldMs => ((cfg.hold_after_speech_ms as f32 - 600.0) / (3500.0 - 600.0)).clamp(0.0, 1.0),
    }
}

fn apply_slider_value(cfg: &mut SpeedConfig, kind: SliderKind, norm: f32) {
    let t = norm.clamp(0.0, 1.0);
    cfg.pace_mode = PaceMode::Custom;
    match kind {
        SliderKind::Dialogue => {
            let mut v = ((0.75 + t * (2.0 - 0.75)) * 20.0).round() / 20.0;
            // Magnetic snap so hitting exact 1.00x is effortless while dragging!
            if (v - 1.0).abs() <= 0.06 {
                v = 1.0;
            }
            cfg.dialogue_speed = v;
            if cfg.fast_speed < cfg.dialogue_speed {
                cfg.fast_speed = cfg.dialogue_speed;
            }
        }
        SliderKind::Fast => {
            cfg.fast_speed = ((1.25 + t * (4.0 - 1.25)) * 20.0).round() / 20.0;
            if cfg.fast_speed < cfg.dialogue_speed {
                cfg.dialogue_speed = cfg.fast_speed;
            }
        }
        SliderKind::Sensitivity => {
            cfg.sensitivity = ((0.1 + t * 0.9) * 20.0).round() / 20.0;
        }
        SliderKind::HoldMs => {
            cfg.hold_after_speech_ms = (((600.0 + t * (3500.0 - 600.0)) / 100.0).round() * 100.0) as u64;
        }
    }
}

// --- Per-window interactive state (accessed only on the overlay UI thread) ---
struct OverlayUi {
    hwnd: isize,
    our_pid: u32,
    vlc_hwnd: isize,
    user_wants_visible: bool,
    actually_visible: bool,
    hotkeys_registered: bool,
    timer_running: bool,
    last_toggle_ms: u64,
    epoch: std::time::Instant,
    timeline: Option<TimelineStrip>,
    offset_left: i32,
    offset_top: i32,
    dragging_window: bool,
    drag_start_cursor: POINT,
    drag_start_win: POINT,
    active_slider: Option<SliderKind>,
    hovered: Option<HoverTarget>,
    feedback_expanded: bool,
    compact_mode: bool,
    last_fb_click: Option<(usize, u64)>, // (issue_idx, epoch_ms) — brief visual confirmation flash
    last_fb_any_ms: u64,                 // 1s cooldown prevents accidental double-logging
    last_pos: Option<(i32, i32)>,        // Cached window pos to avoid redundant 6.7Hz SetWindowPos churn
    dpi_scale: f32,
    last_width: i32,
    last_height: i32,
    f_title: isize,
    f_speed: isize,
    f_label: isize,
    f_value: isize,
    f_small: isize,
    f_tip: isize,
}

impl OverlayUi {
    unsafe fn new(hwnd: isize) -> Self {
        let face = to_wide(pick_ui_font(hwnd));
        Self {
            hwnd,
            our_pid: GetCurrentProcessId(),
            vlc_hwnd: 0,
            user_wants_visible: false,
            actually_visible: false,
            hotkeys_registered: false,
            timer_running: false,
            last_toggle_ms: 0,
            epoch: std::time::Instant::now(),
            timeline: None,
            offset_left: 24,
            offset_top: 48,
            dragging_window: false,
            drag_start_cursor: POINT::default(),
            drag_start_win: POINT::default(),
            active_slider: None,
            hovered: None,
            feedback_expanded: false,
            compact_mode: false,
            last_fb_click: None,
            last_fb_any_ms: 0,
            last_pos: None,
            dpi_scale: query_dpi_scale(hwnd),
            last_width: PANEL_W,
            last_height: PANEL_H_COMPACT,
            f_title: CreateFontW(-13, 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_speed: CreateFontW(-30, 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_label: CreateFontW(-11, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_value: CreateFontW(-15, 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_small: CreateFontW(-11, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_tip: CreateFontW(-10, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
        }
    }

    unsafe fn destroy_fonts(&mut self) {
        for f in [self.f_title, self.f_speed, self.f_label, self.f_value, self.f_small, self.f_tip] {
            if f != 0 {
                DeleteObject(f);
            }
        }
    }

    unsafe fn is_vlc_foreground(&mut self) -> bool {
        let fg = GetForegroundWindow();
        if fg == 0 {
            return false;
        }
        let strip_hwnd = self.timeline.as_ref().map(|t| t.hwnd()).unwrap_or(0);
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, &mut pid);
        if pid != self.our_pid {
            return false;
        }
        // Only anchor to VLC's real visible player window (never overlay, strip, or minimized window).
        if fg != self.hwnd && fg != strip_hwnd {
            if IsIconic(fg) != 0 || IsWindowVisible(fg) == 0 {
                return false;
            }
            let mut vr = RECT::default();
            if GetWindowRect(fg, &mut vr) != 0 && vr.width() >= 240 && vr.height() >= 200 {
                self.vlc_hwnd = fg;
            }
            return true;
        }
        // Foreground is our own overlay/strip: only keep visible while VLC itself is visible & NOT minimized!
        self.vlc_hwnd != 0 && IsIconic(self.vlc_hwnd) == 0 && IsWindowVisible(self.vlc_hwnd) != 0
    }

    unsafe fn set_hotkeys(&mut self, active: bool) {
        if active == self.hotkeys_registered {
            return;
        }
        if active {
            let mut ov_alt = false;
            if RegisterHotKey(self.hwnd, HOTKEY_OVERLAY_ID, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, VK_S) == 0 {
                ov_alt = RegisterHotKey(self.hwnd, HOTKEY_OVERLAY_ID, MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, VK_S) != 0;
            }
            let mut tg_alt = false;
            if RegisterHotKey(self.hwnd, HOTKEY_TOGGLE_ID, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, VK_D) == 0 {
                tg_alt = RegisterHotKey(self.hwnd, HOTKEY_TOGGLE_ID, MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, VK_D) != 0;
            }
            shared().set_hotkey_fallback(ov_alt, tg_alt);
            self.hotkeys_registered = true;
        } else {
            UnregisterHotKey(self.hwnd, HOTKEY_OVERLAY_ID);
            UnregisterHotKey(self.hwnd, HOTKEY_TOGGLE_ID);
            self.hotkeys_registered = false;
        }
    }

    fn toggle_overlay_debounced(&mut self) -> bool {
        let now = self.epoch.elapsed().as_millis() as u64;
        if now.saturating_sub(self.last_toggle_ms) < 280 {
            return false;
        }
        self.last_toggle_ms = now;
        true
    }

    unsafe fn set_timer(&mut self, run: bool) {
        if run == self.timer_running {
            return;
        }
        if run {
            // 150ms refresh only when visible AND VLC is focused (0% idle CPU otherwise!)
            SetTimer(self.hwnd, TIMER_REFRESH_ID, 150, core::ptr::null());
            self.timer_running = true;
        } else {
            KillTimer(self.hwnd, TIMER_REFRESH_ID);
            self.timer_running = false;
        }
    }

    #[inline]
    fn dp(&self, v: i32) -> i32 {
        (v as f32 * self.dpi_scale).round() as i32
    }

    #[inline]
    fn unscale(&self, v: i32) -> i32 {
        (v as f32 / self.dpi_scale.max(0.5)).round() as i32
    }

    unsafe fn refresh_dpi(&mut self) {
        let next = query_dpi_scale(self.hwnd);
        if (next - self.dpi_scale).abs() >= 0.05 {
            self.dpi_scale = next;
            let pw = self.dp(self.last_width);
            let ph = self.dp(self.last_height);
            SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, pw, ph, SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER);
            self.last_pos = None;
        }
    }

    unsafe fn position_over_vlc(&mut self, force_z: bool) {
        self.refresh_dpi();
        let pw = self.dp(self.last_width);
        let ph = self.dp(self.last_height);
        let mut mon_rect = RECT::new(0, 0, GetSystemMetrics(SM_CXSCREEN).max(800), GetSystemMetrics(SM_CYSCREEN).max(600));
        let (x, y) = if self.vlc_hwnd != 0 && IsIconic(self.vlc_hwnd) == 0 {
            let hmon = MonitorFromWindow(self.vlc_hwnd, MONITOR_DEFAULTTONEAREST);
            if hmon != 0 {
                let mut mi = core::mem::zeroed::<MONITORINFO>();
                mi.cb_size = core::mem::size_of::<MONITORINFO>() as u32;
                if GetMonitorInfoW(hmon, &mut mi) != 0 {
                    mon_rect = mi.rc_work;
                }
            }
            let mut vr = RECT::default();
            if GetWindowRect(self.vlc_hwnd, &mut vr) != 0 && vr.width() >= 240 && vr.height() >= 200 {
                let px = (vr.left + self.offset_left).clamp(vr.left + 8, (vr.right - pw - 8).max(vr.left + 8));
                let py = (vr.top + self.offset_top).clamp(vr.top + 8, (vr.bottom - ph - 8).max(vr.top + 8));
                (px, py)
            } else {
                (mon_rect.left + 28, mon_rect.top + 48)
            }
        } else {
            (mon_rect.left + 28, mon_rect.top + 48)
        };
        let cx = x.clamp(mon_rect.left + 4, (mon_rect.right - pw - 4).max(mon_rect.left + 4));
        let cy = y.clamp(mon_rect.top + 4, (mon_rect.bottom - ph - 4).max(mon_rect.top + 4));
        if force_z || self.last_pos != Some((cx, cy)) {
            self.last_pos = Some((cx, cy));
            SetWindowPos(self.hwnd, HWND_TOPMOST, cx, cy, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    fn panel_size(&self, is_custom: bool, show_feedback: bool) -> (i32, i32) {
        if self.compact_mode {
            (STRIP_W, STRIP_H)
        } else {
            (PANEL_W, target_panel_height(is_custom, show_feedback))
        }
    }

    unsafe fn sync_height_ex(&mut self, is_custom: bool, show_feedback: bool) {
        let (target_w, target_h) = self.panel_size(is_custom, show_feedback);
        if target_w != self.last_width || target_h != self.last_height {
            self.last_width = target_w;
            self.last_height = target_h;
            self.last_pos = None;
            SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, self.dp(target_w), self.dp(target_h), SWP_NOMOVE | SWP_NOACTIVATE);
        }
    }

    unsafe fn sync_height(&mut self, is_custom: bool) {
        let fb = shared().get_telemetry().feedback_prompt || self.feedback_expanded;
        self.sync_height_ex(is_custom, fb);
    }

    unsafe fn set_compact_mode(&mut self, compact: bool) {
        if self.compact_mode == compact {
            return;
        }
        self.compact_mode = compact;
        self.hovered = None;
        self.active_slider = None;
        self.dragging_window = false;
        self.sync_focus_state();
    }

    /// Ensures the overlay & hotkeys are strictly scoped to VLC's window.
    unsafe fn sync_focus_state(&mut self) {
        let vlc_focused = self.is_vlc_foreground();
        self.set_hotkeys(vlc_focused);

        let should_show = self.user_wants_visible && vlc_focused;
        let tel = shared().get_telemetry();
        // Progress bar hides in compact mode, and toggles with the overlay via Ctrl+Shift+S!
        let show_strip = should_show && !self.compact_mode && tel.length_us > 0;

        if let Some(ref mut strip) = self.timeline {
            let mut vr = RECT::default();
            if show_strip && self.vlc_hwnd != 0 && IsIconic(self.vlc_hwnd) == 0 && GetWindowRect(self.vlc_hwnd, &mut vr) != 0 && vr.width() > 240 {
                strip.sync(true, (vr.left, vr.top, vr.right, vr.bottom));
            } else {
                strip.sync(false, (0, 0, 0, 0));
            }
        }

        if should_show {
            let cfg = shared().get_config();
            self.sync_height(cfg.pace_mode == PaceMode::Custom);
            if !self.actually_visible || IsWindowVisible(self.hwnd) == 0 {
                self.position_over_vlc(true);
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                UpdateWindow(self.hwnd);
                self.actually_visible = true;
            } else if !self.dragging_window {
                self.position_over_vlc(false);
            }
            self.set_timer(true);
            InvalidateRect(self.hwnd, core::ptr::null(), 0);
        } else {
            // Clear stuck hover/drag state when hiding on minimize or Alt-Tab!
            self.hovered = None;
            if self.dragging_window || self.active_slider.is_some() {
                self.dragging_window = false;
                self.active_slider = None;
                ReleaseCapture();
            }
            // Always verify actual OS visibility so overlay can NEVER stay stuck over other apps!
            if self.actually_visible || IsWindowVisible(self.hwnd) != 0 {
                SetWindowPos(
                    self.hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_HIDEWINDOW,
                );
                ShowWindow(self.hwnd, SW_HIDE);
                self.actually_visible = false;
            }
            self.set_timer(show_strip);
        }
    }

    unsafe fn set_user_visible(&mut self, show: bool) {
        self.user_wants_visible = show;
        self.sync_focus_state();
    }
}

unsafe extern "system" fn win_event_cb(
    _hook: isize,
    _event: u32,
    _hwnd: isize,
    _id_obj: i32,
    _id_child: i32,
    _id_thread: u32,
    _time: u32,
) {
    let h = OVERLAY_HWND.load(Ordering::Acquire);
    if h != 0 {
        PostMessageW(h, WM_APP_FOCUS_CHANGED, 0, 0);
    }
}

static OVERLAY_UI_PTR: AtomicIsize = AtomicIsize::new(0);
static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
static OVERLAY_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static OVERLAY_ACTIVE: AtomicBool = AtomicBool::new(false);

unsafe fn draw_round_box(hdc: isize, r: RECT, fill: u32, border: u32, radius: i32) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, pen);
    RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(hdc, old_b);
    SelectObject(hdc, old_p);
    DeleteObject(brush);
    DeleteObject(pen);
}

/// Crisp vector-drawn thumbs-up / thumbs-down icon (zero font/emoji fallback risk on any Windows build).
unsafe fn draw_thumb_icon(hdc: isize, r: RECT, up: bool, color: u32) {
    let cx = (r.left + r.right) / 2;
    let cy = (r.top + r.bottom) / 2;
    let brush = CreateSolidBrush(color);
    let pen = CreatePen(PS_SOLID, 1, color);
    let ob = SelectObject(hdc, brush);
    let op = SelectObject(hdc, pen);
    if up {
        // Cuff on left
        Rectangle(hdc, cx - 6, cy - 1, cx - 3, cy + 5);
        // Hand + upward thumb polygon
        let pts = [
            POINT { x: cx - 2, y: cy - 1 },
            POINT { x: cx + 1, y: cy - 6 },
            POINT { x: cx + 2, y: cy - 6 },
            POINT { x: cx + 2, y: cy - 2 },
            POINT { x: cx + 6, y: cy - 2 },
            POINT { x: cx + 5, y: cy + 5 },
            POINT { x: cx - 2, y: cy + 5 },
        ];
        Polygon(hdc, pts.as_ptr(), pts.len() as i32);
    } else {
        // Cuff on left
        Rectangle(hdc, cx - 6, cy - 5, cx - 3, cy + 1);
        // Hand + downward thumb polygon
        let pts = [
            POINT { x: cx - 2, y: cy + 1 },
            POINT { x: cx + 1, y: cy + 6 },
            POINT { x: cx + 2, y: cy + 6 },
            POINT { x: cx + 2, y: cy + 2 },
            POINT { x: cx + 6, y: cy + 2 },
            POINT { x: cx + 5, y: cy - 5 },
            POINT { x: cx - 2, y: cy - 5 },
        ];
        Polygon(hdc, pts.as_ptr(), pts.len() as i32);
    }
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(brush);
    DeleteObject(pen);
}

unsafe fn draw_text(hdc: isize, font: isize, color: u32, text: &str, mut r: RECT, align: u32) {
    let wide = to_wide(text);
    let old_f = SelectObject(hdc, font);
    SetTextColor(hdc, color);
    DrawTextW(hdc, wide.as_ptr(), -1, &mut r, align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
    SelectObject(hdc, old_f);
}

unsafe fn draw_compact_icon(hdc: isize, r: RECT, color: u32) {
    let cx = (r.left + r.right) / 2;
    let cy = (r.top + r.bottom) / 2;
    let brush = CreateSolidBrush(color);
    let bar = RECT::new(cx - 4, cy - 1, cx + 5, cy + 1);
    FillRect(hdc, &bar, brush);
    DeleteObject(brush);
}

unsafe fn draw_close_icon(hdc: isize, r: RECT, color: u32) {
    let cx = (r.left + r.right) / 2;
    let cy = (r.top + r.bottom) / 2;
    let pen = CreatePen(PS_SOLID, 2, color);
    let op = SelectObject(hdc, pen);
    MoveToEx(hdc, cx - 4, cy - 4, core::ptr::null_mut());
    LineTo(hdc, cx + 4, cy + 4);
    MoveToEx(hdc, cx + 4, cy - 4, core::ptr::null_mut());
    LineTo(hdc, cx - 4, cy + 4);
    SelectObject(hdc, op);
    DeleteObject(pen);
}

unsafe fn draw_power_icon(hdc: isize, r: RECT, color: u32) {
    let cx = (r.left + r.right) / 2;
    let cy = (r.top + r.bottom) / 2;
    let pen = CreatePen(PS_SOLID, 2, color);
    let op = SelectObject(hdc, pen);
    // Counter-clockwise arc leaving a clean gap at 12 o'clock for the power stem
    Arc(hdc, cx - 4, cy - 4, cx + 5, cy + 5, cx - 3, cy - 4, cx + 3, cy - 4);
    MoveToEx(hdc, cx, cy - 5, core::ptr::null_mut());
    LineTo(hdc, cx, cy);
    SelectObject(hdc, op);
    DeleteObject(pen);
}

unsafe fn draw_maximize_icon(hdc: isize, r: RECT, color: u32) {
    let cx = (r.left + r.right) / 2;
    let cy = (r.top + r.bottom) / 2;
    let pen = CreatePen(PS_SOLID, 1, color);
    let null_b = GetStockObject(NULL_BRUSH);
    let op = SelectObject(hdc, pen);
    let ob = SelectObject(hdc, null_b);
    // Crisp hollow square maximize icon (matching 9px chrome geometry)
    Rectangle(hdc, cx - 4, cy - 4, cx + 5, cy + 5);
    SelectObject(hdc, op);
    SelectObject(hdc, ob);
    DeleteObject(pen);
    // Slightly bolder top bar for unmistakable maximize silhouette
    let brush = CreateSolidBrush(color);
    let bar_r = RECT::new(cx - 4, cy - 4, cx + 5, cy - 2);
    FillRect(hdc, &bar_r, brush);
    DeleteObject(brush);
}

fn status_badge(cfg: &SpeedConfig, tel: &crate::shared::LiveTelemetry) -> (&'static str, u32, u32) {
    let dot_color = if !cfg.enabled {
        COL_OFF
    } else if !tel.filter_active {
        COL_MUTED
    } else if let Some(seg_kind) = tel.active_segment {
        match seg_kind {
            SegmentKind::TitleMontage => COL_MONTAGE,
            SegmentKind::Song => COL_SONG,
        }
    } else if tel.manual_override {
        COL_AMBER
    } else {
        match tel.mode {
            SpeedMode::Off => COL_OFF,
            SpeedMode::Dialogue => COL_GREEN,
            SpeedMode::Hold => COL_AMBER,
            SpeedMode::Fast => COL_ACCENT,
        }
    };

    let badge_label = if !cfg.enabled {
        "Paused"
    } else if !tel.playing {
        "Ready"
    } else if tel.manual_override {
        "Manual"
    } else if let Some(seg_kind) = tel.active_segment {
        match seg_kind {
            SegmentKind::TitleMontage => "Montage",
            SegmentKind::Song => "Song",
        }
    } else if !tel.filter_active {
        "No audio"
    } else {
        match tel.mode {
            SpeedMode::Off => "Off",
            SpeedMode::Dialogue => "Dialogue",
            SpeedMode::Hold => "Hold",
            SpeedMode::Fast => "Fast",
        }
    };

    let badge_color = if tel.manual_override {
        COL_AMBER
    } else {
        match tel.active_segment {
            Some(SegmentKind::TitleMontage) if cfg.enabled => COL_MONTAGE,
            Some(SegmentKind::Song) if cfg.enabled => COL_SONG,
            _ => if tel.mode == SpeedMode::Dialogue && cfg.enabled { COL_GREEN } else { COL_MUTED },
        }
    };

    (badge_label, badge_color, dot_color)
}

unsafe fn paint_overlay(ui: &mut OverlayUi) {
    let cfg = shared().get_config();
    let tel = shared().get_telemetry();
    let is_custom = cfg.pace_mode == PaceMode::Custom;
    let show_feedback = tel.feedback_prompt || ui.feedback_expanded;
    ui.sync_height_ex(is_custom, show_feedback);

    let mut ps = core::mem::zeroed::<PAINTSTRUCT>();
    let hdc_win = BeginPaint(ui.hwnd, &mut ps);
    let mut client_phys = RECT::default();
    GetClientRect(ui.hwnd, &mut client_phys);
    let w_phys = client_phys.width().max(1);
    let h_phys = client_phys.height().max(1);
    let (w, h) = ui.panel_size(is_custom, show_feedback);
    let client = RECT::new(0, 0, w, h);

    let mem_dc = CreateCompatibleDC(hdc_win);
    let bmp = CreateCompatibleBitmap(hdc_win, w_phys, h_phys);
    let old_bmp = SelectObject(mem_dc, bmp);

    let use_xform = (ui.dpi_scale - 1.0).abs() >= 0.02;
    if use_xform {
        SetGraphicsMode(mem_dc, GM_ADVANCED);
        let xf = XFORM {
            e_m11: ui.dpi_scale,
            e_m12: 0.0,
            e_m21: 0.0,
            e_m22: ui.dpi_scale,
            e_dx: 0.0,
            e_dy: 0.0,
        };
        SetWorldTransform(mem_dc, &xf);
    }

    SetBkMode(mem_dc, TRANSPARENT);

    // Near-opaque neutral graphite surface (keeps ClearType LCD subpixel text razor-sharp!)
    let bg_brush = CreateSolidBrush(COL_BG);
    FillRect(mem_dc, &client, bg_brush);
    DeleteObject(bg_brush);
    let border_pen = CreatePen(PS_SOLID, 1, rgb(64, 64, 68));
    let null_b = GetStockObject(NULL_BRUSH);
    let op = SelectObject(mem_dc, border_pen);
    let ob = SelectObject(mem_dc, null_b);
    RoundRect(mem_dc, 0, 0, w, h, if ui.compact_mode { 8 } else { 10 }, if ui.compact_mode { 8 } else { 10 });
    SelectObject(mem_dc, op);
    SelectObject(mem_dc, ob);
    DeleteObject(border_pen);

    let (badge_label, badge_color, accent) = status_badge(&cfg, &tel);

    if ui.compact_mode {
        // Ultra-slim rectangular strip: status dot + playback speed + clickable Power / Maximize / Close icons
        let dot_b = CreateSolidBrush(accent);
        let dot_p = CreatePen(PS_SOLID, 1, accent);
        let od_b = SelectObject(mem_dc, dot_b);
        let od_p = SelectObject(mem_dc, dot_p);
        Ellipse(mem_dc, 10, 15, 16, 21);
        SelectObject(mem_dc, od_b);
        SelectObject(mem_dc, od_p);
        DeleteObject(dot_b);
        DeleteObject(dot_p);

        let speed_str = format!("{:.2}x", tel.current_rate);
        draw_text(
            mem_dc,
            ui.f_value,
            if cfg.enabled { COL_TEXT } else { COL_MUTED },
            &speed_str,
            RECT::new(22, 6, 82, 30),
            DT_LEFT,
        );

        let p_hov = ui.hovered == Some(HoverTarget::Power);
        let (p_fill, p_border, p_icon) = if cfg.enabled {
            (if p_hov { rgb(46, 72, 112) } else { COL_PILL_ACTIVE }, COL_ACCENT, COL_TEXT)
        } else {
            (if p_hov { COL_PILL_HOVER } else { COL_PILL_BG }, if p_hov { COL_ACCENT } else { COL_CARD_BORDER }, if p_hov { COL_TEXT } else { COL_MUTED })
        };
        draw_round_box(mem_dc, RECT_STRIP_POWER, p_fill, p_border, 5);
        draw_power_icon(mem_dc, RECT_STRIP_POWER, p_icon);

        let ex_hov = ui.hovered == Some(HoverTarget::Expand);
        draw_round_box(
            mem_dc,
            RECT_EXPAND,
            if ex_hov { COL_PILL_ACTIVE } else { COL_PILL_BG },
            if ex_hov { COL_ACCENT } else { COL_CARD_BORDER },
            5,
        );
        draw_maximize_icon(mem_dc, RECT_EXPAND, if ex_hov { COL_TEXT } else { COL_MUTED });

        let sc_hov = ui.hovered == Some(HoverTarget::Close);
        draw_round_box(
            mem_dc,
            RECT_STRIP_CLOSE,
            if sc_hov { COL_PILL_HOVER } else { COL_PILL_BG },
            COL_CARD_BORDER,
            5,
        );
        draw_close_icon(mem_dc, RECT_STRIP_CLOSE, if sc_hov { COL_TEXT } else { COL_MUTED });

        if use_xform {
            ModifyWorldTransform(mem_dc, core::ptr::null(), MWT_IDENTITY);
        }
        BitBlt(hdc_win, 0, 0, w_phys, h_phys, mem_dc, 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        DeleteObject(bmp);
        DeleteDC(mem_dc);
        EndPaint(ui.hwnd, &ps);
        return;
    }

    // --- Clean neutral header (sentence case, single restrained status dot) ---
    let dot_b = CreateSolidBrush(accent);
    let dot_p = CreatePen(PS_SOLID, 1, accent);
    let od_b = SelectObject(mem_dc, dot_b);
    let od_p = SelectObject(mem_dc, dot_p);
    Ellipse(mem_dc, PAD, 18, PAD + 8, 26);
    SelectObject(mem_dc, od_b);
    SelectObject(mem_dc, od_p);
    DeleteObject(dot_b);
    DeleteObject(dot_p);

    draw_text(
        mem_dc,
        ui.f_title,
        COL_TEXT,
        "Smart Speed",
        RECT::new(27, 10, 116, 34),
        DT_LEFT,
    );

    // Subtle monochrome engine tag (`AI` or `DSP`)
    let is_ai = shared().using_neural_vad();
    let ai_rect = RECT::new(118, 14, 144, 30);
    draw_round_box(mem_dc, ai_rect, COL_CARD, COL_CARD_BORDER, 4);
    draw_text(
        mem_dc,
        ui.f_tip,
        if is_ai { COL_TEXT } else { COL_MUTED },
        if is_ai { "AI" } else { "DSP" },
        ai_rect,
        DT_CENTER,
    );

    // Subtle Thumbs Up & Thumbs Down buttons (neutral graphite, tinted only on hover/active)
    let up_hov = ui.hovered == Some(HoverTarget::ThumbsUp);
    draw_round_box(
        mem_dc,
        RECT_THUMBS_UP,
        if up_hov { COL_PILL_HOVER } else { COL_PILL_BG },
        if up_hov { COL_CARD_HILITE } else { COL_CARD_BORDER },
        6,
    );
    draw_thumb_icon(mem_dc, RECT_THUMBS_UP, true, if up_hov { COL_GREEN } else { COL_MUTED });

    let dn_hov = ui.hovered == Some(HoverTarget::ThumbsDown);
    let dn_on = show_feedback;
    draw_round_box(
        mem_dc,
        RECT_THUMBS_DOWN,
        if dn_on || dn_hov { COL_PILL_HOVER } else { COL_PILL_BG },
        if dn_on { COL_AMBER } else if dn_hov { COL_CARD_HILITE } else { COL_CARD_BORDER },
        6,
    );
    draw_thumb_icon(mem_dc, RECT_THUMBS_DOWN, false, if dn_on || dn_hov { COL_AMBER } else { COL_MUTED });

    // Clean ON / OFF button
    let p_hov = ui.hovered == Some(HoverTarget::Power);
    let (p_fill, p_border, p_txt) = if cfg.enabled {
        (if p_hov { rgb(46, 72, 112) } else { COL_PILL_ACTIVE }, COL_ACCENT, COL_TEXT)
    } else {
        (if p_hov { COL_PILL_HOVER } else { COL_PILL_BG }, COL_CARD_BORDER, COL_MUTED)
    };
    draw_round_box(mem_dc, RECT_POWER, p_fill, p_border, 6);
    draw_text(
        mem_dc,
        ui.f_label,
        p_txt,
        if cfg.enabled { "On" } else { "Off" },
        RECT_POWER,
        DT_CENTER,
    );

    // Flat Compact-strip button
    let cmp_hov = ui.hovered == Some(HoverTarget::Compact);
    draw_round_box(
        mem_dc,
        RECT_COMPACT,
        if cmp_hov { COL_PILL_HOVER } else { COL_PILL_BG },
        if cmp_hov { COL_ACCENT } else { COL_CARD_BORDER },
        6,
    );
    draw_compact_icon(mem_dc, RECT_COMPACT, if cmp_hov { COL_TEXT } else { COL_MUTED });

    // Flat Close button
    let c_hov = ui.hovered == Some(HoverTarget::Close);
    draw_round_box(
        mem_dc,
        RECT_CLOSE,
        if c_hov { COL_PILL_HOVER } else { COL_PILL_BG },
        COL_CARD_BORDER,
        6,
    );
    draw_close_icon(mem_dc, RECT_CLOSE, if c_hov { COL_TEXT } else { COL_MUTED });

    // --- Hero panel: Crisp white live speed + flat status tag + slim speech meter ---
    draw_round_box(mem_dc, RECT_HERO, COL_CARD, COL_CARD_BORDER, 6);
    let speed_str = format!("{:.2}x", tel.current_rate);
    draw_text(
        mem_dc,
        ui.f_speed,
        if cfg.enabled { COL_TEXT } else { COL_MUTED },
        &speed_str,
        RECT::new(RECT_HERO.left + 12, RECT_HERO.top + 4, RECT_HERO.left + 128, RECT_HERO.bottom - 4),
        DT_LEFT,
    );

    let badge_rect = RECT::new(RECT_HERO.right - 88, RECT_HERO.top + 11, RECT_HERO.right - 12, RECT_HERO.top + 29);
    draw_round_box(mem_dc, badge_rect, COL_BG, COL_CARD_BORDER, 4);
    draw_text(mem_dc, ui.f_label, badge_color, badge_label, badge_rect, DT_CENTER);

    // Slim 4px neutral speech activity meter
    let meter_rect = RECT::new(RECT_HERO.left + 132, RECT_HERO.top + 38, RECT_HERO.right - 12, RECT_HERO.top + 42);
    draw_round_box(mem_dc, meter_rect, COL_TRACK, COL_TRACK, 2);
    let fill_w = ((meter_rect.width() as f32) * tel.speech_score.clamp(0.0, 1.0)).round() as i32;
    if fill_w > 2 {
        let mfill = RECT::new(meter_rect.left, meter_rect.top, meter_rect.left + fill_w, meter_rect.bottom);
        let mc = if tel.speech_detected { COL_GREEN } else { rgb(120, 128, 140) };
        draw_round_box(mem_dc, mfill, mc, mc, 2);
    }

    // --- 2x2 Stats Grid (clean flat surface) ---
    draw_round_box(mem_dc, RECT_STATS, COL_CARD, COL_CARD_BORDER, 6);
    let mid_x = (RECT_STATS.left + RECT_STATS.right) / 2;
    let mid_y = (RECT_STATS.top + RECT_STATS.bottom) / 2;

    let (eta_v, end_v, saved_v, saved_pct, total_v) = match tel.eta {
        Some(e) => {
            let total_play_s = if tel.total_movie_smart_s > 0.0 {
                tel.total_movie_smart_s
            } else if tel.length_us > 0 {
                (tel.length_us as f64 / 1_000_000.0) / e.effective_speed.max(0.25)
            } else {
                0.0
            };
            let saved_total = if tel.total_movie_saved_s > 0.0 {
                tel.total_movie_saved_s
            } else {
                e.saved_s
            };
            let denom_s = if tel.total_movie_saved_s > 0.0 && tel.length_us > 0 {
                tel.length_us as f64 / 1_000_000.0
            } else {
                e.remaining_media_s
            };
            let pct = if denom_s > 1.0 && saved_total >= 1.0 {
                Some(((saved_total / denom_s) * 100.0).round().clamp(0.0, 99.0) as u32)
            } else {
                None
            };
            (
                format_duration(e.eta_smart_s),
                format_finish_clock(tel.now_hms, e.eta_smart_s),
                if saved_total >= 5.0 { format_duration(saved_total) } else { "—".into() },
                pct,
                if total_play_s > 0.0 { format_duration(total_play_s) } else { "—".into() },
            )
        }
        None => ("—".into(), "—".into(), "—".into(), None, "—".into()),
    };

    let saved_cell = RECT::new(mid_x + 6, mid_y + 2, RECT_STATS.right - 12, RECT_STATS.bottom - 4);
    let cells = [
        ("ETA", eta_v.as_str(), RECT::new(RECT_STATS.left + 12, RECT_STATS.top + 6, mid_x - 6, mid_y)),
        ("Finishes", end_v.as_str(), RECT::new(mid_x + 6, RECT_STATS.top + 6, RECT_STATS.right - 12, mid_y)),
        ("Total time", total_v.as_str(), RECT::new(RECT_STATS.left + 12, mid_y + 2, mid_x - 6, RECT_STATS.bottom - 4)),
    ];
    for (lbl, val, r) in cells {
        draw_text(mem_dc, ui.f_tip, COL_MUTED, lbl, RECT::new(r.left, r.top, r.right, r.top + 13), DT_LEFT);
        draw_text(mem_dc, ui.f_value, COL_TEXT, val, RECT::new(r.left, r.top + 13, r.right, r.bottom), DT_LEFT);
    }
    // Saved duration + quiet inline percentage (no loud neon pill)
    draw_text(mem_dc, ui.f_tip, COL_MUTED, "Saved", RECT::new(saved_cell.left, saved_cell.top, saved_cell.right, saved_cell.top + 13), DT_LEFT);
    let saved_disp = match saved_pct {
        Some(p) if p > 0 => format!("{saved_v} ({p}%)"),
        _ => saved_v,
    };
    draw_text(
        mem_dc,
        ui.f_value,
        COL_TEXT,
        &saved_disp,
        RECT::new(saved_cell.left, saved_cell.top + 13, saved_cell.right, saved_cell.bottom),
        DT_LEFT,
    );

    // --- Flat neutral Pace Mode controls (single restrained blue accent on active) ---
    let modes = [PaceMode::Relaxed, PaceMode::Balanced, PaceMode::Turbo, PaceMode::Custom];
    for (idx, m) in modes.iter().enumerate() {
        let r = pace_pill_rect(idx);
        let active = cfg.pace_mode == *m;
        let hovered = ui.hovered == Some(HoverTarget::Pace(*m));
        let (fill, border, txt_col) = if active {
            (COL_PILL_ACTIVE, COL_ACCENT, COL_TEXT)
        } else if hovered {
            (COL_PILL_HOVER, COL_CARD_HILITE, COL_TEXT)
        } else {
            (COL_PILL_BG, COL_CARD_BORDER, COL_MUTED)
        };
        draw_round_box(mem_dc, r, fill, border, 5);
        draw_text(mem_dc, ui.f_label, txt_col, m.label(), r, DT_CENTER);
    }

    // --- Neutral 2x2 action toggles with tiny color dot legend ---
    let skip_items = [
        ("Skip montage", cfg.skip_title_montage, COL_MONTAGE),
        ("Skip songs", cfg.skip_songs, COL_SONG),
    ];
    for (idx, (lbl, on, dot_col)) in skip_items.iter().enumerate() {
        let r = skip_pill_rect(idx);
        let hov = ui.hovered == Some(HoverTarget::Action(idx));
        draw_round_box(
            mem_dc,
            r,
            if *on { COL_PILL_ACTIVE } else if hov { COL_PILL_HOVER } else { COL_PILL_BG },
            if *on { COL_ACCENT } else if hov { COL_CARD_HILITE } else { COL_CARD_BORDER },
            5,
        );
        let dc = if *on { *dot_col } else { COL_OFF };
        let db = CreateSolidBrush(dc);
        let dp = CreatePen(PS_SOLID, 1, dc);
        let odb = SelectObject(mem_dc, db);
        let odp = SelectObject(mem_dc, dp);
        let cy = (r.top + r.bottom) / 2;
        Ellipse(mem_dc, r.left + 12, cy - 3, r.left + 18, cy + 3);
        SelectObject(mem_dc, odb);
        SelectObject(mem_dc, odp);
        DeleteObject(db);
        DeleteObject(dp);
        draw_text(
            mem_dc,
            ui.f_label,
            if *on || hov { COL_TEXT } else { COL_MUTED },
            lbl,
            RECT::new(r.left + 22, r.top, r.right - 6, r.bottom),
            DT_LEFT,
        );
    }

    // Row 2 Left: Subs toggle (sidecar SRT/VTT or embedded MKV subtitle track)
    let sub_rect = skip_pill_rect(2);
    let sub_hov = ui.hovered == Some(HoverTarget::Action(2));
    let (sub_lbl, sub_fill, sub_border, sub_txt) = if !tel.subs_available {
        ("No subtitles".to_string(), COL_PILL_BG, COL_CARD_BORDER, rgb(108, 110, 116))
    } else if tel.subs_loading {
        ("Loading subs...".to_string(), COL_PILL_ACTIVE, COL_ACCENT, COL_TEXT)
    } else if cfg.use_synced_subs {
        let lbl = match tel.subs_match_pct {
            Some(p) => format!("Subs synced ({p}%)"),
            None => "Subs synced".to_string(),
        };
        (lbl, COL_PILL_ACTIVE, COL_ACCENT, COL_TEXT)
    } else if tel.subs_is_embedded {
        (
            "Embedded subs".to_string(),
            if sub_hov { COL_PILL_HOVER } else { COL_PILL_BG },
            if sub_hov { COL_CARD_HILITE } else { COL_CARD_BORDER },
            if sub_hov { COL_TEXT } else { COL_MUTED },
        )
    } else {
        (
            "Use subtitles".to_string(),
            if sub_hov { COL_PILL_HOVER } else { COL_PILL_BG },
            if sub_hov { COL_CARD_HILITE } else { COL_CARD_BORDER },
            if sub_hov { COL_TEXT } else { COL_MUTED },
        )
    };
    draw_round_box(mem_dc, sub_rect, sub_fill, sub_border, 5);
    draw_text(mem_dc, ui.f_label, sub_txt, &sub_lbl, sub_rect, DT_CENTER);

    // Row 2 Right: Scan / Pause / Resume / Rescan button
    let scan_rect = skip_pill_rect(3);
    let scan_hov = ui.hovered == Some(HoverTarget::Action(3));
    let (scan_lbl, scan_fill, scan_border, scan_txt) = if tel.scan_complete {
        (
            if scan_hov { "Rescan movie".to_string() } else { "Scanned · Rescan".to_string() },
            if scan_hov { COL_PILL_HOVER } else { COL_PILL_BG },
            if scan_hov { COL_ACCENT } else { COL_CARD_BORDER },
            if scan_hov { COL_TEXT } else { COL_MUTED },
        )
    } else if tel.scan_paused && tel.scan_progress > 0.0 {
        (
            format!("Resume ({:.0}%)", tel.scan_progress * 100.0),
            if scan_hov { rgb(56, 46, 20) } else { COL_PILL_BG },
            COL_AMBER,
            COL_TEXT,
        )
    } else if tel.scan_progress > 0.0 {
        (format!("Pause ({:.0}%)", tel.scan_progress * 100.0), COL_PILL_ACTIVE, COL_ACCENT, COL_TEXT)
    } else {
        (
            "Scan movie".to_string(),
            if scan_hov { COL_PILL_HOVER } else { COL_PILL_BG },
            if scan_hov { COL_ACCENT } else { COL_CARD_BORDER },
            COL_TEXT,
        )
    };
    draw_round_box(mem_dc, scan_rect, scan_fill, scan_border, 5);
    draw_text(mem_dc, ui.f_label, scan_txt, &scan_lbl, scan_rect, DT_CENTER);

    // --- Custom Sliders (only when Custom pace mode is active) ---
    if is_custom {
        let rows: [(SliderKind, &str, String); 4] = [
            (SliderKind::Dialogue, "Dialogue Speed (boost)", format!("{:.2}x", cfg.dialogue_speed)),
            (SliderKind::Fast, "Fast Speed", format!("{:.2}x", cfg.fast_speed)),
            (SliderKind::Sensitivity, "Speech Sensitivity", format!("{:.0}%", cfg.sensitivity * 100.0)),
            (SliderKind::HoldMs, "Pause Hold", format!("{:.1}s", cfg.hold_after_speech_ms as f32 / 1000.0)),
        ];
        for (idx, (kind, label, val_str)) in rows.iter().enumerate() {
            let (lbl_r, tr_r) = slider_row_rect(idx);
            let is_dlg_1x = *kind == SliderKind::Dialogue && (cfg.dialogue_speed - 1.0).abs() < 0.01;
            draw_text(mem_dc, ui.f_small, COL_MUTED, label, lbl_r, DT_LEFT);
            if *kind == SliderKind::Dialogue {
                let pr = dialogue_1x_pill_rect();
                let hov = ui.hovered == Some(HoverTarget::Reset1x);
                draw_round_box(
                    mem_dc,
                    pr,
                    if is_dlg_1x { rgb(16, 66, 50) } else if hov { rgb(22, 54, 46) } else { COL_PILL_BG },
                    if is_dlg_1x || hov { COL_GREEN } else { COL_CARD_BORDER },
                    7,
                );
                draw_text(
                    mem_dc,
                    ui.f_label,
                    if is_dlg_1x || hov { COL_GREEN } else { COL_MUTED },
                    "1x",
                    pr,
                    DT_CENTER,
                );
            }
            draw_text(
                mem_dc,
                ui.f_small,
                if is_dlg_1x { COL_GREEN } else { COL_TEXT },
                val_str,
                lbl_r,
                DT_RIGHT,
            );

            let bar_col = if is_dlg_1x { COL_GREEN } else { COL_ACCENT };
            draw_round_box(mem_dc, tr_r, COL_TRACK, COL_TRACK, 4);
            let norm = slider_norm(&cfg, *kind);
            let kx = tr_r.left + ((tr_r.width() as f32) * norm).round() as i32;
            if kx > tr_r.left + 2 {
                draw_round_box(mem_dc, RECT::new(tr_r.left, tr_r.top, kx, tr_r.bottom), bar_col, bar_col, 4);
            }
            // Crisp emerald 1.00x detent notch on the Dialogue Speed track
            if *kind == SliderKind::Dialogue {
                let n1 = (1.0f32 - 0.75) / (2.0 - 0.75);
                let x1 = tr_r.left + ((tr_r.width() as f32) * n1).round() as i32;
                let tick_r = RECT::new(x1 - 1, tr_r.top - 4, x1 + 2, tr_r.bottom + 4);
                let tb = CreateSolidBrush(COL_GREEN);
                FillRect(mem_dc, &tick_r, tb);
                DeleteObject(tb);
            }
            let kb = CreateSolidBrush(if is_dlg_1x { rgb(220, 255, 240) } else { COL_TEXT });
            let kp = CreatePen(PS_SOLID, 1, bar_col);
            let okb = SelectObject(mem_dc, kb);
            let okp = SelectObject(mem_dc, kp);
            let cy = (tr_r.top + tr_r.bottom) / 2;
            Ellipse(mem_dc, kx - 6, cy - 6, kx + 6, cy + 6);
            SelectObject(mem_dc, okb);
            SelectObject(mem_dc, okp);
            DeleteObject(kb);
            DeleteObject(kp);
        }
    }

    // --- Self-improving Feedback Drawer (3x2 spacious grid + saved counters) ---
    if show_feedback {
        let by = feedback_base_y(is_custom);
        let (good_n, issue_n) = shared().feedback_counts();
        draw_text(
            mem_dc,
            ui.f_label,
            COL_MUTED,
            "Report issue (auto-tunes settings)",
            RECT::new(PAD + 2, by, w - PAD - 68, by + 16),
            DT_LEFT,
        );
        let cnt_r = RECT::new(w - PAD - 64, by, w - PAD, by + 16);
        draw_round_box(mem_dc, cnt_r, COL_CARD, COL_CARD_BORDER, 4);
        draw_text(mem_dc, ui.f_tip, COL_MUTED, &format!("+{good_n} / -{issue_n}"), cnt_r, DT_CENTER);

        let now_ms = ui.epoch.elapsed().as_millis() as u64;
        for (idx, reason) in FeedbackReason::ISSUES.iter().enumerate() {
            let r = feedback_btn_rect(idx, by);
            let hov = ui.hovered == Some(HoverTarget::FeedbackIssue(idx));
            let flashed = matches!(ui.last_fb_click, Some((ci, t0)) if ci == idx && now_ms.saturating_sub(t0) < 1200);
            draw_round_box(
                mem_dc,
                r,
                if flashed { COL_PILL_ACTIVE } else if hov { COL_PILL_HOVER } else { COL_PILL_BG },
                if flashed { COL_ACCENT } else if hov { COL_CARD_HILITE } else { COL_CARD_BORDER },
                5,
            );
            draw_text(
                mem_dc,
                ui.f_label,
                COL_TEXT,
                if flashed { "Logged ✓" } else { reason.label() },
                r,
                DT_CENTER,
            );
        }
    }

    // --- Footer: Hover tooltip alert / Feedback / Manual override / skip notice / hotkey hint ---
    let s_key = if tel.hotkey_overlay_alt { "Alt+Shift+S" } else { "Ctrl+Shift+S" };
    let d_key = if tel.hotkey_toggle_alt { "Alt+Shift+D" } else { "Ctrl+Shift+D" };
    let foot_box = RECT::new(PAD, h - 30, w - PAD, h - 8);
    if let Some(target) = ui.hovered {
        let (tip_txt, tip_accent, _tip_bg) = hover_tooltip(target);
        draw_round_box(mem_dc, foot_box, COL_CARD, COL_CARD_BORDER, 5);
        let txt_col = if matches!(target, HoverTarget::Pace(PaceMode::Turbo)) { tip_accent } else { COL_TEXT };
        draw_text(mem_dc, ui.f_tip, txt_col, tip_txt, foot_box, DT_CENTER);
    } else {
        let (footer, footer_col) = if let Some(ref fb) = tel.feedback_notice {
            (fb.clone(), COL_GREEN)
        } else if tel.manual_override && tel.manual_dialogue_alert {
            (format!("Dialogue at {:.2}x — pick a mode to slow", tel.current_rate), COL_AMBER)
        } else if tel.manual_override {
            (format!("Manual {:.2}x locked — pick a mode to resume", tel.current_rate), COL_AMBER)
        } else if let Some(ref note) = tel.skip_notice {
            (note.clone(), COL_TEXT)
        } else if !tel.scan_complete && tel.scan_paused && tel.scan_progress > 0.0 {
            (format!("Scan paused at {:.0}% — click Resume", tel.scan_progress * 100.0), COL_AMBER)
        } else if tel.playing && !tel.scan_complete && tel.scan_progress > 0.0 {
            (format!("Scanning {:.0}% · {} · {}", tel.scan_progress * 100.0, s_key, d_key), COL_MUTED)
        } else {
            (format!("{} Overlay · {} On/Off", s_key, d_key), COL_MUTED)
        };
        draw_text(mem_dc, ui.f_tip, footer_col, &footer, foot_box, DT_CENTER);
    }

    if use_xform {
        ModifyWorldTransform(mem_dc, core::ptr::null(), MWT_IDENTITY);
    }
    BitBlt(hdc_win, 0, 0, w_phys, h_phys, mem_dc, 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    DeleteObject(bmp);
    DeleteDC(mem_dc);
    EndPaint(ui.hwnd, &ps);
}

unsafe fn handle_slider_drag(ui: &OverlayUi, x: i32) {
    let Some(kind) = ui.active_slider else {
        return;
    };
    let idx = match kind {
        SliderKind::Dialogue => 0,
        SliderKind::Fast => 1,
        SliderKind::Sensitivity => 2,
        SliderKind::HoldMs => 3,
    };
    let (_, tr) = slider_row_rect(idx);
    let norm = (x - tr.left) as f32 / tr.width().max(1) as f32;
    shared().update_config(|c| apply_slider_value(c, kind, norm), false);
    InvalidateRect(ui.hwnd, core::ptr::null(), 0);
}

unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize {
    let ui_ptr = OVERLAY_UI_PTR.load(Ordering::Acquire) as *mut OverlayUi;
    match msg {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            if !ui_ptr.is_null() {
                paint_overlay(&mut *ui_ptr);
                return 0;
            }
        }
        WM_TIMER => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                if w_param == TIMER_FOCUS_ID {
                    let focused = ui.is_vlc_foreground();
                    ui.set_hotkeys(focused);
                    let vlc_hidden = ui.vlc_hwnd != 0
                        && (IsIconic(ui.vlc_hwnd) != 0 || IsWindowVisible(ui.vlc_hwnd) == 0);
                    let strip_vis = ui
                        .timeline
                        .as_ref()
                        .map(|t| t.hwnd() != 0 && IsWindowVisible(t.hwnd()) != 0)
                        .unwrap_or(false);
                    let any_vis = IsWindowVisible(ui.hwnd) != 0 || strip_vis || ui.actually_visible || ui.timer_running;
                    if (!focused || vlc_hidden) && any_vis {
                        ui.sync_focus_state();
                    }
                    return 0;
                }
                if w_param == TIMER_REFRESH_ID {
                    if !ui.is_vlc_foreground() {
                        ui.sync_focus_state();
                        return 0;
                    }
                    let tel = shared().get_telemetry();
                    let show_strip = ui.user_wants_visible && !ui.compact_mode && tel.length_us > 0;
                    if let Some(ref mut strip) = ui.timeline {
                        let mut vr = RECT::default();
                        if show_strip && ui.vlc_hwnd != 0 && IsIconic(ui.vlc_hwnd) == 0 && GetWindowRect(ui.vlc_hwnd, &mut vr) != 0 && vr.width() >= 240 && vr.height() >= 200 {
                            strip.sync(true, (vr.left, vr.top, vr.right, vr.bottom));
                        } else {
                            strip.sync(false, (0, 0, 0, 0));
                        }
                    }
                    if ui.actually_visible {
                        if !ui.dragging_window {
                            ui.position_over_vlc(false);
                        }
                        InvalidateRect(hwnd, core::ptr::null(), 0);
                    }
                    return 0;
                }
            }
        }
        WM_APP_FOCUS_CHANGED => {
            if !ui_ptr.is_null() {
                (*ui_ptr).sync_focus_state();
                return 0;
            }
        }
        WM_APP_TOGGLE_OVERLAY => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                if !ui.toggle_overlay_debounced() {
                    return 0;
                }
                ui.user_wants_visible = !ui.user_wants_visible;
                if ui.user_wants_visible && ui.is_vlc_foreground() {
                    // Show BOTH overlay card AND timeline progress bar immediately on Ctrl+Shift+S!
                    let cfg = shared().get_config();
                    ui.sync_height(cfg.pace_mode == PaceMode::Custom);
                    ui.position_over_vlc(true);
                    ShowWindow(ui.hwnd, SW_SHOWNOACTIVATE);
                    UpdateWindow(ui.hwnd);
                    ui.actually_visible = true;
                    let tel = shared().get_telemetry();
                    if let Some(ref mut strip) = ui.timeline {
                        let mut vr = RECT::default();
                        if !ui.compact_mode && tel.length_us > 0 && ui.vlc_hwnd != 0 && IsIconic(ui.vlc_hwnd) == 0 && GetWindowRect(ui.vlc_hwnd, &mut vr) != 0 && vr.width() > 240 {
                            strip.sync(true, (vr.left, vr.top, vr.right, vr.bottom));
                        } else {
                            strip.sync(false, (0, 0, 0, 0));
                        }
                    }
                    ui.set_timer(true);
                    InvalidateRect(ui.hwnd, core::ptr::null(), 0);
                } else {
                    ui.sync_focus_state();
                }
                return 0;
            }
        }
        WM_APP_TOGGLE_ENABLED => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                shared().update_config(|c| c.enabled = !c.enabled, true);
                shared().request_resume_auto();
                if ui.actually_visible {
                    InvalidateRect(ui.hwnd, core::ptr::null(), 0);
                }
                return 0;
            }
        }
        WM_HOTKEY => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                if w_param as i32 == HOTKEY_OVERLAY_ID {
                    if !ui.toggle_overlay_debounced() {
                        return 0;
                    }
                    ui.set_user_visible(!ui.user_wants_visible);
                    return 0;
                } else if w_param as i32 == HOTKEY_TOGGLE_ID {
                    shared().update_config(|c| c.enabled = !c.enabled, true);
                    shared().request_resume_auto();
                    if ui.actually_visible {
                        InvalidateRect(hwnd, core::ptr::null(), 0);
                    }
                    return 0;
                }
            }
        }
        WM_LBUTTONDOWN => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                let x = ui.unscale((l_param & 0xFFFF) as i16 as i32);
                let y = ui.unscale(((l_param >> 16) & 0xFFFF) as i16 as i32);

                if ui.compact_mode {
                    if RECT_STRIP_CLOSE.contains(x, y) {
                        ui.set_user_visible(false);
                        return 0;
                    }
                    if RECT_EXPAND.contains(x, y) {
                        ui.set_compact_mode(false);
                        return 0;
                    }
                    if RECT_STRIP_POWER.contains(x, y) {
                        let cur = shared().get_config();
                        let tel = shared().get_telemetry();
                        if tel.manual_override && cur.enabled {
                            shared().request_resume_auto();
                        } else {
                            shared().update_config(|c| c.enabled = !c.enabled, true);
                            shared().request_resume_auto();
                        }
                        InvalidateRect(hwnd, core::ptr::null(), 0);
                        return 0;
                    }
                    let mut cur = POINT::default();
                    let mut wr = RECT::default();
                    GetCursorPos(&mut cur);
                    GetWindowRect(hwnd, &mut wr);
                    ui.dragging_window = true;
                    ui.drag_start_cursor = cur;
                    ui.drag_start_win = POINT { x: wr.left, y: wr.top };
                    SetCapture(hwnd);
                    return 0;
                }

                if RECT_CLOSE.contains(x, y) {
                    ui.set_user_visible(false);
                    return 0;
                }
                if RECT_COMPACT.contains(x, y) {
                    ui.set_compact_mode(true);
                    return 0;
                }
                if RECT_THUMBS_UP.contains(x, y) {
                    let now_ms = ui.epoch.elapsed().as_millis() as u64;
                    if now_ms.saturating_sub(ui.last_fb_any_ms) >= 1000 {
                        ui.last_fb_any_ms = now_ms;
                        shared().submit_feedback(FeedbackReason::Good);
                    }
                    // Keep drawer open if user is actively logging multiple sections during playback
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                    return 0;
                }
                if RECT_THUMBS_DOWN.contains(x, y) {
                    ui.feedback_expanded = !ui.feedback_expanded;
                    let is_custom = shared().get_config().pace_mode == PaceMode::Custom;
                    ui.sync_height(is_custom);
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                    return 0;
                }
                if RECT_POWER.contains(x, y) {
                    let cur = shared().get_config();
                    let tel = shared().get_telemetry();
                    if tel.manual_override && cur.enabled {
                        // Clicking ON while in manual override resumes auto control immediately
                        shared().request_resume_auto();
                    } else {
                        shared().update_config(|c| c.enabled = !c.enabled, true);
                        shared().request_resume_auto();
                    }
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                    return 0;
                }
                let modes = [PaceMode::Relaxed, PaceMode::Balanced, PaceMode::Turbo, PaceMode::Custom];
                for (idx, m) in modes.iter().enumerate() {
                    if pace_pill_rect(idx).contains(x, y) {
                        let cur = shared().get_config();
                        if *m == PaceMode::Custom {
                            shared().update_config(|c| c.pace_mode = PaceMode::Custom, true);
                        } else {
                            let mut preset = SpeedConfig::preset(*m, cur.enabled);
                            preset.skip_title_montage = cur.skip_title_montage;
                            preset.skip_songs = cur.skip_songs;
                            preset.use_synced_subs = cur.use_synced_subs;
                            shared().update_config(|c| *c = preset, true);
                        }
                        // User explicitly picked a Pace Mode from the overlay -> resume auto speed!
                        shared().request_resume_auto();
                        ui.sync_height(*m == PaceMode::Custom);
                        InvalidateRect(hwnd, core::ptr::null(), 0);
                        return 0;
                    }
                }
                if skip_pill_rect(0).contains(x, y) {
                    shared().update_config(|c| c.skip_title_montage = !c.skip_title_montage, true);
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                    return 0;
                }
                if skip_pill_rect(1).contains(x, y) {
                    shared().update_config(|c| c.skip_songs = !c.skip_songs, true);
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                    return 0;
                }
                if skip_pill_rect(2).contains(x, y) {
                    if shared().get_telemetry().subs_available {
                        shared().update_config(|c| c.use_synced_subs = !c.use_synced_subs, true);
                        InvalidateRect(hwnd, core::ptr::null(), 0);
                    }
                    return 0;
                }
                if skip_pill_rect(3).contains(x, y) {
                    let tel = shared().get_telemetry();
                    if tel.scan_progress > 0.0 && !tel.scan_complete && !tel.scan_paused {
                        // Pause active scan in place (keeps progress!)
                        shared().request_scan_stop();
                    } else {
                        // Start first scan, Resume paused scan, OR trigger fresh Rescan after completion
                        shared().request_scan_start();
                    }
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                    return 0;
                }
                let tel = shared().get_telemetry();
                if tel.feedback_prompt || ui.feedback_expanded {
                    let is_custom = shared().get_config().pace_mode == PaceMode::Custom;
                    let by = feedback_base_y(is_custom);
                    for (idx, reason) in FeedbackReason::ISSUES.iter().enumerate() {
                        if feedback_btn_rect(idx, by).contains(x, y) {
                            let now_ms = ui.epoch.elapsed().as_millis() as u64;
                            if now_ms.saturating_sub(ui.last_fb_any_ms) >= 900 {
                                ui.last_fb_any_ms = now_ms;
                                shared().submit_feedback(*reason);
                                ui.last_fb_click = Some((idx, now_ms));
                            }
                            // Keep drawer open so user can flag multiple sections across the movie!
                            ui.feedback_expanded = true;
                            InvalidateRect(hwnd, core::ptr::null(), 0);
                            return 0;
                        }
                    }
                }
                if shared().get_config().pace_mode == PaceMode::Custom {
                    if dialogue_1x_pill_rect().contains(x, y) {
                        shared().update_config(|c| c.dialogue_speed = 1.0, true);
                        shared().request_resume_auto();
                        InvalidateRect(hwnd, core::ptr::null(), 0);
                        return 0;
                    }
                    let kinds = [
                        SliderKind::Dialogue,
                        SliderKind::Fast,
                        SliderKind::Sensitivity,
                        SliderKind::HoldMs,
                    ];
                    for (idx, kind) in kinds.iter().enumerate() {
                        if slider_hit_rect(idx).contains(x, y) {
                            ui.active_slider = Some(*kind);
                            SetCapture(hwnd);
                            handle_slider_drag(ui, x);
                            return 0;
                        }
                    }
                }
                if RECT_HEADER.contains(x, y) || RECT_HERO.contains(x, y) || RECT_STATS.contains(x, y) {
                    let mut cur = POINT::default();
                    let mut wr = RECT::default();
                    GetCursorPos(&mut cur);
                    GetWindowRect(hwnd, &mut wr);
                    ui.dragging_window = true;
                    ui.drag_start_cursor = cur;
                    ui.drag_start_win = POINT { x: wr.left, y: wr.top };
                    SetCapture(hwnd);
                    return 0;
                }
            }
        }
        WM_MOUSEMOVE => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                if ui.active_slider.is_some() {
                    let x = ui.unscale((l_param & 0xFFFF) as i16 as i32);
                    handle_slider_drag(ui, x);
                    return 0;
                }
                if ui.dragging_window {
                    let mut cur = POINT::default();
                    GetCursorPos(&mut cur);
                    let nx = ui.drag_start_win.x + (cur.x - ui.drag_start_cursor.x);
                    let ny = ui.drag_start_win.y + (cur.y - ui.drag_start_cursor.y);
                    SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
                    return 0;
                }
                let x = ui.unscale((l_param & 0xFFFF) as i16 as i32);
                let y = ui.unscale(((l_param >> 16) & 0xFFFF) as i16 as i32);
                let is_custom = shared().get_config().pace_mode == PaceMode::Custom;
                let show_fb = shared().get_telemetry().feedback_prompt || ui.feedback_expanded;
                let next_hov = hit_test_hover(x, y, is_custom, show_fb, ui.compact_mode);
                if next_hov != ui.hovered {
                    ui.hovered = next_hov;
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                }
                let mut tme = TRACKMOUSEEVENT {
                    cb_size: core::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dw_flags: 0x0000_0002, // TME_LEAVE
                    hwnd_track: hwnd,
                    dw_hover_time: 0,
                };
                TrackMouseEvent(&mut tme);
            }
        }
        WM_MOUSELEAVE => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                if ui.hovered.take().is_some() {
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                }
            }
        }
        WM_LBUTTONUP => {
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                if ui.active_slider.is_some() || ui.dragging_window {
                    if ui.active_slider.is_some() {
                        shared().get_config().save_persisted();
                        shared().request_resume_auto();
                    }
                    if ui.dragging_window && ui.vlc_hwnd != 0 {
                        // Remember user's preferred offset relative to VLC's window
                        let mut wr = RECT::default();
                        let mut vr = RECT::default();
                        if GetWindowRect(hwnd, &mut wr) != 0 && GetWindowRect(ui.vlc_hwnd, &mut vr) != 0 {
                            ui.offset_left = (wr.left - vr.left).max(8);
                            ui.offset_top = (wr.top - vr.top).max(8);
                            ui.last_pos = Some((wr.left, wr.top));
                        }
                    }
                    ui.active_slider = None;
                    ui.dragging_window = false;
                    ReleaseCapture();
                    return 0;
                }
            }
        }
        WM_APP_QUIT => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_CLOSE => {
            if !ui_ptr.is_null() {
                (*ui_ptr).set_user_visible(false);
            }
            return 0;
        }
        WM_DESTROY => {
            KillTimer(hwnd, TIMER_FOCUS_ID);
            if !ui_ptr.is_null() {
                let ui = &mut *ui_ptr;
                ui.set_timer(false);
                ui.set_hotkeys(false);
            } else {
                KillTimer(hwnd, TIMER_REFRESH_ID);
                UnregisterHotKey(hwnd, HOTKEY_OVERLAY_ID);
                UnregisterHotKey(hwnd, HOTKEY_TOGGLE_ID);
            }
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w_param, l_param)
}

pub struct OverlayHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    pub overlay_hotkey: &'static str,
    pub toggle_hotkey: &'static str,
}

impl OverlayHandle {
    pub fn start(start_visible: bool) -> Option<Self> {
        if OVERLAY_ACTIVE.swap(true, Ordering::AcqRel) {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let thread = match thread::Builder::new()
            .name("smart-speed-overlay".into())
            .spawn(move || overlay_thread(stop_bg, start_visible))
        {
            Ok(t) => t,
            Err(_) => {
                OVERLAY_ACTIVE.store(false, Ordering::Release);
                return None;
            }
        };

        Some(Self {
            stop,
            thread: Some(thread),
            overlay_hotkey: "Ctrl+Shift+S",
            toggle_hotkey: "Ctrl+Shift+D",
        })
    }

    pub fn toggle_overlay_global() {
        let hwnd = OVERLAY_HWND.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd, WM_APP_TOGGLE_OVERLAY, 0, 0) };
        }
    }

    pub fn toggle_enabled_global() {
        let hwnd = OVERLAY_HWND.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd, WM_APP_TOGGLE_ENABLED, 0, 0) };
        }
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        const WM_QUIT: u32 = 0x0012;
        if let Some(t) = self.thread.take() {
            // Avoid the startup race where shutdown() runs before OVERLAY_HWND is published:
            // retry briefly while the overlay thread is still alive so GetMessageW never hangs!
            for _ in 0..50 {
                let hwnd = OVERLAY_HWND.load(Ordering::Acquire);
                if hwnd != 0 {
                    unsafe { PostMessageW(hwnd, WM_APP_QUIT, 0, 0) };
                }
                let tid = OVERLAY_THREAD_ID.load(Ordering::Acquire);
                if tid != 0 {
                    unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
                }
                if t.is_finished() || hwnd != 0 {
                    break;
                }
                thread::sleep(std::time::Duration::from_millis(10));
            }
            let _ = t.join();
        }
    }
}

fn overlay_thread(stop: Arc<AtomicBool>, start_visible: bool) {
    unsafe {
        OVERLAY_THREAD_ID.store(GetCurrentThreadId(), Ordering::Release);
        if stop.load(Ordering::Acquire) {
            OVERLAY_THREAD_ID.store(0, Ordering::Release);
            OVERLAY_ACTIVE.store(false, Ordering::Release);
            return;
        }
        let hinst = GetModuleHandleW(core::ptr::null());
        let cls_name = to_wide("VLCSmartSpeedOverlayWnd");
        let title = to_wide("Smart Speed");
        let arrow = LoadCursorW(0, 32512usize as *const u16); // IDC_ARROW

        let wc = WNDCLASSEXW {
            cb_size: core::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfn_wnd_proc: wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: 0,
            h_cursor: arrow,
            hbr_background: 0,
            lpsz_menu_name: core::ptr::null(),
            lpsz_class_name: cls_name.as_ptr(),
            h_icon_sm: 0,
        };
        RegisterClassExW(&wc);

        let start_x = 28;
        let start_y = 48;

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            start_x,
            start_y,
            PANEL_W,
            PANEL_H_COMPACT,
            0,
            0,
            hinst,
            core::ptr::null_mut(),
        );
        if hwnd == 0 {
            UnregisterClassW(cls_name.as_ptr(), hinst);
            OVERLAY_THREAD_ID.store(0, Ordering::Release);
            OVERLAY_ACTIVE.store(false, Ordering::Release);
            return;
        }

        // Near-opaque alpha (250/255) preserves crisp ClearType LCD subpixel rendering!
        SetLayeredWindowAttributes(hwnd, 0, 250, LWA_ALPHA);
        let corner_pref: i32 = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const i32 as *const c_void,
            core::mem::size_of::<i32>() as u32,
        );

        let mut ui = Box::new(OverlayUi::new(hwnd));
        if (ui.dpi_scale - 1.0).abs() >= 0.02 {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                start_x,
                start_y,
                ui.dp(PANEL_W),
                ui.dp(PANEL_H_COMPACT),
                SWP_NOACTIVATE,
            );
        }
        ui.timeline = TimelineStrip::create(hinst);
        let ui_ptr = &mut *ui as *mut OverlayUi;
        OVERLAY_UI_PTR.store(ui_ptr as isize, Ordering::Release);
        OVERLAY_HWND.store(hwnd, Ordering::Release);

        // Zero-polling OS hooks: foreground changes + minimize start/end so both overlay
        // and heat-map strip vanish immediately when VLC is minimized or Alt-Tabbed away!
        let hook_fg = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            0,
            win_event_cb,
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let hook_min = SetWinEventHook(
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MINIMIZEEND,
            0,
            win_event_cb,
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );

        // 150ms lightweight focus/minimize guard keeps overlay & hotkeys strictly VLC-scoped!
        SetTimer(hwnd, TIMER_FOCUS_ID, 150, core::ptr::null());

        ui.user_wants_visible = start_visible;
        ui.sync_focus_state();

        let mut msg = core::mem::zeroed::<MSG>();
        while !stop.load(Ordering::Acquire) {
            let ret = GetMessageW(&mut msg, 0, 0, 0);
            if ret <= 0 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        KillTimer(hwnd, TIMER_FOCUS_ID);
        if hook_fg != 0 {
            UnhookWinEvent(hook_fg);
        }
        if hook_min != 0 {
            UnhookWinEvent(hook_min);
        }
        OVERLAY_HWND.store(0, Ordering::Release);
        OVERLAY_UI_PTR.store(0, Ordering::Release);
        OVERLAY_THREAD_ID.store(0, Ordering::Release);
        ui.set_timer(false);
        ui.set_hotkeys(false);
        if let Some(mut strip) = ui.timeline.take() {
            strip.destroy();
        }
        if IsWindow(hwnd) != 0 {
            DestroyWindow(hwnd);
        }
        ui.destroy_fonts();
        UnregisterClassW(cls_name.as_ptr(), hinst);
        OVERLAY_ACTIVE.store(false, Ordering::Release);
    }
}
