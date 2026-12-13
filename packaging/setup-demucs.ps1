# Create the app-local Demucs environment used by "Settings -> Vocal separation".
#
#   powershell -ExecutionPolicy Bypass -File .\packaging\setup-demucs.ps1
#
# It builds %APPDATA%\HiFiPlayer\venv with --system-site-packages so the existing
# PyTorch install is reused (no 2 GB download) and the global Python is left
# untouched. The player looks for that venv automatically; no path editing needed.
$ErrorActionPreference = 'Stop'

$venv = Join-Path $env:APPDATA 'HiFiPlayer\venv'
$python = Join-Path $venv 'Scripts\python.exe'

if (-not (Test-Path $python)) {
    Write-Host "Creating venv: $venv"
    & python -m venv --system-site-packages $venv
}

Write-Host "Installing Demucs into $venv"
& $python -m pip install -U demucs
if ($LASTEXITCODE -ne 0) {
    throw "pip install failed ($LASTEXITCODE)"
}

Write-Host "Checking PyTorch..."
& $python -c "import torch; print('torch', torch.__version__, 'cuda', torch.cuda.is_available())"

Write-Host ""
Write-Host "Done. Restart CHIFI Player; the separation panel should show this environment."
