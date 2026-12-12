//! ASIO native 1-bit DSD — Rust side + C shim (`native/asio_dsd_shim*`).
//!
//! - Default / CI: stub shim → `native_dsd_available() == false` → player falls back to DoP.
//! - Local: `CPAL_ASIO_DIR` + `cargo build --features asio` compiles the real shim
//!   (`cfg(asio_native_sdk)`). See `build-asio.ps1` and `构建说明.txt`.

use anyhow::{anyhow, bail, Context, Result};
use scarletbook::audio::FRAME_BYTES_PER_CHANNEL;
use scarletbook::{AreaIndex, Disc, IndexOptions, Slot};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// Seconds of DSD queued before ASIOStart. The rest of a network ISO is read while playing.
const SACD_PREROLL_SECS: f64 = 2.0;
/// Quiet MSB-first DSD byte. Zeros are a loud hash; 0x69 is the idle pattern.
const DSD_SILENCE_MSB: u8 = 0x69;
/// Silence before the first sample so the DAC can lock without hashing the song.
const START_LEAD_SECS: f64 = 3.0;
/// Silence spliced in front of a track change so the DAC re-locks on 0x69,
/// not on the first notes. Same length as the fresh-start lead-in.
const HANDOFF_MUTE_SECS: f64 = START_LEAD_SECS;
/// How far the SACD reader may run ahead of the DAC. Decoding a whole long
/// track in one burst starves the ASIO callback and the PHA-3 hashes.
const READ_AHEAD_SECS: f64 = 12.0;

#[link(name = "hifi_asio_dsd", kind = "static")]
extern "C" {
    fn hifi_asio_dsd_available() -> i32;
    #[allow(dead_code)]
fn hifi_asio_dsd_probe(clsid_utf8: *const i8) -> i32;
    fn hifi_asio_dsd_open(
        clsid_utf8: *const i8,
        dsd_rate: u32,
        channels: i32,
        reserve_per_channel: usize,
        out_handle: *mut *mut std::ffi::c_void,
    ) -> i32;
    fn hifi_asio_dsd_submit(
        handle: *mut std::ffi::c_void,
        bytes: *const u8,
        nbytes: usize,
    ) -> i32;
    fn hifi_asio_dsd_cut_and_append(
        handle: *mut std::ffi::c_void,
        bytes: *const u8,
        nbytes: usize,
    ) -> i32;
    fn hifi_asio_dsd_start(handle: *mut std::ffi::c_void) -> i32;
    fn hifi_asio_dsd_drained(handle: *mut std::ffi::c_void) -> i32;
    fn hifi_asio_dsd_ahead(handle: *mut std::ffi::c_void) -> usize;
    fn hifi_asio_dsd_reset_pending(handle: *mut std::ffi::c_void) -> i32;
    fn hifi_asio_dsd_set_paused(handle: *mut std::ffi::c_void, paused: i32) -> i32;
    fn hifi_asio_dsd_meter(handle: *mut std::ffi::c_void, l: *mut f32, r: *mut f32) -> i32;
    fn hifi_asio_dsd_recover(handle: *mut std::ffi::c_void) -> i32;
    fn hifi_asio_dsd_max_lock_wait_us() -> i32;
    fn hifi_asio_dsd_max_hold_us() -> i32;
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

/// How long the engine may wait for a worker before detaching it.
const JOIN_WAIT_READER: Duration = Duration::from_millis(500);
const JOIN_WAIT_FEED: Duration = Duration::from_millis(1000);

/// Wait for a worker thread, but never block the engine forever. A reader
/// stuck on a network share (SMB on `V:\` / `Z:\`) or a WASAPI call inside
/// the DoP thread must not freeze the whole command loop; the caller detaches
/// and carries on, and the worker exits once its channel sender fails.
fn join_within(handle: thread::JoinHandle<()>, wait: Duration, what: &str) -> bool {
    let deadline = Instant::now() + wait;
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            engine_log(&format!("thread join timeout: {what} (detached)"));
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let _ = handle.join();
    true
}

/// True when this binary was built against the Steinberg SDK native shim.
pub fn native_dsd_available() -> bool {
    cfg!(asio_native_sdk) && unsafe { hifi_asio_dsd_available() != 0 }
}

/// Probe a driver CLSID (or `None` for default) for DSD capability.
#[allow(dead_code)]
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
    Dff,
    Sacd,
    Unsupported,
}

fn native_path_kind(path: &Path) -> NativePathKind {
    if super::dsd::parse_sacd_path(path).is_some() {
        return NativePathKind::Sacd;
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("dsf") => NativePathKind::Dsf,
        Some(ext) if ext.eq_ignore_ascii_case("dff") || ext.eq_ignore_ascii_case("dsdiff") => {
            NativePathKind::Dff
        }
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

/// DSF, uncompressed stereo/mono DFF, or stereo/mono SACD ISO.
/// DST-compressed DFF is rejected before ASIOInit.
pub fn load_native_track(path: &Path) -> Result<NativeDsdTrack> {
    match native_path_kind(path) {
        NativePathKind::Dff => {
            let (left, right, dsd_rate) = super::dsd_out::load_dff_stereo_planar(path)?;
            let n = left.len().min(right.len());
            let bytes = interleave_planar_msb(&left[..n], &right[..n]);
            let samples = n as u64 * 8;
            Ok(NativeDsdTrack {
                bytes,
                dsd_rate,
                channels: 2,
                duration_secs: samples as f64 / f64::from(dsd_rate),
            })
        }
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
        NativePathKind::Unsupported => {
            bail!("原生 1-bit 只支持未压缩的 DSF、DFF 和立体声 SACD ISO")
        }
    }
}

enum ReadMsg {
    Data(Vec<u8>),
    Failed(String),
}

fn engine_log(msg: &str) {
    crate::engine::log_line(msg);
}

fn slot_from_u8(v: u8) -> Slot {
    if v == 1 {
        Slot::Multichannel
    } else {
        Slot::TwoChannel
    }
}

/// Serialized seek indexes are tens of KB to a few MB per ISO. Keep a bounded
/// total so browsing many SACDs does not grow the process without limit.
const INDEX_CACHE_MAX_BYTES: usize = 32 << 20;

struct IndexCache {
    map: HashMap<String, (u64, Vec<u8>)>,
    bytes: usize,
    tick: u64,
}

impl IndexCache {
    fn get(&mut self, key: &str) -> Option<Vec<u8>> {
        self.tick += 1;
        let tick = self.tick;
        let entry = self.map.get_mut(key)?;
        entry.0 = tick;
        Some(entry.1.clone())
    }

    fn put(&mut self, key: String, bytes: Vec<u8>) {
        self.tick += 1;
        if let Some(old) = self.map.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.1.len());
        }
        self.bytes += bytes.len();
        self.map.insert(key, (self.tick, bytes));
        while self.bytes > INDEX_CACHE_MAX_BYTES && self.map.len() > 1 {
            let victim = self
                .map
                .iter()
                .min_by_key(|(_, v)| v.0)
                .map(|(k, _)| k.clone());
            match victim {
                Some(k) => {
                    if let Some(v) = self.map.remove(&k) {
                        self.bytes = self.bytes.saturating_sub(v.1.len());
                    }
                }
                None => break,
            }
        }
    }
}

fn index_cache() -> &'static Mutex<IndexCache> {
    static CACHE: OnceLock<Mutex<IndexCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(IndexCache {
            map: HashMap::new(),
            bytes: 0,
            tick: 0,
        })
    })
}

/// Length and mtime are part of the key: reusing an index after the ISO was
/// replaced would hand the decoder stale sector offsets.
fn index_key(iso: &Path, area_slot: u8) -> String {
    let meta = std::fs::metadata(iso).ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}|{area_slot}|{len}|{mtime}", iso.display())
}

/// Reuse checkpoints from an earlier read of this ISO. A fresh `Disc` otherwise
/// walks the area from the first sector, which on this disc takes long enough
/// for the PHA-3 to drop lock.
fn install_seek_index<R: Read + Seek>(iso: &Path, area_slot: u8, disc: &mut Disc<R>) {
    let slot = slot_from_u8(area_slot);
    let key = index_key(iso, area_slot);
    let cached = index_cache().lock().ok().and_then(|mut g| g.get(&key));
    if let Some(bytes) = cached {
        let n = bytes.len();
        let sectors = disc.toc().sectors;
        let built = disc.toc().area(slot).and_then(|area| {
            AreaIndex::from_bytes(
                area,
                sectors,
                &bytes,
                scarletbook::seek::DEFAULT_INLINE_BUDGET,
            )
            .ok()
        });
        if let Some(index) = built {
            if disc.set_seek_index(slot, index).is_ok() {
                engine_log(&format!("ASIO native seek index hit bytes={n}"));
                return;
            }
        }
        engine_log("ASIO native seek index reject");
    }
    if let Err(e) = disc.enable_seek_index(slot, IndexOptions::new()) {
        engine_log(&format!("ASIO native seek index off: {e}"));
    }
}

fn publish_seek_index<R: Read + Seek>(iso: &Path, area_slot: u8, disc: &Disc<R>) {
    let Some(index) = disc.seek_index(slot_from_u8(area_slot)) else {
        return;
    };
    let bytes = index.to_bytes();
    if bytes.is_empty() {
        return;
    }
    let n = bytes.len();
    if let Ok(mut guard) = index_cache().lock() {
        guard.put(index_key(iso, area_slot), bytes);
    }
    engine_log(&format!("ASIO native seek index saved bytes={n}"));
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
    start_frame: Option<u32>,
    tx: &std::sync::mpsc::SyncSender<ReadMsg>,
    stop: &AtomicBool,
) -> Result<()> {
    let file = File::open(iso).with_context(|| format!("open {}", iso.display()))?;
    let mut disc = Disc::open(BufReader::with_capacity(1 << 20, file))
        .map_err(|e| anyhow!("SACD open: {e}"))?;
    install_seek_index(iso, area_slot, &mut disc);
    let slot = slot_from_u8(area_slot);
    let (track_first, track_end) = disc
        .track_range_with_pause(slot, u32::from(track_no))
        .map_err(|e| anyhow!("SACD track range: {e}"))?;
    let first = start_frame
        .unwrap_or(track_first)
        .clamp(track_first, track_end.saturating_sub(1));
    let expect = usize::from(channels) * FRAME_BYTES_PER_CHANNEL;
    let read_result = (|| -> Result<()> {
        let mut batch = Vec::new();
        batch.reserve(256 * 1024);
        let mut frames = disc
            .range_audio(slot, first, track_end)
            .map_err(|e| anyhow!("SACD range_audio: {e}"))?;
        while let Some(fr) = frames.next() {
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
    })();
    // The cursor has been dropped, so its checkpoints are back on the disc.
    publish_seek_index(iso, area_slot, &disc);
    read_result
}

fn abandon_sacd_reader(
    stop: &AtomicBool,
    rx: Receiver<ReadMsg>,
    join: thread::JoinHandle<()>,
) {
    stop.store(true, Ordering::SeqCst);
    drop(rx);
    join_within(join, JOIN_WAIT_READER, "sacd-read");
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

/// Per-channel reserve handed to the shim: the block submitted before
/// ASIOStart plus the reader's read-ahead, so an append never reallocates
/// inside the driver callback.
fn asio_reserve_bytes(dsd_rate: u32, upfront_per_channel: usize) -> usize {
    let head = (f64::from(dsd_rate) / 8.0 * (READ_AHEAD_SECS + 4.0)) as usize;
    (head + upfront_per_channel + (1 << 20)).max(8 << 20)
}

fn open_asio(
    driver_hint: Option<&str>,
    dsd_rate: u32,
    channels: i32,
    reserve_per_channel: usize,
) -> Result<*mut std::ffi::c_void> {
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
            dsd_rate,
            channels,
            reserve_per_channel,
            &mut handle,
        )
    };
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

/// Interleaved stereo bytes of DSD silence for a handoff. One byte is 8 samples.
fn mute_prefix_bytes(dsd_rate: u32) -> usize {
    let mut n = (f64::from(dsd_rate) / 8.0 * HANDOFF_MUTE_SECS * 2.0) as usize;
    if n % 2 == 1 {
        n += 1;
    }
    n.max(2)
}

fn with_mute_prefix(audio: &[u8], dsd_rate: u32) -> Vec<u8> {
    let n = mute_prefix_bytes(dsd_rate);
    let mut out = Vec::with_capacity(n + audio.len());
    out.resize(n, DSD_SILENCE_MSB);
    out.extend_from_slice(audio);
    if out.len() % 2 == 1 {
        out.push(DSD_SILENCE_MSB);
    }
    out
}

fn preroll_byte_count(dsd_rate: u32) -> usize {
    preroll_byte_count_secs(dsd_rate, SACD_PREROLL_SECS)
}

fn preroll_byte_count_secs(dsd_rate: u32, secs: f64) -> usize {
    (f64::from(dsd_rate) / 8.0 * secs * 2.0) as usize
}

fn leading_silence(dsd_rate: u32, secs: f64) -> Vec<u8> {
    let mut n = (f64::from(dsd_rate) / 8.0 * secs * 2.0) as usize;
    if n % 2 == 1 {
        n += 1;
    }
    vec![DSD_SILENCE_MSB; n.max(2)]
}

enum Feed {
    Data { epoch: u64, bytes: Vec<u8> },
    Cut { bytes: Vec<u8> },
    Shutdown,
}

/// ASIO handle shared by the feed worker and the engine thread.
/// `Drop` closes it once; the address is cleared first so a drain check
/// cannot use it after close.
struct AsioOut {
    handle: Mutex<usize>,
}

impl AsioOut {
    fn call(&self, f: impl FnOnce(*mut std::ffi::c_void) -> i32) -> i32 {
        let Ok(guard) = self.handle.lock() else {
            return -1;
        };
        if *guard == 0 {
            return -1;
        }
        f(*guard as *mut std::ffi::c_void)
    }

    fn drained(&self) -> bool {
        self.call(|h| unsafe { hifi_asio_dsd_drained(h) }) == 1
    }

    fn reset_pending(&self) -> bool {
        self.call(|h| unsafe { hifi_asio_dsd_reset_pending(h) }) == 1
    }

    /// Output DSD silence without advancing the read cursor.
    fn set_paused(&self, paused: bool) -> bool {
        self.call(|h| unsafe { hifi_asio_dsd_set_paused(h, i32::from(paused)) }) == 0
    }

    /// Rebuild buffers and restart after the driver asked for a reset.
    fn recover(&self) -> Result<()> {
        let rc = self.call(|h| unsafe { hifi_asio_dsd_recover(h) });
        if rc != 0 {
            bail!("{}", last_error());
        }
        Ok(())
    }

    /// Seconds of audio still waiting in the channel buffers.
    fn ahead_secs(&self, dsd_rate: u32) -> f64 {
        if dsd_rate == 0 {
            return 0.0;
        }
        let Ok(guard) = self.handle.lock() else {
            return 0.0;
        };
        if *guard == 0 {
            return 0.0;
        }
        let ahead = unsafe { hifi_asio_dsd_ahead(*guard as *mut std::ffi::c_void) };
        ahead as f64 / (f64::from(dsd_rate) / 8.0)
    }
}

impl Drop for AsioOut {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.handle.lock() {
            let addr = std::mem::replace(&mut *guard, 0);
            if addr != 0 {
                unsafe { hifi_asio_dsd_close(addr as *mut std::ffi::c_void) };
            }
        }
    }
}

fn spawn_feed_worker(
    out: Arc<AsioOut>,
    inflight: Arc<AtomicUsize>,
    rx: Receiver<Feed>,
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
) -> Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("asio-native-dsd".into())
        .spawn(move || {
            // Exit only on shutdown or a driver error. End of track leaves the
            // stream open (bufferSwitch then writes DSD silence) so the next
            // track can splice without ASIOStop. The handle is closed when the
            // session drops `out`.
            loop {
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(Feed::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                    Ok(Feed::Cut { bytes }) => {
                        if bytes.len() < 2 {
                            continue;
                        }
                        let rc = out.call(|handle| unsafe {
                            hifi_asio_dsd_cut_and_append(handle, bytes.as_ptr(), bytes.len())
                        });
                        if rc != 0 {
                            engine_log(&format!("ASIO native cut failed: {}", last_error()));
                            alive.store(false, Ordering::SeqCst);
                            break;
                        }
                        engine_log(&format!("ASIO native cut ok bytes={}", bytes.len()));
                    }
                    Ok(Feed::Data { epoch: gen, bytes }) => {
                        let fresh = gen == epoch.load(Ordering::SeqCst) && bytes.len() >= 2;
                        if fresh {
                            let rc = out.call(|handle| unsafe {
                                hifi_asio_dsd_submit(handle, bytes.as_ptr(), bytes.len())
                            });
                            if rc != 0 {
                                inflight.fetch_sub(1, Ordering::SeqCst);
                                engine_log(&format!(
                                    "ASIO native submit failed: {}",
                                    last_error()
                                ));
                                alive.store(false, Ordering::SeqCst);
                                break;
                            }
                        }
                        inflight.fetch_sub(1, Ordering::SeqCst);
                    }
                    Err(RecvTimeoutError::Timeout) => continue,
                }
            }
            alive.store(false, Ordering::SeqCst);
            stop.store(true, Ordering::SeqCst);
        })
        .context("spawn asio-native-dsd")
}

fn spawn_sacd_reader(
    iso: PathBuf,
    area_slot: u8,
    track_no: u8,
    channels: u8,
    start_frame: Option<u32>,
    tx: SyncSender<ReadMsg>,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("asio-sacd-read".into())
        .spawn(move || {
            // Stay under the ASIO callback. A normal-priority DST decode of a
            // long track runs for tens of seconds and the PHA-3 hashes.
            #[cfg(windows)]
            unsafe {
                use windows::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                };
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let result = read_sacd_interleaved(
                &iso,
                area_slot,
                track_no,
                channels,
                start_frame,
                &tx,
                &stop,
            );
            done.store(true, Ordering::SeqCst);
            if let Err(e) = result {
                let _ = tx.send(ReadMsg::Failed(format!("{e:#}")));
            }
        })
        .context("spawn asio-sacd-read")
}

struct DsfInfo {
    channels: u8,
    rate: u32,
    block_size: usize,
    total_per_channel: usize,
    lsb_first: bool,
    data_start: u64,
}

/// Parse just enough of a DSF header to stream it from an arbitrary offset.
/// DSF stores per-channel blocks of `block_size` bytes, alternating L/R.
fn read_dsf_info(path: &Path) -> Result<DsfInfo> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut header = [0u8; 92];
    file.read_exact(&mut header).context("DSF header")?;
    if &header[0..4] != b"DSD " || &header[28..32] != b"fmt " {
        bail!("not a DSF file");
    }
    let channels = u32::from_le_bytes(header[52..56].try_into().unwrap());
    let rate = u32::from_le_bytes(header[56..60].try_into().unwrap());
    let bits = u32::from_le_bytes(header[60..64].try_into().unwrap());
    let sample_count = u64::from_le_bytes(header[64..72].try_into().unwrap());
    let block_size = u32::from_le_bytes(header[72..76].try_into().unwrap()) as usize;
    if channels == 0 || channels > 2 || rate == 0 || block_size == 0 {
        bail!("unsupported DSF layout");
    }
    Ok(DsfInfo {
        channels: channels as u8,
        rate,
        block_size,
        total_per_channel: sample_count.div_ceil(8) as usize,
        lsb_first: bits == 1,
        data_start: 92,
    })
}

fn reverse_bits(mut b: u8) -> u8 {
    b = (b & 0xF0) >> 4 | (b & 0x0F) << 4;
    b = (b & 0xCC) >> 2 | (b & 0x33) << 2;
    b = (b & 0xAA) >> 1 | (b & 0x55) << 1;
    b
}

struct DffInfo {
    channels: u8,
    rate: u32,
    data_start: u64,
    per_channel: usize,
}

/// Scan a DSDIFF file's chunk headers without loading the audio. DFF stores
/// channels as two planar runs, so a seek needs the data offset, the total
/// length and the per-channel length.
fn read_dff_info(path: &Path) -> Result<DffInfo> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut head = [0u8; 16];
    file.read_exact(&mut head).context("DSDIFF header")?;
    if &head[0..4] != b"FRM8" || &head[12..16] != b"DSD " {
        bail!("not a DSDIFF file");
    }
    let form_size = u64::from_be_bytes(head[4..12].try_into().unwrap());
    let form_end = 12u64.saturating_add(form_size);
    let mut pos: u64 = 16;
    let mut rate: Option<u32> = None;
    let mut channels: Option<u8> = None;
    let mut data_start: Option<u64> = None;
    let mut data_len: u64 = 0;
    while pos + 12 <= form_end {
        file.seek(SeekFrom::Start(pos))?;
        let mut chunk = [0u8; 12];
        if file.read_exact(&mut chunk).is_err() {
            break;
        }
        let id = &chunk[0..4];
        let size = u64::from_be_bytes(chunk[4..12].try_into().unwrap());
        if id == b"DSD " {
            data_start = Some(pos + 12);
            data_len = size;
            break;
        }
        if id == b"PROP" {
            let n = size.min(1 << 20) as usize;
            let mut buf = vec![0u8; n];
            file.seek(SeekFrom::Start(pos + 12))?;
            file.read_exact(&mut buf).context("DSDIFF PROP")?;
            if buf.len() >= 4 && &buf[0..4] == b"SND " {
                let mut ip = 4usize;
                while ip + 12 <= buf.len() {
                    let iid = &buf[ip..ip + 4];
                    let isz =
                        u64::from_be_bytes(buf[ip + 4..ip + 12].try_into().unwrap()) as usize;
                    let body_start = ip + 12;
                    let body_end = body_start.saturating_add(isz).min(buf.len());
                    if body_end <= body_start {
                        break;
                    }
                    let body = &buf[body_start..body_end];
                    if iid == b"FS  " && body.len() >= 4 {
                        rate = Some(u32::from_be_bytes(body[0..4].try_into().unwrap()));
                    } else if iid == b"CHNL" && body.len() >= 2 {
                        channels = Some(u16::from_be_bytes(body[0..2].try_into().unwrap()) as u8);
                    }
                    ip = body_end + (isz & 1);
                }
            }
        }
        pos = pos.saturating_add(12).saturating_add(size).saturating_add(size & 1);
    }
    let rate = rate.ok_or_else(|| anyhow!("DFF missing sample rate"))?;
    let channels = channels.unwrap_or(2);
    let data_start = data_start.ok_or_else(|| anyhow!("DFF has no DSD audio"))?;
    if channels == 0 || channels > 2 || data_len == 0 {
        bail!("unsupported DFF layout");
    }
    Ok(DffInfo {
        channels,
        rate,
        data_start,
        per_channel: (data_len / u64::from(channels)) as usize,
    })
}

/// Stream an uncompressed DFF from `start_secs`.
///
/// The DSD chunk is stored **sample-interleaved** (L,R,L,R…), not as two planar
/// halves — `dsd_out::parse_dff_stereo` reads it the same way. Reading it as
/// planar produced time-scrambled audio (the "slow / detuned" drag symptom), so
/// this walks one file handle and passes the interleaved bytes straight through.
fn read_dff_from(
    path: &Path,
    start_secs: f64,
    tx: &std::sync::mpsc::SyncSender<ReadMsg>,
    stop: &AtomicBool,
) -> Result<()> {
    let info = read_dff_info(path)?;
    let channels = usize::from(info.channels);
    let offset = (f64::from(info.rate) / 8.0 * start_secs) as usize;
    if offset >= info.per_channel {
        return Ok(());
    }
    let mut frames_left = info.per_channel - offset;
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(
        info.data_start + (offset * channels) as u64,
    ))?;

    let mut batch = Vec::new();
    batch.reserve(256 * 1024);
    while frames_left > 0 {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let n = (64 * 1024).min(frames_left);
        let mut buf = vec![0u8; n * channels];
        file.read_exact(&mut buf).context("DFF audio")?;
        if channels == 1 {
            for &b in &buf {
                batch.push(b);
                batch.push(b);
            }
        } else {
            batch.extend_from_slice(&buf);
        }
        frames_left -= n;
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

fn spawn_dff_reader(
    path: PathBuf,
    start_secs: f64,
    tx: SyncSender<ReadMsg>,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("asio-dff-read".into())
        .spawn(move || {
            #[cfg(windows)]
            unsafe {
                use windows::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                };
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let result = read_dff_from(&path, start_secs, &tx, &stop);
            done.store(true, Ordering::SeqCst);
            if let Err(e) = result {
                let _ = tx.send(ReadMsg::Failed(format!("{e:#}")));
            }
        })
        .context("spawn asio-dff-read")
}

/// Stream a DSF from `start_secs` to the end, interleaving L/R. Used by seek so
/// a jump reads one block pair onwards instead of the whole track.
fn read_dsf_from(
    path: &Path,
    start_secs: f64,
    tx: &std::sync::mpsc::SyncSender<ReadMsg>,
    stop: &AtomicBool,
) -> Result<()> {
    let info = read_dsf_info(path)?;
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let channels = info.channels as usize;
    let per_channel_offset = (f64::from(info.rate) / 8.0 * start_secs) as usize;
    let first_block = per_channel_offset / info.block_size;
    let skip_within = per_channel_offset % info.block_size;
    let start = info.data_start + (first_block * channels * info.block_size) as u64;
    file.seek(SeekFrom::Start(start))?;

    let mut remaining = info
        .total_per_channel
        .saturating_sub(first_block * info.block_size);
    let mut skip = skip_within;
    let mut batch = Vec::new();
    batch.reserve(256 * 1024);
    while remaining > 0 {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let n = info.block_size.min(remaining);
        let mut left = vec![0u8; n];
        file.read_exact(&mut left).context("DSF block")?;
        let right = if channels == 2 {
            let mut v = vec![0u8; n];
            file.read_exact(&mut v).context("DSF block")?;
            v
        } else {
            left.clone()
        };
        let skip_n = skip.min(n);
        skip = 0;
        for i in skip_n..n {
            let l = if info.lsb_first { reverse_bits(left[i]) } else { left[i] };
            let r = if info.lsb_first { reverse_bits(right[i]) } else { right[i] };
            batch.push(l);
            batch.push(r);
        }
        remaining -= n;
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

fn spawn_dsf_reader(
    path: PathBuf,
    start_secs: f64,
    tx: SyncSender<ReadMsg>,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("asio-dsf-read".into())
        .spawn(move || {
            #[cfg(windows)]
            unsafe {
                use windows::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                };
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let result = read_dsf_from(&path, start_secs, &tx, &stop);
            done.store(true, Ordering::SeqCst);
            if let Err(e) = result {
                let _ = tx.send(ReadMsg::Failed(format!("{e:#}")));
            }
        })
        .context("spawn asio-dsf-read")
}

/// Forwards SACD chunks into the live ASIO queue. After `stop`, leftover
/// chunks are discarded so the reader can finish sending and be joined.
/// Peak density deviation of interleaved L,R DSD bytes over one chunk.
const DEMOD_A: f32 = 0.05;

/// One byte of DSD through a one-pole low-pass over ±1 bits.
///
/// Averaging a whole chunk is useless — noise-shaped DSD sits at 50 % ones
/// whatever the music does. The bit-density *modulation* is the signal, so this
/// keeps a running state instead of a chunk mean.
#[inline]
fn demod_byte(y: &mut f32, byte: u8) -> f32 {
    let ones = byte.count_ones() as f32;
    let avg = (ones * 2.0 - 8.0) * 0.125;
    *y += DEMOD_A * (avg - *y);
    y.abs()
}

fn demod_peak(bytes: &[u8], y: &mut f32) -> f32 {
    let mut peak = 0.0f32;
    for &b in bytes {
        let a = demod_byte(y, b);
        if a > peak {
            peak = a;
        }
    }
    (peak * 2.2).min(1.0)
}

fn spawn_forwarder(
    rx: Receiver<ReadMsg>,
    feed: SyncSender<Feed>,
    stop: Arc<AtomicBool>,
    epoch: u64,
    inflight: Arc<AtomicUsize>,
    out: Arc<AsioOut>,
    dsd_rate: u32,
) -> Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("asio-sacd-fwd".into())
        .spawn(move || {
            let mut paced = false;
            loop {
                while !stop.load(Ordering::SeqCst) && out.ahead_secs(dsd_rate) >= READ_AHEAD_SECS
                {
                    if !paced {
                        engine_log(&format!("ASIO native pace {READ_AHEAD_SECS:.0}s"));
                        paced = true;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(ReadMsg::Data(chunk)) => {
                        if stop.load(Ordering::SeqCst) {
                            continue;
                        }
                        inflight.fetch_add(1, Ordering::SeqCst);
                        if feed
                            .send(Feed::Data {
                                epoch,
                                bytes: chunk,
                            })
                            .is_err()
                        {
                            inflight.fetch_sub(1, Ordering::SeqCst);
                            break;
                        }
                    }
                    Ok(ReadMsg::Failed(e)) => {
                        engine_log(&format!("ASIO native SACD read failed: {e}"));
                        break;
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if stop.load(Ordering::SeqCst) {
                            // Keep polling until the reader drops the sender.
                            continue;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .context("spawn asio-sacd-fwd")
}

/// Live native playback. The ASIO stream stays open across same-rate tracks.
pub struct NativeDsdSession {
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    feed_tx: SyncSender<Feed>,
    out: Arc<AsioOut>,
    /// Chunks handed to the feed worker and not yet submitted.
    inflight: Arc<AtomicUsize>,
    join: Option<thread::JoinHandle<()>>,
    reader_stop: Option<Arc<AtomicBool>>,
    reader_join: Option<thread::JoinHandle<()>>,
    forward_join: Option<thread::JoinHandle<()>>,
    started: Instant,
    /// Set while paused so the displayed position freezes too.
    paused_since: Option<Instant>,
    /// Mirrors `paused_since` for the snapshot: the UI and engine both need to
    /// know that a live ASIO session is intentionally silent.
    paused: bool,
    /// Seconds into the track that `started` does not cover (non-zero after a seek).
    position_base: f64,
    pub duration_secs: f64,
    pub dsd_rate: u32,
    /// Where the playing track came from, so a seek can restart it at an offset.
    source: Option<SeekSource>,
    /// Next SACD track, already scanning, so a handoff does not underrun.
    primed: Option<PrimedSacd>,
    /// Waiting until this track is fully buffered before the next ISO scan.
    pending_prime: Option<PathBuf>,
    /// Set when the playing SACD reader has finished the track.
    reader_done: Arc<AtomicBool>,
}

#[derive(Clone)]
enum SeekSource {
    Sacd {
        iso: PathBuf,
        area: u8,
        track: u8,
    },
    /// DSF/DFF: the whole track is read again and sliced at the byte offset.
    File(PathBuf),
}

/// Shorter than the track-start lead-in: a seek should be audible quickly, but
/// the DAC still needs a clean stretch of 0x69 to re-lock after the splice.
const SEEK_LEAD_SECS: f64 = 0.25;
/// Preroll before a seek splice. The full 2 s SACD preroll makes a seek feel
/// sluggish; 0.6 s is still far more than one ASIO buffer.
const SEEK_PREROLL_SECS: f64 = 0.6;

struct PrimedSacd {
    path: PathBuf,
    rx: Receiver<ReadMsg>,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    join: thread::JoinHandle<()>,
}

fn session_from_running(
    handle: *mut std::ffi::c_void,
    dsd_rate: u32,
    duration_secs: f64,
) -> Result<NativeDsdSession> {
    let (feed_tx, feed_rx) = sync_channel::<Feed>(8);
    let stop = Arc::new(AtomicBool::new(false));
    let alive = Arc::new(AtomicBool::new(true));
    let epoch = Arc::new(AtomicU64::new(1));
    let out = Arc::new(AsioOut {
        handle: Mutex::new(handle as usize),
    });
    let inflight = Arc::new(AtomicUsize::new(0));
    let join = match spawn_feed_worker(
        out.clone(),
        inflight.clone(),
        feed_rx,
        stop.clone(),
        alive.clone(),
        epoch.clone(),
    ) {
        Ok(join) => join,
        Err(e) => {
            drop(out);
            return Err(e);
        }
    };
    Ok(NativeDsdSession {
        stop,
        alive,
        epoch,
        feed_tx,
        out,
        inflight,
        join: Some(join),
        reader_stop: None,
        reader_join: None,
        forward_join: None,
        started: Instant::now(),
        paused_since: None,
        paused: false,
        position_base: 0.0,
        duration_secs,
        dsd_rate,
        source: None,
        primed: None,
        pending_prime: None,
        reader_done: Arc::new(AtomicBool::new(false)),
    })
}

impl NativeDsdSession {
    /// False after the worker has closed the driver.
    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Elapsed time since ASIOStart, or since the last same-rate splice.
    pub fn position_secs(&self) -> f64 {
        let now = self.paused_since.unwrap_or_else(Instant::now);
        (self.position_base + now.duration_since(self.started).as_secs_f64()).max(0.0)
    }

    /// Reset the playback clock after a seek/handoff, keeping a pause anchor.
    fn restart_clock(&mut self) {
        self.started = Instant::now();
        if self.paused_since.is_some() {
            self.paused_since = Some(self.started);
        }
    }

    /// Freeze playback by outputting silence; the buffer and position stay put.
    pub fn pause(&mut self) {
        if self.paused_since.is_none() {
            self.paused_since = Some(Instant::now());
        }
        self.paused = true;
        self.out.set_paused(true);
    }

    pub fn resume(&mut self) {
        if let Some(since) = self.paused_since.take() {
            self.started += since.elapsed();
        }
        self.paused = false;
        self.out.set_paused(false);
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Stereo envelope computed from the DSD stream (0.0–1.0 per channel).
    /// Envelope at the playback cursor, computed by the audio callback itself.
    pub fn meter_levels(&self) -> (f32, f32) {
        let mut l = 0.0f32;
        let mut r = 0.0f32;
        let _ = self
            .out
            .call(|h| unsafe { hifi_asio_dsd_meter(h, &mut l, &mut r) });
        (l, r)
    }

    /// The track's bytes have all been submitted and the DAC has read them.
    /// Wall-clock duration runs ahead whenever the disc scan stalls, and
    /// cutting on that clock drops the ending.
    pub fn playback_done(&self) -> bool {
        if !self.reader_done.load(Ordering::SeqCst) {
            return false;
        }
        if self
            .forward_join
            .as_ref()
            .is_some_and(|join| !join.is_finished())
        {
            return false;
        }
        if self.inflight.load(Ordering::SeqCst) != 0 {
            return false;
        }
        self.out.drained()
    }

    fn stop_reader(&mut self) {
        if let Some(flag) = self.reader_stop.take() {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some(j) = self.reader_join.take() {
            join_within(j, JOIN_WAIT_READER, "sacd-read");
        }
        if let Some(j) = self.forward_join.take() {
            join_within(j, JOIN_WAIT_READER, "sacd-forward");
        }
    }

    /// Drop queued audio and continue on the same open ASIO stream.
    fn splice(&mut self, bytes: Vec<u8>) -> Result<u64> {
        if !self.alive() {
            bail!("ASIO session closed");
        }
        self.stop_reader();
        let epoch = self.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        self.feed_tx
            .send(Feed::Cut { bytes })
            .map_err(|_| anyhow!("ASIO session closed"))?;
        Ok(epoch)
    }

    /// Jump to `secs` inside the current track. SACD restarts its reader at the
    /// matching frame and splices into the open stream; DSF/DFF re-read the file
    /// and slice at the byte offset. The ASIO stream stays open throughout.
    /// Returns the new duration.
    pub fn seek(&mut self, secs: f64) -> Result<f64> {
        if !self.alive() {
            bail!("ASIO session closed");
        }
        let secs = secs.max(0.0);
        let Some(source) = self.source.clone() else {
            bail!("ASIO 会话缺少源信息，无法跳转");
        };
        match source {
            SeekSource::Sacd { iso, area, track } => self.seek_sacd(secs, iso, area, track),
            SeekSource::File(path) => self.seek_file(secs, &path),
        }
    }

    fn seek_sacd(&mut self, secs: f64, iso: PathBuf, area: u8, track: u8) -> Result<f64> {
        let (first, end) = sacd_track_frames(&iso, area, track)?;
        let want = first.saturating_add((secs * 75.0) as u32);
        if want >= end {
            bail!("跳转位置超过曲目结尾");
        }
        let rate = self.dsd_rate;
        let (tx, rx) = sync_channel::<ReadMsg>(8);
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let join = spawn_sacd_reader(
            iso,
            area,
            track,
            2,
            Some(want),
            tx,
            stop.clone(),
            done.clone(),
        )?;
        let pre = match take_preroll(&rx, preroll_byte_count_secs(rate, SEEK_PREROLL_SECS)) {
            Ok(pre) => pre,
            Err(e) => {
                abandon_sacd_reader(&stop, rx, join);
                return Err(e);
            }
        };
        let mut queued = leading_silence(rate, SEEK_LEAD_SECS);
        queued.extend_from_slice(&pre);
        if let Err(e) = self.splice(queued) {
            abandon_sacd_reader(&stop, rx, join);
            return Err(e);
        }
        let forward = spawn_forwarder(
            rx,
            self.feed_tx.clone(),
            stop.clone(),
            self.epoch.load(Ordering::SeqCst),
            self.inflight.clone(),
            self.out.clone(),
            rate,
        )?;
        self.reader_stop = Some(stop);
        self.reader_join = Some(join);
        self.forward_join = Some(forward);
        self.reader_done = done;
        self.restart_clock();
        self.position_base = secs;
        self.duration_secs = secs + f64::from(end - want) / 75.0;
        engine_log(&format!("ASIO native seek {secs:.1}s frame={want}"));
        Ok(self.duration_secs)
    }

    fn seek_file(&mut self, secs: f64, path: &Path) -> Result<f64> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("dsf") => return self.seek_dsf(secs, path),
            Some("dff") | Some("dsdiff") => return self.seek_dff(secs, path),
            _ => {}
        }
        // Unknown container: read the whole track and slice.
        let track = load_native_track(path)?;
        let rate = track.dsd_rate;
        let per_channel = (f64::from(rate) / 8.0 * secs) as usize;
        let off = (per_channel.saturating_mul(2)) & !1usize;
        if off >= track.bytes.len() {
            bail!("跳转位置超过曲目结尾");
        }
        let mut queued = leading_silence(rate, SEEK_LEAD_SECS);
        queued.extend_from_slice(&track.bytes[off..]);
        let remaining = (track.duration_secs - secs).max(0.0);
        self.splice(queued)?;
        self.restart_clock();
        self.position_base = secs;
        self.duration_secs = secs + remaining;
        engine_log(&format!("ASIO native seek {secs:.1}s bytes={off}"));
        Ok(self.duration_secs)
    }

    /// DFF seek: stream both planar runs from the byte offset instead of
    /// reading the whole file.
    fn seek_dff(&mut self, secs: f64, path: &Path) -> Result<f64> {
        let info = read_dff_info(path)?;
        let rate = info.rate;
        if rate != self.dsd_rate {
            bail!("DSD rate changed");
        }
        let total_secs = info.per_channel as f64 * 8.0 / f64::from(rate);
        let remaining = (total_secs - secs).max(0.0);
        let (tx, rx) = sync_channel::<ReadMsg>(8);
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let join = spawn_dff_reader(path.to_path_buf(), secs, tx, stop.clone(), done.clone())?;
        let pre = match take_preroll(&rx, preroll_byte_count_secs(rate, SEEK_PREROLL_SECS)) {
            Ok(pre) => pre,
            Err(e) => {
                abandon_sacd_reader(&stop, rx, join);
                return Err(e);
            }
        };
        let mut queued = leading_silence(rate, SEEK_LEAD_SECS);
        queued.extend_from_slice(&pre);
        if let Err(e) = self.splice(queued) {
            abandon_sacd_reader(&stop, rx, join);
            return Err(e);
        }
        let forward = spawn_forwarder(
            rx,
            self.feed_tx.clone(),
            stop.clone(),
            self.epoch.load(Ordering::SeqCst),
            self.inflight.clone(),
            self.out.clone(),
            rate,
        )?;
        self.reader_stop = Some(stop);
        self.reader_join = Some(join);
        self.forward_join = Some(forward);
        self.reader_done = done;
        self.restart_clock();
        self.position_base = secs;
        self.duration_secs = secs + remaining;
        engine_log(&format!("ASIO native seek {secs:.1}s dff-stream"));
        Ok(self.duration_secs)
    }

    /// DSF seek: stream from the block that contains `secs` instead of reading
    /// the whole track again. A 5-minute DSD64 track is ~200 MB, so the old
    /// path made each jump cost a full file read.
    fn seek_dsf(&mut self, secs: f64, path: &Path) -> Result<f64> {
        let info = read_dsf_info(path)?;
        let rate = info.rate;
        if rate != self.dsd_rate {
            bail!("DSD rate changed");
        }
        let total_secs = info.total_per_channel as f64 * 8.0 / f64::from(rate);
        let remaining = (total_secs - secs).max(0.0);
        let (tx, rx) = sync_channel::<ReadMsg>(8);
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let join = spawn_dsf_reader(
            path.to_path_buf(),
            secs,
            tx,
            stop.clone(),
            done.clone(),
        )?;
        let pre = match take_preroll(&rx, preroll_byte_count_secs(rate, SEEK_PREROLL_SECS)) {
            Ok(pre) => pre,
            Err(e) => {
                abandon_sacd_reader(&stop, rx, join);
                return Err(e);
            }
        };
        let mut queued = leading_silence(rate, SEEK_LEAD_SECS);
        queued.extend_from_slice(&pre);
        if let Err(e) = self.splice(queued) {
            abandon_sacd_reader(&stop, rx, join);
            return Err(e);
        }
        let forward = spawn_forwarder(
            rx,
            self.feed_tx.clone(),
            stop.clone(),
            self.epoch.load(Ordering::SeqCst),
            self.inflight.clone(),
            self.out.clone(),
            rate,
        )?;
        self.reader_stop = Some(stop);
        self.reader_join = Some(join);
        self.forward_join = Some(forward);
        self.reader_done = done;
        self.restart_clock();
        self.position_base = secs;
        self.duration_secs = secs + remaining;
        engine_log(&format!("ASIO native seek {secs:.1}s dsf-stream"));
        Ok(self.duration_secs)
    }

    fn handoff_name(path: &Path) -> String {
        path.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    }

    /// Splice `path` into the open stream when it is native DSD at the same rate.
    /// Hand off to a DSF/DFF by streaming it, not by loading the whole track.
    /// Splicing a 172 MB track in one Cut held the buffer lock long enough for
    /// the callback to wait tens of milliseconds; now the Cut carries only the
    /// mute prefix plus one preroll and the reader feeds 256 KB chunks after.
    fn handoff_file_streaming(&mut self, path: &Path, dsf: bool) -> Result<()> {
        let rate = self.dsd_rate;
        let total_secs = if dsf {
            let info = read_dsf_info(path)?;
            info.total_per_channel as f64 * 8.0 / f64::from(info.rate)
        } else {
            let info = read_dff_info(path)?;
            info.per_channel as f64 * 8.0 / f64::from(info.rate)
        };
        let (tx, rx) = sync_channel::<ReadMsg>(8);
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let join = if dsf {
            spawn_dsf_reader(path.to_path_buf(), 0.0, tx, stop.clone(), done.clone())?
        } else {
            spawn_dff_reader(path.to_path_buf(), 0.0, tx, stop.clone(), done.clone())?
        };
        let pre = match take_preroll(&rx, preroll_byte_count_secs(rate, SEEK_PREROLL_SECS)) {
            Ok(pre) => pre,
            Err(e) => {
                abandon_sacd_reader(&stop, rx, join);
                return Err(e);
            }
        };
        let mut queued = leading_silence(rate, HANDOFF_MUTE_SECS);
        queued.extend_from_slice(&pre);
        let queued_len = queued.len();
        if let Err(e) = self.splice(queued) {
            abandon_sacd_reader(&stop, rx, join);
            return Err(e);
        }
        let forward = spawn_forwarder(
            rx,
            self.feed_tx.clone(),
            stop.clone(),
            self.epoch.load(Ordering::SeqCst),
            self.inflight.clone(),
            self.out.clone(),
            rate,
        )?;
        self.reader_stop = Some(stop);
        self.reader_join = Some(join);
        self.forward_join = Some(forward);
        self.reader_done = done;
        self.restart_clock();
        self.position_base = -HANDOFF_MUTE_SECS;
        self.duration_secs = total_secs;
        // A handoff replaces the playing file: seeks must now target the new
        // one, otherwise dragging keeps reopening the previous track.
        self.source = Some(SeekSource::File(path.to_path_buf()));
        engine_log(&format!("ASIO native handoff stream cut bytes={queued_len}"));
        Ok(())
    }

    pub fn handoff(&mut self, path: &Path) -> Result<()> {
        if !self.alive() {
            bail!("ASIO session closed");
        }
        let rate = match native_path_kind(path) {
            NativePathKind::Unsupported => bail!("not a native DSD track"),
            NativePathKind::Sacd => 2_822_400,
            NativePathKind::Dsf => peek_dsf_rate(path)?,
            NativePathKind::Dff => super::dsd_out::peek_dff_rate(path)?,
        };
        if rate != self.dsd_rate {
            bail!("DSD rate change {} -> {rate}", self.dsd_rate);
        }
        // One splice at the live cursor. Rewinding to 0 tears DSD and the
        // PHA-3 leaves lock. A long append after the cursor plays as silence.
        let at_tail = self.position_secs() + 0.05 >= self.duration_secs.max(0.0);
        let mut primed_hit = false;
        match native_path_kind(path) {
            NativePathKind::Dsf => {
                self.handoff_file_streaming(path, true)?;
            }
            NativePathKind::Dff => {
                self.handoff_file_streaming(path, false)?;
            }
            NativePathKind::Sacd => {
                primed_hit = self.handoff_sacd(path)?;
            }
            NativePathKind::Unsupported => bail!("not a native DSD track"),
        }
        engine_log(&format!(
            "ASIO native handoff {} {} {} sr={} dur={:.2}",
            if at_tail { "tail" } else { "skip" },
            if primed_hit { "primed" } else { "cold" },
            Self::handoff_name(path),
            self.dsd_rate,
            self.duration_secs
        ));
        Ok(())
    }

    /// Ignore background pre-reads. A second `Disc::track_audio` walks the
    /// area from the start while this track is playing. On a local ISO that
    /// walk is long, the ASIO callback misses, and the PHA-3 hashes for the
    /// whole scan — a primed handoff then stays unlocked. The next track is
    /// opened only at the handoff, on the one reader.
    pub fn request_prime(&mut self, _path: &Path) {
        self.drop_prime();
    }

    pub fn poll_prime(&mut self) {
        if self.primed.is_some() || self.pending_prime.is_some() {
            self.drop_prime();
        }
    }

    /// The driver may ask the host to rebuild buffers (sample-rate change,
    /// re-plug, internal reset). Ignoring it leaves the stream running with no
    /// audible output until the app restarts.
    pub fn poll_reset(&mut self) {
        if !self.out.reset_pending() {
            return;
        }
        engine_log("ASIO native reset requested");
        match self.out.recover() {
            Ok(()) => engine_log("ASIO native reset ok"),
            Err(e) => {
                engine_log(&format!("ASIO native reset failed: {e:#}"));
                self.alive.store(false, Ordering::SeqCst);
            }
        }
    }

    /// Unused. A second disc scan during playback is what makes the PHA-3 hash
    /// for a minute or two. Kept so a later seek-index handoff has a place to
    /// start, but nothing in the player calls it.
    #[allow(dead_code)]
    pub fn prime_next(&mut self, path: &Path) -> Result<()> {
        if !self.alive() {
            bail!("ASIO session closed");
        }
        if native_path_kind(path) != NativePathKind::Sacd {
            return Ok(());
        }
        if let Some(primed) = self.primed.as_ref() {
            if primed.path == path {
                return Ok(());
            }
        }
        let (iso, area_slot, track_no, _duration, channels) = sacd_native_info(path)?;
        self.drop_prime();
        let (tx, rx) = sync_channel::<ReadMsg>(8);
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let join = spawn_sacd_reader(
            iso,
            area_slot,
            track_no,
            channels,
            None,
            tx,
            stop.clone(),
            done.clone(),
        )?;
        engine_log(&format!(
            "ASIO native prime begin {}",
            Self::handoff_name(path)
        ));
        self.primed = Some(PrimedSacd {
            path: path.to_path_buf(),
            rx,
            stop,
            done,
            join,
        });
        Ok(())
    }

    pub fn drop_prime(&mut self) {
        self.pending_prime = None;
        if let Some(primed) = self.primed.take() {
            abandon_primed(primed);
        }
    }

    fn take_primed(&mut self, path: &Path) -> Option<PrimedSacd> {
        if self.primed.as_ref().is_some_and(|p| p.path == path) {
            self.primed.take()
        } else {
            self.drop_prime();
            None
        }
    }

    /// `Ok(true)` when the bytes were already reading in the background.
    fn handoff_sacd(&mut self, path: &Path) -> Result<bool> {
        let (iso, area_slot, track_no, duration, channels) = sacd_native_info(path)?;
        let primed_hit = self.primed.as_ref().is_some_and(|p| p.path == path);
        let (rx, reader_stop, reader_join) = if let Some(primed) = self.take_primed(path) {
            self.reader_done = primed.done;
            (primed.rx, primed.stop, primed.join)
        } else {
            let (tx, rx) = sync_channel::<ReadMsg>(8);
            let reader_stop = Arc::new(AtomicBool::new(false));
            let done = Arc::new(AtomicBool::new(false));
            let reader_join = match spawn_sacd_reader(
                iso.clone(),
                area_slot,
                track_no,
                channels,
                None,
                tx,
                reader_stop.clone(),
                done.clone(),
            ) {
                Ok(join) => join,
                Err(e) => return Err(e),
            };
            self.reader_done = done;
            (rx, reader_stop, reader_join)
        };
        let pre = match take_preroll(&rx, preroll_byte_count(self.dsd_rate)) {
            Ok(pre) => pre,
            Err(e) => {
                abandon_sacd_reader(&reader_stop, rx, reader_join);
                return Err(e);
            }
        };
        let queued = with_mute_prefix(&pre, self.dsd_rate);
        // Stop the track that is playing before the splice, so its reader
        // cannot append old bytes after the new ones.
        self.stop_reader();
        let epoch = self.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        if self.feed_tx.send(Feed::Cut { bytes: queued }).is_err() {
            abandon_sacd_reader(&reader_stop, rx, reader_join);
            bail!("ASIO session closed");
        }
        let forward_join = match spawn_forwarder(
            rx,
            self.feed_tx.clone(),
            reader_stop.clone(),
            epoch,
            self.inflight.clone(),
            self.out.clone(),
            self.dsd_rate,
        )
        {
            Ok(join) => join,
            Err(e) => {
                reader_stop.store(true, Ordering::SeqCst);
                join_within(reader_join, JOIN_WAIT_READER, "sacd-read");
                return Err(e);
            }
        };
        self.reader_stop = Some(reader_stop);
        self.reader_join = Some(reader_join);
        self.forward_join = Some(forward_join);
        self.restart_clock();
        self.position_base = -HANDOFF_MUTE_SECS;
        self.duration_secs = duration;
        // Point later seeks at the track that is now playing.
        self.source = Some(SeekSource::Sacd {
            iso,
            area: area_slot,
            track: track_no,
        });
        Ok(primed_hit)
    }
}

fn abandon_primed(primed: PrimedSacd) {
    primed.stop.store(true, Ordering::SeqCst);
    drop(primed.rx);
    join_within(primed.join, JOIN_WAIT_READER, "sacd-prime");
}

fn sacd_track_frames(iso: &Path, area_slot: u8, track_no: u8) -> Result<(u32, u32)> {
    let file = File::open(iso).with_context(|| format!("open {}", iso.display()))?;
    let disc = Disc::open(BufReader::with_capacity(1 << 20, file))
        .map_err(|e| anyhow!("SACD open: {e}"))?;
    disc.track_range_with_pause(slot_from_u8(area_slot), u32::from(track_no))
        .map_err(|e| anyhow!("SACD track range: {e}"))
}

fn peek_dsf_rate(path: &Path) -> Result<u32> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut header = [0u8; 60];
    file.read_exact(&mut header).context("DSF header")?;
    if &header[0..4] != b"DSD " {
        bail!("not a DSF file");
    }
    let dsd_rate = u32::from_le_bytes(header[56..60].try_into().unwrap());
    if dsd_rate == 0 {
        bail!("bad DSD rate");
    }
    Ok(dsd_rate)
}

impl Drop for NativeDsdSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.drop_prime();
        self.stop_reader();
        let _ = self.feed_tx.send(Feed::Shutdown);
        if let Some(j) = self.join.take() {
            join_within(j, JOIN_WAIT_FEED, "asio-native-dsd");
        }
        let wait = unsafe { hifi_asio_dsd_max_lock_wait_us() };
        let hold = unsafe { hifi_asio_dsd_max_hold_us() };
        if wait > 0 || hold > 0 {
            engine_log(&format!(
                "ASIO native max callback lock wait {wait} us, max producer hold {hold} us"
            ));
        }
    }
}

/// SACD ISO: open Sony ASIO after ~2s of audio, and keep reading the rest.
/// The worker stays up after the track ends so the next track can splice.
fn free_endpoint_for_asio(endpoint: Option<&str>) {
    #[cfg(windows)]
    {
        match super::wasapi::release_shared_for_asio(endpoint) {
            Ok(dev) => engine_log(&format!("ASIO native endpoint free {dev}")),
            Err(e) => engine_log(&format!("ASIO native endpoint free skipped: {e:#}")),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = endpoint;
    }
}

fn try_start_sacd_stream(
    path: &Path,
    driver_hint: Option<&str>,
    endpoint: Option<&str>,
    release_endpoint: bool,
) -> Result<NativeDsdSession> {
    let (iso, area_slot, track_no, duration, channels) = sacd_native_info(path)?;
    let dsd_rate = 2_822_400u32;
    let preroll_bytes = preroll_byte_count(dsd_rate);
    let (tx, rx) = sync_channel::<ReadMsg>(8);
    let reader_stop = Arc::new(AtomicBool::new(false));
    let reader_done = Arc::new(AtomicBool::new(false));
    let reader_join = spawn_sacd_reader(
        iso.clone(),
        area_slot,
        track_no,
        channels,
        None,
        tx,
        reader_stop.clone(),
        reader_done.clone(),
    )?;

    let pre = match take_preroll(&rx, preroll_bytes) {
        Ok(pre) => pre,
        Err(e) => {
            abandon_sacd_reader(&reader_stop, rx, reader_join);
            return Err(e);
        }
    };
    engine_log(&format!("ASIO native preroll {} bytes", pre.len()));

    // Only after a failed open. A free device must not take an extra exclusive
    // click before ASIOInit. Preroll is already done, so the release is not
    // undone by a long read.
    if release_endpoint {
        free_endpoint_for_asio(endpoint);
    }
    engine_log(&format!(
        "ASIO native open driver={}",
        driver_hint.unwrap_or("(default)")
    ));
    let handle = match open_asio(
        driver_hint,
        dsd_rate,
        2,
        asio_reserve_bytes(
            dsd_rate,
            preroll_bytes / 2 + (f64::from(dsd_rate) / 8.0 * START_LEAD_SECS) as usize,
        ),
    ) {
        Ok(handle) => handle,
        Err(e) => {
            engine_log(&format!("{e:#}"));
            abandon_sacd_reader(&reader_stop, rx, reader_join);
            return Err(e);
        }
    };
    let mut queued = leading_silence(dsd_rate, START_LEAD_SECS);
    queued.extend_from_slice(&pre);
    engine_log(&format!("ASIO native lead-in {START_LEAD_SECS:.1}s"));
    if let Err(e) = submit_asio(handle, &queued).and_then(|()| start_asio(handle)) {
        engine_log(&format!("ASIO native start failed: {e:#}"));
        unsafe { hifi_asio_dsd_close(handle) };
        abandon_sacd_reader(&reader_stop, rx, reader_join);
        return Err(e);
    }

    let mut session = match session_from_running(handle, dsd_rate, duration) {
        Ok(session) => session,
        Err(e) => {
            // session_from_running already closed the driver.
            abandon_sacd_reader(&reader_stop, rx, reader_join);
            return Err(e);
        }
    };
    let forward_join = match spawn_forwarder(
        rx,
        session.feed_tx.clone(),
        reader_stop.clone(),
        1,
        session.inflight.clone(),
        session.out.clone(),
        dsd_rate,
    ) {
        Ok(join) => join,
        Err(e) => {
            reader_stop.store(true, Ordering::SeqCst);
            join_within(reader_join, JOIN_WAIT_READER, "sacd-read");
            return Err(e);
        }
    };
    session.reader_stop = Some(reader_stop);
    session.reader_join = Some(reader_join);
    session.forward_join = Some(forward_join);
    session.reader_done = reader_done;
    session.source = Some(SeekSource::Sacd {
        iso,
        area: area_slot,
        track: track_no,
    });
    session.position_base = -START_LEAD_SECS;
    Ok(session)
}

/// Open ASIO native DSD for `path`, using optional driver name (Sony preferred by caller).
/// `endpoint` is the WASAPI device to release immediately before ASIOInit.
pub fn try_start_native_dsd(
    path: &Path,
    driver_hint: Option<&str>,
    endpoint: Option<&str>,
    release_endpoint: bool,
) -> Result<NativeDsdSession> {
    if !native_dsd_available() {
        bail!(
            "ASIO native 1-bit DSD not in this build \
             (set CPAL_ASIO_DIR and rebuild with --features asio; use DoP for now)"
        );
    }
    if native_path_kind(path) == NativePathKind::Sacd {
        return try_start_sacd_stream(path, driver_hint, endpoint, release_endpoint);
    }
    let track = load_native_track(path)?;
    if release_endpoint {
        free_endpoint_for_asio(endpoint);
    }
    let handle = match open_asio(
        driver_hint,
        track.dsd_rate,
        track.channels as i32,
        asio_reserve_bytes(
            track.dsd_rate,
            track.bytes.len() / usize::from(track.channels.max(1))
                + (f64::from(track.dsd_rate) / 8.0 * START_LEAD_SECS) as usize,
        ),
    ) {
        Ok(handle) => handle,
        Err(e) => return Err(e),
    };
    let mut queued = leading_silence(track.dsd_rate, START_LEAD_SECS);
    queued.extend_from_slice(&track.bytes);
    engine_log(&format!("ASIO native lead-in {START_LEAD_SECS:.1}s"));
    if let Err(e) = submit_asio(handle, &queued).and_then(|()| start_asio(handle)) {
        unsafe { hifi_asio_dsd_close(handle) };
        return Err(e);
    }
    let mut session = session_from_running(
        handle,
        track.dsd_rate,
        track.duration_secs,
    )?;
    session.position_base = -START_LEAD_SECS;
    session.reader_done.store(true, Ordering::SeqCst);
    session.source = Some(SeekSource::File(path.to_path_buf()));
    Ok(session)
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

    #[test]
    fn mute_prefix_is_handoff_silence() {
        let audio = [0x11u8, 0x22];
        let out = with_mute_prefix(&audio, 2_822_400);
        let n = mute_prefix_bytes(2_822_400);
        // 3s of stereo DSD64: (2_822_400/8) * 3 * 2.
        assert_eq!(n, 2_116_800);
        assert_eq!(out.len(), n + audio.len());
        assert!(out[..n].iter().all(|b| *b == DSD_SILENCE_MSB));
        assert_eq!(&out[n..], &audio);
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
    fn sacd_dsf_and_dff_are_native() {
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
            NativePathKind::Dff
        );
        assert_eq!(
            native_path_kind(Path::new(r"Z:\music\a.dsdiff")),
            NativePathKind::Dff
        );
    }
}


/// One column of the DSD waveform: stereo amplitude derived from bit density.
#[derive(Clone, Copy, Debug, Default)]
pub struct WavePoint {
    pub l: f32,
    pub r: f32,
}


/// Stereo envelope of a whole DSD track, sampled from the 1-bit stream itself.
///
/// This never decodes to PCM: it walks the file (or the SACD frames) and takes
/// the bit density of each window, which is what a level display needs. Results
/// are cached next to the PCM cache, keyed by path + size + mtime.
#[allow(dead_code)]
pub fn waveform_cached(path: &Path, bins: usize) -> Vec<WavePoint> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let dir = std::env::temp_dir().join("hifi_player_dsd_pcm");
    let _ = std::fs::create_dir_all(&dir);
    let mut h = DefaultHasher::new();
    path.to_string_lossy().hash(&mut h);
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(&mut h);
        if let Ok(t) = meta.modified() {
            t.hash(&mut h);
        }
    }
    bins.hash(&mut h);
    "demod-v2".hash(&mut h);
    let file = dir.join(format!("wave_{:016x}.bin", h.finish()));
    if let Ok(bytes) = std::fs::read(&file) {
        if bytes.len() == bins * 8 {
            let mut out = Vec::with_capacity(bins);
            for c in bytes.chunks_exact(8) {
                out.push(WavePoint {
                    l: f32::from_le_bytes(c[0..4].try_into().unwrap()),
                    r: f32::from_le_bytes(c[4..8].try_into().unwrap()),
                });
            }
            return out;
        }
    }
    let pts = waveform_points(path, bins).unwrap_or_default();
    if pts.len() == bins {
        let mut bytes = Vec::with_capacity(bins * 8);
        for p in &pts {
            bytes.extend_from_slice(&p.l.to_le_bytes());
            bytes.extend_from_slice(&p.r.to_le_bytes());
        }
        let _ = std::fs::write(&file, bytes);
    }
    pts
}

/// Progressive version: publishes the partial envelope while scanning, so a
/// slow SACD (DST expansion) shows the waveform filling in instead of nothing
/// for ten seconds. Falls back to the whole-file scan for DSF/DFF.
pub fn waveform_progressive(
    path: &Path,
    bins: usize,
    publish: &mut dyn FnMut(&[WavePoint]),
) {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let dir = std::env::temp_dir().join("hifi_player_dsd_pcm");
    let _ = std::fs::create_dir_all(&dir);
    let mut h = DefaultHasher::new();
    path.to_string_lossy().hash(&mut h);
    if let Ok(meta) = std::fs::metadata(path) {
        meta.len().hash(&mut h);
        if let Ok(t) = meta.modified() {
            t.hash(&mut h);
        }
    }
    bins.hash(&mut h);
    "demod-v2".hash(&mut h);
    let file = dir.join(format!("wave_{:016x}.bin", h.finish()));
    if let Ok(bytes) = std::fs::read(&file) {
        if bytes.len() == bins * 8 {
            let mut pts = Vec::with_capacity(bins);
            for c in bytes.chunks_exact(8) {
                pts.push(WavePoint {
                    l: f32::from_le_bytes(c[0..4].try_into().unwrap()),
                    r: f32::from_le_bytes(c[4..8].try_into().unwrap()),
                });
            }
            publish(&pts);
            return;
        }
    }
    let pts = if native_path_kind(path) == NativePathKind::Sacd {
        sacd_waveform_progressive(path, bins, publish).unwrap_or_default()
    } else {
        let pts = waveform_points(path, bins).unwrap_or_default();
        if !pts.is_empty() {
            publish(&pts);
        }
        pts
    };
    if pts.len() == bins {
        let mut bytes = Vec::with_capacity(bins * 8);
        for p in &pts {
            bytes.extend_from_slice(&p.l.to_le_bytes());
            bytes.extend_from_slice(&p.r.to_le_bytes());
        }
        let _ = std::fs::write(&file, bytes);
    }
}

fn sacd_waveform_progressive(
    path: &Path,
    bins: usize,
    publish: &mut dyn FnMut(&[WavePoint]),
) -> Result<Vec<WavePoint>> {
    let Some((iso, area, track)) = super::dsd::parse_sacd_path(path) else {
        bail!("not a SACD path");
    };
    let file = File::open(&iso)?;
    let mut disc = Disc::open(BufReader::with_capacity(1 << 20, file))
        .map_err(|e| anyhow!("SACD open: {e}"))?;
    let slot = slot_from_u8(area);
    let (ch, total_frames) = {
        let a = disc
            .toc()
            .area(slot)
            .ok_or_else(|| anyhow!("SACD area {area} missing"))?;
        let t = a
            .tracks
            .iter()
            .find(|t| t.number == track)
            .ok_or_else(|| anyhow!("SACD track {track} missing"))?;
        (
            usize::from(a.channel_count).clamp(1, 6),
            (t.duration_frames as usize).max(1),
        )
    };
    let mut acc = vec![WavePoint::default(); bins];
    let mut y = [0.0f32; 2];
    let mut idx = 0usize;
    for fr in disc
        .track_audio(slot, u32::from(track))
        .map_err(|e| anyhow!("SACD track_audio: {e}"))?
    {
        let audio = fr.map_err(|e| anyhow!("SACD frame: {e}"))?;
        let frames = audio.data.len() / ch;
        let mut peak = [0.0f32; 2];
        for i in 0..frames {
            for c in 0..2.min(ch) {
                let a = demod_byte(&mut y[c], audio.data[i * ch + c]);
                if a > peak[c] {
                    peak[c] = a;
                }
            }
        }
        let bin = (idx * bins / total_frames).min(bins - 1);
        let b = &mut acc[bin];
        b.l = b.l.max((peak[0] * 2.2).min(1.0));
        b.r = b.r.max((peak[1] * 2.2).min(1.0));
        idx += 1;
        if idx % 16 == 0 {
            publish(&acc);
        }
    }
    publish(&acc);
    Ok(acc)
}

fn waveform_points(path: &Path, bins: usize) -> Result<Vec<WavePoint>> {
    let mut raw: Vec<WavePoint> = Vec::new();
    match native_path_kind(path) {
        NativePathKind::Dsf => {
            let info = read_dsf_info(path)?;
            let nch = usize::from(info.channels);
            let mut file = File::open(path)?;
            file.seek(SeekFrom::Start(info.data_start))?;
            let block = info.block_size.max(1);
            let mut buf = vec![0u8; block * nch];
            let mut remaining = info.total_per_channel;
            let mut y = [0.0f32; 2];
            while remaining > 0 {
                let n = block.min(remaining);
                file.read_exact(&mut buf[..n * nch]).context("DSF waveform")?;
                let l = demod_peak(&buf[..n], &mut y[0]);
                let r = if nch > 1 {
                    demod_peak(&buf[n..2 * n], &mut y[1])
                } else {
                    l
                };
                raw.push(WavePoint { l, r });
                remaining -= n;
            }
        }
        NativePathKind::Dff => {
            let info = read_dff_info(path)?;
            let nch = usize::from(info.channels).max(1);
            let total = info.per_channel * nch;
            let mut file = File::open(path)?;
            file.seek(SeekFrom::Start(info.data_start))?;
            let mut buf = vec![0u8; 1 << 20];
            let mut done = 0usize;
            while done < total {
                let want = buf.len().min(total - done);
                let n = want - want % nch;
                if n == 0 {
                    break;
                }
                file.read_exact(&mut buf[..n]).context("DFF waveform")?;
                let mut y = [0.0f32; 2];
                let mut peak = [0.0f32; 2];
                for pair in buf[..n].chunks_exact(nch) {
                    for c in 0..2.min(nch) {
                        let a = demod_byte(&mut y[c], pair[c]);
                        if a > peak[c] {
                            peak[c] = a;
                        }
                    }
                }
                raw.push(WavePoint {
                    l: (peak[0] * 2.2).min(1.0),
                    r: (peak[1] * 2.2).min(1.0),
                });
                done += n;
            }
        }
        NativePathKind::Sacd => {
            let Some((iso, area, track)) = super::dsd::parse_sacd_path(path) else {
                bail!("not a SACD path");
            };
            let file = File::open(&iso)?;
            let mut disc = Disc::open(BufReader::with_capacity(1 << 20, file))
                .map_err(|e| anyhow!("SACD open: {e}"))?;
            let slot = slot_from_u8(area);
            let ch = disc
                .toc()
                .area(slot)
                .map(|a| usize::from(a.channel_count).clamp(1, 6))
                .unwrap_or(2);
            for fr in disc
                .track_audio(slot, u32::from(track))
                .map_err(|e| anyhow!("SACD track_audio: {e}"))?
            {
                let audio = fr.map_err(|e| anyhow!("SACD frame: {e}"))?;
                let frames = audio.data.len() / ch;
                let mut y = [0.0f32; 2];
                let mut peak = [0.0f32; 2];
                for i in 0..frames {
                    for c in 0..2.min(ch) {
                        let a = demod_byte(&mut y[c], audio.data[i * ch + c]);
                        if a > peak[c] {
                            peak[c] = a;
                        }
                    }
                }
                raw.push(WavePoint {
                    l: (peak[0] * 2.2).min(1.0),
                    r: (peak[1] * 2.2).min(1.0),
                });
            }
        }
        NativePathKind::Unsupported => bail!("not a native DSD file"),
    }
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = vec![WavePoint::default(); bins];
    for (i, bin) in out.iter_mut().enumerate() {
        let start = i * raw.len() / bins;
        let end = ((i + 1) * raw.len() / bins).max(start + 1).min(raw.len());
        for p in &raw[start..end] {
            bin.l = bin.l.max(p.l);
            bin.r = bin.r.max(p.r);
        }
    }
    Ok(out)
}
#[cfg(test)]
mod dff_stream_tests {
    use super::*;

    fn push_chunk(buf: &mut Vec<u8>, id: &[u8; 4], data: &[u8]) {
        buf.extend_from_slice(id);
        buf.extend_from_slice(&(data.len() as u64).to_be_bytes());
        buf.extend_from_slice(data);
        if data.len() % 2 == 1 {
            buf.push(0);
        }
    }

    fn make_dff(path: &std::path::Path, left: &[u8], right: &[u8], rate: u32) {
        let mut prop = b"SND ".to_vec();
        push_chunk(&mut prop, b"FS  ", &rate.to_be_bytes());
        let mut chnl = Vec::new();
        chnl.extend_from_slice(&2u16.to_be_bytes());
        chnl.extend_from_slice(b"SLFT");
        chnl.extend_from_slice(b"SRGT");
        push_chunk(&mut prop, b"CHNL", &chnl);
        let mut cmpr = b"DSD ".to_vec();
        cmpr.push(14);
        cmpr.extend_from_slice(b"not compressed");
        push_chunk(&mut prop, b"CMPR", &cmpr);

        let mut body = b"DSD ".to_vec();
        push_chunk(&mut body, b"PROP", &prop);
        // DSDIFF stores the DSD chunk sample-interleaved (L,R,L,R…).
        let mut audio = Vec::new();
        for (l, r) in left.iter().zip(right.iter()) {
            audio.push(*l);
            audio.push(*r);
        }
        push_chunk(&mut body, b"DSD ", &audio);
        let mut file = b"FRM8".to_vec();
        file.extend_from_slice(&(body.len() as u64).to_be_bytes());
        file.extend_from_slice(&body);
        std::fs::write(path, file).unwrap();
    }

    /// The seek path reads the DFF header for offsets and streams both planar
    /// channels; this pins the layout maths without needing a DAC.
    #[test]
    fn dff_info_and_stream_from_offset() {
        let path = std::env::temp_dir().join("chifi-dff-seek-test.dff");
        make_dff(&path, &[1, 2, 3, 4, 5, 6], &[11, 12, 13, 14, 15, 16], 2_822_400);

        let info = read_dff_info(&path).unwrap();
        assert_eq!(info.channels, 2);
        assert_eq!(info.rate, 2_822_400);
        assert_eq!(info.per_channel, 6);

        let secs = 2.0 / (2_822_400.0 / 8.0);
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let stop = AtomicBool::new(false);
        read_dff_from(&path, secs, &tx, &stop).unwrap();
        drop(tx);
        let mut got = Vec::new();
        while let Ok(msg) = rx.recv() {
            match msg {
                ReadMsg::Data(d) => got.extend_from_slice(&d),
                ReadMsg::Failed(e) => panic!("{e}"),
            }
        }
        assert_eq!(got, vec![3, 13, 4, 14, 5, 15, 6, 16]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn demodulator_separates_silence_from_signal() {
        // 0x69 is the DSD silence pattern: the demodulator must stay at 0.
        let mut y = 0.0f32;
        for _ in 0..4096 {
            demod_byte(&mut y, 0x69);
        }
        assert!(y.abs() < 1e-3, "silence moved the demodulator: {y}");
        // A run of 0xFF pushes the average up: the meter must react.
        let mut y2 = 0.0f32;
        let mut peak = 0.0f32;
        for _ in 0..4096 {
            peak = peak.max(demod_byte(&mut y2, 0xFF));
        }
        assert!(peak > 0.5, "signal did not move the demodulator: {peak}");
    }
}










