# CHIFI Studio

CHIFI Studio is a desktop HiFi listening and score studio (Rust + egui), version **0.6.0**. It plays local music, keeps a library, converts audio, separates vocals, draws a staff pitch band, and can force-align lyrics onto that staff.

- Windows: WASAPI shared output, optional exclusive PCM / DoP, and optional ASIO 1-bit (a prebuilt ASIO zip is attached to each release; building it yourself with the Steinberg ASIO SDK is also supported). How to build that ASIO exe on a local Windows PC, and how to use it on another PC: [ASIO-1bit.md](ASIO-1bit.md).
- macOS: CoreAudio shared output. DSD is converted to PCM.

The library folder stays `HiFiPlayer` (`%APPDATA%\HiFiPlayer` on Windows, `~/Library/Application Support/HiFiPlayer` on macOS), so an existing CHIFI Player library keeps loading.

This repository was split from the private repo [myddgithub/mypy](https://github.com/myddgithub/mypy) (path `音频播放器/hifi-player-windows` on branch `cursor/hifi-player-macos-cfd3`, [PR #3](https://github.com/myddgithub/mypy/pull/3)). It is public so GitHub Actions minutes use the **public-repository allowance**. The rest of mypy (speech and Praat scripts, notes, and the browser prototype `音频播放器/高保真音频播放器.html`) stays in that private repo. The sources are also still there; this repo is the public copy, with the project at the repository root.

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
# dist\CHIFI-Studio-<version>-windows-x64.zip
```

```bash
# macOS: this machine's chip, or both Apple Silicon and Intel
./packaging/pack-macos.sh
./packaging/pack-macos.sh --all
# dist/CHIFI-Studio-<version>-macos-arm64.zip
# dist/CHIFI-Studio-<version>-macos-x86_64.zip
```

Details: `构建说明.txt`. macOS pack and upload steps: `HANDOFF-MACOS.md`.

## Release

Ordinary pushes do not build. Pushing a `hifi-player-v*` tag runs “CHIFI Studio Build” and publishes the GitHub Release: Windows, Windows ASIO, macOS arm64, and macOS Intel. That uses this public repo’s Actions minutes.

- **This machine**: `gh auth login`, then `./packaging/release-local.sh` or `.\packaging\release-local.ps1`. That tags `hifi-player-v<version>` and uploads `dist/CHIFI-*.zip`. Pushing that tag also starts the Actions build above.
- **Actions, without a new tag**: GitHub → Actions → “CHIFI Studio Build” → Run workflow. Leave “Also publish GitHub Release” off to only keep build artifacts. Turn it on to publish the zips.

License: MIT (`Cargo.toml`).
