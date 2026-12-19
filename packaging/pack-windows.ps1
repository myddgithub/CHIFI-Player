# Build + zip CHIFI for Windows (local, no GitHub Actions).
# Run from anywhere:
#   pwsh ./packaging/pack-windows.ps1
# Optional:
#   pwsh ./packaging/pack-windows.ps1 -SkipBuild
#   pwsh ./packaging/pack-windows.ps1 -Features asio

param(
    [switch]$SkipBuild,
    [string]$Features = "",
    # Appended to the folder/zip name, e.g. "-asio" for the ASIO build.
    [string]$Suffix = ""
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

$ver = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"').Matches.Groups[1].Value
if (-not $ver) { $ver = "0.0.0" }

if (-not $SkipBuild) {
    Write-Host "==> cargo build --release $Features"
    if ($Features) {
        cargo build --release --features $Features
    } else {
        cargo build --release
    }
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Root "target" }
$exe = Join-Path $targetDir "release\hifi_player.exe"
if (-not (Test-Path $exe)) {
    Write-Error "Missing $exe — build first or drop -SkipBuild"
}

$out = "dist/CHIFI-Studio-$ver-windows-x64$Suffix"
Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $out | Out-Null
$exeLabel = if ($Suffix -eq "-asio") { " ASIO" } else { "" }
Copy-Item $exe "$out/CHIFI Studio $ver$exeLabel.exe"
Copy-Item "构建说明.txt" "$out/使用说明.txt"
if (Test-Path "CHANGELOG.txt") { Copy-Item "CHANGELOG.txt" "$out/CHANGELOG.txt" }
if (Test-Path "assets/icon.ico") { Copy-Item "assets/icon.ico" "$out/CHIFI Studio.ico" }
if (Test-Path "assets/icon.png") { Copy-Item "assets/icon.png" "$out/CHIFI Studio.png" }

@"
CHIFI Studio v$ver (Windows x64)
================================
双击 CHIFI Studio $ver$exeLabel.exe 即可运行，无需安装 Rust。
首次运行若被 Windows SmartScreen 拦截：更多信息 → 仍要运行。

资料库保存在 %APPDATA%\HiFiPlayer\
UPnP 缓存：%APPDATA%\HiFiPlayer\upnp-cache\
关闭窗口会收到托盘并继续播放。托盘菜单「退出」才结束程序。
设置里可勾选「优先 WASAPI 独占」。文件采样率不被接受时，会再试混音采样率的 24-bit、float 和 16-bit。蓝牙音箱只用共享模式，避免切歌回到电脑扬声器。不勾选时仍是共享模式。
DSD 方式为 DoP 时，立体声 DSF、未压缩立体声 DFF 和立体声 SACD ISO 走 DoP。
$(if ($Suffix -eq "-asio") { "本包含 ASIO 主机与原生 1-bit；没有 ASIO 驱动时改走 DoP / PCM。" } else { "日常包不含 ASIO 主机；需要 ASIO 时请下载 ASIO 版。" })
网络页可将普通音频推送到 UPnP 渲染器。未选时仍在本机播放。
可打开 CUE 分轨。设置里可保存收听配置。
右侧「音韵」页可做人声分离（需先安装 Demucs，可一键安装）与音高分析。

详见 使用说明.txt 与 CHANGELOG.txt。
本机打包：.\packaging\pack-windows.ps1
发版：.\packaging\release-local.ps1
"@ | Set-Content -Encoding UTF8 "$out/README.txt"

New-Item -ItemType Directory -Force -Path dist | Out-Null
$zip = "dist/CHIFI-Studio-$ver-windows-x64$Suffix.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
# Zip the contents, not the folder itself. Windows "Extract All" already
# creates a folder named after the zip; storing the folder inside as well
# produced CHIFI-Studio-<ver>-windows-x64\CHIFI-Studio-<ver>-windows-x64\.
Compress-Archive -Path (Join-Path $out '*') -DestinationPath $zip -Force
Write-Host "==> OK  $zip  (v$ver)"
Write-Host "    解压到文件夹后运行其中的: CHIFI Studio $ver$exeLabel.exe"
