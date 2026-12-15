//! Symphonia-based decoder → interleaved stereo f32 at a target sample rate.

use anyhow::{anyhow, Context, Result};
use rubato::{FftFixedIn, Resampler};
use std::fs::File;
use std::path::Path;
use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::formats::FormatReader;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTagKey, Value};
use symphonia::core::probe::Hint;
use symphonia::core::units::TimeBase;

pub struct DecodedTrack {
    pub sample_rate: u32,
    #[allow(dead_code)]
    pub channels: usize,
    /// Interleaved stereo f32 (always 2 channels after decode).
    pub samples: Vec<f32>,
    pub duration_secs: f64,
}

#[derive(Clone, Debug, Default)]
pub struct ProbeInfo {
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub channels: u8,
    /// Bits per sample when known (1 = DSD, 16/24/32 = PCM). 0 = unknown.
    pub bit_depth: u8,
    /// Embedded title / artist / album / genre when the file has tags.
    /// Empty means "not present"; callers keep their filename-derived fallback.
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    /// ReplayGain track gain in dB (None = tag absent).
    pub rg_track_gain_db: Option<f32>,
    pub rg_album_gain_db: Option<f32>,
    pub rg_track_peak: Option<f32>,
    pub rg_album_peak: Option<f32>,
    /// True once metadata was inspected (even if no RG tags).
    pub rg_probed: bool,
    /// True when the embedded title/artist/album tags were parsed.
    pub tags_probed: bool,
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
    // Resolve non-native containers before probing. Some WavPack files carry
    // an embedded RIFF/WAVE header (the original WAV properties); Symphonia's
    // probe then treats the compressed blocks as 32-bit float PCM, which plays
    // as loud noise. ffmpeg has to transcode those files first.
    let playable = crate::transcode::ensure_playable(path).map_err(|e| anyhow!(e))?;
    decode_pcm_file(&playable, target_sr)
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

/// Turn already-decoded stereo planar samples into the final interleaved track.
/// Used by DSD→PCM when the optional WAV cache cannot be written.
pub fn decode_stereo_planes(
    left: &[f32],
    right: &[f32],
    src_sr: u32,
    target_sr: u32,
) -> Result<DecodedTrack> {
    let (left, right, out_sr) = if src_sr != target_sr {
        resample_stereo(left, right, src_sr, target_sr)?
    } else {
        (left.to_vec(), right.to_vec(), src_sr)
    };
    let n = left.len().min(right.len());
    let mut interleaved = Vec::with_capacity(n * 2);
    for i in 0..n {
        interleaved.push(left[i]);
        interleaved.push(right[i]);
    }
    Ok(DecodedTrack {
        sample_rate: out_sr,
        channels: 2,
        duration_secs: n as f64 / out_sr.max(1) as f64,
        samples: interleaved,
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
    src_sr: u32,
    dst_sr: u32,
    time_base: Option<TimeBase>,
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
        // See decode_file: never let a compressed container with an embedded
        // RIFF header be probed as PCM.
        let playable = crate::transcode::ensure_playable(path).map_err(|e| anyhow!(e))?;
        Self::open_raw(&playable, target_sr)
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
        let time_base = track.codec_params.time_base;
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
            src_sr,
            dst_sr,
            time_base,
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

    /// Seek the source stream and discard any small pre-roll so the next
    /// `pull()` starts at the requested time. Returns the actual seek time.
    /// This is what makes CUE/next-track jumps fast instead of decoding and
    /// playing every intervening sample.
    pub fn seek(&mut self, secs: f64) -> Result<f64> {
        let secs = secs.max(0.0);
        let time = symphonia::core::units::Time::new(secs.trunc() as u64, secs.fract());
        let seeked = self.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(self.track_id),
            },
        )?;
        self.decoder.reset();
        self.pend_l.clear();
        self.pend_r.clear();
        self.res_pend.clear();
        self.error = None;
        self.io_retries = 0;
        self.eof_src = false;
        self.eof_out = false;
        if self.resampler.is_some() {
            self.resampler = Some(
                FftFixedIn::<f32>::new(
                    self.src_sr as usize,
                    self.dst_sr as usize,
                    1024,
                    2,
                    2,
                )
                .context("resample after seek")?,
            );
        }
        let actual_secs = if let Some(tb) = self.time_base {
            let t = tb.calc_time(seeked.actual_ts);
            t.seconds as f64 + t.frac
        } else {
            seeked.actual_ts as f64 / self.src_sr.max(1) as f64
        };
        // Accurate seeks may land slightly before the requested point. Drop
        // that pre-roll here so the audible start is exact.
        let mut pos_secs = actual_secs;
        let mut skip =
            ((secs - actual_secs).max(0.0) * self.dst_sr as f64).round() as usize;
        while skip > 0 {
            let take = skip.min(8192);
            let chunk = self.pull(take)?;
            if chunk.is_empty() {
                break;
            }
            let consumed = chunk.len() / 2;
            if consumed == 0 {
                break;
            }
            pos_secs += consumed as f64 / self.dst_sr as f64;
            skip = skip.saturating_sub(consumed);
        }
        Ok(pos_secs)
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
            ingest_tags(rev.tags(), &mut rg);
        }
    }
    {
        let mut md = probed.format.metadata();
        let _ = md.skip_to_latest();
        if let Some(rev) = md.current() {
            ingest_tags(rev.tags(), &mut rg);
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
        title: rg.title.clone(),
        artist: rg.artist(),
        album: rg.album.clone(),
        genre: rg.genre.clone(),
        rg_track_gain_db: rg.track_gain,
        rg_album_gain_db: rg.album_gain,
        rg_track_peak: rg.track_peak,
        rg_album_peak: rg.album_peak,
        rg_probed: true,
        tags_probed: true,
    })
}

#[derive(Default)]
struct RgScratch {
    track_gain: Option<f32>,
    album_gain: Option<f32>,
    track_peak: Option<f32>,
    album_peak: Option<f32>,
    title: String,
    artist: String,
    album_artist: String,
    performer: String,
    album: String,
    genre: String,
}

impl RgScratch {
    fn any(&self) -> bool {
        self.track_gain.is_some()
            || self.album_gain.is_some()
            || self.track_peak.is_some()
            || self.album_peak.is_some()
            || !self.title.is_empty()
            || !self.artist.is_empty()
            || !self.album.is_empty()
    }

    fn artist(&self) -> String {
        if !self.artist.is_empty() {
            self.artist.clone()
        } else if !self.album_artist.is_empty() {
            self.album_artist.clone()
        } else {
            self.performer.clone()
        }
    }
}

fn set_tag(slot: &mut String, value: &Value) {
    if !slot.is_empty() {
        return;
    }
    let text = match value {
        Value::String(s) => s.trim().to_string(),
        Value::SignedInt(n) => n.to_string(),
        Value::UnsignedInt(n) => n.to_string(),
        Value::Float(n) => n.to_string(),
        _ => return,
    };
    // A tag with only replacement characters / question marks is worse than the
    // filename fallback (bad legacy encodings). Leave the slot empty instead.
    if text.is_empty()
        || text.contains('\u{fffd}')
        || text.chars().all(|c| c == '?' || c.is_whitespace())
    {
        return;
    }
    *slot = text;
}

fn ingest_tags(tags: &[symphonia::core::meta::Tag], rg: &mut RgScratch) {
    for tag in tags {
        match tag.std_key {
            Some(StandardTagKey::TrackTitle) => set_tag(&mut rg.title, &tag.value),
            Some(StandardTagKey::Artist) => set_tag(&mut rg.artist, &tag.value),
            Some(StandardTagKey::AlbumArtist) => {
                set_tag(&mut rg.album_artist, &tag.value)
            }
            Some(StandardTagKey::Performer) => set_tag(&mut rg.performer, &tag.value),
            Some(StandardTagKey::Album) => set_tag(&mut rg.album, &tag.value),
            Some(StandardTagKey::Genre) => set_tag(&mut rg.genre, &tag.value),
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
                } else if key == "title" {
                    set_tag(&mut rg.title, &tag.value);
                } else if key == "artist" {
                    set_tag(&mut rg.artist, &tag.value);
                } else if key == "albumartist" || key == "album_artist" || key == "album artist" {
                    set_tag(&mut rg.album_artist, &tag.value);
                } else if key == "performer" {
                    set_tag(&mut rg.performer, &tag.value);
                } else if key == "album" {
                    set_tag(&mut rg.album, &tag.value);
                } else if key == "genre" {
                    set_tag(&mut rg.genre, &tag.value);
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
    if &magic == b"FRM8" {
        return probe_dff_info(path);
    }
    if &magic != b"DSD " {
        return None;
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
        // DSF stores an ID3v2 chunk at the file offset in the DSD header.
        let tags = read_dsf_id3_tags(path);
        let artist = tags.artist();
        Some(ProbeInfo {
            duration_secs: secs,
            sample_rate: sample_rate_u32,
            channels: 2,
            bit_depth: 1, // DSD 1-bit
            title: tags.title,
            artist,
            album: tags.album,
            genre: tags.genre,
            rg_track_gain_db: tags.track_gain,
            rg_album_gain_db: tags.album_gain,
            rg_track_peak: tags.track_peak,
            rg_album_peak: tags.album_peak,
            rg_probed: true,
            tags_probed: true,
        })
    } else {
        None
    }
}

/// Parse the ID3v2 metadata chunk a DSF file points to (offset @ byte 20).
fn read_dsf_id3_tags(path: &Path) -> RgScratch {
    use std::io::{Read, Seek, SeekFrom};
    let mut tags = RgScratch::default();
    let Ok(mut f) = File::open(path) else {
        return tags;
    };
    let mut header = [0u8; 28];
    if f.read_exact(&mut header).is_err() || &header[0..4] != b"DSD " {
        return tags;
    }
    let meta_ptr = u64::from_le_bytes(header[20..28].try_into().unwrap());
    if meta_ptr == 0 {
        return tags;
    }
    if f.seek(SeekFrom::Start(meta_ptr)).is_err() {
        return tags;
    }
    let mut id3_header = [0u8; 10];
    if f.read_exact(&mut id3_header).is_err() || &id3_header[0..3] != b"ID3" {
        return tags;
    }
    let size = ((id3_header[6] as usize & 0x7f) << 21)
        | ((id3_header[7] as usize & 0x7f) << 14)
        | ((id3_header[8] as usize & 0x7f) << 7)
        | (id3_header[9] as usize & 0x7f);
    // Cover art can live in the tag; cap the read so a malformed size cannot
    // allocate an unbounded buffer.
    if size == 0 || size > 32 * 1024 * 1024 {
        return tags;
    }
    if f.seek(SeekFrom::Start(meta_ptr)).is_err() {
        return tags;
    }
    let mut raw = vec![0u8; 10 + size];
    if f.read_exact(&mut raw).is_err() {
        return tags;
    }
    let cursor = std::io::Cursor::new(raw);
    let mut stream = MediaSourceStream::new(Box::new(cursor), Default::default());
    let mut builder = symphonia::core::meta::MetadataBuilder::new();
    if symphonia_metadata::id3v2::read_id3v2(&mut stream, &mut builder).is_ok() {
        let revision = builder.metadata();
        ingest_tags(revision.tags(), &mut tags);
    }
    tags
}

/// DSDIFF (`.dff`) header probe: duration (uncompressed DSD only), rate, channel
/// count and the optional top-level `ID3 ` chunk used by many tagging tools.
fn probe_dff_info(path: &Path) -> Option<ProbeInfo> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path).ok()?;
    let mut head = [0u8; 16];
    f.read_exact(&mut head).ok()?;
    if &head[0..4] != b"FRM8" || &head[12..16] != b"DSD " {
        return None;
    }
    let form_size = u64::from_be_bytes(head[4..12].try_into().ok()?);
    let form_end = 12u64.saturating_add(form_size);
    let mut pos: u64 = 16;
    let mut rate: Option<u32> = None;
    let mut channels: Option<u8> = None;
    let mut compression: Option<[u8; 4]> = None;
    let mut data_len: u64 = 0;
    let mut tags = RgScratch::default();
    while pos + 12 <= form_end {
        if f.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let mut chunk = [0u8; 12];
        if f.read_exact(&mut chunk).is_err() {
            break;
        }
        let id = &chunk[0..4];
        let size = u64::from_be_bytes(chunk[4..12].try_into().ok()?);
        if size > form_end.saturating_sub(pos).saturating_sub(12) {
            break;
        }
        if id == b"PROP" && size <= 1 << 20 {
            let mut body = vec![0u8; size as usize];
            if f.read_exact(&mut body).is_err() {
                break;
            }
            if body.len() >= 4 && &body[0..4] == b"SND " {
                let mut ip = 4usize;
                while ip + 12 <= body.len() {
                    let iid = &body[ip..ip + 4];
                    let isz = u64::from_be_bytes(body[ip + 4..ip + 12].try_into().ok()?)
                        as usize;
                    let start = ip + 12;
                    let end = start.saturating_add(isz).min(body.len());
                    if end <= start {
                        break;
                    }
                    let data = &body[start..end];
                    if iid == b"FS  " && data.len() >= 4 {
                        rate = Some(u32::from_be_bytes(data[0..4].try_into().ok()?));
                    } else if iid == b"CHNL" && data.len() >= 2 {
                        channels = Some(u16::from_be_bytes(data[0..2].try_into().ok()?) as u8);
                    } else if iid == b"CMPR" && data.len() >= 4 {
                        compression = Some(data[0..4].try_into().ok()?);
                    }
                    ip = end.saturating_add(isz & 1);
                }
            }
        } else if id == b"DSD " {
            data_len = size;
        } else if id == b"ID3 " && size > 10 && size <= 32 * 1024 * 1024 {
            let mut raw = vec![0u8; size as usize];
            if f.read_exact(&mut raw).is_ok() {
                let cursor = std::io::Cursor::new(raw);
                let mut stream = MediaSourceStream::new(Box::new(cursor), Default::default());
                let mut builder = symphonia::core::meta::MetadataBuilder::new();
                if symphonia_metadata::id3v2::read_id3v2(&mut stream, &mut builder).is_ok() {
                    let revision = builder.metadata();
                    ingest_tags(revision.tags(), &mut tags);
                }
            }
        }
        pos = pos
            .saturating_add(12)
            .saturating_add(size)
            .saturating_add(size & 1);
    }
    let rate = rate?;
    if rate == 0 {
        return None;
    }
    let channels = channels.unwrap_or(2).max(1);
    let seconds = if compression.unwrap_or(*b"DSD ") == *b"DSD " && data_len > 0 {
        (data_len as f64 / channels as f64) * 8.0 / rate as f64
    } else {
        0.0
    };
    let artist = tags.artist();
    Some(ProbeInfo {
        duration_secs: seconds,
        sample_rate: rate,
        channels,
        bit_depth: 1,
        title: tags.title,
        artist,
        album: tags.album,
        genre: tags.genre,
        rg_track_gain_db: tags.track_gain,
        rg_album_gain_db: tags.album_gain,
        rg_track_peak: tags.track_peak,
        rg_album_peak: tags.album_peak,
        rg_probed: true,
        tags_probed: true,
    })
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

    #[test]
    fn stream_seek_lands_at_the_requested_sample() {
        let dir = std::env::temp_dir().join(format!(
            "chifi-seek-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("seek.wav");
        write_tone_wav(&path, 8_000, 32_000);
        let full = decode_file(&path, 8_000).expect("full decode");
        let mut stream = PcmStream::open(&path, 8_000).expect("stream");
        let actual = stream.seek(1.5).expect("seek");
        assert!((actual - 1.5).abs() < 0.05, "actual={actual}");
        let mut got = Vec::new();
        while got.len() < 128 {
            let chunk = stream.pull(32).expect("pull after seek");
            if chunk.is_empty() {
                break;
            }
            got.extend_from_slice(&chunk);
        }
        assert_eq!(got.len(), 128);
        let expected = &full.samples[12_000 * 2..12_000 * 2 + 128];
        for (a, b) in got.iter().zip(expected) {
            assert!((a - b).abs() < 1e-3, "seek sample mismatch: {a} vs {b}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_seek_with_resampler_produces_audio() {
        let dir = std::env::temp_dir().join(format!(
            "chifi-seek-resample-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("seek-resample.wav");
        write_tone_wav(&path, 44_100, 44_100 * 3);
        let mut stream = PcmStream::open(&path, 48_000).expect("stream");
        let actual = stream.seek(1.0).expect("seek with resampler");
        assert!((actual - 1.0).abs() < 0.1, "actual={actual}");
        let got = stream.pull(256).expect("pull after resampled seek");
        assert_eq!(got.len(), 512);
        let rms = (got.iter().map(|v| v * v).sum::<f32>() / got.len() as f32).sqrt();
        assert!(rms > 0.01, "silence after resampled seek: rms={rms}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn real_flac_seek_smoke() {
        let Ok(p) = std::env::var("CHIFI_FLAC_SEEK_TEST") else {
            return;
        };
        let mut stream = PcmStream::open(std::path::Path::new(&p), 48_000).expect("open");
        let started = std::time::Instant::now();
        let actual = stream.seek(700.0).expect("FLAC seek");
        let chunk = stream.pull(2048).expect("pull after FLAC seek");
        eprintln!(
            "FLAC seek -> {actual:.2}s in {:.2}s, {} samples",
            started.elapsed().as_secs_f64(),
            chunk.len()
        );
        assert!(!chunk.is_empty());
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
    fn dsf_id3_tags_replace_filename_fallback() {
        fn text_frame(id: &[u8; 4], text: &str) -> Vec<u8> {
            let mut body = vec![0u8]; // ISO-8859-1
            body.extend_from_slice(text.as_bytes());
            body.push(0);
            let mut frame = Vec::new();
            frame.extend_from_slice(id);
            frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
            frame.extend_from_slice(&[0, 0]);
            frame.extend_from_slice(&body);
            frame
        }
        let mut frames = Vec::new();
        frames.extend(text_frame(b"TIT2", "Satin Doll"));
        frames.extend(text_frame(b"TPE1", "Dewey Redman"));
        frames.extend(text_frame(b"TALB", "Venus Sampler"));
        let size = frames.len();
        let mut id3 = vec![b'I', b'D', b'3', 3, 0, 0];
        id3.extend_from_slice(&[
            ((size >> 21) & 0x7f) as u8,
            ((size >> 14) & 0x7f) as u8,
            ((size >> 7) & 0x7f) as u8,
            (size & 0x7f) as u8,
        ]);
        id3.extend_from_slice(&frames);

        let mut dsf = Vec::new();
        let meta_ptr = 28u64;
        dsf.extend_from_slice(b"DSD ");
        dsf.extend_from_slice(&28u64.to_le_bytes());
        dsf.extend_from_slice(&(meta_ptr + id3.len() as u64).to_le_bytes());
        dsf.extend_from_slice(&meta_ptr.to_le_bytes());
        dsf.extend_from_slice(&id3);

        let dir = std::env::temp_dir().join(format!(
            "chifi-dsf-id3-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tag-test.dsf");
        std::fs::write(&path, &dsf).unwrap();
        let tags = read_dsf_id3_tags(&path);
        assert_eq!(tags.title, "Satin Doll");
        assert_eq!(tags.artist(), "Dewey Redman");
        assert_eq!(tags.album, "Venus Sampler");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dff_id3_tags_and_uncompressed_duration() {
        fn push_chunk(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
            out.extend_from_slice(id);
            out.extend_from_slice(&(body.len() as u64).to_be_bytes());
            out.extend_from_slice(body);
            if body.len() % 2 == 1 {
                out.push(0);
            }
        }
        fn text_frame(id: &[u8; 4], text: &str) -> Vec<u8> {
            let mut body = vec![0u8];
            body.extend_from_slice(text.as_bytes());
            body.push(0);
            let mut frame = Vec::new();
            frame.extend_from_slice(id);
            frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
            frame.extend_from_slice(&[0, 0]);
            frame.extend_from_slice(&body);
            frame
        }
        let mut frames = Vec::new();
        frames.extend(text_frame(b"TIT2", "Satin Doll"));
        frames.extend(text_frame(b"TPE1", "Dewey Redman"));
        let mut id3 = vec![b'I', b'D', b'3', 3, 0, 0];
        id3.extend_from_slice(&[
            ((frames.len() >> 21) & 0x7f) as u8,
            ((frames.len() >> 14) & 0x7f) as u8,
            ((frames.len() >> 7) & 0x7f) as u8,
            (frames.len() & 0x7f) as u8,
        ]);
        id3.extend_from_slice(&frames);

        let mut prop_body = b"SND ".to_vec();
        push_chunk(&mut prop_body, b"FS  ", &2_822_400u32.to_be_bytes());
        push_chunk(
            &mut prop_body,
            b"CHNL",
            &[0x00, 0x02, b'S', b'L', b'F', b'T', b'S', b'R', b'G', b'T'],
        );
        push_chunk(&mut prop_body, b"CMPR", b"DSD \x0enot compressed");
        let mut dff = Vec::new();
        dff.extend_from_slice(b"FRM8");
        dff.extend_from_slice(&0u64.to_be_bytes());
        dff.extend_from_slice(b"DSD ");
        push_chunk(&mut dff, b"FVER", &[0x01, 0x05, 0x00, 0x00]);
        push_chunk(&mut dff, b"PROP", &prop_body);
        push_chunk(&mut dff, b"DSD ", &[0u8; 8]);
        push_chunk(&mut dff, b"ID3 ", &id3);
        let form_size = (dff.len() - 12) as u64;
        dff[4..12].copy_from_slice(&form_size.to_be_bytes());

        let dir = std::env::temp_dir().join(format!(
            "chifi-dff-id3-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tag-test.dff");
        std::fs::write(&path, &dff).unwrap();
        let info = probe_dsd_info(&path).expect("dff probe");
        assert_eq!(info.title, "Satin Doll");
        assert_eq!(info.artist, "Dewey Redman");
        assert_eq!(info.sample_rate, 2_822_400);
        assert_eq!(info.channels, 2);
        assert_eq!(info.bit_depth, 1);
        let expected = (8.0 / 2.0) * 8.0 / 2_822_400.0;
        assert!((info.duration_secs - expected).abs() < 1e-12);
        let _ = std::fs::remove_dir_all(&dir);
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



