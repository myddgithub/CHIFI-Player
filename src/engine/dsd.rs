//! DSD (DSF/DFF) and SACD ISO for the playback engine.
//!
//! PCM mode converts through `dsd2pcm` (cached WAV). DoP mode reads stereo SACD
//! DSD bytes here and packs them in `dsd_out`.

use anyhow::{anyhow, Context, Result};
use dsd2pcm::frames::{Converter, PcmConfig, PcmOut, Run};
use dsd2pcm::{Cutoff, Filter, PcmOptions, PcmRate, Threads};
use scarletbook::audio::FRAME_BYTES_PER_CHANNEL;
use scarletbook::{Disc, Slot};
use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Serialize DSD→WAV converts so a background prime and LoadAndPlay cannot
/// race-write the same mid cache file.
static CONVERT_LOCK: Mutex<()> = Mutex::new(());

use super::decoder::{self, DecodedTrack};

const SACD_MARK: &str = "|SACD|";

/// Encode a virtual library path for one SACD ISO track.
pub fn encode_sacd_path(iso: &Path, area_slot: u8, track: u8) -> PathBuf {
    PathBuf::from(format!(
        "{}{}{}{}{}",
        iso.display(),
        SACD_MARK,
        area_slot,
        "|",
        track
    ))
}

/// Parse a virtual SACD path back to `(iso, area_slot, track)`.
pub fn parse_sacd_path(path: &Path) -> Option<(PathBuf, u8, u8)> {
    let s = path.to_string_lossy();
    let (iso, rest) = s.rsplit_once(SACD_MARK)?;
    let mut parts = rest.split('|');
    let area: u8 = parts.next()?.parse().ok()?;
    let track: u8 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((PathBuf::from(iso), area, track))
}

pub fn is_dsd_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "dsf" | "dff" | "dsdiff"))
        .unwrap_or(false)
}

#[derive(Clone, Debug)]
pub struct SacdTrackInfo {
    pub area_slot: u8,
    pub track: u8,
    pub title: String,
    pub artist: String,
    pub album: String,
    #[allow(dead_code)]
    pub duration_secs: f64,
    /// Source channel count for the area this track belongs to.
    pub channels: u8,
}

/// List the tracks of **every** audio area in a SACD ISO: the stereo area first,
/// then the multichannel one. Discs commonly carry both programmes, and the two
/// sets are distinct tracks (their encoded paths differ by `area_slot`).
pub fn list_sacd_tracks(iso: &Path) -> Result<Vec<SacdTrackInfo>> {
    let file = File::open(iso).with_context(|| format!("open {}", iso.display()))?;
    let disc = Disc::open(BufReader::with_capacity(1 << 20, file))
        .map_err(|e| anyhow!("SACD open: {e}"))?;
    let toc = disc.toc().clone();
    let album = toc
        .master
        .text
        .album_title
        .clone()
        .or_else(|| toc.master.text.disc_title.clone())
        .unwrap_or_else(|| {
            iso.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "SACD".into())
        });
    let album = crate::textfix::repair(&album);
    let disc_artist = toc.master.text.disc_artist.clone();
    let album_artist = toc.master.text.album_artist.clone();

    if toc.areas.is_empty() {
        return Err(anyhow!("SACD ISO has no audio area"));
    }
    let mut areas: Vec<&_> = toc.areas.iter().collect();
    areas.sort_by_key(|a| match a.slot {
        Slot::TwoChannel => 0u8,
        Slot::Multichannel => 1u8,
    });

    let mut out = Vec::new();
    for area in areas {
        let (area_slot, label) = match area.slot {
            Slot::TwoChannel => (0u8, None),
            Slot::Multichannel => (
                1u8,
                Some(format!("多声道 {} 声道", area.channel_count)),
            ),
        };
        // Keep the plain album name for the stereo area so existing libraries
        // group it as before; the multichannel copy is labelled.
        let area_album = match &label {
            Some(l) => format!("{album}（{l}）"),
            None => album.clone(),
        };
        out.reserve(area.tracks.len());
        for t in &area.tracks {
            let title = t
                .text
                .title
                .clone()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| format!("Track {}", t.number));
            // Not every SACD has a per-track performer; fall back to the disc
            // or album artist so lyrics lookup still gets an artist to search.
            let artist = sacd_artist(
                t.text.performer.as_deref(),
                disc_artist.as_deref(),
                album_artist.as_deref(),
            );
            let title = crate::textfix::repair(&title);
            let artist = crate::textfix::repair(&artist);
            // SACD frames are 1/75 s.
            let duration_secs = t.duration_frames as f64 / 75.0;
            out.push(SacdTrackInfo {
                area_slot,
                track: t.number,
                title,
                artist,
                album: area_album.clone(),
                duration_secs,
                channels: area.channel_count.max(1),
            });
        }
    }
    Ok(out)
}

fn sacd_artist(track: Option<&str>, disc: Option<&str>, album: Option<&str>) -> String {
    [track, disc, album]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or("")
        .to_string()
}

fn cache_root() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(select_cache_root).clone()
}

/// The temp dir is normally ideal, but some launchers/sandboxes make it
/// read-only for the player process. Test actual writes and fall back to the
/// app data directory, then next to the executable (inside the project when
/// running from a sandboxed local build), then the working directory.
fn select_cache_root() -> PathBuf {
    let mut candidates = Vec::new();
    candidates.push(std::env::temp_dir().join("hifi_player_dsd_pcm"));
    if let Some(appdata) = std::env::var_os("APPDATA") {
        candidates.push(PathBuf::from(appdata).join("HiFiPlayer").join("dsd_pcm"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("HiFiPlayer").join("dsd_pcm"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("hifi_player_dsd_pcm"));
        }
    }
    if let Ok(dir) = std::env::current_dir() {
        candidates.push(dir.join("hifi_player_dsd_pcm"));
    }
    for dir in &candidates {
        if cache_dir_writable(dir) {
            return dir.clone();
        }
    }
    // Keep the original location as the diagnostic fallback.
    std::env::temp_dir().join("hifi_player_dsd_pcm")
}

fn cache_dir_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe = dir.join(format!(
        ".write-check-{}-{}",
        std::process::id(),
        stamp
    ));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn path_key(path: &Path) -> u64 {
    let mut h = DefaultHasher::new();
    path.to_string_lossy().hash(&mut h);
    if let Ok(meta) = fs::metadata(path) {
        meta.len().hash(&mut h);
        if let Ok(m) = meta.modified() {
            m.hash(&mut h);
        }
    }
    h.finish()
}

/// Decode DSF/DFF/SACD-virtual path to stereo f32 at `target_sr`.
pub fn decode_dsd_or_sacd(path: &Path, target_sr: u32) -> Result<DecodedTrack> {
    if let Some((iso, area, track)) = parse_sacd_path(path) {
        return decode_sacd_track(&iso, area, track, target_sr);
    }
    decode_dsd_file(path, target_sr)
}

fn convert_threads() -> Threads {
    // Leave one core for the audio callback / UI while DSD convert runs (esp. background prime).
    let n = std::thread::available_parallelism()
        .map(|p| p.get())
        .unwrap_or(4);
    let w = n.saturating_sub(1).max(1);
    Threads::Count(std::num::NonZeroUsize::new(w).unwrap())
}

fn decode_dsd_file(path: &Path, target_sr: u32) -> Result<DecodedTrack> {
    let root = cache_root();
    fs::create_dir_all(&root)?;
    let key = path_key(path);
    // Prefer a previously written device-rate cache (from older builds) if present.
    let cached = root.join(format!("{:016x}_{target_sr}.wav", key));
    if cached.is_file() {
        return decoder::decode_pcm_file(&cached, target_sr);
    }

    let mid = root.join(format!("{:016x}_88200.wav", key));
    if !mid.is_file() {
        let _guard = CONVERT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !mid.is_file() {
            let opts = PcmOptions::new(PcmRate::Hz88200)
                .with_threads(convert_threads())
                .with_filter(Filter::Fast);
            dsd2pcm::convert_file(path, &mid, &opts)
                .map_err(|e| anyhow!("DSD→PCM: {e}"))
                .with_context(|| format!("convert {}", path.display()))?;
        }
    }

    // Mid WAV only — cloning full PCM for a second device-rate cache made first play worse.
    decoder::decode_pcm_file(&mid, target_sr)
}

/// Stereo (or mono) DSD bytes for one SACD track. Multichannel areas error so the
/// caller can fall back to PCM. Bytes are MSB-first, channel 0 then channel 1.
pub fn read_sacd_stereo_dsd(iso: &Path, area_slot: u8, track: u8) -> Result<(Vec<u8>, Vec<u8>)> {
    let file = File::open(iso).with_context(|| format!("open {}", iso.display()))?;
    let mut disc = Disc::open(BufReader::with_capacity(1 << 20, file))
        .map_err(|e| anyhow!("SACD open: {e}"))?;
    let slot = slot_from_u8(area_slot);
    let area = disc
        .toc()
        .area(slot)
        .ok_or_else(|| anyhow!("SACD area {area_slot} missing"))?;
    let channels = area.channel_count;
    if !(1..=2).contains(&channels) {
        return Err(anyhow!(
            "只支持 SACD 立体声或单声道（这一区是 {channels} 声道）"
        ));
    }
    let _ = area
        .tracks
        .iter()
        .find(|t| t.number == track)
        .ok_or_else(|| anyhow!("SACD track {track} missing"))?;
    let expect = usize::from(channels) * FRAME_BYTES_PER_CHANNEL;
    let mut left = Vec::new();
    let mut right = Vec::new();
    for fr in disc
        .track_audio(slot, u32::from(track))
        .map_err(|e| anyhow!("SACD track_audio: {e}"))?
    {
        let audio = fr.map_err(|e| anyhow!("SACD frame: {e}"))?;
        if audio.data.len() != expect {
            return Err(anyhow!(
                "SACD frame 长度 {} 与 {channels} 声道不符",
                audio.data.len()
            ));
        }
        if channels == 1 {
            left.extend_from_slice(&audio.data);
        } else {
            for pair in audio.data.chunks_exact(2) {
                left.push(pair[0]);
                right.push(pair[1]);
            }
        }
    }
    if left.is_empty() {
        return Err(anyhow!("SACD track produced no frames"));
    }
    if channels == 1 {
        right = left.clone();
    }
    Ok((left, right))
}

fn slot_from_u8(v: u8) -> Slot {
    if v == 1 {
        Slot::Multichannel
    } else {
        Slot::TwoChannel
    }
}

fn decode_sacd_track(
    iso: &Path,
    area_slot: u8,
    track: u8,
    target_sr: u32,
) -> Result<DecodedTrack> {
    let root = cache_root();
    fs::create_dir_all(&root)?;
    let key = {
        let mut h = DefaultHasher::new();
        // Bump when the conversion changes: old caches only kept FL/FR.
        "sacd-downmix-v2".hash(&mut h);
        iso.to_string_lossy().hash(&mut h);
        area_slot.hash(&mut h);
        track.hash(&mut h);
        if let Ok(meta) = fs::metadata(iso) {
            meta.len().hash(&mut h);
            if let Ok(m) = meta.modified() {
                m.hash(&mut h);
            }
        }
        h.finish()
    };
    let wav = root.join(format!("sacd_{:016x}.wav", key));
    if wav.is_file() {
        return decoder::decode_pcm_file(&wav, target_sr);
    }

    let file = File::open(iso).with_context(|| format!("open {}", iso.display()))?;
    let mut disc = Disc::open(BufReader::with_capacity(1 << 20, file))
        .map_err(|e| anyhow!("SACD open: {e}"))?;
    let slot = slot_from_u8(area_slot);
    let area = disc
        .toc()
        .area(slot)
        .ok_or_else(|| anyhow!("SACD area {area_slot} missing"))?;
    let channels = area.channel_count.max(1).min(6);
    let _ = area
        .tracks
        .iter()
        .find(|t| t.number == track)
        .ok_or_else(|| anyhow!("SACD track {track} missing"))?;

    // `track_audio` already expands DST → interleaved DSD bytes.
    // Stream the frames through the converter instead of collecting them: a
    // 9-minute 5.1 track used to cost ~1 GB of DSD frames plus its s24 PCM and
    // made the first play take about a minute. Only stereo output is kept.
    let mut conv = Converter::new(
        PcmConfig::new(PcmRate::Hz88200, Cutoff::Standard, channels).with_filter(Filter::Fast),
    )
    .map_err(|e| anyhow!("PCM converter: {e}"))?;
    let spf = conv.samples_per_frame();
    let ch_usize = usize::from(channels);
    let mut left: Vec<f32> = Vec::new();
    let mut right: Vec<f32> = Vec::new();
    let mut iter = disc
        .track_audio(slot, u32::from(track))
        .map_err(|e| anyhow!("SACD track_audio: {e}"))?;
    let mut prev: Option<Vec<u8>> = None;
    let mut cur = match iter.next() {
        Some(Ok(f)) => Some(f.data),
        Some(Err(e)) => return Err(anyhow!("SACD frame: {e}")),
        None => None,
    };
    let mut next = match iter.next() {
        Some(Ok(f)) => Some(f.data),
        Some(Err(e)) => return Err(anyhow!("SACD frame: {e}")),
        None => None,
    };
    let mut frame_no = 0u64;
    while let Some(current) = cur.take() {
        let one = [current.as_slice()];
        let run = Run::new(&one[..])
            .with_before(prev.as_deref())
            .with_after(next.as_deref())
            .at_frame(frame_no);
        let mut chunk = vec![0u8; spf * ch_usize * 3];
        conv.convert(run, PcmOut::S24le(&mut chunk), None)
            .map_err(|e| anyhow!("frame PCM: {e}"))?;
        let mut chans: Vec<Vec<f32>> =
            (0..ch_usize).map(|_| Vec::with_capacity(spf)).collect();
        for i in 0..spf {
            for (c, out) in chans.iter_mut().enumerate() {
                let at = (i * ch_usize + c) * 3;
                out.push(s24_sample(&chunk[at..at + 3]));
            }
        }
        let (l, r) = decoder::downmix_to_stereo(&chans);
        left.extend_from_slice(&l);
        right.extend_from_slice(&r);
        prev = Some(current);
        cur = next.take();
        next = match iter.next() {
            Some(Ok(f)) => Some(f.data),
            Some(Err(e)) => return Err(anyhow!("SACD frame: {e}")),
            None => None,
        };
        frame_no += 1;
    }
    if left.is_empty() {
        return Err(anyhow!("SACD track produced no frames"));
    }

    let pcm_sr = 88_200u32;
    // The cache is only an optimization: this decoded stereo PCM is already in
    // memory. If the cache directory is not writable (sandbox / full disk),
    // continue in memory instead of failing playback with "拒绝访问".
    if let Err(e) = write_wav_f32_stereo(&wav, pcm_sr, &left, &right) {
        crate::engine::log_line(&format!(
            "DSD PCM cache write failed: {e:#}; continuing in memory"
        ));
        return decoder::decode_stereo_planes(&left, &right, pcm_sr, target_sr);
    }
    match decoder::decode_pcm_file(&wav, target_sr) {
        Ok(track) => Ok(track),
        Err(e) => {
            crate::engine::log_line(&format!(
                "DSD PCM cache read failed: {e:#}; using memory"
            ));
            decoder::decode_stereo_planes(&left, &right, pcm_sr, target_sr)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn decode_real_dsd_smoke() {
        let Ok(path) = std::env::var("CHIFI_DSD_DECODE_TEST") else {
            return;
        };
        let decoded = decode_dsd_or_sacd(Path::new(&path), 48_000).expect("DSD decode");
        assert_eq!(decoded.sample_rate, 48_000);
        assert!(decoded.samples.len() > 1_000);
    }

    #[test]
    fn sacd_artist_falls_back_to_disc_then_album() {
        assert_eq!(
            sacd_artist(Some(" Track Artist "), Some("Disc"), Some("Album")),
            "Track Artist"
        );
        assert_eq!(
            sacd_artist(None, Some("Disc Artist"), Some("Album")),
            "Disc Artist"
        );
        assert_eq!(
            sacd_artist(Some(""), None, Some("Album Artist")),
            "Album Artist"
        );
        assert_eq!(sacd_artist(None, None, None), "");
    }
}

fn s24_sample(b: &[u8]) -> f32 {
    let v = i32::from(b[0]) | (i32::from(b[1]) << 8) | (i32::from(b[2]) << 16);
    let v = if v & 0x80_0000 != 0 { v | !0xFF_FFFF } else { v };
    (v as f32) / 8_388_608.0
}

fn write_wav_f32_stereo(path: &Path, sr: u32, left: &[f32], right: &[f32]) -> Result<()> {
    let n = left.len().min(right.len());
    let data_bytes = n * 2 * 4;
    let mut out = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&(sr * 2 * 4).to_le_bytes());
    out.extend_from_slice(&(2u16 * 4).to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for i in 0..n {
        out.extend_from_slice(&left[i].to_le_bytes());
        out.extend_from_slice(&right[i].to_le_bytes());
    }
    fs::write(path, out).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}
