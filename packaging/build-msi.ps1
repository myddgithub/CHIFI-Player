# Build a per-user MSI with WiX Toolset v3 (candle/light).
# Prerequisites (Windows):
#   - WiX Toolset 3.11+ on PATH (candle.exe / light.exe)
#   - Release exe already built (run ..\build-asio.ps1 or cargo build --release)
#
# Usage:
#   .\packaging\build-msi.ps1
#   .\packaging\build-msi.ps1 -ExePath .\target\release\hifi_player.exe

param(
    [string]$ExePath = "",
    [string]$OutDir = ""
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
if (-not $ExePath) {
    $ExePath = Join-Path $Root "target\release\hifi_player.exe"
}
if (-not (Test-Path $ExePath)) {
    Write-Host "ERROR: exe not found: $ExePath"
    Write-Host "Build first: cargo build --release   (or .\build-asio.ps1)"
    exit 1
}
if (-not $OutDir) {
    $OutDir = Join-Path $Root "dist\msi"
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$verLine = Select-String -Path (Join-Path $Root "Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"'
$Ver = if ($verLine) { $verLine.Matches.Groups[1].Value } else { "0.0.0" }
# WiX wants up to 4 numeric parts
if ($Ver -notmatch '^\d+\.\d+\.\d+') { $Ver = "$Ver.0" }

$stage = Join-Path $OutDir "stage"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item $ExePath (Join-Path $stage "HiFiPlayer.exe")
$readme = Join-Path $stage "README.txt"
@"
HiFi Player v$Ver
Double-click HiFiPlayer.exe or use the Start Menu shortcut.
Data: %APPDATA%\HiFiPlayer\
"@ | Set-Content -Encoding UTF8 $readme

$candle = Get-Command candle.exe -ErrorAction SilentlyContinue
$light = Get-Command light.exe -ErrorAction SilentlyContinue
if (-not $candle -or -not $light) {
    Write-Host "ERROR: WiX candle/light not on PATH."
    Write-Host "Install WiX Toolset 3.x: https://wixtoolset.org/"
    exit 1
}

$wxs = Join-Path $PSScriptRoot "hifi-player.wxs"
$wixobj = Join-Path $OutDir "hifi-player.wixobj"
$msi = Join-Path $OutDir "HiFiPlayer-$Ver-win64.msi"

$icon = Join-Path $Root "assets\icon.ico"
if (-not (Test-Path $icon)) {
    Write-Host "ERROR: icon not found: $icon"
    exit 1
}

& candle.exe -nologo `
    "-dProductVersion=$Ver" `
    "-dExeSource=$stage\HiFiPlayer.exe" `
    "-dReadmeSource=$readme" `
    "-dIconSource=$icon" `
    -o $wixobj `
    $wxs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

& light.exe -nologo -o $msi $wixobj
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "OK: $msi"
Write-Host "Optional: .\packaging\sign.ps1 -Path `"$msi`""
