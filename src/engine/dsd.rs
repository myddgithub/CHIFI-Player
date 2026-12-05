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
use std::sync::Mutex;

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
}

/// List stereo (preferred) or first-area tracks from a SACD ISO.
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

    let area = toc
        .area(Slot::TwoChannel)
        .or_else(|| toc.areas.first())
        .ok_or_else(|| anyhow!("SACD ISO has no audio area"))?;

    let area_slot = match area.slot {
        Slot::TwoChannel => 0u8,
        Slot::Multichannel => 1u8,
    };

    let mut out = Vec::with_capacity(area.tracks.len());
    for t in &area.tracks {
        let title = t
            .text
            .title
            .clone()
            .unwrap_or_else(|| format!("Track {}", t.number));
        let artist = t
            .text
            .performer
            .clone()
            .unwrap_or_default();
        // SACD frames are 1/75 s.
        let duration_secs = t.duration_frames as f64 / 75.0;
        out.push(SacdTrackInfo {
            area_slot,
            track: t.number,
            title,
            artist,
            album: album.clone(),
            duration_secs,
        });
    }
    Ok(out)
}

fn cache_root() -> PathBuf {
    std::env::temp_dir().join("hifi_player_dsd_pcm")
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
            "DoP 只支持 SACD 立体声或单声道（这一区是 {channels} 声道）"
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
    let mut frames: Vec<Vec<u8>> = Vec::new();
    for fr in disc
        .track_audio(slot, u32::from(track))
        .map_err(|e| anyhow!("SACD track_audio: {e}"))?
    {
        let audio = fr.map_err(|e| anyhow!("SACD frame: {e}"))?;
        frames.push(audio.data);
    }
    if frames.is_empty() {
        return Err(anyhow!("SACD track produced no frames"));
    }

    // Convert DSD64 SACD frames → 88.2 kHz 24-bit PCM in memory, then write WAV cache.
    let mut conv = Converter::new(
        PcmConfig::new(PcmRate::Hz88200, Cutoff::Standard, channels).with_filter(Filter::Fast),
    )
    .map_err(|e| anyhow!("PCM converter: {e}"))?;
    let spf = conv.samples_per_frame();
    let mut s24 = Vec::with_capacity(frames.len() * spf * usize::from(channels) * 3);

    for i in 0..frames.len() {
        let before = if i > 0 {
            Some(frames[i - 1].as_slice())
        } else {
            None
        };
        let after = if i + 1 < frames.len() {
            Some(frames[i + 1].as_slice())
        } else {
            None
        };
        let one = [frames[i].as_slice()];
        let run = Run::new(&one[..]).with_before(before).with_after(after).at_frame(i as u64);
        let mut chunk = vec![0u8; spf * usize::from(channels) * 3];
        conv.convert(run, PcmOut::S24le(&mut chunk), None)
            .map_err(|e| anyhow!("frame PCM: {e}"))?;
        s24.extend_from_slice(&chunk);
    }

    // Interleaved s24 → planar f32 (first two channels), write minimal WAV, then resample.
    let frames_pcm = s24.len() / (usize::from(channels) * 3);
    let mut left = Vec::with_capacity(frames_pcm);
    let mut right = Vec::with_capacity(frames_pcm);
    for i in 0..frames_pcm {
        let base = i * usize::from(channels) * 3;
        let l = s24_sample(&s24[base..base + 3]);
        let r = if channels > 1 {
            s24_sample(&s24[base + 3..base + 6])
        } else {
            l
        };
        left.push(l);
        right.push(r);
    }
    let pcm_sr = 88_200u32;
    write_wav_f32_stereo(&wav, pcm_sr, &left, &right)?;
    decoder::decode_pcm_file(&wav, target_sr)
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

