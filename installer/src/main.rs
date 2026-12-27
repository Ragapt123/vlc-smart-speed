//! Self-contained, offline, zero-admin **Smart Speed for VLC** installer (`installer.exe`).
//!
//! Embeds:
//!   - `libsmart_speed_plugin.dll` (native VLC 3.0.20 Win64 Rust plugin)
//!   - `silero_vad.onnx` (local Silero VAD v5 AI speech detector, 2.2 MB)
//!
//! Zero external crates, pure Win32 dark-glass GUI matching the plugin's HUD style.
//! Installs cleanly per-user to `%LOCALAPPDATA%\VLC-Smart-Speed\plugins\control\`,
//! sets user `VLC_PLUGIN_PATH`, updates `%APPDATA%\vlc\vlcrc` (with backup), and
//! runs `vlc-cache-gen.exe`. Includes one-click Uninstall and Launch VLC.

#![cfg_attr(not(test), windows_subsystem = "windows")]
#![allow(non_snake_case, dead_code)]

use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::os::windows::process::CommandExt;

const PLUGIN_DLL: &[u8] = include_bytes!("../../dist/control/libsmart_speed_plugin.dll");
const SILERO_MODEL: &[u8] = include_bytes!("../../dist/control/silero_vad.onnx");
const LICENSE_TEXT: &[u8] = include_bytes!("../../LICENSE");
const NOTICES_TEXT: &[u8] = include_bytes!("../../THIRD_PARTY_NOTICES.md");
const SILERO_LIC_TEXT: &[u8] = include_bytes!("../../licenses/SILERO-VAD-MIT.txt");

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const APP_VERSION: &str = "0.2.0";

// --- Win32 constants ---
const WS_POPUP: u32 = 0x8000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_EX_APPWINDOW: u32 = 0x0004_0000;

const WM_DESTROY: u32 = 0x0002;
const WM_PAINT: u32 = 0x000F;
const WM_CLOSE: u32 = 0x0010;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_SETTINGCHANGE: u32 = 0x001A;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_TIMER: u32 = 0x0113;
const TIMER_POLL_ID: usize = 1;

const HWND_BROADCAST: isize = 0xFFFF;
const SMTO_ABORTIFHUNG: u32 = 0x0002;
const SW_MINIMIZE: i32 = 6;
const SW_SHOWNORMAL: i32 = 1;

const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
const KEY_READ: u32 = 0x20019;
const KEY_SET_VALUE: u32 = 0x0002;
const KEY_WOW64_64KEY: u32 = 0x0100;
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;

const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const INVALID_HANDLE_VALUE: isize = -1;

const TRANSPARENT: i32 = 1;
const DT_LEFT: u32 = 0x0000;
const DT_CENTER: u32 = 0x0001;
const DT_VCENTER: u32 = 0x0004;
const DT_SINGLELINE: u32 = 0x0020;
const DT_WORDBREAK: u32 = 0x0010;
const DT_NOPREFIX: u32 = 0x0800;

const FW_NORMAL: i32 = 400;
const FW_SEMIBOLD: i32 = 600;
const FW_BOLD: i32 = 700;
const DEFAULT_CHARSET: u32 = 1;
const CLEARTYPE_QUALITY: u32 = 5;
const SRCCOPY: u32 = 0x00CC_0020;
const PS_SOLID: i32 = 0;
const NULL_BRUSH: i32 = 5;
const SM_CXSCREEN: i32 = 0;
const SM_CYSCREEN: i32 = 1;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWCP_ROUND: i32 = 2;

const WIN_W: i32 = 480;
const WIN_H: i32 = 396;
const PAD: i32 = 22;

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

const COL_BG: u32 = rgb(13, 17, 25);
const COL_CARD: u32 = rgb(21, 27, 39);
const COL_BORDER: u32 = rgb(44, 54, 74);
const COL_HILITE: u32 = rgb(66, 82, 112);
const COL_TEXT: u32 = rgb(242, 246, 252);
const COL_MUTED: u32 = rgb(146, 158, 180);
const COL_ACCENT: u32 = rgb(56, 189, 248);
const COL_GREEN: u32 = rgb(52, 211, 153);
const COL_AMBER: u32 = rgb(251, 191, 36);
const COL_RED: u32 = rgb(248, 113, 113);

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

#[repr(C)]
struct PROCESSENTRY32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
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

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> isize;
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
    fn Process32FirstW(h_snapshot: isize, lppe: *mut PROCESSENTRY32W) -> i32;
    fn Process32NextW(h_snapshot: isize, lppe: *mut PROCESSENTRY32W) -> i32;
    fn CloseHandle(h_object: isize) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(h_key: isize, sub_key: *const u16, options: u32, sam: u32, out_key: *mut isize) -> i32;
    fn RegQueryValueExW(
        h_key: isize,
        value_name: *const u16,
        reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        h_key: isize,
        value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        lp_data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegDeleteValueW(h_key: isize, value_name: *const u16) -> i32;
    fn RegCloseKey(h_key: isize) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(lpwcx: *const WNDCLASSEXW) -> u16;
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
    fn GetClientRect(h_wnd: isize, lp_rect: *mut RECT) -> i32;
    fn GetWindowRect(h_wnd: isize, lp_rect: *mut RECT) -> i32;
    fn GetCursorPos(lp_point: *mut POINT) -> i32;
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn SetCapture(h_wnd: isize) -> isize;
    fn ReleaseCapture() -> i32;
    fn InvalidateRect(h_wnd: isize, lp_rect: *const RECT, b_erase: i32) -> i32;
    fn BeginPaint(h_wnd: isize, lp_paint: *mut PAINTSTRUCT) -> isize;
    fn EndPaint(h_wnd: isize, lp_paint: *const PAINTSTRUCT) -> i32;
    fn GetMessageW(lp_msg: *mut MSG, h_wnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(lp_msg: *const MSG) -> i32;
    fn DispatchMessageW(lp_msg: *const MSG) -> isize;
    fn PostQuitMessage(n_exit_code: i32);
    fn SetTimer(h_wnd: isize, n_id: usize, u_elapse: u32, lp_timer_func: *const c_void) -> usize;
    fn KillTimer(h_wnd: isize, u_id: usize) -> i32;
    fn GetSystemMetrics(n_index: i32) -> i32;
    fn DrawTextW(hdc: isize, lpch_text: *const u16, cch_text: i32, lprc: *mut RECT, format: u32) -> i32;
    fn FillRect(hdc: isize, lprc: *const RECT, hbr: isize) -> i32;
    fn LoadCursorW(h_instance: isize, lp_cursor_name: *const u16) -> isize;
    fn TrackMouseEvent(lp_event_track: *mut TRACKMOUSEEVENT) -> i32;
    fn SendMessageTimeoutW(
        hwnd: isize,
        msg: u32,
        w_param: usize,
        l_param: isize,
        fu_flags: u32,
        u_timeout: u32,
        lpdw_result: *mut usize,
    ) -> isize;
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

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn reg_read_string(root: isize, subkey: &str, name: &str, sam: u32) -> Option<String> {
    unsafe {
        let sk = to_wide(subkey);
        let vn = to_wide(name);
        let mut hkey: isize = 0;
        if RegOpenKeyExW(root, sk.as_ptr(), 0, KEY_READ | sam, &mut hkey) != 0 {
            return None;
        }
        let mut buf = vec![0u8; 2048];
        let mut sz = buf.len() as u32;
        let mut typ = 0u32;
        let rc = RegQueryValueExW(hkey, vn.as_ptr(), core::ptr::null_mut(), &mut typ, buf.as_mut_ptr(), &mut sz);
        RegCloseKey(hkey);
        if rc != 0 || (typ != REG_SZ && typ != REG_EXPAND_SZ) || sz < 2 {
            return None;
        }
        let u16_slice = core::slice::from_raw_parts(buf.as_ptr() as *const u16, (sz as usize) / 2);
        let end = u16_slice.iter().position(|&c| c == 0).unwrap_or(u16_slice.len());
        Some(String::from_utf16_lossy(&u16_slice[..end]))
    }
}

fn reg_write_hkcu_env(name: &str, value: &str) -> Result<(), String> {
    unsafe {
        let sk = to_wide("Environment");
        let vn = to_wide(name);
        let mut hkey: isize = 0;
        if RegOpenKeyExW(HKEY_CURRENT_USER, sk.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) != 0 {
            return Err("Could not open HKCU\\Environment".into());
        }
        let wide = to_wide(value);
        let rc = RegSetValueExW(
            hkey,
            vn.as_ptr(),
            0,
            REG_SZ,
            wide.as_ptr() as *const u8,
            (wide.len() * 2) as u32,
        );
        RegCloseKey(hkey);
        if rc != 0 {
            return Err(format!("Failed to write {name} (error {rc})"));
        }
        let env_w = to_wide("Environment");
        let mut res = 0usize;
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env_w.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            1000,
            &mut res,
        );
        Ok(())
    }
}

fn reg_delete_hkcu_env(name: &str) {
    unsafe {
        let sk = to_wide("Environment");
        let vn = to_wide(name);
        let mut hkey: isize = 0;
        if RegOpenKeyExW(HKEY_CURRENT_USER, sk.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) == 0 {
            let _ = RegDeleteValueW(hkey, vn.as_ptr());
            RegCloseKey(hkey);
            let env_w = to_wide("Environment");
            let mut res = 0usize;
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                env_w.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                1000,
                &mut res,
            );
        }
    }
}

fn is_vlc_running() -> bool {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap == 0 {
            return false;
        }
        let mut entry = core::mem::zeroed::<PROCESSENTRY32W>();
        entry.dw_size = core::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let end = entry.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(260);
                let name = String::from_utf16_lossy(&entry.sz_exe_file[..end]);
                if name.eq_ignore_ascii_case("vlc.exe") {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
}

#[derive(Clone, Debug)]
struct EnvCheck {
    vlc_dir_64: Option<PathBuf>,
    vlc_32_only: bool,
    has_onnxruntime: bool,
    install_root: PathBuf,
    plugin_root: PathBuf,
    already_installed: bool,
}

fn detect_env() -> EnvCheck {
    let mut vlc_dir_64: Option<PathBuf> = None;
    if let Some(d) = reg_read_string(HKEY_LOCAL_MACHINE, "SOFTWARE\\VideoLAN\\VLC", "InstallDir", KEY_WOW64_64KEY) {
        let p = PathBuf::from(d);
        if p.join("vlc.exe").is_file() {
            vlc_dir_64 = Some(p);
        }
    }
    if vlc_dir_64.is_none() {
        let p = PathBuf::from(r"C:\Program Files\VideoLAN\VLC");
        if p.join("vlc.exe").is_file() {
            vlc_dir_64 = Some(p);
        }
    }
    let vlc_32_only = vlc_dir_64.is_none() && Path::new(r"C:\Program Files (x86)\VideoLAN\VLC\vlc.exe").is_file();
    let has_onnxruntime = Path::new(r"C:\Windows\System32\onnxruntime.dll").is_file();

    let local_app = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\Default\AppData\Local"));
    let install_root = local_app.join("VLC-Smart-Speed");
    let plugin_root = install_root.join("plugins");
    let already_installed = plugin_root.join("control").join("libsmart_speed_plugin.dll").is_file();

    EnvCheck {
        vlc_dir_64,
        vlc_32_only,
        has_onnxruntime,
        install_root,
        plugin_root,
        already_installed,
    }
}

fn vlcrc_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("vlc").join("vlcrc"))
}

fn patch_vlcrc_enable() -> Result<(), String> {
    let Some(path) = vlcrc_path() else {
        return Err("%APPDATA% not found".into());
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let backup = path.with_file_name("vlcrc.bak-smart-speed");
    if path.is_file() && !backup.is_file() {
        let _ = fs::copy(&path, &backup);
    }
    let content = fs::read_to_string(&path).unwrap_or_default();
    let mut has_extraintf = false;
    let mut has_caching = false;
    let mut has_stride = false;
    let mut has_overlap = false;
    let mut has_search = false;
    let mut in_scaletempo = false;
    let mut out_lines: Vec<String> = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_scaletempo = trimmed.starts_with("[scaletempo]");
        }
        if let Some(rest) = line.strip_prefix("extraintf=") {
            has_extraintf = true;
            let parts: Vec<&str> = rest.split(':').filter(|s| !s.is_empty()).collect();
            if parts.iter().any(|&p| p == "smart_speed") {
                out_lines.push(line.to_string());
            } else if parts.is_empty() {
                out_lines.push("extraintf=smart_speed".to_string());
            } else {
                out_lines.push(format!("extraintf={rest}:smart_speed"));
            }
        } else if line.starts_with("#extraintf=") && !has_extraintf {
            has_extraintf = true;
            out_lines.push("extraintf=smart_speed".to_string());
        } else if let Some(rest) = line.strip_prefix("file-caching=") {
            has_caching = true;
            let cur = rest.trim().parse::<u32>().unwrap_or(1000);
            if cur > 500 {
                out_lines.push("file-caching=300".to_string());
            } else {
                out_lines.push(line.to_string());
            }
        } else if line.starts_with("#file-caching=") && !has_caching {
            has_caching = true;
            out_lines.push("file-caching=300".to_string());
        } else if in_scaletempo && line.starts_with("#scaletempo-stride=") && !has_stride {
            has_stride = true;
            out_lines.push("scaletempo-stride=40".to_string());
        } else if in_scaletempo && line.starts_with("#scaletempo-overlap=") && !has_overlap {
            has_overlap = true;
            out_lines.push("scaletempo-overlap=0.350000".to_string());
        } else if in_scaletempo && line.starts_with("#scaletempo-search=") && !has_search {
            has_search = true;
            out_lines.push("scaletempo-search=16".to_string());
        } else {
            out_lines.push(line.to_string());
        }
    }
    if !has_extraintf {
        out_lines.push("extraintf=smart_speed".to_string());
    }
    if !has_caching {
        out_lines.push("file-caching=300".to_string());
    }
    let joined = out_lines.join("\r\n") + "\r\n";
    fs::write(&path, joined).map_err(|e| format!("Could not update vlcrc: {e}"))
}

fn patch_vlcrc_disable() {
    let Some(path) = vlcrc_path() else {
        return;
    };
    let Ok(content) = fs::read_to_string(&path) else {
        return;
    };
    let mut out_lines: Vec<String> = Vec::new();
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("extraintf=") {
            let kept: Vec<&str> = rest
                .split(':')
                .filter(|s| !s.is_empty() && *s != "smart_speed")
                .collect();
            if kept.is_empty() {
                out_lines.push("#extraintf=".to_string());
            } else {
                out_lines.push(format!("extraintf={}", kept.join(":")));
            }
        } else if line == "scaletempo-stride=40" {
            out_lines.push("#scaletempo-stride=30".to_string());
        } else if line == "scaletempo-overlap=0.350000" {
            out_lines.push("#scaletempo-overlap=0.200000".to_string());
        } else if line == "scaletempo-search=16" {
            out_lines.push("#scaletempo-search=14".to_string());
        } else {
            out_lines.push(line.to_string());
        }
    }
    let _ = fs::write(&path, out_lines.join("\r\n") + "\r\n");
}

fn do_install(env: &EnvCheck) -> Result<String, String> {
    let Some(ref vlc_dir) = env.vlc_dir_64 else {
        return Err(if env.vlc_32_only {
            "Found 32-bit VLC. Please install 64-bit VLC 3.x from videolan.org.".into()
        } else {
            "64-bit VLC 3.x not found. Please install it from videolan.org first.".into()
        });
    };
    if is_vlc_running() {
        return Err("VLC is currently open. Please close VLC and click Install again.".into());
    }

    let ctrl_dir = env.plugin_root.join("control");
    fs::create_dir_all(&ctrl_dir).map_err(|e| format!("Cannot create install folder: {e}"))?;

    // Prune any stale `.old` DLLs left behind by earlier updates
    if let Ok(entries) = fs::read_dir(&ctrl_dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("old") {
                let _ = fs::remove_file(p);
            }
        }
    }

    let dll_path = ctrl_dir.join("libsmart_speed_plugin.dll");
    let model_path = ctrl_dir.join("silero_vad.onnx");
    fs::write(&dll_path, PLUGIN_DLL).map_err(|e| format!("Failed writing plugin DLL: {e}"))?;
    fs::write(&model_path, SILERO_MODEL).map_err(|e| format!("Failed writing AI model: {e}"))?;

    // Include required LGPL-2.1 & MIT third-party notices alongside the installed plugin
    let _ = fs::write(env.install_root.join("LICENSE.txt"), LICENSE_TEXT);
    let _ = fs::write(env.install_root.join("THIRD_PARTY_NOTICES.md"), NOTICES_TEXT);
    let _ = fs::write(env.install_root.join("SILERO-VAD-MIT.txt"), SILERO_LIC_TEXT);

    // Regenerate VLC plugin cache (silent, no console flash)
    let cache_gen = vlc_dir.join("vlc-cache-gen.exe");
    if cache_gen.is_file() {
        let _ = Command::new(&cache_gen)
            .arg(&env.plugin_root)
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    reg_write_hkcu_env("VLC_PLUGIN_PATH", &env.plugin_root.to_string_lossy())?;
    patch_vlcrc_enable()?;

    Ok("Installed! Launch VLC and press Ctrl+Shift+S for the overlay.".into())
}

fn do_uninstall(env: &EnvCheck) -> Result<String, String> {
    if is_vlc_running() {
        return Err("VLC is currently open. Please close VLC before uninstalling.".into());
    }
    patch_vlcrc_disable();
    if let Some(cur) = reg_read_string(HKEY_CURRENT_USER, "Environment", "VLC_PLUGIN_PATH", 0) {
        let target = env.plugin_root.to_string_lossy();
        if cur.eq_ignore_ascii_case(&target) {
            reg_delete_hkcu_env("VLC_PLUGIN_PATH");
        }
    }
    if env.install_root.exists() {
        let ctrl_dir = env.plugin_root.join("control");
        if let Ok(entries) = fs::read_dir(&ctrl_dir) {
            for e in entries.flatten() {
                if e.path().extension().and_then(|x| x.to_str()) == Some("old") {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        let _ = fs::remove_dir_all(&env.install_root);
    }
    Ok("Uninstalled cleanly. VLC settings have been restored.".into())
}

fn launch_vlc(env: &EnvCheck) {
    let Some(ref vlc_dir) = env.vlc_dir_64 else {
        return;
    };
    let exe = vlc_dir.join("vlc.exe");
    if exe.is_file() {
        let _ = Command::new(exe)
            .env("VLC_PLUGIN_PATH", &env.plugin_root)
            .spawn();
    }
}

// --- Layout ---
const RECT_MIN: RECT = RECT::new(WIN_W - 68, 12, WIN_W - 42, 34);
const RECT_CLOSE: RECT = RECT::new(WIN_W - 36, 12, WIN_W - 12, 34);
const RECT_INSTALL_BTN: RECT = RECT::new(PAD, 286, PAD + 190, 326);
const RECT_SECOND_BTN: RECT = RECT::new(PAD + 202, 286, WIN_W - PAD, 326);
const RECT_UNINST_BTN: RECT = RECT::new(PAD, 338, WIN_W - PAD, 368);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hover {
    Min,
    Close,
    Primary,
    Secondary,
    Uninstall,
}

struct AppState {
    hwnd: isize,
    env: EnvCheck,
    status_msg: String,
    status_col: u32,
    installed_now: bool,
    hovered: Option<Hover>,
    dragging: bool,
    drag_cur: POINT,
    drag_win: POINT,
    f_title: isize,
    f_sub: isize,
    f_head: isize,
    f_body: isize,
    f_btn: isize,
    f_small: isize,
}

static APP_PTR: AtomicIsize = AtomicIsize::new(0);

unsafe fn draw_round_box(hdc: isize, r: RECT, fill: u32, border: u32, radius: i32) {
    let b = CreateSolidBrush(fill);
    let p = CreatePen(PS_SOLID, 1, border);
    let ob = SelectObject(hdc, b);
    let op = SelectObject(hdc, p);
    RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(b);
    DeleteObject(p);
}

unsafe fn draw_text(hdc: isize, font: isize, color: u32, text: &str, mut r: RECT, flags: u32) {
    let w = to_wide(text);
    let of = SelectObject(hdc, font);
    SetTextColor(hdc, color);
    DrawTextW(hdc, w.as_ptr(), -1, &mut r, flags | DT_NOPREFIX);
    SelectObject(hdc, of);
}

unsafe fn draw_dot(hdc: isize, x: i32, y: i32, rad: i32, color: u32) {
    let b = CreateSolidBrush(color);
    let p = CreatePen(PS_SOLID, 1, color);
    let ob = SelectObject(hdc, b);
    let op = SelectObject(hdc, p);
    Ellipse(hdc, x - rad, y - rad, x + rad, y + rad);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(b);
    DeleteObject(p);
}

fn hit_hover(x: i32, y: i32, show_uninstall: bool) -> Option<Hover> {
    if RECT_CLOSE.contains(x, y) {
        return Some(Hover::Close);
    }
    if RECT_MIN.contains(x, y) {
        return Some(Hover::Min);
    }
    if RECT_INSTALL_BTN.contains(x, y) {
        return Some(Hover::Primary);
    }
    if RECT_SECOND_BTN.contains(x, y) {
        return Some(Hover::Secondary);
    }
    if show_uninstall && RECT_UNINST_BTN.contains(x, y) {
        return Some(Hover::Uninstall);
    }
    None
}

unsafe fn paint_app(st: &AppState) {
    let mut ps = core::mem::zeroed::<PAINTSTRUCT>();
    let hdc_win = BeginPaint(st.hwnd, &mut ps);
    let mut client = RECT::default();
    GetClientRect(st.hwnd, &mut client);
    let w = client.right.max(1);
    let h = client.bottom.max(1);

    let mem = CreateCompatibleDC(hdc_win);
    let bmp = CreateCompatibleBitmap(hdc_win, w, h);
    let old_bmp = SelectObject(mem, bmp);
    SetBkMode(mem, TRANSPARENT);

    // Background + top sheen + hairline border
    let bg = CreateSolidBrush(COL_BG);
    FillRect(mem, &client, bg);
    DeleteObject(bg);
    let sheen = CreateSolidBrush(rgb(28, 42, 64));
    let sheen_r = RECT::new(0, 0, w, 2);
    FillRect(mem, &sheen_r, sheen);
    DeleteObject(sheen);
    let bp = CreatePen(PS_SOLID, 1, rgb(56, 70, 96));
    let nb = GetStockObject(NULL_BRUSH);
    let op = SelectObject(mem, bp);
    let ob = SelectObject(mem, nb);
    RoundRect(mem, 0, 0, w, h, 18, 18);
    SelectObject(mem, op);
    SelectObject(mem, ob);
    DeleteObject(bp);

    // Header
    draw_dot(mem, PAD + 6, 26, 5, COL_ACCENT);
    draw_text(mem, st.f_title, COL_TEXT, "SMART SPEED FOR VLC", RECT::new(PAD + 20, 12, w - 90, 36), DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    draw_text(mem, st.f_small, COL_MUTED, &format!("v{APP_VERSION} · Offline AI Plugin Installer"), RECT::new(PAD + 20, 34, w - 90, 52), DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    // Minimize / Close
    let mh = st.hovered == Some(Hover::Min);
    draw_round_box(mem, RECT_MIN, if mh { rgb(36, 46, 66) } else { COL_CARD }, COL_BORDER, 7);
    draw_text(mem, st.f_body, if mh { COL_TEXT } else { COL_MUTED }, "–", RECT_MIN, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

    let ch = st.hovered == Some(Hover::Close);
    draw_round_box(mem, RECT_CLOSE, if ch { rgb(72, 34, 42) } else { COL_CARD }, if ch { COL_RED } else { COL_BORDER }, 7);
    draw_text(mem, st.f_body, if ch { COL_TEXT } else { COL_MUTED }, "×", RECT_CLOSE, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

    // System check card
    let card = RECT::new(PAD, 66, w - PAD, 198);
    draw_round_box(mem, card, COL_CARD, COL_BORDER, 12);
    draw_text(mem, st.f_head, COL_MUTED, "SYSTEM CHECK", RECT::new(card.left + 16, card.top + 10, card.right - 16, card.top + 28), DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let vlc_ok = st.env.vlc_dir_64.is_some();
    let vlc_running = is_vlc_running();
    let checks = [
        (
            if vlc_ok { COL_GREEN } else { COL_RED },
            "VLC Player (64-bit)",
            if vlc_ok { "Ready" } else if st.env.vlc_32_only { "32-bit only" } else { "Not found" },
        ),
        (
            if st.env.has_onnxruntime { COL_GREEN } else { COL_AMBER },
            "AI Speech Engine (Silero VAD v5)",
            if st.env.has_onnxruntime { "ONNX Ready" } else { "DSP fallback" },
        ),
        (
            if vlc_running { COL_AMBER } else { COL_GREEN },
            "VLC Status",
            if vlc_running { "Close VLC first" } else { "Closed · Ready" },
        ),
        (
            if st.env.already_installed || st.installed_now { COL_ACCENT } else { COL_MUTED },
            "Install Location",
            "Per-user (No Admin)",
        ),
    ];

    for (i, (dot_c, lbl, val)) in checks.iter().enumerate() {
        let ry = card.top + 36 + i as i32 * 22;
        draw_dot(mem, card.left + 20, ry + 8, 3, *dot_c);
        draw_text(mem, st.f_body, COL_TEXT, lbl, RECT::new(card.left + 32, ry, card.right - 130, ry + 18), DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        draw_text(mem, st.f_small, *dot_c, val, RECT::new(card.right - 140, ry, card.right - 16, ry + 18), 0x0002 | DT_VCENTER | DT_SINGLELINE);
    }

    // Features / Hotkeys card
    let hcard = RECT::new(PAD, 210, w - PAD, 272);
    draw_round_box(mem, hcard, rgb(18, 24, 34), COL_BORDER, 10);
    draw_text(
        mem,
        st.f_small,
        st.status_col,
        &st.status_msg,
        RECT::new(hcard.left + 14, hcard.top + 8, hcard.right - 14, hcard.bottom - 8),
        DT_LEFT | DT_WORDBREAK,
    );

    // Buttons
    let p_hov = st.hovered == Some(Hover::Primary);
    let primary_lbl = if st.installed_now {
        "Reinstall / Update"
    } else if st.env.already_installed {
        "Update Plugin"
    } else {
        "Install Smart Speed"
    };
    draw_round_box(
        mem,
        RECT_INSTALL_BTN,
        if p_hov { rgb(22, 102, 142) } else { rgb(18, 82, 118) },
        COL_ACCENT,
        10,
    );
    draw_text(mem, st.f_btn, COL_TEXT, primary_lbl, RECT_INSTALL_BTN, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

    let s_hov = st.hovered == Some(Hover::Secondary);
    let can_launch = st.env.vlc_dir_64.is_some() && (st.env.already_installed || st.installed_now);
    let sec_lbl = if can_launch { "Launch VLC" } else { "Close" };
    draw_round_box(
        mem,
        RECT_SECOND_BTN,
        if can_launch {
            if s_hov { rgb(22, 92, 68) } else { rgb(16, 70, 52) }
        } else if s_hov {
            rgb(34, 42, 60)
        } else {
            COL_CARD
        },
        if can_launch { COL_GREEN } else { COL_BORDER },
        10,
    );
    draw_text(mem, st.f_btn, if can_launch { COL_TEXT } else { COL_MUTED }, sec_lbl, RECT_SECOND_BTN, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

    if st.env.already_installed || st.installed_now {
        let u_hov = st.hovered == Some(Hover::Uninstall);
        draw_round_box(
            mem,
            RECT_UNINST_BTN,
            if u_hov { rgb(66, 32, 38) } else { rgb(20, 24, 34) },
            if u_hov { COL_RED } else { COL_BORDER },
            8,
        );
        draw_text(mem, st.f_small, if u_hov { COL_RED } else { COL_MUTED }, "Uninstall Smart Speed from VLC", RECT_UNINST_BTN, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    } else {
        draw_text(
            mem,
            st.f_small,
            rgb(110, 122, 144),
            "Ctrl+Shift+S Overlay · Ctrl+Shift+D On/Off · LGPL-2.1 & MIT",
            RECT_UNINST_BTN,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }

    BitBlt(hdc_win, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old_bmp);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(st.hwnd, &ps);
}

unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize {
    let ptr = APP_PTR.load(Ordering::Acquire) as *mut AppState;
    match msg {
        WM_ERASEBKGND => return 1,
        WM_TIMER => {
            if w_param == TIMER_POLL_ID {
                InvalidateRect(hwnd, core::ptr::null(), 0);
                return 0;
            }
        }
        WM_PAINT => {
            if !ptr.is_null() {
                paint_app(&*ptr);
                return 0;
            }
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                if st.dragging {
                    let mut cur = POINT::default();
                    GetCursorPos(&mut cur);
                    let nx = st.drag_win.x + (cur.x - st.drag_cur.x);
                    let ny = st.drag_win.y + (cur.y - st.drag_cur.y);
                    SetWindowPos(hwnd, 0, nx, ny, 0, 0, 0x0015);
                    return 0;
                }
                let x = (l_param & 0xFFFF) as i16 as i32;
                let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
                let show_u = st.env.already_installed || st.installed_now;
                let nh = hit_hover(x, y, show_u);
                if nh != st.hovered {
                    st.hovered = nh;
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                }
                let mut tme = TRACKMOUSEEVENT {
                    cb_size: core::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dw_flags: 0x0002,
                    hwnd_track: hwnd,
                    dw_hover_time: 0,
                };
                TrackMouseEvent(&mut tme);
            }
        }
        WM_MOUSELEAVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                if st.hovered.take().is_some() {
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                }
            }
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let x = (l_param & 0xFFFF) as i16 as i32;
                let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
                if RECT_CLOSE.contains(x, y) {
                    DestroyWindow(hwnd);
                    return 0;
                }
                if RECT_MIN.contains(x, y) {
                    ShowWindow(hwnd, SW_MINIMIZE);
                    return 0;
                }
                if RECT_INSTALL_BTN.contains(x, y) {
                    match do_install(&st.env) {
                        Ok(msg) => {
                            st.installed_now = true;
                            st.env.already_installed = true;
                            st.status_msg = format!("✓ {msg}\nShortcuts: Ctrl+Shift+S (Overlay) · Ctrl+Shift+D (On/Off)");
                            st.status_col = COL_GREEN;
                        }
                        Err(e) => {
                            st.status_msg = format!("! {e}");
                            st.status_col = COL_AMBER;
                        }
                    }
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                    return 0;
                }
                if RECT_SECOND_BTN.contains(x, y) {
                    let can_launch = st.env.vlc_dir_64.is_some() && (st.env.already_installed || st.installed_now);
                    if can_launch {
                        launch_vlc(&st.env);
                    }
                    DestroyWindow(hwnd);
                    return 0;
                }
                if (st.env.already_installed || st.installed_now) && RECT_UNINST_BTN.contains(x, y) {
                    match do_uninstall(&st.env) {
                        Ok(msg) => {
                            st.installed_now = false;
                            st.env.already_installed = false;
                            st.status_msg = format!("✓ {msg}");
                            st.status_col = COL_ACCENT;
                        }
                        Err(e) => {
                            st.status_msg = format!("! {e}");
                            st.status_col = COL_AMBER;
                        }
                    }
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                    return 0;
                }
                if y < 60 {
                    let mut cur = POINT::default();
                    let mut wr = RECT::default();
                    GetCursorPos(&mut cur);
                    GetWindowRect(hwnd, &mut wr);
                    st.dragging = true;
                    st.drag_cur = cur;
                    st.drag_win = POINT { x: wr.left, y: wr.top };
                    SetCapture(hwnd);
                    return 0;
                }
            }
        }
        WM_LBUTTONUP => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                if st.dragging {
                    st.dragging = false;
                    ReleaseCapture();
                    return 0;
                }
            }
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_DESTROY => {
            KillTimer(hwnd, TIMER_POLL_ID);
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w_param, l_param)
}

fn main() {
    let env = detect_env();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--silent") {
        let _ = do_install(&env);
        return;
    }
    if args.iter().any(|a| a == "--uninstall") {
        let _ = do_uninstall(&env);
        return;
    }

    unsafe {
        let hinst = GetModuleHandleW(core::ptr::null());
        let cls = to_wide("VLCSmartSpeedInstallerWnd");
        let title = to_wide("Smart Speed for VLC — Installer");
        let arrow = LoadCursorW(0, 32512usize as *const u16);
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
            lpsz_class_name: cls.as_ptr(),
            h_icon_sm: 0,
        };
        RegisterClassExW(&wc);

        let sx = (GetSystemMetrics(SM_CXSCREEN) - WIN_W) / 2;
        let sy = (GetSystemMetrics(SM_CYSCREEN) - WIN_H) / 2;
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            cls.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_VISIBLE | WS_MINIMIZEBOX | WS_SYSMENU,
            sx.max(0),
            sy.max(0),
            WIN_W,
            WIN_H,
            0,
            0,
            hinst,
            core::ptr::null_mut(),
        );
        if hwnd == 0 {
            return;
        }
        let pref: i32 = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const i32 as *const c_void,
            core::mem::size_of::<i32>() as u32,
        );

        let face = to_wide("Segoe UI");
        let init_msg = if env.already_installed {
            "Smart Speed is already installed. Click Update Plugin to refresh with this latest build, or Uninstall to remove it cleanly.".to_string()
        } else if env.vlc_dir_64.is_none() {
            "Please install 64-bit VLC 3.x from videolan.org first, then re-run this installer.".to_string()
        } else {
            "100% offline & local. Embeds the plugin DLL + Silero VAD v5 AI model.\nInstalls per-user — no admin rights needed and never modifies your movies.".to_string()
        };
        let init_col = if env.vlc_dir_64.is_none() { COL_AMBER } else { COL_MUTED };

        let mut app = Box::new(AppState {
            hwnd,
            env,
            status_msg: init_msg,
            status_col: init_col,
            installed_now: false,
            hovered: None,
            dragging: false,
            drag_cur: POINT::default(),
            drag_win: POINT::default(),
            f_title: CreateFontW(-15, 0, 0, 0, FW_BOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_sub: CreateFontW(-11, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_head: CreateFontW(-10, 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_body: CreateFontW(-12, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_btn: CreateFontW(-12, 0, 0, 0, FW_BOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
            f_small: CreateFontW(-11, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr()),
        });
        APP_PTR.store(&mut *app as *mut AppState as isize, Ordering::Release);

        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetTimer(hwnd, TIMER_POLL_ID, 1000, core::ptr::null());
        InvalidateRect(hwnd, core::ptr::null(), 0);

        let mut msg = core::mem::zeroed::<MSG>();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        APP_PTR.store(0, Ordering::Release);
        for f in [app.f_title, app.f_sub, app.f_head, app.f_body, app.f_btn, app.f_small] {
            if f != 0 {
                DeleteObject(f);
            }
        }
    }
}
