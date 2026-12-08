# Build a per-user MSI with WiX Toolset v3 (candle/light).
# Prerequisites (Windows):
#   - WiX Toolset 3.11+ on PATH (candle.exe / light.exe)
#   - Release exe already built. Default search order:
#       $env:CARGO_TARGET_DIR\release\hifi_player.exe
#       target\release\hifi_player.exe
#       dist\CHIFI-Player-windows-x64\CHIFI Player.exe
#
# Usage:
#   .\packaging\build-msi.ps1
#   .\packaging\build-msi.ps1 -ExePath D:\mypy\hifi-target\release\hifi_player.exe

param(
    [string]$ExePath = "",
    [string]$OutDir = ""
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot

function Resolve-ReleaseExe([string]$Root) {
    $candidates = @()
    if ($env:CARGO_TARGET_DIR) {
        $candidates += (Join-Path $env:CARGO_TARGET_DIR "release\hifi_player.exe")
    }
    $candidates += (Join-Path $Root "target\release\hifi_player.exe")
    $candidates += (Join-Path $Root "dist\CHIFI-Player-windows-x64\CHIFI Player.exe")
    foreach ($candidate in $candidates) {
        if (Test-Path $candidate) { return $candidate }
    }
    if ($candidates.Count -gt 0) { return $candidates[0] }
    return (Join-Path $Root "target\release\hifi_player.exe")
}

function Resolve-WixTool([string]$Name) {
    $cmd = Get-Command $Name -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $roots = @()
    if (${env:ProgramFiles(x86)}) { $roots += ${env:ProgramFiles(x86)} }
    if ($env:ProgramFiles) { $roots += $env:ProgramFiles }
    if ($env:LOCALAPPDATA) { $roots += $env:LOCALAPPDATA }
    foreach ($root in $roots) {
        if (-not (Test-Path $root)) { continue }
        $kits = @(Get-ChildItem -Path $root -Directory -Filter "WiX Toolset v3*" -ErrorAction SilentlyContinue)
        foreach ($kit in $kits) {
            $candidate = Join-Path $kit.FullName "bin\$Name"
            if (Test-Path $candidate) { return $candidate }
        }
    }
    return $null
}

if (-not $ExePath) {
    $ExePath = Resolve-ReleaseExe $Root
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
Copy-Item $ExePath (Join-Path $stage "CHIFI Player.exe")
Write-Host "exe: $ExePath"
$readme = Join-Path $stage "README.txt"
@"
CHIFI Player v$Ver
Double-click "CHIFI Player.exe" or use the Start Menu shortcut.
Closing the window keeps playback in the notification area. Choose 退出 to quit.
Data: %APPDATA%\HiFiPlayer\
"@ | Set-Content -Encoding UTF8 $readme

$candle = Resolve-WixTool "candle.exe"
$light = Resolve-WixTool "light.exe"
if (-not $candle -or -not $light) {
    Write-Host "ERROR: WiX candle/light not on PATH and not under WiX Toolset v3*."
    Write-Host "Install WiX Toolset 3.11+ (candle.exe / light.exe): https://wixtoolset.org/"
    exit 1
}

$wxs = Join-Path $PSScriptRoot "hifi-player.wxs"
$wixobj = Join-Path $OutDir "hifi-player.wixobj"
$msi = Join-Path $OutDir "CHIFI-Player-$Ver-win64.msi"

$icon = Join-Path $Root "assets\icon.ico"
if (-not (Test-Path $icon)) {
    Write-Host "ERROR: icon not found: $icon"
    exit 1
}

& $candle -nologo `
    "-dProductVersion=$Ver" `
    "-dExeSource=$stage\CHIFI Player.exe" `
    "-dReadmeSource=$readme" `
    "-dIconSource=$icon" `
    -o $wixobj `
    $wxs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

& $light -nologo -o $msi $wixobj
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "OK: $msi"
Write-Host "Optional: .\packaging\sign.ps1 -Path `"$msi`""
