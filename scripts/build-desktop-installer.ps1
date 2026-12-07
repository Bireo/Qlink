# Builds the formal Qlink Windows Desktop Unified Installer (Tauri 2 + Custom Splash-Card SFX Setup/Updater/Uninstaller)
# Supports 3 isolated channels:
#   -Channel prod (default, Qlink formal release -> dist-release/)
#   -Channel dev  (isolated Qlink Dev -> dist-release/)
#   -Channel lab  (LOCAL-ONLY Qlink Lab experimental beta -> dist-local-lab/, gitignored & never published)
param(
    [ValidateSet("prod", "dev", "lab")]
    [string]$Channel = "prod",
    [string]$LabTag = "lab.1"
)

$ErrorActionPreference = "Stop"
$isDev = ($Channel -eq "dev")
$isLab = ($Channel -eq "lab")
$hasTelemetry = ($isDev -or $isLab)
$root = Split-Path $PSScriptRoot -Parent
. "$PSScriptRoot\dev-env.ps1"

$channelLabel = if ($isLab) {
    "Qlink Lab (LOCAL-ONLY experimental beta: $LabTag)"
} elseif ($isDev) {
    "Qlink Dev (dev-telemetry)"
} else {
    "Qlink Release (prod)"
}
Write-Host "[1/5] Building optimized Rust core engines for $channelLabel..." -ForegroundColor Cyan
Set-Location $root
if ($hasTelemetry) {
    D:\Tool\rust-gnu\bin\cargo.exe build --release -p qlink-hub
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    D:\Tool\rust-gnu\bin\cargo.exe build --release -p qlink-host-win -p qlink-viewer-win --features dev-telemetry
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} else {
    D:\Tool\rust-gnu\bin\cargo.exe build --release --bin qlink-hub --bin qlink-host-win --bin qlink-viewer-win
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

Write-Host "[2/5] Building Apple-Notes React/TypeScript frontend..." -ForegroundColor Cyan
$env:VITE_QLINK_DEV_CHANNEL = if ($hasTelemetry) { "true" } else { "false" }
Set-Location (Join-Path $root "apps\desktop")
npm run build
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[3/5] Staging companion binaries & building $channelLabel Desktop binary..." -ForegroundColor Cyan
$binDir = Join-Path $root "apps\desktop\src-tauri\bin"
New-Item -ItemType Directory -Force -Path $binDir | Out-Null
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-hub.exe" $binDir
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-host-win.exe" $binDir
Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-viewer-win.exe" $binDir

$releaseVer = (Get-Content (Join-Path $root "apps\desktop\src-tauri\tauri.conf.json") -Raw | ConvertFrom-Json).version
$devConfObj = Get-Content (Join-Path $root "apps\desktop\src-tauri\tauri.dev.conf.json") -Raw | ConvertFrom-Json
$devVer = if ($devConfObj.PSObject.Properties.Name -contains "version" -and -not [string]::IsNullOrWhiteSpace($devConfObj.version)) { $devConfObj.version } else { $releaseVer }
$versionTag = if ($isLab) { "${releaseVer}-${LabTag}" } elseif ($isDev) { $devVer } else { $releaseVer }
$env:QLINK_BUILD_VERSION = $versionTag

Set-Location (Join-Path $root "apps\desktop")
$env:LOCALAPPDATA = "D:\Tool\cargo-ascii\tauri-cache"
New-Item -ItemType Directory -Force -Path $env:LOCALAPPDATA | Out-Null
if ($isLab) {
    npx tauri build --no-bundle --target x86_64-pc-windows-gnu --config src-tauri/tauri.lab.conf.json -- --features lab-channel
} elseif ($isDev) {
    npx tauri build --no-bundle --target x86_64-pc-windows-gnu --config src-tauri/tauri.dev.conf.json -- --features dev-telemetry
} else {
    npx tauri build --no-bundle --target x86_64-pc-windows-gnu
}
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "[4/5] Building Unified Setup / Updater / Uninstaller for $channelLabel..." -ForegroundColor Cyan
Set-Location (Join-Path $root "apps\installer")
if ($isLab) {
    D:\Tool\rust-gnu\bin\cargo.exe build --release --target x86_64-pc-windows-gnu --bin qlink-setup-stub --bin qlink-sfx-packer
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    D:\Tool\rust-gnu\bin\cargo.exe build --release --target x86_64-pc-windows-gnu -p qlink-setup-ui --features lab-channel
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} elseif ($isDev) {
    D:\Tool\rust-gnu\bin\cargo.exe build --release --target x86_64-pc-windows-gnu --bin qlink-setup-stub --bin qlink-sfx-packer
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    D:\Tool\rust-gnu\bin\cargo.exe build --release --target x86_64-pc-windows-gnu -p qlink-setup-ui --features dev-channel
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} else {
    D:\Tool\rust-gnu\bin\cargo.exe build --release --target x86_64-pc-windows-gnu --bin qlink-setup-stub --bin qlink-setup-ui --bin qlink-sfx-packer
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$distDir = if ($isLab) { Join-Path $root "dist-local-lab" } else { Join-Path $root "dist-release" }
$prefix = if ($isLab) { "Qlink-Lab" } elseif ($isDev) { "Qlink-Dev" } else { "Qlink" }
$portableDir = Join-Path $distDir "$prefix-Portable"
New-Item -ItemType Directory -Force -Path $distDir, (Join-Path $portableDir "bin") | Out-Null

$targetBinDir = "$env:CARGO_TARGET_DIR\x86_64-pc-windows-gnu\release"
$setupOutPath = Join-Path $distDir "${prefix}_${versionTag}_x64-setup.exe"
Write-Host "[5/5] Packing unified Windows Installer ($setupOutPath)..." -ForegroundColor Cyan

& "$targetBinDir\qlink-sfx-packer.exe" `
    --stub "$targetBinDir\qlink-setup-stub.exe" `
    --ui-exe "$targetBinDir\qlink-setup-ui.exe" `
    --webview-dll "$targetBinDir\WebView2Loader.dll" `
    --app-exe "$targetBinDir\qlink-desktop.exe" `
    --bin-dir "$binDir" `
    --version "$versionTag" `
    --out "$setupOutPath"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Copy-Item -Force "$targetBinDir\qlink-desktop.exe" (Join-Path $distDir "$prefix.exe") -ErrorAction SilentlyContinue
Copy-Item -Force "$targetBinDir\WebView2Loader.dll" (Join-Path $distDir "WebView2Loader.dll") -ErrorAction SilentlyContinue
Copy-Item -Force "$targetBinDir\qlink-desktop.exe" (Join-Path $portableDir "$prefix.exe") -ErrorAction SilentlyContinue
Copy-Item -Force "$targetBinDir\WebView2Loader.dll" (Join-Path $portableDir "WebView2Loader.dll") -ErrorAction SilentlyContinue
Copy-Item -Force "$binDir\*" (Join-Path $portableDir "bin") -ErrorAction SilentlyContinue
if (-not $isDev -and -not $isLab) {
    Copy-Item -Force "$env:CARGO_TARGET_DIR\release\qlink-hub.exe" $distDir
}

# Auto-retention (QDisk/Qlink strict SemVer rule): keep ONLY latest + previous 1 version per platform & channel in dist-release
function Get-SemVerSortKey([string]$fileName) {
    if ($fileName -match '(\d+)\.(\d+)\.(\d+)') {
        return ([int]$matches[1] * 1000000) + ([int]$matches[2] * 1000) + [int]$matches[3]
    }
    return 0
}
foreach ($pat in @("Qlink_*_x64-setup.exe", "Qlink-Dev_*_x64-setup.exe", "Qlink-Android-*.apk", "Qlink-Dev-Android-*.apk", "Qlink-iOS-*.ipa", "Qlink-Dev-iOS-*.ipa")) {
    $matched = Get-ChildItem -Path $distDir -Filter $pat -File -ErrorAction SilentlyContinue |
        Sort-Object @{ Expression = { Get-SemVerSortKey $_.Name }; Descending = $true }, @{ Expression = { $_.LastWriteTime }; Descending = $true }
    if ($matched.Count -gt 2) {
        $matched | Select-Object -Skip 2 | Remove-Item -Force
    }
}

Write-Host ""
Write-Host "Build complete ($channelLabel)! Unified Installer ready in: $setupOutPath" -ForegroundColor Green
Get-ChildItem $distDir | Format-Table Name, Length, LastWriteTime
