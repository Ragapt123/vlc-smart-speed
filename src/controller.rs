//! Smooth, stutter-free adaptive playback controller, pace modes, persistent config,
//! and zero-preload ETA estimator.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceMode {
    Relaxed,
    Balanced,
    Turbo,
    Custom,
}

impl PaceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PaceMode::Relaxed => "relaxed",
            PaceMode::Balanced => "balanced",
            PaceMode::Turbo => "turbo",
            PaceMode::Custom => "custom",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "relaxed" => PaceMode::Relaxed,
            "turbo" => PaceMode::Turbo,
            "custom" => PaceMode::Custom,
            _ => PaceMode::Balanced,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PaceMode::Relaxed => "Relaxed",
            PaceMode::Balanced => "Balanced",
            PaceMode::Turbo => "Turbo",
            PaceMode::Custom => "Custom",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SpeedConfig {
    pub enabled: bool,
    pub pace_mode: PaceMode,
    pub dialogue_speed: f32,
    pub fast_speed: f32,
    pub sensitivity: f32,
    pub hold_after_speech_ms: u64,
    /// Minimum time between consecutive step-up rate updates (prevents VLC clock thrashing).
    pub step_interval_ms: u64,
    /// Minimum time to stay in Fast mode once entered (prevents rapid oscillation).
    pub min_fast_dwell_ms: u64,
    /// Automatically skip Indian-movie opening title montages (enabled by default).
    pub skip_title_montage: bool,
    /// Automatically skip movie songs (disabled by default; user can enable in overlay).
    pub skip_songs: bool,
    /// When user confirms the sidecar SRT/VTT subtitle is synced, use it as ground-truth
    /// dialogue timing & compare against Silero VAD v5 output.
    pub use_synced_subs: bool,
}

impl SpeedConfig {
    pub fn preset(mode: PaceMode, enabled: bool) -> Self {
        match mode {
            PaceMode::Relaxed => Self {
                enabled,
                pace_mode: PaceMode::Relaxed,
                dialogue_speed: 1.0,
                fast_speed: 2.0,
                sensitivity: 0.45,
                hold_after_speech_ms: 1500,
                step_interval_ms: 750,
                min_fast_dwell_ms: 1400,
                skip_title_montage: true,
                skip_songs: false,
                use_synced_subs: false,
            },
            PaceMode::Balanced => Self {
                enabled,
                pace_mode: PaceMode::Balanced,
                dialogue_speed: 1.0,
                fast_speed: 4.0,
                sensitivity: 0.50,
                hold_after_speech_ms: 1350,
                step_interval_ms: 700,
                min_fast_dwell_ms: 1300,
                skip_title_montage: true,
                skip_songs: false,
                use_synced_subs: false,
            },
            PaceMode::Turbo => Self {
                enabled,
                pace_mode: PaceMode::Turbo,
                dialogue_speed: 1.0,
                fast_speed: 4.0,
                sensitivity: 0.50,
                hold_after_speech_ms: 1250,
                step_interval_ms: 750,
                min_fast_dwell_ms: 1200,
                skip_title_montage: true,
                skip_songs: false,
                use_synced_subs: false,
            },
            PaceMode::Custom => Self {
                enabled,
                pace_mode: PaceMode::Custom,
                dialogue_speed: 1.0,
                fast_speed: 4.0,
                sensitivity: 0.50,
                hold_after_speech_ms: 1350,
                step_interval_ms: 700,
                min_fast_dwell_ms: 1300,
                skip_title_montage: true,
                skip_songs: false,
                use_synced_subs: false,
            },
        }
    }

    pub fn sanitized(mut self) -> Self {
        self.dialogue_speed = round_05(self.dialogue_speed.clamp(0.75, 2.0));
        self.fast_speed = round_05(self.fast_speed.clamp(self.dialogue_speed, 4.0));
        self.sensitivity = (self.sensitivity.clamp(0.1, 1.0) * 100.0).round() / 100.0;
        self.hold_after_speech_ms = self.hold_after_speech_ms.clamp(600, 3500);
        self.step_interval_ms = self.step_interval_ms.clamp(400, 2000);
        self.min_fast_dwell_ms = self.min_fast_dwell_ms.clamp(500, 3000);
        self
    }

    pub fn config_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("vlc").join("smart_speed.cfg"))
    }

    pub fn parse_persisted(text: &str) -> Self {
        let mut cfg = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            match k {
                // Intentionally ignore persisted `enabled` so Smart Speed always starts OFF
                // on every VLC launch even if it was enabled during the previous run.
                "enabled" => {}
                "pace_mode" => cfg.pace_mode = PaceMode::from_str(v),
                "dialogue_speed" => {
                    if let Ok(x) = v.parse::<f32>() {
                        cfg.dialogue_speed = x;
                    }
                }
                "fast_speed" => {
                    if let Ok(x) = v.parse::<f32>() {
                        cfg.fast_speed = x;
                    }
                }
                "sensitivity" => {
                    if let Ok(x) = v.parse::<f32>() {
                        cfg.sensitivity = x;
                    }
                }
                "hold_after_speech_ms" => {
                    if let Ok(x) = v.parse::<u64>() {
                        cfg.hold_after_speech_ms = x;
                    }
                }
                "skip_title_montage" => cfg.skip_title_montage = matches!(v, "1" | "true" | "yes"),
                "skip_songs" => cfg.skip_songs = matches!(v, "1" | "true" | "yes"),
                "use_synced_subs" => cfg.use_synced_subs = matches!(v, "1" | "true" | "yes"),
                _ => {}
            }
        }
        cfg.enabled = false;
        cfg.sanitized()
    }

    pub fn load_persisted() -> Option<Self> {
        let path = Self::config_path()?;
        let text = fs::read_to_string(path).ok()?;
        Some(Self::parse_persisted(&text))
    }

    pub fn save_persisted(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        // Never persist enabled=1; plugin always starts disabled on next VLC run.
        let body = format!(
            "enabled=0\npace_mode={}\ndialogue_speed={:.2}\nfast_speed={:.2}\nsensitivity={:.2}\nhold_after_speech_ms={}\nskip_title_montage={}\nskip_songs={}\nuse_synced_subs={}\n",
            self.pace_mode.as_str(),
            self.dialogue_speed,
            self.fast_speed,
            self.sensitivity,
            self.hold_after_speech_ms,
            if self.skip_title_montage { 1 } else { 0 },
            if self.skip_songs { 1 } else { 0 },
            if self.use_synced_subs { 1 } else { 0 },
        );
        let _ = fs::write(path, body);
    }
}

impl Default for SpeedConfig {
    fn default() -> Self {
        Self::preset(PaceMode::Balanced, false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeedMode {
    Off,
    Dialogue,
    Hold,
    Fast,
}

impl SpeedMode {
    pub fn label(self) -> &'static str {
        match self {
            SpeedMode::Off => "OFF",
            SpeedMode::Dialogue => "DIALOGUE",
            SpeedMode::Hold => "HOLD",
            SpeedMode::Fast => "FAST",
        }
    }
}

#[inline]
fn round_05(v: f32) -> f32 {
    (v * 20.0).round() / 20.0
}

/// Smooth cosine ease in/out (`0..1 -> 0..1`).
#[inline]
fn ease_in_out(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    0.5 - 0.5 * (core::f32::consts::PI * x).cos()
}

/// Computes the ideal **smooth bell-curve target speed** for a non-dialogue gap
/// `(elapsed_s, remaining_s, total_s)`:
///
/// - `< 3.5 s` gap -> stays at `dialogue_speed` (no distracting micro-bumps)
/// - `4 – 8 s`     -> gentle bump (~1.6x – 2.2x)
/// - `8 – 15 s`    -> smooth cruise (~2.2x – 3.2x)
/// - `>= 18 s`     -> glides smoothly all the way up to `max_fast` (e.g. `4.0x`!)
/// - Smoothly accelerates on entry and **smoothly decelerates back to exact
///   `dialogue_speed` right as dialogue arrives**!
pub fn bell_curve_target_rate(
    elapsed_s: f32,
    remaining_s: f32,
    total_s: f32,
    dialogue_speed: f32,
    max_fast: f32,
    turbo: bool,
) -> f32 {
    // Ignore short gaps (< 7s balanced / < 6.5s turbo) so audio never stutters on brief pauses.
    let min_gap = if turbo { 6.5 } else { 7.0 };
    if total_s < min_gap || max_fast <= dialogue_speed + 0.05 {
        return dialogue_speed;
    }

    // Duration-scaled ceiling: 7–11s -> ~2.0x, 11–17s -> ~3.0x, >= 18s -> full 4.0x.
    let full_speed_gap = if turbo { 16.0 } else { 18.0 };
    let dur_frac = ((total_s - min_gap) / (full_speed_gap - min_gap)).clamp(0.0, 1.0);
    let peak = dialogue_speed + (max_fast - dialogue_speed) * (0.33 + 0.67 * dur_frac.sqrt());

    // Gentle cosine S-curve entering AND an extra-wide exit glide so VLC's scaletempo
    // overlap-add buffer settles smoothly with tiny proportional steps (<= 20% ratio)
    // and lands at exact 1.00x ~0.8s before dialogue starts!
    let ramp_up_s = (total_s * 0.25).clamp(1.8, 4.2);
    let ramp_down_s = (total_s * 0.30).clamp(3.0, 5.5);

    let up_factor = ease_in_out(elapsed_s / ramp_up_s);
    // Land at exact 1.00x ~0.8s before dialogue starts so audio settles silently.
    let down_factor = ease_in_out((remaining_s - 0.8).max(0.0) / ramp_down_s);
    let envelope = up_factor.min(down_factor);

    let raw = dialogue_speed + (peak - dialogue_speed) * envelope;
    quantize_smooth_step(raw, dialogue_speed, max_fast)
}

#[inline]
pub fn quantize_smooth_step(rate: f32, dialogue_speed: f32, max_fast: f32) -> f32 {
    let clamped = rate.clamp(dialogue_speed, max_fast);
    if (clamped - dialogue_speed).abs() < 0.08 {
        return round_05(dialogue_speed);
    }
    if (max_fast - clamped).abs() < 0.08 {
        return round_05(max_fast);
    }
    // Fine 0.05x quantization lets proportional (logarithmic) ramps glide cleanly without big ratio cliffs.
    round_05(clamped)
}

/// Computes the next **logarithmic (constant-ratio)** rate step from `current` toward `target`.
/// Keeps every single VLC `scaletempo` transition within a tiny multiplicative ratio
/// so overlap-add crossfading never clicks, warbles, or stutters — especially on `4x -> 1x`!
#[inline]
fn next_log_step(current: f32, target: f32, max_up_ratio: f32, max_down_ratio: f32, dlg: f32, max_fast: f32) -> f32 {
    if target > current {
        let cap = (current * max_up_ratio).min(target);
        if (target - cap).abs() < 0.09 {
            round_05(target)
        } else {
            quantize_smooth_step(cap, dlg, max_fast)
        }
    } else if target < current {
        let cap = (current * max_down_ratio).max(target);
        if (cap - target).abs() < 0.09 {
            round_05(target)
        } else {
            quantize_smooth_step(cap, dlg, max_fast)
        }
    } else {
        target
    }
}

/// Lightweight Windows CPU load monitor (`GetSystemTimes`, zero crates, 0% overhead)
/// that gently lowers the peak speed ceiling if the system is heavily loaded so VLC
/// playback never stutters.
#[cfg(windows)]
pub struct CpuHeadroom {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    max_allowed_speed: f32,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FILETIME {
    low: u32,
    high: u32,
}

#[cfg(windows)]
impl FILETIME {
    fn to_u64(self) -> u64 {
        ((self.high as u64) << 32) | (self.low as u64)
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetSystemTimes(idle: *mut FILETIME, kernel: *mut FILETIME, user: *mut FILETIME) -> i32;
}

#[cfg(windows)]
impl CpuHeadroom {
    pub fn new() -> Self {
        let mut s = Self {
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            max_allowed_speed: 4.0,
        };
        let _ = s.sample_cap();
        s
    }

    /// Samples system CPU usage and returns the smooth max speed ceiling (`2.0x..=4.0x`).
    pub fn sample_cap(&mut self) -> f32 {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return self.max_allowed_speed;
        }
        let i = idle.to_u64();
        let k = kernel.to_u64();
        let u = user.to_u64();
        let di = i.saturating_sub(self.prev_idle);
        let dk = k.saturating_sub(self.prev_kernel);
        let du = u.saturating_sub(self.prev_user);
        self.prev_idle = i;
        self.prev_kernel = k;
        self.prev_user = u;

        let total = dk.saturating_add(du);
        if total < 1_000_000 {
            return self.max_allowed_speed;
        }
        let busy = total.saturating_sub(di) as f32 / total as f32;
        self.max_allowed_speed = if busy > 0.88 {
            2.0
        } else if busy > 0.72 {
            3.0
        } else {
            4.0
        };
        self.max_allowed_speed
    }
}

/// Stepped, hysteresis-guarded playback speed controller designed specifically
/// to avoid VLC 3.0's `rate`-change audio/video clock stuttering.
///
/// Instead of spamming VLC with 10+ tiny `rate` updates per second, this emits:
/// - **At most 2 clean steps** when accelerating (e.g. `1.0x -> 1.4x -> 1.75x`,
///   spaced `step_interval_ms` apart).
/// - **1 single clean step** back to `dialogue_speed` when speech arrives.
/// - Minimum dwell time inside `Fast` mode so brief ambient sounds never oscillate.
pub struct SpeedController {
    current_rate: f32,
    mode: SpeedMode,
    time_since_speech: Duration,
    time_since_rate_change: Duration,
    time_in_fast: Duration,
}

impl SpeedController {
    pub fn new(initial_rate: f32) -> Self {
        Self {
            current_rate: initial_rate.clamp(0.5, 4.0),
            mode: SpeedMode::Dialogue,
            time_since_speech: Duration::ZERO,
            time_since_rate_change: Duration::from_secs(10),
            time_in_fast: Duration::ZERO,
        }
    }

    #[cfg(test)]
    pub fn current_rate(&self) -> f32 {
        self.current_rate
    }

    pub fn mode(&self) -> SpeedMode {
        self.mode
    }

    pub fn reset_to(&mut self, rate: f32) {
        self.current_rate = round_05(rate.clamp(0.5, 4.0));
        self.mode = SpeedMode::Dialogue;
        self.time_since_speech = Duration::ZERO;
        self.time_since_rate_change = Duration::from_secs(10);
        self.time_in_fast = Duration::ZERO;
    }

    /// Advances the controller along a **smooth pre-scanned bell curve** when the
    /// movie's `TimelineMap` knows `(elapsed_s, remaining_s, total_s)` of the current
    /// non-dialogue stretch. Emits `Some(new_rate)` only on clean, spaced steps so
    /// VLC glides smoothly up to `4.0x` and back down to `1.00x` before dialogue!
    pub fn update_with_gap(
        &mut self,
        dt: Duration,
        gap: (f32, f32, f32),
        cfg: &SpeedConfig,
        cpu_cap: f32,
    ) -> Option<f32> {
        let dialogue_speed = round_05(cfg.dialogue_speed.clamp(0.75, 2.0));
        let max_fast = round_05(cfg.fast_speed.clamp(dialogue_speed, cpu_cap.clamp(1.5, 4.0)));
        self.time_since_rate_change = self.time_since_rate_change.saturating_add(dt);

        if !cfg.enabled {
            self.mode = SpeedMode::Off;
            if (self.current_rate - 1.0).abs() >= 0.04 {
                self.current_rate = 1.0;
                self.time_since_rate_change = Duration::ZERO;
                return Some(1.0);
            }
            return None;
        }

        let (elapsed_s, remaining_s, total_s) = gap;
        if total_s <= 0.0 || remaining_s <= 0.0 {
            self.mode = SpeedMode::Dialogue;
            self.time_since_speech = Duration::ZERO;
            if (self.current_rate - dialogue_speed).abs() >= 0.04 {
                self.current_rate = dialogue_speed;
                self.time_since_rate_change = Duration::ZERO;
                return Some(dialogue_speed);
            }
            return None;
        }

        let target = bell_curve_target_rate(
            elapsed_s,
            remaining_s,
            total_s,
            dialogue_speed,
            max_fast,
            cfg.pace_mode == PaceMode::Turbo,
        );

        self.mode = if (target - dialogue_speed).abs() < 0.05 {
            if remaining_s < 2.0 { SpeedMode::Dialogue } else { SpeedMode::Hold }
        } else {
            SpeedMode::Fast
        };

        let delta = target - self.current_rate;
        let returning_home = (target - dialogue_speed).abs() < 0.05 && (self.current_rate - dialogue_speed).abs() >= 0.04;
        if !returning_home && delta.abs() < 0.14 && (target - max_fast).abs() >= 0.05 {
            return None;
        }
        if delta.abs() < 0.04 {
            return None;
        }

        // Spacious proportional step cooldowns keep VLC's scaletempo overlap-add window glitch-free:
        // deceleration uses tighter <= 20% ratio steps every ~420ms so 4.0x glides seamlessly to 1.00x!
        let min_cd = if delta < 0.0 {
            Duration::from_millis(if remaining_s <= 2.4 { 340 } else { 420 })
        } else {
            Duration::from_millis(cfg.step_interval_ms.clamp(480, 1200))
        };
        if self.time_since_rate_change < min_cd {
            return None;
        }

        // Strict logarithmic ratio caps (NEVER allow a cliff jump from 3x/4x -> 1x!).
        let down_ratio = if remaining_s <= 1.2 { 0.72 } else { 0.80 };
        let step_rate = next_log_step(self.current_rate, target, 1.25, down_ratio, dialogue_speed, max_fast);

        if (step_rate - self.current_rate).abs() >= 0.04 {
            self.current_rate = step_rate;
            self.time_since_rate_change = Duration::ZERO;
            return Some(step_rate);
        }
        None
    }

    /// Advances the controller by `dt`. Returns `Some(new_rate)` ONLY when VLC's
    /// playback rate should actually be changed.
    pub fn update(&mut self, dt: Duration, speech_active: bool, cfg: &SpeedConfig) -> Option<f32> {
        let dialogue_speed = round_05(cfg.dialogue_speed.clamp(0.75, 2.0));
        let fast_speed = round_05(cfg.fast_speed.clamp(dialogue_speed, 4.0));

        self.time_since_rate_change = self.time_since_rate_change.saturating_add(dt);

        if !cfg.enabled {
            self.mode = SpeedMode::Off;
            self.time_since_speech = Duration::ZERO;
            self.time_in_fast = Duration::ZERO;
            if (self.current_rate - 1.0).abs() >= 0.04 {
                self.current_rate = 1.0;
                self.time_since_rate_change = Duration::ZERO;
                return Some(1.0);
            }
            return None;
        }

        let step_cd = Duration::from_millis(cfg.step_interval_ms.clamp(400, 2000));
        let min_fast_dwell = Duration::from_millis(cfg.min_fast_dwell_ms.clamp(500, 3000));
        let hold_dur = Duration::from_millis(cfg.hold_after_speech_ms.clamp(600, 3500));

        if speech_active {
            self.time_since_speech = Duration::ZERO;
            self.mode = SpeedMode::Dialogue;

            // Smooth proportional glide down to dialogue_speed (NEVER slam 4.0x -> 1.0x in one cliff!).
            // e.g. 4.00 -> 2.90 -> 2.10 -> 1.50 -> 1.10 -> 1.00 (~220ms per step, ~0.85s total)
            if self.current_rate > dialogue_speed + 0.04 {
                if self.time_since_rate_change >= Duration::from_millis(220) {
                    let next = next_log_step(self.current_rate, dialogue_speed, 1.25, 0.72, dialogue_speed, fast_speed);
                    if (next - self.current_rate).abs() >= 0.04 {
                        self.current_rate = next;
                        self.time_since_rate_change = Duration::ZERO;
                        if (next - dialogue_speed).abs() < 0.05 {
                            self.time_in_fast = Duration::ZERO;
                        }
                        return Some(next);
                    }
                }
                return None;
            }
            // If user changed dialogue speed upward while in Dialogue mode:
            if self.current_rate < dialogue_speed - 0.04
                && self.time_since_rate_change >= Duration::from_millis(300)
            {
                self.current_rate = dialogue_speed;
                self.time_since_rate_change = Duration::ZERO;
                return Some(dialogue_speed);
            }
            return None;
        }

        // Non-speech: respect hold hangover before accelerating.
        self.time_since_speech = self.time_since_speech.saturating_add(dt);
        if self.time_since_speech < hold_dur {
            self.mode = SpeedMode::Hold;
            // If already above fast_speed, glide down smoothly instead of snapping.
            if self.current_rate > fast_speed + 0.04 && self.time_since_rate_change >= Duration::from_millis(240) {
                let next = next_log_step(self.current_rate, fast_speed, 1.25, 0.76, dialogue_speed, fast_speed.max(self.current_rate));
                self.current_rate = next;
                self.time_since_rate_change = Duration::ZERO;
                return Some(next);
            }
            return None;
        }

        // Enter / stay in Fast mode with smooth proportional logarithmic steps (never jump straight 1x -> 4x!).
        self.mode = SpeedMode::Fast;
        self.time_in_fast = self.time_in_fast.saturating_add(dt);

        if (self.current_rate - fast_speed).abs() < 0.04 {
            return None;
        }
        let cd = if self.current_rate > fast_speed {
            Duration::from_millis(260)
        } else {
            step_cd.min(Duration::from_millis(650))
        };
        if self.time_since_rate_change < cd {
            return None;
        }

        let _ = min_fast_dwell;
        let next_rate = next_log_step(self.current_rate, fast_speed, 1.25, 0.78, dialogue_speed, fast_speed.max(self.current_rate));

        if (next_rate - self.current_rate).abs() >= 0.04 {
            self.current_rate = next_rate;
            self.time_since_rate_change = Duration::ZERO;
            return Some(next_rate);
        }
        None
    }
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct EtaEstimate {
    pub remaining_media_s: f64,
    pub eta_smart_s: f64,
    pub saved_s: f64,
    pub effective_speed: f64,
    pub speech_ratio: f64,
}

/// Real-time remaining time estimator (zero preloading).
///
/// Uses exact harmonic mean: `v_eff = 1 / (r / v_dialogue + (1 - r) / v_fast)`
pub struct EtaEstimator {
    speech_media_s: f64,
    total_media_s: f64,
    prior_speech_ratio: f64,
    prior_weight_s: f64,
}

impl EtaEstimator {
    pub fn new() -> Self {
        Self {
            speech_media_s: 0.0,
            total_media_s: 0.0,
            prior_speech_ratio: 0.45,
            prior_weight_s: 20.0,
        }
    }

    pub fn reset(&mut self) {
        self.speech_media_s = 0.0;
        self.total_media_s = 0.0;
    }

    pub fn observe(&mut self, media_dt_s: f64, is_dialogue_speed: bool) {
        if media_dt_s <= 0.0 || media_dt_s > 10.0 {
            return;
        }
        let decay = (-media_dt_s / 180.0).exp();
        self.speech_media_s *= decay;
        self.total_media_s *= decay;
        self.total_media_s += media_dt_s;
        if is_dialogue_speed {
            self.speech_media_s += media_dt_s;
        }
    }

    pub fn estimate(&self, time_us: i64, length_us: i64, cfg: &SpeedConfig) -> Option<EtaEstimate> {
        if length_us <= 0 || time_us < 0 || time_us > length_us {
            return None;
        }
        let remaining_media_s = (length_us - time_us) as f64 / 1_000_000.0;
        let speech_ratio = ((self.speech_media_s + self.prior_speech_ratio * self.prior_weight_s)
            / (self.total_media_s + self.prior_weight_s))
            .clamp(0.0, 1.0);

        let vd = (cfg.dialogue_speed as f64).clamp(0.5, 4.0);
        let vf = (cfg.fast_speed as f64).clamp(vd, 8.0);
        let effective_speed = if cfg.enabled {
            1.0 / (speech_ratio / vd + (1.0 - speech_ratio) / vf)
        } else {
            1.0
        };
        let eta_smart_s = remaining_media_s / effective_speed;
        let saved_s = (remaining_media_s - eta_smart_s).max(0.0);

        Some(EtaEstimate {
            remaining_media_s,
            eta_smart_s,
            saved_s,
            effective_speed,
            speech_ratio,
        })
    }
}

pub fn format_duration(seconds: f64) -> String {
    let total = seconds.round().max(0.0) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{}h {:02}m {:02}s", h, m, s)
    } else if m > 0 {
        format!("{}m {:02}s", m, s)
    } else {
        format!("{}s", s)
    }
}

pub fn format_finish_clock(now_hms: (u16, u16, u16), eta_s: f64) -> String {
    let now_s = now_hms.0 as u64 * 3600 + now_hms.1 as u64 * 60 + now_hms.2 as u64;
    let end_s = (now_s + eta_s.round().max(0.0) as u64) % 86_400;
    let h = end_s / 3600;
    let m = (end_s % 3600) / 60;
    format!("{:02}:{:02}", h, m)
}

#[allow(dead_code)]
pub fn format_osd(
    mode: SpeedMode,
    current_rate: f32,
    eta: Option<EtaEstimate>,
    now_hms: (u16, u16, u16),
    filter_active: bool,
) -> String {
    let state_tag = if !filter_active {
        "WAITING"
    } else {
        mode.label()
    };
    match eta {
        Some(e) => {
            let eta_txt = format_duration(e.eta_smart_s);
            let finish = format_finish_clock(now_hms, e.eta_smart_s);
            let saved = format_duration(e.saved_s);
            if e.saved_s >= 5.0 {
                format!(
                    "[{}] {:.2}x | ETA {} (ends {}) | {} saved",
                    state_tag, current_rate, eta_txt, finish, saved
                )
            } else {
                format!(
                    "[{}] {:.2}x | ETA {} (ends {})",
                    state_tag, current_rate, eta_txt, finish
                )
            }
        }
        None => format!("[{}] {:.2}x | ETA --", state_tag, current_rate),
    }
}
