<#
.SYNOPSIS
    Builds QlinkSuperDisplay UMDF 2.0 + IddCx virtual display driver using Visual Studio + WDK.
.EXAMPLE
    .\scripts\build-vdd-driver.ps1 -Configuration Release
#>
param(
    [ValidateSet("Debug", "Release")]
    [string]$Configuration = "Release",
    [string]$Platform = "x64",
    [switch]$TestSign
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path $PSScriptRoot -Parent
$projPath = Join-Path $repoRoot "drivers\qlink-super-display\QlinkSuperDisplay.vcxproj"

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) {
    Write-Error "Visual Studio + WDK not found. Install Visual Studio 2022 (Desktop C++) and Windows Driver Kit (WDK) 10/11 first."
    exit 1
}
$msbuild = & $vswhere -latest -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\MSBuild.exe" | Select-Object -First 1
if (-not $msbuild) {
    Write-Error "MSBuild.exe not found in Visual Studio installation."
    exit 1
}

$kits = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\Include\*\um\iddcx" -ErrorAction SilentlyContinue
if (-not $kits) {
    Write-Error "WDK IddCx headers not found under C:\Program Files (x86)\Windows Kits\10\Include\*\um\iddcx."
    exit 1
}

Write-Host "Building QlinkSuperDisplay ($Configuration|$Platform)..." -ForegroundColor Cyan
& $msbuild $projPath /p:Configuration=$Configuration /p:Platform=$Platform /m
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$outDir = Join-Path $repoRoot "drivers\qlink-super-display\$Platform\$Configuration\QlinkSuperDisplay"
Write-Host "Driver package ready: $outDir" -ForegroundColor Green

if ($TestSign) {
    Write-Host "Tip: For internal testing without EV/WHQL signing, enable test signing via 'bcdedit /set testsigning on' and sign the .cat/.dll with signtool." -ForegroundColor Yellow
}
