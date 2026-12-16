//! Float32 DSP chain aligned with Neutron-style processing order (simplified B-tier).
//! Order: gain/norm → HPF → EQ → crossfeed → surround → compressor → balance/phase → LPF → preamp

use serde::{Deserialize, Serialize};

pub const EQ_BANDS: usize = 10;
pub const EQ_FREQS: [f32; EQ_BANDS] = [32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];

/// How ReplayGain tags are applied (B-tier: tag-based only, no online scan).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplayGainMode {
    #[default]
    Off,
    Track,
    Album,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DspSettings {
    pub preamp_db: f32,
    pub eq_on: bool,
    pub eq_gains_db: [f32; EQ_BANDS],
    pub crossfeed: bool,
    pub crossfeed_mix: f32,
    pub surround: bool,
    pub surround_amount: f32,
    pub compressor: bool,
    pub alc: bool,
    pub mono: bool,
    pub phase_invert: bool,
    pub swap_lr: bool,
    pub subsonic: bool,
    pub ultrasonic: bool,
    pub volume: f32,
    pub balance: f32,
    /// User preference: Off / Track / Album.
    #[serde(default)]
    pub replaygain_mode: ReplayGainMode,
    /// Live gain taken from the current track's tags (not persisted meaningfully).
    #[serde(default, skip_serializing)]
    pub replaygain_gain_db: f32,
    /// Peak of the current track (1.0 = full scale). Used to avoid clipping after gain.
    #[serde(default = "default_peak", skip_serializing)]
    pub replaygain_peak: f32,
}

fn default_peak() -> f32 {
    1.0
}

impl Default for DspSettings {
    fn default() -> Self {
        Self {
            preamp_db: 0.0,
            eq_on: true,
            eq_gains_db: [0.0; EQ_BANDS],
            crossfeed: false,
            crossfeed_mix: 0.35,
            surround: false,
            surround_amount: 0.35,
            compressor: false,
            alc: false,
            mono: false,
            phase_invert: false,
            swap_lr: false,
            subsonic: true,
            ultrasonic: true,
            volume: 0.85,
            balance: 0.0,
            replaygain_mode: ReplayGainMode::Off,
            replaygain_gain_db: 0.0,
            replaygain_peak: 1.0,
        }
    }
}

impl DspSettings {
    pub fn eq_preset_flat() -> [f32; EQ_BANDS] {
        [0.0; EQ_BANDS]
    }

    pub fn eq_preset_bass() -> [f32; EQ_BANDS] {
        [6.0, 5.0, 3.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
    }

    pub fn eq_preset_treble() -> [f32; EQ_BANDS] {
        [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0]
    }

    pub fn eq_preset_rock() -> [f32; EQ_BANDS] {
        [4.0, 3.0, 1.0, 0.0, -1.0, 1.0, 2.0, 3.0, 3.0, 2.0]
    }

    pub fn eq_preset_vocal() -> [f32; EQ_BANDS] {
        [-2.0, -1.0, 0.0, 2.0, 4.0, 4.0, 3.0, 1.0, 0.0, -1.0]
    }

    /// Classical: gentle lows, slightly restrained top end.
    pub fn eq_preset_classical() -> [f32; EQ_BANDS] {
        [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -1.5, -2.0, -2.5, -3.0]
    }

    /// Jazz: warm bass, lifted presence, soft air.
    pub fn eq_preset_jazz() -> [f32; EQ_BANDS] {
        [2.0, 1.5, 0.5, 1.0, 2.0, 2.5, 1.5, 0.5, 1.5, 2.0]
    }

    /// Pop: mild V-curve — punchy lows and sparkle on top.
    pub fn eq_preset_pop() -> [f32; EQ_BANDS] {
        [3.5, 2.5, 0.5, -1.0, -1.5, -1.0, 0.5, 2.0, 3.0, 3.5]
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn passthrough() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    fn peaking(sr: f32, f0: f32, q: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * f0 / sr;
        let alpha = w0.sin() / (2.0 * q);
        let cosw = w0.cos();
        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cosw;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cosw;
        let a2 = 1.0 - alpha / a;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn lowshelf(sr: f32, f0: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * f0 / sr;
        let cosw = w0.cos();
        let sinw = w0.sin();
        let alpha = sinw / 2.0 * (2.0f32).sqrt();
        let b0 = a * ((a + 1.0) - (a - 1.0) * cosw + 2.0 * a.sqrt() * alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cosw);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cosw - 2.0 * a.sqrt() * alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cosw + 2.0 * a.sqrt() * alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cosw);
        let a2 = (a + 1.0) + (a - 1.0) * cosw - 2.0 * a.sqrt() * alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn highshelf(sr: f32, f0: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f32::consts::PI * f0 / sr;
        let cosw = w0.cos();
        let sinw = w0.sin();
        let alpha = sinw / 2.0 * (2.0f32).sqrt();
        let b0 = a * ((a + 1.0) + (a - 1.0) * cosw + 2.0 * a.sqrt() * alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cosw);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cosw - 2.0 * a.sqrt() * alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cosw + 2.0 * a.sqrt() * alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cosw);
        let a2 = (a + 1.0) - (a - 1.0) * cosw - 2.0 * a.sqrt() * alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn highpass(sr: f32, f0: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * f0 / sr;
        let cosw = w0.cos();
        let sinw = w0.sin();
        let alpha = sinw / (2.0 * 0.707);
        let b0 = (1.0 + cosw) / 2.0;
        let b1 = -(1.0 + cosw);
        let b2 = (1.0 + cosw) / 2.0;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cosw;
        let a2 = 1.0 - alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn lowpass(sr: f32, f0: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * f0 / sr;
        let cosw = w0.cos();
        let sinw = w0.sin();
        let alpha = sinw / (2.0 * 0.707);
        let b0 = (1.0 - cosw) / 2.0;
        let b1 = 1.0 - cosw;
        let b2 = (1.0 - cosw) / 2.0;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cosw;
        let a2 = 1.0 - alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }
}

pub struct DspChain {
    sample_rate: f32,
    settings: DspSettings,
    hpf_l: Biquad,
    hpf_r: Biquad,
    lpf_l: Biquad,
    lpf_r: Biquad,
    eq_l: [Biquad; EQ_BANDS],
    eq_r: [Biquad; EQ_BANDS],
    // simple 1-sample crossfeed delay
    xf_l: f32,
    xf_r: f32,
    sur_l: f32,
    sur_r: f32,
    // compressor envelope
    env: f32,
    // meters
    pub peak_l: f32,
    pub peak_r: f32,
    pub rms_l: f32,
    pub rms_r: f32,
    rms_acc_l: f32,
    rms_acc_r: f32,
    rms_n: u32,
}

impl DspChain {
    pub fn new(sample_rate: f32) -> Self {
        let mut s = Self {
            sample_rate,
            settings: DspSettings::default(),
            hpf_l: Biquad::passthrough(),
            hpf_r: Biquad::passthrough(),
            lpf_l: Biquad::passthrough(),
            lpf_r: Biquad::passthrough(),
            eq_l: [Biquad::passthrough(); EQ_BANDS],
            eq_r: [Biquad::passthrough(); EQ_BANDS],
            xf_l: 0.0,
            xf_r: 0.0,
            sur_l: 0.0,
            sur_r: 0.0,
            env: 0.0,
            peak_l: 0.0,
            peak_r: 0.0,
            rms_l: 0.0,
            rms_r: 0.0,
            rms_acc_l: 0.0,
            rms_acc_r: 0.0,
            rms_n: 0,
        };
        s.rebuild_filters();
        s
    }

    pub fn set_settings(&mut self, settings: DspSettings) {
        self.settings = settings;
        self.rebuild_filters();
    }

    pub fn settings(&self) -> &DspSettings {
        &self.settings
    }

    fn rebuild_filters(&mut self) {
        let sr = self.sample_rate;
        let s = &self.settings;
        self.hpf_l = if s.subsonic {
            Biquad::highpass(sr, 20.0)
        } else {
            Biquad::passthrough()
        };
        self.hpf_r = self.hpf_l;
        self.lpf_l = if s.ultrasonic {
            Biquad::lowpass(sr, (sr * 0.45).min(20000.0))
        } else {
            Biquad::passthrough()
        };
        self.lpf_r = self.lpf_l;

        let alc = if s.alc {
            ((0.55 - s.volume).max(0.0) * 8.0).clamp(0.0, 6.0)
        } else {
            0.0
        };

        for i in 0..EQ_BANDS {
            let mut g = if s.eq_on { s.eq_gains_db[i] } else { 0.0 };
            if alc > 0.0 && (i <= 1 || i >= EQ_BANDS - 2) {
                g += alc;
            }
            let f = EQ_FREQS[i];
            let b = if i == 0 {
                Biquad::lowshelf(sr, f, g)
            } else if i + 1 == EQ_BANDS {
                Biquad::highshelf(sr, f, g)
            } else {
                Biquad::peaking(sr, f, 1.0, g)
            };
            self.eq_l[i] = b;
            self.eq_r[i] = b;
        }
    }

    /// Process interleaved stereo f32 in-place.
    pub fn process_interleaved(&mut self, frames: &mut [f32]) {
        let s = self.settings.clone();
        let mut rg = if s.replaygain_mode == ReplayGainMode::Off {
            1.0
        } else {
            db_to_gain(s.replaygain_gain_db)
        };
        let peak = s.replaygain_peak.max(0.01);
        // Prevent post-RG clipping when peak metadata is present.
        if s.replaygain_mode != ReplayGainMode::Off && rg * peak > 1.0 {
            rg = 1.0 / peak;
        }
        let pre = db_to_gain(s.preamp_db) * s.volume.clamp(0.0, 1.0) * rg;
        let mix = if s.crossfeed { s.crossfeed_mix.clamp(0.0, 0.7) } else { 0.0 };
        let dry = 1.0 - mix * 0.5;
        let bal = s.balance.clamp(-1.0, 1.0);
        let mut gain_l = if bal <= 0.0 { 1.0 } else { 1.0 - bal };
        let mut gain_r = if bal >= 0.0 { 1.0 } else { 1.0 + bal };
        if s.mono {
            gain_l = 0.707;
            gain_r = 0.707;
        }
        if s.swap_lr {
            std::mem::swap(&mut gain_l, &mut gain_r);
        }
        let phase = if s.phase_invert { -1.0 } else { 1.0 };
        let sur = if s.surround { s.surround_amount } else { 0.0 };

        for pair in frames.chunks_exact_mut(2) {
            let mut l = pair[0];
            let mut r = pair[1];

            l = self.hpf_l.process(l);
            r = self.hpf_r.process(r);

            for i in 0..EQ_BANDS {
                l = self.eq_l[i].process(l);
                r = self.eq_r[i].process(r);
            }

            // Bauer-style crossfeed (1-sample delay approximation + mix)
            let l_d = self.xf_l;
            let r_d = self.xf_r;
            self.xf_l = l;
            self.xf_r = r;
            let l2 = dry * l + mix * r_d;
            let r2 = dry * r + mix * l_d;

            // cheap surround: delayed anti-phase bleed
            let sl = self.sur_l;
            let sr_ = self.sur_r;
            self.sur_l = l2;
            self.sur_r = r2;
            l = l2 + sur * (l2 - sr_);
            r = r2 + sur * (r2 - sl);

            if s.compressor {
                let level = (l.abs() + r.abs()) * 0.5;
                let at = if level > self.env { 0.05 } else { 0.005 };
                self.env = self.env + at * (level - self.env);
                let thr = 0.35;
                let gr = if self.env > thr {
                    thr / self.env
                } else {
                    1.0
                };
                l *= gr;
                r *= gr;
            }

            if s.mono {
                let m = (l + r) * 0.5;
                l = m;
                r = m;
            }

            l = self.lpf_l.process(l) * pre * gain_l * phase;
            r = self.lpf_r.process(r) * pre * gain_r * phase;

            // soft clip safety
            l = l.clamp(-1.0, 1.0);
            r = r.clamp(-1.0, 1.0);

            self.peak_l = self.peak_l.max(l.abs());
            self.peak_r = self.peak_r.max(r.abs());
            self.rms_acc_l += l * l;
            self.rms_acc_r += r * r;
            self.rms_n += 1;
            if self.rms_n >= 2048 {
                self.rms_l = (self.rms_acc_l / self.rms_n as f32).sqrt();
                self.rms_r = (self.rms_acc_r / self.rms_n as f32).sqrt();
                self.rms_acc_l = 0.0;
                self.rms_acc_r = 0.0;
                self.rms_n = 0;
                // Same decay on both channels (avoids one side sticking higher).
                self.peak_l *= 0.65;
                self.peak_r *= 0.65;
            }

            pair[0] = l;
            pair[1] = r;
        }
    }
}

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

#[allow(dead_code)]
pub fn gain_to_db(g: f32) -> f32 {
    20.0 * g.max(1e-8).log10()
}

