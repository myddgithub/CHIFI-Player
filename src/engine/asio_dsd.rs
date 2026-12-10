//! ASIO native 1-bit DSD — Rust side + C shim (`native/asio_dsd_shim*`).
//!
//! - Default / CI: stub shim → `native_dsd_available() == false` → player falls back to DoP.
//! - Local: `CPAL_ASIO_DIR` + `cargo build --features asio` compiles the real shim
//!   (`cfg(asio_native_sdk)`). See `build-asio.ps1` and `构建说明.txt`.

use anyhow::{anyhow, bail, Context, Result};
use scarletbook::audio::FRAME_BYTES_PER_CHANNEL;
use scarletbook::{Disc, Slot};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Seconds of DSD queued before ASIOStart. The rest of a network ISO is read while playing.
const SACD_PREROLL_SECS: f64 = 2.0;

#[link(name = "hifi_asio_dsd", kind = "static")]
extern "C" {
    fn hifi_asio_dsd_available() -> i32;
    fn hifi_asio_dsd_probe(clsid_utf8: *const i8) -> i32;
    fn hifi_asio_dsd_open(
        clsid_utf8: *const i8,
        dsd_rate: u32,
        channels: i32,
        out_handle: *mut *mut std::ffi::c_void,
    ) -> i32;
    fn hifi_asio_dsd_submit(
        handle: *mut std::ffi::c_void,
        bytes: *const u8,
        nbytes: usize,
    ) -> i32;
    fn hifi_asio_dsd_start(handle: *mut std::ffi::c_void) -> i32;
    fn hifi_asio_dsd_close(handle: *mut std::ffi::c_void);
    fn hifi_asio_dsd_last_error() -> *const i8;
}

fn last_error() -> String {
    unsafe {
        let p = hifi_asio_dsd_last_error();
        if p.is_null() {
            return String::new();
        }
        std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// True when this binary was built against the Steinberg SDK native shim.
pub fn native_dsd_available() -> bool {
    cfg!(asio_native_sdk) && unsafe { hifi_asio_dsd_available() != 0 }
}

/// Probe a driver CLSID (or `None` for default) for DSD capability.
pub fn probe_driver_dsd(clsid: Option<&str>) -> Result<bool> {
    let c = clsid
        .map(|s| std::ffi::CString::new(s).context("CLSID"))
        .transpose()?;
    let ptr = c.as_ref().map(|s| s.as_ptr()).unwrap_or(std::ptr::null());
    let r = unsafe { hifi_asio_dsd_probe(ptr) };
    if r < 0 {
        bail!("ASIO DSD probe failed: {}", last_error());
    }
    Ok(r > 0)
}

#[derive(Clone, Debug)]
pub struct NativeDsdTrack {
    /// Interleaved per-channel DSD bytes (MSB-first), stereo duplicated if mono.
    pub bytes: Vec<u8>,
    pub dsd_rate: u32,
    pub channels: u8,
    pub duration_secs: f64,
}

/// MSB-first planar channels → interleaved L,R,L,R bytes (the ASIO submit wire format).
pub fn interleave_planar_msb(left: &[u8], right: &[u8]) -> Vec<u8> {
    let n = left.len().min(right.len());
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        out.push(left[i]);
        out.push(right[i]);
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativePathKind {
    Dsf,
    Sacd,
    Unsupported,
}

fn native_path_kind(path: &Path) -> NativePathKind {
    if super::dsd::parse_sacd_path(path).is_some() {
        return NativePathKind::Sacd;
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("dsf") => NativePathKind::Dsf,
        _ => NativePathKind::Unsupported,
    }
}

/// Decode DSF into a raw 1-bit stream suitable for ASIO DSD submit.
pub fn load_dsf_native(path: &Path) -> Result<NativeDsdTrack> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut header = [0u8; 92];
    file.read_exact(&mut header).context("DSF header")?;
    if &header[0..4] != b"DSD " || &header[28..32] != b"fmt " {
        bail!("not a DSF file");
    }
    let channels = u32::from_le_bytes(header[52..56].try_into().unwrap()) as usize;
    let dsd_rate = u32::from_le_bytes(header[56..60].try_into().unwrap());
    let bits_per_sample = u32::from_le_bytes(header[60..64].try_into().unwrap());
    let sample_count = u64::from_le_bytes(header[64..72].try_into().unwrap());
    let block_size = u32::from_le_bytes(header[72..76].try_into().unwrap()) as usize;
    if !(1..=2).contains(&channels) {
        bail!("native DSD supports mono/stereo only");
    }
    if dsd_rate == 0 {
        bail!("bad DSD rate");
    }
    let lsb_first = bits_per_sample == 1;
    let fmt_chunk_size = u64::from_le_bytes(header[32..40].try_into().unwrap());
    let data_hdr_pos = 28 + fmt_chunk_size;
    file.seek(SeekFrom::Start(data_hdr_pos))?;
    let mut data_hdr = [0u8; 12];
    file.read_exact(&mut data_hdr)?;
    if &data_hdr[0..4] != b"data" {
        bail!("DSF missing data chunk");
    }
    let data_chunk_size = u64::from_le_bytes(data_hdr[4..12].try_into().unwrap());
    let data_bytes = data_chunk_size.saturating_sub(12) as usize;
    let mut raw = vec![0u8; data_bytes];
    file.read_exact(&mut raw)?;

    let block = if block_size == 0 { 4096 } else { block_size };
    let bytes_per_ch = sample_count.div_ceil(8) as usize;
    let mut ch_bytes: Vec<Vec<u8>> = (0..channels).map(|_| Vec::with_capacity(bytes_per_ch)).collect();
    let mut offset = 0usize;
    while offset + block * channels <= raw.len() {
        for ch in 0..channels {
            let start = offset + ch * block;
            ch_bytes[ch].extend_from_slice(&raw[start..start + block]);
        }
        offset += block * channels;
    }
    for ch in &mut ch_bytes {
        ch.truncate(bytes_per_ch);
        if lsb_first {
            for b in ch.iter_mut() {
                *b = b.reverse_bits();
            }
        }
    }
    if channels == 1 {
        ch_bytes.push(ch_bytes[0].clone());
    }
    let out = interleave_planar_msb(&ch_bytes[0], &ch_bytes[1]);
    let duration_secs = sample_count as f64 / dsd_rate as f64;
    Ok(NativeDsdTrack {
        bytes: out,
        dsd_rate,
        channels: 2,
        duration_secs,
    })
}

/// DSF, or stereo/mono SACD ISO. DFF and other files are rejected before ASIOInit.
pub fn load_native_track(path: &Path) -> Result<NativeDsdTrack> {
    match native_path_kind(path) {
        NativePathKind::Sacd => {
            let (iso, area, track) = super::dsd::parse_sacd_path(path).context("SACD path")?;
            let (left, right) = super::dsd::read_sacd_stereo_dsd(&iso, area, track)?;
            let n = left.len().min(right.len());
            let bytes = interleave_planar_msb(&left[..n], &right[..n]);
            let dsd_rate = 2_822_400u32;
            let samples = n as u64 * 8;
            Ok(NativeDsdTrack {
                bytes,
                dsd_rate,
                channels: 2,
                duration_secs: samples as f64 / f64::from(dsd_rate),
            })
        }
        NativePathKind::Dsf => load_dsf_native(path),
        NativePathKind::Unsupported => bail!("原生 1-bit 只支持 DSF 和立体声 SACD ISO"),
    }
}

enum ReadMsg {
    Data(Vec<u8>),
    Failed(String),
}

fn engine_log(msg: &str) {
    eprintln!("[hifi-engine] {msg}");
    let dir = crate::persist::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("engine.log"))
    {
        let _ = writeln!(f, "{msg}");
    }
}

fn slot_from_u8(v: u8) -> Slot {
    if v == 1 {
        Slot::Multichannel
    } else {
        Slot::TwoChannel
    }
}

fn sacd_native_info(path: &Path) -> Result<(PathBuf, u8, u8, f64, u8)> {
    let (iso, area_slot, track_no) = super::dsd::parse_sacd_path(path).context("SACD path")?;
    let file = File::open(&iso).with_context(|| format!("open {}", iso.display()))?;
    let disc = Disc::open(BufReader::with_capacity(1 << 20, file))
        .map_err(|e| anyhow!("SACD open: {e}"))?;
    let area = disc
        .toc()
        .area(slot_from_u8(area_slot))
        .ok_or_else(|| anyhow!("SACD area {area_slot} missing"))?;
    let channels = area.channel_count;
    if !(1..=2).contains(&channels) {
        bail!("只支持 SACD 立体声或单声道（这一区是 {channels} 声道）");
    }
    let track = area
        .tracks
        .iter()
        .find(|t| t.number == track_no)
        .ok_or_else(|| anyhow!("SACD track {track_no} missing"))?;
    let duration = track.duration_frames as f64 / 75.0;
    Ok((iso, area_slot, track_no, duration, channels))
}

fn read_sacd_interleaved(
    iso: &Path,
    area_slot: u8,
    track_no: u8,
    channels: u8,
    tx: &std::sync::mpsc::SyncSender<ReadMsg>,
    stop: &AtomicBool,
) -> Result<()> {
    let file = File::open(iso).with_context(|| format!("open {}", iso.display()))?;
    let mut disc = Disc::open(BufReader::with_capacity(1 << 20, file))
        .map_err(|e| anyhow!("SACD open: {e}"))?;
    let expect = usize::from(channels) * FRAME_BYTES_PER_CHANNEL;
    let mut batch = Vec::new();
    batch.reserve(256 * 1024);
    for fr in disc
        .track_audio(slot_from_u8(area_slot), u32::from(track_no))
        .map_err(|e| anyhow!("SACD track_audio: {e}"))?
    {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let audio = fr.map_err(|e| anyhow!("SACD frame: {e}"))?;
        if audio.data.len() != expect {
            bail!(
                "SACD frame 长度 {} 与 {channels} 声道不符",
                audio.data.len()
            );
        }
        if channels == 1 {
            for b in &audio.data {
                batch.push(*b);
                batch.push(*b);
            }
        } else {
            batch.extend_from_slice(&audio.data);
        }
        if batch.len() >= 256 * 1024 {
            if tx.send(ReadMsg::Data(std::mem::take(&mut batch))).is_err() {
                return Ok(());
            }
            batch.reserve(256 * 1024);
        }
    }
    if !batch.is_empty() && tx.send(ReadMsg::Data(batch)).is_err() {
        return Ok(());
    }
    Ok(())
}

fn take_preroll(rx: &Receiver<ReadMsg>, preroll_bytes: usize) -> Result<Vec<u8>> {
    let mut pre = Vec::new();
    loop {
        if pre.len() >= preroll_bytes {
            break;
        }
        match rx.recv() {
            Ok(ReadMsg::Data(chunk)) => pre.extend_from_slice(&chunk),
            Ok(ReadMsg::Failed(e)) => bail!("ASIO native SACD read failed: {e}"),
            Err(_) => {
                if pre.is_empty() {
                    bail!("SACD track produced no frames");
                }
                break;
            }
        }
    }
    Ok(pre)
}

fn open_asio(driver_hint: Option<&str>, dsd_rate: u32, channels: i32) -> Result<*mut std::ffi::c_void> {
    let c_clsid = driver_hint
        .map(|s| std::ffi::CString::new(s).context("CLSID"))
        .transpose()?;
    let clsid_ptr = c_clsid
        .as_ref()
        .map(|s| s.as_ptr())
        .unwrap_or(std::ptr::null());
    let mut handle: *mut std::ffi::c_void = std::ptr::null_mut();
    let rc = unsafe { hifi_asio_dsd_open(clsid_ptr, dsd_rate, channels, &mut handle) };
    if rc != 0 || handle.is_null() {
        bail!("ASIO native open failed: {}", last_error());
    }
    Ok(handle)
}

fn submit_asio(handle: *mut std::ffi::c_void, bytes: &[u8]) -> Result<()> {
    if bytes.len() < 2 {
        bail!("ASIO native submit failed: empty preroll");
    }
    let rc = unsafe { hifi_asio_dsd_submit(handle, bytes.as_ptr(), bytes.len()) };
    if rc != 0 {
        bail!("ASIO native submit failed: {}", last_error());
    }
    Ok(())
}

fn start_asio(handle: *mut std::ffi::c_void) -> Result<()> {
    let rc = unsafe { hifi_asio_dsd_start(handle) };
    if rc != 0 {
        bail!("ASIO native start failed: {}", last_error());
    }
    Ok(())
}

fn hold_then_close(handle: *mut std::ffi::c_void, started: Instant, duration: f64, stop: &AtomicBool) {
    if !stop.load(Ordering::SeqCst) {
        let deadline = started + Duration::from_secs_f64(duration.max(0.1));
        while Instant::now() < deadline {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    unsafe { hifi_asio_dsd_close(handle) };
}

/// SACD ISO: open Sony ASIO after ~2s of audio, and keep reading the rest.
fn try_start_sacd_stream(path: &Path, driver_hint: Option<&str>) -> Result<NativeDsdSession> {
    let (iso, area_slot, track_no, duration, channels) = sacd_native_info(path)?;
    let dsd_rate = 2_822_400u32;
    let preroll_bytes = (f64::from(dsd_rate) / 8.0 * SACD_PREROLL_SECS * 2.0) as usize;
    let (tx, rx) = sync_channel::<ReadMsg>(8);
    let reader_stop = Arc::new(AtomicBool::new(false));
    let reader_stop_t = reader_stop.clone();
    thread::Builder::new()
        .name("asio-sacd-read".into())
        .spawn(move || {
            if let Err(e) =
                read_sacd_interleaved(&iso, area_slot, track_no, channels, &tx, &reader_stop_t)
            {
                let _ = tx.send(ReadMsg::Failed(format!("{e:#}")));
            }
        })
        .context("spawn asio-sacd-read")?;

    let pre = match take_preroll(&rx, preroll_bytes) {
        Ok(pre) => pre,
        Err(e) => {
            reader_stop.store(true, Ordering::SeqCst);
            return Err(e);
        }
    };
    engine_log(&format!("ASIO native preroll {} bytes", pre.len()));

    let handle = match open_asio(driver_hint, dsd_rate, 2) {
        Ok(handle) => handle,
        Err(e) => {
            reader_stop.store(true, Ordering::SeqCst);
            return Err(e);
        }
    };
    if let Err(e) = submit_asio(handle, &pre).and_then(|()| start_asio(handle)) {
        unsafe { hifi_asio_dsd_close(handle) };
        reader_stop.store(true, Ordering::SeqCst);
        return Err(e);
    }

    let started = Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_t = stop.clone();
    let handle_addr = handle as usize;
    let join = thread::Builder::new()
        .name("asio-native-dsd".into())
        .spawn(move || {
            let handle = handle_addr as *mut std::ffi::c_void;
            loop {
                if stop_t.load(Ordering::SeqCst) {
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(ReadMsg::Data(chunk)) => {
                        if unsafe { hifi_asio_dsd_submit(handle, chunk.as_ptr(), chunk.len()) } != 0
                        {
                            break;
                        }
                    }
                    Ok(ReadMsg::Failed(e)) => {
                        engine_log(&format!("ASIO native SACD read failed: {e}"));
                        break;
                    }
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            hold_then_close(handle, started, duration, &stop_t);
            reader_stop.store(true, Ordering::SeqCst);
            stop_t.store(true, Ordering::SeqCst);
        })
        .context("spawn asio-native-dsd")?;

    Ok(NativeDsdSession {
        stop,
        join: Some(join),
        started,
        duration_secs: duration,
        dsd_rate,
    })
}

/// Live native playback session (stops on drop).
pub struct NativeDsdSession {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
    started: Instant,
    pub duration_secs: f64,
    pub dsd_rate: u32,
}

impl NativeDsdSession {
    pub fn finished(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Elapsed time since ASIOStart.
    pub fn position_secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
}

impl Drop for NativeDsdSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Open ASIO native DSD for `path`, using optional driver CLSID hint (Sony preferred by caller).
pub fn try_start_native_dsd(path: &Path, driver_hint: Option<&str>) -> Result<NativeDsdSession> {
    if !native_dsd_available() {
        bail!(
            "ASIO native 1-bit DSD not in this build \
             (set CPAL_ASIO_DIR and rebuild with --features asio; use DoP for now)"
        );
    }
    if native_path_kind(path) == NativePathKind::Sacd {
        return try_start_sacd_stream(path, driver_hint);
    }
    let track = load_native_track(path)?;
    let c_clsid = driver_hint
        .map(|s| std::ffi::CString::new(s).context("CLSID"))
        .transpose()?;
    let clsid_ptr = c_clsid
        .as_ref()
        .map(|s| s.as_ptr())
        .unwrap_or(std::ptr::null());

    let mut handle: *mut std::ffi::c_void = std::ptr::null_mut();
    let rc = unsafe {
        hifi_asio_dsd_open(
            clsid_ptr,
            track.dsd_rate,
            track.channels as i32,
            &mut handle,
        )
    };
    if rc != 0 || handle.is_null() {
        bail!("ASIO native open failed: {}", last_error());
    }

    let rc = unsafe { hifi_asio_dsd_submit(handle, track.bytes.as_ptr(), track.bytes.len()) };
    if rc != 0 {
        unsafe { hifi_asio_dsd_close(handle) };
        bail!("ASIO native submit failed: {}", last_error());
    }
    let rc = unsafe { hifi_asio_dsd_start(handle) };
    if rc != 0 {
        unsafe { hifi_asio_dsd_close(handle) };
        bail!("ASIO native start failed: {}", last_error());
    }

    let started = Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_t = stop.clone();
    let duration = track.duration_secs;
    let dsd_rate = track.dsd_rate;
    // Raw ASIO handle is only touched on this worker / Drop path.
    let handle_addr = handle as usize;
    let join = thread::Builder::new()
        .name("asio-native-dsd".into())
        .spawn(move || {
            let handle = handle_addr as *mut std::ffi::c_void;
            // Hold the ASIO session for track duration (or until drop).
            let steps = ((duration.max(0.1)) / 0.05) as u64;
            for _ in 0..steps {
                if stop_t.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            unsafe { hifi_asio_dsd_close(handle) };
            stop_t.store(true, Ordering::SeqCst);
        })
        .context("spawn asio-native-dsd")?;

    Ok(NativeDsdSession {
        stop,
        join: Some(join),
        started,
        duration_secs: duration,
        dsd_rate,
    })
}

/// Driver name for `loadAsioDriver` (it compares names, not CLSIDs).
/// Sony / Walkman first. A CLSID is used only when that entry has no name;
/// the shim maps `{...}` back to the registry key.
pub fn prefer_sony_driver(drivers: &[crate::engine::dsd_out::AsioDriverInfo]) -> Option<&str> {
    fn token(d: &crate::engine::dsd_out::AsioDriverInfo) -> Option<&str> {
        if !d.name.is_empty() {
            Some(d.name.as_str())
        } else if !d.clsid.is_empty() {
            Some(d.clsid.as_str())
        } else {
            None
        }
    }
    drivers
        .iter()
        .find(|d| {
            let n = d.name.to_ascii_lowercase();
            n.contains("sony") || n.contains("walkman") || n.contains("nw-")
        })
        .and_then(token)
        .or_else(|| drivers.iter().find_map(token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleave_pairs_left_then_right() {
        let bytes = interleave_planar_msb(&[0x11, 0x22], &[0x55, 0x66]);
        assert_eq!(bytes, vec![0x11, 0x55, 0x22, 0x66]);
    }

    fn byte_for_driver(msb: u8, lsb_first: bool) -> u8 {
        if lsb_first {
            msb.reverse_bits()
        } else {
            msb
        }
    }

    fn expand_ner8(msb: u8) -> [u8; 8] {
        let mut out = [0u8; 8];
        for i in 0..8 {
            out[i] = (msb >> (7 - i)) & 1;
        }
        out
    }

    #[test]
    fn lsb_driver_reverses_msb_byte() {
        assert_eq!(byte_for_driver(0b1111_0000, false), 0b1111_0000);
        assert_eq!(byte_for_driver(0b1111_0000, true), 0b0000_1111);
    }

    #[test]
    fn ner8_expands_msb_first() {
        assert_eq!(expand_ner8(0b1000_0001), [1, 0, 0, 0, 0, 0, 0, 1]);
    }

    #[test]
    fn sacd_is_native_dff_is_not() {
        assert_eq!(
            native_path_kind(Path::new(r"Z:\music\a.iso|SACD|0|1")),
            NativePathKind::Sacd
        );
        assert_eq!(
            native_path_kind(Path::new(r"Z:\music\a.dsf")),
            NativePathKind::Dsf
        );
        assert_eq!(
            native_path_kind(Path::new(r"Z:\music\a.dff")),
            NativePathKind::Unsupported
        );
    }
}
