# One-command local demo helper: builds qlink-hub, qlink-host-win, and qlink-viewer-win
. "$PSScriptRoot\dev-env.ps1"
Set-Location (Split-Path $PSScriptRoot -Parent)
D:\Tool\rust-gnu\bin\cargo.exe build --workspace
Write-Host ""
Write-Host "Build complete! Binaries in: $env:CARGO_TARGET_DIR\debug" -ForegroundColor Cyan
Write-Host "  1) Start Hub   : $env:CARGO_TARGET_DIR\debug\qlink-hub.exe --public-host 127.0.0.1"
Write-Host "  2) Start Host  : $env:CARGO_TARGET_DIR\debug\qlink-host-win.exe"
Write-Host "  3) Start Viewer: $env:CARGO_TARGET_DIR\debug\qlink-viewer-win.exe --target <DEVICE_ID>"
