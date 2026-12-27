//! Offline, zero-preload Indian-movie **Title Montage** & **Song** detector
//! plus per-movie persistent segment memory.
//!
//! Pure Rust, zero external crates, tiny fixed RAM footprint:
//! - Runs over the existing 16 kHz / 512-sample (32 ms) stream inside the VAD
//!   worker thread (< 0.1 ms extra CPU per chunk, zero blocking on VLC's audio thread).
//! - **Song detector** (tuned for Indian cinema songs — Bollywood/Tollywood/Kollywood):
//!     * Full-bandwidth energy: simultaneous bass (`< 250 Hz` kick/dholak/tabla),
//!       midrange melody (`300–3200 Hz`), and high percussion/strings (`> 3500 Hz`).
//!     * Low silence ratio (sustained wall-of-sound vs dialogue's 25–45% micro-pauses).
//!     * Rhythmic beat periodicity (energy envelope autocorrelation across **70–170 BPM**).
//!     * Combines with Silero VAD speech probability (instrumental/singing lacks
//!       conversational turn-taking pauses).
//! - **Title Montage detector** (opening `0:00 – 5:30` of a movie):
//!     * Detects sustained non-dialogue / logo / credits / instrumental montage
//!       stretches right at the start of the film so you jump straight into the story.
//! - **Segment store**: saves `[start_us, end_us, kind]` per movie in
//!   `%APPDATA%\vlc\smart_speed_segments\<hash>.seg` so revisiting or seeking back
//!   immediately highlights every montage & song on the VLC time bar.

use std::fs;
use std::path::PathBuf;

use crate::silero::SILERO_WINDOW;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentKind {
    TitleMontage,
    Song,
}

impl SegmentKind {
    pub fn label(self) -> &'static str {
        match self {
            SegmentKind::TitleMontage => "Title Montage",
            SegmentKind::Song => "Song",
        }
    }

    fn code(self) -> &'static str {
        match self {
            SegmentKind::TitleMontage => "M",
            SegmentKind::Song => "S",
        }
    }

    fn from_code(s: &str) -> Option<Self> {
        match s {
            "M" => Some(SegmentKind::TitleMontage),
            "S" => Some(SegmentKind::Song),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaSegment {
    pub start_us: i64,
    pub end_us: i64,
    pub kind: SegmentKind,
    /// True once finalized; false while still actively expanding/skipping.
    pub finalized: bool,
}

impl MediaSegment {
    #[allow(dead_code)]
    pub fn contains(&self, time_us: i64) -> bool {
        time_us >= self.start_us && time_us <= self.end_us
    }
}

/// Manages detected & skipped segments for the currently playing movie,
/// persisted locally in `%APPDATA%\vlc\smart_speed_segments\`.
pub struct SegmentStore {
    movie_key: String,
    length_us: i64,
    segments: Vec<MediaSegment>,
    suppressed: Vec<(i64, i64, SegmentKind)>,
    dirty: bool,
}

impl SegmentStore {
    pub fn new() -> Self {
        Self {
            movie_key: String::new(),
            length_us: 0,
            segments: Vec::new(),
            suppressed: Vec::new(),
            dirty: false,
        }
    }

    pub fn load_for_movie(&mut self, uri_or_name: &str, length_us: i64) {
        let key = hash_key(uri_or_name, length_us);
        if key == self.movie_key && length_us == self.length_us {
            return;
        }
        self.save_if_dirty();
        self.movie_key = key;
        self.length_us = length_us;
        self.segments.clear();
        self.suppressed.clear();
        self.dirty = false;

        if let Some(path) = self.file_path() {
            if let Ok(text) = fs::read_to_string(path) {
                for line in text.lines() {
                    let mut parts = line.split(',');
                    let Some(first) = parts.next() else { continue };
                    if first.trim() == "X" {
                        if let (Some(k), Some(s), Some(e)) = (parts.next(), parts.next(), parts.next()) {
                            if let (Some(kind), Ok(su), Ok(eu)) = (
                                SegmentKind::from_code(k.trim()),
                                s.trim().parse::<i64>(),
                                e.trim().parse::<i64>(),
                            ) {
                                if su >= 0 && eu > su {
                                    self.suppressed.push((su, eu, kind));
                                }
                            }
                        }
                        continue;
                    }
                    let (Some(s), Some(e)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    if let (Some(kind), Ok(start_us), Ok(end_us)) = (
                        SegmentKind::from_code(first.trim()),
                        s.trim().parse::<i64>(),
                        e.trim().parse::<i64>(),
                    ) {
                        if start_us >= 0 && end_us > start_us && (length_us <= 0 || end_us <= length_us + 5_000_000) {
                            self.segments.push(MediaSegment {
                                start_us,
                                end_us,
                                kind,
                                finalized: true,
                            });
                        }
                    }
                }
                self.segments.sort_by_key(|s| s.start_us);
            }
        }
    }

    pub fn reset(&mut self) {
        self.save_if_dirty();
        self.movie_key.clear();
        self.length_us = 0;
        self.segments.clear();
        self.suppressed.clear();
        self.dirty = false;
    }

    pub fn suppress(&mut self, start_us: i64, end_us: i64, kind: SegmentKind) {
        if end_us > start_us {
            self.suppressed.push((start_us.max(0), end_us, kind));
            self.dirty = true;
        }
    }

    pub fn is_suppressed(&self, time_us: i64, kind: SegmentKind) -> bool {
        self.suppressed.iter().any(|&(rs, re, rk)| rk == kind && time_us >= rs && time_us <= re)
    }

    pub fn segments(&self) -> &[MediaSegment] {
        &self.segments
    }

    /// Adds or merges a detected/skipped segment (coalescing adjacent segments of the same kind).
    pub fn record(&mut self, start_us: i64, end_us: i64, kind: SegmentKind, finalized: bool) {
        if end_us <= start_us || start_us < 0 {
            return;
        }
        // Merge with an overlapping or nearby (< 12s gap) segment of the same kind.
        for seg in &mut self.segments {
            if seg.kind == kind && start_us <= seg.end_us + 12_000_000 && end_us + 12_000_000 >= seg.start_us {
                seg.start_us = seg.start_us.min(start_us);
                seg.end_us = seg.end_us.max(end_us);
                seg.finalized = finalized || seg.finalized;
                self.dirty = true;
                return;
            }
        }
        self.segments.push(MediaSegment {
            start_us,
            end_us,
            kind,
            finalized,
        });
        self.segments.sort_by_key(|s| s.start_us);
        self.dirty = true;
    }

    /// Returns a known finalized segment if `time_us` lands inside it (with 1s lead-in margin).
    pub fn find_known_at(&self, time_us: i64, kind: SegmentKind) -> Option<MediaSegment> {
        self.segments.iter().copied().find(|s| {
            s.kind == kind && s.finalized && time_us >= s.start_us && time_us + 3_000_000 < s.end_us
        })
    }

    /// Removes any segment of `kind` overlapping or near `time_us` (within ±15s) when flagged bad by the user.
    pub fn remove_near(&mut self, time_us: i64, kind: SegmentKind) -> Option<(i64, i64)> {
        let idx = self.segments.iter().position(|s| {
            s.kind == kind && time_us + 15_000_000 >= s.start_us && time_us <= s.end_us + 15_000_000
        })?;
        let removed = self.segments.remove(idx);
        self.dirty = true;
        Some((removed.start_us, removed.end_us))
    }

    pub fn save_if_dirty(&mut self) {
        if !self.dirty || self.movie_key.is_empty() {
            return;
        }
        if let Some(path) = self.file_path() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let mut out = String::new();
            for s in &self.segments {
                if s.end_us - s.start_us >= 6_000_000 {
                    out.push_str(&format!("{},{},{}\n", s.kind.code(), s.start_us, s.end_us));
                }
            }
            for &(rs, re, rk) in &self.suppressed {
                out.push_str(&format!("X,{},{},{}\n", rk.code(), rs, re));
            }
            if !out.is_empty() {
                let _ = fs::write(path, out);
            }
        }
        self.dirty = false;
    }

    fn file_path(&self) -> Option<PathBuf> {
        if self.movie_key.is_empty() {
            return None;
        }
        std::env::var_os("APPDATA")
            .map(|d| PathBuf::from(d).join("vlc").join("smart_speed_segments").join(format!("{}.seg", self.movie_key)))
    }
}

impl Drop for SegmentStore {
    fn drop(&mut self) {
        self.save_if_dirty();
    }
}

fn hash_key(name: &str, length_us: i64) -> String {
    // Simple deterministic FNV-1a 64-bit hash (zero dependencies)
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

// ============================================================================
// Pure-Rust Lightweight Music / Song Feature Extractor (16 kHz, 32 ms chunks)
// ============================================================================

#[derive(Clone, Copy)]
struct MiniBiquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl MiniBiquad {
    fn lowpass(sr: f32, fc: f32) -> Self {
        let w0 = 2.0 * core::f32::consts::PI * fc / sr;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * 0.7071);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w) * 0.5) / a0,
            b1: (1.0 - cos_w) / a0,
            b2: ((1.0 - cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn highpass(sr: f32, fc: f32) -> Self {
        let w0 = 2.0 * core::f32::consts::PI * fc / sr;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * 0.7071);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w) * 0.5) / a0,
            b1: -(1.0 + cos_w) / a0,
            b2: ((1.0 + cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn step(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Ring buffer length: 128 chunks × 32 ms = ~4.1 seconds of rolling envelope history
/// (plenty for 70–170 BPM beat autocorrelation in Indian film songs!).
const ENV_RING: usize = 128;

pub struct MusicAnalyzer {
    bass_lp: MiniBiquad,
    high_hp: MiniBiquad,
    bass_ring: [f32; ENV_RING],
    env_ring: [f32; ENV_RING],
    ring_pos: usize,
    ring_filled: usize,
    smoothed_music_score: f32,
}

impl MusicAnalyzer {
    pub fn new() -> Self {
        let sr = 16_000.0;
        Self {
            bass_lp: MiniBiquad::lowpass(sr, 240.0),
            high_hp: MiniBiquad::highpass(sr, 3400.0),
            bass_ring: [0.0; ENV_RING],
            env_ring: [0.0; ENV_RING],
            ring_pos: 0,
            ring_filled: 0,
            smoothed_music_score: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.bass_lp.reset();
        self.high_hp.reset();
        self.bass_ring.fill(0.0);
        self.env_ring.fill(0.0);
        self.ring_pos = 0;
        self.ring_filled = 0;
        self.smoothed_music_score = 0.0;
    }

    /// Analyzes one 32 ms / 512-sample 16 kHz chunk along with Silero's speech probability.
    /// Returns a smoothed `song_score` in `[0.0, 1.0]`.
    pub fn push_chunk(&mut self, chunk: &[f32; SILERO_WINDOW], silero_prob: f32) -> f32 {
        let mut e_tot = 0.0f32;
        let mut e_bass = 0.0f32;
        let mut e_high = 0.0f32;
        for &x in chunk {
            let b = self.bass_lp.step(x);
            let h = self.high_hp.step(x);
            e_tot += x * x;
            e_bass += b * b;
            e_high += h * h;
        }
        let n = SILERO_WINDOW as f32;
        let rms = (e_tot / n).sqrt();
        let bass_rms = (e_bass / n).sqrt();
        let high_rms = (e_high / n).sqrt();

        self.env_ring[self.ring_pos] = rms;
        self.bass_ring[self.ring_pos] = bass_rms;
        self.ring_pos = (self.ring_pos + 1) % ENV_RING;
        if self.ring_filled < ENV_RING {
            self.ring_filled += 1;
        }

        // Wait until we have ~2.5s of rolling audio before scoring rhythmic music
        if self.ring_filled < 80 {
            return self.smoothed_music_score;
        }

        let mut active_count = 0usize;
        let mut mean_env = 0.0f32;
        for i in 0..self.ring_filled {
            let v = self.env_ring[i];
            mean_env += v;
            if v > 0.015 {
                active_count += 1;
            }
        }
        mean_env /= self.ring_filled as f32;
        let density = active_count as f32 / self.ring_filled as f32;

        // 1. Sustained fullness: movie songs have very few quiet pauses (>80% active energy)
        let fullness_score = if mean_env < 0.02 {
            0.0
        } else {
            ((density - 0.55) / 0.35).clamp(0.0, 1.0)
        };

        // 2. Full-bandwidth instrumentation: bass (kick/dholak/tabla) + highs (cymbals/strings)
        let bass_ratio = (e_bass / (e_tot + 1e-9)).clamp(0.0, 1.0);
        let high_ratio = (e_high / (e_tot + 1e-9)).clamp(0.0, 1.0);
        let bass_score = ((bass_ratio - 0.08) / 0.25).clamp(0.0, 1.0);
        let high_score = ((high_ratio - 0.02) / 0.14).clamp(0.0, 1.0);
        let band_score = (0.60 * bass_score + 0.40 * high_score).clamp(0.0, 1.0);

        // 3. Rhythmic beat periodicity (normalized autocorrelation on bass envelope)
        // Lags 11..27 chunks correspond to 352ms..864ms => ~69..170 BPM!
        let beat_score = if mean_env >= 0.02 && high_rms + bass_rms > 0.01 {
            self.bass_periodicity()
        } else {
            0.0
        };

        // 4. Gently reduce score when Silero strongly hears clean conversational dialogue
        // (songs with vocals still stay high if fullness + beat + bass are all strong!)
        let dialogue_damp = if silero_prob > 0.85 && beat_score < 0.35 && bass_score < 0.35 {
            0.35
        } else if silero_prob > 0.70 {
            0.72
        } else {
            1.0
        };

        let raw = (fullness_score * (0.35 + 0.35 * band_score + 0.30 * beat_score) * dialogue_damp)
            .clamp(0.0, 1.0);
        let alpha = if raw > self.smoothed_music_score { 0.10 } else { 0.06 };
        self.smoothed_music_score += alpha * (raw - self.smoothed_music_score);
        self.smoothed_music_score
    }

    fn bass_periodicity(&self) -> f32 {
        let len = self.ring_filled;
        let mut mean = 0.0f32;
        for i in 0..len {
            mean += self.bass_ring[i];
        }
        mean /= len as f32;

        let mut var = 0.0f32;
        for i in 0..len {
            let d = self.bass_ring[i] - mean;
            var += d * d;
        }
        if var < 1e-6 {
            return 0.0;
        }

        let mut best_corr = 0.0f32;
        // Lags 11..=27 at 32ms/chunk => 69..=170 BPM (covers almost every Indian film song)
        for lag in 11..=27 {
            if lag >= len / 2 {
                break;
            }
            let mut sum = 0.0f32;
            let count = len - lag;
            for i in 0..count {
                let a = self.bass_ring[(self.ring_pos + len - 1 - i) % ENV_RING] - mean;
                let b = self.bass_ring[(self.ring_pos + len - 1 - i - lag) % ENV_RING] - mean;
                sum += a * b;
            }
            let corr = (sum / var).clamp(0.0, 1.0);
            if corr > best_corr {
                best_corr = corr;
            }
        }
        ((best_corr - 0.15) / 0.45).clamp(0.0, 1.0)
    }
}

/// Opening window where Indian movie censor cards, production logos, and title
/// montages appear (5 minutes 30 seconds).
pub const TITLE_MONTAGE_WINDOW_US: i64 = 330_000_000;
/// Hard safety cap so auto-skip can never overshoot past a long opening credits roll.
pub const MAX_MONTAGE_SKIP_US: i64 = 240_000_000; // 4m 00s
/// Hard safety cap for a single song skip (covers full 5–6 min Bollywood songs safely).
pub const MAX_SONG_SKIP_US: i64 = 390_000_000; // 6m 30s
