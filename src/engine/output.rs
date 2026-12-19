//! Audio output via cpal (shared mode). On Windows, exclusive mode is available through `wasapi`.

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::dsp::DspChain;
use super::pitchshift::PitchShifter;
use super::timestretch::WsolaStretch;

pub struct SharedBuffer {
    pub samples: Vec<f32>,
    /// Absolute frame index of samples[0] (consumed audio is trimmed away).
    pub base_frames: usize,
    pub cursor: usize,
    pub playing: bool,
    pub finished: bool,
    /// Decoder has appended every sample. Until then, hitting the buffer end is an underrun.
    pub input_done: bool,
    pub dsp: DspChain,
    /// Tempo multiplier with pitch preserved (WSOLA). 1.0 = normal.
    pub playback_rate: f32,
    /// Legacy sub-frame accumulator (unused when stretch path is active).
    pub rate_frac: f32,
    /// Pitch-preserving time stretcher for rate ≠ 1.
    pub stretch: WsolaStretch,
    /// Semitone transpose. 0 keeps the original pitch. Tempo is unchanged.
    pub pitch_semitones: i32,
    pub pitch_shift: PitchShifter,
    /// Source has ended; keep pulling the delayed pitch-shift tail.
    pub pitch_draining: bool,
    /// Cleared by the cpal stream error callback (device unplugged / monitor sleep).
    pub stream_ok: Arc<AtomicBool>,
    /// Bit-perfect direct output: skip EQ/volume/limiter entirely. Only set
    /// while an exclusive stream is open at the file's own rate.
    pub direct: bool,
    /// Set when the decoder stopped because of a read/decode error rather than
    /// a real end of file (network drives do this).
    pub stream_error: Option<String>,
}

impl SharedBuffer {
    pub fn reset_fx(&mut self) {
        self.stretch.reset();
        self.pitch_shift.reset();
        self.pitch_draining = false;
    }

    pub fn set_pitch_semitones(&mut self, semitones: i32) {
        let next = semitones.clamp(-12, 12);
        self.pitch_semitones = next;
        self.pitch_shift.set_semitones(next);
        self.pitch_draining = false;
    }

    pub fn new(sample_rate: f32) -> Self {
        let _ = sample_rate;
        Self {
            samples: Vec::new(),
            base_frames: 0,
            cursor: 0,
            playing: false,
            finished: false,
            input_done: false,
            dsp: DspChain::new(sample_rate),
            playback_rate: 1.0,
            rate_frac: 0.0,
            stretch: WsolaStretch::new(1.0),
            pitch_semitones: 0,
            pitch_shift: PitchShifter::new(),
            pitch_draining: false,
            stream_ok: Arc::new(AtomicBool::new(false)),
            direct: false,
            stream_error: None,
        }
    }
}

pub struct OutputDevice {
    pub sample_rate: u32,
    pub channels: u16,
    _stream: Stream,
    #[allow(dead_code)]
    pub buffer: Arc<Mutex<SharedBuffer>>,
    pub device_name: String,
    pub exclusive: bool,
    /// "ASIO" | "Shared" | …
    pub backend: String,
    /// Preference was set but no endpoint had that name, so the OS default was opened.
    pub fell_back: bool,
}

impl OutputDevice {
    /// Prefer ASIO when compiled with `--features asio`, else WASAPI/shared default host.
    /// `preferred` is a render-endpoint name. Empty / missing falls back to the OS default.
    pub fn start_shared(buffer: Arc<Mutex<SharedBuffer>>, preferred: Option<&str>) -> Result<Self> {
        #[cfg(all(windows, feature = "asio"))]
        {
            match Self::start_asio(buffer.clone()) {
                Ok(o) => return Ok(o),
                Err(e) => eprintln!("ASIO open failed ({e:#}); falling back to default host"),
            }
        }
        let backend = if cfg!(target_os = "macos") {
            "CoreAudio"
        } else if cfg!(target_os = "windows") {
            "WASAPI Shared"
        } else {
            "Shared"
        };
        Self::start_host(cpal::default_host(), buffer, backend, false, preferred)
    }

    #[cfg(all(windows, feature = "asio"))]
    fn start_asio(buffer: Arc<Mutex<SharedBuffer>>) -> Result<Self> {
        let host = cpal::host_from_id(cpal::HostId::Asio)
            .map_err(|e| anyhow!("ASIO host: {e}"))?;
        Self::start_host(host, buffer, "ASIO", true, None)
    }

    fn start_host(
        host: cpal::Host,
        buffer: Arc<Mutex<SharedBuffer>>,
        backend: &str,
        exclusive: bool,
        preferred: Option<&str>,
    ) -> Result<Self> {
        let (device, fell_back) = pick_device(&host, preferred)
            .ok_or_else(|| anyhow!("no output device on {backend}"))?;
        let name = device.name().unwrap_or_else(|_| backend.into());
        let config = device.default_output_config().context("output config")?;
        let sample_rate = config.sample_rate().0;
        let channels = config.channels();
        let stream_ok = {
            let mut b = buffer.lock();
            // Reopen must keep volume / EQ. A fresh chain would snap back to defaults.
            let settings = b.dsp.settings().clone();
            b.dsp = DspChain::new(sample_rate as f32);
            b.dsp.set_settings(settings);
            b.stream_ok.store(true, Ordering::SeqCst);
            b.stream_ok.clone()
        };

        let buffer_err = buffer.clone();
        let stream_ok_err = stream_ok.clone();
        let err_fn = move |e| {
            eprintln!("output stream error: {e}");
            // HDMI/DP sinks disappear when the monitor sleeps; mark the stream dead so
            // Resume / LoadAndPlay will reopen WASAPI instead of a silent "playing" state.
            stream_ok_err.store(false, Ordering::SeqCst);
            if let Some(mut g) = buffer_err.try_lock() {
                g.playing = false;
            }
        };
        let stream = match config.sample_format() {
            SampleFormat::F32 => build_stream::<f32>(&device, &config.into(), buffer.clone(), err_fn)?,
            SampleFormat::I16 => build_stream::<i16>(&device, &config.into(), buffer.clone(), err_fn)?,
            SampleFormat::U16 => build_stream::<u16>(&device, &config.into(), buffer.clone(), err_fn)?,
            _ => return Err(anyhow!("unsupported sample format")),
        };
        stream.play()?;
        let _ = stream_ok; // kept alive via SharedBuffer + err_fn
        Ok(Self {
            sample_rate,
            channels,
            _stream: stream,
            buffer,
            device_name: name,
            exclusive,
            backend: backend.into(),
            fell_back,
        })
    }
}

/// `(device, fell_back)`. `fell_back` is true when a non-empty preference missed the list.
/// A named device that is missing is polled again for about a second. Bluetooth
/// endpoints often leave the active list for a moment after a stream is released.
fn pick_device(host: &cpal::Host, preferred: Option<&str>) -> Option<(cpal::Device, bool)> {
    let want_set = preferred.map(str::trim).is_some_and(|s| !s.is_empty());
    let attempts = if want_set { 6 } else { 1 };
    let mut fallback = None;
    for attempt in 0..attempts {
        let mut named: Vec<(String, cpal::Device)> = host
            .output_devices()
            .map(|devs| {
                devs.filter_map(|d| {
                    let name = d.name().ok()?;
                    Some((name, d))
                })
                .collect()
            })
            .unwrap_or_default();
        let names: Vec<String> = named.iter().map(|(n, _)| n.clone()).collect();
        if let Some(want) = resolve_output_name(&names, preferred) {
            if let Some(idx) = named.iter().position(|(n, _)| n == &want) {
                let (_, device) = named.swap_remove(idx);
                return Some((device, false));
            }
        }
        fallback = host
            .default_output_device()
            .map(|device| (device, want_set))
            .or_else(|| named.into_iter().next().map(|(_, device)| (device, want_set)));
        if attempt + 1 < attempts {
            thread::sleep(Duration::from_millis(200));
        }
    }
    fallback
}

/// Windows device enumerator names for a Bluetooth audio endpoint.
pub fn enumerator_is_bluetooth(enumerator: &str) -> bool {
    let name = enumerator.trim().to_ascii_uppercase();
    name.starts_with("BTH")
}

/// A Bluetooth name that is in `current` and was not in `previous`.
/// The last such name wins when several appear together.
pub fn arriving_bluetooth(
    previous: &[String],
    current: &[String],
    bluetooth: &[String],
) -> Option<String> {
    current.iter().rev().find(|name| {
        bluetooth.iter().any(|b| b.eq_ignore_ascii_case(name))
            && previous.iter().all(|p| !p.eq_ignore_ascii_case(name))
    }).cloned()
}

/// Pull `frames` stereo frames and run the in-app DSP chain (volume, EQ, rate).
/// Shared WASAPI and exclusive PCM both use this so the slider stays the volume.
pub fn fill_stereo_frames(guard: &mut SharedBuffer, frames: usize) -> Vec<f32> {
    let mut tmp = vec![0.0f32; frames * 2];
    if !guard.playing && !guard.pitch_draining {
        guard.dsp.peak_l = 0.0;
        guard.dsp.peak_r = 0.0;
        guard.dsp.rms_l = 0.0;
        guard.dsp.rms_r = 0.0;
        return tmp;
    }
    if guard.pitch_draining {
        let more = guard.pitch_shift.pull(&mut tmp);
        if !more {
            guard.pitch_draining = false;
            guard.playing = false;
            guard.finished = true;
        }
    } else {
        let rate = guard.playback_rate.clamp(0.25, 3.0);
        if (rate - 1.0).abs() < 0.001 {
            // Unity rate: direct copy (no stretch latency / artifacts).
            guard.stretch.reset();
            for i in 0..frames {
                if guard.cursor + 1 < guard.samples.len() {
                    tmp[i * 2] = guard.samples[guard.cursor];
                    tmp[i * 2 + 1] = guard.samples[guard.cursor + 1];
                    guard.cursor += 2;
                } else if guard.input_done {
                    guard.playing = false;
                    guard.finished = true;
                    break;
                } else {
                    break;
                }
            }
        } else {
            // Tempo change with pitch preserved (WSOLA).
            let done = {
                let SharedBuffer {
                    samples,
                    cursor,
                    stretch,
                    ..
                } = &mut *guard;
                stretch.set_rate(rate);
                stretch.fill(samples, cursor, &mut tmp)
            };
            if done && guard.input_done {
                guard.playing = false;
                guard.finished = true;
                guard.rate_frac = 0.0;
            }
        }
        if guard.pitch_semitones != 0 {
            guard.pitch_shift.process(&mut tmp);
            if guard.finished && guard.pitch_shift.has_tail() {
                guard.pitch_draining = true;
                guard.playing = true;
                guard.finished = false;
            }
        }
    }
    if guard.direct && guard.pitch_semitones == 0 {
        // Bit-perfect: samples go to the DAC untouched; only the meters are
        // derived (they read the buffer, they do not modify it).
        let mut pl = 0.0f32;
        let mut pr = 0.0f32;
        let mut sl = 0.0f64;
        let mut sr = 0.0f64;
        for f in tmp.chunks_exact(2) {
            pl = pl.max(f[0].abs());
            pr = pr.max(f[1].abs());
            sl += f64::from(f[0]) * f64::from(f[0]);
            sr += f64::from(f[1]) * f64::from(f[1]);
        }
        let n = (tmp.len() / 2).max(1) as f64;
        guard.dsp.peak_l = pl;
        guard.dsp.peak_r = pr;
        guard.dsp.rms_l = (sl / n).sqrt() as f32;
        guard.dsp.rms_r = (sr / n).sqrt() as f32;
    } else {
        guard.dsp.process_interleaved(&mut tmp);
    }
    tmp
}

/// Drop audio far behind the playhead so a long high-rate track does not pin
/// gigabytes of decoded f32 in RAM. `base_frames` records the absolute frame of
/// `samples[0]`, so positions and seeks stay valid.
pub fn trim_consumed(b: &mut SharedBuffer, sample_rate: f64, keep_secs: f64) {
    let keep = (keep_secs.max(1.0) * sample_rate) as usize;
    let cur = b.cursor / 2;
    if cur > keep + (30.0 * sample_rate) as usize {
        let drop_frames = (cur - keep).min(b.samples.len() / 2);
        let drop = drop_frames * 2;
        b.samples.drain(..drop);
        b.cursor = b.cursor.saturating_sub(drop);
        b.base_frames += drop_frames;
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    buffer: Arc<Mutex<SharedBuffer>>,
    err_fn: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<Stream>
where
    T: cpal::Sample + cpal::SizedSample + FromSampleLocal,
{
    let channels = config.channels as usize;
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let mut guard = buffer.lock();
            if !guard.playing {
                for s in data.iter_mut() {
                    *s = T::from_f32_local(0.0);
                }
                // Clear meters while idle so L/R never stick unequal across launches.
                guard.dsp.peak_l = 0.0;
                guard.dsp.peak_r = 0.0;
                guard.dsp.rms_l = 0.0;
                guard.dsp.rms_r = 0.0;
                return;
            }
            let frames = data.len() / channels;
            let tmp = fill_stereo_frames(&mut guard, frames);
            for i in 0..frames {
                let l = tmp[i * 2];
                let r = tmp[i * 2 + 1];
                if channels == 1 {
                    data[i] = T::from_f32_local((l + r) * 0.5);
                } else {
                    data[i * channels] = T::from_f32_local(l);
                    data[i * channels + 1] = T::from_f32_local(r);
                    for c in 2..channels {
                        data[i * channels + c] = T::from_f32_local(0.0);
                    }
                }
            }
        },
        err_fn,
        None,
    )?;
    Ok(stream)
}

trait FromSampleLocal {
    fn from_f32_local(v: f32) -> Self;
}

impl FromSampleLocal for f32 {
    fn from_f32_local(v: f32) -> Self {
        v
    }
}
impl FromSampleLocal for i16 {
    fn from_f32_local(v: f32) -> Self {
        (v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
    }
}
impl FromSampleLocal for u16 {
    fn from_f32_local(v: f32) -> Self {
        ((v.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32) as u16
    }
}

/// OS render endpoints already exposed to the default host (WASAPI / CoreAudio).
/// No separate Bluetooth inquiry — a paired headset shows up here only after the OS lists it.
pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    let mut names: Vec<String> = host
        .output_devices()
        .map(|devs| devs.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default();
    #[cfg(windows)]
    {
        for name in super::wasapi::active_render_names() {
            if !names.iter().any(|have| have.eq_ignore_ascii_case(&name)) {
                names.push(name);
            }
        }
    }
    names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
    names.dedup();
    names
}

pub fn default_output_name() -> Option<String> {
    cpal::default_host()
        .default_output_device()
        .and_then(|device| device.name().ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// What to do when the render-endpoint list or the OS default changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotplugAction {
    Stay,
    /// `resume_lost` is set when the endpoint we had open is no longer listed.
    Reopen { resume_lost: bool },
}

/// `preferred` empty means follow the OS default.
/// `want_output` is false before the first play, so a plug-in does not open a device early.
/// An explicit device that is still open is kept when the OS default changes.
pub fn decide_hotplug(
    preferred: Option<&str>,
    open_name: Option<&str>,
    want_output: bool,
    prev_default: Option<&str>,
    next_default: Option<&str>,
    next_names: &[String],
) -> HotplugAction {
    if !want_output {
        return HotplugAction::Stay;
    }
    let listed = |name: &str| resolve_output_name(next_names, Some(name)).is_some();
    if open_name.is_some_and(|name| !listed(name)) {
        return HotplugAction::Reopen { resume_lost: true };
    }
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        let on_pref = open_name.is_some_and(|name| name.eq_ignore_ascii_case(pref));
        if listed(pref) && !on_pref {
            return HotplugAction::Reopen {
                resume_lost: false,
            };
        }
        return HotplugAction::Stay;
    }
    let prev = prev_default.map(str::trim).filter(|s| !s.is_empty());
    let next = next_default.map(str::trim).filter(|s| !s.is_empty());
    let default_changed = match (prev, next) {
        (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
        (None, Some(_)) => true,
        _ => false,
    };
    if default_changed {
        if let Some(def) = next {
            if !open_name.is_some_and(|name| name.eq_ignore_ascii_case(def)) {
                return HotplugAction::Reopen {
                    resume_lost: false,
                };
            }
        }
    }
    HotplugAction::Stay
}

/// Exact list entry for `preferred`, ignoring ASCII case and surrounding space.
/// Empty preference means "OS default" and returns `None`.
pub fn resolve_output_name(names: &[String], preferred: Option<&str>) -> Option<String> {
    let want = preferred.map(str::trim).filter(|s| !s.is_empty())?;
    names
        .iter()
        .find(|n| n.eq_ignore_ascii_case(want))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::{
        arriving_bluetooth, decide_hotplug, enumerator_is_bluetooth, fill_stereo_frames,
        resolve_output_name, HotplugAction, SharedBuffer,
    };

    fn names() -> Vec<String> {
        vec!["Speakers (Realtek)".into(), "DELL U2722D".into()]
    }

    #[test]
    fn empty_preference_is_os_default() {
        assert!(resolve_output_name(&names(), None).is_none());
        assert!(resolve_output_name(&names(), Some("  ")).is_none());
        assert!(resolve_output_name(&names(), Some("")).is_none());
    }

    #[test]
    fn software_volume_zero_silences_exclusive_fill() {
        let mut guard = SharedBuffer::new(48_000.0);
        let mut settings = guard.dsp.settings().clone();
        settings.volume = 0.0;
        guard.dsp.set_settings(settings);
        guard.samples = vec![0.8, -0.8, 0.4, -0.4];
        guard.playing = true;
        let frames = fill_stereo_frames(&mut guard, 2);
        assert!(frames.iter().all(|s| s.abs() < 1.0e-6));
    }

    #[test]
    fn match_ignores_case_and_keeps_listed_spelling() {
        let hit = resolve_output_name(&names(), Some(" dell u2722d ")).unwrap();
        assert_eq!(hit, "DELL U2722D");
        assert!(resolve_output_name(&names(), Some("Headphones")).is_none());
    }

    fn dell() -> Vec<String> {
        vec!["DELL U2722D".into()]
    }

    #[test]
    fn idle_plug_does_not_open() {
        let names = vec!["DELL U2722D".into(), "Dynaudio".into()];
        assert_eq!(
            decide_hotplug(Some("Dynaudio"), Some("DELL U2722D"), false, Some("DELL U2722D"), Some("DELL U2722D"), &names),
            HotplugAction::Stay
        );
    }

    #[test]
    fn saved_device_arrival_leaves_fallback() {
        let names = vec!["DELL U2722D".into(), "Dynaudio".into()];
        assert_eq!(
            decide_hotplug(Some("Dynaudio"), Some("DELL U2722D"), true, Some("DELL U2722D"), Some("DELL U2722D"), &names),
            HotplugAction::Reopen { resume_lost: false }
        );
    }

    #[test]
    fn explicit_device_ignores_default_change() {
        let names = vec!["DELL U2722D".into(), "Dynaudio".into()];
        assert_eq!(
            decide_hotplug(Some("Dynaudio"), Some("Dynaudio"), true, Some("DELL U2722D"), Some("Headphones"), &names),
            HotplugAction::Stay
        );
    }

    #[test]
    fn missing_saved_device_stays_on_fallback() {
        assert_eq!(
            decide_hotplug(Some("Dynaudio"), Some("DELL U2722D"), true, Some("DELL U2722D"), Some("DELL U2722D"), &dell()),
            HotplugAction::Stay
        );
    }

    #[test]
    fn open_device_disappearing_reopens() {
        let names = vec!["Speakers (Realtek)".into()];
        assert_eq!(
            decide_hotplug(Some("Dynaudio"), Some("Dynaudio"), true, Some("Dynaudio"), Some("Speakers (Realtek)"), &names),
            HotplugAction::Reopen { resume_lost: true }
        );
    }

    #[test]
    fn system_default_follows_default_endpoint() {
        let names = vec!["DELL U2722D".into(), "Headphones".into()];
        assert_eq!(
            decide_hotplug(None, Some("DELL U2722D"), true, Some("DELL U2722D"), Some("Headphones"), &names),
            HotplugAction::Reopen { resume_lost: false }
        );
        assert_eq!(
            decide_hotplug(None, Some("Headphones"), true, Some("Headphones"), Some("Headphones"), &names),
            HotplugAction::Stay
        );
    }

    #[test]
    fn bluetooth_enumerator_names() {
        assert!(enumerator_is_bluetooth("BTHENUM"));
        assert!(enumerator_is_bluetooth("bthhfenum"));
        assert!(!enumerator_is_bluetooth("HDAUDIO"));
        assert!(!enumerator_is_bluetooth(""));
    }

    #[test]
    fn new_bluetooth_endpoint_is_adopted() {
        let prev = vec!["DELL S3221QS".into()];
        let next = vec!["DELL S3221QS".into(), "耳机 (Dynaudio Xeo 2 | Green)".into()];
        let bt = vec!["耳机 (Dynaudio Xeo 2 | Green)".into()];
        assert_eq!(
            arriving_bluetooth(&prev, &next, &bt).as_deref(),
            Some("耳机 (Dynaudio Xeo 2 | Green)")
        );
        assert!(arriving_bluetooth(&next, &next, &bt).is_none());
        assert!(arriving_bluetooth(&prev, &next, &[]).is_none());
    }
    #[test]
    fn trim_consumed_keeps_a_window_behind_the_playhead() {
        let sr = 48_000.0f64;
        let mut b = SharedBuffer::new(sr as f32);
        b.samples = vec![0.25f32; sr as usize * 2 * 60]; // 60 s
        b.cursor = b.samples.len();
        super::trim_consumed(&mut b, sr, 8.0);
        assert_eq!(b.base_frames, 52 * 48_000);
        assert!((b.cursor / 2) as f64 / sr <= 8.01);
        assert_eq!(b.samples.len() / 2, 8 * 48_000);
    }
}

/// Whether this binary was built with `--features asio`.
pub fn asio_feature_enabled() -> bool {
    cfg!(feature = "asio")
}

/// ASIO device names via cpal (only when feature `asio` is compiled in).
pub fn list_asio_cpal_devices() -> Vec<String> {
    #[cfg(all(windows, feature = "asio"))]
    {
        let Ok(host) = cpal::host_from_id(cpal::HostId::Asio) else {
            return Vec::new();
        };
        return host
            .output_devices()
            .map(|devs| devs.filter_map(|d| d.name().ok()).collect())
            .unwrap_or_default();
    }
    #[cfg(not(all(windows, feature = "asio")))]
    {
        Vec::new()
    }
}
