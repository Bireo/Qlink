<#
.SYNOPSIS
    构建 QlinkSuperDisplay UMDF 2.0 + IddCx 双目标虚拟屏驱动（Win10 IddCx 1.4 与 Win11 IddCx 1.10 严格隔离）并合并打包。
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
$drvRoot = Join-Path $repoRoot "drivers\qlink-super-display"
$projPath = Join-Path $drvRoot "QlinkSuperDisplay.vcxproj"
$infPath = Join-Path $drvRoot "QlinkSuperDisplay.inf"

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

$kits14 = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\Include\*\um\iddcx\1.4" -ErrorAction SilentlyContinue
if (-not $kits14) {
    Write-Error "WDK IddCx 1.4 headers not found under C:\Program Files (x86)\Windows Kits\10\Include\*\um\iddcx\1.4."
    exit 1
}
$kits110 = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\Include\*\um\iddcx\1.10" -ErrorAction SilentlyContinue
if (-not $kits110) {
    Write-Error "WDK IddCx 1.10 headers not found under C:\Program Files (x86)\Windows Kits\10\Include\*\um\iddcx\1.10 (install WDK 11 22H2+)."
    exit 1
}

$win10Config = $Configuration
$win11Config = "${Configuration}_Win11"

Write-Host "Building QlinkSuperDisplay Win10 IddCx 1.4 ($win10Config|$Platform)..." -ForegroundColor Cyan
& $msbuild $projPath /p:Configuration=$win10Config /p:Platform=$Platform /p:EnableInf2Cat=false /m
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

Write-Host "Building QlinkSuperDisplay Win11 IddCx 1.10 ($win11Config|$Platform)..." -ForegroundColor Cyan
& $msbuild $projPath /p:Configuration=$win11Config /p:Platform=$Platform /p:EnableInf2Cat=false /m
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

# 定位 Win10 与 Win11 编译产物并合并到统一 staging 目录（主 DLL 在根目录，1.10 DLL 在 win11\ 子目录）
$win10Dll = Get-ChildItem -Path (Join-Path $drvRoot "$Platform\$win10Config") -Filter "QlinkSuperDisplay.dll" -Recurse | Select-Object -First 1
$win11Dll = Get-ChildItem -Path (Join-Path $drvRoot "$Platform\$win11Config") -Filter "QlinkSuperDisplay_110.dll" -Recurse | Select-Object -First 1
if (-not $win10Dll) {
    Write-Error "Missing Win10 build output QlinkSuperDisplay.dll under $Platform\$win10Config"
    exit 1
}
if (-not $win11Dll) {
    Write-Error "Missing Win11 build output QlinkSuperDisplay_110.dll under $Platform\$win11Config"
    exit 1
}

$stageDir = Join-Path $drvRoot "$Platform\$Configuration\QlinkSuperDisplay"
$stageWin11Dir = Join-Path $stageDir "win11"
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
New-Item -ItemType Directory -Force -Path $stageWin11Dir | Out-Null

Copy-Item -Force $infPath (Join-Path $stageDir "QlinkSuperDisplay.inf")
Copy-Item -Force $win10Dll.FullName (Join-Path $stageDir "QlinkSuperDisplay.dll")
Copy-Item -Force $win11Dll.FullName (Join-Path $stageWin11Dir "QlinkSuperDisplay_110.dll")

# 可选：拷贝 PDB 符号文件方便排查崩溃（不写入 INF）
$win10Pdb = [System.IO.Path]::ChangeExtension($win10Dll.FullName, ".pdb")
$win11Pdb = [System.IO.Path]::ChangeExtension($win11Dll.FullName, ".pdb")
if (Test-Path $win10Pdb) { Copy-Item -Force $win10Pdb (Join-Path $stageDir "QlinkSuperDisplay.pdb") }
if (Test-Path $win11Pdb) { Copy-Item -Force $win11Pdb (Join-Path $stageWin11Dir "QlinkSuperDisplay_110.pdb") }

# 合并目录后执行 Inf2Cat 校验并生成 .cat 目录文件，防止单配置缺文件报错
$inf2cat = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x86\inf2cat.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1
if (-not $inf2cat) {
    $inf2cat = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\inf2cat.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1
}
if ($inf2cat) {
    Write-Host "Running Inf2Cat on merged staging package: $stageDir" -ForegroundColor Cyan
    & $inf2cat.FullName "/driver:$stageDir" "/os:10_19H1_X64,10_NI_X64"
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
} else {
    Write-Warning "inf2cat.exe not found in Windows Kits; skipped .cat catalog generation."
}

Write-Host "Merged dual-target driver package ready: $stageDir" -ForegroundColor Green

if ($TestSign) {
    Write-Host "Tip: For internal testing without EV/WHQL signing, enable test signing via 'bcdedit /set testsigning on' and sign the .cat/.dll with signtool." -ForegroundColor Yellow
}
