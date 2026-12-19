# Local Windows build with the Steinberg ASIO SDK.
# Optional: GitHub CI also builds the ASIO zip (it downloads the SDK itself).
#
# Requires:
#   - VS Build Tools with "Desktop development with C++" (cl.exe + Windows SDK)
#   - Rust MSVC toolchain:  rustup toolchain install stable-x86_64-pc-windows-msvc
#   - libclang.dll for bindgen: $env:LIBCLANG_PATH, %USERPROFILE%\.local\toolchains\libclang,
#     the app venv's libclang package, or C:\Program Files\LLVM\bin
#   - Steamberg ASIO SDK (folder containing common\asio.h);
#     $env:CPAL_ASIO_DIR or D:\SDKs\ASIO-SDK_2.3.4
#
# Output: target-msvc\release\hifi_player.exe (ASIO-enabled)

$ErrorActionPreference = "Stop"
$Root = $PSScriptRoot
Set-Location $Root

function Fail($message) {
    Write-Host "ERROR: $message"
    exit 1
}

# --- ASIO SDK ---
$sdk = if ($env:CPAL_ASIO_DIR) { $env:CPAL_ASIO_DIR } else { "D:\SDKs\ASIO-SDK_2.3.4" }
$asioH = Join-Path $sdk "common\asio.h"
if (-not (Test-Path $asioH)) {
    Fail "asio.h not found at $asioH. Set CPAL_ASIO_DIR to the SDK root (the folder that contains 'common')."
}
$sdk = (Resolve-Path $sdk).Path

# --- libclang for bindgen ---
$candidates = @()
if ($env:LIBCLANG_PATH) { $candidates += $env:LIBCLANG_PATH }
$candidates += (Join-Path $env:USERPROFILE ".local\toolchains\libclang")
$candidates += (Join-Path $env:APPDATA "HiFiPlayer\venv\Lib\site-packages\libclang\native")
$candidates += "C:\Program Files\LLVM\bin"
$candidates += "C:\Program Files (x86)\LLVM\bin"
$libclang = $candidates |
    Where-Object { $_ -and (Test-Path (Join-Path $_ "libclang.dll")) } |
    Select-Object -First 1
if (-not $libclang) {
    Fail "libclang.dll not found. Install LLVM, or set LIBCLANG_PATH to a folder containing libclang.dll."
}

# --- Visual Studio / Windows SDK ---
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) {
    Fail "vswhere.exe not found. Install VS Build Tools with the C++ desktop workload."
}
$vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vsPath) {
    Fail "VS Build Tools with the C++ workload was not found."
}
$vcvars = Join-Path $vsPath "VC\Auxiliary\Build\vcvars64.bat"
if (-not (Test-Path $vcvars)) {
    Fail "vcvars64.bat not found under $vsPath"
}

# --- Rust MSVC toolchain (a GNU build cannot link against the MSVC SDK) ---
$toolchain = ""
$list = rustup toolchain list 2>$null
if ($list -match "stable-x86_64-pc-windows-msvc") {
    $toolchain = "+stable-x86_64-pc-windows-msvc"
} else {
    Fail "Rust MSVC toolchain missing. Run: rustup toolchain install stable-x86_64-pc-windows-msvc"
}

$targetDir = Join-Path $Root "target-msvc"
Write-Host "CPAL_ASIO_DIR = $sdk"
Write-Host "LIBCLANG_PATH = $libclang"
Write-Host "MSVC          = $vsPath"
Write-Host "==> cargo $toolchain build --release --features asio"

# vcvars64 must be sourced in the same process as cargo, so run it through cmd.
$cmd = "call `"$vcvars`" >nul && " +
    "set `"CPAL_ASIO_DIR=$sdk`" && " +
    "set `"LIBCLANG_PATH=$libclang`" && " +
    "set `"CARGO_TARGET_DIR=$targetDir`" && " +
    "cargo $toolchain build --release --features asio"
cmd /c $cmd
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = Join-Path $targetDir "release\hifi_player.exe"
if (-not (Test-Path $exe)) {
    Fail "build finished but $exe is missing"
}
Write-Host "OK: $exe (ASIO-enabled)"
Write-Host "Native 1-bit creates ASIO buffers and fills DSD in bufferSwitch when asio.h was found."
Write-Host "Settings -> DSD output -> ASIO native 1-bit. If the driver rejects DSD, playback uses DoP."
Write-Host "Do not replace dist\CHIFI-Studio-windows-x64 with this exe."
Write-Host "MSI: .\packaging\build-msi.ps1   Sign: .\packaging\sign.ps1 -Path <file>"
