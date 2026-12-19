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

/// Output container for a playlist conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvertFormat {
    Flac,
    Wav,
    Mp3,
    M4a,
    Ogg,
}

impl ConvertFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Ogg => "ogg",
        }
    }

    pub fn lossy(self) -> bool {
        matches!(self, Self::Mp3 | Self::M4a | Self::Ogg)
    }
}

/// One playlist row to convert. CUE rows carry the track range.
#[derive(Clone, Debug)]
pub struct ConvertSource {
    pub path: PathBuf,
    pub start_secs: Option<f64>,
    pub end_secs: Option<f64>,
    pub artist: String,
    pub title: String,
    pub sample_rate_hz: u32,
}

#[derive(Clone, Debug)]
pub struct ConvertSpec {
    pub format: ConvertFormat,
    /// `None` keeps the source sample rate.
    pub sample_rate: Option<u32>,
    /// `None` keeps the source channel count. DSD and SACD decode to stereo.
    pub channels: Option<u8>,
    /// PCM bit depth for FLAC/WAV: 16, 24 or 32.
    pub bit_depth: u8,
    /// Lossy bitrate in kbps.
    pub bitrate_kbps: u16,
}

/// `title+artist`, the query used for a Google search.
pub fn search_query(title: &str, artist: &str) -> String {
    let title = title.trim();
    let artist = artist.trim();
    match (title.is_empty(), artist.is_empty()) {
        (false, false) => format!("{title}+{artist}"),
        (false, true) => title.to_string(),
        (true, false) => artist.to_string(),
        (true, true) => String::new(),
    }
}

pub fn google_search_url(title: &str, artist: &str) -> String {
    let title = title.trim();
    let artist = artist.trim();
    let query = match (title.is_empty(), artist.is_empty()) {
        (false, false) => format!(
            "{}+{}",
            urlencoding::encode(title),
            urlencoding::encode(artist)
        ),
        (false, true) => urlencoding::encode(title).into_owned(),
        (true, false) => urlencoding::encode(artist).into_owned(),
        (true, true) => String::new(),
    };
    format!("https://www.google.com/search?q={query}")
}

/// File name from the playlist artist and title.
pub fn output_stem(artist: &str, title: &str) -> String {
    let artist = sanitize_name(artist);
    let title = sanitize_name(title);
    let stem = match (artist.is_empty(), title.is_empty()) {
        (false, false) => format!("{artist} - {title}"),
        (false, true) => artist,
        (true, false) => title,
        (true, true) => "track".into(),
    };
    stem.chars().take(120).collect()
}

fn sanitize_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.trim_matches('.').trim().to_string()
}

/// First free `stem.ext`, then `stem (2).ext`, in `dir`.
pub fn unique_output_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 2..1000 {
        let path = dir.join(format!("{stem} ({n}).{ext}"));
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("{stem} ({}).{ext}", std::process::id()))
}

/// Convert one source into `dest`. Uses ffmpeg, and the player decoder for SACD.
pub fn convert_source(
    ffmpeg: &Path,
    source: &ConvertSource,
    spec: &ConvertSpec,
    dest: &Path,
) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let tmp = dest.with_extension(format!("part.{}", spec.format.ext()));
    let _ = std::fs::remove_file(&tmp);
    let decoded_wav = if needs_player_decode(&source.path) {
        Some(decode_to_temp_wav(source, spec)?)
    } else {
        None
    };
    let input = decoded_wav.as_deref().unwrap_or(source.path.as_path());
    let range = if decoded_wav.is_some() {
        (None, None)
    } else {
        (source.start_secs, source.end_secs)
    };
    let result = run_ffmpeg(ffmpeg, input, range, source, spec, &tmp);
    if let Some(wav) = decoded_wav {
        let _ = std::fs::remove_file(wav);
    }
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("rename {}: {e}", dest.display()))?;
    Ok(())
}

fn needs_player_decode(path: &Path) -> bool {
    crate::engine::dsd::parse_sacd_path(path).is_some()
}

fn decode_to_temp_wav(source: &ConvertSource, spec: &ConvertSpec) -> Result<PathBuf, String> {
    let rate = spec
        .sample_rate
        .or((source.sample_rate_hz > 0).then_some(source.sample_rate_hz))
        .unwrap_or(88_200);
    let decoded = crate::engine::decoder::decode_file(&source.path, rate)
        .map_err(|e| format!("decode {}: {e:#}", source.path.display()))?;
    let dir = crate::persist::data_dir().join("convert");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let wav = dir.join(format!(
        "sacd-{}-{}.wav",
        std::process::id(),
        source.title.chars().take(12).collect::<String>()
    ));
    write_stereo_wav(&wav, decoded.sample_rate, &decoded.samples)?;
    Ok(wav)
}

fn run_ffmpeg(
    ffmpeg: &Path,
    input: &Path,
    range: (Option<f64>, Option<f64>),
    source: &ConvertSource,
    spec: &ConvertSpec,
    dest: &Path,
) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.arg("-nostdin")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-i")
        .arg(input);
    if let Some(start) = range.0 {
        cmd.arg("-ss").arg(format!("{start:.3}"));
    }
    match range {
        (Some(start), Some(end)) => {
            cmd.arg("-t").arg(format!("{:.3}", (end - start).max(0.0)));
        }
        (None, Some(end)) => {
            cmd.arg("-to").arg(format!("{end:.3}"));
        }
        _ => {}
    }
    cmd.arg("-map").arg("0:a:0").arg("-vn");
    if let Some(rate) = spec.sample_rate {
        cmd.arg("-ar").arg(rate.to_string());
    }
    if let Some(channels) = spec.channels {
        cmd.arg("-ac").arg(channels.to_string());
    }
    match spec.format {
        ConvertFormat::Wav => {
            let codec = match spec.bit_depth {
                16 => "pcm_s16le",
                32 => "pcm_f32le",
                _ => "pcm_s24le",
            };
            cmd.arg("-c:a").arg(codec);
        }
        ConvertFormat::Flac => {
            cmd.arg("-c:a").arg("flac");
            cmd.arg("-sample_fmt")
                .arg(if spec.bit_depth <= 16 { "s16" } else { "s32" });
        }
        ConvertFormat::Mp3 => {
            cmd.arg("-c:a")
                .arg("libmp3lame")
                .arg("-b:a")
                .arg(format!("{}k", spec.bitrate_kbps));
        }
        ConvertFormat::M4a => {
            cmd.arg("-c:a")
                .arg("aac")
                .arg("-b:a")
                .arg(format!("{}k", spec.bitrate_kbps));
        }
        ConvertFormat::Ogg => {
            cmd.arg("-c:a")
                .arg("libvorbis")
                .arg("-b:a")
                .arg(format!("{}k", spec.bitrate_kbps));
        }
    }
    let title = source.title.trim();
    let artist = source.artist.trim();
    if !title.is_empty() {
        cmd.arg("-metadata").arg(format!("title={title}"));
    }
    if !artist.is_empty() {
        cmd.arg("-metadata").arg(format!("artist={artist}"));
    }
    cmd.arg(dest);
    hidden(&mut cmd);
    let output = cmd
        .output()
        .map_err(|e| format!("run ffmpeg: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let err = err.trim();
        return Err(if err.is_empty() {
            format!("ffmpeg could not convert {}", source.path.display())
        } else {
            err.to_string()
        });
    }
    Ok(())
}

fn write_stereo_wav(path: &Path, sample_rate: u32, samples: &[f32]) -> Result<(), String> {
    let data_bytes = (samples.len() * 4) as u32;
    let mut bytes = Vec::with_capacity(44 + samples.len() * 4);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 8).to_le_bytes());
    bytes.extend_from_slice(&8u16.to_le_bytes());
    bytes.extend_from_slice(&32u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))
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

    #[test]
    fn search_query_is_title_then_artist() {
        assert_eq!(search_query("夜曲", "周杰伦"), "夜曲+周杰伦");
        assert_eq!(search_query(" 夜曲 ", ""), "夜曲");
        let url = google_search_url("夜曲", "周杰伦");
        assert!(url.starts_with("https://www.google.com/search?q="));
        assert!(url.contains('+'));
        assert!(url.contains("%"));
    }

    #[test]
    fn output_name_uses_artist_and_title() {
        assert_eq!(output_stem("周杰伦", "夜曲"), "周杰伦 - 夜曲");
        assert_eq!(output_stem("A/B", "C:D"), "A B - C D");
        assert_eq!(output_stem("", ""), "track");
    }

    #[test]
    fn ffmpeg_converts_and_names_from_tags() {
        let Some(ffmpeg) = find_ffmpeg() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("chifi-convert-run-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("source.wav");
        let samples = vec![0.0f32; 4800 * 2];
        write_stereo_wav(&src, 48_000, &samples).unwrap();
        let source = ConvertSource {
            path: src,
            start_secs: Some(0.01),
            end_secs: Some(0.05),
            artist: "测试艺人".into(),
            title: "测试曲".into(),
            sample_rate_hz: 48_000,
        };
        let spec = ConvertSpec {
            format: ConvertFormat::Flac,
            sample_rate: Some(44_100),
            channels: Some(2),
            bit_depth: 16,
            bitrate_kbps: 192,
        };
        let dest = unique_output_path(&dir, &output_stem(&source.artist, &source.title), "flac");
        convert_source(&ffmpeg, &source, &spec, &dest).expect("convert");
        assert_eq!(
            dest.file_name().and_then(|n| n.to_str()),
            Some("测试艺人 - 测试曲.flac")
        );
        assert!(dest.metadata().unwrap().len() > 100);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_output_adds_a_suffix_when_the_name_exists() {
        let dir = std::env::temp_dir().join(format!("chifi-convert-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let first = unique_output_path(&dir, "Artist - Title", "flac");
        std::fs::write(&first, b"x").unwrap();
        let second = unique_output_path(&dir, "Artist - Title", "flac");
        assert_eq!(
            second.file_name().and_then(|n| n.to_str()),
            Some("Artist - Title (2).flac")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
