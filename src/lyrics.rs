//! Local LRC sidecar + multi-source online lyrics
//! (LRCLIB / NetEase / QQ Music / Kugou / Kuwo / lyrics.ovh).
//!
//! Supports enhanced LRC word timestamps (`<mm:ss.xx>` / inline `[mm:ss.xx]`) —
//! they are parsed for karaoke highlight and never shown as raw tags in the UI.

use base64::Engine as _;
use serde::Deserialize;
use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::cue;
use crate::engine::dsd;
use crate::library::Track;

#[derive(Clone, Debug, Default)]
pub struct LyricWord {
    /// Start time in seconds for this word/syllable.
    pub time: f64,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct LyricLine {
    /// Start time in seconds (0 for unsynced plain lines).
    pub time: f64,
    /// Display text with all timestamp tags stripped.
    pub text: String,
    /// Optional word-level timings (enhanced LRC). Empty → line-level only.
    pub words: Vec<LyricWord>,
}

#[derive(Clone, Debug, Default)]
pub struct LyricsDoc {
    pub lines: Vec<LyricLine>,
    pub synced: bool,
    pub source: LyricsSource,
    /// Short label of which network provider succeeded (empty for local).
    pub provider: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LyricsSource {
    #[default]
    None,
    Local,
    Network,
}

#[derive(Clone, Debug)]
pub enum LyricsMsg {
    Ready {
        track_key: String,
        request_id: u64,
        doc: LyricsDoc,
    },
    Failed {
        track_key: String,
        request_id: u64,
        message: String,
    },
    /// Result of the background sidecar `.lrc` check. `None` means no local
    /// file: the caller may then fall through to the network providers.
    LocalChecked {
        track_key: String,
        request_id: u64,
        track_relative: bool,
        doc: Option<LyricsDoc>,
    },
}

/// Online lyric providers. The menu and the automatic lookup share this list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LyricsProvider {
    Lrclib,
    Netease,
    Qq,
    Kugou,
    Kuwo,
    LyricsOvh,
}

impl LyricsProvider {
    pub const ALL: [Self; 6] = [
        Self::Lrclib,
        Self::Netease,
        Self::Qq,
        Self::Kugou,
        Self::Kuwo,
        Self::LyricsOvh,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Lrclib => "lrclib",
            Self::Netease => "netease",
            Self::Qq => "qq",
            Self::Kugou => "kugou",
            Self::Kuwo => "kuwo",
            Self::LyricsOvh => "lyrics.ovh",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Lrclib => "lyrics_source_lrclib",
            Self::Netease => "lyrics_source_netease",
            Self::Qq => "lyrics_source_qq",
            Self::Kugou => "lyrics_source_kugou",
            Self::Kuwo => "lyrics_source_kuwo",
            Self::LyricsOvh => "lyrics_source_lyrics_ovh",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| provider.id() == id)
    }
}

/// The metadata used for one lyric lookup. A CUE track is a range inside a
/// larger audio file, so it must not inherit the image file's library row:
/// its displayed title, performer, album, and length are the search inputs.
#[derive(Clone, Debug, PartialEq)]
pub struct LyricsQuery {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Start of a CUE track inside its container (seconds).
    /// `None` for an ordinary file or an individual SACD ISO track.
    pub start_secs: Option<f64>,
    /// End of a CUE track inside its container. The last CUE track has none
    /// and uses the container's total duration.
    pub end_secs: Option<f64>,
    /// Basename used when an online result is saved as a local `.lrc`.
    /// Long containers use a numbered name per CUE track / SACD track.
    pub sidecar_stem: Option<String>,
}

impl LyricsQuery {
    pub fn from_track(track: &Track) -> Self {
        let mut sidecar_stem = None;
        if let Some((iso, area, number)) = dsd::parse_sacd_path(&track.path) {
            if let Some(stem) = iso.file_stem() {
                sidecar_stem = Some(format!(
                    "{}.SACD{}.{:02}",
                    stem.to_string_lossy(),
                    area as u32 + 1,
                    number
                ));
            }
        }
        Self {
            key: track_key(&track.path),
            title: track.title.trim().to_string(),
            artist: track.artist.trim().to_string(),
            album: track.album.trim().to_string(),
            start_secs: None,
            end_secs: None,
            sidecar_stem,
        }
    }

    /// Build a lookup from what the CUE playlist actually shows, falling back
    /// to the image's library row for fields the sheet leaves empty.
    pub fn from_cue(
        sheet: &cue::CueSheet,
        cue_track: &cue::CueTrack,
        fallback: Option<&Track>,
    ) -> Self {
        let pick = |primary: &str, backup: Option<&str>| {
            let primary = primary.trim();
            if !primary.is_empty() {
                primary.to_string()
            } else {
                backup.unwrap_or("").trim().to_string()
            }
        };
        let title = pick(&cue_track.title, fallback.map(|track| track.title.as_str()));
        let artist = pick(
            &cue_track.performer,
            Some(sheet.performer.as_str())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| fallback.map(|track| track.artist.as_str())),
        );
        let album = pick(&sheet.album, fallback.map(|track| track.album.as_str()));
        let sidecar_stem = cue_track
            .audio
            .file_stem()
            .map(|stem| format!("{}.{:02}", stem.to_string_lossy(), cue_track.number));
        Self {
            key: cue::lyrics_key(sheet, cue_track),
            title,
            artist,
            album,
            start_secs: Some(cue_track.start_secs),
            end_secs: cue_track.end_secs,
            sidecar_stem,
        }
    }

    /// Duration sent to the lyric providers. For CUE tracks this is the
    /// track range, not the duration of the whole image.
    pub fn duration(&self, file_duration_secs: f64) -> f64 {
        let file_duration = if file_duration_secs.is_finite() {
            file_duration_secs.max(0.0)
        } else {
            0.0
        };
        let Some(start) = self.start_secs else {
            return file_duration;
        };
        let end = self
            .end_secs
            .filter(|end| end.is_finite())
            .unwrap_or(file_duration);
        (end - start).max(0.0)
    }
}

/// Stable key for matching async results to the current track.
pub fn track_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn local_stems(audio_path: &Path, sidecar_stem: Option<&str>) -> Vec<String> {
    let mut stems = Vec::new();
    if let Some(stem) = sidecar_stem.map(str::trim).filter(|stem| !stem.is_empty()) {
        stems.push(stem.to_string());
    }
    if let Some(stem) = audio_path.file_stem() {
        let stem = stem.to_string_lossy();
        if !stem.trim().is_empty() && !stems.iter().any(|existing| existing == stem.as_ref()) {
            stems.push(stem.into_owned());
        }
    }
    stems
}

fn find_local_lrc_info(
    audio_path: &Path,
    sidecar_stem: Option<&str>,
) -> Option<(PathBuf, bool)> {
    let parent = audio_path.parent()?;
    for stem in local_stems(audio_path, sidecar_stem) {
        let preferred = sidecar_stem
            .map(str::trim)
            .is_some_and(|preferred| !preferred.is_empty() && preferred == stem);
        for ext in ["lrc", "LRC", "txt", "TXT"] {
            let p = parent.join(format!("{stem}.{ext}"));
            if p.is_file() {
                return Some((p, preferred));
            }
        }
    }
    None
}

pub fn find_local_lrc(audio_path: &Path, sidecar_stem: Option<&str>) -> Option<PathBuf> {
    find_local_lrc_info(audio_path, sidecar_stem).map(|(path, _)| path)
}

pub fn local_lrc_path(audio_path: &Path, sidecar_stem: Option<&str>) -> Option<PathBuf> {
    let parent = audio_path.parent()?;
    let stem = local_stems(audio_path, sidecar_stem).into_iter().next()?;
    Some(parent.join(format!("{stem}.lrc")))
}

pub fn parse_lrc(text: &str) -> LyricsDoc {
    let mut lines = Vec::new();
    let mut synced = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // Leading line tags: [mm:ss.xx]text  or [00:01.00][00:02.00]text.
        // Provider LRCs often start with ID tags ([ti:], [ar:], [offset:]);
        // those are metadata, not unsynced lyric lines.
        let mut body = line;
        if line.starts_with('[') {
            let mut rest = line;
            let mut times = Vec::new();
            let mut metadata = false;
            while rest.starts_with('[') {
                if let Some(end) = rest.find(']') {
                    let tag = &rest[1..end];
                    rest = &rest[end + 1..];
                    if let Some(t) = parse_lrc_time(tag) {
                        times.push(t);
                    } else {
                        metadata = true;
                    }
                } else {
                    break;
                }
            }
            if !times.is_empty() {
                synced = true;
                let base_t = times[0];
                let (clean, words) = split_enhanced_words(rest, base_t);
                if clean.is_empty() && words.is_empty() {
                    continue;
                }
                for t in times {
                    let mut w = words.clone();
                    // Shift word times when the same body is duplicated for multiple line tags.
                    if !w.is_empty() && (t - base_t).abs() > 0.001 {
                        let delta = t - base_t;
                        for word in &mut w {
                            word.time += delta;
                        }
                    }
                    lines.push(LyricLine {
                        time: t,
                        text: clean.clone(),
                        words: w,
                    });
                }
                continue;
            }
            if metadata {
                let text = rest.trim();
                if text.is_empty() {
                    continue;
                }
                body = text;
            }
        }
        // Plain / body-only enhanced line (no leading [time])
        let (clean, words) = split_enhanced_words(body, 0.0);
        if clean.is_empty() && words.is_empty() {
            continue;
        }
        if !words.is_empty() {
            synced = true;
            lines.push(LyricLine {
                time: words[0].time,
                text: clean,
                words,
            });
        } else {
            lines.push(LyricLine {
                time: 0.0,
                text: clean,
                words: Vec::new(),
            });
        }
    }
    if synced {
        lines.sort_by(|a, b| {
            a.time
                .partial_cmp(&b.time)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    LyricsDoc {
        lines,
        synced,
        source: LyricsSource::None,
        provider: String::new(),
    }
}

fn is_latin_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '\'' | '\u{2019}' | '-')
}

/// True when two adjacent lyric pieces should be separated by a space
/// (Latin words). CJK characters stay glued with no inserted space.
fn needs_space_between(left: &str, right: &str) -> bool {
    let Some(lc) = left.chars().rev().find(|c| !c.is_whitespace()) else {
        return false;
    };
    let Some(rc) = right.chars().find(|c| !c.is_whitespace()) else {
        return false;
    };
    is_latin_word_char(lc) && is_latin_word_char(rc)
}

/// Split enhanced LRC body into clean text + word timings.
/// Recognizes `<mm:ss.xx>word` and inline `[mm:ss.xx]word`.
fn split_enhanced_words(body: &str, fallback_line_time: f64) -> (String, Vec<LyricWord>) {
    let body = body.trim();
    if body.is_empty() {
        return (String::new(), Vec::new());
    }

    // Fast path: no angle/bracket time tags left in body.
    if !body.contains('<') && !body.chars().any(|c| c == '[') {
        return (strip_residual_tags(body), Vec::new());
    }

    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut words: Vec<LyricWord> = Vec::new();
    let mut clean = String::new();
    let mut current_time = fallback_line_time;
    let mut has_word_times = false;

    while i < bytes.len() {
        let c = bytes[i];
        if c == b'<' || c == b'[' {
            let close = if c == b'<' { b'>' } else { b']' };
            if let Some(rel) = body[i + 1..].find(close as char) {
                let tag = &body[i + 1..i + 1 + rel];
                let next = i + 2 + rel;
                if let Some(t) = parse_lrc_time(tag) {
                    current_time = t;
                    has_word_times = true;
                    i = next;
                    continue;
                }
            }
        }
        // Collect until next time tag.
        let start = i;
        i += 1;
        while i < bytes.len() {
            let c2 = bytes[i];
            if c2 == b'<' || c2 == b'[' {
                // Peek if it's a time tag; otherwise treat as text.
                let close = if c2 == b'<' { b'>' } else { b']' };
                if let Some(rel) = body[i + 1..].find(close as char) {
                    let tag = &body[i + 1..i + 1 + rel];
                    if parse_lrc_time(tag).is_some() {
                        break;
                    }
                }
            }
            i += 1;
        }
        // Trim tag-adjacent whitespace from the token; re-insert a single
        // space between Latin words so "Hello""World" → "Hello World".
        let piece = body[start..i].trim();
        if !piece.is_empty() {
            if needs_space_between(&clean, piece) {
                clean.push(' ');
                if let Some(prev) = words.last_mut() {
                    if !prev.text.ends_with(|c: char| c.is_whitespace()) {
                        prev.text.push(' ');
                    }
                }
            }
            clean.push_str(piece);
            words.push(LyricWord {
                time: current_time,
                text: piece.to_string(),
            });
        }
    }

    let clean = strip_residual_tags(clean.trim());
    if !has_word_times {
        return (clean, Vec::new());
    }
    // Drop empty word tokens.
    words.retain(|w| !w.text.trim().is_empty());
    (clean, words)
}

fn strip_residual_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'<' || c == b'[' {
            let close = if c == b'<' { b'>' } else { b']' };
            if let Some(rel) = s[i + 1..].find(close as char) {
                let tag = &s[i + 1..i + 1 + rel];
                if parse_lrc_time(tag).is_some() {
                    i += 2 + rel;
                    continue;
                }
            }
        }
        out.push(s[i..].chars().next().unwrap());
        i += s[i..].chars().next().unwrap().len_utf8();
    }
    out
}

fn parse_lrc_time(tag: &str) -> Option<f64> {
    // mm:ss.xx / mm:ss.xxx / mm:ss
    let tag = tag.trim();
    if tag.is_empty() || tag.contains(char::is_alphabetic) {
        return None;
    }
    let (mm, ss) = tag.split_once(':')?;
    // Reject [ar:xx] style already handled by alphabetic check; also mm:ss:xx (centisec)
    if let Some((sec, frac)) = ss.split_once(':') {
        let minutes: f64 = mm.parse().ok()?;
        let seconds: f64 = sec.parse().ok()?;
        let centi: f64 = frac.parse().ok()?;
        return Some(minutes * 60.0 + seconds + centi / 100.0);
    }
    let minutes: f64 = mm.parse().ok()?;
    let seconds: f64 = ss.parse().ok()?;
    Some(minutes * 60.0 + seconds)
}

pub fn load_local_info(
    audio_path: &Path,
    sidecar_stem: Option<&str>,
) -> Option<(LyricsDoc, bool)> {
    let (path, track_relative) = find_local_lrc_info(audio_path, sidecar_stem)?;
    let text = fs::read_to_string(&path).ok()?;
    let mut doc = parse_lrc(&text);
    if doc.lines.is_empty() {
        return None;
    }
    doc.source = LyricsSource::Local;
    doc.provider = "local".into();
    Some((doc, track_relative))
}

pub fn load_local(audio_path: &Path, sidecar_stem: Option<&str>) -> Option<LyricsDoc> {
    load_local_info(audio_path, sidecar_stem).map(|(doc, _)| doc)
}

fn lrc_timestamp(time: f64) -> String {
    let centis = (time.max(0.0) * 100.0).round() as u64;
    let minutes = centis / 6000;
    let seconds = (centis % 6000) / 100;
    let fraction = centis % 100;
    format!("[{minutes:02}:{seconds:02}.{fraction:02}]")
}

pub fn render_lrc(doc: &LyricsDoc) -> String {
    let mut out = String::new();
    if doc.synced {
        for line in &doc.lines {
            if line.text.trim().is_empty() {
                continue;
            }
            out.push_str(&lrc_timestamp(line.time));
            out.push_str(&line.text);
            out.push('\n');
        }
    } else {
        for line in &doc.lines {
            if line.text.trim().is_empty() {
                continue;
            }
            out.push_str(&line.text);
            out.push('\n');
        }
    }
    out
}

/// Persist a successfully fetched online lyric next to the audio file.
pub fn save_local(
    doc: &LyricsDoc,
    audio_path: &Path,
    sidecar_stem: Option<&str>,
) -> Result<PathBuf, String> {
    if doc.lines.is_empty() {
        return Err("empty lyrics".into());
    }
    let path = local_lrc_path(audio_path, sidecar_stem).ok_or_else(|| "no sidecar path".to_string())?;
    fs::write(&path, render_lrc(doc).as_bytes()).map_err(|e| format!("write: {e}"))?;
    Ok(path)
}

/// Fetch lyrics on a background thread. `provider = None` races every online
/// source; `Some(provider)` searches only the chosen source.
pub fn fetch_async(
    track_key: String,
    request_id: u64,
    title: String,
    artist: String,
    album: String,
    duration_secs: f64,
    provider: Option<LyricsProvider>,
    tx: mpsc::Sender<LyricsMsg>,
) {
    thread::Builder::new()
        .name("lyrics-fetch".into())
        .spawn(move || {
            let result = match provider {
                Some(provider) => {
                    fetch_provider(provider, &title, &artist, &album, duration_secs)
                }
                None => fetch_auto(&title, &artist, &album, duration_secs),
            };
            match result {
                Ok(mut doc) => {
                    doc.source = LyricsSource::Network;
                    let _ = tx.send(LyricsMsg::Ready {
                        track_key,
                        request_id,
                        doc,
                    });
                }
                Err(message) => {
                    let _ = tx.send(LyricsMsg::Failed {
                        track_key,
                        request_id,
                        message,
                    });
                }
            }
        })
        .ok();
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout_read(Duration::from_secs(8))
        .user_agent(concat!(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 ",
            "(KHTML, like Gecko) Chrome/124.0 Safari/537.36 HiFiPlayer/",
            env!("CARGO_PKG_VERSION")
        ))
        .build()
}

fn fetch_provider(
    provider: LyricsProvider,
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
) -> Result<LyricsDoc, String> {
    if title.trim().is_empty() {
        return Err("empty title".into());
    }
    match provider {
        LyricsProvider::Lrclib => {
            fetch_lrclib_source(title.trim(), artist.trim(), album.trim(), duration_secs)
        }
        LyricsProvider::Netease => {
            fetch_netease_source(title.trim(), artist.trim(), album.trim(), duration_secs)
        }
        LyricsProvider::Qq => {
            fetch_qq_source(title.trim(), artist.trim(), album.trim(), duration_secs)
        }
        LyricsProvider::Kugou => {
            fetch_kugou_source(title.trim(), artist.trim(), album.trim(), duration_secs)
        }
        LyricsProvider::Kuwo => {
            fetch_kuwo_source(title.trim(), artist.trim(), album.trim(), duration_secs)
        }
        LyricsProvider::LyricsOvh => fetch_lyrics_ovh_source(title.trim(), artist.trim()),
    }
}

/// Race every online provider. A synced result wins; an unsynced one waits
/// briefly for another source to deliver timestamps before it is used.
fn fetch_auto(
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
) -> Result<LyricsDoc, String> {
    if title.trim().is_empty() {
        return Err("empty title".into());
    }
    let (tx, rx) = mpsc::channel::<(LyricsProvider, Result<LyricsDoc, String>)>();
    for provider in LyricsProvider::ALL {
        let tx = tx.clone();
        let title = title.to_string();
        let artist = artist.to_string();
        let album = album.to_string();
        let _ = thread::Builder::new()
            .name(format!("lyrics-{}", provider.id()))
            .spawn(move || {
                let result = fetch_provider(provider, &title, &artist, &album, duration_secs);
                let _ = tx.send((provider, result));
            });
    }
    drop(tx);

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut errors = Vec::new();
    let mut unsynced: Option<LyricsDoc> = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if unsynced.is_none() {
                errors.push("timeout".into());
            }
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok((_, Ok(doc))) => {
                if doc.synced {
                    return Ok(doc);
                }
                if unsynced.is_none() {
                    unsynced = Some(doc);
                }
            }
            Ok((provider, Err(error))) => {
                errors.push(format!("{}: {error}", provider.id()));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if unsynced.is_none() {
                    errors.push("timeout".into());
                }
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Some(doc) = unsynced {
        return Ok(doc);
    }
    Err(if errors.is_empty() {
        "no lyrics online".into()
    } else {
        format!("all sources failed ({})", errors.join(" | "))
    })
}

fn query_variants(title: &str, artist: &str) -> Vec<(String, String)> {
    let title = title.trim();
    let artist = artist.trim();
    let clean = clean_track_title(title);
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |title: &str, artist: &str| {
        let title = title.trim();
        let artist = artist.trim();
        if title.is_empty() {
            return;
        }
        if out.iter().any(|(t, a)| t == title && a == artist) {
            return;
        }
        out.push((title.to_string(), artist.to_string()));
    };
    push(title, artist);
    if clean != title {
        push(&clean, artist);
    }
    if !artist.is_empty() {
        push(&clean, "");
    }
    out
}

fn fold_text(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn title_match_score(wanted: &str, candidate: &str) -> i32 {
    let wanted = fold_text(&clean_track_title(wanted));
    let candidate = fold_text(&clean_track_title(candidate));
    if wanted.is_empty() || candidate.is_empty() {
        return 0;
    }
    if wanted == candidate {
        8
    } else if candidate.contains(&wanted) || wanted.contains(&candidate) {
        5
    } else {
        0
    }
}

fn artist_matches(wanted: &str, candidate: &str) -> bool {
    let wanted = fold_text(wanted);
    let candidate = fold_text(candidate);
    if wanted.is_empty() {
        return true;
    }
    if candidate.is_empty() {
        return false;
    }
    wanted.contains(&candidate) || candidate.contains(&wanted)
}

fn generic_artist(artist: &str) -> bool {
    matches!(
        fold_text(artist).as_str(),
        "variousartists"
            | "various"
            | "va"
            | "群星"
            | "合辑"
            | "unknown"
            | "unknownartist"
            | "未知"
            | "未知艺人"
            | "未知艺术家"
    )
}

fn version_penalty(wanted: &str, candidate: &str) -> i32 {
    let wanted = wanted.to_lowercase();
    let candidate = candidate.to_lowercase();
    let contains_marker = |text: &str, marker: &str| -> bool {
        if marker.is_ascii() {
            text.match_indices(marker).any(|(index, _)| {
                let before_ok = text[..index]
                    .chars()
                    .next_back()
                    .map_or(true, |c| !c.is_ascii_alphanumeric());
                let after = &text[index + marker.len()..];
                let after_ok = after
                    .chars()
                    .next()
                    .map_or(true, |c| !c.is_ascii_alphanumeric());
                before_ok && after_ok
            })
        } else {
            text.contains(marker)
        }
    };
    let markers = [
        "伴奏", "ktv", "live", "现场", "演唱会", "翻唱", "cover", "remix", "dj", "纯音乐",
        "钢琴", "吉他", "弹唱", "片段", "demo", "karaoke", "instrumental", "acoustic",
    ];
    markers
        .iter()
        .filter(|marker| {
            contains_marker(&candidate, **marker) && !contains_marker(&wanted, **marker)
        })
        .count() as i32
}

/// Candidate ranking shared by all search providers. A title match is required;
/// when the file has an artist, a different non-empty artist is rejected.
fn score_candidate(
    wanted_title: &str,
    wanted_artist: &str,
    wanted_album: &str,
    wanted_duration: f64,
    candidate_title: &str,
    candidate_artist: &str,
    candidate_album: &str,
    candidate_duration: f64,
    synced: bool,
) -> Option<i32> {
    let title_score = title_match_score(wanted_title, candidate_title);
    if title_score == 0 {
        return None;
    }
    let require_artist =
        !wanted_artist.trim().is_empty() && !generic_artist(wanted_artist);
    if require_artist && !candidate_artist.trim().is_empty() {
        if !artist_matches(wanted_artist, candidate_artist) {
            return None;
        }
    }
    let mut score = title_score;
    if artist_matches(wanted_artist, candidate_artist) {
        score += 4;
    }
    if synced {
        score += 2;
    }
    let wanted_album = fold_text(wanted_album);
    let candidate_album = fold_text(candidate_album);
    if !wanted_album.is_empty()
        && !candidate_album.is_empty()
        && (wanted_album.contains(&candidate_album) || candidate_album.contains(&wanted_album))
    {
        score += 1;
    }
    if wanted_duration >= 1.0 && candidate_duration >= 1.0 {
        let diff = (wanted_duration - candidate_duration).abs();
        if diff <= 3.0 {
            score += 2;
        } else if diff <= 10.0 {
            score += 1;
        } else if diff > 45.0 {
            score -= 2;
        }
    }
    score -= 3 * version_penalty(wanted_title, candidate_title);
    Some(score)
}

fn html_unescape(text: &str) -> String {
    let text = text
        .replace("\\u0026", "&")
        .replace("\\u0027", "'")
        .replace("\\u0022", "\"");
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(end) = after.find(';').filter(|end| *end <= 10) {
            let entity = &after[..end];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn clean_track_title(title: &str) -> String {
    let mut t = title.trim().to_string();
    // Strip common clutter: (feat. …) / 【…】 / official video markers
    for (a, b) in [('(', ')'), ('（', '）'), ('[', ']'), ('【', '】')] {
        if let Some(i) = t.find(a) {
            if let Some(j) = t[i..].find(b) {
                let inner = &t[i + a.len_utf8()..i + j];
                let low = inner.to_ascii_lowercase();
                if low.contains("feat")
                    || low.contains("ft.")
                    || low.contains("official")
                    || low.contains("audio")
                    || low.contains("lyric")
                    || inner.contains("版")
                {
                    t = format!("{}{}", &t[..i], &t[i + j + b.len_utf8()..])
                        .trim()
                        .to_string();
                }
            }
        }
    }
    t.trim().to_string()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibHit {
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
    instrumental: Option<bool>,
}

fn doc_from_lrclib_hit(hit: LrclibHit, provider: &str) -> Result<LyricsDoc, String> {
    if hit.instrumental == Some(true) {
        return Ok(LyricsDoc {
            lines: vec![LyricLine {
                time: 0.0,
                text: "♪ instrumental".into(),
                words: Vec::new(),
            }],
            synced: false,
            source: LyricsSource::Network,
            provider: provider.into(),
        });
    }
    if let Some(synced) = hit.synced_lyrics.filter(|s| !s.trim().is_empty()) {
        let mut doc = parse_lrc(&synced);
        if !doc.lines.is_empty() {
            doc.provider = provider.into();
            return Ok(doc);
        }
    }
    if let Some(plain) = hit.plain_lyrics.filter(|s| !s.trim().is_empty()) {
        let mut doc = parse_lrc(&plain);
        if doc.lines.is_empty() {
            doc.lines = plain
                .lines()
                .map(|l| LyricLine {
                    time: 0.0,
                    text: strip_residual_tags(l.trim()),
                    words: Vec::new(),
                })
                .filter(|l| !l.text.is_empty())
                .collect();
        }
        if !doc.lines.is_empty() {
            doc.provider = provider.into();
            return Ok(doc);
        }
    }
    Err("empty lyrics".into())
}

fn fetch_lrclib_get(
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
) -> Result<LyricsDoc, String> {
    let artist = if artist.is_empty() { "Unknown" } else { artist };
    let mut url = format!(
        "https://lrclib.net/api/get?track_name={}&artist_name={}",
        urlencoding::encode(title),
        urlencoding::encode(artist),
    );
    if !album.is_empty() {
        url.push_str(&format!("&album_name={}", urlencoding::encode(album)));
    }
    if duration_secs.is_finite() && duration_secs >= 1.0 && duration_secs <= 3600.0 {
        url.push_str(&format!("&duration={}", duration_secs.round() as i64));
    }
    let agent = http_agent();
    let resp = agent.get(&url).call().map_err(|e| match e {
        ureq::Error::Status(404, _) => "404".to_string(),
        other => format!("{other}"),
    })?;
    let hit: LrclibHit = resp.into_json().map_err(|e| format!("json: {e}"))?;
    doc_from_lrclib_hit(hit, "lrclib")
}

fn fetch_lrclib_source(
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
) -> Result<LyricsDoc, String> {
    let clean = clean_track_title(title);
    let duration = if duration_secs.is_finite() {
        duration_secs.max(0.0)
    } else {
        0.0
    };
    let mut errors = Vec::new();
    let mut attempts: Vec<(String, String, String, f64)> = Vec::new();
    let mut add = |title: &str, artist: &str, album: &str, duration: f64| {
        if title.trim().is_empty() {
            return;
        }
        if attempts.iter().any(|(t, a, al, d)| {
            t == title && a == artist && al == album && (d - duration).abs() < 0.01
        }) {
            return;
        }
        attempts.push((title.into(), artist.into(), album.into(), duration));
    };
    add(title, artist, album, duration);
    if duration >= 1.0 {
        add(title, artist, album, 0.0);
    }
    if !album.is_empty() {
        add(title, artist, "", duration);
        add(title, artist, "", 0.0);
    }
    if clean != title {
        add(&clean, artist, album, 0.0);
        if !album.is_empty() {
            add(&clean, artist, "", 0.0);
        }
    }
    for (t, a, al, d) in attempts {
        match fetch_lrclib_get(&t, &a, &al, d) {
            Ok(doc) => return Ok(doc),
            Err(error) => errors.push(error),
        }
    }
    for (query_title, query_artist) in query_variants(title, artist) {
        match fetch_lrclib_search(
            &query_title,
            &query_artist,
            title,
            artist,
            album,
            duration,
        ) {
            Ok(doc) => return Ok(doc),
            Err(error) => errors.push(error),
        }
    }
    Err(if errors.is_empty() {
        "no lyrics".into()
    } else {
        errors.join("; ")
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibSearchHit {
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
    instrumental: Option<bool>,
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    album_name: String,
    #[serde(default)]
    duration: f64,
}

fn fetch_lrclib_search(
    query_title: &str,
    query_artist: &str,
    wanted_title: &str,
    wanted_artist: &str,
    wanted_album: &str,
    wanted_duration: f64,
) -> Result<LyricsDoc, String> {
    let q = if query_artist.is_empty() {
        query_title.to_string()
    } else {
        format!("{query_artist} {query_title}")
    };
    let url = format!(
        "https://lrclib.net/api/search?q={}",
        urlencoding::encode(&q)
    );
    let agent = http_agent();
    let resp = agent
        .get(&url)
        .call()
        .map_err(|e| format!("{e}"))?;
    let hits: Vec<LrclibSearchHit> = resp.into_json().map_err(|e| format!("json: {e}"))?;
    if hits.is_empty() {
        return Err("no hits".into());
    }
    let mut scored: Vec<(i32, LrclibSearchHit)> = Vec::new();
    for h in hits {
        let synced = h.synced_lyrics.as_ref().map(|s| !s.trim().is_empty()) == Some(true);
        if let Some(score) = score_candidate(
            wanted_title,
            wanted_artist,
            wanted_album,
            wanted_duration,
            &h.track_name,
            &h.artist_name,
            &h.album_name,
            h.duration,
            synced,
        ) {
            scored.push((score, h));
        }
    }
    if scored.is_empty() {
        return Err("no matching hits".into());
    }
    scored.sort_by_key(|(score, _)| Reverse(*score));
    let mut errors = Vec::new();
    for (_, hit) in scored.into_iter().take(3) {
        match doc_from_lrclib_hit(
            LrclibHit {
                plain_lyrics: hit.plain_lyrics,
                synced_lyrics: hit.synced_lyrics,
                instrumental: hit.instrumental,
            },
            "lrclib",
        ) {
            Ok(doc) => return Ok(doc),
            Err(error) => errors.push(error),
        }
    }
    Err(if errors.is_empty() {
        "no lyrics".into()
    } else {
        errors.join("; ")
    })
}

#[derive(Deserialize)]
struct NeteaseSearchResp {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    msg: Option<String>,
    result: Option<NeteaseSearchResult>,
}

#[derive(Deserialize)]
struct NeteaseSearchResult {
    songs: Option<Vec<NeteaseSong>>,
}

#[derive(Deserialize)]
struct NeteaseSong {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "ar", alias = "artists")]
    artists: Vec<NeteaseName>,
    #[serde(default, rename = "al", alias = "album")]
    album: Option<NeteaseName>,
    #[serde(default, rename = "dt", alias = "duration")]
    duration_ms: Option<u64>,
}

#[derive(Deserialize)]
struct NeteaseName {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct NeteaseLyricResp {
    lrc: Option<NeteaseLrc>,
}

#[derive(Deserialize)]
struct NeteaseLrc {
    lyric: Option<String>,
}

fn fetch_netease_source(
    title: &str,
    artist: &str,
    album: &str,
    duration: f64,
) -> Result<LyricsDoc, String> {
    let mut errors = Vec::new();
    for (query_title, query_artist) in query_variants(title, artist) {
        let songs = match netease_search(&query_title, &query_artist) {
            Ok(songs) => songs,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let mut scored: Vec<(i32, NeteaseSong)> = Vec::new();
        for song in songs {
            let song_artist = song
                .artists
                .iter()
                .map(|artist| artist.name.as_str())
                .collect::<Vec<_>>()
                .join(" / ");
            let song_album = song.album.as_ref().map(|a| a.name.as_str()).unwrap_or("");
            let song_duration = song.duration_ms.unwrap_or(0) as f64 / 1000.0;
            let candidate_title = html_unescape(&song.name);
            if let Some(score) = score_candidate(
                title,
                artist,
                album,
                duration,
                &candidate_title,
                &song_artist,
                song_album,
                song_duration,
                false,
            ) {
                scored.push((score, song));
            }
        }
        scored.sort_by_key(|(score, _)| Reverse(*score));
        for (_, song) in scored.into_iter().take(3) {
            match fetch_netease_lyric(song.id) {
                Ok(doc) => return Ok(doc),
                Err(error) => errors.push(error),
            }
        }
    }
    Err(if errors.is_empty() {
        "no NetEase hits".into()
    } else {
        errors.join("; ")
    })
}

fn netease_search(title: &str, artist: &str) -> Result<Vec<NeteaseSong>, String> {
    let q = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{artist} {title}")
    };
    let url = format!(
        "https://music.163.com/api/cloudsearch/pc?s={}&type=1&limit=10&offset=0",
        urlencoding::encode(&q)
    );
    let resp = http_agent()
        .get(&url)
        .set("Referer", "https://music.163.com/")
        .call()
        .map_err(|e| format!("search: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("search body: {e}"))?;
    let parsed: NeteaseSearchResp =
        serde_json::from_str(&body).map_err(|e| format!("search json: {e}"))?;
    let error = if parsed.code != 0 && parsed.code != 200 {
        parsed
            .msg
            .clone()
            .unwrap_or_else(|| format!("code {}", parsed.code))
    } else {
        "no songs".to_string()
    };
    let songs = parsed
        .result
        .and_then(|result| result.songs)
        .ok_or(error)?;
    if songs.is_empty() {
        return Err("no songs".into());
    }
    Ok(songs)
}

fn fetch_netease_lyric(song_id: u64) -> Result<LyricsDoc, String> {
    let url = format!("https://music.163.com/api/song/lyric?id={song_id}&lv=1&kv=1&tv=-1");
    let resp = http_agent()
        .get(&url)
        .set("Referer", "https://music.163.com/")
        .call()
        .map_err(|e| format!("lyric: {e}"))?;
    let body: NeteaseLyricResp = resp.into_json().map_err(|e| format!("lyric json: {e}"))?;
    let raw = body
        .lrc
        .and_then(|l| l.lyric)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "empty lrc".to_string())?;
    let mut doc = parse_lrc(&html_unescape(&raw));
    if doc.lines.is_empty() {
        return Err("parse empty".into());
    }
    doc.provider = LyricsProvider::Netease.id().into();
    Ok(doc)
}

#[derive(Deserialize)]
struct QqSearchResp {
    data: Option<QqSearchData>,
}

#[derive(Deserialize)]
struct QqSearchData {
    song: Option<QqSongList>,
}

#[derive(Deserialize)]
struct QqSongList {
    #[serde(default)]
    list: Vec<QqSong>,
}

#[derive(Deserialize)]
struct QqSong {
    #[serde(default)]
    songmid: String,
    #[serde(default)]
    songname: String,
    #[serde(default)]
    singer: Vec<QqName>,
    #[serde(default)]
    albumname: String,
    #[serde(default)]
    interval: f64,
}

#[derive(Deserialize)]
struct QqName {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct QqLyricResp {
    lyric: Option<String>,
}

fn fetch_qq_source(
    title: &str,
    artist: &str,
    album: &str,
    duration: f64,
) -> Result<LyricsDoc, String> {
    let mut errors = Vec::new();
    for (query_title, query_artist) in query_variants(title, artist) {
        let songs = match qq_search(&query_title, &query_artist) {
            Ok(songs) => songs,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let mut scored: Vec<(i32, QqSong)> = Vec::new();
        for song in songs {
            let song_artist = song
                .singer
                .iter()
                .map(|singer| singer.name.as_str())
                .collect::<Vec<_>>()
                .join(" / ");
            let candidate_title = html_unescape(&song.songname);
            if let Some(score) = score_candidate(
                title,
                artist,
                album,
                duration,
                &candidate_title,
                &song_artist,
                &song.albumname,
                song.interval,
                false,
            ) {
                scored.push((score, song));
            }
        }
        scored.sort_by_key(|(score, _)| Reverse(*score));
        for (_, song) in scored.into_iter().take(3) {
            match fetch_qq_lyric(&song.songmid) {
                Ok(doc) => return Ok(doc),
                Err(error) => errors.push(error),
            }
        }
    }
    Err(if errors.is_empty() {
        "no QQ Music hits".into()
    } else {
        errors.join("; ")
    })
}

fn qq_search(title: &str, artist: &str) -> Result<Vec<QqSong>, String> {
    let q = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{artist} {title}")
    };
    let url = format!(
        "https://c.y.qq.com/soso/fcgi-bin/client_search_cp?w={}&format=json&p=1&n=10&cr=1",
        urlencoding::encode(&q)
    );
    let resp = http_agent()
        .get(&url)
        .set("Referer", "https://y.qq.com/")
        .call()
        .map_err(|e| format!("search: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("search body: {e}"))?;
    let parsed: QqSearchResp =
        serde_json::from_str(&body).map_err(|e| format!("search json: {e}"))?;
    let songs = parsed
        .data
        .and_then(|data| data.song)
        .map(|song| song.list)
        .filter(|songs| !songs.is_empty())
        .ok_or_else(|| "no songs".to_string())?;
    Ok(songs)
}

fn fetch_qq_lyric(songmid: &str) -> Result<LyricsDoc, String> {
    let url = format!(
        "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&g_tk=5381&format=json&inCharset=utf8&outCharset=utf-8&nobase64=1",
        urlencoding::encode(songmid)
    );
    let resp = http_agent()
        .get(&url)
        .set("Referer", "https://y.qq.com/portal/player.html")
        .call()
        .map_err(|e| format!("lyric: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("lyric body: {e}"))?;
    let parsed: QqLyricResp =
        serde_json::from_str(&body).map_err(|e| format!("lyric json: {e}"))?;
    let raw = parsed
        .lyric
        .filter(|lyric| !lyric.trim().is_empty())
        .ok_or_else(|| "empty lyric".to_string())?;
    let mut doc = parse_lrc(&html_unescape(&raw));
    if doc.lines.is_empty() {
        return Err("parse empty".into());
    }
    doc.provider = LyricsProvider::Qq.id().into();
    Ok(doc)
}

#[derive(Deserialize)]
struct KugouSearchResp {
    data: Option<KugouSearchData>,
}

#[derive(Deserialize)]
struct KugouSearchData {
    #[serde(default)]
    lists: Vec<KugouSong>,
}

#[derive(Deserialize)]
struct KugouSong {
    #[serde(default, rename = "FileHash")]
    file_hash: String,
    #[serde(default, rename = "HQFileHash")]
    hq_file_hash: String,
    #[serde(default, rename = "SongName")]
    song_name: String,
    #[serde(default, rename = "SingerName")]
    singer_name: String,
    #[serde(default, rename = "AlbumName")]
    album_name: String,
    #[serde(default, rename = "Duration")]
    duration: f64,
}

#[derive(Deserialize)]
struct KugouLyricSearchResp {
    #[serde(default)]
    candidates: Vec<KugouCandidate>,
}

#[derive(Deserialize)]
struct KugouCandidate {
    #[serde(default)]
    id: String,
    #[serde(default)]
    accesskey: String,
    #[serde(default)]
    song: String,
    #[serde(default)]
    singer: String,
    #[serde(default)]
    duration: f64,
}

#[derive(Deserialize)]
struct KugouDownloadResp {
    content: Option<String>,
    #[serde(default)]
    contenttype: Option<i64>,
}

fn fetch_kugou_source(
    title: &str,
    artist: &str,
    album: &str,
    duration: f64,
) -> Result<LyricsDoc, String> {
    let mut errors = Vec::new();
    for (query_title, query_artist) in query_variants(title, artist) {
        let songs = match kugou_search(&query_title, &query_artist) {
            Ok(songs) => songs,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let mut scored: Vec<(i32, KugouSong)> = Vec::new();
        for song in songs {
            let song_artist = html_unescape(&song.singer_name);
            let candidate_title = html_unescape(&song.song_name);
            if let Some(score) = score_candidate(
                title,
                artist,
                album,
                duration,
                &candidate_title,
                &song_artist,
                &song.album_name,
                song.duration,
                false,
            ) {
                scored.push((score, song));
            }
        }
        scored.sort_by_key(|(score, _)| Reverse(*score));
        for (_, song) in scored.into_iter().take(3) {
            let mut hash = song.file_hash.trim();
            if hash.is_empty() {
                hash = song.hq_file_hash.trim();
            }
            let keyword = if query_artist.is_empty() {
                query_title.clone()
            } else {
                format!("{query_artist} - {query_title}")
            };
            let duration_ms = (song.duration * 1000.0).round() as i64;
            let mut candidates = match kugou_lyric_candidates(&keyword, duration_ms, hash) {
                Ok(candidates) => candidates,
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            };
            if candidates.is_empty() && !hash.is_empty() {
                if let Ok(fallback) = kugou_lyric_candidates(&keyword, duration_ms, "") {
                    candidates = fallback;
                }
            }
            let mut ranked: Vec<(i32, KugouCandidate)> = Vec::new();
            for candidate in candidates {
                let candidate_title = html_unescape(&candidate.song);
                let candidate_artist = html_unescape(&candidate.singer);
                if let Some(score) = score_candidate(
                    title,
                    artist,
                    album,
                    duration,
                    &candidate_title,
                    &candidate_artist,
                    "",
                    candidate.duration / 1000.0,
                    false,
                ) {
                    ranked.push((score, candidate));
                }
            }
            ranked.sort_by_key(|(score, _)| Reverse(*score));
            for (_, candidate) in ranked.into_iter().take(2) {
                match fetch_kugou_lyric(&candidate) {
                    Ok(doc) => return Ok(doc),
                    Err(error) => errors.push(error),
                }
            }
        }
    }
    Err(if errors.is_empty() {
        "no Kugou hits".into()
    } else {
        errors.join("; ")
    })
}

fn kugou_search(title: &str, artist: &str) -> Result<Vec<KugouSong>, String> {
    let q = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{artist} {title}")
    };
    let url = format!(
        "https://songsearch.kugou.com/song_search_v2?keyword={}&page=1&pagesize=10&userid=-1&clientver=&platform=WebFilter&filter=2&iscorrection=1&privilege_filter=0",
        urlencoding::encode(&q)
    );
    let resp = http_agent()
        .get(&url)
        .set("Referer", "https://www.kugou.com/")
        .call()
        .map_err(|e| format!("search: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("search body: {e}"))?;
    let parsed: KugouSearchResp =
        serde_json::from_str(&body).map_err(|e| format!("search json: {e}"))?;
    let songs = parsed
        .data
        .map(|data| data.lists)
        .filter(|songs| !songs.is_empty())
        .ok_or_else(|| "no songs".to_string())?;
    Ok(songs)
}

fn kugou_lyric_candidates(
    keyword: &str,
    duration_ms: i64,
    hash: &str,
) -> Result<Vec<KugouCandidate>, String> {
    let mut url = format!(
        "https://krcs.kugou.com/search?ver=1&man=yes&client=mobi&keyword={}&duration={duration_ms}",
        urlencoding::encode(keyword)
    );
    if !hash.is_empty() {
        url.push_str(&format!("&hash={}", urlencoding::encode(hash)));
    }
    let resp = http_agent()
        .get(&url)
        .set("Referer", "https://www.kugou.com/")
        .call()
        .map_err(|e| format!("lyric search: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("lyric search body: {e}"))?;
    let parsed: KugouLyricSearchResp =
        serde_json::from_str(&body).map_err(|e| format!("lyric search json: {e}"))?;
    Ok(parsed.candidates)
}

fn fetch_kugou_lyric(candidate: &KugouCandidate) -> Result<LyricsDoc, String> {
    let url = format!(
        "https://lyrics.kugou.com/download?ver=1&client=pc&id={}&accesskey={}&fmt=lrc&charset=utf8",
        urlencoding::encode(&candidate.id),
        urlencoding::encode(&candidate.accesskey)
    );
    let resp = http_agent()
        .get(&url)
        .set("Referer", "https://www.kugou.com/")
        .call()
        .map_err(|e| format!("download: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("download body: {e}"))?;
    let parsed: KugouDownloadResp =
        serde_json::from_str(&body).map_err(|e| format!("download json: {e}"))?;
    if parsed.contenttype == Some(0) {
        return Err("encrypted KRC".into());
    }
    let content = parsed
        .content
        .filter(|content| !content.trim().is_empty())
        .ok_or_else(|| "empty content".to_string())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(content.trim())
        .map_err(|e| format!("base64: {e}"))?;
    let text = String::from_utf8(bytes).map_err(|e| format!("utf8: {e}"))?;
    let mut doc = parse_lrc(&html_unescape(&text));
    if doc.lines.is_empty() {
        return Err("parse empty".into());
    }
    doc.provider = LyricsProvider::Kugou.id().into();
    Ok(doc)
}

#[derive(Deserialize)]
struct KuwoSearchResp {
    #[serde(default)]
    abslist: Vec<KuwoSong>,
}

#[derive(Deserialize)]
struct KuwoSong {
    #[serde(default, rename = "DC_TARGETID")]
    rid: String,
    #[serde(default, rename = "SONGNAME")]
    song_name: String,
    #[serde(default, rename = "ARTIST")]
    artist: String,
    #[serde(default, rename = "DURATION")]
    duration: String,
    #[serde(default, rename = "ALBUM")]
    album: String,
}

#[derive(Deserialize)]
struct KuwoLyricResp {
    data: Option<KuwoLyricData>,
}

#[derive(Deserialize)]
struct KuwoLyricData {
    #[serde(default)]
    lrclist: Vec<KuwoLine>,
    lyric: Option<String>,
}

#[derive(Deserialize)]
struct KuwoLine {
    #[serde(default, rename = "lineLyric")]
    text: String,
    #[serde(default)]
    time: String,
}

fn fetch_kuwo_source(
    title: &str,
    artist: &str,
    album: &str,
    duration: f64,
) -> Result<LyricsDoc, String> {
    let mut errors = Vec::new();
    for (query_title, query_artist) in query_variants(title, artist) {
        let songs = match kuwo_search(&query_title, &query_artist) {
            Ok(songs) => songs,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let mut scored: Vec<(i32, KuwoSong)> = Vec::new();
        for song in songs {
            let candidate_title = html_unescape(&song.song_name);
            let candidate_artist = html_unescape(&song.artist);
            let candidate_duration = song.duration.parse::<f64>().unwrap_or(0.0);
            if let Some(score) = score_candidate(
                title,
                artist,
                album,
                duration,
                &candidate_title,
                &candidate_artist,
                &song.album,
                candidate_duration,
                false,
            ) {
                scored.push((score, song));
            }
        }
        scored.sort_by_key(|(score, _)| Reverse(*score));
        for (_, song) in scored.into_iter().take(3) {
            match fetch_kuwo_lyric(song.rid.trim()) {
                Ok(doc) => return Ok(doc),
                Err(error) => errors.push(error),
            }
        }
    }
    Err(if errors.is_empty() {
        "no Kuwo hits".into()
    } else {
        errors.join("; ")
    })
}

fn kuwo_search(title: &str, artist: &str) -> Result<Vec<KuwoSong>, String> {
    let q = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{artist} {title}")
    };
    let url = format!(
        "https://search.kuwo.cn/r.s?client=kt&all={}&pn=0&rn=10&uid=0&ver=kwplayer_ar_9.2.2.1&vipver=1&show_copyright_off=1&newver=1&ft=music&cluster=0&strategy=2012&encoding=utf8&rformat=json&vermerge=1&mobi=1",
        urlencoding::encode(&q)
    );
    let resp = http_agent().get(&url).call().map_err(|e| format!("search: {e}"))?;
    let body = resp.into_string().map_err(|e| format!("search body: {e}"))?;
    // The `client=kt` endpoint normally returns valid JSON. Older variants
    // return a JavaScript object with single-quoted keys and values; convert
    // only quote delimiters when that happens (apostrophes in titles such as
    // "Taylor's Version" must stay inside the string).
    let parsed: KuwoSearchResp = match serde_json::from_str(&body) {
        Ok(parsed) => parsed,
        Err(_) => {
            let converted = single_quoted_js_to_json(&body);
            serde_json::from_str(&converted).map_err(|e| format!("search json: {e}"))?
        }
    };
    if parsed.abslist.is_empty() {
        return Err("no songs".into());
    }
    Ok(parsed.abslist)
}

fn single_quoted_js_to_json(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len() + 32);
    let mut i = 0usize;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        if !in_string {
            if c == '\'' {
                in_string = true;
                out.push('"');
            } else {
                out.push(c);
            }
            i += 1;
            continue;
        }
        if c == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if next == '\'' {
                out.push('\'');
            } else {
                out.push('\\');
                out.push(next);
            }
            i += 2;
        } else if c == '\'' {
            let mut next = i + 1;
            while next < chars.len() && chars[next].is_whitespace() {
                next += 1;
            }
            let closes = next >= chars.len()
                || matches!(chars[next], ',' | '}' | ']' | ':');
            if closes {
                in_string = false;
                out.push('"');
            } else {
                out.push('\'');
            }
            i += 1;
        } else if c == '"' {
            out.push('\\');
            out.push('"');
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

fn fetch_kuwo_lyric(rid: &str) -> Result<LyricsDoc, String> {
    if rid.is_empty() {
        return Err("empty rid".into());
    }
    let url = format!("https://m.kuwo.cn/newh5/singles/songinfoandlrc?musicId={rid}");
    let resp = http_agent()
        .get(&url)
        .set("Referer", "https://m.kuwo.cn/")
        .call()
        .map_err(|e| format!("lyric: {e}"))?;
    let body: KuwoLyricResp = resp.into_json().map_err(|e| format!("lyric json: {e}"))?;
    let Some(data) = body.data else {
        return Err("empty lyric".into());
    };
    let mut lines = Vec::new();
    for line in data.lrclist {
        let Some(time) = line.time.trim().parse::<f64>().ok() else {
            continue;
        };
        let text = html_unescape(&line.text).trim().to_string();
        if text.is_empty() {
            continue;
        }
        lines.push(LyricLine {
            time,
            text,
            words: Vec::new(),
        });
    }
    let mut doc = if lines.is_empty() {
        parse_lrc(&html_unescape(data.lyric.as_deref().unwrap_or("")))
    } else {
        lines.sort_by(|a, b| {
            a.time
                .partial_cmp(&b.time)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        LyricsDoc {
            lines,
            synced: true,
            source: LyricsSource::None,
            provider: String::new(),
        }
    };
    if doc.lines.is_empty() {
        return Err("parse empty".into());
    }
    doc.provider = LyricsProvider::Kuwo.id().into();
    Ok(doc)
}

fn fetch_lyrics_ovh_source(title: &str, artist: &str) -> Result<LyricsDoc, String> {
    if artist.trim().is_empty() {
        return Err("artist required".into());
    }
    let mut errors = Vec::new();
    for (query_title, query_artist) in query_variants(title, artist) {
        if query_artist.trim().is_empty() {
            continue;
        }
        match fetch_lyrics_ovh(&query_title, &query_artist) {
            Ok(doc) => return Ok(doc),
            Err(error) => errors.push(error),
        }
    }
    Err(if errors.is_empty() {
        "no lyrics".into()
    } else {
        errors.join("; ")
    })
}

#[derive(Deserialize)]
struct LyricsOvhResp {
    lyrics: Option<String>,
}

fn fetch_lyrics_ovh(title: &str, artist: &str) -> Result<LyricsDoc, String> {
    let url = format!(
        "https://api.lyrics.ovh/v1/{}/{}",
        urlencoding::encode(artist),
        urlencoding::encode(title)
    );
    let agent = http_agent();
    let resp = agent.get(&url).call().map_err(|e| match e {
        ureq::Error::Status(404, _) => "404".to_string(),
        other => format!("{other}"),
    })?;
    let body: LyricsOvhResp = resp.into_json().map_err(|e| format!("json: {e}"))?;
    let plain = body
        .lyrics
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "empty".to_string())?;
    let plain = html_unescape(&plain);
    let mut doc = parse_lrc(&plain);
    if doc.lines.is_empty() {
        doc.lines = plain
            .lines()
            .map(|l| LyricLine {
                time: 0.0,
                text: strip_residual_tags(l.trim()),
                words: Vec::new(),
            })
            .filter(|l| !l.text.is_empty())
            .collect();
    }
    if doc.lines.is_empty() {
        return Err("empty".into());
    }
    doc.provider = "lyrics.ovh".into();
    Ok(doc)
}

/// Index of the active synced line at `pos` seconds.
pub fn active_line_index(doc: &LyricsDoc, pos: f64) -> Option<usize> {
    if !doc.synced || doc.lines.is_empty() {
        return None;
    }
    let mut best = 0usize;
    for (i, line) in doc.lines.iter().enumerate() {
        if line.time <= pos + 0.05 {
            best = i;
        } else {
            break;
        }
    }
    Some(best)
}

/// Index of the active word within a line, if word timings exist.
pub fn active_word_index(line: &LyricLine, pos: f64) -> Option<usize> {
    if line.words.is_empty() {
        return None;
    }
    let mut best = 0usize;
    for (i, w) in line.words.iter().enumerate() {
        if w.time <= pos + 0.02 {
            best = i;
        } else {
            break;
        }
    }
    Some(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_enhanced_word_tags() {
        let doc = parse_lrc("[00:10.00]<00:10.00>你<00:10.40>好<00:10.80>吗\n");
        assert_eq!(doc.lines.len(), 1);
        assert_eq!(doc.lines[0].text, "你好吗");
        assert_eq!(doc.lines[0].words.len(), 3);
        assert!((doc.lines[0].words[1].time - 10.40).abs() < 0.001);
    }

    #[test]
    fn strips_inline_bracket_word_tags() {
        let doc = parse_lrc("[00:01.00]Hello[00:01.50]World\n");
        assert_eq!(doc.lines[0].text, "Hello World");
        assert!(doc.lines[0].words.len() >= 2);
        assert!(doc.lines[0].words[0].text.ends_with(' '));
    }

    #[test]
    fn keeps_spaces_when_source_already_has_them() {
        let doc = parse_lrc("[00:02.00]<00:02.00>Hello <00:02.50>World\n");
        assert_eq!(doc.lines[0].text, "Hello World");
        assert_eq!(doc.lines[0].words.len(), 2);
    }

    #[test]
    fn cue_query_uses_displayed_track_metadata() {
        let mut sheet = cue::parse(
            r#"
PERFORMER "Album Artist"
TITLE "Album"
FILE "disc.flac" WAVE
  TRACK 01 AUDIO
    TITLE "First"
    PERFORMER "Singer"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Second"
    INDEX 01 03:00:00
"#,
            Path::new(r"D:\music"),
        );
        sheet.path = Some(PathBuf::from(r"D:\music\disc.cue"));
        let image = Track::from_path(PathBuf::from(r"D:\music\disc.flac"));

        let first = LyricsQuery::from_cue(&sheet, &sheet.tracks[0], Some(&image));
        assert_eq!(first.title, "First");
        assert_eq!(first.artist, "Singer");
        assert_eq!(first.album, "Album");

        // A track without its own PERFORMER inherits the sheet performer.
        let second = LyricsQuery::from_cue(&sheet, &sheet.tracks[1], Some(&image));
        assert_eq!(second.title, "Second");
        assert_eq!(second.artist, "Album Artist");
        assert_eq!(second.album, "Album");
        assert_ne!(first.key, second.key);
        assert_ne!(second.key, LyricsQuery::from_track(&image).key);
        assert_eq!(first.sidecar_stem.as_deref(), Some("disc.01"));
        assert_eq!(second.sidecar_stem.as_deref(), Some("disc.02"));
        assert!((second.duration(300.0) - 120.0).abs() < 0.001);
    }

    #[test]
    fn lrc_metadata_tags_are_not_lyric_lines() {
        let doc = parse_lrc(
            "[ti:晴天]\n[ar:周杰伦]\n[al:叶惠美]\n[by:]\n[offset:0]\n[00:29.26]故事的小黄花\n[00:32.71]从出生那年就飘着\n",
        );
        assert!(doc.synced);
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.lines[0].text, "故事的小黄花");
        assert!((doc.lines[0].time - 29.26).abs() < 0.001);
    }

    #[test]
    fn online_lyrics_are_numbered_and_preferred_locally() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "chifi-lyrics-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("disc.flac");
        std::fs::write(&audio, b"x").unwrap();
        // A container-wide sidecar exists, but the numbered track sidecar wins.
        std::fs::write(dir.join("disc.lrc"), "[00:01.00]container wide\n").unwrap();
        let (_, relative) = load_local_info(&audio, Some("disc.02")).unwrap();
        assert!(!relative);
        let doc = LyricsDoc {
            lines: vec![LyricLine {
                time: 65.4,
                text: "track two".into(),
                words: Vec::new(),
            }],
            synced: true,
            source: LyricsSource::Network,
            provider: "qq".into(),
        };
        let saved = save_local(&doc, &audio, Some("disc.02")).unwrap();
        assert_eq!(saved.file_name().and_then(|s| s.to_str()), Some("disc.02.lrc"));
        let loaded = load_local(&audio, Some("disc.02")).unwrap();
        assert_eq!(loaded.source, LyricsSource::Local);
        assert_eq!(loaded.lines.len(), 1);
        assert_eq!(loaded.lines[0].text, "track two");
        assert!((loaded.lines[0].time - 65.4).abs() < 0.01);
        let (_, relative) = load_local_info(&audio, Some("disc.02")).unwrap();
        assert!(relative);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sacd_tracks_get_numbered_sidecar_names() {
        let iso = PathBuf::from("music").join("album.iso");
        let virtual_path = dsd::encode_sacd_path(&iso, 1, 3);
        let track = Track::from_path(virtual_path);
        let query = LyricsQuery::from_track(&track);
        assert_eq!(query.sidecar_stem.as_deref(), Some("album.SACD2.03"));
    }

    #[test]
    fn synced_candidate_beats_plain_and_rejects_wrong_artist() {
        let ktv = score_candidate(
            "晴天",
            "周杰伦",
            "叶惠美",
            269.0,
            "晴天 (KTV版伴奏)",
            "周杰伦",
            "",
            269.0,
            false,
        )
        .unwrap();
        let synced = score_candidate(
            "晴天",
            "周杰伦",
            "叶惠美",
            269.0,
            "晴天",
            "周杰伦",
            "叶惠美",
            269.0,
            true,
        )
        .unwrap();
        assert!(synced > ktv);
        assert!(score_candidate(
            "晴天",
            "周杰伦",
            "",
            269.0,
            "晴天",
            "吴雨霏",
            "",
            269.0,
            true,
        )
        .is_none());
    }

    #[test]
    fn single_quoted_kuwo_json_keeps_inner_apostrophes() {
        let raw = "{'ALBUM':'1989 (Taylor's Version)','NAME':'Lovin\\' You'}";
        let json = single_quoted_js_to_json(raw);
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["ALBUM"], "1989 (Taylor's Version)");
        assert_eq!(value["NAME"], "Lovin' You");
    }

    #[test]
    fn version_markers_match_whole_words() {
        assert_eq!(version_penalty("Foo", "Foo Deliver"), 0);
        assert!(version_penalty("晴天", "晴天 (Live)") > 0);
        assert!(version_penalty("晴天", "晴天 (KTV版伴奏)") > 0);
    }

}
