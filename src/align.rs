//! Syllable alignment sidecars: `title.align.json`, plus Praat TextGrid import.
//!
//! Files sit next to the audio, using the same stem rules as scores and lyrics.
//! A TextGrid dropped in the stem cache (`vocals.TextGrid`) is also accepted.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const ALIGN_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AlignedPhone {
    pub label: String,
    pub start_secs: f64,
    pub end_secs: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AlignedSyllable {
    pub index: usize,
    pub line_idx: usize,
    pub text: String,
    pub pinyin: String,
    /// 1–4, neutral tone 5, or missing when the syllable is not Chinese.
    pub tone: Option<u8>,
    pub start_secs: f64,
    pub end_secs: f64,
    #[serde(default)]
    pub confidence: Option<f32>,
    #[serde(default)]
    pub phones: Vec<AlignedPhone>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AlignFile {
    pub version: u32,
    #[serde(default = "default_source_stem")]
    pub source_stem: String,
    #[serde(default = "default_aligner")]
    pub aligner: String,
    #[serde(default)]
    pub offset_secs: f64,
    #[serde(default)]
    pub syllables: Vec<AlignedSyllable>,
}

fn default_source_stem() -> String {
    "vocals".into()
}

fn default_aligner() -> String {
    "textgrid_import".into()
}

impl Default for AlignFile {
    fn default() -> Self {
        Self {
            version: ALIGN_VERSION,
            source_stem: default_source_stem(),
            aligner: default_aligner(),
            offset_secs: 0.0,
            syllables: Vec::new(),
        }
    }
}

impl AlignFile {
    pub fn has_syllables(&self) -> bool {
        !self.syllables.is_empty()
    }

    pub fn syllable_time(&self, syllable: &AlignedSyllable) -> (f64, f64) {
        (
            syllable.start_secs + self.offset_secs,
            syllable.end_secs + self.offset_secs,
        )
    }
}

impl AlignedSyllable {
    pub fn pinyin_tone(&self) -> String {
        match self.tone {
            Some(tone) if !self.pinyin.is_empty() => format!("{}{tone}", self.pinyin),
            _ if !self.pinyin.is_empty() => self.pinyin.clone(),
            _ => self.text.clone(),
        }
    }
}

pub fn align_path(audio_path: &Path, sidecar_stem: Option<&str>) -> Option<PathBuf> {
    sidecar_with_suffix(audio_path, sidecar_stem, "align.json")
}

pub fn study_path(audio_path: &Path, sidecar_stem: Option<&str>, suffix: &str) -> Option<PathBuf> {
    sidecar_with_suffix(audio_path, sidecar_stem, suffix)
}

fn sidecar_with_suffix(
    audio_path: &Path,
    sidecar_stem: Option<&str>,
    suffix: &str,
) -> Option<PathBuf> {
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
    Some(parent.join(format!("{stem}.{suffix}")))
}

pub fn load(path: &Path) -> Result<Option<AlignFile>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let align: AlignFile =
        serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;
    if align.version != ALIGN_VERSION {
        return Err(format!("unsupported align version {}", align.version));
    }
    Ok(Some(align))
}

pub fn save(path: &Path, align: &AlignFile) -> Result<(), String> {
    let text = serde_json::to_string_pretty(align).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Load `.align.json` or a Praat TextGrid. TextGrid imports become align files.
pub fn load_any(path: &Path) -> Result<AlignFile, String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.ends_with(".json") {
        return load(path)?.ok_or_else(|| format!("missing {}", path.display()));
    }
    let text = read_text_file(path)?;
    parse_textgrid(&text)
}

pub fn read_text_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    decode_text(&bytes).ok_or_else(|| format!("decode {}: not UTF-8 or UTF-16", path.display()))
}

fn decode_text(bytes: &[u8]) -> Option<String> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return utf16_to_string(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return utf16_to_string(&bytes[2..], false);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(text.trim_start_matches('\u{feff}').to_string());
    }
    None
}

fn utf16_to_string(bytes: &[u8], little: bool) -> Option<String> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| {
            if little {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            }
        })
        .collect();
    String::from_utf16(&units).ok()
}

/// Prefer a sidecar align file, then a sidecar TextGrid, then one in the stem cache.
pub fn find_align_source(
    audio_path: &Path,
    sidecar_stem: Option<&str>,
    stem_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = align_path(audio_path, sidecar_stem) {
        if path.is_file() {
            return Some(path);
        }
        if let Some(parent) = path.parent() {
            let stem = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".align.json"))
                .unwrap_or("");
            for ext in ["TextGrid", "textgrid", "TEXTGRID"] {
                let candidate = parent.join(format!("{stem}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let dir = stem_dir?;
    let stem = sidecar_stem
        .map(str::trim)
        .filter(|stem| !stem.is_empty())
        .map(str::to_string)
        .or_else(|| {
            audio_path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let mut names = vec![
        "vocals.TextGrid".to_string(),
        "vocals.textgrid".to_string(),
        format!("{stem}.TextGrid"),
        format!("{stem}.textgrid"),
        "vocals.align.json".to_string(),
    ];
    names.dedup();
    for name in names {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[derive(Clone, Debug)]
struct Interval {
    start: f64,
    end: f64,
    text: String,
}

#[derive(Clone, Debug)]
struct Tier {
    name: String,
    intervals: Vec<Interval>,
}

/// Parse a Praat TextGrid and keep syllable intervals that carry words or pinyin.
pub fn parse_textgrid(text: &str) -> Result<AlignFile, String> {
    let tiers = parse_tiers(text)?;
    if tiers.is_empty() {
        return Err("TextGrid has no IntervalTier".into());
    }
    let word_tier = pick_tier(&tiers, TierKind::Words);
    let pinyin_tier = pick_tier(&tiers, TierKind::Pinyin);
    let phone_tier = pick_tier(&tiers, TierKind::Phones);
    let line_tier = pick_tier(&tiers, TierKind::Lines);
    let source = word_tier.or(pinyin_tier).ok_or_else(|| {
        "TextGrid needs a words, syllables, WD, or pinyin tier with syllable labels".to_string()
    })?;

    let mut syllables = Vec::new();
    for interval in &source.intervals {
        let label = interval.text.trim();
        if is_silence(label) {
            continue;
        }
        let (text, pinyin, tone) = split_label(label);
        if text.is_empty() && pinyin.is_empty() {
            continue;
        }
        let mut syllable = AlignedSyllable {
            index: syllables.len(),
            line_idx: 0,
            text,
            pinyin,
            tone,
            start_secs: interval.start,
            end_secs: interval.end.max(interval.start),
            confidence: None,
            phones: Vec::new(),
        };
        if let Some(pinyin_tier) = pinyin_tier {
            if let Some(py) = overlapping_label(pinyin_tier, interval) {
                let (py_text, py_plain, py_tone) = split_label(&py);
                if syllable.pinyin.is_empty() {
                    syllable.pinyin = if py_plain.is_empty() { py_text } else { py_plain };
                }
                if syllable.tone.is_none() {
                    syllable.tone = py_tone;
                }
            }
        }
        if syllable.text.is_empty() {
            syllable.text = syllable.pinyin_tone();
        }
        if let Some(phone_tier) = phone_tier {
            syllable.phones = phones_inside(phone_tier, interval);
        }
        syllables.push(syllable);
    }
    if syllables.is_empty() {
        return Err("TextGrid syllable tier has no labeled intervals".into());
    }
    assign_lines(&mut syllables, line_tier);
    Ok(AlignFile {
        version: ALIGN_VERSION,
        source_stem: "vocals".into(),
        aligner: "textgrid_import".into(),
        offset_secs: 0.0,
        syllables,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TierKind {
    Words,
    Pinyin,
    Phones,
    Lines,
}

fn pick_tier(tiers: &[Tier], kind: TierKind) -> Option<&Tier> {
    tiers.iter().find(|tier| tier_kind(&tier.name) == Some(kind))
}

fn tier_kind(name: &str) -> Option<TierKind> {
    let key = name.trim().to_ascii_lowercase();
    match key.as_str() {
        "wd" | "word" | "words" | "syllable" | "syllables" | "hanzi" | "汉字" | "字" | "chars"
        | "characters" => Some(TierKind::Words),
        "py" | "pinyin" | "phones_py" => Some(TierKind::Pinyin),
        "phone" | "phones" | "phoneme" | "phonemes" => Some(TierKind::Phones),
        "sg" | "line" | "lines" | "sentence" | "sentences" | "utt" => Some(TierKind::Lines),
        _ => None,
    }
}

fn is_silence(label: &str) -> bool {
    let key = label.trim();
    key.is_empty()
        || matches!(
            key.to_ascii_lowercase().as_str(),
            "sp" | "ap" | "sil" | "pau" | "nsn" | "<eps>" | "eps" | "silence"
        )
}

fn split_label(label: &str) -> (String, String, Option<u8>) {
    let label = label.trim();
    if label.chars().any(is_cjk) {
        return (label.to_string(), String::new(), None);
    }
    if let Some((pinyin, tone)) = split_pinyin_tone(label) {
        return (String::new(), pinyin, tone);
    }
    (label.to_string(), String::new(), None)
}

fn split_pinyin_tone(label: &str) -> Option<(String, Option<u8>)> {
    let label = label.trim();
    if label.is_empty() || !label.chars().all(|ch| ch.is_ascii_alphabetic() || ch.is_ascii_digit())
    {
        return None;
    }
    let digits: String = label
        .chars()
        .rev()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if digits.is_empty() {
        if label.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return Some((label.to_ascii_lowercase(), None));
        }
        return None;
    }
    let pinyin = label[..label.len() - digits.len()].to_ascii_lowercase();
    if pinyin.is_empty() || !pinyin.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    let tone = match digits.as_str() {
        "1" | "2" | "3" | "4" => digits.parse().ok(),
        "0" | "5" => Some(5),
        _ => None,
    };
    Some((pinyin, tone))
}

fn is_cjk(ch: char) -> bool {
    matches!(ch,
        '\u{3400}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{20000}'..='\u{2CEAF}'
    )
}

fn overlapping_label(tier: &Tier, interval: &Interval) -> Option<String> {
    let mid = (interval.start + interval.end) * 0.5;
    tier.intervals.iter().find_map(|other| {
        if mid >= other.start && mid < other.end && !is_silence(&other.text) {
            Some(other.text.trim().to_string())
        } else {
            None
        }
    })
}

fn phones_inside(tier: &Tier, interval: &Interval) -> Vec<AlignedPhone> {
    tier.intervals
        .iter()
        .filter(|phone| {
            let mid = (phone.start + phone.end) * 0.5;
            mid >= interval.start && mid < interval.end && !is_silence(&phone.text)
        })
        .map(|phone| AlignedPhone {
            label: phone.text.trim().to_string(),
            start_secs: phone.start,
            end_secs: phone.end,
        })
        .collect()
}

fn assign_lines(syllables: &mut [AlignedSyllable], line_tier: Option<&Tier>) {
    if let Some(tier) = line_tier {
        let mut line_idx = 0usize;
        let mut seen = false;
        for interval in &tier.intervals {
            if is_silence(&interval.text) {
                if seen {
                    line_idx += 1;
                    seen = false;
                }
                continue;
            }
            for syllable in syllables.iter_mut() {
                let mid = (syllable.start_secs + syllable.end_secs) * 0.5;
                if mid >= interval.start && mid < interval.end {
                    syllable.line_idx = line_idx;
                    seen = true;
                }
            }
        }
        return;
    }
    let mut line_idx = 0usize;
    for i in 1..syllables.len() {
        if syllables[i].start_secs - syllables[i - 1].end_secs > 0.45 {
            line_idx += 1;
        }
        syllables[i].line_idx = line_idx;
    }
}

fn parse_tiers(text: &str) -> Result<Vec<Tier>, String> {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    if lines.iter().any(|line| line.starts_with("item [")) {
        parse_long_tiers(&lines)
    } else {
        parse_short_tiers(&lines)
    }
}

fn parse_long_tiers(lines: &[&str]) -> Result<Vec<Tier>, String> {
    let mut tiers = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !lines[i].starts_with("item [") {
            i += 1;
            continue;
        }
        i += 1;
        let mut class = String::new();
        let mut name = String::new();
        let mut intervals = Vec::new();
        while i < lines.len() && !lines[i].starts_with("item [") {
            if let Some(value) = field_value(lines[i], "class") {
                class = value;
            } else if let Some(value) = field_value(lines[i], "name") {
                name = value;
            } else if lines[i].starts_with("intervals [") {
                i += 1;
                let mut start = None;
                let mut end = None;
                let mut label = String::new();
                while i < lines.len()
                    && !lines[i].starts_with("intervals [")
                    && !lines[i].starts_with("item [")
                {
                    if let Some(value) = field_number(lines[i], "xmin") {
                        start = Some(value);
                    } else if let Some(value) = field_number(lines[i], "xmax") {
                        end = Some(value);
                    } else if let Some(value) = field_value(lines[i], "text") {
                        label = value;
                    }
                    i += 1;
                }
                if let (Some(start), Some(end)) = (start, end) {
                    intervals.push(Interval {
                        start,
                        end,
                        text: label,
                    });
                }
                continue;
            }
            i += 1;
        }
        if class.eq_ignore_ascii_case("IntervalTier") || class.is_empty() {
            tiers.push(Tier { name, intervals });
        }
    }
    Ok(tiers)
}

fn parse_short_tiers(lines: &[&str]) -> Result<Vec<Tier>, String> {
    let mut tiers = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let class = unquote(lines[i]);
        if class != "IntervalTier" {
            i += 1;
            continue;
        }
        if i + 3 >= lines.len() {
            break;
        }
        let name = unquote(lines[i + 1]);
        i += 4; // class, name, xmin, xmax
        if i >= lines.len() {
            break;
        }
        let count: usize = lines[i]
            .parse()
            .map_err(|_| format!("bad TextGrid interval count {}", lines[i]))?;
        i += 1;
        let mut intervals = Vec::new();
        for _ in 0..count {
            if i + 2 >= lines.len() {
                return Err("truncated short TextGrid".into());
            }
            let start = lines[i]
                .parse()
                .map_err(|_| format!("bad TextGrid xmin {}", lines[i]))?;
            let end = lines[i + 1]
                .parse()
                .map_err(|_| format!("bad TextGrid xmax {}", lines[i + 1]))?;
            let text = unquote(lines[i + 2]);
            intervals.push(Interval { start, end, text });
            i += 3;
        }
        tiers.push(Tier { name, intervals });
    }
    Ok(tiers)
}

fn field_value(line: &str, key: &str) -> Option<String> {
    let line = line.trim();
    let prefix = format!("{key} = ");
    let rest = line.strip_prefix(&prefix)?;
    Some(unquote(rest))
}

fn field_number(line: &str, key: &str) -> Option<f64> {
    field_value(line, key)?.parse().ok()
}

fn unquote(text: &str) -> String {
    let text = text.trim();
    if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
        text[1..text.len() - 1].replace("\"\"", "\"")
    } else {
        text.to_string()
    }
}

/// Praat long-text TextGrid with one IntervalTier per supplied layer.
pub fn write_textgrid(path: &Path, xmax: f64, tiers: &[(&str, &[(f64, f64, String)])]) -> Result<(), String> {
    let mut out = String::from("File type = \"ooTextFile\"\nObject class = \"TextGrid\"\n\n");
    out.push_str("xmin = 0\n");
    out.push_str(&format!("xmax = {xmax}\n"));
    out.push_str("tiers? <exists>\n");
    out.push_str(&format!("size = {}\n", tiers.len()));
    out.push_str("item []:\n");
    for (index, (name, intervals)) in tiers.iter().enumerate() {
        out.push_str(&format!("    item [{}]:\n", index + 1));
        out.push_str("        class = \"IntervalTier\"\n");
        out.push_str(&format!("        name = \"{name}\"\n"));
        out.push_str("        xmin = 0\n");
        out.push_str(&format!("        xmax = {xmax}\n"));
        out.push_str(&format!("        intervals: size = {}\n", intervals.len()));
        for (i, (start, end, text)) in intervals.iter().enumerate() {
            out.push_str(&format!("        intervals [{}]:\n", i + 1));
            out.push_str(&format!("            xmin = {start}\n"));
            out.push_str(&format!("            xmax = {end}\n"));
            out.push_str(&format!("            text = \"{}\"\n", text.replace('"', "\"\"")));
        }
    }
    std::fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Fill gaps so a Praat tier covers `[0, xmax]`.
pub fn cover_intervals(xmax: f64, spans: &[(f64, f64, String)]) -> Vec<(f64, f64, String)> {
    let mut out = Vec::new();
    let mut cursor = 0.0;
    for (start, end, text) in spans {
        let start = start.max(0.0);
        let end = end.max(start);
        if start > cursor + 1e-4 {
            out.push((cursor, start, String::new()));
        }
        out.push((start.max(cursor), end, text.clone()));
        cursor = end.max(cursor);
    }
    if xmax > cursor + 1e-4 {
        out.push((cursor, xmax, String::new()));
    }
    if out.is_empty() {
        out.push((0.0, xmax.max(0.0), String::new()));
    }
    out
}

const SOFA_SCRIPT: &str = include_str!("../scripts/sofa_align.py");

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AlignSettings {
    #[serde(default)]
    pub python_path: Option<PathBuf>,
    #[serde(default)]
    pub sofa_dir: PathBuf,
    #[serde(default)]
    pub model_path: PathBuf,
    #[serde(default)]
    pub dictionary_path: PathBuf,
}

impl AlignSettings {
    pub fn dictionary(&self) -> PathBuf {
        if self.dictionary_path.as_os_str().is_empty() {
            self.sofa_dir.join("dictionary").join("opencpop-extension.txt")
        } else {
            self.dictionary_path.clone()
        }
    }

    pub fn python(&self) -> PathBuf {
        if let Some(path) = self.python_path.as_ref().filter(|path| path.is_file()) {
            return path.clone();
        }
        if let Some(path) = crate::separate::venv_python() {
            return path;
        }
        PathBuf::from("python")
    }

    /// Fill empty SOFA paths from the app data folder when a local install is present.
    pub fn discover(&mut self) {
        if self.sofa_dir.as_os_str().is_empty()
            || (!self.sofa_dir.join("infer.py").is_file()
                && !self.sofa_dir.join("onnx_infer.py").is_file())
        {
            let bundled = crate::persist::data_dir().join("SOFA");
            if bundled.join("infer.py").is_file() || bundled.join("onnx_infer.py").is_file() {
                self.sofa_dir = bundled;
            }
        }
        if !self.model_path.is_file() {
            if let Some(model) = find_sofa_model(&self.sofa_dir) {
                self.model_path = model;
            }
        }
        if self.dictionary_path.as_os_str().is_empty() || !self.dictionary_path.is_file() {
            let dictionary = self.sofa_dir.join("dictionary").join("opencpop-extension.txt");
            if dictionary.is_file() {
                self.dictionary_path = dictionary;
            }
        }
    }

    pub fn ready(&self) -> Result<(), String> {
        if !self.sofa_dir.join("infer.py").is_file() && !self.sofa_dir.join("onnx_infer.py").is_file()
        {
            return Err("SOFA folder is missing infer.py".into());
        }
        if !self.model_path.is_file() {
            return Err("SOFA model file is missing".into());
        }
        if !self.dictionary().is_file() {
            return Err("SOFA dictionary is missing".into());
        }
        Ok(())
    }
}

fn is_sofa_model(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ckpt") || ext.eq_ignore_ascii_case("onnx"))
}

fn find_sofa_model(sofa_dir: &Path) -> Option<PathBuf> {
    let mut dirs = vec![sofa_dir.to_path_buf(), sofa_dir.join("ckpt")];
    if let Some(parent) = sofa_dir.parent() {
        dirs.push(parent.join("SOFA-model"));
    }
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut models = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if is_sofa_model(&path) {
                models.push(path);
            } else if path.is_dir() {
                if let Ok(children) = std::fs::read_dir(&path) {
                    models.extend(children.flatten().map(|child| child.path()).filter(|child| is_sofa_model(child)));
                }
            }
        }
        models.sort();
        if let Some(path) = models.into_iter().next() {
            return Some(path);
        }
    }
    None
}

pub struct AlignRequest {
    pub vocals: PathBuf,
    pub lyrics: PathBuf,
    pub out_align: PathBuf,
    pub out_textgrid: PathBuf,
    pub work_dir: PathBuf,
    pub log_path: PathBuf,
    pub time_shift: f64,
    pub settings: AlignSettings,
}

pub struct RunningAlign {
    pub started: Instant,
    pub last_line: String,
    pub log_path: PathBuf,
    child: Arc<Mutex<Option<std::process::Child>>>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<PathBuf, String>>,
    finished: Option<Result<PathBuf, String>>,
    completed: bool,
}

impl RunningAlign {
    pub fn start(request: AlignRequest) -> Result<Self, String> {
        request.settings.ready()?;
        let script = crate::persist::data_dir().join("sofa_align.py");
        std::fs::write(&script, SOFA_SCRIPT).map_err(|e| format!("write {}: {e}", script.display()))?;
        if let Some(parent) = request.log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let log = std::fs::File::create(&request.log_path)
            .map_err(|e| format!("log {}: {e}", request.log_path.display()))?;
        let log_err = log
            .try_clone()
            .map_err(|e| format!("log {}: {e}", request.log_path.display()))?;
        let mut command = Command::new(request.settings.python());
        command
            .arg(&script)
            .arg("--vocals")
            .arg(&request.vocals)
            .arg("--lyrics")
            .arg(&request.lyrics)
            .arg("--sofa-dir")
            .arg(&request.settings.sofa_dir)
            .arg("--model")
            .arg(&request.settings.model_path)
            .arg("--dictionary")
            .arg(request.settings.dictionary())
            .arg("--out-align")
            .arg(&request.out_align)
            .arg("--out-textgrid")
            .arg(&request.out_textgrid)
            .arg("--work-dir")
            .arg(&request.work_dir)
            .arg("--time-shift")
            .arg(format!("{:.3}", request.time_shift))
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let child = command
            .spawn()
            .map_err(|e| format!("start SOFA: {e}"))?;
        let child = Arc::new(Mutex::new(Some(child)));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let worker_child = child.clone();
        let worker_cancel = cancel.clone();
        let out_align = request.out_align.clone();
        let log_path = request.log_path.clone();
        std::thread::Builder::new()
            .name("hifi-sofa".into())
            .spawn(move || {
                let result = loop {
                    if worker_cancel.load(Ordering::SeqCst) {
                        break Err("cancelled".into());
                    }
                    let status = {
                        let mut guard = worker_child.lock().unwrap();
                        match guard.as_mut() {
                            Some(child) => child.try_wait(),
                            None => break Err("cancelled".into()),
                        }
                    };
                    match status {
                        Ok(Some(status)) if status.success() => {
                            break if out_align.is_file() {
                                Ok(out_align.clone())
                            } else {
                                Err(format!("SOFA finished without {}", out_align.display()))
                            };
                        }
                        Ok(Some(status)) => {
                            let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
                            let tail = tail.lines().rev().take(8).collect::<Vec<_>>();
                            let tail = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
                            break Err(format!("SOFA failed ({status}): {tail}"));
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(200)),
                        Err(err) => break Err(format!("SOFA wait: {err}")),
                    }
                };
                let _ = tx.send(result);
            })
            .map_err(|e| format!("start SOFA thread: {e}"))?;
        Ok(Self {
            started: Instant::now(),
            last_line: String::new(),
            log_path: request.log_path,
            child,
            cancel,
            rx,
            finished: None,
            completed: false,
        })
    }

    pub fn poll(&mut self) -> Option<Result<PathBuf, String>> {
        if let Ok(text) = std::fs::read_to_string(&self.log_path) {
            if let Some(line) = text.lines().rev().find(|line| !line.trim().is_empty()) {
                self.last_line = line.to_string();
            }
        }
        if self.finished.is_none() {
            if let Ok(result) = self.rx.try_recv() {
                self.finished = Some(result);
            }
        }
        let done = self.finished.take();
        if done.is_some() {
            self.completed = true;
        }
        done
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let mut guard = self.child.lock().unwrap();
        if let Some(child) = guard.as_mut() {
            #[cfg(windows)]
            {
                let pid = child.id().to_string();
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid, "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

impl Drop for RunningAlign {
    fn drop(&mut self) {
        if !self.completed {
            self.cancel();
        }
    }
}

const SOFA_FETCH: &str = include_str!("../scripts/fetch_sofa.py");
const SOFA_SOURCE_URL: &str = "https://github.com/qiuqiao/SOFA/archive/refs/heads/main.zip";
const SOFA_MODEL_URL: &str =
    "https://github.com/qiuqiao/SOFA/releases/download/v1.0.1/pretrained_mandarin_singing.zip";
const SOFA_IMPORTS: &str = "import click,einops,h5py,librosa,lightning,matplotlib,numpy,yaml,tqdm,textgrid,chardet,numba,pandas,pypinyin,torch";

/// True when the chosen Python can import the packages SOFA inference needs.
pub fn deps_ready(python: &Path) -> bool {
    python_code_ok(python, SOFA_IMPORTS)
}

fn python_code_ok(python: &Path, code: &str) -> bool {
    let mut cmd = crate::separate::hidden(Command::new(python));
    cmd.args(["-c", code])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.status().map(|status| status.success()).unwrap_or(false)
}

fn python_cuda_ok(python: &Path) -> bool {
    python_code_ok(
        python,
        "import torch,sys; sys.exit(0 if torch.cuda.is_available() else 1)",
    )
}

/// One-click installer for SOFA: reuse the app venv, download the code and
/// Mandarin model, and install missing Python packages. CUDA PyTorch is reused
/// when Demucs already installed it.
pub struct SofaInstaller {
    pub started: Instant,
    /// 0 = venv, 1 = packages, 2 = PyTorch, 3 = SOFA source, 4 = model.
    pub step: u8,
    pub last_line: String,
    child: Arc<Mutex<Option<std::process::Child>>>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<SofaInstallEvent>,
    done: Option<Result<(), String>>,
    completed: bool,
}

enum SofaInstallEvent {
    Step(u8),
    Line(String),
    Done(Result<(), String>),
}

impl SofaInstaller {
    pub fn poll(&mut self) -> Option<Result<(), String>> {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                SofaInstallEvent::Step(step) => {
                    self.step = step;
                    self.last_line.clear();
                }
                SofaInstallEvent::Line(line) => {
                    if !line.trim().is_empty() {
                        self.last_line = line;
                    }
                }
                SofaInstallEvent::Done(result) => self.done = Some(result),
            }
        }
        let done = self.done.take();
        if done.is_some() {
            self.completed = true;
        }
        done
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let mut guard = self.child.lock().unwrap();
        if let Some(child) = guard.as_mut() {
            #[cfg(windows)]
            {
                let pid = child.id().to_string();
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid, "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

impl Drop for SofaInstaller {
    fn drop(&mut self) {
        if !self.completed {
            self.cancel();
        }
    }
}

/// Start the SOFA installer. `gpu` installs CUDA PyTorch only when CUDA is missing.
pub fn install_sofa(gpu: bool) -> Result<SofaInstaller, String> {
    let (tx, rx) = channel();
    let slot: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let slot = slot.clone();
        let cancel = cancel.clone();
        std::thread::Builder::new()
            .name("hifi-sofa-install".into())
            .spawn(move || {
                let result = install_sofa_steps(gpu, &slot, &cancel, &tx);
                let _ = tx.send(SofaInstallEvent::Done(result));
            })
            .map_err(|e| format!("spawn SOFA installer: {e}"))?;
    }
    Ok(SofaInstaller {
        started: Instant::now(),
        step: 0,
        last_line: String::new(),
        child: slot,
        cancel,
        rx,
        done: None,
        completed: false,
    })
}

fn install_sofa_steps(
    gpu: bool,
    slot: &Arc<Mutex<Option<std::process::Child>>>,
    cancel: &Arc<AtomicBool>,
    tx: &Sender<SofaInstallEvent>,
) -> Result<(), String> {
    let data = crate::persist::data_dir();
    let venv = data.join("venv");
    let sofa_dir = data.join("SOFA");
    let work = data.join("sofa-install");
    std::fs::create_dir_all(&data).map_err(|e| format!("create {}: {e}", data.display()))?;
    std::fs::create_dir_all(&work).map_err(|e| format!("create {}: {e}", work.display()))?;

    let _ = tx.send(SofaInstallEvent::Step(0));
    let mut py = crate::separate::venv_python_at(&venv);
    if !py.is_file() {
        let python = crate::separate::system_python()?;
        let mut cmd = crate::separate::hidden(Command::new(&python));
        cmd.args(["-m", "venv", "--system-site-packages"]).arg(&venv);
        run_sofa_step(cmd, slot, cancel, tx)?;
        py = crate::separate::venv_python_at(&venv);
    }
    if !py.is_file() {
        return Err("venv 创建失败：找不到 python".into());
    }

    let _ = tx.send(SofaInstallEvent::Step(1));
    if !deps_ready(&py) {
        let mut cmd = crate::separate::hidden(Command::new(&py));
        cmd.args([
            "-m",
            "pip",
            "install",
            "--disable-pip-version-check",
            "click",
            "einops",
            "h5py",
            "librosa<0.10",
            "lightning>=2.0.0",
            "matplotlib",
            "numpy",
            "PyYAML",
            "tqdm",
            "textgrid",
            "chardet",
            "numba",
            "pandas",
            "pypinyin",
        ]);
        run_sofa_step(cmd, slot, cancel, tx)?;
    } else {
        let _ = tx.send(SofaInstallEvent::Line("SOFA packages already installed".into()));
    }

    let _ = tx.send(SofaInstallEvent::Step(2));
    let has_torch = python_code_ok(&py, "import torch");
    let has_cuda = has_torch && python_cuda_ok(&py);
    if !has_torch || (gpu && !has_cuda) {
        let mut cmd = crate::separate::hidden(Command::new(&py));
        cmd.args(["-m", "pip", "install", "--disable-pip-version-check"]);
        if gpu {
            cmd.args(["--index-url", "https://download.pytorch.org/whl/cu121"]);
        }
        cmd.args(["torch", "torchaudio"]);
        run_sofa_step(cmd, slot, cancel, tx)?;
    } else if has_cuda {
        let _ = tx.send(SofaInstallEvent::Line(
            "CUDA PyTorch already available; skip GPU download".into(),
        ));
    } else {
        let _ = tx.send(SofaInstallEvent::Line("PyTorch already installed".into()));
    }

    let script = data.join("fetch_sofa.py");
    std::fs::write(&script, SOFA_FETCH).map_err(|e| format!("write {}: {e}", script.display()))?;

    let _ = tx.send(SofaInstallEvent::Step(3));
    let mut cmd = crate::separate::hidden(Command::new(&py));
    cmd.arg(&script)
        .args(["--kind", "source", "--url", SOFA_SOURCE_URL, "--sofa-dir"])
        .arg(&sofa_dir)
        .arg("--work-dir")
        .arg(&work);
    run_sofa_step(cmd, slot, cancel, tx)?;

    let _ = tx.send(SofaInstallEvent::Step(4));
    let mut cmd = crate::separate::hidden(Command::new(&py));
    cmd.arg(&script)
        .args(["--kind", "model", "--url", SOFA_MODEL_URL, "--sofa-dir"])
        .arg(&sofa_dir)
        .arg("--work-dir")
        .arg(&work);
    run_sofa_step(cmd, slot, cancel, tx)?;

    let mut settings = AlignSettings::default();
    settings.discover();
    settings.ready()?;
    if !deps_ready(&settings.python()) {
        return Err("SOFA Python packages are still missing after install".into());
    }
    Ok(())
}

fn run_sofa_step(
    mut cmd: Command,
    slot: &Arc<Mutex<Option<std::process::Child>>>,
    cancel: &Arc<AtomicBool>,
    tx: &Sender<SofaInstallEvent>,
) -> Result<(), String> {
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法启动安装命令: {e}"))?;
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump_sofa_install(out, tx));
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump_sofa_install(err, tx));
    }
    *slot.lock().unwrap() = Some(child);

    let mut cancelled = false;
    loop {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
        }
        let status = {
            let mut guard = slot.lock().unwrap();
            let Some(child) = guard.as_mut() else {
                break;
            };
            child.try_wait().map_err(|e| format!("wait: {e}"))?
        };
        if let Some(status) = status {
            *slot.lock().unwrap() = None;
            if cancelled {
                return Err("已取消安装".into());
            }
            if !status.success() {
                return Err(format!("安装命令失败（{status}）"));
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    if cancelled {
        Err("已取消安装".into())
    } else {
        Ok(())
    }
}

fn pump_sofa_install<R: Read>(mut reader: R, tx: Sender<SofaInstallEvent>) {
    let mut buf = [0u8; 8192];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &byte in &buf[..n] {
                    if byte == b'\r' || byte == b'\n' {
                        let text = String::from_utf8_lossy(&pending).trim().to_string();
                        if !text.is_empty() {
                            let _ = tx.send(SofaInstallEvent::Line(text));
                        }
                        pending.clear();
                    } else {
                        pending.push(byte);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
File type = "ooTextFile"
Object class = "TextGrid"
xmin = 0
xmax = 2
tiers? <exists>
size = 2
item []:
    item [1]:
        class = "IntervalTier"
        name = "PY"
        xmin = 0
        xmax = 2
        intervals: size = 3
        intervals [1]:
            xmin = 0
            xmax = 0.4
            text = ""
        intervals [2]:
            xmin = 0.4
            xmax = 1.1
            text = "xiao3"
        intervals [3]:
            xmin = 1.1
            xmax = 2
            text = "cheng2"
    item [2]:
        class = "IntervalTier"
        name = "WD"
        xmin = 0
        xmax = 2
        intervals: size = 3
        intervals [1]:
            xmin = 0
            xmax = 0.4
            text = ""
        intervals [2]:
            xmin = 0.4
            xmax = 1.1
            text = "小"
        intervals [3]:
            xmin = 1.1
            xmax = 2
            text = "城"
"#;

    #[test]
    fn long_textgrid_reads_words_and_pinyin() {
        let align = parse_textgrid(SAMPLE).unwrap();
        assert_eq!(align.syllables.len(), 2);
        assert_eq!(align.syllables[0].text, "小");
        assert_eq!(align.syllables[0].pinyin, "xiao");
        assert_eq!(align.syllables[0].tone, Some(3));
        assert_eq!(align.syllables[1].text, "城");
        assert_eq!(align.syllables[1].tone, Some(2));
    }

    #[test]
    fn phones_only_textgrid_is_rejected() {
        let text = SAMPLE.replace("name = \"WD\"", "name = \"phones\"")
            .replace("text = \"小\"", "text = \"x\"")
            .replace("text = \"城\"", "text = \"ch\"")
            .replace("name = \"PY\"", "name = \"tone\"");
        let err = parse_textgrid(&text).unwrap_err();
        assert!(err.contains("words"));
    }

    #[test]
    fn xiaocheng_stem_cache_holds_the_textgrid() {
        let audio = Path::new(
            r"Z:\无损音乐\华语\邓丽君\邓丽君极品之选2(环球SACD天碟) dsf\01 - 小城故事.dff",
        );
        if !audio.is_file() {
            return;
        }
        let dir = crate::separate::cache_dir(audio);
        let found = find_align_source(audio, None, Some(&dir));
        assert!(
            found.as_ref().is_some_and(|path| path.is_file()),
            "expected TextGrid in {}",
            dir.display()
        );
    }

    #[test]
    fn xiaocheng_textgrid_reads_opening_line() {
        let path = Path::new(
            r"C:\Users\edwar\AppData\Roaming\HiFiPlayer\stems\01 - 小城故事-98489edc\vocals.TextGrid",
        );
        if !path.is_file() {
            return;
        }
        let text = read_text_file(path).unwrap();
        let align = parse_textgrid(&text).unwrap();
        assert!(align.syllables.len() >= 5);
        assert_eq!(align.syllables[0].text, "小");
        assert_eq!(align.syllables[0].pinyin, "xiao");
        assert_eq!(align.syllables[0].tone, Some(3));
        assert_eq!(align.syllables[1].text, "城");
        assert_eq!(align.syllables[4].text, "多");
        assert_eq!(align.syllables[0].line_idx, align.syllables[4].line_idx);
    }

    #[test]
    fn short_textgrid_reads_syllables() {
        let text = "File type = \"ooTextFile\"\nObject class = \"TextGrid\"\n\n0\n1\n<exists>\n1\n\"IntervalTier\"\n\"words\"\n0\n1\n1\n0.2\n0.8\n\"ni3\"\n";
        let align = parse_textgrid(text).unwrap();
        assert_eq!(align.syllables.len(), 1);
        assert_eq!(align.syllables[0].pinyin, "ni");
        assert_eq!(align.syllables[0].tone, Some(3));
    }
}
