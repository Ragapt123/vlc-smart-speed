//! Zero-crate local **SRT / WebVTT subtitle parser & classifier**.
//!
//! When the user toggles **`Subs Synced`** ON in the overlay:
//! - Parses exact dialogue cue timestamps (`00:01:23,450 --> 00:01:26,100`)
//!   straight from a sidecar `.srt` / `.vtt` file next to the movie.
//! - Filters out non-dialogue SDH cues (`[groans]`, `(panting)`, `[explosion]`,
//!   `[sighs]`, `www...`, etc.) and tags **song/music cues** (`♪`, `♫`, `[music]`,
//!   `[singing]`) separately.
//! - Builds a complete 100 ms `TimelineMap` in **`< 5 ms`** (zero CPU audio scan!)
//!   for instant thermal heat map, `TOTAL TIME`, and Title Montage / Song highlights.
//! - Compares & fuses live with **Silero VAD v5** output to eliminate groan/BGM
//!   false triggers and catch whispered lines Silero might miss.

use std::fs;
use std::path::{Path, PathBuf};

use crate::prescan::{TimelineMap, CLS_DIALOGUE, CLS_SONG, SLOT_US};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CueKind {
    Dialogue,
    Music,
    Ignore,
}

#[derive(Clone, Copy, Debug)]
pub struct SubtitleCue {
    pub start_us: i64,
    pub end_us: i64,
    pub kind: CueKind,
}

#[derive(Clone, Debug)]
pub struct SubtitleTrack {
    pub path: PathBuf,
    pub cues: Vec<SubtitleCue>,
    pub dialogue_count: usize,
    pub music_count: usize,
}

impl SubtitleTrack {
    /// Returns the cue classification at `time_us` (optionally looking ahead `pre_roll_ms`
    /// so playback settles to `1.00x` right before the subtitle line appears).
    pub fn cue_at(&self, time_us: i64, pre_roll_ms: i64) -> Option<CueKind> {
        let probe_end = time_us + pre_roll_ms.max(0) * 1000;
        let idx = self.cues.partition_point(|c| c.end_us < time_us);
        for cue in self.cues[idx..].iter() {
            if cue.start_us > probe_end {
                break;
            }
            if cue.kind != CueKind::Ignore && cue.end_us >= time_us {
                return Some(cue.kind);
            }
        }
        None
    }

    /// Generates an instant full-movie `TimelineMap` from subtitle cues in `< 5 ms`.
    /// Pads dialogue cues slightly (`-0.5s` lead-in, `+0.6s` tail) so slightly offset or
    /// short cues never trigger speed-ups mid-sentence.
    pub fn to_timeline_map(&self, movie_key: String, length_us: i64) -> TimelineMap {
        let mut map = TimelineMap::new_for(movie_key, length_us);
        let total = map.slots.len();
        for cue in &self.cues {
            let (cls, pad_l, pad_r) = match cue.kind {
                CueKind::Dialogue => (CLS_DIALOGUE, 500_000i64, 600_000i64),
                CueKind::Music => (CLS_SONG, 0, 0),
                CueKind::Ignore => continue,
            };
            let s = (cue.start_us.saturating_sub(pad_l).max(0) / SLOT_US) as usize;
            let e = ((cue.end_us.max(cue.start_us).saturating_add(pad_r) + SLOT_US - 1) / SLOT_US) as usize;
            for slot in &mut map.slots[s.min(total)..e.min(total)] {
                if *slot != CLS_DIALOGUE {
                    *slot = cls;
                }
            }
        }
        map.scanned_slots = total;
        map.complete = true;
        map.rebuild_segments();
        map
    }

    /// **Additive (safe)** fusion: combines synced subtitle dialogue cues with an
    /// audio-scanned Silero VAD map WITHOUT erasing VAD speech detections (so unsubtitled,
    /// offset, or truncated lines never speed up to 2x+ mid-dialogue!).
    pub fn merge_into_map(&self, map: &mut TimelineMap) {
        let total = map.slots.len();
        for cue in &self.cues {
            let (pad_l, pad_r) = match cue.kind {
                CueKind::Dialogue => (500_000i64, 600_000i64),
                CueKind::Music => (0, 0),
                CueKind::Ignore => continue,
            };
            let s = (cue.start_us.saturating_sub(pad_l).max(0) / SLOT_US) as usize;
            let e = ((cue.end_us.max(cue.start_us).saturating_add(pad_r) + SLOT_US - 1) / SLOT_US) as usize;
            match cue.kind {
                CueKind::Dialogue => {
                    for slot in &mut map.slots[s.min(total)..e.min(total)] {
                        *slot = CLS_DIALOGUE;
                    }
                }
                CueKind::Music => {
                    for slot in &mut map.slots[s.min(total)..e.min(total)] {
                        if *slot != CLS_DIALOGUE {
                            *slot = CLS_SONG;
                        }
                    }
                }
                CueKind::Ignore => {}
            }
        }
        map.rebuild_segments();
    }
}

/// Decodes a VLC `file:///C:/path/to/movie%20name.mkv` URI into a local `PathBuf`.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file:///").or_else(|| uri.strip_prefix("file://"))?;
    let mut bytes = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let (Some(h), Some(l)) = (hex_val(raw[i + 1]), hex_val(raw[i + 2])) {
                bytes.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    let win = decoded.replace('/', "\\");
    Some(PathBuf::from(win))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Finds a matching sidecar `.srt` or `.vtt` subtitle file next to the movie
/// (including `Subs/` and `Subtitles/` subfolders).
pub fn discover_subtitle_for_uri(uri: &str) -> Option<PathBuf> {
    let movie = uri_to_path(uri)?;
    let dir = movie.parent()?;
    let stem = movie.file_stem()?.to_string_lossy();
    let stem_low = stem.to_ascii_lowercase();

    // 1. Direct exact matches (fastest)
    for suffix in [".srt", ".vtt", ".en.srt", ".eng.srt", ".en.vtt", ".english.srt"] {
        let p = dir.join(format!("{stem}{suffix}"));
        if p.is_file() {
            return Some(p);
        }
    }

    // 2. Prefix match in same folder (`movie.hi.srt`, `movie.forced.srt`, etc.)
    if let Ok(entries) = fs::read_dir(dir) {
        let mut fallback: Option<PathBuf> = None;
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext != "srt" && ext != "vtt" {
                continue;
            }
            let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
            if fname.starts_with(&stem_low) {
                if fname.contains(".en") || fname.contains("english") {
                    return Some(p);
                }
                if fallback.is_none() {
                    fallback = Some(p);
                }
            }
        }
        if fallback.is_some() {
            return fallback;
        }
    }

    // 3. Common `Subs/` or `Subtitles/` subfolder
    for sub_dir_name in ["Subs", "Subtitles"] {
        let sd = dir.join(sub_dir_name);
        if !sd.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&sd) {
            for entry in entries.flatten() {
                let p = entry.path();
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                if p.is_file() && (ext == "srt" || ext == "vtt") {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Parses an SRT or WebVTT file cleanly (UTF-8 with Windows-1252 fallback).
pub fn parse_subtitle_file(path: &Path) -> Result<SubtitleTrack, String> {
    let bytes = fs::read(path).map_err(|e| format!("read failed: {e}"))?;
    let text = match String::from_utf8(bytes.clone()) {
        Ok(s) => s,
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    };
    let mut track = parse_subtitle_str(&text);
    track.path = path.to_path_buf();
    Ok(track)
}

pub fn parse_subtitle_str(raw: &str) -> SubtitleTrack {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut cues = Vec::new();

    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
        if lines.is_empty() {
            continue;
        }
        let Some(ts_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let Some((start_us, end_us)) = parse_time_range(lines[ts_idx]) else {
            continue;
        };
        if end_us <= start_us || start_us < 0 {
            continue;
        }
        let body = lines[ts_idx + 1..].join(" ");
        if body.is_empty() {
            continue;
        }
        let kind = classify_cue_text(&body);
        cues.push(SubtitleCue { start_us, end_us, kind });
    }
    build_track_from_cues(PathBuf::new(), cues)
}

pub fn build_track_from_cues(path: PathBuf, mut cues: Vec<SubtitleCue>) -> SubtitleTrack {
    cues.sort_by_key(|c| c.start_us);
    let mut dialogue_count = 0usize;
    let mut music_count = 0usize;
    for c in &cues {
        match c.kind {
            CueKind::Dialogue => dialogue_count += 1,
            CueKind::Music => music_count += 1,
            CueKind::Ignore => {}
        }
    }
    SubtitleTrack {
        path,
        cues,
        dialogue_count,
        music_count,
    }
}

fn parse_time_range(line: &str) -> Option<(i64, i64)> {
    let (a, b) = line.split_once("-->")?;
    let start = parse_ts(a.trim())?;
    let b_tok = b.trim().split_whitespace().next()?;
    let end = parse_ts(b_tok)?;
    Some((start, end))
}

fn parse_ts(s: &str) -> Option<i64> {
    let clean = s.replace(',', ".");
    let mut parts = clean.split(':').collect::<Vec<_>>();
    let (h, m, sec_str) = match parts.len() {
        3 => (parts[0].parse::<i64>().ok()?, parts[1].parse::<i64>().ok()?, parts.pop()?),
        2 => (0, parts[0].parse::<i64>().ok()?, parts.pop()?),
        _ => return None,
    };
    let (sec, frac_ms) = if let Some((sc, fr)) = sec_str.split_once('.') {
        let mut f = fr.to_string();
        while f.len() < 3 {
            f.push('0');
        }
        (sc.parse::<i64>().ok()?, f[..3].parse::<i64>().ok()?)
    } else {
        (sec_str.parse::<i64>().ok()?, 0)
    };
    Some(((h * 3600 + m * 60 + sec) * 1000 + frac_ms) * 1000)
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' | '{' => in_tag = true,
            '>' | '}' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Distinguishes spoken dialogue cues from **music/songs** and **non-speech SDH cues**.
pub fn classify_cue_text(raw: &str) -> CueKind {
    let stripped = strip_tags(raw);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return CueKind::Ignore;
    }

    let low = trimmed.to_ascii_lowercase();

    // Watermarks / credit links
    if low.contains("opensubtitles") || low.contains("subscene") || low.contains("synced by") || low.contains("www.") {
        return CueKind::Ignore;
    }

    // Explicit song / music markers
    if trimmed.contains('♪') || trimmed.contains('♫') || trimmed.contains('♩') || trimmed.contains('♬') {
        return CueKind::Music;
    }
    if (low.starts_with('[') && low.ends_with(']')) || (low.starts_with('(') && low.ends_with(')')) {
        let inner = &low[1..low.len().saturating_sub(1)];
        if inner.contains("music") || inner.contains("song") || inner.contains("singing") || inner.contains("chant") {
            return CueKind::Music;
        }
        // Pure non-dialogue SDH sound/groan cues
        for kw in [
            "groan", "grunt", "pant", "sigh", "gasp", "scream", "yell", "cry", "sob", "laugh",
            "chuckle", "cough", "sneeze", "snore", "applause", "cheer", "crowd", "explosion",
            "gunshot", "thunder", "rain", "wind", "footstep", "door", "siren", "engine",
            "silence", "whisper", "breathes", "breathing", "sniffs", "crying", "yelling",
        ] {
            if inner.contains(kw) {
                return CueKind::Ignore;
            }
        }
    }

    // Must contain at least 2 alphanumeric chars to count as spoken dialogue
    let alnum = trimmed.chars().filter(|c| c.is_alphanumeric()).count();
    if alnum < 2 {
        return CueKind::Ignore;
    }
    CueKind::Dialogue
}
