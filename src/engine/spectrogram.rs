//! Lightweight STFT spectrogram for the UI (no external FFT crate).

/// Time × frequency heatmap, magnitudes normalized to `[0, 1]`.
#[derive(Clone, Debug, Default)]
pub struct SpecGram {
    pub cols: usize,
    pub rows: usize,
    /// Column-major: `data[col * rows + row]`. Row 0 = lowest frequency (drawn at bottom).
    pub data: Vec<f32>,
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
pub fn build_from_stereo(samples: &[f32], cols: usize, rows: usize) -> SpecGram {
    if samples.len() < 4 || cols == 0 || rows == 0 {
        return SpecGram::empty();
    }
    let frames = samples.len() / 2;
    let mut mono = Vec::with_capacity(frames);
    for i in 0..frames {
        mono.push((samples[i * 2] + samples[i * 2 + 1]) * 0.5);
    }
    build_from_mono(&mono, cols, rows)
}

/// Spectrogram for a contiguous mono slice (e.g. live window).
pub fn build_from_mono(mono: &[f32], cols: usize, rows: usize) -> SpecGram {
    if mono.len() < 32 || cols == 0 || rows == 0 {
        return SpecGram::empty();
    }

    let fft_n = next_pow2((rows * 4).clamp(512, 4096));
    let hop = (mono.len() / cols).max(1);
    let mut planner_re = vec![0.0f32; fft_n];
    let mut planner_im = vec![0.0f32; fft_n];
    let mut mags = vec![0.0f32; cols * rows];
    let mut peak = 1e-9f32;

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

        // Map FFT bins (1..fft_n/2) onto `rows` with log-ish frequency weighting.
        let usable = fft_n / 2;
        for r in 0..rows {
            // Low row = low freq. Use power-curve to emphasize mid/high a bit.
            let t0 = r as f32 / rows as f32;
            let t1 = (r + 1) as f32 / rows as f32;
            let b0 = (t0.powf(1.6) * (usable - 1) as f32) as usize;
            let b1 = ((t1.powf(1.6) * (usable - 1) as f32) as usize).max(b0 + 1);
            let mut acc = 0.0f32;
            let mut n = 0usize;
            for b in b0..b1.min(usable) {
                let re = planner_re[b];
                let im = planner_im[b];
                acc += (re * re + im * im).sqrt();
                n += 1;
            }
            let v = if n > 0 { acc / n as f32 } else { 0.0 };
            // dB-ish soft compress
            let db = (v + 1e-8).log10() * 20.0;
            let norm = ((db + 80.0) / 80.0).clamp(0.0, 1.0);
            mags[c * rows + r] = norm;
            if norm > peak {
                peak = norm;
            }
        }
    }

    // Soft normalize so quiet tracks still show color.
    if peak > 1e-6 {
        for v in &mut mags {
            *v = (*v / peak).clamp(0.0, 1.0);
        }
    }

    SpecGram {
        cols,
        rows,
        data: mags,
    }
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
    let mut peak = 1e-9f32;
    for b in 0..bars {
        let t0 = b as f32 / bars as f32;
        let t1 = (b + 1) as f32 / bars as f32;
        // Skip DC; log-ish spacing across the Nyquist range.
        let f0 = (t0.powf(1.8) * (usable - 1) as f32).max(1.0) as usize;
        let f1 = ((t1.powf(1.8) * (usable - 1) as f32) as usize).max(f0 + 1);
        let mut acc = 0.0f32;
        let mut nacc = 0usize;
        for i in f0..f1.min(usable) {
            acc += (re[i] * re[i] + im[i] * im[i]).sqrt();
            nacc += 1;
        }
        let v = if nacc > 0 { acc / nacc as f32 } else { 0.0 };
        let db = (v + 1e-8).log10() * 20.0;
        let norm = ((db + 70.0) / 70.0).clamp(0.0, 1.0);
        out[b] = norm;
        if norm > peak {
            peak = norm;
        }
    }
    if peak > 1e-6 {
        for v in &mut out {
            *v = (*v / peak).clamp(0.0, 1.0);
        }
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
