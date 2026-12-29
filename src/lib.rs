//! Native VLC 3.0.20 (Win64) plugin written in Rust: **Smart Speed**.
//!
//! 100% local & offline:
//! - Uses **Silero VAD v5** (`silero_vad.onnx`, 2.2 MB) on Windows' built-in
//!   `onnxruntime.dll` to separate real spoken dialogue from background music,
//!   groans, screams, and SFX. Automatically falls back to the built-in DSP VAD.
//! - Indian-movie **Title Montage** (ON by default) & **Song** (OFF by default)
//!   detector + persistent per-movie segment memory + slim VLC time-bar
//!   highlight strip (Amber = Montage, Magenta = Song).
//! - Stepped smooth speed transitions (up to `4.0x`, exact `1.00x` dialogue default).
//! - VLC-window-only dark-glass overlay (`Ctrl+Shift+S`, `Ctrl+Shift+D`).
//!   Fixed `WINEVENT_OUTOFCONTEXT` hook (no `SKIPOWNPROCESS`) so hotkeys always
//!   activate reliably whenever VLC gains focus.

mod controller;
mod feedback;
mod mkv_subs;
mod mp4_subs;
mod overlay;
mod prescan;
mod segments;
mod shared;
mod silero;
mod subtitles;
mod timeline;
mod vad;
mod vlc_sys;

#[cfg(test)]
mod tests;

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use controller::{format_duration, format_osd, CpuHeadroom, EtaEstimate, EtaEstimator, PaceMode, SpeedConfig, SpeedController, SpeedMode};
use feedback::{apply_feedback, record_feedback_event, FeedbackReason};
use mkv_subs::{load_cached_subs, probe_mkv_subtitle_track, MkvSubJob, MkvSubTrackInfo};
use mp4_subs::extract_mp4_subtitles;
use overlay::OverlayHandle;
use prescan::{movie_hash, wait_for_reaper, PrescanHandle, TimelineMap};
use segments::{MediaSegment, MusicAnalyzer, SegmentKind, SegmentStore, MAX_MONTAGE_SKIP_US, MAX_SONG_SKIP_US, TITLE_MONTAGE_WINDOW_US};
use shared::{shared, LiveTelemetry};
use silero::{locate_model_path, Resampler16k, SileroVad, SILERO_WINDOW};
use subtitles::{discover_subtitle_for_uri, parse_subtitle_file, uri_to_path, CueKind, SubtitleTrack};
use vad::{detect_center_channel_index, SpeechVad};
use vlc_sys::*;

const MOD_NAME_INTF: &CStr = c"smart_speed";
const MOD_NAME_AFILTER: &CStr = c"smart_speed_vad";

#[no_mangle]
pub unsafe extern "C" fn vlc_entry_copyright__3_0_0f() -> *const c_char {
    c"Copyright (C) 2026 Smart Speed Plugin authors".as_ptr()
}

#[no_mangle]
pub unsafe extern "C" fn vlc_entry_license__3_0_0f() -> *const c_char {
    c"Licensed under the terms of the GNU Lesser General Public License, version 2.1 or later.".as_ptr()
}

static OSD_POS_VALUES: [c_int; 4] = [
    SUBPICTURE_ALIGN_TOP | SUBPICTURE_ALIGN_RIGHT,
    SUBPICTURE_ALIGN_TOP | SUBPICTURE_ALIGN_LEFT,
    SUBPICTURE_ALIGN_BOTTOM | SUBPICTURE_ALIGN_RIGHT,
    SUBPICTURE_ALIGN_BOTTOM | SUBPICTURE_ALIGN_LEFT,
];

#[repr(transparent)]
struct SyncCStrPtr(*const c_char);
unsafe impl Sync for SyncCStrPtr {}

static OSD_POS_LABELS: [SyncCStrPtr; 4] = [
    SyncCStrPtr(c"Top-Right".as_ptr()),
    SyncCStrPtr(c"Top-Left".as_ptr()),
    SyncCStrPtr(c"Bottom-Right".as_ptr()),
    SyncCStrPtr(c"Bottom-Left".as_ptr()),
];

#[no_mangle]
pub unsafe extern "C" fn vlc_entry__3_0_0f(set: vlc_set_cb, opaque: *mut c_void) -> c_int {
    let mut module: *mut c_void = core::ptr::null_mut();

    // --- Module 1: Interface controller (`smart_speed`) ---
    if set(opaque, core::ptr::null_mut(), VLC_MODULE_CREATE, &mut module) != 0 {
        return -1;
    }
    if !set_mod_str(set, opaque, module, VLC_MODULE_NAME, MOD_NAME_INTF) {
        return -1;
    }
    set_mod_str(set, opaque, module, VLC_MODULE_SHORTNAME, c"Smart Speed");
    set_mod_str(
        set,
        opaque,
        module,
        VLC_MODULE_DESCRIPTION,
        c"Smart Speed (Offline AI Dialogue, Montage & Song Skipper)",
    );
    set_mod_str(
        set,
        opaque,
        module,
        VLC_MODULE_HELP,
        c"Uses local Silero VAD v5 + music/montage detection at runtime (zero preloading). Press Ctrl+Shift+S for the VLC-only overlay, Ctrl+Shift+D to toggle ON/OFF.",
    );
    set_mod_str(set, opaque, module, VLC_MODULE_CAPABILITY, c"interface");
    set(opaque, module, VLC_MODULE_SCORE, 0_i32);

    let shortcuts = [MOD_NAME_INTF.as_ptr(), c"smartspeed".as_ptr()];
    set(opaque, module, VLC_MODULE_SHORTCUT, shortcuts.len(), shortcuts.as_ptr());

    set(opaque, module, VLC_MODULE_CB_OPEN, c"open_intf".as_ptr(), open_intf as *const c_void);
    set(opaque, module, VLC_MODULE_CB_CLOSE, c"close_intf".as_ptr(), close_intf as *const c_void);

    let mut cfg: *mut c_void = core::ptr::null_mut();
    set(opaque, core::ptr::null_mut(), VLC_CONFIG_CREATE, CONFIG_CATEGORY, &mut cfg);
    set(opaque, cfg, VLC_CONFIG_VALUE, CAT_INTERFACE);
    cfg = core::ptr::null_mut();
    set(opaque, core::ptr::null_mut(), VLC_CONFIG_CREATE, CONFIG_SUBCATEGORY, &mut cfg);
    set(opaque, cfg, VLC_CONFIG_VALUE, SUBCAT_INTERFACE_CONTROL);

    add_bool_cfg(set, opaque, c"smart-speed-enabled", false, c"Enable adaptive speed", c"Always starts OFF on VLC launch; enable from the overlay (Ctrl+Shift+S) or Ctrl+Shift+D.");
    add_bool_cfg(set, opaque, c"smart-speed-overlay-start", false, c"Show overlay on startup", c"Show the interactive HUD overlay automatically when VLC is focused (otherwise press Ctrl+Shift+S).");
    add_float_cfg(set, opaque, c"smart-speed-dialogue", 1.0, 0.75, 2.0, c"Default dialogue speed", c"Exact 1.0x by default; boost in Custom overlay mode if desired.");
    add_float_cfg(set, opaque, c"smart-speed-fast", 2.5, 1.25, 4.0, c"Default non-dialogue speed", c"Fallback speed during non-dialogue scenes (up to 4.0x).");
    add_float_cfg(set, opaque, c"smart-speed-sensitivity", 0.5, 0.1, 1.0, c"Default speech sensitivity", c"Higher catches quieter dialogue; lower ignores background singing (0.1 to 1.0).");
    add_int_cfg(set, opaque, c"smart-speed-hold-ms", 1400, 600, 3500, c"Default pause hold time (ms)", c"Wait this long after speech ends before speeding up.");
    add_bool_cfg(set, opaque, c"smart-speed-osd", false, c"Also show built-in VLC text OSD", c"Disabled by default in favor of the interactive VLC-only overlay (Ctrl+Shift+S).");
    let label_ptrs: [*const c_char; 4] = [
        OSD_POS_LABELS[0].0,
        OSD_POS_LABELS[1].0,
        OSD_POS_LABELS[2].0,
        OSD_POS_LABELS[3].0,
    ];
    add_int_list_cfg(
        set,
        opaque,
        c"smart-speed-osd-pos",
        (SUBPICTURE_ALIGN_TOP | SUBPICTURE_ALIGN_RIGHT) as i64,
        &OSD_POS_VALUES,
        &label_ptrs,
        c"Built-in OSD position",
        c"Corner of the video when built-in VLC text OSD is enabled.",
    );

    // --- Module 2: Real-time audio VAD + music pass-through filter (`smart_speed_vad`) ---
    let mut af_module: *mut c_void = core::ptr::null_mut();
    if set(opaque, core::ptr::null_mut(), VLC_MODULE_CREATE, &mut af_module) != 0 {
        return -1;
    }
    set_mod_str(set, opaque, af_module, VLC_MODULE_NAME, MOD_NAME_AFILTER);
    set_mod_str(set, opaque, af_module, VLC_MODULE_SHORTNAME, c"Smart Speed VAD");
    set_mod_str(set, opaque, af_module, VLC_MODULE_DESCRIPTION, c"Smart Speed live offline AI dialogue & song detector");
    set_mod_str(set, opaque, af_module, VLC_MODULE_CAPABILITY, c"audio filter");
    set(opaque, af_module, VLC_MODULE_SCORE, 0_i32);

    let af_shortcuts = [MOD_NAME_AFILTER.as_ptr()];
    set(opaque, af_module, VLC_MODULE_SHORTCUT, af_shortcuts.len(), af_shortcuts.as_ptr());
    set(opaque, af_module, VLC_MODULE_CB_OPEN, c"open_audio_filter".as_ptr(), open_audio_filter as *const c_void);
    set(opaque, af_module, VLC_MODULE_CB_CLOSE, c"close_audio_filter".as_ptr(), close_audio_filter as *const c_void);

    let mut af_cfg: *mut c_void = core::ptr::null_mut();
    set(opaque, core::ptr::null_mut(), VLC_CONFIG_CREATE, CONFIG_CATEGORY, &mut af_cfg);
    set(opaque, af_cfg, VLC_CONFIG_VALUE, CAT_AUDIO);
    af_cfg = core::ptr::null_mut();
    set(opaque, core::ptr::null_mut(), VLC_CONFIG_CREATE, CONFIG_SUBCATEGORY, &mut af_cfg);
    set(opaque, af_cfg, VLC_CONFIG_VALUE, SUBCAT_AUDIO_AFILTER);

    0
}

// ============================================================================
// Audio Filter Module (`smart_speed_vad`) — Silero VAD v5 + MusicAnalyzer
// ============================================================================

enum VadMsg {
    Chunk([f32; SILERO_WINDOW]),
    Reset,
}

struct SendObj(*mut vlc_object_t);
unsafe impl Send for SendObj {}

struct AudioFilterSys {
    format: u32,
    channels: usize,
    center_index: Option<usize>,
    resampler: Resampler16k,
    tx: Option<SyncSender<VadMsg>>,
    worker: Option<JoinHandle<()>>,
}

fn vad_worker_loop(rx: mpsc::Receiver<VadMsg>, log_obj: SendObj) {
    let mut neural: Option<SileroVad> = locate_model_path().and_then(|p| match SileroVad::load(&p) {
        Ok(v) => {
            unsafe {
                log_msg(
                    log_obj.0,
                    VLC_MSG_INFO,
                    MOD_NAME_AFILTER,
                    &format!("Silero VAD v5 loaded offline (ONNX Runtime {})", v.ort_version),
                );
            }
            Some(v)
        }
        Err(e) => {
            unsafe {
                log_msg(
                    log_obj.0,
                    VLC_MSG_WARN,
                    MOD_NAME_AFILTER,
                    &format!("Silero VAD unavailable ({e}); using built-in DSP VAD fallback"),
                );
            }
            None
        }
    });

    shared().set_using_neural_vad(neural.is_some());
    let mut dsp_fallback = if neural.is_none() {
        Some(SpeechVad::new(16_000))
    } else {
        None
    };
    let mut music = MusicAnalyzer::new();

    while let Ok(msg) = rx.recv() {
        match msg {
            VadMsg::Reset => {
                if let Some(ref mut v) = neural {
                    v.reset();
                }
                if let Some(ref mut d) = dsp_fallback {
                    d.reset();
                }
                music.reset();
            }
            VadMsg::Chunk(chunk) => {
                let sens = shared().sensitivity();
                if let Some(ref mut v) = neural {
                    if let Ok((is_speech, prob)) = v.classify_chunk(&chunk, sens) {
                        let song_score = music.push_chunk(&chunk, prob);
                        shared().publish_vad(is_speech, prob, song_score, -20.0);
                        continue;
                    }
                }
                if dsp_fallback.is_none() {
                    dsp_fallback = Some(SpeechVad::new(16_000));
                    shared().set_using_neural_vad(false);
                }
                if let Some(ref mut d) = dsp_fallback {
                    if let Some(res) = d.process_f32_interleaved(&chunk, 1, None, sens) {
                        let song_score = music.push_chunk(&chunk, res.score);
                        shared().publish_vad(res.is_speech, res.score, song_score, res.rms_db);
                    }
                }
            }
        }
    }
    shared().set_using_neural_vad(false);
}

unsafe extern "C" fn open_audio_filter(obj: *mut vlc_object_t) -> c_int {
    let filter = &mut *(obj as *mut filter_t);
    let in_audio = *filter.fmt_in.audio();

    match in_audio.i_format {
        VLC_CODEC_FL32 | VLC_CODEC_S16N | VLC_CODEC_S32N => {}
        _ => return VLC_EGENERIC,
    }
    if in_audio.i_rate < 8000 || in_audio.i_channels == 0 {
        return VLC_EGENERIC;
    }

    *filter.fmt_out.audio_mut() = in_audio;
    let channels = in_audio.i_channels as usize;
    let center_index = detect_center_channel_index(in_audio.i_physical_channels, channels);

    let (tx, rx) = mpsc::sync_channel::<VadMsg>(4);
    let log_obj = SendObj(obj);
    let worker = thread::Builder::new()
        .name("smart-speed-vad".into())
        .spawn(move || vad_worker_loop(rx, log_obj))
        .ok();

    let sys = Box::new(AudioFilterSys {
        format: in_audio.i_format,
        channels,
        center_index,
        resampler: Resampler16k::new(in_audio.i_rate),
        tx: worker.as_ref().map(|_| tx),
        worker,
    });
    filter.p_sys = Box::into_raw(sys) as *mut c_void;
    filter.pf_audio_filter = Some(filter_audio_block);
    filter.pf_audio_drain = None;
    filter.pf_flush = Some(flush_audio_filter);

    shared().set_filter_active(true);

    let fourcc = in_audio.i_format.to_le_bytes();
    let fcc_str = core::str::from_utf8(&fourcc).unwrap_or("????");
    log_msg(
        obj,
        VLC_MSG_INFO,
        MOD_NAME_AFILTER,
        &format!(
            "Smart Speed VAD attached: {} Hz, {} ch, fmt={}, center_ch={:?}",
            in_audio.i_rate, channels, fcc_str, center_index
        ),
    );
    VLC_SUCCESS
}

unsafe extern "C" fn close_audio_filter(obj: *mut vlc_object_t) {
    let filter = &mut *(obj as *mut filter_t);
    shared().set_filter_active(false);
    shared().set_using_neural_vad(false);
    if !filter.p_sys.is_null() {
        let mut sys = Box::from_raw(filter.p_sys as *mut AudioFilterSys);
        sys.tx.take();
        if let Some(worker) = sys.worker.take() {
            let _ = worker.join();
        }
        filter.p_sys = core::ptr::null_mut();
    }
    log_msg(obj, VLC_MSG_INFO, MOD_NAME_AFILTER, "Smart Speed VAD detached");
}

unsafe extern "C" fn flush_audio_filter(filter: *mut filter_t) {
    if filter.is_null() {
        return;
    }
    let sys_ptr = (*filter).p_sys as *mut AudioFilterSys;
    if !sys_ptr.is_null() {
        let sys = &mut *sys_ptr;
        sys.resampler.reset();
        if let Some(ref tx) = sys.tx {
            let _ = tx.try_send(VadMsg::Reset);
        }
    }
}

#[inline]
fn downmix_f32(frame: &[f32], center_index: Option<usize>) -> f32 {
    let ch = frame.len();
    match center_index {
        Some(ci) if ci < ch => {
            let c = frame[ci];
            let mut others = 0.0f32;
            for (i, &s) in frame.iter().enumerate() {
                if i != ci {
                    others += s;
                }
            }
            let rest = if ch > 1 { others / (ch - 1) as f32 } else { 0.0 };
            0.78 * c + 0.22 * rest
        }
        _ => frame.iter().sum::<f32>() / ch as f32,
    }
}

unsafe extern "C" fn filter_audio_block(filter: *mut filter_t, block: *mut block_t) -> *mut block_t {
    if filter.is_null() || block.is_null() {
        return block;
    }
    let sys_ptr = (*filter).p_sys as *mut AudioFilterSys;
    if sys_ptr.is_null() {
        return block;
    }
    let sys = &mut *sys_ptr;
    let blk = &*block;
    if blk.p_buffer.is_null() || blk.i_buffer == 0 {
        return block;
    }
    let Some(ref tx) = sys.tx else {
        return block;
    };

    let ch = sys.channels.max(1);
    let ci = sys.center_index;
    let mut emit = |chunk: [f32; SILERO_WINDOW]| {
        let _ = tx.try_send(VadMsg::Chunk(chunk));
    };

    match sys.format {
        VLC_CODEC_FL32 => {
            let count = blk.i_buffer / core::mem::size_of::<f32>();
            let samples = core::slice::from_raw_parts(blk.p_buffer as *const f32, count);
            for frame in samples.chunks_exact(ch) {
                sys.resampler.push_sample(downmix_f32(frame, ci), &mut emit);
            }
        }
        VLC_CODEC_S16N => {
            let count = blk.i_buffer / core::mem::size_of::<i16>();
            let samples = core::slice::from_raw_parts(blk.p_buffer as *const i16, count);
            let scale = 1.0 / 32768.0;
            for frame in samples.chunks_exact(ch) {
                let mono = match ci {
                    Some(idx) if idx < ch => {
                        let c = frame[idx] as f32 * scale;
                        let mut o = 0.0f32;
                        for (i, &s) in frame.iter().enumerate() {
                            if i != idx { o += s as f32 * scale; }
                        }
                        0.78 * c + 0.22 * (if ch > 1 { o / (ch - 1) as f32 } else { 0.0 })
                    }
                    _ => frame.iter().map(|&s| s as f32 * scale).sum::<f32>() / ch as f32,
                };
                sys.resampler.push_sample(mono, &mut emit);
            }
        }
        VLC_CODEC_S32N => {
            let count = blk.i_buffer / core::mem::size_of::<i32>();
            let samples = core::slice::from_raw_parts(blk.p_buffer as *const i32, count);
            let scale = 1.0 / 2_147_483_648.0;
            for frame in samples.chunks_exact(ch) {
                let mono = match ci {
                    Some(idx) if idx < ch => {
                        let c = frame[idx] as f32 * scale;
                        let mut o = 0.0f32;
                        for (i, &s) in frame.iter().enumerate() {
                            if i != idx { o += s as f32 * scale; }
                        }
                        0.78 * c + 0.22 * (if ch > 1 { o / (ch - 1) as f32 } else { 0.0 })
                    }
                    _ => frame.iter().map(|&s| s as f32 * scale).sum::<f32>() / ch as f32,
                };
                sys.resampler.push_sample(mono, &mut emit);
            }
        }
        _ => {}
    }

    block
}

// ============================================================================
// Interface Controller Module (`smart_speed`) + Montage/Song Auto-Skipper
// ============================================================================

struct IntfSys {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    overlay: Option<OverlayHandle>,
}

#[derive(Clone, Copy)]
struct SkipJob {
    kind: SegmentKind,
    start_us: i64,
    last_jump_us: i64,
    probe_until: Instant,
    dialogue_hits: u32,
}

/// VLC native `"key-pressed"` callback on `intf->obj.libvlc`.
/// Fires for EVERY key pressed inside VLC (windowed or fullscreen),
/// NEVER leaks to other apps, and NEVER conflicts with Windows `RegisterHotKey`!
unsafe extern "C" fn on_vlc_key_pressed(
    _obj: *mut vlc_object_t,
    _var: *const c_char,
    _old: vlc_value_t,
    new_val: vlc_value_t,
    _data: *mut c_void,
) -> c_int {
    let key = new_val.i_int;
    let mods = key & (KEY_MODIFIER_CTRL | KEY_MODIFIER_SHIFT | KEY_MODIFIER_ALT);
    let ch = (key & 0x00FF_FFFF) | 0x20; // lowercase ASCII
    let is_ctrl_or_alt_shift =
        mods == (KEY_MODIFIER_CTRL | KEY_MODIFIER_SHIFT) || mods == (KEY_MODIFIER_ALT | KEY_MODIFIER_SHIFT);
    if is_ctrl_or_alt_shift {
        if ch == ('s' as i64) {
            OverlayHandle::toggle_overlay_global();
        } else if ch == ('d' as i64) {
            OverlayHandle::toggle_enabled_global();
        }
    }
    VLC_SUCCESS
}

static INTF_ACTIVE: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn open_intf(obj: *mut vlc_object_t) -> c_int {
    // Hard process-wide singleton guard: never allow duplicate `smart_speed` instances
    // (e.g. if VLC is launched with `--extraintf smart_speed` while `vlcrc` also enables it,
    // or if a nested `libvlc_new` inside the pre-scanner initializes interface plugins).
    if INTF_ACTIVE.swap(true, Ordering::AcqRel) {
        log_msg(
            obj,
            VLC_MSG_INFO,
            MOD_NAME_INTF,
            "Smart Speed already active in this VLC process — skipping duplicate instance",
        );
        return VLC_EGENERIC;
    }

    let Some(a) = api() else {
        INTF_ACTIVE.store(false, Ordering::Release);
        return VLC_EGENERIC;
    };
    let intf = &mut *(obj as *mut intf_thread_t);
    let playlist = intf.obj.parent;
    if playlist.is_null() {
        INTF_ACTIVE.store(false, Ordering::Release);
        return VLC_EGENERIC;
    }

    if SpeedConfig::load_persisted().is_none() {
        let dialogue = var_inherit_float(obj, c"smart-speed-dialogue", 1.0);
        let fast = var_inherit_float(obj, c"smart-speed-fast", 2.5);
        let sens = var_inherit_float(obj, c"smart-speed-sensitivity", 0.5);
        let hold_ms = var_inherit_int(obj, c"smart-speed-hold-ms", 1400).clamp(600, 3500) as u64;
        shared().update_config(
            |c| {
                c.enabled = false;
                c.dialogue_speed = dialogue;
                c.fast_speed = fast;
                c.sensitivity = sens;
                c.hold_after_speech_ms = hold_ms;
                c.skip_title_montage = true;
                c.skip_songs = false;
                c.pace_mode = if (dialogue - 1.0).abs() < 0.01 && (fast - 2.5).abs() < 0.01 {
                    PaceMode::Balanced
                } else {
                    PaceMode::Custom
                };
            },
            false,
        );
    } else {
        // Always start disabled on every VLC launch even if enabled during the previous run.
        shared().update_config(|c| c.enabled = false, false);
    }

    let start_visible = var_inherit_bool(obj, c"smart-speed-overlay-start", false);
    let use_vlc_osd = var_inherit_bool(obj, c"smart-speed-osd", false);
    let osd_align = var_inherit_int(
        obj,
        c"smart-speed-osd-pos",
        (SUBPICTURE_ALIGN_TOP | SUBPICTURE_ALIGN_RIGHT) as i64,
    ) as c_int;

    (a.playlist_enable_audio_filter)(playlist, MOD_NAME_AFILTER.as_ptr(), true);

    // Hook VLC's native key-pressed event on libvlc (100% VLC-scoped, zero hotkey conflicts!)
    let libvlc = intf.obj.libvlc as *mut vlc_object_t;
    if !libvlc.is_null() {
        (a.var_add_callback)(libvlc, c"key-pressed".as_ptr(), on_vlc_key_pressed, core::ptr::null_mut());
    }

    let overlay = OverlayHandle::start(start_visible);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let intf_ptr = SendObj(obj);
    let pl_ptr = SendObj(playlist);

    let worker = thread::Builder::new()
        .name("vlc-smart-speed".into())
        .spawn(move || controller_loop(intf_ptr, pl_ptr, stop_bg, use_vlc_osd, osd_align))
        .ok();

    let Some(worker) = worker else {
        if let Some(mut ov) = overlay {
            ov.shutdown();
        }
        if !libvlc.is_null() {
            (a.var_del_callback)(libvlc, c"key-pressed".as_ptr(), on_vlc_key_pressed, core::ptr::null_mut());
        }
        (a.playlist_enable_audio_filter)(playlist, MOD_NAME_AFILTER.as_ptr(), false);
        INTF_ACTIVE.store(false, Ordering::Release);
        return VLC_EGENERIC;
    };

    intf.p_sys = Box::into_raw(Box::new(IntfSys {
        stop,
        worker: Some(worker),
        overlay,
    })) as *mut c_void;

    log_msg(
        obj,
        VLC_MSG_INFO,
        MOD_NAME_INTF,
        "Smart Speed active (offline AI + background pre-scan + manual override guard). Ctrl+Shift+S: overlay, Ctrl+Shift+D: ON/OFF.",
    );
    VLC_SUCCESS
}

unsafe extern "C" fn close_intf(obj: *mut vlc_object_t) {
    let intf = &mut *(obj as *mut intf_thread_t);
    let playlist = intf.obj.parent;
    let libvlc = intf.obj.libvlc as *mut vlc_object_t;
    if let (Some(a), false) = (api(), libvlc.is_null()) {
        (a.var_del_callback)(libvlc, c"key-pressed".as_ptr(), on_vlc_key_pressed, core::ptr::null_mut());
    }
    // Restore rate & disable audio filter FIRST so VLC immediately detaches and joins
    // `smart-speed-vad` before we finish shutting down controller/overlay threads.
    if let (Some(a), false) = (api(), playlist.is_null()) {
        let input = (a.playlist_current_input)(playlist);
        if !input.is_null() {
            let _ = var_set_float(input, c"rate", 1.0);
            (a.vlc_object_release)(input);
        }
        (a.playlist_enable_audio_filter)(playlist, MOD_NAME_AFILTER.as_ptr(), false);
    }
    shared().update_config(|c| c.enabled = false, false);
    if !intf.p_sys.is_null() {
        let mut sys = Box::from_raw(intf.p_sys as *mut IntfSys);
        sys.stop.store(true, Ordering::Release);
        if let Some(worker) = sys.worker.take() {
            let _ = worker.join();
        }
        wait_for_reaper();
        if let Some(mut ov) = sys.overlay.take() {
            ov.shutdown();
        }
        intf.p_sys = core::ptr::null_mut();
    }
    log_msg(obj, VLC_MSG_INFO, MOD_NAME_INTF, "Smart Speed stopped & ready to unload");
    INTF_ACTIVE.store(false, Ordering::Release);
}

fn controller_loop(
    intf_ptr: SendObj,
    pl_ptr: SendObj,
    stop: Arc<AtomicBool>,
    use_vlc_osd: bool,
    osd_align: c_int,
) {
    let intf_obj = intf_ptr.0;
    let playlist = pl_ptr.0;
    let Some(a) = api() else {
        return;
    };

    let tick = Duration::from_millis(100);
    let mut cfg = shared().get_config();
    let mut last_cfg_gen = shared().config_gen();
    let mut prev_enabled = cfg.enabled;

    let mut speed_ctrl = SpeedController::new(1.0);
    let mut eta_est = EtaEstimator::new();
    let mut store = SegmentStore::new();
    let mut prescan: Option<PrescanHandle> = None;
    let mut sub_track: Option<SubtitleTrack> = None;
    let mut sub_map: Option<TimelineMap> = None;
    let mut mkv_sub_info: Option<MkvSubTrackInfo> = None;
    let mut mkv_sub_job: Option<MkvSubJob> = None;
    let mut mkv_sub_failed = false;
    let mut subs_is_embedded = false;
    let mut subs_movie_key = String::new();
    let mut subs_agree: u64 = 0;
    let mut subs_compared: u64 = 0;
    let mut cpu_mon = CpuHeadroom::new();
    let mut cpu_cap: f32 = 4.0;
    let mut last_cpu_poll = Instant::now();

    // Live segment detection accumulators
    let mut montage_accum_us: i64 = 0;
    let mut montage_start_us: i64 = -1;
    let mut song_accum_us: i64 = 0;
    let mut song_start_us: i64 = -1;
    let mut skip_job: Option<SkipJob> = None;
    let mut active_segment: Option<SegmentKind> = None;
    let mut skip_notice: Option<(String, Instant)> = None;

    let mut last_tick = Instant::now();
    let mut last_osd = Instant::now() - Duration::from_secs(10);
    let mut last_mode = SpeedMode::Dialogue;
    let mut last_sent_rate: f32 = 1.0;
    let mut manual_override = false;
    let mut last_length_us: i64 = 0;
    let mut last_time_us: i64 = -1;
    let mut was_playing = false;
    let mut cached_pace_bins: Vec<u8> = Vec::new();
    let mut cached_total_smart_s: f64 = 0.0;
    let mut cached_total_saved_s: f64 = 0.0;
    let mut cached_rem_smart_s: f64 = 0.0;
    let mut last_bins_slots: usize = 0;
    let mut last_bins_complete = false;
    let mut last_bins_cfg_gen: u64 = 0;
    let mut last_bins_rebuild = Instant::now() - Duration::from_secs(10);
    let mut last_applied_sens: f32 = cfg.sensitivity;
    let mut feedback_until: Option<Instant> = None;
    let mut feedback_notice: Option<(String, Instant)> = None;
    let mut rate_mismatch_ticks: u32 = 0;
    let mut last_transition_at = Instant::now() - Duration::from_secs(10);

    while !stop.load(Ordering::Acquire) {
        thread::sleep(tick);
        if stop.load(Ordering::Acquire) {
            break;
        }

        let now = Instant::now();
        let dt = now.duration_since(last_tick).min(Duration::from_millis(500));
        last_tick = now;

        let cur_gen = shared().config_gen();
        if cur_gen != last_cfg_gen {
            cfg = shared().get_config();
            last_cfg_gen = cur_gen;
        }

        if now.duration_since(last_cpu_poll) >= Duration::from_secs(1) {
            cpu_cap = cpu_mon.sample_cap();
            last_cpu_poll = now;
        }

        if let Some((_, expires)) = skip_notice {
            if now >= expires {
                skip_notice = None;
            }
        }
        if let Some(exp) = feedback_until {
            if now >= exp {
                feedback_until = None;
            }
        }
        if let Some((_, exp)) = feedback_notice {
            if now >= exp {
                feedback_notice = None;
            }
        }
        if let Some(reason) = shared().take_feedback() {
            let mut applied_msg = String::new();
            let mut should_save_cfg = true;
            if matches!(reason, FeedbackReason::Good | FeedbackReason::BadMontage | FeedbackReason::BadSongSkip) {
                should_save_cfg = false;
                applied_msg = apply_feedback(&mut cfg, reason);
            }
            if should_save_cfg {
                let updated = shared().update_config(
                    |c| {
                        applied_msg = apply_feedback(c, reason);
                    },
                    true,
                );
                cfg = updated;
                last_cfg_gen = shared().config_gen();
            }
            // Immediately clear & suppress bad Montage/Song segments so they stop auto-skipping!
            if matches!(reason, FeedbackReason::BadMontage | FeedbackReason::BadSongSkip) && last_time_us >= 0 {
                let bad_kind = if reason == FeedbackReason::BadMontage {
                    SegmentKind::TitleMontage
                } else {
                    SegmentKind::Song
                };
                if let Some((rs, re)) = store.remove_near(last_time_us, bad_kind) {
                    store.suppress(rs, re, bad_kind);
                    store.save_if_dirty();
                } else {
                    store.suppress(last_time_us.saturating_sub(15_000_000), last_time_us + 25_000_000, bad_kind);
                    store.save_if_dirty();
                }
                if skip_job.map(|j| j.kind) == Some(bad_kind) {
                    skip_job = None;
                }
                last_bins_cfg_gen = 0;
            }
            let mkey = if !subs_movie_key.is_empty() {
                subs_movie_key.as_str()
            } else {
                prescan.as_ref().map(|p| p.movie_key.as_str()).unwrap_or("live")
            };
            let cur_s = last_time_us.max(0) as f64 / 1_000_000.0;
            let snap_now = shared().vad_snapshot();
            record_feedback_event(reason, mkey, cur_s, last_sent_rate, snap_now.speech_score, &applied_msg);
            let ts_label = {
                let s = cur_s.round() as u64;
                if s >= 3600 {
                    format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
                } else {
                    format!("{}:{:02}", s / 60, s % 60)
                }
            };
            feedback_until = None;
            feedback_notice = Some((format!("@{} · {}", ts_label, applied_msg), now + Duration::from_secs(5)));
        }

        let snap = shared().vad_snapshot();
        let input = unsafe { (a.playlist_current_input)(playlist) };
        if input.is_null() {
            if was_playing {
                if let Some(mut ps) = prescan.take() {
                    ps.cancel_async();
                }
                if let Some(mut j) = mkv_sub_job.take() {
                    j.cancel();
                }
                sub_track = None;
                sub_map = None;
                mkv_sub_info = None;
                mkv_sub_failed = false;
                subs_is_embedded = false;
                subs_movie_key.clear();
                subs_agree = 0;
                subs_compared = 0;
                store.reset();
                eta_est.reset();
                speed_ctrl.reset_to(1.0);
                skip_job = None;
                active_segment = None;
                manual_override = false;
                cached_pace_bins.clear();
                last_bins_slots = 0;
                last_bins_complete = false;
                montage_accum_us = 0;
                song_accum_us = 0;
                last_sent_rate = 1.0;
                last_length_us = 0;
                last_time_us = -1;
                was_playing = false;
            }
            shared().set_telemetry(LiveTelemetry {
                mode: if cfg.enabled { SpeedMode::Dialogue } else { SpeedMode::Off },
                current_rate: 1.0,
                filter_active: snap.filter_active,
                playing: false,
                speech_detected: snap.speech_detected,
                speech_score: snap.speech_score,
                song_score: snap.song_score,
                time_us: 0,
                length_us: 0,
                scan_progress: 0.0,
                scan_complete: false,
                scan_paused: false,
                active_segment: None,
                manual_override: false,
                manual_dialogue_alert: false,
                skip_notice: skip_notice.as_ref().map(|(s, _)| s.clone()),
                segments: Vec::new(),
                pace_bins: Vec::new(),
                total_movie_smart_s: 0.0,
                total_movie_saved_s: 0.0,
                feedback_prompt: false,
                feedback_notice: feedback_notice.as_ref().map(|(s, _)| s.clone()),
                subs_available: false,
                subs_loading: false,
                subs_is_embedded: false,
                subs_match_pct: None,
                eta: None,
                now_hms: local_now_hms(),
                ..shared().get_telemetry()
            });
            prev_enabled = cfg.enabled;
            continue;
        }

        // Handle user click-to-seek / click-to-skip from the Timeline Highlight Strip.
        if let Some(req_us) = shared().take_seek_request_us() {
            unsafe { input_set_time_us(input, req_us) };
            skip_job = None;
            montage_accum_us = 0;
            song_accum_us = 0;
            last_time_us = req_us;
            last_transition_at = now;
            rate_mismatch_ticks = 0;
        }

        // Handle explicit user-triggered Scan / Pause / Resume / Rescan button from the overlay.
        match shared().take_scan_action() {
            1 => {
                // If an active scan is currently PAUSED, resume it right where it left off!
                let resumed = if let Some(ref ps) = prescan {
                    if ps.is_running() && ps.is_paused() {
                        ps.set_paused(false);
                        let mut t = shared().get_telemetry();
                        t.scan_paused = false;
                        shared().set_telemetry(t);
                        unsafe {
                            log_msg(intf_obj, VLC_MSG_INFO, MOD_NAME_INTF, "Movie scan resumed from paused position");
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                if !resumed {
                    if let (Some(uri), Some(len)) = (unsafe { input_get_uri(input) }, unsafe { input_get_length_us(input) }) {
                        // Non-blocking cancel so UI/controller NEVER hangs waiting for old libvlc teardown!
                        if let Some(mut ps) = prescan.take() {
                            ps.cancel_async();
                        }
                        // Clear old progress bar, cached heat map, segments, and totals IMMEDIATELY
                        store.reset();
                        sub_map = None;
                        cached_pace_bins.clear();
                        cached_total_smart_s = 0.0;
                        cached_total_saved_s = 0.0;
                        cached_rem_smart_s = 0.0;
                        last_bins_slots = 0;
                        last_bins_complete = false;
                        last_bins_cfg_gen = 0;
                        let mkey = movie_hash(&uri, len);
                        if let Some(app) = std::env::var_os("APPDATA") {
                            let old_map = std::path::PathBuf::from(app).join("vlc").join("smart_speed_segments").join(format!("{mkey}.map"));
                            let _ = std::fs::remove_file(old_map);
                        }
                        // Publish cleared telemetry right away so the bar blanks & button flips to Pause 1%
                        let mut cleared = shared().get_telemetry();
                        cleared.scan_progress = 0.006;
                        cleared.scan_complete = false;
                        cleared.scan_paused = false;
                        cleared.segments.clear();
                        cleared.pace_bins.clear();
                        cleared.total_movie_smart_s = 0.0;
                        cleared.total_movie_saved_s = 0.0;
                        shared().set_telemetry(cleared);

                        prescan = PrescanHandle::start_fresh(uri, len, cfg.sensitivity);
                        if prescan.is_some() {
                            unsafe {
                                log_msg(intf_obj, VLC_MSG_INFO, MOD_NAME_INTF, "Fresh Rescan started by user (offline, low priority)");
                            }
                        }
                    }
                }
            }
            2 => {
                // Pause active scan in-place (keeps libvlc decoder & Silero LSTM state intact for seamless Resume!)
                if let Some(ref ps) = prescan {
                    if ps.is_running() {
                        ps.set_paused(true);
                        let mut t = shared().get_telemetry();
                        t.scan_paused = true;
                        shared().set_telemetry(t);
                        unsafe {
                            log_msg(intf_obj, VLC_MSG_INFO, MOD_NAME_INTF, "Movie scan paused in place");
                        }
                    }
                }
            }
            _ => {}
        }

        let state = unsafe { input_get_state(input) };
        let time_us = unsafe { input_get_time_us(input) };
        let length_us = unsafe { input_get_length_us(input) };
        let actual_rate = unsafe { var_get_float(input, c"rate") }.unwrap_or(last_sent_rate);

        if state == PLAYING_S {
            if !was_playing {
                speed_ctrl.reset_to(actual_rate);
                last_sent_rate = actual_rate;
                was_playing = true;
            }

            if let (Some(t), Some(len)) = (time_us, length_us) {
                if len != last_length_us {
                    let uri = unsafe { input_get_uri(input) }.unwrap_or_else(|| format!("len_{len}"));
                    if let Some(mut ps) = prescan.take() {
                        ps.cancel_async();
                    }
                    cached_pace_bins.clear();
                    last_bins_slots = 0;
                    last_bins_complete = false;
                    // Pre-processing is opt-in ONLY: load a previously cached map if present,
                    // never start background scanning automatically unless user clicks "Scan Movie".
                    prescan = PrescanHandle::load_cached_only(&uri, len);
                    if prescan.is_some() {
                        unsafe {
                            log_msg(intf_obj, VLC_MSG_INFO, MOD_NAME_INTF, "Loaded cached movie timeline map");
                        }
                    }
                    // Auto-discover sidecar SRT/VTT first, else fast header-only MKV embedded track probe (< 1 ms)
                    if let Some(mut j) = mkv_sub_job.take() {
                        j.cancel();
                    }
                    mkv_sub_info = None;
                    mkv_sub_failed = false;
                    subs_is_embedded = false;
                    subs_movie_key = movie_hash(&uri, len);
                    sub_track = discover_subtitle_for_uri(&uri).and_then(|p| parse_subtitle_file(&p).ok());
                    if sub_track.is_none() {
                        if let Some(movie_path) = uri_to_path(&uri) {
                            if let Some(info) = probe_mkv_subtitle_track(&movie_path) {
                                subs_is_embedded = true;
                                unsafe {
                                    log_msg(
                                        intf_obj,
                                        VLC_MSG_INFO,
                                        MOD_NAME_INTF,
                                        &format!(
                                            "Embedded MKV subtitle detected: track #{} {} [{}]",
                                            info.track_num,
                                            info.codec,
                                            info.display_label()
                                        ),
                                    );
                                }
                                if let Some(cached) = load_cached_subs(&subs_movie_key, &info) {
                                    unsafe {
                                        log_msg(
                                            intf_obj,
                                            VLC_MSG_INFO,
                                            MOD_NAME_INTF,
                                            &format!(
                                                "Loaded cached embedded subtitles ({} dialogue, {} music cues)",
                                                cached.dialogue_count, cached.music_count
                                            ),
                                        );
                                    }
                                    sub_track = Some(cached);
                                }
                                mkv_sub_info = Some(info);
                            } else if let Some(mp4_tr) = extract_mp4_subtitles(&movie_path) {
                                subs_is_embedded = true;
                                unsafe {
                                    log_msg(
                                        intf_obj,
                                        VLC_MSG_INFO,
                                        MOD_NAME_INTF,
                                        &format!(
                                            "Embedded MP4 subtitle extracted ({} dialogue, {} music cues)",
                                            mp4_tr.dialogue_count, mp4_tr.music_count
                                        ),
                                    );
                                }
                                sub_track = Some(mp4_tr);
                            }
                        }
                    }
                    sub_map = None;
                    subs_agree = 0;
                    subs_compared = 0;
                    if let Some(ref st) = sub_track {
                        if !subs_is_embedded {
                            unsafe {
                                log_msg(
                                    intf_obj,
                                    VLC_MSG_INFO,
                                    MOD_NAME_INTF,
                                    &format!(
                                        "Subtitle found: {} ({} dialogue, {} music cues)",
                                        st.path.file_name().unwrap_or_default().to_string_lossy(),
                                        st.dialogue_count,
                                        st.music_count
                                    ),
                                );
                            }
                        }
                        if cfg.use_synced_subs {
                            let mut built = st.to_timeline_map(subs_movie_key.clone(), len);
                            if let Some(ref ps) = prescan {
                                if let Ok(mut pm) = ps.map.lock() {
                                    st.merge_into_map(&mut pm);
                                    built = pm.clone();
                                }
                            }
                            sub_map = Some(built);
                        }
                    } else if cfg.use_synced_subs {
                        if let Some(ref info) = mkv_sub_info {
                            mkv_sub_job = MkvSubJob::start(info.clone(), subs_movie_key.clone());
                        }
                    }
                    store.load_for_movie(&uri, len);
                    last_transition_at = now;
                    rate_mismatch_ticks = 0;
                    eta_est.reset();
                    skip_job = None;
                    montage_accum_us = 0;
                    song_accum_us = 0;
                    montage_start_us = -1;
                    song_start_us = -1;
                    last_length_us = len;
                    last_time_us = t;
                } else {
                    let delta_us = if last_time_us >= 0 { t - last_time_us } else { 0 };
                    if delta_us > 0 && delta_us < 5_000_000 && snap.filter_active {
                        eta_est.observe(delta_us as f64 / 1_000_000.0, snap.speech_detected);
                    }

                    let covered_by_prescan = prescan
                        .as_ref()
                        .and_then(|p| p.map.lock().ok().map(|m| m.covers(t)))
                        .unwrap_or(false);

                    // --- Smart Title Montage & Song detection + auto-skip ---
                    active_segment = None;
                    if covered_by_prescan {
                        // Handled cleanly by predictive look-ahead + instant one-shot jump below!
                        skip_job = None;
                        montage_accum_us = 0;
                        song_accum_us = 0;
                    } else if let Some(mut job) = skip_job {
                        let skip_enabled = match job.kind {
                            SegmentKind::TitleMontage => cfg.skip_title_montage,
                            SegmentKind::Song => cfg.skip_songs,
                        };
                        let max_cap = match job.kind {
                            SegmentKind::TitleMontage => MAX_MONTAGE_SKIP_US,
                            SegmentKind::Song => MAX_SONG_SKIP_US,
                        };
                        if !skip_enabled || t + 4_000_000 < job.last_jump_us {
                            // User toggled skip OFF or manually sought backward
                            skip_job = None;
                        } else {
                            active_segment = Some(job.kind);
                            if now >= job.probe_until {
                                let dialogue_resumed = match job.kind {
                                    SegmentKind::TitleMontage => snap.speech_detected && snap.song_score < 0.55,
                                    SegmentKind::Song => snap.speech_detected && snap.song_score < 0.45,
                                };
                                if dialogue_resumed {
                                    job.dialogue_hits += 1;
                                } else {
                                    job.dialogue_hits = 0;
                                }

                                if job.dialogue_hits >= 3 || (t - job.start_us) >= max_cap || t + 12_000_000 >= len {
                                    let land_us = if job.dialogue_hits >= 3 {
                                        (t - 2_000_000).max(job.start_us)
                                    } else {
                                        t
                                    };
                                    store.record(job.start_us, land_us, job.kind, true);
                                    store.save_if_dirty();
                                    if job.dialogue_hits >= 3 && land_us < t {
                                        unsafe { input_set_time_us(input, land_us) };
                                    }
                                    let skipped_s = (land_us - job.start_us).max(0) as f64 / 1_000_000.0;
                                    skip_notice = Some((
                                        format!("Skipped {} ({})", job.kind.label(), format_duration(skipped_s)),
                                        now + Duration::from_secs(4),
                                    ));
                                    speed_ctrl.reset_to(cfg.dialogue_speed);
                                    let _ = unsafe { var_set_float(input, c"rate", cfg.dialogue_speed) };
                                    last_sent_rate = cfg.dialogue_speed;
                                    skip_job = None;
                                    active_segment = None;
                                } else {
                                    let next_us = (t + 10_000_000).min(len.saturating_sub(5_000_000));
                                    store.record(job.start_us, next_us, job.kind, false);
                                    unsafe { input_set_time_us(input, next_us) };
                                    job.last_jump_us = next_us;
                                    job.probe_until = now + Duration::from_millis(1200);
                                    skip_notice = Some((
                                        format!("Skipping {}... ({})", job.kind.label(), format_duration((next_us - job.start_us) as f64 / 1e6)),
                                        now + Duration::from_secs(2),
                                    ));
                                    skip_job = Some(job);
                                }
                            } else {
                                skip_job = Some(job);
                            }
                        }
                    } else if snap.filter_active && delta_us > 0 && delta_us < 5_000_000 {
                        // 1) Check if we entered a previously remembered segment!
                        if cfg.skip_title_montage {
                            if let Some(seg) = store.find_known_at(t, SegmentKind::TitleMontage) {
                                unsafe { input_set_time_us(input, seg.end_us) };
                                skip_notice = Some((
                                    format!("Skipped {} ({})", seg.kind.label(), format_duration((seg.end_us - t) as f64 / 1e6)),
                                    now + Duration::from_secs(4),
                                ));
                                last_time_us = seg.end_us;
                                unsafe { (a.vlc_object_release)(input) };
                                continue;
                            }
                        }
                        if cfg.skip_songs {
                            if let Some(seg) = store.find_known_at(t, SegmentKind::Song) {
                                unsafe { input_set_time_us(input, seg.end_us) };
                                skip_notice = Some((
                                    format!("Skipped {} ({})", seg.kind.label(), format_duration((seg.end_us - t) as f64 / 1e6)),
                                    now + Duration::from_secs(4),
                                ));
                                last_time_us = seg.end_us;
                                unsafe { (a.vlc_object_release)(input) };
                                continue;
                            }
                        }

                        // 2) Live Indian-movie Title Montage detection (opening 0:00 – 5:30)
                        if t < TITLE_MONTAGE_WINDOW_US && !snap.speech_detected {
                            if montage_start_us < 0 {
                                montage_start_us = t;
                            }
                            montage_accum_us += delta_us;
                            if montage_accum_us >= 10_000_000 {
                                active_segment = Some(SegmentKind::TitleMontage);
                                store.record(montage_start_us, t, SegmentKind::TitleMontage, false);
                                if cfg.skip_title_montage && t + 15_000_000 < len {
                                    let next_us = (t + 10_000_000).min(len.saturating_sub(5_000_000));
                                    unsafe { input_set_time_us(input, next_us) };
                                    skip_job = Some(SkipJob {
                                        kind: SegmentKind::TitleMontage,
                                        start_us: montage_start_us,
                                        last_jump_us: next_us,
                                        probe_until: now + Duration::from_millis(1200),
                                        dialogue_hits: 0,
                                    });
                                    montage_accum_us = 0;
                                    montage_start_us = -1;
                                }
                            }
                        } else if snap.speech_detected {
                            if montage_accum_us >= 10_000_000 && montage_start_us >= 0 {
                                store.record(montage_start_us, t, SegmentKind::TitleMontage, true);
                                store.save_if_dirty();
                            }
                            montage_accum_us = 0;
                            montage_start_us = -1;
                        }

                        // 3) Live Song detection (always highlights on time bar; skips only when Skip Songs is ON!)
                        if snap.song_score >= 0.58 {
                            if song_start_us < 0 {
                                song_start_us = t;
                            }
                            song_accum_us += delta_us;
                            if song_accum_us >= 12_000_000 {
                                active_segment = Some(SegmentKind::Song);
                                store.record(song_start_us, t, SegmentKind::Song, false);
                                if cfg.skip_songs && t + 15_000_000 < len && skip_job.is_none() {
                                    let next_us = (t + 10_000_000).min(len.saturating_sub(5_000_000));
                                    unsafe { input_set_time_us(input, next_us) };
                                    skip_job = Some(SkipJob {
                                        kind: SegmentKind::Song,
                                        start_us: song_start_us,
                                        last_jump_us: next_us,
                                        probe_until: now + Duration::from_millis(1200),
                                        dialogue_hits: 0,
                                    });
                                    song_accum_us = 0;
                                    song_start_us = -1;
                                }
                            }
                        } else if snap.song_score < 0.35 {
                            if song_accum_us >= 12_000_000 && song_start_us >= 0 {
                                store.record(song_start_us, t, SegmentKind::Song, true);
                                store.save_if_dirty();
                            }
                            song_accum_us = 0;
                            song_start_us = -1;
                        }
                    }
                    last_time_us = t;
                }
            }

            // Poll background embedded MKV subtitle extractor if running
            if let Some(ref mut job) = mkv_sub_job {
                if let Some(res) = job.try_take() {
                    mkv_sub_job = None;
                    match res {
                        Ok((tr, ms)) => {
                            unsafe {
                                log_msg(
                                    intf_obj,
                                    VLC_MSG_INFO,
                                    MOD_NAME_INTF,
                                    &format!(
                                        "Extracted embedded MKV subtitles in {}ms ({} dialogue, {} music cues)",
                                        ms, tr.dialogue_count, tr.music_count
                                    ),
                                );
                            }
                            sub_track = Some(tr);
                            last_bins_cfg_gen = 0;
                        }
                        Err(e) => {
                            mkv_sub_failed = true;
                            unsafe {
                                log_msg(
                                    intf_obj,
                                    VLC_MSG_WARN,
                                    MOD_NAME_INTF,
                                    &format!("Embedded MKV subtitle extraction failed: {e}"),
                                );
                            }
                        }
                    }
                }
            }

            // If user toggled "Subs Synced" ON/OFF mid-movie, extract/build or clear the fused subtitle map!
            let is_rescanning = prescan.as_ref().map(|p| p.is_running()).unwrap_or(false);
            if cfg.use_synced_subs && sub_map.is_none() && !is_rescanning {
                if let (Some(ref st), Some(len)) = (&sub_track, length_us) {
                    let mut built = st.to_timeline_map(format!("sub_{len}"), len);
                    if let Some(ref ps) = prescan {
                        if let Ok(pm) = ps.map.lock() {
                            let mut merged = pm.clone();
                            st.merge_into_map(&mut merged);
                            built = merged;
                        }
                    }
                    sub_map = Some(built);
                    last_bins_cfg_gen = 0; // force heat map + TOTAL TIME refresh
                } else if mkv_sub_job.is_none() && !mkv_sub_failed {
                    if let Some(ref info) = mkv_sub_info {
                        mkv_sub_job = MkvSubJob::start(info.clone(), subs_movie_key.clone());
                    }
                }
            } else if !cfg.use_synced_subs && sub_map.is_some() {
                sub_map = None;
                last_bins_cfg_gen = 0;
            }

            // Instant zero-rescan sensitivity reclassification when SSM2 raw probabilities are loaded!
            if (cfg.sensitivity - last_applied_sens).abs() >= 0.01 {
                if let Some(ref ps) = prescan {
                    if let Ok(mut m) = ps.map.lock() {
                        if m.apply_sensitivity(cfg.sensitivity) {
                            last_bins_cfg_gen = 0;
                        }
                    }
                }
                last_applied_sens = cfg.sensitivity;
            }

            // While a fresh audio Rescan is actively running, show its live progress instead of overriding with sub_map!
            let scan_active = prescan.as_ref().map(|p| p.is_running()).unwrap_or(false);
            let scan_paused_now = prescan.as_ref().map(|p| p.is_running() && p.is_paused()).unwrap_or(false);
            let (scan_progress, scan_complete, scan_segments, pre_speech, pre_gap, _pre_ratio) = if let (Some(ref sm), false) = (&sub_map, scan_active) {
                let t_now = time_us.unwrap_or(0);
                let p_sp = sm.lookahead_speech(t_now, 700, 1800);
                let p_gap = sm.non_dialogue_gap(t_now);
                let p_rt = sm.remaining_speech_ratio(t_now);
                if sm.scanned_slots != last_bins_slots || sm.complete != last_bins_complete || cur_gen != last_bins_cfg_gen || now.duration_since(last_bins_rebuild) >= Duration::from_millis(1000) {
                    let (bins, total_s, saved_s, rem_s) = sm.build_heatmap_and_total_at(&cfg, t_now);
                    cached_pace_bins = bins;
                    cached_total_smart_s = total_s;
                    cached_total_saved_s = saved_s;
                    cached_rem_smart_s = rem_s;
                    last_bins_slots = sm.scanned_slots;
                    last_bins_complete = sm.complete;
                    last_bins_cfg_gen = cur_gen;
                    last_bins_rebuild = now;
                }
                (1.0, true, sm.segments.clone(), p_sp, p_gap, p_rt)
            } else if let Some(ref ps) = prescan {
                if let Ok(m) = ps.map.lock() {
                    let t_now = time_us.unwrap_or(0);
                    let p_sp = m.lookahead_speech(t_now, 950, 1800);
                    let p_gap = m.non_dialogue_gap(t_now);
                    let p_rt = m.remaining_speech_ratio(t_now);
                    // Rebuild full heat map immediately on completion or config change,
                    // and at most once per 1.5s while actively scanning or playing (keeps UI 100% responsive!).
                    let need_rebuild = m.complete != last_bins_complete
                        || cur_gen != last_bins_cfg_gen
                        || now.duration_since(last_bins_rebuild) >= Duration::from_millis(1000);
                    if need_rebuild {
                        let (bins, total_s, saved_s, rem_s) = m.build_heatmap_and_total_at(&cfg, t_now);
                        cached_pace_bins = bins;
                        cached_total_smart_s = total_s;
                        cached_total_saved_s = saved_s;
                        cached_rem_smart_s = rem_s;
                        last_bins_slots = m.scanned_slots;
                        last_bins_complete = m.complete;
                        last_bins_cfg_gen = cur_gen;
                        last_bins_rebuild = now;
                    }
                    let prog = if !m.complete && scan_active { m.progress().max(0.006) } else { m.progress() };
                    (prog, m.complete, m.segments.clone(), p_sp, p_gap, p_rt)
                } else {
                    (0.0, false, Vec::new(), None, None, None)
                }
            } else {
                (0.0, false, Vec::new(), None, None, None)
            };

            // Live comparison: compare live Silero VAD against EXACT timestamp (no 600ms skew!)
            // while still applying 600ms pre-roll for playback slowing.
            let sub_override_speech: Option<bool> = if cfg.use_synced_subs {
                if let (Some(ref st), Some(t)) = (&sub_track, time_us) {
                    let sub_now_dialogue = matches!(st.cue_at(t, 0), Some(CueKind::Dialogue));
                    let sub_preroll_dialogue = matches!(st.cue_at(t, 600), Some(CueKind::Dialogue));
                    if snap.filter_active {
                        subs_compared += 1;
                        if sub_now_dialogue == snap.speech_detected {
                            subs_agree += 1;
                        }
                    }
                    Some(sub_preroll_dialogue)
                } else {
                    None
                }
            } else {
                None
            };
            let subs_match_pct = (subs_compared >= 10).then(|| ((subs_agree * 100) / subs_compared) as u8);

            // Instant one-shot skip using pre-scanned segments (respecting persisted user suppressions!)
            if let Some(t) = time_us {
                let mut jumped = None;
                for seg in &scan_segments {
                    if !seg.finalized || t < seg.start_us || t + 2_500_000 >= seg.end_us {
                        continue;
                    }
                    if store.is_suppressed(t, seg.kind) {
                        continue;
                    }
                    let enabled = match seg.kind {
                        SegmentKind::TitleMontage => cfg.skip_title_montage,
                        SegmentKind::Song => cfg.skip_songs,
                    };
                    if enabled {
                        jumped = Some(*seg);
                        break;
                    }
                }
                if let Some(seg) = jumped {
                    let land = (seg.end_us - 1_500_000).max(seg.start_us);
                    unsafe { input_set_time_us(input, land) };
                    skip_job = None;
                    skip_notice = Some((
                        format!("Skipped {} ({})", seg.kind.label(), format_duration((land - t).max(0) as f64 / 1e6)),
                        now + Duration::from_secs(4),
                    ));
                    if !manual_override {
                        speed_ctrl.reset_to(cfg.dialogue_speed);
                        let _ = unsafe { var_set_float(input, c"rate", cfg.dialogue_speed) };
                        last_sent_rate = cfg.dialogue_speed;
                    }
                    last_time_us = land;
                }
            }

            // Resume auto-control ONLY when the user explicitly selects a Pace Mode / ON / slider in overlay.
            if shared().take_resume_auto() {
                manual_override = false;
                if cfg.enabled {
                    feedback_until = None;
                }
                speed_ctrl.reset_to(actual_rate);
                last_sent_rate = actual_rate;
            }

            // Safe additive fusion: if EITHER synced subtitle OR Silero VAD (map or live)
            // detects dialogue, keep playback rock-solid at dialogue_speed (1.00x)!
            // Subtitles never erase real spoken dialogue when cues are short, missing, or offset.
            let live_speech = snap.filter_active && snap.speech_detected;
            let effective_speech =
                matches!(sub_override_speech, Some(true)) || pre_speech == Some(true) || live_speech;
            let have_vad = sub_override_speech.is_some() || pre_speech.is_some() || snap.filter_active;

            // Respect manual speed overrides (=, [, ], -, +) strictly:
            // once the user overrides speed, Smart Speed NEVER changes speed again until resumed from overlay!
            let mut display_rate = actual_rate;
            if skip_job.is_none() {
                if !cfg.enabled {
                    if prev_enabled {
                        // Prompt compact feedback whenever user disables Smart Speed so it can self-improve!
                        feedback_until = Some(now + Duration::from_secs(14));
                    }
                    if prev_enabled && !manual_override && (actual_rate - 1.0).abs() >= 0.04 {
                        if unsafe { var_set_float(input, c"rate", 1.0) } {
                            display_rate = 1.0;
                        }
                    }
                    speed_ctrl.reset_to(display_rate);
                    last_sent_rate = display_rate;
                } else if (actual_rate - last_sent_rate).abs() >= 0.04 {
                    // Guard against benign internal VLC rate resets right after seek/skip/movie-open:
                    // require >= 3 consecutive ticks (~300ms) outside the 1.5s transition grace window.
                    if now.duration_since(last_transition_at) >= Duration::from_millis(1500) {
                        rate_mismatch_ticks += 1;
                        if rate_mismatch_ticks >= 3 {
                            manual_override = true;
                            feedback_until = Some(now + Duration::from_secs(14));
                            last_sent_rate = actual_rate;
                            speed_ctrl.reset_to(actual_rate);
                            rate_mismatch_ticks = 0;
                            unsafe {
                                log_msg(
                                    intf_obj,
                                    VLC_MSG_INFO,
                                    MOD_NAME_INTF,
                                    &format!("Manual speed override detected ({:.2}x) — auto-speed paused until resumed from overlay", actual_rate),
                                );
                            }
                        }
                    } else {
                        last_sent_rate = actual_rate;
                        speed_ctrl.reset_to(actual_rate);
                        rate_mismatch_ticks = 0;
                    }
                } else if !manual_override {
                    rate_mismatch_ticks = 0;
                    // Ironclad dialogue safety guard: if live Silero VAD OR synced subtitle hears
                    // speech right now, NEVER allow a predicted map gap to speed past 1.00x!
                    let safe_curve_gap = if live_speech || sub_override_speech == Some(true) {
                        None
                    } else {
                        pre_gap
                    };
                    let maybe_new_rate = if let Some(gap) = safe_curve_gap {
                        // Duration-aware smooth bell curve (up to 4.0x on 20s+ gaps, CPU-throttled)
                        speed_ctrl.update_with_gap(dt, gap, &cfg, cpu_cap)
                    } else if have_vad {
                        // Live dialogue safety & unscanned tail: stepped controller capped by CPU headroom
                        let mut eff_cfg = cfg;
                        eff_cfg.fast_speed = eff_cfg.fast_speed.min(cpu_cap);
                        speed_ctrl.update(dt, effective_speech, &eff_cfg)
                    } else {
                        None
                    };
                    if let Some(new_rate) = maybe_new_rate {
                        if (new_rate - actual_rate).abs() >= 0.04 {
                            if unsafe { var_set_float(input, c"rate", new_rate) } {
                                last_sent_rate = new_rate;
                                display_rate = new_rate;
                                unsafe {
                                    log_msg(
                                        intf_obj,
                                        VLC_MSG_DBG,
                                        MOD_NAME_INTF,
                                        &format!(
                                            "rate -> {:.2}x ({}{}{})",
                                            new_rate,
                                            speed_ctrl.mode().label(),
                                            if pre_gap.is_some() { ", curve" } else { "" },
                                            if cpu_cap < 3.9 { " cpu-cap" } else { "" }
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            prev_enabled = cfg.enabled;

            // Show subtle alert when user manually overrides to fast speed while dialogue is playing
            let manual_dialogue_alert = manual_override && have_vad && effective_speech && display_rate >= 1.45;

            // Merge pre-scanned segments with live-detected segments for the timeline highlight strip
            let mut merged_segments: Vec<MediaSegment> = if !scan_segments.is_empty() {
                scan_segments
            } else {
                store.segments().to_vec()
            };
            for s in store.segments() {
                if !merged_segments.iter().any(|x| x.kind == s.kind && (x.start_us - s.start_us).abs() < 10_000_000) {
                    merged_segments.push(*s);
                }
            }
            merged_segments.sort_by_key(|s| s.start_us);

            // Single unified ETA directly from the exact simulated remaining playback time!
            let eta = match (time_us, length_us) {
                (Some(t), Some(len)) if len > 0 && t <= len => {
                    let rem_s = (len - t) as f64 / 1_000_000.0;
                    if cached_rem_smart_s > 0.5 && scan_progress >= 0.15 {
                        let smart = if cfg.enabled { cached_rem_smart_s } else { rem_s };
                        let eff = (rem_s / smart.max(0.25)).clamp(0.25, 8.0);
                        Some(EtaEstimate {
                            remaining_media_s: rem_s,
                            eta_smart_s: smart,
                            saved_s: (rem_s - smart).max(0.0),
                            effective_speed: eff,
                            speech_ratio: 0.0,
                        })
                    } else {
                        eta_est.estimate(t, len, &cfg)
                    }
                }
                _ => None,
            };
            let mode = if cfg.enabled { speed_ctrl.mode() } else { SpeedMode::Off };
            let now_hms = local_now_hms();

            shared().set_telemetry(LiveTelemetry {
                mode,
                current_rate: display_rate,
                filter_active: have_vad,
                playing: true,
                speech_detected: effective_speech,
                speech_score: if pre_speech == Some(true) { snap.speech_score.max(0.75) } else { snap.speech_score },
                song_score: snap.song_score,
                time_us: time_us.unwrap_or(0),
                length_us: length_us.unwrap_or(0),
                scan_progress,
                scan_complete,
                scan_paused: scan_paused_now,
                active_segment,
                manual_override,
                manual_dialogue_alert,
                skip_notice: skip_notice.as_ref().map(|(s, _)| s.clone()),
                segments: merged_segments,
                pace_bins: cached_pace_bins.clone(),
                total_movie_smart_s: cached_total_smart_s,
                total_movie_saved_s: cached_total_saved_s,
                feedback_prompt: feedback_until.is_some(),
                feedback_notice: feedback_notice.as_ref().map(|(s, _)| s.clone()),
                subs_available: sub_track.is_some() || mkv_sub_info.is_some(),
                subs_loading: mkv_sub_job.is_some(),
                subs_is_embedded,
                subs_match_pct,
                eta,
                now_hms,
                ..shared().get_telemetry()
            });

            if use_vlc_osd && (mode != last_mode || now.duration_since(last_osd) >= Duration::from_secs(1)) {
                let text = format_osd(mode, display_rate, eta, now_hms, have_vad);
                unsafe { input_osd_text(input, osd_align, 1_500_000, &text) };
                last_osd = now;
            }
            last_mode = mode;
        } else if state == PAUSE_S {
            was_playing = false;
            prev_enabled = cfg.enabled;
            // Ensure cached `.map` and segments load even when the movie is opened paused!
            if let Some(len) = length_us {
                if len > 0 && len != last_length_us {
                    let uri = unsafe { input_get_uri(input) }.unwrap_or_else(|| format!("len_{len}"));
                    if let Some(mut ps) = prescan.take() {
                        ps.cancel_async();
                    }
                    cached_pace_bins.clear();
                    last_bins_slots = 0;
                    last_bins_complete = false;
                    last_bins_cfg_gen = 0;
                    prescan = PrescanHandle::load_cached_only(&uri, len);
                    store.load_for_movie(&uri, len);
                    last_length_us = len;
                    if let Some(t) = time_us {
                        last_time_us = t;
                    }
                }
            }
            // While paused, keep sensitivity reclassification & unified ETA in sync!
            if (cfg.sensitivity - last_applied_sens).abs() >= 0.01 {
                if let Some(ref ps) = prescan {
                    if let Ok(mut m) = ps.map.lock() {
                        if m.apply_sensitivity(cfg.sensitivity) {
                            last_bins_cfg_gen = 0;
                        }
                    }
                }
                last_applied_sens = cfg.sensitivity;
            }
            let scan_active = prescan.as_ref().map(|p| p.is_running()).unwrap_or(false);
            let scan_paused_now = prescan.as_ref().map(|p| p.is_running() && p.is_paused()).unwrap_or(false);
            let (scan_progress, scan_complete, scan_segments) = if let (Some(ref sm), false) = (&sub_map, scan_active) {
                let t_now = time_us.unwrap_or(0);
                if sm.scanned_slots != last_bins_slots || sm.complete != last_bins_complete || cur_gen != last_bins_cfg_gen {
                    let (bins, total_s, saved_s, rem_s) = sm.build_heatmap_and_total_at(&cfg, t_now);
                    cached_pace_bins = bins;
                    cached_total_smart_s = total_s;
                    cached_total_saved_s = saved_s;
                    cached_rem_smart_s = rem_s;
                    last_bins_slots = sm.scanned_slots;
                    last_bins_complete = sm.complete;
                    last_bins_cfg_gen = cur_gen;
                }
                (1.0, true, sm.segments.clone())
            } else if let Some(ref ps) = prescan {
                if let Ok(m) = ps.map.lock() {
                    let t_now = time_us.unwrap_or(0);
                    let need_rebuild = m.complete != last_bins_complete
                        || cur_gen != last_bins_cfg_gen
                        || (scan_active && now.duration_since(last_bins_rebuild) >= Duration::from_millis(1000))
                        || (!scan_active && m.scanned_slots != last_bins_slots);
                    if need_rebuild {
                        let (bins, total_s, saved_s, rem_s) = m.build_heatmap_and_total_at(&cfg, t_now);
                        cached_pace_bins = bins;
                        cached_total_smart_s = total_s;
                        cached_total_saved_s = saved_s;
                        cached_rem_smart_s = rem_s;
                        last_bins_slots = m.scanned_slots;
                        last_bins_complete = m.complete;
                        last_bins_cfg_gen = cur_gen;
                        last_bins_rebuild = now;
                    }
                    let prog = if !m.complete && scan_active { m.progress().max(0.006) } else { m.progress() };
                    (prog, m.complete, m.segments.clone())
                } else {
                    (0.0, false, Vec::new())
                }
            } else {
                (0.0, false, Vec::new())
            };
            let eta = match (time_us, length_us) {
                (Some(t), Some(len)) if len > 0 && t <= len => {
                    let rem_s = (len - t) as f64 / 1_000_000.0;
                    if cached_rem_smart_s > 0.5 && scan_progress >= 0.15 {
                        let smart = if cfg.enabled { cached_rem_smart_s } else { rem_s };
                        let eff = (rem_s / smart.max(0.25)).clamp(0.25, 8.0);
                        Some(EtaEstimate {
                            remaining_media_s: rem_s,
                            eta_smart_s: smart,
                            saved_s: (rem_s - smart).max(0.0),
                            effective_speed: eff,
                            speech_ratio: 0.0,
                        })
                    } else {
                        eta_est.estimate(t, len, &cfg)
                    }
                }
                _ => None,
            };
            shared().set_telemetry(LiveTelemetry {
                mode: if cfg.enabled { speed_ctrl.mode() } else { SpeedMode::Off },
                current_rate: actual_rate,
                filter_active: snap.filter_active,
                playing: false,
                speech_detected: false,
                speech_score: 0.0,
                song_score: 0.0,
                time_us: time_us.unwrap_or(0),
                length_us: length_us.unwrap_or(0),
                scan_progress,
                scan_complete,
                scan_paused: scan_paused_now && !scan_complete,
                active_segment: None,
                manual_override,
                manual_dialogue_alert: false,
                skip_notice: skip_notice.as_ref().map(|(s, _)| s.clone()),
                segments: if !scan_segments.is_empty() { scan_segments } else { store.segments().to_vec() },
                pace_bins: cached_pace_bins.clone(),
                total_movie_smart_s: cached_total_smart_s,
                total_movie_saved_s: cached_total_saved_s,
                feedback_prompt: feedback_until.is_some(),
                feedback_notice: feedback_notice.as_ref().map(|(s, _)| s.clone()),
                subs_available: sub_track.is_some() || mkv_sub_info.is_some(),
                subs_loading: mkv_sub_job.is_some(),
                subs_is_embedded,
                subs_match_pct: (subs_compared >= 10).then(|| ((subs_agree * 100) / subs_compared) as u8),
                eta,
                now_hms: local_now_hms(),
                ..shared().get_telemetry()
            });
        }

        unsafe { (a.vlc_object_release)(input) };
    }
    if let Some(mut j) = mkv_sub_job.take() {
        j.cancel();
    }
    if let Some(mut ps) = prescan.take() {
        ps.cancel_async();
    }
    store.save_if_dirty();
}
