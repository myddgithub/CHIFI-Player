//! OS media keys / Now Playing (SMTC on Windows, Control Center on macOS).
//! On other platforms this is a no-op stub so Linux CI can compile without libdbus.


#[derive(Clone, Debug)]
pub enum MediaCmd {
    Toggle,
    Play,
    Pause,
    Next,
    Previous,
    Stop,
    SeekBy(f64),
    SetPosition(f64),
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod imp {
    use super::MediaCmd;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    use souvlaki::{
        MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition,
        PlatformConfig, SeekDirection,
    };

    pub struct OsMedia {
        controls: Option<MediaControls>,
        tx: Sender<MediaCmd>,
        rx: Receiver<MediaCmd>,
        attached: bool,
        last_title: String,
        last_playing: Option<bool>,
        last_progress_secs: f64,
    }

    impl OsMedia {
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel();
            Self {
                controls: None,
                tx,
                rx,
                attached: false,
                last_title: String::new(),
                last_playing: None,
                last_progress_secs: -1.0,
            }
        }

        pub fn ensure_attached(&mut self) {
            if self.attached {
                return;
            }
            let hwnd = current_hwnd();
            #[cfg(target_os = "windows")]
            if hwnd.is_none() {
                return;
            }
            let config = PlatformConfig {
                display_name: crate::brand::APP_TITLE,
                dbus_name: "com.hifiplayer.app",
                hwnd,
            };
            let Ok(mut controls) = MediaControls::new(config) else {
                return;
            };
            let tx = self.tx.clone();
            if controls
                .attach(move |event| {
                    if let Some(cmd) = map_event(event) {
                        let _ = tx.send(cmd);
                    }
                })
                .is_err()
            {
                return;
            }
            self.controls = Some(controls);
            self.attached = true;
        }

        pub fn poll(&self) -> Vec<MediaCmd> {
            let mut out = Vec::new();
            while let Ok(cmd) = self.rx.try_recv() {
                out.push(cmd);
            }
            out
        }

        pub fn sync(
            &mut self,
            title: &str,
            artist: &str,
            album: &str,
            duration_secs: f64,
            position_secs: f64,
            playing: bool,
            cover: Option<&std::path::Path>,
        ) {
            let Some(controls) = self.controls.as_mut() else {
                return;
            };
            let title_key = format!("{title}|{artist}|{album}");
            if title_key != self.last_title {
                self.last_title = title_key;
                // This runs on the UI thread whenever the title changes (every
                // CUE track). Souvlaki's Windows backend calls
                // GetFileFromPathAsync(...).get() synchronously for file://
                // artwork, so handing it a cover on a network/removable share
                // freezes the window while audio keeps playing. Drop artwork
                // for remote paths instead of stalling.
                #[cfg(target_os = "windows")]
                let cover = match cover {
                    Some(p) if !is_remote_path(p) => Some(p),
                    _ => None,
                };
                let cover_url = cover.map(|p| {
                    let abs = if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        std::env::current_dir()
                            .map(|d| d.join(p))
                            .unwrap_or_else(|_| p.to_path_buf())
                    };
                    format!("file://{}", abs.to_string_lossy().replace('\\', "/"))
                });
                let cover_ref = cover_url.as_deref();
                let _ = controls.set_metadata(MediaMetadata {
                    title: Some(title),
                    artist: Some(artist),
                    album: Some(album),
                    duration: if duration_secs > 0.0 {
                        Some(Duration::from_secs_f64(duration_secs))
                    } else {
                        None
                    },
                    cover_url: cover_ref,
                });
            }
            let progress_changed = (position_secs - self.last_progress_secs).abs() >= 1.0;
            if self.last_playing != Some(playing) || progress_changed {
                self.last_playing = Some(playing);
                self.last_progress_secs = position_secs;
                let progress = Some(MediaPosition(Duration::from_secs_f64(
                    position_secs.max(0.0),
                )));
                let playback = if playing {
                    MediaPlayback::Playing { progress }
                } else if duration_secs > 0.0 || !title.is_empty() {
                    MediaPlayback::Paused { progress }
                } else {
                    MediaPlayback::Stopped
                };
                let _ = controls.set_playback(playback);
            }
        }
    }

    /// True for UNC paths and mapped network drives. Uses only the drive letter
    /// (GetDriveTypeW), not a stat on the share itself.
    #[cfg(target_os = "windows")]
    fn is_remote_path(path: &std::path::Path) -> bool {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDriveTypeW;
        let s = path.to_string_lossy();
        if s.starts_with(r"\\") {
            return true;
        }
        let b = s.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            let root = [b[0] as u16, b':' as u16, b'\\' as u16, 0];
            // DRIVE_REMOTE = 4.
            return unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } == 4;
        }
        false
    }

    fn map_event(event: MediaControlEvent) -> Option<MediaCmd> {
        match event {
            MediaControlEvent::Toggle => Some(MediaCmd::Toggle),
            MediaControlEvent::Play => Some(MediaCmd::Play),
            MediaControlEvent::Pause => Some(MediaCmd::Pause),
            MediaControlEvent::Next => Some(MediaCmd::Next),
            MediaControlEvent::Previous => Some(MediaCmd::Previous),
            MediaControlEvent::Stop => Some(MediaCmd::Stop),
            MediaControlEvent::Seek(dir) => {
                let secs = match dir {
                    SeekDirection::Forward => 5.0,
                    SeekDirection::Backward => -5.0,
                };
                Some(MediaCmd::SeekBy(secs))
            }
            MediaControlEvent::SeekBy(dir, dur) => {
                let mut secs = dur.as_secs_f64();
                if matches!(dir, SeekDirection::Backward) {
                    secs = -secs;
                }
                Some(MediaCmd::SeekBy(secs))
            }
            MediaControlEvent::SetPosition(pos) => {
                Some(MediaCmd::SetPosition(pos.0.as_secs_f64()))
            }
            MediaControlEvent::SetVolume(_)
            | MediaControlEvent::OpenUri(_)
            | MediaControlEvent::Raise
            | MediaControlEvent::Quit => None,
        }
    }

    fn current_hwnd() -> Option<*mut std::ffi::c_void> {
        #[cfg(target_os = "windows")]
        {
            use windows::core::PCWSTR;
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
            let wide = crate::brand::title_wide();
            let hwnd = unsafe { FindWindowW(None, PCWSTR(wide.as_ptr())) }.unwrap_or(HWND::default());
            if hwnd.is_invalid() {
                None
            } else {
                Some(hwnd.0 as *mut std::ffi::c_void)
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub use imp::OsMedia;

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
use std::path::Path;

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub struct OsMedia;

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
impl OsMedia {
    pub fn new() -> Self {
        Self
    }
    pub fn ensure_attached(&mut self) {}
    pub fn poll(&self) -> Vec<MediaCmd> {
        Vec::new()
    }
    pub fn sync(
        &mut self,
        _title: &str,
        _artist: &str,
        _album: &str,
        _duration_secs: f64,
        _position_secs: f64,
        _playing: bool,
        _cover: Option<&Path>,
    ) {
    }
}

