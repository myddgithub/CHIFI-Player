//! Persist library + UI prefs under the user data directory.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use crate::engine::dsd_out::DsdModePersist;
use crate::engine::dsp::DspSettings;
use crate::i18n::Lang;
use crate::library::Library;
use crate::theme::ThemeId;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppState {
    pub library: Library,
    #[serde(default)]
    pub lang: LangPersist,
    #[serde(default)]
    pub theme: ThemePersist,
    #[serde(default = "default_true")]
    pub show_lyrics: bool,
    /// When lyrics are hidden: spectrogram vs melody pitch contour in that slot.
    #[serde(default)]
    pub viz_mode: VizModePersist,
    /// Active lyric line font size (points). Inactive lines use size − 2.
    #[serde(default = "default_lyrics_font_size")]
    pub lyrics_font_size: f32,
    /// Full DSP / EQ chain (restored on next launch).
    #[serde(default)]
    pub dsp: DspSettings,
    /// Named EQ preset key (`flat` / `bass` / …); `None` if bands were edited manually.
    #[serde(default)]
    pub eq_preset: Option<String>,
    /// Last played track path (resume on next launch).
    #[serde(default)]
    pub last_track_path: Option<String>,
    /// Last playback position in seconds for `last_track_path`.
    #[serde(default)]
    pub last_position_secs: f64,
    #[serde(default)]
    pub dsd_mode: DsdModePersist,
    /// Render endpoint name. Empty follows the OS default.
    /// Hotplug may move the live stream; this string changes only when the user picks a device.
    #[serde(default)]
    pub output_device: String,
    /// Per-track lyrics timeline offset in seconds (keyed by `lyrics::track_key`).
    /// Positive = lyrics earlier (向前); negative = lyrics later (向后).
    #[serde(default)]
    pub lyrics_offsets: HashMap<String, f64>,
}

fn default_true() -> bool {
    true
}

fn default_lyrics_font_size() -> f32 {
    15.0
}

/// Center-meter visualization when lyrics are off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VizModePersist {
    #[default]
    Spectrogram,
    Pitch,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LangPersist {
    #[default]
    Zh,
    En,
}

impl From<Lang> for LangPersist {
    fn from(l: Lang) -> Self {
        match l {
            Lang::Zh => LangPersist::Zh,
            Lang::En => LangPersist::En,
        }
    }
}

impl From<LangPersist> for Lang {
    fn from(l: LangPersist) -> Self {
        match l {
            LangPersist::Zh => Lang::Zh,
            LangPersist::En => Lang::En,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePersist {
    #[default]
    Black,
    Warm,
    Blue,
    Forest,
    Rose,
    Mist,
    Oled,
}

impl From<ThemeId> for ThemePersist {
    fn from(t: ThemeId) -> Self {
        match t {
            ThemeId::Black => ThemePersist::Black,
            ThemeId::Warm => ThemePersist::Warm,
            ThemeId::Blue => ThemePersist::Blue,
            ThemeId::Forest => ThemePersist::Forest,
            ThemeId::Rose => ThemePersist::Rose,
            ThemeId::Mist => ThemePersist::Mist,
            ThemeId::Oled => ThemePersist::Oled,
        }
    }
}

impl From<ThemePersist> for ThemeId {
    fn from(t: ThemePersist) -> Self {
        match t {
            ThemePersist::Black => ThemeId::Black,
            ThemePersist::Warm => ThemeId::Warm,
            ThemePersist::Blue => ThemeId::Blue,
            ThemePersist::Forest => ThemeId::Forest,
            ThemePersist::Rose => ThemeId::Rose,
            ThemePersist::Mist => ThemeId::Mist,
            ThemePersist::Oled => ThemeId::Oled,
        }
    }
}

pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("HiFiPlayer");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("HiFiPlayer");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local").join("share").join("hifi-player");
    }
    PathBuf::from(".").join("hifi-player-data")
}

fn state_path() -> PathBuf {
    data_dir().join("library.json")
}

pub fn load() -> Option<AppState> {
    let path = state_path();
    let bytes = fs::read(&path).ok()?;
    match serde_json::from_slice::<AppState>(&bytes) {
        Ok(state) => {
            // Do NOT call Path::is_file / exists here — on slow / offline / network
            // volumes a large library can stall startup for a minute+. Missing files
            // are pruned later via `prune_missing_tracks` on a background thread.
            Some(state)
        }
        Err(e) => {
            eprintln!("failed to load {}: {e:#}", path.display());
            None
        }
    }
}

/// Drop tracks whose files no longer exist. Safe to run off the UI thread; returns
/// the filtered library (caller swaps it in).
pub fn prune_missing_tracks(mut library: crate::library::Library) -> crate::library::Library {
    library.tracks.retain(|t| {
        let s = t.path.to_string_lossy();
        if s.contains("|SACD|") {
            if let Some((iso, _, _)) = crate::engine::dsd::parse_sacd_path(&t.path) {
                return iso.is_file();
            }
            return false;
        }
        t.path.is_file()
    });
    library.roots.retain(|r| r.exists());
    library
}

pub fn save(state: &AppState) -> Result<()> {
    let dir = data_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let path = state_path();
    let tmp = dir.join("library.json.tmp");
    let json = serde_json::to_vec_pretty(state).context("serialize state")?;
    fs::write(&tmp, &json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("rename to {}", path.display()))?;
    Ok(())
}
