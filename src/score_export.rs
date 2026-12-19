//! Render a saved `.score.json` as the same staff pitch band the player shows.
//!
//! The output is a self-contained HTML file of continuous staff rows on a white
//! page. Each row is one staff of 5–20 seconds, with a one-second time scale
//! under the pitch lines.

use std::path::{Path, PathBuf};

use crate::engine::pitch::{
    accidental_mark, jianpu_degree, key_signature, key_signature_steps, midi_from_hz,
    note_accidental, spelled_note_name, staff_step_in_key, tonic_name, KeyEstimate,
};
use crate::align::AlignFile;
use crate::score::{self, ScoreFile};

/// Shortest printed row. The live player still pages every 4 seconds.
pub const ROW_SECS_MIN: u8 = 5;
pub const ROW_SECS_MAX: u8 = 20;
const COLS_PER_SEC: f64 = 48.0;
const PAGE_W: f32 = 1100.0;
/// Previous row height. The default printed row is one quarter of this.
const PAGE_H_FULL: f32 = 292.0;

const INK: &str = "#111111";
const INK_DIM: &str = "#333333";
const PAPER: &str = "#ffffff";
const BAND: &str = "#111111";
const PLOT_EDGE: f32 = 4.0;
/// Segoe UI Symbol ink size, as a fraction of the em. Measured from seguisym.ttf.
const TREBLE_INK_EM: f32 = 1.036;
const TREBLE_WIDTH_EM: f32 = 0.470;
const BASS_INK_EM: f32 = 0.640;
const BASS_WIDTH_EM: f32 = 0.605;
const ACCIDENTAL_INK_EM: f32 = 0.700;
/// Treble ink is a little taller than the five lines; bass matches them.
const TREBLE_SPACES: f32 = 5.0;
const BASS_SPACES: f32 = 4.0;
/// Key signature may be a little taller than one staff space.
const KEY_SIG_SPACES: f32 = 1.2;
/// A mark on a staff line stays within that line's space.
const ACCIDENTAL_SPACES: f32 = 1.0;
/// SVG `dominant-baseline="middle"` sits at half the x-height. Ink centers
/// are higher in the em, so the text y has to move down to land on the line.
const SVG_MIDDLE_EM: f32 = 0.25;
/// Treble spiral that wraps the G line, in em above the baseline.
const TREBLE_ANCHOR_EM: f32 = 0.196;
/// Midpoint of the bass-clef dots, in em above the baseline.
const BASS_ANCHOR_EM: f32 = 0.446;
/// Segoe UI Symbol galley center sits this far above the baseline (hhea).
const SEGOE_GALLEY_CENTER_EM: f32 = (2210.0 - (2210.0 + 514.0) / 2.0) / 2048.0;
/// Sharp and natural cross at the box center. A flat's notehead is the lower half.
const SHARP_CENTER_EM: f32 = 0.350;
const FLAT_HEAD_EM: f32 = 0.170;

pub struct ClefLayout {
    pub font_px: f32,
    pub ink_w: f32,
    /// Staff step the clef's musical anchor sits on.
    pub anchor_step: f32,
    pub center_em: f32,
}

/// Clef size from the five-line staff. One staff space is two diatonic steps.
pub fn clef_layout(bass: bool, step_h: f32, main_lo: i32) -> ClefLayout {
    let space = (step_h * 2.0).max(0.5);
    if bass {
        let font_px = BASS_SPACES * space / BASS_INK_EM;
        ClefLayout {
            font_px,
            ink_w: font_px * BASS_WIDTH_EM,
            anchor_step: main_lo as f32 + 6.0,
            center_em: BASS_ANCHOR_EM,
        }
    } else {
        let font_px = TREBLE_SPACES * space / TREBLE_INK_EM;
        ClefLayout {
            font_px,
            ink_w: font_px * TREBLE_WIDTH_EM,
            anchor_step: main_lo as f32 + 2.0,
            center_em: TREBLE_ANCHOR_EM,
        }
    }
}

pub fn accidental_font(step_h: f32) -> f32 {
    accidental_px(step_h, ACCIDENTAL_SPACES)
}

pub fn key_signature_font(step_h: f32) -> f32 {
    accidental_px(step_h, KEY_SIG_SPACES)
}

fn accidental_px(step_h: f32, spaces: f32) -> f32 {
    let space = (step_h * 2.0).max(0.5);
    spaces * space / ACCIDENTAL_INK_EM
}

/// SVG y that puts a middle-aligned glyph's musical center on `staff_y`.
pub fn glyph_center_y(staff_y: f32, font_px: f32, ink_center_em: f32) -> f32 {
    staff_y + (ink_center_em - SVG_MIDDLE_EM) * font_px
}

/// egui `LEFT_CENTER` y that puts the same musical center on `staff_y`.
pub fn clef_egui_y(staff_y: f32, font_px: f32, anchor_em: f32) -> f32 {
    staff_y + (anchor_em - SEGOE_GALLEY_CENTER_EM) * font_px
}

/// Flat heads sit low in the glyph; sharps and naturals cross at mid-height.
pub fn accidental_center_em(alter: i8) -> f32 {
    if alter < 0 {
        FLAT_HEAD_EM
    } else {
        SHARP_CENTER_EM
    }
}

#[derive(Clone, Debug)]
pub struct StaffExport {
    pub title: String,
    pub f_min: f32,
    pub f_max: f32,
    pub staff_min_hz: f32,
    pub staff_max_hz: f32,
    pub show_notes: bool,
    pub show_jianpu: bool,
    /// Seconds on each printed row, clamped to 5–20.
    pub row_secs: u8,
    /// Row height as a percent of the new default. 100 is one quarter of the
    /// previous row; 400 restores that previous height.
    pub row_height: u16,
    /// Dashed lines above the five solid staff lines, 0–4.
    pub ledger_above: u8,
    /// Dashed lines below the five solid staff lines, 0–4.
    pub ledger_below: u8,
    /// Note-name and solfège size in the exported SVG.
    pub font_size: f32,
    /// True when the size was chosen explicitly instead of the row default.
    pub font_custom: bool,
    /// Time-scale size. None follows two sizes under the note-name default.
    pub time_font_size: Option<f32>,
    /// Lyric size under the staff. None keeps the current default of 11.
    pub lyric_font_size: Option<f32>,
    /// Draw aligned lyrics under the staff when an alignment is supplied.
    pub show_lyrics: bool,
    /// Also draw pinyin and tone under each lyric character.
    pub show_pinyin_tone: bool,
}

impl Default for StaffExport {
    fn default() -> Self {
        Self {
            title: String::new(),
            f_min: 50.0,
            f_max: 1600.0,
            staff_min_hz: 0.0,
            staff_max_hz: 0.0,
            show_notes: true,
            show_jianpu: false,
            row_secs: 10,
            row_height: 100,
            ledger_above: 2,
            ledger_below: 2,
            font_size: default_export_font(10),
            font_custom: false,
            time_font_size: None,
            lyric_font_size: None,
            show_lyrics: true,
            show_pinyin_tone: false,
        }
    }
}

pub const EXPORT_FONT_CHOICES: [f32; 16] = [
    5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 20.0,
];

/// Staff stroke at row height 200. Shorter rows thin the five lines and the
/// dashed ledger lines in proportion; taller rows thicken them the same way.
const STAFF_STROKE: f32 = 1.8;
const LEDGER_STROKE: f32 = 1.2;
const STROKE_REF_HEIGHT: u16 = 200;

/// 100 is the default, one quarter of the previous row. 50 and 75 are shorter;
/// 150 through 400 are taller, and 400 is the previous height.
pub const ROW_HEIGHT_CHOICES: [u16; 7] = [50, 75, 100, 150, 200, 300, 400];

pub fn clamp_row_secs(n: u8) -> u8 {
    n.clamp(ROW_SECS_MIN, ROW_SECS_MAX)
}

pub fn clamp_row_height(n: u16) -> u16 {
    ROW_HEIGHT_CHOICES
        .iter()
        .copied()
        .min_by_key(|choice| (*choice as i32 - n as i32).abs())
        .unwrap_or(100)
}

pub fn page_height(percent: u16) -> f32 {
    (PAGE_H_FULL * clamp_row_height(percent) as f32 / 400.0).round()
}

fn staff_strokes(page_h: f32) -> (f32, f32) {
    let scale = page_h / page_height(STROKE_REF_HEIGHT);
    (STAFF_STROKE * scale, LEDGER_STROKE * scale)
}

/// Older libraries stored 1–4 frames of 5 seconds. Map that onto a row length.
pub fn row_secs_from_frames(frames: u8) -> u8 {
    clamp_row_secs(frames.clamp(1, 4).saturating_mul(5))
}

/// A 5-second row keeps the earlier size. Longer rows default two sizes larger.
pub fn default_export_font(row_secs: u8) -> f32 {
    if clamp_row_secs(row_secs) <= ROW_SECS_MIN {
        12.0
    } else {
        14.0
    }
}

/// Time labels default two sizes under the note-name default for that row.
pub fn default_time_font(row_secs: u8) -> f32 {
    (default_export_font(row_secs) - 2.0).max(EXPORT_FONT_CHOICES[0])
}

/// Lyric characters keep the earlier fixed size unless the user picks another.
pub fn default_lyric_font() -> f32 {
    11.0
}

pub fn resolved_lyric_font(opts: &StaffExport) -> f32 {
    opts.lyric_font_size
        .map(clamp_export_font)
        .unwrap_or_else(default_lyric_font)
}

pub fn pinyin_font(lyric_font: f32) -> f32 {
    (lyric_font * 8.0 / 11.0).max(EXPORT_FONT_CHOICES[0])
}

pub fn lyric_lane_height(lyric_font: f32, show_pinyin: bool) -> f32 {
    if show_pinyin {
        lyric_font + pinyin_font(lyric_font) + 3.0
    } else {
        lyric_font + 3.0
    }
}

pub fn clamp_export_font(size: f32) -> f32 {
    EXPORT_FONT_CHOICES
        .iter()
        .copied()
        .min_by(|a, b| {
            (a - size)
                .abs()
                .partial_cmp(&(b - size).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(12.0)
}

fn label_box(name: &str, font: f32) -> (f32, f32) {
    let height = (font + 4.0).max(if font < 10.0 { font + 3.0 } else { 16.0 });
    let width = name.chars().count() as f32 * font * 0.64 + 6.0;
    (width, height)
}

pub fn html_path(score_json: &Path) -> PathBuf {
    let stem = score_json
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".json"))
        .unwrap_or("score");
    score_json.with_file_name(format!("{stem}.html"))
}

pub fn write_html(path: &Path, score: &ScoreFile, opts: &StaffExport) -> Result<(), String> {
    write_html_aligned(path, score, opts, None)
}

pub fn write_html_aligned(
    path: &Path,
    score: &ScoreFile,
    opts: &StaffExport,
    align: Option<&AlignFile>,
) -> Result<(), String> {
    let html = render_html_aligned(score, opts, align);
    std::fs::write(path, html).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn render_html(score: &ScoreFile, opts: &StaffExport) -> String {
    render_html_aligned(score, opts, None)
}

pub fn render_html_aligned(
    score: &ScoreFile,
    opts: &StaffExport,
    align: Option<&AlignFile>,
) -> String {
    let duration = score_duration(score);
    let (f_min, f_max, staff_min, staff_max) = resolved_ranges(score, opts);
    let chosen = clamp_row_secs(opts.row_secs);
    let chosen_height = clamp_row_height(opts.row_height);
    let font = clamp_export_font(opts.font_size);
    let font_auto = if opts.font_custom { "false" } else { "true" };
    let time_font = opts
        .time_font_size
        .map(clamp_export_font)
        .unwrap_or_else(|| default_time_font(chosen));
    let time_auto = if opts.time_font_size.is_some() {
        "false"
    } else {
        "true"
    };
    let lyric_font = resolved_lyric_font(opts);
    let notes_checked = if opts.show_notes && !opts.show_jianpu {
        " checked"
    } else {
        ""
    };
    let jianpu_checked = if opts.show_jianpu { " checked" } else { "" };
    let mut font_options = String::new();
    let mut time_options = String::new();
    let mut lyric_options = String::new();
    for size in EXPORT_FONT_CHOICES {
        let selected = if (size - font).abs() < 0.1 {
            " selected"
        } else {
            ""
        };
        font_options.push_str(&format!(
            "<option value=\"{size:.0}\"{selected}>{size:.0}</option>"
        ));
        let time_selected = if (size - time_font).abs() < 0.1 {
            " selected"
        } else {
            ""
        };
        time_options.push_str(&format!(
            "<option value=\"{size:.0}\"{time_selected}>{size:.0}</option>"
        ));
        let lyric_selected = if (size - lyric_font).abs() < 0.1 {
            " selected"
        } else {
            ""
        };
        lyric_options.push_str(&format!(
            "<option value=\"{size:.0}\"{lyric_selected}>{size:.0}</option>"
        ));
    }
    let title = if opts.title.trim().is_empty() {
        "CHIFI staff".to_string()
    } else {
        opts.title.clone()
    };
    let mut sec_options = String::new();
    for secs in ROW_SECS_MIN..=ROW_SECS_MAX {
        let selected = if secs == chosen { " selected" } else { "" };
        sec_options.push_str(&format!(
            "<option value=\"{secs}\"{selected}>{secs}</option>"
        ));
    }
    let mut height_options = String::new();
    for height in ROW_HEIGHT_CHOICES {
        let selected = if height == chosen_height { " selected" } else { "" };
        height_options.push_str(&format!(
            "<option value=\"{height}\"{selected}>{height}</option>"
        ));
    }
    let mut body = String::new();
    for secs in ROW_SECS_MIN..=ROW_SECS_MAX {
        for height in ROW_HEIGHT_CHOICES {
            if secs != chosen && height != chosen_height {
                continue;
            }
            let active = if secs == chosen && height == chosen_height {
                " active"
            } else {
                ""
            };
            body.push_str(&format!(
                "<div class=\"span-set{active}\" data-secs=\"{secs}\" data-height=\"{height}\">\n"
            ));
            let mut start = 0.0;
            let mut page_h = page_height(height);
            if opts.show_lyrics && align.is_some_and(|align| align.has_syllables()) {
                page_h += lyric_lane_height(lyric_font, opts.show_pinyin_tone);
            }
            while start < duration - 0.001 {
                body.push_str("<figure class=\"row\">\n");
                body.push_str(&render_page(
                    score,
                    start,
                    secs as f64,
                    page_h,
                    f_min,
                    f_max,
                    staff_min,
                    staff_max,
                    opts,
                    align,
                ));
                body.push_str("</figure>\n");
                start += secs as f64;
            }
            body.push_str("</div>\n");
        }
    }
    format!(
        "<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n\
         <title>{title}</title>\n<style>\n\
         html,body{{margin:0;background:#fff;color:#111;font-family:\"Segoe UI\",\"Microsoft YaHei\",sans-serif;}}\n\
         header{{padding:16px 20px 8px;}}\n\
         h1{{margin:0 0 6px;font-size:20px;font-weight:600;}}\n\
         p{{margin:0 0 10px;color:#333;font-size:13px;}}\n\
         .layout{{display:flex;gap:6px;align-items:center;flex-wrap:wrap;}}\n\
         .layout span{{font-size:13px;color:#333;}}\n\
         .layout button{{border:1px solid #111;background:#fff;color:#111;padding:3px 10px;cursor:pointer;}}\n\
         .layout button.active{{background:#111;color:#fff;}}\n\
         .layout select{{border:1px solid #111;background:#fff;color:#111;padding:2px 6px;}}\n\
         .layout label{{font-size:13px;color:#333;display:flex;gap:4px;align-items:center;}}\n\
         main{{padding:8px 16px 24px;}}\n\
         .span-set{{display:none;flex-direction:column;gap:12px;}}\n\
         .span-set.active{{display:flex;}}\n\
         figure.row{{margin:0;}}\n\
         svg{{width:100%;height:auto;background:#fff;border:1px solid #ccc;display:block;}}\n\
         @media print{{.layout{{display:none;}} figure.row{{break-inside:avoid;}}}}\n\
         </style>\n</head>\n<body>\n<header>\n<h1>{title}</h1>\n\
         <p>与播放器五线谱相同的音高带：横轴时间，纵轴绝对音高。每行一段连续的谱，时间刻度在下方，每秒一格。</p>\n\
         <div class=\"layout\"><span>每行</span>\
         <select id=\"row-secs\">{sec_options}</select>\
         <span>秒</span>\
         <span>高度</span>\
         <select id=\"row-height\">{height_options}</select>\
         <span>音名</span>\
         <select id=\"font-size\">{font_options}</select>\
         <span>时间</span>\
         <select id=\"time-font\">{time_options}</select>\
         <span>歌词</span>\
         <select id=\"lyric-font\">{lyric_options}</select>\
         <label><input type=\"checkbox\" id=\"show-notes\"{notes_checked}> 音名</label>\
         <label><input type=\"checkbox\" id=\"show-jianpu\"{jianpu_checked}> 唱名</label></div>\n\
         </header>\n<main id=\"staff\">\n{body}</main>\n\
         <script>\n\
         (function(){{\n\
           var fontSelect=document.getElementById('font-size');\n\
           var timeSelect=document.getElementById('time-font');\n\
           var lyricSelect=document.getElementById('lyric-font');\n\
           var rowSelect=document.getElementById('row-secs');\n\
           var heightSelect=document.getElementById('row-height');\n\
           var fontAuto={font_auto};\n\
           var timeAuto={time_auto};\n\
           var notesBox=document.getElementById('show-notes');\n\
           var jianpuBox=document.getElementById('show-jianpu');\n\
           function setLabels(){{\n\
             var notes=notesBox && notesBox.checked;\n\
             var jianpu=jianpuBox && jianpuBox.checked;\n\
             document.querySelectorAll('g.note-names').forEach(function(g){{ g.style.display=notes?'':'none'; }});\n\
             document.querySelectorAll('g.jianpu-names,text.jianpu-names').forEach(function(g){{ g.style.display=jianpu?'':'none'; }});\n\
             document.querySelectorAll('g.accidentals').forEach(function(g){{ g.style.display=(!notes && !jianpu)?'':'none'; }});\n\
           }}\n\
           function setFont(size){{\n\
             size=parseFloat(size);\n\
             document.querySelectorAll('text.note-label,text.line-name,text.key-mark').forEach(function(el){{\n\
               el.setAttribute('font-size', String(size));\n\
             }});\n\
             document.querySelectorAll('rect.note-label-bg').forEach(function(rect){{\n\
               var text=rect.nextElementSibling;\n\
               var label=text ? text.textContent : '';\n\
               var oldH=parseFloat(rect.getAttribute('height'));\n\
               var y=parseFloat(rect.getAttribute('y'));\n\
               var cy=y+oldH/2;\n\
               var h=size<10 ? size+4 : Math.max(16, size+4);\n\
               var w=label.length*size*0.64+6;\n\
               rect.setAttribute('width', String(w));\n\
               rect.setAttribute('height', String(h));\n\
               rect.setAttribute('y', String(cy-h/2));\n\
               if(text){{\n\
                 text.setAttribute('y', String(cy));\n\
                 text.setAttribute('x', String(parseFloat(rect.getAttribute('x'))+3));\n\
               }}\n\
             }});\n\
             if(fontSelect) fontSelect.value=String(size);\n\
           }}\n\
           function setTimeFont(size){{\n\
             size=parseFloat(size);\n\
             document.querySelectorAll('text.time-mark').forEach(function(el){{\n\
               el.setAttribute('font-size', String(size));\n\
               var svg=el.ownerSVGElement;\n\
               var axis=parseFloat(svg.getAttribute('data-axis-y'));\n\
               var pageH=parseFloat(svg.getAttribute('data-page-h'));\n\
               el.setAttribute('y', String(Math.min(axis+size*0.85+3, pageH-2)));\n\
             }});\n\
             if(timeSelect) timeSelect.value=String(size);\n\
           }}\n\
           function setLyricFont(size){{\n\
             size=parseFloat(size);\n\
             var py=Math.max(5, size*8/11);\n\
             document.querySelectorAll('text.lyric').forEach(function(el){{\n\
               el.setAttribute('font-size', String(size));\n\
             }});\n\
             document.querySelectorAll('text.lyric-py').forEach(function(el){{\n\
               el.setAttribute('font-size', String(py));\n\
             }});\n\
             if(lyricSelect) lyricSelect.value=String(size);\n\
           }}\n\
           function setView(){{\n\
             var secs=rowSelect ? String(parseInt(rowSelect.value,10)) : '{chosen}';\n\
             var height=heightSelect ? String(parseInt(heightSelect.value,10)) : '{chosen_height}';\n\
             var exact=document.querySelector('.span-set[data-secs=\"'+secs+'\"][data-height=\"'+height+'\"]');\n\
             if(!exact){{\n\
               exact=document.querySelector('.span-set[data-secs=\"'+secs+'\"]');\n\
               if(exact && heightSelect) heightSelect.value=exact.getAttribute('data-height');\n\
             }}\n\
             if(!exact){{\n\
               exact=document.querySelector('.span-set[data-height=\"'+height+'\"]');\n\
               if(exact && rowSelect) rowSelect.value=exact.getAttribute('data-secs');\n\
             }}\n\
             document.querySelectorAll('.span-set').forEach(function(set){{\n\
               set.classList.toggle('active', set===exact);\n\
             }});\n\
             if(exact){{\n\
               var secsNow=parseInt(exact.getAttribute('data-secs'),10);\n\
               if(fontAuto) setFont(secsNow<=5 ? 12 : 14);\n\
               if(timeAuto) setTimeFont(secsNow<=5 ? 10 : 12);\n\
             }}\n\
           }}\n\
           if(rowSelect) rowSelect.addEventListener('change', setView);\n\
           if(heightSelect) heightSelect.addEventListener('change', setView);\n\
           if(fontSelect) fontSelect.addEventListener('change', function(){{ fontAuto=false; setFont(fontSelect.value); }});\n\
           if(timeSelect) timeSelect.addEventListener('change', function(){{ timeAuto=false; setTimeFont(timeSelect.value); }});\n\
           if(lyricSelect) lyricSelect.addEventListener('change', function(){{ setLyricFont(lyricSelect.value); }});\n\
           if(notesBox) notesBox.addEventListener('change', function(){{ if(notesBox.checked && jianpuBox) jianpuBox.checked=false; setLabels(); }});\n\
           if(jianpuBox) jianpuBox.addEventListener('change', function(){{ if(jianpuBox.checked && notesBox) notesBox.checked=false; setLabels(); }});\n\
           setView();\n\
           setFont({font});\n\
           setTimeFont({time_font});\n\
           setLyricFont({lyric_font});\n\
           setLabels();\n\
         }})();\n\
         </script>\n</body>\n</html>\n",
        title = xml_escape(&title),
        chosen = chosen,
        chosen_height = chosen_height,
        font = font,
        time_font = time_font,
        lyric_font = lyric_font,
        sec_options = sec_options,
        height_options = height_options,
        font_auto = font_auto,
        font_options = font_options,
        time_options = time_options,
        lyric_options = lyric_options,
        notes_checked = notes_checked,
        jianpu_checked = jianpu_checked,
    )
}

fn score_duration(score: &ScoreFile) -> f64 {
    let from_hz = score.hz.len() as f64 * score.hop_secs.max(0.0);
    let from_notes = score
        .notes
        .last()
        .map(|note| note.end_secs)
        .unwrap_or(0.0);
    from_hz.max(from_notes).max(ROW_SECS_MIN as f64)
}

fn resolved_ranges(score: &ScoreFile, opts: &StaffExport) -> (f32, f32, f32, f32) {
    let mut f_min = opts.f_min.clamp(30.0, 500.0);
    let mut f_max = opts.f_max.clamp(500.0, 4000.0);
    if f_max <= f_min + 1.0 {
        f_min = 50.0;
        f_max = 1600.0;
    }
    let (mut staff_min, mut staff_max) = if opts.staff_max_hz > opts.staff_min_hz + 1.0 {
        (opts.staff_min_hz, opts.staff_max_hz)
    } else {
        infer_staff_range(score, f_min, f_max)
    };
    staff_min = staff_min.clamp(30.0, 4000.0);
    staff_max = staff_max.clamp(30.0, 4000.0);
    if staff_max <= staff_min + 1.0 {
        staff_min = f_min;
        staff_max = f_max;
    }
    (f_min, f_max, staff_min, staff_max)
}

fn infer_staff_range(score: &ScoreFile, f_min: f32, f_max: f32) -> (f32, f32) {
    let mut lo = f32::INFINITY;
    let mut hi = 0.0f32;
    for note in &score.notes {
        let hz = 440.0 * 2.0f32.powf((note.midi as f32 - 69.0) / 12.0);
        lo = lo.min(hz);
        hi = hi.max(hz);
    }
    if !lo.is_finite() || hi <= lo {
        return (f_min, f_max);
    }
    let mut staff_min = (lo / 1.12).max(30.0);
    let mut staff_max = (hi * 1.12).min(4000.0);
    if staff_clef_bass(staff_min, staff_max) {
        staff_min = staff_min.min(98.00); // G2
        staff_max = staff_max.max(220.00); // A3
    } else {
        staff_min = staff_min.min(329.63); // E4
        staff_max = staff_max.max(698.46); // F5
    }
    (staff_min, staff_max)
}

fn push_note_labels(
    svg: &mut String,
    runs: &[(usize, usize, i32, usize)],
    n: f32,
    plot_left: f32,
    plot_right: f32,
    plot_top: f32,
    plot_bottom: f32,
    plot_w: f32,
    band_h: f32,
    font: f32,
    key: Option<KeyEstimate>,
    y_for_step: &dyn Fn(f32) -> f32,
    name_of: impl Fn(i32) -> String,
) {
    let mut last_label_x = [f32::NEG_INFINITY; 2];
    for (start, end, note, _) in runs.iter().filter(|run| run.1 > run.0) {
        let step = staff_step_in_key(*note as f32, key);
        let y = y_for_step(step);
        if y < plot_top - 1.0 || y > plot_bottom + 1.0 {
            continue;
        }
        let x0 = plot_left + (*start as f32 / n) * plot_w;
        let name = name_of(*note);
        let (label_w, label_h) = label_box(&name, font);
        let above_y = y - band_h * 0.5 - 2.0 - label_h;
        let below_y = y + band_h * 0.5 + 2.0;
        let can_above = above_y >= plot_top + 1.0;
        let can_below = below_y + label_h <= plot_bottom - 1.0;
        let mut lane = if can_above || !can_below { 0usize } else { 1usize };
        if x0 < last_label_x[lane] + 2.0 {
            let other = 1 - lane;
            let other_ok = if other == 0 { can_above } else { can_below };
            if other_ok && x0 >= last_label_x[other] + 2.0 {
                lane = other;
            }
        }
        let label_x = x0.min(plot_right - label_w).max(plot_left);
        let label_y = if lane == 0 { above_y } else { below_y };
        last_label_x[lane] = label_x + label_w;
        svg.push_str(&format!(
            "<rect class=\"note-label-bg\" x=\"{label_x:.1}\" y=\"{label_y:.1}\" width=\"{label_w:.1}\" height=\"{label_h:.1}\" rx=\"2\" fill=\"{PAPER}\" fill-opacity=\"0.92\"/>\n\
             <text class=\"note-label\" x=\"{:.1}\" y=\"{:.1}\" fill=\"{INK}\" font-size=\"{font:.0}\" font-family=\"Consolas,monospace\" dominant-baseline=\"middle\">{}</text>\n",
            label_x + 3.0,
            label_y + label_h * 0.5,
            xml_escape(&name)
        ));
        let _ = end;
    }
}

fn format_clock(secs: f64) -> String {
    let whole = secs.round().max(0.0) as i64;
    format!("{}:{:02}", whole.div_euclid(60), whole.rem_euclid(60))
}

fn render_page(
    score: &ScoreFile,
    start_secs: f64,
    row_secs: f64,
    page_h: f32,
    f_min: f32,
    f_max: f32,
    staff_min_hz: f32,
    staff_max_hz: f32,
    opts: &StaffExport,
    align: Option<&AlignFile>,
) -> String {
    let cols = ((row_secs * COLS_PER_SEC).round() as usize).max(1);
    let contour = score::contour_window(score, start_secs, row_secs, cols);
    let runs = score::runs_window(score, start_secs, row_secs, cols);
    let font = clamp_export_font(opts.font_size);
    let time_font = opts
        .time_font_size
        .map(clamp_export_font)
        .unwrap_or_else(|| default_time_font(row_secs.round() as u8));
    let plot_right = PAGE_W - PLOT_EDGE;
    let plot_top = 4.0_f32.min(page_h * 0.12).max(2.0);
    let lyric_on = opts.show_lyrics && align.is_some_and(|align| align.has_syllables());
    let lyric_font = resolved_lyric_font(opts);
    let lyric_h = if lyric_on {
        lyric_lane_height(lyric_font, opts.show_pinyin_tone)
    } else {
        0.0
    };
    let time_pad = (font.max(time_font) + 12.0).clamp(14.0, page_h * 0.62);
    let bottom_pad = (time_pad + lyric_h).clamp(14.0, page_h * 0.78);
    let plot_bottom = (page_h - bottom_pad).max(plot_top + 6.0);
    let plot_h = (plot_bottom - plot_top).max(1.0);

    let bass = staff_clef_bass(staff_min_hz, staff_max_hz);
    let (main_lo, main_hi) = if bass { (18, 26) } else { (30, 38) };
    let above = (opts.ledger_above as i32).clamp(0, 4);
    let below = (opts.ledger_below as i32).clamp(0, 4);
    let step_lo = (main_lo - below * 2) as f32 - 0.8;
    let step_hi = (main_hi + above * 2) as f32 + 0.8;
    let y_for_step = |step: f32| -> f32 {
        plot_top + (step_hi - step) / (step_hi - step_lo) * plot_h
    };
    let step_h = plot_h / (step_hi - step_lo).max(1.0);
    let key = score.key();
    let signature = key.map(|k| key_signature(k.tonic_pc, k.minor));
    let sig_count = signature.map(|sig| sig.count).unwrap_or(0);
    let clef = clef_layout(bass, step_h, main_lo);
    let space = (step_h * 2.0).max(0.5);
    let sig_size = key_signature_font(step_h);
    let mark_size = accidental_font(step_h);
    let acc_w = sig_size * 0.46;
    let sig_x = 4.0 + clef.ink_w + space * 0.35;
    let gutter = if sig_count == 0 {
        4.0 + clef.ink_w + space * 0.55
    } else {
        sig_x + sig_count as f32 * acc_w + space * 0.3
    };
    let plot_left = gutter + PLOT_EDGE;
    let plot_w = (plot_right - plot_left).max(1.0);
    // Staff lines run under the clef and key signature, as on a written staff.
    let staff_left = 2.0;
    let (staff_stroke, ledger_stroke) = staff_strokes(page_h);
    let axis_y = plot_bottom + lyric_h + 1.0;
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {PAGE_W} {page_h}\" data-page-w=\"{PAGE_W}\" data-page-h=\"{page_h}\" data-axis-y=\"{axis_y:.1}\" data-gutter=\"{gutter:.0}\" role=\"img\">\n\
         <rect width=\"{PAGE_W}\" height=\"{page_h}\" fill=\"{PAPER}\"/>\n"
    );
    svg.push_str(&format!(
        "<line x1=\"{plot_left:.1}\" x2=\"{plot_right:.1}\" y1=\"{axis_y:.1}\" y2=\"{axis_y:.1}\" stroke=\"{INK_DIM}\" stroke-width=\"1\"/>\n"
    ));
    let end_secs = start_secs + row_secs;
    let mut tick = start_secs.ceil();
    if (tick - start_secs).abs() > 0.001 && start_secs.fract().abs() < 0.001 {
        tick = start_secs;
    }
    while tick <= end_secs + 0.001 {
        let x = plot_left + ((tick - start_secs) / row_secs) as f32 * plot_w;
        svg.push_str(&format!(
            "<line x1=\"{x:.1}\" x2=\"{x:.1}\" y1=\"{axis_y:.1}\" y2=\"{:.1}\" stroke=\"{INK}\" stroke-width=\"1\"/>\n",
            axis_y + 6.0
        ));
        let anchor = if x > plot_right - 28.0 {
            "end"
        } else if x < plot_left + 28.0 {
            "start"
        } else {
            "middle"
        };
        svg.push_str(&format!(
            "<text class=\"time-mark\" x=\"{x:.1}\" y=\"{:.1}\" fill=\"{INK_DIM}\" font-size=\"{time_font:.1}\" font-family=\"Consolas,monospace\" text-anchor=\"{anchor}\">{}</text>\n",
            (axis_y + time_font * 0.85 + 3.0).min(page_h - 2.0),
            format_clock(tick)
        ));
        tick += 1.0;
    }

    let first_line = step_lo.ceil() as i32;
    let last_line = step_hi.floor() as i32;
    for step in first_line..=last_line {
        if step.rem_euclid(2) != 0 {
            continue;
        }
        let y = y_for_step(step as f32);
        if y < plot_top - 0.5 || y > plot_bottom + 0.5 {
            continue;
        }
        if (main_lo..=main_hi).contains(&step) {
            svg.push_str(&format!(
                "<line x1=\"{staff_left:.1}\" x2=\"{plot_right:.1}\" y1=\"{y:.1}\" y2=\"{y:.1}\" stroke=\"{INK}\" stroke-width=\"{staff_stroke:.2}\"/>\n"
            ));
        } else {
            svg.push_str(&format!(
                "<line x1=\"{staff_left:.1}\" x2=\"{plot_right:.1}\" y1=\"{y:.1}\" y2=\"{y:.1}\" stroke=\"{INK_DIM}\" stroke-width=\"{ledger_stroke:.2}\" stroke-dasharray=\"6 4\"/>\n"
            ));
        }
    }

    let glyph = if bass { "\u{1D122}" } else { "\u{1D11E}" };
    let y = glyph_center_y(y_for_step(clef.anchor_step), clef.font_px, clef.center_em);
    svg.push_str("<g class=\"clef\">\n");
    svg.push_str(&format!(
        "<text x=\"4\" y=\"{y:.1}\" fill=\"{INK}\" font-size=\"{:.1}\" font-family=\"Segoe UI Symbol,Apple Symbols,serif\" dominant-baseline=\"middle\">{glyph}</text>\n",
        clef.font_px
    ));
    svg.push_str("</g>\n");
    if let Some(sig) = signature {
        let marks = key_signature_steps(sig, bass);
        if !marks.is_empty() {
            svg.push_str("<g class=\"key-signature\">\n");
            let size = sig_size;
            for (i, (step, alter)) in marks.iter().enumerate() {
                let x = sig_x + i as f32 * acc_w;
                let y = glyph_center_y(
                    y_for_step(*step as f32),
                    size,
                    accidental_center_em(*alter),
                );
                svg.push_str(&format!(
                    "<text x=\"{x:.1}\" y=\"{y:.1}\" fill=\"{INK}\" font-size=\"{size:.1}\" font-family=\"Segoe UI Symbol,Apple Symbols,serif\" dominant-baseline=\"middle\">{}</text>\n",
                    accidental_mark(*alter)
                ));
            }
            svg.push_str("</g>\n");
        }
    }

    {
        let key_text = match key {
            Some(k) => {
                let name = tonic_name(k.tonic_pc, k.minor);
                if k.minor {
                    format!("6={name}")
                } else {
                    format!("1={name}")
                }
            }
            None => "1=?".to_string(),
        };
        svg.push_str(&format!(
            "<text class=\"key-mark jianpu-names\" x=\"{:.1}\" y=\"{:.1}\" fill=\"{INK}\" font-size=\"{font:.0}\" font-family=\"Consolas,monospace\" text-anchor=\"end\">{}</text>\n",
            plot_right - 4.0,
            plot_top + font + 1.0,
            xml_escape(&key_text)
        ));
    }

    let n = contour.cols.max(1) as f32;
    let band_h = (step_h * 0.78).clamp(2.5, 9.0);
    for (start, end, note, _) in runs.iter().filter(|run| run.1 > run.0) {
        let step = staff_step_in_key(*note as f32, key);
        let y = y_for_step(step);
        if y < plot_top - 1.0 || y > plot_bottom + 1.0 {
            continue;
        }
        let x0 = plot_left + (*start as f32 / n) * plot_w;
        let x1 = plot_left + (*end as f32 / n) * plot_w;
        let band_w = (x1 - 0.5).max(x0 + 1.0) - x0;
        svg.push_str(&format!(
            "<rect class=\"note-bar\" x=\"{x0:.1}\" y=\"{:.1}\" width=\"{band_w:.1}\" height=\"{band_h:.1}\" rx=\"1\" fill=\"{BAND}\" fill-opacity=\"0.78\"/>\n",
            y - band_h * 0.5
        ));
    }
    svg.push_str("<g class=\"note-names\">\n");
    push_note_labels(
        &mut svg,
        &runs,
        n,
        plot_left,
        plot_right,
        plot_top,
        plot_bottom,
        plot_w,
        band_h,
        font,
        key,
        &y_for_step,
        |midi| spelled_note_name(midi, key),
    );
    svg.push_str("</g>\n<g class=\"jianpu-names\">\n");
    push_note_labels(
        &mut svg,
        &runs,
        n,
        plot_left,
        plot_right,
        plot_top,
        plot_bottom,
        plot_w,
        band_h,
        font,
        key,
        &y_for_step,
        |midi| jianpu_degree(midi, key),
    );
    svg.push_str("</g>\n<g class=\"accidentals\">\n");
    for (start, end, note, _) in runs.iter().filter(|run| run.1 > run.0) {
        let step = staff_step_in_key(*note as f32, key);
        let y = y_for_step(step);
        if y < plot_top - 1.0 || y > plot_bottom + 1.0 {
            continue;
        }
        if let Some(alter) = note_accidental(*note, key) {
            let x0 = plot_left + (*start as f32 / n) * plot_w;
            let mark_y = glyph_center_y(y, mark_size, accidental_center_em(alter));
            svg.push_str(&format!(
                "<text class=\"accidental\" x=\"{:.1}\" y=\"{mark_y:.1}\" fill=\"{INK}\" font-size=\"{mark_size:.1}\" font-family=\"Segoe UI Symbol,Apple Symbols,serif\" text-anchor=\"end\" dominant-baseline=\"middle\">{}</text>\n",
                x0 - 2.0,
                accidental_mark(alter)
            ));
        }
        let _ = end;
    }
    svg.push_str("</g>\n");

    let cols = contour.cols.min(contour.hz.len());
    let mut points: Vec<String> = Vec::new();
    let flush = |svg: &mut String, points: &mut Vec<String>| {
        if points.len() >= 2 {
            svg.push_str(&format!(
                "<polyline fill=\"none\" stroke=\"{INK}\" stroke-width=\"1.3\" points=\"{}\"/>\n",
                points.join(" ")
            ));
        }
        points.clear();
    };
    for i in 0..cols {
        let hz = contour.hz[i];
        let conf = contour.conf.get(i).copied().unwrap_or(0.0);
        let voiced = hz > 0.0 && hz >= f_min && hz <= f_max && conf >= 0.25;
        if !voiced {
            flush(&mut svg, &mut points);
            continue;
        }
            let y = y_for_step(staff_step_in_key(midi_from_hz(hz), key));
        if y < plot_top || y > plot_bottom {
            flush(&mut svg, &mut points);
            continue;
        }
        let x = plot_left + (i as f32 + 0.5) / n * plot_w;
        points.push(format!("{x:.1},{y:.1}"));
    }
    flush(&mut svg, &mut points);

    // Paint the straightened bars again so they sit on top of the F0 curve.
    for (start, end, note, _) in runs.iter().filter(|run| run.1 > run.0) {
        let step = staff_step_in_key(*note as f32, key);
        let y = y_for_step(step);
        if y < plot_top - 1.0 || y > plot_bottom + 1.0 {
            continue;
        }
        let x0 = plot_left + (*start as f32 / n) * plot_w;
        let x1 = plot_left + (*end as f32 / n) * plot_w;
        let band_w = (x1 - 0.5).max(x0 + 1.0) - x0;
        let h = (band_h * 1.15).clamp(3.0, 11.0);
        svg.push_str(&format!(
            "<rect x=\"{x0:.1}\" y=\"{:.1}\" width=\"{band_w:.1}\" height=\"{h:.1}\" rx=\"1\" fill=\"{BAND}\"/>\n",
            y - h * 0.5
        ));
    }

    if lyric_on {
        if let Some(align) = align {
            push_lyrics(
                &mut svg,
                align,
                score,
                start_secs,
                row_secs,
                plot_left,
                plot_w,
                plot_bottom,
                opts.show_pinyin_tone,
                lyric_font,
            );
        }
    }

    svg.push_str("</svg>\n");
    svg
}

fn push_lyrics(
    svg: &mut String,
    align: &AlignFile,
    score: &ScoreFile,
    start_secs: f64,
    row_secs: f64,
    plot_left: f32,
    plot_w: f32,
    plot_bottom: f32,
    show_pinyin: bool,
    lyric_font: f32,
) {
    svg.push_str("<g class=\"lyrics\">\n");
    let end_secs = start_secs + row_secs;
    let lyric_font = clamp_export_font(lyric_font);
    let py_font = pinyin_font(lyric_font);
    let lyric_y = plot_bottom + lyric_font;
    let hold_y = lyric_y - lyric_font * 3.0 / 11.0;
    let hold_dx = lyric_font * 12.0 / 11.0;
    for syllable in &align.syllables {
        let (syl_start, syl_end) = align.syllable_time(syllable);
        if syl_end < start_secs || syl_start >= end_secs {
            continue;
        }
        // A syllable that began on the previous row keeps its hold line here,
        // but the character itself is drawn only where it starts.
        if syl_start < start_secs {
            let x_end = plot_left + ((syl_end.min(end_secs) - start_secs) / row_secs) as f32 * plot_w;
            if x_end > plot_left + 4.0 {
                svg.push_str(&format!(
                    "<line class=\"lyric-hold\" x1=\"{plot_left:.1}\" x2=\"{x_end:.1}\" y1=\"{:.1}\" y2=\"{:.1}\" stroke=\"{INK}\" stroke-width=\"1\"/>\n",
                    hold_y,
                    hold_y
                ));
            }
            continue;
        }
        let x = plot_left + ((syl_start - start_secs) / row_secs) as f32 * plot_w;
        let x_end = plot_left + ((syl_end.min(end_secs) - start_secs) / row_secs) as f32 * plot_w;
        let melisma = syllable_is_melisma(score, syl_start, syl_end);
        svg.push_str(&format!(
            "<text class=\"lyric\" x=\"{x:.1}\" y=\"{lyric_y:.1}\" fill=\"{INK}\" font-size=\"{lyric_font:.1}\" font-family=\"Microsoft YaHei,Segoe UI,sans-serif\">{}</text>\n",
            xml_escape(&syllable.text)
        ));
        let hold_end = if x_end > x + 18.0 { x_end - 8.0 } else { x_end };
        if melisma && hold_end > x + hold_dx + 2.0 {
            svg.push_str(&format!(
                "<line class=\"lyric-hold\" x1=\"{:.1}\" x2=\"{hold_end:.1}\" y1=\"{hold_y:.1}\" y2=\"{hold_y:.1}\" stroke=\"{INK}\" stroke-width=\"1\"/>\n",
                x + hold_dx
            ));
        }
        if show_pinyin {
            svg.push_str(&format!(
                "<text class=\"lyric-py\" x=\"{x:.1}\" y=\"{:.1}\" fill=\"{INK_DIM}\" font-size=\"{py_font:.1}\" font-family=\"Consolas,monospace\">{}</text>\n",
                lyric_y + py_font + 1.0,
                xml_escape(&syllable.pinyin_tone())
            ));
        }
    }
    svg.push_str("</g>\n");
}

fn syllable_is_melisma(score: &ScoreFile, start: f64, end: f64) -> bool {
    let mut count = 0usize;
    for note in &score.notes {
        let overlap = (end.min(note.end_secs) - start.max(note.start_secs)).max(0.0);
        if overlap >= 0.02 {
            count += 1;
        }
    }
    count > 1 || end - start >= 0.55
}

fn staff_clef_bass(min_hz: f32, max_hz: f32) -> bool {
    if min_hz <= 0.0 || max_hz <= min_hz {
        return false;
    }
    (min_hz * max_hz).sqrt() < 261.63
}

fn note_name_from_midi(midi: i32) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    format!(
        "{}{}",
        NAMES[midi.rem_euclid(12) as usize],
        midi.div_euclid(12) - 1
    )
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::score::{ScoreNote, SCORE_VERSION};

    fn sample_score() -> ScoreFile {
        ScoreFile {
            version: SCORE_VERSION,
            key_tonic: Some(0),
            key_minor: false,
            key_manual: true,
            hop_secs: 0.05,
            hz: vec![440.0; 80],
            conf: vec![0.9; 80],
            notes: vec![ScoreNote {
                start_secs: 0.0,
                end_secs: 4.0,
                midi: 69,
                detected_midi: 69,
            }],
            vibrato: false,
            vibrato_strong: false,
            vibrato_level: None,
            vibrato_scale: None,
            source_stem: None,
        }
    }

    #[test]
    fn html_path_replaces_json_suffix() {
        let path = html_path(Path::new("/music/album.score.json"));
        assert_eq!(path, PathBuf::from("/music/album.score.html"));
    }

    #[test]
    fn exported_html_is_white_and_uses_a_one_second_scale() {
        let html = render_html(
            &sample_score(),
            &StaffExport {
                title: "tone".into(),
                staff_min_hz: 164.81,
                staff_max_hz: 1396.91,
                show_notes: true,
                row_secs: 10,
                ledger_above: 0,
                ledger_below: 0,
                ..StaffExport::default()
            },
        );
        assert!(html.contains("<svg"));
        assert!(html.contains("A4"));
        assert!(html.contains("tone"));
        assert!(html.contains("background:#fff"));
        assert!(html.contains("每秒一格"));
        assert!(html.contains("0:00"));
        assert!(html.contains("0:01"));
        assert!(html.contains("data-secs=\"10\""));
        assert!(html.contains("data-height=\"100\""));
        assert!(html.contains("viewBox=\"0 0 1100 73\""));
        assert!(html.contains("id=\"row-height\""));
        assert!(html.contains("id=\"row-secs\""));
        assert!(html.contains("class=\"clef\""));
        assert!(html.contains("x1=\"2.0\""));
        let treble = clef_layout(false, 4.0, 30);
        assert!((treble.anchor_step - 32.0).abs() < 0.01);
        let bass = clef_layout(true, 4.0, 18);
        assert!((bass.anchor_step - 24.0).abs() < 0.01);
        assert!((treble.font_px - 5.0 * 8.0 / 1.036).abs() < 0.05);
        assert!((accidental_font(4.0) - 1.0 * 8.0 / 0.70).abs() < 0.05);
        assert!((key_signature_font(4.0) - 1.2 * 8.0 / 0.70).abs() < 0.05);
        assert_eq!(default_time_font(5), 10.0);
        assert_eq!(default_time_font(10), 12.0);
        assert!(html.contains("id=\"time-font\""));
        assert!(html.contains("value=\"5\""));
        assert!(html.contains("value=\"20\""));
        assert!(!html.contains("value=\"30\""));
        assert!(html.contains("stroke-width=\"0.90\""));
        assert!(html.contains("stroke-width=\"1.80\""));
        assert!(html.contains("fill=\"#111111\""));
        assert!(!html.contains("stroke-dasharray"));
        assert!(!html.contains("#1c1e22"));
        assert!(html.contains("id=\"font-size\""));
        assert!(html.contains("class=\"time-mark\""));
        assert!(html.contains("font-size=\"14\""));
        assert!(html.contains("id=\"show-notes\""));
        assert!(html.contains("id=\"show-jianpu\""));
        assert!(html.contains("class=\"note-names\""));
        assert!(html.contains("class=\"jianpu-names\""));
        assert!(!html.contains("class=\"key-signature\""));
    }

    #[test]
    fn key_signature_is_written_once_and_in_key_notes_stay_unmarked() {
        let mut score = sample_score();
        score.key_tonic = Some(7);
        score.notes = vec![
            ScoreNote {
                start_secs: 0.0,
                end_secs: 2.0,
                midi: 66,
                detected_midi: 66,
            },
            ScoreNote {
                start_secs: 2.0,
                end_secs: 4.0,
                midi: 65,
                detected_midi: 65,
            },
        ];
        let html = render_html(
            &score,
            &StaffExport {
                show_notes: false,
                show_jianpu: false,
                row_secs: 5,
                ledger_above: 0,
                ledger_below: 0,
                ..StaffExport::default()
            },
        );
        let row = html
            .split("data-secs=\"5\" data-height=\"100\"")
            .nth(1)
            .unwrap()
            .split("data-secs=")
            .next()
            .unwrap();
        assert!(row.contains("class=\"key-signature\""));
        assert_eq!(row.matches("class=\"accidental\"").count(), 1);
        assert!(row.contains('\u{266E}'));
        assert!(!row.contains("class=\"accidental\"") || row.contains('\u{266E}'));
    }

    #[test]
    fn printed_staff_can_start_with_neither_note_names_nor_solfege() {
        let html = render_html(
            &sample_score(),
            &StaffExport {
                show_notes: false,
                show_jianpu: false,
                row_secs: 5,
                font_size: 12.0,
                ..StaffExport::default()
            },
        );
        assert!(html.contains("id=\"show-notes\">"));
        assert!(!html.contains("id=\"show-notes\" checked"));
        assert!(!html.contains("id=\"show-jianpu\" checked"));
        assert!(html.contains("class=\"clef\""));
    }

    #[test]
    fn export_font_defaults_two_sizes_larger_for_multi_frame_rows() {
        assert_eq!(default_export_font(5), 12.0);
        assert_eq!(default_export_font(10), 14.0);
        assert_eq!(default_export_font(20), 14.0);
        let one = render_html(
            &sample_score(),
            &StaffExport {
                show_notes: true,
                row_secs: 5,
                font_size: default_export_font(5),
                ..StaffExport::default()
            },
        );
        let custom = render_html(
            &sample_score(),
            &StaffExport {
                show_notes: true,
                row_secs: 10,
                font_size: 18.0,
                font_custom: true,
                ..StaffExport::default()
            },
        );
        assert!(one.contains("class=\"note-label\""));
        assert!(one.contains("font-size=\"12\""));
        assert!(!one.contains("font-size=\"14\""));
        assert!(custom.contains("font-size=\"18\""));
        assert!(custom.contains("var fontAuto=false;"));
        let timed = render_html(
            &sample_score(),
            &StaffExport {
                show_notes: true,
                row_secs: 10,
                time_font_size: Some(8.0),
                ..StaffExport::default()
            },
        );
        assert!(timed.contains("class=\"time-mark\""));
        assert!(timed.contains("font-size=\"8.0\""));
        assert!(timed.contains("var timeAuto=false;"));
        assert!(timed.contains("font-size=\"14\""));
        assert!(timed.contains("id=\"lyric-font\""));
    }

    #[test]
    fn lyric_font_is_independent_of_note_and_time_fonts() {
        let html = render_html_aligned(
            &sample_score(),
            &StaffExport {
                show_notes: true,
                row_secs: 10,
                lyric_font_size: Some(16.0),
                show_lyrics: true,
                ..StaffExport::default()
            },
            None,
        );
        assert!(html.contains("id=\"lyric-font\""));
        assert!(html.contains("setLyricFont(16)"));
        assert!(html.contains("font-size=\"14\""));
        assert_eq!(default_lyric_font(), 11.0);
        assert!((lyric_lane_height(11.0, false) - 14.0).abs() < 0.01);
        assert!((lyric_lane_height(11.0, true) - 22.0).abs() < 0.01);
    }

    #[test]
    fn ledger_counts_above_and_below_are_independent() {
        let both = render_html(
            &sample_score(),
            &StaffExport {
                ledger_above: 2,
                ledger_below: 2,
                row_secs: 5,
                ..StaffExport::default()
            },
        );
        let above_only = render_html(
            &sample_score(),
            &StaffExport {
                ledger_above: 1,
                ledger_below: 0,
                row_secs: 5,
                ..StaffExport::default()
            },
        );
        let both_row = both
            .split("data-secs=\"5\" data-height=\"100\"")
            .nth(1)
            .unwrap()
            .split("data-secs=")
            .next()
            .unwrap();
        let above_row = above_only
            .split("data-secs=\"5\" data-height=\"100\"")
            .nth(1)
            .unwrap()
            .split("data-secs=")
            .next()
            .unwrap();
        assert_eq!(both_row.matches("stroke-dasharray").count(), 4);
        assert!(both_row.contains("stroke-width=\"0.60\""));
        assert_eq!(above_row.matches("stroke-dasharray").count(), 1);
        assert!(above_only.matches("stroke-dasharray").count() < both.matches("stroke-dasharray").count());
    }
}
