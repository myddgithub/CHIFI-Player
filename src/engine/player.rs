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
                        }
                        Err(e) => {
                            snap.lock().error = Some(format!("{e:#}"));
                            snap.lock().status = "decode error".into();
                        }
                    }
                }
            }
        }

        {
            let b = buffer.lock();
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
            if b.finished {
                s.status = "finished".into();
            }
        }

        thread::sleep(Duration::from_millis(16));
    }
}
