pub mod asio_dsd;
pub mod decoder;
pub mod dsd;
pub mod exclusive_plan;
pub mod dsd_out;
pub mod dsp;
pub mod output;
pub mod output_worker;
pub mod pitch;
pub mod player;
pub mod spectrogram;
pub mod pitchshift;
pub mod timestretch;

#[cfg(windows)]
pub mod wasapi;

pub use player::{EngineCommand, PlaybackEngine, PlaybackMode};

/// Local wall-clock prefix for `engine.log` lines. The log is append-only across
/// runs, so without a stamp separate sessions cannot be told apart. Empty on
/// other platforms to keep the line format stable.
pub fn log_stamp() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetLocalTime;
        let t = unsafe { GetLocalTime() };
        return format!(
            "{:02}:{:02}:{:02}.{:03} ",
            t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
        );
    }
    #[cfg(not(windows))]
    String::new()
}

/// Append one line to stderr and `engine.log`.
///
/// The log used to grow without bound across runs. Rotate once past 8 MiB,
/// keeping a single previous file, so a long-lived install cannot fill the disk.
pub fn log_line(msg: &str) {
    let stamp = log_stamp();
    eprintln!("[hifi-engine] {stamp}{msg}");

    const MAX_BYTES: u64 = 8 * 1024 * 1024;
    let dir = crate::persist::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("engine.log");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_BYTES {
            let _ = std::fs::rename(&path, dir.join("engine.log.1"));
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let _ = writeln!(f, "{stamp}{msg}");
    }
}