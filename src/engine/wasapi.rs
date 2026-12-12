//! Windows WASAPI Exclusive helpers (compiled only on Windows).
//!
//! Shared-mode output via `cpal` is the default cross-platform path.
//! Exclusive mode bypasses the Windows audio mixer when the endpoint accepts
//! float32 stereo at the mix format rate.

#![cfg(windows)]

use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::{
    eConsole, eRender, AUDCLNT_E_DEVICE_IN_USE,
    AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE_ACTIVE,
    IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

use super::dsd_out::DopShared;
use super::exclusive_plan::{self, ExclusiveCandidate, ExclusiveLayout};
use super::output::{self, SharedBuffer};

/// WAVE_FORMAT_EXTENSIBLE (mmreg.h) — not always re-exported by the `windows` crate.
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: windows::core::GUID =
    windows::core::GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);
const KSDATAFORMAT_SUBTYPE_PCM: windows::core::GUID =
    windows::core::GUID::from_u128(0x0000_0001_0000_0010_8000_00aa_0038_9b71);

/// 40 ms exclusive buffer keeps scheduler/UI jitter from causing underruns at
/// 192 kHz; 10 ms periodicity keeps pause and seek responsive.
const BUFFER_HNS: u32 = 400_000;
const PERIOD_HNS: u32 = 100_000;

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
/// Returns only after exclusive 24-bit at `sample_rate` has started. A format
/// check alone used to report success while the render thread exited immediately.
pub fn start_exclusive_dop_render(
    samples: Arc<Mutex<DopShared>>,
    running: Arc<AtomicBool>,
    sample_rate: u32,
    preferred: Option<&str>,
) -> Result<(String, String, thread::JoinHandle<()>)> {
    let (tx, rx) = mpsc::channel();
    let running_th = running.clone();
    let preferred_owned = preferred.map(str::to_string);
    let join = thread::Builder::new()
        .name("wasapi-dop".into())
        .spawn(move || {
            match prepare_dop(sample_rate, preferred_owned.as_deref()) {
                Ok(ready) => {
                    let msg = format!(
                        "DoP Exclusive @ {} Hz · {} · {}",
                        ready.sample_rate,
                        ready.layout.label(),
                        ready.device_name
                    );
                    let dev = ready.device_name.clone();
                    if tx.send(Ok((msg, dev))).is_err() {
                        running_th.store(false, Ordering::SeqCst);
                    }
                    pump_dop(ready, samples, running_th);
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("{e:#}")));
                }
            }
        })?;
    match rx.recv_timeout(Duration::from_secs(7)) {
        Ok(Ok(info)) => Ok((info.0, info.1, join)),
        Ok(Err(e)) => {
            running.store(false, Ordering::SeqCst);
            let _ = join.join();
            Err(anyhow!(e))
        }
        Err(_) => {
            running.store(false, Ordering::SeqCst);
            thread::Builder::new()
                .name("wasapi-dop-join".into())
                .spawn(move || {
                    let _ = join.join();
                })
                .ok();
            Err(anyhow!("DoP 独占打开超时"))
        }
    }
}

/// Pull the endpoint out of the Windows shared engine, then release it.
/// Sony ASIOInit fails or blocks while the USB interface is still open for
/// shared PCM or a DoP exclusive client that has not Stopped yet.
pub fn release_shared_for_asio(preferred: Option<&str>) -> Result<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let pick = pick_render_device(preferred)?;
    if pick.bluetooth {
        return Err(anyhow!("蓝牙设备不给 ASIO 让路"));
    }
    let mix = mix_rate(&pick.device).unwrap_or(48_000);
    let candidates = [
        ExclusiveCandidate {
            sample_rate: mix,
            layout: ExclusiveLayout::Pcm32,
        },
        ExclusiveCandidate {
            sample_rate: 48_000,
            layout: ExclusiveLayout::Pcm32,
        },
        ExclusiveCandidate {
            sample_rate: 176_400,
            layout: ExclusiveLayout::Pcm32,
        },
    ];
    let mut last = String::from("no exclusive format");
    for candidate in candidates {
        if !format_supported(&pick.device, candidate).unwrap_or(false) {
            continue;
        }
        match activate_exclusive(&pick.device, candidate, BUFFER_HNS, PERIOD_HNS) {
            Ok((client, event, _)) => {
                drop(client);
                unsafe {
                    let _ = CloseHandle(event);
                }
                thread::sleep(Duration::from_millis(150));
                return Ok(pick.name);
            }
            Err(e) => last = format!("{e:#}"),
        }
    }
    Err(anyhow!(
        "未能独占 {} 以交给 ASIO（{last}）",
        pick.name
    ))
}

struct ReadyDop {
    sample_rate: u32,
    layout: ExclusiveLayout,
    device_name: String,
    client: IAudioClient,
    render: IAudioRenderClient,
    event: HANDLE,
    frames: u32,
}

fn prepare_dop(sample_rate: u32, preferred: Option<&str>) -> Result<ReadyDop> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let pick = pick_render_device(preferred)?;
    if pick.bluetooth {
        return Err(anyhow!("蓝牙音箱保持共享模式"));
    }
    let candidate = [ExclusiveLayout::Pcm24In32, ExclusiveLayout::Pcm32]
        .into_iter()
        .map(|layout| ExclusiveCandidate {
            sample_rate,
            layout,
        })
        .find(|candidate| format_supported(&pick.device, *candidate).unwrap_or(false));
    let Some(candidate) = candidate else {
        return Err(anyhow!(
            "WASAPI Exclusive rejected 24-bit and 32-bit PCM @ {sample_rate} Hz on {} (needed for DoP)",
            pick.name
        ));
    };
    let (client, event, frames) = activate_exclusive(&pick.device, candidate, BUFFER_HNS, PERIOD_HNS)?;
    let render: IAudioRenderClient = unsafe { client.GetService()? };
    preroll_dop(&render, frames)?;
    unsafe { client.Start()? };
    Ok(ReadyDop {
        sample_rate,
        layout: candidate.layout,
        device_name: pick.name,
        client,
        render,
        event,
        frames,
    })
}

fn preroll_dop(render: &IAudioRenderClient, frames: u32) -> Result<()> {
    unsafe {
        let ptr = render.GetBuffer(frames)?;
        let dst = ptr as *mut i32;
        let mut marker_hi = true;
        for i in 0..frames as usize {
            let word = dop_silence_i32(marker_hi);
            marker_hi = !marker_hi;
            dst.add(i * 2).write(word);
            dst.add(i * 2 + 1).write(word);
        }
        render.ReleaseBuffer(frames, 0)?;
    }
    Ok(())
}

/// Left-aligned 24-bit DoP silence (marker + 0x69 0x69). Same container as PCM exclusive.
fn dop_silence_i32(marker_hi: bool) -> i32 {
    let marker: i32 = if marker_hi { 0x05 } else { 0xFA };
    let word = (marker << 16) | (0x69 << 8) | 0x69;
    word << 8
}

fn plan_dop(guard: &DopShared, frames: usize, marker_hi: &mut bool) -> (Vec<i32>, usize, bool) {
    let mut words = Vec::with_capacity(frames * 2);
    let mut consume = 0usize;
    let mut ended = false;
    for _ in 0..frames {
        if guard.playing && guard.cursor + consume + 1 < guard.samples.len() {
            let left = guard.samples[guard.cursor + consume];
            let right = guard.samples[guard.cursor + consume + 1];
            words.push(left << 8);
            words.push(right << 8);
            consume += 2;
            let marker = ((left >> 16) & 0xff) as u8;
            *marker_hi = marker != 0x05;
        } else {
            if guard.playing {
                ended = true;
            }
            let word = dop_silence_i32(*marker_hi);
            *marker_hi = !*marker_hi;
            words.push(word);
            words.push(word);
        }
    }
    (words, consume, ended)
}

fn pump_dop(ready: ReadyDop, buffer: Arc<Mutex<DopShared>>, running: Arc<AtomicBool>) {
    let ReadyDop {
        client,
        render,
        event,
        frames,
        ..
    } = ready;
    let mut marker_hi = true;
    while running.load(Ordering::SeqCst) {
        let wait = unsafe { WaitForSingleObject(event, 200) };
        if !running.load(Ordering::SeqCst) {
            break;
        }
        if wait == WAIT_TIMEOUT {
            continue;
        }
        if wait != WAIT_OBJECT_0 {
            note_dop_fail(&buffer, "DoP exclusive event failed");
            break;
        }
        let (words, consume, ended) = {
            let guard = buffer.lock();
            plan_dop(&guard, frames as usize, &mut marker_hi)
        };
        let write_ok = unsafe {
            match render.GetBuffer(frames) {
                Ok(ptr) => {
                    let dst = ptr as *mut i32;
                    for (i, word) in words.iter().enumerate() {
                        dst.add(i).write(*word);
                    }
                    render.ReleaseBuffer(frames, 0).is_ok()
                }
                Err(_) => false,
            }
        };
        if !write_ok {
            note_dop_fail(&buffer, "DoP exclusive buffer failed");
            break;
        }
        let mut guard = buffer.lock();
        guard.cursor += consume;
        if ended {
            guard.playing = false;
            guard.finished = true;
        }
    }
    unsafe {
        let _ = client.Stop();
        let _ = CloseHandle(event);
    }
}

fn note_dop_fail(buffer: &Mutex<DopShared>, err: &str) {
    let mut guard = buffer.lock();
    guard.playing = false;
    if guard.failed.is_none() {
        guard.failed = Some(err.to_string());
    }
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

/// Result of a PCM exclusive open. The render thread stops when `stop` runs.
pub struct ExclusivePcmSession {
    running: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
    pub sample_rate: u32,
    pub device_name: String,
    pub layout_label: String,
    pub fell_back: bool,
}

impl ExclusivePcmSession {
    pub fn stop(mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for ExclusivePcmSession {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

struct ReadyExclusive {
    sample_rate: u32,
    device_name: String,
    layout_label: String,
    fell_back: bool,
    client: IAudioClient,
    render: IAudioRenderClient,
    event: HANDLE,
    frames: u32,
    layout: ExclusiveLayout,
}

/// Open exclusive PCM on `preferred` (empty = OS default).
/// Tries 24-bit, float, then 16-bit at `native_rate`, then the same order at the mix rate.
/// Does not call `Initialize` when every candidate fails `IsFormatSupported`.
pub fn start_exclusive_pcm(
    buffer: Arc<Mutex<SharedBuffer>>,
    preferred: Option<&str>,
    native_rate: u32,
) -> Result<ExclusivePcmSession> {
    let (tx, rx) = mpsc::channel();
    let running = Arc::new(AtomicBool::new(true));
    let running_th = running.clone();
    let preferred_owned = preferred.map(str::to_string);
    let join = thread::Builder::new()
        .name("wasapi-exclusive-pcm".into())
        .spawn(move || {
            let run = exclusive_pcm_thread(
                buffer,
                running_th,
                preferred_owned.as_deref(),
                native_rate,
                &tx,
            );
            if let Err(e) = run {
                let _ = tx.send(Err(format!("{e:#}")));
            }
        })?;
    match rx.recv_timeout(Duration::from_secs(7)) {
        Ok(Ok(info)) => Ok(ExclusivePcmSession {
            running,
            join: Some(join),
            sample_rate: info.0,
            device_name: info.1,
            layout_label: info.2,
            fell_back: info.3,
        }),
        Ok(Err(e)) => {
            running.store(false, Ordering::SeqCst);
            let _ = join.join();
            Err(anyhow!(e))
        }
        Err(_) => {
            running.store(false, Ordering::SeqCst);
            thread::Builder::new()
                .name("wasapi-exclusive-join".into())
                .spawn(move || {
                    let _ = join.join();
                })
                .ok();
            Err(anyhow!("WASAPI 独占打开超时"))
        }
    }
}

fn exclusive_pcm_thread(
    buffer: Arc<Mutex<SharedBuffer>>,
    running: Arc<AtomicBool>,
    preferred: Option<&str>,
    native_rate: u32,
    tx: &mpsc::Sender<Result<(u32, String, String, bool), String>>,
) -> Result<()> {
    let ready = prepare_exclusive(&buffer, preferred, native_rate)?;
    let info = (
        ready.sample_rate,
        ready.device_name.clone(),
        ready.layout_label.clone(),
        ready.fell_back,
    );
    if tx.send(Ok(info)).is_err() {
        running.store(false, Ordering::SeqCst);
    }
    pump_exclusive(ready, buffer, running);
    Ok(())
}

fn prepare_exclusive(
    buffer: &Arc<Mutex<SharedBuffer>>,
    preferred: Option<&str>,
    native_rate: u32,
) -> Result<ReadyExclusive> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let pick = pick_render_device(preferred)?;
    if pick.bluetooth {
        return Err(anyhow!("蓝牙音箱保持共享模式"));
    }
    let mix = mix_rate(&pick.device)?;
    let plan = exclusive_plan::exclusive_pcm_plan(native_rate, mix);
    if plan.is_empty() {
        return Err(anyhow!("没有可尝试的独占格式"));
    }
    let mut saw_in_use = false;
    for candidate in plan {
        if !format_supported(&pick.device, candidate)? {
            continue;
        }
        match activate_exclusive(&pick.device, candidate, BUFFER_HNS, PERIOD_HNS) {
            Ok(ready_bits) => {
                let (client, event, frames) = ready_bits;
                let render: IAudioRenderClient = unsafe { client.GetService()? };
                adopt_dsp_rate(buffer, candidate.sample_rate);
                preroll_silence(&render, frames, candidate.layout)?;
                unsafe { client.Start()? };
                buffer.lock().stream_ok.store(true, Ordering::SeqCst);
                return Ok(ReadyExclusive {
                    sample_rate: candidate.sample_rate,
                    device_name: pick.name,
                    layout_label: candidate.layout.label().to_string(),
                    fell_back: pick.fell_back,
                    client,
                    render,
                    event,
                    frames,
                    layout: candidate.layout,
                });
            }
            Err(e) if device_in_use(&e) => {
                saw_in_use = true;
                break;
            }
            Err(_) => continue,
        }
    }
    if saw_in_use {
        Err(anyhow!("设备正被占用"))
    } else {
        Err(anyhow!("设备没有接受独占格式"))
    }
}

fn pump_exclusive(ready: ReadyExclusive, buffer: Arc<Mutex<SharedBuffer>>, running: Arc<AtomicBool>) {
    let ReadyExclusive {
        client,
        render,
        event,
        frames,
        layout,
        ..
    } = ready;
    while running.load(Ordering::SeqCst) {
        let wait = unsafe { WaitForSingleObject(event, 50) };
        if !running.load(Ordering::SeqCst) {
            break;
        }
        if wait == WAIT_TIMEOUT {
            continue;
        }
        if wait != WAIT_OBJECT_0 {
            buffer.lock().stream_ok.store(false, Ordering::SeqCst);
            break;
        }
        let filled = {
            let mut guard = buffer.lock();
            output::fill_stereo_frames(&mut guard, frames as usize)
        };
        let write_ok = unsafe {
            match render.GetBuffer(frames) {
                Ok(ptr) => {
                    write_exclusive(layout, &filled, ptr);
                    render.ReleaseBuffer(frames, 0).is_ok()
                }
                Err(_) => false,
            }
        };
        if !write_ok {
            buffer.lock().stream_ok.store(false, Ordering::SeqCst);
            break;
        }
    }
    unsafe {
        let _ = client.Stop();
        let _ = CloseHandle(event);
    }
    buffer.lock().stream_ok.store(false, Ordering::SeqCst);
}

fn adopt_dsp_rate(buffer: &Arc<Mutex<SharedBuffer>>, sample_rate: u32) {
    let mut guard = buffer.lock();
    let settings = guard.dsp.settings().clone();
    guard.dsp = super::dsp::DspChain::new(sample_rate as f32);
    guard.dsp.set_settings(settings);
}

fn preroll_silence(render: &IAudioRenderClient, frames: u32, layout: ExclusiveLayout) -> Result<()> {
    unsafe {
        let ptr = render.GetBuffer(frames)?;
        let bytes = frames as usize * frame_bytes(layout);
        std::ptr::write_bytes(ptr, 0, bytes);
        render.ReleaseBuffer(frames, 0)?;
    }
    Ok(())
}

fn frame_bytes(layout: ExclusiveLayout) -> usize {
    match layout {
        ExclusiveLayout::Float32 | ExclusiveLayout::Pcm24In32 | ExclusiveLayout::Pcm32 => 8,
        ExclusiveLayout::Pcm16 => 4,
    }
}

fn write_exclusive(layout: ExclusiveLayout, tmp: &[f32], ptr: *mut u8) {
    unsafe {
        match layout {
            ExclusiveLayout::Float32 => {
                let dst = ptr as *mut f32;
                for (i, sample) in tmp.iter().enumerate() {
                    dst.add(i).write(*sample);
                }
            }
            ExclusiveLayout::Pcm16 => {
                let dst = ptr as *mut i16;
                for (i, sample) in tmp.iter().enumerate() {
                    let v = (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
                    dst.add(i).write(v);
                }
            }
            ExclusiveLayout::Pcm24In32 => {
                let dst = ptr as *mut i32;
                for (i, sample) in tmp.iter().enumerate() {
                    dst.add(i).write(exclusive_plan::pack_pcm24_left(*sample));
                }
            }
            ExclusiveLayout::Pcm32 => {
                let dst = ptr as *mut i32;
                for (i, sample) in tmp.iter().enumerate() {
                    let v = (sample.clamp(-1.0, 1.0) * 2_147_483_647.0).round() as i32;
                    dst.add(i).write(v);
                }
            }
        }
    }
}

fn device_in_use(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<windows::core::Error>()
            .is_some_and(|e| e.code() == AUDCLNT_E_DEVICE_IN_USE)
    }) || err.to_string().contains("0x8889000A")
}

struct RenderPick {
    device: IMMDevice,
    name: String,
    fell_back: bool,
    bluetooth: bool,
}

pub struct RenderEndpoint {
    pub name: String,
    pub bluetooth: bool,
}

fn com_ready() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn device_enumerator() -> Option<IMMDeviceEnumerator> {
    com_ready();
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() }
}

/// Active render endpoints, friendly name plus whether the driver is Bluetooth.
/// Property reads only. Does not call `Initialize`.
pub fn active_render_endpoints() -> Vec<RenderEndpoint> {
    let Some(enumerator) = device_enumerator() else {
        return Vec::new();
    };
    unsafe {
        let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let count = collection.GetCount().unwrap_or(0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(dev) = collection.Item(i) else {
                continue;
            };
            let Some(name) = endpoint_friendly_name(&dev) else {
                continue;
            };
            let bluetooth = endpoint_is_bluetooth(&dev);
            out.push(RenderEndpoint { name, bluetooth });
        }
        out
    }
}

pub fn active_render_names() -> Vec<String> {
    active_render_endpoints()
        .into_iter()
        .map(|endpoint| endpoint.name)
        .collect()
}

pub fn bluetooth_render_names() -> Vec<String> {
    active_render_endpoints()
        .into_iter()
        .filter(|endpoint| endpoint.bluetooth)
        .map(|endpoint| endpoint.name)
        .collect()
}

/// The endpoint we would open: the preferred name, or the console default when
/// the preference is empty. Missing preferred names are not Bluetooth here;
/// the open path retries before it gives up.
pub fn render_target_is_bluetooth(preferred: Option<&str>) -> bool {
    let endpoints = active_render_endpoints();
    let names: Vec<String> = endpoints.iter().map(|e| e.name.clone()).collect();
    if let Some(want) = output::resolve_output_name(&names, preferred) {
        return endpoints
            .iter()
            .any(|endpoint| endpoint.name == want && endpoint.bluetooth);
    }
    if preferred.map(str::trim).is_some_and(|s| !s.is_empty()) {
        return false;
    }
    let Some(enumerator) = device_enumerator() else {
        return false;
    };
    unsafe {
        let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) else {
            return false;
        };
        endpoint_is_bluetooth(&device)
    }
}

fn pick_render_device(preferred: Option<&str>) -> Result<RenderPick> {
    let wanted = preferred.map(str::trim).is_some_and(|s| !s.is_empty());
    let attempts = if wanted { 6 } else { 1 };
    let mut fallback: Option<RenderPick> = None;
    for attempt in 0..attempts {
        let pick = unsafe { enumerate_render_pick(preferred)? };
        if !pick.fell_back || !wanted {
            return Ok(pick);
        }
        fallback = Some(pick);
        if attempt + 1 < attempts {
            thread::sleep(Duration::from_millis(200));
        }
    }
    fallback.ok_or_else(|| anyhow!("没有可用的播放设备"))
}

unsafe fn enumerate_render_pick(preferred: Option<&str>) -> Result<RenderPick> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let collection = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
    let count = collection.GetCount().unwrap_or(0);
    let mut names = Vec::new();
    let mut devices = Vec::new();
    for i in 0..count {
        let dev = collection.Item(i)?;
        let name = endpoint_friendly_name(&dev).unwrap_or_else(|| format!("Output {i}"));
        names.push(name.clone());
        devices.push((name, dev));
    }
    if let Some(want) = output::resolve_output_name(&names, preferred) {
        if let Some((name, device)) = devices.into_iter().find(|(n, _)| n == &want) {
            let bluetooth = endpoint_is_bluetooth(&device);
            return Ok(RenderPick {
                device,
                name,
                fell_back: false,
                bluetooth,
            });
        }
    }
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let name = endpoint_friendly_name(&device).unwrap_or_else(|| "Default Output".into());
    let wanted = preferred.map(str::trim).is_some_and(|s| !s.is_empty());
    let bluetooth = endpoint_is_bluetooth(&device);
    Ok(RenderPick {
        device,
        name,
        fell_back: wanted,
        bluetooth,
    })
}

fn mix_rate(device: &IMMDevice) -> Result<u32> {
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let mix = client.GetMixFormat()?;
        let sr = (*mix).nSamplesPerSec;
        CoTaskMemFree(Some(mix as *const _ as _));
        Ok(sr)
    }
}

fn format_supported(device: &IMMDevice, candidate: ExclusiveCandidate) -> Result<bool> {
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let fmt = wave_for(candidate);
        Ok(client
            .IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &fmt.Format, None)
            .is_ok())
    }
}

fn activate_exclusive(
    device: &IMMDevice,
    candidate: ExclusiveCandidate,
    buffer_hns: u32,
    period_hns: u32,
) -> Result<(IAudioClient, HANDLE, u32)> {
    let fmt = wave_for(candidate);
    let flags = stream_flag_event();
    let client = open_exclusive_client(device, &fmt, flags, buffer_hns, period_hns)?;
    let event = unsafe { CreateEventW(None, false, false, None)? };
    if let Err(e) = unsafe { client.SetEventHandle(event) } {
        unsafe {
            let _ = CloseHandle(event);
        }
        return Err(anyhow!(e));
    }
    let frames = unsafe { client.GetBufferSize()? };
    Ok((client, event, frames))
}

/// Some USB DACs (the PHA-3 included) reject a 40 ms buffer outright
/// (`AUDCLNT_E_INVALIDARG`), so retry the same format with the aligned size and
/// finally with the conservative 10 ms buffer that always worked.
fn open_exclusive_client(
    device: &IMMDevice,
    fmt: &windows::Win32::Media::Audio::WAVEFORMATEXTENSIBLE,
    flags: u32,
    buffer_hns: u32,
    period_hns: u32,
) -> Result<IAudioClient> {
    let init = |buf: i64, per: i64| -> Result<IAudioClient> {
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                flags,
                buf,
                per,
                &fmt.Format,
                None,
            )?;
        }
        Ok(client)
    };
    match init(i64::from(buffer_hns), i64::from(period_hns)) {
        Ok(client) => Ok(client),
        Err(e) => {
            let code = e
                .downcast_ref::<windows::core::Error>()
                .map(|w| w.code());
            if code == Some(AUDCLNT_E_DEVICE_IN_USE) {
                return Err(e);
            }
            // Aligned retry: ask the device for its size first.
            let probe: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
            if let Ok(frames) = unsafe { probe.GetBufferSize() } {
                if frames > 0 {
                    let aligned =
                        exclusive_plan::aligned_period_hns(frames, fmt.Format.nSamplesPerSec);
                    if aligned > 0 {
                        if let Ok(client) = init(aligned, aligned) {
                            return Ok(client);
                        }
                    }
                }
            }
            drop(probe);
            init(100_000, 100_000).map_err(|_| e)
        }
    }
}

fn stream_flag_event() -> u32 {
    flag_as_u32(AUDCLNT_STREAMFLAGS_EVENTCALLBACK)
}

fn flag_as_u32(flag: impl Into<u32>) -> u32 {
    flag.into()
}

fn wave_for(candidate: ExclusiveCandidate) -> WAVEFORMATEXTENSIBLE {
    match candidate.layout {
        ExclusiveLayout::Float32 => make_float_stereo(candidate.sample_rate, 32),
        ExclusiveLayout::Pcm24In32 => make_pcm24_stereo(candidate.sample_rate),
        ExclusiveLayout::Pcm32 => make_pcm32_stereo(candidate.sample_rate),
        ExclusiveLayout::Pcm16 => make_pcm16_stereo(candidate.sample_rate),
    }
}

fn make_pcm32_stereo(sample_rate: u32) -> WAVEFORMATEXTENSIBLE {
    let bits = 32u16;
    let block = 8u16;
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
    fmt.Samples.wValidBitsPerSample = bits;
    fmt
}

fn make_pcm16_stereo(sample_rate: u32) -> WAVEFORMATEXTENSIBLE {
    let bits = 16u16;
    let block = 4u16;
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
    fmt.Samples.wValidBitsPerSample = bits;
    fmt
}

fn endpoint_friendly_name(device: &IMMDevice) -> Option<String> {
    // PKEY_Device_FriendlyName
    endpoint_prop_string(device, 14)
}

fn endpoint_is_bluetooth(device: &IMMDevice) -> bool {
    // PKEY_Device_EnumeratorName. A2DP is BTHENUM, headset profile is BTHHFENUM.
    endpoint_prop_string(device, 24)
        .is_some_and(|name| output::enumerator_is_bluetooth(&name))
}

fn endpoint_prop_string(device: &IMMDevice, pid: u32) -> Option<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let key = PROPERTYKEY {
            fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
            pid,
        };
        let mut value = store.GetValue(&key).ok()?;
        let pw = windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc(&value)
            .ok()?;
        let name = pw.to_string().ok();
        CoTaskMemFree(Some(pw.as_ptr() as *const _));
        let _ = windows::Win32::System::Com::StructuredStorage::PropVariantClear(&mut value);
        name.filter(|s| !s.trim().is_empty())
    }
}



