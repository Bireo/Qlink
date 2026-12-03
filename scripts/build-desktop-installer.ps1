# Builds the formal Qlink Windows Desktop Unified Installer (Tauri 2 + Custom Splash-Card SFX Setup/Updater/Uninstaller)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
. "$PSScriptRoot\dev-env.ps1"

Write-Host "[1/5] Building optimized Rust core engines (qlink-hub, qlink-host-win, qlink-viewer-win)..." -ForegroundColor Cyan
Set-Location $root
D:\Tool\rust-gnu\bin\cargo.exe build --release --bin qlink-hub --bin qlink-host-win --bin qlink-viewer-win
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[2/5] Building Apple-Notes React/TypeScript frontend..." -ForegroundColor Cyan
Set-Location (Join-Path $root "apps\desktop")
npm run build
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[3/5] Staging companion binaries & building Qlink Desktop binary..." -ForegroundColor Cyan
$binDir = Join-Path $root "apps\desktop\src-tauri\bin"
New-Item -ItemType Directory -Force -Path $binDir | Out-Null
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-hub.exe" $binDir
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-host-win.exe" $binDir
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-viewer-win.exe" $binDir

Set-Location (Join-Path $root "apps\desktop")
$env:LOCALAPPDATA = "D:\Tool\cargo-ascii\tauri-cache"
New-Item -ItemType Directory -Force -Path $env:LOCALAPPDATA | Out-Null
npx tauri build --no-bundle --target x86_64-pc-windows-gnu
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[4/5] Building Qlink Unified Setup / Updater / Uninstaller (SFX Stub + Splash-Card UI + Packer)..." -ForegroundColor Cyan
Set-Location (Join-Path $root "apps\installer")
D:\Tool\rust-gnu\bin\cargo.exe build --release --target x86_64-pc-windows-gnu --bin qlink-setup-stub --bin qlink-setup-ui --bin qlink-sfx-packer
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[5/5] Packing unified Qlink Windows Installer (Qlink_<ver>_x64-setup.exe)..." -ForegroundColor Cyan
$releaseVer = (Get-Content (Join-Path $root "apps\desktop\src-tauri\tauri.conf.json") -Raw | ConvertFrom-Json).version
$distDir = Join-Path $root "dist-release"
$portableDir = Join-Path $distDir "Qlink-Portable"
New-Item -ItemType Directory -Force -Path $distDir, (Join-Path $portableDir "bin") | Out-Null

$targetBinDir = "$env:CARGO_TARGET_DIR\x86_64-pc-windows-gnu\release"
$setupOutPath = Join-Path $distDir "Qlink_${releaseVer}_x64-setup.exe"

& "$targetBinDir\qlink-sfx-packer.exe" `
    --stub "$targetBinDir\qlink-setup-stub.exe" `
    --ui-exe "$targetBinDir\qlink-setup-ui.exe" `
    --webview-dll "$targetBinDir\WebView2Loader.dll" `
    --app-exe "$targetBinDir\qlink-desktop.exe" `
    --bin-dir "$binDir" `
    --version "$releaseVer" `
    --out "$setupOutPath"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Copy-Item -Force "$targetBinDir\qlink-desktop.exe" (Join-Path $distDir "Qlink.exe") -ErrorAction SilentlyContinue
Copy-Item -Force "$targetBinDir\WebView2Loader.dll" (Join-Path $distDir "WebView2Loader.dll") -ErrorAction SilentlyContinue
Copy-Item -Force "$targetBinDir\qlink-desktop.exe" (Join-Path $portableDir "Qlink.exe") -ErrorAction SilentlyContinue
Copy-Item -Force "$targetBinDir\WebView2Loader.dll" (Join-Path $portableDir "WebView2Loader.dll") -ErrorAction SilentlyContinue
Copy-Item -Force "$binDir\*" (Join-Path $portableDir "bin") -ErrorAction SilentlyContinue
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-hub.exe" $distDir

# Auto-retention (QDisk/Qlink strict SemVer rule): keep ONLY latest + previous 1 version per platform in dist-release
function Get-SemVerSortKey([string]$fileName) {
    if ($fileName -match '(\d+)\.(\d+)\.(\d+)') {
        return ([int]$matches[1] * 1000000) + ([int]$matches[2] * 1000) + [int]$matches[3]
    }
    return 0
}
foreach ($pat in @("Qlink_*_x64-setup.exe", "Qlink-Android-*.apk", "Qlink-Android-*.apk.sha256", "Qlink-iOS-*.ipa", "Qlink-iOS-*.ipa.sha256")) {
    $matched = Get-ChildItem -Path $distDir -Filter $pat -File -ErrorAction SilentlyContinue |
        Sort-Object @{ Expression = { Get-SemVerSortKey $_.Name }; Descending = $true }, @{ Expression = { $_.LastWriteTime }; Descending = $true }
    if ($matched.Count -gt 2) {
        $matched | Select-Object -Skip 2 | Remove-Item -Force
    }
}

Write-Host ""
Write-Host "Build complete! Unified Splash-Card Installer ready in: $setupOutPath" -ForegroundColor Green
Get-ChildItem $distDir | Format-Table Name, Length, LastWriteTime
