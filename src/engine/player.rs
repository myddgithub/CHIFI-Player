use anyhow::Result;
use crossbeam_channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::decoder;
use super::dsp::DspSettings;
use super::output::{OutputDevice, SharedBuffer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackMode {
    Sequential,
    Shuffle,
    RepeatAll,
    RepeatOne,
}

#[derive(Clone, Debug)]
pub enum EngineCommand {
    LoadAndPlay(PathBuf),
    Pause,
    Resume,
    Stop,
    Seek(f64),
    SetDsp(DspSettings),
    SetMode(PlaybackMode),
    Shutdown,
}

/// One column of a stereo waveform overview: L/R min/max of a time bucket, in [-1, 1].
#[derive(Clone, Copy, Debug, Default)]
pub struct WaveBin {
    pub l_min: f32,
    pub l_max: f32,
    pub r_min: f32,
    pub r_max: f32,
}

#[derive(Clone, Debug, Default)]
pub struct PlayerSnapshot {
    pub playing: bool,
    pub path: Option<PathBuf>,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub device_name: String,
    pub exclusive: bool,
    pub finished: bool,
    pub peak_l: f32,
    pub peak_r: f32,
    pub rms_l: f32,
    pub rms_r: f32,
    pub mode: PlaybackMode,
    pub status: String,
    pub error: Option<String>,
    /// Full-track stereo waveform overview for the UI (not a live meter).
    pub waveform: Vec<WaveBin>,
    /// Live left-channel samples around the playhead (≈256 points).
    pub live_wave_l: Vec<f32>,
    /// Live right-channel samples around the playhead.
    pub live_wave_r: Vec<f32>,
}

impl Default for PlaybackMode {
    fn default() -> Self {
        Self::Sequential
    }
}

pub struct PlaybackEngine {
    cmd_tx: Sender<EngineCommand>,
    snap: Arc<Mutex<PlayerSnapshot>>,
}

impl PlaybackEngine {
    pub fn start() -> Result<Self> {
        let (cmd_tx, cmd_rx) = unbounded();
        let snap = Arc::new(Mutex::new(PlayerSnapshot {
            status: "ready".into(),
            ..Default::default()
        }));
        let snap_t = snap.clone();
        thread::Builder::new()
            .name("hifi-engine".into())
            .spawn(move || engine_loop(cmd_rx, snap_t))?;
        Ok(Self { cmd_tx, snap })
    }

    pub fn send(&self, cmd: EngineCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        self.snap.lock().clone()
    }
}

fn engine_loop(rx: Receiver<EngineCommand>, snap: Arc<Mutex<PlayerSnapshot>>) {
    let buffer = Arc::new(Mutex::new(SharedBuffer::new(48000.0)));
    let output = match OutputDevice::start_shared(buffer.clone()) {
        Ok(o) => o,
        Err(e) => {
            snap.lock().error = Some(format!("output init failed: {e:#}"));
            // Keep thread alive to accept Shutdown
            while let Ok(cmd) = rx.recv() {
                if matches!(cmd, EngineCommand::Shutdown) {
                    break;
                }
            }
            return;
        }
    };

    {
        let mut s = snap.lock();
        s.sample_rate = output.sample_rate;
        s.device_name = output.device_name.clone();
        s.exclusive = output.exclusive;
        s.status = format!(
            "{} · {} Hz · {}",
            output.device_name,
            output.sample_rate,
            if output.exclusive {
                "WASAPI Exclusive"
            } else {
                "Shared"
            }
        );
    }

    let target_sr = output.sample_rate;
    let mut mode = PlaybackMode::Sequential;
    let mut current_path: Option<PathBuf> = None;
    let mut duration = 0.0f64;

    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                EngineCommand::Shutdown => return,
                EngineCommand::SetMode(m) => mode = m,
                EngineCommand::SetDsp(settings) => {
                    buffer.lock().dsp.set_settings(settings);
                }
                EngineCommand::Pause => {
                    buffer.lock().playing = false;
                }
                EngineCommand::Resume => {
                    let mut b = buffer.lock();
                    if !b.samples.is_empty() && b.cursor < b.samples.len() {
                        b.playing = true;
                        b.finished = false;
                    }
                }
                EngineCommand::Stop => {
                    let mut b = buffer.lock();
                    b.playing = false;
                    b.cursor = 0;
                    b.finished = false;
                }
                EngineCommand::Seek(secs) => {
                    let mut b = buffer.lock();
                    let frame = (secs.max(0.0) * target_sr as f64) as usize;
                    b.cursor = (frame * 2).min(b.samples.len().saturating_sub(2));
                    b.finished = false;
                }
                EngineCommand::LoadAndPlay(path) => {
                    snap.lock().status = format!("decoding {}…", path.display());
                    match decoder::decode_file(&path, target_sr) {
                        Ok(decoded) => {
                            duration = decoded.duration_secs;
                            current_path = Some(path.clone());
                            let wave = build_waveform(&decoded.samples, 512);
                            let mut b = buffer.lock();
                            b.samples = decoded.samples;
                            b.cursor = 0;
                            b.playing = true;
                            b.finished = false;
                            let mut s = snap.lock();
                            s.path = Some(path);
                            s.duration_secs = duration;
                            s.error = None;
                            s.status = "playing".into();
                            s.mode = mode;
                            s.waveform = wave;
                        }
                        Err(e) => {
                            let mut s = snap.lock();
                            s.error = Some(format!("{e:#}"));
                            s.status = "decode error".into();
                            s.waveform.clear();
                        }
                    }
                }
            }
        }

        {
            let b = buffer.lock();
            let (live_l, live_r) = if b.playing && !b.samples.is_empty() {
                extract_live_wave_stereo(&b.samples, b.cursor, 256)
            } else {
                (Vec::new(), Vec::new())
            };
            let mut s = snap.lock();
            s.playing = b.playing;
            s.finished = b.finished;
            s.position_secs = (b.cursor as f64 / 2.0) / target_sr as f64;
            s.duration_secs = duration;
            s.path = current_path.clone();
            s.peak_l = b.dsp.peak_l;
            s.peak_r = b.dsp.peak_r;
            s.rms_l = b.dsp.rms_l;
            s.rms_r = b.dsp.rms_r;
            s.mode = mode;
            s.live_wave_l = live_l;
            s.live_wave_r = live_r;
            if b.finished {
                s.status = "finished".into();
            }
        }

        thread::sleep(Duration::from_millis(16));
    }
}

/// Stereo window around the play cursor for dual live oscilloscope strips.
fn extract_live_wave_stereo(
    samples: &[f32],
    cursor: usize,
    points: usize,
) -> (Vec<f32>, Vec<f32>) {
    let frames = samples.len() / 2;
    if frames == 0 || points == 0 {
        return (Vec::new(), Vec::new());
    }
    let cur_frame = (cursor / 2).min(frames.saturating_sub(1));
    let window = (frames.min(2400)).max(points);
    let half = window / 2;
    let start = cur_frame.saturating_sub(half);
    let end = (start + window).min(frames);
    let start = end.saturating_sub(window);
    let span = (end - start).max(1);
    let mut out_l = Vec::with_capacity(points);
    let mut out_r = Vec::with_capacity(points);
    for i in 0..points {
        let f0 = start + i * span / points;
        let f1 = (start + (i + 1) * span / points).max(f0 + 1).min(frames);
        let mut acc_l = 0.0f32;
        let mut acc_r = 0.0f32;
        let mut n = 0u32;
        for f in f0..f1 {
            acc_l += samples[f * 2];
            acc_r += samples[f * 2 + 1];
            n += 1;
        }
        let (l, r) = if n > 0 {
            (
                (acc_l / n as f32 * 1.5).clamp(-1.0, 1.0),
                (acc_r / n as f32 * 1.5).clamp(-1.0, 1.0),
            )
        } else {
            (0.0, 0.0)
        };
        out_l.push(l);
        out_r.push(r);
    }
    (out_l, out_r)
}

/// Downsample interleaved stereo f32 into `bins` L/R min/max columns.
fn build_waveform(samples: &[f32], bins: usize) -> Vec<WaveBin> {
    let frames = samples.len() / 2;
    if frames == 0 || bins == 0 {
        return Vec::new();
    }
    let mut out = vec![WaveBin::default(); bins];
    for (i, bin) in out.iter_mut().enumerate() {
        let start = i * frames / bins;
        let end = ((i + 1) * frames / bins).max(start + 1).min(frames);
        let mut l_mn = 0.0f32;
        let mut l_mx = 0.0f32;
        let mut r_mn = 0.0f32;
        let mut r_mx = 0.0f32;
        for f in start..end {
            let l = samples[f * 2];
            let r = samples[f * 2 + 1];
            l_mn = l_mn.min(l);
            l_mx = l_mx.max(l);
            r_mn = r_mn.min(r);
            r_mx = r_mx.max(r);
        }
        // Soft boost so quiet tracks remain visible.
        bin.l_min = (l_mn * 1.35).clamp(-1.0, 1.0);
        bin.l_max = (l_mx * 1.35).clamp(-1.0, 1.0);
        bin.r_min = (r_mn * 1.35).clamp(-1.0, 1.0);
        bin.r_max = (r_mx * 1.35).clamp(-1.0, 1.0);
    }
    out
}
