# Builds the formal Qlink Windows Desktop Installer (Tauri 2 + bundled Release core engines)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
. "$PSScriptRoot\dev-env.ps1"

Write-Host "[1/4] Building optimized Rust core engines (qlink-hub, qlink-host-win, qlink-viewer-win)..." -ForegroundColor Cyan
Set-Location $root
D:\Tool\rust-gnu\bin\cargo.exe build --release --bin qlink-hub --bin qlink-host-win --bin qlink-viewer-win
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[2/4] Building Apple-Notes React/TypeScript frontend..." -ForegroundColor Cyan
Set-Location (Join-Path $root "apps\desktop")
npm run build
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[3/4] Staging companion binaries into apps\desktop\src-tauri\bin..." -ForegroundColor Cyan
$binDir = Join-Path $root "apps\desktop\src-tauri\bin"
New-Item -ItemType Directory -Force -Path $binDir | Out-Null
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-hub.exe" $binDir
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-host-win.exe" $binDir
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-viewer-win.exe" $binDir

Write-Host "[4/4] Packaging Tauri 2 Windows Installer (NSIS .exe)..." -ForegroundColor Cyan
Set-Location (Join-Path $root "apps\desktop")
$env:LOCALAPPDATA = "D:\Tool\cargo-ascii\tauri-cache"
New-Item -ItemType Directory -Force -Path $env:LOCALAPPDATA | Out-Null
npx tauri build --target x86_64-pc-windows-gnu
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$releaseVer = (Get-Content (Join-Path $root "apps\desktop\src-tauri\tauri.conf.json") -Raw | ConvertFrom-Json).version
$distDir = Join-Path $root "dist-release"
$portableDir = Join-Path $distDir "Qlink-Portable"
New-Item -ItemType Directory -Force -Path $distDir, (Join-Path $portableDir "bin") | Out-Null

$nsisOut = Get-ChildItem "$env:CARGO_TARGET_DIR\x86_64-pc-windows-gnu\release\bundle\nsis\*-setup.exe" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if ($nsisOut) {
    Copy-Item -Force $nsisOut.FullName (Join-Path $distDir "Qlink_${releaseVer}_x64-setup.exe")
}
Copy-Item -Force "$env:CARGO_TARGET_DIR\x86_64-pc-windows-gnu\release\qlink-desktop.exe" (Join-Path $distDir "Qlink.exe") -ErrorAction SilentlyContinue
Copy-Item -Force "$env:CARGO_TARGET_DIR\x86_64-pc-windows-gnu\release\WebView2Loader.dll" (Join-Path $distDir "WebView2Loader.dll") -ErrorAction SilentlyContinue
Copy-Item -Force "$env:CARGO_TARGET_DIR\x86_64-pc-windows-gnu\release\qlink-desktop.exe" (Join-Path $portableDir "Qlink.exe") -ErrorAction SilentlyContinue
Copy-Item -Force "$env:CARGO_TARGET_DIR\x86_64-pc-windows-gnu\release\WebView2Loader.dll" (Join-Path $portableDir "WebView2Loader.dll") -ErrorAction SilentlyContinue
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
Write-Host "Build complete! Installers ready in: $distDir" -ForegroundColor Green
Get-ChildItem $distDir | Format-Table Name, Length, LastWriteTime
