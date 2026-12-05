//! Dedicated thread that owns the cpal `Stream` (`!Send`).
//! Opening a sticky DAC/ASIO device must never block the engine command loop.

use anyhow::Result;
use crossbeam_channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::output::{OutputDevice, SharedBuffer};

#[derive(Clone, Debug)]
pub struct OpenedInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub device_name: String,
    pub exclusive: bool,
    pub backend: String,
    pub fell_back: bool,
}

pub enum OutputRequest {
    Open {
        buffer: Arc<Mutex<SharedBuffer>>,
        /// Empty means the OS default render endpoint.
        preferred_name: Option<String>,
        reply: Sender<Result<OpenedInfo, String>>,
    },
    Close {
        reply: Sender<()>,
    },
    Shutdown,
}

#[derive(Clone)]
pub struct OutputWorker {
    tx: Sender<OutputRequest>,
}

impl OutputWorker {
    pub fn start() -> Self {
        let (tx, rx) = unbounded();
        let _ = thread::Builder::new()
            .name("hifi-output".into())
            .spawn(move || output_loop(rx));
        Self { tx }
    }

    pub fn close_timeout(&self, timeout: Duration) {
        let (c_tx, c_rx) = unbounded();
        if self.tx.send(OutputRequest::Close { reply: c_tx }).is_err() {
            return;
        }
        let _ = c_rx.recv_timeout(timeout);
    }

    pub fn open_timeout(
        &self,
        buffer: Arc<Mutex<SharedBuffer>>,
        preferred_name: Option<String>,
        timeout: Duration,
    ) -> Result<OpenedInfo, String> {
        // Drop any previous stream first so the device is released.
        self.close_timeout(Duration::from_secs(2));

        let (r_tx, r_rx) = unbounded();
        if self
            .tx
            .send(OutputRequest::Open {
                buffer,
                preferred_name,
                reply: r_tx,
            })
            .is_err()
        {
            return Err("output thread stopped".into());
        }
        match r_rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(_) => Err(format!(
                "打开音频设备超时（{}s）— 检查默认播放设备，或关闭占用声卡的程序",
                timeout.as_secs().max(1)
            )),
        }
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(OutputRequest::Shutdown);
    }
}

fn output_loop(rx: Receiver<OutputRequest>) {
    // Must keep OutputDevice alive — dropping it stops the cpal stream.
    let mut hold: Option<OutputDevice> = None;
    while let Ok(req) = rx.recv() {
        match req {
            OutputRequest::Shutdown => {
                hold = None;
                break;
            }
            OutputRequest::Close { reply } => {
                hold = None;
                let _ = reply.send(());
            }
            OutputRequest::Open {
                buffer,
                preferred_name,
                reply,
            } => {
                hold = None;
                // Brief settle after close — some WASAPI stacks need it.
                thread::sleep(Duration::from_millis(80));
                let result = match OutputDevice::start_shared(buffer, preferred_name.as_deref()) {
                    Ok(o) => {
                        let info = OpenedInfo {
                            sample_rate: o.sample_rate,
                            channels: o.channels,
                            device_name: o.device_name.clone(),
                            exclusive: o.exclusive,
                            backend: o.backend.clone(),
                            fell_back: o.fell_back,
                        };
                        hold = Some(o);
                        Ok(info)
                    }
                    Err(e) => Err(format!("{e:#}")),
                };
                let _ = reply.send(result);
            }
        }
    }
    // Explicit keep-alive until shutdown/close (silence unused warnings without dropping early).
    drop(hold);
}
