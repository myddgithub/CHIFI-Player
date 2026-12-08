//! Visible product name. The library folder stays `HiFiPlayer` so existing
//! `%APPDATA%\HiFiPlayer` libraries keep loading.

pub const APP_TITLE: &str = "CHIFI Player";

#[cfg(windows)]
pub fn title_wide() -> Vec<u16> {
    let mut wide: Vec<u16> = APP_TITLE.encode_utf16().collect();
    wide.push(0);
    wide
}
