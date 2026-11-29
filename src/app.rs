use eframe::egui;
use std::path::PathBuf;

use crate::engine::dsp::{DspSettings, EQ_BANDS, EQ_FREQS};
use crate::engine::{EngineCommand, PlaybackEngine, PlaybackMode};
use crate::i18n::{Lang, Tr};
use crate::library::Library;

pub struct HiFiApp {
    engine: PlaybackEngine,
    library: Library,
    dsp: DspSettings,
    query: String,
    selected: Option<usize>,
    shuffle: bool,
    mode: PlaybackMode,
    ab_a: Option<f64>,
    ab_b: Option<f64>,
    status_line: String,
    prefer_exclusive: bool,
    #[allow(dead_code)]
    exclusive_note_raw: String,
    advance_armed: bool,
    lang: Lang,
    font_status: String,
}

impl HiFiApp {
    pub fn new(engine: PlaybackEngine, font_name: Option<String>) -> Self {
        let lang = Lang::Zh;
        let tr = Tr::new(lang);
        let exclusive_note_raw = {
            #[cfg(windows)]
            {
                match crate::engine::wasapi::probe_exclusive_default() {
                    Ok(info) => info.message,
                    Err(e) => format!("Exclusive probe failed: {e:#}"),
                }
            }
            #[cfg(not(windows))]
            {
                String::new()
            }
        };
        let font_status = match font_name {
            Some(n) => tr.tf("font_ok", n),
            None => tr.t("font_missing"),
        };
        Self {
            engine,
            library: Library::default(),
            dsp: DspSettings::default(),
            query: String::new(),
            selected: None,
            shuffle: false,
            mode: PlaybackMode::Sequential,
            ab_a: None,
            ab_b: None,
            status_line: tr.t("ready"),
            prefer_exclusive: false,
            exclusive_note_raw,
            advance_armed: true,
            lang,
            font_status,
        }
    }

    fn tr(&self) -> Tr {
        Tr::new(self.lang)
    }

    fn exclusive_note(&self) -> String {
        #[cfg(windows)]
        {
            self.exclusive_note_raw.clone()
        }
        #[cfg(not(windows))]
        {
            self.tr().t("exclusive_win_only")
        }
    }

    fn play_index(&mut self, idx: usize) {
        if let Some(t) = self.library.tracks.get(idx).cloned() {
            self.selected = Some(idx);
            self.engine
                .send(EngineCommand::LoadAndPlay(t.path.clone()));
            self.status_line = self.tr().tf("playing", &t.title);
        }
    }

    fn play_next(&mut self, dir: i32) {
        if self.library.tracks.is_empty() {
            return;
        }
        let n = self.library.tracks.len();
        let cur = self.selected.unwrap_or(0);
        let next = if self.shuffle {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut h = DefaultHasher::new();
            cur.hash(&mut h);
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .hash(&mut h);
            (h.finish() as usize) % n
        } else if self.mode == PlaybackMode::RepeatOne && dir > 0 {
            cur
        } else {
            let i = cur as isize + dir as isize;
            if i < 0 {
                if self.mode == PlaybackMode::RepeatAll {
                    n - 1
                } else {
                    0
                }
            } else if i as usize >= n {
                if self.mode == PlaybackMode::RepeatAll {
                    0
                } else {
                    n - 1
                }
            } else {
                i as usize
            }
        };
        self.play_index(next);
    }

    fn import_files(&mut self) {
        let filter = self.tr().t("audio_filter");
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(
                &filter,
                &["mp3", "flac", "wav", "ogg", "opus", "m4a", "aac", "aiff"],
            )
            .pick_files()
        {
            let n = self.library.add_files(files);
            self.status_line = self.tr().tf("imported_files", n);
        }
    }

    fn import_folder(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            let n = self.library.add_folder(&folder);
            self.status_line = self.tr().tf("imported_folder", n);
        }
    }

    fn apply_dsp(&mut self) {
        self.engine.send(EngineCommand::SetDsp(self.dsp.clone()));
    }

    fn set_lang(&mut self, lang: Lang) {
        self.lang = lang;
        let tr = self.tr();
        // Refresh status if it was the idle hint
        if self.library.tracks.is_empty() {
            self.status_line = tr.t("ready");
        }
        if self.font_status.contains('□')
            || self.font_status.contains("CJK")
            || self.font_status.contains("中文")
            || self.font_status.contains("font")
        {
            // keep previous font name if present after colon / 中文冒号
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
    }
}

impl eframe::App for HiFiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let snap = self.engine.snapshot();
        let tr = self.tr();

        if let (Some(a), Some(b)) = (self.ab_a, self.ab_b) {
            if snap.playing && snap.position_secs >= b {
                self.engine.send(EngineCommand::Seek(a));
            }
        }

        if snap.finished && self.advance_armed {
            self.advance_armed = false;
            match self.mode {
                PlaybackMode::RepeatOne => {
                    if let Some(i) = self.selected {
                        self.play_index(i);
                    }
                }
                _ => self.play_next(1),
            }
        } else if snap.playing {
            self.advance_armed = true;
        }

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("HiFi Player");
                ui.label(egui::RichText::new(tr.t("app_subtitle")).weak());
                ui.separator();
                ui.label(tr.t("lang"));
                if ui
                    .selectable_label(self.lang == Lang::Zh, "中文")
                    .clicked()
                {
                    self.set_lang(Lang::Zh);
                }
                if ui
                    .selectable_label(self.lang == Lang::En, "EN")
                    .clicked()
                {
                    self.set_lang(Lang::En);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(tr.t("import_folder")).clicked() {
                        self.import_folder();
                    }
                    if ui.button(tr.t("import_files")).clicked() {
                        self.import_files();
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label(tr.t("search"));
                ui.text_edit_singleline(&mut self.query);
                ui.label(&self.status_line);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(&self.font_status).small().weak());
                });
            });
        });

        egui::TopBottomPanel::bottom("bottom")
            .exact_height(120.0)
            .show(ctx, |ui| {
                let title = self
                    .selected
                    .and_then(|i| self.library.tracks.get(i))
                    .map(|t| t.title.clone())
                    .or_else(|| {
                        snap.path.as_ref().map(|p| {
                            p.file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "—".into())
                        })
                    })
                    .unwrap_or_else(|| "—".into());
                let out_mode = if snap.exclusive {
                    tr.t("exclusive")
                } else {
                    tr.t("shared")
                };
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.strong(title);
                        ui.label(&snap.status);
                        ui.label(format!(
                            "{} · {:.0} Hz · {}",
                            snap.device_name, snap.sample_rate, out_mode
                        ));
                    });
                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            if ui.button("⏮").clicked() {
                                self.play_next(-1);
                            }
                            if snap.playing {
                                if ui.button("⏸").clicked() {
                                    self.engine.send(EngineCommand::Pause);
                                }
                            } else if ui.button("▶").clicked() {
                                if snap.path.is_some() {
                                    self.engine.send(EngineCommand::Resume);
                                } else if let Some(i) = self.selected {
                                    self.play_index(i);
                                } else if !self.library.tracks.is_empty() {
                                    self.play_index(0);
                                }
                            }
                            if ui.button("⏭").clicked() {
                                self.play_next(1);
                            }
                            if ui
                                .selectable_label(self.shuffle, tr.t("shuffle"))
                                .clicked()
                            {
                                self.shuffle = !self.shuffle;
                            }
                            let mode_label = match self.mode {
                                PlaybackMode::Sequential => tr.t("repeat_seq"),
                                PlaybackMode::Shuffle => tr.t("shuffle"),
                                PlaybackMode::RepeatAll => tr.t("repeat_all"),
                                PlaybackMode::RepeatOne => tr.t("repeat_one"),
                            };
                            if ui
                                .button(format!("{}:{}", tr.t("repeat"), mode_label))
                                .clicked()
                            {
                                self.mode = match self.mode {
                                    PlaybackMode::Sequential => PlaybackMode::RepeatAll,
                                    PlaybackMode::RepeatAll => PlaybackMode::RepeatOne,
                                    PlaybackMode::RepeatOne => PlaybackMode::Sequential,
                                    PlaybackMode::Shuffle => PlaybackMode::Sequential,
                                };
                                self.engine.send(EngineCommand::SetMode(self.mode));
                            }
                            if ui.button("A-B").clicked() {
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
                        let mut pos = snap.position_secs as f32;
                        let dur = snap.duration_secs.max(0.001) as f32;
                        ui.horizontal(|ui| {
                            ui.label(format_time(snap.position_secs));
                            if ui
                                .add(egui::Slider::new(&mut pos, 0.0..=dur).show_value(false))
                                .changed()
                            {
                                self.engine.send(EngineCommand::Seek(pos as f64));
                            }
                            ui.label(format_time(snap.duration_secs));
                        });
                        ui.horizontal(|ui| {
                            ui.label(format!(
                                "RMS L {:.1} dB  R {:.1} dB",
                                crate::engine::dsp::gain_to_db(snap.rms_l),
                                crate::engine::dsp::gain_to_db(snap.rms_r)
                            ));
                            let (p1, p2) = (snap.peak_l, snap.peak_r);
                            let w = ui.available_width().max(40.0);
                            let h = 10.0;
                            let (rect, _) =
                                ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
                            ui.painter()
                                .rect_filled(rect, 2.0, egui::Color32::from_rgb(20, 24, 28));
                            let rw = rect.width() * p1.clamp(0.0, 1.0);
                            ui.painter().rect_filled(
                                egui::Rect::from_min_size(rect.min, egui::vec2(rw, h / 2.0)),
                                0.0,
                                egui::Color32::from_rgb(61, 156, 240),
                            );
                            let rw2 = rect.width() * p2.clamp(0.0, 1.0);
                            ui.painter().rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(rect.min.x, rect.min.y + h / 2.0),
                                    egui::vec2(rw2, h / 2.0),
                                ),
                                0.0,
                                egui::Color32::from_rgb(90, 209, 255),
                            );
                        });
                    });
                });
            });

        egui::SidePanel::right("dsp")
            .default_width(280.0)
            .show(ctx, |ui| {
                let tr = self.tr();
                ui.heading(tr.t("dsp"));
                let mut changed = false;
                changed |= ui
                    .add(egui::Slider::new(&mut self.dsp.volume, 0.0..=1.0).text(tr.t("volume")))
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.dsp.preamp_db, -24.0..=12.0)
                            .text(tr.t("preamp")),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut self.dsp.balance, -1.0..=1.0).text(tr.t("balance")),
                    )
                    .changed();

                ui.separator();
                ui.horizontal(|ui| {
                    changed |= ui.checkbox(&mut self.dsp.eq_on, tr.t("eq")).changed();
                    if ui.button(tr.t("flat")).clicked() {
                        self.dsp.eq_gains_db = DspSettings::eq_preset_flat();
                        changed = true;
                    }
                    if ui.button(tr.t("bass")).clicked() {
                        self.dsp.eq_gains_db = DspSettings::eq_preset_bass();
                        changed = true;
                    }
                    if ui.button(tr.t("rock")).clicked() {
                        self.dsp.eq_gains_db = DspSettings::eq_preset_rock();
                        changed = true;
                    }
                    if ui.button(tr.t("vocal")).clicked() {
                        self.dsp.eq_gains_db = DspSettings::eq_preset_vocal();
                        changed = true;
                    }
                });
                for i in 0..EQ_BANDS {
                    let label = if EQ_FREQS[i] >= 1000.0 {
                        format!("{:.0}k", EQ_FREQS[i] / 1000.0)
                    } else {
                        format!("{:.0}", EQ_FREQS[i])
                    };
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut self.dsp.eq_gains_db[i], -12.0..=12.0)
                                .text(label),
                        )
                        .changed();
                }

                ui.separator();
                changed |= ui
                    .checkbox(&mut self.dsp.crossfeed, tr.t("crossfeed"))
                    .changed();
                if self.dsp.crossfeed {
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut self.dsp.crossfeed_mix, 0.0..=0.7)
                                .text(tr.t("xf_mix")),
                        )
                        .changed();
                }
                changed |= ui
                    .checkbox(&mut self.dsp.surround, tr.t("surround"))
                    .changed();
                changed |= ui
                    .checkbox(&mut self.dsp.compressor, tr.t("compressor"))
                    .changed();
                changed |= ui.checkbox(&mut self.dsp.alc, tr.t("alc")).changed();
                changed |= ui.checkbox(&mut self.dsp.mono, tr.t("mono")).changed();
                changed |= ui
                    .checkbox(&mut self.dsp.phase_invert, tr.t("phase"))
                    .changed();
                changed |= ui
                    .checkbox(&mut self.dsp.swap_lr, tr.t("swap_lr"))
                    .changed();
                changed |= ui
                    .checkbox(&mut self.dsp.subsonic, tr.t("subsonic"))
                    .changed();
                changed |= ui
                    .checkbox(&mut self.dsp.ultrasonic, tr.t("ultrasonic"))
                    .changed();

                ui.separator();
                ui.label(tr.t("output"));
                ui.checkbox(&mut self.prefer_exclusive, tr.t("prefer_exclusive"));
                ui.label(egui::RichText::new(self.exclusive_note()).small().weak());
                ui.label(egui::RichText::new(tr.t("b_note")).small().weak());

                if changed {
                    self.apply_dsp();
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            let tr = self.tr();
            ui.heading(tr.tf("library", self.library.tracks.len()));
            let unknown_artist = tr.t("unknown_artist");
            let indices = self.library.filtered(&self.query);
            egui::ScrollArea::vertical().show(ui, |ui| {
                egui::Grid::new("tracks")
                    .striped(true)
                    .num_columns(4)
                    .show(ui, |ui| {
                        ui.strong("#");
                        ui.strong(tr.t("title"));
                        ui.strong(tr.t("artist"));
                        ui.strong(tr.t("folder"));
                        ui.end_row();
                        for (row, &idx) in indices.iter().enumerate() {
                            let title = self.library.tracks[idx].title.clone();
                            let artist = self.library.tracks[idx].display_artist(&unknown_artist);
                            let folder = {
                                let f = &self.library.tracks[idx].folder;
                                if f.is_empty() {
                                    tr.t("local")
                                } else {
                                    shorten(f, 40)
                                }
                            };
                            let selected = self.selected == Some(idx);
                            if ui
                                .selectable_label(selected, format!("{}", row + 1))
                                .clicked()
                            {
                                self.play_index(idx);
                            }
                            if ui.selectable_label(selected, title).clicked() {
                                self.play_index(idx);
                            }
                            ui.label(artist);
                            ui.label(folder);
                            ui.end_row();
                        }
                    });
            });
        });

        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.engine.send(EngineCommand::Shutdown);
    }
}

fn format_time(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".into();
    }
    let s = secs as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn shorten(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let t: String = s.chars().take(n.saturating_sub(1)).collect();
        format!("{t}…")
    }
}

#[allow(dead_code)]
fn _path_hint(p: PathBuf) -> PathBuf {
    p
}
