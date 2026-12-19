use eframe::egui;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::cover;
use crate::cue;
use crate::engine::dsp::{DspSettings, ReplayGainMode, EQ_BANDS, EQ_FREQS};
use crate::engine::pitch::PitchParams;
use crate::engine::{EngineCommand, PlaybackEngine, PlaybackMode};
use crate::fonts::{self, FontLoadRx};
use crate::i18n::{Lang, Tr};
use crate::library::{search_text, FolderNode, Library};
use crate::m3u;
use crate::lyrics::{self, LyricsDoc, LyricsMsg, LyricsSource};
use crate::media_keys::{MediaCmd, OsMedia};
use crate::persist::{self, AppState, SpecRangePersist, VizModePersist};
use crate::align::{self, AlignFile};
use crate::score::{self, ScoreFile};
use crate::score_export::{self, StaffExport};
use crate::study;
use crate::queue::{CueQueueItem, PlayQueue, QueueItem, SleepPlan};
use crate::separate::{self, SepSettings, StemKind, StemSet};
use crate::theme::{self, ThemeId};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RightTab {
    Playlist,
    Queue,
    Settings,
    Separate,
    Help,
}

/// Pretrained models offered in the 拾韵 tab (name, i18n tooltip key).
const SEP_MODELS: &[(&str, &str)] = &[
    ("htdemucs", "sep_model_htdemucs_tip"),
    ("htdemucs_ft", "sep_model_htdemucs_ft_tip"),
    ("htdemucs_6s", "sep_model_htdemucs_6s_tip"),
    ("mdx_extra", "sep_model_mdx_extra_tip"),
    ("mdx_extra_q", "sep_model_mdx_extra_q_tip"),
];

/// One voice-type preset: pitch search range plus the distinct staff display
/// range used by the "Staff" view for that voice type.
#[derive(Clone, Copy)]
struct VoicePreset {
    key: &'static str,
    f_min: f32,
    f_max: f32,
    window_ms: f32,
    min_conf: f32,
    jump_semitones: f32,
    staff_min_hz: f32,
    staff_max_hz: f32,
}

const VOICE_PRESETS: [VoicePreset; 6] = [
    VoicePreset {
        key: "pitch_preset_male",
        f_min: 50.0,
        f_max: 900.0,
        window_ms: 35.0,
        min_conf: 0.25,
        jump_semitones: 6.0,
        staff_min_hz: 82.41,   // E2
        staff_max_hz: 659.26,  // E5
    },
    VoicePreset {
        key: "pitch_preset_female",
        f_min: 100.0,
        f_max: 1600.0,
        window_ms: 25.0,
        min_conf: 0.25,
        jump_semitones: 6.0,
        staff_min_hz: 164.81,  // E3
        staff_max_hz: 1396.91, // F6
    },
    VoicePreset {
        key: "pitch_preset_child",
        f_min: 150.0,
        f_max: 1200.0,
        window_ms: 20.0,
        min_conf: 0.25,
        jump_semitones: 6.0,
        staff_min_hz: 220.0,   // A3
        staff_max_hz: 1174.66, // D6
    },
    VoicePreset {
        key: "pitch_preset_belcanto",
        f_min: 90.0,
        f_max: 1600.0,
        window_ms: 20.0,
        min_conf: 0.30,
        jump_semitones: 6.0,
        staff_min_hz: 130.81,  // C3
        staff_max_hz: 1396.91, // F6
    },
    VoicePreset {
        key: "pitch_preset_opera",
        f_min: 50.0,
        f_max: 1200.0,
        window_ms: 25.0,
        min_conf: 0.28,
        jump_semitones: 6.0,
        staff_min_hz: 98.0,    // G2
        staff_max_hz: 1174.66, // D6
    },
    VoicePreset {
        key: "pitch_preset_wide",
        f_min: 50.0,
        f_max: 4000.0,
        window_ms: 30.0,
        min_conf: 0.25,
        jump_semitones: 36.0,
        staff_min_hz: 50.0,
        staff_max_hz: 4000.0,
    },
];

fn preset_staff_bounds(f0_min: f32, f0_max: f32, window_ms: f32, min_conf: f32) -> Option<(f32, f32)> {
    VOICE_PRESETS
        .iter()
        .find(|p| {
            (p.f_min - f0_min).abs() < 0.5
                && (p.f_max - f0_max).abs() < 0.5
                && (p.window_ms - window_ms).abs() < 0.5
                && (p.min_conf - min_conf).abs() < 0.005
        })
        .map(|p| (p.staff_min_hz, p.staff_max_hz))
}

/// Fallback for custom (non-preset) F0 ranges: show a comfortable three-octave
/// window around the geometric center instead of the full search range.
fn compact_staff_bounds(f_min: f32, f_max: f32) -> (f32, f32) {
    if f_min <= 0.0 || f_max <= f_min {
        return (f_min, f_max);
    }
    if (f_max / f_min).log2() <= 3.0 {
        return (f_min, f_max);
    }
    let mid = (f_min * f_max).sqrt();
    let factor = 2.0f32.powf(1.5);
    ((mid / factor).max(f_min), (mid * factor).min(f_max))
}

/// Tighter widget typography and sliders for the Settings and Shiyun panels:
/// smaller rail, shorter value boxes, and a clearer heading/body/small scale.
fn compact_panel_style(ui: &mut egui::Ui) {
    let p = theme::palette();
    let body = (p.body_pt - 1.0).max(11.0);
    let small = (p.small_pt - 0.5).max(10.0);
    let styles = &mut ui.style_mut().text_styles;
    styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(body, egui::FontFamily::Proportional),
    );
    styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(body, egui::FontFamily::Proportional),
    );
    styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(small, egui::FontFamily::Proportional),
    );
    let spacing = ui.spacing_mut();
    spacing.slider_rail_height = 3.0;
    spacing.interact_size.y = 16.0;
    spacing.item_spacing.y = 3.0;
    spacing.button_padding = egui::vec2(8.0, 3.0);
}

#[derive(Clone, Copy)]
enum LibraryNav {
    Up,
    Down,
    Left,
    Right,
}

/// One shot of the page currently shown in the waveform / spectrogram / pitch / staff.
#[derive(Clone, Copy)]
struct PagePlay {
    start: f64,
    stop_at: f64,
    /// Position when play was requested. Used until the seek lands on this page.
    from: f64,
    armed: bool,
}

/// Left-panel library filter.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LibFilter {
    All,
    /// Tracks with rating ≥ 1 (and albums that contain rated tracks).
    Favorites,
    Folder(PathBuf),
    /// Session M3U order. Not saved in library.json — `sort_tracks` would drop it.
    Playlist { name: String, paths: Vec<PathBuf> },
    /// Session CUE. Track ranges live in `HiFiApp::cue`, not in the library.
    Cue { name: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LyricsPick {
    Auto,
    Local,
    Online(lyrics::LyricsProvider),
}

#[derive(Clone, Debug, PartialEq)]
struct SepTarget {
    base: PathBuf,
    key: PathBuf,
    cue_index: Option<usize>,
    cue_start: f64,
    cue_end: Option<f64>,
}

/// Background cover resolve result: track path → optional image path.
type CoverResolveMsg = (PathBuf, Option<PathBuf>);
/// Background image decode: image path → pixels (or failure marker via None size).
type CoverDecodeMsg = (PathBuf, Option<egui::ColorImage>);

enum ConvertMsg {
    Progress {
        done: usize,
        total: usize,
        title: String,
    },
    Finished {
        ok: usize,
        failed: usize,
        dir: PathBuf,
        error: String,
    },
}

pub struct HiFiApp {
    engine: PlaybackEngine,
    library: Library,
    dsp: DspSettings,
    query: String,
    selected: Option<usize>,
    /// Library rows marked for a multi-track convert. Ctrl or Shift adds to it.
    marked: BTreeSet<usize>,
    mark_anchor: Option<usize>,
    cue_marked: BTreeSet<usize>,
    cue_mark_anchor: Option<usize>,
    convert_open: bool,
    convert_jobs: Vec<crate::transcode::ConvertSource>,
    convert_format: crate::transcode::ConvertFormat,
    /// 0 keeps the source sample rate.
    convert_rate: u32,
    /// 0 keeps the source channels.
    convert_channels: u8,
    convert_bits: u8,
    convert_bitrate: u16,
    convert_dir: Option<PathBuf>,
    convert_rx: Option<mpsc::Receiver<ConvertMsg>>,
    last_snap_path: Option<PathBuf>,
    /// Previous-frame gapless_armed — falling edge re-primes after a seamless swap.
    prev_gapless_armed: bool,
    shuffle: bool,
    mode: PlaybackMode,
    ab_a: Option<f64>,
    ab_b: Option<f64>,
    status_line: String,
    prefer_exclusive: bool,
    /// Bit-perfect direct output (exclusive + bypass DSP).
    direct: bool,
    cast_target: Option<crate::cast::CastTarget>,
    /// Saved listening setups. The track library is not part of a profile.
    profiles: Vec<persist::ListenProfile>,
    active_profile: String,
    profile_draft: String,
    /// Open CUE sheet. Session only; leaving this view drops it.
    cue: Option<cue::CueSheet>,
    cue_index: Option<usize>,
    /// After LoadAndPlay, seek here once the file has a duration. Does not pause.
    cue_seek: Option<(PathBuf, f64)>,
    /// Per-cue-track favorite ratings persisted in AppState.
    cue_ratings: HashMap<String, u8>,
    /// When false, hide lyrics panel so wave/VU can expand.
    show_lyrics: bool,
    /// Help window with usage and the detailed settings explanation.
    /// Spectrogram vs pitch contour in the lyrics-off meter slot.
    viz_mode: VizModePersist,
    /// Shared spectrogram / spectrum ceiling. Auto follows Nyquist.
    spec_range: SpecRangePersist,
    /// Pitch-plot floor (50–100 Hz) and ceiling (500–3500 Hz).
    f0_min_hz: f32,
    f0_max_hz: f32,
    /// Staff-view pitch range, chosen by the active voice preset.
    staff_min_hz: f32,
    staff_max_hz: f32,
    /// Show note names for every confirmed note in the Staff view.
    staff_notes: bool,
    /// Staff vibrato level: 0 off through 13, the previous strongest setting.
    staff_vibrato_level: u8,
    /// Numbered-notation labels plus estimated key in the Staff view.
    staff_jianpu: bool,
    /// Manual jianpu key override; None = use the automatic estimate.
    staff_key_override_pc: Option<u8>,
    staff_key_override_minor: bool,
    /// Printed staff: seconds on each continuous row, 5–20.
    score_export_secs: u8,
    /// Printed row height. 100 is one quarter of the previous row.
    score_export_height: u16,
    /// Staff HTML export font size. None follows the default for the row count.
    score_export_font: Option<f32>,
    /// Time-scale font size. None follows two sizes under the note-name default.
    score_export_time_font: Option<f32>,
    /// Lyric font size on the exported staff. None keeps the default of 11.
    score_export_lyric_font: Option<f32>,
    /// Dashed ledger lines above the five solid staff lines, 0–4.
    staff_ledger_above: u8,
    /// Dashed ledger lines below the five solid staff lines, 0–4.
    staff_ledger_below: u8,
    /// Draw aligned lyrics under the staff.
    staff_lyrics: bool,
    /// Draw pinyin and tone under staff lyrics.
    staff_pinyin_tone: bool,
    /// Accumulated pitch-class histogram and key estimate for the current track.
    key_track: Option<PathBuf>,
    key_pages: HashSet<u64>,
    key_hist: [f32; 12],
    key_frames: u32,
    key_estimate: Option<crate::engine::pitch::KeyEstimate>,
    /// Lyrics key of the track whose score sidecar is loaded.
    score_track: Option<String>,
    score_path: Option<PathBuf>,
    score: Option<ScoreFile>,
    score_selected: Option<usize>,
    score_job: Option<mpsc::Receiver<Result<(String, ScoreFile), String>>>,
    score_status: String,
    align_path: Option<PathBuf>,
    align: Option<AlignFile>,
    /// Stem cache can appear after the track opens; scan again once it does.
    align_checked: bool,
    aligner: align::AlignSettings,
    align_job: Option<align::RunningAlign>,
    /// One-click SOFA installer (reuse venv, download code + Mandarin model).
    sofa_installer: Option<align::SofaInstaller>,
    sofa_install_dialog: bool,
    sofa_install_gpu: bool,
    sofa_install_gpu_avail: bool,
    /// Start the pending alignment right after the SOFA installer succeeds.
    pending_sofa_align: bool,
    /// Measured content widths of the bottom transport/mode rows (next-frame
    /// centering without relying on guessed text widths).
    transport_row_w: f32,
    modes_row_w: f32,
    /// Play only the 4 s page currently drawn in the time plot, then pause.
    page_play: Option<PagePlay>,
    /// Track was not loaded yet when the 4 s play button was pressed.
    page_play_pending: bool,
    /// Seconds shown in the time plot. Wheel over the plot changes this.
    view_secs: f64,
    /// Free view start after a mouse-centered zoom. `None` follows the playhead page.
    view_start: Option<f64>,
    /// When true, playback may shift the free view after the playhead leaves it.
    view_follow: bool,
    /// Selected time range on the plot, in file seconds.
    viz_sel: Option<(f64, f64)>,
    /// Drag anchor while selecting a range, in file seconds.
    viz_drag_from: Option<f64>,
    /// Staff is also shown in its own resizable window.
    staff_popout: bool,
    /// Apply the opening size once; later frames leave the user's resize alone.
    staff_popout_place: bool,
    staff_popout_w: f32,
    staff_popout_h: f32,
    /// Last staff plot height in the main window.
    staff_view_h: f32,
    /// Track-relative ranges whose pitch curve was deleted before a score existed.
    pitch_cuts: Vec<(f64, f64)>,
    /// Pitch-extraction settings sent to the engine (拾韵 tab).
    pitch_params: PitchParams,
    /// Vocal separation preferences and the running job (background Demucs).
    separator: SepSettings,
    sep_job: Option<separate::RunningSep>,
    /// DSD→PCM conversion running in the background before separation starts.
    sep_convert_rx: Option<mpsc::Receiver<Result<(PathBuf, PathBuf), String>>>,
    /// Whether the app venv sees CUDA (checked once in the background).
    sep_gpu: Option<bool>,
    sep_gpu_rx: Option<mpsc::Receiver<bool>>,
    /// One-click environment installer (venv + Demucs + optional CUDA torch).
    installer: Option<separate::Installer>,
    install_dialog: bool,
    install_gpu: bool,
    install_gpu_avail: bool,
    /// Start the pending separation right after the installer succeeds.
    pending_separate: bool,
    /// Background "vocals + original high band" render.
    hf_mix_rx: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    /// Background render of the pitch-shifted instrumental.
    shift_save_rx: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    /// Stems known for `sep_base`.
    sep_stems: Option<StemSet>,
    /// Background sidecar/cache stem lookup for the current track.
    stem_probe_rx: Option<mpsc::Receiver<(PathBuf, Option<StemSet>)>>,
    /// Original track the cached `sep_stems` were produced from.
    sep_base: Option<PathBuf>,
    /// Stem cache identity: equal to `sep_base` for a normal file or an ISO
    /// track; synthetic and per-track for a CUE image.
    sep_key: Option<PathBuf>,
    /// CUE track the current stems were generated for (if any).
    sep_cue_index: Option<usize>,
    sep_cue_start: f64,
    sep_cue_end: Option<f64>,
    /// Which source is playing right now (original mix / vocals / instrumental).
    stem_view: StemKind,
    /// Active lyric line font size in points (inactive ≈ size − 2).
    lyrics_font_size: f32,
    /// Last track path (kept for persist / resume).
    last_track_path: Option<PathBuf>,
    /// Last playback position in seconds.
    last_position_secs: f64,
    /// If set, seek here and pause once that file is loaded.
    /// Startup leaves this empty so the player stays stopped.
    resume_pending: Option<(PathBuf, f64)>,
    /// Position last written via throttled persist (avoid rewriting every frame).
    last_pos_persist_secs: f64,
    /// DSD playback: PCM convert (default) or DoP bit-perfect exclusive.
    dsd_mode: crate::engine::dsd_out::DsdOutputMode,
    #[allow(dead_code)]
    exclusive_note_raw: String,
    exclusive_probe_rx: Option<mpsc::Receiver<String>>,
    advance_armed: bool,
    lang: Lang,
    font_status: String,
    font_load_rx: Option<FontLoadRx>,
    /// Cached ASIO registry / cpal device names (settings panel; avoid per-frame enum).
    asio_cache: Option<(Vec<String>, Vec<crate::engine::dsd_out::AsioDriverInfo>)>,
    /// Empty follows the OS default render endpoint. Persisted.
    /// A newly connected Bluetooth speaker updates this; other plug events do not.
    output_device: String,
    output_dev_names: Option<Vec<String>>,
    output_dev_rx: Option<mpsc::Receiver<Vec<String>>>,
    seen_endpoint_gen: u64,
    seen_adopt_gen: u64,
    /// Background library prune (drop missing files without blocking startup).
    library_prune_rx: Option<mpsc::Receiver<Library>>,
    /// Background metadata probe: track index → duration/sample-rate/channels.
    duration_probe_rx: mpsc::Receiver<(usize, crate::engine::decoder::ProbeInfo)>,
    duration_probe_tx: mpsc::Sender<(usize, crate::engine::decoder::ProbeInfo)>,
    duration_probe_inflight: HashSet<usize>,
    /// Library sidebar filter: all / favorites / folder / session playlist.
    lib_filter: LibFilter,
    /// Library indices parallel to `LibFilter::Playlist.paths`. Rebuilt when stale.
    playlist_rows: Vec<usize>,
    /// Upcoming tracks played before the visible list. Session only.
    play_queue: PlayQueue,
    /// Set when `play_next` already popped the queue, so the following
    /// path-change does not pop the new front as well.
    skip_queue_pop: bool,
    /// `last_engine_cmd` at the moment `skip_queue_pop` was set.
    skip_anchor_cmd: String,
    /// Previous frame's `PlayerSnapshot::last_cmd`.
    last_engine_cmd: String,
    sleep: SleepPlan,
    /// Force-open folder-tree ancestors of this path (resume / reveal).
    folder_reveal: Option<PathBuf>,
    /// Scroll the library pane so the selected folder row is visible (once).
    scroll_lib_to_folder: bool,
    /// Scroll the track list to the selected row. Counts down across frames.
    scroll_track_frames: u8,
    /// Keep trying expand/scroll for a few frames (layout may need a pass).
    folder_reveal_frames: u8,
    cover_textures: HashMap<PathBuf, egui::TextureHandle>,
    /// App mark (E logo) — used on macOS where the title bar is traffic lights only.
    app_logo: Option<egui::TextureHandle>,
    /// Tracks (audio paths) already probed with no art found.
    cover_miss: HashSet<PathBuf>,
    /// Cover paths already handed to the UI. Avoids repeated network-share
    /// stats (a stalled share used to freeze the window).
    cover_checked: HashSet<PathBuf>,
    /// Image paths that failed to decode.
    cover_decode_miss: HashSet<PathBuf>,
    cover_resolve_inflight: HashSet<PathBuf>,
    cover_decode_inflight: HashSet<PathBuf>,
    cover_resolve_rx: mpsc::Receiver<CoverResolveMsg>,
    cover_resolve_tx: mpsc::Sender<CoverResolveMsg>,
    cover_decode_rx: mpsc::Receiver<CoverDecodeMsg>,
    cover_decode_tx: mpsc::Sender<CoverDecodeMsg>,
    /// Pending decoded images waiting to become textures.
    cover_decoded: HashMap<PathBuf, egui::ColorImage>,
    right_tab: RightTab,
    pub(crate) theme_id: ThemeId,
    /// Active EQ preset key (`flat` / `bass` / …); `None` if bands were edited manually.
    eq_preset: Option<&'static str>,
    /// Persist library/prefs after next meaningful mutation (debounced via flag).
    persist_dirty: bool,
    /// Two-click guard for the destructive "clear library" button.
    confirm_clear_library: bool,
    library_save_rx: Option<mpsc::Receiver<Result<(), String>>>,
    library_save_after: Option<Instant>,
    library_dirty_since: Option<Instant>,
    /// Cached playlist indices for the current query and library filter.
    visible_rows: Vec<usize>,
    list_cache_valid: bool,
    list_cache_gen: u64,
    list_cache_query: String,
    list_cache_filter: LibFilter,
    /// Lowercased search text, parallel to `library.tracks`. Built on the first search.
    search_blobs: Vec<String>,
    search_blob_gen: u64,
    folder_tree_view: Vec<FolderNode>,
    /// `u64::MAX` until the first build, so an empty library still caches once.
    folder_tree_gen: u64,
    /// Last folder chosen in the library tree. Kept while a CUE view replaces the folder filter.
    lib_tree_sel: Option<PathBuf>,
    /// Pointer was over the library folder tree on the previous frame.
    library_hover: bool,
    library_nav: Option<LibraryNav>,
    /// Next index into the visible list for duration / ReplayGain probes.
    probe_cursor: usize,
    lyrics: LyricsDoc,
    lyrics_key: Option<String>,
    /// Metadata for the current lookup; CUE tracks use the sheet's title,
    /// performer, album, and range instead of the image's library row.
    lyrics_query: Option<lyrics::LyricsQuery>,
    /// Audio/container file used for the local `.lrc` check.
    lyrics_local_path: Option<PathBuf>,
    /// The loaded lyric's timestamps are relative to this track, not to the
    /// whole CUE image.
    lyrics_track_relative: bool,
    /// Selected lyric source for the current track.
    lyrics_pick: LyricsPick,
    /// Lookup generation: stale local/network results must not replace a
    /// newer manual source selection.
    lyrics_seq: u64,
    lyrics_status: String,
    /// Current track lyrics timeline offset (secs). + = earlier, − = later.
    lyrics_offset_secs: f64,
    /// Persisted offsets keyed by `lyrics::track_key`.
    lyrics_offsets: HashMap<String, f64>,
    /// True until a duration-aware online lookup has been issued (or local hit).
    lyrics_need_duration_retry: bool,
    lyrics_rx: mpsc::Receiver<LyricsMsg>,
    lyrics_tx: mpsc::Sender<LyricsMsg>,
    /// UPnP / DLNA discovery results (settings panel).
    upnp_devices: Vec<crate::network::UpnpDevice>,
    chromecast_devices: Vec<crate::cast::ChromecastDevice>,
    upnp_status: String,
    upnp_scanning: bool,
    upnp_rx: Option<
        mpsc::Receiver<
            Result<(Vec<crate::network::UpnpDevice>, Vec<crate::cast::ChromecastDevice>), String>,
        >,
    >,
    upnp_cd: Option<crate::network::ContentDirectory>,
    upnp_browse_id: String,
    upnp_browse_stack: Vec<String>,
    upnp_entries: Vec<crate::network::DidlEntry>,
    upnp_browse_busy: bool,
    upnp_browse_rx: Option<mpsc::Receiver<Result<UpnpBrowseMsg, String>>>,
    /// OS media keys / Now Playing (SMTC / Control Center).
    os_media: OsMedia,
    /// Notification area. Close hides the window while this icon is up.
    #[cfg(target_os = "windows")]
    tray: crate::tray::Tray,
    /// Tray menu 退出: the next close request ends the process.
    #[cfg(target_os = "windows")]
    tray_quit: bool,
}

enum UpnpBrowseMsg {
    Resolved {
        cd: crate::network::ContentDirectory,
        entries: Vec<crate::network::DidlEntry>,
    },
    Entries(Vec<crate::network::DidlEntry>),
    CachedPlay {
        path: PathBuf,
        title: String,
    },
}

impl HiFiApp {
    /// Help lives in the right panel as its own tab: no floating window to close.
    fn draw_help_panel(&mut self, ui: &mut egui::Ui) {
        let en = self.lang == Lang::En;
        egui::ScrollArea::vertical().show(ui, |ui| {
            let sections: &[(&str, &[&str])] = if en {
                &[
                    (
                        "Play and transport",
                        &[
                            "Click a track to select it. Double-click to play.",
                            "Space: play or pause. S: stop. N / P: next or previous track.",
                            "← / →: seek. Hold Shift for a larger step. J / L: fine seek.",
                            "↑ / ↓ or = / -: volume.",
                            "⏮ / ⏭: previous or next track. ⏹: stop.",
                            "⏪ / ⏩: back or forward 10 seconds. Right-click those buttons to turn to the previous or next page.",
                            "Page plays the time range on screen, then stops. Click again to play it again.",
                            "After a range is selected, Page becomes Sel and plays only that range.",
                            "Fit shows only the selected time range.",
                            "Slow / Fast change tempo without changing pitch. Right-click either button to return to 1.00×.",
                            "Closing the window hides CHIFI Studio in the tray and playback continues. Quit in the tray menu exits.",
                        ],
                    ),
                    (
                        "Time plot, selection and zoom",
                        &[
                            "The waveform, spectrogram, pitch and staff share one time window. The default span is 4 seconds.",
                            "Click the plot to seek.",
                            "Drag to select a time range. Right-click the waveform, spectrogram or pitch plot to clear the selection.",
                            "The wheel zooms around the mouse position. The span can go from 0.5 seconds up to 32 seconds.",
                            "When zoom-out is already at the limit, keep scrolling to bring earlier or later audio in from the side under the mouse.",
                            "Fit, the staff time row, and the staff right-click menu can show only the selection.",
                        ],
                    ),
                    (
                        "Library and folders",
                        &[
                            "Import a folder, or drop files and folders on the window.",
                            "Click selects a track. Double-click plays it. Ctrl or Shift selects more than one track.",
                            "While the pointer is over the library folders: Up and Down move the selection, Right expands a folder or enters the first child, Left collapses the folder or moves to the parent.",
                            "Search, Favorites, and right-click Remove from library are available. Removing a track does not delete the file.",
                            "Right-click a track to search Google for title + artist, or to search the album.",
                            "Open or save M3U / M3U8 from the top bar, or drop a playlist on the window. Saved lists use UTF-8; old ANSI M3U files can still be read.",
                            "Open or drop a CUE to list its tracks. A single-image album can pick up a neighbouring CUE automatically.",
                            "CUE tracks can be queued or played next. The whole album can be added to or removed from Favorites.",
                        ],
                    ),
                    (
                        "Convert audio",
                        &[
                            "Right-click one or more tracks and choose Convert audio.",
                            "Right-click a library folder to convert every audio file in that folder and its subfolders.",
                            "Choose FLAC, WAV, MP3, M4A or OGG, plus sample rate, channels, and bit depth or bitrate.",
                            "Keep original leaves the source sample rate or channel count unchanged.",
                            "Output files are named from the playlist artist and title. A number is added if that name already exists.",
                            "CUE tracks are cut to their own range. SACD tracks are decoded by the player, then converted.",
                            "Conversion needs ffmpeg. Install ffmpeg, or set the FFMPEG environment variable.",
                        ],
                    ),
                    (
                        "Queue and sleep",
                        &[
                            "Right-click a track to add it to the queue or play it next.",
                            "The Queue tab lasts for this session only.",
                            "Sleep can pause after 15, 30, 45, 60 or 90 minutes, or after the current track.",
                        ],
                    ),
                    (
                        "Output and formats",
                        &[
                            "The output device in Settings is remembered. An empty choice follows the system default.",
                            "Bluetooth speakers always use shared mode.",
                            "Prefer WASAPI Exclusive tries the file sample rate, then falls back to shared mode if the device refuses.",
                            "DoP sends stereo DSD as marked PCM over exclusive WASAPI. An SDK build can also use native ASIO 1-bit.",
                            "DoP and ASIO bypass the player EQ and software volume. Use the DAC or amplifier volume.",
                            "Direct bit-perfect output needs exclusive non-DSD playback and skips EQ, volume and the limiter.",
                            "If neither DSD path is available, DSD is decoded to PCM. Multichannel audio is downmixed to stereo.",
                            "Played directly: MP3, FLAC, WAV, OGG/Opus, M4A/AAC, AIFF, DSF, DFF and SACD ISO.",
                            "WMA, WavPack, APE, TTA, Musepack and similar files are converted once to a cached WAV with ffmpeg.",
                        ],
                    ),
                    (
                        "Waveform, spectrogram and spectrum",
                        &[
                            "With lyrics off, the centre panel shows Spectrogram, Pitch or Staff.",
                            "Spectrogram and Pitch share the time window with the waveform.",
                            "Staff mode drops the waveform row and gives that height to the staff.",
                            "The spectrogram and spectrum default to the file Nyquist: 48 kHz for 96 kHz audio, 96 kHz for 192 kHz audio.",
                            "Frequency range under Spectrogram can stay on Auto, or use 20 / 24 / 48 / 96 kHz. A manual ceiling crops both plots and never goes past the file Nyquist.",
                            "Direct DSD hides these graphs and gives the space to lyrics.",
                            "For 1-bit DSD, the waveform is drawn from stream density and cached per file.",
                        ],
                    ),
                    (
                        "Staff pitch band",
                        &[
                            "Staff draws the vocal fundamental as absolute pitch against time. It is a pitch band, not a rhythmic score.",
                            "It is intended for one voice or a solo instrument. The Vocals source in Shiyun is the cleanest input.",
                            "Pitch is quantized to the nearest semitone. A new note must hold for 3 frames before the band switches.",
                            "When a key is known, the key signature is written after the clef. Only notes outside that key get an accidental.",
                            "Note names shows the full name of each confirmed note. Solfège uses numbered 1–7 and shows 1=X or 6=X.",
                            "If the estimated key is wrong, choose a tonic in Key and tick Minor. Auto returns to the estimate. A manual key is saved per track.",
                            "Vibrato runs from 0 to 13. 0 is off, and 13 is the previous strongest setting. Each step changes the smoothing window by one frame.",
                            "Above and Below choose 0 to 4 ledger lines separately.",
                            "Right-click the staff to open it in a separate window. The height stays the same, the width starts at 75% of the screen, and the window can be resized.",
                            "After selecting a range on the staff, right-click to delete the pitch curve in that range, show only the selection, or clear the selection.",
                            "After an alignment is loaded, each character is drawn under the staff at its aligned time. A character held across several notes gets a continuation line. Pinyin with tone numbers, such as xiao3, can be shown as well.",
                        ],
                    ),
                    (
                        "Save and export a score",
                        &[
                            "Save score analyzes the whole track and writes pitch, notes and key beside the audio. When a vocal stem exists, it analyzes pure vocals.wav.",
                            "The next open loads that score. Click a note to move it down a semitone, up a semitone, or restore the detected pitch.",
                            "Import alignment reads a Praat TextGrid or align.json. Empty intervals and SP/AP are skipped.",
                            "Align lyrics force-aligns the current lyrics to pure vocals and writes align.json plus a TextGrid. Separate vocals first. If SOFA is missing, Install / repair SOFA downloads the code and the Mandarin singing model. It reuses the separation environment, and keeps an existing CUDA PyTorch.",
                            "Export study data writes per-syllable CSV, JSON and TextGrid beside the audio. It needs a saved score and an alignment.",
                            "Export staff writes a white page with black ink beside the audio and opens it in the browser.",
                            "Each exported row is 5 to 20 seconds. Row height, note size, time-scale size and lyric size can be adjusted separately. Lyric size defaults to 11.",
                            "The exported page can hide note names, hide solfège, or hide both.",
                        ],
                    ),
                    (
                        "Pitch extraction",
                        &[
                            "Shiyun → Pitch extraction sets the analysis window, voicing threshold, smoothing and octave checks.",
                            "Male, Female, Child, Bel canto, Opera and Wide range presets set the search range and the staff display range together.",
                            "Wide range uses 50–4000 Hz, including very high whistle notes.",
                            "The playhead readout shows Hz, the nearest note and cents.",
                        ],
                    ),
                    (
                        "Shiyun vocal separation",
                        &[
                            "In Shiyun, Separate this track runs Demucs in the background.",
                            "If no local environment exists, Install / repair creates a venv in the app data folder and installs Demucs and PyTorch.",
                            "Models: htdemucs, htdemucs_ft, htdemucs_6s, mdx_extra, mdx_extra_q.",
                            "When separation finishes, switch Mix / Vocals / Instrumental at the same playback position.",
                            "Transpose raises or lowers pitch by semitones and keeps the tempo. Use it on the separated instrumental when you want the backing track in another key. Range is −12 to +12. Reset returns to the original pitch. DSD passthrough does not apply this shift.",
                            "Save instrumental as writes the shifted backing track as a WAV. The file keeps the original tempo.",
                            "Long CUE or SACD files separate only the current track. DSD is converted to 44.1 kHz PCM first.",
                            "Vocals with original highs mixes the original sound above the crossover back into the vocal stem. Remix applies a new cutoff or amount without running Demucs again.",
                            "Export vocals copies the result as “name - vocals.wav”.",
                        ],
                    ),
                    (
                        "Lyrics",
                        &[
                            "Timed lyrics highlight line by line. Enhanced LRC with word times highlights the current word.",
                            "Automatic search checks local LRC, LRCLIB, NetEase, QQ Music, Kugou, Kuwo and lyrics.ovh.",
                            "Right-click the lyrics to choose a source. A successful search is saved beside the audio as LRC.",
                            "If no lyrics are found, the lyric area shows the current output sample rate.",
                            "±0.5 s shifts the timing; right-click those buttons for ±0.1 s. A− / A+ sets the font size from 12 to 36.",
                        ],
                    ),
                    (
                        "Network, profiles and data",
                        &[
                            "Network / UPnP scans for UPnP renderers and Chromecast, and can browse UPnP media servers.",
                            "Local PCM tracks can be cast. DSD and SACD stay on this machine. If a device asks for authentication, playback stays local.",
                            "Settings can save up to 24 listening profiles: volume, EQ, output device, exclusive mode and DSD mode.",
                            "Themes are in Settings. The Chinese / English switch is next to Help.",
                            "Windows data stays in %APPDATA%\\HiFiPlayer. macOS data stays in ~/Library/Application Support/HiFiPlayer.",
                            "Import library under Settings → Library merges an old library.json, backup or recovery file without rescanning.",
                        ],
                    ),
                ]
            } else {
                &[
                    (
                        "播放与走带",
                        &[
                            "单击曲目只选中，双击才播放。",
                            "空格：播放或暂停。S：停止。N / P：下一首或上一首。",
                            "← / →：快退或快进。按住 Shift 加大步长。J / L：微调。",
                            "↑ / ↓ 或 = / -：音量。",
                            "⏮ / ⏭：上一首或下一首。⏹：停止。",
                            "⏪ / ⏩：后退或前进 10 秒。右键这两个按钮翻到上一页或下一页。",
                            "「此页」播放界面上的这一段时间，播完停止。再点一次会再播放。",
                            "拖出选区后，「此页」变为「选」，只播放选中部分。",
                            "「选区」只显示选中的时间区域。",
                            "「慢 / 快」变速不变调。右键这两个按钮回到 1.00×。",
                            "关闭窗口会把 CHIFI Studio 收进托盘并继续播放。托盘菜单里的「退出」才结束程序。",
                        ],
                    ),
                    (
                        "时间图、选区与缩放",
                        &[
                            "波形、声谱、音高和五线谱共用同一段时间窗口。默认显示 4 秒。",
                            "单击时间图跳转到该位置。",
                            "拖动可选中一段时间。在波形、声谱或音高图上右键可清除选区。",
                            "滚轮以鼠标所在位置为中心缩放。显示范围从 0.5 秒到 32 秒。",
                            "缩小已经到极限时，继续滚动会让更早或更晚的声音从鼠标所在的一侧进入显示区。",
                            "「选区」、五线谱时间行，以及五线谱右键菜单，都可以只显示选中区域。",
                        ],
                    ),
                    (
                        "资料库与文件夹",
                        &[
                            "导入文件夹，或把文件和文件夹拖进窗口。",
                            "单击选中曲目，双击播放。Ctrl 或 Shift 可多选。",
                            "指针在资料库文件夹上时：上下键移动选中，右键打开折叠或进入第一个子文件夹，左键收起；已经收起时回到上一级。",
                            "可以搜索、加入最爱。右键「从曲库移除」不会删除文件。",
                            "右键曲目可用「标题+艺人」做 Google 检索，也可检索专辑。",
                            "顶栏可打开或保存 M3U / M3U8，也可把列表拖进窗口。保存使用 UTF-8，旧的 ANSI M3U 仍可读取。",
                            "打开或拖入 CUE 会列出分轨。没有自动分轨的单镜像专辑会读取同目录的 CUE。",
                            "CUE 分轨可加入队列或下一首播放。整张专辑可加入或取消最爱。",
                        ],
                    ),
                    (
                        "转换音频",
                        &[
                            "右键一首或多首曲目，选择「转换音频」。",
                            "在资料库里右键文件夹，可转换该文件夹及子文件夹中的全部音频。",
                            "可选 FLAC、WAV、MP3、M4A、OGG，以及采样率、声道、位深或码率。",
                            "「保持原样」表示不改源文件的采样率或声道数。",
                            "输出文件名使用播放列表里的艺人和标题。重名时自动加上序号。",
                            "CUE 分轨按各自起止时间切开。SACD 分轨先由本程序解码，再转换。",
                            "转换需要 ffmpeg。请安装 ffmpeg，或设置环境变量 FFMPEG。",
                        ],
                    ),
                    (
                        "队列与睡眠",
                        &[
                            "右键曲目可「加入队列」或「下一首播放」。",
                            "「队列」页只在本次运行有效。",
                            "睡眠定时可在 15、30、45、60、90 分钟后暂停，或在本曲结束后暂停。",
                        ],
                    ),
                    (
                        "输出与格式",
                        &[
                            "设置里的输出设备会被记住。留空时跟随系统默认设备。",
                            "蓝牙音箱只用共享模式。",
                            "「优先 WASAPI 独占」先按文件采样率打开，设备不接受时退回共享模式。",
                            "DoP 把立体声 DSD 封装成带标记的 PCM，经 WASAPI 独占送出。用 SDK 编译的版本还可走 ASIO 原生 1-bit。",
                            "DoP 和 ASIO 会旁路本程序的均衡和软件音量，请用解码器或功放调节音量。",
                            "直出要求独占且不是 DSD，并跳过均衡、音量和限幅。",
                            "两条 DSD 路径都不可用时，DSD 会解码成 PCM。多声道会下混成立体声。",
                            "可直接播放：MP3、FLAC、WAV、OGG/Opus、M4A/AAC、AIFF、DSF、DFF 和 SACD ISO。",
                            "WMA、WavPack、APE、TTA、Musepack 等格式会用 ffmpeg 转成缓存 WAV，只转一次。",
                        ],
                    ),
                    (
                        "波形、声谱与频谱",
                        &[
                            "关闭歌词时，中间显示声谱、音高或五线谱。",
                            "声谱和音高与波形共用同一段时间窗口。",
                            "五线谱模式会去掉波形行，把高度让给谱表。",
                            "声谱和频谱默认显示到文件的奈奎斯特频率：96 kHz 曲目到 48 kHz，192 kHz 曲目到 96 kHz。",
                            "「声谱」下的频率范围可选自动，或 20 / 24 / 48 / 96 kHz。手动上限同时裁切两张图，且不会超过文件本身的奈奎斯特频率。",
                            "直推 DSD 时收起这些图，把空间留给歌词。",
                            "1-bit DSD 的波形由码流密度画出，并按文件缓存。",
                        ],
                    ),
                    (
                        "五线谱音高带",
                        &[
                            "五线谱把人声基频按绝对音高随时间画出来。它是音高带，不是带节奏的乐谱。",
                            "适合单声部人声或独奏。在拾韵里切到人声轨，结果最干净。",
                            "音高量化到最近的半音。新音高要连续保持 3 帧才切换。",
                            "有调性时，调号写在谱号后面。只有调外的音才标升降号。",
                            "「音名」显示每个确定音的完整音名。「唱名」改用数字 1–7，并显示 1=X 或 6=X。",
                            "估计调性不对时，在「调性」里指定主音并勾选「小调」。选「自动」恢复估计。手动调性按曲目保存。",
                            "「颤音」从 0 调到 13。0 为关，13 为原来的最强档。每一档把平滑窗口加减 1 帧。",
                            "「上加线」「下加线」可分别选择 0 到 4 条。",
                            "右键五线谱可单独窗口显示。高度保持不变，宽度先到屏幕的 75%，之后可以调整宽高。",
                            "在五线谱上拖出选区后，右键可删除该区域的音高曲线、只显示选中区域，或清除选区。",
                            "读入对齐后，五线谱下方按时间显示每个字。一字多音时字后画延音线。也可再显示拼音和声调，例如 xiao3。",
                        ],
                    ),
                    (
                        "保存与导出曲谱",
                        &[
                            "「保存曲谱」分析整首，把音高、音符和调性写到音频旁边。有分离人声时，按纯人声 vocals.wav 分析。",
                            "下次打开会读回这份曲谱。点某个音，可降半音、升半音或恢复原音。",
                            "「导入对齐」读取 Praat TextGrid 或 align.json。空区间和 SP/AP 会跳过。",
                            "「SOFA 对齐歌词」用纯人声和当前歌词做强制对齐，生成 align.json 和 TextGrid。需要先分离人声。尚未安装时，「安装 / 修复 SOFA」会下载 SOFA 和普通话歌唱模型，并复用已有的分离环境；已有 CUDA 版 PyTorch 时直接用 GPU。",
                            "「导出研究数据」按音节写出 CSV、JSON 和 TextGrid，写到音频旁边。需要已保存的曲谱和对齐。",
                            "「导出五线谱」在音频旁边写出白底黑字的页面，并用浏览器打开。",
                            "导出的每一行是 5 到 20 秒。行高、音名字号、时间刻度字号和歌词字号都可以分开调。歌词字号默认 11。",
                            "导出页可以不显示音名、不显示唱名，或两个都不显示。",
                        ],
                    ),
                    (
                        "音高提取",
                        &[
                            "「拾韵 → 音高提取」可调分析窗、浊音置信度、平滑和八度纠正。",
                            "男声、女声、童声、美声、戏曲、宽域预设会同时设好搜索范围和五线谱显示范围。",
                            "宽域为 50–4000 Hz，包含很高的海豚音。",
                            "播放头读数显示 Hz、最近音名和音分。",
                        ],
                    ),
                    (
                        "拾韵 · 人声分离",
                        &[
                            "在「拾韵」页点「分离当前曲目」，Demucs 在后台运行。",
                            "没有本地环境时，「安装 / 修复分离环境」会在应用数据目录建立 venv，并安装 Demucs 和 PyTorch。",
                            "模型：htdemucs、htdemucs_ft、htdemucs_6s、mdx_extra、mdx_extra_q。",
                            "分离完成后，可在同一播放位置切换原曲、人声、伴奏。",
                            "「变调」按半音升降音高，速度不变。分离出伴奏后，可用它把伴奏改到别的调。范围是 −12 到 +12。「归零」回到原调。DSD 直出时不做变调。",
                            "「伴奏另存为」把当前变调后的伴奏保存为 WAV，速度与原伴奏相同。",
                            "CUE 或 SACD 长文件只分离当前曲目。DSD 会先转成 44.1 kHz PCM。",
                            "「人声含原曲高频」把分频点以上的原曲叠回人声。改分频点或混合量后点「重新混合」，不用重跑 Demucs。",
                            "「导出人声」复制为「曲名 - vocals.wav」。",
                        ],
                    ),
                    (
                        "歌词",
                        &[
                            "带时间的歌词逐行高亮。带逐词时间的增强 LRC 会高亮当前词。",
                            "自动模式会查本地 LRC、LRCLIB、网易云、QQ 音乐、酷狗、酷我和 lyrics.ovh。",
                            "右键歌词可指定来源。查找成功后会在音频旁边保存为 LRC。",
                            "找不到歌词时，歌词区显示当前输出采样率。",
                            "±0.5 秒调整时间轴，右键这两个按钮则是 ±0.1 秒。A− / A+ 把字号调到 12–36。",
                        ],
                    ),
                    (
                        "网络、配置与数据",
                        &[
                            "「网络 / UPnP」扫描 UPnP 渲染器和 Chromecast，也可浏览 UPnP 媒体服务器。",
                            "本机普通音频可以推送。DSD 和 SACD 留在本机播放。对方要求认证时，改在本机播放。",
                            "设置里最多可保存 24 个收听配置：音量、均衡、输出设备、独占和 DSD 方式。",
                            "主题在设置里。中英文切换在「帮助」旁边。",
                            "Windows 数据仍在 %APPDATA%\\HiFiPlayer。macOS 数据仍在 ~/Library/Application Support/HiFiPlayer。",
                            "「设置 → 资料库」里的「导入曲库」可合并旧的 library.json、备份或恢复文件，不必重新扫描。",
                        ],
                    ),
                ]
            };
            for (title, items) in sections {
                ui.label(
                    egui::RichText::new(*title)
                        .color(theme::TEXT_BRIGHT())
                        .strong()
                        .size(theme::palette().heading_pt),
                );
                ui.add_space(2.0);
                for item in *items {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("·")
                                .color(theme::ACCENT())
                                .size(theme::palette().body_pt),
                        );
                        ui.label(
                            egui::RichText::new(*item)
                                .color(theme::TEXT_DIM())
                                .size(theme::palette().body_pt - 1.0),
                        );
                    });
                }
                ui.add_space(10.0);
            }
        });
    }

    pub fn new(engine: PlaybackEngine, font_name: Option<String>) -> Self {

        let saved = persist::load();
        let lang = saved
            .as_ref()
            .map(|s| Lang::from(s.lang))
            .unwrap_or(Lang::Zh);
        // Start the icon before the library load so Close can hide once the window paints.
        #[cfg(target_os = "windows")]
        let tray = crate::tray::Tray::start(lang == Lang::Zh);
        let theme_id = saved
            .as_ref()
            .map(|s| ThemeId::from(s.theme))
            .unwrap_or(ThemeId::Black);
        let output_device = saved
            .as_ref()
            .map(|s| s.output_device.trim().to_string())
            .unwrap_or_default();
        let prefer_exclusive = saved.as_ref().map(|s| s.prefer_exclusive).unwrap_or(true);
        let direct = saved.as_ref().map(|s| s.direct).unwrap_or(false);
        let spec_range = saved
            .as_ref()
            .map(|s| s.spec_range)
            .unwrap_or_default();
        let staff_notes = saved.as_ref().map(|s| s.staff_notes).unwrap_or(false);
        let staff_vibrato_level = saved
            .as_ref()
            .map(|s| {
                let raw = s.staff_vibrato_level.unwrap_or(if s.staff_vibrato_strong {
                    4
                } else if s.staff_vibrato {
                    1
                } else {
                    0
                });
                if s.staff_vibrato_scale == Some(crate::score::VibratoStrength::SCALE) {
                    raw.min(crate::score::VibratoStrength::MAX_LEVEL)
                } else {
                    crate::score::VibratoStrength::migrate_legacy(raw)
                }
            })
            .unwrap_or(0);
        let staff_jianpu = saved.as_ref().map(|s| s.staff_jianpu).unwrap_or(false);
        let legacy_cols = saved
            .as_ref()
            .map(|s| s.score_export_cols)
            .unwrap_or(2);
        let score_export_secs = score_export::clamp_row_secs(
            saved
                .as_ref()
                .and_then(|s| s.score_export_secs)
                .unwrap_or_else(|| score_export::row_secs_from_frames(legacy_cols)),
        );
        let score_export_height = score_export::clamp_row_height(
            saved
                .as_ref()
                .map(|s| s.score_export_height)
                .unwrap_or(100),
        );
        let score_export_font = saved
            .as_ref()
            .and_then(|s| s.score_export_font)
            .map(score_export::clamp_export_font);
        let score_export_time_font = saved
            .as_ref()
            .and_then(|s| s.score_export_time_font)
            .map(score_export::clamp_export_font);
        let score_export_lyric_font = saved
            .as_ref()
            .and_then(|s| s.score_export_lyric_font)
            .map(score_export::clamp_export_font);
        let staff_ledger = saved
            .as_ref()
            .map(|s| s.staff_ledger)
            .unwrap_or(2)
            .clamp(0, 4);
        let staff_ledger_above = saved
            .as_ref()
            .and_then(|s| s.staff_ledger_above)
            .unwrap_or(staff_ledger)
            .clamp(0, 4);
        let staff_ledger_below = saved
            .as_ref()
            .and_then(|s| s.staff_ledger_below)
            .unwrap_or(staff_ledger)
            .clamp(0, 4);
        let staff_lyrics = saved.as_ref().map(|s| s.staff_lyrics).unwrap_or(true);
        let staff_pinyin_tone = saved
            .as_ref()
            .map(|s| s.staff_pinyin_tone)
            .unwrap_or(false);
        let mut aligner = saved
            .as_ref()
            .map(|s| s.aligner.clone())
            .unwrap_or_default();
        aligner.discover();
        // Manual key is stored per track in the score sidecar, not as one global override.
        let staff_key_override_pc = None;
        let staff_key_override_minor = false;
        let f0_min_hz = saved
            .as_ref()
            .map(|s| s.f0_min_hz)
            .unwrap_or(crate::engine::pitch::F0_VIEW_MIN_DEFAULT)
            .clamp(30.0, 500.0);
        let f0_max_hz = saved
            .as_ref()
            .map(|s| s.f0_max_hz)
            .unwrap_or(crate::engine::pitch::F0_VIEW_MAX_DEFAULT)
            .clamp(500.0, 4000.0);
        let mut separator = saved
            .as_ref()
            .map(|s| s.separator.clone())
            .unwrap_or_default();
        // Older saves froze the plain `python` template before the local venv
        // existed; upgrade it in place so the app-local Demucs is picked up.
        if separator.cmd.trim() == separate::DEFAULT_CMD && separate::venv_python().is_some() {
            separator.cmd = separate::default_command();
        }
        // Templates saved before the model field worked hard-coded `-n htdemucs`.
        // Rewrite them so editing the model actually changes the run.
        if !separator.cmd.contains("{model}") && separator.cmd.contains("-n htdemucs") {
            separator.cmd = separator.cmd.replace("-n htdemucs", "-n {model}");
        }
        // Repair a truncated model name (e.g. "htdemuc") saved by an older build.
        separator.model = separate::normalize_model(&separator.model);
        let mut pitch_params = saved.as_ref().map(|s| s.pitch).unwrap_or_default();
        pitch_params.f_min = f0_min_hz;
        pitch_params.f_max = f0_max_hz;
        let mut staff_min_hz = saved.as_ref().map(|s| s.staff_min_hz).unwrap_or(0.0);
        let mut staff_max_hz = saved.as_ref().map(|s| s.staff_max_hz).unwrap_or(0.0);
        if !(staff_min_hz.is_finite()
            && staff_max_hz.is_finite()
            && staff_min_hz > 0.0
            && staff_max_hz > staff_min_hz)
        {
            if let Some((lo, hi)) = preset_staff_bounds(
                f0_min_hz,
                f0_max_hz,
                pitch_params.window_ms,
                pitch_params.min_conf,
            ) {
                staff_min_hz = lo;
                staff_max_hz = hi;
            } else {
                let (lo, hi) = compact_staff_bounds(f0_min_hz, f0_max_hz);
                staff_min_hz = lo;
                staff_max_hz = hi;
            }
        }
        staff_min_hz = staff_min_hz.clamp(30.0, 4000.0);
        staff_max_hz = staff_max_hz.clamp(30.0, 4000.0);
        if staff_max_hz <= staff_min_hz + 10.0 {
            staff_min_hz = f0_min_hz;
            staff_max_hz = f0_max_hz;
        }
        engine.send(EngineCommand::SetPitch(pitch_params));
        engine.send(EngineCommand::SetViewSecs(4.0));
        // One-shot CUDA probe for the Shiyun tab; torch import takes a few
        // seconds, so it must never run on the UI thread.
        let (gpu_tx, gpu_rx) = mpsc::channel::<bool>();
        let sep_gpu_rx = match separate::venv_python() {
            Some(py) => {
                let _ = std::thread::Builder::new()
                    .name("hifi-gpu-probe".into())
                    .spawn(move || {
                        let mut cmd = std::process::Command::new(&py);
                        cmd.args([
                            "-c",
                            "import torch,sys;sys.stdout.write('1' if torch.cuda.is_available() else '0')",
                        ]);
                        #[cfg(windows)]
                        {
                            use std::os::windows::process::CommandExt;
                            cmd.creation_flags(0x0800_0000);
                        }
                        let ok = cmd
                            .output()
                            .ok()
                            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
                            .unwrap_or(false);
                        let _ = gpu_tx.send(ok);
                    });
                Some(gpu_rx)
            }
            None => None,
        };
        let cast_target = saved
            .as_ref()
            .and_then(|s| crate::cast::parse_cast_target(&s.cast_target));
        let mut profiles = saved
            .as_ref()
            .map(|s| s.profiles.clone())
            .unwrap_or_default();
        profiles.truncate(24);
        let mut active_profile = saved
            .as_ref()
            .map(|s| s.active_profile.trim().to_string())
            .unwrap_or_default();
        if !profiles.iter().any(|p| p.name == active_profile) {
            active_profile.clear();
        }
        #[allow(unused_mut)]
        let (
            mut library,
            show_lyrics,
            viz_mode,
            lyrics_font_size,
            dsp,
            eq_preset,
            last_track_path,
            last_position_secs,
            mut dsd_mode,
            lyrics_offsets,
            cue_ratings,
        ) = match saved {
            Some(s) => (
                s.library,
                s.show_lyrics,
                s.viz_mode,
                s.lyrics_font_size.clamp(12.0, 36.0),
                s.dsp,
                s.eq_preset.as_deref().and_then(|k| match k {
                    "flat" => Some("flat"),
                    "bass" => Some("bass"),
                    "rock" => Some("rock"),
                    "vocal" => Some("vocal"),
                    "classical" => Some("classical"),
                    "jazz" => Some("jazz"),
                    "pop" => Some("pop"),
                    _ => None,
                }),
                s.last_track_path.map(PathBuf::from),
                s.last_position_secs.max(0.0),
                crate::engine::dsd_out::DsdOutputMode::from(s.dsd_mode),
                s.lyrics_offsets,
                s.cue_ratings,
            ),
            None => (
                Library::default(),
                true,
                VizModePersist::Spectrogram,
                15.0,
                DspSettings::default(),
                Some("flat"),
                None,
                0.0,
                crate::engine::dsd_out::DsdOutputMode::Pcm,
                HashMap::new(),
                HashMap::new(),
            ),
        };
        // Everyday builds have no ASIO host. A saved AsioNative mode stays selected
        // and plays stereo ISO as DoP 1-bit. An SDK build opens the Sony driver.
        let asio_stub_note = dsd_mode == crate::engine::dsd_out::DsdOutputMode::AsioNative
            && !crate::engine::asio_dsd::native_dsd_available();
        // DoP / WASAPI Exclusive are Windows-only; macOS/Linux always use PCM → CoreAudio/ALSA.
        #[cfg(not(windows))]
        {
            if dsd_mode != crate::engine::dsd_out::DsdOutputMode::Pcm {
                dsd_mode = crate::engine::dsd_out::DsdOutputMode::Pcm;
            }
        }
        // Re-sort with natural numeric order (older saves used lexicographic title order).
        library.sort_tracks();
        let tr = Tr::new(lang);
        let status_line = if asio_stub_note {
            tr.t("dsd_asio_stub")
        } else if library.tracks.is_empty() {
            tr.t("ready")
        } else {
            tr.tf("library_restored", library.tracks.len())
        };
        // WASAPI exclusive probe can hang for a long time on some ASIO/DAC stacks —
        // never do it on the UI thread before the first frame.
        let exclusive_probe_rx = {
            #[cfg(windows)]
            {
                let (tx, rx) = mpsc::channel();
                std::thread::Builder::new()
                    .name("wasapi-probe".into())
                    .spawn(move || {
                        let msg = match crate::engine::wasapi::probe_exclusive_default() {
                            Ok(info) => info.message,
                            Err(e) => format!("Exclusive probe failed: {e:#}"),
                        };
                        let _ = tx.send(msg);
                    })
                    .ok();
                Some(rx)
            }
            #[cfg(not(windows))]
            {
                let _ = ();
                None
            }
        };
        let font_load_rx = if font_name.is_none() {
            Some(fonts::start_cjk_font_load())
        } else {
            None
        };
        let font_status = match font_name {
            Some(n) => tr.tf("font_ok", n),
            None => tr.t("font_loading"),
        };
        let (cover_resolve_tx, cover_resolve_rx) = mpsc::channel();
        let (cover_decode_tx, cover_decode_rx) = mpsc::channel();
        let (lyrics_tx, lyrics_rx) = mpsc::channel();
        let (duration_probe_tx, duration_probe_rx) = mpsc::channel();
        // Prune missing files off the UI thread (can take a minute on slow/network roots).
        let library_prune_rx = {
            let lib = library.clone();
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("lib-prune".into())
                .spawn(move || {
                    let mut pruned = persist::prune_missing_tracks(lib);
                    // Pick up Cover.jpg / Folder.jpg that appeared after last save
                    // (also case variants / parent-folder layouts on Z: etc.).
                    let _ = pruned.refresh_missing_sidecar_covers();
                    let _ = tx.send(pruned);
                })
                .ok();
            Some(rx)
        };
        engine.send(EngineCommand::SetDsdMode(dsd_mode));
        engine.send(EngineCommand::SetDsp(dsp.clone()));
        if !output_device.is_empty() {
            engine.send(EngineCommand::SetOutputDevice(Some(output_device.clone())));
        }
        engine.send(EngineCommand::SetPreferExclusive(prefer_exclusive));
        engine.send(EngineCommand::SetDirect(direct));
        if let Some(ref target) = cast_target {
            engine.send(EngineCommand::SetCast(Some(target.clone())));
        }

        // Land on the last track and open its folder. Do not decode or play;
        // the engine stays stopped until the user presses play.
        let mut selected = None;
        let mut lib_filter = LibFilter::All;
        let mut folder_reveal = None;
        let mut scroll_lib_to_folder = false;
        let mut folder_reveal_frames = 0_u8;
        let mut scroll_track_frames = 0_u8;
        let resume_pending = None;
        let mut lib_tree_sel = None;
        if let Some(ref path) = last_track_path {
            if let Some((idx, track)) = library
                .tracks
                .iter()
                .enumerate()
                .find(|(_, t)| &t.path == path)
                .map(|(i, t)| (i, t.clone()))
            {
                selected = Some(idx);
                scroll_track_frames = 12;
                let folder = PathBuf::from(&track.folder);
                if !folder.as_os_str().is_empty() {
                    folder_reveal = Some(folder.clone());
                    scroll_lib_to_folder = true;
                    folder_reveal_frames = 12;
                    lib_tree_sel = Some(folder.clone());
                    lib_filter = LibFilter::Folder(folder);
                }
            }
        }

        let mut app = Self {
            engine,
            library,
            dsp,
            query: String::new(),
            selected,
            marked: BTreeSet::new(),
            mark_anchor: None,
            cue_marked: BTreeSet::new(),
            cue_mark_anchor: None,
            convert_open: false,
            convert_jobs: Vec::new(),
            convert_format: crate::transcode::ConvertFormat::Flac,
            convert_rate: 0,
            convert_channels: 0,
            convert_bits: 24,
            convert_bitrate: 320,
            convert_dir: None,
            convert_rx: None,
            last_snap_path: None,
            prev_gapless_armed: false,
            shuffle: false,
            mode: PlaybackMode::Sequential,
            ab_a: None,
            ab_b: None,
            status_line,
            prefer_exclusive,
            direct,
            cast_target,
            profiles,
            active_profile,
            profile_draft: String::new(),
            cue: None,
            cue_index: None,
            cue_seek: None,
            cue_ratings,
            show_lyrics,
            viz_mode,
            spec_range,
            f0_min_hz,
            f0_max_hz,
            staff_min_hz,
            staff_max_hz,
            staff_notes,
            staff_vibrato_level,
            staff_jianpu,
            staff_key_override_pc,
            staff_key_override_minor,
            score_export_secs,
            score_export_height,
            score_export_font,
            score_export_time_font,
            score_export_lyric_font,
            staff_ledger_above,
            staff_ledger_below,
            staff_lyrics,
            staff_pinyin_tone,
            aligner,
            align_job: None,
            sofa_installer: None,
            sofa_install_dialog: false,
            sofa_install_gpu: false,
            sofa_install_gpu_avail: false,
            pending_sofa_align: false,
            key_track: None,
            key_pages: HashSet::new(),
            key_hist: [0.0; 12],
            key_frames: 0,
            key_estimate: None,
            score_track: None,
            score_path: None,
            score: None,
            score_selected: None,
            score_job: None,
            score_status: String::new(),
            align_path: None,
            align: None,
            align_checked: false,
            transport_row_w: 0.0,
            modes_row_w: 0.0,
            page_play: None,
            page_play_pending: false,
            view_secs: 4.0,
            view_start: None,
            view_follow: true,
            viz_sel: None,
            viz_drag_from: None,
            staff_popout: false,
            staff_popout_place: false,
            staff_popout_w: 960.0,
            staff_popout_h: 180.0,
            staff_view_h: 160.0,
            pitch_cuts: Vec::new(),
            pitch_params,
            separator,
            sep_job: None,
            sep_convert_rx: None,
            sep_gpu: None,
            sep_gpu_rx,
            installer: None,
            install_dialog: false,
            install_gpu: false,
            install_gpu_avail: false,
            pending_separate: false,
            hf_mix_rx: None,
            shift_save_rx: None,
            sep_stems: None,
            stem_probe_rx: None,
            sep_base: None,
            sep_key: None,
            sep_cue_index: None,
            sep_cue_start: 0.0,
            sep_cue_end: None,
            stem_view: StemKind::Original,
            lyrics_font_size,
            last_track_path,
            last_position_secs,
            resume_pending,
            last_pos_persist_secs: last_position_secs,
            dsd_mode,
            exclusive_note_raw: String::new(),
            exclusive_probe_rx,
            advance_armed: true,
            lang,
            font_status,
            font_load_rx,
            asio_cache: None,
            output_device,
            output_dev_names: None,
            output_dev_rx: None,
            seen_endpoint_gen: 0,
            seen_adopt_gen: 0,
            library_prune_rx,
            duration_probe_rx,
            duration_probe_tx,
            duration_probe_inflight: HashSet::new(),
            lib_filter,
            playlist_rows: Vec::new(),
            play_queue: PlayQueue::default(),
            skip_queue_pop: false,
            skip_anchor_cmd: String::new(),
            last_engine_cmd: String::new(),
            sleep: SleepPlan::Off,
            folder_reveal,
            scroll_lib_to_folder,
            scroll_track_frames,
            folder_reveal_frames,
            cover_textures: HashMap::new(),
            app_logo: None,
            cover_miss: HashSet::new(),
            cover_checked: HashSet::new(),
            cover_decode_miss: HashSet::new(),
            cover_resolve_inflight: HashSet::new(),
            cover_decode_inflight: HashSet::new(),
            cover_resolve_rx,
            cover_resolve_tx,
            cover_decode_rx,
            cover_decode_tx,
            cover_decoded: HashMap::new(),
            right_tab: RightTab::Playlist,
            theme_id,
            eq_preset,
            persist_dirty: false,
            confirm_clear_library: false,
            library_save_rx: None,
            library_save_after: None,
            library_dirty_since: None,
            visible_rows: Vec::new(),
            list_cache_valid: false,
            list_cache_gen: 0,
            list_cache_query: String::new(),
            list_cache_filter: LibFilter::All,
            search_blobs: Vec::new(),
            search_blob_gen: u64::MAX,
            folder_tree_view: Vec::new(),
            folder_tree_gen: u64::MAX,
            lib_tree_sel,
            library_hover: false,
            library_nav: None,
            probe_cursor: 0,
            lyrics: LyricsDoc::default(),
            lyrics_key: None,
            lyrics_query: None,
            lyrics_local_path: None,
            lyrics_track_relative: false,
            lyrics_pick: LyricsPick::Auto,
            lyrics_seq: 0,
            lyrics_status: String::new(),
            lyrics_offset_secs: 0.0,
            lyrics_offsets,
            lyrics_need_duration_retry: false,
            lyrics_rx,
            lyrics_tx,
            upnp_devices: Vec::new(),
            chromecast_devices: Vec::new(),
            upnp_status: String::new(),
            upnp_scanning: false,
            upnp_rx: None,
            upnp_cd: None,
            upnp_browse_id: "0".into(),
            upnp_browse_stack: Vec::new(),
            upnp_entries: Vec::new(),
            upnp_browse_busy: false,
            upnp_browse_rx: None,
            os_media: OsMedia::new(),
            #[cfg(target_os = "windows")]
            tray,
            #[cfg(target_os = "windows")]
            tray_quit: false,
        };
        // Startup resumes the last track's folder directly (without going
        // through reveal_library_folder). Give single-image CUE albums the same
        // automatic split view in that case.
        if let LibFilter::Folder(folder) = app.lib_filter.clone() {
            app.auto_open_cue_for_folder(&folder);
        }
        app
    }

    fn mark_persist(&mut self) {
        let now = Instant::now();
        if self.library_dirty_since.is_none() {
            self.library_dirty_since = Some(now);
        }
        self.persist_dirty = true;
        self.library_save_after = Some(now + Duration::from_millis(1500));
    }

    fn invalidate_list_view(&mut self) {
        self.list_cache_valid = false;
        self.folder_tree_gen = u64::MAX;
        self.search_blob_gen = u64::MAX;
        self.search_blobs.clear();
        self.probe_cursor = 0;
    }

    /// Remove one track from the library. The file on disk is untouched.
    fn remove_track_from_library(&mut self, idx: usize) {
        if idx >= self.library.tracks.len() {
            return;
        }
        let removed = self.library.tracks.remove(idx);
        self.library.note_tracks_changed();
        if self.selected == Some(idx) {
            self.selected = None;
        } else if let Some(s) = self.selected.as_mut() {
            if *s > idx {
                *s -= 1;
            }
        }
        self.marked = self
            .marked
            .iter()
            .copied()
            .filter(|&i| i != idx)
            .map(|i| if i > idx { i - 1 } else { i })
            .collect();
        if let Some(anchor) = self.mark_anchor.as_mut() {
            if *anchor == idx {
                self.mark_anchor = None;
            } else if *anchor > idx {
                *anchor -= 1;
            }
        }
        self.invalidate_list_view();
        self.mark_persist();
        self.status_line = self.tr().tf("lib_removed_track", removed.title);
    }

    /// Append every track under `folder` to the play queue (library order).
    fn queue_folder_paths(&mut self, folder: &Path) {
        let key = folder.to_string_lossy().to_ascii_lowercase();
        let is_under = |p: &Path| {
            let s = p.to_string_lossy().to_ascii_lowercase();
            s == key || s.starts_with(&format!("{key}\\")) || s.starts_with(&format!("{key}/"))
        };
        let paths: Vec<PathBuf> = self
            .library
            .tracks
            .iter()
            .filter(|t| is_under(&t.path))
            .map(|t| t.path.clone())
            .collect();
        let n = paths.len();
        for p in paths {
            self.play_queue.push_back(p);
        }
        self.prime_following_track();
        self.status_line = self.tr().tf("queue_folder_ok", n);
    }

    /// Remove every track under `folder` (and the import root itself) from the
    /// library. Files on disk are untouched.
    fn remove_folder_from_library(&mut self, folder: &Path) {
        let key = folder.to_string_lossy().to_ascii_lowercase();
        let is_under = |p: &Path| {
            let s = p.to_string_lossy().to_ascii_lowercase();
            s == key || s.starts_with(&format!("{key}\\")) || s.starts_with(&format!("{key}/"))
        };
        let before = self.library.tracks.len();
        self.library.tracks.retain(|t| !is_under(&t.path));
        self.library.roots.retain(|r| !paths_eq(r, folder));
        let removed = before - self.library.tracks.len();
        self.library.note_tracks_changed();
        if matches!(&self.lib_filter, LibFilter::Folder(p) if paths_eq(p, folder)) {
            self.lib_filter = LibFilter::All;
        }
        self.selected = None;
        self.invalidate_list_view();
        self.mark_persist();
        self.status_line = self.tr().tf("lib_removed_folder", removed);
    }

    fn capture_state(&self) -> AppState {
        AppState {
            library: self.library.clone(),
            lang: self.lang.into(),
            theme: self.theme_id.into(),
            show_lyrics: self.show_lyrics,
            viz_mode: self.viz_mode,
            spec_range: self.spec_range,
            lyrics_font_size: self.lyrics_font_size,
            f0_min_hz: self.f0_min_hz,
            f0_max_hz: self.f0_max_hz,
            staff_min_hz: self.staff_min_hz,
            staff_max_hz: self.staff_max_hz,
            staff_notes: self.staff_notes,
            staff_vibrato: self.staff_vibrato_level >= 1,
            staff_vibrato_strong: self.staff_vibrato_level >= crate::score::VibratoStrength::MAX_LEVEL,
            staff_vibrato_level: Some(
                self.staff_vibrato_level
                    .min(crate::score::VibratoStrength::MAX_LEVEL),
            ),
            staff_vibrato_scale: Some(crate::score::VibratoStrength::SCALE),
            staff_jianpu: self.staff_jianpu,
            staff_key_override_pc: self.staff_key_override_pc,
            staff_key_override_minor: self.staff_key_override_minor,
            score_export_cols: (self.score_export_secs / 5).clamp(1, 4),
            score_export_secs: Some(self.score_export_secs),
            score_export_height: self.score_export_height,
            score_export_font: self.score_export_font,
            score_export_time_font: self.score_export_time_font,
            score_export_lyric_font: self.score_export_lyric_font,
            staff_ledger: self.staff_ledger_above,
            staff_ledger_above: Some(self.staff_ledger_above),
            staff_ledger_below: Some(self.staff_ledger_below),
            staff_lyrics: self.staff_lyrics,
            staff_pinyin_tone: self.staff_pinyin_tone,
            aligner: self.aligner.clone(),
            dsp: self.dsp.clone(),
            eq_preset: self.eq_preset.map(|s| s.to_string()),
            last_track_path: self
                .last_track_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            last_position_secs: self.last_position_secs,
            dsd_mode: self.dsd_mode.into(),
            output_device: self.output_device.clone(),
            lyrics_offsets: self.lyrics_offsets.clone(),
            cue_ratings: self.cue_ratings.clone(),
            prefer_exclusive: self.prefer_exclusive,
            direct: self.direct,
            exclusive_migrated: true,
            cast_target: self
                .cast_target
                .as_ref()
                .map(crate::cast::format_cast_target)
                .unwrap_or_default(),
            profiles: self.profiles.clone(),
            active_profile: self.active_profile.clone(),
            separator: self.separator.clone(),
            pitch: self.pitch_params,
        }
    }

    fn save_state_now(&mut self) {
        // Refresh resume fields from the live engine snapshot before writing.
        let snap = self.engine.snapshot();
        if let Some(path) = snap.path.as_ref() {
            let persist_path = if self.is_stem_path(path) {
                self.sep_base.clone()
            } else {
                Some(path.clone())
            };
            if let Some(persist_path) = persist_path {
                self.last_track_path = Some(persist_path);
            }
            self.last_position_secs =
                self.base_position_for(path, snap.position_secs);
        }
        let state = self.capture_state();
        if let Err(e) = persist::save(&state) {
            eprintln!("persist save failed: {e:#}");
        } else {
            self.persist_dirty = false;
            self.library_dirty_since = None;
            self.library_save_after = None;
            self.last_pos_persist_secs = self.last_position_secs;
        }
    }

    fn spawn_library_save_if_idle(&mut self) {
        if !self.persist_dirty || self.library_save_rx.is_some() {
            return;
        }
        let state = self.capture_state();
        self.persist_dirty = false;
        self.library_dirty_since = None;
        self.library_save_after = None;
        let (tx, rx) = mpsc::channel();
        match std::thread::Builder::new().name("hifi-save".into()).spawn(move || {
            let result = persist::save(&state).map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
        }) {
            Ok(_) => self.library_save_rx = Some(rx),
            Err(e) => {
                eprintln!("persist thread failed: {e}");
                self.persist_dirty = true;
            }
        }
    }

    fn poll_library_save(&mut self) {
        let Some(rx) = self.library_save_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                eprintln!("persist save failed: {e}");
                self.mark_persist();
            }
            Err(mpsc::TryRecvError::Empty) => self.library_save_rx = Some(rx),
            Err(mpsc::TryRecvError::Disconnected) => self.mark_persist(),
        }
    }

    /// Wait for an in-flight background save before writing another snapshot.
    /// Background writers and the UI writer share `persist`'s save lock; letting
    /// an older background snapshot land after a newer UI write would undo an
    /// import or another recent change.
    fn wait_for_library_save(&mut self) {
        let Some(rx) = self.library_save_rx.take() else {
            return;
        };
        match rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                eprintln!("persist save failed: {e}");
                self.persist_dirty = true;
            }
            Err(_) => self.persist_dirty = true,
        }
    }

    fn save_session_now(&self) {
        let path = self
            .last_track_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        if let Err(e) = persist::save_session(path.as_deref(), self.last_position_secs) {
            eprintln!("session save failed: {e:#}");
        }
    }

    fn google_search(&mut self, title: &str, artist: &str) {
        let query = crate::transcode::search_query(title, artist);
        if query.is_empty() {
            self.status_line = self.tr().t("google_empty");
            return;
        }
        let url = crate::transcode::google_search_url(title, artist);
        Self::open_path_in_os(Path::new(&url));
        self.status_line = self.tr().tf("google_opened", query);
    }

    fn mark_click(
        marked: &mut BTreeSet<usize>,
        anchor: &mut Option<usize>,
        order: &[usize],
        idx: usize,
        ctrl: bool,
        shift: bool,
    ) -> bool {
        if shift {
            let from = anchor.unwrap_or(idx);
            let a = order.iter().position(|&i| i == from).unwrap_or(0);
            let b = order.iter().position(|&i| i == idx).unwrap_or(a);
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            if !ctrl {
                marked.clear();
            }
            marked.extend(order[lo..=hi].iter().copied());
            *anchor = Some(from);
            return false;
        }
        if ctrl {
            if !marked.remove(&idx) {
                marked.insert(idx);
            }
            *anchor = Some(idx);
            return false;
        }
        marked.clear();
        marked.insert(idx);
        *anchor = Some(idx);
        true
    }

    fn convert_sources_for_marks(&self) -> Vec<crate::transcode::ConvertSource> {
        let mut ids: Vec<usize> = self.marked.iter().copied().collect();
        if ids.is_empty() {
            if let Some(idx) = self.selected {
                ids.push(idx);
            }
        }
        ids.into_iter()
            .filter_map(|idx| self.library.tracks.get(idx))
            .map(|track| crate::transcode::ConvertSource {
                path: track.path.clone(),
                start_secs: None,
                end_secs: None,
                artist: track.artist.clone(),
                title: track.title.clone(),
                sample_rate_hz: track.sample_rate_hz,
            })
            .collect()
    }

    /// Every library track in `folder` and its subfolders.
    fn convert_sources_for_folder(&self, folder: &Path) -> Vec<crate::transcode::ConvertSource> {
        self.library
            .tracks
            .iter()
            .filter(|track| {
                let track_folder = Path::new(&track.folder);
                crate::library::folder_contains(track_folder, folder)
            })
            .map(|track| crate::transcode::ConvertSource {
                path: track.path.clone(),
                start_secs: None,
                end_secs: None,
                artist: track.search_artist(),
                title: track.title.clone(),
                sample_rate_hz: track.sample_rate_hz,
            })
            .collect()
    }

    fn convert_sources_for_cue(&self) -> Vec<crate::transcode::ConvertSource> {
        let Some(sheet) = self.cue.as_ref() else {
            return Vec::new();
        };
        let mut ids: Vec<usize> = self.cue_marked.iter().copied().collect();
        if ids.is_empty() {
            if let Some(idx) = self.cue_index {
                ids.push(idx);
            }
        }
        ids.into_iter()
            .filter_map(|idx| sheet.tracks.get(idx))
            .map(|track| {
                let artist = if track.performer.trim().is_empty() {
                    sheet.performer.clone()
                } else {
                    track.performer.clone()
                };
                crate::transcode::ConvertSource {
                    path: track.audio.clone(),
                    start_secs: Some(track.start_secs),
                    end_secs: track.end_secs,
                    artist,
                    title: track.title.clone(),
                    sample_rate_hz: 0,
                }
            })
            .collect()
    }

    fn open_convert_dialog(&mut self, jobs: Vec<crate::transcode::ConvertSource>) {
        if jobs.is_empty() {
            self.status_line = self.tr().t("convert_none");
            return;
        }
        if self.convert_dir.is_none() {
            self.convert_dir = jobs.first().and_then(|job| {
                let path = crate::engine::dsd::parse_sacd_path(&job.path)
                    .map(|(iso, _, _)| iso)
                    .unwrap_or_else(|| job.path.clone());
                path.parent().map(|p| p.to_path_buf())
            });
        }
        self.convert_jobs = jobs;
        self.convert_open = true;
    }

    fn start_convert(&mut self) {
        if self.convert_rx.is_some() {
            return;
        }
        let Some(dir) = self.convert_dir.clone() else {
            self.status_line = self.tr().t("convert_need_folder");
            return;
        };
        let Some(ffmpeg) = crate::transcode::find_ffmpeg() else {
            self.status_line = self.tr().t("convert_need_ffmpeg");
            return;
        };
        let jobs = self.convert_jobs.clone();
        if jobs.is_empty() {
            self.status_line = self.tr().t("convert_none");
            return;
        }
        let spec = crate::transcode::ConvertSpec {
            format: self.convert_format,
            sample_rate: (self.convert_rate > 0).then_some(self.convert_rate),
            channels: (self.convert_channels > 0).then_some(self.convert_channels),
            bit_depth: self.convert_bits,
            bitrate_kbps: self.convert_bitrate,
        };
        let (tx, rx) = mpsc::channel();
        self.convert_rx = Some(rx);
        self.convert_open = false;
        std::thread::spawn(move || {
            let total = jobs.len();
            let mut ok = 0usize;
            let mut failed = 0usize;
            let mut error = String::new();
            for (i, job) in jobs.iter().enumerate() {
                let _ = tx.send(ConvertMsg::Progress {
                    done: i,
                    total,
                    title: job.title.clone(),
                });
                let stem = crate::transcode::output_stem(&job.artist, &job.title);
                let dest = crate::transcode::unique_output_path(&dir, &stem, spec.format.ext());
                match crate::transcode::convert_source(&ffmpeg, job, &spec, &dest) {
                    Ok(()) => ok += 1,
                    Err(err) => {
                        failed += 1;
                        if error.is_empty() {
                            error = err;
                        }
                    }
                }
            }
            let _ = tx.send(ConvertMsg::Finished {
                ok,
                failed,
                dir,
                error,
            });
        });
    }

    fn poll_convert(&mut self) {
        let Some(rx) = self.convert_rx.take() else {
            return;
        };
        loop {
            match rx.try_recv() {
                Ok(ConvertMsg::Progress { done, total, title }) => {
                    self.status_line = self
                        .tr()
                        .t("convert_busy")
                        .replace("{0}", &(done + 1).to_string())
                        .replace("{1}", &total.to_string())
                        .replace("{2}", &title);
                    self.convert_rx = Some(rx);
                    return;
                }
                Ok(ConvertMsg::Finished {
                    ok,
                    failed,
                    dir,
                    error,
                }) => {
                    self.status_line = if failed == 0 {
                        self.tr().tf2("convert_done", ok, dir.display())
                    } else {
                        self.tr()
                            .tf2("convert_partial", ok, failed)
                            .replace("{2}", &error)
                    };
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.convert_rx = Some(rx);
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
    }

    fn convert_window(&mut self, ctx: &egui::Context) {
        if !self.convert_open {
            return;
        }
        let tr = self.tr();
        let mut open = true;
        let mut start = false;
        let mut pick = false;
        egui::Window::new(tr.t("convert_title"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(tr.tf("convert_count", self.convert_jobs.len()));
                ui.add_space(6.0);
                egui::ComboBox::from_label(tr.t("convert_format"))
                    .selected_text(match self.convert_format {
                        crate::transcode::ConvertFormat::Flac => "FLAC",
                        crate::transcode::ConvertFormat::Wav => "WAV",
                        crate::transcode::ConvertFormat::Mp3 => "MP3",
                        crate::transcode::ConvertFormat::M4a => "M4A",
                        crate::transcode::ConvertFormat::Ogg => "OGG",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.convert_format,
                            crate::transcode::ConvertFormat::Flac,
                            "FLAC",
                        );
                        ui.selectable_value(
                            &mut self.convert_format,
                            crate::transcode::ConvertFormat::Wav,
                            "WAV",
                        );
                        ui.selectable_value(
                            &mut self.convert_format,
                            crate::transcode::ConvertFormat::Mp3,
                            "MP3",
                        );
                        ui.selectable_value(
                            &mut self.convert_format,
                            crate::transcode::ConvertFormat::M4a,
                            "M4A",
                        );
                        ui.selectable_value(
                            &mut self.convert_format,
                            crate::transcode::ConvertFormat::Ogg,
                            "OGG",
                        );
                    });
                let rate_label = if self.convert_rate == 0 {
                    tr.t("convert_keep")
                } else {
                    format!("{} Hz", self.convert_rate)
                };
                egui::ComboBox::from_label(tr.t("convert_rate"))
                    .selected_text(rate_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.convert_rate, 0, tr.t("convert_keep"));
                        for rate in [44_100, 48_000, 88_200, 96_000, 176_400, 192_000] {
                            ui.selectable_value(
                                &mut self.convert_rate,
                                rate,
                                format!("{rate} Hz"),
                            );
                        }
                    });
                let ch_label = match self.convert_channels {
                    1 => tr.t("convert_mono"),
                    2 => tr.t("convert_stereo"),
                    _ => tr.t("convert_keep"),
                };
                egui::ComboBox::from_label(tr.t("convert_channels"))
                    .selected_text(ch_label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.convert_channels, 0, tr.t("convert_keep"));
                        ui.selectable_value(&mut self.convert_channels, 1, tr.t("convert_mono"));
                        ui.selectable_value(&mut self.convert_channels, 2, tr.t("convert_stereo"));
                    });
                if self.convert_format.lossy() {
                    egui::ComboBox::from_label(tr.t("convert_bitrate"))
                        .selected_text(format!("{} kbps", self.convert_bitrate))
                        .show_ui(ui, |ui| {
                            for rate in [128, 192, 256, 320] {
                                ui.selectable_value(
                                    &mut self.convert_bitrate,
                                    rate,
                                    format!("{rate} kbps"),
                                );
                            }
                        });
                } else {
                    egui::ComboBox::from_label(tr.t("convert_bits"))
                        .selected_text(format!("{} bit", self.convert_bits))
                        .show_ui(ui, |ui| {
                            for bits in [16, 24, 32] {
                                if bits == 32 && self.convert_format == crate::transcode::ConvertFormat::Flac
                                {
                                    continue;
                                }
                                ui.selectable_value(
                                    &mut self.convert_bits,
                                    bits,
                                    format!("{bits} bit"),
                                );
                            }
                        });
                    if self.convert_format == crate::transcode::ConvertFormat::Flac
                        && self.convert_bits == 32
                    {
                        self.convert_bits = 24;
                    }
                }
                ui.add_space(4.0);
                let folder = self
                    .convert_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| tr.t("convert_need_folder"));
                ui.label(folder);
                ui.horizontal(|ui| {
                    if ui.button(tr.t("convert_folder")).clicked() {
                        pick = true;
                    }
                    if ui.button(tr.t("convert_start")).clicked() {
                        start = true;
                    }
                });
            });
        if !open {
            self.convert_open = false;
        }
        if pick {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                self.convert_dir = Some(dir);
            }
        }
        if start {
            self.start_convert();
        }
    }

    fn open_path_in_os(path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        #[cfg(windows)]
        {
            // ShellExecute is the normal Windows "open folder" path. Spawning
            // explorer.exe directly can silently fail for unusual shell
            // configurations (and for some Unicode/UNC paths).
            use std::os::windows::ffi::OsStrExt;
            use windows::core::PCWSTR;
            use windows::Win32::UI::Shell::ShellExecuteW;
            use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
            let wide: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let operation = "open\0".encode_utf16().collect::<Vec<u16>>();
            let result = unsafe {
                ShellExecuteW(
                    None,
                    PCWSTR(operation.as_ptr()),
                    PCWSTR(wide.as_ptr()),
                    None,
                    None,
                    SW_SHOWNORMAL,
                )
            };
            if result.0 as isize <= 32 {
                // Last resort for unusual shell configurations.
                let _ = std::process::Command::new("explorer").arg(path).spawn();
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(path).spawn();
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let _ = std::process::Command::new("xdg-open").arg(path).spawn();
        }
    }

    fn flush_persist_if_dirty(&mut self) {
        if self.persist_dirty {
            self.library_save_after = Some(Instant::now());
            self.spawn_library_save_if_idle();
        }
    }

    fn tr(&self) -> Tr {
        Tr::new(self.lang)
    }

    /// Engine status messages are written in Chinese (they also go to the log).
    /// Translate the user-visible ones at render time so the UI is fully English
    /// when the language is English.
    fn localize(&self, text: &str) -> String {
        if self.lang != Lang::En {
            return text.to_string();
        }
        const PAIRS: &[(&str, &str)] = &[
            ("正在打开音频设备…", "Opening audio device…"),
            ("正在尝试 WASAPI 独占…", "Trying WASAPI exclusive…"),
            ("正在按新设备采样率重解码…", "Re-decoding for the new device rate…"),
            (
                "已停止推送，下一首按新目标播放",
                "Casting stopped; next track uses the new target",
            ),
            (
                "输出设备已记下，下一首 PCM 生效",
                "Output device saved; applies to the next PCM track",
            ),
            (
                "独占偏好已记下，下一首 PCM 生效",
                "Exclusive preference saved; applies to the next PCM track",
            ),
            ("下次播放优先 WASAPI 独占", "Next playback prefers WASAPI exclusive"),
            ("下次播放推送到 ", "Next playback casts to "),
            ("下次播放使用 ", "Next playback uses "),
            ("蓝牙音箱已连接：", "Bluetooth speaker connected: "),
            ("，这一首结束后使用", "; used after this track"),
            ("正在推送到 ", "Casting to "),
            ("已暂停 · ", "Paused · "),
            ("渲染器暂停失败：", "Renderer pause failed: "),
            ("渲染器继续失败：", "Renderer resume failed: "),
            ("渲染器跳转失败：", "Renderer seek failed: "),
            ("ASIO 跳转失败：", "ASIO seek failed: "),
            ("准备播放 ", "Preparing "),
            ("推送失败（", "Cast failed ("),
            ("），改在本机播放…", "); playing locally…"),
            ("正在打包 DoP… ", "Packing DoP… "),
            ("DSD→PCM 转换中… ", "Converting DSD→PCM… "),
            ("正在准备 ASIO 1-bit… ", "Preparing ASIO 1-bit… "),
            (
                "DoP 失败，正在打开 PCM 输出…",
                "DoP failed; opening PCM output…",
            ),
            (
                "正在把 DSD 解码为 PCM（多声道会下混成立体声；首次较慢，之后走缓存）…",
                "Decoding DSD→PCM (multichannel is downmixed; the first play is slower)…",
            ),
            ("音频设备已断开", "Audio device disconnected"),
            ("DoP 中断", "DoP interrupted"),
            ("下一曲转换中…", "Converting the next track…"),
            ("预转换下一曲", "pre-converting next track"),
            ("独占未打开（", "Exclusive unavailable ("),
            ("），改用共享 · ", "); shared · "),
            ("播放中 · WASAPI Exclusive · ", "Playing · WASAPI Exclusive · "),
            ("播放中 · 共享模式 · ", "Playing · shared · "),
            ("播放中 · ", "Playing · "),
            ("未找到「", "\""),
            ("」，改用 ", "\" not found; using "),
            ("引擎线程崩溃: ", "Engine thread crashed: "),
            ("引擎已停止，无法发送命令: ", "Engine stopped; cannot send command: "),
            ("音频设备打开失败: ", "Opening audio device failed: "),
            ("错误: ", "Error: "),
            ("只支持 SACD 立体声或单声道（这一区是 ", "SACD stereo/mono only (this area has "),
            (" 声道）", " channels)"),
            ("▶ 发送播放: ", "▶ Playing: "),
            ("▶ 无效曲目索引 ", "▶ Invalid track index "),
            ("正在把 DSD 解码为 PCM", "Decoding DSD→PCM"),
            ("SACD ISO 仍在本机播放", "SACD ISO keeps playing locally"),
            ("DSD 文件仍在本机播放", "DSD keeps playing locally"),
            (
                "文件不在本机，改走原来的播放",
                "File is not local; using normal playback",
            ),
            (
                "原生 1-bit 只支持未压缩的 DSF、DFF 和立体声 SACD ISO",
                "Native 1-bit supports uncompressed DSF, DFF and stereo SACD ISO only",
            ),
            ("这台设备没有 AVTransport", "This device has no AVTransport"),
            ("AVTransport 没有 controlURL", "AVTransport has no controlURL"),
            ("Chromecast 这一版不跳转", "Chromecast seeking is not supported yet"),
            (
                "Chromecast 要求设备认证，这一版改在本机播放",
                "Chromecast requires authentication; playing locally",
            ),
            ("Chromecast 没有返回媒体通道", "Chromecast returned no media channel"),
            ("Chromecast 主机名无效", "Invalid Chromecast host name"),
            ("无法解析 Chromecast 消息", "Could not decode the Chromecast message"),
            ("cast 消息过长", "Cast message too large"),
        ];
        let mut out = text.to_string();
        for (zh, en) in PAIRS {
            if out.contains(zh) {
                out = out.replace(zh, en);
            }
        }
        out
    }

    fn exclusive_note(&self) -> String {
        #[cfg(windows)]
        {
            if !self.exclusive_note_raw.is_empty() {
                self.exclusive_note_raw.clone()
            } else if self.exclusive_probe_rx.is_some() {
                self.tr().t("exclusive_probing")
            } else {
                String::new()
            }
        }
        #[cfg(not(windows))]
        {
            self.tr().t("exclusive_win_only")
        }
    }

    fn ensure_asio_cache(&mut self) {
        if self.asio_cache.is_some() {
            return;
        }
        let cpal = if crate::engine::output::asio_feature_enabled() {
            crate::engine::output::list_asio_cpal_devices()
        } else {
            Vec::new()
        };
        let drivers = crate::engine::dsd_out::list_asio_drivers();
        self.asio_cache = Some((cpal, drivers));
    }

    fn start_upnp_scan(&mut self) {
        if self.upnp_scanning {
            return;
        }
        self.upnp_scanning = true;
        self.upnp_status = self.tr().t("upnp_scanning");
        let (tx, rx) = mpsc::channel();
        self.upnp_rx = Some(rx);
        std::thread::spawn(move || {
            let upnp = crate::network::discover_upnp(std::time::Duration::from_secs(3));
            let cast = crate::cast::discover_chromecast(std::time::Duration::from_secs(2))
                .unwrap_or_default();
            let result = match upnp {
                Ok(devs) => Ok((devs, cast)),
                Err(e) if cast.is_empty() => Err(format!("{e:#}")),
                Err(_) => Ok((Vec::new(), cast)),
            };
            let _ = tx.send(result);
        });
    }

    fn poll_upnp(&mut self) {
        if let Some(rx) = self.upnp_rx.take() {
            match rx.try_recv() {
                Ok(Ok((devs, cast))) => {
                    let n = devs.len();
                    let cn = cast.len();
                    self.upnp_devices = devs;
                    self.chromecast_devices = cast;
                    self.upnp_scanning = false;
                    self.upnp_status = format!(
                        "{}，{}",
                        self.tr().tf("upnp_ok", n),
                        self.tr().tf("chromecast_n", cn)
                    );
                }
                Ok(Err(e)) => {
                    self.upnp_scanning = false;
                    self.upnp_status = format!("{}: {e}", self.tr().t("upnp_fail"));
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.upnp_rx = Some(rx);
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.upnp_scanning = false;
                }
            }
        }
        self.poll_upnp_browse();
    }

    fn choose_cast(&mut self, target: Option<crate::cast::CastTarget>) {
        self.cast_target = target.clone();
        self.engine.send(EngineCommand::SetCast(target));
        self.mark_persist();
    }

    fn open_upnp_server(&mut self, location: String) {
        if self.upnp_browse_busy {
            return;
        }
        self.upnp_browse_busy = true;
        self.upnp_status = self.tr().t("upnp_browsing");
        let (tx, rx) = mpsc::channel();
        self.upnp_browse_rx = Some(rx);
        std::thread::spawn(move || {
            let result = (|| {
                let cd = crate::network::resolve_content_directory(&location)
                    .map_err(|e| format!("{e:#}"))?;
                let entries = crate::network::browse_direct_children(&cd, "0")
                    .map_err(|e| format!("{e:#}"))?;
                Ok(UpnpBrowseMsg::Resolved { cd, entries })
            })();
            let _ = tx.send(result);
        });
    }

    fn browse_upnp(&mut self, object_id: String, push_stack: bool) {
        let Some(cd) = self.upnp_cd.clone() else {
            return;
        };
        if self.upnp_browse_busy {
            return;
        }
        if push_stack {
            self.upnp_browse_stack.push(self.upnp_browse_id.clone());
        }
        self.upnp_browse_id = object_id.clone();
        self.upnp_browse_busy = true;
        self.upnp_status = self.tr().t("upnp_browsing");
        let (tx, rx) = mpsc::channel();
        self.upnp_browse_rx = Some(rx);
        std::thread::spawn(move || {
            let result = crate::network::browse_direct_children(&cd, &object_id)
                .map(UpnpBrowseMsg::Entries)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
        });
    }

    fn play_upnp_item(&mut self, url: String, title: String) {
        if self.upnp_browse_busy {
            return;
        }
        self.upnp_browse_busy = true;
        self.upnp_status = self.tr().t("upnp_caching");
        let (tx, rx) = mpsc::channel();
        self.upnp_browse_rx = Some(rx);
        std::thread::spawn(move || {
            let result = crate::network::cache_media_url(&url, &title)
                .map(|path| UpnpBrowseMsg::CachedPlay { path, title })
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
        });
    }

    fn poll_upnp_browse(&mut self) {
        let Some(rx) = self.upnp_browse_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(msg)) => {
                self.upnp_browse_busy = false;
                match msg {
                    UpnpBrowseMsg::Resolved { cd, entries } => {
                        self.upnp_status =
                            self.tr().tf("upnp_browse_ok", format!("{} ({})", cd.friendly_name, entries.len()));
                        self.upnp_cd = Some(cd);
                        self.upnp_browse_id = "0".into();
                        self.upnp_browse_stack.clear();
                        self.upnp_entries = entries;
                    }
                    UpnpBrowseMsg::Entries(entries) => {
                        self.upnp_status =
                            self.tr().tf("upnp_browse_ok", entries.len());
                        self.upnp_entries = entries;
                    }
                    UpnpBrowseMsg::CachedPlay { path, title } => {
                        self.upnp_status = self.tr().tf("upnp_play_ok", &title);
                        // Ensure library has a row so selection / lyrics work.
                        let idx = self
                            .library
                            .tracks
                            .iter()
                            .position(|t| t.path == path)
                            .unwrap_or_else(|| {
                                let mut t = crate::library::Track::from_path(path.clone());
                                if !title.is_empty() {
                                    t.title = title;
                                }
                                self.library.tracks.push(t);
                                self.library.note_tracks_changed();
                                self.mark_persist();
                                self.library.tracks.len() - 1
                            });
                        self.play_index(idx);
                    }
                }
            }
            Ok(Err(e)) => {
                self.upnp_browse_busy = false;
                self.upnp_status = format!("{}: {e}", self.tr().t("upnp_browse_fail"));
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.upnp_browse_rx = Some(rx);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.upnp_browse_busy = false;
            }
        }
    }

    fn poll_duration_probes(&mut self) {
        let mut reapply_rg_idx: Option<usize> = None;
        let mut list_dirty = false;
        while let Ok((idx, info)) = self.duration_probe_rx.try_recv() {
            self.duration_probe_inflight.remove(&idx);
            if let Some(t) = self.library.tracks.get_mut(idx) {
                let mut changed = false;
                // Embedded tags beat the filename heuristic. Empty fields leave
                // the existing filename-derived fallback untouched. Apply once;
                // old library entries have tags_probed=false (serde default).
                if info.tags_probed && !t.tags_probed {
                    if !info.title.is_empty() && info.title != t.title {
                        t.title = info.title.clone();
                        list_dirty = true;
                    }
                    if !info.artist.is_empty() && info.artist != t.artist {
                        t.artist = info.artist.clone();
                        list_dirty = true;
                    }
                    if !info.album.is_empty() && info.album != t.album {
                        t.album = info.album.clone();
                        list_dirty = true;
                    }
                    if !info.genre.is_empty() && info.genre != t.genre {
                        t.genre = info.genre.clone();
                        list_dirty = true;
                    }
                    t.tags_probed = true;
                    changed = true;
                }
                if info.duration_secs > 0.05 && t.duration_secs <= 0.05 {
                    t.duration_secs = info.duration_secs;
                    changed = true;
                }
                if info.sample_rate > 0 && t.sample_rate_hz == 0 {
                    t.sample_rate_hz = info.sample_rate;
                    changed = true;
                }
                if info.channels > 0 && t.channels == 0 {
                    t.channels = info.channels;
                    changed = true;
                }
                if info.bit_depth > 0 && t.bit_depth == 0 {
                    t.bit_depth = info.bit_depth;
                    changed = true;
                }
                if info.rg_probed && !t.rg_probed {
                    t.rg_track_gain_db = info.rg_track_gain_db;
                    t.rg_album_gain_db = info.rg_album_gain_db;
                    t.rg_track_peak = info.rg_track_peak;
                    t.rg_album_peak = info.rg_album_peak;
                    t.rg_probed = true;
                    changed = true;
                    if self.selected == Some(idx) {
                        reapply_rg_idx = Some(idx);
                    }
                }
                if changed {
                    self.mark_persist();
                }
            }
        }
        if let Some(idx) = reapply_rg_idx {
            if let Some(t) = self.library.tracks.get(idx).cloned() {
                self.apply_replaygain_for_track(&t);
            }
        }
        if list_dirty {
            self.invalidate_list_view();
        }
    }

    /// Probe a few visible tracks that still lack duration / ReplayGain (non-blocking).
    /// Each frame looks at a short window so a large library is not scanned from the top.
    fn kick_duration_probes(&mut self, indices: &[usize]) {
        if indices.is_empty() {
            return;
        }
        let mut kicked = 0usize;
        let start = self.probe_cursor % indices.len();
        let limit = 256.min(indices.len());
        for step in 0..limit {
            if kicked >= 4 {
                self.probe_cursor = (start + step) % indices.len();
                return;
            }
            let idx = indices[(start + step) % indices.len()];
            if self.duration_probe_inflight.contains(&idx) {
                continue;
            }
            let Some(t) = self.library.tracks.get(idx) else {
                continue;
            };
            // Probe when duration, bit-depth, ReplayGain, or embedded tags are
            // still unknown. SACD rows already carry their metadata from the ISO.
            let sacd = t.path.to_string_lossy().contains("|SACD|");
            if t.duration_secs > 0.05
                && t.bit_depth > 0
                && t.rg_probed
                && (t.tags_probed || sacd)
            {
                continue;
            }
            let path = t.path.clone();
            self.duration_probe_inflight.insert(idx);
            let tx = self.duration_probe_tx.clone();
            std::thread::spawn(move || {
                let info = crate::engine::decoder::probe_info(&path).unwrap_or_default();
                let _ = tx.send((idx, info));
            });
            kicked += 1;
        }
        self.probe_cursor = (start + limit) % indices.len();
    }

    fn apply_replaygain_for_track(&mut self, track: &crate::library::Track) {
        let (gain, peak) = match self.dsp.replaygain_mode {
            ReplayGainMode::Off => (0.0_f32, 1.0_f32),
            ReplayGainMode::Track => (
                track
                    .rg_track_gain_db
                    .or(track.rg_album_gain_db)
                    .unwrap_or(0.0),
                track
                    .rg_track_peak
                    .or(track.rg_album_peak)
                    .unwrap_or(1.0)
                    .max(0.01),
            ),
            ReplayGainMode::Album => (
                track
                    .rg_album_gain_db
                    .or(track.rg_track_gain_db)
                    .unwrap_or(0.0),
                track
                    .rg_album_peak
                    .or(track.rg_track_peak)
                    .unwrap_or(1.0)
                    .max(0.01),
            ),
        };
        if (self.dsp.replaygain_gain_db - gain).abs() > 0.001
            || (self.dsp.replaygain_peak - peak).abs() > 0.001
        {
            self.dsp.replaygain_gain_db = gain;
            self.dsp.replaygain_peak = peak;
            self.engine.send(EngineCommand::SetDsp(self.dsp.clone()));
        }
    }

    fn play_index(&mut self, idx: usize) {
        if !self.page_play_pending {
            self.clear_page_play();
        }
        // A single-file album may ship a sidecar .cue instead of per-track
        // files. Treat that image as the CUE playlist, not one long track.
        if let Some(t) = self.library.tracks.get(idx).cloned() {
            if let Some(cue_idx) = self.auto_open_cue_for_audio(&t.path) {
                self.play_cue(cue_idx);
                return;
            }
        }
        self.cue_index = None;
        self.cue_seek = None;
        self.stem_view = StemKind::Original;
        if let Some(t) = self.library.tracks.get(idx).cloned() {
            self.selected = Some(idx);
            // Re-try cover lookup for this track (prior miss may have been a Z: glitch).
            self.cover_miss.remove(&t.path);
            if let Some(c) = t.cover.as_ref() {
                self.cover_decode_miss.remove(c);
            }
            let name = t
                .path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| t.title.clone());
            self.status_line = format!("▶ 发送播放: {name}");
            self.apply_replaygain_for_track(&t);
            // The engine may already be on this track (OS media echo, the play
            // button and the row click can both fire). Re-sending LoadAndPlay
            // restarts the decode for nothing, so resume instead.
            let snap = self.engine.snapshot();
            let already = snap
                .path
                .as_ref()
                .is_some_and(|p| m3u::same_path(p, &t.path));
            if already && !snap.finished {
                if !snap.playing {
                    self.engine.send(EngineCommand::Resume);
                }
            } else {
                self.engine
                    .send(EngineCommand::LoadAndPlay(t.path.clone()));
            }
            // Defer gapless prime so LoadAndPlay is not followed by another full decode
            // in the same engine burst (keeps "click → sound" snappy).
            self.begin_lyrics_for(&t);
        } else {
            self.status_line = format!("▶ 无效曲目索引 {idx}");
        }
    }

    fn clear_cue(&mut self) {
        self.cue = None;
        self.cue_index = None;
        self.cue_seek = None;
    }

    fn current_cue_track(&self, playing: Option<&Path>) -> Option<&cue::CueTrack> {
        let idx = self.cue_index?;
        let track = self.cue.as_ref()?.tracks.get(idx)?;
        let path = playing?;
        if m3u::same_path(path, &track.audio) {
            Some(track)
        } else {
            None
        }
    }

    /// Slider origin and length. A CUE track shows time inside that track.
    fn cue_slider(&self, _file_pos: f64, file_dur: f64) -> (f64, f64) {
        let file_dur = file_dur.max(0.0);
        let Some(track) = self.current_cue_track(self.engine.snapshot().path.as_deref()) else {
            return (0.0, file_dur);
        };
        let origin = track.start_secs.clamp(0.0, file_dur);
        let end = track
            .end_secs
            .unwrap_or(file_dur)
            .clamp(origin, file_dur.max(origin));
        (origin, (end - origin).max(0.0))
    }

    fn play_cue(&mut self, index: usize) {
        if !self.page_play_pending {
            self.clear_page_play();
        }
        let Some(sheet) = self.cue.clone() else {
            return;
        };
        let Some(track) = sheet.tracks.get(index).cloned() else {
            return;
        };
        self.engine.send(EngineCommand::DropPrime);
        self.cue_index = Some(index);
        if !track.audio.is_file() {
            self.cue_seek = None;
            self.status_line = self.tr().tf("cue_missing", &track.title);
            return;
        }
        self.refresh_stems();
        if let Some(lib) = self
            .library
            .tracks
            .iter()
            .find(|t| m3u::same_path(&t.path, &track.audio))
            .cloned()
        {
            self.apply_replaygain_for_track(&lib);
            self.selected = self
                .library
                .tracks
                .iter()
                .position(|t| m3u::same_path(&t.path, &track.audio));
        }
        self.begin_lyrics_for_cue(&sheet, index);
        let snap = self.engine.snapshot();
        let same = snap
            .path
            .as_ref()
            .is_some_and(|p| m3u::same_path(p, &track.audio));
        self.status_line = format!("▶ {}", track.title);
        if same {
            self.cue_seek = None;
            self.engine.send(EngineCommand::Seek(track.start_secs));
            if !snap.playing {
                self.engine.send(EngineCommand::Resume);
            }
            return;
        }
        self.cue_seek = if track.start_secs > 0.15 {
            Some((track.audio.clone(), track.start_secs))
        } else {
            None
        };
        self.engine
            .send(EngineCommand::LoadAndPlay(track.audio.clone()));
    }

    fn play_cue_step(&mut self, dir: i32) {
        let Some(sheet) = self.cue.clone() else {
            return;
        };
        let n = sheet.tracks.len();
        if n == 0 {
            return;
        }
        let cur = self.cue_index.unwrap_or(0).min(n - 1);
        if self.mode == PlaybackMode::RepeatOne && dir > 0 {
            self.play_cue(cur);
            return;
        }
        if dir > 0 && cur + 1 >= n {
            if self.mode == PlaybackMode::RepeatAll {
                self.play_cue(0);
            }
            return;
        }
        if dir < 0 && cur == 0 {
            if self.mode == PlaybackMode::RepeatAll {
                self.play_cue(n - 1);
            } else {
                self.play_cue(0);
            }
            return;
        }
        let next = (cur as isize + dir as isize) as usize;
        self.play_cue(next);
    }

    fn open_cue_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter(&self.tr().t("cue_filter"), &["cue"])
            .pick_file()
        {
            self.open_cue_files(&[path]);
        }
    }

    fn open_cue_files(&mut self, files: &[PathBuf]) {
        let Some(path) = files.first() else {
            return;
        };
        match cue::load(path) {
            Ok(mut sheet) => {
                let name = sheet.name.clone();
                let n = sheet.tracks.len();
                let missing = sheet.missing;
                if let Some(cue_path) = sheet.path.clone() {
                    for track in &mut sheet.tracks {
                        if let Some(&rating) =
                            self.cue_ratings.get(&cue::rating_key(&cue_path, track))
                        {
                            track.rating = rating.min(5);
                        }
                    }
                }
                let audio: Vec<PathBuf> = sheet
                    .tracks
                    .iter()
                    .filter(|t| t.audio.is_file())
                    .map(|t| t.audio.clone())
                    .collect();
                self.cue = Some(sheet);
                self.cue_index = None;
                self.cue_marked.clear();
                self.cue_mark_anchor = None;
                self.cue_seek = None;
                self.lib_filter = LibFilter::Cue { name: name.clone() };
                self.right_tab = RightTab::Playlist;
                let added = self.library.add_files(audio);
                if added > 0 {
                    self.mark_persist();
                }
                self.status_line = self
                    .tr()
                    .t("cue_opened")
                    .replace("{0}", &name)
                    .replace("{1}", &n.to_string())
                    .replace("{2}", &missing.to_string());
            }
            Err(_) => {
                self.status_line = self.tr().t("cue_fail");
            }
        }
    }

    /// Automatically open a same-directory CUE when `audio` is a single-file
    /// image that the sheet splits into several tracks. Returns the cue track
    /// index that contains the start of that audio file.
    fn auto_open_cue_for_audio(&mut self, audio: &Path) -> Option<usize> {
        if matches!(
            self.lib_filter,
            LibFilter::Cue { .. } | LibFilter::Playlist { .. }
        ) {
            return None;
        }
        let cue_path = cue::find_for_audio(audio)?;
        let sheet = cue::load(&cue_path).ok()?;
        let index = cue::track_at(&sheet.tracks, audio, 0.0).or_else(|| {
            sheet
                .tracks
                .iter()
                .position(|track| m3u::same_path(&track.audio, audio))
        })?;
        self.open_cue_files(&[cue_path]);
        if !matches!(self.lib_filter, LibFilter::Cue { .. }) {
            return None;
        }
        self.cue_index = Some(index);
        Some(index)
    }

    /// When a folder holds one unsplit image and a matching CUE, show the CUE
    /// tracks instead of the single audio file. Folders that already contain
    /// per-track audio are left alone.
    fn auto_open_cue_for_folder(&mut self, folder: &Path) -> bool {
        if !matches!(self.lib_filter, LibFilter::Folder(_)) {
            return false;
        }
        let mut direct: Vec<PathBuf> = self
            .library
            .tracks
            .iter()
            .filter(|track| m3u::same_path(Path::new(&track.folder), folder))
            .map(|track| track.path.clone())
            .collect();
        direct.sort();
        direct.dedup_by(|a, b| m3u::same_path(a, b));
        if direct.len() != 1 || !direct[0].is_file() {
            return false;
        }
        self.auto_open_cue_for_audio(&direct[0]).is_some()
    }

    /// Play / resume in CUE mode using the highlighted cue track. Returns false
    /// when no CUE playlist is active so callers can use their normal path.
    fn cue_play_or_resume(&mut self) -> bool {
        if !matches!(self.lib_filter, LibFilter::Cue { .. }) || self.cue.is_none() {
            return false;
        }
        let snap = self.engine.snapshot();
        let index = self.cue_index.unwrap_or(0);
        let cue_audio = self
            .cue
            .as_ref()
            .and_then(|sheet| sheet.tracks.get(index))
            .map(|track| track.audio.clone());
        let on_this_audio = snap
            .path
            .as_ref()
            .zip(cue_audio.as_ref())
            .is_some_and(|(playing, audio)| m3u::same_path(playing, audio));
        if on_this_audio && !snap.finished {
            self.engine.send(EngineCommand::Resume);
        } else {
            self.play_cue(index);
        }
        true
    }

    fn paint_cue_playlist(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        let Some(sheet) = self.cue.clone() else {
            self.lib_filter = LibFilter::All;
            return;
        };
        ui.label(
            egui::RichText::new(tr.tf2("cue_header", &sheet.name, sheet.tracks.len()))
                .color(theme::TEXT())
                .small(),
        );
        // Same row shape as the normal playlist:
        // # | title | artist | favorites | duration.
        let num_w = 32.0_f32;
        let star_w = 92.0_f32;
        let dur_w = 48.0_f32;
        let gap = 6.0_f32;
        let header_h = 18.0_f32;
        let row_h = 26.0_f32;
        let unknown_artist = tr.t("unknown_artist");
        let title_hdr = tr.t("title");
        let artist_hdr = tr.t("artist");
        let rating_hdr = tr.t("rating");
        let duration_hdr = tr.t("duration");
        let rate_hint = tr.t("rate_album_hint");
        let album_fav_add = tr.t("album_fav_add");
        let album_fav_clear = tr.t("album_fav_clear");
        let queue_add = tr.t("queue_add");
        let queue_next_label = tr.t("queue_next");
        let col_widths = |total: f32| -> (f32, f32) {
            let fixed = num_w + star_w + dur_w + gap * 4.0;
            let rest = (total - fixed).max(0.0);
            let artist_w = (rest * 0.28).clamp(0.0, 110.0).min(rest * 0.45);
            let title_w = (rest - artist_w).max(0.0);
            (title_w, artist_w)
        };
        let paint_left = |ui: &mut egui::Ui,
                          rect: egui::Rect,
                          text: &str,
                          color: egui::Color32,
                          size: f32,
                          mono: bool| {
            let font = if mono {
                egui::FontId::monospace(size)
            } else {
                egui::FontId::proportional(size)
            };
            ui.painter().with_clip_rect(rect).text(
                egui::pos2(rect.left() + 2.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                text,
                font,
                color,
            );
        };

        let (header_rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), header_h),
            egui::Sense::hover(),
        );
        let (title_w, artist_w) = col_widths(header_rect.width());
        let cells = [
            (num_w, "#"),
            (title_w, title_hdr.as_str()),
            (artist_w, artist_hdr.as_str()),
            (star_w, rating_hdr.as_str()),
            (dur_w, duration_hdr.as_str()),
        ];
        let mut x = header_rect.left();
        for (i, (w, label)) in cells.iter().enumerate() {
            let cell = egui::Rect::from_min_size(
                egui::pos2(x, header_rect.top()),
                egui::vec2(*w, header_rect.height()),
            );
            let right = i == cells.len() - 1;
            let pos = if right {
                egui::pos2(cell.right() - 2.0, cell.center().y)
            } else {
                egui::pos2(cell.left() + 2.0, cell.center().y)
            };
            ui.painter().with_clip_rect(cell).text(
                pos,
                if right {
                    egui::Align2::RIGHT_CENTER
                } else {
                    egui::Align2::LEFT_CENTER
                },
                *label,
                egui::FontId::proportional(12.0),
                theme::TEXT(),
            );
            x += *w;
            if i + 1 < cells.len() {
                ui.painter().vline(
                    x + gap * 0.5,
                    header_rect.y_range(),
                    egui::Stroke::new(1.0_f32, theme::BORDER()),
                );
                x += gap;
            }
        }
        ui.separator();

        let mut play: Option<usize> = None;
        let mut rating_set: Option<(usize, u8)> = None;
        let mut sheet_rating_set: Option<u8> = None;
        let mut queue_action: Option<(usize, bool)> = None;
        let mut sheet_fav_toggle: Option<bool> = None;
        let mut google_query: Option<(String, String)> = None;
        let mut convert_cue = false;
        let google_track = tr.t("google_track");
        let google_album = tr.t("google_album");
        let convert_menu = tr.t("convert_menu");
        let cue_order: Vec<usize> = (0..sheet.tracks.len()).collect();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, row_h, sheet.tracks.len(), |ui, range| {
                for i in range {
                    let track = &sheet.tracks[i];
                    let title = track.title.clone();
                    let artist = if track.performer.trim().is_empty() {
                        if sheet.performer.trim().is_empty() {
                            unknown_artist.clone()
                        } else {
                            sheet.performer.clone()
                        }
                    } else {
                        track.performer.clone()
                    };
                    let dur_txt = match track.end_secs {
                        Some(end) => format_time((end - track.start_secs).max(0.0)),
                        None => "—:—".into(),
                    };
                    let selected = self.cue_index == Some(i) || self.cue_marked.contains(&i);
                    let row_id = ui.id().with(("cue_row", i));
                    let (row_rect, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), row_h),
                        egui::Sense::hover(),
                    );
                    let row_resp = ui.interact(row_rect, row_id, egui::Sense::click());
                    if selected || row_resp.hovered() {
                        ui.painter().rect_filled(
                            row_rect,
                            0.0,
                            if selected {
                                theme::palette().bg_selected
                            } else {
                                theme::BG_RAISED()
                            },
                        );
                    }
                    row_resp.context_menu(|ui| {
                        if ui.button(&queue_next_label).clicked() {
                            queue_action = Some((i, true));
                            ui.close_menu();
                        }
                        if ui.button(&queue_add).clicked() {
                            queue_action = Some((i, false));
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui.button(&album_fav_add).clicked() {
                            sheet_fav_toggle = Some(true);
                            ui.close_menu();
                        }
                        if ui.button(&album_fav_clear).clicked() {
                            sheet_fav_toggle = Some(false);
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui.button(&google_track).clicked() {
                            let search_artist = if track.performer.trim().is_empty() {
                                sheet.performer.clone()
                            } else {
                                track.performer.clone()
                            };
                            google_query = Some((title.clone(), search_artist));
                            ui.close_menu();
                        }
                        if ui.button(&google_album).clicked() {
                            let album = if sheet.album.trim().is_empty() {
                                sheet.name.clone()
                            } else {
                                sheet.album.clone()
                            };
                            let album_artist = if sheet.performer.trim().is_empty() {
                                track.performer.clone()
                            } else {
                                sheet.performer.clone()
                            };
                            google_query = Some((album, album_artist));
                            ui.close_menu();
                        }
                        if ui.button(&convert_menu).clicked() {
                            convert_cue = true;
                            ui.close_menu();
                        }
                    });
                    let (title_w, artist_w) = col_widths(row_rect.width());
                    let mut x = row_rect.left();
                    let cell = |x0: f32, w: f32| {
                        egui::Rect::from_min_size(
                            egui::pos2(x0, row_rect.top()),
                            egui::vec2(w, row_h),
                        )
                    };
                    let num_rect = cell(x, num_w);
                    paint_left(
                        ui,
                        num_rect,
                        &format!("{:>3}", i + 1),
                        theme::TEXT_DIM(),
                        11.0,
                        true,
                    );
                    x += num_w + gap;
                    ui.painter().vline(
                        x - gap * 0.5,
                        row_rect.y_range(),
                        egui::Stroke::new(1.0_f32, theme::BORDER()),
                    );
                    let title_rect = cell(x, title_w);
                    paint_left(ui, title_rect, &title, theme::TEXT_BRIGHT(), 13.0, false);
                    x += title_w + gap;
                    ui.painter().vline(
                        x - gap * 0.5,
                        row_rect.y_range(),
                        egui::Stroke::new(1.0_f32, theme::BORDER()),
                    );
                    let artist_rect = cell(x, artist_w);
                    paint_left(ui, artist_rect, &artist, theme::TEXT(), 12.0, false);
                    x += artist_w + gap;
                    ui.painter().vline(
                        x - gap * 0.5,
                        row_rect.y_range(),
                        egui::Stroke::new(1.0_f32, theme::BORDER()),
                    );
                    let rating = track.rating.min(5);
                    let star_rect = cell(x, star_w);
                    let mut star_clicked = false;
                    ui.allocate_new_ui(
                        egui::UiBuilder::new()
                            .max_rect(star_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        |ui| {
                            ui.set_width(star_w);
                            ui.spacing_mut().item_spacing.x = 1.0;
                            for s in 1u8..=5 {
                                let filled = rating >= s;
                                let glyph = if filled { "★" } else { "☆" };
                                let color = if filled {
                                    theme::ACCENT()
                                } else {
                                    theme::TEXT_DIM()
                                };
                                let r = ui
                                    .add(
                                        egui::Label::new(
                                            egui::RichText::new(glyph).color(color).size(13.0),
                                        )
                                        .sense(egui::Sense::click()),
                                    )
                                    .on_hover_text(&rate_hint);
                                if r.clicked() {
                                    star_clicked = true;
                                    let next = if rating == s { 0 } else { s };
                                    rating_set = Some((i, next));
                                }
                                if r.secondary_clicked() {
                                    star_clicked = true;
                                    sheet_rating_set = Some(s);
                                }
                            }
                            let alb = ui
                                .add(
                                    egui::Label::new(
                                        egui::RichText::new("Ⓐ")
                                            .color(theme::TEXT_DIM())
                                            .size(12.0),
                                    )
                                    .sense(egui::Sense::click()),
                                )
                                .on_hover_text(&album_fav_add);
                            if alb.clicked() {
                                star_clicked = true;
                                sheet_rating_set = Some(5);
                            }
                            if alb.secondary_clicked() {
                                star_clicked = true;
                                sheet_rating_set = Some(0);
                            }
                        },
                    );
                    x += star_w + gap;
                    ui.painter().vline(
                        x - gap * 0.5,
                        row_rect.y_range(),
                        egui::Stroke::new(1.0_f32, theme::BORDER()),
                    );
                    ui.painter().text(
                        egui::pos2(
                            cell(x, dur_w).right() - 2.0,
                            row_rect.center().y,
                        ),
                        egui::Align2::RIGHT_CENTER,
                        dur_txt,
                        egui::FontId::monospace(11.0),
                        theme::TEXT_DIM(),
                    );
                    let click_on_stars = row_resp
                        .interact_pointer_pos()
                        .map(|p| star_rect.contains(p))
                        .unwrap_or(false);
                    if row_resp.secondary_clicked() && !self.cue_marked.contains(&i) {
                        self.cue_marked.clear();
                        self.cue_marked.insert(i);
                        self.cue_mark_anchor = Some(i);
                    }
                    if row_resp.clicked() && !star_clicked && !click_on_stars {
                        let mods = ui.input(|input| input.modifiers);
                        Self::mark_click(
                            &mut self.cue_marked,
                            &mut self.cue_mark_anchor,
                            &cue_order,
                            i,
                            mods.ctrl || mods.command,
                            mods.shift,
                        );
                    }
                    if row_resp.double_clicked() && !star_clicked && !click_on_stars {
                        play = Some(i);
                    }
                    if row_resp.hovered() || row_resp.contains_pointer() {
                        if let Some(pos) = ui.ctx().pointer_interact_pos() {
                            if title_rect.contains(pos)
                                && text_wider_than(ui, &title, 13.0, title_w - 4.0)
                            {
                                row_resp.show_tooltip_text(&title);
                            } else if artist_rect.contains(pos)
                                && text_wider_than(ui, &artist, 12.0, artist_w - 4.0)
                            {
                                row_resp.show_tooltip_text(&artist);
                            }
                        }
                    }
                }
            });
        if let Some(i) = play {
            self.play_cue(i);
        }
        if let Some((i, rating)) = rating_set {
            self.set_cue_track_rating(i, rating);
        }
        if let Some(rating) = sheet_rating_set {
            self.set_cue_sheet_rating(rating);
        }
        if let Some((i, front)) = queue_action {
            self.enqueue_cue(i, front);
        }
        if let Some((title, artist)) = google_query {
            self.google_search(&title, &artist);
        }
        if convert_cue {
            let jobs = self.convert_sources_for_cue();
            self.open_convert_dialog(jobs);
        }
        if let Some(add) = sheet_fav_toggle {
            let stars = if add { 5 } else { 0 };
            let count = self.cue.as_ref().map(|sheet| sheet.tracks.len()).unwrap_or(0);
            self.set_cue_sheet_rating(stars);
            if count > 0 {
                self.status_line = if add {
                    self.tr().tf("album_fav_ok", count)
                } else {
                    self.tr().tf("album_fav_cleared", count)
                };
            }
        }
    }

    fn set_cue_track_rating(&mut self, index: usize, rating: u8) {
        let rating = rating.min(5);
        let Some(sheet) = self.cue.as_mut() else {
            return;
        };
        let Some(cue_path) = sheet.path.clone() else {
            return;
        };
        let Some(track) = sheet.tracks.get_mut(index) else {
            return;
        };
        track.rating = rating;
        let key = cue::rating_key(&cue_path, track);
        self.cue_ratings.insert(key, rating);
        self.mark_persist();
    }

    fn set_cue_sheet_rating(&mut self, rating: u8) {
        let rating = rating.min(5);
        let Some(sheet) = self.cue.as_mut() else {
            return;
        };
        let Some(cue_path) = sheet.path.clone() else {
            return;
        };
        for track in &mut sheet.tracks {
            track.rating = rating;
            let key = cue::rating_key(&cue_path, track);
            self.cue_ratings.insert(key, rating);
        }
        self.mark_persist();
    }

    fn save_listening_profile(&mut self) {
        let name: String = self
            .profile_draft
            .trim()
            .chars()
            .take(40)
            .collect();
        if name.is_empty() {
            self.status_line = self.tr().t("profile_need_name");
            return;
        }
        let profile = persist::ListenProfile {
            name: name.clone(),
            dsp: self.dsp.clone(),
            eq_preset: self.eq_preset.map(|s| s.to_string()),
            output_device: self.output_device.clone(),
            prefer_exclusive: self.prefer_exclusive,
            dsd_mode: self.dsd_mode.into(),
        };
        if let Some(slot) = self.profiles.iter_mut().find(|p| p.name == name) {
            *slot = profile;
        } else if self.profiles.len() >= 24 {
            self.status_line = self.tr().t("profile_full");
            return;
        } else {
            self.profiles.push(profile);
        }
        self.active_profile = name.clone();
        self.mark_persist();
        self.status_line = self.tr().tf("profile_saved", name);
    }

    fn apply_listening_profile(&mut self, name: &str) {
        let Some(profile) = self
            .profiles
            .iter()
            .find(|p| p.name == name)
            .cloned()
        else {
            return;
        };
        self.dsp = profile.dsp.clone();
        self.eq_preset = profile.eq_preset.as_deref().and_then(eq_preset_key);
        self.apply_dsp();
        if self.prefer_exclusive != profile.prefer_exclusive {
            self.prefer_exclusive = profile.prefer_exclusive;
            self.engine
                .send(EngineCommand::SetPreferExclusive(profile.prefer_exclusive));
        }
        let mode = crate::engine::dsd_out::DsdOutputMode::from(profile.dsd_mode);
        if self.dsd_mode != mode {
            self.dsd_mode = mode;
            self.engine.send(EngineCommand::SetDsdMode(mode));
        }
        if self.output_device != profile.output_device {
            self.set_output_device(profile.output_device.clone());
        }
        if let Some(idx) = self.selected {
            if let Some(track) = self.library.tracks.get(idx).cloned() {
                self.apply_replaygain_for_track(&track);
            }
        }
        self.active_profile = profile.name.clone();
        self.mark_persist();
        self.status_line = self.tr().tf("profile_applied", profile.name);
    }

    fn delete_listening_profile(&mut self, name: &str) {
        self.profiles.retain(|p| p.name != name);
        if self.active_profile == name {
            self.active_profile.clear();
        }
        self.mark_persist();
        self.status_line = self.tr().tf("profile_deleted", name);
    }

    fn paint_profiles(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        ui.add_space(6.0);
        ui.label(egui::RichText::new(tr.t("profiles")).color(theme::TEXT_BRIGHT()).strong());
        ui.label(
            egui::RichText::new(tr.t("profiles_hint"))
                .color(theme::TEXT_DIM())
                .small(),
        );
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.profile_draft)
                    .id(egui::Id::new("hifi_profile_name"))
                    .desired_width(140.0)
                    .hint_text(tr.t("profile_name")),
            );
            if ui.button(tr.t("profile_save")).clicked() {
                self.save_listening_profile();
            }
        });
        let names: Vec<String> = self.profiles.iter().map(|p| p.name.clone()).collect();
        let mut apply: Option<String> = None;
        let mut delete: Option<String> = None;
        for name in names {
            ui.horizontal(|ui| {
                let selected = self.active_profile == name;
                if ui
                    .selectable_label(selected, egui::RichText::new(&name).color(theme::TEXT_BRIGHT()))
                    .clicked()
                    && !selected
                {
                    apply = Some(name.clone());
                }
                if ui.button(tr.t("profile_delete")).clicked() {
                    delete = Some(name.clone());
                }
            });
        }
        if let Some(name) = apply {
            self.apply_listening_profile(&name);
        }
        if let Some(name) = delete {
            self.delete_listening_profile(&name);
        }
    }

    fn begin_lyrics_query(
        &mut self,
        query: lyrics::LyricsQuery,
        local_path: PathBuf,
        pick: LyricsPick,
    ) {
        self.lyrics_seq = self.lyrics_seq.wrapping_add(1);
        let request_id = self.lyrics_seq;
        let key = query.key.clone();
        let sidecar_stem = query.sidecar_stem.clone();
        self.lyrics_key = Some(key.clone());
        self.lyrics_query = Some(query);
        self.lyrics_local_path = Some(local_path.clone());
        self.lyrics_pick = pick;
        self.lyrics_offset_secs = self
            .lyrics_offsets
            .get(&key)
            .copied()
            .unwrap_or(0.0)
            .clamp(-30.0, 30.0);
        self.lyrics = LyricsDoc::default();
        self.lyrics_track_relative = false;
        // Never stat the audio's folder on the UI thread: a stalled network
        // share would freeze the window on every track change. Check the
        // sidecar .lrc in the background, then fall back to the network.
        self.lyrics_need_duration_retry = false;
        self.lyrics_status = self.tr().t("lyrics_loading");
        match pick {
            LyricsPick::Auto | LyricsPick::Local => {
                let tx = self.lyrics_tx.clone();
                std::thread::Builder::new()
                    .name("lyrics-local".into())
                    .spawn(move || {
                        let loaded = lyrics::load_local_info(
                            &local_path,
                            sidecar_stem.as_deref(),
                        );
                        let (track_relative, doc) = match loaded {
                            Some((doc, track_relative)) => {
                                (track_relative, Some(doc))
                            }
                            None => (false, None),
                        };
                        let _ = tx.send(lyrics::LyricsMsg::LocalChecked {
                            track_key: key.clone(),
                            request_id,
                            track_relative,
                            doc,
                        });
                    })
                    .ok();
            }
            LyricsPick::Online(_) => {
                self.lyrics_need_duration_retry = true;
            }
        }
    }

    fn begin_lyrics_for(&mut self, track: &crate::library::Track) {
        // A CUE track is a range in one image. The library row is the image,
        // so look up lyrics with the title/performer/album shown in the sheet.
        if let Some(cue_track) = self.current_cue_track(Some(&track.path)).cloned() {
            if let Some(sheet) = self.cue.clone() {
                let query = lyrics::LyricsQuery::from_cue(&sheet, &cue_track, Some(track));
                if self.lyrics_key.as_deref() == Some(query.key.as_str()) {
                    return;
                }
                self.begin_lyrics_query(query, track.path.clone(), LyricsPick::Auto);
                return;
            }
        }
        let query = lyrics::LyricsQuery::from_track(track);
        if self.lyrics_key.as_deref() == Some(query.key.as_str())
            && (self.lyrics_pick != LyricsPick::Auto || !self.lyrics.lines.is_empty())
        {
            return;
        }
        self.begin_lyrics_query(query, track.path.clone(), LyricsPick::Auto);
    }

    /// Lyrics for one CUE track, using the metadata displayed in its playlist.
    fn begin_lyrics_for_cue(&mut self, sheet: &cue::CueSheet, index: usize) {
        let Some(cue_track) = sheet.tracks.get(index) else {
            return;
        };
        let fallback = self
            .library
            .tracks
            .iter()
            .find(|track| m3u::same_path(&track.path, &cue_track.audio));
        let query = lyrics::LyricsQuery::from_cue(sheet, cue_track, fallback);
        let local_path = cue_track.audio.clone();
        self.begin_lyrics_query(query, local_path, LyricsPick::Auto);
    }

    /// Re-run the current track's lookup against one manually picked source.
    fn request_lyrics_pick(&mut self, pick: LyricsPick) {
        let (query, local_path) = match (
            self.lyrics_query.clone(),
            self.lyrics_local_path.clone(),
        ) {
            (Some(query), Some(path)) => (query, path),
            _ => {
                let Some(track) = self
                    .selected
                    .and_then(|index| self.library.tracks.get(index))
                    .cloned()
                else {
                    return;
                };
                (lyrics::LyricsQuery::from_track(&track), track.path.clone())
            }
        };
        self.begin_lyrics_query(query, local_path, pick);
    }

    fn lyrics_provider_label(&self, id: &str) -> String {
        lyrics::LyricsProvider::from_id(id)
            .map(|provider| self.tr().t(provider.label_key()))
            .unwrap_or_else(|| id.to_string())
    }

    /// Persist a fetched online lyric next to the audio file. Long containers
    /// use the track-numbered sidecar stem from `LyricsQuery`.
    fn save_lyrics_async(&self) {
        if self.lyrics.lines.is_empty() {
            return;
        }
        let (Some(query), Some(audio_path)) = (
            self.lyrics_query.as_ref(),
            self.lyrics_local_path.as_ref(),
        ) else {
            return;
        };
        let doc = self.lyrics.clone();
        let audio_path = audio_path.clone();
        let sidecar_stem = query.sidecar_stem.clone();
        let _ = std::thread::Builder::new()
            .name("lyrics-save".into())
            .spawn(move || {
                let _ = lyrics::save_local(&doc, &audio_path, sidecar_stem.as_deref());
            });
    }

    /// Adjust lyrics timeline: positive = earlier (向前), negative = later (向后).
    fn nudge_lyrics_offset(&mut self, delta: f64) {
        let next = (self.lyrics_offset_secs + delta).clamp(-30.0, 30.0);
        if (next - self.lyrics_offset_secs).abs() < 0.001 {
            return;
        }
        self.lyrics_offset_secs = next;
        if let Some(key) = self.lyrics_key.clone() {
            if next.abs() < 0.001 {
                self.lyrics_offsets.remove(&key);
                self.lyrics_offset_secs = 0.0;
            } else {
                self.lyrics_offsets.insert(key, next);
            }
            self.mark_persist();
        }
    }

    fn reset_lyrics_offset(&mut self) {
        if self.lyrics_offset_secs.abs() < 0.001 && self.lyrics_key.is_none() {
            return;
        }
        self.lyrics_offset_secs = 0.0;
        if let Some(key) = self.lyrics_key.as_ref() {
            self.lyrics_offsets.remove(key);
        }
        self.mark_persist();
    }

    fn poll_lyrics(&mut self, duration_secs: f64) {
        while let Ok(msg) = self.lyrics_rx.try_recv() {
            match msg {
                LyricsMsg::Ready {
                    track_key,
                    request_id,
                    doc,
                } => {
                    if self.lyrics_key.as_deref() == Some(track_key.as_str())
                        && request_id == self.lyrics_seq
                    {
                        self.lyrics = doc;
                        self.lyrics_track_relative = self
                            .lyrics_query
                            .as_ref()
                            .is_some_and(|query| query.start_secs.is_some());
                        self.lyrics_need_duration_retry = false;
                        self.lyrics_status = match self.lyrics.source {
                            LyricsSource::Local => self.tr().t("lyrics_local"),
                            LyricsSource::Network => {
                                if self.lyrics.provider.is_empty() {
                                    self.tr().t("lyrics_network")
                                } else {
                                    let provider =
                                        self.lyrics_provider_label(&self.lyrics.provider);
                                    format!(
                                        "{} · {}",
                                        self.tr().t("lyrics_network"),
                                        provider
                                    )
                                }
                            }
                            LyricsSource::None => String::new(),
                        };
                        if self.lyrics.source == LyricsSource::Network {
                            self.save_lyrics_async();
                        }
                    }
                }
                LyricsMsg::Failed {
                    track_key,
                    request_id,
                    message,
                } => {
                    if self.lyrics_key.as_deref() == Some(track_key.as_str())
                        && request_id == self.lyrics_seq
                        && self.lyrics.lines.is_empty()
                    {
                        self.lyrics_need_duration_retry = false;
                        self.lyrics_status = if message.is_empty()
                            || message.contains("no lyrics")
                            || message.contains("no songs")
                            || message.contains("no hits")
                            || message.contains("no matching")
                            || message.contains("empty")
                        {
                            self.tr().t("lyrics_none")
                        } else {
                            message
                        };
                    }
                }
                LyricsMsg::LocalChecked {
                    track_key,
                    request_id,
                    track_relative,
                    doc,
                } => {
                    if self.lyrics_key.as_deref() == Some(track_key.as_str())
                        && request_id == self.lyrics_seq
                    {
                        if let Some(doc) = doc {
                            self.lyrics = doc;
                            self.lyrics_track_relative = track_relative;
                            self.lyrics_need_duration_retry = false;
                            self.lyrics_status = self.tr().t("lyrics_local");
                        } else if self.lyrics_pick == LyricsPick::Local {
                            self.lyrics_need_duration_retry = false;
                            self.lyrics_status = self.tr().t("lyrics_local_missing");
                        } else {
                            // No local file: allow the network lookup once the
                            // engine knows the duration.
                            self.lyrics_need_duration_retry = true;
                        }
                    }
                }
            }
        }
        if self.lyrics_need_duration_retry
            && matches!(self.lyrics_pick, LyricsPick::Auto | LyricsPick::Online(_))
        {
            if let Some(query) = self.lyrics_query.clone() {
                let lookup_duration = query.duration(duration_secs);
                if self.lyrics_key.as_deref() == Some(query.key.as_str())
                    && lookup_duration >= 1.0
                {
                    self.lyrics_need_duration_retry = false;
                    let provider = match self.lyrics_pick {
                        LyricsPick::Online(provider) => Some(provider),
                        _ => None,
                    };
                    lyrics::fetch_async(
                        query.key,
                        self.lyrics_seq,
                        query.title,
                        query.artist,
                        query.album,
                        lookup_duration,
                        provider,
                        self.lyrics_tx.clone(),
                    );
                }
            }
        }
    }

    fn visible_indices(&mut self) -> Vec<usize> {
        self.rebuild_visible_cache();
        self.visible_rows.clone()
    }

    fn rebuild_visible_cache(&mut self) {
        self.refresh_playlist_rows();
        let gen = self.library.generation();
        if self.list_cache_valid
            && self.list_cache_gen == gen
            && self.list_cache_query == self.query
            && self.list_cache_filter == self.lib_filter
        {
            return;
        }
        let q = self.query.trim().to_lowercase();
        if !q.is_empty()
            && (self.search_blob_gen != gen || self.search_blobs.len() != self.library.tracks.len())
        {
            self.search_blobs = self.library.tracks.iter().map(search_text).collect();
            self.search_blob_gen = gen;
        }
        let blobs = if q.is_empty() {
            None
        } else {
            Some(self.search_blobs.as_slice())
        };
        self.visible_rows = match &self.lib_filter {
            LibFilter::Cue { .. } => Vec::new(),
            LibFilter::Playlist { .. } => {
                if q.is_empty() {
                    self.playlist_rows.clone()
                } else {
                    self.playlist_rows
                        .iter()
                        .copied()
                        .filter(|&idx| {
                            blobs
                                .and_then(|rows| rows.get(idx))
                                .is_some_and(|blob| blob.contains(&q))
                        })
                        .collect()
                }
            }
            LibFilter::All => self.library.filtered_with(&self.query, None, false, blobs),
            LibFilter::Favorites => self.library.filtered_with(&self.query, None, true, blobs),
            LibFilter::Folder(path) => {
                self.library
                    .filtered_with(&self.query, Some(path.as_path()), false, blobs)
            }
        };
        self.list_cache_valid = true;
        self.list_cache_gen = gen;
        self.list_cache_query = self.query.clone();
        self.list_cache_filter = self.lib_filter.clone();
    }

    /// Map playlist paths onto current library indices. Rewrites paths to the
    /// stored library path so later frames compare equal without allocating.
    fn refresh_playlist_rows(&mut self) {
        let Some(paths) = (match &self.lib_filter {
            LibFilter::Playlist { paths, .. } => Some(paths.clone()),
            _ => None,
        }) else {
            self.playlist_rows.clear();
            return;
        };
        let fresh = paths.len() == self.playlist_rows.len()
            && paths.iter().zip(&self.playlist_rows).all(|(path, &idx)| {
                self.library
                    .tracks
                    .get(idx)
                    .is_some_and(|track| track.path == *path)
            });
        if fresh {
            return;
        }
        let mut by_path: HashMap<String, usize> =
            HashMap::with_capacity(self.library.tracks.len());
        for (idx, track) in self.library.tracks.iter().enumerate() {
            by_path.entry(m3u::path_key(&track.path)).or_insert(idx);
        }
        let mut rows = Vec::with_capacity(paths.len());
        let mut canon = Vec::with_capacity(paths.len());
        for path in &paths {
            let Some(&idx) = by_path.get(&m3u::path_key(path)) else {
                continue;
            };
            let Some(track) = self.library.tracks.get(idx) else {
                continue;
            };
            canon.push(track.path.clone());
            rows.push(idx);
        }
        self.playlist_rows = rows;
        if let LibFilter::Playlist { paths, .. } = &mut self.lib_filter {
            *paths = canon;
        }
    }

    fn set_play_mode(&mut self, mode: PlaybackMode) {
        self.mode = mode;
        self.shuffle = matches!(mode, PlaybackMode::Shuffle);
        self.engine.send(EngineCommand::SetMode(mode));
        self.prime_following_track();
    }

    fn prime_following_track(&mut self) {
        if self.cue_index.is_some() && matches!(self.lib_filter, LibFilter::Cue { .. }) {
            self.engine.send(EngineCommand::DropPrime);
            return;
        }
        if matches!(self.sleep, SleepPlan::EndOfTrack) {
            self.engine.send(EngineCommand::DropPrime);
            return;
        }
        if self.mode != PlaybackMode::RepeatOne {
            loop {
                let Some(item) = self.play_queue.front().cloned() else {
                    break;
                };
                match item {
                    QueueItem::Library(path) => {
                        if self
                            .library
                            .tracks
                            .iter()
                            .any(|track| m3u::same_path(&track.path, &path))
                        {
                            self.engine.send(EngineCommand::PrimeNext(path));
                            return;
                        }
                        self.play_queue.pop_front();
                    }
                    QueueItem::Cue(_) => {
                        // A CUE item is a range; priming the whole image would
                        // play the wrong audio. Play it through the normal queue path.
                        self.engine.send(EngineCommand::DropPrime);
                        return;
                    }
                }
            }
        }
        let Some(next_idx) = self.next_visible_index(1) else {
            // Nothing to follow (end of list, or shuffle with an empty queue).
            // Drop a stale prime so a removed queue head cannot still gapless-start.
            self.engine.send(EngineCommand::DropPrime);
            return;
        };
        if let Some(t) = self.library.tracks.get(next_idx) {
            self.engine.send(EngineCommand::PrimeNext(t.path.clone()));
        } else {
            self.engine.send(EngineCommand::DropPrime);
        }
    }

    fn arm_queue_skip(&mut self) {
        self.skip_queue_pop = true;
        self.skip_anchor_cmd = self.last_engine_cmd.clone();
    }

    /// Play one queued item. Returns false for a missing library file so the
    /// caller can drop it and try the next queued item.
    fn play_queued_item(&mut self, item: QueueItem) -> bool {
        match item {
            QueueItem::Library(path) => {
                let Some(idx) = self
                    .library
                    .tracks
                    .iter()
                    .position(|track| m3u::same_path(&track.path, &path))
                else {
                    return false;
                };
                let changed = self
                    .engine
                    .snapshot()
                    .path
                    .as_ref()
                    .is_none_or(|playing| !m3u::same_path(playing, &path));
                if changed {
                    self.arm_queue_skip();
                }
                self.play_index(idx);
                true
            }
            QueueItem::Cue(cue_item) => {
                let same_sheet = self
                    .cue
                    .as_ref()
                    .and_then(|sheet| sheet.path.as_deref())
                    .is_some_and(|path| m3u::same_path(path, &cue_item.cue_path));
                if !same_sheet {
                    self.open_cue_files(std::slice::from_ref(&cue_item.cue_path));
                }
                let Some((index, target)) = self.cue.as_ref().and_then(|sheet| {
                    if !sheet
                        .path
                        .as_deref()
                        .is_some_and(|path| m3u::same_path(path, &cue_item.cue_path))
                    {
                        return None;
                    }
                    let index = sheet
                        .tracks
                        .iter()
                        .position(|track| track.number == cue_item.track_number)?;
                    Some((index, sheet.tracks[index].audio.clone()))
                }) else {
                    return false;
                };
                let changed = self
                    .engine
                    .snapshot()
                    .path
                    .as_ref()
                    .is_none_or(|playing| !m3u::same_path(playing, &target));
                if changed {
                    self.arm_queue_skip();
                }
                self.play_cue(index);
                true
            }
        }
    }

    fn enqueue(&mut self, idx: usize, front: bool) {
        let Some(track) = self.library.tracks.get(idx) else {
            return;
        };
        let title = track.title.clone();
        let path = track.path.clone();
        if front {
            self.play_queue.push_front(QueueItem::Library(path));
            self.status_line = self.tr().tf("queue_next_ok", title);
        } else {
            self.play_queue.push_back(QueueItem::Library(path));
            self.status_line = self.tr().tf("queue_added", title);
        }
        self.prime_following_track();
    }

    /// Queue one track from the open CUE sheet. The item stores the sheet path
    /// and track number, so it still resolves if the sheet is reopened later.
    fn enqueue_cue(&mut self, index: usize, front: bool) {
        let Some(sheet) = self.cue.as_ref() else {
            return;
        };
        let Some(cue_path) = sheet.path.clone() else {
            return;
        };
        let Some(track) = sheet.tracks.get(index) else {
            return;
        };
        let title = track.title.clone();
        let artist = if !track.performer.trim().is_empty() {
            track.performer.clone()
        } else {
            sheet.performer.clone()
        };
        let item = QueueItem::Cue(CueQueueItem {
            cue_path,
            track_number: track.number,
            title: title.clone(),
            artist,
        });
        if front {
            self.play_queue.push_front(item);
            self.status_line = self.tr().tf("queue_next_ok", title);
        } else {
            self.play_queue.push_back(item);
            self.status_line = self.tr().tf("queue_added", title);
        }
        self.prime_following_track();
    }

    fn arm_sleep_minutes(&mut self, mins: u64) {
        self.sleep = SleepPlan::minutes_from_now(mins);
        self.status_line = self.tr().tf("sleep_started", mins);
    }

    fn arm_sleep_end_of_track(&mut self) {
        self.sleep = SleepPlan::EndOfTrack;
        self.engine.send(EngineCommand::DropPrime);
        self.status_line = self.tr().t("sleep_end_armed");
    }

    fn cancel_sleep(&mut self) {
        if matches!(self.sleep, SleepPlan::Off) {
            return;
        }
        self.sleep = SleepPlan::Off;
        self.prime_following_track();
        self.status_line = self.tr().t("sleep_off");
    }

    fn fire_sleep(&mut self) {
        self.sleep = SleepPlan::Off;
        self.advance_armed = false;
        self.engine.send(EngineCommand::DropPrime);
        self.engine.send(EngineCommand::Pause);
        self.status_line = self.tr().t("sleep_fired");
    }

    fn poll_sleep(&mut self, ctx: &egui::Context, snap_finished: bool) {
        if self.sleep.due(Instant::now()) {
            self.fire_sleep();
            return;
        }
        if matches!(self.sleep, SleepPlan::EndOfTrack) && snap_finished && self.advance_armed {
            self.fire_sleep();
            return;
        }
        if matches!(self.sleep, SleepPlan::Deadline(_)) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn sleep_menu(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        let label = match self.sleep {
            SleepPlan::Off => tr.t("sleep"),
            SleepPlan::Deadline(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                tr.tf("sleep_left", format_time(left.as_secs_f64()))
            }
            SleepPlan::EndOfTrack => tr.t("sleep_end_short"),
        };
        ui.menu_button(
            egui::RichText::new(label).color(theme::TEXT_BRIGHT()),
            |ui| {
            for mins in [15_u64, 30, 45, 60, 90] {
                if ui.button(tr.tf("sleep_min", mins)).clicked() {
                    self.arm_sleep_minutes(mins);
                    ui.close_menu();
                }
            }
            if ui.button(tr.t("sleep_end_track")).clicked() {
                self.arm_sleep_end_of_track();
                ui.close_menu();
            }
            if !matches!(self.sleep, SleepPlan::Off) && ui.button(tr.t("sleep_cancel")).clicked() {
                self.cancel_sleep();
                ui.close_menu();
            }
        });
    }

    fn draw_queue_panel(&mut self, ui: &mut egui::Ui, tr: &crate::i18n::Tr) {
        ui.horizontal(|ui| {
            if ui.button(tr.t("queue_clear")).clicked() {
                self.play_queue.clear();
                self.prime_following_track();
            }
            let cue_current = if matches!(self.lib_filter, LibFilter::Cue { .. }) {
                self.cue_index
            } else {
                None
            };
            if self.selected.is_some() || cue_current.is_some() {
                if ui.button(tr.t("queue_add_current")).clicked() {
                    if let Some(index) = cue_current {
                        self.enqueue_cue(index, false);
                    } else if let Some(idx) = self.selected {
                        self.enqueue(idx, false);
                    }
                }
            }
        });
        if self.play_queue.is_empty() {
            ui.label(
                egui::RichText::new(tr.t("queue_empty"))
                    .color(theme::TEXT_DIM())
                    .small(),
            );
            return;
        }
        let remove_label = tr.t("queue_remove");
        let items: Vec<QueueItem> = self.play_queue.items().to_vec();
        let mut remove_at: Option<usize> = None;
        let mut play_at: Option<usize> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (row, item) in items.iter().enumerate() {
                    let title = match item {
                        QueueItem::Library(path) => self
                            .library
                            .tracks
                            .iter()
                            .find(|track| m3u::same_path(&track.path, path))
                            .map(|track| track.title.clone())
                            .unwrap_or_else(|| {
                                path.file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string())
                            }),
                        QueueItem::Cue(cue) => cue.title.clone(),
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("{:>2}", row + 1))
                                .monospace()
                                .small()
                                .color(theme::TEXT_DIM()),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new(&title).color(theme::TEXT_BRIGHT()),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            play_at = Some(row);
                        }
                        if ui.button(&remove_label).clicked() {
                            remove_at = Some(row);
                        }
                    });
                }
            });
        if play_at.is_some() {
            remove_at = None;
        }
        if let Some(row) = play_at {
            let item = self.play_queue.items().get(row).cloned();
            self.play_queue.remove(row);
            if let Some(item) = item {
                let _ = self.play_queued_item(item);
            }
            self.prime_following_track();
        } else if let Some(row) = remove_at {
            self.play_queue.remove(row);
            self.prime_following_track();
        }
    }

    fn next_visible_index(&mut self, dir: i32) -> Option<usize> {
        let indices = self.visible_indices();
        if indices.is_empty() {
            return None;
        }
        let cur_pos = self
            .selected
            .and_then(|s| indices.iter().position(|&i| i == s))
            .unwrap_or(0);
        let n = indices.len();
        let shuffle = self.shuffle || self.mode == PlaybackMode::Shuffle;
        if shuffle {
            return None;
        }
        let next_pos = if self.mode == PlaybackMode::RepeatOne && dir > 0 {
            cur_pos
        } else {
            let i = cur_pos as isize + dir as isize;
            if i < 0 {
                if self.mode == PlaybackMode::RepeatAll {
                    n - 1
                } else {
                    return None; // already at first — no wrap
                }
            } else if i as usize >= n {
                if self.mode == PlaybackMode::RepeatAll {
                    0
                } else {
                    return None; // already at last — no wrap
                }
            } else {
                i as usize
            }
        };
        indices.get(next_pos).copied()
    }

    fn play_next(&mut self, dir: i32) {
        if dir > 0 && self.mode != PlaybackMode::RepeatOne {
            while let Some(item) = self.play_queue.pop_front() {
                if self.play_queued_item(item) {
                    return;
                }
            }
        }
        if matches!(self.lib_filter, LibFilter::Cue { .. }) && self.cue.is_some() {
            self.play_cue_step(dir);
            return;
        }
        let indices = self.visible_indices();
        if indices.is_empty() {
            return;
        }
        let cur_pos = self
            .selected
            .and_then(|s| indices.iter().position(|&i| i == s))
            .unwrap_or(0);
        let n = indices.len();
        let shuffle = self.shuffle || self.mode == PlaybackMode::Shuffle;
        let next_pos = if shuffle && !(self.mode == PlaybackMode::RepeatOne && dir > 0) {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut h = DefaultHasher::new();
            cur_pos.hash(&mut h);
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .hash(&mut h);
            (h.finish() as usize) % n
        } else if self.mode == PlaybackMode::RepeatOne && dir > 0 {
            cur_pos
        } else {
            let i = cur_pos as isize + dir as isize;
            if i < 0 {
                if self.mode == PlaybackMode::RepeatAll || shuffle {
                    n - 1
                } else {
                    // Sequential/RepeatOne at the first track: no wrap and no restart.
                    return;
                }
            } else if i as usize >= n {
                if self.mode == PlaybackMode::RepeatAll || shuffle {
                    0
                } else {
                    // Sequential at the last track: stop here instead of reloading
                    // the last track forever. The engine holds the finished session;
                    // the play button can still restart it on demand.
                    return;
                }
            } else {
                i as usize
            }
        };
        self.play_index(indices[next_pos]);
    }

    fn import_files(&mut self) {
        let filter = self.tr().t("audio_filter");
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(
                &filter,
                &[
                    "mp3", "flac", "wav", "ogg", "opus", "m4a", "aac", "aiff", "dsf", "dff",
                    "iso",
                ],
            )
            .pick_files()
        {
            self.import_paths(files, Vec::new());
        }
    }

    fn import_folder(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            self.status_line = self.tr().t("importing");
            self.import_paths(Vec::new(), vec![folder]);
        }
    }

    fn import_library_dialog(&mut self) {
        let filter = self.tr().t("library_filter");
        if let Some(path) = rfd::FileDialog::new()
            .add_filter(&filter, &["json", "bak", "bak2"])
            .pick_file()
        {
            self.import_library_file(&path);
        }
    }

    fn import_library_file(&mut self, path: &Path) {
        match persist::read_state_file(path) {
            Ok(mut state) => {
                persist::repair_library_text(&mut state.library);
                let keep_path = self
                    .selected
                    .and_then(|i| self.library.tracks.get(i).map(|t| t.path.clone()));
                let (tracks, roots) = self.library.merge_imported(state.library);
                if tracks > 0 || roots > 0 {
                    self.selected = keep_path
                        .and_then(|p| self.library.tracks.iter().position(|t| t.path == p));
                    self.invalidate_list_view();
                    self.cover_miss.clear();
                    self.cover_decode_miss.clear();
                    self.status_line = self.tr().tf2("lib_imported", tracks, roots);
                    self.mark_persist();
                    // Import must survive an immediate exit: wait for any older
                    // background snapshot, then write the merged catalog now.
                    self.wait_for_library_save();
                    self.save_state_now();
                    if self.persist_dirty {
                        self.status_line = self.tr().t("lib_save_failed");
                    }
                } else {
                    self.status_line = self.tr().t("lib_import_empty");
                }
            }
            Err(e) => {
                self.status_line = self.tr().tf("lib_import_fail", format!("{e:#}"));
            }
        }
    }

    fn open_m3u_dialog(&mut self) {
        let filter = self.tr().t("m3u_filter");
        if let Some(path) = rfd::FileDialog::new()
            .add_filter(&filter, &["m3u8", "m3u"])
            .pick_file()
        {
            self.open_m3u_files(&[path]);
        }
    }

    fn save_m3u_dialog(&mut self) {
        if matches!(self.lib_filter, LibFilter::Cue { .. }) {
            self.status_line = self.tr().t("cue_not_m3u");
            return;
        }
        self.refresh_playlist_rows();
        let indices = match &self.lib_filter {
            LibFilter::Playlist { .. } => self.playlist_rows.clone(),
            _ => self.visible_indices(),
        };
        if indices.is_empty() {
            self.status_line = self.tr().t("m3u_save_empty");
            return;
        }
        let default_name = self.default_m3u_name();
        let filter = self.tr().t("m3u_filter");
        let Some(mut path) = rfd::FileDialog::new()
            .add_filter(&filter, &["m3u8"])
            .set_file_name(&default_name)
            .save_file()
        else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("m3u8");
        }
        let items: Vec<m3u::M3uItem> = indices
            .iter()
            .filter_map(|&idx| {
                let track = self.library.tracks.get(idx)?;
                Some(m3u::M3uItem {
                    path: track.path.clone(),
                    artist: track.artist.clone(),
                    title: track.title.clone(),
                    duration_secs: track.duration_secs,
                })
            })
            .collect();
        let text = m3u::write_m3u(&items);
        match std::fs::write(&path, text.as_bytes()) {
            Ok(()) => {
                let name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| default_name);
                self.status_line = self
                    .tr()
                    .t("m3u_saved")
                    .replace("{0}", &name)
                    .replace("{1}", &items.len().to_string());
            }
            Err(_) => {
                self.status_line = self.tr().t("m3u_write_fail");
            }
        }
    }

    fn default_m3u_name(&self) -> String {
        let stem = match &self.lib_filter {
            LibFilter::Playlist { name, .. } => Path::new(name)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned()),
            LibFilter::Folder(path) => path.file_name().map(|s| s.to_string_lossy().into_owned()),
            LibFilter::Cue { name } => Some(name.clone()),
            LibFilter::All | LibFilter::Favorites => None,
        };
        match stem {
            Some(stem) if !stem.trim().is_empty() => format!("{}.m3u8", stem.trim()),
            _ => "playlist.m3u8".into(),
        }
    }

    /// Load one or more playlists as the session queue, in file order.
    fn open_m3u_files(&mut self, files: &[PathBuf]) {
        self.clear_cue();
        let mut known: HashMap<String, PathBuf> = HashMap::with_capacity(self.library.tracks.len());
        for track in &self.library.tracks {
            known
                .entry(m3u::path_key(&track.path))
                .or_insert_with(|| track.path.clone());
        }
        let mut parsed_paths = Vec::new();
        let mut skipped_remote = 0usize;
        let mut missing = 0usize;
        let mut name = String::new();
        let mut any_read = false;
        for file in files {
            let bytes = match std::fs::read(file) {
                Ok(bytes) => bytes,
                Err(_) => {
                    missing += 1;
                    continue;
                }
            };
            any_read = true;
            if name.is_empty() {
                name = file
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "playlist.m3u8".into());
            }
            let text = m3u::decode_playlist_bytes(&bytes, m3u::is_m3u8(file));
            let base = file.parent().unwrap_or_else(|| Path::new("."));
            let parsed = m3u::parse(&text, base);
            skipped_remote += parsed.skipped_remote;
            for path in parsed.paths {
                if !crate::library::is_audio_path(&path) {
                    missing += 1;
                    continue;
                }
                let key = m3u::path_key(&path);
                if let Some(existing) = known.get(&key) {
                    parsed_paths.push(existing.clone());
                } else if path.is_file() {
                    known.insert(key, path.clone());
                    parsed_paths.push(path);
                } else {
                    missing += 1;
                }
            }
        }
        if parsed_paths.is_empty() {
            self.status_line = if any_read {
                self.tr()
                    .t("m3u_empty")
                    .replace("{0}", &missing.to_string())
                    .replace("{1}", &skipped_remote.to_string())
            } else {
                self.tr().t("m3u_read_fail")
            };
            return;
        }
        let keep = self
            .selected
            .and_then(|idx| self.library.tracks.get(idx).map(|track| track.path.clone()));
        let added = self.library.add_files(parsed_paths.iter().cloned());
        if let Some(path) = keep {
            self.selected = self
                .library
                .tracks
                .iter()
                .position(|track| m3u::same_path(&track.path, &path));
        }
        self.lib_filter = LibFilter::Playlist {
            name: name.clone(),
            paths: parsed_paths,
        };
        self.playlist_rows.clear();
        self.refresh_playlist_rows();
        let count = self.playlist_rows.len();
        if added > 0 {
            self.mark_persist();
            self.flush_persist_if_dirty();
        }
        if count == 0 {
            self.lib_filter = LibFilter::All;
            self.playlist_rows.clear();
            self.status_line = self
                .tr()
                .t("m3u_empty")
                .replace("{0}", &missing.to_string())
                .replace("{1}", &skipped_remote.to_string());
            return;
        }
        self.status_line = self
            .tr()
            .t("m3u_opened")
            .replace("{0}", &name)
            .replace("{1}", &count.to_string())
            .replace("{2}", &missing.to_string())
            .replace("{3}", &skipped_remote.to_string());
    }

    /// Shared import path for file dialogs and drag-drop.
    fn import_paths(&mut self, files: Vec<PathBuf>, folders: Vec<PathBuf>) {
        let mut n = 0usize;
        if !files.is_empty() {
            n += self.library.add_files(files);
        }
        for folder in folders {
            n += self.library.add_folder(&folder);
            self.reveal_library_folder(folder);
        }
        if n > 0 {
            self.status_line = self.tr().tf("imported_files", n);
            self.mark_persist();
            self.flush_persist_if_dirty();
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<_> = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        let mut files = Vec::new();
        let mut folders = Vec::new();
        let mut playlists = Vec::new();
        let mut cues = Vec::new();
        for f in dropped {
            let Some(path) = f.path else {
                continue;
            };
            if path.is_dir() {
                folders.push(path);
            } else if cue::is_cue(&path) {
                cues.push(path);
            } else if m3u::is_playlist(&path) {
                playlists.push(path);
            } else {
                files.push(path);
            }
        }
        if files.is_empty() && folders.is_empty() && playlists.is_empty() && cues.is_empty() {
            return;
        }
        if !files.is_empty() || !folders.is_empty() {
            self.status_line = self.tr().t("importing");
            self.import_paths(files, folders);
        }
        if !playlists.is_empty() {
            self.open_m3u_files(&playlists);
        }
        if !cues.is_empty() {
            self.open_cue_files(&cues);
        }
    }

    fn seek_by(&mut self, delta_secs: f64) {
        let snap = self.engine.snapshot();
        if snap.path.is_none() {
            return;
        }
        self.clear_page_play();
        let dur = snap.duration_secs.max(0.0);
        let pos = (snap.position_secs + delta_secs).clamp(0.0, (dur - 0.05).max(0.0));
        self.engine.send(EngineCommand::Seek(pos));
    }

    /// Move to the previous (`dir < 0`) or next (`dir > 0`) displayed page.
    fn seek_page(&mut self, dir: i32) {
        let snap = self.engine.snapshot();
        if snap.path.is_none() {
            return;
        }
        self.clear_page_play();
        let (start, _) = self.visible_page(&snap);
        let span = self.view_secs.max(0.5);
        let dur = snap.duration_secs.max(0.0);
        let target = if dir < 0 {
            (start - span).max(0.0)
        } else {
            (start + span).min((dur - span).max(0.0))
        };
        self.view_start = Some(target);
        self.view_follow = true;
        self.engine.send(EngineCommand::SetView {
            start: Some(target),
            secs: span,
        });
        self.engine.send(EngineCommand::Seek(target.min((dur - 0.05).max(0.0))));
    }

    fn clear_page_play(&mut self) {
        self.page_play = None;
        self.page_play_pending = false;
    }

    /// The page drawn for the current playhead, matching the engine page grid.
    fn visible_page(&self, snap: &crate::engine::player::PlayerSnapshot) -> (f64, f64) {
        if snap.live_window_secs > 0.05 {
            let start = snap.live_window_start.max(0.0);
            return (start, start + snap.live_window_secs);
        }
        let pos = snap.position_secs.max(0.0);
        let span = self.view_secs.max(0.5);
        let start = if pos <= 0.0 {
            0.0
        } else {
            (pos / span).floor() * span
        };
        let end = (start + span).min(snap.duration_secs.max(start + 0.05));
        (start, end)
    }

    fn begin_range_play(&mut self, snap: &crate::engine::player::PlayerSnapshot, mut start: f64, mut end: f64) {
        if let Some(track) = self.current_cue_track(snap.path.as_deref()) {
            let cue_end = track.end_secs.unwrap_or(snap.duration_secs);
            start = start.max(track.start_secs);
            end = end.min(cue_end.max(start + 0.05));
        }
        if end <= start {
            return;
        }
        let stop_at = if end - start > 0.08 {
            end - 0.04
        } else {
            end
        };
        self.page_play_pending = false;
        self.page_play = Some(PagePlay {
            start,
            stop_at,
            from: snap.position_secs,
            armed: false,
        });
        self.advance_armed = false;
        self.engine.send(EngineCommand::DropPrime);
        self.engine.send(EngineCommand::Seek(start));
        if !snap.playing || snap.finished {
            self.engine.send(EngineCommand::Resume);
        }
    }

    fn begin_page_play(&mut self, snap: &crate::engine::player::PlayerSnapshot) {
        if let Some((a, b)) = self.viz_sel {
            let start = a.min(b);
            let end = a.max(b);
            if end - start >= 0.04 {
                self.begin_range_play(snap, start, end);
                return;
            }
        }
        let (start, end) = self.visible_page(snap);
        self.begin_range_play(snap, start, end);
    }

    fn send_view(&mut self) {
        self.engine.send(EngineCommand::SetView {
            start: self.view_start,
            secs: self.view_secs.max(0.5),
        });
    }

    /// Fit the visible window to the dragged selection.
    fn fit_view_to_selection(&mut self) {
        let Some((a, b)) = self.viz_sel else {
            return;
        };
        let snap = self.engine.snapshot();
        let duration = snap.duration_secs.max(0.0);
        let mut start = a.min(b).max(0.0);
        let mut end = a.max(b);
        if duration > 0.0 {
            end = end.min(duration);
            start = start.min(end);
        }
        let mut span = (end - start).max(0.05);
        if span < 0.5 {
            let mid = (start + end) * 0.5;
            span = 0.5;
            start = (mid - span * 0.5).max(0.0);
            if duration > 0.0 && start + span > duration {
                start = (duration - span).max(0.0);
            }
        }
        if duration > 0.0 {
            span = span.min(duration.max(0.5));
            start = Self::clamp_view_start(start, span, duration);
        }
        self.view_secs = span;
        self.view_start = Some(start);
        self.view_follow = Self::playhead_in_view(snap.position_secs, start, span);
        self.send_view();
    }

    fn clamp_view_start(start: f64, secs: f64, duration: f64) -> f64 {
        if duration <= secs {
            0.0
        } else {
            start.clamp(0.0, duration - secs)
        }
    }

    /// Zoom around `anchor`. If zoom-out is already at the limit, pan so more
    /// of the track enters from the side under the mouse.
    fn zoom_view(&mut self, scroll_y: f32, anchor: f64, snap: &crate::engine::player::PlayerSnapshot) {
        if scroll_y.abs() < f32::EPSILON {
            return;
        }
        let duration = snap.duration_secs.max(0.0);
        let live = snap.live_window_secs > 0.05;
        let old_start = if let Some(start) = self.view_start {
            start
        } else if live {
            snap.live_window_start.max(0.0)
        } else {
            0.0
        };
        let near_end = duration > 0.0
            && live
            && snap.live_window_start + snap.live_window_secs >= duration - 0.05;
        let old_secs = if live && (snap.live_window_secs + 0.1 >= self.view_secs || near_end) {
            snap.live_window_secs
        } else {
            self.view_secs
        }
        .clamp(0.5, 3600.0);
        let zoom_cap = 32.0_f64.max(old_secs);
        let max_secs = if duration > 0.5 {
            zoom_cap.min(duration)
        } else {
            zoom_cap
        };
        let zoom_out = scroll_y < 0.0;
        if zoom_out && old_secs + 0.01 >= max_secs {
            let center = old_start + old_secs * 0.5;
            let step = old_secs * 0.25;
            let next = if anchor < center {
                old_start - step
            } else {
                old_start + step
            };
            let start = Self::clamp_view_start(next, old_secs, duration.max(old_secs));
            self.view_secs = old_secs.max(0.5);
            self.view_start = Some(start);
            self.view_follow = Self::playhead_in_view(snap.position_secs, start, old_secs);
            self.send_view();
            return;
        }
        let factor = if scroll_y > 0.0 { 1.0 / 1.25 } else { 1.25 };
        let new_secs = (old_secs * factor).clamp(0.5, max_secs);
        let frac = ((anchor - old_start) / old_secs.max(0.001)).clamp(0.0, 1.0);
        let mut new_start = anchor - frac * new_secs;
        // If one edge hits the track, keep growing from the other side.
        if new_start < 0.0 {
            new_start = 0.0;
        }
        if duration > 0.0 && new_start + new_secs > duration {
            new_start = (duration - new_secs).max(0.0);
        }
        self.view_secs = new_secs;
        self.view_start = Some(new_start);
        self.view_follow = Self::playhead_in_view(snap.position_secs, new_start, new_secs);
        self.send_view();
    }

    fn playhead_in_view(pos: f64, start: f64, secs: f64) -> bool {
        pos + 0.001 >= start && pos < start + secs - 0.001
    }

    fn follow_view_if_needed(&mut self, snap: &crate::engine::player::PlayerSnapshot) {
        let Some(start) = self.view_start else {
            return;
        };
        if !snap.playing || snap.duration_secs <= 0.0 {
            return;
        }
        let secs = self.view_secs.max(0.5);
        let pos = snap.position_secs;
        if Self::playhead_in_view(pos, start, secs) {
            self.view_follow = true;
            return;
        }
        if !self.view_follow {
            return;
        }
        let next = Self::clamp_view_start(pos, secs, snap.duration_secs);
        if (next - start).abs() < 0.001 {
            return;
        }
        self.view_start = Some(next);
        self.send_view();
    }

    fn plot_time_at(
        &self,
        rect: egui::Rect,
        inset_l: f32,
        inset_r: f32,
        x: f32,
        live: bool,
        snap: &crate::engine::player::PlayerSnapshot,
        dur: f64,
    ) -> f64 {
        let frac = ((x - rect.left() - inset_l) / (rect.width() - inset_l - inset_r).max(1.0))
            .clamp(0.0, 1.0) as f64;
        if live {
            snap.live_window_start + frac * snap.live_window_secs
        } else {
            frac * dur
        }
    }

    fn paint_viz_selection(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        inset_l: f32,
        inset_r: f32,
        live: bool,
        snap: &crate::engine::player::PlayerSnapshot,
        dur: f64,
    ) {
        let Some((a, b)) = self.viz_sel else {
            return;
        };
        let start = a.min(b);
        let end = a.max(b);
        let (win_start, win_secs) = if live {
            (snap.live_window_start, snap.live_window_secs.max(0.001))
        } else {
            (0.0, dur.max(0.001))
        };
        let win_end = win_start + win_secs;
        let lo = start.max(win_start);
        let hi = end.min(win_end);
        if hi <= lo {
            return;
        }
        let plot_left = rect.left() + inset_l;
        let plot_w = (rect.width() - inset_l - inset_r).max(1.0);
        let x0 = plot_left + ((lo - win_start) / win_secs) as f32 * plot_w;
        let x1 = plot_left + ((hi - win_start) / win_secs) as f32 * plot_w;
        let sel = egui::Rect::from_min_max(
            egui::pos2(x0, rect.top() + 1.0),
            egui::pos2(x1.max(x0 + 1.0), rect.bottom() - 1.0),
        );
        ui.painter().rect_filled(
            sel,
            0.0,
            egui::Color32::from_rgba_unmultiplied(80, 160, 255, 48),
        );
    }

    /// Click seeks. Drag selects a range. Wheel zooms the visible time.
    /// Returns the seek time when the gesture was a click.
    fn handle_viz_pointer(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        rect: egui::Rect,
        inset_l: f32,
        inset_r: f32,
        live: bool,
        snap: &crate::engine::player::PlayerSnapshot,
        dur: f64,
        clear_on_right_click: bool,
    ) -> Option<f64> {
        if resp.hovered() {
            let scroll = ui.input(|i| i.raw_scroll_delta.y);
            if scroll.abs() > f32::EPSILON {
                let anchor = resp
                    .hover_pos()
                    .map(|pos| self.plot_time_at(rect, inset_l, inset_r, pos.x, live, snap, dur))
                    .unwrap_or(snap.position_secs);
                self.zoom_view(scroll, anchor, snap);
            }
        }
        if clear_on_right_click && resp.secondary_clicked() {
            self.viz_sel = None;
            self.viz_drag_from = None;
            return None;
        }
        let pointer_time = resp.interact_pointer_pos().map(|pos| {
            self.plot_time_at(rect, inset_l, inset_r, pos.x, live, snap, dur)
        });
        if resp.drag_started() {
            self.viz_drag_from = pointer_time;
        }
        if resp.dragged() {
            if let (Some(from), Some(now)) = (self.viz_drag_from, pointer_time) {
                self.viz_sel = Some((from, now));
            }
            return None;
        }
        if resp.drag_stopped() {
            let short = self
                .viz_sel
                .map(|(a, b)| (a - b).abs() < 0.04)
                .unwrap_or(true);
            self.viz_drag_from = None;
            if short {
                self.viz_sel = None;
                return pointer_time;
            }
            return None;
        }
        if resp.clicked() {
            self.viz_sel = None;
            return pointer_time;
        }
        None
    }

    fn play_visible_page(&mut self) {
        let snap = self.engine.snapshot();
        if self.page_play.is_some() && snap.playing {
            self.clear_page_play();
            self.engine.send(EngineCommand::Pause);
            return;
        }
        if snap.path.is_none() || snap.duration_secs <= 0.25 {
            self.page_play_pending = true;
            if snap.path.is_none() {
                if self.cue_play_or_resume() {
                    return;
                }
                if let Some(i) = self.selected {
                    self.play_index(i);
                    self.page_play_pending = true;
                } else {
                    self.page_play_pending = false;
                }
            }
            return;
        }
        self.begin_page_play(&snap);
    }

    fn poll_page_play(&mut self, ctx: &egui::Context, snap: &crate::engine::player::PlayerSnapshot) {
        if self.page_play_pending && snap.path.is_some() && snap.duration_secs > 0.25 {
            self.begin_page_play(snap);
        }
        let Some(mut page) = self.page_play else {
            return;
        };
        ctx.request_repaint();
        let pos = snap.position_secs;
        // Arm only after the seek has landed near the page start. The playhead
        // may still be at the end of the page for a frame after the click.
        let landed = pos + 0.05 >= page.start && pos <= page.start + 0.45;
        let seek_moved = (pos - page.from).abs() > 0.12
            && pos + 0.05 >= page.start
            && pos < page.stop_at;
        if landed || seek_moved {
            page.armed = true;
        }
        if page.armed && (snap.finished || pos >= page.stop_at) {
            self.engine.send(EngineCommand::Pause);
            self.page_play = None;
            self.advance_armed = false;
            self.prime_following_track();
            return;
        }
        if page.armed && pos + 0.25 < page.start {
            self.page_play = None;
            return;
        }
        self.page_play = Some(page);
    }

    fn nudge_volume(&mut self, delta: f32) {
        let v = (self.dsp.volume + delta).clamp(0.0, 1.0);
        if (v - self.dsp.volume).abs() > f32::EPSILON {
            self.dsp.volume = v;
            self.apply_dsp();
        }
    }

    fn toggle_play_pause(&mut self) {
        self.clear_page_play();
        let snap = self.engine.snapshot();
        if snap.playing {
            self.engine.send(EngineCommand::Pause);
            return;
        }
        if self.cue_play_or_resume() {
            return;
        }
        if snap.finished {
            if let Some(i) = self.selected {
                self.play_index(i);
            } else {
                self.engine.send(EngineCommand::Resume);
            }
            return;
        }
        if snap.path.is_some() {
            self.engine.send(EngineCommand::Resume);
        } else if let Some(i) = self.selected {
            self.play_index(i);
        }
    }

    fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        // Only skip when the search box is focused. Do NOT use wants_keyboard_input():
        // in egui that is true for ANY focused widget (volume slider, buttons…), which
        // silently ate ArrowLeft/Right/Up/Down while Space still seemed to work.
        let search_id = egui::Id::new("hifi_search");
        let profile_id = egui::Id::new("hifi_profile_name");
        if ctx.memory(|m| {
            let focused = m.focused();
            focused == Some(search_id) || focused == Some(profile_id)
        }) {
            return;
        }

        let mut space = false;
        let mut left = false;
        let mut right = false;
        let mut shift_left = false;
        let mut shift_right = false;
        let mut up = false;
        let mut down = false;
        let mut next = false;
        let mut prev = false;
        let mut stop = false;

        // consume_key so a focused Slider does not also step volume/seek the same press.
        let library_keys = self.library_hover;
        self.library_nav = None;
        ctx.input_mut(|i| {
            use egui::{Key, Modifiers};
            space = i.consume_key(Modifiers::NONE, Key::Space);

            if library_keys {
                if i.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                    self.library_nav = Some(LibraryNav::Left);
                } else if i.consume_key(Modifiers::NONE, Key::ArrowRight) {
                    self.library_nav = Some(LibraryNav::Right);
                } else if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    self.library_nav = Some(LibraryNav::Up);
                } else if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    self.library_nav = Some(LibraryNav::Down);
                }
            }

            if i.consume_key(Modifiers::SHIFT, Key::ArrowLeft) {
                shift_left = true;
            } else if !library_keys
                && (i.consume_key(Modifiers::NONE, Key::ArrowLeft)
                    || i.consume_key(Modifiers::NONE, Key::J))
            {
                left = true;
            } else if library_keys && i.consume_key(Modifiers::NONE, Key::J) {
                left = true;
            }

            if i.consume_key(Modifiers::SHIFT, Key::ArrowRight) {
                shift_right = true;
            } else if !library_keys
                && (i.consume_key(Modifiers::NONE, Key::ArrowRight)
                    || i.consume_key(Modifiers::NONE, Key::L))
            {
                right = true;
            } else if library_keys && i.consume_key(Modifiers::NONE, Key::L) {
                right = true;
            }

            if library_keys {
                up = i.consume_key(Modifiers::NONE, Key::Equals);
                down = i.consume_key(Modifiers::NONE, Key::Minus);
            } else {
                up = i.consume_key(Modifiers::NONE, Key::ArrowUp)
                    || i.consume_key(Modifiers::NONE, Key::Equals);
                down = i.consume_key(Modifiers::NONE, Key::ArrowDown)
                    || i.consume_key(Modifiers::NONE, Key::Minus);
            }

            next = i.consume_key(Modifiers::NONE, Key::N)
                || i.consume_key(Modifiers::NONE, Key::CloseBracket);
            prev = i.consume_key(Modifiers::NONE, Key::P)
                || i.consume_key(Modifiers::NONE, Key::OpenBracket);
            stop = i.consume_key(Modifiers::NONE, Key::S);
        });

        if space {
            self.toggle_play_pause();
        }
        if left {
            self.seek_by(-5.0);
        }
        if right {
            self.seek_by(5.0);
        }
        if shift_left {
            self.seek_by(-30.0);
        }
        if shift_right {
            self.seek_by(30.0);
        }
        if up {
            self.nudge_volume(0.05);
        }
        if down {
            self.nudge_volume(-0.05);
        }
        if next {
            self.play_next(1);
        }
        if prev {
            self.play_next(-1);
        }
        if stop {
            self.clear_page_play();
            self.advance_armed = false;
            self.engine.send(EngineCommand::Stop);
        }
    }

    fn handle_os_media_cmds(&mut self) {
        let cmds = self.os_media.poll();
        for cmd in cmds {
            match cmd {
                MediaCmd::Toggle => self.toggle_play_pause(),
                MediaCmd::Play => {
                    let snap = self.engine.snapshot();
                    if !snap.playing {
                        self.toggle_play_pause();
                    }
                }
                MediaCmd::Pause => {
                    self.engine.send(EngineCommand::Pause);
                }
                MediaCmd::Next => self.play_next(1),
                MediaCmd::Previous => self.play_next(-1),
                MediaCmd::Stop => {
                    self.clear_page_play();
                    self.advance_armed = false;
                    self.engine.send(EngineCommand::Stop);
                }
                MediaCmd::SeekBy(delta) => self.seek_by(delta),
                MediaCmd::SetPosition(pos) => {
                    self.clear_page_play();
                    self.engine.send(EngineCommand::Seek(pos.max(0.0)));
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn handle_tray(&mut self, ctx: &egui::Context) {
        self.tray.set_lang_zh(self.lang == Lang::Zh);
        for cmd in self.tray.poll() {
            match cmd {
                crate::tray::TrayCmd::Show => {
                    let _ = crate::tray::set_player_cloaked(false);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                crate::tray::TrayCmd::Toggle => self.toggle_play_pause(),
                crate::tray::TrayCmd::Prev => self.play_next(-1),
                crate::tray::TrayCmd::Next => self.play_next(1),
                crate::tray::TrayCmd::Quit => {
                    self.tray_quit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested
            && crate::tray::hide_instead_of_quit(self.tray.ready(), self.tray_quit)
            && crate::tray::set_player_cloaked(true)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
    }

    fn apply_dsp(&mut self) {
        self.active_profile.clear();
        self.engine.send(EngineCommand::SetDsp(self.dsp.clone()));
        self.mark_persist();
    }

    /// Keep the view range and the extraction range in sync, then ask the
    /// engine to rebuild the pitch page with the new parameters.
    /// Accumulate pitch-class weights from each complete 4 s page once, so the
    /// key label becomes more stable over the track while never flickering on
    /// every page refresh.
    fn observe_key_page(&mut self, snap: &crate::engine::player::PlayerSnapshot) {
        let Some(path) = snap.path.as_ref() else {
            return;
        };
        if self.key_track.as_ref() != Some(path) {
            self.key_track = Some(path.clone());
            self.key_pages.clear();
            self.key_hist = [0.0; 12];
            self.key_frames = 0;
            self.key_estimate = None;
        }
        let contour = &snap.live_pitch;
        if contour.cols == 0 || contour.hz.is_empty() {
            return;
        }
        let span = self.view_secs.max(0.5);
        let page = (snap.live_window_start.max(0.0) / span).floor() as u64;
        let near_end = snap.duration_secs > 0.0
            && snap.live_window_start + snap.live_window_secs >= snap.duration_secs - 0.05;
        if snap.live_window_secs + 0.1 < span && !near_end {
            return;
        }
        if !self.key_pages.insert(page) {
            return;
        }
        let mut added = 0u32;
        for (i, &hz) in contour.hz.iter().enumerate() {
            if hz <= 0.0 || hz < self.f0_min_hz || hz > self.f0_max_hz {
                continue;
            }
            let conf = contour.conf.get(i).copied().unwrap_or(0.0);
            if conf < 0.25 {
                continue;
            }
            let midi = crate::engine::pitch::midi_from_hz(hz);
            let pc = (midi.round() as i32).rem_euclid(12) as usize;
            self.key_hist[pc] += conf.clamp(0.0, 1.0);
            added += 1;
        }
        if added > 0 {
            self.key_frames = self.key_frames.saturating_add(added);
            if self.key_frames >= 12 {
                self.key_estimate = crate::engine::pitch::estimate_key(&self.key_hist);
            }
        }
    }

    fn score_origin(&self, path: Option<&Path>) -> f64 {
        let Some(path) = path else {
            return 0.0;
        };
        if self.is_stem_path(path) {
            return 0.0;
        }
        self.current_cue_track(Some(path))
            .map(|track| track.start_secs)
            .unwrap_or(0.0)
    }

    fn sync_score(&mut self) {
        let Some(query) = self.lyrics_query.as_ref() else {
            return;
        };
        if self.score_track.as_deref() == Some(query.key.as_str()) {
            if self.align.is_none() && !self.align_checked {
                if let Some(audio) = self.lyrics_local_path.clone() {
                    let stem = query.sidecar_stem.clone();
                    self.load_align_for_track(&audio, stem.as_deref());
                }
            }
            return;
        }
        let key = query.key.clone();
        let stem = query.sidecar_stem.clone();
        self.score_track = Some(key);
        self.score_selected = None;
        self.pitch_cuts.clear();
        self.score = None;
        self.score_status.clear();
        self.align = None;
        self.align_path = None;
        self.align_checked = false;
        self.staff_key_override_pc = None;
        self.staff_key_override_minor = false;
        self.key_pages.clear();
        self.key_hist = [0.0; 12];
        self.key_frames = 0;
        self.key_estimate = None;
        let Some(audio) = self.lyrics_local_path.clone() else {
            self.score_path = None;
            return;
        };
        self.align_path = align::align_path(&audio, stem.as_deref());
        self.load_align_for_track(&audio, stem.as_deref());
        let Some(path) = score::score_path(&audio, stem.as_deref()) else {
            self.score_path = None;
            return;
        };
        self.score_path = Some(path.clone());
        match score::load(&path) {
            Ok(Some(file)) => {
                if file.key_manual {
                    self.staff_key_override_pc = file.key_tonic.filter(|pc| *pc < 12);
                    self.staff_key_override_minor = file.key_minor;
                } else if let Some(estimate) = file.key() {
                    self.key_estimate = Some(estimate);
                }
                let loaded = file.has_notes();
                self.score = Some(file);
                if loaded {
                    self.score_status = self.tr().t("score_loaded");
                }
            }
            Ok(None) => {}
            Err(err) => self.score_status = err,
        }
    }

    fn export_saved_staff(&mut self) {
        let Some(score) = self.score.as_ref().filter(|score| score.has_notes()) else {
            self.score_status = self.tr().t("score_export_need");
            return;
        };
        let Some(json_path) = self.score_path.clone() else {
            self.score_status = self.tr().t("score_export_need");
            return;
        };
        let html_path = score_export::html_path(&json_path);
        let title = html_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "score".into());
        let opts = StaffExport {
            title,
            f_min: self.f0_min_hz,
            f_max: self.f0_max_hz,
            staff_min_hz: self.staff_min_hz,
            staff_max_hz: self.staff_max_hz,
            show_notes: self.staff_notes,
            show_jianpu: self.staff_jianpu,
            row_secs: self.score_export_secs,
            row_height: self.score_export_height,
            ledger_above: self.staff_ledger_above,
            ledger_below: self.staff_ledger_below,
            font_size: self
                .score_export_font
                .unwrap_or_else(|| score_export::default_export_font(self.score_export_secs)),
            font_custom: self.score_export_font.is_some(),
            time_font_size: self.score_export_time_font,
            lyric_font_size: self.score_export_lyric_font,
            show_lyrics: self.staff_lyrics,
            show_pinyin_tone: self.staff_pinyin_tone,
        };
        match score_export::write_html_aligned(&html_path, score, &opts, self.align.as_ref()) {
            Ok(()) => {
                self.score_status = self.tr().t("score_exported");
                Self::open_path_in_os(&html_path);
            }
            Err(err) => self.score_status = err,
        }
    }

    fn persist_score(&mut self) {
        let Some(path) = self.score_path.clone() else {
            return;
        };
        let Some(score) = self.score.as_ref() else {
            return;
        };
        if let Err(err) = score::save(&path, score) {
            self.score_status = err;
        }
    }

    fn apply_track_key(&mut self, tonic: Option<u8>, minor: bool) {
        self.staff_key_override_pc = tonic;
        self.staff_key_override_minor = minor && tonic.is_some();
        if self.score.is_none() {
            self.score = Some(ScoreFile {
                version: score::SCORE_VERSION,
                hop_secs: score::PAGE_SECS / score::PAGE_COLS as f64,
                ..ScoreFile::default()
            });
        }
        if let Some(score) = self.score.as_mut() {
            if let Some(pc) = tonic {
                score.key_tonic = Some(pc);
                score.key_minor = minor;
                score.key_manual = true;
            } else {
                score.key_manual = false;
            }
        }
        self.persist_score();
    }

    fn vibrato_strength(&self) -> crate::score::VibratoStrength {
        crate::score::VibratoStrength::from_level(self.staff_vibrato_level)
    }

    fn start_score_save(&mut self) {
        if self.score_job.is_some() {
            return;
        }
        let Some(track_key) = self.score_track.clone() else {
            return;
        };
        let snap = self.engine.snapshot();
        let Some(path) = snap.path.clone() else {
            return;
        };
        let vocals = self
            .sep_stems
            .as_ref()
            .and_then(|stems| stems.vocals.clone())
            .filter(|vocals| vocals.is_file());
        let (source, start, end, source_stem) = if let Some(vocals) = vocals {
            (vocals, 0.0, None, "vocals")
        } else if self.is_vocals_path(&path) {
            (path, 0.0, None, "vocals")
        } else if self.is_stem_path(&path) {
            (path, 0.0, None, "original")
        } else if let Some(track) = self.current_cue_track(Some(&path)) {
            (
                track.audio.clone(),
                track.start_secs,
                track.end_secs,
                "original",
            )
        } else {
            (path, 0.0, None, "original")
        };
        let params = self.pitch_params;
        let vibrato = self.vibrato_strength();
        let (tx, rx) = mpsc::channel();
        self.score_job = Some(rx);
        self.score_status = self.tr().t("score_working");
        let _ = std::thread::Builder::new()
            .name("hifi-score".into())
            .spawn(move || {
                let result = score::analyze_track(&source, start, end, params, vibrato).map(
                    |mut file| {
                        file.source_stem = Some(source_stem.into());
                        (track_key, file)
                    },
                );
                let _ = tx.send(result);
            });
    }

    fn is_vocals_path(&self, path: &Path) -> bool {
        self.sep_stems.as_ref().is_some_and(|stems| {
            stems
                .vocals
                .as_deref()
                .is_some_and(|vocals| m3u::same_path(vocals, path))
                || m3u::same_path(&stems.dir.join("vocals_hf.wav"), path)
        })
    }

    fn load_align_for_track(&mut self, audio: &Path, sidecar_stem: Option<&str>) {
        let stem_dir = self
            .sep_stems
            .as_ref()
            .map(|stems| stems.dir.clone())
            .or_else(|| Some(separate::cache_dir(audio)));
        self.align_checked = true;
        let Some(source) = align::find_align_source(audio, sidecar_stem, stem_dir.as_deref()) else {
            return;
        };
        match align::load_any(&source) {
            Ok(file) => {
                if let Some(dest) = self.align_path.clone() {
                    if dest != source {
                        let _ = align::save(&dest, &file);
                    }
                }
                self.align = Some(file);
                if self.score_status.is_empty() {
                    self.score_status = self.tr().t("align_loaded");
                }
            }
            Err(err) => {
                self.score_status = format!("{}: {err}", self.tr().t("align_failed"));
            }
        }
    }

    fn import_align(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Alignment", &["TextGrid", "textgrid", "json"])
            .pick_file()
        else {
            return;
        };
        match align::load_any(&path) {
            Ok(file) => {
                if let Some(dest) = self.align_path.clone() {
                    if let Err(err) = align::save(&dest, &file) {
                        self.score_status = err;
                        return;
                    }
                }
                self.align = Some(file);
                self.score_status = self.tr().t("align_loaded");
            }
            Err(err) => self.score_status = format!("{}: {err}", self.tr().t("align_failed")),
        }
    }

    fn choose_sofa_dir(&mut self) {
        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.aligner.sofa_dir = dir;
            if self.aligner.dictionary_path.as_os_str().is_empty() {
                self.aligner.dictionary_path = self.aligner.dictionary();
            }
            self.mark_persist();
        }
    }

    fn choose_sofa_model(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("SOFA model", &["ckpt", "onnx"])
            .pick_file()
        {
            self.aligner.model_path = path;
            self.mark_persist();
        }
    }

    fn sofa_runtime_ready(&mut self) -> bool {
        self.aligner.discover();
        self.aligner.ready().is_ok() && align::deps_ready(&self.aligner.python())
    }

    fn open_sofa_install(&mut self, pending_align: bool) {
        if self.sofa_installer.is_some() || self.installer.is_some() {
            self.score_status = self.tr().t("sofa_install_busy");
            return;
        }
        self.sofa_install_dialog = true;
        self.pending_sofa_align = pending_align;
        self.sofa_install_gpu_avail = separate::has_nvidia();
        self.sofa_install_gpu = self.sofa_install_gpu_avail;
        if pending_align {
            self.score_status = self.tr().t("sofa_need_setup");
        }
    }

    fn start_sofa_align(&mut self) {
        if self.align_job.is_some() || self.sofa_installer.is_some() {
            return;
        }
        let Some(vocals) = self
            .sep_stems
            .as_ref()
            .and_then(|stems| stems.vocals.clone())
            .filter(|path| path.is_file())
        else {
            self.score_status = self.tr().t("sofa_need_vocals");
            return;
        };
        let Some(audio) = self.lyrics_local_path.clone() else {
            self.score_status = self.tr().t("sofa_need_lyrics");
            return;
        };
        if !self.sofa_runtime_ready() {
            self.open_sofa_install(true);
            return;
        }
        let stem = self
            .lyrics_query
            .as_ref()
            .and_then(|query| query.sidecar_stem.clone());
        let lyrics_path = lyrics::find_local_lrc(&audio, stem.as_deref()).or_else(|| {
            if self.lyrics.lines.is_empty() {
                return None;
            }
            let temp = crate::persist::data_dir().join("sofa-lyrics.lrc");
            lyrics::save_local(&self.lyrics, &audio, stem.as_deref())
                .ok()
                .or_else(|| {
                    std::fs::write(&temp, lyrics::render_lrc(&self.lyrics)).ok()?;
                    Some(temp)
                })
        });
        let Some(lyrics_path) = lyrics_path else {
            self.score_status = self.tr().t("sofa_need_lyrics");
            return;
        };
        let Some(out_align) = self.align_path.clone().or_else(|| align::align_path(&audio, stem.as_deref()))
        else {
            self.score_status = self.tr().t("sofa_need_lyrics");
            return;
        };
        let out_textgrid = out_align.with_extension("TextGrid");
        let work_dir = crate::persist::data_dir().join("sofa-work");
        let log_path = crate::persist::data_dir().join("align.log");
        let cue_start = self
            .lyrics_query
            .as_ref()
            .and_then(|query| query.start_secs)
            .unwrap_or(0.0);
        let mut time_shift = -self.lyrics_offset_secs;
        if !self.lyrics_track_relative {
            time_shift -= cue_start;
        }
        let request = align::AlignRequest {
            vocals,
            lyrics: lyrics_path,
            out_align,
            out_textgrid,
            work_dir,
            log_path,
            time_shift,
            settings: self.aligner.clone(),
        };
        match align::RunningAlign::start(request) {
            Ok(job) => {
                self.align_job = Some(job);
                self.score_status = self.tr().t("sofa_working");
            }
            Err(err) => self.score_status = format!("{}: {err}", self.tr().t("align_failed")),
        }
    }

    fn poll_sofa_install(&mut self) {
        let install_result = self.sofa_installer.as_mut().and_then(|installer| installer.poll());
        let progress = self.sofa_installer.as_ref().map(|installer| {
            (installer.step, installer.last_line.clone())
        });
        if install_result.is_none() {
            if let Some((step, last_line)) = progress {
                let step = match step {
                    0 => self.tr().t("sofa_step_env"),
                    1 => self.tr().t("sofa_step_deps"),
                    2 => self.tr().t("sofa_step_torch"),
                    3 => self.tr().t("sofa_step_code"),
                    _ => self.tr().t("sofa_step_model"),
                };
                self.score_status = if last_line.is_empty() {
                    format!("{} {step}", self.tr().t("sofa_install_running"))
                } else {
                    format!(
                        "{} {step} · {}",
                        self.tr().t("sofa_install_running"),
                        last_line
                    )
                };
            }
        }
        let Some(result) = install_result else {
            return;
        };
        self.sofa_installer = None;
        match result {
            Ok(()) => {
                self.aligner.discover();
                self.mark_persist();
                self.score_status = self.tr().t("sofa_install_done");
                let again = self.pending_sofa_align;
                self.pending_sofa_align = false;
                if again {
                    self.start_sofa_align();
                }
            }
            Err(err) => {
                self.pending_sofa_align = false;
                self.score_status = format!("{}: {err}", self.tr().t("sofa_install_failed"));
            }
        }
    }

    fn poll_align_job(&mut self) {
        let Some(job) = self.align_job.as_mut() else {
            return;
        };
        let result = job.poll();
        let last_line = job.last_line.clone();
        if result.is_none() {
            if !last_line.is_empty() {
                self.score_status = format!("{} {}", self.tr().t("sofa_working"), last_line);
            }
            return;
        }
        let Some(result) = result else {
            return;
        };
        self.align_job = None;
        match result {
            Ok(path) => match align::load(&path) {
                Ok(Some(file)) => {
                    self.align = Some(file);
                    self.align_checked = true;
                    self.score_status = self.tr().t("sofa_done");
                }
                Ok(None) => self.score_status = self.tr().t("align_failed"),
                Err(err) => self.score_status = format!("{}: {err}", self.tr().t("align_failed")),
            },
            Err(err) => self.score_status = format!("{}: {err}", self.tr().t("align_failed")),
        }
    }

    fn export_study(&mut self) {
        let Some(score) = self.score.as_ref().filter(|score| score.has_notes()) else {
            self.score_status = self.tr().t("study_need");
            return;
        };
        let Some(align) = self.align.as_ref().filter(|align| align.has_syllables()) else {
            self.score_status = self.tr().t("study_need");
            return;
        };
        let Some(audio) = self.lyrics_local_path.clone() else {
            self.score_status = self.tr().t("study_need");
            return;
        };
        let stem = self
            .lyrics_query
            .as_ref()
            .and_then(|query| query.sidecar_stem.clone());
        let Some(csv_path) = align::study_path(&audio, stem.as_deref(), "study.csv") else {
            self.score_status = self.tr().t("study_need");
            return;
        };
        let Some(json_path) = align::study_path(&audio, stem.as_deref(), "study.json") else {
            self.score_status = self.tr().t("study_need");
            return;
        };
        let Some(textgrid_path) = align::study_path(&audio, stem.as_deref(), "study.TextGrid") else {
            self.score_status = self.tr().t("study_need");
            return;
        };
        let title = csv_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "study".into());
        let built = study::build_study(&title, score, align);
        match study::export_all(&csv_path, &json_path, &textgrid_path, &built, score) {
            Ok(()) => {
                self.score_status = self.tr().t("study_exported");
                Self::open_path_in_os(&csv_path);
            }
            Err(err) => self.score_status = err,
        }
    }

    fn poll_score_job(&mut self) {
        let Some(rx) = self.score_job.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok((track_key, mut file))) => {
                self.score_job = None;
                if self.score_track.as_deref() != Some(track_key.as_str()) {
                    return;
                }
                if let Some(prev) = self.score.as_ref() {
                    if prev.key_manual {
                        file.key_tonic = prev.key_tonic;
                        file.key_minor = prev.key_minor;
                        file.key_manual = true;
                    }
                }
                for &(start, end) in &self.pitch_cuts {
                    score::erase_pitch_range(&mut file, start, end);
                }
                self.score = Some(file);
                self.score_selected = None;
                self.persist_score();
                if self.score_status != self.tr().t("score_failed")
                    && !self.score_status.contains("write ")
                {
                    self.score_status = self.tr().t("score_saved");
                }
            }
            Ok(Err(err)) => {
                self.score_job = None;
                self.score_status = format!("{}: {err}", self.tr().t("score_failed"));
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.score_job = None;
                self.score_status = self.tr().t("score_failed");
            }
        }
    }

    fn nudge_selected_note(&mut self, delta: i32, reset: bool) {
        let Some(index) = self.score_selected else {
            return;
        };
        let Some(note) = self
            .score
            .as_mut()
            .and_then(|score| score.notes.get_mut(index))
        else {
            return;
        };
        if reset {
            note.midi = note.detected_midi;
        } else {
            note.midi = (note.midi + delta).clamp(0, 127);
        }
        self.persist_score();
    }

    fn apply_pitch(&mut self) {
        self.pitch_params.f_min = self.f0_min_hz;
        self.pitch_params.f_max = self.f0_max_hz;
        self.engine.send(EngineCommand::SetPitch(self.pitch_params));
        self.mark_persist();
    }

    fn set_lang(&mut self, lang: Lang) {
        self.lang = lang;
        self.mark_persist();
        let tr = self.tr();
        if self.library.tracks.is_empty() {
            self.status_line = tr.t("ready");
        }
        if let Some(name) = self
            .font_status
            .split([':', '：'])
            .nth(1)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains('□'))
        {
            self.font_status = tr.tf("font_ok", name);
        } else if self.font_status.contains('□')
            || self.font_status.contains("未找到")
            || self.font_status.contains("No system")
        {
            self.font_status = tr.t("font_missing");
        }
    }

    fn poll_cover_jobs(&mut self, ctx: &egui::Context) {
        while let Ok((track, cover)) = self.cover_resolve_rx.try_recv() {
            self.cover_resolve_inflight.remove(&track);
            if let Some(cover) = cover {
                self.cover_checked.insert(cover.clone());
                if let Some(t) = self.library.tracks.iter().find(|t| t.path == track) {
                    let folder = t.folder.clone();
                    self.library.set_folder_cover(&folder, cover);
                    self.mark_persist();
                }
            } else {
                self.cover_miss.insert(track);
            }
            ctx.request_repaint();
        }
        while let Ok((path, img)) = self.cover_decode_rx.try_recv() {
            self.cover_decode_inflight.remove(&path);
            match img {
                Some(img) => {
                    self.cover_decoded.insert(path, img);
                }
                None => {
                    self.cover_decode_miss.insert(path);
                }
            }
            ctx.request_repaint();
        }
    }

    /// Lazy-load the E fidelity mark for in-app chrome (macOS brand strip).
    fn app_logo_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        if let Some(tex) = self.app_logo.as_ref() {
            return Some(tex.clone());
        }
        const PNG: &[u8] = include_bytes!("../assets/icon.png");
        let img = image::load_from_memory(PNG).ok()?.into_rgba8();
        let size = [img.width() as usize, img.height() as usize];
        let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
        let tex = ctx.load_texture("app_logo_e", color, egui::TextureOptions::LINEAR);
        self.app_logo = Some(tex.clone());
        Some(tex)
    }

    fn cover_texture(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
    ) -> Option<egui::TextureHandle> {
        if let Some(tex) = self.cover_textures.get(path) {
            return Some(tex.clone());
        }
        if let Some(img) = self.cover_decoded.remove(path) {
            let tex = ctx.load_texture(
                format!("cover-{}", path.to_string_lossy()),
                img,
                egui::TextureOptions::LINEAR,
            );
            self.cover_textures.insert(path.to_path_buf(), tex.clone());
            return Some(tex);
        }
        if self.cover_decode_miss.contains(path) || self.cover_decode_inflight.contains(path) {
            return None;
        }
        // Decode off the UI thread so clicks stay responsive.
        self.cover_decode_inflight.insert(path.to_path_buf());
        let path_owned = path.to_path_buf();
        let tx = self.cover_decode_tx.clone();
        std::thread::spawn(move || {
            let img = cover::load_color_image(&path_owned).ok().map(|img| {
                if img.width() > 512 || img.height() > 512 {
                    resize_color_image(&img, 512)
                } else {
                    img
                }
            });
            let _ = tx.send((path_owned, img));
        });
        None
    }

    /// Return known cover path immediately; kick off background resolve if needed.
    fn ensure_cover_path(&mut self) -> Option<PathBuf> {
        let idx = self.selected.or_else(|| {
            if let LibFilter::Folder(folder) = &self.lib_filter {
                self.library.tracks.iter().position(|t| {
                    Path::new(&t.folder) == folder.as_path()
                        || t.folder.starts_with(&format!(
                            "{}{}",
                            folder.display(),
                            std::path::MAIN_SEPARATOR
                        ))
                })
            } else {
                None
            }
        })?;
        // Return the known cover immediately. Do not stat it here: this runs
        // every UI frame, and a missing/renamed file on a stalled network share
        // used to freeze the window. The background decoder reports failures.
        if let Some(c) = self.library.tracks.get(idx).and_then(|t| t.cover.clone()) {
            self.cover_checked.insert(c.clone());
            return Some(c);
        }
        let track = self.library.tracks.get(idx)?;
        let path = track.path.clone();
        let folder = PathBuf::from(&track.folder);
        let artist = track.artist.clone();
        let album = track.album.clone();
        if self.cover_resolve_inflight.contains(&path) {
            return None;
        }
        if self.cover_miss.contains(&path) {
            return None;
        }
        self.cover_resolve_inflight.insert(path.clone());
        let tx = self.cover_resolve_tx.clone();
        std::thread::Builder::new()
            .name("cover-resolve".into())
            .spawn(move || {
                let cover = cover::resolve_cover_lazy(&path, &folder, &artist, &album);
                let _ = tx.send((path, cover));
            })
            .ok();
        None
    }

    /// Expand library tree ancestors of `folder` and scroll that row into view.
    fn reveal_library_folder(&mut self, folder: PathBuf) {
        if folder.as_os_str().is_empty() {
            return;
        }
        self.folder_reveal = Some(folder.clone());
        self.scroll_lib_to_folder = true;
        self.folder_reveal_frames = 12;
        self.clear_cue();
        self.lib_filter = LibFilter::Folder(folder.clone());
        self.auto_open_cue_for_folder(&folder);
    }

    /// `depth == 0` = import roots (expanded); deeper levels stay collapsed by default.
    /// When `reveal` is set, force-open every ancestor so the target folder is visible.
    /// Toggle column is fixed-width so labels at the same depth stay left-aligned.
    fn show_folder_tree(
        ui: &mut egui::Ui,
        nodes: &[FolderNode],
        filter: &mut LibFilter,
        depth: u32,
        open_folder_label: &str,
        remove_folder_label: &str,
        queue_folder_label: &str,
        convert_folder_label: &str,
        reveal: Option<&Path>,
        tree_sel: Option<&Path>,
        scroll_to_sel: &mut bool,
        remove: &mut Option<PathBuf>,
        queue: &mut Option<PathBuf>,
        convert: &mut Option<PathBuf>,
    ) {
        const INDENT: f32 = 14.0;
        const TOGGLE_W: f32 = 16.0;
        for node in nodes {
            let raw = format!("{} ({})", node.name, node.track_count);
            let label = egui::RichText::new(raw).color(theme::TEXT_BRIGHT());
            let is_sel = match filter {
                LibFilter::Folder(p) => paths_eq(p, &node.path),
                LibFilter::Cue { .. } => tree_sel.is_some_and(|p| paths_eq(p, &node.path)),
                _ => false,
            };
            let has_children = !node.children.is_empty();
            let id = ui.make_persistent_id(("folder", node.path.to_string_lossy().to_string()));
            let default_open = depth == 0;
            // Ancestors of the reveal target must be open so the selected row is reachable.
            let force_open = reveal
                .map(|r| path_is_strict_ancestor(&node.path, r))
                .unwrap_or(false);
            let mut open = if has_children {
                ui.ctx().data_mut(|d| {
                    let v = d.get_temp_mut_or_insert_with(id, || default_open || force_open);
                    if force_open {
                        *v = true;
                    }
                    *v
                })
            } else {
                false
            };

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add_space(depth as f32 * INDENT);
                let (tog_rect, tog_resp) =
                    ui.allocate_exact_size(egui::vec2(TOGGLE_W, TOGGLE_W), egui::Sense::click());
                if has_children {
                    let glyph = if open { "−" } else { "+" };
                    ui.painter().text(
                        tog_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        glyph,
                        egui::FontId::monospace(13.0),
                        theme::TEXT_BRIGHT(),
                    );
                    if tog_resp.clicked() {
                        open = !open;
                        ui.ctx().data_mut(|d| {
                            d.insert_temp(id, open);
                        });
                    }
                }
                // Leaf nodes keep the same toggle-column width (spacer above) so text aligns.
                let resp = ui.selectable_label(is_sel, label);
                if resp.clicked() {
                    *filter = LibFilter::Folder(node.path.clone());
                }
                if is_sel && *scroll_to_sel {
                    resp.scroll_to_me(Some(egui::Align::Center));
                    *scroll_to_sel = false;
                }
                resp.context_menu(|ui| {
                    if ui.button(open_folder_label).clicked() {
                        Self::open_path_in_os(&node.path);
                        ui.close_menu();
                    }
                    if ui.button(queue_folder_label).clicked() {
                        *queue = Some(node.path.clone());
                        ui.close_menu();
                    }
                    if ui.button(convert_folder_label).clicked() {
                        *convert = Some(node.path.clone());
                        ui.close_menu();
                    }
                    if ui.button(remove_folder_label).clicked() {
                        *remove = Some(node.path.clone());
                        ui.close_menu();
                    }
                });
            });

            if has_children && open {
                let children: Vec<FolderNode> =
                    node.children_natural().into_iter().cloned().collect();
                Self::show_folder_tree(
                    ui,
                    &children,
                    filter,
                    depth + 1,
                    open_folder_label,
                    remove_folder_label,
                    queue_folder_label,
                    convert_folder_label,
                    reveal,
                    tree_sel,
                    scroll_to_sel,
                    remove,
                    queue,
                    convert,
                );
            }
        }
    }

    /// Favorite tracks/albums listed inside the library panel (not only the playlist).
    fn show_favorites_in_library(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        let indices = self.visible_indices();
        if indices.is_empty() {
            ui.label(
                egui::RichText::new(tr.t("favorites_empty"))
                    .color(theme::TEXT_DIM())
                    .small(),
            );
            return;
        }
        let unknown = tr.t("unknown_artist");
        let mut play_idx: Option<usize> = None;
        let row_h = 22.0_f32;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, row_h, indices.len(), |ui, range| {
                for row in range {
                    let idx = indices[row];
                    let Some(t) = self.library.tracks.get(idx) else {
                        continue;
                    };
                    let stars = "★".repeat(t.rating as usize);
                    let line = format!("{}  {} — {}", stars, t.title, t.display_artist(&unknown));
                    let sel = self.selected == Some(idx);
                    if ui
                        .selectable_label(
                            sel,
                            egui::RichText::new(line).color(theme::TEXT_BRIGHT()).small(),
                        )
                        .clicked()
                    {
                        play_idx = Some(idx);
                    }
                }
            });
        if let Some(idx) = play_idx {
            self.play_index(idx);
        }
    }

    fn folder_open_id(ui: &egui::Ui, path: &Path) -> egui::Id {
        ui.make_persistent_id(("folder", path.to_string_lossy().to_string()))
    }

    fn folder_is_open(ui: &egui::Ui, path: &Path, depth: u32, reveal: Option<&Path>) -> bool {
        let force_open = reveal
            .map(|target| path_is_strict_ancestor(path, target))
            .unwrap_or(false);
        let id = Self::folder_open_id(ui, path);
        ui.ctx()
            .data(|data| data.get_temp::<bool>(id))
            .unwrap_or(depth == 0 || force_open)
            || force_open
    }

    fn set_folder_open(ui: &egui::Ui, path: &Path, open: bool) {
        let id = Self::folder_open_id(ui, path);
        ui.ctx().data_mut(|data| data.insert_temp(id, open));
    }

    fn visible_folder_rows(
        ui: &egui::Ui,
        nodes: &[FolderNode],
        depth: u32,
        reveal: Option<&Path>,
        out: &mut Vec<(PathBuf, bool, bool)>,
    ) {
        for node in nodes {
            let has_children = !node.children.is_empty();
            let open = has_children && Self::folder_is_open(ui, &node.path, depth, reveal);
            out.push((node.path.clone(), has_children, open));
            if open {
                let children: Vec<FolderNode> =
                    node.children_natural().into_iter().cloned().collect();
                Self::visible_folder_rows(ui, &children, depth + 1, reveal, out);
            }
        }
    }

    fn library_nav_folder(&self) -> Option<PathBuf> {
        match &self.lib_filter {
            LibFilter::Folder(path) => Some(path.clone()),
            LibFilter::Cue { .. } => self.lib_tree_sel.clone().or_else(|| {
                self.cue.as_ref().and_then(|sheet| {
                    sheet.tracks.iter().find(|track| track.audio.is_file()).and_then(|track| {
                        track.audio.parent().map(|parent| parent.to_path_buf())
                    })
                })
            }),
            _ => self.lib_tree_sel.clone(),
        }
    }

    fn visible_folder_index(rows: &[(PathBuf, bool, bool)], nodes: &[FolderNode], path: &Path) -> Option<usize> {
        if let Some(index) = rows.iter().position(|(row, _, _)| paths_eq(row, path)) {
            return Some(index);
        }
        let mut walk = path.to_path_buf();
        while let Some(parent) = Self::folder_parent(nodes, &walk) {
            if let Some(index) = rows.iter().position(|(row, _, _)| paths_eq(row, &parent)) {
                return Some(index);
            }
            walk = parent;
        }
        None
    }

    fn folder_parent(nodes: &[FolderNode], target: &Path) -> Option<PathBuf> {
        for node in nodes {
            if node
                .children_natural()
                .iter()
                .any(|child| paths_eq(&child.path, target))
            {
                return Some(node.path.clone());
            }
            let children: Vec<FolderNode> =
                node.children_natural().into_iter().cloned().collect();
            if let Some(parent) = Self::folder_parent(&children, target) {
                return Some(parent);
            }
        }
        None
    }

    fn apply_library_nav(&mut self, ui: &egui::Ui, reveal: Option<&Path>) {
        let Some(nav) = self.library_nav.take() else {
            return;
        };
        let mut rows = Vec::new();
        Self::visible_folder_rows(ui, &self.folder_tree_view, 0, reveal, &mut rows);
        if rows.is_empty() {
            return;
        }
        let current = self
            .library_nav_folder()
            .and_then(|path| Self::visible_folder_index(&rows, &self.folder_tree_view, &path));
        let select = |app: &mut Self, path: PathBuf| {
            app.clear_cue();
            app.lib_tree_sel = Some(path.clone());
            app.lib_filter = LibFilter::Folder(path.clone());
            app.folder_reveal = Some(path.clone());
            app.scroll_lib_to_folder = true;
            app.folder_reveal_frames = 12;
            app.auto_open_cue_for_folder(&path);
        };
        match nav {
            LibraryNav::Down => {
                let next = current.map(|i| (i + 1).min(rows.len() - 1)).unwrap_or(0);
                select(self, rows[next].0.clone());
            }
            LibraryNav::Up => {
                let next = current.map(|i| i.saturating_sub(1)).unwrap_or(0);
                select(self, rows[next].0.clone());
            }
            LibraryNav::Right => {
                let Some(index) = current else {
                    select(self, rows[0].0.clone());
                    return;
                };
                let (path, has_children, open) = rows[index].clone();
                if has_children && !open {
                    Self::set_folder_open(ui, &path, true);
                } else if has_children && open && index + 1 < rows.len() {
                    select(self, rows[index + 1].0.clone());
                }
            }
            LibraryNav::Left => {
                let Some(index) = current else {
                    return;
                };
                let (path, has_children, open) = rows[index].clone();
                if has_children && open {
                    Self::set_folder_open(ui, &path, false);
                } else if let Some(parent) = Self::folder_parent(&self.folder_tree_view, &path) {
                    select(self, parent);
                }
            }
        }
    }

    fn paint_folder_browser(&mut self, ui: &mut egui::Ui, open_label: &str) {
        let gen = self.library.generation();
        if self.folder_tree_gen != gen {
            self.folder_tree_view = self.library.folder_tree().clone();
            self.folder_tree_gen = gen;
        }
        let reveal_for_nav = self.folder_reveal.clone();
        self.apply_library_nav(ui, reveal_for_nav.as_deref());
        let reveal = self.folder_reveal.clone();
        let remove_label = self.tr().t("lib_remove_folder");
        let queue_label = self.tr().t("queue_folder_add");
        let convert_label = self.tr().t("convert_folder_menu");
        let mut remove_folder: Option<PathBuf> = None;
        let mut queue_folder: Option<PathBuf> = None;
        let mut convert_folder: Option<PathBuf> = None;
        let filter_before = self.lib_filter.clone();
        let tree_sel = self.lib_tree_sel.clone();
        Self::show_folder_tree(
            ui,
            &self.folder_tree_view,
            &mut self.lib_filter,
            0,
            open_label,
            &remove_label,
            &queue_label,
            &convert_label,
            reveal.as_deref(),
            tree_sel.as_deref(),
            &mut self.scroll_lib_to_folder,
            &mut remove_folder,
            &mut queue_folder,
            &mut convert_folder,
        );
        if let LibFilter::Folder(folder) = self.lib_filter.clone() {
            self.lib_tree_sel = Some(folder.clone());
            if self.lib_filter != filter_before {
                self.clear_cue();
                self.auto_open_cue_for_folder(&folder);
            }
        } else if self.lib_filter != filter_before {
            if !matches!(self.lib_filter, LibFilter::Cue { .. }) {
                self.lib_tree_sel = None;
            }
        }
        if let Some(folder) = remove_folder {
            self.remove_folder_from_library(&folder);
        }
        if let Some(folder) = queue_folder {
            self.queue_folder_paths(&folder);
        }
        if let Some(folder) = convert_folder {
            let jobs = self.convert_sources_for_folder(&folder);
            if self.convert_dir.is_none() {
                self.convert_dir = Some(folder);
            }
            self.open_convert_dialog(jobs);
        }
        self.library_hover = ui.rect_contains_pointer(ui.clip_rect());
        if self.folder_reveal.is_some() {
            self.folder_reveal_frames = self.folder_reveal_frames.saturating_sub(1);
            if self.folder_reveal_frames == 0 || !self.scroll_lib_to_folder {
                self.folder_reveal = None;
                self.scroll_lib_to_folder = false;
            } else {
                ui.ctx().request_repaint();
            }
        }
    }

    fn draw_dsp_panel(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        let mut changed = false;
        let bright = |s: &str| {
            egui::RichText::new(s)
                .color(theme::TEXT_BRIGHT())
                .size(12.0)
        };
        let compact = |s: &str| {
            egui::RichText::new(s)
                .color(theme::TEXT_BRIGHT())
                .size(11.0)
        };
        // No nested ScrollArea — caller (settings) owns scrolling.
        ui.spacing_mut().item_spacing.y = 4.0;
        changed |= ui
            .add(
                egui::Slider::new(&mut self.dsp.volume, 0.0..=1.0)
                    .text(bright(&tr.t("volume")))
                    .text_color(theme::TEXT_BRIGHT()),
            )
            .changed();
        changed |= ui
            .add(
                egui::Slider::new(&mut self.dsp.preamp_db, -24.0..=12.0)
                    .text(bright(&tr.t("preamp")))
                    .text_color(theme::TEXT_BRIGHT()),
            )
            .changed();
        changed |= ui
            .add(
                egui::Slider::new(&mut self.dsp.balance, -1.0..=1.0)
                    .text(bright(&tr.t("balance")))
                    .text_color(theme::TEXT_BRIGHT()),
            )
            .changed();
        ui.horizontal(|ui| {
            ui.label(bright(&tr.t("replaygain")));
            let mut mode = self.dsp.replaygain_mode;
            if ui
                .selectable_value(&mut mode, ReplayGainMode::Off, compact(&tr.t("rg_off")))
                .changed()
                || ui
                    .selectable_value(&mut mode, ReplayGainMode::Track, compact(&tr.t("rg_track")))
                    .changed()
                || ui
                    .selectable_value(&mut mode, ReplayGainMode::Album, compact(&tr.t("rg_album")))
                    .changed()
            {
                self.dsp.replaygain_mode = mode;
                changed = true;
                if let Some(idx) = self.selected {
                    if let Some(t) = self.library.tracks.get(idx).cloned() {
                        self.apply_replaygain_for_track(&t);
                    }
                } else {
                    self.dsp.replaygain_gain_db = 0.0;
                    self.dsp.replaygain_peak = 1.0;
                }
            }
        });
        if self.dsp.replaygain_mode != ReplayGainMode::Off {
            ui.label(
                egui::RichText::new(tr.tf2(
                    "rg_applied",
                    format!("{:.2}", self.dsp.replaygain_gain_db),
                    format!("{:.3}", self.dsp.replaygain_peak),
                ))
                .size(11.0)
                .color(theme::TEXT_DIM()),
            );
        }
        ui.separator();
        let pal = theme::palette();
        let eq_btn = |label: &str, selected: bool| {
            let (fill, stroke, text) = if selected {
                (
                    pal.accent,
                    egui::Stroke::new(1.5_f32, pal.text_bright),
                    egui::Color32::from_rgb(255, 255, 255),
                )
            } else {
                (
                    pal.bg_raised,
                    egui::Stroke::new(1.0_f32, pal.border),
                    pal.text,
                )
            };
            egui::Button::new(egui::RichText::new(label).color(text).size(11.0))
                .fill(fill)
                .stroke(stroke)
                .min_size(egui::vec2(0.0, 20.0))
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            changed |= ui
                .checkbox(&mut self.dsp.eq_on, compact(&tr.t("eq")))
                .changed();
            for (key, apply) in [
                ("flat", DspSettings::eq_preset_flat as fn() -> [f32; EQ_BANDS]),
                ("bass", DspSettings::eq_preset_bass),
                ("rock", DspSettings::eq_preset_rock),
                ("vocal", DspSettings::eq_preset_vocal),
                ("classical", DspSettings::eq_preset_classical),
                ("jazz", DspSettings::eq_preset_jazz),
                ("pop", DspSettings::eq_preset_pop),
            ] {
                let selected = self.eq_preset == Some(key);
                if ui.add(eq_btn(&tr.t(key), selected)).clicked() {
                    self.dsp.eq_gains_db = apply();
                    self.eq_preset = Some(key);
                    changed = true;
                }
            }
            if ui
                .add(eq_btn(&tr.t("autoeq_import"), false))
                .on_hover_text(tr.t("autoeq_hint"))
                .clicked()
            {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("AutoEq / EQ", &["txt", "csv", "tsv"])
                    .pick_file()
                {
                    match crate::autoeq::import_file(&path) {
                        Ok(imp) => {
                            self.dsp.eq_on = true;
                            self.dsp.eq_gains_db = imp.eq_gains_db;
                            if imp.preamp_db != 0.0 {
                                self.dsp.preamp_db = imp.preamp_db;
                            }
                            self.eq_preset = None;
                            self.status_line = tr.tf("autoeq_ok", &imp.name);
                            changed = true;
                        }
                        Err(e) => {
                            self.status_line = format!("{}: {e:#}", tr.t("autoeq_fail"));
                        }
                    }
                }
            }
        });
        for i in 0..EQ_BANDS {
            let label = if EQ_FREQS[i] >= 1000.0 {
                format!("{:.0}k", EQ_FREQS[i] / 1000.0)
            } else {
                format!("{:.0}", EQ_FREQS[i])
            };
            let band_changed = ui
                .add(
                    egui::Slider::new(&mut self.dsp.eq_gains_db[i], -12.0..=12.0)
                        .text(compact(&label))
                        .text_color(theme::TEXT_BRIGHT()),
                )
                .changed();
            if band_changed {
                self.eq_preset = None;
                changed = true;
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            changed |= ui
                .checkbox(&mut self.dsp.crossfeed, compact(&tr.t("crossfeed")))
                .changed();
            changed |= ui
                .checkbox(&mut self.dsp.surround, compact(&tr.t("surround")))
                .changed();
            changed |= ui
                .checkbox(&mut self.dsp.compressor, compact(&tr.t("compressor")))
                .changed();
            changed |= ui
                .checkbox(&mut self.dsp.alc, compact(&tr.t("alc")))
                .changed();
        });
        if self.dsp.crossfeed {
            changed |= ui
                .add(
                    egui::Slider::new(&mut self.dsp.crossfeed_mix, 0.0..=0.7)
                        .text(compact(&tr.t("xf_mix")))
                        .text_color(theme::TEXT_BRIGHT()),
                )
                .changed();
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            changed |= ui
                .checkbox(&mut self.dsp.mono, compact(&tr.t("mono")))
                .changed();
            changed |= ui
                .checkbox(&mut self.dsp.phase_invert, compact(&tr.t("phase")))
                .changed();
            changed |= ui
                .checkbox(&mut self.dsp.swap_lr, compact(&tr.t("swap_lr")))
                .changed();
            changed |= ui
                .checkbox(&mut self.dsp.subsonic, compact(&tr.t("subsonic")))
                .changed();
            changed |= ui
                .checkbox(&mut self.dsp.ultrasonic, compact(&tr.t("ultrasonic")))
                .changed();
        });
        if changed {
            self.apply_dsp();
        }
    }

    fn set_output_device(&mut self, name: String) {
        self.active_profile.clear();
        self.output_device = name.trim().to_string();
        let pref = if self.output_device.is_empty() {
            None
        } else {
            Some(self.output_device.clone())
        };
        self.engine.send(EngineCommand::SetOutputDevice(pref));
        self.mark_persist();
        self.status_line = if self.output_device.is_empty() {
            self.tr().t("output_default")
        } else {
            self.tr().tf("output_switched", &self.output_device)
        };
    }

    fn refresh_output_devices(&mut self) {
        self.output_dev_names = None;
        self.output_dev_rx = None;
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("hifi-outdev".into())
            .spawn(move || {
                let _ = tx.send(crate::engine::output::list_output_devices());
            });
        self.output_dev_rx = Some(rx);
    }

    fn poll_output_device_list(&mut self) {
        let msg = {
            let Some(rx) = self.output_dev_rx.as_ref() else {
                return;
            };
            rx.try_recv()
        };
        match msg {
            Ok(names) => {
                self.output_dev_names = Some(names);
                self.output_dev_rx = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.output_dev_rx = None;
                if self.output_dev_names.is_none() {
                    self.output_dev_names = Some(Vec::new());
                }
            }
        }
    }

    /// Original track the stems belong to (falls back to the playing file).
    fn sep_base_path(&self) -> Option<PathBuf> {
        self.sep_base
            .clone()
            .or_else(|| self.engine.snapshot().path.clone())
            .or_else(|| self.last_track_path.clone())
    }

    fn is_stem_path(&self, path: &Path) -> bool {
        self.sep_stems.as_ref().is_some_and(|s| {
            s.vocals.as_deref().is_some_and(|p| m3u::same_path(p, path))
                || s.instrumental.as_deref().is_some_and(|p| m3u::same_path(p, path))
                || m3u::same_path(&s.dir.join("vocals_hf.wav"), path)
        })
    }

    /// The engine reports a stem's own 0-based position. Session resume stores
    /// the original CUE image's absolute position instead.
    fn base_position_for(&self, path: &Path, position_secs: f64) -> f64 {
        if self.is_stem_path(path) && self.sep_cue_index.is_some() {
            (position_secs + self.sep_cue_start).max(0.0)
        } else {
            position_secs.max(0.0)
        }
    }

    /// The logical source whose stems the UI currently targets. A CUE track is
    /// represented by its whole image plus a synthetic per-track cache key.
    fn sep_target(&self) -> Option<SepTarget> {
        let snap = self.engine.snapshot();
        if let Some(path) = snap.path.as_ref() {
            if self.is_stem_path(path) {
                if let (Some(base), Some(key)) =
                    (self.sep_base.clone(), self.sep_key.clone())
                {
                    return Some(SepTarget {
                        base,
                        key,
                        cue_index: self.sep_cue_index,
                        cue_start: self.sep_cue_start,
                        cue_end: self.sep_cue_end,
                    });
                }
            }
        }
        if let Some(sheet) = self.cue.as_ref() {
            let engine_on_cue = snap.path.as_ref().is_some_and(|path| {
                sheet
                    .tracks
                    .iter()
                    .any(|track| m3u::same_path(&track.audio, path))
            });
            let cue_active = engine_on_cue
                || (snap.path.is_none()
                    && matches!(self.lib_filter, LibFilter::Cue { .. }));
            if cue_active {
                let index = self
                    .cue_index
                    .or_else(|| {
                        snap.path.as_ref().and_then(|path| {
                            cue::track_at(&sheet.tracks, path, snap.position_secs)
                        })
                    })
                    .or_else(|| {
                        matches!(self.lib_filter, LibFilter::Cue { .. })
                            .then_some(0usize)
                    });
                if let Some(index) = index {
                    if let Some(track) = sheet.tracks.get(index) {
                        let base = track.audio.clone();
                        let key = separate::cue_source_path(
                            &base,
                            sheet.path.as_deref(),
                            track.number,
                            track.start_secs,
                            track.end_secs,
                        );
                        return Some(SepTarget {
                            base,
                            key,
                            cue_index: Some(index),
                            cue_start: track.start_secs,
                            cue_end: track.end_secs,
                        });
                    }
                }
            }
        }
        let base = snap
            .path
            .clone()
            .filter(|path| !self.is_stem_path(path))
            .or_else(|| self.sep_base.clone())
            .or_else(|| self.last_track_path.clone())?;
        Some(SepTarget {
            key: base.clone(),
            base,
            cue_index: None,
            cue_start: 0.0,
            cue_end: None,
        })
    }

    /// Re-check the stem cache when the playing track changes.
    fn refresh_stems(&mut self) {
        let Some(target) = self.sep_target() else {
            return;
        };
        let same_key = self
            .sep_key
            .as_ref()
            .is_some_and(|key| m3u::same_path(key, &target.key));
        if same_key
            && (self.sep_stems.is_some() || self.stem_probe_rx.is_some())
        {
            return;
        }
        if !same_key {
            self.sep_stems = None;
            self.stem_view = StemKind::Original;
        }
        self.sep_base = Some(target.base);
        self.sep_key = Some(target.key.clone());
        self.sep_cue_index = target.cue_index;
        self.sep_cue_start = target.cue_start;
        self.sep_cue_end = target.cue_end;
        // Sidecar/cache lookup stats the source folder (and canonicalizes it).
        // Keep that off the UI thread so a stalled network share cannot freeze
        // playback; the result is installed by poll_stem_probe.
        let (tx, rx) = mpsc::channel();
        self.stem_probe_rx = Some(rx);
        let sidecar = self.separator.sidecar && target.cue_index.is_none();
        let key = target.key;
        if std::thread::Builder::new()
            .name("hifi-stems".into())
            .spawn(move || {
                let stems = separate::find_stems(&key, sidecar);
                let _ = tx.send((key, stems));
            })
            .is_err()
        {
            self.stem_probe_rx = None;
        }
    }

    fn poll_stem_probe(&mut self) {
        let Some(rx) = self.stem_probe_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok((path, stems)) => {
                let current = self
                    .sep_key
                    .as_ref()
                    .is_some_and(|key| m3u::same_path(key, &path));
                if current && self.sep_stems.is_none() {
                    self.sep_stems = stems.filter(|set| set.any());
                    if self.align.is_none() {
                        self.align_checked = false;
                    }
                    self.stem_view = StemKind::Original;
                }
            }
            Err(mpsc::TryRecvError::Empty) => self.stem_probe_rx = Some(rx),
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    }

    /// Play the mix, the vocals or the instrumental at the same position.
    /// Visualisation follows the playing buffer, so the vocal view is
    /// accompaniment-free with no engine changes.
    fn switch_stem(&mut self, kind: StemKind) {
        let Some(base) = self.sep_base.clone() else {
            return;
        };
        let Some(set) = self.sep_stems.clone() else {
            return;
        };
        let target = match kind {
            StemKind::Original => base.clone(),
            StemKind::Vocals if self.separator.keep_hf => {
                let hf = set.dir.join("vocals_hf.wav");
                if hf.is_file() {
                    hf
                } else if let Some(p) = set.path(StemKind::Vocals) {
                    p.to_path_buf()
                } else {
                    return;
                }
            }
            other => match set.path(other) {
                Some(p) => p.to_path_buf(),
                None => return,
            },
        };
        let snap = self.engine.snapshot();
        let current_is_base = snap
            .path
            .as_ref()
            .is_some_and(|p| m3u::same_path(p, &base));
        let current_is_stem = snap
            .path
            .as_ref()
            .is_some_and(|p| self.is_stem_path(p));
        let here = current_is_base || current_is_stem;
        let raw_pos = if here {
            snap.position_secs
        } else {
            self.last_position_secs
        };
        let target_is_base = m3u::same_path(&target, &base);
        let cue_start = self.sep_cue_start;
        let pos = if current_is_base && !target_is_base {
            (raw_pos - cue_start).max(0.0)
        } else if current_is_stem && target_is_base {
            raw_pos + cue_start
        } else if !here && !target_is_base {
            (raw_pos - cue_start).max(0.0)
        } else {
            raw_pos
        };
        self.stem_view = kind;
        if snap
            .path
            .as_ref()
            .is_some_and(|p| m3u::same_path(p, &target))
        {
            return;
        }
        self.engine.send(EngineCommand::DropPrime);
        self.engine.send(EngineCommand::LoadAndPlay(target.clone()));
        if pos > 0.25 {
            self.cue_seek = Some((target, pos));
        }
        let name = base
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tr = self.tr();
        self.status_line = format!("{} · {name}", tr.t(kind.key()));
    }

    /// Render `vocals_hf.wav` in the background (vocals + high-passed original).
    fn start_hf_mix(&mut self) {
        if self.hf_mix_rx.is_some() {
            return;
        }
        let (Some(base), Some(set)) = (self.sep_base.clone(), self.sep_stems.clone()) else {
            return;
        };
        let Some(voc) = set.vocals.clone() else {
            return;
        };
        let out = set.dir.join("vocals_hf.wav");
        let cutoff = self.separator.hf_cutoff_hz;
        let amount = self.separator.hf_amount;
        let start_secs = self
            .sep_cue_index
            .map(|_| self.sep_cue_start);
        let end_secs = self.sep_cue_end;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let res = separate::make_vocals_hf(
                &base, start_secs, end_secs, &voc, &out, cutoff, amount,
            )
            .map(|_| out);
            let _ = tx.send(res);
        });
        self.hf_mix_rx = Some(rx);
        self.status_line = self.tr().t("sep_hf_mixing");
    }

    fn poll_hf_mix(&mut self) {
        let Some(rx) = self.hf_mix_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(out)) => {
                self.status_line = self.tr().t("sep_hf_done");
                // The mix was rewritten at the same path; without forcing a
                // reload the engine keeps playing the previous buffer.
                let snap = self.engine.snapshot();
                let playing = snap
                    .path
                    .as_ref()
                    .is_some_and(|p| m3u::same_path(p, &out));
                if playing {
                    let pos = snap.position_secs;
                    self.engine.send(EngineCommand::DropPrime);
                    self.engine.send(EngineCommand::LoadAndPlay(out.clone()));
                    if pos > 0.25 {
                        self.cue_seek = Some((out, pos));
                    }
                } else if self.stem_view == StemKind::Vocals {
                    self.switch_stem(StemKind::Vocals);
                }
            }
            Ok(Err(e)) => self.sep_failed(&e),
            Err(mpsc::TryRecvError::Empty) => self.hf_mix_rx = Some(rx),
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    }

    fn start_separation(&mut self) {
        if self.sep_job.is_some() || self.installer.is_some() || self.sofa_installer.is_some() {
            return;
        }
        // Guard against a stale/truncated model name even before the first save.
        let model = separate::normalize_model(&self.separator.model);
        if model != self.separator.model {
            self.separator.model = model;
            self.mark_persist();
        }
        if !separate::env_ready() {
            // No local Demucs yet: ask before downloading anything.
            self.install_dialog = true;
            self.pending_separate = true;
            self.install_gpu_avail = separate::has_nvidia();
            self.install_gpu = self.install_gpu_avail;
            return;
        }
        self.refresh_stems();
        let Some(base) = self.sep_base.clone().or_else(|| self.sep_base_path()) else {
            return;
        };
        let key = self.sep_key.clone().unwrap_or_else(|| base.clone());
        if self.sep_cue_index.is_some() {
            // A CUE track is a range in one image. Demucs must receive only
            // that range, never the whole image.
            if self.sep_convert_rx.is_some() {
                return;
            }
            self.status_line = self.tr().t("sep_cue_prepare");
            let (tx, rx) = mpsc::channel();
            let source = base.clone();
            let key = key.clone();
            let start_secs = self.sep_cue_start;
            let end_secs = self.sep_cue_end;
            let _ = std::thread::Builder::new()
                .name("hifi-cue-pcm".into())
                .spawn(move || {
                    let res = (|| -> Result<PathBuf, String> {
                        let dir = separate::cache_dir(&key);
                        std::fs::create_dir_all(&dir)
                            .map_err(|e| format!("create {}: {e}", dir.display()))?;
                        let wav = dir.join("cue_input.wav");
                        let track = separate::decode_range_44k(&source, start_secs, end_secs)?;
                        separate::write_wav_pcm16(&wav, &track.samples, track.sample_rate)?;
                        Ok(wav)
                    })();
                    let _ = tx.send(res.map(|wav| (key, wav)));
                });
            self.sep_convert_rx = Some(rx);
            return;
        }
        let input = base.clone();
        if separate::is_dsd(&base) {
            // Demucs cannot read DSD: decode to 44.1 kHz PCM on a worker thread
            // so the UI stays responsive (a first-time SACD can take seconds).
            if self.sep_convert_rx.is_some() {
                return;
            }
            self.status_line = self.tr().t("sep_dsd_convert");
            let (tx, rx) = mpsc::channel();
            let src = key.clone();
            let _ = std::thread::Builder::new()
                .name("hifi-dsd-pcm".into())
                .spawn(move || {
                    let res = (|| -> Result<PathBuf, String> {
                        let dir = separate::cache_dir(&src);
                        std::fs::create_dir_all(&dir)
                            .map_err(|e| format!("create {}: {e}", dir.display()))?;
                        let wav = dir.join("dsd_input.wav");
                        let track = crate::engine::dsd::decode_dsd_or_sacd(&src, 44_100)
                            .map_err(|e| format!("DSD→PCM: {e:#}"))?;
                        separate::write_wav_pcm16(&wav, &track.samples, 44_100)?;
                        Ok(wav)
                    })();
                    let _ = tx.send(res.map(|wav| (src, wav)));
                });
            self.sep_convert_rx = Some(rx);
            return;
        }
        match separate::start_with_input(&key, &input, &self.separator) {
            Ok(job) => {
                self.status_line = self.tr().t("sep_started");
                self.sep_job = Some(job);
            }
            Err(e) => self.sep_failed(&e),
        }
    }

    fn sep_failed(&mut self, msg: &str) {
        separate::log_error(&format!(
            "separation failed: {msg}\n  data_dir={}\n  cache_root={}\n  cmd={}",
            persist::data_dir().display(),
            separate::cache_root().display(),
            self.separator.cmd
        ));
        self.status_line = format!("{}: {msg}", self.tr().t("sep_failed"));
    }

    fn poll_separation(&mut self) {
        self.poll_hf_mix();
        self.poll_shift_save();
        let install_result = self.installer.as_mut().and_then(|i| i.poll());
        if let Some(res) = install_result {
            self.installer = None;
            match res {
                Ok(()) => {
                    self.status_line = self.tr().t("install_done");
                    // A venv created during this session should replace the
                    // plain `python` template.
                    if self.separator.cmd.trim() == separate::DEFAULT_CMD {
                        self.separator.cmd = separate::default_command();
                        self.mark_persist();
                    }
                    let again = self.pending_separate;
                    self.pending_separate = false;
                    if again {
                        self.start_separation();
                    }
                }
                Err(e) => {
                    self.pending_separate = false;
                    self.sep_failed(&format!("install: {e}"));
                }
            }
        }
        if let Some(rx) = self.sep_gpu_rx.take() {
            match rx.try_recv() {
                Ok(v) => self.sep_gpu = Some(v),
                Err(mpsc::TryRecvError::Empty) => self.sep_gpu_rx = Some(rx),
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if let Some(rx) = self.sep_convert_rx.take() {
            match rx.try_recv() {
                Ok(Ok((source, wav))) => {
                    match separate::start_with_input(&source, &wav, &self.separator) {
                        Ok(job) => {
                            self.sep_job = Some(job);
                            self.status_line = self.tr().t("sep_started");
                        }
                        Err(e) => self.sep_failed(&e),
                    }
                    return;
                }
                Ok(Err(e)) => {
                    self.sep_failed(&e);
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => self.sep_convert_rx = Some(rx),
                Err(mpsc::TryRecvError::Disconnected) => {
                    let message = self.tr().t("sep_prepare_lost");
                    self.sep_failed(&message);
                    return;
                }
            }
        }
        let Some(job) = self.sep_job.as_mut() else {
            return;
        };
        let Some(result) = job.poll() else {
            return;
        };
        let base = job.source.clone();
        self.sep_job = None;
        let cache = separate::cache_dir(&base);
        let _ = std::fs::remove_file(cache.join("dsd_input.wav"));
        let _ = std::fs::remove_file(cache.join("cue_input.wav"));
        match result {
            Ok(set) => {
                // Only adopt the stems if the user is still on the separated
                // track; otherwise they stay on disk and `refresh_stems` finds
                // them when that track is played again.
                let current_key = self.sep_key.clone();
                if current_key
                    .as_ref()
                    .is_some_and(|key| m3u::same_path(key, &base))
                {
                    self.sep_stems = Some(set);
                    if self.align.is_none() {
                        self.align_checked = false;
                    }
                    self.stem_view = StemKind::Original;
                }
                self.status_line = self.tr().t("sep_done");
                if self.separator.keep_hf {
                    self.start_hf_mix();
                }
            }
            Err(e) => self.sep_failed(&e),
        }
    }

    fn export_vocals(&mut self) {
        let Some(src) = self.sep_stems.as_ref().and_then(|s| s.vocals.clone()) else {
            return;
        };
        let Some(dir) = rfd::FileDialog::new().pick_folder() else {
            return;
        };
        let ext = src
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_else(|| "wav".into());
        let mut base = self
            .sep_base
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "vocals".into());
        if let (Some(index), Some(sheet)) = (self.sep_cue_index, self.cue.as_ref()) {
            if let Some(track) = sheet.tracks.get(index) {
                base = format!("{base} - {:02}", track.number);
            }
        }
        let dest = dir.join(format!("{base} - vocals.{ext}"));
        self.status_line = match separate::export_to(&src, &dest) {
            Ok(()) => format!("{}: {}", self.tr().t("sep_exported"), dest.display()),
            Err(e) => format!("{}: {e}", self.tr().t("sep_failed")),
        };
    }

    fn save_shifted_instrumental(&mut self) {
        if self.shift_save_rx.is_some() {
            return;
        }
        let shift = self.engine.snapshot().pitch_semitones;
        let Some(src) = self
            .sep_stems
            .as_ref()
            .and_then(|s| s.instrumental.clone())
        else {
            self.status_line = self.tr().t("transpose_save_need");
            return;
        };
        if shift == 0 {
            self.status_line = self.tr().t("transpose_save_need");
            return;
        }
        let mut base = self
            .sep_base
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "instrumental".into());
        if let (Some(index), Some(sheet)) = (self.sep_cue_index, self.cue.as_ref()) {
            if let Some(track) = sheet.tracks.get(index) {
                base = format!("{base} - {:02}", track.number);
            }
        }
        let tag = if shift > 0 {
            format!("+{shift}")
        } else {
            shift.to_string()
        };
        let default_name = format!("{base} - instrumental {tag}.wav");
        let filter = self.tr().t("wav_filter");
        let Some(mut dest) = rfd::FileDialog::new()
            .add_filter(&filter, &["wav"])
            .set_file_name(&default_name)
            .save_file()
        else {
            return;
        };
        if dest.extension().is_none() {
            dest.set_extension("wav");
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let res = write_shifted_instrumental(&src, &dest, shift).map(|_| dest);
            let _ = tx.send(res);
        });
        self.shift_save_rx = Some(rx);
        self.status_line = self.tr().t("transpose_saving");
    }

    fn poll_shift_save(&mut self) {
        let Some(rx) = self.shift_save_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(path)) => {
                self.status_line = format!("{}: {}", self.tr().t("transpose_saved"), path.display());
            }
            Ok(Err(e)) => {
                self.status_line = format!("{}: {e}", self.tr().t("sep_failed"));
            }
            Err(mpsc::TryRecvError::Empty) => self.shift_save_rx = Some(rx),
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    }

    /// Modal-ish prompt shown when Demucs is missing; installs on confirm.
    fn install_window(&mut self, ctx: &egui::Context) {
        if !self.install_dialog || self.installer.is_some() {
            return;
        }
        let tr = self.tr();
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new(tr.t("install_title"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_max_width(430.0);
                ui.label(
                    egui::RichText::new(tr.t("install_body")).color(theme::TEXT()),
                );
                ui.add_space(6.0);
                if self.install_gpu_avail {
                    ui.checkbox(
                        &mut self.install_gpu,
                        egui::RichText::new(tr.t("install_gpu")).color(theme::TEXT_BRIGHT()),
                    );
                } else {
                    ui.label(
                        egui::RichText::new(tr.t("install_no_gpu"))
                            .color(theme::TEXT_DIM())
                            .small(),
                    );
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(tr.t("install_go")).clicked() {
                        confirm = true;
                    }
                    if ui.button(tr.t("sep_cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
        if confirm {
            if self.sofa_installer.is_some() {
                self.install_dialog = false;
                self.pending_separate = false;
                self.sep_failed(&self.tr().t("sofa_install_busy"));
                return;
            }
            match separate::install(self.install_gpu) {
                Ok(inst) => {
                    self.installer = Some(inst);
                    self.install_dialog = false;
                    self.status_line = self.tr().t("install_started");
                }
                Err(e) => {
                    self.install_dialog = false;
                    self.pending_separate = false;
                    self.sep_failed(&e);
                }
            }
        } else if cancel || !open {
            self.install_dialog = false;
            self.pending_separate = false;
        }
    }

    /// Prompt shown when SOFA is missing; installs on confirm.
    fn sofa_install_window(&mut self, ctx: &egui::Context) {
        if !self.sofa_install_dialog || self.sofa_installer.is_some() {
            return;
        }
        let tr = self.tr();
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new(tr.t("sofa_install_title"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.label(egui::RichText::new(tr.t("sofa_install_body")).color(theme::TEXT()));
                ui.add_space(6.0);
                if self.sofa_install_gpu_avail {
                    ui.checkbox(
                        &mut self.sofa_install_gpu,
                        egui::RichText::new(tr.t("sofa_install_gpu")).color(theme::TEXT_BRIGHT()),
                    );
                } else {
                    ui.label(
                        egui::RichText::new(tr.t("sofa_install_no_gpu"))
                            .color(theme::TEXT_DIM())
                            .small(),
                    );
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(tr.t("sofa_install_go")).clicked() {
                        confirm = true;
                    }
                    if ui.button(tr.t("sep_cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
        if confirm {
            if self.installer.is_some() {
                self.sofa_install_dialog = false;
                self.pending_sofa_align = false;
                self.score_status = self.tr().t("sofa_install_busy");
                return;
            }
            match align::install_sofa(self.sofa_install_gpu) {
                Ok(installer) => {
                    self.sofa_installer = Some(installer);
                    self.sofa_install_dialog = false;
                    self.score_status = self.tr().t("sofa_install_started");
                }
                Err(err) => {
                    self.sofa_install_dialog = false;
                    self.pending_sofa_align = false;
                    self.score_status = format!("{}: {err}", self.tr().t("sofa_install_failed"));
                }
            }
        } else if cancel || !open {
            self.sofa_install_dialog = false;
            self.pending_sofa_align = false;
        }
    }

    fn draw_sep_panel(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        let bright = |s: &str| egui::RichText::new(s).color(theme::TEXT_BRIGHT());
        compact_panel_style(ui);
        egui::ScrollArea::vertical().show(ui, |ui| {
            compact_panel_style(ui);
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(
                bright(&tr.t("sep_section"))
                    .strong()
                    .size(theme::palette().heading_pt),
            )
            .on_hover_text(tr.t("sep_hint"));
            ui.add_space(2.0);
            self.draw_sep_body(ui);
        });
    }

    fn draw_sep_body(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        let bright = |s: &str| egui::RichText::new(s).color(theme::TEXT_BRIGHT());

        let set = self.sep_stems.clone();
        let has = set.as_ref().is_some_and(|s| s.any());
        let status = if has {
            tr.t("sep_found")
        } else {
            tr.t("sep_none")
        };
        ui.label(bright(&status).small());
        if self.sep_base_path().is_some_and(|p| separate::is_dsd(&p)) {
            ui.label(bright(&tr.t("sep_dsd")).small());
        }

        let mut want: Option<StemKind> = None;
        let mut save_shifted = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(bright(&tr.t("sep_listen")).small());
            let selected = tr.t(self.stem_view.key());
            egui::ComboBox::from_id_salt("stem_view_combo")
                .selected_text(bright(&selected))
                .width(88.0)
                .show_ui(ui, |ui| {
                    for kind in [StemKind::Original, StemKind::Vocals, StemKind::Instrumental] {
                        let enabled = match kind {
                            StemKind::Original => true,
                            _ => set.as_ref().and_then(|s| s.path(kind)).is_some(),
                        };
                        if ui
                            .add_enabled(
                                enabled,
                                egui::SelectableLabel::new(
                                    self.stem_view == kind,
                                    bright(&tr.t(kind.key())),
                                ),
                            )
                            .clicked()
                        {
                            want = Some(kind);
                        }
                    }
                });
            let shift = self.engine.snapshot().pitch_semitones;
            let can_save = shift != 0
                && self.shift_save_rx.is_none()
                && set
                    .as_ref()
                    .and_then(|s| s.instrumental.as_ref())
                    .is_some();
            let save = ui.add_enabled(
                can_save,
                egui::Button::new(bright(&tr.t("transpose_save"))).small(),
            );
            let save = if can_save {
                save.on_hover_text(tr.t("transpose_save_tip"))
            } else {
                save.on_hover_text(tr.t("transpose_save_need"))
            };
            if save.clicked() {
                save_shifted = true;
            }
        });
        if let Some(kind) = want {
            self.switch_stem(kind);
        }
        if save_shifted {
            self.save_shifted_instrumental();
        }

        let shift = self.engine.snapshot().pitch_semitones;
        ui.horizontal_wrapped(|ui| {
            ui.label(bright(&tr.t("transpose")).small())
                .on_hover_text(tr.t("transpose_tip"));
            let mut next = shift;
            let label = if shift > 0 {
                format!("+{shift}")
            } else {
                shift.to_string()
            };
            egui::ComboBox::from_id_salt("transpose_combo")
                .selected_text(bright(&tr.tf("transpose_value", label)))
                .width(96.0)
                .show_ui(ui, |ui| {
                    for value in -12..=12 {
                        let text = if value > 0 {
                            format!("+{value}")
                        } else {
                            value.to_string()
                        };
                        ui.selectable_value(
                            &mut next,
                            value,
                            bright(&tr.tf("transpose_value", text)),
                        )
                        .on_hover_text(tr.t("transpose_tip"));
                    }
                });
            if next != shift {
                self.engine.send(EngineCommand::SetPitchShift(next.clamp(-12, 12)));
            }
            if shift != 0
                && ui
                    .small_button(tr.t("transpose_reset"))
                    .on_hover_text(tr.t("transpose_tip"))
                    .clicked()
            {
                self.engine.send(EngineCommand::SetPitchShift(0));
            }
        });

        ui.add_space(2.0);
        if ui
            .checkbox(
                &mut self.separator.keep_hf,
                bright(&tr.t("sep_keep_hf")),
            )
            .on_hover_text(tr.t("sep_keep_hf_tip"))
            .changed()
        {
            self.mark_persist();
            if self.separator.keep_hf {
                self.start_hf_mix();
            } else if self.stem_view == StemKind::Vocals {
                self.switch_stem(StemKind::Vocals);
            }
        }
        if self.separator.keep_hf {
            ui.scope(|ui| {
                ui.label(bright(&tr.t("sep_hf_cutoff")).size(12.0))
                    .on_hover_text(tr.t("sep_hf_cutoff_tip"));
                let mut cutoff = self.separator.hf_cutoff_hz;
                if ui
                    .add(
                        egui::Slider::new(&mut cutoff, 1_500.0..=16_000.0)
                            .integer()
                            .suffix(" Hz"),
                    )
                    .changed()
                {
                    self.separator.hf_cutoff_hz = cutoff;
                    self.mark_persist();
                }
                ui.label(bright(&tr.t("sep_hf_amount")).size(12.0))
                    .on_hover_text(tr.t("sep_hf_amount_tip"));
                let mut amount = self.separator.hf_amount;
                if ui
                    .add(
                        egui::Slider::new(&mut amount, 0.0..=1.5)
                            .step_by(0.05)
                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                    )
                    .changed()
                {
                    self.separator.hf_amount = amount;
                    self.mark_persist();
                }
                if ui
                    .button(bright(&tr.t("sep_hf_apply")))
                    .on_hover_text(tr.t("sep_hf_apply_tip"))
                    .clicked()
                {
                    self.start_hf_mix();
                }
            });
        }

        if let Some(job) = self.sep_job.as_ref() {
            // Distinguish "downloading the model" from "separating": the
            // HuggingFace download also prints tqdm percentages, which used to
            // look like a very slow separation.
            let (progress, text) = if job.phase == separate::SepPhase::Download {
                (
                    (job.download_pct / 100.0).clamp(0.0, 1.0),
                    format!("{} {:.0}%", tr.t("sep_download_model"), job.download_pct),
                )
            } else if job.progress > 0.0 {
                (
                    (job.progress / 100.0).clamp(0.0, 1.0),
                    format!("{:.0}%", job.progress),
                )
            } else {
                (0.0, tr.t("sep_preparing"))
            };
            ui.add(egui::ProgressBar::new(progress).text(text));
            if job.phase == separate::SepPhase::Download {
                ui.label(bright(&tr.t("sep_download_hint")).small());
            }
            let secs = job.elapsed().as_secs();
            let elapsed = format!("{}:{:02}", secs / 60, secs % 60);
            ui.label(bright(&tr.tf("sep_elapsed", elapsed)).small());
            if ui.button(bright(&tr.t("sep_cancel"))).clicked() {
                job.cancel();
            }
        } else if let Some(inst) = self.installer.as_ref() {
            ui.add(
                egui::ProgressBar::new(0.0)
                    .animate(true)
                    .text(tr.t("install_running")),
            );
            let step = match inst.step {
                0 => tr.t("install_step_env"),
                1 => tr.t("install_step_demucs"),
                _ => tr.t("install_step_cuda"),
            };
            let line = if inst.last_line.is_empty() {
                step
            } else {
                format!("{step} · {}", inst.last_line)
            };
            let line: String = line.chars().take(90).collect();
            ui.label(bright(&line).small());
            let secs = inst.elapsed().as_secs();
            ui.label(
                bright(&tr.tf("sep_elapsed", format!("{}:{:02}", secs / 60, secs % 60))).small(),
            );
            if ui.button(bright(&tr.t("sep_cancel"))).clicked() {
                inst.cancel();
            }
        } else if self.sep_convert_rx.is_some() {
            ui.label(bright(&tr.t("sep_dsd_convert")).small());
        } else if ui
            .add_enabled(
                self.sep_base_path().is_some(),
                egui::Button::new(bright(&tr.t("sep_run"))),
            )
            .clicked()
        {
            self.start_separation();
        }

        ui.horizontal_wrapped(|ui| {
            ui.label(bright(&tr.t("sep_model")).small())
                .on_hover_text(tr.t("sep_model_tip"));
            let before = self.separator.model.clone();
            egui::ComboBox::from_id_salt("sep_model_combo")
                .selected_text(bright(&before))
                .width(148.0)
                .show_ui(ui, |ui| {
                    for (name, key) in SEP_MODELS {
                        ui.selectable_value(
                            &mut self.separator.model,
                            (*name).to_string(),
                            bright(name),
                        )
                        .on_hover_text(tr.t(key));
                    }
                    if !SEP_MODELS.iter().any(|(n, _)| *n == before) {
                        ui.selectable_value(
                            &mut self.separator.model,
                            before.clone(),
                            bright(&before),
                        );
                    }
                });
            if self.separator.model != before {
                self.mark_persist();
            }
            if ui
                .small_button(bright(&tr.t("install_repair")))
                .on_hover_text(tr.t("install_repair_tip"))
                .clicked()
            {
                self.install_dialog = true;
                self.pending_separate = false;
                self.install_gpu_avail = separate::has_nvidia();
                self.install_gpu = self.install_gpu_avail;
            }
        });

        let vocals = set.as_ref().and_then(|s| s.vocals.as_ref()).cloned();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    vocals.is_some(),
                    egui::Button::new(bright(&tr.t("sep_export"))),
                )
                .clicked()
            {
                self.export_vocals();
            }
            if ui.button(bright(&tr.t("sep_open_cache"))).clicked() {
                let dir = separate::cache_root();
                let _ = std::fs::create_dir_all(&dir);
                Self::open_path_in_os(&dir);
            }
        });
        ui.collapsing(bright(&tr.t("sep_advanced")), |ui| {
            ui.label(bright(&tr.t("sep_cmd")).small());
            if ui
                .add(egui::TextEdit::singleline(&mut self.separator.cmd).desired_width(f32::INFINITY))
                .changed()
            {
                self.mark_persist();
            }
            if ui
                .checkbox(&mut self.separator.sidecar, bright(&tr.t("sep_sidecar")))
                .changed()
            {
                self.sep_stems = None;
                self.sep_base = None;
                self.sep_key = None;
                self.sep_cue_index = None;
                self.sep_cue_start = 0.0;
                self.sep_cue_end = None;
                self.mark_persist();
            }
            let env = separate::venv_python()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "python (PATH)".into());
            ui.label(bright(&tr.tf("sep_env", env)).small());
            let gpu = match self.sep_gpu {
                Some(true) => tr.t("sep_gpu_on"),
                Some(false) => tr.t("sep_gpu_off"),
                None => tr.t("sep_gpu_check"),
            };
            ui.label(bright(&gpu).small());
        });

        ui.separator();
        ui.label(
            bright(&tr.t("viz_section"))
                .strong()
                .size(theme::palette().heading_pt - 1.0),
        )
            .on_hover_text(tr.t("viz_section_tip"));
        if self.dsd_mode.wants_bitperfect() {
            ui.label(bright(&tr.t("viz_hidden_direct")).small());
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(bright(&tr.t("viz_view")).small())
                .on_hover_text(tr.t("viz_section_tip"));
            let view_tip = match self.viz_mode {
                VizModePersist::Spectrogram => tr.t("viz_section_tip"),
                VizModePersist::Pitch => tr.t("viz_pitch_hint"),
                VizModePersist::Staff => tr.t("viz_staff_hint"),
            };
            let view_label = match self.viz_mode {
                VizModePersist::Spectrogram => tr.t("viz_spectrogram"),
                VizModePersist::Pitch => tr.t("viz_pitch"),
                VizModePersist::Staff => tr.t("viz_staff"),
            };
            egui::ComboBox::from_id_salt("viz_mode_combo")
                .selected_text(bright(&view_label))
                .width(88.0)
                .show_ui(ui, |ui| {
                    for (mode, key, tip) in [
                        (
                            VizModePersist::Spectrogram,
                            "viz_spectrogram",
                            "viz_section_tip",
                        ),
                        (VizModePersist::Pitch, "viz_pitch", "viz_pitch_hint"),
                        (VizModePersist::Staff, "viz_staff", "viz_staff_hint"),
                    ] {
                        if ui
                            .selectable_label(self.viz_mode == mode, bright(&tr.t(key)))
                            .on_hover_text(tr.t(tip))
                            .clicked()
                        {
                            self.viz_mode = mode;
                            self.mark_persist();
                        }
                    }
                })
                .response
                .on_hover_text(view_tip);
            ui.label(bright(&tr.t("viz_spec_range")).small())
                .on_hover_text(tr.t("viz_spec_range_tip"));
            egui::ComboBox::from_id_salt("spec_range")
                .selected_text(bright(&tr.t(self.spec_range.label_key())))
                .width(80.0)
                .show_ui(ui, |ui| {
                    for mode in [
                        SpecRangePersist::Auto,
                        SpecRangePersist::K20,
                        SpecRangePersist::K24,
                        SpecRangePersist::K48,
                        SpecRangePersist::K96,
                    ] {
                        if ui
                            .selectable_label(
                                self.spec_range == mode,
                                bright(&tr.t(mode.label_key())),
                            )
                            .clicked()
                        {
                            self.spec_range = mode;
                            self.mark_persist();
                        }
                    }
                })
                .response
                .on_hover_text(tr.t("viz_spec_range_tip"));
        });
        if self.viz_mode == VizModePersist::Staff {
            ui.horizontal_wrapped(|ui| {
                ui.label(bright(&tr.t("staff_label")).small());
                let label_mode = if self.staff_jianpu {
                    2u8
                } else if self.staff_notes {
                    1
                } else {
                    0
                };
                let label_text = match label_mode {
                    1 => tr.t("viz_staff_notes"),
                    2 => tr.t("viz_staff_jianpu"),
                    _ => tr.t("staff_label_none"),
                };
                let label_tip = match label_mode {
                    1 => tr.t("viz_staff_notes_tip"),
                    2 => tr.t("viz_staff_jianpu_tip"),
                    _ => tr.t("staff_label"),
                };
                let mut next_label = label_mode;
                egui::ComboBox::from_id_salt("staff_label_combo")
                    .selected_text(bright(&label_text))
                    .width(72.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut next_label, 0, bright(&tr.t("staff_label_none")));
                        ui.selectable_value(&mut next_label, 1, bright(&tr.t("viz_staff_notes")))
                            .on_hover_text(tr.t("viz_staff_notes_tip"));
                        ui.selectable_value(&mut next_label, 2, bright(&tr.t("viz_staff_jianpu")))
                            .on_hover_text(tr.t("viz_staff_jianpu_tip"));
                    })
                    .response
                    .on_hover_text(label_tip);
                if next_label != label_mode {
                    self.staff_notes = next_label == 1;
                    self.staff_jianpu = next_label == 2;
                    self.mark_persist();
                }
                ui.label(bright(&tr.t("viz_staff_vibrato")).small())
                    .on_hover_text(tr.t("viz_staff_vibrato_tip"));
                let vibrato_before = self.staff_vibrato_level;
                let vibrato_text = if vibrato_before == 0 {
                    tr.t("viz_staff_vibrato_off")
                } else {
                    vibrato_before.to_string()
                };
                egui::ComboBox::from_id_salt("staff_vibrato_combo")
                    .selected_text(bright(&vibrato_text))
                    .width(56.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.staff_vibrato_level,
                            0,
                            bright(&tr.t("viz_staff_vibrato_off")),
                        )
                        .on_hover_text(tr.t("viz_staff_vibrato_tip"));
                        for level in 1..=crate::score::VibratoStrength::MAX_LEVEL {
                            ui.selectable_value(
                                &mut self.staff_vibrato_level,
                                level,
                                bright(&level.to_string()),
                            )
                            .on_hover_text(tr.t("viz_staff_vibrato_tip"));
                        }
                    })
                    .response
                    .on_hover_text(tr.t("viz_staff_vibrato_tip"));
                if self.staff_vibrato_level != vibrato_before {
                    self.mark_persist();
                }
                ui.label(bright(&tr.t("viz_staff_ledger_above")).small())
                    .on_hover_text(tr.t("viz_staff_ledger_above_tip"));
                let above_before = self.staff_ledger_above;
                egui::ComboBox::from_id_salt("staff_ledger_above")
                    .selected_text(bright(&above_before.to_string()))
                    .width(48.0)
                    .show_ui(ui, |ui| {
                        for n in 0u8..=4 {
                            ui.selectable_value(
                                &mut self.staff_ledger_above,
                                n,
                                bright(&n.to_string()),
                            )
                            .on_hover_text(tr.t("viz_staff_ledger_above_tip"));
                        }
                    })
                    .response
                    .on_hover_text(tr.t("viz_staff_ledger_above_tip"));
                if self.staff_ledger_above != above_before {
                    self.mark_persist();
                }
                ui.label(bright(&tr.t("viz_staff_ledger_below")).small())
                    .on_hover_text(tr.t("viz_staff_ledger_below_tip"));
                let below_before = self.staff_ledger_below;
                egui::ComboBox::from_id_salt("staff_ledger_below")
                    .selected_text(bright(&below_before.to_string()))
                    .width(48.0)
                    .show_ui(ui, |ui| {
                        for n in 0u8..=4 {
                            ui.selectable_value(
                                &mut self.staff_ledger_below,
                                n,
                                bright(&n.to_string()),
                            )
                            .on_hover_text(tr.t("viz_staff_ledger_below_tip"));
                        }
                    })
                    .response
                    .on_hover_text(tr.t("viz_staff_ledger_below_tip"));
                if self.staff_ledger_below != below_before {
                    self.mark_persist();
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(&mut self.staff_lyrics, bright(&tr.t("staff_lyrics")))
                    .on_hover_text(tr.t("staff_lyrics_tip"))
                    .changed()
                {
                    self.mark_persist();
                }
                if ui
                    .checkbox(
                        &mut self.staff_pinyin_tone,
                        bright(&tr.t("staff_pinyin")),
                    )
                    .on_hover_text(tr.t("staff_pinyin_tip"))
                    .changed()
                {
                    self.mark_persist();
                }
            });
            if self.staff_jianpu {
                ui.horizontal_wrapped(|ui| {
                    ui.label(bright(&tr.t("key_tonic")).small());
                    let selected = match self.staff_key_override_pc {
                        None => tr.t("key_auto"),
                        Some(pc) => format!(
                            "{} · {}",
                            pitch_class_name(pc),
                            if self.staff_key_override_minor {
                                tr.t("key_minor")
                            } else {
                                tr.t("key_major")
                            }
                        ),
                    };
                    egui::ComboBox::from_id_salt("staff_key_tonic")
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(
                                    self.staff_key_override_pc.is_none(),
                                    bright(&tr.t("key_auto")),
                                )
                                .clicked()
                            {
                                self.apply_track_key(None, false);
                            }
                            for pc in 0u8..12 {
                                if ui
                                    .selectable_label(
                                        self.staff_key_override_pc == Some(pc),
                                        pitch_class_name(pc),
                                    )
                                    .clicked()
                                {
                                    self.apply_track_key(Some(pc), self.staff_key_override_minor);
                                }
                            }
                        });
                    if self.staff_key_override_pc.is_some() {
                        let mut minor = self.staff_key_override_minor;
                        let mode_label = if minor {
                            tr.t("key_minor")
                        } else {
                            tr.t("key_major")
                        };
                        egui::ComboBox::from_id_salt("staff_key_mode")
                            .selected_text(bright(&mode_label))
                            .width(72.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut minor, false, bright(&tr.t("key_major")));
                                ui.selectable_value(&mut minor, true, bright(&tr.t("key_minor")));
                            })
                            .response
                            .on_hover_text(tr.t("key_manual_hint"));
                        if minor != self.staff_key_override_minor {
                            self.apply_track_key(self.staff_key_override_pc, minor);
                        }
                    }
                });
                if self.staff_key_override_pc.is_some() {
                    ui.label(bright(&tr.t("key_manual_hint")).small());
                }
            }
            ui.horizontal_wrapped(|ui| {
                let busy = self.score_job.is_some();
                if ui
                    .add_enabled(!busy && self.score_track.is_some(), egui::Button::new(bright(&tr.t("score_save"))))
                    .on_hover_text(tr.t("score_save_vocals_tip"))
                    .clicked()
                {
                    self.start_score_save();
                }
                let can_export = !busy
                    && self
                        .score
                        .as_ref()
                        .is_some_and(|score| score.has_notes());
                if ui
                    .add_enabled(can_export, egui::Button::new(bright(&tr.t("score_export"))))
                    .on_hover_text(tr.t("score_export_tip"))
                    .clicked()
                {
                    self.export_saved_staff();
                }
                if ui
                    .add_enabled(self.score_track.is_some(), egui::Button::new(bright(&tr.t("align_import"))))
                    .on_hover_text(tr.t("align_import_tip"))
                    .clicked()
                {
                    self.import_align();
                }
                let installing_sofa = self.sofa_installer.is_some();
                let aligning = self.align_job.is_some();
                if ui
                    .add_enabled(
                        !aligning && !installing_sofa && self.score_track.is_some(),
                        egui::Button::new(bright(&tr.t("sofa_align"))),
                    )
                    .on_hover_text(tr.t("sofa_align_tip"))
                    .clicked()
                {
                    self.start_sofa_align();
                }
                if aligning
                    && ui
                        .button(bright(&tr.t("sofa_cancel")))
                        .clicked()
                {
                    if let Some(job) = self.align_job.as_ref() {
                        job.cancel();
                    }
                }
                let can_study = can_export && self.align.as_ref().is_some_and(|align| align.has_syllables());
                if ui
                    .add_enabled(can_study, egui::Button::new(bright(&tr.t("study_export"))))
                    .on_hover_text(tr.t("study_export_tip"))
                    .clicked()
                {
                    self.export_study();
                }
            });
            ui.horizontal_wrapped(|ui| {
                let installing_sofa = self.sofa_installer.is_some();
                if ui
                    .add_enabled(
                        !installing_sofa && self.installer.is_none(),
                        egui::Button::new(bright(&tr.t("sofa_install"))),
                    )
                    .on_hover_text(tr.t("sofa_install_tip"))
                    .clicked()
                {
                    self.open_sofa_install(false);
                }
                if ui
                    .button(bright(&tr.t("sofa_dir")))
                    .on_hover_text(self.aligner.sofa_dir.display().to_string())
                    .clicked()
                {
                    self.choose_sofa_dir();
                }
                if ui
                    .button(bright(&tr.t("sofa_model")))
                    .on_hover_text(self.aligner.model_path.display().to_string())
                    .clicked()
                {
                    self.choose_sofa_model();
                }
                if installing_sofa
                    && ui
                        .button(bright(&tr.t("sofa_install_cancel")))
                        .clicked()
                {
                    if let Some(installer) = self.sofa_installer.as_ref() {
                        installer.cancel();
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(bright(&tr.t("score_export_secs")).small())
                    .on_hover_text(tr.t("score_export_secs_tip"));
                let secs_before = self.score_export_secs;
                egui::ComboBox::from_id_salt("score_export_secs")
                    .selected_text(bright(&format!("{} 秒", self.score_export_secs)))
                    .width(72.0)
                    .show_ui(ui, |ui| {
                        for secs in score_export::ROW_SECS_MIN..=score_export::ROW_SECS_MAX {
                            ui.selectable_value(
                                &mut self.score_export_secs,
                                secs,
                                bright(&format!("{secs}")),
                            )
                            .on_hover_text(tr.t("score_export_secs_tip"));
                        }
                    })
                    .response
                    .on_hover_text(tr.t("score_export_secs_tip"));
                if self.score_export_secs != secs_before {
                    self.mark_persist();
                }
                ui.label(bright(&tr.t("score_export_height")).small())
                    .on_hover_text(tr.t("score_export_height_tip"));
                let height_before = self.score_export_height;
                egui::ComboBox::from_id_salt("score_export_height")
                    .selected_text(bright(&self.score_export_height.to_string()))
                    .width(64.0)
                    .show_ui(ui, |ui| {
                        for height in score_export::ROW_HEIGHT_CHOICES {
                            ui.selectable_value(
                                &mut self.score_export_height,
                                height,
                                bright(&height.to_string()),
                            )
                            .on_hover_text(tr.t("score_export_height_tip"));
                        }
                    })
                    .response
                    .on_hover_text(tr.t("score_export_height_tip"));
                if self.score_export_height != height_before {
                    self.mark_persist();
                }
                ui.label(bright(&tr.t("score_export_font")).small())
                    .on_hover_text(tr.t("score_export_font_tip"));
                let font_shown = self
                    .score_export_font
                    .unwrap_or_else(|| score_export::default_export_font(self.score_export_secs));
                let font_before = self.score_export_font;
                egui::ComboBox::from_id_salt("score_export_font")
                    .selected_text(bright(&format!("{font_shown:.0}")))
                    .width(56.0)
                    .show_ui(ui, |ui| {
                        for size in score_export::EXPORT_FONT_CHOICES {
                            ui.selectable_value(
                                &mut self.score_export_font,
                                Some(size),
                                bright(&format!("{size:.0}")),
                            )
                            .on_hover_text(tr.t("score_export_font_tip"));
                        }
                    })
                    .response
                    .on_hover_text(tr.t("score_export_font_tip"));
                if self.score_export_font != font_before {
                    self.mark_persist();
                }
                ui.label(bright(&tr.t("score_export_time_font")).small())
                    .on_hover_text(tr.t("score_export_time_font_tip"));
                let time_shown = self.score_export_time_font.unwrap_or_else(|| {
                    score_export::default_time_font(self.score_export_secs)
                });
                let time_before = self.score_export_time_font;
                egui::ComboBox::from_id_salt("score_export_time_font")
                    .selected_text(bright(&format!("{time_shown:.0}")))
                    .width(56.0)
                    .show_ui(ui, |ui| {
                        for size in score_export::EXPORT_FONT_CHOICES {
                            ui.selectable_value(
                                &mut self.score_export_time_font,
                                Some(size),
                                bright(&format!("{size:.0}")),
                            )
                            .on_hover_text(tr.t("score_export_time_font_tip"));
                        }
                    })
                    .response
                    .on_hover_text(tr.t("score_export_time_font_tip"));
                if self.score_export_time_font != time_before {
                    self.mark_persist();
                }
                ui.label(bright(&tr.t("score_export_lyric_font")).small())
                    .on_hover_text(tr.t("score_export_lyric_font_tip"));
                let lyric_shown = self
                    .score_export_lyric_font
                    .unwrap_or_else(score_export::default_lyric_font);
                let lyric_before = self.score_export_lyric_font;
                egui::ComboBox::from_id_salt("score_export_lyric_font")
                    .selected_text(bright(&format!("{lyric_shown:.0}")))
                    .width(56.0)
                    .show_ui(ui, |ui| {
                        for size in score_export::EXPORT_FONT_CHOICES {
                            ui.selectable_value(
                                &mut self.score_export_lyric_font,
                                Some(size),
                                bright(&format!("{size:.0}")),
                            )
                            .on_hover_text(tr.t("score_export_lyric_font_tip"));
                        }
                    })
                    .response
                    .on_hover_text(tr.t("score_export_lyric_font_tip"));
                if self.score_export_lyric_font != lyric_before {
                    self.mark_persist();
                }
            });
            let status = if self.score_status.is_empty() {
                if self.score.as_ref().is_some_and(|score| score.has_notes()) {
                    tr.t("score_loaded")
                } else {
                    tr.t("score_missing")
                }
            } else {
                self.score_status.clone()
            };
            ui.label(bright(&status).small());
            let selected_label = self.score_selected.and_then(|index| {
                self.score
                    .as_ref()
                    .and_then(|score| score.notes.get(index))
                    .map(|note| note_name_from_midi(note.midi))
            });
            if let Some(label) = selected_label {
                let mut down = false;
                let mut up = false;
                let mut reset = false;
                ui.horizontal_wrapped(|ui| {
                    ui.label(bright(&label).small());
                    down = ui.button(bright(&tr.t("score_note_down"))).clicked();
                    up = ui.button(bright(&tr.t("score_note_up"))).clicked();
                    reset = ui.button(bright(&tr.t("score_note_reset"))).clicked();
                });
                if down {
                    self.nudge_selected_note(-1, false);
                } else if up {
                    self.nudge_selected_note(1, false);
                } else if reset {
                    self.nudge_selected_note(0, true);
                }
            } else if self.score.as_ref().is_some_and(|score| score.has_notes()) {
                ui.label(bright(&tr.t("score_note_pick")).small());
            }
        }
        ui.horizontal(|ui| {
            let half = ((ui.available_width() - ui.spacing().item_spacing.x) / 2.0).max(90.0);
            ui.vertical(|ui| {
                ui.set_width(half);
                ui.label(bright(&tr.t("viz_f0_min")).size(12.0));
                let mut f0_min = self.f0_min_hz;
                if ui
                    .add(
                        egui::Slider::new(&mut f0_min, 30.0..=500.0)
                            .integer()
                            .suffix(" Hz"),
                    )
                    .changed()
                {
                    self.f0_min_hz = f0_min;
                    self.apply_pitch();
                }
            });
            ui.vertical(|ui| {
                ui.set_width(half);
                ui.label(bright(&tr.t("viz_f0_max")).size(12.0));
                let mut f0_max = self.f0_max_hz;
                if ui
                    .add(
                        egui::Slider::new(&mut f0_max, 500.0..=4000.0)
                            .integer()
                            .suffix(" Hz"),
                    )
                    .changed()
                {
                    self.f0_max_hz = f0_max;
                    self.apply_pitch();
                }
            });
        });

        ui.separator();
        ui.label(
            bright(&tr.t("pitch_section"))
                .strong()
                .size(theme::palette().heading_pt - 1.0),
        );
        ui.horizontal_wrapped(|ui| {
            ui.label(bright(&tr.t("pitch_voice")).small());
            let matched = VOICE_PRESETS.iter().find(|preset| {
                (self.f0_min_hz - preset.f_min).abs() < 0.5
                    && (self.f0_max_hz - preset.f_max).abs() < 0.5
                    && (self.pitch_params.window_ms - preset.window_ms).abs() < 0.5
                    && (self.pitch_params.min_conf - preset.min_conf).abs() < 0.005
                    && (self.pitch_params.jump_semitones - preset.jump_semitones).abs() < 0.01
            });
            let selected_text = matched
                .map(|preset| tr.t(preset.key))
                .unwrap_or_else(|| tr.t("pitch_preset_custom"));
            let mut chosen: Option<VoicePreset> = None;
            egui::ComboBox::from_id_salt("pitch_voice_combo")
                .selected_text(bright(&selected_text))
                .width(88.0)
                .show_ui(ui, |ui| {
                    for preset in VOICE_PRESETS {
                        let selected = matched.is_some_and(|current| current.key == preset.key);
                        let mut tip = if self.lang == Lang::En {
                            format!(
                                "F0 {:.0}–{:.0} Hz · staff {:.0}–{:.0} Hz",
                                preset.f_min, preset.f_max, preset.staff_min_hz, preset.staff_max_hz
                            )
                        } else {
                            format!(
                                "基频 {:.0}–{:.0} Hz · 五线谱 {:.0}–{:.0} Hz",
                                preset.f_min, preset.f_max, preset.staff_min_hz, preset.staff_max_hz
                            )
                        };
                        if preset.key == "pitch_preset_wide" {
                            tip.push_str(" · ");
                            tip.push_str(&tr.t("pitch_preset_wide_tip"));
                        }
                        if ui
                            .selectable_label(selected, bright(&tr.t(preset.key)))
                            .on_hover_text(tip)
                            .clicked()
                        {
                            chosen = Some(preset);
                        }
                    }
                });
            if let Some(preset) = chosen {
                self.f0_min_hz = preset.f_min;
                self.f0_max_hz = preset.f_max;
                self.pitch_params.window_ms = preset.window_ms;
                self.pitch_params.min_conf = preset.min_conf;
                self.pitch_params.jump_semitones = preset.jump_semitones;
                self.staff_min_hz = preset.staff_min_hz;
                self.staff_max_hz = preset.staff_max_hz;
                self.apply_pitch();
            }
        });
        ui.scope(|ui| {
            ui.horizontal(|ui| {
                let half = ((ui.available_width() - ui.spacing().item_spacing.x) / 2.0).max(90.0);
                ui.vertical(|ui| {
                    ui.set_width(half);
                    ui.label(bright(&tr.t("pitch_window")).size(12.0))
                        .on_hover_text(tr.t("pitch_window_tip"));
                    let mut win_ms = self.pitch_params.window_ms;
                    if ui
                        .add(
                            egui::Slider::new(&mut win_ms, 20.0..=80.0)
                                .integer()
                                .suffix(" ms"),
                        )
                        .on_hover_text(tr.t("pitch_window_tip"))
                        .changed()
                    {
                        self.pitch_params.window_ms = win_ms;
                        self.apply_pitch();
                    }
                });
                ui.vertical(|ui| {
                    ui.set_width(half);
                    ui.label(bright(&tr.t("pitch_conf")).size(12.0))
                        .on_hover_text(tr.t("pitch_conf_tip"));
                    let mut min_conf = self.pitch_params.min_conf;
                    if ui
                        .add(egui::Slider::new(&mut min_conf, 0.15..=0.60).fixed_decimals(2))
                        .on_hover_text(tr.t("pitch_conf_tip"))
                        .changed()
                    {
                        self.pitch_params.min_conf = min_conf;
                        self.apply_pitch();
                    }
                });
            });
            ui.horizontal(|ui| {
                if ui
                    .checkbox(
                        &mut self.pitch_params.smooth,
                        bright(&tr.t("pitch_smooth")),
                    )
                    .on_hover_text(tr.t("pitch_smooth_tip"))
                    .changed()
                {
                    self.apply_pitch();
                }
                if ui
                    .checkbox(
                        &mut self.pitch_params.fold_octaves,
                        bright(&tr.t("pitch_fold")),
                    )
                    .on_hover_text(tr.t("pitch_fold_tip"))
                    .changed()
                {
                    self.apply_pitch();
                }
                if ui
                    .checkbox(&mut self.pitch_params.hann, bright(&tr.t("pitch_hann")))
                    .on_hover_text(tr.t("pitch_hann_tip"))
                    .changed()
                {
                    self.apply_pitch();
                }
            });
            ui.horizontal(|ui| {
                ui.label(bright(&tr.t("pitch_frames")).small())
                    .on_hover_text(tr.t("pitch_frames_tip"));
                let before = self.pitch_params.jump_frames;
                egui::ComboBox::from_id_salt("pitch_frames_combo")
                    .selected_text(bright(&before.to_string()))
                    .width(56.0)
                    .show_ui(ui, |ui| {
                        for frames in 1u8..=9 {
                            ui.selectable_value(
                                &mut self.pitch_params.jump_frames,
                                frames,
                                bright(&frames.to_string()),
                            )
                            .on_hover_text(tr.t("pitch_frames_tip"));
                        }
                    });
                if self.pitch_params.jump_frames != before {
                    self.apply_pitch();
                }
            });
            ui.label(bright(&tr.t("pitch_jump")).size(12.0))
                .on_hover_text(tr.t("pitch_jump_tip"));
            let mut jump = self.pitch_params.jump_semitones;
            if ui
                .add(
                    egui::Slider::new(&mut jump, 2.0..=48.0)
                        .step_by(0.5)
                        .suffix(" st"),
                )
                .changed()
            {
                self.pitch_params.jump_semitones = jump;
                self.apply_pitch();
            }
        });
    }

    fn draw_settings_panel(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        snap_device: &str,
        snap_rate: u32,
    ) {
        let tr = self.tr();
        let bright = |s: &str| egui::RichText::new(s).color(theme::TEXT_BRIGHT());
        compact_panel_style(ui);
        egui::ScrollArea::vertical().show(ui, |ui| {
            compact_panel_style(ui);

            // DSP / EQ first (merged from former DSP tab).
            ui.label(
                bright(&tr.t("dsp"))
                    .strong()
                    .size(theme::palette().heading_pt - 1.0),
            );
            self.draw_dsp_panel(ui);

            ui.separator();
            ui.label(bright(&tr.t("theme")));
            ui.horizontal_wrapped(|ui| {
                for id in ThemeId::all() {
                    let selected = self.theme_id == id;
                    if ui
                        .selectable_label(selected, bright(&tr.t(id.key())))
                        .clicked()
                    {
                        self.theme_id = id;
                        theme::apply(ctx, id);
                        self.mark_persist();
                    }
                }
            });

            ui.separator();
            ui.label(bright(&tr.t("output"))).on_hover_text(tr.t("output_hint"));
            if self.output_dev_names.is_none() && self.output_dev_rx.is_none() {
                self.refresh_output_devices();
            }
            let using_default = self.output_device.trim().is_empty();
            if ui
                .selectable_label(using_default, bright(&tr.t("output_default")))
                .clicked()
                && !using_default
            {
                self.set_output_device(String::new());
            }
            if self.output_dev_rx.is_some() && self.output_dev_names.is_none() {
                ui.label(bright(&tr.t("output_listing")).small());
            }
            let names = self.output_dev_names.clone().unwrap_or_default();
            if self.output_dev_names.as_ref().is_some_and(|n| n.is_empty())
                && self.output_dev_rx.is_none()
            {
                ui.label(bright(&tr.t("output_none")).small());
            }
            for name in &names {
                let selected = self.output_device.eq_ignore_ascii_case(name);
                if ui.selectable_label(selected, bright(name)).clicked() && !selected {
                    self.set_output_device(name.clone());
                }
            }
            if !self.output_device.is_empty()
                && !names
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&self.output_device))
                && self.output_dev_names.is_some()
            {
                ui.label(
                    egui::RichText::new(tr.tf("output_saved_missing", &self.output_device))
                        .color(theme::TEXT_DIM())
                        .small(),
                );
            }
            if self.dsd_mode == crate::engine::dsd_out::DsdOutputMode::AsioNative {
                ui.label(
                    egui::RichText::new(tr.t("output_asio_busy"))
                        .color(theme::TEXT_DIM())
                        .small(),
                );
            }
            if ui.button(bright(&tr.t("output_refresh"))).clicked() {
                self.refresh_output_devices();
            }
            ui.label(bright(&format!("{snap_device} · {snap_rate} Hz")).small());
            #[cfg(windows)]
            {
                let note = self.exclusive_note();
                let exclusive_tip = if note.is_empty() {
                    tr.t("exclusive_pcm_tip")
                } else {
                    format!("{note}\n{}", tr.t("exclusive_pcm_tip"))
                };
                let mut want_exclusive = self.prefer_exclusive;
                let exclusive_resp = ui
                    .checkbox(&mut want_exclusive, bright(&tr.t("prefer_exclusive")))
                    .on_hover_text(exclusive_tip);
                if exclusive_resp.changed() {
                    self.active_profile.clear();
                    self.prefer_exclusive = want_exclusive;
                    self.engine
                        .send(EngineCommand::SetPreferExclusive(want_exclusive));
                    self.mark_persist();
                }
                let mut want_direct = self.direct;
                let direct_resp = ui
                    .checkbox(&mut want_direct, bright(&tr.t("direct_output")))
                    .on_hover_text(tr.t("direct_tip"));
                if direct_resp.changed() {
                    self.active_profile.clear();
                    self.direct = want_direct;
                    self.engine.send(EngineCommand::SetDirect(want_direct));
                    self.mark_persist();
                }
            }

            ui.add_space(4.0);
            ui.label(bright(&tr.t("dsd_output")));
            ui.horizontal(|ui| {
                use crate::engine::dsd_out::DsdOutputMode;
                #[cfg(windows)]
                let modes: &[(DsdOutputMode, &str)] = &[
                    (DsdOutputMode::Pcm, ""),
                    (DsdOutputMode::Dop, "dsd_dop_hint"),
                    (DsdOutputMode::AsioNative, "dsd_asio_hint"),
                ];
                #[cfg(not(windows))]
                let modes: &[(DsdOutputMode, &str)] = &[(DsdOutputMode::Pcm, "dsd_mac_pcm_only")];
                for &(m, tip_key) in modes {
                    let selected = self.dsd_mode == m;
                    let mut resp = ui.selectable_label(selected, bright(&tr.t(m.key())));
                    if !tip_key.is_empty() {
                        resp = resp.on_hover_text(tr.t(tip_key));
                    }
                    if resp.clicked() {
                        if !selected {
                            self.active_profile.clear();
                        }
                        self.dsd_mode = m;
                        self.engine.send(EngineCommand::SetDsdMode(m));
                        if m == DsdOutputMode::AsioNative
                            && !crate::engine::asio_dsd::native_dsd_available()
                        {
                            self.status_line = tr.t("dsd_asio_stub");
                        }
                        self.mark_persist();
                    }
                }
            });
            #[cfg(windows)]
            if !crate::engine::asio_dsd::native_dsd_available() {
                ui.label(bright(&tr.t("dsd_asio_stub")).small());
            }
            #[cfg(windows)]
            {
                egui::CollapsingHeader::new(bright(&tr.t("asio_drivers")))
                    .default_open(false)
                    .show(ui, |ui| {
                        self.ensure_asio_cache();
                        let (cpal_asio, asio) = self.asio_cache.clone().unwrap_or_default();
                        if crate::engine::output::asio_feature_enabled() {
                            ui.label(bright(&tr.t("asio_build_yes")).small());
                            if crate::engine::asio_dsd::native_dsd_available() {
                                ui.label(bright(&tr.t("dsd_asio_ready")).small());
                            } else {
                                ui.label(bright(&tr.t("dsd_asio_stub")).small());
                            }
                            if !cpal_asio.is_empty() {
                                for n in &cpal_asio {
                                    ui.label(bright(&format!("· {n}")).small());
                                }
                            }
                        } else {
                            ui.label(bright(&tr.t("asio_build_no")).small());
                        }
                        if asio.is_empty() {
                            ui.label(bright(&tr.t("asio_none")).small());
                        } else {
                            for d in &asio {
                                ui.label(bright(&format!("· {}", d.name)).small());
                            }
                        }
                    });
            }

            self.paint_profiles(ui);
            ui.separator();
            ui.label(bright(&tr.t("network")).strong());
            ui.horizontal(|ui| {
                let label = if self.upnp_scanning {
                    tr.t("upnp_scanning")
                } else {
                    tr.t("upnp_scan")
                };
                if ui
                    .add_enabled(!self.upnp_scanning, egui::Button::new(bright(&label)))
                    .on_hover_text(tr.t("network_hint"))
                    .clicked()
                {
                    self.start_upnp_scan();
                }
            });
            if !self.upnp_status.is_empty() {
                ui.label(bright(&self.upnp_status).small());
            }
            {
                let local = self.cast_target.is_none();
                if ui
                    .selectable_label(local, bright(&tr.t("cast_local")))
                    .clicked()
                    && !local
                {
                    self.choose_cast(None);
                }
            }
            if !self.upnp_devices.is_empty() {
                let mut open_loc: Option<String> = None;
                let mut push: Option<crate::cast::CastTarget> = None;
                for d in &self.upnp_devices {
                    let line = format!("[{}] {}", d.kind, d.name);
                    let can_browse = d.kind == "MediaServer" || d.kind == "RootDevice";
                    let is_renderer = d.kind == "MediaRenderer";
                    if can_browse {
                        if ui
                            .add_enabled(
                                !self.upnp_browse_busy,
                                egui::Button::new(bright(&format!("· {line}"))),
                            )
                            .on_hover_text(format!("{}\n{}", tr.t("upnp_open_hint"), d.location))
                            .clicked()
                        {
                            open_loc = Some(d.location.clone());
                        }
                    } else if is_renderer {
                        let selected = matches!(
                            &self.cast_target,
                            Some(crate::cast::CastTarget::Upnp { location, .. }) if location == &d.location
                        );
                        let label = format!("{} {}", tr.t("cast_to"), d.name);
                        if ui.selectable_label(selected, bright(&label)).clicked() && !selected {
                            push = Some(crate::cast::CastTarget::Upnp {
                                name: d.name.clone(),
                                location: d.location.clone(),
                            });
                        }
                    } else {
                        ui.label(bright(&format!("· {line}")).small())
                            .on_hover_text(&d.location);
                    }
                }
                if let Some(loc) = open_loc {
                    self.open_upnp_server(loc);
                }
                if let Some(target) = push {
                    self.choose_cast(Some(target));
                }
            }
            if !self.chromecast_devices.is_empty() {
                let mut push: Option<crate::cast::CastTarget> = None;
                for d in &self.chromecast_devices {
                    let selected = matches!(
                        &self.cast_target,
                        Some(crate::cast::CastTarget::Chromecast { host, port, .. })
                            if host == &d.host && *port == d.port
                    );
                    let label = format!("{} {} ({})", tr.t("cast_to"), d.name, d.host);
                    if ui.selectable_label(selected, bright(&label)).clicked() && !selected {
                        push = Some(crate::cast::CastTarget::Chromecast {
                            name: d.name.clone(),
                            host: d.host.clone(),
                            port: d.port,
                        });
                    }
                }
                if let Some(target) = push {
                    self.choose_cast(Some(target));
                }
            }
            if self.upnp_cd.is_some() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !self.upnp_browse_stack.is_empty() && !self.upnp_browse_busy,
                            egui::Button::new(bright(&tr.t("upnp_back"))),
                        )
                        .clicked()
                    {
                        if let Some(pid) = self.upnp_browse_stack.pop() {
                            self.browse_upnp(pid, false);
                        }
                    }
                    ui.label(
                        bright(&format!("{} / {}", tr.t("upnp_folder"), self.upnp_browse_id))
                            .small(),
                    );
                });
                let mut browse_id: Option<String> = None;
                let mut play: Option<(String, String)> = None;
                for e in &self.upnp_entries {
                    if e.is_container {
                        if ui
                            .add_enabled(
                                !self.upnp_browse_busy,
                                egui::Button::new(bright(&format!("[ ] {}", e.title))),
                            )
                            .clicked()
                        {
                            browse_id = Some(e.id.clone());
                        }
                    } else if let Some(url) = &e.res_url {
                        if ui
                            .add_enabled(
                                !self.upnp_browse_busy,
                                egui::Button::new(bright(&format!("> {}", e.title))),
                            )
                            .clicked()
                        {
                            play = Some((url.clone(), e.title.clone()));
                        }
                    } else {
                        ui.label(bright(&format!("· {}", e.title)).small());
                    }
                }
                if let Some(id) = browse_id {
                    self.browse_upnp(id, true);
                }
                if let Some((url, title)) = play {
                    self.play_upnp_item(url, title);
                }
            }

            ui.separator();
            ui.label(bright(&tr.t("folders")));
            ui.label(bright(&tr.tf("library", self.library.tracks.len())).small());
            ui.horizontal(|ui| {
                if ui
                    .button(bright(&tr.t("import_library")))
                    .on_hover_text(tr.t("import_library_tip"))
                    .clicked()
                {
                    self.import_library_dialog();
                }
                let clear_label = if self.confirm_clear_library {
                    tr.t("clear_library_confirm")
                } else {
                    tr.t("clear_library")
                };
                if ui.button(bright(&clear_label)).clicked() {
                    if self.confirm_clear_library {
                        self.confirm_clear_library = false;
                        self.library = Library::default();
                        self.invalidate_list_view();
                        self.selected = None;
                        self.marked.clear();
                        self.mark_anchor = None;
                        self.clear_cue();
                        self.lib_filter = LibFilter::All;
                        self.play_queue.clear();
                        self.playlist_rows.clear();
                        self.prime_following_track();
                        self.cover_textures.clear();
                        self.cover_decoded.clear();
                        self.cover_miss.clear();
                        self.cover_decode_miss.clear();
                        self.cover_resolve_inflight.clear();
                        self.cover_decode_inflight.clear();
                        self.status_line = self.tr().t("ready");
                        self.mark_persist();
                        self.flush_persist_if_dirty();
                    } else {
                        self.confirm_clear_library = true;
                        self.status_line = self.tr().t("clear_library_confirm_hint");
                    }
                }
                if self.confirm_clear_library
                    && ui.button(bright(&tr.t("sep_cancel"))).clicked()
                {
                    self.confirm_clear_library = false;
                }
                if ui.button(bright(&tr.t("clear_upnp_cache"))).clicked() {
                    let dir = crate::persist::data_dir().join("upnp-cache");
                    let mut n = 0usize;
                    if dir.is_dir() {
                        if let Ok(rd) = std::fs::read_dir(&dir) {
                            for e in rd.flatten() {
                                if e.path().is_file() && std::fs::remove_file(e.path()).is_ok() {
                                    n += 1;
                                }
                            }
                        }
                    }
                    self.status_line = self.tr().tf("clear_upnp_ok", n);
                }
            });

            ui.separator();
            egui::CollapsingHeader::new(bright(&tr.t("about")))
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(
                        bright(&format!("{} v{}", crate::brand::APP_TITLE, env!("CARGO_PKG_VERSION"))).small(),
                    );
                    ui.label(
                        bright(&format!(
                            "{}: {}",
                            tr.t("data_dir"),
                            crate::persist::data_dir().display()
                        ))
                        .small(),
                    );
                    ui.label(bright(&tr.t("shortcuts")).small());
                    // Only surface font status when still loading or failed.
                    let font_ok = self.font_status.contains("已加载")
                        || self.font_status.contains("CJK font loaded");
                    if !font_ok {
                        ui.label(bright(&self.font_status).small());
                    }
                });
        });
    }

    fn draw_lyrics_panel(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        height: f32,
        pos: f64,
        snap: &crate::engine::player::PlayerSnapshot,
        info_only: bool,
    ) {
        let tr = self.tr();
        let (rect, panel_response) =
            ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
        let current_pick = self.lyrics_pick;
        let source_head = tr.t("lyrics_source_head");
        let source_hint = tr.t("lyrics_source_hint");
        let menu_font = theme::palette().small_pt;
        let menu_text = if theme::palette().is_light() {
            egui::Color32::BLACK
        } else {
            theme::TEXT_BRIGHT()
        };
        let mut source_items = vec![
            (LyricsPick::Auto, tr.t("lyrics_source_auto")),
            (LyricsPick::Local, tr.t("lyrics_source_local")),
        ];
        source_items.extend(
            lyrics::LyricsProvider::ALL
                .iter()
                .map(|&provider| {
                    (
                        LyricsPick::Online(provider),
                        tr.t(provider.label_key()),
                    )
                }),
        );
        let mut picked = None;
        panel_response
            .on_hover_text(source_hint)
            .context_menu(|ui| {
                ui.style_mut().text_styles.insert(
                    egui::TextStyle::Body,
                    egui::FontId::proportional(menu_font),
                );
                ui.style_mut().text_styles.insert(
                    egui::TextStyle::Button,
                    egui::FontId::proportional(menu_font),
                );
                ui.style_mut().text_styles.insert(
                    egui::TextStyle::Small,
                    egui::FontId::proportional(menu_font),
                );
                ui.visuals_mut().override_text_color = Some(menu_text);
                ui.label(
                    egui::RichText::new(&source_head)
                        .strong()
                        .size(menu_font)
                        .color(menu_text),
                );
                ui.separator();
                for (pick, label) in &source_items {
                    let text = egui::RichText::new(label)
                        .size(menu_font)
                        .color(menu_text);
                    if ui.selectable_label(current_pick == *pick, text).clicked() {
                        picked = Some(*pick);
                        ui.close_menu();
                    }
                }
            });
        if let Some(pick) = picked {
            self.request_lyrics_pick(pick);
        }
        ui.painter().rect_filled(rect, 2.0, theme::BG_PANEL());
        ui.painter()
            .rect_stroke(rect, 2.0, egui::Stroke::new(1.0_f32, theme::BORDER()));

        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(rect.shrink(8.0)), |ui| {
            if !info_only {
                ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(tr.t("lyrics"))
                        .color(theme::TEXT_BRIGHT())
                        .small()
                        .strong(),
                );
                if !self.lyrics_status.is_empty() {
                    ui.label(
                        egui::RichText::new(&self.lyrics_status)
                            .color(theme::TEXT_DIM())
                            .small(),
                    );
                }
                // Timeline nudge: 向前 = earlier (+), 向后 = later (−). Right-click ±0.1s.
                if self.lyrics.synced && !self.lyrics.lines.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let off = self.lyrics_offset_secs;
                        let off_label = if off.abs() < 0.05 {
                            "0.0s".to_string()
                        } else {
                            format!("{off:+.1}s")
                        };
                        let tip = tr.tf("lyrics_offset_tip", &off_label);
                        if ui
                            .small_button("↺")
                            .on_hover_text(format!("{} · {}", tip, tr.t("lyrics_offset_reset")))
                            .clicked()
                        {
                            self.reset_lyrics_offset();
                        }
                        let fine = tr.t("lyrics_offset_fine");
                        let earlier = ui
                            .small_button("+0.5")
                            .on_hover_text(format!(
                                "{} · {} · {}",
                                tip,
                                tr.t("lyrics_offset_earlier"),
                                fine
                            ));
                        if earlier.clicked() {
                            self.nudge_lyrics_offset(0.5);
                        }
                        if earlier.secondary_clicked() {
                            self.nudge_lyrics_offset(0.1);
                        }
                        ui.label(
                            egui::RichText::new(&off_label)
                                .color(if off.abs() < 0.05 {
                                    theme::TEXT_DIM()
                                } else {
                                    theme::ACCENT()
                                })
                                .small()
                                .monospace(),
                        );
                        let later = ui
                            .small_button("−0.5")
                            .on_hover_text(format!(
                                "{} · {} · {}",
                                tip,
                                tr.t("lyrics_offset_later"),
                                fine
                            ));
                        if later.clicked() {
                            self.nudge_lyrics_offset(-0.5);
                        }
                        if later.secondary_clicked() {
                            self.nudge_lyrics_offset(-0.1);
                        }
                    });
                }
            });
            }
            if info_only || self.lyrics.lines.is_empty() {
                // No lyrics selected (or none available): metadata only.
                ui.add_space(if info_only { 2.0 } else { 12.0 });
                if let Some(idx) = self.selected {
                    if let Some(t) = self.library.tracks.get(idx) {
                        let unknown = tr.t("unknown_artist");
                        let unknown_album = tr.t("unknown_album");
                        ui.vertical_centered(|ui| {
                            ui.label(
                                egui::RichText::new(&t.title)
                                    .color(theme::TEXT_BRIGHT())
                                    .size(22.0)
                                    .strong(),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new(t.display_artist(&unknown))
                                    .color(theme::TEXT())
                                    .size(15.0),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(t.display_album(&unknown_album))
                                    .color(theme::TEXT_DIM())
                                    .size(14.0),
                            );
                            ui.add_space(10.0);
                            let dur = if t.duration_secs > 0.0 {
                                t.duration_secs
                            } else {
                                snap.duration_secs
                            };
                            let mut parts: Vec<String> = vec![
                                t.format_label(),
                                format_time(dur),
                            ];
                            // The library copy is often the 48 kHz probe taken before DoP
                            // opened. While this track is loaded, show the same rate as
                            // the status line and the transport.
                            let playing_this = snap.path.as_ref().is_some_and(|p| p == &t.path);
                            if playing_this && snap.sample_rate > 0 {
                                parts.push(crate::engine::dsd_out::playback_rate_text(
                                    snap.sample_rate,
                                    snap.dsd_direct,
                                ));
                            } else if t.sample_rate_hz > 0 {
                                parts.push(format!("{} Hz", t.sample_rate_hz));
                            }
                            if !(playing_this && snap.dsd_direct) {
                                let depth = t.bit_depth_label();
                                if !depth.is_empty() {
                                    parts.push(depth);
                                }
                            }
                            parts.push(t.channel_label());
                            let meta = parts.join("  ·  ");
                            ui.label(
                                egui::RichText::new(meta)
                                    .color(theme::TEXT_DIM())
                                    .size(13.0),
                            );
                            if !t.genre.is_empty() {
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(&t.genre)
                                        .color(theme::TEXT_DIM())
                                        .size(12.0),
                                );
                            }
                            if !self.lyrics_status.is_empty() {
                                ui.add_space(10.0);
                                ui.label(
                                    egui::RichText::new(&self.lyrics_status)
                                        .color(theme::TEXT_DIM())
                                        .small(),
                                );
                            } else {
                                ui.add_space(10.0);
                                ui.label(
                                    egui::RichText::new(tr.t("lyrics_none"))
                                        .color(theme::TEXT_DIM())
                                        .small(),
                                );
                            }
                        });
                    } else {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                egui::RichText::new(tr.t("lyrics_none"))
                                    .color(theme::TEXT_DIM()),
                            );
                        });
                    }
                } else {
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new(tr.t("pick_track"))
                                .color(theme::TEXT_DIM()),
                        );
                    });
                }
                return;
            }
            // Offset: + earlier (向前), − later (向后).
            // Network results and numbered CUE sidecars store track-relative
            // timestamps; a container-wide sidecar keeps the image timeline.
            let cue_start = self
                .lyrics_query
                .as_ref()
                .and_then(|query| query.start_secs)
                .unwrap_or(0.0);
            let lyric_pos = if self.lyrics_track_relative {
                (pos - cue_start + self.lyrics_offset_secs).max(0.0)
            } else {
                (pos + self.lyrics_offset_secs).max(0.0)
            };
            let active = lyrics::active_line_index(&self.lyrics, lyric_pos);
            let base = self.lyrics_font_size.clamp(12.0, 36.0);
            // All lyric text is one step larger than the stored setting. The
            // active line is two steps larger than the others; in enhanced LRC
            // the current word is another two steps larger than its siblings.
            let inactive_size = (base + 1.0).min(36.0);
            let active_size = (inactive_size + 2.0).min(38.0);
            egui::ScrollArea::vertical()
                .id_salt("lyrics_scroll")
                .max_height(height - 40.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    for (i, line) in self.lyrics.lines.iter().enumerate() {
                        let is_active = active == Some(i);
                        ui.vertical_centered(|ui| {
                            if is_active && !line.words.is_empty() {
                                // Karaoke-style: highlight the current word by timestamp.
                                let wi = lyrics::active_word_index(line, lyric_pos);
                                let resp = ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    for (j, w) in line.words.iter().enumerate() {
                                        let on = wi == Some(j);
                                        let size = if on {
                                            (active_size + 2.0).min(40.0)
                                        } else {
                                            active_size
                                        };
                                        let mut rt = egui::RichText::new(&w.text).size(size);
                                        if on {
                                            rt = rt.color(theme::ACCENT()).strong();
                                        } else {
                                            rt = rt.color(theme::TEXT());
                                        }
                                        ui.label(rt);
                                    }
                                });
                                resp.response.scroll_to_me(Some(egui::Align::Center));
                            } else {
                                let color = if is_active {
                                    theme::ACCENT()
                                } else {
                                    theme::TEXT()
                                };
                                let text = if line.text.is_empty() {
                                    " "
                                } else {
                                    line.text.as_str()
                                };
                                let mut rt = egui::RichText::new(text)
                                    .color(color)
                                    .size(if is_active {
                                        active_size
                                    } else {
                                        inactive_size
                                    });
                                if is_active {
                                    rt = rt.strong();
                                }
                                let resp = ui.label(rt);
                                if is_active {
                                    resp.scroll_to_me(Some(egui::Align::Center));
                                }
                            }
                        });
                    }
                });
        });
    }

    fn staff_context_menu(&mut self, resp: &egui::Response, ctx: &egui::Context) {
        let open_label = self.tr().t("staff_popout");
        let close_label = self.tr().t("staff_popout_close");
        let clear_label = self.tr().t("staff_clear_sel");
        let mut open = false;
        let mut close = false;
        let mut clear = false;
        let mut delete_pitch = false;
        let mut show_sel = false;
        resp.context_menu(|ui| {
            if self.staff_popout {
                if ui.button(&close_label).clicked() {
                    close = true;
                    ui.close_menu();
                }
            } else if ui.button(&open_label).clicked() {
                open = true;
                ui.close_menu();
            }
            if self.viz_sel.is_some() && ui.button(self.tr().t("staff_show_sel")).clicked() {
                show_sel = true;
                ui.close_menu();
            }
            if self.viz_sel.is_some() && ui.button(&clear_label).clicked() {
                clear = true;
                ui.close_menu();
            }
            if self.viz_sel.is_some() && ui.button(self.tr().t("staff_delete_pitch")).clicked() {
                delete_pitch = true;
                ui.close_menu();
            }
        });
        if open {
            self.open_staff_popout(ctx);
        }
        if close {
            self.staff_popout = false;
        }
        if clear {
            self.viz_sel = None;
            self.viz_drag_from = None;
        }
        if delete_pitch {
            self.delete_selected_pitch_curve();
        }
        if show_sel {
            self.fit_view_to_selection();
        }
    }

    fn delete_selected_pitch_curve(&mut self) {
        let Some((a, b)) = self.viz_sel else {
            return;
        };
        let snap = self.engine.snapshot();
        let origin = self.score_origin(snap.path.as_deref());
        let start = (a.min(b) - origin).max(0.0);
        let end = (a.max(b) - origin).max(start);
        if end - start < 0.02 {
            return;
        }
        self.pitch_cuts.push((start, end));
        if let Some(score) = self.score.as_mut() {
            if !score.hz.is_empty() {
                score::erase_pitch_range(score, start, end);
                self.score_selected = None;
                self.persist_score();
            }
        }
        self.score_status = self.tr().t("staff_pitch_deleted");
    }

    fn blank_pitch_cuts(
        &self,
        contour: &mut crate::engine::pitch::PitchContour,
        page_start: f64,
        page_secs: f64,
    ) {
        if self.pitch_cuts.is_empty() || contour.cols == 0 || page_secs <= 0.0 {
            return;
        }
        let cols = contour.cols.min(contour.hz.len());
        for i in 0..cols {
            let t = page_start + (i as f64 + 0.5) / cols as f64 * page_secs;
            if self
                .pitch_cuts
                .iter()
                .any(|&(start, end)| t >= start && t < end)
            {
                contour.hz[i] = 0.0;
                if let Some(conf) = contour.conf.get_mut(i) {
                    *conf = 0.0;
                }
            }
        }
    }

    fn open_staff_popout(&mut self, ctx: &egui::Context) {
        let screen_w = ctx.input(|i| {
            i.viewport()
                .monitor_size
                .map(|size| size.x)
                .unwrap_or_else(|| i.screen_rect().width())
        });
        self.staff_popout_w = (screen_w * 0.75).max(480.0);
        // Keep the staff itself at the height it already has in the player.
        self.staff_popout_h = (self.staff_view_h + 28.0).max(96.0);
        self.staff_popout_place = true;
        self.staff_popout = true;
    }

    fn show_staff_popout(&mut self, ctx: &egui::Context) {
        if !self.staff_popout {
            return;
        }
        let mut builder = egui::ViewportBuilder::default()
            .with_title(self.tr().t("staff_popout_title"))
            .with_resizable(true)
            .with_min_inner_size([360.0, 96.0]);
        if self.staff_popout_place {
            builder = builder.with_inner_size([self.staff_popout_w, self.staff_popout_h]);
            self.staff_popout_place = false;
        }
        let mut close = false;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("staff_popout"),
            builder,
            |ctx, _class| {
                if ctx.input(|i| i.viewport().close_requested()) {
                    close = true;
                }
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::none()
                            .fill(theme::BG())
                            .inner_margin(egui::Margin::same(6.0)),
                    )
                    .show(ctx, |ui| {
                        let snap = self.engine.snapshot();
                        self.paint_staff_surface(ui, &snap);
                    });
            },
        );
        if close {
            self.staff_popout = false;
        }
    }

    fn paint_staff_surface(&mut self, ui: &mut egui::Ui, snap: &crate::engine::player::PlayerSnapshot) {
        let dur = snap.duration_secs.max(0.001);
        let live = snap.live_window_secs > 0.0 && !snap.live_wave.is_empty();
        let left_t = if live {
            format_time(snap.live_window_start)
        } else {
            format_time(snap.position_secs)
        };
        let right_t = if live {
            format_time(snap.live_window_start + snap.live_window_secs)
        } else {
            format_time(snap.duration_secs)
        };
        let mut fit_sel = false;
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(&left_t)
                    .color(theme::TEXT_BRIGHT())
                    .monospace()
                    .small(),
            );
            if self.viz_sel.is_some()
                && ui
                    .small_button(self.tr().t("staff_show_sel"))
                    .on_hover_text(self.tr().t("show_sel_tip"))
                    .clicked()
            {
                fit_sel = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(&right_t)
                        .color(theme::TEXT_BRIGHT())
                        .monospace()
                        .small(),
                );
            });
        });
        if fit_sel {
            self.fit_view_to_selection();
        }
        let progress = if live {
            ((snap.position_secs - snap.live_window_start) / snap.live_window_secs.max(0.001))
                .clamp(0.0, 1.0) as f32
        } else {
            (snap.position_secs / dur).clamp(0.0, 1.0) as f32
        };
        let (inset_l, inset_r) = viz_time_insets(ui);
        let mut plot_inset_l = inset_l;
        let staff_h = ui.available_height().max(48.0);
        let (gram_rect, gram_resp) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), staff_h),
            egui::Sense::click_and_drag(),
        );
        let origin = self.score_origin(snap.path.as_deref());
        let (page_start, page_secs, staff_progress) = if live {
            (
                (snap.live_window_start - origin).max(0.0),
                snap.live_window_secs.max(0.05),
                progress,
            )
        } else {
            let span = (dur - origin).max(0.05);
            let rel = (snap.position_secs - origin).max(0.0);
            (0.0, span, (rel / span).clamp(0.0, 1.0) as f32)
        };
        let saved = self.score.as_ref().filter(|score| score.has_notes());
        let saved_contour = saved.map(|score| {
            score::contour_window(score, page_start, page_secs, score::PAGE_COLS)
        });
        let saved_runs = saved
            .filter(|score| score.vibrato_strength() == self.vibrato_strength())
            .map(|score| score::runs_window(score, page_start, page_secs, score::PAGE_COLS));
        let mut contour = if let Some(contour) = saved_contour.as_ref() {
            contour.clone()
        } else if live && !snap.live_pitch.hz.is_empty() {
            snap.live_pitch.clone()
        } else {
            snap.pitch.clone()
        };
        self.blank_pitch_cuts(&mut contour, page_start, page_secs);
        let jianpu_key = match self.staff_key_override_pc {
            Some(pc) => Some(crate::engine::pitch::KeyEstimate {
                tonic_pc: pc,
                minor: self.staff_key_override_minor,
                confidence: 1.0,
            }),
            None => self.key_estimate,
        };
        let sig_count = jianpu_key
            .map(|k| crate::engine::pitch::key_signature(k.tonic_pc, k.minor).count)
            .unwrap_or(0);
        if self.staff_notes || self.staff_jianpu || sig_count > 0 {
            plot_inset_l = staff_clef_inset(
                ui,
                gram_rect,
                self.f0_min_hz,
                self.f0_max_hz,
                self.staff_min_hz,
                self.staff_max_hz,
                self.staff_ledger_above,
                self.staff_ledger_below,
                sig_count,
                self.staff_notes || self.staff_jianpu,
            )
            .max(inset_l);
        }
        draw_staff_band(
            ui,
            gram_rect,
            &contour,
            staff_progress,
            self.f0_min_hz,
            self.f0_max_hz,
            self.staff_min_hz,
            self.staff_max_hz,
            self.staff_notes,
            self.vibrato_strength(),
            self.staff_jianpu,
            jianpu_key,
            plot_inset_l,
            inset_r,
            saved_runs.as_deref(),
            self.score_selected,
            self.staff_ledger_above,
            self.staff_ledger_below,
            page_start,
            page_secs,
            self.align.as_ref(),
            self.staff_lyrics,
            self.staff_pinyin_tone,
        );
        self.paint_viz_selection(ui, gram_rect, plot_inset_l, inset_r, live, snap, dur);
        self.staff_context_menu(&gram_resp, ui.ctx());
        if let Some(seek) = self.handle_viz_pointer(
            ui,
            &gram_resp,
            gram_rect,
            plot_inset_l,
            inset_r,
            live,
            snap,
            dur,
            false,
        ) {
            let mut picked = false;
            if let Some(score) = self.score.as_ref().filter(|score| score.has_notes()) {
                let t = (seek - origin).max(0.0);
                if let Some(index) = score::note_at(score, t) {
                    self.score_selected = Some(index);
                    picked = true;
                }
            }
            if !picked {
                self.engine.send(EngineCommand::Seek(seek.max(0.0)));
            }
        }
    }

}

impl eframe::App for HiFiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_stem_probe();
        self.poll_separation();
        #[cfg(target_os = "windows")]
        self.handle_tray(ctx);
        self.os_media.ensure_attached();
        self.handle_dropped_files(ctx);
        self.handle_keyboard_shortcuts(ctx);
        self.handle_os_media_cmds();

        // Taskbar button uses shell/.exe icons; re-apply once the HWND exists.
        #[cfg(target_os = "windows")]
        crate::win_icon::apply_exe_icons_to_window();

        // Apply CJK font when background read finishes (keeps first paint instant).
        if let Some(rx) = self.font_load_rx.take() {
            match rx.try_recv() {
                Ok(loaded) => {
                    // Windows: huge YaHei + Defender can freeze set_fonts; macOS
                    // needs ~15–40 MB Songti/STHeiti so the limit is higher there.
                    if loaded.bytes.len() > fonts::apply_size_limit_bytes() {
                        let tr = self.tr();
                        self.font_status = tr.t("font_too_large");
                        eprintln!(
                            "CJK font skipped ({} bytes > limit {}): {}",
                            loaded.bytes.len(),
                            fonts::apply_size_limit_bytes(),
                            loaded.path.display()
                        );
                    } else {
                        let name = fonts::apply_cjk_font(ctx, loaded);
                        let tr = self.tr();
                        self.font_status = tr.tf("font_ok", name);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.font_load_rx = Some(rx);
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    let tr = self.tr();
                    self.font_status = tr.t("font_missing");
                }
            }
        }
        if let Some(rx) = self.exclusive_probe_rx.take() {
            match rx.try_recv() {
                Ok(msg) => self.exclusive_note_raw = msg,
                Err(mpsc::TryRecvError::Empty) => {
                    self.exclusive_probe_rx = Some(rx);
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if let Some(rx) = self.library_prune_rx.take() {
            match rx.try_recv() {
                Ok(pruned) => {
                    let n = pruned.tracks.len();
                    let changed = n != self.library.tracks.len();
                    let covers_changed = !changed
                        && pruned
                            .tracks
                            .iter()
                            .zip(&self.library.tracks)
                            .any(|(a, b)| a.cover != b.cover);
                    if changed {
                        self.status_line = self.tr().tf("library_restored", n);
                    }
                    let keep_path = self
                        .selected
                        .and_then(|i| self.library.tracks.get(i).map(|t| t.path.clone()));
                    self.library = pruned;
                    self.marked.clear();
                    self.mark_anchor = None;
                    if let Some(path) = keep_path {
                        self.selected = self.library.tracks.iter().position(|t| t.path == path);
                        if self.selected.is_some() && self.engine.snapshot().path.is_none() {
                            self.scroll_track_frames = 12;
                        }
                    }
                    self.invalidate_list_view();
                    // Allow cover resolve again after sidecar rescan (Cover.jpg on Z: etc.).
                    self.cover_miss.clear();
                    self.cover_decode_miss.clear();
                    // Only save when the prune actually removed tracks. Saving on
                    // every startup rotated the .bak copies even when nothing
                    // changed, so an empty catalog could overwrite all backups.
                    if changed || covers_changed {
                        self.mark_persist();
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.library_prune_rx = Some(rx);
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        self.poll_cover_jobs(ctx);
        self.poll_duration_probes();
        self.poll_upnp();
        self.poll_output_device_list();
        let snap = self.engine.snapshot();
        self.follow_view_if_needed(&snap);
        self.observe_key_page(&snap);
        self.sync_score();
        self.poll_score_job();
        self.poll_sofa_install();
        self.poll_align_job();
        if snap.endpoint_gen != self.seen_endpoint_gen {
            self.seen_endpoint_gen = snap.endpoint_gen;
            if !snap.endpoint_names.is_empty() {
                self.output_dev_names = Some(snap.endpoint_names.clone());
            }
        }
        if snap.adopt_gen != self.seen_adopt_gen {
            self.seen_adopt_gen = snap.adopt_gen;
            let name = snap.adopt_name.trim();
            if !name.is_empty() && !self.output_device.eq_ignore_ascii_case(name) {
                self.output_device = name.to_string();
                self.status_line = self.tr().tf("output_switched", name);
                self.mark_persist();
            }
        }

        // Armed only when a load was asked to resume mid-track. Startup does not arm this.
        if let Some((path, pos)) = self.resume_pending.clone() {
            if snap.path.as_ref() == Some(&path) && snap.duration_secs > 0.25 {
                let max_pos = (snap.duration_secs - 0.35).max(0.0);
                let seek_to = pos.clamp(0.0, max_pos);
                if seek_to > 0.2 {
                    self.engine.send(EngineCommand::Seek(seek_to));
                }
                self.engine.send(EngineCommand::Pause);
                self.last_position_secs = seek_to;
                self.resume_pending = None;
            } else if snap.error.is_some()
                || (snap.path.is_some() && snap.path.as_ref() != Some(&path))
            {
                self.resume_pending = None;
            }
        }

        if let Some((path, pos)) = self.cue_seek.clone() {
            if snap.path.as_ref().is_some_and(|p| m3u::same_path(p, &path))
                && snap.duration_secs > 0.25
            {
                let max_pos = (snap.duration_secs - 0.05).max(0.0);
                self.engine.send(EngineCommand::Seek(pos.min(max_pos)));
                self.cue_seek = None;
            } else if snap.error.is_some() {
                self.cue_seek = None;
            }
        } else if self.cue_seek.is_none()
            && matches!(self.lib_filter, LibFilter::Cue { .. })
            && self.cue_index.is_some()
        {
            if let Some(path) = snap.path.clone() {
                if let Some(i) = self
                    .cue
                    .as_ref()
                    .and_then(|sheet| cue::track_at(&sheet.tracks, &path, snap.position_secs))
                {
                    let changed = self.cue_index != Some(i);
                    self.cue_index = Some(i);
                    if changed {
                        if let Some(sheet) = self.cue.clone() {
                            self.begin_lyrics_for_cue(&sheet, i);
                        }
                        self.refresh_stems();
                    }
                }
            }
        }

        // Remember last track / position for the next launch (disk write throttled).
        // While a stem is playing, remember the original track instead so the next
        // launch resumes the real library entry, not a cache file.
        if let Some(path) = snap.path.as_ref() {
            let persist_path = if self.is_stem_path(path) {
                self.sep_base.clone()
            } else {
                Some(path.clone())
            };
            let base_position = self.base_position_for(path, snap.position_secs);
            if let Some(path) = persist_path {
                let path_changed = self.last_track_path.as_ref() != Some(&path);
                self.last_track_path = Some(path);
                self.last_position_secs = base_position;
                if path_changed
                    || (self.last_position_secs - self.last_pos_persist_secs).abs() >= 5.0
                {
                    self.last_pos_persist_secs = self.last_position_secs;
                    self.save_session_now();
                }
            }
        }

        let path_changed = snap.path != self.last_snap_path;
        // `send(LoadAndPlay)` stamps last_cmd as "queue LoadAndPlay …" immediately.
        // The engine later replaces that with "LoadAndPlay …". Only the latter means
        // the load finished; a same-path load never trips `path_changed`.
        let load_acked = self.skip_queue_pop
            && snap.last_cmd != self.skip_anchor_cmd
            && snap.last_cmd.starts_with("LoadAndPlay");
        let mut skip_consumed = false;
        if path_changed {
            self.last_snap_path = snap.path.clone();
            self.view_start = None;
            self.view_secs = 4.0;
            self.view_follow = true;
            self.send_view();
            self.viz_sel = None;
            self.viz_drag_from = None;
            self.refresh_stems();
            if let Some(path) = snap.path.as_ref() {
                if self.skip_queue_pop {
                    self.skip_queue_pop = false;
                    skip_consumed = true;
                } else if self.mode != PlaybackMode::RepeatOne && self.play_queue.front_matches(path)
                {
                    self.play_queue.pop_front();
                }
                if let Some((idx, track)) = self
                    .library
                    .tracks
                    .iter()
                    .enumerate()
                    .find(|(_, t)| &t.path == path)
                    .map(|(i, t)| (i, t.clone()))
                {
                    self.selected = Some(idx);
                    self.apply_replaygain_for_track(&track);
                    self.begin_lyrics_for(&track);
                    self.prime_following_track();
                }
            }
        } else if load_acked {
            self.skip_queue_pop = false;
            skip_consumed = true;
        }

        // Publish Now Playing / SMTC metadata for OS media keys.
        {
            // A stem plays from the cache; show the original track's metadata.
            let lookup = if let Some(path) = snap.path.as_ref() {
                if self.is_stem_path(path) {
                    self.sep_base.clone()
                } else {
                    Some(path.clone())
                }
            } else {
                None
            };
            let (mut title, mut artist, mut album, cover) = if let Some(path) = snap.path.as_ref() {
                self.library
                    .tracks
                    .iter()
                    .find(|t| Some(&t.path) == lookup.as_ref())
                    .map(|t| {
                        (
                            t.title.clone(),
                            t.artist.clone(),
                            t.album.clone(),
                            t.cover.clone(),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            path.file_stem()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                            String::new(),
                            String::new(),
                            None,
                        )
                    })
            } else {
                (String::new(), String::new(), String::new(), None)
            };
            if let Some(track) = self.current_cue_track(snap.path.as_deref()) {
                title = track.title.clone();
                if !track.performer.is_empty() {
                    artist = track.performer.clone();
                }
                if let Some(sheet) = self.cue.as_ref() {
                    if !sheet.album.is_empty() {
                        album = sheet.album.clone();
                    }
                }
            }
            if self.stem_view != StemKind::Original {
                let tag = self.tr().t(self.stem_view.key());
                title = format!("{title} · {tag}");
            }
            self.os_media.sync(
                &title,
                &artist,
                &album,
                snap.duration_secs,
                snap.position_secs,
                snap.playing,
                cover.as_deref(),
            );
        }
        // RepeatOne gapless keeps the same path — re-prime on falling edge of gapless_armed.
        // A queued copy of the same file also swaps without a path change.
        if self.prev_gapless_armed && !snap.gapless_armed && snap.playing {
            // Same-path gapless (queue head is the file already playing) has no
            // path change. A manual play_next of that same file also drops
            // gapless_armed; `skip_consumed` keeps that from popping twice.
            if !path_changed && !skip_consumed && self.mode != PlaybackMode::RepeatOne {
                if self.skip_queue_pop {
                    self.skip_queue_pop = false;
                } else if let Some(path) = snap.path.as_ref() {
                    if self.play_queue.front_matches(path) {
                        self.play_queue.pop_front();
                    }
                }
            }
            self.prime_following_track();
        }
        self.prev_gapless_armed = snap.gapless_armed;
        self.last_engine_cmd = snap.last_cmd.clone();
        // Persist duration learned from playback.
        if let Some(idx) = self.selected {
            if snap.duration_secs > 0.5 {
                if let Some(t) = self.library.tracks.get_mut(idx) {
                    let mut changed = false;
                    if (t.duration_secs - snap.duration_secs).abs() > 0.5 {
                        t.duration_secs = snap.duration_secs;
                        changed = true;
                    }
                    // Do not freeze the idle 48 kHz mix rate onto a DSD track.
                    // The lyrics panel reads the live output rate while it is playing.
                    let dsd_file = t.bit_depth == 1
                        || t.path.to_string_lossy().contains("|SACD|")
                        || t.path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                            e.eq_ignore_ascii_case("dsf") || e.eq_ignore_ascii_case("dff")
                        });
                    if !dsd_file && t.sample_rate_hz == 0 && snap.sample_rate > 0 {
                        t.sample_rate_hz = snap.sample_rate;
                        changed = true;
                    }
                    if t.channels == 0 {
                        t.channels = 2;
                        changed = true;
                    }
                    if changed {
                        self.mark_persist();
                    }
                }
            }
        }
        let tr = self.tr();

        if let (Some(a), Some(b)) = (self.ab_a, self.ab_b) {
            if snap.playing && snap.position_secs >= b {
                self.engine.send(EngineCommand::Seek(a));
            }
        }

        self.poll_page_play(ctx, &snap);
        self.poll_sleep(ctx, snap.finished);

        if snap.finished && self.advance_armed && self.page_play.is_none() && !self.page_play_pending {
            // Engine has a primed next buffer — let it swap; do not LoadAndPlay over it.
            if snap.gapless_armed {
                // wait for seamless path change
            } else {
                self.advance_armed = false;
                match self.mode {
                    PlaybackMode::RepeatOne => {
                        if let Some(i) = self.selected {
                            self.play_index(i);
                        }
                    }
                    _ => self.play_next(1),
                }
            }
        } else if snap.playing {
            self.advance_armed = true;
        }

        self.refresh_playlist_rows();
        let indices = self.visible_indices();
        self.kick_duration_probes(&indices);
        let cover_path = self.ensure_cover_path();
        let cover_tex = cover_path
            .as_ref()
            .and_then(|p| self.cover_texture(ctx, p));

        // —— Top chrome ——
        // macOS: native title bar is traffic lights only (no app glyph), so brand the
        // content chrome with the E mark. Windows/Linux: taskbar/title already carry it.
        let mac_brand = cfg!(target_os = "macos");
        let top_h = if mac_brand { 44.0 } else { 36.0 };
        let app_logo = if mac_brand {
            self.app_logo_texture(ctx)
        } else {
            None
        };
        egui::TopBottomPanel::top("top")
            .exact_height(top_h)
            .frame(
                egui::Frame::none()
                    .fill(theme::BG_PANEL())
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER()))
                    .inner_margin(egui::Margin::symmetric(10.0, if mac_brand { 8.0 } else { 6.0 })),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width() * 0.45, ui.available_height()),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            if let Some(tex) = app_logo.as_ref() {
                                let side = 28.0_f32;
                                let logo_resp = ui.add(
                                    egui::Image::new(tex)
                                        .fit_to_exact_size(egui::vec2(side, side))
                                        .rounding(egui::Rounding::same(6.0)),
                                );
                                logo_resp.on_hover_text(crate::brand::APP_TITLE);
                                ui.add_space(8.0);
                                ui.vertical(|ui| {
                                    ui.add_space(1.0);
                                    ui.label(
                                        egui::RichText::new(crate::brand::APP_TITLE)
                                            .color(theme::TEXT_BRIGHT())
                                            .size(14.0)
                                            .strong(),
                                    );
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "v{}",
                                            env!("CARGO_PKG_VERSION")
                                        ))
                                        .color(theme::TEXT_DIM())
                                        .size(10.0),
                                    );
                                });
                            } else {
                                ui.label(
                                    egui::RichText::new(crate::brand::APP_TITLE)
                                        .color(theme::TEXT_BRIGHT())
                                        .strong(),
                                );
                                ui.label(
                                    egui::RichText::new(format!(
                                        "v{}",
                                        env!("CARGO_PKG_VERSION")
                                    ))
                                    .color(theme::TEXT_DIM())
                                    .small(),
                                );
                            }
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(tr.t("import_folder")).clicked() {
                            self.import_folder();
                        }
                        if ui.button(tr.t("import_files")).clicked() {
                            self.import_files();
                        }
                        if ui.button(tr.t("save_m3u")).clicked() {
                            self.save_m3u_dialog();
                        }
                        if ui.button(tr.t("open_m3u")).clicked() {
                            self.open_m3u_dialog();
                        }
                        if ui.button(tr.t("open_cue")).clicked() {
                            self.open_cue_dialog();
                        }
                        ui.add(
                            egui::TextEdit::singleline(&mut self.query)
                                .id(egui::Id::new("hifi_search"))
                                .desired_width(180.0)
                                .hint_text(tr.t("search")),
                        );
                    });
                });
            });

        // Full-width engine status — never share a row with RTL import/search (was clipped).
        egui::TopBottomPanel::top("engine_status")
            .exact_height(26.0)
            .frame(
                egui::Frame::none()
                    .fill(if snap.error.is_some() {
                        egui::Color32::from_rgb(48, 18, 18)
                    } else {
                        theme::BG()
                    })
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER()))
                    .inner_margin(egui::Margin::symmetric(10.0, 4.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let device = if snap.device_name.is_empty() {
                        "—"
                    } else {
                        snap.device_name.as_str()
                    };
                    ui.label(
                        egui::RichText::new(format!("♪ {device}"))
                            .color(theme::TEXT_DIM())
                            .small(),
                    );
                    ui.separator();
                    ui.label(
                        egui::RichText::new(format!("t{}", snap.engine_tick))
                            .color(theme::TEXT_DIM())
                            .small(),
                    );
                    ui.separator();
                    if let Some(err) = snap.error.as_ref() {
                        let msg = self.localize(&format!("错误: {err}"));
                        ui.label(
                            egui::RichText::new(msg)
                                .color(egui::Color32::from_rgb(255, 120, 100))
                                .strong(),
                        );
                    } else {
                        // Always show engine status (queued/opening/decoding/playing).
                        // Local status_line is only a fallback when engine is still idle.
                        let idle = snap.status.contains("engine ready")
                            || snap.status.contains("click a track")
                            || snap.status == "starting…"
                            || snap.status == "ready";
                        let text = if !idle && !snap.status.is_empty() {
                            snap.status.as_str()
                        } else if !self.status_line.is_empty() {
                            self.status_line.as_str()
                        } else if !snap.status.is_empty() {
                            snap.status.as_str()
                        } else {
                            "—"
                        };
                        let text = self.localize(text);
                        ui.label(
                            egui::RichText::new(text)
                                .color(theme::TEXT_BRIGHT())
                                .strong(),
                        );
                    }
                    if !snap.last_cmd.is_empty() {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(&snap.last_cmd)
                                .color(theme::TEXT_DIM())
                                .small(),
                        );
                    }
                });
            });

        // —— Bottom bar: title | large centered transport | volume ——
        egui::TopBottomPanel::bottom("bottom")
            .exact_height(104.0)
            .frame(
                egui::Frame::none()
                    .fill(theme::BG_PANEL())
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER()))
                    .inner_margin(egui::Margin::symmetric(12.0, 6.0)),
            )
            .show(ctx, |ui| {
                let mut title = self
                    .selected
                    .and_then(|i| self.library.tracks.get(i))
                    .map(|t| t.title.clone())
                    .unwrap_or_else(|| "—".into());
                let mut artist = self
                    .selected
                    .and_then(|i| self.library.tracks.get(i))
                    .map(|t| t.display_artist(&tr.t("unknown_artist")))
                    .unwrap_or_default();
                if let Some(track) = self.current_cue_track(snap.path.as_deref()) {
                    title = track.title.clone();
                    if !track.performer.is_empty() {
                        artist = track.performer.clone();
                    }
                }
                if self.stem_view != StemKind::Original {
                    let tag = tr.t(self.stem_view.key());
                    title = format!("{title} · {tag}");
                }

                // Row 1: three equal columns — title | large transport | volume
                let (row1, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 56.0),
                    egui::Sense::hover(),
                );
                let col_w = row1.width() / 3.0;
                let left_r = egui::Rect::from_min_size(
                    row1.left_top(),
                    egui::vec2(col_w, row1.height()),
                );
                let mid_r = egui::Rect::from_min_size(
                    egui::pos2(row1.left() + col_w, row1.top()),
                    egui::vec2(col_w, row1.height()),
                );
                let right_r = egui::Rect::from_min_size(
                    egui::pos2(row1.left() + col_w * 2.0, row1.top()),
                    egui::vec2(col_w, row1.height()),
                );

                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(left_r)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.vertical(|ui| {
                            ui.set_max_width(col_w - 8.0);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&title)
                                        .size(14.0)
                                        .color(theme::TEXT_BRIGHT())
                                        .strong(),
                                )
                                .truncate(),
                            );
                            if !artist.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&artist)
                                            .color(theme::TEXT_DIM())
                                            .small(),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                    },
                );

                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(mid_r)
                        .layout(egui::Layout::top_down(egui::Align::Center)),
                    |ui| {
                        // Equal-size transport: prev / play / stop / next / slow / fast / lyrics + A−/A+.
                        let btn = 36.0_f32;
                        let size_btn_w = 28.0_f32;
                        let gap_x = 6.0_f32;
                        let rate = if snap.playback_rate > 0.01 {
                            snap.playback_rate
                        } else {
                            1.0
                        };
                        let rate_tip = tr.tf("rate_tip", format!("{rate:.2}"));
                        let transport_pad = if self.transport_row_w > 0.0 {
                            ((ui.available_width() - self.transport_row_w) * 0.5).max(0.0)
                        } else {
                            0.0
                        };
                        let transport_row = ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap_x;
                            // Horizontal rows start at the left edge of their
                            // container; the cached content width supplies an
                            // exact half-leftover pad so it stays centred at any
                            // window/fullscreen size.
                            ui.add_space(transport_pad);

                            let icon_btn = |label: &str| {
                                egui::Button::new(egui::RichText::new(label).size(16.0))
                            };
                            let text_btn = |label: &str, selected: bool| {
                                let pal = theme::palette();
                                let (fill, stroke, color) = if selected {
                                    (
                                        pal.accent,
                                        egui::Stroke::new(1.5_f32, pal.text_bright),
                                        egui::Color32::WHITE,
                                    )
                                } else {
                                    (
                                        pal.bg_raised,
                                        egui::Stroke::new(1.0_f32, pal.border),
                                        pal.text_bright,
                                    )
                                };
                                egui::Button::new(
                                    egui::RichText::new(label).size(13.0).color(color),
                                )
                                .fill(fill)
                                .stroke(stroke)
                            };

                            if ui.add_sized([btn, btn], icon_btn("⏮")).clicked() {
                                self.play_next(-1);
                            }
                            let back = ui
                                .add_sized([btn, btn], icon_btn("⏪"))
                                .on_hover_text(tr.t("seek_back"));
                            if back.clicked() {
                                self.seek_by(-10.0);
                            } else if back.secondary_clicked() {
                                self.seek_page(-1);
                            }
                            let play_label = if snap.playing { "⏸" } else { "▶" };
                            if ui
                                .add_sized([btn, btn], icon_btn(play_label))
                                .clicked()
                            {
                                self.clear_page_play();
                                if snap.playing {
                                    self.engine.send(EngineCommand::Pause);
                                } else if self.cue_play_or_resume() {
                                    // CUE playlist handling already resumed or started playback.
                                } else if snap.finished {
                                    if let Some(i) = self.selected {
                                        self.play_index(i);
                                    } else if let Some(&i) = indices.first() {
                                        self.play_index(i);
                                    } else {
                                        self.engine.send(EngineCommand::Resume);
                                    }
                                } else if snap.path.is_some() {
                                    self.engine.send(EngineCommand::Resume);
                                } else if let Some(i) = self.selected {
                                    self.play_index(i);
                                } else if let Some(&i) = indices.first() {
                                    self.play_index(i);
                                }
                            }
                            let page_on = self.page_play.is_some() && snap.playing;
                            let page_label = if self.viz_sel.is_some() {
                                tr.t("play_sel")
                            } else {
                                tr.t("play_page")
                            };
                            if ui
                                .add_sized([btn, btn], text_btn(&page_label, page_on))
                                .on_hover_text(tr.t("play_page_tip"))
                                .clicked()
                            {
                                self.play_visible_page();
                            }
                            let show_sel_label = tr.t("show_sel");
                            let fit_sel = ui
                                .add_enabled_ui(self.viz_sel.is_some(), |ui| {
                                    ui.add_sized(
                                        [btn, btn],
                                        text_btn(&show_sel_label, false),
                                    )
                                    .on_hover_text(tr.t("show_sel_tip"))
                                    .clicked()
                                })
                                .inner;
                            if fit_sel {
                                self.fit_view_to_selection();
                            }
                            if ui
                                .add_sized([btn, btn], icon_btn("⏹"))
                                .on_hover_text(tr.t("stop"))
                                .clicked()
                            {
                                self.clear_page_play();
                                self.advance_armed = false;
                                self.engine.send(EngineCommand::Stop);
                            }
                            let fwd = ui
                                .add_sized([btn, btn], icon_btn("⏩"))
                                .on_hover_text(tr.t("seek_fwd"));
                            if fwd.clicked() {
                                self.seek_by(10.0);
                            } else if fwd.secondary_clicked() {
                                self.seek_page(1);
                            }
                            if ui
                                .add_sized([btn, btn], icon_btn("⏭"))
                                .clicked()
                            {
                                self.play_next(1);
                            }
                            let slow_r = ui
                                .add_sized([btn, btn], text_btn(&tr.t("slow"), rate < 0.99))
                                .on_hover_text(format!("{} · {}", rate_tip, tr.t("rate_reset")));
                            if slow_r.clicked() {
                                let next = ((rate * 4.0).round() / 4.0 - 0.25).clamp(0.5, 2.0);
                                self.engine.send(EngineCommand::SetRate(next));
                            }
                            if slow_r.secondary_clicked() {
                                self.engine.send(EngineCommand::SetRate(1.0));
                            }
                            let fast_r = ui
                                .add_sized([btn, btn], text_btn(&tr.t("fast"), rate > 1.01))
                                .on_hover_text(format!("{} · {}", rate_tip, tr.t("rate_reset")));
                            if fast_r.clicked() {
                                let next = ((rate * 4.0).round() / 4.0 + 0.25).clamp(0.5, 2.0);
                                self.engine.send(EngineCommand::SetRate(next));
                            }
                            if fast_r.secondary_clicked() {
                                self.engine.send(EngineCommand::SetRate(1.0));
                            }
                            let shift = snap.pitch_semitones;
                            let shift_label = if shift == 0 {
                                tr.t("transpose")
                            } else if shift > 0 {
                                format!("+{shift}")
                            } else {
                                shift.to_string()
                            };
                            let shift_btn = ui
                                .add_sized(
                                    [btn, btn],
                                    text_btn(&shift_label, shift != 0),
                                )
                                .on_hover_text(tr.t("transpose_tip"));
                            if shift_btn.clicked() {
                                self.engine
                                    .send(EngineCommand::SetPitchShift((shift + 1).clamp(-12, 12)));
                            } else if shift_btn.secondary_clicked() {
                                self.engine
                                    .send(EngineCommand::SetPitchShift((shift - 1).clamp(-12, 12)));
                            }
                            if ui
                                .add_sized(
                                    [btn, btn],
                                    text_btn(&tr.t("lyrics"), self.show_lyrics),
                                )
                                .clicked()
                            {
                                self.show_lyrics = !self.show_lyrics;
                                self.mark_persist();
                            }
                            let font_tip =
                                tr.tf("lyrics_font_tip", format!("{:.0}", self.lyrics_font_size));
                            if ui
                                .add_sized(
                                    [size_btn_w, btn],
                                    text_btn("A−", false),
                                )
                                .on_hover_text(format!(
                                    "{} · {}",
                                    font_tip,
                                    tr.t("lyrics_font_smaller")
                                ))
                                .clicked()
                            {
                                let next = (self.lyrics_font_size - 1.0).clamp(12.0, 36.0);
                                if (next - self.lyrics_font_size).abs() > 0.01 {
                                    self.lyrics_font_size = next;
                                    self.mark_persist();
                                }
                            }
                            if ui
                                .add_sized(
                                    [size_btn_w, btn],
                                    text_btn("A+", false),
                                )
                                .on_hover_text(format!(
                                    "{} · {}",
                                    font_tip,
                                    tr.t("lyrics_font_larger")
                                ))
                                .clicked()
                            {
                                let next = (self.lyrics_font_size + 1.0).clamp(12.0, 36.0);
                                if (next - self.lyrics_font_size).abs() > 0.01 {
                                    self.lyrics_font_size = next;
                                    self.mark_persist();
                                }
                            }
                        });
                        let transport_w =
                            (transport_row.response.rect.width() - transport_pad).max(0.0);
                        if transport_w > 0.0 {
                            self.transport_row_w = transport_w;
                        }
                        // Play modes — measure then pad so the whole chip row is centered.
                        let modes = [
                            (PlaybackMode::Sequential, tr.t("repeat_seq")),
                            (PlaybackMode::RepeatAll, tr.t("repeat_all")),
                            (PlaybackMode::RepeatOne, tr.t("repeat_one")),
                            (PlaybackMode::Shuffle, tr.t("shuffle")),
                        ];
                        let mode_gap = 8.0_f32;
                        let modes_pad = if self.modes_row_w > 0.0 {
                            ((ui.available_width() - self.modes_row_w) * 0.5).max(0.0)
                        } else {
                            0.0
                        };
                        let modes_row = ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = mode_gap;
                            ui.add_space(modes_pad);
                            for (m, label) in &modes {
                                let selected = self.mode == *m;
                                if ui
                                    .selectable_label(
                                        selected,
                                        egui::RichText::new(label).size(14.0),
                                    )
                                    .clicked()
                                {
                                    self.set_play_mode(*m);
                                }
                            }
                            if ui
                                .button(egui::RichText::new("A-B").size(14.0))
                                .clicked()
                            {
                                if self.ab_a.is_none() {
                                    self.ab_a = Some(snap.position_secs);
                                    self.ab_b = None;
                                    self.status_line = self.tr().t("ab_a");
                                } else if self.ab_b.is_none() {
                                    self.ab_b = Some(snap.position_secs);
                                    self.status_line = self.tr().t("ab_on");
                                } else {
                                    self.ab_a = None;
                                    self.ab_b = None;
                                    self.status_line = self.tr().t("ab_off");
                                }
                            }
                        });
                        let measured_modes_w =
                            (modes_row.response.rect.width() - modes_pad).max(0.0);
                        if measured_modes_w > 0.0 {
                            self.modes_row_w = measured_modes_w;
                        }
                    },
                );

                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(right_r)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    |ui| {
                        let mut vol = self.dsp.volume;
                        ui.add_sized(
                            [100.0, 18.0],
                            egui::Slider::new(&mut vol, 0.0..=1.0).show_value(false),
                        );
                        if (vol - self.dsp.volume).abs() > f32::EPSILON {
                            self.dsp.volume = vol;
                            self.apply_dsp();
                        }
                        ui.label(
                            egui::RichText::new(tr.t("volume"))
                                .color(theme::TEXT_DIM())
                                .small(),
                        );
                    },
                );

                // Row 2: seek bar (expands) + truncated device info on the right
                ui.horizontal(|ui| {
                    let (cue_origin, cue_len) =
                        self.cue_slider(snap.position_secs, snap.duration_secs);
                    let shown = (snap.position_secs - cue_origin).clamp(0.0, cue_len.max(0.0));
                    let mut pos = shown as f32;
                    let dur = cue_len.max(0.001) as f32;
                    ui.label(
                        egui::RichText::new(format_time(shown))
                            .color(theme::TEXT_DIM())
                            .monospace()
                            .small(),
                    );
                    // Total duration sits next to the elapsed time, not at the far
                    // right: that keeps the device text readable.
                    ui.label(
                        egui::RichText::new(format!("/ {}", format_time(cue_len)))
                            .color(theme::TEXT_DIM())
                            .monospace()
                            .small(),
                    );
                    let device = format!("{} · {:.0} Hz", snap.device_name, snap.sample_rate);
                    // A DSD track that is not going out as 1-bit is being
                    // converted to PCM (Bluetooth, or DoP unavailable). Say so
                    // instead of leaving it to the status bar.
                    let dsd_source = snap.path.as_deref().is_some_and(|p| {
                        crate::engine::dsd::is_dsd_file(p)
                            || crate::engine::dsd::parse_sacd_path(p).is_some()
                    });
                    let dsd_to_pcm =
                        dsd_source && !snap.dsd_direct && snap.sample_rate > 0;
                    let device = if dsd_to_pcm {
                        format!("{device} · DSD→PCM")
                    } else {
                        device
                    };
                    // Reserve a wide right-hand area for the output status:
                    // device names plus rate/format used to clip at 260 px.
                    let seek_w = (ui.available_width() - 520.0).max(120.0);
                    ui.scope(|ui| {
                        ui.set_width(seek_w);
                        let resp = ui.add(
                            egui::Slider::new(&mut pos, 0.0..=dur)
                                .show_value(false)
                                .trailing_fill(true),
                        );
                        // A native (ASIO) seek is not a cursor move: it restarts
                        // the reader and splices the stream. Dragging emits one
                        // Seek per frame, so a DSF (whole-track re-read) queues
                        // dozens of jumps and ends up bouncing between stale
                        // positions. Jump once, on release.
                        let native_seek = self.dsd_mode
                            == crate::engine::dsd_out::DsdOutputMode::AsioNative;
                        let fire = if native_seek {
                            resp.drag_stopped() || resp.clicked()
                        } else {
                            resp.changed()
                        };
                        if fire {
                            self.engine.send(EngineCommand::Seek(cue_origin + pos as f64));
                        }
                    });
                    ui.add_space(8.0);
                    let device_w = ui.available_width().max(80.0);
                    let full_device = device;
                    ui.allocate_ui_with_layout(
                        egui::vec2(device_w, 18.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            ui.set_max_width(device_w);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(full_device)
                                        .color(theme::TEXT_DIM())
                                        .small(),
                                )
                                .truncate(),
                            );
                        },
                    );
                });
            });

        // —— Equal thirds: library | cover | playlist ——
        let third = ctx.available_rect().width() / 3.0;
        egui::SidePanel::left("lib")
            .exact_width(third)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(theme::BG_PANEL())
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER()))
                    .inner_margin(egui::Margin::same(8.0)),
            )
            .show(ctx, |ui| {
                self.library_hover = false;
                ui.set_max_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(tr.t("folders"))
                            .color(theme::TEXT_BRIGHT())
                            .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!("{}", self.library.tracks.len()))
                                .color(theme::TEXT_DIM())
                                .small(),
                        );
                    });
                });
                ui.add_space(2.0);
                let fav_n = self.library.tracks.iter().filter(|t| t.rating >= 1).count();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ui
                        .selectable_label(
                            self.lib_filter == LibFilter::All,
                            egui::RichText::new(tr.t("all_tracks"))
                                .color(theme::TEXT_BRIGHT())
                                .small(),
                        )
                        .clicked()
                    {
                        self.clear_cue();
                        self.lib_filter = LibFilter::All;
                    }
                    if ui
                        .selectable_label(
                            self.lib_filter == LibFilter::Favorites,
                            egui::RichText::new(format!("{} ({})", tr.t("favorites"), fav_n))
                                .color(theme::TEXT_BRIGHT())
                                .small(),
                        )
                        .clicked()
                    {
                        self.clear_cue();
                        self.lib_filter = LibFilter::Favorites;
                    }
                    let playlist_name = match &self.lib_filter {
                        LibFilter::Playlist { name, .. } | LibFilter::Cue { name } => {
                            Some(name.clone())
                        }
                        _ => None,
                    };
                    if let Some(name) = playlist_name {
                        let _ = ui.selectable_label(
                            true,
                            egui::RichText::new(name).color(theme::TEXT_BRIGHT()).small(),
                        );
                    }
                });
                ui.separator();
                if self.lib_filter == LibFilter::Favorites {
                    // Favorites browse in the library column; playlist only mirrors
                    // this filter while 最爱 is selected.
                    self.show_favorites_in_library(ui);
                } else {
                    let open_label = tr.t("open_containing_folder");
                    egui::ScrollArea::both()
                        .auto_shrink([false, false])
                        .hscroll(true)
                        .vscroll(true)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            self.paint_folder_browser(ui, &open_label);
                        });
                    if !matches!(self.lib_filter, LibFilter::Cue { .. }) {
                        self.clear_cue();
                    }
                }
            });

        // —— Right playlist / DSP ——
        egui::SidePanel::right("right")
            .exact_width(third)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(theme::BG_PANEL())
                    .stroke(egui::Stroke::new(1.0_f32, theme::BORDER()))
                    .inner_margin(egui::Margin::same(8.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(
                            self.right_tab == RightTab::Playlist,
                            egui::RichText::new(tr.t("playlist")).color(theme::TEXT_BRIGHT()),
                        )
                        .clicked()
                    {
                        self.right_tab = RightTab::Playlist;
                    }
                    let queue_n = self.play_queue.len();
                    let queue_label = if queue_n == 0 {
                        tr.t("queue_tab")
                    } else {
                        format!("{} ({queue_n})", tr.t("queue_tab"))
                    };
                    if ui
                        .selectable_label(
                            self.right_tab == RightTab::Queue,
                            egui::RichText::new(queue_label).color(theme::TEXT_BRIGHT()),
                        )
                        .clicked()
                    {
                        self.right_tab = RightTab::Queue;
                    }
                    if ui
                        .selectable_label(
                            self.right_tab == RightTab::Settings,
                            egui::RichText::new(tr.t("settings")).color(theme::TEXT_BRIGHT()),
                        )
                        .clicked()
                    {
                        self.right_tab = RightTab::Settings;
                    }
                    if ui
                        .selectable_label(
                            self.right_tab == RightTab::Separate,
                            egui::RichText::new(tr.t("sep_tab")).color(theme::TEXT_BRIGHT()),
                        )
                        .clicked()
                    {
                        self.right_tab = RightTab::Separate;
                    }
                    self.sleep_menu(ui);
                    let help_label = if self.lang == Lang::En { "Help" } else { "帮助" };
                    if ui.button(help_label).clicked() {
                        self.right_tab = RightTab::Help;
                    }
                    // Language toggle sits just right of Help (was buried in Settings).
                    ui.add_space(10.0);
                    let lang_label = if self.lang == Lang::Zh { "EN" } else { "中" };
                    if ui
                        .button(lang_label)
                        .on_hover_text(tr.t("lang"))
                        .clicked()
                    {
                        self.set_lang(if self.lang == Lang::Zh {
                            Lang::En
                        } else {
                            Lang::Zh
                        });
                    }
                });
                ui.separator();
                match self.right_tab {
                    RightTab::Playlist => {
                        if matches!(self.lib_filter, LibFilter::Cue { .. }) {
                            self.paint_cue_playlist(ui);
                        } else {
                        let list_caption = match &self.lib_filter {
                            LibFilter::Playlist { name, .. } => {
                                tr.tf2("m3u_header", name, indices.len())
                            }
                            _ => tr.tf("tracks_in_folder", indices.len()),
                        };
                        ui.label(
                            egui::RichText::new(list_caption)
                                .color(theme::TEXT())
                                .small(),
                        );
                        // Columns: # | title | artist | rating | duration (rightmost).
                        let num_w = 32.0_f32;
                        let star_w = 92.0_f32;
                        let dur_w = 48.0_f32;
                        let gap = 6.0_f32;
                        let header_h = 18.0_f32;
                        let row_h = 26.0_f32;
                        let unknown_artist = tr.t("unknown_artist");
                        let title_hdr = tr.t("title");
                        let artist_hdr = tr.t("artist");
                        let rating_hdr = tr.t("rating");
                        let duration_hdr = tr.t("duration");
                        // Split flexible width between title / artist; never let fixed
                        // columns force title_w into overlapping the artist cell.
                        let col_widths = |total: f32| -> (f32, f32) {
                            let fixed = num_w + star_w + dur_w + gap * 4.0;
                            let rest = (total - fixed).max(0.0);
                            let artist_w = (rest * 0.28).clamp(0.0, 110.0).min(rest * 0.45);
                            let title_w = (rest - artist_w).max(0.0);
                            (title_w, artist_w)
                        };

                        let paint_header = |ui: &mut egui::Ui| {
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), header_h),
                                egui::Sense::hover(),
                            );
                            let (title_w, artist_w) = col_widths(rect.width());
                            let cells = [
                                (num_w, "#"),
                                (title_w, title_hdr.as_str()),
                                (artist_w, artist_hdr.as_str()),
                                (star_w, rating_hdr.as_str()),
                                (dur_w, duration_hdr.as_str()),
                            ];
                            let mut x = rect.left();
                            for (i, (w, label)) in cells.iter().enumerate() {
                                let cell = egui::Rect::from_min_size(
                                    egui::pos2(x, rect.top()),
                                    egui::vec2(*w, rect.height()),
                                );
                                let align = if i == cells.len() - 1 {
                                    egui::Align2::RIGHT_CENTER
                                } else {
                                    egui::Align2::LEFT_CENTER
                                };
                                let pos = if i == cells.len() - 1 {
                                    egui::pos2(cell.right() - 2.0, cell.center().y)
                                } else {
                                    egui::pos2(cell.left() + 2.0, cell.center().y)
                                };
                                ui.painter().with_clip_rect(cell).text(
                                    pos,
                                    align,
                                    *label,
                                    egui::FontId::proportional(12.0),
                                    theme::TEXT(),
                                );
                                x += *w;
                                if i + 1 < cells.len() {
                                    ui.painter().vline(
                                        x + gap * 0.5,
                                        rect.y_range(),
                                        egui::Stroke::new(1.0_f32, theme::BORDER()),
                                    );
                                    x += gap;
                                }
                            }
                        };
                        paint_header(ui);
                        ui.separator();

                        let mut play_clicked: Option<usize> = None;
                        // Click anywhere on the row (except stars) to play.
                        let mut rating_set: Option<(usize, u8)> = None;
                        let mut album_rating_set: Option<(usize, u8)> = None;
                        let mut album_fav_toggle: Option<(usize, bool)> = None;
                        let mut remove_track: Option<usize> = None;
                        let mut queue_action: Option<(usize, bool)> = None;
                        let rate_hint = tr.t("rate_album_hint");
                        let album_fav_add = tr.t("album_fav_add");
                        let album_fav_clear = tr.t("album_fav_clear");
                        let queue_add = tr.t("queue_add");
                        let queue_next_label = tr.t("queue_next");
                        let remove_track_label = tr.t("lib_remove_track");
                        let google_track = tr.t("google_track");
                        let google_album = tr.t("google_album");
                        let convert_menu = tr.t("convert_menu");
                        let mut google_query: Option<(String, String)> = None;
                        let mut convert_marked = false;
                        let mut list_scroll =
                            egui::ScrollArea::vertical().auto_shrink([false, false]);
                        if self.scroll_track_frames > 0 {
                            if let Some(sel) = self.selected {
                                if let Some(row) = indices.iter().position(|&i| i == sel) {
                                    let spacing = ui.spacing().item_spacing.y;
                                    list_scroll = list_scroll.vertical_scroll_offset(
                                        row as f32 * (row_h + spacing),
                                    );
                                    self.scroll_track_frames = 0;
                                }
                            }
                            if self.scroll_track_frames > 0 {
                                self.scroll_track_frames -= 1;
                                ui.ctx().request_repaint();
                            }
                        }
                        list_scroll.show_rows(ui, row_h, indices.len(), |ui, row_range| {
                                for row in row_range {
                                    let idx = indices[row];
                                    let track = &self.library.tracks[idx];
                                    let title = track.title.clone();
                                    let artist = track.display_artist(&unknown_artist);
                                    let rating = track.rating.min(5);
                                    let dur_txt = if track.duration_secs > 0.05 {
                                        format_time(track.duration_secs)
                                    } else {
                                        "—:—".into()
                                    };
                                    let selected =
                                        self.selected == Some(idx) || self.marked.contains(&idx);
                                    // One interactive rect for the whole row. Paint text with
                                    // painter (not Labels) so nested widgets cannot steal clicks.
                                    let row_id = ui.id().with("pl_row").with(idx);
                                    let (row_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(ui.available_width(), row_h),
                                        egui::Sense::hover(),
                                    );
                                    let row_resp =
                                        ui.interact(row_rect, row_id, egui::Sense::click());
                                    if selected || row_resp.hovered() {
                                        ui.painter().rect_filled(
                                            row_rect,
                                            0.0,
                                            if selected {
                                                theme::palette().bg_selected
                                            } else {
                                                theme::BG_RAISED()
                                            },
                                        );
                                    }
                                    row_resp.context_menu(|ui| {
                                        if ui.button(&queue_next_label).clicked() {
                                            queue_action = Some((idx, true));
                                            ui.close_menu();
                                        }
                                        if ui.button(&queue_add).clicked() {
                                            queue_action = Some((idx, false));
                                            ui.close_menu();
                                        }
                                        if ui.button(&album_fav_add).clicked() {
                                            album_fav_toggle = Some((idx, true));
                                            ui.close_menu();
                                        }
                                        if ui.button(&album_fav_clear).clicked() {
                                            album_fav_toggle = Some((idx, false));
                                            ui.close_menu();
                                        }
                                        if ui.button(&remove_track_label).clicked() {
                                            remove_track = Some(idx);
                                            ui.close_menu();
                                        }
                                        ui.separator();
                                        if ui.button(&google_track).clicked() {
                                            google_query =
                                                Some((title.clone(), track.search_artist()));
                                            ui.close_menu();
                                        }
                                        if ui.button(&google_album).clicked() {
                                            let album = if track.album.trim().is_empty() {
                                                title.clone()
                                            } else {
                                                track.album.clone()
                                            };
                                            google_query = Some((album, track.search_artist()));
                                            ui.close_menu();
                                        }
                                        if ui.button(&convert_menu).clicked() {
                                            convert_marked = true;
                                            ui.close_menu();
                                        }
                                    });
                                    let (title_w, artist_w) = col_widths(row_rect.width());
                                    let mut x = row_rect.left();
                                    let cell = |x0: f32, w: f32| {
                                        egui::Rect::from_min_size(
                                            egui::pos2(x0, row_rect.top()),
                                            egui::vec2(w, row_h),
                                        )
                                    };

                                    // Clip to cell so long titles never paint over artist.
                                    let paint_left = |ui: &mut egui::Ui,
                                                     rect: egui::Rect,
                                                     text: &str,
                                                     color: egui::Color32,
                                                     size: f32,
                                                     mono: bool| {
                                        let font = if mono {
                                            egui::FontId::monospace(size)
                                        } else {
                                            egui::FontId::proportional(size)
                                        };
                                        ui.painter().with_clip_rect(rect).text(
                                            egui::pos2(rect.left() + 2.0, rect.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            text,
                                            font,
                                            color,
                                        );
                                    };

                                    // #
                                    paint_left(
                                        ui,
                                        cell(x, num_w),
                                        &format!("{:>3}", row + 1),
                                        theme::TEXT_DIM(),
                                        11.0,
                                        true,
                                    );
                                    x += num_w + gap;
                                    ui.painter().vline(
                                        x - gap * 0.5,
                                        row_rect.y_range(),
                                        egui::Stroke::new(1.0_f32, theme::BORDER()),
                                    );

                                    // Title
                                    let title_rect = cell(x, title_w);
                                    paint_left(
                                        ui,
                                        title_rect,
                                        &title,
                                        theme::TEXT_BRIGHT(),
                                        13.0,
                                        false,
                                    );
                                    x += title_w + gap;
                                    ui.painter().vline(
                                        x - gap * 0.5,
                                        row_rect.y_range(),
                                        egui::Stroke::new(1.0_f32, theme::BORDER()),
                                    );

                                    // Artist
                                    let artist_rect = cell(x, artist_w);
                                    paint_left(
                                        ui,
                                        artist_rect,
                                        &artist,
                                        theme::TEXT(),
                                        12.0,
                                        false,
                                    );
                                    x += artist_w + gap;
                                    ui.painter().vline(
                                        x - gap * 0.5,
                                        row_rect.y_range(),
                                        egui::Stroke::new(1.0_f32, theme::BORDER()),
                                    );

                                    // Stars + album-favorite (only interactive sub-widgets)
                                    let star_rect = cell(x, star_w);
                                    let mut star_clicked = false;
                                    ui.allocate_new_ui(
                                        egui::UiBuilder::new()
                                            .max_rect(star_rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                        |ui| {
                                            ui.set_width(star_w);
                                            ui.spacing_mut().item_spacing.x = 1.0;
                                            for s in 1u8..=5 {
                                                let filled = rating >= s;
                                                let glyph = if filled { "★" } else { "☆" };
                                                let color = if filled {
                                                    theme::ACCENT()
                                                } else {
                                                    theme::TEXT_DIM()
                                                };
                                                let r = ui
                                                    .add(
                                                        egui::Label::new(
                                                            egui::RichText::new(glyph)
                                                                .color(color)
                                                                .size(13.0),
                                                        )
                                                        .sense(egui::Sense::click()),
                                                    )
                                                    .on_hover_text(&rate_hint);
                                                if r.clicked() {
                                                    star_clicked = true;
                                                    let next = if rating == s { 0 } else { s };
                                                    rating_set = Some((idx, next));
                                                }
                                                if r.secondary_clicked() {
                                                    star_clicked = true;
                                                    album_rating_set = Some((idx, s));
                                                }
                                            }
                                            let alb = ui
                                                .add(
                                                    egui::Label::new(
                                                        egui::RichText::new("Ⓐ")
                                                            .color(theme::TEXT_DIM())
                                                            .size(12.0),
                                                    )
                                                    .sense(egui::Sense::click()),
                                                )
                                                .on_hover_text(&album_fav_add);
                                            if alb.clicked() {
                                                star_clicked = true;
                                                album_fav_toggle = Some((idx, true));
                                            }
                                            if alb.secondary_clicked() {
                                                star_clicked = true;
                                                album_fav_toggle = Some((idx, false));
                                            }
                                        },
                                    );
                                    x += star_w + gap;
                                    ui.painter().vline(
                                        x - gap * 0.5,
                                        row_rect.y_range(),
                                        egui::Stroke::new(1.0_f32, theme::BORDER()),
                                    );

                                    // Duration (rightmost)
                                    ui.painter().text(
                                        egui::pos2(
                                            cell(x, dur_w).right() - 2.0,
                                            row_rect.center().y,
                                        ),
                                        egui::Align2::RIGHT_CENTER,
                                        dur_txt,
                                        egui::FontId::monospace(11.0),
                                        theme::TEXT_DIM(),
                                    );

                                    // Play on row click outside the star column.
                                    let click_on_stars = row_resp
                                        .interact_pointer_pos()
                                        .map(|p| star_rect.contains(p))
                                        .unwrap_or(false);
                                    if row_resp.secondary_clicked() && !self.marked.contains(&idx) {
                                        self.marked.clear();
                                        self.marked.insert(idx);
                                        self.mark_anchor = Some(idx);
                                    }
                                    if row_resp.clicked() && !star_clicked && !click_on_stars {
                                        let mods = ui.input(|input| input.modifiers);
                                        Self::mark_click(
                                            &mut self.marked,
                                            &mut self.mark_anchor,
                                            &indices,
                                            idx,
                                            mods.ctrl || mods.command,
                                            mods.shift,
                                        );
                                    }
                                    if row_resp.double_clicked() && !star_clicked && !click_on_stars
                                    {
                                        play_clicked = Some(idx);
                                    }

                                    // Full-row Sense::click steals `hovered` from child hover
                                    // interacts, so title/artist tooltips must hang off the row.
                                    // Only show when the cell text is actually clipped.
                                    if row_resp.hovered() || row_resp.contains_pointer() {
                                        if let Some(pos) = ui.ctx().pointer_interact_pos() {
                                            if title_rect.contains(pos)
                                                && text_wider_than(ui, &title, 13.0, title_w - 4.0)
                                            {
                                                row_resp.show_tooltip_text(&title);
                                            } else if artist_rect.contains(pos)
                                                && text_wider_than(ui, &artist, 12.0, artist_w - 4.0)
                                            {
                                                row_resp.show_tooltip_text(&artist);
                                            }
                                        }
                                    }
                                }
                            });
                        if let Some(idx) = play_clicked {
                            self.play_index(idx);
                        }
                        if let Some((idx, stars)) = rating_set {
                            if self.library.tracks.get(idx).is_some() {
                                self.library.tracks[idx].set_rating(stars);
                                self.library.note_tracks_changed();
                                self.mark_persist();
                            }
                        }
                        if let Some((idx, stars)) = album_rating_set {
                            let n = self.library.set_album_rating(idx, stars);
                            if n > 0 {
                                self.status_line = self.tr().tf2("album_rated", stars, n);
                                self.mark_persist();
                            }
                        }
                        if let Some((idx, front)) = queue_action {
                            self.enqueue(idx, front);
                        }
                        if let Some(idx) = remove_track {
                            self.remove_track_from_library(idx);
                        }
                        if let Some((title, artist)) = google_query {
                            self.google_search(&title, &artist);
                        }
                        if convert_marked {
                            let jobs = self.convert_sources_for_marks();
                            self.open_convert_dialog(jobs);
                        }
                        if let Some((idx, add)) = album_fav_toggle {
                            let stars = if add { 5 } else { 0 };
                            let n = self.library.set_album_rating(idx, stars);
                            if n > 0 {
                                self.status_line = if add {
                                    self.tr().tf("album_fav_ok", n)
                                } else {
                                    self.tr().tf("album_fav_cleared", n)
                                };
                                self.mark_persist();
                            }
                        }
                        }
                    }
                    RightTab::Queue => {
                        self.draw_queue_panel(ui, &tr);
                    }
                    RightTab::Settings => {
                        self.draw_settings_panel(ui, ctx, &snap.device_name, snap.sample_rate);
                    }
                    RightTab::Separate => {
                        self.draw_sep_panel(ui);
                    }
                    RightTab::Help => {
                        self.draw_help_panel(ui);
                    }
                }
            });

        self.poll_lyrics(snap.duration_secs);

        // —— Center: cover + meters / lyrics ——
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(theme::BG())
                    .inner_margin(egui::Margin::symmetric(10.0, 6.0)),
            )
            .show(ctx, |ui| {
                let avail = ui.available_size();
                let full_w = avail.x.max(1.0);
                // DoP / ASIO have no PCM frames. Drop the graph rows only.
                // The cover keeps the same rectangle; lyrics take the graph slot.
                let hide_viz = self.dsd_mode.wants_bitperfect();
                let lyrics_on = self.show_lyrics;
                let gap = 4.0_f32;

                // Lyrics off: top 1/2 cover; bottom 1/2 = wave:声谱:频谱:能量 = 2:2:2:1.
                // Lyrics on: compact square cover + wave/VU + lyrics panel.
                // Inter-row gaps MUST be subtracted from the budget — otherwise the
                // last row (VU / wave R lane) is clipped by the region below.
                const ROW_GAP: f32 = 1.0;
                let (cover_side, meter_h, wave_h, gram_h, spectrum_h, vu_h, lyrics_h, time_in_wave) =
                    if lyrics_on {
                        let meter_slot = 82.0_f32;
                        let cover_side = full_w
                            .min((avail.y - meter_slot - 140.0).max(140.0))
                            .clamp(140.0, 380.0);
                        let mut lyrics_h = (avail.y - cover_side - meter_slot - 12.0).max(120.0);
                        if hide_viz {
                            lyrics_h += meter_slot + gap;
                        }
                        let time_h = 16.0_f32;
                        let inner = (meter_slot - time_h - ROW_GAP * 2.0).max(20.0);
                        let wave = (inner * 0.72).floor().max(28.0);
                        let vu = (inner - wave).max(12.0);
                        let shown_meter = if hide_viz { 0.0 } else { meter_slot };
                        (cover_side, shown_meter, wave, 0.0, 0.0, vu, lyrics_h, false)
                    } else {
                        let top_h = avail.y * 0.5;
                        let lower_h = (avail.y - top_h - gap).max(1.0);
                        if hide_viz {
                            // 1-bit / DoP has no PCM frames: density waveform plus
                            // the live stereo meter in the top third of the info
                            // area; the track card keeps the lower two thirds.
                            let viz_h = ((lower_h - gap - 4.0) / 3.0).max(52.0);
                            let info_h = (lower_h - viz_h - gap - 4.0).max(140.0);
                            let inner = (viz_h - ROW_GAP * 2.0).max(16.0);
                            let wave = (inner * 0.55).floor().max(24.0);
                            let vu = (inner - wave).max(12.0);
                            (0.0, viz_h, wave, 0.0, 0.0, vu, info_h, false)
                        } else {
                            // three ROW_GAPs between wave|gram|spectrum|vu
                            let inner = (lower_h - ROW_GAP * 3.0).max(7.0);
                            let unit = inner / 7.0;
                            // In staff mode the wave row is dropped and its
                            // height goes to the staff, which needs room for a
                            // fixed, non-jumping treble staff. A small time
                            // header replaces the time text that sat in the wave.
                            let staff_mode = self.viz_mode == VizModePersist::Staff;
                            let wave = if staff_mode {
                                0.0
                            } else {
                                (unit * 2.0).floor()
                            };
                            let gram = if staff_mode {
                                (unit * 4.0 - 16.0).max(24.0).floor()
                            } else {
                                (unit * 2.0).floor()
                            };
                            (
                                0.0,
                                lower_h,
                                wave,
                                gram,
                                (unit * 2.0).floor(),
                                (unit * 1.0).floor().max(12.0),
                                0.0,
                                !staff_mode,
                            )
                        }
                    };

                if lyrics_on {
                    ui.vertical_centered(|ui| {
                        draw_cover_square(ui, cover_side, cover_tex.as_ref(), &tr.t("no_cover"));
                    });
                } else {
                    let top_h = avail.y * 0.5;
                    let (cover_rect, _) =
                        ui.allocate_exact_size(egui::vec2(full_w, top_h), egui::Sense::hover());
                    draw_cover_fill(ui, cover_rect, cover_tex.as_ref(), &tr.t("no_cover"));
                }

                if meter_h > 0.0 {
                ui.add_space(gap);
                ui.allocate_ui_with_layout(
                    egui::vec2(full_w, meter_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        let dur = snap.duration_secs.max(0.001);
                        let progress = (snap.position_secs / dur).clamp(0.0, 1.0) as f32;
                        let live = snap.live_window_secs > 0.0 && !snap.live_wave.is_empty();
                        let bar_w = ui.available_width();

                        let left_t = if live {
                            format_time(snap.live_window_start)
                        } else {
                            format_time(snap.position_secs)
                        };
                        let right_t = if live {
                            format_time(snap.live_window_start + snap.live_window_secs)
                        } else {
                            format_time(snap.duration_secs)
                        };

                        if !time_in_wave {
                            let mut fit_sel = false;
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(&left_t)
                                        .color(theme::TEXT_BRIGHT())
                                        .monospace()
                                        .small(),
                                );
                                if self.viz_sel.is_some()
                                    && ui
                                        .small_button(tr.t("staff_show_sel"))
                                        .on_hover_text(tr.t("show_sel_tip"))
                                        .clicked()
                                {
                                    fit_sel = true;
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(&right_t)
                                                .color(theme::TEXT_BRIGHT())
                                                .monospace()
                                                .small(),
                                        );
                                    },
                                );
                            });
                            if fit_sel {
                                self.fit_view_to_selection();
                            }
                        }

                        let wave_progress = if live {
                            ((snap.position_secs - snap.live_window_start)
                                / snap.live_window_secs.max(0.001))
                            .clamp(0.0, 1.0) as f32
                        } else {
                            progress
                        };
                        let (inset_l, inset_r) = viz_time_insets(ui);
                        let mut plot_inset_l = inset_l;
                        if wave_h > 0.0 {
                            let (wave_rect, wave_resp) = ui.allocate_exact_size(
                                egui::vec2(bar_w, wave_h),
                                egui::Sense::click_and_drag(),
                            );
                            let wave_bins = if live {
                                &snap.live_wave
                            } else {
                                &snap.waveform
                            };
                            draw_waveform_stereo(
                                ui,
                                wave_rect,
                                wave_bins,
                                wave_progress,
                                inset_l,
                                inset_r,
                            );
                            if time_in_wave {
                                let painter = ui.painter();
                                painter.text(
                                    egui::pos2(wave_rect.left() + 18.0, wave_rect.top() + 3.0),
                                    egui::Align2::LEFT_TOP,
                                    &left_t,
                                    egui::FontId::monospace(11.0),
                                    theme::TEXT_BRIGHT(),
                                );
                                painter.text(
                                    egui::pos2(wave_rect.right() - 4.0, wave_rect.top() + 3.0),
                                    egui::Align2::RIGHT_TOP,
                                    &right_t,
                                    egui::FontId::monospace(11.0),
                                    theme::TEXT_BRIGHT(),
                                );
                            }
                            self.paint_viz_selection(
                                ui, wave_rect, inset_l, inset_r, live, &snap, dur,
                            );
                            if let Some(seek) = self.handle_viz_pointer(
                                ui, &wave_resp, wave_rect, inset_l, inset_r, live, &snap, dur, true,
                            ) {
                                self.engine.send(EngineCommand::Seek(seek.max(0.0)));
                            }
                        }

                        // 声谱 / 音高连续图 + 频谱图 when lyrics hidden.
                        if !lyrics_on && gram_h > 0.0 {
                            ui.add_space(ROW_GAP);
                            let (gram_rect, gram_resp) = ui.allocate_exact_size(
                                egui::vec2(bar_w, gram_h),
                                egui::Sense::click_and_drag(),
                            );
                            match self.viz_mode {
                                VizModePersist::Spectrogram => {
                                    let spec = if live && !snap.live_spectrogram.data.is_empty()
                                    {
                                        &snap.live_spectrogram
                                    } else {
                                        &snap.spectrogram
                                    };
                                    draw_spectrogram(
                                        ui,
                                        gram_rect,
                                        spec,
                                        wave_progress,
                                        inset_l,
                                        inset_r,
                                        self.spec_range.ceiling_hz(),
                                    );
                                }
                                VizModePersist::Pitch => {
                                    let contour = if live && !snap.live_pitch.hz.is_empty() {
                                        &snap.live_pitch
                                    } else {
                                        &snap.pitch
                                    };
                                    draw_pitch_contour(
                                        ui,
                                        gram_rect,
                                        contour,
                                        wave_progress,
                                        self.f0_min_hz,
                                        self.f0_max_hz,
                                        inset_l,
                                        inset_r,
                                    );
                                }
                                VizModePersist::Staff => {
                                    let origin = self.score_origin(snap.path.as_deref());
                                    let (page_start, page_secs, staff_progress) = if live {
                                        (
                                            (snap.live_window_start - origin).max(0.0),
                                            snap.live_window_secs.max(0.05),
                                            wave_progress,
                                        )
                                    } else {
                                        let span = (dur - origin).max(0.05);
                                        let rel = (snap.position_secs - origin).max(0.0);
                                        (0.0, span, (rel / span).clamp(0.0, 1.0) as f32)
                                    };
                                    let saved = self
                                        .score
                                        .as_ref()
                                        .filter(|score| score.has_notes());
                                    let saved_contour = saved.map(|score| {
                                        score::contour_window(
                                            score,
                                            page_start,
                                            page_secs,
                                            score::PAGE_COLS,
                                        )
                                    });
                                    let saved_runs = saved
                                        .filter(|score| {
                                            score.vibrato_strength() == self.vibrato_strength()
                                        })
                                        .map(|score| {
                                            score::runs_window(
                                                score,
                                                page_start,
                                                page_secs,
                                                score::PAGE_COLS,
                                            )
                                        });
                                    let mut contour = if let Some(contour) = saved_contour.as_ref() {
                                        contour.clone()
                                    } else if live && !snap.live_pitch.hz.is_empty() {
                                        snap.live_pitch.clone()
                                    } else {
                                        snap.pitch.clone()
                                    };
                                    self.blank_pitch_cuts(&mut contour, page_start, page_secs);
                                    let jianpu_key = match self.staff_key_override_pc {
                                        Some(pc) => Some(crate::engine::pitch::KeyEstimate {
                                            tonic_pc: pc,
                                            minor: self.staff_key_override_minor,
                                            confidence: 1.0,
                                        }),
                                        None => self.key_estimate,
                                    };
                                    let sig_count = jianpu_key
                                        .map(|k| {
                                            crate::engine::pitch::key_signature(k.tonic_pc, k.minor)
                                                .count
                                        })
                                        .unwrap_or(0);
                                    if self.staff_notes || self.staff_jianpu || sig_count > 0 {
                                        plot_inset_l = staff_clef_inset(
                                            ui,
                                            gram_rect,
                                            self.f0_min_hz,
                                            self.f0_max_hz,
                                            self.staff_min_hz,
                                            self.staff_max_hz,
                                            self.staff_ledger_above,
                                            self.staff_ledger_below,
                                            sig_count,
                                            self.staff_notes || self.staff_jianpu,
                                        )
                                        .max(inset_l);
                                    }
                                    draw_staff_band(
                                        ui,
                                        gram_rect,
                                        &contour,
                                        staff_progress,
                                        self.f0_min_hz,
                                        self.f0_max_hz,
                                        self.staff_min_hz,
                                        self.staff_max_hz,
                                        self.staff_notes,
                                        self.vibrato_strength(),
                                        self.staff_jianpu,
                                        jianpu_key,
                                        plot_inset_l,
                                        inset_r,
                                        saved_runs.as_deref(),
                                        self.score_selected,
                                        self.staff_ledger_above,
                                        self.staff_ledger_below,
                                        page_start,
                                        page_secs,
                                        self.align.as_ref(),
                                        self.staff_lyrics,
                                        self.staff_pinyin_tone,
                                    );
                                }
                            }
                            self.paint_viz_selection(
                                ui,
                                gram_rect,
                                plot_inset_l,
                                inset_r,
                                live,
                                &snap,
                                dur,
                            );
                            if self.viz_mode == VizModePersist::Staff {
                                self.staff_view_h = gram_rect.height();
                                self.staff_context_menu(&gram_resp, ui.ctx());
                            }
                            if let Some(seek) = self.handle_viz_pointer(
                                ui,
                                &gram_resp,
                                gram_rect,
                                plot_inset_l,
                                inset_r,
                                live,
                                &snap,
                                dur,
                                self.viz_mode != VizModePersist::Staff,
                            ) {
                                let mut picked = false;
                                if self.viz_mode == VizModePersist::Staff {
                                    if let Some(score) =
                                        self.score.as_ref().filter(|score| score.has_notes())
                                    {
                                        let origin = self.score_origin(snap.path.as_deref());
                                        let t = (seek - origin).max(0.0);
                                        if let Some(index) = score::note_at(score, t) {
                                            self.score_selected = Some(index);
                                            picked = true;
                                        }
                                    }
                                }
                                if !picked {
                                    self.engine.send(EngineCommand::Seek(seek.max(0.0)));
                                }
                            }

                            ui.add_space(ROW_GAP);
                            let (spectrum_rect, _) = ui.allocate_exact_size(
                                egui::vec2(bar_w, spectrum_h),
                                egui::Sense::hover(),
                            );
                            draw_spectrum_bars(
                                ui,
                                spectrum_rect,
                                &snap.live_spectrum,
                                snap.sample_rate,
                                inset_l,
                                self.spec_range.ceiling_hz(),
                            );
                        }

                        ui.add_space(ROW_GAP);
                        // Use remaining height so VU R is never clipped by overflow.
                        let vu_alloc = ui.available_height().min(vu_h).max(10.0);
                        let (vu_rect, _) =
                            ui.allocate_exact_size(egui::vec2(bar_w, vu_alloc), egui::Sense::hover());
                        draw_vu_stacked(ui, vu_rect, snap.peak_l, snap.peak_r);
                    },
                );
                }

                if (lyrics_on || hide_viz) && lyrics_h > 0.0 {
                    ui.add_space(4.0);
                    self.draw_lyrics_panel(ui, full_w, lyrics_h, snap.position_secs, &snap, !lyrics_on);
                }
            });

        self.poll_library_save();
        if persist::library_save_due(
            self.persist_dirty,
            self.library_save_rx.is_some(),
            self.library_dirty_since,
            self.library_save_after,
            Instant::now(),
        ) {
            self.spawn_library_save_if_idle();
        }

        self.poll_convert();
        self.convert_window(ctx);
        self.install_window(ctx);
        self.sofa_install_window(ctx);
        self.show_staff_popout(ctx);
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        #[cfg(target_os = "windows")]
        self.tray.shutdown();
        // Stop the device first so the audio threads start unwinding while the
        // library is written.
        self.engine.send(EngineCommand::Shutdown);
        // Do not exit while a background save is still writing: an import or
        // other recent edit would be lost. The wait is normally just the tail
        // of one save; a second write is serialized by persist's save lock.
        self.wait_for_library_save();
        self.save_session_now();
        // Only rewrite the whole catalog when something actually changed.
        if self.persist_dirty {
            self.save_state_now();
        }
    }
}


fn draw_cover_square(
    ui: &mut egui::Ui,
    side: f32,
    tex: Option<&egui::TextureHandle>,
    no_cover: &str,
) {
    // Always reserve the full square. `Image::fit_to_exact_size` keeps the
    // texture's aspect ratio, so a wide booklet scan used to shrink the cover
    // area and push the lyrics/waveform up, leaving a large blank below.
    let cover_size = egui::vec2(side, side);
    let (rect, _) = ui.allocate_exact_size(cover_size, egui::Sense::hover());
    ui.painter().rect_filled(rect, 2.0, theme::BG_RAISED());
    if let Some(tex) = tex {
        // Keep the square slot but letterbox the artwork: scale to fit, never
        // stretch. Tall/wide covers stay in proportion and the lyrics stay put.
        let tex_size = tex.size_vec2();
        if tex_size.x > 0.0 && tex_size.y > 0.0 {
            let scale = (rect.width() / tex_size.x).min(rect.height() / tex_size.y);
            let draw_rect = egui::Rect::from_center_size(
                rect.center(),
                egui::vec2(tex_size.x * scale, tex_size.y * scale),
            );
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter()
                .image(tex.id(), draw_rect, uv, egui::Color32::WHITE);
        }
    } else {
        ui.painter()
            .rect_stroke(rect, 2.0, egui::Stroke::new(1.0_f32, theme::BORDER()));
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            no_cover,
            egui::FontId::proportional(16.0),
            theme::TEXT_DIM(),
        );
    }
}

/// Fill upper-half rect with full image visible (contain): scale to fit width or
/// height, letterbox/pillarbox the rest — never crop.
fn draw_cover_fill(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    tex: Option<&egui::TextureHandle>,
    no_cover: &str,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0, theme::BG_RAISED());
    if let Some(tex) = tex {
        let tex_size = tex.size_vec2();
        if tex_size.x > 0.0 && tex_size.y > 0.0 {
            let scale = (rect.width() / tex_size.x).min(rect.height() / tex_size.y);
            let draw_w = tex_size.x * scale;
            let draw_h = tex_size.y * scale;
            let draw_rect =
                egui::Rect::from_center_size(rect.center(), egui::vec2(draw_w, draw_h));
            let mut mesh = egui::Mesh::with_texture(tex.id());
            mesh.add_rect_with_uv(
                draw_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            ui.painter().with_clip_rect(rect).add(egui::Shape::mesh(mesh));
        }
    } else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            no_cover,
            egui::FontId::proportional(16.0),
            theme::TEXT_DIM(),
        );
    }
    painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0_f32, theme::BORDER()));
}

/// Live 2D spectrum analyzer (frequency bars) with a log Hz axis along the bottom.
fn draw_spectrum_bars(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    bars: &[f32],
    sample_rate: u32,
    inset_l: f32,
    ceiling_hz: Option<f32>,
) {
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 2.0, theme::BG_RAISED());
    let pad = 4.0_f32;
    let label_h = 14.0_f32;
    // Left gutter for the dB scale. `inset_l` matches the waveform/spectrogram
    // axes so all three plots start on the same vertical line.
    let axis_w = (inset_l - pad).max(6.0);
    let inner = egui::Rect::from_min_max(
        egui::pos2(rect.left() + pad + axis_w, rect.top() + 2.0),
        egui::pos2(rect.right() - pad, rect.bottom() - label_h),
    );
    if bars.is_empty() || inner.width() < 4.0 || inner.height() < 4.0 {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Spectrum",
            egui::FontId::proportional(11.0),
            theme::TEXT_DIM(),
        );
        painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0_f32, theme::BORDER()));
        return;
    }
    let n = bars.len();
    let fft_n = crate::engine::spectrogram::live_spectrum_fft_n(sample_rate);
    let view = crate::engine::spectrogram::freq_view(
        sample_rate,
        fft_n,
        crate::engine::spectrogram::SPECTRUM_CURVE,
        ceiling_hz,
    );
    let n_show = ((view.t_cap * n as f32).round() as usize).clamp(1, n);
    let gap = 1.0_f32;
    let bar_w = ((inner.width() - gap * (n_show.saturating_sub(1) as f32)) / n_show as f32).max(1.0);
    for (i, &v) in bars.iter().take(n_show).enumerate() {
        let h = (v.clamp(0.0, 1.0) * inner.height()).max(1.0);
        let x = inner.left() + i as f32 * (bar_w + gap);
        let bar = egui::Rect::from_min_max(
            egui::pos2(x, inner.bottom() - h),
            egui::pos2(x + bar_w, inner.bottom()),
        );
        let (r, g, b) = crate::engine::spectrogram::mag_to_rgb(v);
        let color = egui::Color32::from_rgb(
            (r * 255.0) as u8,
            (g * 255.0) as u8,
            (b * 255.0) as u8,
        );
        painter.rect_filled(bar, 0.0, color);
    }
    // Level axis in dB. The bars are normalized from -75 dB (bottom) to 0 dB
    // (top), so the ticks sit on a linear-in-dB scale.
    for db in [0.0_f32, -30.0, -60.0] {
        let t = ((db + 75.0) / 75.0).clamp(0.0, 1.0);
        let y = inner.bottom() - t * inner.height();
        painter.hline(
            inner.x_range(),
            y,
            egui::Stroke::new(1.0_f32, theme::BORDER().gamma_multiply(0.35)),
        );
        painter.text(
            egui::pos2(inner.left() - 3.0, (y - 1.0).max(inner.top() + 1.0)),
            egui::Align2::RIGHT_BOTTOM,
            format!("{db:.0}"),
            viz_axis_font(),
            theme::TEXT_DIM(),
        );
    }
    painter.text(
        egui::pos2(rect.left() + pad, inner.top() + 1.0),
        egui::Align2::LEFT_TOP,
        "dB",
        viz_axis_font(),
        theme::TEXT_DIM(),
    );
    draw_horizontal_hz_axis(
        &painter,
        inner.left(),
        inner.right(),
        rect.bottom() - 1.0,
        sample_rate,
        fft_n,
        crate::engine::spectrogram::SPECTRUM_CURVE,
        ceiling_hz,
    );
    painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0_f32, theme::BORDER()));
}

fn eq_preset_key(name: &str) -> Option<&'static str> {
    match name {
        "flat" => Some("flat"),
        "bass" => Some("bass"),
        "rock" => Some("rock"),
        "vocal" => Some("vocal"),
        "classical" => Some("classical"),
        "jazz" => Some("jazz"),
        "pop" => Some("pop"),
        _ => None,
    }
}

fn format_time(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".into();
    }
    let s = secs as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn draw_channel_envelope(
    painter: &egui::Painter,
    rect: egui::Rect,
    bins: &[crate::engine::player::WaveBin],
    progress: f32,
    left_ch: bool,
) {
    let pal = theme::palette();
    let mid_y = rect.center().y;
    let half_h = rect.height() * 0.5 - 1.0;
    if bins.is_empty() {
        return;
    }
    let n = bins.len();
    let col_w = (rect.width() / n as f32).max(1.0);
    for (i, bin) in bins.iter().enumerate() {
        let (mn, mx) = if left_ch {
            (bin.l_min, bin.l_max)
        } else {
            (bin.r_min, bin.r_max)
        };
        let x = rect.left() + i as f32 * col_w;
        let y0 = mid_y - mx.clamp(-1.0, 1.0) * half_h;
        let y1 = mid_y - mn.clamp(-1.0, 1.0) * half_h;
        let played = (i as f32 + 0.5) / n as f32 <= progress;
        let col = if played {
            pal.wave_played.gamma_multiply(0.85)
        } else {
            pal.wave.gamma_multiply(0.7)
        };
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x, y0.min(y1)),
                egui::pos2(x + col_w * 0.9, y0.max(y1)),
            ),
            0.0,
            col,
        );
    }
    painter.hline(
        rect.x_range(),
        mid_y,
        egui::Stroke::new(1.0_f32, pal.border.gamma_multiply(0.55)),
    );
}

/// Colorful time–frequency spectrogram with shared playhead (synced to wave).
fn draw_spectrogram(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    spec: &crate::engine::spectrogram::SpecGram,
    progress: f32,
    inset_l: f32,
    inset_r: f32,
    ceiling_hz: Option<f32>,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, theme::BG_PANEL());
    painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32, theme::BORDER()));

    let plot = viz_time_plot(rect, inset_l, inset_r);

    if spec.cols == 0 || spec.rows == 0 || spec.data.is_empty() {
        painter.text(
            plot.center(),
            egui::Align2::CENTER_CENTER,
            "spectrogram",
            egui::FontId::proportional(12.0),
            theme::TEXT_DIM(),
        );
    } else {
        // Upload as a texture (faster than thousands of rects).
        let w = spec.cols;
        let h = spec.rows;
        let mut pixels = vec![egui::Color32::BLACK; w * h];
        for c in 0..w {
            for r in 0..h {
                let (rr, gg, bb) = crate::engine::spectrogram::mag_to_rgb(spec.at(c, r));
                // Image row 0 is top → high frequency at top.
                let img_r = h - 1 - r;
                pixels[img_r * w + c] = egui::Color32::from_rgb(
                    (rr * 255.0) as u8,
                    (gg * 255.0) as u8,
                    (bb * 255.0) as u8,
                );
            }
        }
        let image = egui::ColorImage { size: [w, h], pixels };
        // LINEAR so upscaling to the tall 2/5 panel stays smooth (avoid blocky low-res look).
        let tex = ui.ctx().load_texture(
            "spectrogram_heatmap",
            image,
            egui::TextureOptions::LINEAR,
        );
        let view = crate::engine::spectrogram::freq_view(
            spec.sample_rate,
            spec.fft_n,
            crate::engine::spectrogram::SPECTROGRAM_CURVE,
            ceiling_hz,
        );
        painter.image(
            tex.id(),
            plot,
            egui::Rect::from_min_max(egui::pos2(0.0, 1.0 - view.t_cap), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }

    draw_vertical_hz_axis(
        &painter,
        plot,
        rect.left() + VIZ_EDGE_PAD,
        spec.sample_rate,
        spec.fft_n,
        crate::engine::spectrogram::SPECTROGRAM_CURVE,
        ceiling_hz,
    );

    let px = plot.left() + plot.width() * progress.clamp(0.0, 1.0);
    painter.vline(
        px,
        plot.y_range(),
        egui::Stroke::new(2.0_f32, theme::TEXT_BRIGHT()),
    );
}

/// Gap between a scale label and the panel edge.
const VIZ_EDGE_PAD: f32 = 1.0;
/// Gap between a scale label and the shared time plot.
const VIZ_LABEL_GAP: f32 = 2.0;

fn viz_axis_font() -> egui::FontId {
    egui::FontId::monospace(10.0)
}

fn viz_text_width(ui: &egui::Ui, text: &str) -> f32 {
    let font = viz_axis_font();
    ui.fonts(|fonts| {
        fonts
            .layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE)
            .rect
            .width()
    })
}

/// Shared time-plot gutters. Left fits `3500`, right fits `A7`, both flush to the panel.
fn viz_time_insets(ui: &egui::Ui) -> (f32, f32) {
    let left = VIZ_EDGE_PAD + viz_text_width(ui, "4000") + VIZ_LABEL_GAP;
    let right = VIZ_EDGE_PAD + viz_text_width(ui, "G5") + VIZ_LABEL_GAP;
    (left.ceil(), right.ceil())
}

fn viz_time_plot(rect: egui::Rect, inset_l: f32, inset_r: f32) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(rect.left() + inset_l, rect.top() + 1.0),
        egui::pos2(rect.right() - inset_r, rect.bottom() - 1.0),
    )
}

fn format_hz_label(hz: f32) -> String {
    if hz >= 1000.0 {
        let k = hz / 1000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{k:.0}k")
        } else {
            format!("{k:.1}k")
        }
    } else {
        format!("{hz:.0}")
    }
}

fn freq_marks_in(
    sample_rate: u32,
    fft_n: usize,
    curve: f32,
    ceiling_hz: Option<f32>,
) -> Vec<(f32, f32)> {
    crate::engine::spectrogram::mapped_freq_marks_limited(sample_rate, fft_n, curve, ceiling_hz)
}

/// Drop labels closer than `min_gap` pixels. The top of the range is kept,
/// so a 48 kHz or 96 kHz ceiling is not crowded out by the mark below it.
fn spaced_freq_marks(
    marks: &[(f32, f32)],
    min_gap: f32,
    pos: impl Fn(f32) -> f32,
) -> Vec<(f32, f32)> {
    let mut kept: Vec<(f32, f32)> = Vec::new();
    for (i, &(hz, t)) in marks.iter().enumerate() {
        let is_top = i + 1 == marks.len();
        if let Some(&prev) = kept.last() {
            if (pos(t) - pos(prev.1)).abs() < min_gap {
                if is_top {
                    kept.pop();
                    kept.push((hz, t));
                }
                continue;
            }
        }
        kept.push((hz, t));
    }
    kept
}

fn draw_vertical_hz_axis(
    painter: &egui::Painter,
    plot: egui::Rect,
    label_x: f32,
    sample_rate: u32,
    fft_n: usize,
    curve: f32,
    ceiling_hz: Option<f32>,
) {
    let marks = freq_marks_in(sample_rate, fft_n, curve, ceiling_hz);
    let placed = spaced_freq_marks(&marks, 12.0, |t| {
        let y = plot.bottom() - t * plot.height();
        y.clamp(plot.top() + 7.0, plot.bottom() - 7.0)
    });
    for (hz, t) in placed {
        let y = plot.bottom() - t * plot.height();
        let label_y = y.clamp(plot.top() + 7.0, plot.bottom() - 7.0);
        painter.hline(
            plot.x_range(),
            y,
            egui::Stroke::new(1.0_f32, theme::BORDER().gamma_multiply(0.35)),
        );
        painter.text(
            egui::pos2(label_x, label_y),
            egui::Align2::LEFT_CENTER,
            &format_hz_label(hz),
            viz_axis_font(),
            theme::TEXT_DIM(),
        );
    }
}

fn draw_horizontal_hz_axis(
    painter: &egui::Painter,
    left: f32,
    right: f32,
    baseline: f32,
    sample_rate: u32,
    fft_n: usize,
    curve: f32,
    ceiling_hz: Option<f32>,
) {
    let width = (right - left).max(1.0);
    let marks = freq_marks_in(sample_rate, fft_n, curve, ceiling_hz);
    let placed = spaced_freq_marks(&marks, 28.0, |t| left + t * width);
    for (hz, t) in placed {
        let x = left + t * width;
        painter.text(
            egui::pos2(x, baseline),
            egui::Align2::CENTER_BOTTOM,
            &format_hz_label(hz),
            egui::FontId::monospace(10.0),
            theme::TEXT_DIM(),
        );
    }
}

/// Continuous F0 / melody pitch contour. Left axis is Hz, right axis is note names.
fn draw_pitch_contour(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    contour: &crate::engine::pitch::PitchContour,
    progress: f32,
    f_min: f32,
    f_max: f32,
    inset_l: f32,
    inset_r: f32,
) {
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, theme::BG_PANEL());
    painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32, theme::BORDER()));

    let f_min = f_min.clamp(30.0, 500.0);
    let f_max = f_max.clamp(500.0, 4000.0);
    let plot = viz_time_plot(rect, inset_l, inset_r);
    let y_for_hz = |hz: f32| -> f32 {
        let t = ((hz.ln() - f_min.ln()) / (f_max.ln() - f_min.ln())).clamp(0.0, 1.0);
        plot.bottom() - t * plot.height()
    };
    let place_label = |y: f32, last: f32| -> Option<f32> {
        let label_y = y.clamp(rect.top() + 7.0, rect.bottom() - 7.0);
        if last.is_finite() && (label_y - last).abs() < 11.0 {
            None
        } else {
            Some(label_y)
        }
    };

    let mut last_hz_y = f32::NAN;
    for hz in crate::engine::pitch::hz_scale_marks(f_min, f_max) {
        let y = y_for_hz(hz);
        painter.hline(
            plot.x_range(),
            y,
            egui::Stroke::new(1.0_f32, theme::BORDER().gamma_multiply(0.55)),
        );
        let Some(label_y) = place_label(y, last_hz_y) else {
            continue;
        };
        last_hz_y = label_y;
        painter.text(
            egui::pos2(rect.left() + VIZ_EDGE_PAD, label_y),
            egui::Align2::LEFT_CENTER,
            &format!("{hz:.0}"),
            viz_axis_font(),
            theme::TEXT_DIM(),
        );
    }

    let mut last_note_y = f32::NAN;
    for (hz, name) in crate::engine::pitch::note_scale_marks(f_min, f_max) {
        let y = y_for_hz(hz);
        let Some(label_y) = place_label(y, last_note_y) else {
            continue;
        };
        last_note_y = label_y;
        painter.text(
            egui::pos2(rect.right() - VIZ_EDGE_PAD, label_y),
            egui::Align2::RIGHT_CENTER,
            &name,
            viz_axis_font(),
            theme::TEXT_DIM(),
        );
    }

    if contour.cols == 0 || contour.hz.is_empty() {
        painter.text(
            plot.center(),
            egui::Align2::CENTER_CENTER,
            "pitch",
            egui::FontId::proportional(12.0),
            theme::TEXT_DIM(),
        );
    } else {
        let n = contour.cols.max(1) as f32;
        let stroke = egui::Stroke::new(2.0_f32, theme::ACCENT());
        let mut prev: Option<egui::Pos2> = None;
        for (i, &hz) in contour.hz.iter().enumerate() {
            let conf = contour.conf.get(i).copied().unwrap_or(0.0);
            if hz < f_min || hz > f_max || conf < 0.25 {
                prev = None;
                continue;
            }
            let x = plot.left() + (i as f32 + 0.5) / n * plot.width();
            let y = y_for_hz(hz);
            let p = egui::pos2(x, y);
            if let Some(q) = prev {
                painter.line_segment([q, p], stroke);
            } else {
                painter.circle_filled(p, 1.6, theme::ACCENT());
            }
            prev = Some(p);
        }
    }

    // Readout at the playhead: Hz, nearest note, cents. Makes the finer
    // 192-column contour usable at a glance.
    if contour.cols > 0 && !contour.hz.is_empty() {
        let idx = ((progress.clamp(0.0, 1.0) * contour.cols as f32) as usize)
            .min(contour.cols - 1);
        if let (Some(&hz), Some(&conf)) = (contour.hz.get(idx), contour.conf.get(idx)) {
            if hz >= f_min && hz <= f_max && conf >= 0.25 {
                painter.text(
                    egui::pos2(plot.left() + 4.0, plot.top() + 4.0),
                    egui::Align2::LEFT_TOP,
                    pitch_readout_text(hz),
                    viz_axis_font(),
                    theme::TEXT_BRIGHT(),
                );
            }
        }
    }

    let px = plot.left() + plot.width() * progress.clamp(0.0, 1.0);
    painter.vline(
        px,
        plot.y_range(),
        egui::Stroke::new(2.0_f32, theme::TEXT_BRIGHT()),
    );
}

fn pitch_readout_text(hz: f32) -> String {
    let midi = 69.0 + 12.0 * (hz / 440.0).log2();
    let nearest = midi.round();
    let cents = (midi - nearest) * 100.0;
    format!("{hz:.1} Hz  {} {cents:+.0}¢", note_name_from_midi(nearest as i32))
}

fn note_name_from_midi(midi: i32) -> String {
    let names = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    format!(
        "{}{}",
        names[midi.rem_euclid(12) as usize],
        midi.div_euclid(12) - 1
    )
}

fn pitch_class_name(pc: u8) -> &'static str {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    NAMES[(pc % 12) as usize]
}

/// Natural note name for a staff line (diatonic step, C4 = 28).
fn staff_line_name(step: i32) -> String {
    const LETTERS: [&str; 7] = ["C", "D", "E", "F", "G", "A", "B"];
    format!(
        "{}{}",
        LETTERS[step.rem_euclid(7) as usize],
        step.div_euclid(7)
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StaffClef {
    Treble,
    Bass,
}

/// Pick the clef whose main five lines sit nearest the middle of the staff
/// range. Low male ranges use bass clef; treble otherwise.
fn staff_clef_for_range(min_hz: f32, max_hz: f32) -> StaffClef {
    if min_hz <= 0.0 || max_hz <= min_hz {
        return StaffClef::Treble;
    }
    let mid = (min_hz * max_hz).sqrt();
    if mid < 261.63 {
        StaffClef::Bass
    } else {
        StaffClef::Treble
    }
}

/// Left space that keeps the clef clear of the staff lines.
fn staff_clef_inset(
    _ui: &egui::Ui,
    rect: egui::Rect,
    f_min: f32,
    f_max: f32,
    staff_min_hz: f32,
    staff_max_hz: f32,
    ledger_above: u8,
    ledger_below: u8,
    sig_count: u8,
    draw_clef: bool,
) -> f32 {
    let staff_min_hz = staff_min_hz.clamp(30.0, 4000.0);
    let staff_max_hz = staff_max_hz.clamp(30.0, 4000.0);
    let (staff_min_hz, staff_max_hz) = if staff_max_hz > staff_min_hz + 1.0 {
        (staff_min_hz, staff_max_hz)
    } else {
        (f_min.clamp(30.0, 500.0), f_max.clamp(500.0, 4000.0))
    };
    let clef = staff_clef_for_range(staff_min_hz, staff_max_hz);
    let (main_lo, main_hi) = match clef {
        StaffClef::Treble => (30, 38),
        StaffClef::Bass => (18, 26),
    };
    let above = (ledger_above as i32).clamp(0, 4);
    let below = (ledger_below as i32).clamp(0, 4);
    let step_lo = (main_lo - below * 2) as f32 - 0.8;
    let step_hi = (main_hi + above * 2) as f32 + 0.8;
    let plot_h = (rect.height() - 2.0).max(1.0);
    let step_h = plot_h / (step_hi - step_lo).max(1.0);
    let clef_px = player_clef_px(step_h);
    let glyph = match clef {
        StaffClef::Treble => "\u{1D11E}",
        StaffClef::Bass => "\u{1D122}",
    };
    let clef_w = if draw_clef {
        _ui.fonts(|fonts| {
            fonts
                .layout_no_wrap(
                    glyph.to_owned(),
                    egui::FontId::proportional(clef_px),
                    egui::Color32::WHITE,
                )
                .rect
                .width()
        })
    } else {
        0.0
    };
    let sig_w = sig_count as f32 * player_sig_px(step_h) * 0.62;
    (VIZ_EDGE_PAD + clef_w + sig_w + 6.0).ceil()
}

/// Live staff keeps the earlier compact clef so the pitch plot keeps its width.
fn player_clef_px(step_h: f32) -> f32 {
    (step_h * 5.2).clamp(22.0, 56.0)
}

fn player_sig_px(step_h: f32) -> f32 {
    (step_h * 1.35).clamp(9.0, 14.0)
}

/// Staff pitch band: absolute pitch against time, no rhythm notation.
/// Snapped pitch segments sit on the staff, with the raw F0 curve overlaid so
/// vibrato and intonation stay visible. The vertical window follows the voiced
/// range set by the active voice preset, so the five lines stay fixed per type
/// while using a much smaller area than the full F0 search range.
fn draw_staff_band(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    contour: &crate::engine::pitch::PitchContour,
    progress: f32,
    f_min: f32,
    f_max: f32,
    staff_min_hz: f32,
    staff_max_hz: f32,
    show_notes: bool,
    vibrato: crate::score::VibratoStrength,
    show_jianpu: bool,
    key: Option<crate::engine::pitch::KeyEstimate>,
    inset_l: f32,
    inset_r: f32,
    saved_runs: Option<&[(usize, usize, i32, usize)]>,
    selected_note: Option<usize>,
    ledger_above: u8,
    ledger_below: u8,
    page_start: f64,
    page_secs: f64,
    align: Option<&AlignFile>,
    show_lyrics: bool,
    show_pinyin_tone: bool,
) {
    use crate::engine::pitch::{
        accidental_mark, key_signature, key_signature_steps, midi_from_hz, note_accidental,
        spelled_note_name, staff_step_in_key,
    };

    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, theme::BG_PANEL());
    painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32, theme::BORDER()));

    let f_min = f_min.clamp(30.0, 500.0);
    let f_max = f_max.clamp(500.0, 4000.0);
    let staff_min_hz = staff_min_hz.clamp(30.0, 4000.0);
    let staff_max_hz = staff_max_hz.clamp(30.0, 4000.0);
    let (staff_min_hz, staff_max_hz) = if staff_max_hz > staff_min_hz + 1.0 {
        (staff_min_hz, staff_max_hz)
    } else {
        (f_min, f_max)
    };
    let labels_on = show_notes || show_jianpu;
    let jianpu_ref_pc = key.map(|k| {
        if k.minor {
            (k.tonic_pc + 3) % 12
        } else {
            k.tonic_pc
        }
    });
    let jianpu_active = show_jianpu && jianpu_ref_pc.is_some();
    let lyric_on = show_lyrics && align.is_some_and(|align| align.has_syllables());
    let lyric_h = if lyric_on {
        if show_pinyin_tone { 28.0 } else { 18.0 }
    } else {
        0.0
    };
    let staff_rect = egui::Rect::from_min_max(
        rect.min,
        egui::pos2(rect.right(), (rect.bottom() - lyric_h).max(rect.top() + 24.0)),
    );
    let plot = viz_time_plot(staff_rect, inset_l, inset_r);
    let n = contour.cols.max(1);
    let cols = contour.cols.min(contour.hz.len());
    let voiced_hz = |i: usize| -> Option<f32> {
        if i >= cols {
            return None;
        }
        let hz = contour.hz[i];
        let conf = contour.conf.get(i).copied().unwrap_or(0.0);
        (hz > 0.0 && hz >= f_min && hz <= f_max && conf >= 0.25).then_some(hz)
    };

    // Five solid lines for the clef, plus separate dashed ledger counts above
    // and below. The window follows those lines, not the whole voice range.
    let clef = staff_clef_for_range(staff_min_hz, staff_max_hz);
    let (main_lo, main_hi) = match clef {
        StaffClef::Treble => (30, 38), // E4–F5
        StaffClef::Bass => (18, 26),   // G2–A3
    };
    let above = (ledger_above as i32).clamp(0, 4);
    let below = (ledger_below as i32).clamp(0, 4);
    let step_lo = (main_lo - below * 2) as f32 - 0.8;
    let step_hi = (main_hi + above * 2) as f32 + 0.8;
    let y_for_step = |step: f32| -> f32 {
        plot.top() + (step_hi - step) / (step_hi - step_lo) * plot.height()
    };
    let step_h = plot.height() / (step_hi - step_lo).max(1.0);
    let sig_on_staff = key
        .map(|k| key_signature(k.tonic_pc, k.minor).count > 0)
        .unwrap_or(false);
    // Lines run under the clef and key signature, as on a written staff.
    let staff_left = if labels_on || sig_on_staff {
        rect.left() + VIZ_EDGE_PAD
    } else {
        plot.left()
    };

    // Full staff grid over the fixed pitch range: the five main lines for the
    // selected clef are solid and heavier; every further line above/below is
    // dashed and still carries its note name, so notes outside the five main
    // lines keep an absolute pitch reference.
    let first_line = step_lo.ceil() as i32;
    let last_line = step_hi.floor() as i32;
    let mut last_label_y = f32::NAN;
    for step in first_line..=last_line {
        if step.rem_euclid(2) != 0 {
            continue;
        }
        let y = y_for_step(step as f32);
        if y < plot.top() - 0.5 || y > plot.bottom() + 0.5 {
            continue;
        }
        if (main_lo..=main_hi).contains(&step) {
            painter.hline(
                staff_left..=plot.right(),
                y,
                egui::Stroke::new(1.8_f32, theme::TEXT_DIM().gamma_multiply(0.75)),
            );
        } else {
            painter.extend(egui::Shape::dashed_line(
                &[
                    egui::pos2(staff_left, y),
                    egui::pos2(plot.right(), y),
                ],
                egui::Stroke::new(1.2_f32, theme::TEXT_DIM().gamma_multiply(0.5)),
                6.0,
                4.0,
            ));
        }
        if !labels_on {
            if last_label_y.is_finite() && (y - last_label_y).abs() < 10.0 {
                continue;
            }
            last_label_y = y;
            painter.text(
                egui::pos2(rect.left() + VIZ_EDGE_PAD, y),
                egui::Align2::LEFT_CENTER,
                staff_line_name(step),
                viz_axis_font(),
                theme::TEXT_DIM(),
            );
        }
    }

    let clef_px = player_clef_px(step_h);
    if labels_on {
        let glyph = match clef {
            StaffClef::Treble => "\u{1D11E}", // 𝄞
            StaffClef::Bass => "\u{1D122}",   // 𝄢
        };
        let clef_draw = score_export::clef_layout(matches!(clef, StaffClef::Bass), step_h, main_lo);
        let staff_y = y_for_step(clef_draw.anchor_step);
        let galley = ui.fonts(|fonts| {
            fonts.layout_no_wrap(
                glyph.to_owned(),
                egui::FontId::proportional(clef_px),
                egui::Color32::WHITE,
            )
        });
        let baseline = galley
            .rows
            .first()
            .and_then(|row| row.glyphs.first())
            .map(|glyph| glyph.pos.y)
            .unwrap_or(galley.rect.height() * 0.5);
        let anchor_from_top = baseline - clef_draw.center_em * clef_px;
        painter.text(
            egui::pos2(
                rect.left() + VIZ_EDGE_PAD,
                staff_y + galley.rect.height() * 0.5 - anchor_from_top,
            ),
            egui::Align2::LEFT_CENTER,
            glyph,
            egui::FontId::proportional(clef_px),
            theme::TEXT_BRIGHT(),
        );
    }

    if let Some(k) = key {
        let sig = key_signature(k.tonic_pc, k.minor);
        let marks = key_signature_steps(sig, matches!(clef, StaffClef::Bass));
        if !marks.is_empty() {
            let size = player_sig_px(step_h);
            let acc_step = size * 0.62;
            let start_x = if labels_on {
                rect.left() + VIZ_EDGE_PAD + clef_px * 0.55 + 2.0
            } else {
                plot.left() - marks.len() as f32 * acc_step - 2.0
            };
            for (i, (step, alter)) in marks.iter().enumerate() {
                painter.text(
                    egui::pos2(
                        start_x + i as f32 * acc_step,
                        y_for_step(*step as f32),
                    ),
                    egui::Align2::LEFT_CENTER,
                    accidental_mark(*alter),
                    egui::FontId::proportional(size),
                    theme::TEXT_BRIGHT(),
                );
            }
        }
    }

    if show_jianpu {
        let key_text = match key {
            Some(k) => {
                let name = crate::engine::pitch::tonic_name(k.tonic_pc, k.minor);
                if k.minor {
                    format!("6={name}")
                } else {
                    format!("1={name}")
                }
            }
            None => "1=?".to_string(),
        };
        let anchor = egui::pos2(plot.right() - 4.0, plot.top() + 4.0);
        let width = key_text.chars().count() as f32 * 8.0 + 10.0;
        let bg = egui::Color32::from_rgba_unmultiplied(
            theme::BG_PANEL().r(),
            theme::BG_PANEL().g(),
            theme::BG_PANEL().b(),
            220,
        );
        painter.rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(anchor.x - width, anchor.y - 1.0),
                egui::vec2(width, 18.0),
            ),
            2.0,
            bg,
        );
        painter.text(
            anchor,
            egui::Align2::RIGHT_TOP,
            key_text,
            egui::FontId::monospace(13.0),
            theme::TEXT_BRIGHT(),
        );
    }

    if contour.cols == 0 || contour.hz.is_empty() {
        painter.text(
            plot.center(),
            egui::Align2::CENTER_CENTER,
            "staff",
            egui::FontId::proportional(12.0),
            theme::TEXT_DIM(),
        );
    } else {
        // Quantize each frame to a semitone, but only switch after the new
        // note has held for a few frames; vibrato that crosses a boundary
        // must not produce a string of semitone flicker. With "natural
        // vibrato" enabled, smooth over a longer centered window and require a
        // wider deadband + more confirmation frames before switching notes.
        let frame_midi: Vec<Option<f32>> = (0..cols)
            .map(|i| voiced_hz(i).map(midi_from_hz))
            .collect();
        let mut runs: Vec<(usize, usize, i32, Option<usize>)> = crate::score::note_runs(
            &frame_midi,
            vibrato,
        )
        .into_iter()
        .map(|(start, end, note)| (start, end, note, None))
        .collect();
        if let Some(saved) = saved_runs {
            runs = saved
                .iter()
                .map(|&(start, end, note, index)| (start, end, note, Some(index)))
                .collect();
        }

        let acc = theme::ACCENT();
        let fill = egui::Color32::from_rgba_unmultiplied(acc.r(), acc.g(), acc.b(), 245);
        let band_h = (step_h * 0.78).clamp(2.5, 9.0);
        let label_font = egui::FontId::monospace(12.5);
        let label_h = 16.0_f32;
        let label_bg = egui::Color32::from_rgba_unmultiplied(
            theme::BG_PANEL().r(),
            theme::BG_PANEL().g(),
            theme::BG_PANEL().b(),
            225,
        );
        let mut last_label_x = [f32::NEG_INFINITY; 2];
        for (start, end, note, index) in runs.iter().filter(|r| r.1 > r.0 && (saved_runs.is_some() || r.1 - r.0 >= 2)) {
            let step = staff_step_in_key(*note as f32, key);
            let y = y_for_step(step);
            if y < plot.top() - 1.0 || y > plot.bottom() + 1.0 {
                continue;
            }
            let x0 = plot.left() + (*start as f32 / n as f32) * plot.width();
            let x1 = plot.left() + (*end as f32 / n as f32) * plot.width();
            let band = egui::Rect::from_min_max(
                egui::pos2(x0, y - band_h * 0.5),
                egui::pos2((x1 - 0.5).max(x0 + 1.0), y + band_h * 0.5),
            );
            painter.rect_filled(band, band_h * 0.5, fill);
            if index.is_some() && *index == selected_note {
                painter.rect_stroke(
                    band.expand(1.5),
                    band_h * 0.5,
                    egui::Stroke::new(1.6_f32, theme::TEXT_BRIGHT()),
                );
            }
            if labels_on {
                let name = if jianpu_active {
                    crate::engine::pitch::jianpu_degree(*note, key)
                } else {
                    spelled_note_name(*note, key)
                };
                let label_w = name.chars().count() as f32 * 7.6 + 6.0;
                let above_y = y - band_h * 0.5 - 2.0 - label_h;
                let below_y = y + band_h * 0.5 + 2.0;
                let can_above = above_y >= plot.top() + 1.0;
                let can_below = below_y + label_h <= plot.bottom() - 1.0;
                let mut lane = if can_above || !can_below { 0usize } else { 1usize };
                if x0 < last_label_x[lane] + 2.0 {
                    let other = 1 - lane;
                    let other_ok = if other == 0 { can_above } else { can_below };
                    if other_ok && x0 >= last_label_x[other] + 2.0 {
                        lane = other;
                    }
                }
                let label_x = x0.min(plot.right() - label_w).max(plot.left());
                let label_y = if lane == 0 { above_y } else { below_y };
                last_label_x[lane] = label_x + label_w;
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(label_x, label_y),
                        egui::vec2(label_w, label_h),
                    ),
                    2.0,
                    label_bg,
                );
                painter.text(
                    egui::pos2(label_x + 3.0, label_y + label_h * 0.5),
                    egui::Align2::LEFT_CENTER,
                    name,
                    label_font.clone(),
                    theme::TEXT_BRIGHT(),
                );
            } else if let Some(alter) = note_accidental(*note, key) {
                painter.text(
                    egui::pos2(x0 - 2.0, y),
                    egui::Align2::RIGHT_CENTER,
                    accidental_mark(alter),
                    egui::FontId::proportional((band_h * 1.35).clamp(7.0, 11.0)),
                    theme::TEXT_DIM(),
                );
            }
        }

        // Raw F0 over the snapped segments.
        let stroke = egui::Stroke::new(
            1.3_f32,
            egui::Color32::from_rgba_unmultiplied(acc.r(), acc.g(), acc.b(), 165),
        );
        let mut prev: Option<egui::Pos2> = None;
        for i in 0..cols {
            let Some(hz) = voiced_hz(i) else {
                prev = None;
                continue;
            };
            let step = staff_step_in_key(midi_from_hz(hz), key);
            let y = y_for_step(step);
            if y < plot.top() || y > plot.bottom() {
                prev = None;
                continue;
            }
            let x = plot.left() + (i as f32 + 0.5) / n as f32 * plot.width();
            let p = egui::pos2(x, y);
            if let Some(q) = prev {
                painter.line_segment([q, p], stroke);
            }
            prev = Some(p);
        }

        // Straightened note bars sit on top of the raw F0 curve and stay dark
        // enough to read against it.
        let bar = egui::Color32::from_rgba_unmultiplied(
            acc.r().saturating_sub(30),
            acc.g().saturating_sub(30),
            acc.b().saturating_sub(20),
            250,
        );
        for (start, end, note, _) in runs
            .iter()
            .filter(|r| r.1 > r.0 && (saved_runs.is_some() || r.1 - r.0 >= 2))
        {
            let step = staff_step_in_key(*note as f32, key);
            let y = y_for_step(step);
            if y < plot.top() - 1.0 || y > plot.bottom() + 1.0 {
                continue;
            }
            let x0 = plot.left() + (*start as f32 / n as f32) * plot.width();
            let x1 = plot.left() + (*end as f32 / n as f32) * plot.width();
            let band = egui::Rect::from_min_max(
                egui::pos2(x0, y - band_h * 0.55),
                egui::pos2((x1 - 0.5).max(x0 + 1.0), y + band_h * 0.55),
            );
            painter.rect_filled(band, 1.0, bar);
        }

        // Readout at the playhead, same wording as the pitch plot.
        let idx = ((progress.clamp(0.0, 1.0) * contour.cols as f32) as usize)
            .min(contour.cols - 1);
        if let Some(hz) = voiced_hz(idx) {
            painter.text(
                egui::pos2(plot.left() + 4.0, plot.top() + 4.0),
                egui::Align2::LEFT_TOP,
                pitch_readout_text(hz),
                viz_axis_font(),
                theme::TEXT_BRIGHT(),
            );
        }
    }

    let px = plot.left() + plot.width() * progress.clamp(0.0, 1.0);
    painter.vline(
        px,
        plot.y_range(),
        egui::Stroke::new(2.0_f32, theme::TEXT_BRIGHT()),
    );

    if lyric_on {
        if let Some(align) = align {
            let lyric_y = rect.bottom() - if show_pinyin_tone { 18.0 } else { 10.0 };
            let page_end = page_start + page_secs.max(0.05);
            for syllable in &align.syllables {
                let (start, end) = align.syllable_time(syllable);
                if end < page_start || start >= page_end {
                    continue;
                }
                let x = plot.left()
                    + ((start - page_start) / page_secs.max(0.05)) as f32 * plot.width();
                let x_end = plot.left()
                    + ((end.min(page_end) - page_start) / page_secs.max(0.05)) as f32
                        * plot.width();
                if start >= page_start {
                    painter.text(
                        egui::pos2(x, lyric_y),
                        egui::Align2::LEFT_CENTER,
                        &syllable.text,
                        egui::FontId::proportional(13.0),
                        theme::TEXT_BRIGHT(),
                    );
                }
                let hold_end = (x_end - 8.0).min(plot.right());
                if start >= page_start && end - start >= 0.55 && hold_end > x + 16.0 {
                    painter.hline(
                        (x + 14.0)..=hold_end,
                        lyric_y,
                        egui::Stroke::new(1.0_f32, theme::TEXT_DIM()),
                    );
                }
                if show_pinyin_tone {
                    painter.text(
                        egui::pos2(x, rect.bottom() - 6.0),
                        egui::Align2::LEFT_CENTER,
                        syllable.pinyin_tone(),
                        egui::FontId::proportional(10.0),
                        theme::TEXT_DIM(),
                    );
                }
            }
        }
    }
}

/// Dual-channel waveform envelope: top = L, bottom = R, with shared playhead.
fn draw_waveform_stereo(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    bins: &[crate::engine::player::WaveBin],
    progress: f32,
    inset_l: f32,
    inset_r: f32,
) {
    // Clip so R lane cannot be painted under / over the next panel.
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, theme::BG_PANEL());
    painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32, theme::BORDER()));

    let gap = 2.0_f32;
    let half = ((rect.height() - gap) * 0.5).floor().max(1.0);
    let plot_left = rect.left() + inset_l;
    let plot_right = rect.right() - inset_r;
    let l_rect = egui::Rect::from_min_max(
        egui::pos2(plot_left, rect.top()),
        egui::pos2(plot_right, rect.top() + half),
    );
    let r_rect = egui::Rect::from_min_max(
        egui::pos2(plot_left, rect.top() + half + gap),
        egui::pos2(plot_right, rect.top() + half + gap + half),
    );

    painter.text(
        egui::pos2(rect.left() + VIZ_EDGE_PAD, l_rect.center().y),
        egui::Align2::LEFT_CENTER,
        "L",
        egui::FontId::proportional(10.0),
        theme::TEXT_BRIGHT(),
    );
    painter.text(
        egui::pos2(rect.left() + VIZ_EDGE_PAD, r_rect.center().y),
        egui::Align2::LEFT_CENTER,
        "R",
        egui::FontId::proportional(10.0),
        theme::TEXT_BRIGHT(),
    );

    if bins.is_empty() {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "—",
            egui::FontId::proportional(12.0),
            theme::palette().text_dim,
        );
    } else {
        draw_channel_envelope(&painter, l_rect, bins, progress, true);
        draw_channel_envelope(&painter, r_rect, bins, progress, false);
    }

    painter.hline(
        rect.x_range(),
        rect.top() + half + gap * 0.5,
        egui::Stroke::new(1.0_f32, theme::BORDER()),
    );

    let px = plot_left + (plot_right - plot_left) * progress.clamp(0.0, 1.0);
    painter.vline(
        px,
        rect.y_range(),
        egui::Stroke::new(2.0_f32, theme::TEXT_BRIGHT()),
    );
}

/// Stacked L/R energy bars (top = L, bottom = R), fill left → right.
fn draw_vu_stacked(ui: &mut egui::Ui, rect: egui::Rect, peak_l: f32, peak_r: f32) {
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 1.0, theme::BG_PANEL());
    painter.rect_stroke(rect, 1.0, egui::Stroke::new(1.0_f32, theme::BORDER()));

    let gap = 2.0_f32;
    // Both lanes use the same height and must fit entirely inside `rect`.
    let bar_h = ((rect.height() - gap) * 0.5).floor().max(4.0);
    let l = peak_l.clamp(0.0, 1.0);
    let r = peak_r.clamp(0.0, 1.0);
    let label_w = 12.0_f32;
    let fill_left = rect.left() + label_w;
    let fill_w = (rect.width() - label_w - 4.0).max(1.0);

    let l_top = rect.top();
    let r_top = rect.top() + bar_h + gap;
    painter.text(
        egui::pos2(rect.left() + 2.0, l_top + bar_h * 0.5),
        egui::Align2::LEFT_CENTER,
        "L",
        egui::FontId::proportional(9.0),
        theme::TEXT_BRIGHT(),
    );
    painter.text(
        egui::pos2(rect.left() + 2.0, r_top + bar_h * 0.5),
        egui::Align2::LEFT_CENTER,
        "R",
        egui::FontId::proportional(9.0),
        theme::TEXT_BRIGHT(),
    );
    painter.rect_filled(
        egui::Rect::from_min_size(egui::pos2(fill_left, l_top), egui::vec2(fill_w * l, bar_h)),
        0.0,
        vu_color(l),
    );
    painter.rect_filled(
        egui::Rect::from_min_size(egui::pos2(fill_left, r_top), egui::vec2(fill_w * r, bar_h)),
        0.0,
        vu_color(r),
    );
}

fn vu_color(p: f32) -> egui::Color32 {
    if p > 0.9 {
        egui::Color32::from_rgb(220, 90, 70)
    } else if p > 0.7 {
        egui::Color32::from_rgb(220, 180, 70)
    } else {
        theme::ACCENT()
    }
}

#[allow(dead_code)]
fn shorten(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let t: String = s.chars().take(n.saturating_sub(1)).collect();
        format!("{t}…")
    }
}

fn paths_eq(a: &Path, b: &Path) -> bool {
    a == b || a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// True when laying out `text` at `size` would exceed `max_w` (playlist cell clip).
fn text_wider_than(ui: &egui::Ui, text: &str, size: f32, max_w: f32) -> bool {
    if max_w <= 1.0 || text.is_empty() {
        return false;
    }
    let font = egui::FontId::proportional(size);
    let w = ui.fonts(|f| {
        f.layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE)
            .size()
            .x
    });
    w > max_w
}

/// True when `ancestor` is a strict parent path of `descendant` (not equal).
fn path_is_strict_ancestor(ancestor: &Path, descendant: &Path) -> bool {
    if paths_eq(ancestor, descendant) {
        return false;
    }
    if descendant.starts_with(ancestor) {
        return true;
    }
    // Windows / mixed-case paths: compare lowercase string forms with separator boundary.
    let a = ancestor.to_string_lossy().to_ascii_lowercase();
    let d = descendant.to_string_lossy().to_ascii_lowercase();
    if !d.starts_with(a.as_str()) {
        return false;
    }
    d.as_bytes().get(a.len()).is_some_and(|&c| {
        c == b'\\' || c == b'/'
    })
}

fn resize_color_image(img: &egui::ColorImage, max_side: usize) -> egui::ColorImage {
    let w = img.width();
    let h = img.height();
    let scale = (max_side as f32 / w.max(h) as f32).min(1.0);
    if scale >= 0.999 {
        return img.clone();
    }
    let nw = ((w as f32) * scale).round().max(1.0) as usize;
    let nh = ((h as f32) * scale).round().max(1.0) as usize;
    let mut out = vec![egui::Color32::TRANSPARENT; nw * nh];
    for y in 0..nh {
        for x in 0..nw {
            let sx = x * w / nw;
            let sy = y * h / nh;
            out[y * nw + x] = img.pixels[sy * w + sx];
        }
    }
    egui::ColorImage {
        size: [nw, nh],
        pixels: out,
    }
}

/// Decode the instrumental, apply the current semitone shift, and write a WAV.
fn write_shifted_instrumental(src: &Path, dest: &Path, semitones: i32) -> Result<(), String> {
    let sr = crate::engine::decoder::probe_info(src)
        .map(|info| info.sample_rate)
        .filter(|rate| *rate > 0)
        .unwrap_or(44_100);
    let decoded = crate::engine::decoder::decode_file(src, sr).map_err(|e| format!("{e:#}"))?;
    let shifted = crate::engine::pitchshift::render_offline(&decoded.samples, semitones);
    separate::write_wav_pcm24(dest, &shifted, decoded.sample_rate)
}
