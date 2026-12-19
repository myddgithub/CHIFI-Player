//! Saved staff score: per-track key, pitch contour, and correctable notes.
//!
//! Files sit next to the audio, using the same stem rules as local lyrics:
//! `title.score.json`, or `image.01.score.json` for a CUE / SACD track.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::engine::pitch::{self, KeyEstimate, PitchContour, PitchParams};

pub const SCORE_VERSION: u32 = 1;
/// Same page length and column count as the live staff view.
pub const PAGE_SECS: f64 = 4.0;
pub const PAGE_COLS: usize = 192;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ScoreNote {
    /// Seconds from the start of this track (CUE tracks start at 0).
    pub start_secs: f64,
    pub end_secs: f64,
    pub midi: i32,
    /// Quantized pitch before any manual correction.
    pub detected_midi: i32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ScoreFile {
    pub version: u32,
    /// Tonic pitch class, C = 0. `None` until a key is known.
    pub key_tonic: Option<u8>,
    pub key_minor: bool,
    /// True when the user chose the key. Auto estimates stay editable.
    pub key_manual: bool,
    pub hop_secs: f64,
    pub hz: Vec<f32>,
    pub conf: Vec<f32>,
    pub notes: Vec<ScoreNote>,
    #[serde(default)]
    pub vibrato: bool,
    /// Wider window and deadband than `vibrato`, for voices that swing further.
    #[serde(default)]
    pub vibrato_strong: bool,
    /// Vibrato level. On scale 2 this is 0 off through 13, the previous strongest.
    /// Older files store 0 off, 1 vibrato, 2 firmer, 3 strong, 4 strongest.
    #[serde(default)]
    pub vibrato_level: Option<u8>,
    /// 2 = fine scale. Missing means the older 0–4 levels.
    #[serde(default)]
    pub vibrato_scale: Option<u8>,
    /// Analysis source: `"vocals"` or `"original"`. Missing in older files.
    #[serde(default)]
    pub source_stem: Option<String>,
}

impl ScoreFile {
    /// Level stored in the file, or the older on/strong flags.
    pub fn vibrato_strength(&self) -> VibratoStrength {
        match self.vibrato_level {
            Some(level) if self.vibrato_scale == Some(VibratoStrength::SCALE) => {
                VibratoStrength::from_level(level)
            }
            Some(level) => VibratoStrength::from_level(VibratoStrength::migrate_legacy(level)),
            None => VibratoStrength::from_flags(self.vibrato, self.vibrato_strong),
        }
    }
}

/// How firmly the staff holds a note against vocal vibrato.
///
/// Level 0 is off. Level 13 is the previous strongest setting: a 27-frame
/// window. Each step in between changes that window by one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VibratoStrength {
    level: u8,
}

impl VibratoStrength {
    pub const SCALE: u8 = 2;
    pub const MAX_LEVEL: u8 = 13;
    pub const OFF: Self = Self { level: 0 };
    /// Previous "vibrato": 9-frame median.
    pub const NORMAL: Self = Self { level: 4 };
    /// Previous "stronger": 15-frame average.
    pub const FIRM: Self = Self { level: 7 };
    /// Previous "strong": 21-frame average.
    pub const STRONG: Self = Self { level: 10 };
    /// Previous "strongest": 27-frame average.
    pub const WIDE: Self = Self { level: 13 };

    pub fn level(self) -> u8 {
        self.level
    }

    pub fn from_level(level: u8) -> Self {
        Self {
            level: level.min(Self::MAX_LEVEL),
        }
    }

    /// Older saves used 0 off, 1 vibrato, 2 firmer, 3 strong, 4 strongest.
    pub fn migrate_legacy(level: u8) -> u8 {
        match level {
            0 => 0,
            1 => Self::NORMAL.level,
            2 => Self::FIRM.level,
            3 => Self::STRONG.level,
            _ => Self::WIDE.level,
        }
    }

    pub fn from_flags(vibrato: bool, strong: bool) -> Self {
        if strong {
            Self::WIDE
        } else if vibrato {
            Self::NORMAL
        } else {
            Self::OFF
        }
    }

    /// Centered smoothing radius in frames. Zero keeps each frame as measured.
    pub fn smooth_radius(self) -> usize {
        self.level as usize
    }

    pub fn confirm_frames(self) -> usize {
        match self.level {
            0 => 3,
            1..=4 => 4 + usize::from(self.level >= 3),
            5..=10 => 6,
            _ => 7,
        }
    }

    /// True when `midi` is still the same sung note, only swinging with vibrato.
    /// The band stays at or under one semitone so a real step still switches.
    pub fn holds_pitch(self, midi: f32, note: i32) -> bool {
        let Some(band) = self.hold_band() else {
            return false;
        };
        (midi - note as f32).abs() < band
    }

    fn hold_band(self) -> Option<f32> {
        let level = self.level;
        if level == 0 {
            return None;
        }
        let band = if level <= 4 {
            lerp(0.55, 0.75, level - 1, 3)
        } else if level <= 7 {
            lerp(0.75, 0.90, level - 4, 3)
        } else if level <= 10 {
            lerp(0.90, 0.95, level - 7, 3)
        } else {
            lerp(0.95, 1.00, level - 10, 3)
        };
        Some(band)
    }

    fn averages(self) -> bool {
        self.level >= 5
    }
}

fn lerp(from: f32, to: f32, step: u8, steps: u8) -> f32 {
    if steps == 0 {
        return to;
    }
    from + (to - from) * f32::from(step) / f32::from(steps)
}

/// Smooth frame pitches. Vibrato uses a median; the firmer levels average the
/// window so the swing settles toward the sung note.
pub fn smooth_frame_midi(frame_midi: &[Option<f32>], strength: VibratoStrength) -> Vec<Option<f32>> {
    let radius = strength.smooth_radius();
    if radius == 0 {
        return frame_midi.to_vec();
    }
    let mean = strength.averages();
    let cols = frame_midi.len();
    (0..cols)
        .map(|i| {
            let lo = i.saturating_sub(radius);
            let hi = (i + radius).min(cols.saturating_sub(1));
            let mut vals: Vec<f32> = (lo..=hi).filter_map(|j| frame_midi[j]).collect();
            if vals.len() >= 3 {
                if mean {
                    Some(vals.iter().sum::<f32>() / vals.len() as f32)
                } else {
                    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    Some(vals[vals.len() / 2])
                }
            } else {
                frame_midi[i]
            }
        })
        .collect()
}

impl ScoreFile {
    pub fn key(&self) -> Option<KeyEstimate> {
        self.key_tonic.map(|tonic_pc| KeyEstimate {
            tonic_pc,
            minor: self.key_minor,
            confidence: if self.key_manual { 1.0 } else { 0.0 },
        })
    }

    pub fn has_notes(&self) -> bool {
        !self.notes.is_empty() && !self.hz.is_empty()
    }
}

pub fn score_path(audio_path: &Path, sidecar_stem: Option<&str>) -> Option<PathBuf> {
    let parent = audio_path.parent()?;
    let stem = sidecar_stem
        .map(str::trim)
        .filter(|stem| !stem.is_empty())
        .map(str::to_string)
        .or_else(|| {
            audio_path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })?;
    if stem.trim().is_empty() {
        return None;
    }
    Some(parent.join(format!("{stem}.score.json")))
}

pub fn load(path: &Path) -> Result<Option<ScoreFile>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let score: ScoreFile =
        serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;
    if score.version != SCORE_VERSION {
        return Err(format!("unsupported score version {}", score.version));
    }
    Ok(Some(score))
}

pub fn save(path: &Path, score: &ScoreFile) -> Result<(), String> {
    let text = serde_json::to_string_pretty(score).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Decode the track (or CUE range) and build a score with the current pitch settings.
pub fn analyze_track(
    source: &Path,
    start_secs: f64,
    end_secs: Option<f64>,
    params: PitchParams,
    vibrato: VibratoStrength,
) -> Result<ScoreFile, String> {
    let decoded = crate::separate::decode_range_44k(source, start_secs, end_secs)?;
    Ok(score_from_stereo(
        &decoded.samples,
        decoded.sample_rate,
        params,
        vibrato,
    ))
}

pub fn score_from_stereo(
    samples: &[f32],
    sample_rate: u32,
    params: PitchParams,
    vibrato: VibratoStrength,
) -> ScoreFile {
    let frames = samples.len() / 2;
    let sr = sample_rate.max(1);
    let step = ((sr as usize + 31_999) / 32_000).max(1);
    let analysis_sr = (sr as usize / step).max(8_000) as u32;
    let mut mono = Vec::with_capacity(frames / step + 1);
    let mut frame = 0usize;
    while frame < frames {
        mono.push((samples[frame * 2] + samples[frame * 2 + 1]) * 0.5);
        frame += step;
    }

    let hop_secs = PAGE_SECS / PAGE_COLS as f64;
    let duration = frames as f64 / sr as f64;
    let mut hz = Vec::new();
    let mut conf = Vec::new();
    let mut page_start = 0.0;
    while page_start < duration - 1e-4 {
        let page_secs = (duration - page_start).min(PAGE_SECS);
        let cols = ((page_secs / hop_secs).round() as usize).clamp(1, PAGE_COLS);
        let start = ((page_start * analysis_sr as f64).round() as usize).min(mono.len());
        let end = (((page_start + page_secs) * analysis_sr as f64).round() as usize).min(mono.len());
        let contour = if end > start + 64 {
            pitch::contour_from_mono(&mono[start..end], analysis_sr, cols, params)
        } else {
            PitchContour {
                cols,
                hz: vec![0.0; cols],
                conf: vec![0.0; cols],
            }
        };
        hz.extend(contour.hz.iter().copied().take(cols));
        conf.extend(contour.conf.iter().copied().take(cols));
        while hz.len() < conf.len() {
            hz.push(0.0);
        }
        while conf.len() < hz.len() {
            conf.push(0.0);
        }
        page_start += PAGE_SECS;
    }

    let notes = quantize_notes(&hz, &conf, hop_secs, params.f_min, params.f_max, vibrato);
    let key = estimate_from_contour(&hz, &conf, params.f_min, params.f_max);
    ScoreFile {
        version: SCORE_VERSION,
        key_tonic: key.map(|k| k.tonic_pc),
        key_minor: key.map(|k| k.minor).unwrap_or(false),
        key_manual: false,
        hop_secs,
        hz,
        conf,
        notes,
        vibrato: vibrato != VibratoStrength::OFF,
        vibrato_strong: vibrato == VibratoStrength::WIDE,
        vibrato_level: Some(vibrato.level()),
        vibrato_scale: Some(VibratoStrength::SCALE),
        source_stem: None,
    }
}

fn estimate_from_contour(hz: &[f32], conf: &[f32], f_min: f32, f_max: f32) -> Option<KeyEstimate> {
    let mut hist = [0.0f32; 12];
    let mut frames = 0u32;
    for (i, &freq) in hz.iter().enumerate() {
        if freq <= 0.0 || freq < f_min || freq > f_max {
            continue;
        }
        let c = conf.get(i).copied().unwrap_or(0.0);
        if c < 0.25 {
            continue;
        }
        let midi = pitch::midi_from_hz(freq);
        let pc = (midi.round() as i32).rem_euclid(12) as usize;
        hist[pc] += c.clamp(0.0, 1.0);
        frames += 1;
    }
    if frames < 12 {
        return None;
    }
    pitch::estimate_key(&hist)
}

/// Note runs from per-frame MIDI. A new pitch must hold before the note switches.
pub fn note_runs(frame_midi: &[Option<f32>], strength: VibratoStrength) -> Vec<(usize, usize, i32)> {
    let midi_at = smooth_frame_midi(frame_midi, strength);
    let confirm = strength.confirm_frames();
    let mut runs = Vec::new();
    let mut cur: Option<(i32, usize)> = None;
    let mut pending: Option<(i32, usize)> = None;
    for i in 0..midi_at.len() {
        let Some(midi) = midi_at[i] else {
            if let Some((note, start)) = cur.take() {
                if i > start {
                    runs.push((start, i, note));
                }
            }
            pending = None;
            continue;
        };
        let near = midi.round() as i32;
        match cur {
            None => {
                cur = Some((near, i));
                pending = None;
            }
            Some((note, start)) => {
                if near == note || strength.holds_pitch(midi, note) {
                    pending = None;
                } else {
                    let moved = match pending {
                        Some((p, count)) if p == near => count + 1,
                        _ => 1,
                    };
                    if moved >= confirm {
                        if i > start {
                            runs.push((start, i, note));
                        }
                        cur = Some((near, i));
                        pending = None;
                    } else {
                        pending = Some((near, moved));
                    }
                }
            }
        }
    }
    if let Some((note, start)) = cur {
        if midi_at.len() > start {
            runs.push((start, midi_at.len(), note));
        }
    }
    runs
}

/// Same confirmation rules as the live staff: a new pitch must hold before the note switches.
pub fn quantize_notes(
    hz: &[f32],
    conf: &[f32],
    hop_secs: f64,
    f_min: f32,
    f_max: f32,
    vibrato: VibratoStrength,
) -> Vec<ScoreNote> {
    let cols = hz.len();
    let voiced = |i: usize| -> Option<f32> {
        let freq = *hz.get(i)?;
        let c = conf.get(i).copied().unwrap_or(0.0);
        (freq > 0.0 && freq >= f_min && freq <= f_max && c >= 0.25).then_some(freq)
    };
    let frame_midi: Vec<Option<f32>> = (0..cols)
        .map(|i| voiced(i).map(pitch::midi_from_hz))
        .collect();
    note_runs(&frame_midi, vibrato).into_iter()
        .filter(|run| run.1.saturating_sub(run.0) >= 2)
        .map(|(start, end, midi)| ScoreNote {
            start_secs: start as f64 * hop_secs,
            end_secs: end as f64 * hop_secs,
            midi,
            detected_midi: midi,
        })
        .collect()
}

/// Contour covering one staff page. `start_secs` is track-relative.
pub fn contour_window(score: &ScoreFile, start_secs: f64, secs: f64, cols: usize) -> PitchContour {
    let cols = cols.max(1);
    let mut hz = vec![0.0f32; cols];
    let mut conf = vec![0.0f32; cols];
    if score.hop_secs <= 0.0 || score.hz.is_empty() || secs <= 0.0 {
        return PitchContour { cols, hz, conf };
    }
    for c in 0..cols {
        let t = start_secs + (c as f64 + 0.5) / cols as f64 * secs;
        let i = (t / score.hop_secs).floor() as isize;
        if i >= 0 {
            let i = i as usize;
            if i < score.hz.len() {
                hz[c] = score.hz[i];
                conf[c] = score.conf.get(i).copied().unwrap_or(0.0);
            }
        }
    }
    PitchContour { cols, hz, conf }
}

/// Note bands that overlap one page, as staff columns plus the note index.
pub fn runs_window(
    score: &ScoreFile,
    start_secs: f64,
    secs: f64,
    cols: usize,
) -> Vec<(usize, usize, i32, usize)> {
    let cols = cols.max(1);
    if secs <= 0.0 {
        return Vec::new();
    }
    let page_end = start_secs + secs;
    let mut out = Vec::new();
    for (index, note) in score.notes.iter().enumerate() {
        if note.end_secs <= start_secs || note.start_secs >= page_end {
            continue;
        }
        let a = (((note.start_secs - start_secs) / secs) * cols as f64)
            .floor()
            .clamp(0.0, cols as f64) as usize;
        let b = (((note.end_secs - start_secs) / secs) * cols as f64)
            .ceil()
            .clamp(0.0, cols as f64) as usize;
        if b > a {
            out.push((a, b, note.midi, index));
        }
    }
    out
}

pub fn note_at(score: &ScoreFile, time_secs: f64) -> Option<usize> {
    score
        .notes
        .iter()
        .position(|note| time_secs >= note.start_secs && time_secs < note.end_secs)
}

/// Clear the pitch curve and staff notes inside `[start_secs, end_secs)`.
/// Times are track-relative. Notes that only overlap the range are clipped.
pub fn erase_pitch_range(score: &mut ScoreFile, start_secs: f64, end_secs: f64) {
    if end_secs <= start_secs || score.hop_secs <= 0.0 {
        return;
    }
    let hop = score.hop_secs;
    let i0 = (start_secs / hop).floor().max(0.0) as usize;
    let i1 = (end_secs / hop).ceil().max(0.0) as usize;
    for i in i0..i1.min(score.hz.len()) {
        score.hz[i] = 0.0;
        if let Some(conf) = score.conf.get_mut(i) {
            *conf = 0.0;
        }
    }
    let min_keep = hop;
    let mut kept = Vec::with_capacity(score.notes.len());
    for note in score.notes.drain(..) {
        if note.end_secs <= start_secs || note.start_secs >= end_secs {
            kept.push(note);
            continue;
        }
        if note.start_secs < start_secs && start_secs - note.start_secs >= min_keep {
            let mut left = note.clone();
            left.end_secs = start_secs;
            kept.push(left);
        }
        if note.end_secs > end_secs && note.end_secs - end_secs >= min_keep {
            let mut right = note;
            right.start_secs = end_secs;
            kept.push(right);
        }
    }
    score.notes = kept;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_uses_the_lyrics_stem() {
        let audio = Path::new("/music/album.flac");
        assert_eq!(
            score_path(audio, None).unwrap(),
            PathBuf::from("/music/album.score.json")
        );
        assert_eq!(
            score_path(audio, Some("album.03")).unwrap(),
            PathBuf::from("/music/album.03.score.json")
        );
    }

    #[test]
    fn steady_tone_becomes_one_note() {
        let hop = PAGE_SECS / PAGE_COLS as f64;
        let hz = vec![440.0f32; 40];
        let conf = vec![0.9f32; 40];
        let notes = quantize_notes(&hz, &conf, hop, 80.0, 1600.0, VibratoStrength::OFF);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].midi, 69);
        assert_eq!(notes[0].detected_midi, 69);
    }

    #[test]
    fn firmer_vibrato_holds_a_swing_that_the_normal_setting_splits() {
        let hop = PAGE_SECS / PAGE_COLS as f64;
        let mut hz = Vec::new();
        let cycles = 6;
        let frames_per_cycle = 10;
        for i in 0..cycles * frames_per_cycle {
            let phase = i as f32 / frames_per_cycle as f32 * std::f32::consts::TAU;
            let semis = 1.2 * phase.sin();
            hz.push(440.0 * 2f32.powf(semis / 12.0));
        }
        hz.extend(std::iter::repeat(440.0 * 2f32.powf(4.0 / 12.0)).take(30));
        let conf = vec![0.9f32; hz.len()];
        let firm = quantize_notes(&hz, &conf, hop, 80.0, 1600.0, VibratoStrength::FIRM);
        let normal = quantize_notes(&hz, &conf, hop, 80.0, 1600.0, VibratoStrength::NORMAL);
        let swing = cycles * frames_per_cycle;
        let firm_during = firm
            .iter()
            .filter(|note| note.start_secs < swing as f64 * hop)
            .count();
        let normal_during = normal
            .iter()
            .filter(|note| note.start_secs < swing as f64 * hop)
            .count();
        assert_eq!(firm_during, 1);
        assert!(normal_during > firm_during);
        assert!(firm.iter().any(|note| note.midi == 73));
    }

    #[test]
    fn strongest_vibrato_still_follows_a_two_semitone_step() {
        let hop = PAGE_SECS / PAGE_COLS as f64;
        let mut hz = vec![440.0f32; 40];
        hz.extend(std::iter::repeat(440.0 * 2f32.powf(2.0 / 12.0)).take(40));
        let conf = vec![0.9f32; hz.len()];
        let notes = quantize_notes(&hz, &conf, hop, 80.0, 1600.0, VibratoStrength::WIDE);
        assert!(notes.iter().any(|note| note.midi == 69));
        assert!(notes.iter().any(|note| note.midi == 71));
    }

    #[test]
    fn older_score_flags_still_choose_a_vibrato_level() {
        let mut score = ScoreFile::default();
        score.vibrato = true;
        assert_eq!(score.vibrato_strength(), VibratoStrength::NORMAL);
        score.vibrato_strong = true;
        assert_eq!(score.vibrato_strength(), VibratoStrength::WIDE);
        score.vibrato_level = Some(2);
        assert_eq!(score.vibrato_strength(), VibratoStrength::FIRM);
        score.vibrato_level = Some(4);
        assert_eq!(score.vibrato_strength(), VibratoStrength::WIDE);
        score.vibrato_scale = Some(VibratoStrength::SCALE);
        score.vibrato_level = Some(4);
        assert_eq!(score.vibrato_strength().smooth_radius(), 4);
        assert_eq!(VibratoStrength::WIDE.smooth_radius(), 13);
    }

    #[test]
    fn corrected_note_survives_a_roundtrip() {
        let dir = std::env::temp_dir().join(format!("chifi-score-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tone.score.json");
        let mut score = ScoreFile {
            version: SCORE_VERSION,
            key_tonic: Some(0),
            key_minor: false,
            key_manual: true,
            hop_secs: 0.02,
            hz: vec![440.0; 8],
            conf: vec![0.9; 8],
            notes: vec![ScoreNote {
                start_secs: 0.0,
                end_secs: 0.16,
                midi: 69,
                detected_midi: 69,
            }],
            vibrato: false,
            vibrato_strong: false,
            vibrato_level: None,
            vibrato_scale: None,
            source_stem: None,
        };
        score.notes[0].midi = 70;
        save(&path, &score).unwrap();
        let loaded = load(&path).unwrap().unwrap();
        assert_eq!(loaded.notes[0].midi, 70);
        assert_eq!(loaded.notes[0].detected_midi, 69);
        assert!(loaded.key_manual);
        assert_eq!(loaded.key().unwrap().tonic_pc, 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn page_window_keeps_the_note_under_the_playhead() {
        let score = ScoreFile {
            version: SCORE_VERSION,
            hop_secs: 0.5,
            hz: vec![0.0, 440.0, 440.0, 0.0],
            conf: vec![0.0, 0.9, 0.9, 0.0],
            notes: vec![ScoreNote {
                start_secs: 0.5,
                end_secs: 1.5,
                midi: 69,
                detected_midi: 69,
            }],
            ..ScoreFile::default()
        };
        assert_eq!(note_at(&score, 0.75), Some(0));
        assert_eq!(note_at(&score, 1.5), None);
        let runs = runs_window(&score, 0.0, 2.0, 4);
        assert_eq!(runs, vec![(1, 3, 69, 0)]);
        let contour = contour_window(&score, 0.0, 2.0, 4);
        assert!(contour.hz[1] > 400.0);
    }

    #[test]
    fn erase_pitch_range_clears_curve_and_clips_notes() {
        let mut score = ScoreFile {
            version: SCORE_VERSION,
            hop_secs: 0.5,
            hz: vec![440.0, 440.0, 440.0, 440.0],
            conf: vec![0.9, 0.9, 0.9, 0.9],
            notes: vec![ScoreNote {
                start_secs: 0.0,
                end_secs: 2.0,
                midi: 69,
                detected_midi: 69,
            }],
            ..ScoreFile::default()
        };
        erase_pitch_range(&mut score, 0.5, 1.5);
        assert_eq!(score.hz, vec![440.0, 0.0, 0.0, 440.0]);
        assert_eq!(score.notes.len(), 2);
        assert_eq!(score.notes[0].end_secs, 0.5);
        assert_eq!(score.notes[1].start_secs, 1.5);
    }
}
