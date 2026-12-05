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
    /// Native 1-bit via ASIOFuture (local SDK). Falls back to DoP until wired.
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

    let pcm_rate = dsd_rate / 16;
    let duration_secs = sample_count as f64 / dsd_rate as f64;

    // DSF stores per-channel blocks of `block_size` bytes interleaved by channel.
    let block = if block_size == 0 { 4096 } else { block_size };
    let dop_frames_est = (sample_count / 16) as usize;
    let mut out = Vec::with_capacity(dop_frames_est.saturating_mul(2).saturating_add(16));

    // De-interleave channel blocks into per-channel byte streams (only as many as sample_count needs).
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

    let n_dop = (sample_count / 16) as usize;
    let mut marker_hi = true;
    for i in 0..n_dop {
        let marker: u8 = if marker_hi { 0x05 } else { 0xFA };
        marker_hi = !marker_hi;
        for ch in 0..2 {
            let b0 = *ch_bytes[ch].get(i * 2).unwrap_or(&0);
            let b1 = *ch_bytes[ch].get(i * 2 + 1).unwrap_or(&0);
            let (lo, hi) = if lsb_first {
                // LSB-first DSD in file: reverse bits in each byte for MSB-oriented DoP.
                (reverse_bits(b0), reverse_bits(b1))
            } else {
                (b0, b1)
            };
            // 24-bit DoP in low 24 bits of i32: marker | hi | lo  (MSB first wire order)
            let word = ((marker as i32) << 16) | ((hi as i32) << 8) | (lo as i32);
            out.push(word);
        }
    }

    Ok(DopTrack {
        samples: out,
        sample_rate: pcm_rate,
        dsd_rate,
        duration_secs,
    })
}

fn reverse_bits(b: u8) -> u8 {
    b.reverse_bits()
}

/// True only when this path can take the DoP device (DSF, not SACD ISO).
/// PCM-converted DSD should open exclusive PCM immediately instead.
pub fn dop_possible(path: &Path, mode: DsdOutputMode) -> bool {
    if !mode.wants_bitperfect() {
        return false;
    }
    if super::dsd::parse_sacd_path(path).is_some() {
        return false;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dsf"))
}

/// Prefer loading DoP when mode is Dop / AsioNative (native falls back here) and path is DSF.
pub fn try_load_dop(path: &Path, mode: DsdOutputMode) -> Result<Option<DopTrack>> {
    if !dop_possible(path, mode) {
        return Ok(None);
    }
    Ok(Some(load_dsf_as_dop(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn sacd_iso_never_takes_dop_device() {
        let iso = Path::new(r"Z:\music\BEYOND.iso|SACD|0|2");
        assert!(!dop_possible(iso, DsdOutputMode::Pcm));
        assert!(!dop_possible(iso, DsdOutputMode::Dop));
        assert!(!dop_possible(iso, DsdOutputMode::AsioNative));
    }

    #[test]
    fn only_dsf_in_bitperfect_mode_reserves_dop() {
        let dsf = Path::new(r"Z:\music\track.dsf");
        let dff = Path::new(r"Z:\music\track.dff");
        assert!(!dop_possible(dsf, DsdOutputMode::Pcm));
        assert!(dop_possible(dsf, DsdOutputMode::Dop));
        assert!(dop_possible(dsf, DsdOutputMode::AsioNative));
        assert!(!dop_possible(dff, DsdOutputMode::Dop));
    }
}
