//! Lightweight STFT spectrogram for the UI (no external FFT crate).

/// Log-frequency curve of the spectrogram rows (row 0 = low).
pub const SPECTROGRAM_CURVE: f32 = 1.25;
/// Log-frequency curve of the live spectrum bars (left = low).
pub const SPECTRUM_CURVE: f32 = 1.35;
/// Analysis length of the live bar spectrum. Must match the engine window.
pub const LIVE_SPECTRUM_SECS: f64 = 0.046;

/// Time × frequency heatmap, magnitudes normalized to `[0, 1]`.
#[derive(Clone, Debug, Default)]
pub struct SpecGram {
    pub cols: usize,
    pub rows: usize,
    /// Column-major: `data[col * rows + row]`. Row 0 = lowest frequency (drawn at bottom).
    pub data: Vec<f32>,
    /// Sample rate of the PCM that was transformed. `0` if the axis is unknown.
    pub sample_rate: u32,
    pub fft_n: usize,
}

impl SpecGram {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn at(&self, col: usize, row: usize) -> f32 {
        if col >= self.cols || row >= self.rows {
            return 0.0;
        }
        self.data[col * self.rows + row]
    }
}

/// Build a spectrogram from interleaved stereo f32 samples (mono mix).
#[allow(dead_code)]
pub fn build_from_stereo(samples: &[f32], cols: usize, rows: usize, sample_rate: u32) -> SpecGram {
    if samples.len() < 4 || cols == 0 || rows == 0 {
        return SpecGram::empty();
    }
    let frames = samples.len() / 2;
    let mut mono = Vec::with_capacity(frames);
    for i in 0..frames {
        mono.push((samples[i * 2] + samples[i * 2 + 1]) * 0.5);
    }
    build_from_mono(&mono, cols, rows, sample_rate)
}

/// Spectrogram for a contiguous mono slice (e.g. live window).
pub fn build_from_mono(mono: &[f32], cols: usize, rows: usize, sample_rate: u32) -> SpecGram {
    if mono.len() < 32 || cols == 0 || rows == 0 {
        return SpecGram::empty();
    }

    let fft_n = next_pow2((rows * 4).clamp(512, 4096));
    let hop = (mono.len() / cols).max(1);
    let mut planner_re = vec![0.0f32; fft_n];
    let mut planner_im = vec![0.0f32; fft_n];
    let mut mags = vec![0.0f32; cols * rows];

    // Milder log curve (1.25) spreads high-frequency rows for hi-res material;
    // absolute dB mapping (no per-frame peak stretch) keeps headroom so it is not all red.
    const FREQ_CURVE: f32 = SPECTROGRAM_CURVE;
    const DB_FLOOR: f32 = -90.0;
    const DB_RANGE: f32 = 90.0;

    for c in 0..cols {
        let start = (c * hop).min(mono.len().saturating_sub(1));
        let end = (start + fft_n).min(mono.len());
        planner_re.fill(0.0);
        planner_im.fill(0.0);
        for (i, s) in mono[start..end].iter().enumerate() {
            // Hann window
            let w = 0.5
                - 0.5
                    * (std::f32::consts::TAU * i as f32 / (fft_n.saturating_sub(1).max(1) as f32))
                        .cos();
            planner_re[i] = *s * w;
        }
        fft_inplace(&mut planner_re, &mut planner_im);

        let usable = fft_n / 2;
        for r in 0..rows {
            let t0 = r as f32 / rows as f32;
            let t1 = (r + 1) as f32 / rows as f32;
            let b0 = (t0.powf(FREQ_CURVE) * (usable - 1) as f32).max(1.0) as usize;
            let b1 = ((t1.powf(FREQ_CURVE) * (usable - 1) as f32) as usize).max(b0 + 1);
            let mut acc = 0.0f32;
            let mut n = 0usize;
            for b in b0..b1.min(usable) {
                let re = planner_re[b];
                let im = planner_im[b];
                acc += (re * re + im * im).sqrt();
                n += 1;
            }
            // Scale by FFT length so absolute dB stays comparable across window sizes.
            let v = if n > 0 {
                (acc / n as f32) / (fft_n as f32).sqrt()
            } else {
                0.0
            };
            let db = (v + 1e-12).log10() * 20.0;
            mags[c * rows + r] = ((db - DB_FLOOR) / DB_RANGE).clamp(0.0, 1.0);
        }
    }

    SpecGram {
        cols,
        rows,
        data: mags,
        sample_rate,
        fft_n,
    }
}

/// FFT size the live bar spectrum uses for a buffer of `sample_count` frames.
pub fn spectrum_fft_n(sample_count: usize) -> usize {
    next_pow2(sample_count.min(4096).max(512))
}

/// FFT size matching [`LIVE_SPECTRUM_SECS`] at `sample_rate`.
pub fn live_spectrum_fft_n(sample_rate: u32) -> usize {
    let n = ((LIVE_SPECTRUM_SECS * sample_rate.max(1) as f64).round() as usize).max(64);
    spectrum_fft_n(n)
}

/// Normalized position `t` in 0..1 (0 = low) for `hz` on a log-frequency axis.
/// `None` when the tone sits outside the bins that were drawn.
pub fn log_freq_t(hz: f32, sample_rate: u32, fft_n: usize, curve: f32) -> Option<f32> {
    if sample_rate == 0 || fft_n < 4 || hz <= 0.0 || curve <= 0.0 {
        return None;
    }
    let bins = (fft_n / 2).saturating_sub(1).max(1) as f32;
    let bin = hz * fft_n as f32 / sample_rate as f32;
    if bin < 1.0 || bin > bins {
        return None;
    }
    Some((bin / bins).powf(1.0 / curve).clamp(0.0, 1.0))
}

fn next_pow2(n: usize) -> usize {
    let mut p = 1usize;
    while p < n {
        p <<= 1;
    }
    p.max(256)
}

/// In-place radix-2 Cooley–Tukey FFT (decimation in time).
fn fft_inplace(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two());
    debug_assert_eq!(im.len(), n);

    // Bit-reverse permutation
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2;
    while len <= n {
        let half = len / 2;
        let ang = -std::f32::consts::TAU / len as f32;
        let (wlen_re, wlen_im) = (ang.cos(), ang.sin());
        for i in (0..n).step_by(len) {
            let mut wr = 1.0f32;
            let mut wi = 0.0f32;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * wr - im[i + k + half] * wi;
                let v_im = re[i + k + half] * wi + im[i + k + half] * wr;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
                let nwr = wr * wlen_re - wi * wlen_im;
                wi = wr * wlen_im + wi * wlen_re;
                wr = nwr;
            }
        }
        len <<= 1;
    }
}

/// Instantaneous FFT magnitude bars for a live spectrum analyzer (log-frequency).
/// Returns `bars` values in `[0, 1]`.
pub fn spectrum_bars_from_mono(mono: &[f32], bars: usize) -> Vec<f32> {
    if mono.len() < 32 || bars == 0 {
        return vec![0.0; bars];
    }
    let fft_n = next_pow2(mono.len().min(4096).max(512));
    let mut re = vec![0.0f32; fft_n];
    let mut im = vec![0.0f32; fft_n];
    let n = mono.len().min(fft_n);
    for i in 0..n {
        let w = 0.5
            - 0.5 * (std::f32::consts::TAU * i as f32 / (n.saturating_sub(1).max(1) as f32)).cos();
        re[i] = mono[mono.len() - n + i] * w;
    }
    fft_inplace(&mut re, &mut im);
    let usable = fft_n / 2;
    let mut out = vec![0.0f32; bars];
    // Absolute dB scale with headroom — do NOT peak-normalize (that made every frame full-red).
    const FREQ_CURVE: f32 = SPECTRUM_CURVE;
    const DB_FLOOR: f32 = -75.0;
    const DB_RANGE: f32 = 75.0;
    for b in 0..bars {
        let t0 = b as f32 / bars as f32;
        let t1 = (b + 1) as f32 / bars as f32;
        let f0 = (t0.powf(FREQ_CURVE) * (usable - 1) as f32).max(1.0) as usize;
        let f1 = ((t1.powf(FREQ_CURVE) * (usable - 1) as f32) as usize).max(f0 + 1);
        let mut acc = 0.0f32;
        let mut nacc = 0usize;
        for i in f0..f1.min(usable) {
            acc += (re[i] * re[i] + im[i] * im[i]).sqrt();
            nacc += 1;
        }
        let v = if nacc > 0 {
            (acc / nacc as f32) / (fft_n as f32).sqrt()
        } else {
            0.0
        };
        let db = (v + 1e-12).log10() * 20.0;
        out[b] = ((db - DB_FLOOR) / DB_RANGE).clamp(0.0, 1.0);
    }
    out
}

/// Turbo-like colormap RGB in 0..1 (engine stays free of egui).
pub fn mag_to_rgb(t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    if t < 0.25 {
        let u = t / 0.25;
        (0.0, u * 0.35, 0.15 + u * 0.55)
    } else if t < 0.5 {
        let u = (t - 0.25) / 0.25;
        (0.0, 0.35 + u * 0.55, 0.70 - u * 0.40)
    } else if t < 0.75 {
        let u = (t - 0.5) / 0.25;
        (u * 0.95, 0.90 - u * 0.15, 0.30 - u * 0.30)
    } else {
        let u = (t - 0.75) / 0.25;
        (0.95 + u * 0.05, 0.75 - u * 0.55, 0.0)
    }
}


