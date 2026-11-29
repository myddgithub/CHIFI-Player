//! ASIO native 1-bit DSD scaffolding.
//!
//! Goal: open an ASIO driver and stream raw DSD (not DoP) via Steinberg
//! `ASIOFuture` / `kAsioSetIoFormat` (DSD format), which many Sony / Walkman
//! USB ASIO stacks accept as true 1-bit.
//!
//! **Why this is a stub today**
//! - `cpal`'s ASIO backend only exposes float/int PCM callbacks; it does not
//!   surface `ASIOFuture` or DSD sample types.
//! - Wiring native DSD needs a thin FFI layer against the local Steinberg SDK
//!   (`common/asio.h`, `host/asiodrivers.cpp`) compiled with `--features asio`.
//! - CI builds never ship the SDK, so this path stays opt-in / local-only.
//!
//! **Planned steps (local SDK)**
//! 1. Load driver by CLSID from `list_asio_drivers()`.
//! 2. Query `kAsioCanDoDSD` / set `ASIOSampleType` to DSD.
//! 3. Feed interleaved 1-bit MSB/LSB frames from DSF/DFF (reuse `dsd_out` header parse).
//! 4. Bypass float DSP entirely (same as DoP).
//!
//! Until then, selecting "ASIO native" in Settings falls back to DoP.

use anyhow::{bail, Result};
use std::path::Path;

/// True only when a future native path is compiled and the SDK is present.
pub fn native_dsd_available() -> bool {
    // Reserved for `cfg!(all(windows, feature = "asio"))` once FFI lands.
    false
}

/// Attempt to open an ASIO driver for native 1-bit DSD playback of `path`.
///
/// Always returns an error until the SDK FFI is implemented; callers should
/// fall back to DoP or PCM.
pub fn try_start_native_dsd(path: &Path, driver_hint: Option<&str>) -> Result<()> {
    let _ = (path, driver_hint);
    if !native_dsd_available() {
        bail!(
            "ASIO native 1-bit DSD not wired yet \
             (needs Steinberg ASIOFuture outside cpal; use DoP for now)"
        );
    }
    bail!("ASIO native DSD open not implemented")
}
