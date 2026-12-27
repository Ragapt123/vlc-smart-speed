//! Local, offline **self-improving feedback** engine with thumbs up/down & 6 issue tags.
//!
//! - **`👍` Good**: saves a positive pacing sample (confirms current settings work well).
//! - **`👎` Issue drawer** (also auto-opened on disable / manual speed override):
//!   * `Too Fast`      -> lowers max fast speed slightly & softens step interval
//!   * `Missed Line`   -> raises Silero sensitivity & extends pause hold
//!   * `Music=Talk`    -> lowers Silero sensitivity (ignores more BGM/groans)
//!   * `Audio Stutter` -> widens step interval & eases peak speed above 2.5x
//!   * `Bad Montage`   -> removes & suppresses incorrect montage skip near timestamp
//!   * `Bad Song`      -> removes & suppresses incorrect song skip near timestamp
//!
//! Every event is appended locally to `%APPDATA%\vlc\smart_speed_feedback.jsonl`
//! and immediately adapts & persists `smart_speed.cfg`. Zero network calls.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use crate::controller::SpeedConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedbackReason {
    Good,
    TooFast,
    MissedSpeech,
    MusicAsSpeech,
    Stuttered,
    BadMontage,
    BadSongSkip,
}

impl FeedbackReason {
    pub const ISSUES: [FeedbackReason; 6] = [
        FeedbackReason::TooFast,
        FeedbackReason::MissedSpeech,
        FeedbackReason::MusicAsSpeech,
        FeedbackReason::Stuttered,
        FeedbackReason::BadMontage,
        FeedbackReason::BadSongSkip,
    ];

    pub fn code(self) -> &'static str {
        match self {
            FeedbackReason::Good => "good",
            FeedbackReason::TooFast => "too_fast",
            FeedbackReason::MissedSpeech => "missed_speech",
            FeedbackReason::MusicAsSpeech => "music_as_speech",
            FeedbackReason::Stuttered => "stuttered",
            FeedbackReason::BadMontage => "bad_montage",
            FeedbackReason::BadSongSkip => "bad_song_skip",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FeedbackReason::Good => "Good",
            FeedbackReason::TooFast => "Too Fast",
            FeedbackReason::MissedSpeech => "Missed Line",
            FeedbackReason::MusicAsSpeech => "Music=Talk",
            FeedbackReason::Stuttered => "Audio Stutter",
            FeedbackReason::BadMontage => "Bad Montage",
            FeedbackReason::BadSongSkip => "Bad Song",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            FeedbackReason::Good => "Thumbs up: mark current pacing as spot-on",
            FeedbackReason::TooFast => "Lowers max speed 0.25x & softens ramp steps",
            FeedbackReason::MissedSpeech => "Raises speech sens +8% & pause hold +0.2s",
            FeedbackReason::MusicAsSpeech => "Lowers speech sens -8% (fewer BGM slowdowns)",
            FeedbackReason::Stuttered => "Widens step spacing +120ms for smoother audio",
            FeedbackReason::BadMontage => "Clears wrong montage skip near current time",
            FeedbackReason::BadSongSkip => "Clears wrong song skip near current time",
        }
    }
}

pub fn feedback_log_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("vlc").join("smart_speed_feedback.jsonl"))
}

/// Loads persisted `(good_count, issue_count)` from the local JSONL feedback log.
pub fn load_feedback_counts() -> (u32, u32) {
    let Some(path) = feedback_log_path() else {
        return (0, 0);
    };
    let Ok(text) = fs::read_to_string(path) else {
        return (0, 0);
    };
    let mut good = 0u32;
    let mut issues = 0u32;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains("\"reason\":\"good\"") {
            good = good.saturating_add(1);
        } else if trimmed.contains("\"reason\":\"") {
            issues = issues.saturating_add(1);
        }
    }
    (good, issues)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FeedbackSummary {
    pub good: u32,
    pub too_fast: u32,
    pub missed_speech: u32,
    pub music_as_speech: u32,
    pub stuttered: u32,
    pub bad_montage: u32,
    pub bad_song_skip: u32,
    pub avg_good_speech_score: Option<f32>,
}

/// Aggregates all locally logged feedback events so settings/diagnostics can inspect patterns offline.
#[allow(dead_code)]
pub fn load_feedback_summary() -> FeedbackSummary {
    let mut s = FeedbackSummary::default();
    let Some(path) = feedback_log_path() else { return s; };
    let Ok(text) = fs::read_to_string(path) else { return s; };
    let mut good_score_sum = 0.0f32;
    let mut good_score_cnt = 0u32;
    for line in text.lines() {
        let t = line.trim();
        if t.contains("\"reason\":\"good\"") {
            s.good += 1;
            if let Some(rest) = t.split("\"speech_score\":").nth(1) {
                if let Some(num) = rest.split(',').next() {
                    if let Ok(v) = num.trim().parse::<f32>() {
                        good_score_sum += v;
                        good_score_cnt += 1;
                    }
                }
            }
        } else if t.contains("\"reason\":\"too_fast\"") { s.too_fast += 1; }
        else if t.contains("\"reason\":\"missed_speech\"") { s.missed_speech += 1; }
        else if t.contains("\"reason\":\"music_as_speech\"") { s.music_as_speech += 1; }
        else if t.contains("\"reason\":\"stuttered\"") { s.stuttered += 1; }
        else if t.contains("\"reason\":\"bad_montage\"") { s.bad_montage += 1; }
        else if t.contains("\"reason\":\"bad_song_skip\"") { s.bad_song_skip += 1; }
    }
    if good_score_cnt > 0 {
        s.avg_good_speech_score = Some(good_score_sum / good_score_cnt as f32);
    }
    s
}

/// Applies a small, safe self-improvement tweak to `cfg` and returns a concise
/// human-readable summary of what was adjusted.
pub fn apply_feedback(cfg: &mut SpeedConfig, reason: FeedbackReason) -> String {
    match reason {
        FeedbackReason::Good => {
            format!("Saved good sample (mode: {}, max {:.2}x)", cfg.pace_mode.label(), cfg.fast_speed)
        }
        FeedbackReason::TooFast => {
            let old = cfg.fast_speed;
            cfg.fast_speed = (cfg.fast_speed - 0.25).max(1.50);
            cfg.step_interval_ms = (cfg.step_interval_ms + 80).min(1200);
            format!("Learned: Max speed {:.2}x -> {:.2}x", old, cfg.fast_speed)
        }
        FeedbackReason::MissedSpeech => {
            let old_s = cfg.sensitivity;
            cfg.sensitivity = (cfg.sensitivity + 0.08).min(0.95);
            cfg.hold_after_speech_ms = (cfg.hold_after_speech_ms + 200).min(3000);
            format!(
                "Learned: Sens {:.0}% -> {:.0}%, hold {:.1}s",
                old_s * 100.0,
                cfg.sensitivity * 100.0,
                cfg.hold_after_speech_ms as f32 / 1000.0
            )
        }
        FeedbackReason::MusicAsSpeech => {
            let old_s = cfg.sensitivity;
            cfg.sensitivity = (cfg.sensitivity - 0.08).max(0.15);
            format!(
                "Learned: Sens {:.0}% -> {:.0}% (fewer BGM slows)",
                old_s * 100.0,
                cfg.sensitivity * 100.0
            )
        }
        FeedbackReason::Stuttered => {
            let old_cd = cfg.step_interval_ms;
            cfg.step_interval_ms = (cfg.step_interval_ms + 120).min(1400);
            if cfg.fast_speed > 2.50 {
                cfg.fast_speed = (cfg.fast_speed - 0.25).max(2.00);
            }
            format!(
                "Learned: Smooth steps {old_cd}ms -> {}ms, max {:.2}x",
                cfg.step_interval_ms, cfg.fast_speed
            )
        }
        FeedbackReason::BadMontage => "Flagged bad montage — cleared skip here".into(),
        FeedbackReason::BadSongSkip => "Flagged bad song — cleared skip here".into(),
    }
}

/// Appends one feedback record locally for offline inspection & tuning.
pub fn record_feedback_event(
    reason: FeedbackReason,
    movie_key: &str,
    time_s: f64,
    rate: f32,
    speech_score: f32,
    summary: &str,
) {
    let Some(path) = feedback_log_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let esc = summary.replace('"', "'");
    let line = format!(
        "{{\"reason\":\"{}\",\"movie\":\"{}\",\"time_s\":{:.1},\"rate\":{:.2},\"speech_score\":{:.3},\"applied\":\"{}\"}}\n",
        reason.code(),
        movie_key,
        time_s,
        rate,
        speech_score,
        esc
    );
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}
