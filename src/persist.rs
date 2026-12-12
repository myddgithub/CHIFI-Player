//! Persist library + UI prefs under the user data directory.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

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
    /// PCM tries WASAPI exclusive on the selected device. Missing in old libraries.
    #[serde(default)]
    pub prefer_exclusive: bool,
    /// Empty plays on this PC. `upnp\tlocation\tname` or `cc\thost\tport\tname`.
    #[serde(default)]
    pub cast_target: String,
    /// Named snapshots of DSP, output device, exclusive, and DSD mode.
    /// Missing in old libraries. Does not include the track list.
    #[serde(default)]
    pub profiles: Vec<ListenProfile>,
    /// Name of the profile last applied. Empty if the user then changed a setting.
    #[serde(default)]
    pub active_profile: String,
    /// Pitch-plot floor, Hz. Clamped to 50–100. Missing in old libraries.
    #[serde(default = "default_f0_min_hz")]
    pub f0_min_hz: f32,
    /// Pitch-plot ceiling, Hz. Clamped to 800–1600. Missing in old libraries.
    #[serde(default = "default_f0_max_hz")]
    pub f0_max_hz: f32,
}

/// One saved listening setup. Volume lives inside `dsp`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ListenProfile {
    pub name: String,
    pub dsp: DspSettings,
    #[serde(default)]
    pub eq_preset: Option<String>,
    #[serde(default)]
    pub output_device: String,
    #[serde(default)]
    pub prefer_exclusive: bool,
    #[serde(default)]
    pub dsd_mode: DsdModePersist,
}

fn default_true() -> bool {
    true
}

fn default_lyrics_font_size() -> f32 {
    15.0
}

fn default_f0_min_hz() -> f32 {
    crate::engine::pitch::F0_VIEW_MIN_DEFAULT
}

fn default_f0_max_hz() -> f32 {
    crate::engine::pitch::F0_VIEW_MAX_DEFAULT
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
    Aurora,
    Moss,
    Neon,
}

impl From<ThemeId> for ThemePersist {
    fn from(t: ThemeId) -> Self {
        match t {
            ThemeId::Black => ThemePersist::Black,
            ThemeId::Warm => ThemePersist::Warm,
            ThemeId::Blue => ThemePersist::Blue,
            ThemeId::Mist => ThemePersist::Mist,
            ThemeId::Oled => ThemePersist::Oled,
            ThemeId::Aurora => ThemePersist::Aurora,
            ThemeId::Moss => ThemePersist::Moss,
            ThemeId::Neon => ThemePersist::Neon,
        }
    }
}

impl From<ThemePersist> for ThemeId {
    fn from(t: ThemePersist) -> Self {
        match t {
            ThemePersist::Black => ThemeId::Black,
            ThemePersist::Warm => ThemeId::Warm,
            ThemePersist::Blue => ThemeId::Blue,
            // Removed themes stay deserialisable; map them onto survivors.
            ThemePersist::Forest => ThemeId::Moss,
            ThemePersist::Rose => ThemeId::Black,
            ThemePersist::Mist => ThemeId::Mist,
            ThemePersist::Oled => ThemeId::Oled,
            ThemePersist::Aurora => ThemeId::Aurora,
            ThemePersist::Moss => ThemeId::Moss,
            ThemePersist::Neon => ThemeId::Neon,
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

/// Playback position, separate from the large library file.
/// Playing updates this every few seconds and leaves `library.json` alone.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionState {
    #[serde(default)]
    pub last_track_path: Option<String>,
    #[serde(default)]
    pub last_position_secs: f64,
}

fn session_path() -> PathBuf {
    data_dir().join("session.json")
}

pub(crate) fn apply_session(state: &mut AppState, session: SessionState) {
    if session.last_track_path.is_some() {
        state.last_track_path = session.last_track_path;
        state.last_position_secs = session.last_position_secs.max(0.0);
    }
}

/// When a full library write should start.
/// A quiet 1.5s after the last edit, or at least every 8s while edits keep coming.
/// `inflight` blocks a second write so two threads cannot rename the same file.
pub(crate) fn library_save_due(
    dirty: bool,
    inflight: bool,
    dirty_since: Option<Instant>,
    save_after: Option<Instant>,
    now: Instant,
) -> bool {
    if !dirty || inflight {
        return false;
    }
    if dirty_since.is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(8)) {
        return true;
    }
    save_after.is_some_and(|t| now >= t)
}

/// Stream `library.json` instead of reading it into a 56 MB string first.
fn read_state(path: &std::path::Path) -> Option<AppState> {
    let file = fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::with_capacity(1 << 20, file);
    serde_json::from_reader(&mut reader).ok()
}

pub fn load() -> Option<AppState> {
    let path = state_path();
    let mut state = match read_state(&path) {
        Some(state) => state,
        None => {
            // A crash between the two renames in `save` leaves `.bak` as the
            // newest complete copy; recover from it rather than starting empty.
            let bak = path.with_extension("json.bak");
            match read_state(&bak) {
                Some(state) => {
                    eprintln!("recovered {} from {}", path.display(), bak.display());
                    state
                }
                None => {
                    eprintln!("failed to load {}", path.display());
                    return None;
                }
            }
        }
    };
    // Do NOT call Path::is_file / exists here — on slow / offline / network
    // volumes a large library can stall startup for a minute+. Missing files
    // are pruned later via `prune_missing_tracks` on a background thread.
    if let Some(session) = load_session() {
        apply_session(&mut state, session);
    }
    Some(state)
}

fn load_session() -> Option<SessionState> {
    let bytes = fs::read(session_path()).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn save_session(path: Option<&str>, secs: f64) -> Result<()> {
    let dir = data_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let session = SessionState {
        last_track_path: path.filter(|s| !s.is_empty()).map(|s| s.to_string()),
        last_position_secs: secs.max(0.0),
    };
    let tmp = dir.join("session.json.tmp");
    let dest = session_path();
    let json = serde_json::to_vec(&session).context("serialize session")?;
    fs::write(&tmp, &json).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, &dest).with_context(|| format!("rename to {}", dest.display()))?;
    Ok(())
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

/// Two writers (the background saver and the UI thread on exit) must never
/// share `library.json.tmp`; serialize them.
static SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn save(state: &AppState) -> Result<()> {
    use std::io::Write;
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = data_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let path = state_path();
    let bak = path.with_extension("json.bak");
    let tmp = dir.join("library.json.tmp");
    // Stream into the temp file: building a 56 MB Vec for every save doubled the
    // peak memory and took longer than the disk needed.
    {
        let file = fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        let mut writer = std::io::BufWriter::with_capacity(1 << 20, file);
        serde_json::to_writer(&mut writer, state).context("serialize state")?;
        writer.flush().context("flush state")?;
        writer.get_ref().sync_all().context("sync state")?;
    }
    // Keep the previous complete copy; a crash between the renames is
    // recoverable because `load` falls back to `.bak`.
    if path.exists() {
        let _ = fs::remove_file(&bak);
        fs::rename(&path, &bak).with_context(|| format!("backup {}", path.display()))?;
    }
    fs::rename(&tmp, &path).with_context(|| format!("rename to {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_waits_out_a_quiet_gap_unless_edits_keep_coming() {
        let t0 = Instant::now();
        assert!(!library_save_due(true, false, Some(t0), Some(t0 + Duration::from_millis(1500)), t0));
        assert!(library_save_due(
            true,
            false,
            Some(t0),
            Some(t0 + Duration::from_millis(1500)),
            t0 + Duration::from_millis(1500)
        ));
        assert!(!library_save_due(
            true,
            true,
            Some(t0),
            Some(t0),
            t0 + Duration::from_secs(30)
        ));
        assert!(library_save_due(
            true,
            false,
            Some(t0),
            Some(t0 + Duration::from_secs(30)),
            t0 + Duration::from_secs(8)
        ));
    }

    #[test]
    fn session_position_overrides_the_library_copy() {
        let mut state = AppState {
            library: crate::library::Library::default(),
            lang: LangPersist::default(),
            theme: ThemePersist::default(),
            show_lyrics: true,
            viz_mode: VizModePersist::default(),
            lyrics_font_size: 15.0,
            dsp: crate::engine::dsp::DspSettings::default(),
            eq_preset: None,
            last_track_path: Some("old.flac".into()),
            last_position_secs: 1.0,
            dsd_mode: crate::engine::dsd_out::DsdModePersist::default(),
            output_device: String::new(),
            lyrics_offsets: HashMap::new(),
            prefer_exclusive: false,
            cast_target: String::new(),
            profiles: Vec::new(),
            active_profile: String::new(),
            f0_min_hz: 80.0,
            f0_max_hz: 1600.0,
        };
        apply_session(
            &mut state,
            SessionState {
                last_track_path: Some("live.flac".into()),
                last_position_secs: 42.5,
            },
        );
        assert_eq!(state.last_track_path.as_deref(), Some("live.flac"));
        assert_eq!(state.last_position_secs, 42.5);
    }

    #[test]
    fn old_library_without_exclusive_flag_stays_shared() {
        let state = AppState {
            library: crate::library::Library::default(),
            lang: LangPersist::default(),
            theme: ThemePersist::default(),
            show_lyrics: true,
            viz_mode: VizModePersist::default(),
            lyrics_font_size: 15.0,
            dsp: crate::engine::dsp::DspSettings::default(),
            eq_preset: None,
            last_track_path: None,
            last_position_secs: 0.0,
            dsd_mode: crate::engine::dsd_out::DsdModePersist::default(),
            output_device: String::new(),
            lyrics_offsets: HashMap::new(),
            prefer_exclusive: true,
            cast_target: String::new(),
            profiles: vec![ListenProfile {
                name: "night".into(),
                dsp: crate::engine::dsp::DspSettings::default(),
                eq_preset: None,
                output_device: String::new(),
                prefer_exclusive: false,
                dsd_mode: crate::engine::dsd_out::DsdModePersist::default(),
            }],
            active_profile: "night".into(),
            f0_min_hz: 80.0,
            f0_max_hz: 1600.0,
        };
        let mut value = serde_json::to_value(&state).unwrap();
        let obj = value.as_object_mut().unwrap();
        obj.remove("prefer_exclusive");
        obj.remove("profiles");
        obj.remove("active_profile");
        obj.remove("f0_min_hz");
        obj.remove("f0_max_hz");
        let back: AppState = serde_json::from_value(value).unwrap();
        assert!(!back.prefer_exclusive);
        assert!(back.profiles.is_empty());
        assert!(back.active_profile.is_empty());
        assert_eq!(back.f0_min_hz, 80.0);
        assert_eq!(back.f0_max_hz, 1600.0);
    }

    /// The save path streams to a temp file, syncs, then rotates the previous
    /// copy to `.bak`; a crash in between must leave a loadable library.
    #[test]
    fn save_is_atomic_and_recovers_from_backup() {
        let dir = std::env::temp_dir().join(format!("chifi-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("APPDATA", &dir);

        let lib = crate::library::Library::default();
        let json = format!(
            "{{\"library\":{}}}",
            serde_json::to_string(&lib).unwrap()
        );
        let state: AppState = serde_json::from_str(&json).unwrap();

        save(&state).unwrap();
        let path = state_path();
        assert!(path.exists(), "library.json missing after save");
        save(&state).unwrap();
        let bak = path.with_extension("json.bak");
        assert!(bak.exists(), "previous copy not rotated to .bak");

        std::fs::write(&path, b"not json").unwrap();
        assert!(load().is_some(), "load must fall back to the .bak copy");

        let _ = std::fs::remove_dir_all(&dir);
    }
}


