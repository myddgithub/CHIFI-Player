//! Offline vocal / instrumental stem separation (external command runner).
//!
//! The player never links an ML runtime. It runs a user-configurable command
//! (Demucs by default) in the background, caches the resulting stems under the
//! library data directory, and plays them as ordinary tracks. That keeps the
//! DSP / bit-perfect / DSD paths untouched and lets the visualisation switch to
//! a vocal-only source without any engine changes.
//!
//! Cache layout: `<data>/stems/<name>-<hash>/vocals.<ext>` and
//! `instrumental.<ext>` (Demucs calls the latter `no_vocals`). A `meta.json`
//! records what produced them so a later run can be recognised and reproduced.

use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_CMD: &str =
    "python -m demucs.separate --two-stems=vocals --filename \"{stem}.{ext}\" -n {model} -o \"{out}\" \"{in}\"";
pub const DEFAULT_MODEL: &str = "htdemucs";
/// Synthetic stem-cache path marker for one track of a single-file CUE album.
pub const CUE_MARK: &str = "|CUE|";

/// Models the UI offers. Used to repair a truncated/custom saved name.
pub const KNOWN_MODELS: &[&str] = &[
    "htdemucs",
    "htdemucs_ft",
    "htdemucs_6s",
    "mdx_extra",
    "mdx_extra_q",
];

/// Fix names like `htdemuc` (a truncated prefix from an older text field) by
/// snapping to the shortest known model that starts with the given text.
/// Unrelated custom names are kept so power users can still use other models.
pub fn normalize_model(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return DEFAULT_MODEL.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(exact) = KNOWN_MODELS.iter().find(|m| **m == lower) {
        return (*exact).to_string();
    }
    let mut matches: Vec<&str> = KNOWN_MODELS
        .iter()
        .copied()
        .filter(|m| m.starts_with(&lower))
        .collect();
    matches.sort_by_key(|m| m.len());
    if let Some(first) = matches.first() {
        return (*first).to_string();
    }
    trimmed.to_string()
}

/// Extensions we accept for cached / sidecar stems, best first.
const AUDIO_EXTS: &[&str] = &["wav", "flac", "aiff", "mp3", "m4a", "aac"];

/// Which source is currently being played.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StemKind {
    #[default]
    Original,
    Vocals,
    Instrumental,
}

impl StemKind {
    pub fn key(self) -> &'static str {
        match self {
            StemKind::Original => "sep_original",
            StemKind::Vocals => "sep_vocals",
            StemKind::Instrumental => "sep_instrumental",
        }
    }
}

/// Persisted separation preferences.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SepSettings {
    /// Shell command with `{in}`, `{out}`, `{model}` placeholders.
    #[serde(default = "default_cmd")]
    pub cmd: String,
    #[serde(default = "default_model")]
    pub model: String,
    /// Also look for `<name>.vocals.wav` next to the source file.
    #[serde(default = "default_true")]
    pub sidecar: bool,
    /// Mix the original high band into the vocal stem for playback.
    #[serde(default)]
    pub keep_hf: bool,
    /// Crossover of that mix, Hz.
    #[serde(default = "default_hf_cutoff")]
    pub hf_cutoff_hz: f32,
    /// Gain of the high band (1.0 = original level).
    #[serde(default = "default_hf_amount")]
    pub hf_amount: f32,
}

fn default_hf_cutoff() -> f32 {
    8000.0
}

fn default_hf_amount() -> f32 {
    1.0
}

fn default_cmd() -> String {
    default_command()
}

/// Python from the app-local venv (`%APPDATA%\HiFiPlayer\venv`), if one exists.
/// `install-demucs.ps1` creates it so the player works without touching the
/// user's global Python.
pub fn venv_python() -> Option<PathBuf> {
    let dir = crate::persist::data_dir().join("venv");
    let python = venv_python_at(&dir);
    python.is_file().then_some(python)
}

pub(crate) fn venv_python_at(venv: &Path) -> PathBuf {
    #[cfg(windows)]
    let python = venv.join("Scripts").join("python.exe");
    #[cfg(not(windows))]
    let python = venv.join("bin").join("python");
    python
}

/// True when the app-local venv exists *and* actually contains Demucs.
pub fn env_ready() -> bool {
    let venv = crate::persist::data_dir().join("venv");
    venv_python_at(&venv).is_file() && demucs_installed(&venv)
}

fn demucs_installed(venv: &Path) -> bool {
    if venv.join("Lib").join("site-packages").join("demucs").is_dir() {
        return true;
    }
    if let Ok(entries) = fs::read_dir(venv.join("lib")) {
        for entry in entries.flatten() {
            if entry.path().join("site-packages").join("demucs").is_dir() {
                return true;
            }
        }
    }
    false
}

/// NVIDIA GPU present? Used to default the CUDA checkbox in the installer.
pub fn has_nvidia() -> bool {
    let mut cmd = Command::new("nvidia-smi");
    cmd.arg("-L").stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// Default template: prefer the app-local venv, fall back to `python` on PATH.
pub fn default_command() -> String {
    match venv_python() {
        Some(python) => format!(
            "\"{}\" -m demucs.separate --two-stems=vocals --filename \"{{stem}}.{{ext}}\" -n {{model}} -o \"{{out}}\" \"{{in}}\"",
            python.display()
        ),
        None => DEFAULT_CMD.to_string(),
    }
}

fn default_model() -> String {
    DEFAULT_MODEL.to_string()
}

fn default_true() -> bool {
    true
}

impl Default for SepSettings {
    fn default() -> Self {
        Self {
            cmd: default_cmd(),
            model: default_model(),
            sidecar: true,
            keep_hf: false,
            hf_cutoff_hz: default_hf_cutoff(),
            hf_amount: default_hf_amount(),
        }
    }
}

/// A usable set of stems for one source track.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StemSet {
    pub vocals: Option<PathBuf>,
    pub instrumental: Option<PathBuf>,
    pub dir: PathBuf,
}

impl StemSet {
    pub fn any(&self) -> bool {
        self.vocals.is_some() || self.instrumental.is_some()
    }

    pub fn path(&self, kind: StemKind) -> Option<&Path> {
        match kind {
            StemKind::Original => None,
            StemKind::Vocals => self.vocals.as_deref(),
            StemKind::Instrumental => self.instrumental.as_deref(),
        }
    }
}

/// One inference job running in a worker thread.
/// What the separator is doing right now: pulling model weights (first use of
/// a model) or actually separating audio.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SepPhase {
    Download,
    Separate,
}

pub struct RunningSep {
    pub source: PathBuf,
    pub started: Instant,
    pub progress: f32,
    pub phase: SepPhase,
    pub download_pct: f32,
    pub last_line: String,
    pub log_path: PathBuf,
    child: Arc<Mutex<Option<std::process::Child>>>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<SepEvent>,
    finished: Option<Result<StemSet, String>>,
    /// The worker already reported a result; Drop must not try to kill it.
    completed: bool,
}

enum SepEvent {
    Line(String),
    Progress(f32),
    Download(f32),
    Done(Result<StemSet, String>),
}

impl RunningSep {
    /// Drain pending events. Returns the final result exactly once, after the
    /// worker thread has exited.
    pub fn poll(&mut self) -> Option<Result<StemSet, String>> {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                SepEvent::Line(line) => {
                    if !line.trim().is_empty() {
                        self.last_line = line;
                    }
                }
                SepEvent::Progress(p) => {
                    self.phase = SepPhase::Separate;
                    self.progress = p;
                }
                SepEvent::Download(p) => {
                    self.phase = SepPhase::Download;
                    self.download_pct = p;
                }
                SepEvent::Done(res) => self.finished = Some(res),
            }
        }
        let done = self.finished.take();
        if done.is_some() {
            self.completed = true;
        }
        done
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let mut guard = self.child.lock().unwrap();
        if let Some(child) = guard.as_mut() {
            #[cfg(windows)]
            {
                // `cmd /C` starts python as a child; kill the whole tree.
                let pid = child.id().to_string();
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid, "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

impl Drop for RunningSep {
    fn drop(&mut self) {
        // Closing the window (or leaving the view) must not leave Demucs running.
        if !self.completed {
            self.cancel();
        }
    }
}

/// One-click installer for the app-local Demucs environment (venv + Demucs,
/// optionally CUDA PyTorch). Runs entirely in a worker thread.
pub struct Installer {
    pub started: Instant,
    /// 0 = create venv, 1 = install Demucs, 2 = install CUDA PyTorch.
    pub step: u8,
    pub last_line: String,
    child: Arc<Mutex<Option<std::process::Child>>>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<InstallEvent>,
    done: Option<Result<(), String>>,
    completed: bool,
}

enum InstallEvent {
    Step(u8),
    Line(String),
    Done(Result<(), String>),
}

impl Installer {
    /// Drain events; returns the final result once.
    pub fn poll(&mut self) -> Option<Result<(), String>> {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                InstallEvent::Step(s) => {
                    self.step = s;
                    self.last_line.clear();
                }
                InstallEvent::Line(l) => {
                    if !l.trim().is_empty() {
                        self.last_line = l;
                    }
                }
                InstallEvent::Done(res) => self.done = Some(res),
            }
        }
        let done = self.done.take();
        if done.is_some() {
            self.completed = true;
        }
        done
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let mut guard = self.child.lock().unwrap();
        if let Some(child) = guard.as_mut() {
            #[cfg(windows)]
            {
                let pid = child.id().to_string();
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid, "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

impl Drop for Installer {
    fn drop(&mut self) {
        if !self.completed {
            self.cancel();
        }
    }
}

/// Start the environment installer. `gpu` also installs CUDA PyTorch.
pub fn install(gpu: bool) -> Result<Installer, String> {
    let venv = crate::persist::data_dir().join("venv");
    let (tx, rx) = channel();
    let slot: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let slot = slot.clone();
        let cancel = cancel.clone();
        std::thread::Builder::new()
            .name("hifi-install".into())
            .spawn(move || {
                let res = install_steps(&venv, gpu, &slot, &cancel, &tx);
                let _ = tx.send(InstallEvent::Done(res));
            })
            .map_err(|e| format!("spawn installer: {e}"))?;
    }
    Ok(Installer {
        started: Instant::now(),
        step: 0,
        last_line: String::new(),
        child: slot,
        cancel,
        rx,
        done: None,
        completed: false,
    })
}

fn install_steps(
    venv: &Path,
    gpu: bool,
    slot: &Arc<Mutex<Option<std::process::Child>>>,
    cancel: &Arc<AtomicBool>,
    tx: &Sender<InstallEvent>,
) -> Result<(), String> {
    let python = system_python()?;
    let _ = tx.send(InstallEvent::Step(0));
    let mut cmd = hidden(Command::new(&python));
    cmd.args(["-m", "venv", "--system-site-packages"]).arg(venv);
    run_step(cmd, slot, cancel, tx)?;

    let py = venv_python_at(venv);
    if !py.is_file() {
        return Err("venv 创建失败：找不到 python".into());
    }
    let _ = tx.send(InstallEvent::Step(1));
    let mut cmd = hidden(Command::new(&py));
    cmd.args([
        "-m",
        "pip",
        "install",
        "-U",
        "--disable-pip-version-check",
        "demucs",
    ]);
    run_step(cmd, slot, cancel, tx)?;

    if gpu {
        let _ = tx.send(InstallEvent::Step(2));
        let mut cmd = hidden(Command::new(&py));
        cmd.args([
            "-m",
            "pip",
            "install",
            "--disable-pip-version-check",
            "--index-url",
            "https://download.pytorch.org/whl/cu121",
            "torch",
        ]);
        run_step(cmd, slot, cancel, tx)?;
    }
    Ok(())
}

pub(crate) fn hidden(#[allow(unused_mut)] mut cmd: Command) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// Find a Python 3 that can create a venv. A Finder-launched macOS app does not
/// inherit the shell PATH, so check the usual Homebrew/system locations too.
pub(crate) fn system_python() -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        candidates.push(PathBuf::from("python"));
        candidates.push(PathBuf::from("py"));
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/opt/homebrew/bin/python3"));
        candidates.push(PathBuf::from("/usr/local/bin/python3"));
        candidates.push(PathBuf::from("/usr/bin/python3"));
        candidates.push(PathBuf::from("python3"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        candidates.push(PathBuf::from("python3"));
        candidates.push(PathBuf::from("python"));
    }
    for cand in candidates {
        let mut cmd = hidden(Command::new(&cand));
        cmd.arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if cmd.status().map(|s| s.success()).unwrap_or(false) {
            return Ok(cand);
        }
    }
    Err("Python 3 not found; install Python 3.10+ (macOS: brew install python3)".into())
}

fn run_step(
    mut cmd: Command,
    slot: &Arc<Mutex<Option<std::process::Child>>>,
    cancel: &Arc<AtomicBool>,
    tx: &Sender<InstallEvent>,
) -> Result<(), String> {
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法启动安装命令: {e}"))?;
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump_install(out, tx));
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        std::thread::spawn(move || pump_install(err, tx));
    }
    *slot.lock().unwrap() = Some(child);

    let mut cancelled = false;
    loop {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
        }
        let status = {
            let mut guard = slot.lock().unwrap();
            let Some(child) = guard.as_mut() else {
                break;
            };
            child.try_wait().map_err(|e| format!("wait: {e}"))?
        };
        if let Some(status) = status {
            *slot.lock().unwrap() = None;
            if cancelled {
                return Err("已取消安装".into());
            }
            if !status.success() {
                return Err(format!("安装命令失败（{status}）"));
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    Ok(())
}

fn pump_install<R: Read>(mut reader: R, tx: Sender<InstallEvent>) {
    let mut buf = [0u8; 8192];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if b == b'\r' || b == b'\n' {
                        let text = String::from_utf8_lossy(&pending).trim().to_string();
                        if !text.is_empty() {
                            let _ = tx.send(InstallEvent::Line(text));
                        }
                        pending.clear();
                    } else {
                        pending.push(b);
                    }
                }
            }
        }
    }
}

/// True for DSD sources (DSF/DFF and SACD virtual paths): Demucs cannot read
/// them, so the app converts to PCM first.
pub fn is_dsd(path: &Path) -> bool {
    if path.to_string_lossy().contains("|SACD|") {
        return true;
    }
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("dsf") | Some("dff") | Some("dsdiff")
    )
}

pub fn cache_root() -> PathBuf {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(resolve_root).clone()
}

/// Prefer `%APPDATA%\HiFiPlayer\stems`; if that is not writable (security
/// software or a locked profile), fall back to LocalAppData and then TEMP so
/// separation still works instead of failing with "access denied".
fn resolve_root() -> PathBuf {
    let mut candidates = vec![crate::persist::data_dir().join("stems")];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("HiFiPlayer").join("stems"));
    }
    candidates.push(std::env::temp_dir().join("chifi-stems"));
    for dir in &candidates {
        if writable_dir(dir) {
            return dir.clone();
        }
    }
    candidates.remove(0)
}

fn writable_dir(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-probe");
    match fs::write(&probe, b"x") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Append one line to `%TEMP%\chifi-separate-error.log`. The status bar is easy
/// to miss, and the app data directory itself may be unwritable.
pub fn log_error(msg: &str) {
    let path = std::env::temp_dir().join("chifi-separate-error.log");
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{stamp}] {msg}");
    }
}

/// Stable, human-readable cache key: file name plus a short hash of the
/// absolute path, size and mtime. Editing or replacing the source invalidates it.
pub fn track_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    let (abs, meta_path, suffix) = if let Some((base, suffix)) = text.rsplit_once(CUE_MARK) {
        let base = PathBuf::from(base);
        let abs = fs::canonicalize(&base).unwrap_or_else(|_| base.clone());
        (abs, base, Some(suffix.to_string()))
    } else {
        let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        (abs, path.to_path_buf(), None)
    };
    let mut h = DefaultHasher::new();
    abs.hash(&mut h);
    if let Some(suffix) = &suffix {
        suffix.hash(&mut h);
    }
    if let Ok(meta) = fs::metadata(&meta_path) {
        meta.len().hash(&mut h);
        if let Ok(modified) = meta.modified() {
            if let Ok(d) = modified.duration_since(UNIX_EPOCH) {
                d.as_secs().hash(&mut h);
            }
        }
    }
    let name: String = abs
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "track".into())
        .chars()
        .map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .take(48)
        .collect();
    format!("{name}-{:08x}", (h.finish() & 0xffff_ffff) as u32)
}

/// Cache identity for one CUE track. The audio itself is still opened through
/// `image`; the range and CUE sheet make the stem cache per track.
pub fn cue_source_path(
    image: &Path,
    cue_path: Option<&Path>,
    track_number: u32,
    start_secs: f64,
    end_secs: Option<f64>,
) -> PathBuf {
    let cue = cue_path
        .map(crate::m3u::path_key)
        .unwrap_or_default();
    let end = end_secs
        .map(|end| format!("{end:.3}"))
        .unwrap_or_else(|| "end".into());
    PathBuf::from(format!(
        "{}{}{}|{}|{:.3}|{}",
        image.to_string_lossy(),
        CUE_MARK,
        cue,
        track_number,
        start_secs,
        end
    ))
}

pub fn cache_dir(path: &Path) -> PathBuf {
    cache_root().join(track_key(path))
}

/// Look for stems: first our cache, then (optionally) sidecar files next to the
/// source. Returns `None` when neither stem exists.
pub fn find_stems(path: &Path, sidecar: bool) -> Option<StemSet> {
    let dir = cache_dir(path);
    if let Some(set) = find_in_dir(&dir) {
        return Some(set);
    }
    let virtual_source = path.to_string_lossy();
    if !sidecar
        || virtual_source.contains(CUE_MARK)
        || virtual_source.contains("|SACD|")
    {
        return None;
    }
    let parent = path.parent()?;
    let base = path.file_stem()?.to_string_lossy().into_owned();
    let mut set = StemSet {
        dir: parent.to_path_buf(),
        ..Default::default()
    };
    for ext in AUDIO_EXTS {
        let vocals = parent.join(format!("{base}.vocals.{ext}"));
        if vocals.is_file() {
            set.vocals.get_or_insert(vocals);
        }
        let instrumental = parent.join(format!("{base}.instrumental.{ext}"));
        if instrumental.is_file() {
            set.instrumental.get_or_insert(instrumental);
        }
        let no_vocals = parent.join(format!("{base}.no_vocals.{ext}"));
        if no_vocals.is_file() {
            set.instrumental.get_or_insert(no_vocals);
        }
    }
    if set.any() {
        Some(set)
    } else {
        None
    }
}

/// Find `vocals.*` / `no_vocals.*` / `instrumental.*` in one directory (flat).
pub fn find_in_dir(dir: &Path) -> Option<StemSet> {
    if !dir.is_dir() {
        return None;
    }
    let mut set = StemSet {
        dir: dir.to_path_buf(),
        ..Default::default()
    };
    for ext in AUDIO_EXTS {
        let vocals = dir.join(format!("vocals.{ext}"));
        if vocals.is_file() {
            set.vocals.get_or_insert(vocals);
        }
        let instrumental = dir.join(format!("instrumental.{ext}"));
        if instrumental.is_file() {
            set.instrumental.get_or_insert(instrumental);
        }
        let no_vocals = dir.join(format!("no_vocals.{ext}"));
        if no_vocals.is_file() {
            set.instrumental.get_or_insert(no_vocals);
        }
    }
    if set.any() {
        Some(set)
    } else {
        None
    }
}

/// Substitute placeholders. Paths are quoted unless the template already has
/// them in quotes; double quoting (`""C:\x""`) makes `cmd /C` fail.
pub fn expand(template: &str, source: &Path, out_dir: &Path, model: &str) -> String {
    let s = replace_path(template, "{in}", source);
    let s = replace_path(&s, "{out}", out_dir);
    s.replace("{model}", model)
}

/// Demucs normally creates `<out>/<model>/<track name>/vocals.wav`. On Windows
/// a track name ending in a space or dot (common in sloppy filenames such as
/// `02 - Song .flac`) makes the intermediate directory name invalid: mkdir
/// strips the trailing character while the later open uses it, so Demucs
/// crashes at the very end with FileNotFoundError. Force a flat output layout
/// (`<out>/<model>/vocals.wav`) instead of relying on the track name.
pub fn demucs_safe_command(template: &str) -> String {
    if template.contains("--filename") {
        return template.to_string();
    }
    const MARKER: &str = "demucs.separate";
    let Some(pos) = template.find(MARKER) else {
        return template.to_string();
    };
    let end = pos + MARKER.len();
    let mut out = String::with_capacity(template.len() + 32);
    out.push_str(&template[..end]);
    out.push_str(" --filename \"{stem}.{ext}\"");
    out.push_str(&template[end..]);
    out
}

fn replace_path(template: &str, placeholder: &str, path: &Path) -> String {
    let mut out = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(pos) = rest.find(placeholder) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + placeholder.len()..];
        let already_quoted = out.ends_with('"') && after.starts_with('"');
        let text = path.to_string_lossy();
        if already_quoted {
            out.push_str(&text);
        } else if text.chars().any(char::is_whitespace) {
            out.push('"');
            out.push_str(&text);
            out.push('"');
        } else {
            // No spaces: leave it bare. A quoted first token confuses `cmd /C`.
            out.push_str(&text);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Start a separation job. `source` is the logical track (used for the cache
/// key and metadata); `input` is the file the separator reads, which differs
/// for DSD sources (the app converts those to a temporary PCM wav).
pub fn start_with_input(
    source: &Path,
    input: &Path,
    settings: &SepSettings,
) -> Result<RunningSep, String> {
    if !input.is_file() {
        return Err(format!("source not found: {}", input.display()));
    }
    if !settings.cmd.contains("{in}") {
        return Err("command template is missing {in}".into());
    }
    let dir = cache_dir(source);
    let work = dir.join("work");
    // Clear leftovers from a previous failed/partial run so a new model cannot
    // pick up stale stems from an older attempt.
    if work.exists() {
        fs::remove_dir_all(&work).map_err(|e| format!("clear {}: {e}", work.display()))?;
    }
    fs::create_dir_all(&work).map_err(|e| format!("create {}: {e}", work.display()))?;
    let log_path = dir.join("separate.log");
    let template = demucs_safe_command(&settings.cmd);
    let model = settings.model.clone();
    let src = input.to_path_buf();
    let out = work.clone();

    let child_slot: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();

    {
        let child_slot = child_slot.clone();
        let cancel = cancel.clone();
        let log_path = log_path.clone();
        let source = source.to_path_buf();
        std::thread::Builder::new()
            .name("hifi-separate".into())
            .spawn(move || {
                let line = expand(&template, &src, &out, &model);
                let result = run_job(&line, &log_path, &child_slot, &cancel, &tx, &source, &out);
                let _ = tx.send(SepEvent::Done(result));
            })
            .map_err(|e| format!("spawn worker: {e}"))?;
    }

    Ok(RunningSep {
        source: source.to_path_buf(),
        started: Instant::now(),
        progress: 0.0,
        phase: SepPhase::Separate,
        download_pct: 0.0,
        last_line: String::new(),
        log_path,
        child: child_slot,
        cancel,
        rx,
        finished: None,
        completed: false,
    })
}

/// Separate a file directly (no DSD conversion).
pub fn start(source: &Path, settings: &SepSettings) -> Result<RunningSep, String> {
    start_with_input(source, source, settings)
}

/// Write interleaved stereo f32 as a 16-bit PCM wav (input for the separator).
pub fn write_wav_pcm16(path: &Path, samples: &[f32], sr: u32) -> Result<(), String> {
    use std::io::BufWriter;
    let file = fs::File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut w = BufWriter::new(file);
    let data_len = (samples.len() * 2) as u32;
    let mut write = || -> std::io::Result<()> {
        w.write_all(b"RIFF")?;
        w.write_all(&(36 + data_len).to_le_bytes())?;
        w.write_all(b"WAVEfmt ")?;
        w.write_all(&16u32.to_le_bytes())?;
        w.write_all(&1u16.to_le_bytes())?;
        w.write_all(&2u16.to_le_bytes())?;
        w.write_all(&sr.to_le_bytes())?;
        w.write_all(&(sr * 4).to_le_bytes())?;
        w.write_all(&4u16.to_le_bytes())?;
        w.write_all(&16u16.to_le_bytes())?;
        w.write_all(b"data")?;
        w.write_all(&data_len.to_le_bytes())?;
        for s in samples {
            let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
            w.write_all(&v.to_le_bytes())?;
        }
        w.flush()
    };
    write().map_err(|e| format!("write {}: {e}", path.display()))
}

/// Write interleaved stereo f32 as a 24-bit PCM wav.
pub fn write_wav_pcm24(path: &Path, samples: &[f32], sr: u32) -> Result<(), String> {
    use std::io::BufWriter;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let file = fs::File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut w = BufWriter::new(file);
    let data_len = (samples.len() * 3) as u32;
    let mut write = || -> std::io::Result<()> {
        w.write_all(b"RIFF")?;
        w.write_all(&(36 + data_len).to_le_bytes())?;
        w.write_all(b"WAVEfmt ")?;
        w.write_all(&16u32.to_le_bytes())?;
        w.write_all(&1u16.to_le_bytes())?;
        w.write_all(&2u16.to_le_bytes())?;
        w.write_all(&sr.to_le_bytes())?;
        w.write_all(&(sr * 6).to_le_bytes())?;
        w.write_all(&6u16.to_le_bytes())?;
        w.write_all(&24u16.to_le_bytes())?;
        w.write_all(b"data")?;
        w.write_all(&data_len.to_le_bytes())?;
        for s in samples {
            let v = (s.clamp(-1.0, 1.0) * 8_388_607.0) as i32;
            let b = v.to_le_bytes();
            w.write_all(&b[..3])?;
        }
        w.flush()
    };
    write().map_err(|e| format!("write {}: {e}", path.display()))
}

fn run_job(
    line: &str,
    log_path: &Path,
    child_slot: &Arc<Mutex<Option<std::process::Child>>>,
    cancel: &Arc<AtomicBool>,
    tx: &Sender<SepEvent>,
    source: &Path,
    out: &Path,
) -> Result<StemSet, String> {
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .ok()
        .map(|f| Arc::new(Mutex::new(f)));
    if let Some(f) = &log {
        let _ = writeln!(f.lock().unwrap(), "\n=== {} ===", line);
    }

    let mut cmd = shell(line);
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| {
        format!(
            "cannot start command: {e}\n\
             Install Demucs (`pip install -U demucs`) or set the command template."
        )
    })?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    *child_slot.lock().unwrap() = Some(child);

    if let Some(out) = stdout {
        let tx = tx.clone();
        let log = log.clone();
        std::thread::spawn(move || pump(out, tx, log));
    }
    if let Some(err) = stderr {
        let tx = tx.clone();
        let log = log.clone();
        std::thread::spawn(move || pump(err, tx, log));
    }

    // Poll instead of blocking in `wait` so Cancel can kill the child.
    let mut cancelled = false;
    loop {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
        }
        let status = {
            let mut slot = child_slot.lock().unwrap();
            let Some(child) = slot.as_mut() else {
                break;
            };
            child.try_wait().map_err(|e| format!("wait: {e}"))?
        };
        if let Some(status) = status {
            *child_slot.lock().unwrap() = None;
            if cancelled {
                return Err("cancelled".into());
            }
            if !status.success() {
                let tail = log_tail(log_path, 2);
                return Err(if tail.is_empty() {
                    format!("separation failed (exit {status}); see {}", log_path.display())
                } else {
                    format!("separation failed (exit {status}): {tail}")
                });
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(80));
    }

    let stems = collect_stems(out, &cache_dir(source))?;
    write_meta(source, &stems, log_path)?;
    let _ = fs::remove_dir_all(out);
    Ok(stems)
}

/// Last few non-empty log lines, for a one-line failure message.
fn log_tail(path: &Path, lines: usize) -> String {
    let Ok(text) = fs::read_to_string(path) else {
        return String::new();
    };
    let all: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = all.len().saturating_sub(lines);
    let mut out = all[start..].join(" | ");
    let count = out.chars().count();
    if count > 240 {
        out = out.chars().skip(count - 240).collect();
    }
    out
}

fn shell(line: &str) -> Command {    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.arg("/C");
        // CREATE_NO_WINDOW: without this every separation flashes a black
        // console window (the app itself is a GUI subsystem binary).
        c.creation_flags(0x0800_0000);
        // cmd's /C quote rule: when the command starts with a quoted program,
        // wrap the whole line in one more pair of quotes.
        if line.trim_start().starts_with('"') {
            c.raw_arg(format!("\"{line}\""));
        } else {
            c.raw_arg(line);
        }
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("sh");
        c.arg("-c").arg(line);
        c
    }
}

fn pump<R: Read>(mut reader: R, tx: Sender<SepEvent>, log: Option<Arc<Mutex<fs::File>>>) {
    // tqdm redraws with '\r' and never ends the line until the track finishes,
    // so read raw bytes and split on both separators.
    let mut buf = [0u8; 8192];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if b == b'\r' || b == b'\n' {
                        emit_line(&pending, &tx, &log);
                        pending.clear();
                    } else {
                        pending.push(b);
                    }
                }
            }
        }
    }
    emit_line(&pending, &tx, &log);
}

fn emit_line(pending: &[u8], tx: &Sender<SepEvent>, log: &Option<Arc<Mutex<fs::File>>>) {
    let text = String::from_utf8_lossy(pending).trim().to_string();
    if text.is_empty() {
        return;
    }
    if let Some(f) = log {
        let _ = writeln!(f.lock().unwrap(), "{text}");
    }
    if let Some(p) = parse_percent(&text) {
        if is_download_line(&text) {
            let _ = tx.send(SepEvent::Download(p));
        } else {
            let _ = tx.send(SepEvent::Progress(p));
        }
    }
    let _ = tx.send(SepEvent::Line(text));
}

/// tqdm also reports HuggingFace model downloads; those must not be shown as
/// separation progress. They carry a transfer rate (B/s) or a weight file name.
pub fn is_download_line(line: &str) -> bool {
    line.contains("B/s")
        || line.contains("safetensors")
        || line.contains(".yaml")
        || line.contains("huggingface")
}

/// Pull the last `NN%` out of a tqdm / progress line.
pub fn parse_percent(line: &str) -> Option<f32> {
    let bytes = line.as_bytes();
    let mut best: Option<f32> = None;
    for (i, b) in bytes.iter().enumerate() {
        if *b != b'%' {
            continue;
        }
        let mut j = i;
        while j > 0 && bytes[j - 1].is_ascii_digit() {
            j -= 1;
        }
        if j == i {
            continue;
        }
        if let Ok(v) = line[j..i].parse::<f32>() {
            if v <= 100.0 {
                best = Some(v);
            }
        }
    }
    best
}

/// Move the newest `vocals.*` / `no_vocals.*` found under `work` into `dest`.
fn collect_stems(work: &Path, dest: &Path) -> Result<StemSet, String> {
    fs::create_dir_all(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
    let mut vocals: Option<PathBuf> = None;
    let mut instrumental: Option<PathBuf> = None;

    let mut stack = vec![work.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()) else {
                continue;
            };
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !AUDIO_EXTS.contains(&ext.as_str()) {
                continue;
            }
            if stem == "vocals" {
                vocals.get_or_insert(path);
            } else if stem == "no_vocals" || stem == "instrumental" {
                instrumental.get_or_insert(path);
            }
        }
    }

    let vocals = vocals
        .map(|p| copy_into(&p, dest, "vocals"))
        .transpose()?;
    let instrumental = instrumental
        .map(|p| copy_into(&p, dest, "instrumental"))
        .transpose()?;

    if vocals.is_none() && instrumental.is_none() {
        return Err("separation finished but produced no vocals/no_vocals files".into());
    }
    Ok(StemSet {
        vocals,
        instrumental,
        dir: dest.to_path_buf(),
    })
}

fn copy_into(src: &Path, dest: &Path, name: &str) -> Result<PathBuf, String> {
    let ext = src
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| "wav".into());
    let dst = dest.join(format!("{name}.{ext}"));
    fs::copy(src, &dst).map_err(|e| format!("copy {}: {e}", src.display()))?;
    Ok(dst)
}

fn write_meta(source: &Path, stems: &StemSet, log_path: &Path) -> Result<(), String> {
    let meta = serde_json::json!({
        "source": source.to_string_lossy(),
        "source_bytes": fs::metadata(source).map(|m| m.len()).unwrap_or(0),
        "source_mtime": fs::metadata(source)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
        "tool": "demucs/external",
        "created": SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        "vocals": stems.vocals.as_ref().map(|p| p.to_string_lossy().to_string()),
        "instrumental": stems.instrumental.as_ref().map(|p| p.to_string_lossy().to_string()),
        "log": log_path.to_string_lossy(),
    });
    let path = stems.dir.join("meta.json");
    let text = serde_json::to_string_pretty(&meta).unwrap_or_default();
    fs::write(&path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Copy a stem out for analysis (e.g. Praat). Returns the written path.
pub fn export_copy(src: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    let name = src.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "vocals.wav".into());
    let dest = dest_dir.join(name);
    fs::copy(src, &dest).map_err(|e| format!("copy to {}: {e}", dest.display()))?;
    Ok(dest)
}

/// Copy a stem to an explicit destination (the caller picks a corpus-friendly name).
pub fn export_to(src: &Path, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    fs::copy(src, dest)
        .map(|_| ())
        .map_err(|e| format!("copy to {}: {e}", dest.display()))
}

/// One RBJ high-pass biquad (Butterworth Q) for the high-band blend.
struct HighPass {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl HighPass {
    fn new(sr: f32, f0: f32) -> Self {
        let w = 2.0 * std::f32::consts::PI * f0.clamp(100.0, sr * 0.45) / sr;
        let (sin_w, cos_w) = w.sin_cos();
        let alpha = sin_w / (2.0 * 0.707_106_78);
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 + cos_w) / 2.0 / a0,
            b1: -(1.0 + cos_w) / a0,
            b2: (1.0 + cos_w) / 2.0 / a0,
            a1: -2.0 * cos_w / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Decode just one CUE track range at 44.1 kHz. PCM images are streamed with
/// seek so a 60-minute image is not decoded in full; DSD and exotic containers
/// fall back to a full decode and slice.
pub fn decode_range_44k(
    source: &Path,
    start_secs: f64,
    end_secs: Option<f64>,
) -> Result<crate::engine::decoder::DecodedTrack, String> {
    const SR: u32 = 44_100;
    let start = start_secs.max(0.0);
    let end = end_secs.map(|end| end.max(start));
    if !is_dsd(source) {
        if let Ok(mut stream) =
            crate::engine::decoder::PcmStream::open(source, SR)
        {
            stream
                .seek(start)
                .map_err(|e| format!("seek {}: {e:#}", source.display()))?;
            let target = end.map(|end| ((end - start).max(0.0) * SR as f64).round() as usize);
            let mut samples = Vec::new();
            let mut decoded_frames = 0usize;
            while target.map_or(true, |target| decoded_frames < target) {
                let want = target
                    .map(|target| (target - decoded_frames).min(8192))
                    .unwrap_or(8192);
                match stream.pull(want) {
                    Ok(chunk) if chunk.is_empty() => break,
                    Ok(chunk) => {
                        decoded_frames += chunk.len() / 2;
                        samples.extend_from_slice(&chunk);
                    }
                    Err(e) => return Err(format!("decode {}: {e:#}", source.display())),
                }
            }
            if let Some(target) = target {
                samples.truncate(target.min(decoded_frames) * 2);
            }
            if !samples.is_empty() {
                let frames = samples.len() / 2;
                return Ok(crate::engine::decoder::DecodedTrack {
                    sample_rate: stream.sample_rate(),
                    channels: 2,
                    duration_secs: frames as f64 / SR as f64,
                    samples,
                });
            }
        }
    }
    let full = crate::engine::decoder::decode_file(source, SR)
        .map_err(|e| format!("decode {}: {e:#}", source.display()))?;
    let sr = full.sample_rate.max(1) as f64;
    let full_frames = full.samples.len() / 2;
    let start_frame = ((start * sr).floor() as usize).min(full_frames);
    let end_frame = end
        .map(|end| ((end * sr).ceil() as usize).min(full_frames))
        .unwrap_or(full_frames)
        .max(start_frame);
    let samples = full.samples[start_frame * 2..end_frame * 2].to_vec();
    if samples.is_empty() {
        return Err("empty CUE track range".into());
    }
    let frames = samples.len() / 2;
    Ok(crate::engine::decoder::DecodedTrack {
        sample_rate: SR,
        channels: 2,
        duration_secs: frames as f64 / SR as f64,
        samples,
    })
}

/// Build `vocals_hf.wav`: the vocal stem plus the original's content above
/// `cutoff_hz`. Above the crossover this is essentially the original, so
/// accompaniment high frequencies come back as well.
pub fn make_vocals_hf(
    source: &Path,
    start_secs: Option<f64>,
    end_secs: Option<f64>,
    vocals_wav: &Path,
    out: &Path,
    cutoff_hz: f32,
    amount: f32,
) -> Result<(), String> {
    let orig = match start_secs {
        Some(start) => decode_range_44k(source, start, end_secs)?,
        None => crate::engine::decoder::decode_file(source, 44_100)
            .map_err(|e| format!("decode {}: {e:#}", source.display()))?,
    };
    let voc = crate::engine::decoder::decode_file(vocals_wav, 44_100)
        .map_err(|e| format!("decode {}: {e:#}", vocals_wav.display()))?;
    let frames = orig.samples.len().min(voc.samples.len()) / 2;
    if frames == 0 {
        return Err("empty audio for the high-band mix".into());
    }
    let cutoff = cutoff_hz.clamp(1_500.0, 18_000.0);
    let gain = amount.clamp(0.0, 2.0);
    let mut hp_l = HighPass::new(44_100.0, cutoff);
    let mut hp_r = HighPass::new(44_100.0, cutoff);
    let mut mixed = Vec::with_capacity(frames * 2);
    for frame in 0..frames {
        let l = voc.samples[frame * 2] + gain * hp_l.process(orig.samples[frame * 2]);
        let r = voc.samples[frame * 2 + 1] + gain * hp_r.process(orig.samples[frame * 2 + 1]);
        mixed.push(l.clamp(-1.0, 1.0));
        mixed.push(r.clamp(-1.0, 1.0));
    }
    write_wav_pcm16(out, &mixed, 44_100)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "chifi-sep-test-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    #[ignore = "needs CHIFI_PCM_TEST=<wav/flac path> and a local Demucs"]
    fn pcm_source_reports_progress() {
        let Ok(path) = std::env::var("CHIFI_PCM_TEST") else {
            return;
        };
        let settings = SepSettings::default();
        let mut job = start(Path::new(&path), &settings).expect("start");
        let deadline = Instant::now() + Duration::from_secs(600);
        let mut max = 0.0f32;
        loop {
            if let Some(res) = job.poll() {
                res.expect("separation failed");
                break;
            }
            max = max.max(job.progress);
            if Instant::now() > deadline {
                panic!("timeout; max progress {max}");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(max > 0.0, "no progress events were parsed");
    }

    #[test]
    #[ignore = "needs CHIFI_DSD_TEST=<dsf/dff path> and a local Demucs"]
    fn dsd_source_is_converted_and_separated() {
        let Ok(path) = std::env::var("CHIFI_DSD_TEST") else {
            return;
        };
        let source = PathBuf::from(path);
        assert!(source.is_file(), "missing {}", source.display());
        let track = crate::engine::dsd::decode_dsd_or_sacd(&source, 44_100).expect("dsd decode");
        assert!(track.samples.len() > 44_100, "too short");
        let dir = cache_dir(&source);
        fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("dsd_input.wav");
        write_wav_pcm16(&wav, &track.samples, 44_100).expect("write wav");
        let settings = SepSettings::default();
        let mut job = start_with_input(&source, &wav, &settings).expect("start");
        let deadline = Instant::now() + Duration::from_secs(1800);
        loop {
            if let Some(res) = job.poll() {
                let set = res.expect("separation failed");
                assert!(set.vocals.is_some());
                return;
            }
            if Instant::now() > deadline {
                panic!("timeout; last: {}", job.last_line);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    #[test]
    fn expand_quotes_paths() {
        let out = expand(DEFAULT_CMD, Path::new("C:/music/a b.flac"), Path::new("C:/cache x"), "htdemucs");
        assert!(out.contains("\"C:/music/a b.flac\""));
        assert!(out.contains("\"C:/cache x\""));
        assert!(out.contains("-n htdemucs"));
    }

    #[test]
    fn demucs_output_does_not_depend_on_track_name() {
        let old = "python -m demucs.separate --two-stems=vocals -n {model} -o {out} {in}";
        let safe = super::demucs_safe_command(old);
        assert!(safe.contains("--filename \"{stem}.{ext}\""));
        assert_eq!(safe.matches("--filename").count(), 1);
        let already = "python -m demucs.separate --filename \"{track}/{stem}.{ext}\" {in}";
        assert_eq!(super::demucs_safe_command(already), already);
        let other = "custom-tool {in}";
        assert_eq!(super::demucs_safe_command(other), other);
    }

    #[test]
    fn model_names_are_repaired() {
        assert_eq!(normalize_model("htdemuc"), "htdemucs");
        assert_eq!(normalize_model("HTDEMUCS_FT"), "htdemucs_ft");
        assert_eq!(normalize_model("  "), "htdemucs");
        assert_eq!(normalize_model("my_custom_model"), "my_custom_model");
    }

    #[test]
    fn highpass_rejects_dc() {
        let mut hp = HighPass::new(44_100.0, 8_000.0);
        let mut y = 0.0;
        for _ in 0..4000 {
            y = hp.process(1.0);
        }
        assert!(y.abs() < 0.02, "DC leaked through the high-pass: {y}");
    }

    #[test]
    fn download_lines_are_not_separation_progress() {
        assert!(super::is_download_line(
            "f7e0c4bc.safetensors:  62%|######    | 52.4M/84.0M [04:49<03:36, 146kB/s]"
        ));
        assert!(super::is_download_line(
            "htdemucs_ft.yaml: 100%|##########| 149/149 [00:00<00:00, 149kB/s]"
        ));
        assert!(!super::is_download_line(
            "2%|##        | 5.85/374.4 [00:03<03:14, 1.90seconds/s]"
        ));
    }

    #[test]
    fn expand_does_not_double_quote() {
        let out = expand(
            "python x -o {out} {in}",
            Path::new("C:/a b.wav"),
            Path::new("C:/out dir"),
            "htdemucs",
        );
        assert_eq!(out, "python x -o \"C:/out dir\" \"C:/a b.wav\"");
        assert!(!out.contains("\"\""));
        let quoted = expand(
            "python x -o \"{out}\" \"{in}\"",
            Path::new("C:/a b.wav"),
            Path::new("C:/out dir"),
            "htdemucs",
        );
        assert_eq!(quoted, "python x -o \"C:/out dir\" \"C:/a b.wav\"");
        let bare = expand(
            "python x -o {out} {in}",
            Path::new("C:/a.wav"),
            Path::new("C:/out"),
            "htdemucs",
        );
        assert_eq!(bare, "python x -o C:/out C:/a.wav");
    }

    #[test]
    fn key_is_stable_and_separates_files() {
        let dir = temp_dir("key");
        let a = dir.join("a.wav");
        fs::write(&a, b"1234").unwrap();
        let b = dir.join("b.wav");
        fs::write(&b, b"5678").unwrap();
        assert_eq!(track_key(&a), track_key(&a));
        assert_ne!(track_key(&a), track_key(&b));
        assert!(track_key(&a).starts_with("a-"));
    }

    #[test]
    fn cue_tracks_get_distinct_stem_cache_keys() {
        let dir = temp_dir("cuekey");
        let image = dir.join("album.flac");
        fs::write(&image, b"audio").unwrap();
        let cue = dir.join("album.cue");
        let first = cue_source_path(&image, Some(&cue), 1, 0.0, Some(180.0));
        let second = cue_source_path(&image, Some(&cue), 2, 180.0, None);
        assert_ne!(track_key(&first), track_key(&second));
        assert!(track_key(&first).starts_with("album-"));
    }

    #[test]
    fn sacd_virtual_tracks_are_distinct_and_do_not_use_container_stems() {
        let dir = temp_dir("isokey");
        let iso = dir.join("album.iso");
        fs::write(&iso, b"iso").unwrap();
        let first = PathBuf::from(format!("{}|SACD|0|1", iso.display()));
        let second = PathBuf::from(format!("{}|SACD|0|2", iso.display()));
        assert_ne!(track_key(&first), track_key(&second));
        fs::write(dir.join("album.vocals.wav"), b"v").unwrap();
        assert!(find_stems(&first, true).is_none());
    }

    #[test]
    fn cue_range_decode_keeps_only_the_selected_seconds() {
        let dir = temp_dir("range");
        let source = dir.join("image.wav");
        let frames = 44_100 * 3;
        let mut samples = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            samples.push(0.5);
            samples.push(0.5);
        }
        write_wav_pcm16(&source, &samples, 44_100).unwrap();
        let decoded = decode_range_44k(&source, 1.0, Some(2.0)).unwrap();
        let got_frames = decoded.samples.len() / 2;
        assert!((got_frames as isize - 44_100).abs() <= 32, "{got_frames}");
        let mean = decoded.samples.iter().sum::<f32>() / decoded.samples.len() as f32;
        assert!((mean - 0.5).abs() < 0.02, "mean {mean}");
    }

    #[test]
    fn finds_sidecar_stems() {
        let dir = temp_dir("side");
        let src = dir.join("song.flac");
        fs::write(&src, b"x").unwrap();
        fs::write(dir.join("song.vocals.wav"), b"v").unwrap();
        fs::write(dir.join("song.no_vocals.wav"), b"i").unwrap();
        let set = find_stems(&src, true).expect("sidecar stems");
        assert!(set.vocals.unwrap().ends_with("song.vocals.wav"));
        assert!(set.instrumental.unwrap().ends_with("song.no_vocals.wav"));
        assert!(find_stems(&src, false).is_none());
    }

    #[test]
    fn percent_parses_last_value() {
        assert_eq!(parse_percent(" 42%|####      | 1/2"), Some(42.0));
        assert_eq!(parse_percent("100%|##########| 2/2"), Some(100.0));
        assert_eq!(parse_percent("no progress here"), None);
    }

    #[test]
    fn collect_normalises_names() {
        let dir = temp_dir("collect");
        let work = dir.join("work/htdemucs/song");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("vocals.wav"), b"v").unwrap();
        fs::write(work.join("no_vocals.wav"), b"i").unwrap();
        let dest = dir.join("cache");
        let set = collect_stems(&dir.join("work"), &dest).unwrap();
        assert!(set.vocals.unwrap().ends_with("vocals.wav"));
        assert!(set.instrumental.unwrap().ends_with("instrumental.wav"));
    }
}
