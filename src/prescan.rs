//! Low-priority, 100% local & offline **background movie pre-scanner** (`libvlc` + `smem`).
//!
//! Runs silently in the background while you immediately start watching:
//! - Decodes **audio only** (`:no-video`, `:no-spu`, `no-time-sync`) straight in
//!   memory via VLC's built-in `smem` module — **zero disk writes, zero ffmpeg,
//!   ~50×–100× real-time speed!**
//! - Runs **Silero VAD v5** + **MusicAnalyzer** over the 16 kHz mono stream at
//!   `THREAD_PRIORITY_BELOW_NORMAL` so playback never drops a frame.
//! - Builds a compact **100 ms resolution `TimelineMap`** (~72 KB for a 2-hour movie!)
//!   cached locally in `%APPDATA%\vlc\smart_speed_segments\<hash>.map` so reopens
//!   load instantaneously in < 2 ms!
//! - Unlocks:
//!     * **Predictive look-ahead** (slows down `0.8 s` *before* dialogue starts!)
//!     * **Zero-bounce instant skipping** of Title Montages & Songs
//!     * **Pre-highlighted VLC timeline strip** (Amber = Montage, Magenta = Song)
//!     * **Exact remaining ETA** from the actual future speech fraction!

#![allow(non_snake_case, dead_code)]

use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::controller::{bell_curve_target_rate, PaceMode, SpeedConfig};
use crate::segments::{MediaSegment, MusicAnalyzer, SegmentKind, TITLE_MONTAGE_WINDOW_US};
use crate::silero::{locate_model_path, SileroVad, SILERO_WINDOW};
use crate::vad::SpeechVad;

// --- Compact 100 ms-per-slot timeline classification map (~72 KB for 2 hours!) ---
pub const SLOT_US: i64 = 100_000; // 100 ms per slot
pub const CLS_NON_SPEECH: u8 = 0;
pub const CLS_DIALOGUE: u8 = 1;
pub const CLS_MONTAGE: u8 = 2;
pub const CLS_SONG: u8 = 3;

/// Number of compressed visual heat-map bins rendered on the VLC timeline bar.
pub const PACE_BINS: usize = 320;
/// Encoded `bin` values:
/// - `15..=80`  => exact speed (`value / 20.0`, e.g. `20 = 1.00x`, `80 = 4.00x`)
/// - `254`      => Title Montage (amber)
/// - `255`      => Song (magenta)
pub const BIN_MONTAGE: u8 = 254;
pub const BIN_SONG: u8 = 255;

#[derive(Clone, Debug)]
pub struct TimelineMap {
    pub movie_key: String,
    pub length_us: i64,
    /// One byte per 100 ms (`CLS_NON_SPEECH`, `CLS_DIALOGUE`, `CLS_MONTAGE`, `CLS_SONG`).
    pub slots: Vec<u8>,
    /// Raw quantized Silero speech probability (`0..=255`) per 100 ms slot (`SSM2`),
    /// so changing the Speech Sensitivity slider reclassifies the whole movie instantly!
    pub speech_probs: Vec<u8>,
    pub scanned_slots: usize,
    pub complete: bool,
    pub segments: Vec<MediaSegment>,
}

impl TimelineMap {
    pub fn empty() -> Self {
        Self {
            movie_key: String::new(),
            length_us: 0,
            slots: Vec::new(),
            speech_probs: Vec::new(),
            scanned_slots: 0,
            complete: false,
            segments: Vec::new(),
        }
    }

    pub fn new_for(movie_key: String, length_us: i64) -> Self {
        let total = ((length_us.max(0) + SLOT_US - 1) / SLOT_US) as usize;
        Self {
            movie_key,
            length_us,
            slots: vec![CLS_NON_SPEECH; total],
            speech_probs: vec![0u8; total],
            scanned_slots: 0,
            complete: false,
            segments: Vec::new(),
        }
    }

    /// Instantly reclassifies all non-song slots using saved raw Silero probabilities
    /// (`SSM2`) when the user adjusts the Speech Sensitivity slider (zero rescan!).
    pub fn apply_sensitivity(&mut self, sensitivity: f32) -> bool {
        if self.speech_probs.len() != self.slots.len() || self.speech_probs.iter().all(|&p| p == 0) {
            return false;
        }
        // Higher sensitivity -> lower threshold (catches quieter speech); matches silero.rs curve.
        let thresh_p = (0.78 - 0.56 * sensitivity.clamp(0.1, 1.0)).clamp(0.18, 0.72);
        let thresh_u8 = (thresh_p * 255.0).round() as u8;
        let end = self.scanned_slots.min(self.slots.len());
        for i in 0..end {
            if self.slots[i] == CLS_SONG {
                continue;
            }
            self.slots[i] = if self.speech_probs[i] >= thresh_u8 {
                CLS_DIALOGUE
            } else {
                CLS_NON_SPEECH
            };
        }
        self.rebuild_segments();
        true
    }

    pub fn progress(&self) -> f32 {
        if self.complete {
            1.0
        } else if self.slots.is_empty() {
            0.0
        } else {
            (self.scanned_slots as f32 / self.slots.len() as f32).clamp(0.0, 1.0)
        }
    }

    /// Returns true if `time_us` has already been scanned.
    pub fn covers(&self, time_us: i64) -> bool {
        if time_us < 0 || self.slots.is_empty() {
            return false;
        }
        let idx = (time_us / SLOT_US) as usize;
        idx < self.scanned_slots && idx < self.slots.len()
    }

    /// Predictive look-ahead dialogue check:
    /// - Returns `Some(true)` if dialogue is active now OR arrives within `pre_roll_ms`
    ///   (so VLC finishes decelerating to `1.00x` *before* the first syllable!).
    /// - Returns `Some(false)` if the next `clear_ahead_ms` are completely non-dialogue.
    /// - Returns `None` if this timestamp hasn't been scanned yet.
    pub fn lookahead_speech(&self, time_us: i64, pre_roll_ms: i64, clear_ahead_ms: i64) -> Option<bool> {
        if !self.covers(time_us) {
            return None;
        }
        let cur = (time_us / SLOT_US) as usize;
        let pre_slots = ((pre_roll_ms.max(0) * 1000) / SLOT_US) as usize;
        let pre_end = (cur + pre_slots).min(self.scanned_slots).min(self.slots.len());
        if self.slots[cur..pre_end].iter().any(|&c| c == CLS_DIALOGUE) {
            return Some(true);
        }
        // Only green-light speeding up if at least `clear_ahead_ms` ahead is scanned & speech-free
        let clear_slots = ((clear_ahead_ms.max(0) * 1000) / SLOT_US) as usize;
        let clear_end = (cur + clear_slots).min(self.slots.len());
        if clear_end <= self.scanned_slots {
            let any_soon = self.slots[cur..clear_end].iter().any(|&c| c == CLS_DIALOGUE);
            return Some(any_soon);
        }
        Some(false)
    }

    /// Describes the non-dialogue stretch surrounding `time_us` for smooth
    /// duration-aware bell-curve pacing (up to 4.0x on long gaps, gliding back
    /// to 1.00x before the next dialogue line arrives).
    pub fn non_dialogue_gap(&self, time_us: i64) -> Option<(f32, f32, f32)> {
        if !self.covers(time_us) {
            return None;
        }
        let cur = (time_us / SLOT_US) as usize;
        if self.slots[cur] == CLS_DIALOGUE {
            return Some((0.0, 0.0, 0.0));
        }

        // Walk backward to last dialogue slot (or start of file)
        let mut start = cur;
        while start > 0 && self.slots[start - 1] != CLS_DIALOGUE {
            start -= 1;
        }
        // Walk forward to next dialogue slot (or end of scanned region)
        let limit = self.scanned_slots.min(self.slots.len());
        let mut end = cur;
        while end < limit && self.slots[end] != CLS_DIALOGUE {
            end += 1;
        }

        let elapsed_s = (cur - start) as f32 * 0.1;
        let remaining_s = (end - cur) as f32 * 0.1;
        let total_s = (end - start) as f32 * 0.1;
        Some((elapsed_s, remaining_s, total_s))
    }

    /// Computes the **single unified simulation** for both the thermal heat map and exact ETA:
    /// returns `(pace_bins, total_play_s, total_saved_s, remaining_smart_s_from_time_us)`.
    pub fn build_heatmap_and_total_at(&self, cfg: &SpeedConfig, time_us: i64) -> (Vec<u8>, f64, f64, f64) {
        let mut bins = vec![20u8; PACE_BINS]; // 20 => 1.00x
        let total = self.slots.len();
        let scanned = self.scanned_slots.min(total);
        if total == 0 || scanned == 0 {
            return (bins, 0.0, 0.0, 0.0);
        }

        let vd = cfg.dialogue_speed.clamp(0.75, 2.0);
        let vf = cfg.fast_speed.clamp(vd, 4.0);
        let turbo = cfg.pace_mode == PaceMode::Turbo;
        let cur_slot = ((time_us.max(0) / SLOT_US) as usize).min(total);

        let mut slot_rate = vec![vd; scanned];
        let mut total_play_s = 0.0f64;
        let mut rem_play_s = 0.0f64;
        let mut i = 0usize;
        while i < scanned {
            match self.slots[i] {
                CLS_MONTAGE => {
                    let dt = if cfg.skip_title_montage { 0.0 } else { 0.1 / (vf as f64) };
                    total_play_s += dt;
                    if i >= cur_slot { rem_play_s += dt; }
                    slot_rate[i] = vf;
                    i += 1;
                }
                CLS_SONG => {
                    let dt = if cfg.skip_songs { 0.0 } else { 0.1 / (vf as f64) };
                    total_play_s += dt;
                    if i >= cur_slot { rem_play_s += dt; }
                    slot_rate[i] = vf;
                    i += 1;
                }
                CLS_DIALOGUE => {
                    let dt = 0.1 / (vd as f64);
                    slot_rate[i] = vd;
                    total_play_s += dt;
                    if i >= cur_slot { rem_play_s += dt; }
                    i += 1;
                }
                _ => {
                    let s = i;
                    while i < scanned && self.slots[i] == CLS_NON_SPEECH {
                        i += 1;
                    }
                    let total_s = (i - s) as f32 * 0.1;
                    for k in s..i {
                        let elapsed_s = (k - s) as f32 * 0.1;
                        let remaining_s = (i - k) as f32 * 0.1;
                        let r = bell_curve_target_rate(elapsed_s, remaining_s, total_s, vd, vf, turbo);
                        let dt = 0.1 / (r.max(0.25) as f64);
                        slot_rate[k] = r;
                        total_play_s += dt;
                        if k >= cur_slot { rem_play_s += dt; }
                    }
                }
            }
        }

        // Extrapolate unscanned tail cleanly if still scanning
        if scanned < total {
            let avg_ratio = (total_play_s / (scanned as f64 * 0.1)).clamp(0.25, 1.35);
            let tail_s = (total - scanned) as f64 * 0.1;
            total_play_s += tail_s * avg_ratio;
            if total > cur_slot {
                rem_play_s += ((total - scanned.max(cur_slot)) as f64 * 0.1) * avg_ratio;
            }
        }
        let media_total_s = total as f64 * 0.1;
        let saved_s = (media_total_s - total_play_s).max(0.0);

        for b in 0..PACE_BINS {
            let s = (b * total) / PACE_BINS;
            if s >= scanned {
                break;
            }
            let e = (((b + 1) * total) / PACE_BINS).min(scanned).max(s + 1);
            let span = e - s;
            let mut montage_cnt = 0usize;
            let mut song_cnt = 0usize;
            let mut sum_rate = 0.0f32;
            let mut max_rate = vd;
            for k in s..e {
                match self.slots[k] {
                    CLS_MONTAGE => montage_cnt += 1,
                    CLS_SONG => song_cnt += 1,
                    _ => {
                        let r = slot_rate[k];
                        sum_rate += r;
                        if r > max_rate {
                            max_rate = r;
                        }
                    }
                }
            }
            bins[b] = if montage_cnt * 2 >= span {
                BIN_MONTAGE
            } else if song_cnt * 2 >= span {
                BIN_SONG
            } else {
                let non_seg = (span - montage_cnt - song_cnt).max(1) as f32;
                let avg = sum_rate / non_seg;
                let visual = 0.55 * avg + 0.45 * max_rate;
                (visual * 20.0).round().clamp(15.0, 80.0) as u8
            };
        }
        (bins, total_play_s, saved_s, rem_play_s)
    }

    pub fn build_heatmap_and_total(&self, cfg: &SpeedConfig) -> (Vec<u8>, f64, f64) {
        let (b, t, s, _) = self.build_heatmap_and_total_at(cfg, 0);
        (b, t, s)
    }

    /// Computes exact remaining `(speech_s, non_speech_s)` over scanned slots after `time_us`.
    pub fn remaining_speech_ratio(&self, time_us: i64) -> Option<(f64, f64)> {
        if self.scanned_slots < 300 || time_us < 0 {
            return None;
        }
        let start = ((time_us / SLOT_US) as usize).min(self.scanned_slots);
        let end = self.scanned_slots.min(self.slots.len());
        if end <= start + 100 {
            return None;
        }
        let mut speech = 0usize;
        for &c in &self.slots[start..end] {
            if c == CLS_DIALOGUE {
                speech += 1;
            }
        }
        let total = (end - start) as f64;
        let coverage = total / ((self.slots.len() - start).max(1) as f64);
        Some((speech as f64 / total, coverage))
    }

    pub fn find_segment_at(&self, time_us: i64, kind: SegmentKind) -> Option<MediaSegment> {
        self.segments.iter().copied().find(|s| {
            s.kind == kind && s.finalized && time_us >= s.start_us && time_us + 2_500_000 < s.end_us
        })
    }

    fn map_path(key: &str) -> Option<PathBuf> {
        std::env::var_os("APPDATA")
            .map(|d| PathBuf::from(d).join("vlc").join("smart_speed_segments").join(format!("{key}.map")))
    }

    pub fn load_cached(key: &str, length_us: i64) -> Option<Self> {
        let path = Self::map_path(key)?;
        let bytes = fs::read(path).ok()?;
        if bytes.len() < 16 {
            return None;
        }
        let magic = &bytes[0..4];
        if magic != b"SSM1" && magic != b"SSM2" {
            return None;
        }
        let saved_len = i64::from_le_bytes(bytes[4..12].try_into().ok()?);
        let count = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
        if (saved_len - length_us).abs() > 3_000_000 || bytes.len() < 16 + count || count == 0 {
            return None;
        }
        let slots = bytes[16..16 + count].to_vec();
        let speech_probs = if magic == b"SSM2" && bytes.len() >= 16 + count * 2 {
            bytes[16 + count..16 + count * 2].to_vec()
        } else {
            vec![0u8; count]
        };
        let mut map = Self {
            movie_key: key.to_string(),
            length_us,
            scanned_slots: count,
            complete: true,
            segments: Vec::new(),
            slots,
            speech_probs,
        };
        map.rebuild_segments();
        Some(map)
    }

    pub fn save_cached(&self) {
        if !self.complete || self.movie_key.is_empty() || self.slots.is_empty() {
            return;
        }
        let Some(path) = Self::map_path(&self.movie_key) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let has_probs = self.speech_probs.len() == self.slots.len() && self.speech_probs.iter().any(|&p| p > 0);
        let mut buf = Vec::with_capacity(16 + self.slots.len() * if has_probs { 2 } else { 1 });
        buf.extend_from_slice(if has_probs { b"SSM2" } else { b"SSM1" });
        buf.extend_from_slice(&self.length_us.to_le_bytes());
        buf.extend_from_slice(&(self.slots.len() as u32).to_le_bytes());
        buf.extend_from_slice(&self.slots);
        if has_probs {
            buf.extend_from_slice(&self.speech_probs);
        }
        // Atomic temp write + rename so an interrupted/cancelled scan never leaves a corrupt `.map`
        let tmp = path.with_extension("map.tmp");
        if fs::write(&tmp, buf).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }

    /// Extracts clean `TitleMontage` & `Song` segments from the scanned slot flags.
    pub fn rebuild_segments(&mut self) {
        self.segments.clear();
        let end = self.scanned_slots.min(self.slots.len());
        if end < 100 {
            return;
        }

        // First clear any stale CLS_MONTAGE marks so re-running on cached maps always
        // applies the latest montage boundary rule cleanly.
        for s in &mut self.slots[..end] {
            if *s == CLS_MONTAGE {
                *s = CLS_NON_SPEECH;
            }
        }

        // 1. Indian-movie Title Montage detection inside opening 0:00 – 5:30.
        //    Uses a 12-second rolling dialogue-density window (instead of requiring 5s
        //    of unbroken speech with zero breaths): once >= 35% of a 12s window is
        //    dialogue, the movie has genuinely started — stop right at the FIRST
        //    dialogue slot of that window!
        let win_end = ((TITLE_MONTAGE_WINDOW_US / SLOT_US) as usize).min(end);
        let density_win = 120usize; // 12.0s rolling window
        let density_thresh = 42usize; // 35% dialogue (4.2s speech within 12s)

        let mut i = 0usize;
        while i + 180 < win_end {
            // Skip past brief opening dialogue/voiceover stings (< 18s non-dialogue)
            if self.slots[i] == CLS_DIALOGUE {
                i += 1;
                continue;
            }
            let start = i;
            let mut non_d = 0usize;
            let mut montage_end = win_end;
            let mut j = i;
            while j < win_end {
                if self.slots[j] != CLS_DIALOGUE {
                    non_d += 1;
                }
                // Check rolling 12s window starting at `j`
                if j >= start + 150 && j + density_win <= end {
                    let mut d_cnt = 0usize;
                    let mut first_d: Option<usize> = None;
                    for k in j..(j + density_win) {
                        if self.slots[k] == CLS_DIALOGUE {
                            if first_d.is_none() {
                                first_d = Some(k);
                            }
                            d_cnt += 1;
                        }
                    }
                    if d_cnt >= density_thresh {
                        montage_end = first_d.unwrap_or(j);
                        break;
                    }
                }
                j += 1;
            }
            // Also cap montage end cleanly if there's an unbroken >= 180s stretch
            montage_end = montage_end.min(start + 1800).min(win_end);
            let span = montage_end.saturating_sub(start);
            if span >= 180 && non_d * 100 / span.max(1) >= 75 {
                for s in &mut self.slots[start..montage_end] {
                    if *s != CLS_DIALOGUE && *s != CLS_SONG {
                        *s = CLS_MONTAGE;
                    }
                }
                self.segments.push(MediaSegment {
                    start_us: start as i64 * SLOT_US,
                    end_us: montage_end as i64 * SLOT_US,
                    kind: SegmentKind::TitleMontage,
                    finalized: self.complete || montage_end + density_win < end,
                });
                break;
            }
            i = montage_end.max(i + 10);
        }

        // 2. Song segments (contiguous runs of CLS_SONG >= 25s, bridging <= 10s dips)
        let mut j = 0usize;
        while j < end {
            if self.slots[j] == CLS_SONG {
                let start = j;
                let mut last_song = j;
                let mut gap = 0usize;
                while j < end {
                    if self.slots[j] == CLS_SONG {
                        last_song = j;
                        gap = 0;
                    } else {
                        gap += 1;
                        if gap > 100 {
                            // > 10s without song energy closes the song segment
                            break;
                        }
                    }
                    j += 1;
                }
                let len_slots = last_song.saturating_sub(start) + 1;
                if len_slots >= 250 {
                    // Mark interior gaps as song too so time-bar highlight is solid
                    for s in &mut self.slots[start..=last_song] {
                        if *s != CLS_MONTAGE {
                            *s = CLS_SONG;
                        }
                    }
                    self.segments.push(MediaSegment {
                        start_us: start as i64 * SLOT_US,
                        end_us: (last_song + 1) as i64 * SLOT_US,
                        kind: SegmentKind::Song,
                        finalized: self.complete || gap > 100,
                    });
                }
            } else {
                j += 1;
            }
        }
        self.segments.sort_by_key(|s| s.start_us);
    }
}

// --- Win32 FFI for background priority & libvlc.dll dynamic loading ---
const THREAD_PRIORITY_LOWEST: i32 = -2;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(lp_name: *const c_char) -> *mut c_void;
    fn GetProcAddress(h_mod: *mut c_void, lp_name: *const c_char) -> *mut c_void;
    fn GetCurrentThread() -> *mut c_void;
    fn SetThreadPriority(h_thread: *mut c_void, n_priority: i32) -> i32;
}

struct LibVlcApi {
    vlc_new: unsafe extern "C" fn(c_int, *const *const c_char) -> *mut c_void,
    vlc_release: unsafe extern "C" fn(*mut c_void),
    media_new_location: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    media_add_option: unsafe extern "C" fn(*mut c_void, *const c_char),
    media_release: unsafe extern "C" fn(*mut c_void),
    mp_new_from_media: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    mp_release: unsafe extern "C" fn(*mut c_void),
    mp_play: unsafe extern "C" fn(*mut c_void) -> c_int,
    mp_set_pause: unsafe extern "C" fn(*mut c_void, c_int),
    mp_stop: unsafe extern "C" fn(*mut c_void),
    mp_get_state: unsafe extern "C" fn(*mut c_void) -> c_int,
}

unsafe fn load_libvlc() -> Option<LibVlcApi> {
    let h = GetModuleHandleA(c"libvlc.dll".as_ptr());
    if h.is_null() {
        return None;
    }
    macro_rules! sym {
        ($name:expr) => {{
            let p = GetProcAddress(h, $name.as_ptr());
            if p.is_null() { return None; }
            core::mem::transmute(p)
        }};
    }
    Some(LibVlcApi {
        vlc_new: sym!(c"libvlc_new"),
        vlc_release: sym!(c"libvlc_release"),
        media_new_location: sym!(c"libvlc_media_new_location"),
        media_add_option: sym!(c"libvlc_media_add_option"),
        media_release: sym!(c"libvlc_media_release"),
        mp_new_from_media: sym!(c"libvlc_media_player_new_from_media"),
        mp_release: sym!(c"libvlc_media_player_release"),
        mp_play: sym!(c"libvlc_media_player_play"),
        mp_set_pause: sym!(c"libvlc_media_player_set_pause"),
        mp_stop: sym!(c"libvlc_media_player_stop"),
        mp_get_state: sym!(c"libvlc_media_player_get_state"),
    })
}

// --- `smem` audio callback context ---
struct ScanCtx {
    stop: Arc<AtomicBool>,
    in_callback: Arc<std::sync::atomic::AtomicUsize>,
    map: Arc<Mutex<TimelineMap>>,
    pcm_scratch: Vec<u8>,
    sample_acc: [f32; SILERO_WINDOW],
    sample_acc_len: usize,
    total_samples: u64,
    pending_slots: Vec<(usize, u8, u8)>, // (slot_idx, cls, prob_u8)
    last_rebuild_slot: usize,
    neural: Option<SileroVad>,
    dsp: Option<SpeechVad>,
    music: MusicAnalyzer,
    sensitivity: f32,
}

impl ScanCtx {
    fn feed_s16_mono(&mut self, samples: &[i16]) {
        if self.stop.load(Ordering::Acquire) {
            return;
        }
        let scale = 1.0 / 32768.0;
        for &s in samples {
            self.sample_acc[self.sample_acc_len] = s as f32 * scale;
            self.sample_acc_len += 1;
            if self.sample_acc_len == SILERO_WINDOW {
                self.sample_acc_len = 0;
                self.process_chunk();
            }
        }
    }

    fn flush_pending(&mut self, force_rebuild: bool) {
        if self.pending_slots.is_empty() && !force_rebuild {
            return;
        }
        // Use try_lock unless forced so smem NEVER stalls waiting on UI/controller!
        let guard = if force_rebuild {
            self.map.lock().ok()
        } else {
            self.map.try_lock().ok()
        };
        if let Some(mut map) = guard {
            let max_len = map.slots.len();
            for (slot_idx, cls, prob_u8) in self.pending_slots.drain(..) {
                if slot_idx < max_len {
                    if map.slots[slot_idx] == CLS_NON_SPEECH || cls != CLS_NON_SPEECH {
                        map.slots[slot_idx] = cls;
                    }
                    if slot_idx < map.speech_probs.len() && prob_u8 > map.speech_probs[slot_idx] {
                        map.speech_probs[slot_idx] = prob_u8;
                    }
                    if slot_idx + 1 > map.scanned_slots {
                        map.scanned_slots = slot_idx + 1;
                    }
                }
            }
            if force_rebuild || map.scanned_slots >= self.last_rebuild_slot + 1500 {
                self.last_rebuild_slot = map.scanned_slots;
                map.rebuild_segments();
            }
        }
    }

    fn process_chunk(&mut self) {
        let time_us = (self.total_samples as i64 * 1_000_000) / 16_000;
        self.total_samples += SILERO_WINDOW as u64;

        let (is_speech, prob) = if let Some(ref mut v) = self.neural {
            match v.classify_chunk(&self.sample_acc, self.sensitivity) {
                Ok(r) => r,
                Err(_) => (false, 0.0),
            }
        } else if let Some(ref mut d) = self.dsp {
            match d.process_f32_interleaved(&self.sample_acc, 1, None, self.sensitivity) {
                Some(r) => (r.is_speech, r.score),
                None => (false, 0.0),
            }
        } else {
            (false, 0.0)
        };

        let song_score = self.music.push_chunk(&self.sample_acc, prob);
        let cls = if song_score >= 0.72 {
            CLS_SONG
        } else if is_speech {
            CLS_DIALOGUE
        } else {
            CLS_NON_SPEECH
        };

        let slot_idx = (time_us / SLOT_US) as usize;
        let prob_u8 = (prob.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.pending_slots.push((slot_idx, cls, prob_u8));
        // Keep background CPU load gentle so VLC's UI, video, and audio NEVER stutter or hang!
        if self.pending_slots.len() >= 64 {
            self.flush_pending(false);
            thread::sleep(Duration::from_millis(2));
        }
    }
}

thread_local! {
    static SMEM_PRIORITY_SET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

unsafe extern "C" fn smem_audio_prerender(data: *mut c_void, pp_buf: *mut *mut u8, size: usize) {
    if data.is_null() || pp_buf.is_null() {
        return;
    }
    let ctx = &mut *(data as *mut ScanCtx);
    if ctx.pcm_scratch.len() < size {
        ctx.pcm_scratch.resize(size, 0);
    }
    *pp_buf = ctx.pcm_scratch.as_mut_ptr();
}

unsafe extern "C" fn smem_audio_postrender(
    data: *mut c_void,
    p_buf: *mut u8,
    channels: c_uint,
    rate: c_uint,
    nb_samples: c_uint,
    bits_per_sample: c_uint,
    size: usize,
    _pts: i64,
) {
    if data.is_null() || p_buf.is_null() || size == 0 || nb_samples == 0 {
        return;
    }
    // Lower VLC's OWN transcode/smem worker thread (NOT just the sleeping monitor thread!)
    // so scanning NEVER starves VLC's playback, rendering, or UI threads.
    SMEM_PRIORITY_SET.with(|flag| {
        if !flag.get() {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
            flag.set(true);
        }
    });
    let ctx = &mut *(data as *mut ScanCtx);
    if ctx.stop.load(Ordering::Acquire) {
        return;
    }
    let guard_cnt = Arc::clone(&ctx.in_callback);
    guard_cnt.fetch_add(1, Ordering::AcqRel);
    if !ctx.stop.load(Ordering::Acquire) && bits_per_sample == 16 && channels == 1 && rate == 16_000 {
        let count = (size / 2).min(nb_samples as usize);
        let slice = core::slice::from_raw_parts(p_buf as *const i16, count);
        ctx.feed_s16_mono(slice);
    }
    guard_cnt.fetch_sub(1, Ordering::AcqRel);
}

pub struct PrescanHandle {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    pub map: Arc<Mutex<TimelineMap>>,
    thread: Option<JoinHandle<()>>,
    pub movie_key: String,
}

static ACTIVE_REAPERS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// Joins every pending cancelled pre-scan thread cleanly (zero detached threads,
/// preventing concurrent scans & ensuring the plugin DLL can always unload cleanly).
pub fn wait_for_reaper() {
    let handles: Vec<JoinHandle<()>> = ACTIVE_REAPERS
        .lock()
        .ok()
        .map(|mut g| g.drain(..).collect())
        .unwrap_or_default();
    for t in handles {
        let _ = t.join();
    }
}

impl PrescanHandle {
    /// Loads a previously saved `.map` file if one exists (instant < 2 ms, zero CPU).
    pub fn load_cached_only(uri: &str, length_us: i64) -> Option<Self> {
        if !uri.starts_with("file:///") || length_us < 10_000_000 {
            return None;
        }
        let movie_key = movie_hash(uri, length_us);
        let cached = TimelineMap::load_cached(&movie_key, length_us)?;
        Some(Self {
            stop: Arc::new(AtomicBool::new(true)),
            paused: Arc::new(AtomicBool::new(false)),
            map: Arc::new(Mutex::new(cached)),
            thread: None,
            movie_key,
        })
    }

    pub fn start(uri: String, length_us: i64, sensitivity: f32) -> Option<Self> {
        // Only pre-scan local file URIs (skip live streams / HTTP URLs).
        if !uri.starts_with("file:///") || length_us < 10_000_000 {
            return None;
        }
        let movie_key = movie_hash(&uri, length_us);

        // Instant hit: load cached timeline map from disk in < 2 ms!
        if let Some(cached) = TimelineMap::load_cached(&movie_key, length_us) {
            return Some(Self {
                stop: Arc::new(AtomicBool::new(true)),
                paused: Arc::new(AtomicBool::new(false)),
                map: Arc::new(Mutex::new(cached)),
                thread: None,
                movie_key,
            });
        }

        Self::spawn_fresh(uri, movie_key, length_us, sensitivity)
    }

    /// Always runs a brand-new scan (bypasses any cached `.map` file on disk).
    pub fn start_fresh(uri: String, length_us: i64, sensitivity: f32) -> Option<Self> {
        if !uri.starts_with("file:///") || length_us < 10_000_000 {
            return None;
        }
        let movie_key = movie_hash(&uri, length_us);
        Self::spawn_fresh(uri, movie_key, length_us, sensitivity)
    }

    fn spawn_fresh(uri: String, movie_key: String, length_us: i64, sensitivity: f32) -> Option<Self> {
        let map = Arc::new(Mutex::new(TimelineMap::new_for(movie_key.clone(), length_us)));
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let paused_bg = Arc::clone(&paused);
        let map_bg = Arc::clone(&map);

        let thread = thread::Builder::new()
            .name("smart-speed-prescan".into())
            .spawn(move || {
                // Wait for any previously cancelled libvlc scan OFF the controller/UI thread
                // so rapid Stop/Rescan NEVER blocks or hangs VLC!
                wait_for_reaper();
                if stop_bg.load(Ordering::Acquire) {
                    return;
                }
                prescan_worker(uri, sensitivity, stop_bg, paused_bg, map_bg);
            })
            .ok()?;

        Some(Self {
            stop,
            paused,
            map,
            thread: Some(thread),
            movie_key,
        })
    }

    pub fn set_paused(&self, pause: bool) {
        self.paused.store(pause, Ordering::Release);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Non-blocking cancel tracked by `ACTIVE_REAPERS` (never spawns detached threads)
    /// so rapid Rescan never leaves orphan threads inside the DLL and `close_intf()` joins
    /// every scan thread cleanly before DLL unload!
    pub fn cancel_async(&mut self) {
        self.paused.store(false, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            if let Ok(mut list) = ACTIVE_REAPERS.lock() {
                list.retain(|h| !h.is_finished());
                list.push(t);
            } else {
                let _ = t.join();
            }
        }
    }

    pub fn is_running(&self) -> bool {
        self.thread.is_some() && !self.stop.load(Ordering::Acquire)
    }

    pub fn stop(&mut self) {
        self.paused.store(false, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for PrescanHandle {
    fn drop(&mut self) {
        // Never block the controller/UI thread on Drop; close_intf() calls wait_for_reaper()
        // so every cancelled thread is still cleanly joined before DLL unload.
        self.cancel_async();
    }
}

fn prescan_worker(
    uri: String,
    sensitivity: f32,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    map: Arc<Mutex<TimelineMap>>,
) {
    unsafe {
        // Keep background CPU priority LOWEST so VLC playback, overlay UI, and Alt-Tab NEVER stutter!
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);

        let Some(vlc) = load_libvlc() else {
            return;
        };

        let neural = locate_model_path().and_then(|p| SileroVad::load(&p).ok());
        let dsp = if neural.is_none() {
            Some(SpeechVad::new(16_000))
        } else {
            None
        };

        let in_callback = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut ctx = Box::new(ScanCtx {
            stop: Arc::clone(&stop),
            in_callback: Arc::clone(&in_callback),
            map: Arc::clone(&map),
            pcm_scratch: Vec::with_capacity(8192),
            sample_acc: [0.0; SILERO_WINDOW],
            sample_acc_len: 0,
            total_samples: 0,
            pending_slots: Vec::with_capacity(128),
            last_rebuild_slot: 0,
            neural,
            dsp,
            music: MusicAnalyzer::new(),
            sensitivity,
        });
        let ctx_addr = (&mut *ctx as *mut ScanCtx) as usize;
        let pre_addr = smem_audio_prerender as *const () as usize;
        let post_addr = smem_audio_postrender as *const () as usize;

        let sout_opt = CString::new(format!(
            ":sout=#transcode{{acodec=s16l,samplerate=16000,channels=1,aenc=any}}:smem{{audio-prerender-callback={pre_addr},audio-postrender-callback={post_addr},audio-data={ctx_addr},no-time-sync}}"
        )).ok();
        let uri_c = CString::new(uri).ok();
        let (Some(sout_c), Some(uri_c)) = (sout_opt, uri_c) else {
            return;
        };

        let args = [
            c"--ignore-config".as_ptr(),
            c"--intf=dummy".as_ptr(),
            c"--extraintf=".as_ptr(),
            c"--no-video".as_ptr(),
            c"--vout=dummy".as_ptr(),
            c"--aout=dummy".as_ptr(),
            c"--no-spu".as_ptr(),
            c"--no-osd".as_ptr(),
            c"--no-stats".as_ptr(),
            c"--no-metadata-network-access".as_ptr(),
            c"--no-media-library".as_ptr(),
            c"--no-auto-preparse".as_ptr(),
            c"--quiet".as_ptr(),
        ];
        let inst = (vlc.vlc_new)(args.len() as c_int, args.as_ptr());
        if inst.is_null() {
            return;
        }
        let media = (vlc.media_new_location)(inst, uri_c.as_ptr());
        if media.is_null() {
            (vlc.vlc_release)(inst);
            return;
        }
        (vlc.media_add_option)(media, c":no-video".as_ptr());
        (vlc.media_add_option)(media, c":no-spu".as_ptr());
        (vlc.media_add_option)(media, sout_c.as_ptr());

        let mp = (vlc.mp_new_from_media)(media);
        (vlc.media_release)(media);
        if mp.is_null() {
            (vlc.vlc_release)(inst);
            return;
        }

        if (vlc.mp_play)(mp) == 0 {
            let mut finished_ok = false;
            let mut was_paused = false;
            while !stop.load(Ordering::Acquire) {
                let want_pause = paused.load(Ordering::Acquire);
                if want_pause != was_paused {
                    was_paused = want_pause;
                    (vlc.mp_set_pause)(mp, if want_pause { 1 } else { 0 });
                    if want_pause {
                        // Flush already-decoded chunks so progress & heat map freeze cleanly in place
                        ctx.flush_pending(true);
                    }
                }
                if want_pause {
                    thread::sleep(Duration::from_millis(120));
                    continue;
                }
                let st = (vlc.mp_get_state)(mp);
                // libvlc_Ended = 6, libvlc_Error = 7
                if st == 6 || st == 7 {
                    finished_ok = st == 6;
                    break;
                }
                thread::sleep(Duration::from_millis(120));
            }
            // Stop callbacks FIRST before tearing down libvlc or saving to disk!
            stop.store(true, Ordering::Release);
            let mut waited = 0;
            while in_callback.load(Ordering::Acquire) > 0 && waited < 40 {
                thread::sleep(Duration::from_millis(10));
                waited += 1;
            }
            (vlc.mp_stop)(mp);
            // Wait briefly for any final flushed smem thread callback to exit cleanly
            let mut waited2 = 0;
            while in_callback.load(Ordering::Acquire) > 0 && waited2 < 40 {
                thread::sleep(Duration::from_millis(10));
                waited2 += 1;
            }

            if finished_ok {
                ctx.flush_pending(true);
                let snapshot = {
                    if let Ok(mut m) = map.lock() {
                        m.complete = true;
                        m.scanned_slots = m.slots.len();
                        m.rebuild_segments();
                        Some(m.clone())
                    } else {
                        None
                    }
                };
                // Save AFTER releasing the lock so UI/controller threads never stall!
                if let Some(snap) = snapshot {
                    snap.save_cached();
                }
            }
        } else {
            stop.store(true, Ordering::Release);
        }

        (vlc.mp_release)(mp);
        (vlc.vlc_release)(inst);
        drop(ctx);
    }
}

pub fn movie_hash(name: &str, length_us: i64) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    for b in (length_us / 1_000_000).to_le_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}
