//! Import headphone correction curves into the 10-band graphic EQ.
//!
//! Supported inputs (AutoEq / Equalizer APO style):
//! - `ParametricEQ.txt` — `Preamp:` + `Filter N: ON PK Fc … Gain … Q …`
//! - `GraphicEQ:` one-liner — `freq gain; freq gain; …`
//! - CSV / TSV — `frequency,gain_db` (header optional)
//!
//! Parametric filters are evaluated as peaking EQ magnitude at each graphic
//! band centre; GraphicEQ/CSV points are log-interpolated onto `EQ_FREQS`.

use crate::engine::dsp::{EQ_BANDS, EQ_FREQS};
use anyhow::{anyhow, bail, Context, Result};
use std::fs;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct AutoEqImport {
    pub name: String,
    pub preamp_db: f32,
    pub eq_gains_db: [f32; EQ_BANDS],
}

pub fn import_file(path: &Path) -> Result<AutoEqImport> {
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "AutoEq".into());
    let mut parsed = parse_text(&text)?;
    if parsed.name.is_empty() {
        parsed.name = name;
    }
    Ok(parsed)
}

pub fn parse_text(text: &str) -> Result<AutoEqImport> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("filter ") && lower.contains("fc") {
        return parse_parametric(text);
    }
    if let Some(idx) = lower.find("graphiceq") {
        return parse_graphic_eq_line(&text[idx..]);
    }
    parse_csv_points(text)
}

fn parse_parametric(text: &str) -> Result<AutoEqImport> {
    let mut preamp = 0.0f32;
    let mut filters: Vec<(f32, f32, f32)> = Vec::new(); // f0, gain_db, q
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let low = line.to_ascii_lowercase();
        if low.starts_with("preamp") {
            if let Some(v) = first_number(&low) {
                preamp = v;
            }
            continue;
        }
        if !low.contains("filter") || !low.contains("fc") {
            continue;
        }
        // Only peaking / PK / peq for graphic mapping.
        let is_peak = low.contains(" pk ")
            || low.contains(" peaking")
            || low.contains(" peq")
            || low.contains(" eq ");
        if !is_peak && (low.contains(" ls ") || low.contains(" hs ") || low.contains(" lp ") || low.contains(" hp ")) {
            // Still try to read Fc/Gain; treat as peaking with Q=0.7 for crude map.
        }
        let fc = after_token(&low, "fc").or_else(|| after_token(&low, "freq"));
        let gain = after_token(&low, "gain");
        let q = after_token(&low, "q").unwrap_or(0.7);
        if let (Some(f0), Some(g)) = (fc, gain) {
            if f0 > 1.0 && f0 < 96000.0 {
                filters.push((f0, g, q.max(0.1)));
            }
        }
    }
    if filters.is_empty() && preamp == 0.0 {
        bail!("no ParametricEQ filters found");
    }
    let mut gains = [0.0f32; EQ_BANDS];
    for (i, &f) in EQ_FREQS.iter().enumerate() {
        let mut sum = 0.0f32;
        for &(f0, g, q) in &filters {
            sum += peaking_db_at(f, f0, g, q);
        }
        gains[i] = sum.clamp(-12.0, 12.0);
    }
    Ok(AutoEqImport {
        name: String::new(),
        preamp_db: preamp.clamp(-24.0, 12.0),
        eq_gains_db: gains,
    })
}

fn parse_graphic_eq_line(text: &str) -> Result<AutoEqImport> {
    // "GraphicEQ: 20 -0.2; 21 0.1; …" or remainder after keyword
    let after = text
        .split_once(':')
        .map(|(_, r)| r)
        .unwrap_or(text);
    let mut points: Vec<(f32, f32)> = Vec::new();
    for chunk in after.split(|c| c == ';' || c == '\n') {
        let mut nums = chunk
            .split_whitespace()
            .filter_map(|t| t.trim_matches(',').parse::<f32>().ok());
        if let (Some(f), Some(g)) = (nums.next(), nums.next()) {
            if f > 0.0 {
                points.push((f, g));
            }
        }
    }
    if points.is_empty() {
        bail!("empty GraphicEQ");
    }
    points.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    Ok(AutoEqImport {
        name: String::new(),
        preamp_db: 0.0,
        eq_gains_db: resample_log(&points),
    })
}

fn parse_csv_points(text: &str) -> Result<AutoEqImport> {
    let mut points: Vec<(f32, f32)> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let low = line.to_ascii_lowercase();
        if low.contains("freq") && low.contains("gain") {
            continue; // header
        }
        let parts: Vec<&str> = line
            .split(|c| c == ',' || c == '\t' || c == ';' || c == ' ')
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() < 2 {
            continue;
        }
        let f: f32 = parts[0].parse().unwrap_or(0.0);
        let g: f32 = parts[1].parse().unwrap_or(f32::NAN);
        if f > 0.0 && g.is_finite() {
            points.push((f, g));
        }
    }
    if points.is_empty() {
        return Err(anyhow!("no frequency/gain points found"));
    }
    points.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    Ok(AutoEqImport {
        name: String::new(),
        preamp_db: 0.0,
        eq_gains_db: resample_log(&points),
    })
}

fn resample_log(points: &[(f32, f32)]) -> [f32; EQ_BANDS] {
    let mut out = [0.0f32; EQ_BANDS];
    if points.is_empty() {
        return out;
    }
    for (i, &f) in EQ_FREQS.iter().enumerate() {
        out[i] = interp_log(points, f).clamp(-12.0, 12.0);
    }
    out
}

fn interp_log(points: &[(f32, f32)], f: f32) -> f32 {
    if f <= points[0].0 {
        return points[0].1;
    }
    if f >= points[points.len() - 1].0 {
        return points[points.len() - 1].1;
    }
    for w in points.windows(2) {
        let (f0, g0) = w[0];
        let (f1, g1) = w[1];
        if f >= f0 && f <= f1 {
            let t = (f.ln() - f0.ln()) / (f1.ln() - f0.ln()).max(1e-9);
            return g0 + t * (g1 - g0);
        }
    }
    points[points.len() - 1].1
}

/// Approximate peaking EQ magnitude (dB) at frequency `f`.
fn peaking_db_at(f: f32, f0: f32, gain_db: f32, q: f32) -> f32 {
    if gain_db.abs() < 0.01 {
        return 0.0;
    }
    let ratio = f / f0.max(1.0);
    let log_r = ratio.ln().abs();
    // Bandwidth ~ 1/Q on a log-frequency axis (crude, good enough for 10-band bake).
    let width = (1.0 / q.max(0.1)).max(0.15);
    let w = (-(log_r * log_r) / (2.0 * width * width)).exp();
    gain_db * w
}

fn first_number(s: &str) -> Option<f32> {
    for tok in s.split(|c: char| !c.is_ascii_digit() && c != '-' && c != '+' && c != '.') {
        if tok.is_empty() || tok == "-" || tok == "+" || tok == "." {
            continue;
        }
        if let Ok(v) = tok.parse::<f32>() {
            return Some(v);
        }
    }
    None
}

fn after_token(line: &str, token: &str) -> Option<f32> {
    let idx = line.find(token)?;
    let rest = &line[idx + token.len()..];
    first_number(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_parametric_smoke() {
        let t = "\
Preamp: -5.5 dB
Filter 1: ON PK Fc 105 Hz Gain -3.2 dB Q 0.70
Filter 2: ON PK Fc 3200 Hz Gain 2.1 dB Q 1.20
";
        let i = parse_text(t).unwrap();
        assert!((i.preamp_db + 5.5).abs() < 0.01);
        assert!(i.eq_gains_db[2] < 0.0); // near 125 Hz
        assert!(i.eq_gains_db[7] > 0.0); // near 4k
    }

    #[test]
    fn parse_csv_smoke() {
        let t = "freq,gain\n100,-2\n1000,0\n8000,3\n";
        let i = parse_text(t).unwrap();
        assert!(i.eq_gains_db[2] < 0.0);
        assert!(i.eq_gains_db[8] > 0.0);
    }
}
