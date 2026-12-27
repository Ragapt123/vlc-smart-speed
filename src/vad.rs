//! Real-time, zero-allocation DSP Voice Activity Detector (VAD).
//!
//! Designed specifically for movie audio at runtime (zero preloading):
//! - Downmixes multi-channel PCM, boosting the Center channel when present
//!   (in 5.1/7.1 cinema mixes, dialogue lives predominantly on the Center channel).
//! - Separates audio into 3 frequency bands via lightweight RBJ biquad filters:
//!     * Low band  (< 250 Hz): explosions, bass rumble, footsteps
//!     * Voice band (300–3400 Hz): fundamental + formants of human speech
//!     * High band (> 3800 Hz): hiss, rain, cymbals, sibilant noise
//! - Tracks an adaptive noise floor so steady ambient sound (rain, crowd hum,
//!   engine drone) doesn't trigger false dialogue detection.
//! - Uses voice-band ratio, zero-crossing rate (ZCR), and syllabic energy
//!   modulation (speech fluctuates ~2–8 Hz; sustained drones/chords stay flat).
//! - Applies hysteresis (separate onset vs offset thresholds) for clean switching.

use std::f32::consts::PI;

#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn lowpass(sample_rate: f32, cutoff_hz: f32, q: f32) -> Self {
        let fc = cutoff_hz.clamp(20.0, sample_rate * 0.45);
        let w0 = 2.0 * PI * fc / sample_rate;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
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

    fn highpass(sample_rate: f32, cutoff_hz: f32, q: f32) -> Self {
        let fc = cutoff_hz.clamp(20.0, sample_rate * 0.45);
        let w0 = 2.0 * PI * fc / sample_rate;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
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
    fn process(&mut self, x: f32) -> f32 {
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

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct VadFrameResult {
    pub is_speech: bool,
    pub score: f32,
    pub rms_db: f32,
    pub voice_ratio: f32,
    pub zcr: f32,
}

pub struct SpeechVad {
    sample_rate: f32,
    frame_len: usize,
    frame_pos: usize,

    // Band filters (all pure f32, zero allocations)
    low_lp: Biquad,
    voice_hp: Biquad,
    voice_lp: Biquad,
    high_hp: Biquad,

    // Per-frame accumulators
    energy_total: f64,
    energy_low: f64,
    energy_voice: f64,
    energy_high: f64,
    prev_voice_sample: f32,
    zero_crossings: u32,

    // Adaptive tracking state across frames
    noise_floor_db: f32,
    smoothed_score: f32,
    prev_voice_db: f32,
    modulation_ewma: f32,
    is_speech: bool,
    speech_confirm_frames: u32,

    // Latest result
    last_result: VadFrameResult,
}

impl SpeechVad {
    pub fn new(sample_rate: u32) -> Self {
        let sr = (sample_rate.max(8000)) as f32;
        let frame_len = ((sr * 0.020) as usize).max(160); // 20 ms frames
        Self {
            sample_rate: sr,
            frame_len,
            frame_pos: 0,
            low_lp: Biquad::lowpass(sr, 250.0, 0.707),
            voice_hp: Biquad::highpass(sr, 300.0, 0.707),
            voice_lp: Biquad::lowpass(sr, 3400.0, 0.707),
            high_hp: Biquad::highpass(sr, 3800.0, 0.707),
            energy_total: 0.0,
            energy_low: 0.0,
            energy_voice: 0.0,
            energy_high: 0.0,
            prev_voice_sample: 0.0,
            zero_crossings: 0,
            noise_floor_db: -58.0,
            smoothed_score: 0.0,
            prev_voice_db: -60.0,
            modulation_ewma: 0.0,
            is_speech: false,
            speech_confirm_frames: 0,
            last_result: VadFrameResult {
                is_speech: false,
                score: 0.0,
                rms_db: -90.0,
                voice_ratio: 0.0,
                zcr: 0.0,
            },
        }
    }

    pub fn reset(&mut self) {
        self.low_lp.reset();
        self.voice_hp.reset();
        self.voice_lp.reset();
        self.high_hp.reset();
        self.frame_pos = 0;
        self.energy_total = 0.0;
        self.energy_low = 0.0;
        self.energy_voice = 0.0;
        self.energy_high = 0.0;
        self.prev_voice_sample = 0.0;
        self.zero_crossings = 0;
        self.smoothed_score = 0.0;
        self.modulation_ewma = 0.0;
        self.is_speech = false;
        self.speech_confirm_frames = 0;
    }

    #[cfg(test)]
    pub fn last_result(&self) -> VadFrameResult {
        self.last_result
    }

    /// Feed a mono sample in `[-1.0, 1.0]`. Returns `Some(result)` each 20 ms frame.
    #[inline]
    pub fn push_sample(&mut self, sample: f32, sensitivity: f32) -> Option<VadFrameResult> {
        let x = if sample.is_finite() { sample.clamp(-2.0, 2.0) } else { 0.0 };

        let low = self.low_lp.process(x);
        let voice = self.voice_lp.process(self.voice_hp.process(x));
        let high = self.high_hp.process(x);

        self.energy_total += (x * x) as f64;
        self.energy_low += (low * low) as f64;
        self.energy_voice += (voice * voice) as f64;
        self.energy_high += (high * high) as f64;

        if (voice >= 0.0) != (self.prev_voice_sample >= 0.0) && (voice - self.prev_voice_sample).abs() > 1e-4 {
            self.zero_crossings += 1;
        }
        self.prev_voice_sample = voice;

        self.frame_pos += 1;
        if self.frame_pos >= self.frame_len {
            let res = self.finalize_frame(sensitivity);
            return Some(res);
        }
        None
    }

    /// Process an interleaved `f32` audio block.
    /// If `center_index` is provided (e.g., 5.1 surround), dialogue on the center channel
    /// is emphasized while still checking the full mix for stereo/monologue scenes.
    pub fn process_f32_interleaved(
        &mut self,
        samples: &[f32],
        channels: usize,
        center_index: Option<usize>,
        sensitivity: f32,
    ) -> Option<VadFrameResult> {
        let ch = channels.max(1);
        let mut latest = None;
        for frame in samples.chunks_exact(ch) {
            let mono = downmix_frame_f32(frame, center_index);
            if let Some(r) = self.push_sample(mono, sensitivity) {
                latest = Some(r);
            }
        }
        latest
    }

    /// Process an interleaved `i16` PCM audio block.
    #[allow(dead_code)]
    pub fn process_i16_interleaved(
        &mut self,
        samples: &[i16],
        channels: usize,
        center_index: Option<usize>,
        sensitivity: f32,
    ) -> Option<VadFrameResult> {
        let ch = channels.max(1);
        let scale = 1.0 / 32768.0;
        let mut latest = None;
        for frame in samples.chunks_exact(ch) {
            let mono = match center_index {
                Some(ci) if ci < ch => {
                    let c = frame[ci] as f32 * scale;
                    let mut others = 0.0f32;
                    for (i, &s) in frame.iter().enumerate() {
                        if i != ci {
                            others += s as f32 * scale;
                        }
                    }
                    let rest = if ch > 1 { others / (ch - 1) as f32 } else { 0.0 };
                    0.78 * c + 0.22 * rest
                }
                _ => {
                    let sum: f32 = frame.iter().map(|&s| s as f32 * scale).sum();
                    sum / ch as f32
                }
            };
            if let Some(r) = self.push_sample(mono, sensitivity) {
                latest = Some(r);
            }
        }
        latest
    }

    /// Process an interleaved `i32` PCM audio block.
    #[allow(dead_code)]
    pub fn process_i32_interleaved(
        &mut self,
        samples: &[i32],
        channels: usize,
        center_index: Option<usize>,
        sensitivity: f32,
    ) -> Option<VadFrameResult> {
        let ch = channels.max(1);
        let scale = 1.0 / 2_147_483_648.0;
        let mut latest = None;
        for frame in samples.chunks_exact(ch) {
            let mono = match center_index {
                Some(ci) if ci < ch => {
                    let c = frame[ci] as f32 * scale;
                    let mut others = 0.0f32;
                    for (i, &s) in frame.iter().enumerate() {
                        if i != ci {
                            others += s as f32 * scale;
                        }
                    }
                    let rest = if ch > 1 { others / (ch - 1) as f32 } else { 0.0 };
                    0.78 * c + 0.22 * rest
                }
                _ => {
                    let sum: f32 = frame.iter().map(|&s| s as f32 * scale).sum();
                    sum / ch as f32
                }
            };
            if let Some(r) = self.push_sample(mono, sensitivity) {
                latest = Some(r);
            }
        }
        latest
    }

    fn finalize_frame(&mut self, sensitivity: f32) -> VadFrameResult {
        let n = self.frame_len as f64;
        let rms = (self.energy_total / n).sqrt() as f32;
        let rms_voice = (self.energy_voice / n).sqrt() as f32;
        let rms_db = if rms > 1e-6 { 20.0 * rms.log10() } else { -90.0 };
        let voice_db = if rms_voice > 1e-6 { 20.0 * rms_voice.log10() } else { -90.0 };

        let band_sum = self.energy_low + self.energy_voice + self.energy_high + 1e-12;
        let voice_ratio = (self.energy_voice / band_sum) as f32;
        let high_ratio = (self.energy_high / band_sum) as f32;
        let low_ratio = (self.energy_low / band_sum) as f32;
        let zcr = self.zero_crossings as f32 / self.frame_len as f32;

        // Reset frame accumulators
        self.frame_pos = 0;
        self.energy_total = 0.0;
        self.energy_low = 0.0;
        self.energy_voice = 0.0;
        self.energy_high = 0.0;
        self.zero_crossings = 0;

        // Update adaptive noise floor: fast drop on quiet frames, slow rise on steady noise
        let clamped_db = rms_db.clamp(-85.0, -5.0);
        if clamped_db < self.noise_floor_db {
            self.noise_floor_db = 0.85 * self.noise_floor_db + 0.15 * clamped_db;
        } else if clamped_db < self.noise_floor_db + 12.0 {
            self.noise_floor_db = 0.996 * self.noise_floor_db + 0.004 * clamped_db;
        }
        // Keep floor in a realistic movie dynamic range
        self.noise_floor_db = self.noise_floor_db.clamp(-75.0, -28.0);

        let snr_db = voice_db - self.noise_floor_db;

        // Track syllabic modulation (delta in voice-band energy between frames)
        let db_delta = (voice_db - self.prev_voice_db).abs().min(20.0);
        self.prev_voice_db = voice_db;
        self.modulation_ewma = 0.88 * self.modulation_ewma + 0.12 * db_delta;

        // Absolute quiet gate (sensitivity maps 0.1 -> -36 dB, 0.5 -> -46 dB, 1.0 -> -56 dB)
        let sens = sensitivity.clamp(0.1, 1.0);
        let min_voice_db = -34.0 - sens * 22.0;

        let energy_score = if voice_db < min_voice_db {
            0.0
        } else {
            let abs_s = ((voice_db - min_voice_db) / 14.0).clamp(0.0, 1.0);
            let snr_s = ((snr_db - 2.0) / 12.0).clamp(0.0, 1.0);
            abs_s * (0.45 + 0.55 * snr_s)
        };

        // Spectral speech score: human speech concentrates heavily in 300-3400 Hz
        let spectral_score = if voice_ratio >= 0.42 {
            ((voice_ratio - 0.30) / 0.42).clamp(0.0, 1.0)
        } else {
            ((voice_ratio - 0.18) / 0.32).clamp(0.0, 0.55)
        };

        // Penalize bass-heavy explosions / rumbles and high-frequency hiss / rain
        let non_speech_penalty = ((low_ratio - 0.55).max(0.0) * 0.9 + (high_ratio - 0.38).max(0.0) * 1.1)
            .clamp(0.0, 0.65);

        // Zero-crossing rate typical of speech in the 300-3400 Hz band
        // (normalized to sample rate so 44.1kHz and 48kHz behave identically)
        let zcr_hz = zcr * self.sample_rate * 0.5;
        let zcr_score = if (160.0..=3200.0).contains(&zcr_hz) {
            1.0
        } else if (80.0..=4200.0).contains(&zcr_hz) {
            0.55
        } else {
            0.15
        };

        // Syllabic modulation gently distinguishes speech from flat steady tones/drones
        let mod_bonus = if self.modulation_ewma > 1.2 && self.modulation_ewma < 10.0 {
            1.0
        } else if self.modulation_ewma <= 0.35 {
            0.65 // very flat steady drone/hum
        } else {
            0.85
        };

        let raw_score = (energy_score * (0.55 * spectral_score + 0.45 * zcr_score) * mod_bonus
            - non_speech_penalty * 0.35)
            .clamp(0.0, 1.0);

        // Smooth attack, gentler release so dialogue stays connected through brief consonant/breath dips.
        let alpha = if raw_score > self.smoothed_score { 0.35 } else { 0.12 };
        self.smoothed_score += alpha * (raw_score - self.smoothed_score);

        // Hysteresis thresholds adjusted by user sensitivity
        let onset = (0.56 - sens * 0.28).clamp(0.24, 0.52);
        let offset = (onset - 0.14).max(0.10);

        if !self.is_speech {
            if self.smoothed_score >= onset {
                self.speech_confirm_frames += 1;
                // Require 5 consecutive frames (100 ms) so clicks/clinks/footsteps don't trigger slowdown
                if self.speech_confirm_frames >= 5 {
                    self.is_speech = true;
                    self.speech_confirm_frames = 0;
                }
            } else {
                self.speech_confirm_frames = 0;
            }
        } else if self.smoothed_score < offset {
            self.is_speech = false;
            self.speech_confirm_frames = 0;
        }

        let res = VadFrameResult {
            is_speech: self.is_speech,
            score: self.smoothed_score,
            rms_db,
            voice_ratio,
            zcr,
        };
        self.last_result = res;
        res
    }
}

#[inline]
fn downmix_frame_f32(frame: &[f32], center_index: Option<usize>) -> f32 {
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
        _ => {
            let sum: f32 = frame.iter().sum();
            sum / ch as f32
        }
    }
}

/// Computes the interleaved sample index of `AOUT_CHAN_CENTER` inside VLC's
/// `audio_format_t.i_physical_channels` bitmap using VLC 3.0's exact
/// `pi_vlc_chan_order_wg4` order (`vlc_aout.h`).
pub fn detect_center_channel_index(physical_channels: u16, channels: usize) -> Option<usize> {
    const WG4_ORDER: [u16; 9] = [
        0x0002, // AOUT_CHAN_LEFT
        0x0004, // AOUT_CHAN_RIGHT
        0x0100, // AOUT_CHAN_MIDDLELEFT
        0x0200, // AOUT_CHAN_MIDDLERIGHT
        0x0020, // AOUT_CHAN_REARLEFT
        0x0040, // AOUT_CHAN_REARRIGHT
        0x0010, // AOUT_CHAN_REARCENTER
        0x0001, // AOUT_CHAN_CENTER
        0x1000, // AOUT_CHAN_LFE
    ];
    if channels < 3 || (physical_channels & 0x0001) == 0 {
        return None;
    }
    let mut idx = 0usize;
    for &bit in &WG4_ORDER {
        if (physical_channels & bit) != 0 {
            if bit == 0x0001 {
                return (idx < channels).then_some(idx);
            }
            idx += 1;
        }
    }
    None
}
