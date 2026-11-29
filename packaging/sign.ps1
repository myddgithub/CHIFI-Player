# Sign exe / MSI with signtool (Authenticode).
# Prerequisites:
#   - Windows SDK signtool.exe on PATH (or set SignTool)
#   - Code signing certificate in the store OR a .pfx
#
# Examples:
#   .\packaging\sign.ps1 -Path .\dist\msi\HiFiPlayer-0.1.3-win64.msi
#   .\packaging\sign.ps1 -Path .\target\release\hifi_player.exe -PfxPath C:\certs\code.pfx
#   $env:HIFI_SIGN_PFX_PASSWORD = '***'; .\packaging\sign.ps1 -Path .\HiFiPlayer.exe -PfxPath C:\certs\code.pfx

param(
    [Parameter(Mandatory = $true)][string]$Path,
    [string]$PfxPath = "",
    [string]$CertSubject = "HiFi Player",
    [string]$TimestampUrl = "http://timestamp.digicert.com",
    [string]$SignTool = ""
)

$ErrorActionPreference = "Stop"
if (-not (Test-Path $Path)) {
    Write-Host "ERROR: file not found: $Path"
    exit 1
}

if (-not $SignTool) {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) {
        $SignTool = $cmd.Source
    } else {
        $kits = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -ErrorAction SilentlyContinue |
            Sort-Object Name -Descending |
            ForEach-Object { Join-Path $_.FullName "x64\signtool.exe" } |
            Where-Object { Test-Path $_ } |
            Select-Object -First 1
        if ($kits) { $SignTool = $kits }
    }
}
if (-not $SignTool -or -not (Test-Path $SignTool)) {
    Write-Host "ERROR: signtool.exe not found. Install Windows SDK or pass -SignTool."
    exit 1
}

$args = @(
    "sign", "/fd", "SHA256", "/td", "SHA256", "/tr", $TimestampUrl
)
if ($PfxPath) {
    if (-not (Test-Path $PfxPath)) {
        Write-Host "ERROR: PFX not found: $PfxPath"
        exit 1
    }
    $args += @("/f", $PfxPath)
    if ($env:HIFI_SIGN_PFX_PASSWORD) {
        $args += @("/p", $env:HIFI_SIGN_PFX_PASSWORD)
    }
} else {
    $args += @("/n", $CertSubject)
}
$args += $Path

Write-Host "Running: $SignTool $($args -join ' ')"
& $SignTool @args
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Write-Host "OK: signed $Path"
