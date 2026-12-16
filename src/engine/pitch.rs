//! Lightweight F0 / melody pitch contour for the UI (autocorrelation, vocal-ish band).

use serde::{Deserialize, Serialize};

/// Extraction settings shown in the "音韵" tab. View range doubles as the
/// search range, which keeps soprano high notes from being read an octave low.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PitchParams {
    pub f_min: f32,
    pub f_max: f32,
    /// Analysis window in milliseconds (20–60). Shorter tracks ornaments,
    /// longer is steadier for low male voices.
    pub window_ms: f32,
    /// Voicing threshold: frames below this confidence are drawn as gaps.
    pub min_conf: f32,
    /// Median-filter isolated octave jumps.
    pub smooth: bool,
    /// Largest allowed single-frame jump (semitones) before a frame is
    /// corrected against the local median. Lower is more aggressive.
    #[serde(default = "default_jump_semitones")]
    pub jump_semitones: f32,
    /// Fold near-octave errors (x2 / /2) instead of flattening them.
    #[serde(default = "default_true_fold")]
    pub fold_octaves: bool,
    /// Hann-window the analysis frame before autocorrelation (fewer edge
    /// effects, sharper peaks). Off = rectangular window.
    #[serde(default = "default_true_fold")]
    pub hann: bool,
    /// Frames in the octave-jump context (odd, 3–9). Larger tolerates wider
    /// ornaments but needs more context.
    #[serde(default = "default_jump_frames")]
    pub jump_frames: u8,
}

fn default_jump_frames() -> u8 {
    5
}

fn default_jump_semitones() -> f32 {
    6.0
}

fn default_true_fold() -> bool {
    true
}

impl Default for PitchParams {
    fn default() -> Self {
        Self {
            f_min: F0_MIN_HZ,
            f_max: F0_MAX_HZ,
            window_ms: 30.0,
            min_conf: 0.25,
            smooth: true,
            jump_semitones: default_jump_semitones(),
            fold_octaves: true,
            hann: true,
            jump_frames: default_jump_frames(),
        }
    }
}

/// Lowest fundamental searched. The plot can zoom its floor between 50 and 100 Hz.
pub const F0_MIN_HZ: f32 = 50.0;
/// Highest fundamental searched by default (and the default plot ceiling).
/// 1600 Hz covers soprano high C (C6 ≈ 1047 Hz) and F6 (≈ 1397 Hz).
pub const F0_MAX_HZ: f32 = 1600.0;
/// Hard ceiling for the pitch-range slider: vocal extremes (whistle register,
/// coloratura) can reach ~3500 Hz, about A7.
pub const F0_MAX_CEIL_HZ: f32 = 4000.0;
/// Lowest floor offered by the pitch-range slider.
pub const F0_MIN_FLOOR_HZ: f32 = 30.0;
/// Default plot floor. Old libraries without a saved range use this.
pub const F0_VIEW_MIN_DEFAULT: f32 = 80.0;
/// Default plot ceiling.
pub const F0_VIEW_MAX_DEFAULT: f32 = 1600.0;

/// Time series of estimated fundamental frequency (Hz). `0` = unvoiced / silent.
#[derive(Clone, Debug, Default)]
pub struct PitchContour {
    pub cols: usize,
    pub hz: Vec<f32>,
    /// Confidence / voicing strength in `[0, 1]` aligned with `hz`.
    pub conf: Vec<f32>,
}

/// Best-guess musical key from a pitch-class histogram (Krumhansl–Kessler
/// major/minor profiles). This is an estimate from the sung F0 line, not a
/// full polyphonic key analysis.
#[derive(Clone, Copy, Debug)]
pub struct KeyEstimate {
    /// Tonic pitch class, C = 0.
    pub tonic_pc: u8,
    pub minor: bool,
    /// Pearson correlation of the winning profile, in [-1, 1].
    pub confidence: f32,
}

const KEY_PROFILE_MAJOR: [f32; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const KEY_PROFILE_MINOR: [f32; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];

/// Estimate major/minor key from weighted pitch-class histograms. Requires at
/// least three distinct pitch classes so a single sustained note does not
/// produce a misleading key label.
pub fn estimate_key(hist: &[f32; 12]) -> Option<KeyEstimate> {
    let total: f32 = hist.iter().copied().filter(|v| v.is_finite()).sum();
    let distinct = hist.iter().filter(|v| v.is_finite() && **v > 0.01).count();
    if total <= 1.0 || distinct < 3 {
        return None;
    }
    let mut best: Option<(f32, u8, bool)> = None;
    for (minor, profile) in [(false, &KEY_PROFILE_MAJOR), (true, &KEY_PROFILE_MINOR)] {
        for tonic in 0..12usize {
            let mut p = [0.0f64; 12];
            let mut h = [0.0f64; 12];
            for i in 0..12 {
                p[i] = profile[i] as f64;
                let v = hist[(tonic + i) % 12];
                h[i] = if v.is_finite() { v.max(0.0) as f64 } else { 0.0 };
            }
            let pm = p.iter().sum::<f64>() / 12.0;
            let hm = h.iter().sum::<f64>() / 12.0;
            let mut num = 0.0;
            let mut dp = 0.0;
            let mut dh = 0.0;
            for i in 0..12 {
                let a = p[i] - pm;
                let b = h[i] - hm;
                num += a * b;
                dp += a * a;
                dh += b * b;
            }
            let denom = (dp * dh).sqrt();
            if denom < 1e-12 {
                continue;
            }
            let score = (num / denom) as f32;
            if best.map_or(true, |(s, _, _)| score > s) {
                best = Some((score, tonic as u8, minor));
            }
        }
    }
    best.map(|(confidence, tonic_pc, minor)| KeyEstimate {
        tonic_pc,
        minor,
        confidence,
    })
}

impl PitchContour {
    pub fn empty() -> Self {
        Self::default()
    }
}

/// Estimate a pitch contour from mono PCM (e.g. live window at full sample rate).
///
/// Uses normalized autocorrelation in the requested band. Not a full
/// multi-pitch separator, but tracks the dominant pitched component (often the
/// lead vocal / main melody on music mixes).
pub fn contour_from_mono(
    mono: &[f32],
    sample_rate: u32,
    cols: usize,
    p: PitchParams,
) -> PitchContour {
    if mono.len() < 64 || cols == 0 || sample_rate < 2000 {
        return PitchContour::empty();
    }
    let sr = sample_rate as f32;
    let (lag_min, lag_max) = lag_bounds(sr, mono.len() / 2, p.f_min, p.f_max);
    // Two periods of a 65 Hz bass voice, with enough time resolution to track
    // vibrato/portamento instead of smearing it.
    let win = ((sr * p.window_ms / 1000.0) as usize)
        .clamp(256, 4096)
        .min(mono.len());
    let hop = (mono.len().saturating_sub(win) / cols.max(1)).max(1);

    let mut hz = vec![0.0f32; cols];
    let mut conf = vec![0.0f32; cols];

    for c in 0..cols {
        let start = (c * hop).min(mono.len().saturating_sub(win));
        let slice = &mono[start..start + win];
        let (f0, c0) = estimate_f0(slice, sr, lag_min, lag_max, p.f_min, p.f_max, p.hann);
        hz[c] = f0;
        conf[c] = c0;
    }

    cleanup_contour(&mut hz, &mut conf, p.min_conf, p.smooth, p.jump_semitones, p.fold_octaves, p.f_min, p.f_max, p.jump_frames);
    PitchContour { cols, hz, conf }
}

/// Full-track overview: sample short windows at original rate so F0 stays valid
/// (unlike magnitude spectrogram overview which may heavily decimate).
#[allow(dead_code)]
pub fn contour_from_stereo_overview(
    samples: &[f32],
    sample_rate: u32,
    cols: usize,
    p: PitchParams,
) -> PitchContour {
    let frames = samples.len() / 2;
    if frames < 64 || cols == 0 || sample_rate < 2000 {
        return PitchContour::empty();
    }
    let sr = sample_rate as f32;
    let win = ((sr * p.window_ms / 1000.0) as usize)
        .clamp(256, 4096)
        .min(frames);
    let (lag_min, lag_max) = lag_bounds(sr, win / 2, p.f_min, p.f_max);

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
        let (f0, c0) = estimate_f0(&mono, sr, lag_min, lag_max, p.f_min, p.f_max, p.hann);
        hz[c] = f0;
        conf[c] = c0;
    }

    cleanup_contour(
        &mut hz,
        &mut conf,
        p.min_conf,
        p.smooth,
        p.jump_semitones,
        p.fold_octaves,
        p.f_min,
        p.f_max,
        p.jump_frames,
    );
    PitchContour { cols, hz, conf }
}

fn cleanup_contour(
    hz: &mut [f32],
    conf: &mut [f32],
    min_conf: f32,
    smooth: bool,
    jump_semitones: f32,
    fold_octaves: bool,
    f_min: f32,
    f_max: f32,
    jump_frames: u8,
) {
    for i in 0..hz.len() {
        if conf[i] < min_conf {
            hz[i] = 0.0;
        }
    }
    if smooth {
        median3(hz);
    }
    limit_jumps(
        hz,
        jump_semitones,
        fold_octaves,
        f_min,
        f_max,
        jump_frames,
    );
}

/// 3-point median over voiced frames: removes single-frame noise without
/// flattening vibrato (a wider filter would).
fn median3(hz: &mut [f32]) {
    let n = hz.len();
    if n < 3 {
        return;
    }
    let src = hz.to_vec();
    for i in 1..n - 1 {
        if src[i] <= 0.0 {
            hz[i] = 0.0;
            continue;
        }
        let mut v = [src[i - 1], src[i], src[i + 1]];
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        // Only replace when both neighbours are voiced; otherwise keep the frame.
        hz[i] = if v[0] > 0.0 { v[1] } else { src[i] };
    }
}

/// Octave / fifth error guard. Compares each frame with the median of a
/// `jump_frames`-wide context; a frame beyond `jump_semitones` is folded by an
/// octave when that lands back inside the context, otherwise replaced by the
/// median.
fn limit_jumps(
    hz: &mut [f32],
    jump_semitones: f32,
    fold_octaves: bool,
    f_min: f32,
    f_max: f32,
    jump_frames: u8,
) {
    let n = hz.len();
    if n < 3 {
        return;
    }
    let limit = jump_semitones.max(0.5);
    let frames = jump_frames.clamp(1, 9) as usize;
    let half = frames / 2;
    let src = hz.to_vec();
    for i in 0..n {
        if src[i] <= 0.0 {
            hz[i] = 0.0;
            continue;
        }
        let lo = i.saturating_sub(half);
        let hi = (i + half).min(n - 1);
        let mut vals: Vec<f32> = (lo..=hi)
            .filter_map(|j| (src[j] > 0.0).then_some(src[j]))
            .collect();
        if vals.len() < 3 {
            continue;
        }
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let med = vals[vals.len() / 2];
        let ratio = (src[i] / med).max(med / src[i]);
        if 12.0 * ratio.log2() <= limit {
            continue;
        }
        let mut out = src[i];
        if fold_octaves {
            for cand in [src[i] * 2.0, src[i] * 0.5] {
                if cand < f_min || cand > f_max {
                    continue;
                }
                let r = (cand / med).max(med / cand);
                if 12.0 * r.log2() <= limit {
                    out = cand;
                    break;
                }
            }
        }
        if out == src[i] {
            out = med;
        }
        hz[i] = out;
    }
}

fn estimate_f0(
    win: &[f32],
    sr: f32,
    lag_min: usize,
    lag_max: usize,
    f_min: f32,
    f_max: f32,
    hann: bool,
) -> (f32, f32) {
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

    // Mean-remove; optionally apply a Hann window (fewer edge effects and a
    // cleaner autocorrelation peak than a rectangular window).
    let mean = win.iter().sum::<f32>() / n as f32;
    let denom = (n.saturating_sub(1)).max(1) as f32;
    let mut x = vec![0.0f32; n];
    for (i, &s) in win.iter().enumerate() {
        let w = if hann {
            0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / denom).cos()
        } else {
            1.0
        };
        x[i] = (s - mean) * w;
    }

    let mut r0 = 0.0f32;
    for &v in &x {
        r0 += v * v;
    }
    if r0 < 1e-10 {
        return (0.0, 0.0);
    }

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

    // A pure tone correlates at the period and at every multiple. Among local
    // peaks nearly as strong as the best, keep the shortest lag so a soprano
    // high C is not reported an octave or more too low.
    let last = lag_max.min(n - 1);
    let scores: Vec<f32> = (lag_min..=last).map(r_at).collect();
    let best_r = scores.iter().copied().fold(0.0f32, f32::max);
    if best_r < 0.45 {
        return (0.0, best_r.clamp(0.0, 1.0));
    }
    let threshold = best_r * 0.85;
    let best_lag = scores
        .iter()
        .enumerate()
        .find(|(i, r)| {
            let left = if *i == 0 { 0.0 } else { scores[i - 1] };
            let right = scores.get(i + 1).copied().unwrap_or(0.0);
            **r >= threshold && **r >= left && **r >= right
        })
        .map(|(i, _)| lag_min + i)
        .unwrap_or(lag_min);
    let idx = best_lag - lag_min;
    let y0 = scores[idx];
    let mut lag_f = best_lag as f32;
    if idx > 0 && idx + 1 < scores.len() {
        let ym1 = scores[idx - 1];
        let yp1 = scores[idx + 1];
        let denom = 2.0 * (2.0 * y0 - yp1 - ym1);
        if denom.abs() > 1e-6 {
            lag_f = best_lag as f32 + (ym1 - yp1) / denom;
        }
    }

    let f0 = sr / lag_f.max(1.0);
    if !(f_min..=f_max).contains(&f0) {
        return (0.0, y0.clamp(0.0, 1.0));
    }
    (f0, y0.clamp(0.0, 1.0))
}

/// Round Hz marks used on the left of the pitch plot.
pub fn hz_scale_marks(f_min: f32, f_max: f32) -> Vec<f32> {
    [30.0, 50.0, 100.0, 200.0, 400.0, 800.0, 1600.0, 3200.0]
        .into_iter()
        .filter(|hz| *hz >= f_min - 0.5 && *hz <= f_max + 0.5)
        .collect()
}

/// C and G of each octave inside the plot window, labeled like `C3` / `G5`.
pub fn note_scale_marks(f_min: f32, f_max: f32) -> Vec<(f32, String)> {
    let mut out = Vec::new();
    for octave in 1..=7 {
        for (semi, name) in [(0, "C"), (7, "G")] {
            let midi = (octave + 1) * 12 + semi;
            let hz = 440.0 * 2.0f32.powf((midi as f32 - 69.0) / 12.0);
            if hz >= f_min && hz <= f_max {
                out.push((hz, format!("{name}{octave}")));
            }
        }
    }
    out
}

/// Equal-tempered MIDI note number for a frequency (A4 = 440 Hz = 69).
pub fn midi_from_hz(hz: f32) -> f32 {
    69.0 + 12.0 * (hz / 440.0).log2()
}

/// Continuous diatonic staff position for a MIDI pitch, with C4 = 28.
///
/// Letter names land on integer steps (C4 = 28, D4 = 29, E4 = 30 ...), and
/// sharps share the step of their letter (C#4 = C4 = 28), so the staff plot
/// keeps the usual line/space reading. Values between two semitones are
/// interpolated for drawing the continuous F0 curve.
pub fn staff_step_from_midi(midi: f32) -> f32 {
    fn exact(midi: i32) -> i32 {
        let octave = midi.div_euclid(12) - 1;
        let letter = match midi.rem_euclid(12) {
            0 | 1 => 0,  // C / C#
            2 | 3 => 1,  // D / D#
            4 => 2,      // E
            5 | 6 => 3,  // F / F#
            7 | 8 => 4,  // G / G#
            9 | 10 => 5, // A / A#
            11 => 6,     // B
            _ => 0,
        };
        octave * 7 + letter
    }
    let lo = midi.floor() as i32;
    let frac = midi - lo as f32;
    exact(lo) as f32 + frac * (exact(lo + 1) - exact(lo)) as f32
}

fn lag_bounds(sr: f32, max_lag: usize, f_min: f32, f_max: f32) -> (usize, usize) {
    let lag_max = ((sr / f_min.max(20.0)) as usize).clamp(8, max_lag.max(8));
    let lag_min = ((sr / f_max.max(f_min + 20.0)) as usize).clamp(2, lag_max.saturating_sub(1));
    (lag_min, lag_max)
}

#[cfg(test)]
mod tests {
    use super::{contour_from_mono, PitchParams};

    fn sine(sr: u32, hz: f32, secs: f32) -> Vec<f32> {
        let n = (sr as f32 * secs) as usize;
        (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / sr as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn soprano_high_c_stays_in_band() {
        let sr = 16_000;
        let target = 1046.5;
        let contour = contour_from_mono(&sine(sr, target, 0.12), sr, 4, PitchParams::default());
        let hit = contour
            .hz
            .iter()
            .copied()
            .find(|hz| *hz > 0.0)
            .expect("high C voiced");
        assert!(
            (hit - target).abs() / target < 0.06,
            "expected ~{target} Hz, got {hit}"
        );
    }

    #[test]
    fn jump_limiter_catches_octave_errors() {
        let mut hz = vec![220.0, 220.0, 440.0, 220.0, 220.0];
        super::limit_jumps(&mut hz, 6.0, true, 50.0, 1600.0, 5);
        assert_eq!(hz[2], 220.0, "12 st spike should be corrected at a 6 st limit");

        let mut hz2 = vec![220.0, 220.0, 440.0, 220.0, 220.0];
        super::limit_jumps(&mut hz2, 12.0, true, 50.0, 1600.0, 5);
        assert_eq!(hz2[2], 440.0, "a 12 st limit must keep a 12 st jump");

        let mut hz3 = vec![220.0, 220.0, 440.0, 220.0, 220.0];
        super::limit_jumps(&mut hz3, 6.0, false, 50.0, 1600.0, 5);
        assert_eq!(hz3[2], 220.0, "without folding the outlier falls back to the median");
    }

    #[test]
    fn smoothing_removes_single_frame_noise() {
        let mut hz = vec![220.0, 220.0, 880.0, 220.0, 220.0];
        super::median3(&mut hz);
        assert_eq!(hz[2], 220.0);
    }

    #[test]
    fn tracks_high_soprano_above_the_default_ceiling() {
        let sr = 48_000u32;
        let p = PitchParams {
            f_min: 500.0,
            f_max: 3500.0,
            window_ms: 20.0,
            ..PitchParams::default()
        };
        let contour = contour_from_mono(&sine(sr, 3000.0, 0.12), sr, 4, p);
        let best = contour.hz.iter().copied().fold(0.0f32, f32::max);
        assert!(
            (best - 3000.0).abs() < 80.0,
            "3000 Hz should be tracked with a 3500 Hz ceiling, got {best}"
        );
    }

    #[test]
    fn concert_a_stays_near_440() {
        let sr = 16_000;
        let contour = contour_from_mono(&sine(sr, 440.0, 0.12), sr, 4, PitchParams::default());
        let hit = contour
            .hz
            .iter()
            .copied()
            .find(|hz| *hz > 0.0)
            .expect("A4 voiced");
        assert!((hit - 440.0).abs() < 20.0, "got {hit}");
    }

    #[test]
    fn note_marks_name_c3_and_g5() {
        let marks = super::note_scale_marks(50.0, 1600.0);
        assert!(marks.iter().any(|(hz, name)| name == "C3" && (*hz - 130.81).abs() < 0.2));
        assert!(marks.iter().any(|(hz, name)| name == "G5" && (*hz - 783.99).abs() < 0.2));
        assert!(super::hz_scale_marks(80.0, 800.0) == vec![100.0, 200.0, 400.0, 800.0]);
    }

    #[test]
    fn staff_steps_follow_letter_names() {
        use super::staff_step_from_midi;
        assert_eq!(staff_step_from_midi(60.0), 28.0); // C4
        assert_eq!(staff_step_from_midi(61.0), 28.0); // C#4 shares C4's step
        assert_eq!(staff_step_from_midi(62.0), 29.0); // D4
        assert_eq!(staff_step_from_midi(64.0), 30.0); // E4
        assert_eq!(staff_step_from_midi(67.0), 32.0); // G4
        assert_eq!(staff_step_from_midi(72.0), 35.0); // C5
        assert_eq!(staff_step_from_midi(59.5), 27.5); // between B3 and C4
    }

    #[test]
    fn key_estimate_finds_c_major_and_a_minor() {
        let major = super::estimate_key(&super::KEY_PROFILE_MAJOR).unwrap();
        assert_eq!(major.tonic_pc, 0);
        assert!(!major.minor);
        let mut minor_hist = [0.0f32; 12];
        for (i, v) in super::KEY_PROFILE_MINOR.iter().enumerate() {
            minor_hist[(9 + i) % 12] = *v; // A minor
        }
        let minor = super::estimate_key(&minor_hist).unwrap();
        assert_eq!(minor.tonic_pc, 9);
        assert!(minor.minor);
    }
}
