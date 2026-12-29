//! Lock-free VAD bridge + live shared config/telemetry between:
//! - Audio filter thread (`smart_speed_vad`)
//! - Controller thread (`smart_speed`)
//! - Interactive Win32 overlay thread (`overlay.rs`)

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::controller::{EtaEstimate, SpeedConfig, SpeedMode};
use crate::feedback::{load_feedback_counts, FeedbackReason};
use crate::segments::{MediaSegment, SegmentKind};

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct VadSnapshot {
    pub filter_active: bool,
    pub speech_detected: bool,
    pub speech_score: f32,
    #[allow(dead_code)]
    pub song_score: f32,
    pub rms_db: f32,
    pub age_ms: u64,
}

#[derive(Clone, Debug)]
pub struct LiveTelemetry {
    pub mode: SpeedMode,
    pub current_rate: f32,
    pub filter_active: bool,
    pub playing: bool,
    pub speech_detected: bool,
    pub speech_score: f32,
    #[allow(dead_code)]
    pub song_score: f32,
    pub time_us: i64,
    pub length_us: i64,
    pub scan_progress: f32,
    pub scan_complete: bool,
    pub scan_paused: bool,
    pub active_segment: Option<SegmentKind>,
    pub manual_override: bool,
    pub manual_dialogue_alert: bool,
    pub skip_notice: Option<String>,
    pub segments: Vec<MediaSegment>,
    pub pace_bins: Vec<u8>,
    pub total_movie_smart_s: f64,
    pub total_movie_saved_s: f64,
    pub feedback_prompt: bool,
    pub feedback_notice: Option<String>,
    pub subs_available: bool,
    pub subs_loading: bool,
    pub subs_is_embedded: bool,
    pub subs_match_pct: Option<u8>,
    pub eta: Option<EtaEstimate>,
    pub now_hms: (u16, u16, u16),
    pub hotkey_overlay_alt: bool,
    pub hotkey_toggle_alt: bool,
}

impl Default for LiveTelemetry {
    fn default() -> Self {
        Self {
            mode: SpeedMode::Dialogue,
            current_rate: 1.0,
            filter_active: false,
            playing: false,
            speech_detected: false,
            speech_score: 0.0,
            song_score: 0.0,
            time_us: 0,
            length_us: 0,
            scan_progress: 0.0,
            scan_complete: false,
            scan_paused: false,
            active_segment: None,
            manual_override: false,
            manual_dialogue_alert: false,
            skip_notice: None,
            segments: Vec::new(),
            pace_bins: Vec::new(),
            total_movie_smart_s: 0.0,
            total_movie_saved_s: 0.0,
            feedback_prompt: false,
            feedback_notice: None,
            subs_available: false,
            subs_loading: false,
            subs_is_embedded: false,
            subs_match_pct: None,
            eta: None,
            now_hms: (0, 0, 0),
            hotkey_overlay_alt: false,
            hotkey_toggle_alt: false,
        }
    }
}

pub struct SharedState {
    epoch: Instant,
    filter_active: AtomicBool,
    using_neural_vad: AtomicBool,
    speech_detected: AtomicBool,
    speech_score_bits: AtomicU32,
    song_score_bits: AtomicU32,
    rms_db_bits: AtomicU32,
    sensitivity_bits: AtomicU32,
    last_update_ms: AtomicU64,
    seek_request_us: AtomicI64,
    resume_auto_req: AtomicBool,
    scan_action_req: AtomicU32, // 0=none, 1=start, 2=stop
    feedback_req: AtomicU32,    // 0=none, 1..7=FeedbackReason
    fb_good_count: AtomicU32,
    fb_issue_count: AtomicU32,
    config: Mutex<SpeedConfig>,
    config_gen: AtomicU64,
    telemetry: Mutex<LiveTelemetry>,
}

impl SharedState {
    fn new() -> Self {
        let mut initial_cfg = SpeedConfig::load_persisted().unwrap_or_default();
        initial_cfg.enabled = false;
        let (good_n, issue_n) = load_feedback_counts();
        Self {
            epoch: Instant::now(),
            filter_active: AtomicBool::new(false),
            using_neural_vad: AtomicBool::new(false),
            speech_detected: AtomicBool::new(false),
            speech_score_bits: AtomicU32::new(0.0f32.to_bits()),
            song_score_bits: AtomicU32::new(0.0f32.to_bits()),
            rms_db_bits: AtomicU32::new((-90.0f32).to_bits()),
            sensitivity_bits: AtomicU32::new(initial_cfg.sensitivity.to_bits()),
            last_update_ms: AtomicU64::new(0),
            seek_request_us: AtomicI64::new(-1),
            resume_auto_req: AtomicBool::new(false),
            scan_action_req: AtomicU32::new(0),
            feedback_req: AtomicU32::new(0),
            fb_good_count: AtomicU32::new(good_n),
            fb_issue_count: AtomicU32::new(issue_n),
            config: Mutex::new(initial_cfg),
            config_gen: AtomicU64::new(1),
            telemetry: Mutex::new(LiveTelemetry::default()),
        }
    }

    pub fn request_seek_us(&self, target_us: i64) {
        if target_us >= 0 {
            self.seek_request_us.store(target_us, Ordering::Release);
        }
    }

    pub fn take_seek_request_us(&self) -> Option<i64> {
        let v = self.seek_request_us.swap(-1, Ordering::AcqRel);
        (v >= 0).then_some(v)
    }

    pub fn request_resume_auto(&self) {
        self.resume_auto_req.store(true, Ordering::Release);
    }

    pub fn take_resume_auto(&self) -> bool {
        self.resume_auto_req.swap(false, Ordering::AcqRel)
    }

    pub fn request_scan_start(&self) {
        self.scan_action_req.store(1, Ordering::Release);
    }

    pub fn request_scan_stop(&self) {
        self.scan_action_req.store(2, Ordering::Release);
    }

    pub fn take_scan_action(&self) -> u32 {
        self.scan_action_req.swap(0, Ordering::AcqRel)
    }

    pub fn submit_feedback(&self, reason: FeedbackReason) {
        let code = match reason {
            FeedbackReason::Good => {
                self.fb_good_count.fetch_add(1, Ordering::Relaxed);
                7
            }
            FeedbackReason::TooFast => {
                self.fb_issue_count.fetch_add(1, Ordering::Relaxed);
                1
            }
            FeedbackReason::MissedSpeech => {
                self.fb_issue_count.fetch_add(1, Ordering::Relaxed);
                2
            }
            FeedbackReason::MusicAsSpeech => {
                self.fb_issue_count.fetch_add(1, Ordering::Relaxed);
                3
            }
            FeedbackReason::Stuttered => {
                self.fb_issue_count.fetch_add(1, Ordering::Relaxed);
                4
            }
            FeedbackReason::BadMontage => {
                self.fb_issue_count.fetch_add(1, Ordering::Relaxed);
                5
            }
            FeedbackReason::BadSongSkip => {
                self.fb_issue_count.fetch_add(1, Ordering::Relaxed);
                6
            }
        };
        self.feedback_req.store(code, Ordering::Release);
    }

    pub fn take_feedback(&self) -> Option<FeedbackReason> {
        match self.feedback_req.swap(0, Ordering::AcqRel) {
            1 => Some(FeedbackReason::TooFast),
            2 => Some(FeedbackReason::MissedSpeech),
            3 => Some(FeedbackReason::MusicAsSpeech),
            4 => Some(FeedbackReason::Stuttered),
            5 => Some(FeedbackReason::BadMontage),
            6 => Some(FeedbackReason::BadSongSkip),
            7 => Some(FeedbackReason::Good),
            _ => None,
        }
    }

    pub fn feedback_counts(&self) -> (u32, u32) {
        (
            self.fb_good_count.load(Ordering::Relaxed),
            self.fb_issue_count.load(Ordering::Relaxed),
        )
    }

    pub fn set_using_neural_vad(&self, neural: bool) {
        self.using_neural_vad.store(neural, Ordering::Release);
    }

    pub fn using_neural_vad(&self) -> bool {
        self.using_neural_vad.load(Ordering::Acquire)
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    pub fn set_filter_active(&self, active: bool) {
        self.filter_active.store(active, Ordering::Release);
    }

    pub fn set_sensitivity(&self, sensitivity: f32) {
        let clamped = sensitivity.clamp(0.1, 1.0);
        self.sensitivity_bits.store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn sensitivity(&self) -> f32 {
        f32::from_bits(self.sensitivity_bits.load(Ordering::Relaxed)).clamp(0.1, 1.0)
    }

    pub fn publish_vad(&self, speech_detected: bool, speech_score: f32, song_score: f32, rms_db: f32) {
        self.speech_detected.store(speech_detected, Ordering::Relaxed);
        self.speech_score_bits.store(speech_score.to_bits(), Ordering::Relaxed);
        self.song_score_bits.store(song_score.to_bits(), Ordering::Relaxed);
        self.rms_db_bits.store(rms_db.to_bits(), Ordering::Relaxed);
        self.last_update_ms.store(self.now_ms(), Ordering::Release);
    }

    pub fn vad_snapshot(&self) -> VadSnapshot {
        let last = self.last_update_ms.load(Ordering::Acquire);
        let age_ms = self.now_ms().saturating_sub(last);
        let active = self.filter_active.load(Ordering::Acquire);
        let fresh = last > 0 && age_ms <= 750;
        VadSnapshot {
            filter_active: active,
            speech_detected: fresh && self.speech_detected.load(Ordering::Relaxed),
            speech_score: if fresh {
                f32::from_bits(self.speech_score_bits.load(Ordering::Relaxed))
            } else {
                0.0
            },
            song_score: if fresh {
                f32::from_bits(self.song_score_bits.load(Ordering::Relaxed))
            } else {
                0.0
            },
            rms_db: if fresh {
                f32::from_bits(self.rms_db_bits.load(Ordering::Relaxed))
            } else {
                -90.0
            },
            age_ms,
        }
    }

    pub fn get_config(&self) -> SpeedConfig {
        *self.config.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn config_gen(&self) -> u64 {
        self.config_gen.load(Ordering::Acquire)
    }

    pub fn update_config<F: FnOnce(&mut SpeedConfig)>(&self, f: F, persist: bool) -> SpeedConfig {
        let updated = {
            let mut guard = self.config.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut guard);
            *guard = guard.sanitized();
            *guard
        };
        self.set_sensitivity(updated.sensitivity);
        self.config_gen.fetch_add(1, Ordering::Release);
        if persist {
            updated.save_persisted();
        }
        updated
    }

    pub fn set_telemetry(&self, t: LiveTelemetry) {
        let mut guard = self.telemetry.lock().unwrap_or_else(|e| e.into_inner());
        *guard = t;
    }

    pub fn get_telemetry(&self) -> LiveTelemetry {
        self.telemetry.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    #[allow(dead_code)]
    pub fn set_hotkey_fallback(&self, overlay_alt: bool, toggle_alt: bool) {
        let mut guard = self.telemetry.lock().unwrap_or_else(|e| e.into_inner());
        guard.hotkey_overlay_alt = overlay_alt;
        guard.hotkey_toggle_alt = toggle_alt;
    }
}

static SHARED: OnceLock<SharedState> = OnceLock::new();

pub fn shared() -> &'static SharedState {
    SHARED.get_or_init(SharedState::new)
}
