//! Audio output via cpal (shared mode). On Windows, exclusive mode is available through `wasapi`.

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use parking_lot::Mutex;
use std::sync::Arc;

use super::dsp::DspChain;

pub struct SharedBuffer {
    pub samples: Vec<f32>,
    pub cursor: usize,
    pub playing: bool,
    pub finished: bool,
    pub dsp: DspChain,
}

impl SharedBuffer {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            samples: Vec::new(),
            cursor: 0,
            playing: false,
            finished: false,
            dsp: DspChain::new(sample_rate),
        }
    }
}

pub struct OutputDevice {
    pub sample_rate: u32,
    pub channels: u16,
    _stream: Stream,
    pub buffer: Arc<Mutex<SharedBuffer>>,
    pub device_name: String,
    pub exclusive: bool,
}

impl OutputDevice {
    pub fn start_shared(buffer: Arc<Mutex<SharedBuffer>>) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no default output device"))?;
        let name = device.name().unwrap_or_else(|_| "Default".into());
        let config = device.default_output_config().context("output config")?;
        let sample_rate = config.sample_rate().0;
        let channels = config.channels();
        {
            let mut b = buffer.lock();
            b.dsp = DspChain::new(sample_rate as f32);
        }

        let err_fn = |e| eprintln!("output stream error: {e}");
        let stream = match config.sample_format() {
            SampleFormat::F32 => build_stream::<f32>(&device, &config.into(), buffer.clone(), err_fn)?,
            SampleFormat::I16 => build_stream::<i16>(&device, &config.into(), buffer.clone(), err_fn)?,
            SampleFormat::U16 => build_stream::<u16>(&device, &config.into(), buffer.clone(), err_fn)?,
            _ => return Err(anyhow!("unsupported sample format")),
        };
        stream.play()?;
        Ok(Self {
            sample_rate,
            channels,
            _stream: stream,
            buffer,
            device_name: name,
            exclusive: false,
        })
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    buffer: Arc<Mutex<SharedBuffer>>,
    err_fn: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<Stream>
where
    T: cpal::Sample + cpal::SizedSample + FromSampleLocal,
{
    let channels = config.channels as usize;
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let mut guard = buffer.lock();
            if !guard.playing {
                for s in data.iter_mut() {
                    *s = T::from_f32_local(0.0);
                }
                return;
            }
            let frames = data.len() / channels;
            let mut tmp = vec![0.0f32; frames * 2];
            for i in 0..frames {
                if guard.cursor + 1 < guard.samples.len() {
                    tmp[i * 2] = guard.samples[guard.cursor];
                    tmp[i * 2 + 1] = guard.samples[guard.cursor + 1];
                    guard.cursor += 2;
                } else {
                    guard.playing = false;
                    guard.finished = true;
                    break;
                }
            }
            guard.dsp.process_interleaved(&mut tmp);
            for i in 0..frames {
                let l = tmp[i * 2];
                let r = tmp[i * 2 + 1];
                if channels == 1 {
                    data[i] = T::from_f32_local((l + r) * 0.5);
                } else {
                    data[i * channels] = T::from_f32_local(l);
                    data[i * channels + 1] = T::from_f32_local(r);
                    for c in 2..channels {
                        data[i * channels + c] = T::from_f32_local(0.0);
                    }
                }
            }
        },
        err_fn,
        None,
    )?;
    Ok(stream)
}

trait FromSampleLocal {
    fn from_f32_local(v: f32) -> Self;
}

impl FromSampleLocal for f32 {
    fn from_f32_local(v: f32) -> Self {
        v
    }
}
impl FromSampleLocal for i16 {
    fn from_f32_local(v: f32) -> Self {
        (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
    }
}
impl FromSampleLocal for u16 {
    fn from_f32_local(v: f32) -> Self {
        ((v.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32) as u16
    }
}

pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.output_devices()
        .map(|devs| {
            devs.filter_map(|d| d.name().ok()).collect()
        })
        .unwrap_or_default()
}
