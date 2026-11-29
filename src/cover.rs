//! Auto-discover album art: folder sidecar images, then embedded metadata visuals.

use anyhow::{anyhow, Result};
use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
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
];

/// Resolve cover for a track: sidecar in folder first, else embedded art cached to disk.
pub fn resolve_cover(track_path: &Path) -> Option<PathBuf> {
    let folder = track_path.parent()?;
    if let Some(p) = find_sidecar(folder) {
        return Some(p);
    }
    extract_embedded_to_cache(track_path, folder).ok().flatten()
}

pub fn find_sidecar(folder: &Path) -> Option<PathBuf> {
    for name in SIDE_CAR_NAMES {
        let p = folder.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    // Any image named like *cover* / *front* / *folder*
    if let Ok(rd) = fs::read_dir(folder) {
        let mut candidates: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .filter(|p| {
                let name = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                let ext = p
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "bmp")
                    && (name.contains("cover")
                        || name.contains("folder")
                        || name.contains("front")
                        || name.contains("album")
                        || name.starts_with("albumart"))
            })
            .collect();
        candidates.sort();
        if let Some(p) = candidates.into_iter().next() {
            return Some(p);
        }
    }
    None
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
    // Prefer folder-level cache so one extract serves the album.
    let cached_jpg = dir.join(format!("{key:016x}.bin"));
    let meta = dir.join(format!("{key:016x}.ext"));
    if cached_jpg.is_file() && meta.is_file() {
        return Ok(Some(cached_jpg));
    }

    let Some((bytes, ext)) = read_embedded_visual(track_path)? else {
        return Ok(None);
    };
    let out = dir.join(format!("{key:016x}.bin"));
    {
        let mut f = File::create(&out)?;
        f.write_all(&bytes)?;
    }
    fs::write(&meta, ext)?;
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
            let ext = media_type_ext(&v.media_type);
            return Ok(Some((v.data.to_vec(), ext)));
        }
    }
    if let Some(rev) = probed.format.metadata().current() {
        if let Some(v) = rev.visuals().iter().find(|v| !v.data.is_empty()) {
            let ext = media_type_ext(&v.media_type);
            return Ok(Some((v.data.to_vec(), ext)));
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

/// Load cover image bytes into an egui ColorImage (RGB).
pub fn load_color_image(path: &Path) -> Result<egui::ColorImage> {
    let bytes = fs::read(path)?;
    // Cached embedded files are raw image bytes (.bin); sidecars use normal extensions.
    let img = image::load_from_memory(&bytes)
        .or_else(|_| image::open(path))
        .map_err(|e| anyhow!("image decode: {e}"))?
        .into_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let pixels = img.into_raw();
    Ok(egui::ColorImage::from_rgba_unmultiplied(size, &pixels))
}

use egui;
