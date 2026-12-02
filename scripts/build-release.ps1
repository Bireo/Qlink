# Builds optimized release binaries (recommended for real 60fps 1080p streaming!)
. "$PSScriptRoot\dev-env.ps1"
Set-Location (Split-Path $PSScriptRoot -Parent)
D:\Tool\rust-gnu\bin\cargo.exe build --release --workspace
Write-Host ""
Write-Host "Release binaries ready in: $env:CARGO_TARGET_DIR\release" -ForegroundColor Green
Write-Host "  1) Hub   : $env:CARGO_TARGET_DIR\release\qlink-hub.exe --public-host 127.0.0.1"
Write-Host "  2) Host  : $env:CARGO_TARGET_DIR\release\qlink-host-win.exe"
Write-Host "  3) Viewer: $env:CARGO_TARGET_DIR\release\qlink-viewer-win.exe --target <DEVICE_ID>"
