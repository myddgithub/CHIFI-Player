//! Local LRC sidecar + multi-source online lyrics (lrclib / NetEase / lyrics.ovh).
//!
//! Supports enhanced LRC word timestamps (`<mm:ss.xx>` / inline `[mm:ss.xx]`) —
//! they are parsed for karaoke highlight and never shown as raw tags in the UI.

use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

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
        doc: LyricsDoc,
    },
    Failed {
        track_key: String,
        message: String,
    },
    /// Result of the background sidecar `.lrc` check. `None` means no local
    /// file: the caller may then fall through to the network providers.
    LocalChecked {
        track_key: String,
        doc: Option<LyricsDoc>,
    },
}

/// Stable key for matching async results to the current track.
pub fn track_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn find_local_lrc(audio_path: &Path) -> Option<PathBuf> {
    let parent = audio_path.parent()?;
    let stem = audio_path.file_stem()?.to_string_lossy();
    for ext in ["lrc", "LRC", "txt", "TXT"] {
        let p = parent.join(format!("{stem}.{ext}"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn parse_lrc(text: &str) -> LyricsDoc {
    let mut lines = Vec::new();
    let mut synced = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // Leading line tags: [mm:ss.xx]text  or [00:01.00][00:02.00]text
        if line.starts_with('[') {
            let mut rest = line;
            let mut times = Vec::new();
            while rest.starts_with('[') {
                if let Some(end) = rest.find(']') {
                    let tag = &rest[1..end];
                    rest = &rest[end + 1..];
                    if let Some(t) = parse_lrc_time(tag) {
                        times.push(t);
                    } else {
                        // metadata tag like [ti:...] — skip line
                        times.clear();
                        break;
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
        }
        // Plain / body-only enhanced line (no leading [time])
        let (clean, words) = split_enhanced_words(line, 0.0);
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

pub fn load_local(audio_path: &Path) -> Option<LyricsDoc> {
    let path = find_local_lrc(audio_path)?;
    let text = fs::read_to_string(&path).ok()?;
    let mut doc = parse_lrc(&text);
    if doc.lines.is_empty() {
        return None;
    }
    doc.source = LyricsSource::Local;
    doc.provider = "local".into();
    Some(doc)
}

/// Fetch lyrics on a background thread; tries multiple providers.
pub fn fetch_async(
    track_key: String,
    title: String,
    artist: String,
    album: String,
    duration_secs: f64,
    tx: mpsc::Sender<LyricsMsg>,
) {
    thread::Builder::new()
        .name("lyrics-fetch".into())
        .spawn(move || {
            match fetch_online(&title, &artist, &album, duration_secs) {
                Ok(mut doc) => {
                    doc.source = LyricsSource::Network;
                    let _ = tx.send(LyricsMsg::Ready { track_key, doc });
                }
                Err(e) => {
                    let _ = tx.send(LyricsMsg::Failed {
                        track_key,
                        message: e,
                    });
                }
            }
        })
        .ok();
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(12))
        .user_agent("HiFiPlayer/0.1 (lyrics; https://github.com/myddgithub/mypy)")
        .build()
}

fn fetch_online(
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
) -> Result<LyricsDoc, String> {
    if title.trim().is_empty() {
        return Err("empty title".into());
    }
    let title = title.trim();
    let artist = artist.trim();
    let album = album.trim();
    let clean_title = clean_track_title(title);

    let mut errors = Vec::new();

    // 1) lrclib exact get (with / without duration)
    match fetch_lrclib_get(title, artist, album, duration_secs) {
        Ok(doc) => return Ok(doc),
        Err(e) => errors.push(format!("lrclib/get: {e}")),
    }
    if (clean_title != title) || duration_secs >= 1.0 {
        match fetch_lrclib_get(&clean_title, artist, album, 0.0) {
            Ok(doc) => return Ok(doc),
            Err(e) => errors.push(format!("lrclib/get-clean: {e}")),
        }
    }

    // 2) lrclib fuzzy search
    match fetch_lrclib_search(title, artist) {
        Ok(doc) => return Ok(doc),
        Err(e) => errors.push(format!("lrclib/search: {e}")),
    }
    if clean_title != title {
        match fetch_lrclib_search(&clean_title, artist) {
            Ok(doc) => return Ok(doc),
            Err(e) => errors.push(format!("lrclib/search-clean: {e}")),
        }
    }

    // 3) NetEase Cloud Music (often better for CJK)
    match fetch_netease(title, artist) {
        Ok(doc) => return Ok(doc),
        Err(e) => errors.push(format!("netease: {e}")),
    }
    if clean_title != title || !artist.is_empty() {
        match fetch_netease(&clean_title, artist) {
            Ok(doc) => return Ok(doc),
            Err(e) => errors.push(format!("netease-clean: {e}")),
        }
    }

    // 4) lyrics.ovh (plain lyrics fallback)
    if !artist.is_empty() {
        match fetch_lyrics_ovh(title, artist) {
            Ok(doc) => return Ok(doc),
            Err(e) => errors.push(format!("lyrics.ovh: {e}")),
        }
    }

    Err(if errors.is_empty() {
        "no lyrics online".into()
    } else {
        format!("all sources failed ({})", errors.join(" | "))
    })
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
}

fn fetch_lrclib_search(title: &str, artist: &str) -> Result<LyricsDoc, String> {
    let q = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{artist} {title}")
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
    // Prefer synced lyrics; prefer closer title match.
    let title_l = title.to_ascii_lowercase();
    let mut best: Option<LrclibSearchHit> = None;
    for h in hits {
        let synced = h.synced_lyrics.as_ref().map(|s| !s.trim().is_empty()) == Some(true);
        let name_l = h.track_name.to_ascii_lowercase();
        let score = (if synced { 2 } else { 0 })
            + (if name_l.contains(&title_l) || title_l.contains(&name_l) {
                1
            } else {
                0
            });
        let replace = match &best {
            None => true,
            Some(b) => {
                let b_synced =
                    b.synced_lyrics.as_ref().map(|s| !s.trim().is_empty()) == Some(true);
                let b_score = (if b_synced { 2 } else { 0 }) + 1;
                score > b_score
            }
        };
        if replace {
            best = Some(h);
        }
    }
    let hit = best.ok_or_else(|| "no hits".to_string())?;
    doc_from_lrclib_hit(
        LrclibHit {
            plain_lyrics: hit.plain_lyrics,
            synced_lyrics: hit.synced_lyrics,
            instrumental: hit.instrumental,
        },
        "lrclib-search",
    )
}

#[derive(Deserialize)]
struct NeteaseSearchResp {
    result: Option<NeteaseSearchResult>,
}

#[derive(Deserialize)]
struct NeteaseSearchResult {
    songs: Option<Vec<NeteaseSong>>,
}

#[derive(Deserialize)]
struct NeteaseSong {
    id: u64,
    name: Option<String>,
}

#[derive(Deserialize)]
struct NeteaseLyricResp {
    lrc: Option<NeteaseLrc>,
    tlyric: Option<NeteaseLrc>,
}

#[derive(Deserialize)]
struct NeteaseLrc {
    lyric: Option<String>,
}

fn fetch_netease(title: &str, artist: &str) -> Result<LyricsDoc, String> {
    let q = if artist.is_empty() {
        title.to_string()
    } else {
        format!("{artist} {title}")
    };
    let agent = http_agent();
    let search_url = format!(
        "https://music.163.com/api/search/get/web?s={}&type=1&offset=0&total=true&limit=8",
        urlencoding::encode(&q)
    );
    let resp = agent
        .get(&search_url)
        .set("Referer", "https://music.163.com/")
        .call()
        .map_err(|e| format!("search: {e}"))?;
    let body: NeteaseSearchResp = resp.into_json().map_err(|e| format!("search json: {e}"))?;
    let songs = body
        .result
        .and_then(|r| r.songs)
        .ok_or_else(|| "no songs".to_string())?;
    if songs.is_empty() {
        return Err("no songs".into());
    }
    let title_l = title.to_ascii_lowercase();
    let mut song_id = songs[0].id;
    for s in &songs {
        if let Some(name) = &s.name {
            let n = name.to_ascii_lowercase();
            if n == title_l || n.contains(&title_l) || title_l.contains(&n) {
                song_id = s.id;
                break;
            }
        }
    }
    let lyric_url = format!(
        "https://music.163.com/api/song/lyric?id={song_id}&lv=1&kv=1&tv=-1"
    );
    let resp = agent
        .get(&lyric_url)
        .set("Referer", "https://music.163.com/")
        .call()
        .map_err(|e| format!("lyric: {e}"))?;
    let body: NeteaseLyricResp = resp.into_json().map_err(|e| format!("lyric json: {e}"))?;
    let raw = body
        .lrc
        .and_then(|l| l.lyric)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "empty lrc".to_string())?;
    // Prefer original LRC; if translation exists and original is sparse, keep original.
    let mut doc = parse_lrc(&raw);
    if doc.lines.is_empty() {
        return Err("parse empty".into());
    }
    // Optionally append translation lines are usually separate — ignore tlyric for now
    // to avoid duplicate display; user asked for clean timestamps.
    let _ = body.tlyric;
    doc.provider = "netease".into();
    Ok(doc)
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
}
