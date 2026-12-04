//! Lightweight F0 / melody pitch contour for the UI (autocorrelation, vocal-ish band).

/// Time series of estimated fundamental frequency (Hz). `0` = unvoiced / silent.
#[derive(Clone, Debug, Default)]
pub struct PitchContour {
    pub cols: usize,
    pub hz: Vec<f32>,
    /// Confidence / voicing strength in `[0, 1]` aligned with `hz`.
    pub conf: Vec<f32>,
}

impl PitchContour {
    pub fn empty() -> Self {
        Self::default()
    }
}

/// Estimate a pitch contour from mono PCM (e.g. live window at full sample rate).
///
/// Uses normalized autocorrelation in an approximate vocal / melody band
/// (~80–800 Hz). Not a full multi-pitch separator, but tracks the dominant
/// pitched component (often lead vocal / main melody on music mixes).
pub fn contour_from_mono(mono: &[f32], sample_rate: u32, cols: usize) -> PitchContour {
    if mono.len() < 64 || cols == 0 || sample_rate < 2000 {
        return PitchContour::empty();
    }
    let sr = sample_rate as f32;
    let lag_max = ((sr / 80.0) as usize).clamp(8, mono.len() / 2);
    let lag_min = ((sr / 800.0) as usize).clamp(2, lag_max.saturating_sub(1));
    // ~40 ms analysis window, hop across the buffer.
    let win = ((sr * 0.04) as usize).clamp(256, 4096).min(mono.len());
    let hop = (mono.len().saturating_sub(win) / cols.max(1)).max(1);

    let mut hz = vec![0.0f32; cols];
    let mut conf = vec![0.0f32; cols];

    for c in 0..cols {
        let start = (c * hop).min(mono.len().saturating_sub(win));
        let slice = &mono[start..start + win];
        let (f0, c0) = estimate_f0(slice, sr, lag_min, lag_max);
        hz[c] = f0;
        conf[c] = c0;
    }

    cleanup_contour(&mut hz, &mut conf);
    PitchContour { cols, hz, conf }
}

/// Full-track overview: sample short windows at original rate so F0 stays valid
/// (unlike magnitude spectrogram overview which may heavily decimate).
pub fn contour_from_stereo_overview(
    samples: &[f32],
    sample_rate: u32,
    cols: usize,
) -> PitchContour {
    let frames = samples.len() / 2;
    if frames < 64 || cols == 0 || sample_rate < 2000 {
        return PitchContour::empty();
    }
    let sr = sample_rate as f32;
    let win = ((sr * 0.04) as usize).clamp(256, 4096).min(frames);
    let lag_max = ((sr / 80.0) as usize).clamp(8, win / 2);
    let lag_min = ((sr / 800.0) as usize).clamp(2, lag_max.saturating_sub(1));

    let mut hz = vec![0.0f32; cols];
    let mut conf = vec![0.0f32; cols];
    let mut mono = vec![0.0f32; win];

    for c in 0..cols {
        let center = ((c as f64 + 0.5) / cols as f64 * frames as f64) as usize;
        let start = center.saturating_sub(win / 2).min(frames.saturating_sub(win));
        for i in 0..win {
            let f = start + i;
            mono[i] = (samples[f * 2] + samples[f * 2 + 1]) * 0.5;
        }
        let (f0, c0) = estimate_f0(&mono, sr, lag_min, lag_max);
        hz[c] = f0;
        conf[c] = c0;
    }

    cleanup_contour(&mut hz, &mut conf);
    PitchContour { cols, hz, conf }
}

fn cleanup_contour(hz: &mut [f32], conf: &mut [f32]) {
    let cols = hz.len();
    for i in 1..cols.saturating_sub(1) {
        if conf[i] < 0.25 {
            hz[i] = 0.0;
            continue;
        }
        let a = hz[i - 1];
        let b = hz[i];
        let c = hz[i + 1];
        if a > 0.0 && c > 0.0 && b > 0.0 {
            let mut v = [a, b, c];
            v.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
            let med = v[1];
            if (b - med).abs() / med.max(1.0) > 0.35 {
                hz[i] = med;
            }
        }
    }
}

fn estimate_f0(win: &[f32], sr: f32, lag_min: usize, lag_max: usize) -> (f32, f32) {
    let n = win.len();
    if n < lag_max + 8 {
        return (0.0, 0.0);
    }
    // RMS gate — skip near-silence.
    let mut energy = 0.0f32;
    for &s in win {
        energy += s * s;
    }
    energy = (energy / n as f32).sqrt();
    if energy < 0.008 {
        return (0.0, 0.0);
    }

    // Mean-remove.
    let mean = win.iter().sum::<f32>() / n as f32;
    let mut x = vec![0.0f32; n];
    for (i, &s) in win.iter().enumerate() {
        x[i] = s - mean;
    }

    let mut best_lag = 0usize;
    let mut best_r = 0.0f32;
    let mut r0 = 0.0f32;
    for &v in &x {
        r0 += v * v;
    }
    if r0 < 1e-10 {
        return (0.0, 0.0);
    }

    for lag in lag_min..=lag_max.min(n - 1) {
        let mut num = 0.0f32;
        let mut d1 = 0.0f32;
        let mut d2 = 0.0f32;
        let m = n - lag;
        for i in 0..m {
            let a = x[i];
            let b = x[i + lag];
            num += a * b;
            d1 += a * a;
            d2 += b * b;
        }
        let den = (d1 * d2).sqrt().max(1e-12);
        let r = num / den;
        if r > best_r {
            best_r = r;
            best_lag = lag;
        }
    }

    if best_lag == 0 || best_r < 0.45 {
        return (0.0, best_r.clamp(0.0, 1.0));
    }

    // Parabolic refinement around the peak lag.
    let r_at = |lag: usize| -> f32 {
        if lag == 0 || lag >= n {
            return 0.0;
        }
        let mut num = 0.0f32;
        let mut d1 = 0.0f32;
        let mut d2 = 0.0f32;
        let m = n - lag;
        for i in 0..m {
            let a = x[i];
            let b = x[i + lag];
            num += a * b;
            d1 += a * a;
            d2 += b * b;
        }
        num / (d1 * d2).sqrt().max(1e-12)
    };
    let mut lag_f = best_lag as f32;
    if best_lag > lag_min && best_lag < lag_max {
        let ym1 = r_at(best_lag - 1);
        let y0 = best_r;
        let yp1 = r_at(best_lag + 1);
        let denom = 2.0 * (2.0 * y0 - yp1 - ym1);
        if denom.abs() > 1e-6 {
            lag_f = best_lag as f32 + (ym1 - yp1) / denom;
        }
    }

    let f0 = sr / lag_f.max(1.0);
    if !(80.0..=800.0).contains(&f0) {
        return (0.0, best_r.clamp(0.0, 1.0));
    }
    (f0, best_r.clamp(0.0, 1.0))
}
