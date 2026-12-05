//! Extended M3U / M3U8 open and save.
//!
//! The library sorts tracks on import, so playlist order lives only in the
//! session list of paths. This module does not touch the library.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPlaylist {
    pub paths: Vec<PathBuf>,
    pub skipped_remote: usize,
}

#[derive(Clone, Debug)]
pub struct M3uItem {
    pub path: PathBuf,
    pub artist: String,
    pub title: String,
    pub duration_secs: f64,
}

pub fn is_playlist(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => ext.eq_ignore_ascii_case("m3u") || ext.eq_ignore_ascii_case("m3u8"),
        None => false,
    }
}

pub fn is_m3u8(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u8"))
}

/// Decode playlist bytes.
/// `.m3u8` and any valid UTF-8 (optional BOM) stay UTF-8.
/// UTF-16 BOM is honored. A legacy `.m3u` that is not UTF-8 uses the
/// Windows ANSI code page, which is GBK on a Chinese system.
pub fn decode_playlist_bytes(bytes: &[u8], force_utf8: bool) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], false);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if force_utf8 || std::str::from_utf8(bytes).is_ok() {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    decode_legacy_ansi(bytes)
}

pub fn parse(text: &str, base_dir: &Path) -> ParsedPlaylist {
    let mut paths = Vec::new();
    let mut skipped_remote = 0usize;
    for line in text.split('\n') {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match resolve_location(line, base_dir) {
            Location::Blank => {}
            Location::Remote => skipped_remote += 1,
            Location::Local(path) => paths.push(path),
        }
    }
    ParsedPlaylist {
        paths,
        skipped_remote,
    }
}

pub fn write_m3u(items: &[M3uItem]) -> String {
    let mut out = String::from("#EXTM3U\n");
    for item in items {
        let dur = if item.duration_secs.is_finite() && item.duration_secs > 0.0 {
            item.duration_secs.round() as i64
        } else {
            -1
        };
        let label = extinf_label(item);
        out.push_str(&format!("#EXTINF:{dur},{label}\n"));
        out.push_str(&item.path.display().to_string());
        out.push('\n');
    }
    out
}

/// Case- and slash-insensitive key. Does not touch the filesystem.
pub fn path_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '/' | '\\' => out.push(std::path::MAIN_SEPARATOR),
            c if c.is_ascii() => out.push(c.to_ascii_lowercase()),
            c => out.push(c),
        }
    }
    out
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    a == b || path_key(a) == path_key(b)
}

enum Location {
    Blank,
    Remote,
    Local(PathBuf),
}

fn resolve_location(raw: &str, base_dir: &Path) -> Location {
    let raw = trim_quotes(raw.trim());
    if raw.is_empty() {
        return Location::Blank;
    }
    if is_remote_url(raw) {
        return Location::Remote;
    }
    if let Some(path) = file_url_to_path(raw) {
        return Location::Local(path);
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        Location::Local(path.to_path_buf())
    } else {
        Location::Local(base_dir.join(path))
    }
}

fn trim_quotes(raw: &str) -> &str {
    let b = raw.as_bytes();
    if b.len() >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[0] == b[b.len() - 1] {
        &raw[1..raw.len() - 1]
    } else {
        raw
    }
}

fn is_remote_url(raw: &str) -> bool {
    if ascii_prefix(raw, "file://").is_some() {
        return false;
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return false;
    };
    !scheme.is_empty()
        && scheme.chars().all(|c| c.is_ascii_alphabetic())
        && !rest.is_empty()
}

fn file_url_to_path(raw: &str) -> Option<PathBuf> {
    let rest = ascii_prefix(raw, "file://")?;
    if rest.is_empty() {
        return None;
    }
    let (host, path_part) = if let Some(stripped) = rest.strip_prefix('/') {
        ("", stripped)
    } else {
        match rest.split_once('/') {
            Some((host, path)) => (host, path),
            None => ("", rest),
        }
    };
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        let decoded = percent_decode(path_part);
        if decoded.is_empty() {
            return None;
        }
        if cfg!(windows) {
            Some(PathBuf::from(decoded.replace('/', "\\")))
        } else {
            Some(PathBuf::from(format!("/{decoded}")))
        }
    } else {
        let decoded_host = percent_decode(host);
        let decoded_path = percent_decode(path_part);
        if cfg!(windows) {
            Some(PathBuf::from(format!(
                "\\\\{decoded_host}\\{}",
                decoded_path.replace('/', "\\")
            )))
        } else {
            Some(PathBuf::from(format!("//{decoded_host}/{decoded_path}")))
        }
    }
}

/// `prefix` must be ASCII. Returns the remainder, or `None` when `raw` does not start with it.
/// Refuses to slice inside a multibyte character.
fn ascii_prefix<'a>(raw: &'a str, prefix: &str) -> Option<&'a str> {
    let head = raw.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&raw[prefix.len()..])
    } else {
        None
    }
}

fn percent_decode(raw: &str) -> String {
    urlencoding::decode(raw)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| raw.to_string())
}

fn extinf_label(item: &M3uItem) -> String {
    let artist = clean_label(&item.artist);
    let title = clean_label(&item.title);
    let label = match (artist.is_empty(), title.is_empty()) {
        (false, false) => format!("{artist} - {title}"),
        (false, true) => artist,
        (true, false) => title,
        (true, true) => item
            .path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    clean_label(&label)
}

fn clean_label(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ").trim().to_string()
}

fn decode_utf16(bytes: &[u8], little: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| {
            if little {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

#[cfg(windows)]
fn decode_legacy_ansi(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    unsafe {
        let needed = MultiByteToWideChar(
            0,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        if needed <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut wide = vec![0u16; needed as usize];
        let wrote = MultiByteToWideChar(
            0,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            wide.as_mut_ptr(),
            needed,
        );
        if wrote <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        wide.truncate(wrote as usize);
        String::from_utf16_lossy(&wide)
    }
}

#[cfg(not(windows))]
fn decode_legacy_ansi(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        flags: u32,
        multi_byte: *const u8,
        multi_byte_len: i32,
        wide: *mut u16,
        wide_len: i32,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_comments_extinf_and_blank_keeps_order() {
        let text = "\
#EXTM3U
# a comment

#EXTINF:12,甲 - 乙
relative/one.flac

#EXTINF:3,丙
two.mp3
";
        let parsed = parse(text, Path::new(r"D:\lists"));
        assert_eq!(parsed.skipped_remote, 0);
        assert_eq!(parsed.paths.len(), 2);
        assert!(same_path(
            &parsed.paths[0],
            Path::new(r"D:\lists").join("relative/one.flac").as_path()
        ));
        assert!(same_path(
            &parsed.paths[1],
            Path::new(r"D:\lists").join("two.mp3").as_path()
        ));
    }

    #[test]
    fn skips_remote_and_resolves_file_url_and_quotes() {
        let text = "\
http://example.com/a.mp3
https://example.com/b.ogg
mms://radio.example/live
\"quoted/song.flac\"
file:///D:/Music/a%20b.flac
";
        let parsed = parse(text, Path::new(r"D:\lists"));
        assert_eq!(parsed.skipped_remote, 3);
        assert_eq!(parsed.paths.len(), 2);
        assert!(same_path(
            &parsed.paths[0],
            Path::new(r"D:\lists").join("quoted/song.flac").as_path()
        ));
        if cfg!(windows) {
            assert!(same_path(
                &parsed.paths[1],
                Path::new(r"D:\Music\a b.flac")
            ));
        }
    }

    #[test]
    fn utf8_names_and_bom() {
        let text = "\u{feff}#EXTM3U\n子目录/测试 曲.flac\n";
        let parsed = parse(text, Path::new("base"));
        assert_eq!(parsed.paths.len(), 1);
        let name = parsed.paths[0].to_string_lossy();
        assert!(name.contains("测试 曲.flac"), "{name}");
    }

    #[test]
    fn utf8_bom_bytes_decode() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend("甲.flac\n".as_bytes());
        let text = decode_playlist_bytes(&bytes, false);
        assert!(text.contains("甲.flac"));
        assert!(!text.starts_with('\u{feff}'));
    }

    #[test]
    fn utf16_le_bom_decodes() {
        let text = "甲.flac\n";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend(unit.to_le_bytes());
        }
        let decoded = decode_playlist_bytes(&bytes, false);
        assert_eq!(decoded, text);
    }

    #[test]
    fn drive_letter_is_not_a_url() {
        let text = "C:\\Music\\甲.flac\n";
        let parsed = parse(text, Path::new(r"D:\lists"));
        assert_eq!(parsed.skipped_remote, 0);
        assert_eq!(parsed.paths.len(), 1);
        if cfg!(windows) {
            assert!(parsed.paths[0].is_absolute());
            assert!(same_path(&parsed.paths[0], Path::new(r"C:\Music\甲.flac")));
        }
    }

    #[test]
    fn write_roundtrip_extm3u() {
        let path = std::env::temp_dir().join("hifi-m3u-测试.flac");
        let items = [M3uItem {
            path: path.clone(),
            artist: "甲".into(),
            title: "乙".into(),
            duration_secs: 12.4,
        }];
        let text = write_m3u(&items);
        assert!(text.starts_with("#EXTM3U\n"));
        assert!(text.contains("#EXTINF:12,甲 - 乙\n"));
        let parsed = parse(&text, Path::new("."));
        assert_eq!(parsed.skipped_remote, 0);
        assert_eq!(parsed.paths.len(), 1);
        assert!(same_path(&parsed.paths[0], &path));
    }

    #[test]
    fn path_key_ignores_case_and_slashes() {
        assert!(same_path(
            Path::new(r"D:\Music\A.FLAC"),
            Path::new("d:/music/a.flac")
        ));
    }

    #[cfg(windows)]
    #[test]
    fn legacy_gbk_when_acp_is_936() {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetACP() -> u32;
        }
        if unsafe { GetACP() } != 936 {
            return;
        }
        // 测试.flac in GBK.
        let bytes = [
            0xB2, 0xE2, 0xCA, 0xD4, b'.', b'f', b'l', b'a', b'c',
        ];
        assert_eq!(decode_playlist_bytes(&bytes, false), "测试.flac");
    }
}
