//! Exact VLC 3.0.20 (64-bit Windows, module ABI `3_0_0f`) C ABI definitions
//! and runtime dynamic symbol resolver for `libvlccore.dll` / `msvcrt.dll`.
//!
//! All struct sizes and field offsets were verified against the official
//! VideoLAN VLC 3.0.20 headers using MinGW-w64 gcc.

#![allow(non_camel_case_types, non_snake_case, dead_code)]

use std::ffi::{c_char, c_double, c_float, c_int, c_uint, c_void, CStr, CString};
use std::sync::OnceLock;

// --- Win32 kernel32 FFI (no external crate needed) ---
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemTime {
    pub w_year: u16,
    pub w_month: u16,
    pub w_day_of_week: u16,
    pub w_day: u16,
    pub w_hour: u16,
    pub w_minute: u16,
    pub w_second: u16,
    pub w_milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(lp_module_name: *const c_char) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;
    pub fn GetLocalTime(lp_system_time: *mut SystemTime);
}

// --- VLC error codes ---
pub const VLC_SUCCESS: c_int = 0;
pub const VLC_EGENERIC: c_int = -1;

// --- VLC module property constants (`vlc_plugin.h`) ---
pub const VLC_MODULE_CREATE: c_int = 0;
pub const VLC_CONFIG_CREATE: c_int = 1;
pub const VLC_MODULE_SHORTCUT: c_int = 0x101;
pub const VLC_MODULE_CAPABILITY: c_int = 0x102;
pub const VLC_MODULE_SCORE: c_int = 0x103;
pub const VLC_MODULE_CB_OPEN: c_int = 0x104;
pub const VLC_MODULE_CB_CLOSE: c_int = 0x105;
pub const VLC_MODULE_NAME: c_int = 0x107;
pub const VLC_MODULE_SHORTNAME: c_int = 0x108;
pub const VLC_MODULE_DESCRIPTION: c_int = 0x109;
pub const VLC_MODULE_HELP: c_int = 0x10A;

pub const VLC_CONFIG_NAME: c_int = 0x1000;
pub const VLC_CONFIG_VALUE: c_int = 0x1001;
pub const VLC_CONFIG_RANGE: c_int = 0x1002;
pub const VLC_CONFIG_ADVANCED: c_int = 0x1003;
pub const VLC_CONFIG_DESC: c_int = 0x100C;
pub const VLC_CONFIG_LIST: c_int = 0x100F;

// --- Configuration hint/item types ---
pub const CONFIG_CATEGORY: c_int = 0x06;
pub const CONFIG_SUBCATEGORY: c_int = 0x07;
pub const CONFIG_SECTION: c_int = 0x08;
pub const CONFIG_ITEM_FLOAT: c_int = 0x20;
pub const CONFIG_ITEM_INTEGER: c_int = 0x40;
pub const CONFIG_ITEM_BOOL: c_int = 0x60;

// --- Categories and subcategories ---
pub const CAT_INTERFACE: i64 = 1;
pub const SUBCAT_INTERFACE_CONTROL: i64 = 103;
pub const CAT_AUDIO: i64 = 2;
pub const SUBCAT_AUDIO_AFILTER: i64 = 203;

// --- Variable types (`vlc_variables.h`) ---
pub const VLC_VAR_BOOL: c_int = 0x0020;
pub const VLC_VAR_INTEGER: c_int = 0x0030;
pub const VLC_VAR_FLOAT: c_int = 0x0050;

// --- Log levels (`vlc_messages.h`) ---
pub const VLC_MSG_INFO: c_int = 0;
pub const VLC_MSG_ERR: c_int = 1;
pub const VLC_MSG_WARN: c_int = 2;
pub const VLC_MSG_DBG: c_int = 3;

// --- Input state (`vlc_input.h`) ---
pub const PLAYING_S: c_int = 2;
pub const PAUSE_S: c_int = 3;

// --- Input queries (`vlc_input.h` enum input_query_e) ---
pub const INPUT_GET_LENGTH: c_int = 2;
pub const INPUT_GET_TIME: c_int = 3;
pub const INPUT_SET_TIME: c_int = 4;
pub const INPUT_GET_STATE: c_int = 7;
pub const INPUT_GET_VOUTS: c_int = 43;

// --- OSD / Subpicture constants (`vlc_vout.h`, `vlc_subpicture.h`) ---
pub const VOUT_SPU_CHANNEL_OSD: c_int = 1;
pub const SUBPICTURE_ALIGN_LEFT: c_int = 0x1;
pub const SUBPICTURE_ALIGN_RIGHT: c_int = 0x2;
pub const SUBPICTURE_ALIGN_TOP: c_int = 0x4;
pub const SUBPICTURE_ALIGN_BOTTOM: c_int = 0x8;

// --- Audio FourCC codes (little-endian, verified against `vlc_fourcc.h`) ---
pub const VLC_CODEC_FL32: u32 = u32::from_le_bytes(*b"f32l");
pub const VLC_CODEC_S16N: u32 = u32::from_le_bytes(*b"s16l");
pub const VLC_CODEC_S32N: u32 = u32::from_le_bytes(*b"s32l");

// --- Audio channel bitmap (`vlc_es.h`) ---
pub const AOUT_CHAN_CENTER: u16 = 0x1;
pub const AOUT_CHAN_LEFT: u16 = 0x2;
pub const AOUT_CHAN_RIGHT: u16 = 0x4;

// --- Core structs (exact 64-bit Windows layout matching VLC 3.0.20) ---
#[repr(C)]
pub struct vlc_common_members {
    pub object_type: *const c_char,
    pub header: *mut c_char,
    pub flags: c_int,
    pub force: bool,
    pub libvlc: *mut c_void,
    pub parent: *mut vlc_object_t,
}

#[repr(C)]
pub struct vlc_object_t {
    pub obj: vlc_common_members,
}

#[repr(C)]
pub union vlc_value_t {
    pub i_int: i64,
    pub b_bool: bool,
    pub f_float: c_float,
    pub psz_string: *mut c_char,
    pub p_address: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct audio_format_t {
    pub i_format: u32,
    pub i_rate: c_uint,
    pub i_physical_channels: u16,
    pub i_chan_mode: u16,
    pub channel_type: c_int,
    pub i_bytes_per_frame: c_uint,
    pub i_frame_length: c_uint,
    pub i_bitspersample: c_uint,
    pub i_blockalign: c_uint,
    pub i_channels: u8,
}

/// Exact-size opaque wrapper for `es_format_t` (264 bytes on Win64 VLC 3.0.20).
/// Audio format starts at byte offset 56.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct es_format_t {
    pub raw: [u8; 264],
}

impl es_format_t {
    pub fn i_cat(&self) -> c_int {
        i32::from_ne_bytes(self.raw[0..4].try_into().unwrap())
    }

    pub fn audio(&self) -> &audio_format_t {
        // Verified offsetof(es_format_t, audio) == 56
        unsafe { &*(self.raw.as_ptr().add(56) as *const audio_format_t) }
    }

    pub fn audio_mut(&mut self) -> &mut audio_format_t {
        unsafe { &mut *(self.raw.as_mut_ptr().add(56) as *mut audio_format_t) }
    }
}

#[repr(C)]
pub struct filter_owner_t {
    pub sys: *mut c_void,
    pub buffer_new: *mut c_void,
}

/// Exact Win64 layout for `filter_t` (672 bytes in VLC 3.0.20).
#[repr(C)]
pub struct filter_t {
    pub obj: vlc_common_members, // offset 0, size 40
    pub p_module: *mut c_void,   // offset 40
    pub p_sys: *mut c_void,      // offset 48
    pub fmt_in: es_format_t,     // offset 56, size 264
    pub fmt_out: es_format_t,    // offset 320, size 264
    pub b_allow_fmt_out_change: bool,
    pub psz_name: *const c_char,
    pub p_cfg: *mut c_void,
    pub pf_audio_filter: Option<unsafe extern "C" fn(*mut filter_t, *mut block_t) -> *mut block_t>, // offset 608
    pub pf_audio_drain: Option<unsafe extern "C" fn(*mut filter_t) -> *mut block_t>,               // offset 616
    pub pf_flush: Option<unsafe extern "C" fn(*mut filter_t)>,                                     // offset 624
    pub pf_change_viewpoint: *mut c_void,
    pub pf_mouse: *mut c_void,
    pub pf_get_attachments: *mut c_void,
    pub owner: filter_owner_t,
}

/// Exact Win64 layout for `intf_thread_t` (80 bytes in VLC 3.0.20).
#[repr(C)]
pub struct intf_thread_t {
    pub obj: vlc_common_members,      // offset 0, size 40
    pub p_next: *mut intf_thread_t,   // offset 40
    pub p_sys: *mut c_void,           // offset 48
    pub p_module: *mut c_void,        // offset 56
    pub pf_show_dialog: *mut c_void,  // offset 64
    pub p_cfg: *mut c_void,           // offset 72
}

/// Exact Win64 layout for `block_t` (80 bytes in VLC 3.0.20).
#[repr(C)]
pub struct block_t {
    pub p_next: *mut block_t,   // offset 0
    pub p_buffer: *mut u8,      // offset 8
    pub i_buffer: usize,        // offset 16
    pub p_start: *mut u8,       // offset 24
    pub i_size: usize,          // offset 32
    pub i_flags: u32,           // offset 40
    pub i_nb_samples: c_uint,   // offset 44
    pub i_pts: i64,             // offset 48
    pub i_dts: i64,             // offset 56
    pub i_length: i64,          // offset 64
    pub pf_release: *mut c_void, // offset 72
}

// Compile-time ABI assertions verified against MinGW-w64 gcc output.
const _: () = {
    assert!(core::mem::size_of::<vlc_common_members>() == 40);
    assert!(core::mem::offset_of!(vlc_common_members, parent) == 32);
    assert!(core::mem::size_of::<audio_format_t>() == 36);
    assert!(core::mem::size_of::<es_format_t>() == 264);
    assert!(core::mem::size_of::<filter_t>() == 672);
    assert!(core::mem::offset_of!(filter_t, p_sys) == 48);
    assert!(core::mem::offset_of!(filter_t, fmt_in) == 56);
    assert!(core::mem::offset_of!(filter_t, fmt_out) == 320);
    assert!(core::mem::offset_of!(filter_t, pf_audio_filter) == 608);
    assert!(core::mem::offset_of!(filter_t, pf_audio_drain) == 616);
    assert!(core::mem::offset_of!(filter_t, pf_flush) == 624);
    assert!(core::mem::size_of::<intf_thread_t>() == 80);
    assert!(core::mem::offset_of!(intf_thread_t, p_sys) == 48);
    assert!(core::mem::size_of::<block_t>() == 80);
    assert!(core::mem::offset_of!(block_t, p_buffer) == 8);
    assert!(core::mem::offset_of!(block_t, i_buffer) == 16);
    assert!(core::mem::offset_of!(block_t, i_nb_samples) == 44);
    assert!(core::mem::offset_of!(block_t, i_pts) == 48);
    assert!(core::mem::offset_of!(block_t, i_length) == 64);
};

// --- VLC plugin callback typedef ---
pub type vlc_set_cb = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, ...) -> c_int;

// --- Key modifier bits (`vlc_actions.h`) ---
pub const KEY_MODIFIER_ALT: i64 = 0x0100_0000;
pub const KEY_MODIFIER_SHIFT: i64 = 0x0200_0000;
pub const KEY_MODIFIER_CTRL: i64 = 0x0400_0000;

pub type vlc_callback_t = unsafe extern "C" fn(
    *mut vlc_object_t,
    *const c_char,
    vlc_value_t,
    vlc_value_t,
    *mut c_void,
) -> c_int;

// --- Dynamically resolved `libvlccore.dll` & `msvcrt.dll` function table ---
pub struct VlcApi {
    pub vlc_log: unsafe extern "C" fn(*mut vlc_object_t, c_int, *const c_char, *const c_char, c_uint, *const c_char, *const c_char, ...),
    pub vlc_object_release: unsafe extern "C" fn(*mut vlc_object_t),
    pub playlist_current_input: unsafe extern "C" fn(*mut vlc_object_t) -> *mut vlc_object_t,
    pub playlist_enable_audio_filter: unsafe extern "C" fn(*mut vlc_object_t, *const c_char, bool),
    pub input_control: unsafe extern "C" fn(*mut vlc_object_t, c_int, ...) -> c_int,
    pub input_get_item: unsafe extern "C" fn(*mut vlc_object_t) -> *mut c_void,
    pub input_item_get_uri: unsafe extern "C" fn(*mut c_void) -> *mut c_char,
    pub var_get_checked: unsafe extern "C" fn(*mut vlc_object_t, *const c_char, c_int, *mut vlc_value_t) -> c_int,
    pub var_set_checked: unsafe extern "C" fn(*mut vlc_object_t, *const c_char, c_int, vlc_value_t) -> c_int,
    pub var_inherit: unsafe extern "C" fn(*mut vlc_object_t, *const c_char, c_int, *mut vlc_value_t) -> c_int,
    pub var_add_callback: unsafe extern "C" fn(*mut vlc_object_t, *const c_char, vlc_callback_t, *mut c_void),
    pub var_del_callback: unsafe extern "C" fn(*mut vlc_object_t, *const c_char, vlc_callback_t, *mut c_void),
    pub vout_osd_text: unsafe extern "C" fn(*mut vlc_object_t, c_int, c_int, i64, *const c_char),
    /// `msvcrt.dll`'s `free` — required to release pointers allocated by `libvlccore.dll`
    /// (such as the `vout_thread_t **` array returned by `INPUT_GET_VOUTS`).
    pub msvcrt_free: unsafe extern "C" fn(*mut c_void),
}

unsafe impl Sync for VlcApi {}
unsafe impl Send for VlcApi {}

static VLC_API: OnceLock<Option<VlcApi>> = OnceLock::new();

unsafe fn resolve(module: *mut c_void, name: &CStr) -> Option<*mut c_void> {
    let ptr = GetProcAddress(module, name.as_ptr());
    if ptr.is_null() {
        None
    } else {
        Some(ptr)
    }
}

pub fn api() -> Option<&'static VlcApi> {
    VLC_API
        .get_or_init(|| unsafe {
            let core = GetModuleHandleA(c"libvlccore.dll".as_ptr());
            let crt = GetModuleHandleA(c"msvcrt.dll".as_ptr());
            if core.is_null() || crt.is_null() {
                return None;
            }
            Some(VlcApi {
                vlc_log: core::mem::transmute(resolve(core, c"vlc_Log")?),
                vlc_object_release: core::mem::transmute(resolve(core, c"vlc_object_release")?),
                playlist_current_input: core::mem::transmute(resolve(core, c"playlist_CurrentInput")?),
                playlist_enable_audio_filter: core::mem::transmute(resolve(core, c"playlist_EnableAudioFilter")?),
                input_control: core::mem::transmute(resolve(core, c"input_Control")?),
                input_get_item: core::mem::transmute(resolve(core, c"input_GetItem")?),
                input_item_get_uri: core::mem::transmute(resolve(core, c"input_item_GetURI")?),
                var_get_checked: core::mem::transmute(resolve(core, c"var_GetChecked")?),
                var_set_checked: core::mem::transmute(resolve(core, c"var_SetChecked")?),
                var_inherit: core::mem::transmute(resolve(core, c"var_Inherit")?),
                var_add_callback: core::mem::transmute(resolve(core, c"var_AddCallback")?),
                var_del_callback: core::mem::transmute(resolve(core, c"var_DelCallback")?),
                vout_osd_text: core::mem::transmute(resolve(core, c"vout_OSDText")?),
                msvcrt_free: core::mem::transmute(resolve(crt, c"free")?),
            })
        })
        .as_ref()
}

// --- Convenience wrappers ---

pub unsafe fn log_msg(obj: *mut vlc_object_t, prio: c_int, module: &CStr, msg: &str) {
    if let (Some(a), Ok(cmsg)) = (api(), CString::new(msg)) {
        (a.vlc_log)(
            obj,
            prio,
            module.as_ptr(),
            c"smart_speed".as_ptr(),
            1,
            c"rust".as_ptr(),
            c"%s".as_ptr(),
            cmsg.as_ptr(),
        );
    }
}

pub unsafe fn var_inherit_bool(obj: *mut vlc_object_t, name: &CStr, default: bool) -> bool {
    if let Some(a) = api() {
        let mut v = vlc_value_t { b_bool: default };
        if (a.var_inherit)(obj, name.as_ptr(), VLC_VAR_BOOL, &mut v) == VLC_SUCCESS {
            return v.b_bool;
        }
    }
    default
}

pub unsafe fn var_inherit_float(obj: *mut vlc_object_t, name: &CStr, default: f32) -> f32 {
    if let Some(a) = api() {
        let mut v = vlc_value_t { f_float: default };
        if (a.var_inherit)(obj, name.as_ptr(), VLC_VAR_FLOAT, &mut v) == VLC_SUCCESS {
            return v.f_float;
        }
    }
    default
}

pub unsafe fn var_inherit_int(obj: *mut vlc_object_t, name: &CStr, default: i64) -> i64 {
    if let Some(a) = api() {
        let mut v = vlc_value_t { i_int: default };
        if (a.var_inherit)(obj, name.as_ptr(), VLC_VAR_INTEGER, &mut v) == VLC_SUCCESS {
            return v.i_int;
        }
    }
    default
}

pub unsafe fn var_get_float(obj: *mut vlc_object_t, name: &CStr) -> Option<f32> {
    let a = api()?;
    let mut v = vlc_value_t { f_float: 0.0 };
    if (a.var_get_checked)(obj, name.as_ptr(), VLC_VAR_FLOAT, &mut v) == VLC_SUCCESS {
        Some(v.f_float)
    } else {
        None
    }
}

pub unsafe fn var_set_float(obj: *mut vlc_object_t, name: &CStr, val: f32) -> bool {
    if let Some(a) = api() {
        return (a.var_set_checked)(
            obj,
            name.as_ptr(),
            VLC_VAR_FLOAT,
            vlc_value_t { f_float: val },
        ) == VLC_SUCCESS;
    }
    false
}

pub unsafe fn input_get_state(input: *mut vlc_object_t) -> c_int {
    if let Some(a) = api() {
        let mut state: c_int = 0;
        if (a.input_control)(input, INPUT_GET_STATE, &mut state) == VLC_SUCCESS {
            return state;
        }
    }
    0
}

pub unsafe fn input_get_time_us(input: *mut vlc_object_t) -> Option<i64> {
    let a = api()?;
    let mut t: i64 = 0;
    if (a.input_control)(input, INPUT_GET_TIME, &mut t) == VLC_SUCCESS && t >= 0 {
        Some(t)
    } else {
        None
    }
}

pub unsafe fn input_get_length_us(input: *mut vlc_object_t) -> Option<i64> {
    let a = api()?;
    let mut len: i64 = 0;
    if (a.input_control)(input, INPUT_GET_LENGTH, &mut len) == VLC_SUCCESS && len > 0 {
        Some(len)
    } else {
        None
    }
}

pub unsafe fn input_set_time_us(input: *mut vlc_object_t, time_us: i64) -> bool {
    if let Some(a) = api() {
        return (a.input_control)(input, INPUT_SET_TIME, time_us.max(0)) == VLC_SUCCESS;
    }
    false
}

pub unsafe fn input_get_uri(input: *mut vlc_object_t) -> Option<String> {
    let a = api()?;
    let item = (a.input_get_item)(input);
    if item.is_null() {
        return None;
    }
    let ptr = (a.input_item_get_uri)(item);
    if ptr.is_null() {
        return None;
    }
    let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
    (a.msvcrt_free)(ptr as *mut c_void);
    Some(s)
}

/// Shows an OSD message on all active video outputs of `input`.
pub unsafe fn input_osd_text(input: *mut vlc_object_t, align: c_int, duration_us: i64, text: &str) {
    let (Some(a), Ok(ctext)) = (api(), CString::new(text)) else {
        return;
    };
    let mut pp_vout: *mut *mut vlc_object_t = core::ptr::null_mut();
    let mut count: usize = 0;
    if (a.input_control)(input, INPUT_GET_VOUTS, &mut pp_vout, &mut count) == VLC_SUCCESS
        && !pp_vout.is_null()
    {
        for i in 0..count {
            let vout = *pp_vout.add(i);
            if !vout.is_null() {
                (a.vout_osd_text)(vout, VOUT_SPU_CHANNEL_OSD, align, duration_us, ctext.as_ptr());
                (a.vlc_object_release)(vout);
            }
        }
        (a.msvcrt_free)(pp_vout as *mut c_void);
    }
}

// --- Plugin descriptor helpers ---
pub unsafe fn set_mod_str(set: vlc_set_cb, opaque: *mut c_void, module: *mut c_void, prop: c_int, s: &CStr) -> bool {
    set(opaque, module, prop, s.as_ptr()) == 0
}

pub unsafe fn set_cfg_desc(set: vlc_set_cb, opaque: *mut c_void, cfg: *mut c_void, text: &CStr, longtext: &CStr) -> bool {
    set(opaque, cfg, VLC_CONFIG_DESC, text.as_ptr(), longtext.as_ptr()) == 0
}

pub unsafe fn add_bool_cfg(
    set: vlc_set_cb,
    opaque: *mut c_void,
    name: &CStr,
    default: bool,
    text: &CStr,
    longtext: &CStr,
) -> bool {
    let mut cfg: *mut c_void = core::ptr::null_mut();
    if set(opaque, core::ptr::null_mut(), VLC_CONFIG_CREATE, CONFIG_ITEM_BOOL, &mut cfg) != 0 {
        return false;
    }
    set_cfg_desc(set, opaque, cfg, text, longtext);
    set(opaque, cfg, VLC_CONFIG_NAME, name.as_ptr());
    if default {
        set(opaque, cfg, VLC_CONFIG_VALUE, 1_i64);
    }
    true
}

pub unsafe fn add_float_cfg(
    set: vlc_set_cb,
    opaque: *mut c_void,
    name: &CStr,
    default: f64,
    min: f64,
    max: f64,
    text: &CStr,
    longtext: &CStr,
) -> bool {
    let mut cfg: *mut c_void = core::ptr::null_mut();
    if set(opaque, core::ptr::null_mut(), VLC_CONFIG_CREATE, CONFIG_ITEM_FLOAT, &mut cfg) != 0 {
        return false;
    }
    set_cfg_desc(set, opaque, cfg, text, longtext);
    set(opaque, cfg, VLC_CONFIG_NAME, name.as_ptr());
    set(opaque, cfg, VLC_CONFIG_VALUE, default as c_double);
    set(opaque, cfg, VLC_CONFIG_RANGE, min as c_double, max as c_double);
    true
}

pub unsafe fn add_int_cfg(
    set: vlc_set_cb,
    opaque: *mut c_void,
    name: &CStr,
    default: i64,
    min: i64,
    max: i64,
    text: &CStr,
    longtext: &CStr,
) -> bool {
    let mut cfg: *mut c_void = core::ptr::null_mut();
    if set(opaque, core::ptr::null_mut(), VLC_CONFIG_CREATE, CONFIG_ITEM_INTEGER, &mut cfg) != 0 {
        return false;
    }
    set_cfg_desc(set, opaque, cfg, text, longtext);
    set(opaque, cfg, VLC_CONFIG_NAME, name.as_ptr());
    set(opaque, cfg, VLC_CONFIG_VALUE, default);
    set(opaque, cfg, VLC_CONFIG_RANGE, min, max);
    true
}

pub unsafe fn add_int_list_cfg(
    set: vlc_set_cb,
    opaque: *mut c_void,
    name: &CStr,
    default: i64,
    values: &[c_int],
    labels: &[*const c_char],
    text: &CStr,
    longtext: &CStr,
) -> bool {
    let mut cfg: *mut c_void = core::ptr::null_mut();
    if set(opaque, core::ptr::null_mut(), VLC_CONFIG_CREATE, CONFIG_ITEM_INTEGER, &mut cfg) != 0 {
        return false;
    }
    set_cfg_desc(set, opaque, cfg, text, longtext);
    set(opaque, cfg, VLC_CONFIG_NAME, name.as_ptr());
    set(opaque, cfg, VLC_CONFIG_VALUE, default);
    set(opaque, cfg, VLC_CONFIG_LIST, values.len(), values.as_ptr(), labels.as_ptr());
    true
}

pub fn local_now_hms() -> (u16, u16, u16) {
    let mut st = SystemTime::default();
    unsafe { GetLocalTime(&mut st) };
    (st.w_hour, st.w_minute, st.w_second)
}
