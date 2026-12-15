//! CUE sheet open. Tracks stay in the session list; they are not library rows.
//! The audio file itself can be added to the library so cover and ReplayGain work.

use std::path::{Path, PathBuf};

use crate::m3u;

#[derive(Clone, Debug, PartialEq)]
pub struct CueTrack {
    pub number: u32,
    pub audio: PathBuf,
    pub title: String,
    pub performer: String,
    pub start_secs: f64,
    /// Start of the next track on the same file. `None` plays through to the file end.
    pub end_secs: Option<f64>,
    /// Per-cue-track favorite rating (0–5). Not a library row.
    pub rating: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CueSheet {
    pub name: String,
    pub album: String,
    pub performer: String,
    pub tracks: Vec<CueTrack>,
    pub missing: usize,
    /// Path of the loaded `.cue`; used as the stable key for cue ratings.
    pub path: Option<PathBuf>,
}

/// Stable per-track key for the cue-rating map in AppState.
pub fn rating_key(cue_path: &Path, track: &CueTrack) -> String {
    format!("{}#{}", m3u::path_key(cue_path), track.number)
}

/// Stable per-track key for lyrics/offsets. Unlike `rating_key`, it also works
/// for a sheet that was not loaded from disk (no `path`).
pub fn lyrics_key(sheet: &CueSheet, track: &CueTrack) -> String {
    let origin = match &sheet.path {
        Some(path) => format!("cue:{}", m3u::path_key(path)),
        None => format!("audio:{}", m3u::path_key(&track.audio)),
    };
    format!("{origin}#{}", track.number)
}

pub fn is_cue(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
}

pub fn load(path: &Path) -> Result<CueSheet, String> {
    let bytes = std::fs::read(path).map_err(|_| "read".to_string())?;
    let text = m3u::decode_playlist_bytes(&bytes, false);
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let mut sheet = parse(&text, base);
    if sheet.tracks.is_empty() {
        return Err("empty".into());
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "CUE".into());
    sheet.name = stem;
    if sheet.album.is_empty() {
        sheet.album = sheet.name.clone();
    }
    sheet.path = Some(path.to_path_buf());
    sheet.missing = sheet.tracks.iter().filter(|t| !t.audio.is_file()).count();
    Ok(sheet)
}

/// Find a `.cue` beside `audio` that splits this single audio file into
/// several tracks (an image + CUE album). Cues that only reference one track
/// of an already-split album are ignored. A cue with the same file stem wins.
pub fn find_for_audio(audio: &Path) -> Option<PathBuf> {
    let dir = audio.parent()?;
    let audio_stem = audio
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase());
    let mut cues: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_cue(path))
        .collect();
    cues.sort();
    let mut fallback = None;
    for path in cues {
        let Ok(sheet) = load(&path) else {
            continue;
        };
        let split_count = sheet
            .tracks
            .iter()
            .filter(|track| m3u::same_path(&track.audio, audio))
            .count();
        if split_count < 2 {
            continue;
        }
        let same_stem = audio_stem.as_deref().is_some_and(|stem| {
            path.file_stem()
                .is_some_and(|cue_stem| cue_stem.to_string_lossy().eq_ignore_ascii_case(stem))
        });
        if same_stem {
            return Some(path);
        }
        if fallback.is_none() {
            fallback = Some(path);
        }
    }
    fallback
}

pub fn parse(text: &str, base_dir: &Path) -> CueSheet {
    let mut album = String::new();
    let mut album_performer = String::new();
    let mut file: Option<PathBuf> = None;
    let mut raw: Vec<RawTrack> = Vec::new();
    let mut current: Option<RawTrack> = None;

    for line in text.split('\n') {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let Some((cmd, rest)) = split_cmd(line) else {
            continue;
        };
        match cmd.to_ascii_uppercase().as_str() {
            "REM" | "CATALOG" | "CDTEXTFILE" | "FLAGS" | "ISRC" | "PREGAP" | "POSTGAP"
            | "SONGWRITER" => {}
            "TITLE" => {
                let (value, _) = split_arg(rest);
                if current.is_none() {
                    if album.is_empty() {
                        album = value;
                    }
                } else if let Some(track) = current.as_mut() {
                    if track.title.is_empty() {
                        track.title = value;
                    }
                }
            }
            "PERFORMER" => {
                let (value, _) = split_arg(rest);
                if current.is_none() {
                    if album_performer.is_empty() {
                        album_performer = value;
                    }
                } else if let Some(track) = current.as_mut() {
                    if track.performer.is_empty() {
                        track.performer = value;
                    }
                }
            }
            "FILE" => {
                if let Some(track) = current.take() {
                    raw.push(track);
                }
                let (name, _) = split_arg(rest);
                file = if name.is_empty() {
                    None
                } else {
                    Some(resolve_audio(&name, base_dir))
                };
            }
            "TRACK" => {
                if let Some(track) = current.take() {
                    raw.push(track);
                }
                let Some(audio) = file.clone() else {
                    continue;
                };
                let (num_tok, _) = split_arg(rest);
                let number = num_tok.parse::<u32>().unwrap_or((raw.len() as u32) + 1);
                current = Some(RawTrack {
                    number,
                    audio,
                    title: String::new(),
                    performer: String::new(),
                    index01: None,
                    index00: None,
                });
            }
            "INDEX" => {
                let Some(track) = current.as_mut() else {
                    continue;
                };
                let (which, when) = split_arg(rest);
                let Some(secs) = parse_cue_time(&when) else {
                    continue;
                };
                if which == "01" {
                    track.index01 = Some(secs);
                } else if which == "00" {
                    track.index00 = Some(secs);
                }
            }
            _ => {}
        }
    }
    if let Some(track) = current.take() {
        raw.push(track);
    }

    let mut tracks = Vec::with_capacity(raw.len());
    for (i, track) in raw.iter().enumerate() {
        let Some(start) = track.index01.or(track.index00) else {
            continue;
        };
        let end = raw[i + 1..]
            .iter()
            .filter_map(|next| {
                if m3u::same_path(&next.audio, &track.audio) {
                    next.index01.or(next.index00)
                } else {
                    None
                }
            })
            .find(|secs| *secs > start + 0.001);
        let title = if track.title.trim().is_empty() {
            format!("Track {:02}", track.number)
        } else {
            track.title.clone()
        };
        let performer = if track.performer.trim().is_empty() {
            album_performer.clone()
        } else {
            track.performer.clone()
        };
        tracks.push(CueTrack {
            number: track.number,
            audio: track.audio.clone(),
            title,
            performer,
            start_secs: start,
            end_secs: end,
            rating: 0,
        });
    }

    CueSheet {
        name: album.clone(),
        album,
        performer: album_performer,
        tracks,
        missing: 0,
        path: None,
    }
}

/// Which track on `audio` contains `position_secs`.
pub fn track_at(tracks: &[CueTrack], audio: &Path, position_secs: f64) -> Option<usize> {
    tracks.iter().enumerate().rev().find_map(|(i, track)| {
        if !m3u::same_path(&track.audio, audio) {
            return None;
        }
        if position_secs + 0.02 < track.start_secs {
            return None;
        }
        if let Some(end) = track.end_secs {
            if position_secs >= end - 0.02 {
                return None;
            }
        }
        Some(i)
    })
}

struct RawTrack {
    number: u32,
    audio: PathBuf,
    title: String,
    performer: String,
    index01: Option<f64>,
    index00: Option<f64>,
}

fn split_cmd(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    Some(match line.split_once(char::is_whitespace) {
        Some((cmd, rest)) => (cmd, rest.trim()),
        None => (line, ""),
    })
}

fn split_arg(rest: &str) -> (String, String) {
    let s = rest.trim();
    if let Some(body) = s.strip_prefix('"') {
        let mut token = String::new();
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(n) = chars.next() {
                    token.push(n);
                }
                continue;
            }
            if c == '"' {
                return (token, chars.collect::<String>().trim().to_string());
            }
            token.push(c);
        }
        return (token, String::new());
    }
    match s.split_once(char::is_whitespace) {
        Some((tok, rest)) => (tok.to_string(), rest.trim().to_string()),
        None => (s.to_string(), String::new()),
    }
}

fn resolve_audio(raw: &str, base_dir: &Path) -> PathBuf {
    let path = PathBuf::from(raw.trim());
    if path.is_absolute() {
        path
    } else {
        base_dir.join(path)
    }
}

fn parse_cue_time(raw: &str) -> Option<f64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let mut parts = raw.split(':');
    let mm: f64 = parts.next()?.trim().parse().ok()?;
    let ss: f64 = parts.next()?.trim().parse().ok()?;
    let ff: f64 = parts
        .next()
        .map(|s| s.trim().parse().ok())
        .unwrap_or(Some(0.0))?;
    if !(0.0..60.0).contains(&ss) || mm < 0.0 || ff < 0.0 {
        return None;
    }
    Some(mm * 60.0 + ss + ff / 75.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_one_file_on_index_01() {
        let text = r#"
PERFORMER "Album Artist"
TITLE "Album"
FILE "disc.flac" WAVE
  TRACK 01 AUDIO
    TITLE "First"
    PERFORMER "A"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Second"
    INDEX 00 03:00:00
    INDEX 01 03:02:00
  TRACK 03 AUDIO
    TITLE "Third"
    INDEX 01 05:00:00
"#;
        let sheet = parse(text, Path::new(r"D:\music"));
        assert_eq!(sheet.album, "Album");
        assert_eq!(sheet.tracks.len(), 3);
        assert_eq!(sheet.tracks[0].title, "First");
        assert_eq!(sheet.tracks[0].performer, "A");
        assert_eq!(sheet.tracks[0].start_secs, 0.0);
        assert!((sheet.tracks[0].end_secs.unwrap() - 182.0).abs() < 0.001);
        assert_eq!(sheet.tracks[1].performer, "Album Artist");
        assert!(sheet.tracks[1].start_secs > 180.0);
        assert!((sheet.tracks[1].end_secs.unwrap() - 300.0).abs() < 0.001);
        assert!(sheet.tracks[2].end_secs.is_none());
        assert!(sheet.tracks[0].audio.ends_with("disc.flac"));
        let at = track_at(&sheet.tracks, &sheet.tracks[0].audio, 182.0);
        assert_eq!(at, Some(1));
    }

    #[test]
    fn two_files_do_not_share_an_end() {
        let text = r#"
FILE "a.wav" WAVE
  TRACK 01 AUDIO
    TITLE "A"
    INDEX 01 00:00:00
FILE "b.wav" WAVE
  TRACK 02 AUDIO
    TITLE "B"
    INDEX 01 00:00:00
"#;
        let sheet = parse(text, Path::new(r"D:\music"));
        assert!(sheet.tracks[0].end_secs.is_none());
        assert!(sheet.tracks[1].end_secs.is_none());
        assert_ne!(sheet.tracks[0].audio, sheet.tracks[1].audio);
    }

    #[test]
    fn frames_are_seventy_five_per_second() {
        assert!((parse_cue_time("01:02:03").unwrap() - (62.0 + 3.0 / 75.0)).abs() < 1e-9);
    }

    #[test]
    fn lyrics_key_is_distinct_for_each_cue_track() {
        let mut sheet = parse(
            "FILE \"disc.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    INDEX 01 03:00:00\n",
            Path::new(r"D:\music"),
        );
        sheet.path = Some(PathBuf::from(r"D:\music\disc.cue"));
        assert_ne!(
            lyrics_key(&sheet, &sheet.tracks[0]),
            lyrics_key(&sheet, &sheet.tracks[1])
        );
        sheet.path = None;
        assert_ne!(
            lyrics_key(&sheet, &sheet.tracks[0]),
            lyrics_key(&sheet, &sheet.tracks[1])
        );
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "chifi-cue-{}-{}-{}",
            std::process::id(),
            name,
            stamp
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_sidecar_cue_for_single_image() {
        let dir = scratch_dir("image");
        let image = dir.join("album.flac");
        std::fs::write(&image, b"x").unwrap();
        std::fs::write(
            dir.join("album.cue"),
            "FILE \"album.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    INDEX 01 03:00:00\n",
        )
        .unwrap();
        assert_eq!(find_for_audio(&image), Some(dir.join("album.cue")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ignores_cue_that_already_lists_separate_tracks() {
        let dir = scratch_dir("split");
        let first = dir.join("01.flac");
        let second = dir.join("02.flac");
        std::fs::write(&first, b"x").unwrap();
        std::fs::write(&second, b"x").unwrap();
        std::fs::write(
            dir.join("album.cue"),
            "FILE \"01.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\nFILE \"02.flac\" WAVE\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n",
        )
        .unwrap();
        assert_eq!(find_for_audio(&first), None);
        assert_eq!(find_for_audio(&second), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prefers_cue_with_the_same_stem() {
        let dir = scratch_dir("stem");
        let image = dir.join("disc.flac");
        std::fs::write(&image, b"x").unwrap();
        let body = "FILE \"disc.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    INDEX 01 03:00:00\n";
        std::fs::write(dir.join("aaa.cue"), body).unwrap();
        std::fs::write(dir.join("disc.cue"), body).unwrap();
        assert_eq!(find_for_audio(&image), Some(dir.join("disc.cue")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
