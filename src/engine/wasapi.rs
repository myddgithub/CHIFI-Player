//! Windows WASAPI Exclusive helpers (compiled only on Windows).
//!
//! Shared-mode output via `cpal` is the default cross-platform path.
//! Exclusive mode bypasses the Windows audio mixer when the endpoint accepts
//! float32 stereo at the mix format rate.

#![cfg(windows)]

use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use windows::Win32::Media::Audio::{
    eConsole, eRender, AUDCLNT_SHAREMODE_EXCLUSIVE, IAudioClient, IAudioRenderClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};

use super::dsd_out::DopShared;
use super::output::SharedBuffer;

/// WAVE_FORMAT_EXTENSIBLE (mmreg.h) — not always re-exported by the `windows` crate.
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: windows::core::GUID =
    windows::core::GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);
const KSDATAFORMAT_SUBTYPE_PCM: windows::core::GUID =
    windows::core::GUID::from_u128(0x0000_0001_0000_0010_8000_00aa_0038_9b71);

#[derive(Clone, Debug)]
pub struct ExclusiveInfo {
    pub device_name: String,
    pub exclusive_ok: bool,
    pub sample_rate: u32,
    pub message: String,
}

pub fn probe_exclusive_default() -> Result<ExclusiveInfo> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let mix = client.GetMixFormat()?;
        let mix_sr = (*mix).nSamplesPerSec;
        let fmt = make_float_stereo(mix_sr, 32);
        let ok = client
            .IsFormatSupported(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                &fmt.Format,
                None,
            )
            .is_ok();
        CoTaskMemFree(Some(mix as *const _ as _));
        Ok(ExclusiveInfo {
            device_name: "Default Output".into(),
            exclusive_ok: ok,
            sample_rate: mix_sr,
            message: if ok {
                format!("Exclusive float32 stereo @ {mix_sr} Hz available")
            } else {
                "Endpoint rejected exclusive float32; using shared mode".into()
            },
        })
    }
}

fn make_float_stereo(sample_rate: u32, bits: u16) -> WAVEFORMATEXTENSIBLE {
    let block = (2 * bits / 8) as u16;
    let mut fmt = WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: 2,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * block as u32,
            nBlockAlign: block,
            wBitsPerSample: bits,
            cbSize: 22,
        },
        Samples: Default::default(),
        dwChannelMask: 0x3,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    };
    // ValidBitsPerSample in union
    fmt.Samples.wValidBitsPerSample = bits;
    fmt
}

/// Best-effort exclusive render loop. Returns Err if exclusive cannot start.
pub fn start_exclusive_render(
    buffer: Arc<Mutex<SharedBuffer>>,
    running: Arc<AtomicBool>,
) -> Result<(u32, String)> {
    let info = probe_exclusive_default()?;
    if !info.exclusive_ok {
        return Err(anyhow!(info.message));
    }
    let sr = info.sample_rate;
    thread::Builder::new()
        .name("wasapi-exclusive".into())
        .spawn(move || {
            if let Err(e) = exclusive_loop(buffer, running, sr) {
                eprintln!("WASAPI exclusive ended: {e:#}");
            }
        })?;
    Ok((sr, info.device_name))
}

fn make_pcm24_stereo(sample_rate: u32) -> WAVEFORMATEXTENSIBLE {
    // 24-bit in 32-bit containers (common for exclusive DoP).
    let bits = 32u16;
    let valid = 24u16;
    let block = (2 * bits / 8) as u16;
    let mut fmt = WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: 2,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * block as u32,
            nBlockAlign: block,
            wBitsPerSample: bits,
            cbSize: 22,
        },
        Samples: Default::default(),
        dwChannelMask: 0x3,
        SubFormat: KSDATAFORMAT_SUBTYPE_PCM,
    };
    fmt.Samples.wValidBitsPerSample = valid;
    fmt
}

/// Probe whether exclusive 24-in-32 PCM stereo is available at `sample_rate`.
pub fn probe_exclusive_pcm24(sample_rate: u32) -> Result<bool> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let fmt = make_pcm24_stereo(sample_rate);
        let ok = client
            .IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &fmt.Format, None)
            .is_ok();
        Ok(ok)
    }
}

/// Bit-perfect DoP render: interleaved i32 words (low 24 bits = DoP), no DSP.
pub fn start_exclusive_dop_render(
    samples: Arc<Mutex<DopShared>>,
    running: Arc<AtomicBool>,
    sample_rate: u32,
) -> Result<String> {
    if !probe_exclusive_pcm24(sample_rate)? {
        return Err(anyhow!(
            "WASAPI Exclusive rejected 24-bit PCM @ {sample_rate} Hz (needed for DoP)"
        ));
    }
    thread::Builder::new()
        .name("wasapi-dop".into())
        .spawn(move || {
            if let Err(e) = exclusive_dop_loop(samples, running, sample_rate) {
                eprintln!("WASAPI DoP ended: {e:#}");
            }
        })?;
    Ok(format!("DoP Exclusive @ {sample_rate} Hz"))
}

fn exclusive_dop_loop(
    buffer: Arc<Mutex<DopShared>>,
    running: Arc<AtomicBool>,
    sample_rate: u32,
) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let fmt = make_pcm24_stereo(sample_rate);
        let hns = 100_000i64;
        client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            0,
            hns,
            hns,
            &fmt.Format,
            None,
        )?;
        let render: IAudioRenderClient = client.GetService()?;
        let frame_size = client.GetBufferSize()?;
        client.Start()?;

        while running.load(Ordering::SeqCst) {
            let mut guard = buffer.lock();
            if !guard.playing {
                drop(guard);
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            let need = frame_size as usize;
            let mut tmp = vec![0i32; need * 2];
            for i in 0..need {
                if guard.cursor + 1 < guard.samples.len() {
                    // Pack 24-bit DoP into 32-bit container (left-justified in some DACs;
                    // we keep value in low 24 bits which matches many USB receivers).
                    tmp[i * 2] = guard.samples[guard.cursor] << 8;
                    tmp[i * 2 + 1] = guard.samples[guard.cursor + 1] << 8;
                    guard.cursor += 2;
                } else {
                    guard.playing = false;
                    guard.finished = true;
                    break;
                }
            }
            drop(guard);

            let ptr = render.GetBuffer(frame_size)?;
            let bytes = need * 2 * 4;
            std::ptr::copy_nonoverlapping(tmp.as_ptr() as *const u8, ptr, bytes);
            render.ReleaseBuffer(frame_size, 0)?;
            thread::sleep(Duration::from_millis(
                (frame_size as u64 * 1000 / sample_rate as u64).max(1),
            ));
        }
        let _ = client.Stop();
    }
    Ok(())
}

fn exclusive_loop(
    buffer: Arc<Mutex<SharedBuffer>>,
    running: Arc<AtomicBool>,
    sample_rate: u32,
) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let fmt = make_float_stereo(sample_rate, 32);
        let hns = 100_000i64; // 10 ms
        client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            0,
            hns,
            hns,
            &fmt.Format,
            None,
        )?;
        let render: IAudioRenderClient = client.GetService()?;
        let frame_size = client.GetBufferSize()?;
        client.Start()?;

        while running.load(Ordering::SeqCst) {
            let mut guard = buffer.lock();
            if !guard.playing {
                drop(guard);
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            let need = frame_size as usize;
            let mut tmp = vec![0.0f32; need * 2];
            for i in 0..need {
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
            drop(guard);

            let ptr = render.GetBuffer(frame_size)?;
            let bytes = need * 2 * std::mem::size_of::<f32>();
            std::ptr::copy_nonoverlapping(tmp.as_ptr() as *const u8, ptr, bytes);
            render.ReleaseBuffer(frame_size, 0)?;
            thread::sleep(Duration::from_millis(
                (frame_size as u64 * 1000 / sample_rate as u64).max(1),
            ));
        }
        let _ = client.Stop();
    }
    Ok(())
}
