//! Slim floating **VLC Time-Bar Highlight Strip** showing detected & skipped
//! Indian-movie **Title Montages** (amber) and **Songs** (magenta) aligned
//! right above VLC's bottom seek bar.
//!
//! - Strictly scoped to VLC's window (hidden immediately when VLC loses focus).
//! - 0% idle CPU when hidden or when VLC isn't focused.
//! - Hover shows exact segment time range; click jumps past a segment or seeks.

#![allow(non_snake_case, dead_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};

use crate::prescan::{BIN_MONTAGE, BIN_SONG};
use crate::segments::{MediaSegment, SegmentKind};
use crate::shared::shared;

const WS_POPUP: u32 = 0x8000_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
const LWA_ALPHA: u32 = 0x0000_0002;
const SW_HIDE: i32 = 0;
const SW_SHOWNOACTIVATE: i32 = 4;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_HIDEWINDOW: u32 = 0x0080;
const HWND_TOPMOST: isize = -1;
const HWND_NOTOPMOST: isize = -2;

const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_DESTROY: u32 = 0x0002;
const TRANSPARENT: i32 = 1;
const DT_CENTER: u32 = 0x0001;
const DT_VCENTER: u32 = 0x0004;
const DT_SINGLELINE: u32 = 0x0020;
const DT_NOPREFIX: u32 = 0x0800;
const FW_SEMIBOLD: i32 = 600;
const DEFAULT_CHARSET: u32 = 1;
const CLEARTYPE_QUALITY: u32 = 5;
const SRCCOPY: u32 = 0x00CC_0020;
const PS_SOLID: i32 = 0;

const STRIP_H: i32 = 30;
const BAR_TOP: i32 = 18;
const BAR_BOT: i32 = 28;
const SIDE_PAD: i32 = 14;

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

const COL_BG: u32 = rgb(28, 28, 30);
const COL_TRACK: u32 = rgb(48, 48, 52);
const COL_BORDER: u32 = rgb(68, 68, 72);
const COL_MONTAGE: u32 = rgb(217, 155, 38);
const COL_SONG: u32 = rgb(192, 132, 252);
const COL_PLAYHEAD: u32 = rgb(244, 244, 245);
const COL_TEXT: u32 = rgb(236, 236, 238);

#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t.clamp(0.0, 1.0)).round() as u8
}

#[inline]
fn lerp_rgb(c0: (u8, u8, u8), c1: (u8, u8, u8), t: f32) -> u32 {
    rgb(lerp_u8(c0.0, c1.0, t), lerp_u8(c0.1, c1.1, t), lerp_u8(c0.2, c1.2, t))
}

/// Smooth continuous thermal **heat-map color** for playback speed `1.00x ..= 4.00x`:
/// `1.00x` Slate -> `1.50x` Teal -> `2.25x` Sky Blue -> `3.00x` Yellow -> `3.50x` Orange -> `4.00x` Hot Red.
fn heat_color_for_rate(rate: f32) -> u32 {
    let stops: [(f32, (u8, u8, u8)); 6] = [
        (1.00, (36, 44, 62)),    // Dark slate (dialogue)
        (1.50, (20, 184, 166)),  // Teal
        (2.25, (56, 189, 248)),  // Sky blue
        (3.00, (234, 179, 8)),   // Warm yellow
        (3.50, (249, 115, 22)),  // Orange
        (4.00, (239, 68, 68)),   // Hot coral-red
    ];
    if rate <= stops[0].0 {
        let c = stops[0].1;
        return rgb(c.0, c.1, c.2);
    }
    for w in stops.windows(2) {
        let (r0, c0) = w[0];
        let (r1, c1) = w[1];
        if rate <= r1 {
            let t = (rate - r0) / (r1 - r0);
            return lerp_rgb(c0, c1, t);
        }
    }
    let last = stops[stops.len() - 1].1;
    rgb(last.0, last.1, last.2)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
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

#[link(name = "user32")]
extern "system" {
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
    fn IsWindowVisible(h_wnd: isize) -> i32;
    fn SetLayeredWindowAttributes(hwnd: isize, cr_key: u32, b_alpha: u8, dw_flags: u32) -> i32;
    fn SetWindowPos(hwnd: isize, h_wnd_insert_after: isize, x: i32, y: i32, cx: i32, cy: i32, u_flags: u32) -> i32;
    fn GetClientRect(h_wnd: isize, lp_rect: *mut RECT) -> i32;
    fn InvalidateRect(h_wnd: isize, lp_rect: *const RECT, b_erase: i32) -> i32;
    fn BeginPaint(h_wnd: isize, lp_paint: *mut PAINTSTRUCT) -> isize;
    fn EndPaint(h_wnd: isize, lp_paint: *const PAINTSTRUCT) -> i32;
    fn DrawTextW(hdc: isize, lpch_text: *const u16, cch_text: i32, lprc: *mut RECT, format: u32) -> i32;
    fn FillRect(hdc: isize, lprc: *const RECT, hbr: isize) -> i32;
    fn LoadCursorW(h_instance: isize, lp_cursor_name: *const u16) -> isize;
    fn TrackMouseEvent(lp_event_track: *mut TRACKMOUSEEVENT) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(lp_name: *const std::ffi::c_char) -> *mut c_void;
    fn GetProcAddress(h_mod: *mut c_void, lp_name: *const std::ffi::c_char) -> *mut c_void;
}

unsafe fn query_strip_dpi_scale(hwnd: isize) -> f32 {
    let h = GetModuleHandleA(c"user32.dll".as_ptr());
    if h.is_null() { return 1.0; }
    let p = GetProcAddress(h, c"GetDpiForWindow".as_ptr());
    if p.is_null() { return 1.0; }
    let get_dpi: unsafe extern "system" fn(isize) -> u32 = core::mem::transmute(p);
    let d = get_dpi(hwnd);
    if d == 0 { 1.0 } else { (d as f32 / 96.0).clamp(1.0, 2.25) }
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

#[link(name = "gdi32")]
extern "system" {
    fn SetGraphicsMode(hdc: isize, i_mode: i32) -> i32;
    fn SetWorldTransform(hdc: isize, lpxf: *const XFORM) -> i32;
    fn ModifyWorldTransform(hdc: isize, lpxf: *const XFORM, mode: u32) -> i32;
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn DeleteDC(hdc: isize) -> i32;
    fn CreateCompatibleBitmap(hdc: isize, cx: i32, cy: i32) -> isize;
    fn SelectObject(hdc: isize, h: isize) -> isize;
    fn DeleteObject(ho: isize) -> i32;
    fn BitBlt(hdc: isize, x: i32, y: i32, cx: i32, cy: i32, hdc_src: isize, x1: i32, y1: i32, rop: u32) -> i32;
    fn CreateSolidBrush(color: u32) -> isize;
    fn CreatePen(i_style: i32, c_width: i32, color: u32) -> isize;
    fn RoundRect(hdc: isize, left: i32, top: i32, right: i32, bottom: i32, w: i32, h: i32) -> i32;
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

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn fmt_mmss(us: i64) -> String {
    let s = (us.max(0) / 1_000_000) as u64;
    let h = s / 3600;
    let m = (s % 3600) / 60;
    let sec = s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

struct StripState {
    hwnd: isize,
    font: isize,
    visible: bool,
    hover_x: i32,
    hover_seg: Option<MediaSegment>,
    dpi_scale: f32,
    last_rect: (i32, i32, i32, i32),
}

static STRIP_PTR: AtomicIsize = AtomicIsize::new(0);

unsafe fn find_seg_at_x(x: i32, bar_l: i32, bar_r: i32, length_us: i64, segs: &[MediaSegment]) -> Option<MediaSegment> {
    if length_us <= 0 || bar_r <= bar_l {
        return None;
    }
    let bar_w = (bar_r - bar_l) as f64;
    for &s in segs {
        let sx = bar_l + ((s.start_us as f64 / length_us as f64).clamp(0.0, 1.0) * bar_w) as i32;
        let ex = bar_l + ((s.end_us as f64 / length_us as f64).clamp(0.0, 1.0) * bar_w) as i32;
        if x >= sx - 3 && x <= ex.max(sx + 5) + 3 {
            return Some(s);
        }
    }
    None
}

unsafe fn paint_strip(st: &StripState) {
    let tel = shared().get_telemetry();
    let mut ps = core::mem::zeroed::<PAINTSTRUCT>();
    let hdc_win = BeginPaint(st.hwnd, &mut ps);
    let mut client_phys = RECT::default();
    GetClientRect(st.hwnd, &mut client_phys);
    let w_phys = (client_phys.right - client_phys.left).max(1);
    let h_phys = (client_phys.bottom - client_phys.top).max(1);
    let sc = st.dpi_scale.max(1.0);
    let w = (w_phys as f32 / sc).round().max(1.0) as i32;
    let h = STRIP_H;
    let client = RECT { left: 0, top: 0, right: w, bottom: h };

    let mem = CreateCompatibleDC(hdc_win);
    let bmp = CreateCompatibleBitmap(hdc_win, w_phys, h_phys);
    let old_bmp = SelectObject(mem, bmp);
    let use_xform = (sc - 1.0).abs() >= 0.02;
    if use_xform {
        SetGraphicsMode(mem, GM_ADVANCED);
        let xf = XFORM { e_m11: sc, e_m12: 0.0, e_m21: 0.0, e_m22: sc, e_dx: 0.0, e_dy: 0.0 };
        SetWorldTransform(mem, &xf);
    }
    SetBkMode(mem, TRANSPARENT);

    let bg = CreateSolidBrush(COL_BG);
    FillRect(mem, &client, bg);
    DeleteObject(bg);

    let bar_l = SIDE_PAD;
    let bar_r = (w - SIDE_PAD).max(bar_l + 10);
    let bar_w = (bar_r - bar_l) as f64;

    // Base seek track
    let tr_b = CreateSolidBrush(COL_TRACK);
    let tr_p = CreatePen(PS_SOLID, 1, COL_BORDER);
    let ob = SelectObject(mem, tr_b);
    let op = SelectObject(mem, tr_p);
    RoundRect(mem, bar_l, BAR_TOP, bar_r, BAR_BOT, 6, 6);
    SelectObject(mem, ob);
    SelectObject(mem, op);
    DeleteObject(tr_b);
    DeleteObject(tr_p);

    if tel.length_us > 0 {
        // 1) Continuous thermal speed HEAT MAP across the entire movie (always smooth gradient!)
        if !tel.pace_bins.is_empty() {
            let n = tel.pace_bins.len() as f64;
            for (idx, &bin) in tel.pace_bins.iter().enumerate() {
                let col = match bin {
                    BIN_MONTAGE => COL_MONTAGE,
                    BIN_SONG => COL_SONG,
                    v => {
                        let rate = v as f32 / 20.0;
                        if rate <= 1.05 {
                            continue;
                        }
                        heat_color_for_rate(rate)
                    }
                };
                let sx = bar_l + ((idx as f64 / n) * bar_w) as i32;
                let ex = (bar_l + (((idx + 1) as f64 / n) * bar_w) as i32).max(sx + 1).min(bar_r);
                let sb = CreateSolidBrush(col);
                let sr = RECT { left: sx, top: BAR_TOP + 1, right: ex, bottom: BAR_BOT - 1 };
                FillRect(mem, &sr, sb);
                DeleteObject(sb);
            }
        }

        // 2) Clear live scan progress sweep while scanning/rescanning is active
        if tel.scan_progress > 0.0 && !tel.scan_complete {
            let sx = bar_l + (tel.scan_progress.clamp(0.0, 1.0) as f64 * bar_w) as i32;
            // Subtle cyan progress strip along top of bar + bright leading cursor
            let prog_b = CreateSolidBrush(rgb(56, 189, 248));
            let prog_r = RECT { left: bar_l, top: BAR_TOP, right: sx.max(bar_l + 3).min(bar_r), bottom: BAR_TOP + 3 };
            FillRect(mem, &prog_r, prog_b);
            DeleteObject(prog_b);
            let sc_b = CreateSolidBrush(rgb(180, 232, 255));
            let sc_r = RECT { left: (sx - 1).max(bar_l), top: BAR_TOP - 1, right: (sx + 2).min(bar_r), bottom: BAR_BOT + 1 };
            FillRect(mem, &sc_r, sc_b);
            DeleteObject(sc_b);
        }

        // 3) Draw explicit Montage / Song segment highlights cleanly on top
        for s in &tel.segments {
            let sx = bar_l + ((s.start_us as f64 / tel.length_us as f64).clamp(0.0, 1.0) * bar_w) as i32;
            let mut ex = bar_l + ((s.end_us as f64 / tel.length_us as f64).clamp(0.0, 1.0) * bar_w) as i32;
            if ex < sx + 5 {
                ex = (sx + 5).min(bar_r);
            }
            let col = match s.kind {
                SegmentKind::TitleMontage => COL_MONTAGE,
                SegmentKind::Song => COL_SONG,
            };
            let sb = CreateSolidBrush(col);
            let sp = CreatePen(PS_SOLID, 1, col);
            let osb = SelectObject(mem, sb);
            let osp = SelectObject(mem, sp);
            RoundRect(mem, sx, BAR_TOP, ex, BAR_BOT, 4, 4);
            SelectObject(mem, osb);
            SelectObject(mem, osp);
            DeleteObject(sb);
            DeleteObject(sp);
        }

        // 4) Crisp white playhead indicator
        let px = bar_l + ((tel.time_us as f64 / tel.length_us as f64).clamp(0.0, 1.0) * bar_w) as i32;
        let pb = CreateSolidBrush(COL_PLAYHEAD);
        let pr = RECT { left: (px - 2).max(bar_l), top: BAR_TOP - 2, right: (px + 2).min(bar_r), bottom: BAR_BOT + 2 };
        FillRect(mem, &pr, pb);
        DeleteObject(pb);
    }

    // Hover tooltip or compact color legend
    let label = if let Some(seg) = st.hover_seg {
        format!(
            "{}  {} – {}  ·  click to skip",
            seg.kind.label(),
            fmt_mmss(seg.start_us),
            fmt_mmss(seg.end_us)
        )
    } else if st.hover_x >= bar_l && st.hover_x <= bar_r && tel.length_us > 0 && !tel.pace_bins.is_empty() {
        let frac = ((st.hover_x - bar_l) as f64 / bar_w).clamp(0.0, 1.0);
        let ts = fmt_mmss((frac * tel.length_us as f64) as i64);
        let idx = ((frac * tel.pace_bins.len() as f64) as usize).min(tel.pace_bins.len() - 1);
        let zone = match tel.pace_bins[idx] {
            BIN_MONTAGE => "Title Montage".to_string(),
            BIN_SONG => "Song".to_string(),
            v => {
                let r = v as f32 / 20.0;
                if r <= 1.05 {
                    "Dialogue 1.00x".to_string()
                } else {
                    format!("Heat {:.2}x", r)
                }
            }
        };
        format!("{ts}  ·  {zone}  ·  click to jump")
    } else if !tel.scan_complete && tel.scan_paused && tel.scan_progress > 0.0 {
        format!("Scan paused at {:.0}%  ·  click Resume to continue", tel.scan_progress * 100.0)
    } else if !tel.scan_complete && tel.scan_progress > 0.0 {
        format!("Scanning {:.0}%  ·  building fresh heat map & ETA...", tel.scan_progress * 100.0)
    } else {
        "Heat: Teal 1.5x · Blue 2.3x · Yellow 3x · Orange 3.5x · Red 4x  ·  Amber Montage · Magenta Song".into()
    };

    let wide = to_wide(&label);
    let of = SelectObject(mem, st.font);
    SetTextColor(mem, COL_TEXT);
    let mut tr = RECT { left: SIDE_PAD, top: 0, right: w - SIDE_PAD, bottom: BAR_TOP };
    DrawTextW(mem, wide.as_ptr(), -1, &mut tr, DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
    SelectObject(mem, of);

    if use_xform {
        ModifyWorldTransform(mem, core::ptr::null(), MWT_IDENTITY);
    }
    BitBlt(hdc_win, 0, 0, w_phys, h_phys, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old_bmp);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(st.hwnd, &ps);
}

unsafe extern "system" fn strip_proc(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize {
    let ptr = STRIP_PTR.load(Ordering::Acquire) as *mut StripState;
    match msg {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            if !ptr.is_null() {
                paint_strip(&*ptr);
                return 0;
            }
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let x_phys = (l_param & 0xFFFF) as i16 as i32;
                let x = (x_phys as f32 / st.dpi_scale.max(1.0)).round() as i32;
                let moved = st.hover_x != x;
                st.hover_x = x;
                let mut client = RECT::default();
                GetClientRect(hwnd, &mut client);
                let lw = ((client.right - client.left) as f32 / st.dpi_scale.max(1.0)).round() as i32;
                let tel = shared().get_telemetry();
                let next = find_seg_at_x(x, SIDE_PAD, lw - SIDE_PAD, tel.length_us, &tel.segments);
                if next != st.hover_seg || moved {
                    st.hover_seg = next;
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                }
                let mut tme = TRACKMOUSEEVENT {
                    cb_size: core::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dw_flags: 0x0000_0002, // TME_LEAVE
                    hwnd_track: hwnd,
                    dw_hover_time: 0,
                };
                TrackMouseEvent(&mut tme);
                return 0;
            }
        }
        WM_MOUSELEAVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                st.hover_x = -1;
                if st.hover_seg.is_some() {
                    st.hover_seg = None;
                }
                InvalidateRect(hwnd, core::ptr::null(), 0);
                return 0;
            }
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let st = &*ptr;
                let x_phys = (l_param & 0xFFFF) as i16 as i32;
                let x = (x_phys as f32 / st.dpi_scale.max(1.0)).round() as i32;
                let mut client = RECT::default();
                GetClientRect(hwnd, &mut client);
                let lw = ((client.right - client.left) as f32 / st.dpi_scale.max(1.0)).round() as i32;
                let bar_l = SIDE_PAD;
                let bar_r = (lw - SIDE_PAD).max(bar_l + 10);
                let tel = shared().get_telemetry();
                if tel.length_us > 0 {
                    if let Some(seg) = find_seg_at_x(x, bar_l, bar_r, tel.length_us, &tel.segments) {
                        shared().request_seek_us(seg.end_us);
                    } else {
                        let frac = ((x - bar_l) as f64 / (bar_r - bar_l) as f64).clamp(0.0, 1.0);
                        shared().request_seek_us((frac * tel.length_us as f64) as i64);
                    }
                }
                return 0;
            }
        }
        WM_DESTROY => return 0,
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w_param, l_param)
}

pub struct TimelineStrip {
    cls_name: Vec<u16>,
    hinst: isize,
    state: Box<StripState>,
}

impl TimelineStrip {
    pub unsafe fn create(hinst: isize) -> Option<Self> {
        let cls_name = to_wide("VLCSmartSpeedTimelineStrip");
        let title = to_wide("");
        let arrow = LoadCursorW(0, 32512usize as *const u16);

        let wc = WNDCLASSEXW {
            cb_size: core::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfn_wnd_proc: strip_proc,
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

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            400,
            STRIP_H,
            0,
            0,
            hinst,
            core::ptr::null_mut(),
        );
        if hwnd == 0 {
            UnregisterClassW(cls_name.as_ptr(), hinst);
            return None;
        }
        SetLayeredWindowAttributes(hwnd, 0, 248, LWA_ALPHA);

        let face = to_wide("Segoe UI Variable Text");
        let font = CreateFontW(-11, 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr());

        let mut state = Box::new(StripState {
            hwnd,
            font,
            visible: false,
            hover_x: 0,
            hover_seg: None,
            dpi_scale: query_strip_dpi_scale(hwnd),
            last_rect: (0, 0, 0, 0),
        });
        STRIP_PTR.store(&mut *state as *mut StripState as isize, Ordering::Release);
        Some(Self { cls_name, hinst, state })
    }

    pub fn hwnd(&self) -> isize {
        self.state.hwnd
    }

    pub unsafe fn sync(&mut self, show: bool, vlc_rect: (i32, i32, i32, i32)) {
        if show {
            let (l, _t, r, b) = vlc_rect;
            let sc = query_strip_dpi_scale(self.state.hwnd);
            self.state.dpi_scale = sc;
            let sh = (STRIP_H as f32 * sc).round() as i32;
            let w = (r - l - 28).clamp(240, 3840);
            let x = l + 14;
            // Anchor cleanly right above VLC's built-in bottom control/seek bar (DPI-scaled!)
            let y = (b - (104.0 * sc).round() as i32).max(0);
            let rect_tuple = (x, y, w, sh);
            if rect_tuple != self.state.last_rect || !self.state.visible {
                SetWindowPos(self.state.hwnd, HWND_TOPMOST, x, y, w, sh, SWP_NOACTIVATE);
                self.state.last_rect = rect_tuple;
            }
            if !self.state.visible {
                ShowWindow(self.state.hwnd, SW_SHOWNOACTIVATE);
                self.state.visible = true;
            }
            InvalidateRect(self.state.hwnd, core::ptr::null(), 0);
        } else if self.state.visible || IsWindowVisible(self.state.hwnd) != 0 {
            self.state.hover_seg = None;
            self.state.hover_x = -1;
            SetWindowPos(
                self.state.hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_HIDEWINDOW,
            );
            ShowWindow(self.state.hwnd, SW_HIDE);
            self.state.visible = false;
        }
    }

    pub unsafe fn destroy(&mut self) {
        STRIP_PTR.store(0, Ordering::Release);
        if self.state.font != 0 {
            DeleteObject(self.state.font);
            self.state.font = 0;
        }
        if self.state.hwnd != 0 {
            DestroyWindow(self.state.hwnd);
            self.state.hwnd = 0;
        }
        UnregisterClassW(self.cls_name.as_ptr(), self.hinst);
    }
}
