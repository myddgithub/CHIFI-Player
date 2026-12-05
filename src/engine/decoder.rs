//! Symphonia-based decoder → interleaved stereo f32 at a target sample rate.

use anyhow::{anyhow, Context, Result};
use rubato::{FftFixedIn, Resampler};
use std::fs::File;
use std::path::Path;
use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTagKey, Value};
use symphonia::core::probe::Hint;

pub struct DecodedTrack {
    pub sample_rate: u32,
    pub channels: usize,
    /// Interleaved stereo f32 (always 2 channels after decode).
    pub samples: Vec<f32>,
    pub duration_secs: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ProbeInfo {
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub channels: u8,
    /// Bits per sample when known (1 = DSD, 16/24/32 = PCM). 0 = unknown.
    pub bit_depth: u8,
    /// ReplayGain track gain in dB (None = tag absent).
    pub rg_track_gain_db: Option<f32>,
    pub rg_album_gain_db: Option<f32>,
    pub rg_track_peak: Option<f32>,
    pub rg_album_peak: Option<f32>,
    /// True once metadata was inspected (even if no RG tags).
    pub rg_probed: bool,
}

pub fn decode_file(path: &Path, target_sr: u32) -> Result<DecodedTrack> {
    if super::dsd::parse_sacd_path(path).is_some()
        || super::dsd::is_dsd_file(path)
    {
        return super::dsd::decode_dsd_or_sacd(path, target_sr);
    }
    decode_pcm_file(path, target_sr)
}

/// Symphonia decode of a regular PCM/compressed audio file.
pub fn decode_pcm_file(path: &Path, target_sr: u32) -> Result<DecodedTrack> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .context("probe audio")?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow!("no supported audio track"))?
        .clone();

    let track_id = track.id;
    let src_sr = track
        .codec_params
        .sample_rate
        .ok_or_else(|| anyhow!("missing sample rate"))?;
    let channels = track
        .codec_params
        .channels
        .map(|c| c.count())
        .unwrap_or(2)
        .max(1);

    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;

    let mut ch_bufs: Vec<Vec<f32>> = (0..channels).map(|_| Vec::new()).collect();

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(SymError::IoError(_)) => break,
            Err(_) => break,
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => append_buffer(&mut ch_bufs, &buf),
            Err(SymError::DecodeError(_)) => continue,
            Err(SymError::IoError(_)) => break,
            Err(_) => break,
        }
    }

    if ch_bufs.is_empty() || ch_bufs[0].is_empty() {
        return Err(anyhow!("decoded empty audio"));
    }

    // Downmix / upmix to stereo planar
    let frames = ch_bufs[0].len();
    let mut left = vec![0.0f32; frames];
    let mut right = vec![0.0f32; frames];
    match channels {
        1 => {
            left.copy_from_slice(&ch_bufs[0]);
            right.copy_from_slice(&ch_bufs[0]);
        }
        _ => {
            left.copy_from_slice(&ch_bufs[0][..frames]);
            right.copy_from_slice(&ch_bufs[1.min(channels - 1)][..frames]);
        }
    }

    let (left, right, out_sr) = if src_sr != target_sr {
        resample_stereo(&left, &right, src_sr, target_sr)?
    } else {
        (left, right, src_sr)
    };

    let n = left.len().min(right.len());
    let mut interleaved = Vec::with_capacity(n * 2);
    for i in 0..n {
        interleaved.push(left[i]);
        interleaved.push(right[i]);
    }

    let duration_secs = n as f64 / out_sr as f64;
    Ok(DecodedTrack {
        sample_rate: out_sr,
        channels: 2,
        samples: interleaved,
        duration_secs,
    })
}

fn append_buffer(ch_bufs: &mut [Vec<f32>], buf: &AudioBufferRef<'_>) {
    match buf {
        AudioBufferRef::F32(b) => copy_planes(ch_bufs, b),
        AudioBufferRef::U8(b) => copy_converted(ch_bufs, b, |x| (x as f32 - 128.0) / 128.0),
        AudioBufferRef::U16(b) => copy_converted(ch_bufs, b, |x| (x as f32 - 32768.0) / 32768.0),
        AudioBufferRef::U24(b) => copy_converted(ch_bufs, b, |x| {
            let v = x.inner() as f32;
            (v - 8_388_608.0) / 8_388_608.0
        }),
        AudioBufferRef::U32(b) => copy_converted(ch_bufs, b, |x| {
            (x as f32 - 2_147_483_648.0) / 2_147_483_648.0
        }),
        AudioBufferRef::S8(b) => copy_converted(ch_bufs, b, |x| x as f32 / 128.0),
        AudioBufferRef::S16(b) => copy_converted(ch_bufs, b, |x| x as f32 / 32768.0),
        AudioBufferRef::S24(b) => copy_converted(ch_bufs, b, |x| x.inner() as f32 / 8_388_608.0),
        AudioBufferRef::S32(b) => copy_converted(ch_bufs, b, |x| x as f32 / 2_147_483_648.0),
        AudioBufferRef::F64(b) => copy_converted(ch_bufs, b, |x| x as f32),
    }
}

fn copy_planes(ch_bufs: &mut [Vec<f32>], buf: &symphonia::core::audio::AudioBuffer<f32>) {
    let chs = buf.spec().channels.count().min(ch_bufs.len());
    for c in 0..chs {
        ch_bufs[c].extend_from_slice(buf.chan(c));
    }
}

fn copy_converted<T>(
    ch_bufs: &mut [Vec<f32>],
    buf: &symphonia::core::audio::AudioBuffer<T>,
    f: impl Fn(T) -> f32,
) where
    T: symphonia::core::sample::Sample + Copy,
{
    let chs = buf.spec().channels.count().min(ch_bufs.len());
    for c in 0..chs {
        for &s in buf.chan(c) {
            ch_bufs[c].push(f(s));
        }
    }
}

fn resample_stereo(
    left: &[f32],
    right: &[f32],
    src_sr: u32,
    dst_sr: u32,
) -> Result<(Vec<f32>, Vec<f32>, u32)> {
    let chunk = 1024;
    let mut resampler = FftFixedIn::<f32>::new(src_sr as usize, dst_sr as usize, chunk, 2, 2)
        .context("create resampler")?;
    let mut out_l = Vec::new();
    let mut out_r = Vec::new();
    let mut pos = 0;
    let n = left.len().min(right.len());
    while pos + chunk <= n {
        let frames = resampler
            .process(&[&left[pos..pos + chunk], &right[pos..pos + chunk]], None)
            .context("resample")?;
        out_l.extend_from_slice(&frames[0]);
        out_r.extend_from_slice(&frames[1]);
        pos += chunk;
    }
    // pad remainder
    if pos < n {
        let mut lpad = vec![0.0f32; chunk];
        let mut rpad = vec![0.0f32; chunk];
        let rem = n - pos;
        lpad[..rem].copy_from_slice(&left[pos..n]);
        rpad[..rem].copy_from_slice(&right[pos..n]);
        let frames = resampler.process(&[&lpad, &rpad], None)?;
        let out_frames = (rem as u64 * dst_sr as u64 / src_sr as u64) as usize;
        out_l.extend_from_slice(&frames[0][..out_frames.min(frames[0].len())]);
        out_r.extend_from_slice(&frames[1][..out_frames.min(frames[1].len())]);
    }
    Ok((out_l, out_r, dst_sr))
}

/// Lightweight duration + ReplayGain probe (headers/tags only — no full decode).
pub fn probe_info(path: &Path) -> Option<ProbeInfo> {
    if super::dsd::parse_sacd_path(path).is_some() {
        return None; // SACD virtual paths already store duration at import.
    }
    if super::dsd::is_dsd_file(path) {
        return probe_dsd_info(path);
    }
    let file = File::open(path).ok()?;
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
        .ok()?;
    let mut rg = RgScratch::default();
    if let Some(meta) = probed.metadata.get() {
        if let Some(rev) = meta.current() {
            ingest_rg_tags(rev.tags(), &mut rg);
        }
    }
    {
        let mut md = probed.format.metadata();
        let _ = md.skip_to_latest();
        if let Some(rev) = md.current() {
            ingest_rg_tags(rev.tags(), &mut rg);
        }
    }
    let track = probed
        .format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)?;
    let sr_u32 = track.codec_params.sample_rate?;
    let sr = sr_u32 as f64;
    let channels = track
        .codec_params
        .channels
        .map(|c| c.count() as u8)
        .unwrap_or(2);
    let bit_depth = track
        .codec_params
        .bits_per_sample
        .or(track.codec_params.bits_per_coded_sample)
        .map(|b| b as u8)
        .unwrap_or(0);
    let duration_secs = track
        .codec_params
        .n_frames
        .map(|n| n as f64 / sr)
        .filter(|secs| secs.is_finite() && *secs > 0.0)
        .unwrap_or(0.0);
    if sr_u32 == 0 && duration_secs <= 0.0 && !rg.any() {
        return None;
    }
    Some(ProbeInfo {
        duration_secs,
        sample_rate: sr_u32,
        channels,
        bit_depth,
        rg_track_gain_db: rg.track_gain,
        rg_album_gain_db: rg.album_gain,
        rg_track_peak: rg.track_peak,
        rg_album_peak: rg.album_peak,
        rg_probed: true,
    })
}

#[derive(Default)]
struct RgScratch {
    track_gain: Option<f32>,
    album_gain: Option<f32>,
    track_peak: Option<f32>,
    album_peak: Option<f32>,
}

impl RgScratch {
    fn any(&self) -> bool {
        self.track_gain.is_some()
            || self.album_gain.is_some()
            || self.track_peak.is_some()
            || self.album_peak.is_some()
    }
}

fn ingest_rg_tags(tags: &[symphonia::core::meta::Tag], rg: &mut RgScratch) {
    for tag in tags {
        match tag.std_key {
            Some(StandardTagKey::ReplayGainTrackGain) => {
                rg.track_gain = parse_rg_number(&tag.value);
            }
            Some(StandardTagKey::ReplayGainAlbumGain) => {
                rg.album_gain = parse_rg_number(&tag.value);
            }
            Some(StandardTagKey::ReplayGainTrackPeak) => {
                rg.track_peak = parse_rg_number(&tag.value);
            }
            Some(StandardTagKey::ReplayGainAlbumPeak) => {
                rg.album_peak = parse_rg_number(&tag.value);
            }
            _ => {
                let key = tag.key.to_ascii_lowercase();
                if key.contains("replaygain_track_gain") {
                    rg.track_gain = parse_rg_number(&tag.value);
                } else if key.contains("replaygain_album_gain") {
                    rg.album_gain = parse_rg_number(&tag.value);
                } else if key.contains("replaygain_track_peak") {
                    rg.track_peak = parse_rg_number(&tag.value);
                } else if key.contains("replaygain_album_peak") {
                    rg.album_peak = parse_rg_number(&tag.value);
                }
            }
        }
    }
}

fn parse_rg_number(value: &Value) -> Option<f32> {
    match value {
        Value::Float(f) => Some(*f as f32),
        Value::SignedInt(i) => Some(*i as f32),
        Value::UnsignedInt(u) => Some(*u as f32),
        Value::String(s) => {
            let cleaned = s
                .trim()
                .trim_end_matches("dB")
                .trim_end_matches("db")
                .trim_end_matches("DB")
                .trim();
            cleaned.parse::<f32>().ok()
        }
        _ => {
            let s = value.to_string();
            let cleaned = s
                .trim()
                .trim_end_matches("dB")
                .trim_end_matches("db")
                .trim_end_matches("DB")
                .trim();
            cleaned.parse::<f32>().ok()
        }
    }
}

fn probe_dsd_info(path: &Path) -> Option<ProbeInfo> {
    // Header-only DSF: sample rate @ offset 56, sample count @ 64 (after DSD/fmt chunks).
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path).ok()?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    if &magic != b"DSD " {
        return None; // DFF etc. filled after play
    }
    f.seek(SeekFrom::Start(56)).ok()?;
    let mut buf = [0u8; 16];
    f.read_exact(&mut buf).ok()?;
    let sample_rate_u32 = u32::from_le_bytes(buf[0..4].try_into().ok()?);
    let sample_rate = sample_rate_u32 as f64;
    let sample_count = u64::from_le_bytes(buf[8..16].try_into().ok()?) as f64;
    if sample_rate <= 0.0 || sample_count <= 0.0 {
        return None;
    }
    let secs = sample_count / sample_rate;
    if secs.is_finite() && secs > 0.0 {
        Some(ProbeInfo {
            duration_secs: secs,
            sample_rate: sample_rate_u32,
            channels: 2,
            bit_depth: 1, // DSD 1-bit
            rg_track_gain_db: None,
            rg_album_gain_db: None,
            rg_track_peak: None,
            rg_album_peak: None,
            rg_probed: true, // DSD typically has no RG tags
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    #[test]
    fn decode_smoke_wav() {
        let p = PathBuf::from("/tmp/hifi-smoke.wav");
        if !p.exists() { return; }
        let d = decode_file(&p, 48000).expect("decode");
        assert!(d.samples.len() > 1000);
        assert_eq!(d.channels, 2);
    }
}
