use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

const AUDIO_EXT: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "opus", "m4a", "aac", "aiff", "aif", "wma", "wv",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub folder: String,
}

impl Track {
    pub fn from_path(path: PathBuf) -> Self {
        let file_name = os_to_string(path.file_stem());
        let (artist, title) = split_artist_title(&file_name);
        let folder = path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        Self {
            path,
            title,
            artist,
            album: String::new(),
            genre: String::new(),
            folder,
        }
    }

    pub fn display_artist(&self, unknown: &str) -> String {
        if self.artist.is_empty() {
            unknown.to_string()
        } else {
            self.artist.clone()
        }
    }

    pub fn display_album(&self, unknown: &str) -> String {
        if self.album.is_empty() {
            unknown.to_string()
        } else {
            self.album.clone()
        }
    }
}

fn split_artist_title(file_name: &str) -> (String, String) {
    // Support both " - " and fullwidth dash variants common in Chinese filenames.
    for sep in [" - ", " – ", " — ", "-", "－"] {
        if let Some((a, t)) = file_name.split_once(sep) {
            let a = a.trim();
            let t = t.trim();
            if !a.is_empty() && !t.is_empty() {
                return (a.to_string(), t.to_string());
            }
        }
    }
    (String::new(), file_name.to_string())
}

fn os_to_string(s: Option<&OsStr>) -> String {
    s.map(|v| v.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown".into())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Library {
    pub tracks: Vec<Track>,
}

impl Library {
    pub fn add_files<I: IntoIterator<Item = PathBuf>>(&mut self, paths: I) -> usize {
        let mut n = 0;
        for p in paths {
            if is_audio(&p) && !self.tracks.iter().any(|t| t.path == p) {
                self.tracks.push(Track::from_path(p));
                n += 1;
            }
        }
        self.tracks.sort_by(|a, b| {
            a.artist
                .cmp(&b.artist)
                .then(a.album.cmp(&b.album))
                .then(a.title.cmp(&b.title))
        });
        n
    }

    pub fn add_folder(&mut self, root: &Path) -> usize {
        let paths = WalkDir::new(root)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .map(|e| e.into_path());
        self.add_files(paths)
    }

    pub fn filtered(&self, query: &str) -> Vec<usize> {
        let q = query.trim().to_lowercase();
        self.tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                if q.is_empty() {
                    true
                } else {
                    format!("{} {} {} {}", t.title, t.artist, t.album, t.folder)
                        .to_lowercase()
                        .contains(&q)
                }
            })
            .map(|(i, _)| i)
            .collect()
    }
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_EXT.iter().any(|x| x.eq_ignore_ascii_case(e)))
        .unwrap_or(false)
}
