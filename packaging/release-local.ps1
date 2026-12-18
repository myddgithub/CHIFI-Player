# Create/update a GitHub Release from local dist/*.zip and the per-user MSI
# when dist\msi\CHIFI-<version>-win64.msi exists.
# Pushing hifi-player-v* also starts the public-repo Actions build
# (Windows, Windows ASIO, macOS arm64 and Intel) and publishes that Release.
# Prerequisites: gh auth login; pack scripts already produced zips.
#
#   pwsh ./packaging/pack-windows.ps1
#   pwsh ./packaging/release-local.ps1
#   pwsh ./packaging/release-local.ps1 -Tag hifi-player-v0.1.46

param(
    [string]$Tag = "",
    [string]$Repo = "myddgithub/chifi-player"
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

$ver = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"').Matches.Groups[1].Value
if (-not $ver) { throw "Cannot read version from Cargo.toml" }
if (-not $Tag) { $Tag = "hifi-player-v$ver" }

$zips = @(
    Get-ChildItem -Path dist -Filter "CHIFI-*.zip" -ErrorAction SilentlyContinue
    Get-ChildItem -Path dist -Filter "HiFiPlayer-*.zip" -ErrorAction SilentlyContinue
)
if ($zips.Count -eq 0) {
    throw "No dist/CHIFI-*.zip found. Run packaging\pack-windows.ps1 first."
}

Write-Host "==> tag $Tag"
$existing = git tag -l $Tag
if (-not $existing) {
    git tag -a $Tag -m "hifi-player $ver (local release)"
    git push origin $Tag
} else {
    Write-Host "    tag already exists locally"
    git push origin $Tag 2>$null
}

$files = @($zips | ForEach-Object { $_.FullName })
$msi = Join-Path $Root "dist\msi\CHIFI-Player-$ver-win64.msi"
if (Test-Path $msi) {
    $files += $msi
}
Write-Host "==> assets:"
$files | ForEach-Object { Write-Host "    $_" }

$notesArgs = @()
if (Test-Path CHANGELOG.txt) {
    $notesArgs = @("--notes-file", "CHANGELOG.txt")
} else {
    $notesArgs = @("--generate-notes")
}

$titleVer = $ver
if ($Tag -like "hifi-player-v*") {
    $titleVer = $Tag.Substring("hifi-player-v".Length)
}
$title = "CHIFI Player $titleVer"

gh release view $Tag --repo $Repo 2>$null | Out-Null
if ($LASTEXITCODE -eq 0) {
    Write-Host "==> release exists — uploading / replacing assets"
    & gh release upload $Tag --repo $Repo --clobber @files
    & gh release edit $Tag --repo $Repo --title $title
} else {
    Write-Host "==> creating release"
    & gh release create $Tag --repo $Repo --title $title --verify-tag @notesArgs @files
}

if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Write-Host "==> OK  https://github.com/$Repo/releases/tag/$Tag"
