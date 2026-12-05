//! Album art: sidecar / embedded / online (iTunes → Deezer) resolved lazily.

use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

const SIDE_CAR_NAMES: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "front.jpg",
    "front.jpeg",
    "front.png",
    "album.jpg",
    "album.jpeg",
    "album.png",
    "AlbumArt.jpg",
    "AlbumArtSmall.jpg",
    "AlbumArt_{Large}.jpg",
    "AlbumArt_{Small}.jpg",
    "Folder.jpg",
    "Cover.jpg",
    "Front.jpg",
    // Extra case / ext variants (NAS / case-sensitive SMB mounts).
    "Cover.JPG",
    "Cover.JPEG",
    "Cover.PNG",
    "FOLDER.JPG",
    "cover.JPG",
];

/// Preferred basename stems (lowercase), ranked for `read_dir` matching.
const SIDE_CAR_STEMS: &[&str] = &[
    "cover",
    "folder",
    "front",
    "album",
    "albumart",
    "albumartsmall",
    "albumart_{large}",
    "albumart_{small}",
];

fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "gif"
    )
}

/// Fast path for import: known filenames via `is_file` (no directory scan, no decode).
pub fn find_sidecar_fast(folder: &Path) -> Option<PathBuf> {
    for name in SIDE_CAR_NAMES {
        let p = folder.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    // Case-insensitive / odd naming (Cover.JPG on case-sensitive mounts, "Cover 1.jpg").
    find_sidecar_in_dir(folder)
}

fn sidecar_rank(name_lower: &str) -> Option<u8> {
    let stem = name_lower
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(name_lower);
    for (i, want) in SIDE_CAR_STEMS.iter().enumerate() {
        if stem == *want {
            return Some(i as u8);
        }
    }
    // Loose: "cover.jpg", "Album Cover.png", "folder-front.webp"
    if stem.starts_with("albumart") {
        return Some(20);
    }
    if stem.contains("cover") {
        return Some(30);
    }
    if stem.contains("folder") {
        return Some(40);
    }
    if stem.contains("front") {
        return Some(50);
    }
    if stem.contains("album") {
        return Some(60);
    }
    None
}

fn find_sidecar_in_dir(folder: &Path) -> Option<PathBuf> {
    let rd = fs::read_dir(folder).ok()?;
    let mut best: Option<(u8, PathBuf)> = None;
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
        if !is_image_ext(ext) {
            continue;
        }
        // Lossy is OK for ranking; Windows stores names as UTF-16 so Chinese paths work.
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let Some(rank) = sidecar_rank(&name) else {
            continue;
        };
        if best.as_ref().map(|(r, _)| *r).unwrap_or(u8::MAX) > rank {
            best = Some((rank, p));
        }
    }
    best.map(|(_, p)| p)
}

/// Broader sidecar search (may `read_dir`) — also walks 1–2 parents for multi-disc layouts
/// where `Cover.jpg` lives in the album root while tracks sit in `CD1/` etc.
pub fn find_sidecar(folder: &Path) -> Option<PathBuf> {
    if let Some(p) = find_sidecar_fast(folder) {
        return Some(p);
    }
    let mut cur = folder.to_path_buf();
    for _ in 0..2 {
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Some(p) = find_sidecar_fast(parent) {
            return Some(p);
        }
        cur = parent.to_path_buf();
    }
    None
}

/// Lazy full resolve: sidecar → embedded → online search (saved as `cover.jpg`).
pub fn resolve_cover_lazy(
    track_path: &Path,
    folder: &Path,
    artist: &str,
    album: &str,
) -> Option<PathBuf> {
    let folder = if folder.as_os_str().is_empty() {
        track_path.parent()?
    } else {
        folder
    };
    if let Some(p) = find_sidecar(folder) {
        return Some(p);
    }
    // Parent of the audio file (in case `folder` string drifted from the real parent).
    if let Some(parent) = track_path.parent() {
        if parent != folder {
            if let Some(p) = find_sidecar(parent) {
                return Some(p);
            }
        }
    }
    if let Some(p) = extract_embedded_to_cache(track_path, folder).ok().flatten() {
        return Some(p);
    }
    fetch_online_cover(folder, artist, album).ok().flatten()
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(20))
        .user_agent("HiFiPlayer/0.1 (cover; https://github.com/myddgithub/mypy)")
        .build()
}

fn online_miss_path(folder: &Path) -> PathBuf {
    let key = path_hash(folder);
    cache_root().join(format!("{key:016x}.online_miss"))
}

/// Search iTunes / Deezer and write `cover.jpg` into the album folder when possible.
fn fetch_online_cover(folder: &Path, artist: &str, album: &str) -> Result<Option<PathBuf>> {
    let artist = artist.trim();
    let album = album.trim();
    let folder_name = folder
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();
    let album_q = if album.is_empty() { folder_name } else { album };
    if artist.is_empty() && album_q.is_empty() {
        return Ok(None);
    }

    let miss = online_miss_path(folder);
    if miss.is_file() {
        return Ok(None);
    }

    let agent = http_agent();
    let art_url = itunes_cover_url(&agent, artist, album_q)
        .or_else(|| deezer_cover_url(&agent, artist, album_q));
    let Some(url) = art_url else {
        let _ = fs::create_dir_all(cache_root());
        let _ = fs::write(&miss, b"0");
        return Ok(None);
    };

    let bytes = download_image_bytes(&agent, &url)?;
    if bytes.len() < 256 {
        return Ok(None);
    }
    let ext = guess_image_ext(&bytes, &url);

    // Prefer writing into the album folder so sidecars work next time.
    let folder_out = folder.join(format!("cover.{ext}"));
    if write_bytes_atomic(&folder_out, &bytes).is_ok() {
        let _ = fs::remove_file(&miss);
        return Ok(Some(folder_out));
    }

    // Read-only / network folder: keep a cache copy.
    let dir = cache_root();
    fs::create_dir_all(&dir)?;
    let cached = dir.join(format!("{:016x}.online.{ext}", path_hash(folder)));
    write_bytes_atomic(&cached, &bytes)?;
    let _ = fs::remove_file(&miss);
    Ok(Some(cached))
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("bin")
    ));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all().ok();
    }
    if fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    fs::copy(&tmp, path)?;
    let _ = fs::remove_file(&tmp);
    Ok(())
}

fn download_image_bytes(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>> {
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| anyhow!("cover download: {e}"))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| anyhow!("cover read: {e}"))?;
    Ok(bytes)
}

fn guess_image_ext(bytes: &[u8], url: &str) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return "png";
    }
    if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "webp";
    }
    let lower = url.to_ascii_lowercase();
    if lower.contains(".png") {
        "png"
    } else if lower.contains(".webp") {
        "webp"
    } else {
        "jpg"
    }
}

#[derive(Deserialize)]
struct ItunesSearch {
    results: Vec<ItunesAlbum>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItunesAlbum {
    #[serde(default)]
    collection_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    artwork_url100: Option<String>,
}

fn itunes_cover_url(agent: &ureq::Agent, artist: &str, album: &str) -> Option<String> {
    let term = if artist.is_empty() {
        album.to_string()
    } else if album.is_empty() {
        artist.to_string()
    } else {
        format!("{artist} {album}")
    };
    let url = format!(
        "https://itunes.apple.com/search?term={}&entity=album&limit=8",
        urlencoding::encode(term.trim())
    );
    let parsed: ItunesSearch = agent.get(&url).call().ok()?.into_json().ok()?;
    let album_l = album.to_lowercase();
    let artist_l = artist.to_lowercase();
    let mut best: Option<(i32, String)> = None;
    for r in parsed.results {
        let Some(art) = r.artwork_url100.as_deref() else {
            continue;
        };
        let mut score = 0;
        let c = r.collection_name.to_lowercase();
        let a = r.artist_name.to_lowercase();
        if !album_l.is_empty() && c.contains(&album_l) {
            score += 3;
        }
        if !artist_l.is_empty() && a.contains(&artist_l) {
            score += 2;
        }
        if score == 0 && (album_l.is_empty() || artist_l.is_empty()) {
            score = 1; // weak match when metadata is sparse
        }
        if score == 0 {
            continue;
        }
        // Request a larger artwork than the 100px thumbnail.
        let hi = art
            .replace("100x100bb", "600x600bb")
            .replace("100x100", "600x600");
        if best.as_ref().map(|(s, _)| *s).unwrap_or(0) < score {
            best = Some((score, hi));
        }
    }
    best.map(|(_, u)| u)
}

#[derive(Deserialize)]
struct DeezerSearch {
    data: Vec<DeezerAlbum>,
}

#[derive(Deserialize)]
struct DeezerAlbum {
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: Option<DeezerArtist>,
    #[serde(default)]
    cover_xl: Option<String>,
    #[serde(default)]
    cover_big: Option<String>,
    #[serde(default)]
    cover_medium: Option<String>,
}

#[derive(Deserialize)]
struct DeezerArtist {
    #[serde(default)]
    name: String,
}

fn deezer_cover_url(agent: &ureq::Agent, artist: &str, album: &str) -> Option<String> {
    let q = if artist.is_empty() {
        album.to_string()
    } else if album.is_empty() {
        artist.to_string()
    } else {
        format!("artist:\"{artist}\" album:\"{album}\"")
    };
    let url = format!(
        "https://api.deezer.com/search/album?q={}&limit=8",
        urlencoding::encode(q.trim())
    );
    let parsed: DeezerSearch = agent.get(&url).call().ok()?.into_json().ok()?;
    let album_l = album.to_lowercase();
    let artist_l = artist.to_lowercase();
    let mut best: Option<(i32, String)> = None;
    for r in parsed.data {
        let art = r
            .cover_xl
            .or(r.cover_big)
            .or(r.cover_medium)
            .filter(|s| !s.is_empty());
        let Some(art) = art else { continue };
        let mut score = 0;
        if !album_l.is_empty() && r.title.to_lowercase().contains(&album_l) {
            score += 3;
        }
        let an = r.artist.as_ref().map(|a| a.name.as_str()).unwrap_or("");
        if !artist_l.is_empty() && an.to_lowercase().contains(&artist_l) {
            score += 2;
        }
        if score == 0 && (album_l.is_empty() || artist_l.is_empty()) {
            score = 1;
        }
        if score == 0 {
            continue;
        }
        if best.as_ref().map(|(s, _)| *s).unwrap_or(0) < score {
            best = Some((score, art));
        }
    }
    best.map(|(_, u)| u)
}

fn cache_root() -> PathBuf {
    std::env::temp_dir().join("hifi_player_covers")
}

fn path_hash(path: &Path) -> u64 {
    let mut h = DefaultHasher::new();
    path.to_string_lossy().hash(&mut h);
    h.finish()
}

fn extract_embedded_to_cache(track_path: &Path, folder: &Path) -> Result<Option<PathBuf>> {
    let key = path_hash(folder);
    let dir = cache_root();
    fs::create_dir_all(&dir)?;
    let cached = dir.join(format!("{key:016x}.bin"));
    let meta = dir.join(format!("{key:016x}.ext"));
    if cached.is_file() && meta.is_file() {
        return Ok(Some(cached));
    }
    // Negative cache: skip re-probing empty albums for a while
    let miss = dir.join(format!("{key:016x}.miss"));
    if miss.is_file() {
        return Ok(None);
    }

    let Some((bytes, ext)) = read_embedded_visual(track_path)? else {
        let _ = fs::write(&miss, b"0");
        return Ok(None);
    };
    let out = dir.join(format!("{key:016x}.bin"));
    {
        let mut f = File::create(&out)?;
        f.write_all(&bytes)?;
    }
    fs::write(&meta, ext)?;
    let _ = fs::remove_file(&miss);
    Ok(Some(out))
}

fn read_embedded_visual(path: &Path) -> Result<Option<(Vec<u8>, String)>> {
    let file = File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| anyhow!("probe: {e}"))?;

    if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current()) {
        if let Some(v) = rev.visuals().iter().find(|v| !v.data.is_empty()) {
            return Ok(Some((v.data.to_vec(), media_type_ext(&v.media_type))));
        }
    }
    if let Some(rev) = probed.format.metadata().current() {
        if let Some(v) = rev.visuals().iter().find(|v| !v.data.is_empty()) {
            return Ok(Some((v.data.to_vec(), media_type_ext(&v.media_type))));
        }
    }
    Ok(None)
}

fn media_type_ext(mt: &str) -> String {
    match mt.to_lowercase().as_str() {
        t if t.contains("png") => "png".into(),
        t if t.contains("webp") => "webp".into(),
        t if t.contains("bmp") => "bmp".into(),
        _ => "jpg".into(),
    }
}

pub fn load_color_image(path: &Path) -> Result<egui::ColorImage> {
    // Prefer path-based open (decoder can seek); fall back to reading all bytes.
    let img = match image::ImageReader::open(path) {
        Ok(reader) => reader
            .with_guessed_format()
            .ok()
            .and_then(|r| r.decode().ok()),
        Err(_) => None,
    }
    .or_else(|| {
        let bytes = fs::read(path).ok()?;
        image::load_from_memory(&bytes).ok().or_else(|| {
            image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .ok()?
                .decode()
                .ok()
        })
    })
    .ok_or_else(|| anyhow!("image decode failed: {}", path.display()))?
    .into_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let pixels = img.into_raw();
    Ok(egui::ColorImage::from_rgba_unmultiplied(size, &pixels))
}

use egui;
