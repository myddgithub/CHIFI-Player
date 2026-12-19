//! Real-time pitch shift that keeps tempo.
//!
//! A phase vocoder time-stretches the tempo-correct stream by the pitch ratio,
//! then a windowed-sinc resampler restores the original duration. Raising the
//! pitch therefore raises frequency without changing speed. Identity phase
//! locking keeps partials of accompaniment from beating against each other.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

const SEMITONE_MIN: i32 = -12;
const SEMITONE_MAX: i32 = 12;

/// FFT length. About 85 ms at 48 kHz, enough to separate bass partials.
const N: usize = 4096;
/// Analysis hop. 87.5% overlap, and still 75% overlap at +12 semitones.
const HA: usize = 512;
const BINS: usize = N / 2 + 1;
/// Half-width of the sinc kernel, in stretched samples.
const SINC_HALF: isize = 24;

pub struct PitchShifter {
    semitones: i32,
    ratio: f32,
    cutoff: f32,
    fft: Arc<dyn RealToComplex<f32>>,
    ifft: Arc<dyn ComplexToReal<f32>>,
    window: Vec<f32>,
    fft_in: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch_fwd: Vec<Complex<f32>>,
    scratch_inv: Vec<Complex<f32>>,
    time: Vec<f32>,
    mag: Vec<f32>,
    phase: Vec<f32>,
    in_l: Vec<f32>,
    in_r: Vec<f32>,
    ana_pos: usize,
    prev_l: Vec<f32>,
    prev_r: Vec<f32>,
    synth_l: Vec<f32>,
    synth_r: Vec<f32>,
    phase_ready: bool,
    ola_l: Vec<f32>,
    ola_r: Vec<f32>,
    weight: Vec<f32>,
    synth_pos: f64,
    stretch_l: Vec<f32>,
    stretch_r: Vec<f32>,
    resample_pos: f64,
    pending: Vec<f32>,
    /// Output frames held back so a callback that finishes no FFT hop still has audio.
    reserve_frames: usize,
    primed: bool,
    flushing: bool,
    flush_padded: bool,
}

impl Default for PitchShifter {
    fn default() -> Self {
        Self::new()
    }
}

impl PitchShifter {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(N);
        let ifft = planner.plan_fft_inverse(N);
        let scratch_fwd = fft.make_scratch_vec();
        let scratch_inv = ifft.make_scratch_vec();
        let mut window = vec![0.0f32; N];
        for (i, w) in window.iter_mut().enumerate() {
            // Periodic Hann so overlapped windows sum cleanly.
            *w = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos();
        }
        Self {
            semitones: 0,
            ratio: 1.0,
            cutoff: 0.5,
            fft,
            ifft,
            window,
            fft_in: vec![0.0; N],
            spectrum: vec![Complex::new(0.0, 0.0); BINS],
            scratch_fwd,
            scratch_inv,
            time: vec![0.0; N],
            mag: vec![0.0; BINS],
            phase: vec![0.0; BINS],
            in_l: Vec::new(),
            in_r: Vec::new(),
            ana_pos: 0,
            prev_l: vec![0.0; BINS],
            prev_r: vec![0.0; BINS],
            synth_l: vec![0.0; BINS],
            synth_r: vec![0.0; BINS],
            phase_ready: false,
            ola_l: Vec::new(),
            ola_r: Vec::new(),
            weight: Vec::new(),
            synth_pos: 0.0,
            stretch_l: Vec::new(),
            stretch_r: Vec::new(),
            resample_pos: 0.0,
            pending: Vec::new(),
            reserve_frames: 2048,
            primed: false,
            flushing: false,
            flush_padded: false,
        }
    }

    pub fn semitones(&self) -> i32 {
        self.semitones
    }

    pub fn set_semitones(&mut self, semitones: i32) {
        let next = semitones.clamp(SEMITONE_MIN, SEMITONE_MAX);
        if next != self.semitones {
            self.semitones = next;
            self.ratio = 2f32.powf(next as f32 / 12.0);
            // Pitching up resamples the stretched stream faster, so band-limit first.
            self.cutoff = if self.ratio > 1.0 {
                0.47 / self.ratio
            } else {
                0.5
            };
            self.reset_audio();
        }
    }

    pub fn reset(&mut self) {
        self.reset_audio();
    }

    fn reset_audio(&mut self) {
        self.in_l.clear();
        self.in_r.clear();
        self.ana_pos = 0;
        self.prev_l.fill(0.0);
        self.prev_r.fill(0.0);
        self.synth_l.fill(0.0);
        self.synth_r.fill(0.0);
        self.phase_ready = false;
        self.ola_l.clear();
        self.ola_r.clear();
        self.weight.clear();
        self.synth_pos = 0.0;
        self.stretch_l.clear();
        self.stretch_r.clear();
        self.resample_pos = 0.0;
        self.pending.clear();
        self.primed = false;
        self.flushing = false;
        self.flush_padded = false;
    }

    pub fn active(&self) -> bool {
        self.semitones != 0
    }

    /// True while delayed shifted audio is still inside the shifter.
    pub fn has_tail(&self) -> bool {
        if !self.active() {
            return false;
        }
        if self.pending.len() >= 2 {
            return true;
        }
        if self.resample_pos + 1.0 < self.stretch_l.len() as f64 {
            return true;
        }
        if self.ana_pos + N <= self.in_l.len() {
            return true;
        }
        self.flushing && !self.stretch_l.is_empty() && self.resample_pos < self.stretch_l.len() as f64
    }

    /// Replace `io` with the same number of pitch-shifted frames.
    pub fn process(&mut self, io: &mut [f32]) {
        if !self.active() || io.len() < 2 {
            return;
        }
        self.flushing = false;
        for frame in io.chunks_exact(2) {
            self.in_l.push(frame[0]);
            self.in_r.push(frame[1]);
        }
        self.render(false);
        let frames = io.len() / 2;
        // A callback can arrive before the next analysis hop, so keep at least
        // one hop plus this callback of audio queued after each emit.
        self.reserve_frames = self.reserve_frames.max(frames + HA);
        let pending_frames = self.pending.len() / 2;
        if !self.primed {
            if pending_frames >= frames + self.reserve_frames {
                self.primed = true;
            } else {
                io.fill(0.0);
                return;
            }
        }
        self.emit(io);
    }

    /// Emit delayed audio after the source has ended. Returns false when drained.
    pub fn pull(&mut self, out: &mut [f32]) -> bool {
        if !self.active() {
            out.fill(0.0);
            return false;
        }
        self.begin_flush();
        self.render(true);
        self.primed = true;
        let filled = self.pending.len().min(out.len());
        self.emit(out);
        if filled == 0 && !self.has_tail() {
            out.fill(0.0);
            false
        } else {
            self.has_tail() || filled > 0
        }
    }

    fn begin_flush(&mut self) {
        self.flushing = true;
        if self.flush_padded {
            return;
        }
        let have = self.in_l.len().saturating_sub(self.ana_pos);
        let pad = N.saturating_sub(have) + N;
        self.in_l.resize(self.in_l.len() + pad, 0.0);
        self.in_r.resize(self.in_r.len() + pad, 0.0);
        self.flush_padded = true;
    }

    fn render(&mut self, flush: bool) {
        while self.ana_pos + N <= self.in_l.len() {
            self.analyze_frame();
            self.ana_pos += HA;
        }
        self.trim_input();
        self.harvest_ola();
        self.resample_ready(flush);
    }

    fn analyze_frame(&mut self) {
        self.shift_channel(true);
        self.add_time_to_ola(true);
        self.shift_channel(false);
        self.add_time_to_ola(false);
        self.phase_ready = true;
        self.synth_pos += HA as f64 * f64::from(self.ratio);
    }

    fn shift_channel(&mut self, left: bool) {
        let src = if left { &self.in_l } else { &self.in_r };
        for i in 0..N {
            self.fft_in[i] = src[self.ana_pos + i] * self.window[i];
        }
        let _ = self.fft.process_with_scratch(
            &mut self.fft_in,
            &mut self.spectrum,
            &mut self.scratch_fwd,
        );
        for k in 0..BINS {
            let c = self.spectrum[k];
            self.mag[k] = c.norm();
            self.phase[k] = c.im.atan2(c.re);
        }

        let synth_hop = HA as f32 * self.ratio;
        let first = !self.phase_ready;
        if left {
            advance_phases(
                &mut self.prev_l,
                &mut self.synth_l,
                &self.phase,
                HA as f32,
                synth_hop,
                first,
            );
            lock_phases(&self.mag, &self.phase, &mut self.synth_l);
        } else {
            advance_phases(
                &mut self.prev_r,
                &mut self.synth_r,
                &self.phase,
                HA as f32,
                synth_hop,
                first,
            );
            lock_phases(&self.mag, &self.phase, &mut self.synth_r);
        }

        let synth = if left { &self.synth_l } else { &self.synth_r };
        for k in 0..BINS {
            let (im, re) = synth[k].sin_cos();
            self.spectrum[k] = Complex::new(self.mag[k] * re, self.mag[k] * im);
        }
        self.spectrum[0].im = 0.0;
        self.spectrum[BINS - 1].im = 0.0;

        let _ = self.ifft.process_with_scratch(
            &mut self.spectrum,
            &mut self.time,
            &mut self.scratch_inv,
        );
        let scale = 1.0 / N as f32;
        for (sample, w) in self.time.iter_mut().zip(self.window.iter()) {
            *sample *= scale * *w;
        }
    }

    fn add_time_to_ola(&mut self, left: bool) {
        let base = self.synth_pos.floor() as usize;
        let frac = (self.synth_pos - base as f64) as f32;
        let end = base + N + 1;
        if self.ola_l.len() < end {
            self.ola_l.resize(end, 0.0);
            self.ola_r.resize(end, 0.0);
            self.weight.resize(end, 0.0);
        }
        let dst = if left { &mut self.ola_l } else { &mut self.ola_r };
        for i in 0..N {
            let sample = self.time[i];
            let w = self.window[i] * self.window[i];
            let idx = base + i;
            if frac <= 1.0e-6 {
                dst[idx] += sample;
                if left {
                    self.weight[idx] += w;
                }
            } else {
                dst[idx] += sample * (1.0 - frac);
                dst[idx + 1] += sample * frac;
                if left {
                    self.weight[idx] += w * (1.0 - frac);
                    self.weight[idx + 1] += w * frac;
                }
            }
        }
    }

    fn harvest_ola(&mut self) {
        let complete = self.synth_pos.floor() as usize;
        if complete == 0 {
            return;
        }
        let n = complete.min(self.ola_l.len());
        for i in 0..n {
            let w = self.weight[i];
            if w > 1.0e-8 {
                self.stretch_l.push(self.ola_l[i] / w);
                self.stretch_r.push(self.ola_r[i] / w);
            } else {
                self.stretch_l.push(0.0);
                self.stretch_r.push(0.0);
            }
        }
        self.ola_l.drain(..n);
        self.ola_r.drain(..n);
        self.weight.drain(..n);
        self.synth_pos -= n as f64;
    }

    fn resample_ready(&mut self, flush: bool) {
        let half = SINC_HALF as usize;
        loop {
            let avail = self.stretch_l.len();
            if avail == 0 {
                break;
            }
            let center = self.resample_pos.floor() as usize;
            if flush {
                if self.resample_pos >= avail as f64 {
                    break;
                }
            } else if center + half + 2 >= avail {
                break;
            }
            let left = sinc_sample(&self.stretch_l, self.resample_pos, self.cutoff);
            let right = sinc_sample(&self.stretch_r, self.resample_pos, self.cutoff);
            self.pending.push(left);
            self.pending.push(right);
            self.resample_pos += f64::from(self.ratio);
        }
        self.trim_stretch();
    }

    fn trim_input(&mut self) {
        if self.ana_pos > 8192 {
            let drop = self.ana_pos;
            self.in_l.drain(..drop);
            self.in_r.drain(..drop);
            self.ana_pos = 0;
        }
    }

    fn trim_stretch(&mut self) {
        let keep_from = (self.resample_pos.floor() as usize).saturating_sub(SINC_HALF as usize + 2);
        if keep_from > 4096 {
            self.stretch_l.drain(..keep_from);
            self.stretch_r.drain(..keep_from);
            self.resample_pos -= keep_from as f64;
        }
    }

    fn emit(&mut self, out: &mut [f32]) {
        for (i, sample) in out.iter_mut().enumerate() {
            *sample = self.pending.get(i).copied().unwrap_or(0.0);
        }
        let take = out.len().min(self.pending.len());
        self.pending.drain(..take);
    }
}

/// Shift interleaved stereo audio and keep the original length.
///
/// The live shifter delays its output while the first windows fill. This drops
/// that leading delay and trims the flushed tail so a saved file lines up with
/// the source.
pub fn render_offline(samples: &[f32], semitones: i32) -> Vec<f32> {
    if semitones == 0 || samples.len() < 2 {
        return samples.to_vec();
    }
    let mut shifter = PitchShifter::new();
    shifter.set_semitones(semitones);
    const CHUNK: usize = 1024;
    let mut rendered = Vec::with_capacity(samples.len() + 16_384);
    let mut prime_frames = 0usize;
    for chunk in samples.chunks(CHUNK * 2) {
        let mut block = chunk.to_vec();
        shifter.process(&mut block);
        if !shifter.primed {
            prime_frames += block.len() / 2;
        }
        rendered.extend_from_slice(&block);
    }
    let mut guard = 0usize;
    while shifter.has_tail() && guard < 4096 {
        let mut tail = vec![0.0f32; CHUNK * 2];
        let more = shifter.pull(&mut tail);
        rendered.extend_from_slice(&tail);
        if !more {
            break;
        }
        guard += 1;
    }
    let drop = (prime_frames * 2).min(rendered.len());
    let mut out = rendered.split_off(drop);
    out.truncate(samples.len());
    if out.len() < samples.len() {
        out.resize(samples.len(), 0.0);
    }
    out
}

fn advance_phases(
    prev: &mut [f32],
    synth: &mut [f32],
    phase: &[f32],
    analysis_hop: f32,
    synth_hop: f32,
    first: bool,
) {
    let scale = synth_hop / analysis_hop;
    for k in 0..phase.len() {
        if first {
            synth[k] = phase[k];
        } else {
            let expected = std::f32::consts::TAU * analysis_hop * k as f32 / N as f32;
            let delta = phase[k] - prev[k];
            let deviation = princarg(delta - expected);
            synth[k] = princarg(synth[k] + (expected + deviation) * scale);
        }
        prev[k] = phase[k];
    }
}

/// Keep each spectral region coherent with its peak (Laroche-Dolson).
fn lock_phases(mag: &[f32], ana_phase: &[f32], synth: &mut [f32]) {
    let mut peaks = [0usize; 1024];
    let mut peak_count = 0usize;
    for k in 1..mag.len() - 1 {
        if mag[k] > mag[k - 1] && mag[k] >= mag[k + 1] && mag[k] > 1.0e-7 {
            if peak_count < peaks.len() {
                peaks[peak_count] = k;
                peak_count += 1;
            }
        }
    }
    if peak_count == 0 {
        return;
    }
    let mut locked = [0.0f32; BINS];
    let mut peak_i = 0usize;
    for k in 0..mag.len() {
        while peak_i + 1 < peak_count
            && (k as isize - peaks[peak_i] as isize).unsigned_abs()
                > (k as isize - peaks[peak_i + 1] as isize).unsigned_abs()
        {
            peak_i += 1;
        }
        let peak = peaks[peak_i];
        locked[k] = synth[peak] + (ana_phase[k] - ana_phase[peak]);
    }
    synth.copy_from_slice(&locked);
}

fn princarg(x: f32) -> f32 {
    x - std::f32::consts::TAU * (x / std::f32::consts::TAU).round()
}

fn sinc_sample(buf: &[f32], pos: f64, cutoff: f32) -> f32 {
    let center = pos.floor() as isize;
    let half = SINC_HALF as f64;
    let mut acc = 0.0f32;
    let mut wsum = 0.0f32;
    for k in (center - SINC_HALF)..=(center + SINC_HALF) {
        let x = pos - k as f64;
        let w = windowed_sinc(x, cutoff, half);
        let sample = if k < 0 {
            0.0
        } else {
            buf.get(k as usize).copied().unwrap_or(0.0)
        };
        acc += sample * w;
        wsum += w;
    }
    if wsum.abs() > 1.0e-8 {
        acc / wsum
    } else {
        0.0
    }
}

fn windowed_sinc(x: f64, cutoff: f32, half: f64) -> f32 {
    if x.abs() >= half {
        return 0.0;
    }
    let fc = f64::from(cutoff);
    let sinc = if x.abs() < 1.0e-12 {
        2.0 * fc
    } else {
        (std::f64::consts::TAU * fc * x).sin() / (std::f64::consts::PI * x)
    };
    let t = (x + half) / (2.0 * half);
    let window = 0.42 - 0.5 * (std::f64::consts::TAU * t).cos()
        + 0.08 * (2.0 * std::f64::consts::TAU * t).cos();
    (sinc * window) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, sr: f32, frames: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = (std::f32::consts::TAU * freq * i as f32 / sr).sin() * 0.5;
            out.push(s);
            out.push(s);
        }
        out
    }

    fn process_all(semis: i32, src: &[f32], chunk_frames: usize) -> Vec<f32> {
        let mut shifter = PitchShifter::new();
        shifter.set_semitones(semis);
        let mut out = Vec::new();
        for chunk in src.chunks(chunk_frames * 2) {
            let mut block = chunk.to_vec();
            shifter.process(&mut block);
            out.extend_from_slice(&block);
        }
        let mut guard = 0;
        while shifter.has_tail() && guard < 256 {
            let mut tail = vec![0.0f32; chunk_frames * 2];
            if !shifter.pull(&mut tail) {
                out.extend_from_slice(&tail);
                break;
            }
            out.extend_from_slice(&tail);
            guard += 1;
        }
        out
    }

    fn estimate_hz(samples: &[f32], sr: f32) -> f32 {
        let mut crossings = 0usize;
        let mut prev = samples[0];
        for frame in samples.chunks_exact(2).skip(1) {
            let s = frame[0];
            if prev <= 0.0 && s > 0.0 {
                crossings += 1;
            }
            prev = s;
        }
        let secs = (samples.len() / 2) as f32 / sr;
        crossings as f32 / secs
    }

    fn max_jump(samples: &[f32]) -> f32 {
        let mut jump = 0.0f32;
        let frames: Vec<&[f32]> = samples.chunks_exact(2).collect();
        for pair in frames.windows(2) {
            jump = jump.max((pair[1][0] - pair[0][0]).abs());
        }
        jump
    }

    fn dropout_count(samples: &[f32]) -> usize {
        let frames: Vec<&[f32]> = samples.chunks_exact(2).collect();
        let mut n = 0usize;
        for i in 1..frames.len().saturating_sub(1) {
            let prev = frames[i - 1][0];
            let cur = frames[i][0];
            let next = frames[i + 1][0];
            if cur.abs() < 1.0e-3
                && prev.abs() > 0.02
                && next.abs() > 0.02
                && prev.signum() == next.signum()
            {
                n += 1;
            }
        }
        n
    }

    fn sine_residual(samples: &[f32], freq: f32, sr: f32) -> (f32, f32) {
        let frames_n = samples.len() / 2;
        let mut sum_sin = 0.0f32;
        let mut sum_cos = 0.0f32;
        for (i, frame) in samples.chunks_exact(2).enumerate() {
            let ang = std::f32::consts::TAU * freq * i as f32 / sr;
            sum_sin += frame[0] * ang.sin();
            sum_cos += frame[0] * ang.cos();
        }
        let amp = 2.0 * (sum_sin * sum_sin + sum_cos * sum_cos).sqrt() / frames_n as f32;
        let phase0 = sum_cos.atan2(sum_sin);
        let mut err = 0.0f32;
        for (i, frame) in samples.chunks_exact(2).enumerate() {
            let ideal = (std::f32::consts::TAU * freq * i as f32 / sr + phase0).sin() * amp;
            let d = frame[0] - ideal;
            err += d * d;
        }
        (amp, (err / frames_n as f32).sqrt())
    }

    #[test]
    fn octave_up_doubles_pitch_and_keeps_block_length() {
        let sr = 48_000.0f32;
        let mut shifter = PitchShifter::new();
        shifter.set_semitones(12);
        let src = sine(440.0, sr, 96_000);
        let mut out = Vec::new();
        for chunk in src.chunks(512) {
            let mut block = chunk.to_vec();
            shifter.process(&mut block);
            out.extend_from_slice(&block);
        }
        assert_eq!(out.len(), src.len());
        let start = 36_000 * 2;
        let window = &out[start..start + 24_000 * 2];
        let hz = estimate_hz(window, sr);
        assert!(
            (820.0..940.0).contains(&hz),
            "expected about 880 Hz, got {hz}"
        );
    }

    #[test]
    fn shifted_sine_has_no_dropouts_or_clicks() {
        let sr = 48_000.0f32;
        for semis in [-12, -5, -2, 2, 5, 12] {
            let src = sine(440.0, sr, 96_000);
            let out = process_all(semis, &src, 480);
            let start = 40_000 * 2;
            let window = &out[start..start + 24_000 * 2];
            let expect = 440.0 * 2f32.powf(semis as f32 / 12.0);
            let hz = estimate_hz(window, sr);
            let jump = max_jump(window);
            let (amp, residual) = sine_residual(window, expect, sr);
            let slope = 0.5 * std::f32::consts::TAU * expect / sr;
            assert!(
                (hz - expect).abs() < expect * 0.04,
                "semis={semis} expected {expect:.1} Hz, got {hz:.1}"
            );
            assert!(
                jump < slope * 1.8 + 0.01,
                "semis={semis} discontinuity {jump:.3} sounds like a click"
            );
            assert_eq!(dropout_count(&out[20_000 * 2..]), 0, "semis={semis} dropouts");
            assert!(
                (0.47..0.53).contains(&amp),
                "semis={semis} amplitude {amp:.3} drifted"
            );
            assert!(
                residual < 0.01,
                "semis={semis} residual {residual:.4} is not a clean sine"
            );
        }
    }

    #[test]
    fn small_callback_chunks_stay_continuous() {
        let sr = 48_000.0f32;
        let src = sine(440.0, sr, 48_000);
        let out = process_all(5, &src, 128);
        let start = 30_000 * 2;
        let window = &out[start..start + 12_000 * 2];
        let expect = 440.0 * 2f32.powf(5.0 / 12.0);
        let (_, residual) = sine_residual(window, expect, sr);
        assert!(max_jump(window) < 0.08);
        assert_eq!(dropout_count(&out[16_000 * 2..]), 0);
        assert!(residual < 0.01, "residual {residual:.4}");
    }

    #[test]
    fn chord_keeps_level_without_clicks() {
        let sr = 48_000.0f32;
        let mut src = Vec::new();
        for i in 0..96_000 {
            let t = i as f32 / sr;
            let s = ((std::f32::consts::TAU * 220.0 * t).sin()
                + (std::f32::consts::TAU * 277.18 * t).sin()
                + (std::f32::consts::TAU * 329.63 * t).sin())
                * 0.2;
            src.push(s);
            src.push(s);
        }
        let out = process_all(5, &src, 480);
        let window = &out[40_000 * 2..40_000 * 2 + 24_000 * 2];
        let peak = window.iter().fold(0.0f32, |a, s| a.max(s.abs()));
        let rms = (window.chunks_exact(2).map(|f| f[0] * f[0]).sum::<f32>()
            / (window.len() / 2) as f32)
            .sqrt();
        assert!(max_jump(window) < 0.08, "chord click");
        assert!((0.50..0.70).contains(&peak), "chord peak {peak:.3}");
        assert!((0.20..0.30).contains(&rms), "chord rms {rms:.3}");
    }

    #[test]
    fn offline_render_keeps_length_pitch_and_timing() {
        let sr = 48_000.0f32;
        let frames = 48_000usize;
        let mut src = vec![0.0f32; frames * 2];
        let click_at = 12_000usize;
        src[click_at * 2] = 0.9;
        src[click_at * 2 + 1] = 0.9;
        // A short tone after the click so the tail is not silent.
        for i in 24_000..36_000 {
            let s = (std::f32::consts::TAU * 440.0 * i as f32 / sr).sin() * 0.4;
            src[i * 2] = s;
            src[i * 2 + 1] = s;
        }
        let out = render_offline(&src, 3);
        assert_eq!(out.len(), src.len());
        let mut peak_at = 0usize;
        let mut peak = 0.0f32;
        for (i, frame) in out.chunks_exact(2).enumerate().take(20_000) {
            if frame[0].abs() > peak {
                peak = frame[0].abs();
                peak_at = i;
            }
        }
        let delta = peak_at.abs_diff(click_at);
        assert!(
            delta < 3_000,
            "click moved from {click_at} to {peak_at}, delta {delta}"
        );
        let tail = &out[30_000 * 2..34_000 * 2];
        let energy = tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32;
        assert!(energy > 0.01, "shifted tail lost energy: {energy}");
    }

    #[test]
    fn zero_semitones_is_bypass() {
        let mut shifter = PitchShifter::new();
        let mut block = vec![0.25f32, -0.5, 0.75, -0.25];
        let before = block.clone();
        shifter.process(&mut block);
        assert_eq!(block, before);
    }
}
