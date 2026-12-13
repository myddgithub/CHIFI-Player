//! Repair Chinese metadata that a parser decoded as Latin-1.
//!
//! SACD ISOs (and occasionally CUE / ID3 sources) store GB2312 or Big5 bytes
//! but label them as Latin-1, so `為你我受冷風吹` arrives as `ÎªÄãÎÒÊÜÀäïL´µ`.
//! The repair is deliberately conservative: only strings that are entirely in
//! the Latin-1 range, mostly non-ASCII, and decode cleanly to Chinese are
//! rewritten, so names like `Café` or `Naïve façade` stay untouched.

use encoding_rs::{BIG5, GBK};

/// Fix one string if it looks like mis-decoded Chinese; otherwise return it.
pub fn repair(s: &str) -> String {
    if s.is_empty() || s.is_ascii() {
        return s.to_string();
    }
    // A genuine Unicode string (CJK, Cyrillic, Greek, …) is not a mis-decode.
    if s.chars().any(|c| c as u32 > 0xFF) {
        return s.to_string();
    }
    let total = s.chars().count();
    let high = s.chars().filter(|c| *c as u32 >= 0x80).count();
    if high < 2 {
        return s.to_string();
    }
    // Whole-string repair only for strings that are mostly high bytes; a mixed
    // title like "Debussy£º1st Arabesque" is handled pair-wise below.
    if high * 2 >= total {
        let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
        for enc in [GBK, BIG5] {
            let (cow, _, had_errors) = enc.decode(&bytes);
            if had_errors {
                continue;
            }
            if cjk_count(&cow) >= 2 && cow != s {
                return cow.into_owned();
            }
        }
    }
    // Mixed ASCII + a single GBK full-width punctuation pair ("£º" = "：").
    let punct = repair_punct_pairs(s);
    if punct != s {
        return punct;
    }
    s.to_string()
}

/// Replace pairs of Latin-1 bytes that decode to CJK/full-width punctuation.
///
/// Only punctuation is accepted, so `Dvořák` (whose `řá` is a valid GBK pair
/// that decodes to a Han character) keeps its accents.
fn repair_punct_pairs(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if i + 1 < chars.len() {
            let (a, b) = (chars[i] as u32, chars[i + 1] as u32);
            if (0x80..=0xFF).contains(&a) && (0x40..=0xFF).contains(&b) {
                let pair = [a as u8, b as u8];
                let (cow, _, had_errors) = GBK.decode(&pair);
                if !had_errors {
                    let mut it = cow.chars();
                    if let (Some(c), None) = (it.next(), it.next()) {
                        if matches!(c as u32, 0x3000..=0x303F | 0xFF00..=0xFFEF) {
                            out.push(c);
                            i += 2;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn cjk_count(s: &str) -> usize {
    s.chars()
        .filter(|c| matches!(*c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF))
        .count()
}

#[cfg(test)]
mod tests {
    use super::repair;

    #[test]
    fn repairs_gb2312_text() {
        // 老猫老 / 林憶蓮, as stored by a SACD ISO that claims Latin-1.
        assert_eq!(
            repair("\u{00c0}\u{00cf}\u{00c3}\u{00a8}\u{00c0}\u{00cf}"),
            "老猫老"
        );
        assert_eq!(
            repair("\u{00c1}\u{00d6}\u{0091}\u{009b}\u{00c9}\u{008f}"),
            "林憶蓮"
        );
    }

    #[test]
    fn repairs_big5_text() {
        // 周杰倫 in Big5 is a9 50 aa 4e ad db; GBK rejects those bytes.
        let s: String = [0xa9u8, 0x50, 0xaa, 0x4e, 0xad, 0xdb]
            .iter()
            .map(|&b| char::from(b))
            .collect();
        assert_eq!(repair(&s), "周杰倫");
    }

    #[test]
    fn repairs_sacd_album_title() {
        let s = "2024\u{cf}\u{e3}\u{b8}\u{db}\u{b8}\u{df}\u{bc}\u{89}\u{d2}\u{95}\u{c2}\u{a0}\u{d5}\u{b9} \
                 \u{d4}\u{ad}\u{d2}\u{f4}\u{be}\u{ab}\u{df}x SACD";
        assert_eq!(repair(s), "2024香港高級視聽展 原音精選 SACD");
    }

    #[test]
    fn repairs_full_width_punctuation_in_mixed_text() {
        // "£º" is the GBK full-width colon (A3 BA), common in mixed titles.
        assert_eq!(repair("Debussy£º1st Arabesque"), "Debussy：1st Arabesque");
        // Accented Latin must not turn into a Han character.
        assert_eq!(repair("Dvořák"), "Dvořák");
    }

    #[test]
    fn leaves_real_latin_text_alone() {
        for s in [
            "Café",
            "Naïve façade",
            "Dvořák",
            "What a Wonderfl World",
            "Liebesleid",
        ] {
            assert_eq!(repair(s), s);
        }
    }
}
