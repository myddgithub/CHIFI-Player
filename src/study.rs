//! Fuse a saved staff score with syllable alignment and export research tables.

use std::path::Path;

use serde::Serialize;

use crate::align::{self, AlignFile, AlignedSyllable};
use crate::engine::pitch::spelled_note_name;
use crate::score::ScoreFile;

const EDGE_SECS: f64 = 0.030;
const MIN_OVERLAP_SECS: f64 = 0.020;
const MIN_CONF: f32 = 0.25;

#[derive(Clone, Debug, Serialize)]
pub struct StudySyllable {
    pub index: usize,
    pub line_idx: usize,
    pub text: String,
    pub pinyin: String,
    pub tone: Option<u8>,
    pub start_secs: f64,
    pub end_secs: f64,
    pub duration_secs: f64,
    pub confidence: Option<f32>,
    pub note_indices: Vec<usize>,
    pub note_count: usize,
    pub is_melisma: bool,
    pub primary_midi: Option<i32>,
    pub start_midi: Option<i32>,
    pub end_midi: Option<i32>,
    pub note_delta_st: Option<i32>,
    pub voiced_ratio: f64,
    pub f0_mean_st: Option<f64>,
    pub f0_median_st: Option<f64>,
    pub f0_min_st: Option<f64>,
    pub f0_max_st: Option<f64>,
    pub f0_range_st: Option<f64>,
    pub f0_slope_st_per_sec: Option<f64>,
    pub f0_contour_10pt: [Option<f64>; 10],
    pub prev_tone: Option<u8>,
    pub tone_pair: Option<String>,
    pub melody_interval_st: Option<i32>,
    pub melody_dir: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StudyFile {
    pub title: String,
    pub source_stem: String,
    pub aligner: String,
    pub f0_source: String,
    pub key_tonic: Option<u8>,
    pub key_minor: bool,
    pub hop_secs: f64,
    pub syllables: Vec<StudySyllable>,
    pub notes: Vec<crate::score::ScoreNote>,
}

pub fn build_study(title: &str, score: &ScoreFile, align: &AlignFile) -> StudyFile {
    let mut syllables: Vec<StudySyllable> = align
        .syllables
        .iter()
        .map(|syllable| fuse_syllable(score, align, syllable))
        .collect();
    fill_cross_syllable(&mut syllables);
    StudyFile {
        title: title.to_string(),
        source_stem: score
            .source_stem
            .clone()
            .unwrap_or_else(|| align.source_stem.clone()),
        aligner: align.aligner.clone(),
        f0_source: "chifi_staff_tracker".into(),
        key_tonic: score.key_tonic,
        key_minor: score.key_minor,
        hop_secs: score.hop_secs,
        syllables,
        notes: score.notes.clone(),
    }
}

fn fuse_syllable(score: &ScoreFile, align: &AlignFile, syllable: &AlignedSyllable) -> StudySyllable {
    let (start, end) = align.syllable_time(syllable);
    let (pitch_start, pitch_end) = voiced_span(syllable, start, end);
    let matches = match_notes(score, start, end);
    let primary = matches
        .iter()
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(index, _)| *index);
    let start_midi = matches.first().map(|(index, _)| score.notes[*index].midi);
    let end_midi = matches.last().map(|(index, _)| score.notes[*index].midi);
    let frames = voiced_frames(score, pitch_start, pitch_end);
    let contour = contour_10(&frames, pitch_start, pitch_end);
    let mut stats = f0_stats(&frames);
    stats.voiced_ratio = syllable_voiced_ratio(score, pitch_start, pitch_end);
    StudySyllable {
        index: syllable.index,
        line_idx: syllable.line_idx,
        text: syllable.text.clone(),
        pinyin: syllable.pinyin.clone(),
        tone: syllable.tone,
        start_secs: start,
        end_secs: end,
        duration_secs: (end - start).max(0.0),
        confidence: syllable.confidence,
        note_count: matches.len(),
        is_melisma: matches.len() > 1,
        note_indices: matches.iter().map(|(index, _)| *index).collect(),
        primary_midi: primary.map(|index| score.notes[index].midi),
        start_midi,
        end_midi,
        note_delta_st: match (start_midi, end_midi) {
            (Some(a), Some(b)) => Some(b - a),
            _ => None,
        },
        voiced_ratio: stats.voiced_ratio,
        f0_mean_st: stats.mean,
        f0_median_st: stats.median,
        f0_min_st: stats.min,
        f0_max_st: stats.max,
        f0_range_st: stats.range,
        f0_slope_st_per_sec: stats.slope,
        f0_contour_10pt: contour,
        prev_tone: None,
        tone_pair: None,
        melody_interval_st: None,
        melody_dir: None,
    }
}

fn voiced_span(syllable: &AlignedSyllable, start: f64, end: f64) -> (f64, f64) {
    let voiced: Vec<_> = syllable
        .phones
        .iter()
        .filter(|phone| !is_unvoiced_phone(&phone.label))
        .collect();
    if voiced.is_empty() {
        return (start, end);
    }
    let phone_start = voiced
        .iter()
        .map(|phone| phone.start_secs)
        .fold(f64::INFINITY, f64::min);
    let phone_end = voiced
        .iter()
        .map(|phone| phone.end_secs)
        .fold(f64::NEG_INFINITY, f64::max);
    if phone_start.is_finite() && phone_end > phone_start {
        (phone_start, phone_end)
    } else {
        (start, end)
    }
}

fn is_unvoiced_phone(label: &str) -> bool {
    matches!(
        label.trim().to_ascii_lowercase().as_str(),
        "sp" | "ap" | "sil" | "pau" | ""
    )
}

fn match_notes(score: &ScoreFile, start: f64, end: f64) -> Vec<(usize, f64)> {
    let lo = start - EDGE_SECS;
    let hi = end + EDGE_SECS;
    let mut matches = Vec::new();
    for (index, note) in score.notes.iter().enumerate() {
        let overlap = overlap_secs(lo, hi, note.start_secs, note.end_secs);
        if overlap >= MIN_OVERLAP_SECS {
            matches.push((index, overlap));
        }
    }
    matches
}

fn overlap_secs(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    (a1.min(b1) - a0.max(b0)).max(0.0)
}

struct Frame {
    time: f64,
    st: f64,
}

fn voiced_frames(score: &ScoreFile, start: f64, end: f64) -> Vec<Frame> {
    let hop = score.hop_secs.max(1e-6);
    let mut frames = Vec::new();
    for (i, &hz) in score.hz.iter().enumerate() {
        let time = i as f64 * hop;
        if time < start || time >= end {
            continue;
        }
        let conf = score.conf.get(i).copied().unwrap_or(0.0);
        if hz > 0.0 && conf >= MIN_CONF {
            frames.push(Frame {
                time,
                st: 69.0 + 12.0 * (hz as f64 / 440.0).log2(),
            });
        }
    }
    frames
}

struct F0Stats {
    voiced_ratio: f64,
    mean: Option<f64>,
    median: Option<f64>,
    min: Option<f64>,
    max: Option<f64>,
    range: Option<f64>,
    slope: Option<f64>,
}

fn f0_stats(frames: &[Frame]) -> F0Stats {
    if frames.is_empty() {
        return F0Stats {
            voiced_ratio: 0.0,
            mean: None,
            median: None,
            min: None,
            max: None,
            range: None,
            slope: None,
        };
    }
    let mut values: Vec<f64> = frames.iter().map(|frame| frame.st).collect();
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = values[values.len() / 2];
    let min = values[0];
    let max = values[values.len() - 1];
    F0Stats {
        voiced_ratio: 1.0,
        mean: Some(mean),
        median: Some(median),
        min: Some(min),
        max: Some(max),
        range: Some(max - min),
        slope: linear_slope(frames),
    }
}

fn linear_slope(frames: &[Frame]) -> Option<f64> {
    if frames.len() < 2 {
        return None;
    }
    let n = frames.len() as f64;
    let sum_t: f64 = frames.iter().map(|frame| frame.time).sum();
    let sum_y: f64 = frames.iter().map(|frame| frame.st).sum();
    let sum_tt: f64 = frames.iter().map(|frame| frame.time * frame.time).sum();
    let sum_ty: f64 = frames.iter().map(|frame| frame.time * frame.st).sum();
    let denom = n * sum_tt - sum_t * sum_t;
    if denom.abs() < 1e-12 {
        None
    } else {
        Some((n * sum_ty - sum_t * sum_y) / denom)
    }
}

fn contour_10(frames: &[Frame], start: f64, end: f64) -> [Option<f64>; 10] {
    let mut out = [None; 10];
    if frames.is_empty() || end <= start {
        return out;
    }
    for (i, slot) in out.iter_mut().enumerate() {
        let t = start + (i as f64 + 0.5) / 10.0 * (end - start);
        *slot = nearest_st(frames, t);
    }
    out
}

fn nearest_st(frames: &[Frame], time: f64) -> Option<f64> {
    frames
        .iter()
        .min_by(|a, b| {
            (a.time - time)
                .abs()
                .partial_cmp(&(b.time - time).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|frame| frame.st)
}

fn fill_cross_syllable(syllables: &mut [StudySyllable]) {
    for i in 1..syllables.len() {
        if syllables[i].line_idx != syllables[i - 1].line_idx {
            continue;
        }
        syllables[i].prev_tone = syllables[i - 1].tone;
        syllables[i].tone_pair = match (syllables[i - 1].tone, syllables[i].tone) {
            (Some(a), Some(b)) => Some(format!("{a}-{b}")),
            _ => None,
        };
        syllables[i].melody_interval_st = match (syllables[i - 1].primary_midi, syllables[i].primary_midi)
        {
            (Some(a), Some(b)) => Some(b - a),
            _ => None,
        };
        syllables[i].melody_dir = syllables[i].melody_interval_st.map(|delta| {
            if delta > 0 {
                "up".into()
            } else if delta < 0 {
                "down".into()
            } else {
                "level".into()
            }
        });
    }
}

pub fn write_csv(path: &Path, study: &StudyFile) -> Result<(), String> {
    let mut out = String::from("\u{feff}");
    out.push_str("index,line_idx,text,pinyin,tone,start_secs,end_secs,duration_secs,confidence,note_indices,note_count,is_melisma,primary_midi,start_midi,end_midi,note_delta_st,voiced_ratio,f0_mean_st,f0_median_st,f0_min_st,f0_max_st,f0_range_st,f0_slope_st_per_sec,prev_tone,tone_pair,melody_interval_st,melody_dir");
    for i in 1..=10 {
        out.push_str(&format!(",f0_{i:02}"));
    }
    out.push('\n');
    for row in &study.syllables {
        let notes = row
            .note_indices
            .iter()
            .map(|index| index.to_string())
            .collect::<Vec<_>>()
            .join(";");
        let mut line = format!(
            "{},{},{},{},{},{:.4},{:.4},{:.4},{},{},{},{},{},{},{},{},{:.4},{},{},{},{},{},{},{},{},{},{}",
            row.index,
            row.line_idx,
            csv_cell(&row.text),
            csv_cell(&row.pinyin),
            opt_u8(row.tone),
            row.start_secs,
            row.end_secs,
            row.duration_secs,
            opt_f32(row.confidence),
            csv_cell(&notes),
            row.note_count,
            row.is_melisma,
            opt_i32(row.primary_midi),
            opt_i32(row.start_midi),
            opt_i32(row.end_midi),
            opt_i32(row.note_delta_st),
            row.voiced_ratio,
            opt_f64(row.f0_mean_st),
            opt_f64(row.f0_median_st),
            opt_f64(row.f0_min_st),
            opt_f64(row.f0_max_st),
            opt_f64(row.f0_range_st),
            opt_f64(row.f0_slope_st_per_sec),
            opt_u8(row.prev_tone),
            csv_cell(row.tone_pair.as_deref().unwrap_or("")),
            opt_i32(row.melody_interval_st),
            csv_cell(row.melody_dir.as_deref().unwrap_or("")),
        );
        for point in row.f0_contour_10pt {
            line.push(',');
            line.push_str(&opt_f64(point));
        }
        line.push('\n');
        out.push_str(&line);
    }
    std::fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn write_json(path: &Path, study: &StudyFile) -> Result<(), String> {
    let text = serde_json::to_string_pretty(study).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn write_textgrid(path: &Path, study: &StudyFile, score: &ScoreFile) -> Result<(), String> {
    let xmax = study
        .syllables
        .last()
        .map(|row| row.end_secs)
        .unwrap_or(0.0)
        .max(score.hz.len() as f64 * score.hop_secs);
    let syllables: Vec<(f64, f64, String)> = study
        .syllables
        .iter()
        .map(|row| (row.start_secs, row.end_secs, row.text.clone()))
        .collect();
    let pinyin: Vec<(f64, f64, String)> = study
        .syllables
        .iter()
        .map(|row| {
            let label = match row.tone {
                Some(tone) if !row.pinyin.is_empty() => format!("{}{tone}", row.pinyin),
                _ => row.pinyin.clone(),
            };
            (row.start_secs, row.end_secs, label)
        })
        .collect();
    let notes: Vec<(f64, f64, String)> = study
        .syllables
        .iter()
        .map(|row| {
            let label = row
                .primary_midi
                .map(|midi| {
                    let name = spelled_note_name(midi, score.key());
                    format!("{name}({midi})")
                })
                .unwrap_or_default();
            (row.start_secs, row.end_secs, label)
        })
        .collect();
    let syllable_tier = align::cover_intervals(xmax, &syllables);
    let pinyin_tier = align::cover_intervals(xmax, &pinyin);
    let note_tier = align::cover_intervals(xmax, &notes);
    align::write_textgrid(
        path,
        xmax,
        &[
            ("syllable", syllable_tier.as_slice()),
            ("pinyin_tone", pinyin_tier.as_slice()),
            ("note", note_tier.as_slice()),
        ],
    )
}

pub fn export_all(
    csv_path: &Path,
    json_path: &Path,
    textgrid_path: &Path,
    study: &StudyFile,
    score: &ScoreFile,
) -> Result<(), String> {
    write_csv(csv_path, study)?;
    write_json(json_path, study)?;
    write_textgrid(textgrid_path, study, score)?;
    Ok(())
}

fn csv_cell(text: &str) -> String {
    if text.contains([',', '"', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn opt_f64(value: Option<f64>) -> String {
    value.map(|v| format!("{v:.4}")).unwrap_or_default()
}

fn opt_f32(value: Option<f32>) -> String {
    value.map(|v| format!("{v:.4}")).unwrap_or_default()
}

fn opt_i32(value: Option<i32>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

fn opt_u8(value: Option<u8>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// Voiced ratio uses the syllable window, including unvoiced frames.
pub fn syllable_voiced_ratio(score: &ScoreFile, start: f64, end: f64) -> f64 {
    let hop = score.hop_secs.max(1e-6);
    let mut total = 0usize;
    let mut voiced = 0usize;
    for (i, &hz) in score.hz.iter().enumerate() {
        let time = i as f64 * hop;
        if time < start || time >= end {
            continue;
        }
        total += 1;
        let conf = score.conf.get(i).copied().unwrap_or(0.0);
        if hz > 0.0 && conf >= MIN_CONF {
            voiced += 1;
        }
    }
    if total == 0 {
        0.0
    } else {
        voiced as f64 / total as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::{AlignFile, AlignedSyllable};
    use crate::score::{ScoreNote, SCORE_VERSION};

    #[test]
    fn syllable_matches_overlapping_note_and_skips_a_graze() {
        let score = ScoreFile {
            version: SCORE_VERSION,
            hop_secs: 0.02,
            hz: vec![440.0; 40],
            conf: vec![0.9; 40],
            notes: vec![
                ScoreNote {
                    start_secs: 0.10,
                    end_secs: 0.40,
                    midi: 69,
                    detected_midi: 69,
                },
                ScoreNote {
                    start_secs: 0.70,
                    end_secs: 0.71,
                    midi: 72,
                    detected_midi: 72,
                },
            ],
            source_stem: Some("vocals".into()),
            ..ScoreFile::default()
        };
        let align = AlignFile {
            syllables: vec![AlignedSyllable {
                index: 0,
                line_idx: 0,
                text: "小".into(),
                pinyin: "xiao".into(),
                tone: Some(3),
                start_secs: 0.12,
                end_secs: 0.38,
                confidence: None,
                phones: Vec::new(),
            }],
            ..AlignFile::default()
        };
        let study = build_study("demo", &score, &align);
        assert_eq!(study.syllables[0].note_indices, vec![0]);
        assert_eq!(study.syllables[0].primary_midi, Some(69));
        assert!(study.syllables[0].f0_mean_st.unwrap() > 68.0);
    }

    #[test]
    fn xiaocheng_score_and_textgrid_export_study_rows() {
        let score_path = Path::new(
            r"Z:\无损音乐\华语\邓丽君\邓丽君极品之选2(环球SACD天碟) dsf\01 - 小城故事.score.json",
        );
        let grid_path = Path::new(
            r"C:\Users\edwar\AppData\Roaming\HiFiPlayer\stems\01 - 小城故事-98489edc\vocals.TextGrid",
        );
        if !score_path.is_file() || !grid_path.is_file() {
            return;
        }
        let score = crate::score::load(score_path).unwrap().unwrap();
        let align = crate::align::parse_textgrid(&crate::align::read_text_file(grid_path).unwrap())
            .unwrap();
        let study = build_study("小城故事", &score, &align);
        assert_eq!(study.syllables[0].text, "小");
        assert!(study.syllables.iter().any(|row| row.primary_midi.is_some()));
        let dir = std::env::temp_dir().join(format!("chifi-study-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let csv = dir.join("xiaocheng.study.csv");
        write_csv(&csv, &study).unwrap();
        let bytes = std::fs::read(&csv).unwrap();
        assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("小"));
        let html = crate::score_export::render_html_aligned(
            &score,
            &crate::score_export::StaffExport {
                title: "小城故事".into(),
                show_lyrics: true,
                row_secs: 10,
                ..crate::score_export::StaffExport::default()
            },
            Some(&align),
        );
        assert!(html.contains("class=\"lyric\""));
        assert!(html.contains("小"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
