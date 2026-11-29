//! Local LRC sidecar + lrclib.net online lyrics.

use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct LyricLine {
    /// Start time in seconds (0 for unsynced plain lines).
    pub time: f64,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct LyricsDoc {
    pub lines: Vec<LyricLine>,
    pub synced: bool,
    pub source: LyricsSource,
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
        // [mm:ss.xx]text  or multiple tags [00:01.00][00:02.00]text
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
                        // metadata tag like [ti:...] — skip
                        times.clear();
                        break;
                    }
                } else {
                    break;
                }
            }
            let text = rest.trim();
            if !times.is_empty() {
                synced = true;
                if text.is_empty() {
                    continue;
                }
                for t in times {
                    lines.push(LyricLine {
                        time: t,
                        text: text.to_string(),
                    });
                }
                continue;
            }
        }
        // Plain lyric line
        lines.push(LyricLine {
            time: 0.0,
            text: line.to_string(),
        });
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
    }
}

fn parse_lrc_time(tag: &str) -> Option<f64> {
    // mm:ss.xx or mm:ss
    let (mm, ss) = tag.split_once(':')?;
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
    Some(doc)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibHit {
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
    instrumental: Option<bool>,
}

/// Fetch lyrics on a background thread; result sent via `tx`.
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
            match fetch_lrclib(&title, &artist, &album, duration_secs) {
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

fn fetch_lrclib(
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
) -> Result<LyricsDoc, String> {
    if title.trim().is_empty() {
        return Err("empty title".into());
    }
    let artist = if artist.trim().is_empty() {
        "Unknown"
    } else {
        artist.trim()
    };
    let mut url = format!(
        "https://lrclib.net/api/get?track_name={}&artist_name={}",
        urlencoding::encode(title.trim()),
        urlencoding::encode(artist),
    );
    if !album.trim().is_empty() {
        url.push_str(&format!("&album_name={}", urlencoding::encode(album.trim())));
    }
    if duration_secs.is_finite() && duration_secs >= 1.0 && duration_secs <= 3600.0 {
        url.push_str(&format!("&duration={}", duration_secs.round() as i64));
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(12))
        .user_agent("HiFiPlayer/0.1.0 (https://github.com/myddgithub/mypy)")
        .build();

    let resp = agent.get(&url).call().map_err(|e| match e {
        ureq::Error::Status(404, _) => "no lyrics online".to_string(),
        other => format!("network: {other}"),
    })?;

    let hit: LrclibHit = resp.into_json().map_err(|e| format!("json: {e}"))?;
    if hit.instrumental == Some(true) {
        return Ok(LyricsDoc {
            lines: vec![LyricLine {
                time: 0.0,
                text: "♪ instrumental".into(),
            }],
            synced: false,
            source: LyricsSource::Network,
        });
    }
    if let Some(synced) = hit.synced_lyrics.filter(|s| !s.trim().is_empty()) {
        let doc = parse_lrc(&synced);
        if !doc.lines.is_empty() {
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
                    text: l.trim().to_string(),
                })
                .filter(|l| !l.text.is_empty())
                .collect();
        }
        if !doc.lines.is_empty() {
            return Ok(doc);
        }
    }
    Err("empty lyrics".into())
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
