//! Symphonia-based decoder → interleaved stereo f32 at a target sample rate.

use anyhow::{anyhow, Context, Result};
use rubato::{FftFixedIn, Resampler};
use std::fs::File;
use std::path::Path;
use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::formats::FormatReader;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTagKey, Value};
use symphonia::core::probe::Hint;

pub struct DecodedTrack {
    pub sample_rate: u32,
    #[allow(dead_code)]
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

/// Fold an arbitrary channel layout down to stereo.
///
/// 1 ch is duplicated and 2 ch passes through unchanged. 3–6 ch use an
/// ITU-style downmix: centre and surrounds at −3 dB (`0.707`), LFE dropped,
/// with per-side normalisation so a loud 5.1 mix cannot clip. Layouts are the
/// usual WAV/DSD order (FL, FR, C, LFE, SL, SR).
pub fn downmix_to_stereo(chans: &[Vec<f32>]) -> (Vec<f32>, Vec<f32>) {
    if chans.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let frames = chans[0].len();
    if chans.len() == 1 {
        let mono = chans[0].clone();
        return (mono.clone(), mono);
    }
    let sample = |i: usize, k: usize| {
        chans
            .get(i)
            .and_then(|v| v.get(k))
            .copied()
            .unwrap_or(0.0)
    };
    if chans.len() == 2 {
        let left = (0..frames).map(|k| sample(0, k)).collect();
        let right = (0..frames).map(|k| sample(1, k)).collect();
        return (left, right);
    }
    const S: f32 = 0.707_106_78;
    let (centre, surround_l, surround_r) = match chans.len() {
        3 => (Some(2), None, None),       // FL FR C
        4 => (None, Some(2), Some(3)),    // FL FR SL SR
        5 => (Some(2), Some(3), Some(4)), // FL FR C SL SR
        _ => (Some(2), Some(4), Some(5)), // FL FR C LFE SL SR (LFE dropped)
    };
    let gl = 1.0 / (1.0 + centre.map_or(0.0, |_| S) + surround_l.map_or(0.0, |_| S));
    let gr = 1.0 / (1.0 + centre.map_or(0.0, |_| S) + surround_r.map_or(0.0, |_| S));
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for k in 0..frames {
        let mut l = sample(0, k);
        let mut r = sample(1, k);
        if let Some(i) = centre {
            let v = sample(i, k);
            l += S * v;
            r += S * v;
        }
        if let Some(i) = surround_l {
            l += S * sample(i, k);
        }
        if let Some(i) = surround_r {
            r += S * sample(i, k);
        }
        left.push(l * gl);
        right.push(r * gr);
    }
    (left, right)
}

pub fn decode_file(path: &Path, target_sr: u32) -> Result<DecodedTrack> {
    if super::dsd::parse_sacd_path(path).is_some()
        || super::dsd::is_dsd_file(path)
    {
        return super::dsd::decode_dsd_or_sacd(path, target_sr);
    }
    match decode_pcm_file(path, target_sr) {
        Ok(track) => Ok(track),
        Err(err) => match crate::transcode::ensure_playable(path) {
            Ok(wav) if wav.as_path() != path => decode_pcm_file(&wav, target_sr),
            _ => Err(err),
        },
    }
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

    // Fold any layout down to stereo (centre/surrounds at −3 dB, LFE dropped).
    let (left, right) = downmix_to_stereo(&ch_bufs);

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

/// Incremental PCM/compressed decode. Pull a few seconds, start playback, then keep filling.
pub struct PcmStream {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    dst_sr: u32,
    channels: usize,
    resampler: Option<FftFixedIn<f32>>,
    pend_l: Vec<f32>,
    pend_r: Vec<f32>,
    /// Resampled samples produced beyond the last `pull()` request.
    res_pend: Vec<f32>,
    /// Last read/decode error; distinguishes a truncated stream from a real EOF.
    pub error: Option<String>,
    io_retries: u32,
    eof_src: bool,
    eof_out: bool,
    duration_secs: f64,
}

impl PcmStream {
    pub fn open(path: &Path, target_sr: u32) -> Result<Self> {
        match Self::open_raw(path, target_sr) {
            Ok(stream) => Ok(stream),
            Err(err) => match crate::transcode::ensure_playable(path) {
                Ok(wav) if wav.as_path() != path => Self::open_raw(&wav, target_sr),
                _ => Err(err),
            },
        }
    }

    fn open_raw(path: &Path, target_sr: u32) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
            .context("probe audio")?;
        let format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| anyhow!("no supported audio track"))?
            .clone();
        let src_sr = track
            .codec_params
            .sample_rate
            .ok_or_else(|| anyhow!("missing sample rate"))?;
        let dst_sr = if target_sr == 0 { src_sr } else { target_sr };
        let channels = track
            .codec_params
            .channels
            .map(|c| c.count())
            .unwrap_or(2)
            .max(1);
        let decoder =
            symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
        let duration_secs = probe_info(path).map(|p| p.duration_secs).unwrap_or(0.0);
        let resampler = if src_sr == dst_sr {
            None
        } else {
            Some(
                FftFixedIn::<f32>::new(src_sr as usize, dst_sr as usize, 1024, 2, 2)
                    .context("create resampler")?,
            )
        };
        Ok(Self {
            format,
            decoder,
            track_id: track.id,
            dst_sr,
            channels,
            resampler,
            pend_l: Vec::new(),
            pend_r: Vec::new(),
            res_pend: Vec::new(),
            error: None,
            io_retries: 0,
            eof_src: false,
            eof_out: false,
            duration_secs,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.dst_sr
    }

    pub fn duration_secs(&self) -> f64 {
        self.duration_secs
    }

    pub fn is_eof(&self) -> bool {
        self.eof_out
    }

    /// Interleaved stereo, at most `max_frames` frames. Empty means EOF.
    pub fn pull(&mut self, max_frames: usize) -> Result<Vec<f32>> {
        if self.eof_out || max_frames == 0 {
            self.eof_out = true;
            return Ok(Vec::new());
        }
        if self.resampler.is_none() {
            self.pull_native(max_frames)
        } else {
            self.pull_resampled(max_frames)
        }
    }

    fn pull_native(&mut self, max_frames: usize) -> Result<Vec<f32>> {
        let mut out = Vec::with_capacity(max_frames * 2);
        while out.len() / 2 < max_frames {
            if self.pend_l.is_empty() && !self.decode_packet()? {
                self.eof_out = true;
                break;
            }
            let n = (max_frames - out.len() / 2).min(self.pend_l.len());
            for i in 0..n {
                let l = self.pend_l[i];
                let r = self.pend_r.get(i).copied().unwrap_or(l);
                out.push(l);
                out.push(r);
            }
            self.pend_l.drain(..n);
            let rn = n.min(self.pend_r.len());
            self.pend_r.drain(..rn);
        }
        Ok(out)
    }

    fn pull_resampled(&mut self, max_frames: usize) -> Result<Vec<f32>> {
        const CHUNK: usize = 1024;
        let mut out = Vec::with_capacity(max_frames * 2);
        // A resampler call always yields a fixed number of frames; serve the
        // leftover from the previous call before producing more. Dropping that
        // surplus (the old behaviour) punched a hole into the stream every few
        // milliseconds, which is the crackle heard on 96 kHz FLAC.
        if !self.res_pend.is_empty() {
            let take = (self.res_pend.len() / 2).min(max_frames);
            out.extend(self.res_pend.drain(..take * 2));
        }
        while out.len() / 2 < max_frames {
            while self.pend_l.len() < CHUNK && !self.eof_src {
                if !self.decode_packet()? {
                    break;
                }
            }
            let mut produced: Vec<f32> = Vec::new();
            let resampler = self.resampler.as_mut().expect("resampler");
            if self.pend_l.len() >= CHUNK {
                let l: Vec<f32> = self.pend_l.drain(..CHUNK).collect();
                let r: Vec<f32> = if self.pend_r.len() >= CHUNK {
                    self.pend_r.drain(..CHUNK).collect()
                } else {
                    let mut v = self.pend_r.drain(..).collect::<Vec<_>>();
                    v.resize(CHUNK, 0.0);
                    v
                };
                let frames = resampler.process(&[&l, &r], None).context("resample")?;
                push_interleaved(&mut produced, &frames[0], &frames[1]);
            } else if self.eof_src {
                let rem = self.pend_l.len();
                if rem == 0 {
                    // Drain the resampler's internal delay. `process_partial(None)`
                    // keeps returning padded chunks instead of an empty one, so a
                    // while-until-empty loop hung the engine thread at every track
                    // end; cap the flush instead.
                    for _ in 0..8 {
                        match resampler.process_partial::<Vec<f32>>(None, None) {
                            Ok(frames) if !frames[0].is_empty() => {
                                push_interleaved(&mut produced, &frames[0], &frames[1]);
                            }
                            _ => break,
                        }
                    }
                    self.eof_out = true;
                } else {
                    let l = self.pend_l.drain(..).collect::<Vec<_>>();
                    let mut r = self.pend_r.drain(..).collect::<Vec<_>>();
                    r.resize(l.len(), 0.0);
                    let frames = resampler
                        .process_partial(Some(&[l, r]), None)
                        .context("resample tail")?;
                    push_interleaved(&mut produced, &frames[0], &frames[1]);
                    self.eof_out = true;
                }
            } else {
                break;
            }
            if produced.is_empty() {
                if self.eof_out {
                    break;
                }
                continue;
            }
            let need = max_frames - out.len() / 2;
            let have = produced.len() / 2;
            if have <= need {
                out.extend_from_slice(&produced);
            } else {
                out.extend_from_slice(&produced[..need * 2]);
                self.res_pend.extend_from_slice(&produced[need * 2..]);
            }
        }
        Ok(out)
    }

    /// Decode one packet into the pending source buffers. `false` when the source is exhausted.
    fn decode_packet(&mut self) -> Result<bool> {
        if self.eof_src {
            return Ok(false);
        }
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(SymError::IoError(e)) => {
                    self.io_retries += 1;
                    self.error = Some(format!("读取错误（第 {} 次）: {e}", self.io_retries));
                    if self.io_retries <= 5 {
                        std::thread::sleep(std::time::Duration::from_millis(40));
                        continue;
                    }
                    self.eof_src = true;
                    return Ok(false);
                }
                Err(e) => {
                    self.error = Some(format!("读取错误: {e}"));
                    self.eof_src = true;
                    return Ok(false);
                }
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(buf) => {
                    push_audio_ref(&mut self.pend_l, &mut self.pend_r, self.channels, &buf);
                    return Ok(!self.pend_l.is_empty());
                }
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => {
                    self.error = Some(format!("解码错误: {e}"));
                    self.eof_src = true;
                    return Ok(false);
                }
            }
        }
    }
}

fn push_interleaved(out: &mut Vec<f32>, left: &[f32], right: &[f32]) {
    let n = left.len().min(right.len());
    for i in 0..n {
        out.push(left[i]);
        out.push(right[i]);
    }
}

fn push_audio_ref(left: &mut Vec<f32>, right: &mut Vec<f32>, channels: usize, buf: &AudioBufferRef<'_>) {
    let before = left.len();
    match buf {
        AudioBufferRef::F32(b) => {
            let chs = b.spec().channels.count().min(channels.max(1));
            if chs == 0 {
                return;
            }
            left.extend_from_slice(b.chan(0));
            if chs >= 2 {
                right.extend_from_slice(b.chan(1));
            }
        }
        AudioBufferRef::S16(b) => push_converted(left, right, b, |x| x as f32 / 32768.0),
        AudioBufferRef::S24(b) => push_converted(left, right, b, |x| x.inner() as f32 / 8_388_608.0),
        AudioBufferRef::S32(b) => push_converted(left, right, b, |x| x as f32 / 2_147_483_648.0),
        AudioBufferRef::F64(b) => push_converted(left, right, b, |x| x as f32),
        AudioBufferRef::U8(b) => push_converted(left, right, b, |x| (x as f32 - 128.0) / 128.0),
        AudioBufferRef::U16(b) => {
            push_converted(left, right, b, |x| (x as f32 - 32768.0) / 32768.0)
        }
        AudioBufferRef::U24(b) => push_converted(left, right, b, |x| {
            (x.inner() as f32 - 8_388_608.0) / 8_388_608.0
        }),
        AudioBufferRef::U32(b) => push_converted(left, right, b, |x| {
            (x as f32 - 2_147_483_648.0) / 2_147_483_648.0
        }),
        AudioBufferRef::S8(b) => push_converted(left, right, b, |x| x as f32 / 128.0),
    }
    if right.len() < left.len() {
        let start = right.len().saturating_sub(left.len() - before);
        let _ = start;
        let extra = left[right.len()..].to_vec();
        right.extend_from_slice(&extra);
    }
}

fn push_converted<T>(
    left: &mut Vec<f32>,
    right: &mut Vec<f32>,
    buf: &symphonia::core::audio::AudioBuffer<T>,
    f: impl Fn(T) -> f32,
) where
    T: symphonia::core::sample::Sample + Copy,
{
    let chs = buf.spec().channels.count();
    if chs == 0 {
        return;
    }
    for &s in buf.chan(0) {
        left.push(f(s));
    }
    if chs >= 2 {
        for &s in buf.chan(1) {
            right.push(f(s));
        }
    }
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

    #[test]
    fn stream_matches_full_decode_length() {
        let path = std::env::temp_dir().join("hifi-stream-smoke.wav");
        write_tone_wav(&path, 8_000, 2400);
        let full = decode_file(&path, 8_000).expect("full");
        let mut stream = PcmStream::open(&path, 8_000).expect("stream");
        let mut got = Vec::new();
        while !stream.is_eof() {
            let chunk = stream.pull(512).expect("pull");
            if chunk.is_empty() {
                break;
            }
            got.extend_from_slice(&chunk);
        }
        let frames_full = full.samples.len() / 2;
        let frames_stream = got.len() / 2;
        assert!(
            frames_stream + 8 >= frames_full && frames_stream <= frames_full + 8,
            "stream {frames_stream} full {frames_full}"
        );
        let _ = std::fs::remove_file(&path);
    }

    fn write_tone_wav(path: &std::path::Path, sr: u32, frames: u32) {
        let mut body = Vec::with_capacity(frames as usize * 4);
        for i in 0..frames {
            let s = ((i as f32 * 440.0 * 2.0 * std::f32::consts::PI / sr as f32).sin() * 8000.0) as i16;
            body.extend_from_slice(&s.to_le_bytes());
            body.extend_from_slice(&s.to_le_bytes());
        }
        let data_len = body.len() as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&body);
        std::fs::write(path, wav).unwrap();
    }

    #[test]
    fn downmix_keeps_stereo_untouched() {
        let l = vec![0.25, -0.5];
        let r = vec![0.75, 0.5];
        let (out_l, out_r) = downmix_to_stereo(&[l.clone(), r.clone()]);
        assert_eq!(out_l, l);
        assert_eq!(out_r, r);
    }

    #[test]
    fn downmix_folds_centre_and_surrounds() {
        // FL, FR, C, LFE, SL, SR
        let chans = vec![
            vec![1.0f32, 0.0],
            vec![0.0f32, 1.0],
            vec![0.5f32, 0.5],
            vec![1.0f32, 1.0],
            vec![0.5f32, 0.0],
            vec![0.0f32, 0.5],
        ];
        let (l, r) = downmix_to_stereo(&chans);
        const S: f32 = 0.707_106_78;
        let g = 1.0 / (1.0 + S + S);
        // LFE is dropped on purpose.
        assert!((l[0] - (1.0 + S * 0.5 + S * 0.5) * g).abs() < 1e-5);
        assert!((r[0] - (S * 0.5) * g).abs() < 1e-5);
        assert!((l[1] - (S * 0.5) * g).abs() < 1e-5);
        assert!((r[1] - (1.0 + S * 0.5 + S * 0.5) * g).abs() < 1e-5);
    }

    #[test]
    #[ignore]
    fn analyze_decoded_clicks() {
        let Ok(p) = std::env::var("CHIFI_FLAC") else { return };
        for target in [48000u32, 96000u32] {
        let d = decode_file(std::path::Path::new(&p), target).expect("decode");
        let s = &d.samples;
        let mut peak = 0.0f32;
        let mut maxd = 0.0f32;
        let mut clicks = 0usize;
        let mut prev_l = 0.0f32;
        let mut prev_r = 0.0f32;
        for (i, &v) in s.iter().enumerate() {
            assert!(v.is_finite(), "non-finite at {i}");
            peak = peak.max(v.abs());
            if i % 2 == 0 {
                let delta = (v - prev_l).abs();
                if delta > maxd { maxd = delta; }
                if delta > 0.5 { clicks += 1; if clicks <= 12 { println!("click at frame {} (mod 512 = {})", i/2, (i/2)%512); } }
                prev_l = v;
            } else {
                let delta = (v - prev_r).abs();
                if delta > maxd { maxd = delta; }
                if delta > 0.5 { clicks += 1; }
                prev_r = v;
            }
        }
        println!(
            "target={target} frames={} sr={} peak={peak:.4} max_delta={maxd:.4} clicks={clicks}",
            s.len() / 2, d.sample_rate
        );
        }
    }

    #[test]
    fn streamed_resample_keeps_every_sample() {
        let sr = 44_100u32;
        let n = sr as usize;
        let mut body = Vec::with_capacity(n * 4);
        for i in 0..n {
            let v = (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / sr as f32).sin() * 0.5;
            let s = (v * 32_767.0) as i16;
            body.extend_from_slice(&s.to_le_bytes());
            body.extend_from_slice(&s.to_le_bytes());
        }
        let data_len = body.len() as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&body);
        let path = std::env::temp_dir().join("chifi-stream-resample-test.wav");
        std::fs::write(&path, &wav).unwrap();

        let mut stream = PcmStream::open(&path, 48_000).unwrap();
        let mut frames = 0usize;
        let mut prev_l = 0.0f32;
        let mut max_jump = 0.0f32;
        loop {
            let out = stream.pull(137).unwrap();
            if out.is_empty() {
                break;
            }
            for f in out.chunks_exact(2) {
                if frames > 0 {
                    max_jump = max_jump.max((f[0] - prev_l).abs());
                }
                prev_l = f[0];
                frames += 1;
            }
        }
        let _ = std::fs::remove_file(&path);
        assert!((frames as i64 - 48_000).abs() < 1_024, "frames={frames}");
        assert!(max_jump < 0.2, "lost samples at pull boundary: {max_jump}");
    }

    #[test]
    #[ignore]
    fn stream_real_flac() {
        let Ok(p) = std::env::var("CHIFI_FLAC") else { return };
        let mut s = PcmStream::open(std::path::Path::new(&p), 48000).expect("open");
        let mut frames = 0usize;
        let mut iters = 0usize;
        loop {
            let out = s.pull(2048).expect("pull");
            iters += 1;
            if out.is_empty() {
                break;
            }
            frames += out.len() / 2;
            if iters % 200 == 0 { println!("iter={iters} frames={frames} secs={:.1}", frames as f64/48000.0); }
            assert!(iters < 500_000, "runaway pull loop");
            if frames > 20_000_000 {
                break;
            }
        }
        println!("frames={frames} iters={iters} secs={:.2}", frames as f64 / 48000.0);
    }
}




