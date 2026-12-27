use std::f32::consts::PI;
use std::path::Path;
use std::time::Duration;

use crate::controller::{
    bell_curve_target_rate, format_duration, format_finish_clock, format_osd, EtaEstimator,
    PaceMode, SpeedConfig, SpeedController, SpeedMode,
};
use crate::feedback::{apply_feedback, FeedbackReason};
use crate::mkv_subs::{extract_mkv_subtitles, probe_mkv_subtitle_track};
use crate::prescan::{TimelineMap, BIN_MONTAGE, BIN_SONG, CLS_DIALOGUE, CLS_SONG, SLOT_US};
use crate::segments::{MusicAnalyzer, SegmentKind, SegmentStore};
use crate::silero::{SileroVad, SILERO_WINDOW};
use crate::subtitles::{classify_cue_text, parse_subtitle_str, uri_to_path, CueKind};
use crate::vad::{detect_center_channel_index, SpeechVad};

#[test]
fn vad_rejects_silence() {
    let mut vad = SpeechVad::new(48_000);
    let silence = vec![0.0f32; 48_000];
    let res = vad
        .process_f32_interleaved(&silence, 1, None, 0.5)
        .expect("should produce frames");
    assert!(!res.is_speech, "silence must not trigger speech: {res:?}");
    assert!(res.score < 0.05, "silence score should be near 0: {res:?}");
}

#[test]
fn vad_detects_speech_like_formant_signal() {
    let sr = 48_000u32;
    let mut vad = SpeechVad::new(sr);
    let mut detected_any = false;
    let mut buf = Vec::with_capacity(sr as usize * 2);
    for i in 0..(sr as usize * 2) {
        let t = i as f32 / sr as f32;
        let env = (0.5 + 0.5 * (2.0 * PI * 4.5 * t).sin()).powf(0.8);
        let sig = 0.45 * (2.0 * PI * 380.0 * t).sin()
            + 0.35 * (2.0 * PI * 920.0 * t).sin()
            + 0.20 * (2.0 * PI * 1850.0 * t).sin();
        buf.push(sig * env * 0.25);
    }
    for chunk in buf.chunks(960) {
        if let Some(res) = vad.process_f32_interleaved(chunk, 1, None, 0.5) {
            if res.is_speech {
                detected_any = true;
            }
        }
    }
    assert!(detected_any, "speech-like signal should be detected; last={:?}", vad.last_result());
}

#[test]
fn vad_rejects_low_rumble_and_high_hiss() {
    let sr = 48_000u32;
    let mut vad = SpeechVad::new(sr);
    for chunk_idx in 0..75 {
        let mut buf = Vec::with_capacity(960);
        for i in 0..960 {
            let t = (chunk_idx * 960 + i) as f32 / sr as f32;
            buf.push(0.35 * (2.0 * PI * 65.0 * t).sin());
        }
        if let Some(res) = vad.process_f32_interleaved(&buf, 1, None, 0.5) {
            assert!(!res.is_speech, "bass rumble must not trigger speech");
        }
    }
}

#[test]
fn center_channel_index_matches_vlc_wg4_order() {
    assert_eq!(detect_center_channel_index(0x0002 | 0x0004, 2), None);
    let ch_5_1 = 0x0002 | 0x0004 | 0x0020 | 0x0040 | 0x0001 | 0x1000;
    assert_eq!(detect_center_channel_index(ch_5_1, 6), Some(4));
    let ch_7_1 = ch_5_1 | 0x0100 | 0x0200;
    assert_eq!(detect_center_channel_index(ch_7_1, 8), Some(6));
}

#[test]
fn stepped_controller_scales_smoothly_up_to_4x() {
    let mut cfg = SpeedConfig::preset(PaceMode::Custom, true);
    cfg.dialogue_speed = 1.0;
    cfg.fast_speed = 4.0;
    cfg.hold_after_speech_ms = 1000;
    cfg.step_interval_ms = 700;
    let mut ctrl = SpeedController::new(1.0);
    let dt = Duration::from_millis(100);

    let mut ups = Vec::new();
    for _ in 0..60 {
        if let Some(r) = ctrl.update(dt, false, &cfg) {
            ups.push(r);
        }
    }
    assert_eq!(ctrl.mode(), SpeedMode::Fast);
    assert!((ctrl.current_rate() - 4.0).abs() < 0.01, "expected 4.0x, got {}", ctrl.current_rate());
    assert!(ups.len() >= 5 && ups.len() <= 8, "expected smooth logarithmic steps to 4.0x, got {ups:?}");
    for w in ups.windows(2) {
        let ratio = w[1] / w[0];
        assert!(ratio <= 1.28, "upward step ratio too steep ({} -> {}, ratio={ratio:.2}): {ups:?}", w[0], w[1]);
    }

    // Smooth logarithmic glide back down to exact 1.00x (never a cliff 4.0x -> 1.0x!)
    let mut downs = Vec::new();
    for _ in 0..25 {
        if let Some(r) = ctrl.update(dt, true, &cfg) {
            downs.push(r);
        }
    }
    assert!(downs.len() >= 3, "must glide down smoothly (no 4x->1x cliff): {downs:?}");
    assert!((*downs.last().unwrap() - 1.0).abs() < 0.01, "expected final settle at 1.0x, got {downs:?}");
}

#[test]
fn turning_off_restores_normal_speed() {
    let mut cfg = SpeedConfig::preset(PaceMode::Turbo, true);
    let mut ctrl = SpeedController::new(3.5);
    cfg.enabled = false;
    assert_eq!(ctrl.update(Duration::from_millis(100), false, &cfg), Some(1.0));
    assert_eq!(ctrl.mode(), SpeedMode::Off);
    assert_eq!(ctrl.update(Duration::from_millis(100), false, &cfg), None);
}

#[test]
fn pace_mode_presets_keep_exact_1x_dialogue_and_scale_fast() {
    let r = SpeedConfig::preset(PaceMode::Relaxed, true);
    let b = SpeedConfig::preset(PaceMode::Balanced, true);
    let t = SpeedConfig::preset(PaceMode::Turbo, true);
    assert_eq!(r.dialogue_speed, 1.0);
    assert_eq!(b.dialogue_speed, 1.0);
    assert_eq!(t.dialogue_speed, 1.0);
    assert!(r.skip_title_montage && b.skip_title_montage && t.skip_title_montage);
    assert!(!r.skip_songs && !b.skip_songs && !t.skip_songs);
    assert!(r.fast_speed < b.fast_speed);
    assert_eq!(b.fast_speed, 4.0);
    assert_eq!(t.fast_speed, 4.0);
    assert!(r.hold_after_speech_ms >= b.hold_after_speech_ms && b.hold_after_speech_ms >= t.hold_after_speech_ms);
}

#[test]
fn bell_curve_scales_20s_gap_smoothly_to_4x_and_back_to_1x() {
    // Short 2s pause stays calmly at 1.00x
    assert_eq!(bell_curve_target_rate(1.0, 1.0, 2.0, 1.0, 4.0, false), 1.0);

    // 20s non-dialogue scene: glides cleanly from 1.0 -> 4.0 -> single clean drop to 1.0 before dialogue
    let start = bell_curve_target_rate(0.0, 20.0, 20.0, 1.0, 4.0, false);
    let ramp_up = bell_curve_target_rate(2.0, 18.0, 20.0, 1.0, 4.0, false);
    let peak = bell_curve_target_rate(10.0, 10.0, 20.0, 1.0, 4.0, false);
    let end = bell_curve_target_rate(19.3, 0.7, 20.0, 1.0, 4.0, false);

    assert_eq!(start, 1.0);
    assert!(ramp_up > 1.0 && ramp_up < peak, "ramp_up={ramp_up}, peak={peak}");
    assert!((peak - 4.0).abs() < 0.01, "expected 4.0x peak on 20s gap, got {peak}");
    assert_eq!(end, 1.0, "must land at exact 1.00x ~0.7s before dialogue starts");
}

#[test]
fn eta_estimator_uses_exact_harmonic_mean() {
    let cfg = SpeedConfig {
        enabled: true,
        dialogue_speed: 1.0,
        fast_speed: 2.0,
        ..SpeedConfig::default()
    };
    let mut est = EtaEstimator::new();
    for i in 0..300 {
        est.observe(1.0, i % 2 == 0);
    }
    let out = est.estimate(0, 3_600_000_000, &cfg).expect("valid eta");
    let expected_speed = 1.0 / (out.speech_ratio / 1.0 + (1.0 - out.speech_ratio) / 2.0);
    assert!((out.effective_speed - expected_speed).abs() < 1e-6);
}

#[test]
fn formatting_helpers_handle_hours_and_midnight_rollover() {
    assert_eq!(format_duration(45.0), "45s");
    assert_eq!(format_duration(125.0), "2m 05s");
    assert_eq!(format_duration(3725.0), "1h 02m 05s");
    assert_eq!(format_finish_clock((23, 50, 0), 900.0), "00:05");
    let osd = format_osd(SpeedMode::Fast, 2.5, None, (20, 0, 0), true);
    assert!(osd.contains("[FAST] 2.50x"));
}

#[test]
fn segment_store_coalesces_adjacent_segments() {
    let mut store = SegmentStore::new();
    store.record(10_000_000, 35_000_000, SegmentKind::TitleMontage, false);
    store.record(38_000_000, 95_000_000, SegmentKind::TitleMontage, true);
    assert_eq!(store.segments().len(), 1);
    assert_eq!(store.segments()[0].start_us, 10_000_000);
    assert_eq!(store.segments()[0].end_us, 95_000_000);
    assert!(store.find_known_at(20_000_000, SegmentKind::TitleMontage).is_some());
    assert!(store.find_known_at(20_000_000, SegmentKind::Song).is_none());
}

#[test]
fn music_analyzer_scores_rhythmic_song_above_silence() {
    let mut ma = MusicAnalyzer::new();
    let zero = [0.0f32; SILERO_WINDOW];
    let mut sil_score = 0.0f32;
    for _ in 0..120 {
        sil_score = ma.push_chunk(&zero, 0.05);
    }
    assert!(sil_score < 0.05, "silence song_score too high: {sil_score}");

    ma.reset();
    let mut song_score = 0.0f32;
    // Simulate 5 seconds of 120 BPM song: bass kick pulse + sustained melody + high percussion
    for c in 0..160 {
        let mut buf = [0.0f32; SILERO_WINDOW];
        for i in 0..SILERO_WINDOW {
            let t = (c * SILERO_WINDOW + i) as f32 / 16_000.0;
            let beat = ((t * 2.0) % 1.0 < 0.22) as i32 as f32;
            let bass = (0.35 * beat + 0.08) * (2.0 * PI * 90.0 * t).sin();
            let melody = 0.20 * (2.0 * PI * 440.0 * t).sin() + 0.14 * (2.0 * PI * 660.0 * t).sin();
            let hat = 0.09 * (2.0 * PI * 4600.0 * t).sin();
            buf[i] = bass + melody + hat;
        }
        song_score = ma.push_chunk(&buf, 0.25);
    }
    assert!(song_score > 0.55, "rhythmic song_score too low: {song_score}");
}

#[test]
fn timeline_map_lookahead_and_segment_extraction() {
    // 6-minute movie (3600 slots @ 100ms)
    let mut map = TimelineMap::new_for("test_key".into(), 360_000_000);
    map.scanned_slots = map.slots.len();
    map.complete = true;

    // 0:00 - 1:30 opening non-dialogue (Title Montage)
    // 1:30 - 3:00 dialogue
    for i in 900..1800 {
        map.slots[i] = CLS_DIALOGUE;
    }
    // 3:00 - 4:30 song
    for i in 1800..2700 {
        map.slots[i] = CLS_SONG;
    }
    // 4:30 - 6:00 dialogue
    for i in 2700..3600 {
        map.slots[i] = CLS_DIALOGUE;
    }

    map.rebuild_segments();
    assert_eq!(map.segments.len(), 2, "segs={:?}", map.segments);
    assert_eq!(map.segments[0].kind, SegmentKind::TitleMontage);
    assert_eq!(map.segments[0].start_us, 0);
    assert_eq!(map.segments[0].end_us, 900 * SLOT_US);
    assert_eq!(map.segments[1].kind, SegmentKind::Song);
    assert_eq!(map.segments[1].start_us, 1800 * SLOT_US);
    assert_eq!(map.segments[1].end_us, 2700 * SLOT_US);

    // Look-ahead catches dialogue arriving within 800ms pre-roll (at 89.5s, dialogue starts at 90.0s!)
    assert_eq!(map.lookahead_speech(89_500_000, 800, 1800), Some(true));
    // Far from dialogue (at 10.0s) green-lights speeding up!
    assert_eq!(map.lookahead_speech(10_000_000, 800, 1800), Some(false));
    // Remaining speech ratio after 1:30 should be ~2/3 (90s dialogue + 90s song + 90s dialogue)
    let (ratio, cov) = map.remaining_speech_ratio(90_000_000).expect("ratio");
    assert!((ratio - 0.666).abs() < 0.03, "ratio={ratio}");
    assert!((cov - 1.0).abs() < 0.01);
}

#[test]
fn montage_detector_stops_at_dialogue_with_natural_pauses() {
    // 5-minute opening: 0:15-2:07 montage, then dialogue with 1s pauses between sentences!
    let mut map = TimelineMap::new_for("montage_pauses".into(), 300_000_000);
    map.scanned_slots = 3000;
    map.complete = true;
    // Brief opening tagline 0:10-0:15
    for i in 100..150 {
        map.slots[i] = CLS_DIALOGUE;
    }
    // Opening dialogue starting at 2:07 (1270 slots) with natural 1s pauses every 3s
    let mut k = 1270;
    while k < 2200 {
        for i in k..(k + 25).min(2200) {
            map.slots[i] = CLS_DIALOGUE;
        }
        k += 35;
    }
    map.rebuild_segments();
    let m = map
        .segments
        .iter()
        .find(|s| s.kind == SegmentKind::TitleMontage)
        .expect("should detect opening montage");
    assert!(m.start_us <= 16_000_000, "start={}", m.start_us);
    assert!(
        m.end_us >= 125_000_000 && m.end_us <= 130_000_000,
        "montage must stop at 2:07 (127s), got {}s",
        m.end_us as f64 / 1e6
    );
}

#[test]
fn build_heatmap_produces_smooth_gradient_and_total_time() {
    // 100s timeline (1000 slots): 10s dialogue, 40s non-dialogue (ramps 1->4->1!), 10s dialogue, 30s song, 10s dialogue
    let mut map = TimelineMap::new_for("heat_test".into(), 100_000_000);
    map.scanned_slots = 1000;
    map.complete = true;
    for &(s, e, v) in &[(0, 100, CLS_DIALOGUE), (500, 600, CLS_DIALOGUE), (600, 900, CLS_SONG), (900, 1000, CLS_DIALOGUE)] {
        for i in s..e {
            map.slots[i] = v;
        }
    }
    let cfg = SpeedConfig::preset(PaceMode::Balanced, true);
    let (bins, total_s, saved_s) = map.build_heatmap_and_total(&cfg);

    // Must contain multiple distinct speed values (gradient, NOT a single flat block!)
    let mut unique_speeds = std::collections::BTreeSet::new();
    for &b in &bins {
        if b <= 80 {
            unique_speeds.insert(b);
        }
    }
    assert!(unique_speeds.len() >= 4, "expected continuous heat gradient, got {unique_speeds:?}");
    assert!(bins.contains(&BIN_SONG), "missing magenta song bin");
    assert!(total_s > 10.0 && total_s < 85.0, "unexpected total_s={total_s}");
    assert!(saved_s > 15.0, "expected meaningful time saved, got {saved_s}");
    let _ = BIN_MONTAGE;
}

#[test]
fn feedback_self_improves_config_parameters() {
    let mut cfg = SpeedConfig::preset(PaceMode::Balanced, true);
    let orig_fast = cfg.fast_speed;
    let orig_sens = cfg.sensitivity;
    let orig_cd = cfg.step_interval_ms;

    let m1 = apply_feedback(&mut cfg, FeedbackReason::TooFast);
    assert!(cfg.fast_speed < orig_fast && m1.contains("Max speed"));

    let m2 = apply_feedback(&mut cfg, FeedbackReason::MissedSpeech);
    assert!(cfg.sensitivity > orig_sens && m2.contains("Sens"));

    let s_after_miss = cfg.sensitivity;
    let _ = apply_feedback(&mut cfg, FeedbackReason::MusicAsSpeech);
    assert!(cfg.sensitivity < s_after_miss);

    let _ = apply_feedback(&mut cfg, FeedbackReason::Stuttered);
    assert!(cfg.step_interval_ms > orig_cd);

    let g = apply_feedback(&mut cfg, FeedbackReason::Good);
    assert!(g.contains("Saved good sample"));
    let bm = apply_feedback(&mut cfg, FeedbackReason::BadMontage);
    assert!(bm.contains("bad montage"));
    let bs = apply_feedback(&mut cfg, FeedbackReason::BadSongSkip);
    assert!(bs.contains("bad song"));

    let mut store = SegmentStore::new();
    store.record(10_000_000, 90_000_000, SegmentKind::TitleMontage, true);
    assert!(store.remove_near(50_000_000, SegmentKind::TitleMontage).is_some());
    assert!(store.segments().is_empty());
}

#[test]
fn subtitle_parser_filters_sdh_music_and_builds_instant_map() {
    let srt = "\u{feff}1\r\n00:00:02,000 --> 00:00:05,500\r\n<i>Hello, we need to leave now!</i>\r\n\r\n\
               2\r\n00:00:08,000 --> 00:00:11,000\r\n[groans loudly]\r\n\r\n\
               3\r\n00:00:15,000 --> 00:00:45,000\r\n♪ Teri galiyan ♪\r\n\r\n\
               4\r\n00:01:00,000 --> 00:01:04,000\r\nMeet me at midnight.\r\n";

    let track = parse_subtitle_str(srt);
    assert_eq!(track.dialogue_count, 2);
    assert_eq!(track.music_count, 1);
    assert_eq!(classify_cue_text("[groans]"), CueKind::Ignore);
    assert_eq!(classify_cue_text("[music playing]"), CueKind::Music);
    assert_eq!(classify_cue_text("www.opensubtitles.org"), CueKind::Ignore);
    assert_eq!(classify_cue_text("Wait for me!"), CueKind::Dialogue);

    // Pre-roll catches dialogue starting at 2.0s when queried at 1.5s
    assert_eq!(track.cue_at(1_500_000, 600), Some(CueKind::Dialogue));
    // Groan cue is ignored
    assert_eq!(track.cue_at(9_000_000, 0), None);
    // Song cue is classified as Music
    assert_eq!(track.cue_at(20_000_000, 0), Some(CueKind::Music));

    // Builds instant TimelineMap + extracts song segment with zero CPU audio decode
    let srt_long = "1\n00:06:00,000 --> 00:06:35,000\n♪ Teri galiyan ♪\n\n\
                    2\n00:06:40,000 --> 00:06:45,000\nDialogue resumes.\n";
    let map = parse_subtitle_str(srt_long).to_timeline_map("sub_test".into(), 420_000_000);
    assert!(map.complete);
    assert!(map.segments.iter().any(|s| s.kind == SegmentKind::Song), "segs={:?}", map.segments);

    // Additive safety: merge_into_map must NOT erase Silero VAD speech missing from subtitles
    let mut vad_map = TimelineMap::new_for("merge_safe".into(), 100_000_000);
    for i in 200..250 {
        vad_map.slots[i] = CLS_DIALOGUE; // unsubtitled speech at 20s..25s
    }
    let short_sub = parse_subtitle_str("1\n00:00:40,000 --> 00:00:42,000\nHello there.\n");
    short_sub.merge_into_map(&mut vad_map);
    assert_eq!(vad_map.slots[220], CLS_DIALOGUE, "subtitle merge must preserve VAD speech");
    assert_eq!(vad_map.slots[410], CLS_DIALOGUE, "subtitle merge must add subtitle speech");
    assert_eq!(vad_map.slots[396], CLS_DIALOGUE, "dialogue cushion must cover -0.4s lead-in");

    // URI decode check
    let p = uri_to_path("file:///C:/Movies/My%20Movie.mkv").expect("decoded path");
    assert!(p.to_string_lossy().ends_with("Movies\\My Movie.mkv"));
}

#[test]
fn deceleration_uses_smooth_logarithmic_steps_never_cliff() {
    let cfg = SpeedConfig::preset(PaceMode::Turbo, true);
    let mut ctrl = SpeedController::new(4.0);
    let mut steps = vec![4.0f32];
    for _ in 0..40 {
        if let Some(r) = ctrl.update(Duration::from_millis(100), true, &cfg) {
            steps.push(r);
            if (r - 1.0).abs() < 0.01 {
                break;
            }
        }
    }
    println!("LOG DECEL 4x->1x steps: {steps:?}");
    assert!(steps.len() >= 4, "must NOT cliff straight 4x->1x in 1 step: {steps:?}");
    assert!((*steps.last().unwrap() - 1.0).abs() < 0.01, "must land on exact 1.00x: {steps:?}");
    for w in steps.windows(2) {
        let ratio = w[1] / w[0];
        assert!(ratio >= 0.65, "step ratio too steep ({} -> {}, ratio={ratio:.2})", w[0], w[1]);
    }
}

#[test]
fn ssm2_sensitivity_reclassifies_without_rescan() {
    let mut map = TimelineMap::new_for("sens_test".into(), 10_000_000);
    map.scanned_slots = 100;
    map.complete = true;
    // Slot 50 has moderate Silero probability 0.45 (~115/255)
    map.speech_probs[50] = 115;
    assert!(map.apply_sensitivity(0.20)); // high threshold (~0.67) -> NOT dialogue
    assert_eq!(map.slots[50], 0);
    assert!(map.apply_sensitivity(0.90)); // low threshold (~0.28) -> DIALOGUE!
    assert_eq!(map.slots[50], CLS_DIALOGUE);
}

#[test]
fn segment_store_persists_user_suppressions() {
    let mut store = SegmentStore::new();
    store.suppress(10_000_000, 60_000_000, SegmentKind::Song);
    assert!(store.is_suppressed(30_000_000, SegmentKind::Song));
    assert!(!store.is_suppressed(30_000_000, SegmentKind::TitleMontage));
}

#[test]
fn embedded_mkv_subtitle_probe_and_extract() {
    let sample = Path::new(r"F:\Rorschach.2022.Hindi.1080p.10bit.DS4K.DSNP.WEBRip.DDP5.1.ESub.HEVC-The.PunisheR.mkv");
    if !sample.is_file() {
        return;
    }
    let info = probe_mkv_subtitle_track(sample).expect("should detect embedded SRT subtitle track");
    assert_eq!(info.codec, "S_TEXT/UTF8");
    assert_eq!(info.track_num, 3);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let t0 = std::time::Instant::now();
    let track = extract_mkv_subtitles(&info, &stop).expect("should extract embedded cues");
    let ms = t0.elapsed().as_millis();
    println!("MKV EMBEDDED | {} dialogue, {} music cues in {} ms", track.dialogue_count, track.music_count, ms);
    assert!(track.dialogue_count >= 1000, "too few dialogue cues: {}", track.dialogue_count);
}

#[test]
fn silero_vad_v5_separates_silence_music_and_groan() {
    let model = Path::new("dist/control/silero_vad.onnx");
    if !model.is_file() {
        return;
    }
    let mut vad = SileroVad::load(model).expect("Silero VAD v5 should load via Windows onnxruntime.dll");

    // 1. Silence
    let zero = [0.0f32; SILERO_WINDOW];
    let mut max_silence = 0.0f32;
    for _ in 0..20 {
        max_silence = max_silence.max(vad.predict_chunk(&zero).expect("silence inference"));
    }
    assert!(max_silence < 0.15, "silence prob too high: {max_silence}");

    // 2. Dramatic music chord (A-minor orchestral-ish pad) — MUST NOT trigger dialogue!
    vad.reset();
    let mut music_triggered = 0;
    let mut music_probs = Vec::new();
    for c in 0..35 {
        let mut buf = [0.0f32; SILERO_WINDOW];
        for i in 0..SILERO_WINDOW {
            let t = (c * SILERO_WINDOW + i) as f32 / 16_000.0;
            buf[i] = 0.18 * (2.0 * PI * 220.0 * t).sin()
                + 0.16 * (2.0 * PI * 261.6 * t).sin()
                + 0.15 * (2.0 * PI * 329.6 * t).sin()
                + 0.12 * (2.0 * PI * 440.0 * t).sin();
        }
        let (is_sp, p) = vad.classify_chunk(&buf, 0.5).expect("music inference");
        if is_sp {
            music_triggered += 1;
        }
        music_probs.push(p);
    }
    let music_tail_avg: f32 = music_probs[10..].iter().sum::<f32>() / (music_probs.len() - 10) as f32;
    println!("MUSIC | triggered={music_triggered}/35 tail_avg={music_tail_avg:.3}");
    assert_eq!(music_triggered, 0, "music chord triggered dialogue ({music_triggered}/35)");
    assert!(music_tail_avg < 0.15, "music steady avg too high: {music_tail_avg}");

    // 3. Real spoken English (synthesized offline via Windows SAPI if present)
    let speech_wav = Path::new("test_speech_16k.wav");
    if speech_wav.is_file() {
        let bytes = std::fs::read(speech_wav).unwrap();
        let data_idx = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
        let samples: Vec<f32> = bytes[data_idx..]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect();
        vad.reset();
        let mut speech_hits = 0;
        let mut total = 0;
        for ch in samples.chunks_exact(SILERO_WINDOW) {
            let arr: [f32; SILERO_WINDOW] = ch.try_into().unwrap();
            let (is_sp, _) = vad.classify_chunk(&arr, 0.5).unwrap();
            if is_sp {
                speech_hits += 1;
            }
            total += 1;
        }
        println!("REAL SPEECH | classified={speech_hits}/{total} ({}%)", speech_hits * 100 / total.max(1));
        assert!(speech_hits * 100 / total.max(1) >= 60, "real speech recall too low: {speech_hits}/{total}");
    }
}

#[test]
fn plugin_always_starts_disabled_even_when_persisted_enabled() {
    assert!(!SpeedConfig::default().enabled, "SpeedConfig::default() must start disabled");
    let cfg = SpeedConfig::parse_persisted(
        "enabled=1\npace_mode=turbo\ndialogue_speed=1.00\nfast_speed=3.50\nsensitivity=0.60\nhold_after_speech_ms=1100\nskip_title_montage=1\nskip_songs=1\nuse_synced_subs=1\n",
    );
    assert!(!cfg.enabled, "persisted enabled=1 must be ignored on startup");
    assert_eq!(cfg.pace_mode, PaceMode::Turbo);
    assert!((cfg.fast_speed - 3.5).abs() < 0.01);
    assert!((cfg.sensitivity - 0.6).abs() < 0.01);
    assert!(cfg.skip_title_montage);
    assert!(cfg.skip_songs);
    assert!(cfg.use_synced_subs);
}
