//! ASIO native 1-bit DSD — Rust side + C shim (`native/asio_dsd_shim*`).
//!
//! - Default / CI: stub shim → `native_dsd_available() == false` → player falls back to DoP.
//! - Local: `CPAL_ASIO_DIR` + `cargo build --features asio` compiles the real shim
//!   (`cfg(asio_native_sdk)`). See `build-asio.ps1` and `构建说明.txt`.

use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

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
    // Interleave L/R by byte for submit.
    let n = ch_bytes[0].len().min(ch_bytes[1].len());
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        out.push(ch_bytes[0][i]);
        out.push(ch_bytes[1][i]);
    }
    let duration_secs = sample_count as f64 / dsd_rate as f64;
    Ok(NativeDsdTrack {
        bytes: out,
        dsd_rate,
        channels: 2,
        duration_secs,
    })
}

/// Live native playback session (stops on drop).
pub struct NativeDsdSession {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
    pub duration_secs: f64,
    pub dsd_rate: u32,
}

impl NativeDsdSession {
    pub fn finished(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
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
    let track = load_dsf_native(path)?;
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
        duration_secs: duration,
        dsd_rate,
    })
}

/// Pick a Sony-ish CLSID from enumerated drivers, if any.
pub fn prefer_sony_clsid(drivers: &[crate::engine::dsd_out::AsioDriverInfo]) -> Option<&str> {
    drivers
        .iter()
        .find(|d| {
            let n = d.name.to_ascii_lowercase();
            n.contains("sony") || n.contains("walkman") || n.contains("nw-")
        })
        .map(|d| d.clsid.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            drivers
                .iter()
                .map(|d| d.clsid.as_str())
                .find(|s| !s.is_empty())
        })
}
