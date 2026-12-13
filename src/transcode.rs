//! Fallback decoding for formats symphonia cannot read (WMA, WavPack, APE, …).
//!
//! The player's native decoders cover the common lossless/lossy set. Anything
//! else is transcoded once with ffmpeg into the app cache and then played as
//! WAV, so seeking and analysis keep working on the converted file.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Extensions symphonia (or the built-in DSD path) already handles.
const NATIVE_EXTS: &[&str] = &[
    "wav", "flac", "mp3", "ogg", "opus", "m4a", "aac", "aiff", "aif", "caf", "mkv", "dsf", "dff",
    "dsdiff",
];

/// Formats we transcode when ffmpeg is available.
pub const FFMPEG_EXTS: &[&str] = &["wma", "wv", "ape", "tta", "mpc", "ofr", "spx"];

pub fn has_native_decoder(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    NATIVE_EXTS.contains(&ext.as_str())
}

pub fn needs_ffmpeg(path: &Path) -> bool {
    !has_native_decoder(path)
}

fn hidden(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
}

/// Locate ffmpeg: PATH first, then the usual Windows install locations.
pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("FFMPEG") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let names = ["ffmpeg", "ffmpeg.exe"];
    for name in names {
        if let Ok(out) = Command::new(name).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status() {
            if out.success() {
                return Some(PathBuf::from(name));
            }
        }
    }
    for cand in [
        r"C:\ffmpeg\bin\ffmpeg.exe",
        r"C:\Program Files\ffmpeg\bin\ffmpeg.exe",
        r"C:\Program Files (x86)\ffmpeg\bin\ffmpeg.exe",
    ] {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn cache_file(path: &Path) -> PathBuf {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(&mut h);
        if let Ok(t) = meta.modified() {
            t.hash(&mut h);
        }
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "audio".into());
    let safe: String = stem
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '(' | ')'))
        .take(40)
        .collect();
    crate::persist::data_dir()
        .join("transcoded")
        .join(format!("{safe}-{:016x}.wav", h.finish()))
}

/// Return a file symphonia can open: the original when native, otherwise a
/// cached WAV transcode.
pub fn ensure_playable(path: &Path) -> Result<PathBuf, String> {
    if has_native_decoder(path) {
        return Ok(path.to_path_buf());
    }
    let out = cache_file(path);
    if out.is_file() && std::fs::metadata(&out).map(|m| m.len() > 44).unwrap_or(false) {
        return Ok(out);
    }
    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        format!(
            "{} needs ffmpeg for playback, but ffmpeg was not found (install it or set FFMPEG).",
            path.display()
        )
    })?;
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let tmp = out.with_extension("part.wav");
    let mut cmd = Command::new(&ffmpeg);
    cmd.arg("-nostdin")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-i")
        .arg(path)
        .arg("-map")
        .arg("0:a:0")
        .arg("-vn")
        .arg("-ac")
        .arg("2")
        .arg("-c:a")
        .arg("pcm_s24le")
        .arg("-f")
        .arg("wav")
        .arg(&tmp);
    hidden(&mut cmd);
    let status = cmd
        .status()
        .map_err(|e| format!("run ffmpeg: {e}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("ffmpeg could not decode {}", path.display()));
    }
    std::fs::rename(&tmp, &out).map_err(|e| format!("rename transcode: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs ffmpeg and CHIFI_WMA_TEST=<path to a .wma>"]
    fn wma_transcode_roundtrip() {
        let src = std::env::var("CHIFI_WMA_TEST").expect("CHIFI_WMA_TEST");
        let wav = ensure_playable(Path::new(&src)).expect("transcode");
        assert!(wav.is_file());
        let decoded = crate::engine::decoder::decode_file(&wav, 44_100).expect("decode");
        assert!(decoded.samples.len() > 10_000);
    }

    #[test]
    fn native_formats_are_not_transcoded() {
        for name in ["a.flac", "b.mp3", "c.wav", "d.dsf", "e.m4a"] {
            assert!(has_native_decoder(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn fallback_formats_are_transcoded() {
        for name in ["a.wma", "b.wv", "c.ape", "d.tta"] {
            assert!(!has_native_decoder(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn cache_keys_follow_the_source() {
        let a = cache_file(Path::new("C:/music/a.wma"));
        let b = cache_file(Path::new("C:/music/b.wma"));
        assert_ne!(a, b);
        assert!(a.extension().is_some_and(|e| e == "wav"));
    }
}
