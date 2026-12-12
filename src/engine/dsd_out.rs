//! DSD output modes: PCM conversion (default) vs DoP bit-perfect exclusive.
//!
//! Native ASIO DSD needs the Steinberg ASIO SDK at build time; CI builds ship
//! DoP over WASAPI Exclusive, which Sony USB DACs (and many ASIO-capable
//! devices) accept as DSD. ASIO drivers are still enumerated from the registry
//! so the Settings panel can show a detected Sony/ASIO device.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// How DSD files are sent to the DAC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DsdOutputMode {
    /// High-quality FIR → PCM (current default path).
    #[default]
    Pcm,
    /// DoP marker-encoded DSD over WASAPI Exclusive (bit-perfect to DoP DACs).
    Dop,
    /// Native 1-bit via ASIO (local SDK). Everyday builds fall back to DoP.
    AsioNative,
}

impl DsdOutputMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::Pcm => "dsd_mode_pcm",
            Self::Dop => "dsd_mode_dop",
            Self::AsioNative => "dsd_mode_asio",
        }
    }

    /// Modes that request a bit-perfect DSD path (DoP and/or native).
    pub fn wants_bitperfect(self) -> bool {
        matches!(self, Self::Dop | Self::AsioNative)
    }
}

/// Persist / UI mapping.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DsdModePersist {
    #[default]
    Pcm,
    Dop,
    AsioNative,
}

impl From<DsdOutputMode> for DsdModePersist {
    fn from(m: DsdOutputMode) -> Self {
        match m {
            DsdOutputMode::Pcm => Self::Pcm,
            DsdOutputMode::Dop => Self::Dop,
            DsdOutputMode::AsioNative => Self::AsioNative,
        }
    }
}

impl From<DsdModePersist> for DsdOutputMode {
    fn from(m: DsdModePersist) -> Self {
        match m {
            DsdModePersist::Pcm => Self::Pcm,
            DsdModePersist::Dop => Self::Dop,
            DsdModePersist::AsioNative => Self::AsioNative,
        }
    }
}

/// Shared state for DoP exclusive playback (integer samples, no float DSP).
#[derive(Default)]
pub struct DopShared {
    pub samples: Vec<i32>,
    pub cursor: usize,
    pub playing: bool,
    pub finished: bool,
    /// Set when the exclusive render thread stops before the track ends.
    pub failed: Option<String>,
}

impl DopShared {
    /// Stereo envelope from the packed DoP words around the cursor (1 ms span).
    /// Each word carries 16 DSD bits below the 0x05/0xFA marker.
    pub fn levels(&self, carrier_sr: u32) -> (f32, f32) {
        let span = (carrier_sr as usize / 1000).max(1);
        let mut ones = [0u32; 2];
        let mut n = [0u32; 2];
        for i in 0..span {
            let idx = self.cursor + i * 2;
            if idx + 1 >= self.samples.len() {
                break;
            }
            for ch in 0..2 {
                ones[ch] += (self.samples[idx + ch] as u32 & 0xffff).count_ones();
                n[ch] += 16;
            }
        }
        let level = |ch: usize| {
            if n[ch] == 0 {
                0.0
            } else {
                let density = ones[ch] as f32 / n[ch] as f32;
                ((density - 0.5).abs() * 2.0).min(1.0)
            }
        };
        (level(0), level(1))
    }
}

/// Decoded DoP stream ready for exclusive integer render.
#[derive(Clone, Debug)]
pub struct DopTrack {
    /// Interleaved L/R 24-bit DoP words in the low 24 bits of each `i32`.
    pub samples: Vec<i32>,
    /// PCM carrier rate = DSD_rate / 16 (e.g. 176400 for DSD64).
    pub sample_rate: u32,
    pub dsd_rate: u32,
    pub duration_secs: f64,
}

/// ASIO driver entry discovered in the Windows registry.
#[derive(Clone, Debug)]
pub struct AsioDriverInfo {
    pub name: String,
    pub clsid: String,
}

/// Enumerate installed ASIO drivers (Windows). Empty on other platforms.
pub fn list_asio_drivers() -> Vec<AsioDriverInfo> {
    #[cfg(windows)]
    {
        list_asio_drivers_win()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn list_asio_drivers_win() -> Vec<AsioDriverInfo> {
    use std::os::windows::process::CommandExt;
    // Use `reg query` so we avoid pulling winreg as a dependency; ASIO keys are small.
    let mut out = Vec::new();
    for key in [
        r"HKLM\SOFTWARE\ASIO",
        r"HKLM\SOFTWARE\WOW6432Node\ASIO",
    ] {
        let mut cmd = std::process::Command::new("reg");
        cmd.args(["query", key]);
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let Ok(output) = cmd.output() else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            let line = line.trim();
            // Subkey lines look like: HKEY_LOCAL_MACHINE\SOFTWARE\ASIO\Sony USB ASIO Driver
            if let Some(name) = line.rsplit('\\').next() {
                if name.eq_ignore_ascii_case("ASIO") || name.is_empty() {
                    continue;
                }
                if line.to_ascii_uppercase().contains("\\ASIO\\") {
                    let clsid = query_asio_clsid(key, name).unwrap_or_default();
                    if !out.iter().any(|d: &AsioDriverInfo| d.name == name) {
                        out.push(AsioDriverInfo {
                            name: name.to_string(),
                            clsid,
                        });
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

#[cfg(windows)]
fn query_asio_clsid(parent: &str, name: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let path = format!("{parent}\\{name}");
    let mut cmd = std::process::Command::new("reg");
    cmd.args(["query", &path, "/v", "CLSID"]);
    cmd.creation_flags(0x08000000);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        if line.contains("CLSID") {
            // REG_SZ    {........-....-....-....-............}
            if let Some(start) = line.find('{') {
                if let Some(end) = line[start..].find('}') {
                    return Some(line[start..start + end + 1].to_string());
                }
            }
        }
    }
    None
}

/// Load a DSF file and pack it as stereo DoP (24-bit markers).
pub fn load_dsf_as_dop(path: &Path) -> Result<DopTrack> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut header = [0u8; 92];
    file.read_exact(&mut header)
        .context("read DSF header")?;
    if &header[0..4] != b"DSD " || &header[28..32] != b"fmt " {
        return Err(anyhow!("not a DSF file"));
    }
    let channels = u32::from_le_bytes(header[52..56].try_into().unwrap()) as usize;
    let dsd_rate = u32::from_le_bytes(header[56..60].try_into().unwrap());
    let bits_per_sample = u32::from_le_bytes(header[60..64].try_into().unwrap());
    let sample_count = u64::from_le_bytes(header[64..72].try_into().unwrap());
    let block_size = u32::from_le_bytes(header[72..76].try_into().unwrap()) as usize;
    if channels == 0 || channels > 2 {
        return Err(anyhow!("DoP path supports mono/stereo DSF only (got {channels} ch)"));
    }
    if dsd_rate == 0 || dsd_rate % 16 != 0 {
        return Err(anyhow!("unsupported DSD rate {dsd_rate}"));
    }
    let lsb_first = bits_per_sample == 1;
    // data chunk: after fmt (28 + fmt_chunk_size)
    let fmt_chunk_size = u64::from_le_bytes(header[32..40].try_into().unwrap());
    let data_hdr_pos = 28 + fmt_chunk_size as u64;
    file.seek(SeekFrom::Start(data_hdr_pos))?;
    let mut data_hdr = [0u8; 12];
    file.read_exact(&mut data_hdr).context("data chunk header")?;
    if &data_hdr[0..4] != b"data" {
        return Err(anyhow!("DSF missing data chunk"));
    }
    let data_chunk_size = u64::from_le_bytes(data_hdr[4..12].try_into().unwrap());
    let data_bytes = data_chunk_size.saturating_sub(12) as usize;
    let mut raw = vec![0u8; data_bytes];
    file.read_exact(&mut raw).context("read DSF samples")?;

    // DSF stores per-channel blocks of `block_size` bytes interleaved by channel.
    let block = if block_size == 0 { 4096 } else { block_size };
    let bytes_per_ch = (sample_count.div_ceil(8)) as usize;
    let mut ch_bytes: Vec<Vec<u8>> = (0..channels).map(|_| Vec::with_capacity(bytes_per_ch)).collect();
    let mut offset = 0usize;
    while offset + block * channels <= raw.len() {
        for ch in 0..channels {
            let start = offset + ch * block;
            let end = start + block;
            ch_bytes[ch].extend_from_slice(&raw[start..end]);
        }
        offset += block * channels;
    }
    for ch in &mut ch_bytes {
        ch.truncate(bytes_per_ch);
    }
    if channels == 1 {
        ch_bytes.push(ch_bytes[0].clone());
    }
    pack_dop_stereo(&ch_bytes[0], &ch_bytes[1], lsb_first, dsd_rate)
}

/// Load an uncompressed stereo/mono DSDIFF (`.dff`) file and pack it as DoP.
/// DST-compressed DFF cannot be sent as DoP and returns an error so playback
/// falls back to PCM.
pub fn load_dff_as_dop(path: &Path) -> Result<DopTrack> {
    let (left, right, dsd_rate) = load_dff_stereo_planar(path)?;
    // DSDIFF stores DSD MSB-first, same marker layout as SACD and MSB DSF.
    pack_dop_stereo(&left, &right, false, dsd_rate)
}

/// Uncompressed stereo/mono DFF as planar MSB-first DSD bytes.
pub fn load_dff_stereo_planar(path: &Path) -> Result<(Vec<u8>, Vec<u8>, u32)> {
    let data = std::fs::read(path).with_context(|| format!("open {}", path.display()))?;
    parse_dff_stereo(&data)
}

/// Sample rate of an uncompressed DFF, without reading the audio chunk.
pub fn peek_dff_rate(path: &Path) -> Result<u32> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hdr = [0u8; 16];
    file.read_exact(&mut hdr).context("DFF header")?;
    if &hdr[0..4] != b"FRM8" || &hdr[12..16] != b"DSD " {
        return Err(anyhow!("not a DSDIFF file"));
    }
    let mut rate = None;
    let mut compression: Option<[u8; 4]> = None;
    loop {
        let mut ch = [0u8; 12];
        if file.read_exact(&mut ch).is_err() {
            break;
        }
        let size = u64::from_be_bytes(ch[4..12].try_into().unwrap());
        if &ch[0..4] == b"PROP" && size <= 1_048_576 {
            let mut prop = vec![0u8; size as usize];
            file.read_exact(&mut prop).context("DFF PROP")?;
            if size & 1 == 1 {
                let mut pad = [0u8; 1];
                file.read_exact(&mut pad).context("DFF pad")?;
            }
            if prop.len() >= 4 && &prop[0..4] == b"SND " {
                let mut inner_pos = 4usize;
                while let Some((iid, inner)) = next_chunk(&prop, &mut inner_pos)? {
                    match iid {
                        b"FS  " if inner.len() >= 4 => rate = Some(be_u32(&inner[..4])),
                        b"CMPR" if inner.len() >= 4 => {
                            compression = Some(inner[..4].try_into().unwrap());
                        }
                        _ => {}
                    }
                }
            }
        } else {
            let skip = size + (size & 1);
            file.seek(SeekFrom::Current(skip as i64))
                .context("DFF seek")?;
        }
        if rate.is_some() && compression.is_some() {
            break;
        }
    }
    let dsd_rate = rate.ok_or_else(|| anyhow!("DFF missing sample rate"))?;
    if compression.unwrap_or(*b"DSD ") != *b"DSD " {
        return Err(anyhow!(
            "DFF is DST-compressed; native 1-bit needs uncompressed DSD"
        ));
    }
    if dsd_rate == 0 {
        return Err(anyhow!("bad DSD rate"));
    }
    Ok(dsd_rate)
}

fn parse_dff_stereo(data: &[u8]) -> Result<(Vec<u8>, Vec<u8>, u32)> {
    if data.len() < 16 || &data[0..4] != b"FRM8" || &data[12..16] != b"DSD " {
        return Err(anyhow!("not a DSDIFF file"));
    }
    let form_size = be_u64(&data[4..12]) as usize;
    let form_end = 12usize.saturating_add(form_size).min(data.len());
    let mut pos = 16usize;
    let mut rate = None;
    let mut ch_ids: Vec<[u8; 4]> = Vec::new();
    let mut compression = None;
    let mut audio: Option<&[u8]> = None;
    loop {
        let Some((id, chunk)) = next_chunk(&data[..form_end], &mut pos)? else {
            break;
        };
        match id {
            b"PROP" => {
                if chunk.len() < 4 || &chunk[0..4] != b"SND " {
                    return Err(anyhow!("DFF PROP is not SND"));
                }
                let mut inner_pos = 4usize;
                loop {
                    let Some((iid, inner)) = next_chunk(chunk, &mut inner_pos)? else {
                        break;
                    };
                    match iid {
                        b"FS  " => {
                            if inner.len() < 4 {
                                return Err(anyhow!("DFF sample rate is missing"));
                            }
                            rate = Some(be_u32(&inner[..4]));
                        }
                        b"CHNL" => {
                            if inner.len() < 2 {
                                return Err(anyhow!("DFF channel list is missing"));
                            }
                            let n = be_u16(&inner[..2]) as usize;
                            if inner.len() < 2 + n * 4 {
                                return Err(anyhow!("DFF channel list is short"));
                            }
                            ch_ids.clear();
                            for i in 0..n {
                                let at = 2 + i * 4;
                                ch_ids.push(inner[at..at + 4].try_into().unwrap());
                            }
                        }
                        b"CMPR" => {
                            if inner.len() < 4 {
                                return Err(anyhow!("DFF compression type is missing"));
                            }
                            compression = Some(<[u8; 4]>::try_from(&inner[..4]).unwrap());
                        }
                        _ => {}
                    }
                }
            }
            b"DSD " => audio = Some(chunk),
            _ => {}
        }
    }
    let dsd_rate = rate.ok_or_else(|| anyhow!("DFF missing sample rate"))?;
    if compression.unwrap_or(*b"DSD ") != *b"DSD " {
        return Err(anyhow!(
            "DFF is DST-compressed; DoP needs uncompressed DSD"
        ));
    }
    let audio = audio.ok_or_else(|| anyhow!("DFF has no DSD audio"))?;
    let nch = ch_ids.len();
    if !(1..=2).contains(&nch) {
        return Err(anyhow!(
            "DoP path supports mono/stereo DFF only (got {nch} ch)"
        ));
    }
    let (left_i, right_i) = dff_channel_pair(&ch_ids);
    let frames = audio.len() / nch;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for i in 0..frames {
        let base = i * nch;
        left.push(audio[base + left_i]);
        right.push(audio[base + right_i]);
    }
    Ok((left, right, dsd_rate))
}

fn dff_channel_pair(ids: &[[u8; 4]]) -> (usize, usize) {
    if ids.len() == 1 {
        return (0, 0);
    }
    let left = ids
        .iter()
        .position(|id| matches!(id, b"SLFT" | b"MLFT"))
        .unwrap_or(0);
    let right = ids
        .iter()
        .position(|id| matches!(id, b"SRGT" | b"MRGT"))
        .unwrap_or(1.min(ids.len() - 1));
    (left, right)
}

fn next_chunk<'a>(buf: &'a [u8], pos: &mut usize) -> Result<Option<(&'a [u8], &'a [u8])>> {
    if *pos + 12 > buf.len() {
        return Ok(None);
    }
    let id = &buf[*pos..*pos + 4];
    let size = be_u64(&buf[*pos + 4..*pos + 12]) as usize;
    let start = *pos + 12;
    let end = start
        .checked_add(size)
        .ok_or_else(|| anyhow!("DFF chunk size overflow"))?;
    if end > buf.len() {
        return Err(anyhow!(
            "DFF chunk {} overruns the file",
            String::from_utf8_lossy(id)
        ));
    }
    let padded = end + (size & 1);
    *pos = padded.min(buf.len());
    Ok(Some((id, &buf[start..end])))
}

fn be_u16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be_u64(b: &[u8]) -> u64 {
    u64::from_be_bytes(b[..8].try_into().unwrap())
}

fn is_dff_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            let e = e.to_ascii_lowercase();
            e == "dff" || e == "dsdiff"
        })
}

/// Pack two MSB-or-LSB DSD byte streams as interleaved stereo DoP words.
/// Low 24 bits: marker | first-byte << 8 | second-byte. DoP sends the DSD
/// stream MSB first, so the byte that comes earlier in time sits in the
/// higher of the two DSD byte positions.
pub fn pack_dop_stereo(left: &[u8], right: &[u8], lsb_first: bool, dsd_rate: u32) -> Result<DopTrack> {
    if dsd_rate == 0 || dsd_rate % 16 != 0 {
        return Err(anyhow!("unsupported DSD rate {dsd_rate}"));
    }
    let n_dop = left.len().min(right.len()) / 2;
    if n_dop == 0 {
        return Err(anyhow!("DSD track is empty"));
    }
    let mut out = Vec::new();
    out.try_reserve(n_dop.saturating_mul(2))
        .map_err(|_| anyhow!("内存不够，无法把整首打包成 DoP"))?;
    let mut marker_hi = true;
    for i in 0..n_dop {
        let marker: u8 = if marker_hi { 0x05 } else { 0xFA };
        marker_hi = !marker_hi;
        for ch in [left, right] {
            let b0 = ch[i * 2];
            let b1 = ch[i * 2 + 1];
            let (lo, hi) = if lsb_first {
                (reverse_bits(b0), reverse_bits(b1))
            } else {
                (b0, b1)
            };
            let word = ((marker as i32) << 16) | ((lo as i32) << 8) | (hi as i32);
            out.push(word);
        }
    }
    let sample_count = n_dop as u64 * 16;
    Ok(DopTrack {
        samples: out,
        sample_rate: dsd_rate / 16,
        dsd_rate,
        duration_secs: sample_count as f64 / dsd_rate as f64,
    })
}

fn reverse_bits(b: u8) -> u8 {
    b.reverse_bits()
}

/// True when this path may take the DoP device: stereo DSF/DFF, or any SACD ISO track.
/// A multichannel SACD area or a multichannel DFF fails at load time and falls back to PCM.
pub fn dop_possible(path: &Path, mode: DsdOutputMode) -> bool {
    if !mode.wants_bitperfect() {
        return false;
    }
    if super::dsd::parse_sacd_path(path).is_some() {
        return true;
    }
    if is_dff_path(path) {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dsf"))
}

/// Load DoP for a stereo DSF or uncompressed DFF, or for a stereo/mono SACD ISO track.
pub fn try_load_dop(path: &Path, mode: DsdOutputMode) -> Result<Option<DopTrack>> {
    if !dop_possible(path, mode) {
        return Ok(None);
    }
    if let Some((iso, area, track)) = super::dsd::parse_sacd_path(path) {
        let (left, right) = super::dsd::read_sacd_stereo_dsd(&iso, area, track)?;
        // SACD DSD bytes are MSB first. DSD64 → 176400 Hz carrier.
        return Ok(Some(pack_dop_stereo(&left, &right, false, 2_822_400)?));
    }
    if is_dff_path(path) {
        return Ok(Some(load_dff_as_dop(path)?));
    }
    Ok(Some(load_dsf_as_dop(path)?))
}

/// Rate line for the no-lyrics panel. Follows the open output, not a stored PCM probe.
/// DoP's `sample_rate` is the PCM carrier (176400 for DSD64). Native ASIO passes the DSD rate.
pub fn playback_rate_text(sample_rate: u32, dsd_direct: bool) -> String {
    if sample_rate == 0 {
        return String::new();
    }
    if !dsd_direct {
        return format!("{sample_rate} Hz");
    }
    let multiple = if sample_rate >= 2_822_400 {
        sample_rate / 44_100
    } else {
        sample_rate.saturating_mul(16) / 44_100
    };
    if sample_rate >= 2_822_400 && multiple > 0 {
        format!("{sample_rate} Hz · DSD{multiple} · 1-bit")
    } else if multiple >= 64 && multiple % 64 == 0 {
        format!("{sample_rate} Hz · DSD{multiple} DoP")
    } else {
        format!("{sample_rate} Hz · DoP")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn dop_carrier_label_matches_the_playing_rate() {
        assert_eq!(
            playback_rate_text(176_400, true),
            "176400 Hz · DSD64 DoP"
        );
        assert_eq!(
            playback_rate_text(2_822_400, true),
            "2822400 Hz · DSD64 · 1-bit"
        );
        assert_eq!(playback_rate_text(48_000, false), "48000 Hz");
    }

    #[test]
    fn sacd_iso_takes_dop_when_bitperfect() {
        let iso = Path::new(r"Z:\music\BEYOND.iso|SACD|0|2");
        assert!(!dop_possible(iso, DsdOutputMode::Pcm));
        assert!(dop_possible(iso, DsdOutputMode::Dop));
        assert!(dop_possible(iso, DsdOutputMode::AsioNative));
    }

    #[test]
    fn sacd_msb_bytes_pack_like_dsf_msb() {
        let left = [0x11u8, 0x22, 0x33, 0x44];
        let right = [0x55u8, 0x66, 0x77, 0x88];
        let dop = pack_dop_stereo(&left, &right, false, 2_822_400).unwrap();
        assert_eq!(dop.sample_rate, 176_400);
        assert_eq!(dop.dsd_rate, 2_822_400);
        assert_eq!(
            dop.samples,
            vec![0x051122, 0x055566, 0xFA3344, 0xFA7788]
        );
    }

    #[test]
    fn dsf_and_dff_in_bitperfect_mode_reserve_dop() {
        let dsf = Path::new(r"Z:\music\track.dsf");
        let dff = Path::new(r"Z:\music\track.dff");
        let dsdiff = Path::new(r"Z:\music\track.dsdiff");
        assert!(!dop_possible(dsf, DsdOutputMode::Pcm));
        assert!(dop_possible(dsf, DsdOutputMode::Dop));
        assert!(dop_possible(dsf, DsdOutputMode::AsioNative));
        assert!(dop_possible(dff, DsdOutputMode::Dop));
        assert!(dop_possible(dsdiff, DsdOutputMode::Dop));
        assert!(!dop_possible(dff, DsdOutputMode::Pcm));
    }

    #[test]
    fn uncompressed_stereo_dff_packs_dop64() {
        fn push_chunk(buf: &mut Vec<u8>, id: &[u8; 4], data: &[u8]) {
            buf.extend_from_slice(id);
            buf.extend_from_slice(&(data.len() as u64).to_be_bytes());
            buf.extend_from_slice(data);
            if data.len() % 2 == 1 {
                buf.push(0);
            }
        }
        let mut prop = b"SND ".to_vec();
        push_chunk(&mut prop, b"FS  ", &2_822_400u32.to_be_bytes());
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
        push_chunk(&mut body, b"DSD ", &[0x11, 0x22, 0x33, 0x44]);
        let mut file = b"FRM8".to_vec();
        file.extend_from_slice(&(body.len() as u64).to_be_bytes());
        file.extend_from_slice(&body);

        let (left, right, rate) = parse_dff_stereo(&file).unwrap();
        assert_eq!(rate, 2_822_400);
        assert_eq!(left, vec![0x11, 0x33]);
        assert_eq!(right, vec![0x22, 0x44]);
        let peek_path = std::env::temp_dir().join("hifi-dff-peek-test.dff");
        std::fs::write(&peek_path, &file).unwrap();
        assert_eq!(peek_dff_rate(&peek_path).unwrap(), 2_822_400);
        let _ = std::fs::remove_file(&peek_path);
        let dop = pack_dop_stereo(&left, &right, false, rate).unwrap();
        assert_eq!(dop.sample_rate, 176_400);
        assert_eq!(dop.samples, vec![0x051133, 0x052244]);
    }
}
