# CHIFI Player

CHIFI Player is a desktop HiFi music player (Rust + egui), version **0.2.56**.

- Windows: WASAPI shared output, optional exclusive PCM / DoP, and optional ASIO 1-bit when you build with the Steinberg ASIO SDK. How to build that ASIO exe on a local Windows PC, and how to use it on another PC: [ASIO-1bit.md](ASIO-1bit.md).
- macOS: CoreAudio shared output. DSD is converted to PCM.
- DSD: native 1-bit over ASIO, DoP over WASAPI exclusive, or a PCM fallback. Multichannel DSD is downmixed to stereo (centre and surrounds at −3 dB, LFE dropped).
- SACD ISO: both the stereo and multichannel areas are listed as separate tracks.
- Waveform and stereo meters work in 1-bit and DoP modes: the envelope is demodulated from the 1-bit stream, cached per file, and shown while lyrics are hidden.
- Eight themes, an in-app Help page (bilingual), and an atomically written library with a `.bak` fallback.

The library folder stays `HiFiPlayer` (`%APPDATA%\HiFiPlayer` on Windows, `~/Library/Application Support/HiFiPlayer` on macOS).

This repository was split from the private repo [myddgithub/mypy](https://github.com/myddgithub/mypy) (path `音频播放器/hifi-player-windows` on branch `cursor/hifi-player-macos-cfd3`, [PR #3](https://github.com/myddgithub/mypy/pull/3)). It is public so GitHub Actions minutes use the **public-repository allowance**. The rest of mypy (speech and Praat scripts, notes, and the browser prototype `音频播放器/高保真音频播放器.html`) stays in that private repo. The player sources are also still there; this repo is the public copy, with the project at the repository root.

## Build

Install Rust from <https://rustup.rs>. Then, in this directory:

```bash
cargo run --release
```

Windows also needs Visual Studio Build Tools (“Desktop development with C++”). macOS needs Xcode Command Line Tools (`xcode-select --install`).

Zip packages (same layout as a local release):

```powershell
# Windows PowerShell
.\packaging\pack-windows.ps1
# dist\CHIFI-Player-windows-x64.zip
```

```bash
# macOS: this machine's chip, or both Apple Silicon and Intel
./packaging/pack-macos.sh
./packaging/pack-macos.sh --all
# dist/CHIFI-Player-macos-arm64.zip
# dist/CHIFI-Player-macos-x86_64.zip
```

Details: `构建说明.txt`. macOS pack and upload steps: `HANDOFF-MACOS.md`.

## Release

Packaging does not run on every push or tag.

- **This machine** (no Actions minutes): `gh auth login`, then `./packaging/release-local.sh` or `.\packaging\release-local.ps1`. That tags `hifi-player-v<version>` and uploads `dist/CHIFI-*.zip` to this repository.
- **Actions**: GitHub → Actions → “HiFi Player Build” → Run workflow. Leave “Also publish GitHub Release” off to only keep build artifacts. Turn it on to publish the zips. That job uses this public repo’s Actions minutes.

License: MIT (`Cargo.toml`).
