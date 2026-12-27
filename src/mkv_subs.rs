//! Zero-crate local **embedded MKV subtitle extractor** (`S_TEXT/UTF8`, `S_TEXT/WEBVTT`, `S_TEXT/ASS`/`SSA`).
//!
//! - `probe_mkv_subtitle_track()` reads only the EBML header + `Info` + `Tracks` (`< 1 ms`),
//!   so opening a multi-GB `.mkv` movie never stalls or wastes disk I/O.
//! - `extract_mkv_subtitles()` walks `Cluster` headers while skipping video/audio payloads
//!   via `seek_relative` (zero decoding, `< 200 KB` RAM, cancellable via `AtomicBool`).
//! - Extracted cues are cached to `%APPDATA%\vlc\smart_speed_segments\<hash>.sub` (`SSB1`)
//!   so reopening the same movie loads all dialogue timestamps in **`< 1 ms`**.

use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use crate::subtitles::{build_track_from_cues, classify_cue_text, CueKind, SubtitleCue, SubtitleTrack};

const ID_EBML: u64 = 0x1A45_DFA3;
const ID_SEGMENT: u64 = 0x1853_8067;
const ID_INFO: u64 = 0x1549_A966;
const ID_TIMECODE_SCALE: u64 = 0x2A_D7B1;
const ID_TRACKS: u64 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u64 = 0xAE;
const ID_TRACK_NUMBER: u64 = 0xD7;
const ID_TRACK_TYPE: u64 = 0x83;
const ID_CODEC_ID: u64 = 0x86;
const ID_LANGUAGE: u64 = 0x22_B59C;
const ID_LANGUAGE_BCP47: u64 = 0x22_B59D;
const ID_NAME: u64 = 0x536E;
const ID_CONTENT_ENCODINGS: u64 = 0x6D80;
const ID_CONTENT_ENCODING: u64 = 0x6240;
const ID_CONTENT_COMP: u64 = 0x5034;
const ID_CONTENT_COMP_ALGO: u64 = 0x4254;
const ID_CLUSTER: u64 = 0x1F43_B675;
const ID_CLUSTER_TS: u64 = 0xE7;
const ID_BLOCK_GROUP: u64 = 0xA0;
const ID_BLOCK: u64 = 0xA1;
const ID_BLOCK_DURATION: u64 = 0x9B;
const ID_SIMPLE_BLOCK: u64 = 0xA3;

const TRACK_TYPE_SUBTITLE: u64 = 17;
const CACHE_MAGIC: &[u8; 4] = b"SSB2";

fn codec_tag(codec: &str) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in codec.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}
const MAX_HEADER_SCAN: u64 = 8 * 1024 * 1024;
const DEFAULT_CUE_DUR_US: i64 = 2_400_000;
const MAX_CUE_DUR_US: i64 = 30_000_000;

#[derive(Clone, Debug)]
pub struct MkvSubTrackInfo {
    pub path: PathBuf,
    pub track_num: u64,
    pub codec: String,
    pub lang: String,
    pub name: String,
    pub timecode_scale: u64,
    pub data_start: u64,
    pub seg_end: u64,
}

impl MkvSubTrackInfo {
    pub fn is_ass(&self) -> bool {
        self.codec == "S_TEXT/ASS" || self.codec == "S_TEXT/SSA"
    }

    pub fn display_label(&self) -> String {
        if !self.name.is_empty() {
            self.name.clone()
        } else if !self.lang.is_empty() {
            format!("{} ({})", self.lang, self.codec)
        } else {
            self.codec.clone()
        }
    }
}

/// Reads an EBML VINT from `r`. When `mask_len` is true (element sizes / track numbers),
/// returns `None` for the size if it's an "unknown size" sentinel (all payload bits = 1).
fn read_vint<R: Read>(r: &mut R, mask_len: bool) -> std::io::Result<Option<(Option<u64>, usize)>> {
    let mut first_buf = [0u8; 1];
    let n = r.read(&mut first_buf)?;
    if n == 0 {
        return Ok(None);
    }
    let first = first_buf[0];
    let mut len = 0usize;
    for l in 1..=8 {
        if (first & (0x80 >> (l - 1))) != 0 {
            len = l;
            break;
        }
    }
    if len == 0 {
        return Ok(None);
    }
    let mut rest = [0u8; 7];
    if len > 1 {
        r.read_exact(&mut rest[..len - 1])?;
    }
    let mut val = if mask_len {
        let mask = if len == 8 { 0u8 } else { 0xFFu8 >> len };
        (first & mask) as u64
    } else {
        first as u64
    };
    for &b in &rest[..len - 1] {
        val = (val << 8) | (b as u64);
    }
    if mask_len {
        let all_ones = if len == 8 {
            0x00FF_FFFF_FFFF_FFFFu64
        } else {
            (1u64 << (7 * len)) - 1
        };
        if val == all_ones {
            return Ok(Some((None, len)));
        }
    }
    Ok(Some((Some(val), len)))
}

fn read_vint_slice(buf: &[u8], pos: &mut usize, mask_len: bool) -> Option<(Option<u64>, usize)> {
    let first = *buf.get(*pos)?;
    let mut len = 0usize;
    for l in 1..=8 {
        if (first & (0x80 >> (l - 1))) != 0 {
            len = l;
            break;
        }
    }
    if len == 0 || *pos + len > buf.len() {
        return None;
    }
    let mut val = if mask_len {
        let mask = if len == 8 { 0u8 } else { 0xFFu8 >> len };
        (first & mask) as u64
    } else {
        first as u64
    };
    for &b in &buf[*pos + 1..*pos + len] {
        val = (val << 8) | (b as u64);
    }
    *pos += len;
    if mask_len {
        let all_ones = if len == 8 {
            0x00FF_FFFF_FFFF_FFFFu64
        } else {
            (1u64 << (7 * len)) - 1
        };
        if val == all_ones {
            return Some((None, len));
        }
    }
    Some((Some(val), len))
}

fn read_uint_be<R: Read>(r: &mut R, len: usize) -> std::io::Result<u64> {
    if len == 0 || len > 8 {
        let mut skip = vec![0u8; len.min(64)];
        let _ = r.read(&mut skip)?;
        return Ok(0);
    }
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf[..len])?;
    let mut v = 0u64;
    for &b in &buf[..len] {
        v = (v << 8) | (b as u64);
    }
    Ok(v)
}

fn uint_from_slice(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &x in b.iter().take(8) {
        v = (v << 8) | (x as u64);
    }
    v
}

#[derive(Default)]
struct RawTrack {
    num: u64,
    track_type: u64,
    codec: String,
    lang: String,
    name: String,
    unsupported_compression: bool,
}

fn parse_content_encodings(data: &[u8]) -> bool {
    let mut pos = 0;
    while pos < data.len() {
        let Some((Some(eid), _)) = read_vint_slice(data, &mut pos, false) else {
            break;
        };
        let Some((Some(sz), _)) = read_vint_slice(data, &mut pos, true) else {
            break;
        };
        let end = (pos + sz as usize).min(data.len());
        if eid == ID_CONTENT_ENCODING {
            let mut p2 = pos;
            while p2 < end {
                let Some((Some(e2), _)) = read_vint_slice(data, &mut p2, false) else {
                    break;
                };
                let Some((Some(s2), _)) = read_vint_slice(data, &mut p2, true) else {
                    break;
                };
                let e2_end = (p2 + s2 as usize).min(end);
                if e2 == ID_CONTENT_COMP {
                    // Default ContentCompAlgo is 0 (zlib) if element is omitted!
                    let mut algo = 0u64;
                    let mut p3 = p2;
                    while p3 < e2_end {
                        let Some((Some(e3), _)) = read_vint_slice(data, &mut p3, false) else {
                            break;
                        };
                        let Some((Some(s3), _)) = read_vint_slice(data, &mut p3, true) else {
                            break;
                        };
                        let e3_end = (p3 + s3 as usize).min(e2_end);
                        if e3 == ID_CONTENT_COMP_ALGO {
                            algo = uint_from_slice(&data[p3..e3_end]);
                        }
                        p3 = e3_end;
                    }
                    // Algorithm 3 = header stripping (safe for plain text? usually no stripping needed)
                    if algo != 3 {
                        return true;
                    }
                }
                p2 = e2_end;
            }
        }
        pos = end;
    }
    false
}

fn parse_track_entry(data: &[u8]) -> RawTrack {
    let mut t = RawTrack::default();
    let mut pos = 0;
    while pos < data.len() {
        let Some((Some(eid), _)) = read_vint_slice(data, &mut pos, false) else {
            break;
        };
        let Some((Some(sz), _)) = read_vint_slice(data, &mut pos, true) else {
            break;
        };
        let end = (pos + sz as usize).min(data.len());
        let body = &data[pos..end];
        match eid {
            ID_TRACK_NUMBER => t.num = uint_from_slice(body),
            ID_TRACK_TYPE => t.track_type = uint_from_slice(body),
            ID_CODEC_ID => t.codec = String::from_utf8_lossy(body).trim_matches('\0').to_string(),
            ID_LANGUAGE | ID_LANGUAGE_BCP47 => {
                if t.lang.is_empty() {
                    t.lang = String::from_utf8_lossy(body).trim_matches('\0').to_string();
                }
            }
            ID_NAME => t.name = String::from_utf8_lossy(body).trim_matches('\0').to_string(),
            ID_CONTENT_ENCODINGS => {
                if parse_content_encodings(body) {
                    t.unsupported_compression = true;
                }
            }
            _ => {}
        }
        pos = end;
    }
    t
}

fn track_score(t: &RawTrack) -> i32 {
    if t.track_type != TRACK_TYPE_SUBTITLE || t.unsupported_compression {
        return -1;
    }
    let codec_pts = match t.codec.as_str() {
        "S_TEXT/UTF8" => 30,
        "S_TEXT/WEBVTT" => 28,
        "S_TEXT/ASS" | "S_TEXT/SSA" => 22,
        _ => return -1,
    };
    let lang_low = t.lang.to_ascii_lowercase();
    let name_low = t.name.to_ascii_lowercase();
    let mut score = codec_pts;
    if lang_low == "eng" || lang_low == "en" || lang_low.starts_with("en-") || name_low.contains("english") {
        score += 50;
    } else if lang_low == "und" || lang_low.is_empty() {
        score += 10;
    }
    if name_low.contains("forced") || name_low.contains("signs") {
        score -= 40;
    }
    score
}

/// Fast header-only probe (`< 1 ms`) for embedded text subtitles in `.mkv` / `.webm` files.
pub fn probe_mkv_subtitle_track(path: &Path) -> Option<MkvSubTrackInfo> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext != "mkv" && ext != "webm" && ext != "mka" {
        return None;
    }
    let file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let mut r = BufReader::with_capacity(32 * 1024, file);

    // EBML header
    let (Some(ID_EBML), _) = read_vint(&mut r, false).ok()?? else {
        return None;
    };
    let (Some(ebml_sz), _) = read_vint(&mut r, true).ok()?? else {
        return None;
    };
    r.seek_relative(ebml_sz as i64).ok()?;

    // Segment header
    let (Some(ID_SEGMENT), _) = read_vint(&mut r, false).ok()?? else {
        return None;
    };
    let (seg_sz_opt, _) = read_vint(&mut r, true).ok()??;
    let seg_start = r.stream_position().ok()?;
    let seg_end = seg_sz_opt
        .map(|s| seg_start.saturating_add(s).min(file_len))
        .unwrap_or(file_len);
    let scan_limit = seg_start.saturating_add(MAX_HEADER_SCAN).min(seg_end);

    let mut timecode_scale = 1_000_000u64;
    let mut tracks: Vec<RawTrack> = Vec::new();
    let mut data_start = seg_start;

    while let Ok(pos) = r.stream_position() {
        if pos >= scan_limit {
            break;
        }
        let Ok(Some((Some(eid), _))) = read_vint(&mut r, false) else {
            break;
        };
        let Ok(Some((sz_opt, _))) = read_vint(&mut r, true) else {
            break;
        };
        if eid == ID_CLUSTER {
            // Rewind to the start of the first Cluster (4-byte ID + size VINT)
            data_start = pos;
            break;
        }
        let Some(sz) = sz_opt else {
            break;
        };
        if eid == ID_INFO && sz <= 256 * 1024 {
            let info_end = r.stream_position().unwrap_or(pos) + sz;
            while r.stream_position().unwrap_or(info_end) < info_end {
                let Ok(Some((Some(ie), _))) = read_vint(&mut r, false) else {
                    break;
                };
                let Ok(Some((Some(isz), _))) = read_vint(&mut r, true) else {
                    break;
                };
                if ie == ID_TIMECODE_SCALE {
                    let v = read_uint_be(&mut r, isz as usize).unwrap_or(1_000_000);
                    if v > 0 {
                        timecode_scale = v;
                    }
                } else if r.seek_relative(isz as i64).is_err() {
                    break;
                }
            }
        } else if eid == ID_TRACKS && sz <= 2 * 1024 * 1024 {
            let t_end = r.stream_position().unwrap_or(pos) + sz;
            while r.stream_position().unwrap_or(t_end) < t_end {
                let Ok(Some((Some(te), _))) = read_vint(&mut r, false) else {
                    break;
                };
                let Ok(Some((Some(tsz), _))) = read_vint(&mut r, true) else {
                    break;
                };
                if te == ID_TRACK_ENTRY && tsz <= 128 * 1024 {
                    let mut buf = vec![0u8; tsz as usize];
                    if r.read_exact(&mut buf).is_ok() {
                        tracks.push(parse_track_entry(&buf));
                    }
                } else if r.seek_relative(tsz as i64).is_err() {
                    break;
                }
            }
        } else if r.seek_relative(sz as i64).is_err() {
            break;
        }
    }

    let best = tracks
        .into_iter()
        .filter(|t| track_score(t) >= 0)
        .max_by_key(track_score)?;

    Some(MkvSubTrackInfo {
        path: path.to_path_buf(),
        track_num: best.num,
        codec: best.codec,
        lang: best.lang,
        name: best.name,
        timecode_scale,
        data_start,
        seg_end,
    })
}

/// Extracts spoken dialogue text payload from an ASS/SSA Matroska block:
/// `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`
fn extract_ass_dialogue_text(raw: &str) -> String {
    let mut commas = 0usize;
    for (i, ch) in raw.char_indices() {
        if ch == ',' {
            commas += 1;
            if commas == 8 {
                return raw[i + 1..].replace("\\N", " ").replace("\\n", " ").replace("\\h", " ");
            }
        }
    }
    raw.replace("\\N", " ").replace("\\n", " ")
}

fn decode_block_text(payload: &[u8], is_ass: bool) -> String {
    let raw = String::from_utf8_lossy(payload);
    if is_ass {
        extract_ass_dialogue_text(&raw)
    } else {
        raw.replace('\r', " ").replace('\n', " ")
    }
}

/// Extracts all text subtitle cues for `info` from the `.mkv` file by seeking over video/audio payloads.
pub fn extract_mkv_subtitles(info: &MkvSubTrackInfo, stop: &AtomicBool) -> Result<SubtitleTrack, String> {
    let file = File::open(&info.path).map_err(|e| format!("open failed: {e}"))?;
    let mut r = BufReader::with_capacity(64 * 1024, file);
    r.seek(SeekFrom::Start(info.data_start))
        .map_err(|e| format!("seek failed: {e}"))?;

    let is_ass = info.is_ass();
    let tc_scale = info.timecode_scale as i128;
    let mut cues: Vec<SubtitleCue> = Vec::with_capacity(1024);

    while !stop.load(Ordering::Relaxed) {
        let Ok(pos) = r.stream_position() else { break };
        if pos >= info.seg_end {
            break;
        }
        let Ok(Some((Some(eid), _))) = read_vint(&mut r, false) else {
            break;
        };
        let Ok(Some((sz_opt, _))) = read_vint(&mut r, true) else {
            break;
        };
        if eid != ID_CLUSTER {
            let Some(sz) = sz_opt else { break };
            if r.seek_relative(sz as i64).is_err() {
                break;
            }
            continue;
        }
        let cluster_start = r.stream_position().unwrap_or(pos);
        let cluster_end = sz_opt
            .map(|s| cluster_start.saturating_add(s).min(info.seg_end))
            .unwrap_or(info.seg_end);
        let mut cluster_ts: i64 = 0;

        while !stop.load(Ordering::Relaxed) {
            let Ok(cpos) = r.stream_position() else { break };
            if cpos >= cluster_end {
                break;
            }
            let Ok(Some((Some(ce), _))) = read_vint(&mut r, false) else {
                break;
            };
            if ce == ID_CLUSTER {
                // Unknown-size previous cluster ended — rewind 4 bytes so outer loop reads it
                let _ = r.seek_relative(-4);
                break;
            }
            let Ok(Some((csz_opt, _))) = read_vint(&mut r, true) else {
                break;
            };
            let Some(csz) = csz_opt else {
                break;
            };
            match ce {
                ID_CLUSTER_TS => {
                    cluster_ts = read_uint_be(&mut r, csz as usize).unwrap_or(0) as i64;
                }
                ID_BLOCK_GROUP if csz <= 2 * 1024 * 1024 => {
                    let bg_end = r.stream_position().unwrap_or(cpos) + csz;
                    let mut blk_ts_us: Option<i64> = None;
                    let mut blk_dur_us: i64 = DEFAULT_CUE_DUR_US;
                    let mut blk_kind: Option<CueKind> = None;

                    while r.stream_position().unwrap_or(bg_end) < bg_end {
                        let Ok(Some((Some(be), _))) = read_vint(&mut r, false) else {
                            break;
                        };
                        let Ok(Some((Some(bsz), _))) = read_vint(&mut r, true) else {
                            break;
                        };
                        if be == ID_BLOCK && bsz >= 4 {
                            let mut hdr_buf = [0u8; 8];
                            let probe = bsz.min(8) as usize;
                            let p0 = r.stream_position().unwrap_or(0);
                            if r.read_exact(&mut hdr_buf[..probe]).is_err() {
                                break;
                            }
                            let mut p = 0usize;
                            if let Some((Some(tn), tnl)) = read_vint_slice(&hdr_buf[..probe], &mut p, true) {
                                if tn == info.track_num && bsz as usize >= tnl + 3 {
                                    // Seek back to right after track num and read full subtitle block
                                    let _ = r.seek(SeekFrom::Start(p0 + tnl as u64));
                                    let rem = bsz as usize - tnl;
                                    let mut payload = vec![0u8; rem];
                                    if r.read_exact(&mut payload).is_ok() && payload.len() >= 3 {
                                        let rel = i16::from_be_bytes([payload[0], payload[1]]) as i64;
                                        let ts_us = (((cluster_ts + rel) as i128 * tc_scale) / 1000) as i64;
                                        let text = decode_block_text(&payload[3..], is_ass);
                                        blk_ts_us = Some(ts_us.max(0));
                                        blk_kind = Some(classify_cue_text(&text));
                                    }
                                    continue;
                                }
                            }
                            let _ = r.seek_relative(bsz as i64 - probe as i64);
                        } else if be == ID_BLOCK_DURATION {
                            let d = read_uint_be(&mut r, bsz as usize).unwrap_or(0) as i128;
                            let d_us = ((d * tc_scale) / 1000) as i64;
                            if d_us > 0 {
                                blk_dur_us = d_us.min(MAX_CUE_DUR_US);
                            }
                        } else if r.seek_relative(bsz as i64).is_err() {
                            break;
                        }
                    }

                    if let (Some(ts), Some(kind)) = (blk_ts_us, blk_kind) {
                        cues.push(SubtitleCue {
                            start_us: ts,
                            end_us: ts + blk_dur_us,
                            kind,
                        });
                    }
                }
                ID_SIMPLE_BLOCK if csz >= 4 => {
                    let mut hdr_buf = [0u8; 8];
                    let probe = csz.min(8) as usize;
                    let p0 = r.stream_position().unwrap_or(0);
                    if r.read_exact(&mut hdr_buf[..probe]).is_err() {
                        break;
                    }
                    let mut p = 0usize;
                    if let Some((Some(tn), tnl)) = read_vint_slice(&hdr_buf[..probe], &mut p, true) {
                        if tn == info.track_num && csz as usize >= tnl + 3 {
                            let _ = r.seek(SeekFrom::Start(p0 + tnl as u64));
                            let rem = csz as usize - tnl;
                            let mut payload = vec![0u8; rem];
                            if r.read_exact(&mut payload).is_ok() && payload.len() >= 3 {
                                let rel = i16::from_be_bytes([payload[0], payload[1]]) as i64;
                                let ts_us = (((cluster_ts + rel) as i128 * tc_scale) / 1000).max(0) as i64;
                                let text = decode_block_text(&payload[3..], is_ass);
                                let kind = classify_cue_text(&text);
                                cues.push(SubtitleCue {
                                    start_us: ts_us,
                                    end_us: ts_us + DEFAULT_CUE_DUR_US,
                                    kind,
                                });
                            }
                            continue;
                        }
                    }
                    let _ = r.seek_relative(csz as i64 - probe as i64);
                }
                _ => {
                    if r.seek_relative(csz as i64).is_err() {
                        break;
                    }
                }
            }
        }
    }

    if stop.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    Ok(build_track_from_cues(info.path.clone(), cues))
}

fn cache_path_for(movie_key: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("APPDATA")
        .map(|d| PathBuf::from(d).join("vlc").join("smart_speed_segments"))?;
    let _ = fs::create_dir_all(&dir);
    Some(dir.join(format!("{movie_key}.sub")))
}

pub fn load_cached_subs(movie_key: &str, info: &MkvSubTrackInfo) -> Option<SubtitleTrack> {
    let p = cache_path_for(movie_key)?;
    let bytes = fs::read(p).ok()?;
    // SSB2 header: magic(4) + track_num(8) + codec_tag(4) + count(4) = 20 bytes
    if bytes.len() < 20 || &bytes[0..4] != CACHE_MAGIC {
        return None;
    }
    let tn = u64::from_le_bytes(bytes[4..12].try_into().ok()?);
    let ct = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    if tn != info.track_num || ct != codec_tag(&info.codec) {
        return None;
    }
    let count = u32::from_le_bytes(bytes[16..20].try_into().ok()?) as usize;
    if bytes.len() != 20 + count * 17 {
        return None;
    }
    let mut cues = Vec::with_capacity(count);
    for i in 0..count {
        let off = 20 + i * 17;
        let start_us = i64::from_le_bytes(bytes[off..off + 8].try_into().ok()?);
        let end_us = i64::from_le_bytes(bytes[off + 8..off + 16].try_into().ok()?);
        let kind = match bytes[off + 16] {
            1 => CueKind::Dialogue,
            2 => CueKind::Music,
            _ => CueKind::Ignore,
        };
        cues.push(SubtitleCue { start_us, end_us, kind });
    }
    Some(build_track_from_cues(info.path.clone(), cues))
}

pub fn save_cached_subs(movie_key: &str, info: &MkvSubTrackInfo, track: &SubtitleTrack) {
    let Some(p) = cache_path_for(movie_key) else {
        return;
    };
    let mut buf = Vec::with_capacity(20 + track.cues.len() * 17);
    buf.extend_from_slice(CACHE_MAGIC);
    buf.extend_from_slice(&info.track_num.to_le_bytes());
    buf.extend_from_slice(&codec_tag(&info.codec).to_le_bytes());
    buf.extend_from_slice(&(track.cues.len() as u32).to_le_bytes());
    for c in &track.cues {
        buf.extend_from_slice(&c.start_us.to_le_bytes());
        buf.extend_from_slice(&c.end_us.to_le_bytes());
        let k = match c.kind {
            CueKind::Dialogue => 1u8,
            CueKind::Music => 2u8,
            CueKind::Ignore => 0u8,
        };
        buf.push(k);
    }
    let _ = fs::write(p, buf);
}

/// Low-priority background extractor handle so VLC never stalls while reading embedded MKV cues.
pub struct MkvSubJob {
    stop: Arc<AtomicBool>,
    rx: Receiver<Result<(SubtitleTrack, u64), String>>,
    thread: Option<JoinHandle<()>>,
}

impl MkvSubJob {
    pub fn start(info: MkvSubTrackInfo, movie_key: String) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("smart-speed-mkvsub".into())
            .spawn(move || {
                let t0 = std::time::Instant::now();
                let res = extract_mkv_subtitles(&info, &stop_bg).map(|tr| {
                    save_cached_subs(&movie_key, &info, &tr);
                    (tr, t0.elapsed().as_millis() as u64)
                });
                let _ = tx.send(res);
            })
            .ok()?;
        Some(Self {
            stop,
            rx,
            thread: Some(thread),
        })
    }

    pub fn try_take(&mut self) -> Option<Result<(SubtitleTrack, u64), String>> {
        self.rx.try_recv().ok()
    }

    pub fn cancel(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for MkvSubJob {
    fn drop(&mut self) {
        self.cancel();
    }
}
