# Local Windows build with the Steinberg ASIO SDK. Optional: the GitHub CI
# workflow also builds the ASIO zip (it downloads the SDK at build time).
# Your SDK install:
#   D:\SDKs\ASIO-SDK_2.3.4
#   zip backup: D:\SDKs\ASIO-SDK_2.3.4_2025-10-15.zip
#
# Prerequisites:
#   - Rust + MSVC toolchain
#   - LLVM/Clang for bindgen (https://releases.llvm.org/) and LIBCLANG_PATH
#   - Folder must contain common\asio.h (ASIO SDK root)

$ErrorActionPreference = "Stop"
$Sdk = if ($env:CPAL_ASIO_DIR) { $env:CPAL_ASIO_DIR } else { "D:\SDKs\ASIO-SDK_2.3.4" }

$asioH = Join-Path $Sdk "common\asio.h"
if (-not (Test-Path $asioH)) {
    Write-Host "ERROR: asio.h not found at $asioH"
    Write-Host "Point CPAL_ASIO_DIR to the SDK root (the folder that contains 'common')."
    Write-Host "If you only have the zip, expand it first, e.g.:"
    Write-Host "  Expand-Archive 'D:\SDKs\ASIO-SDK_2.3.4_2025-10-15.zip' -DestinationPath 'D:\SDKs\ASIO-SDK_2.3.4' -Force"
    exit 1
}

$env:CPAL_ASIO_DIR = (Resolve-Path $Sdk).Path
Write-Host "CPAL_ASIO_DIR = $($env:CPAL_ASIO_DIR)"

if (-not $env:LIBCLANG_PATH) {
    $candidates = @(
        "C:\Program Files\LLVM\bin",
        "C:\Program Files (x86)\LLVM\bin"
    )
    foreach ($c in $candidates) {
        if (Test-Path (Join-Path $c "libclang.dll")) {
            $env:LIBCLANG_PATH = $c
            break
        }
    }
}
if ($env:LIBCLANG_PATH) {
    Write-Host "LIBCLANG_PATH = $($env:LIBCLANG_PATH)"
} else {
    Write-Host "WARNING: LIBCLANG_PATH not set. Install LLVM and set LIBCLANG_PATH to its bin folder."
}

Set-Location $PSScriptRoot
cargo build --release --features asio
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = Join-Path $PSScriptRoot "target\release\hifi_player.exe"
Write-Host "OK: $exe (ASIO-enabled)"
Write-Host "Native 1-bit creates ASIO buffers and fills DSD in bufferSwitch when asio.h was found."
Write-Host "Settings → DSD output → ASIO native 1-bit. If the driver rejects DSD, playback uses DoP."
Write-Host "Do not replace dist\CHIFI-Player-windows-x64 with this exe."
Write-Host "MSI: .\packaging\build-msi.ps1   Sign: .\packaging\sign.ps1 -Path <file>"
