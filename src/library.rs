use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use crate::cover;
use crate::engine::dsd;

const AUDIO_EXT: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "opus", "m4a", "aac", "aiff", "aif", "wma", "wv", "ape", "tta", "mpc", "dsf",
    "dff", "dsdiff",
];

const ISO_EXT: &[&str] = &["iso"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    pub path: PathBuf,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub folder: String,
    /// Absolute path to cover image (sidecar or extracted cache).
    #[serde(default)]
    pub cover: Option<PathBuf>,
    /// Preference / rating 0–5 (0 = unrated). Stars in the playlist UI.
    #[serde(default)]
    pub rating: u8,
    /// Cached duration in seconds (0 = unknown). Filled by probe or after play.
    #[serde(default)]
    pub duration_secs: f64,
    /// Original source sample rate (0 = unknown).
    #[serde(default)]
    pub sample_rate_hz: u32,
    /// Source channel count (0 = unknown).
    #[serde(default)]
    pub channels: u8,
    /// Bits per sample (1 = DSD, 16/24/32 = PCM). 0 = unknown.
    #[serde(default)]
    pub bit_depth: u8,
    /// ReplayGain track gain (dB). `None` = absent / not yet known.
    #[serde(default)]
    pub rg_track_gain_db: Option<f32>,
    #[serde(default)]
    pub rg_album_gain_db: Option<f32>,
    #[serde(default)]
    pub rg_track_peak: Option<f32>,
    #[serde(default)]
    pub rg_album_peak: Option<f32>,
    /// Metadata probe has inspected ReplayGain tags for this track.
    #[serde(default)]
    pub rg_probed: bool,
    /// Embedded title/artist/album tags have been checked once.
    #[serde(default)]
    pub tags_probed: bool,
}

impl Track {
    pub fn from_path(path: PathBuf) -> Self {
        let file_name = os_to_string(path.file_stem());
        let (artist, title) = split_artist_title(&file_name);
        let parent = path.parent();
        let folder = parent
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        // Use parent folder name as a reasonable album default when tags are absent.
        let album = parent
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        Self {
            path,
            title,
            artist,
            album,
            genre: String::new(),
            folder,
            cover: None,
            rating: 0,
            duration_secs: 0.0,
            sample_rate_hz: 0,
            channels: 0,
            bit_depth: 0,
            rg_track_gain_db: None,
            rg_album_gain_db: None,
            rg_track_peak: None,
            rg_album_peak: None,
            rg_probed: false,
            tags_probed: false,
        }
    }

    pub fn set_rating(&mut self, stars: u8) {
        self.rating = stars.min(5);
    }

    pub fn format_label(&self) -> String {
        let ext = self
            .path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        if self.path.to_string_lossy().contains("|SACD|") {
            "SACD".into()
        } else if ext.is_empty() {
            "—".into()
        } else {
            ext
        }
    }

    pub fn channel_label(&self) -> String {
        match self.channels {
            0 => "— ch".into(),
            1 => "Mono".into(),
            2 => "Stereo".into(),
            n => format!("{n} ch"),
        }
    }

    pub fn bit_depth_label(&self) -> String {
        match self.bit_depth {
            0 => String::new(),
            1 => "1-bit DSD".into(),
            n => format!("{n}-bit"),
        }
    }

    /// Key used to group tracks into an "album" for bulk rating.
    pub fn album_key(&self) -> String {
        if !self.album.is_empty() {
            format!("a:{}", self.album)
        } else {
            format!("f:{}", self.folder)
        }
    }

    pub fn display_artist(&self, unknown: &str) -> String {
        if self.artist.is_empty() {
            unknown.to_string()
        } else {
            self.artist.clone()
        }
    }

    /// Artist for search: the playlist tag, or the filename fallback.
    pub fn search_artist(&self) -> String {
        if !self.artist.trim().is_empty() {
            return self.artist.trim().to_string();
        }
        let name = self
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        split_artist_title(&name).0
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
    // A leading track number is not an artist: "01 - Wildfire" must not become
    // artist "01". Embedded tags are preferred when present; this is the
    // filename fallback for untagged files.
    let cleaned = strip_track_prefix(file_name.trim());
    for sep in [" - ", " – ", " — ", "-", "－"] {
        if let Some((a, t)) = cleaned.split_once(sep) {
            let a = a.trim();
            let t = t.trim();
            if !a.is_empty() && !t.is_empty() {
                return (a.to_string(), t.to_string());
            }
        }
    }
    (String::new(), cleaned.trim().to_string())
}

/// Drop a leading track index such as `01 - `, `1. `, `01、` or `01 `.
/// Only strips when the number is followed by punctuation or (for a
/// zero-padded number) whitespace, so titles like `7 Years` / `24K Magic`
/// keep their leading number. Returns the original string when unsure.
fn strip_track_prefix(name: &str) -> &str {
    let bytes = name.as_bytes();
    let mut digits_end = 0;
    while digits_end < bytes.len() && bytes[digits_end].is_ascii_digit() {
        digits_end += 1;
    }
    if digits_end == 0 || digits_end >= bytes.len() {
        return name;
    }
    let digits = &name[..digits_end];
    let zero_padded = digits.len() > 1 && digits.starts_with('0');
    let mut start = digits_end;
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    if start >= bytes.len() {
        return name;
    }
    let first = name[start..].chars().next().unwrap();
    let punctuation = matches!(first, '.' | ')' | ']' | '_' | '-' | '–' | '—' | '－' | '、');
    if punctuation {
        start += first.len_utf8();
        while start < bytes.len() && bytes[start].is_ascii_whitespace() {
            start += 1;
        }
        if start >= bytes.len() {
            return name;
        }
        return &name[start..];
    }
    if start > digits_end && zero_padded {
        return &name[start..];
    }
    name
}

fn os_to_string(s: Option<&OsStr>) -> String {
    s.map(|v| v.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown".into())
}

#[derive(Clone, Debug, Default)]
pub struct FolderNode {
    pub name: String,
    pub path: PathBuf,
    pub children: BTreeMap<String, FolderNode>,
    pub track_count: usize,
}

impl FolderNode {
    fn ensure_child(&mut self, name: &str, path: PathBuf) -> &mut FolderNode {
        self.children
            .entry(name.to_string())
            .or_insert_with(|| FolderNode {
                name: name.to_string(),
                path,
                children: BTreeMap::new(),
                track_count: 0,
            })
    }

    /// Children in natural numeric order (`1`…`9`…`10`, not lexicographic).
    pub fn children_natural(&self) -> Vec<&FolderNode> {
        let mut v: Vec<&FolderNode> = self.children.values().collect();
        v.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        v
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub tracks: Vec<Track>,
    /// Import roots used to build relative folder trees.
    pub roots: Vec<PathBuf>,
    /// Cached folder tree — rebuilt only when the library mutates.
    #[serde(skip)]
    tree_cache: Option<Vec<FolderNode>>,
    /// Bumps when tracks are added, removed, reordered, or ratings change.
    /// Not persisted. List and folder-tree views cache against this.
    #[serde(skip)]
    generation: u64,
}

impl Library {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Drop cached views. Call after a mutation that changes what the list shows.
    pub fn note_tracks_changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.tree_cache = None;
    }

    pub fn add_files<I: IntoIterator<Item = PathBuf>>(&mut self, paths: I) -> usize {
        let mut existing: HashSet<PathBuf> = self.tracks.iter().map(|t| t.path.clone()).collect();
        let mut n = 0;
        let mut new_idxs = Vec::new();
        let mut parent_roots: HashSet<PathBuf> = HashSet::new();
        for p in paths {
            if is_iso(&p) {
                n += self.add_iso_inner(&p, &mut existing, &mut new_idxs, &mut parent_roots);
                continue;
            }
            if !is_audio(&p) || existing.contains(&p) {
                continue;
            }
            if let Some(parent) = p.parent() {
                parent_roots.insert(parent.to_path_buf());
            }
            existing.insert(p.clone());
            self.tracks.push(Track::from_path(p));
            new_idxs.push(self.tracks.len() - 1);
            n += 1;
        }
        for r in parent_roots {
            self.ensure_root(r);
        }
        self.assign_covers_fast(&new_idxs);
        self.sort_tracks();
        if n > 0 {
            self.note_tracks_changed();
        }
        n
    }

    pub fn add_folder(&mut self, root: &Path) -> usize {
        self.ensure_root(root.to_path_buf());
        let mut existing: HashSet<PathBuf> = self.tracks.iter().map(|t| t.path.clone()).collect();
        let mut n = 0;
        let start = self.tracks.len();
        let mut new_idxs = Vec::new();
        let mut parent_roots: HashSet<PathBuf> = HashSet::new();
        for entry in WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.into_path();
            if is_iso(&p) {
                n += self.add_iso_inner(&p, &mut existing, &mut new_idxs, &mut parent_roots);
                continue;
            }
            if !is_audio(&p) || existing.contains(&p) {
                continue;
            }
            existing.insert(p.clone());
            self.tracks.push(Track::from_path(p));
            new_idxs.push(self.tracks.len() - 1);
            n += 1;
        }
        for r in parent_roots {
            self.ensure_root(r);
        }
        let _ = start;
        // Import: only fast sidecar filenames — no embedded probe (that was the bottleneck).
        self.assign_covers_fast(&new_idxs);
        self.sort_tracks();
        self.note_tracks_changed();
        n
    }

    /// Merge a restored/imported catalog: add tracks and import roots that are
    /// not already present. Existing metadata (ratings, cached covers, tags)
    /// wins; the file on disk is never rescanned. Returns `(tracks, roots)`.
    pub fn merge_imported(&mut self, other: Library) -> (usize, usize) {
        fn key(path: &Path) -> String {
            let s = path.to_string_lossy();
            if cfg!(windows) {
                s.replace('/', "\\").to_lowercase()
            } else {
                s.into_owned()
            }
        }
        let mut seen: HashSet<String> = self.tracks.iter().map(|t| key(&t.path)).collect();
        let mut added_tracks = 0usize;
        for track in other.tracks {
            if seen.insert(key(&track.path)) {
                self.tracks.push(track);
                added_tracks += 1;
            }
        }
        let mut added_roots = 0usize;
        for root in other.roots {
            let covered = self
                .roots
                .iter()
                .any(|r| paths_equal(r, &root) || is_subpath(&root, r));
            if !covered {
                self.ensure_root(root);
                added_roots += 1;
            }
        }
        if added_tracks > 0 {
            self.sort_tracks();
        }
        if added_tracks > 0 || added_roots > 0 {
            self.note_tracks_changed();
        }
        (added_tracks, added_roots)
    }

    fn add_iso_inner(
        &mut self,
        iso: &Path,
        existing: &mut HashSet<PathBuf>,
        new_idxs: &mut Vec<usize>,
        parent_roots: &mut HashSet<PathBuf>,
    ) -> usize {
        let Ok(tracks) = dsd::list_sacd_tracks(iso) else {
            eprintln!("skip non-SACD or unreadable ISO: {}", iso.display());
            return 0;
        };
        if let Some(parent) = iso.parent() {
            parent_roots.insert(parent.to_path_buf());
        }
        let folder = iso.to_string_lossy().into_owned();
        let mut n = 0;
        for t in tracks {
            let path = dsd::encode_sacd_path(iso, t.area_slot, t.track);
            if existing.contains(&path) {
                continue;
            }
            existing.insert(path.clone());
            self.tracks.push(Track {
                path,
                title: t.title,
                artist: t.artist,
                album: t.album,
                genre: "SACD".into(),
                folder: folder.clone(),
                cover: None,
                rating: 0,
                duration_secs: t.duration_secs,
                sample_rate_hz: 0,
                channels: t.channels,
                bit_depth: 1,
                rg_track_gain_db: None,
                rg_album_gain_db: None,
                rg_track_peak: None,
                rg_album_peak: None,
                rg_probed: true,
                tags_probed: true,
            });
            new_idxs.push(self.tracks.len() - 1);
            n += 1;
        }
        n
    }

    /// Fast cover assign: known sidecar names only (`cover.jpg` etc.), once per folder.
    fn assign_covers_fast(&mut self, idxs: &[usize]) {
        let mut folder_cover: BTreeMap<String, Option<PathBuf>> = BTreeMap::new();
        for &i in idxs {
            let folder = self.tracks[i].folder.clone();
            if folder_cover.contains_key(&folder) {
                continue;
            }
            let cover = cover::find_sidecar_fast(Path::new(&folder));
            folder_cover.insert(folder, cover);
        }
        for &i in idxs {
            let folder = self.tracks[i].folder.clone();
            if let Some(c) = folder_cover.get(&folder).cloned().flatten() {
                self.tracks[i].cover = Some(c);
            }
        }
    }

    /// Re-scan folders for sidecar covers (`Cover.jpg` etc.) on tracks that still lack art.
    /// Safe to call after restoring a persisted library (covers may have been added later).
    pub fn refresh_missing_sidecar_covers(&mut self) -> usize {
        let idxs: Vec<usize> = self
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.cover.as_ref().map(|p| !p.is_file()).unwrap_or(true))
            .map(|(i, _)| i)
            .collect();
        for &i in &idxs {
            if self.tracks[i]
                .cover
                .as_ref()
                .map(|p| !p.is_file())
                .unwrap_or(false)
            {
                self.tracks[i].cover = None;
            }
        }
        self.assign_covers_fast(&idxs);
        // Parent-folder fallback for multi-disc layouts (Cover.jpg in album root).
        let mut folder_cover: BTreeMap<String, Option<PathBuf>> = BTreeMap::new();
        let mut gained = 0usize;
        for &i in &idxs {
            let had = self.tracks[i].cover.is_some();
            if !had {
                let folder = self.tracks[i].folder.clone();
                if !folder_cover.contains_key(&folder) {
                    let cover = cover::find_sidecar(Path::new(&folder));
                    folder_cover.insert(folder.clone(), cover);
                }
                if let Some(c) = folder_cover.get(&folder).cloned().flatten() {
                    self.tracks[i].cover = Some(c);
                }
            }
            if self.tracks[i].cover.is_some() {
                gained += 1;
            }
        }
        gained
    }

    /// Cache a lazily resolved cover onto all tracks in the same folder.
    pub fn set_folder_cover(&mut self, folder: &str, cover: PathBuf) {
        for t in &mut self.tracks {
            if t.folder == folder {
                t.cover = Some(cover.clone());
            }
        }
    }

    fn ensure_root(&mut self, root: PathBuf) {
        // Avoid canonicalize during bulk import (can be slow on network / large trees).
        let root = root;
        if self.roots.iter().any(|r| paths_equal(r, &root)) {
            return;
        }
        // Drop roots that are children of the new root
        self.roots
            .retain(|r| !is_subpath(r, &root) || paths_equal(r, &root));
        // Skip if new root is under an existing root
        if self.roots.iter().any(|r| is_subpath(&root, r)) {
            return;
        }
        self.roots.push(root);
        self.roots.sort();
    }

    /// Re-apply natural order (also used after restoring a persisted library).
    /// Already-ordered libraries are left untouched so startup does not reshuffle.
    pub fn sort_tracks(&mut self) {
        if self
            .tracks
            .is_sorted_by(|a, b| track_ord(a, b).is_le())
        {
            return;
        }
        self.tracks.sort_by(track_ord);
        self.note_tracks_changed();
    }

    /// `blobs` is `search_text` for each track, already lowercased.
    /// Passing it avoids building that string again for every track.
    pub fn filtered_with(
        &self,
        query: &str,
        folder_filter: Option<&Path>,
        favorites_only: bool,
        blobs: Option<&[String]>,
    ) -> Vec<usize> {
        let q = query.trim().to_lowercase();
        // Albums that contain at least one starred track (for favorites view).
        let fav_albums: HashSet<String> = if favorites_only {
            self.tracks
                .iter()
                .filter(|t| t.rating >= 1)
                .map(|t| t.album_key())
                .collect()
        } else {
            HashSet::new()
        };
        self.tracks
            .iter()
            .enumerate()
            .filter(|(i, t)| {
                if favorites_only {
                    if t.rating < 1 && !fav_albums.contains(&t.album_key()) {
                        return false;
                    }
                }
                if let Some(folder) = folder_filter {
                    let tp = Path::new(&t.folder);
                    if !paths_equal(tp, folder) && !is_subpath(tp, folder) {
                        return false;
                    }
                }
                if q.is_empty() {
                    true
                } else if let Some(blobs) = blobs {
                    blobs.get(*i).is_some_and(|blob| blob.contains(&q))
                } else {
                    search_text(t).contains(&q)
                }
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Set rating for every track sharing the same album key as `idx`.
    pub fn set_album_rating(&mut self, idx: usize, stars: u8) -> usize {
        let Some(key) = self.tracks.get(idx).map(|t| t.album_key()) else {
            return 0;
        };
        let stars = stars.min(5);
        let mut n = 0;
        for t in &mut self.tracks {
            if t.album_key() == key {
                t.rating = stars;
                n += 1;
            }
        }
        if n > 0 {
            self.note_tracks_changed();
        }
        n
    }

    /// Folder tree under import roots (cached across frames).
    pub fn folder_tree(&mut self) -> &Vec<FolderNode> {
        if self.tree_cache.is_none() {
            self.tree_cache = Some(self.build_folder_tree());
        }
        self.tree_cache.as_ref().unwrap()
    }

    fn build_folder_tree(&self) -> Vec<FolderNode> {
        let mut roots_out: Vec<FolderNode> = self
            .roots
            .iter()
            .map(|r| FolderNode {
                name: r
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| r.to_string_lossy().into_owned()),
                path: r.clone(),
                children: BTreeMap::new(),
                track_count: 0,
            })
            .collect();

        for track in &self.tracks {
            let folder = PathBuf::from(&track.folder);
            let root_idx = self
                .roots
                .iter()
                .position(|r| paths_equal(r, &folder) || is_subpath(&folder, r));

            if let Some(ri) = root_idx {
                let root = &self.roots[ri];
                let rel = relative_components(&folder, root);
                let node = &mut roots_out[ri];
                node.track_count += 1;
                let mut cur = node;
                let mut acc = root.clone();
                for comp in rel {
                    acc = acc.join(&comp);
                    cur = cur.ensure_child(&comp, acc.clone());
                    cur.track_count += 1;
                }
            } else {
                let name = folder
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| folder.to_string_lossy().into_owned());
                if let Some(existing) = roots_out.iter_mut().find(|n| paths_equal(&n.path, &folder))
                {
                    existing.track_count += 1;
                } else {
                    roots_out.push(FolderNode {
                        name,
                        path: folder,
                        children: BTreeMap::new(),
                        track_count: 1,
                    });
                }
            }
        }

        roots_out.retain(|n| n.track_count > 0 || !n.children.is_empty());
        roots_out.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        roots_out
    }
}

pub(crate) fn is_audio_path(path: &Path) -> bool {
    is_audio(path)
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_EXT.iter().any(|x| x.eq_ignore_ascii_case(e)))
        .unwrap_or(false)
}

fn is_iso(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| ISO_EXT.iter().any(|x| x.eq_ignore_ascii_case(e)))
        .unwrap_or(false)
}

/// Fast path equality — string only, never touches the filesystem.
/// (`canonicalize` per call made every UI frame freeze on large libraries.)
fn paths_equal(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let a = a.to_string_lossy();
    let b = b.to_string_lossy();
    if a == b {
        return true;
    }
    // Windows paths are case-insensitive; also normalize slash style lightly.
    let norm = |s: &str| s.replace('/', "\\").to_lowercase();
    if cfg!(windows) {
        norm(&a) == norm(&b)
    } else {
        false
    }
}

/// True when `child` is `parent` or a folder inside it.
pub fn folder_contains(child: &Path, parent: &Path) -> bool {
    paths_equal(child, parent) || is_subpath(child, parent)
}

fn is_subpath(child: &Path, parent: &Path) -> bool {
    let child_s = child.to_string_lossy();
    let parent_s = parent.to_string_lossy();
    if child_s == parent_s {
        return true;
    }
    let prefix = if parent_s.ends_with(['/', '\\']) {
        parent_s.to_string()
    } else {
        format!("{parent_s}{}", std::path::MAIN_SEPARATOR)
    };
    child_s.starts_with(&prefix)
        || child_s.to_lowercase().starts_with(&prefix.to_lowercase())
}

/// Lowercased `title artist album folder`, same text the playlist search has always used.
pub fn search_text(track: &Track) -> String {
    format!(
        "{} {} {} {}",
        track.title, track.artist, track.album, track.folder
    )
    .to_lowercase()
}

fn track_ord(a: &Track, b: &Track) -> std::cmp::Ordering {
    natural_cmp(&a.folder, &b.folder)
        // ISO tracks carry real titles, so sorting by title would be
        // alphabetical. Order them by (area, track number) instead, which also
        // keeps the stereo area ahead of the multichannel one.
        .then_with(|| match (sacd_pos(&a.path), sacd_pos(&b.path)) {
            (Some(x), Some(y)) => x.cmp(&y),
            _ => std::cmp::Ordering::Equal,
        })
        // Within a folder, keep the album's filename track order. Embedded
        // tags are applied later asynchronously; sorting by artist/title would
        // scramble a compilation or an album whose titles are arbitrary.
        .then_with(|| {
            let af = a.path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let bf = b.path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            natural_cmp(af, bf)
        })
        .then_with(|| natural_cmp(&a.artist, &b.artist))
        .then_with(|| natural_cmp(&a.title, &b.title))
        .then_with(|| a.path.cmp(&b.path))
}

/// `(area_slot, track)` for a `…iso|SACD|area|track` encoded path.
fn sacd_pos(path: &std::path::Path) -> Option<(u8, u8)> {
    let s = path.to_string_lossy();
    let (_, tail) = s.split_once("|SACD|")?;
    let mut it = tail.split('|');
    let area = it.next()?.parse().ok()?;
    let track = it.next()?.parse().ok()?;
    Some((area, track))
}

/// Natural order: `"track2"` < `"track10"`, not lexicographic `"track10"` < `"track2"`.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut a_chars = a.chars().peekable();
    let mut b_chars = b.chars().peekable();
    loop {
        match (a_chars.peek().copied(), b_chars.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                // Consume full digit runs and compare as integers (leading zeros ignored for value).
                let mut anum: u64 = 0;
                let mut alen: usize = 0;
                while let Some(c) = a_chars.peek().copied() {
                    if !c.is_ascii_digit() {
                        break;
                    }
                    anum = anum.saturating_mul(10).saturating_add((c as u8 - b'0') as u64);
                    alen += 1;
                    a_chars.next();
                }
                let mut bnum: u64 = 0;
                let mut blen: usize = 0;
                while let Some(c) = b_chars.peek().copied() {
                    if !c.is_ascii_digit() {
                        break;
                    }
                    bnum = bnum.saturating_mul(10).saturating_add((c as u8 - b'0') as u64);
                    blen += 1;
                    b_chars.next();
                }
                match anum.cmp(&bnum) {
                    std::cmp::Ordering::Equal => {
                        // Same value: shorter digit run (fewer leading zeros) first.
                        match alen.cmp(&blen) {
                            std::cmp::Ordering::Equal => {}
                            o => return o,
                        }
                    }
                    o => return o,
                }
            }
            (Some(ac), Some(bc)) => {
                let ao = ac.to_lowercase().cmp(bc.to_lowercase());
                a_chars.next();
                b_chars.next();
                if ao != std::cmp::Ordering::Equal {
                    return ao;
                }
            }
        }
    }
}

fn relative_components(folder: &Path, root: &Path) -> Vec<String> {
    let folder_s = folder.to_string_lossy();
    let root_s = root.to_string_lossy();
    if folder_s == root_s {
        return Vec::new();
    }
    let rest = if let Ok(r) = folder.strip_prefix(root) {
        r.to_path_buf()
    } else {
        // fallback string strip
        let prefix = if root_s.ends_with(['/', '\\']) {
            root_s.to_string()
        } else {
            format!("{root_s}{}", std::path::MAIN_SEPARATOR)
        };
        let s = folder_s
            .strip_prefix(&prefix)
            .or_else(|| {
                folder_s
                    .to_lowercase()
                    .strip_prefix(&prefix.to_lowercase())
                    .map(|_| &folder_s[prefix.len()..])
            })
            .unwrap_or("");
        PathBuf::from(s)
    };
    rest.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(folder: &str, title: &str, artist: &str, album: &str) -> Track {
        let mut track = Track::from_path(PathBuf::from(format!("{folder}/{title}.flac")));
        track.folder = folder.to_string();
        track.title = title.to_string();
        track.artist = artist.to_string();
        track.album = album.to_string();
        track
    }

    #[test]
    fn search_text_spans_artist_and_album() {
        let track = named("D:/a", "Come Together", "The Beatles", "Abbey Road");
        assert!(search_text(&track).contains("beatles abbey"));
    }

    #[test]
    fn filtered_with_uses_cached_blob() {
        let mut lib = Library::default();
        lib.tracks
            .push(named("D:/a", "Come Together", "The Beatles", "Abbey Road"));
        lib.tracks.push(named("D:/b", "Other", "Someone", "Else"));
        let blobs: Vec<String> = lib.tracks.iter().map(search_text).collect();
        let hit = lib.filtered_with("BEATLES", None, false, Some(&blobs));
        assert_eq!(hit, vec![0]);
        assert!(lib
            .filtered_with("no-such-track", None, false, Some(&blobs))
            .is_empty());
    }

    #[test]
    fn sort_leaves_an_ordered_library_alone() {
        let mut lib = Library::default();
        lib.tracks
            .push(named("D:/a", "Track 10", "X", "Y"));
        lib.tracks.push(named("D:/a", "Track 2", "X", "Y"));
        lib.sort_tracks();
        assert_eq!(lib.tracks[0].title, "Track 2");
        let gen = lib.generation();
        lib.sort_tracks();
        assert_eq!(lib.generation(), gen);
        assert_eq!(lib.tracks[0].title, "Track 2");
        assert_eq!(lib.tracks[1].title, "Track 10");
    }

    #[test]
    fn sacd_pos_keeps_numeric_track_order() {
        use std::path::Path;
        assert_eq!(sacd_pos(Path::new("X.iso|SACD|0|2")), Some((0, 2)));
        assert_eq!(sacd_pos(Path::new("X.iso|SACD|0|10")), Some((0, 10)));
        assert_eq!(sacd_pos(Path::new("X.iso|SACD|1|3")), Some((1, 3)));
        assert_eq!(sacd_pos(Path::new("song.flac")), None);
        // Track 10 must sort after track 2, and stereo before multichannel.
        assert!(sacd_pos(Path::new("X.iso|SACD|0|2")) < sacd_pos(Path::new("X.iso|SACD|0|10")));
        assert!(sacd_pos(Path::new("X.iso|SACD|0|10")) < sacd_pos(Path::new("X.iso|SACD|1|1")));
    }

    #[test]
    fn filename_track_prefix_is_not_an_artist() {
        assert_eq!(split_artist_title("01 - Wildfire"), ("".into(), "Wildfire".into()));
        assert_eq!(split_artist_title("1-Paper Airplane"), ("".into(), "Paper Airplane".into()));
        assert_eq!(split_artist_title("05-Soldiers"), ("".into(), "Soldiers".into()));
        assert_eq!(split_artist_title("01. Song Title"), ("".into(), "Song Title".into()));
        assert_eq!(split_artist_title("7 Years"), ("".into(), "7 Years".into()));
        assert_eq!(split_artist_title("24K Magic"), ("".into(), "24K Magic".into()));
    }

    #[test]
    fn artist_title_filename_separator_still_works() {
        assert_eq!(
            split_artist_title("John Mayer - Wildfire"),
            ("John Mayer".into(), "Wildfire".into())
        );
        assert_eq!(
            split_artist_title("01 - John Mayer - Wildfire"),
            ("John Mayer".into(), "Wildfire".into())
        );
    }

    #[test]
    fn sort_keeps_filename_order_after_tag_titles_arrive() {
        let mut a = Track::from_path(PathBuf::from("D:/a/01 - Zeta.flac"));
        a.title = "Zeta".into();
        a.artist = "Same Artist".into();
        a.folder = "D:/a".into();
        let mut b = Track::from_path(PathBuf::from("D:/a/02 - Alpha.flac"));
        b.title = "Alpha".into();
        b.artist = "Same Artist".into();
        b.folder = "D:/a".into();
        let mut lib = Library::default();
        lib.tracks = vec![b, a];
        lib.sort_tracks();
        assert_eq!(lib.tracks[0].title, "Zeta");
        assert_eq!(lib.tracks[1].title, "Alpha");
    }

    #[test]
    fn merge_imported_skips_existing_and_adds_roots() {
        let mut lib = Library::default();
        lib.roots.push(PathBuf::from("D:/music"));
        lib.tracks.push(named("D:/music", "One", "A", "B"));
        let mut incoming = Library::default();
        incoming.roots.push(PathBuf::from("D:/music"));
        incoming.roots.push(PathBuf::from("E:/more"));
        incoming.tracks.push(named("D:/music", "One", "A", "B"));
        incoming.tracks.push(named("E:/more", "Two", "A", "B"));
        let (tracks, roots) = lib.merge_imported(incoming);
        assert_eq!(tracks, 1);
        assert_eq!(roots, 1);
        assert_eq!(lib.tracks.len(), 2);
        assert_eq!(
            lib.roots,
            vec![PathBuf::from("D:/music"), PathBuf::from("E:/more")]
        );
    }
}
