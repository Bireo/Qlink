<#
.SYNOPSIS
    Installs or uninstalls the QlinkSuperDisplay UMDF 2.0 IddCx virtual display driver.
    Requires Administrator privileges once during installation; daily runtime requires zero UAC!
.EXAMPLE
    .\scripts\install-vdd-driver.ps1 -InfPath ".\drivers\qlink-super-display\x64\Release\QlinkSuperDisplay\QlinkSuperDisplay.inf"
    .\scripts\install-vdd-driver.ps1 -Uninstall
#>
param(
    [string]$InfPath = "",
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"

$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Error "Administrator privileges are required to install/uninstall the Qlink Virtual Super Display driver."
    exit 1
}

if ($Uninstall) {
    Write-Host "Removing QlinkSuperDisplay virtual device & driver package..." -ForegroundColor Cyan
    $devs = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -contains "Root\QlinkSuperDisplay" -or $_.FriendlyName -like "*Qlink*Super Display*" }
    foreach ($d in $devs) {
        & pnputil /remove-device $d.InstanceId | Out-Null
    }
    $drivers = & pnputil /enum-drivers | Out-String
    if ($drivers -match '(oem\d+\.inf)[^\r\n]*[\r\n]+[^\r\n]*QlinkSuperDisplay\.inf') {
        $oemInf = $Matches[1]
        & pnputil /delete-driver $oemInf /uninstall /force
    }
    Write-Host "QlinkSuperDisplay uninstalled cleanly." -ForegroundColor Green
    exit 0
}

if ([string]::IsNullOrWhiteSpace($InfPath)) {
    $repoRoot = Split-Path $PSScriptRoot -Parent
    $InfPath = Join-Path $repoRoot "drivers\qlink-super-display\x64\Release\QlinkSuperDisplay\QlinkSuperDisplay.inf"
}
if (-not (Test-Path $InfPath)) {
    Write-Error "INF not found: $InfPath. Build the driver first with .\scripts\build-vdd-driver.ps1 (requires WDK)."
    exit 1
}

Write-Host "Staging & installing QlinkSuperDisplay driver via pnputil..." -ForegroundColor Cyan
& pnputil /add-driver $InfPath /install
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

# Create persistent software root device node (Root\QlinkSuperDisplay) if not already present.
$existing = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -contains "Root\QlinkSuperDisplay" }
if (-not $existing) {
    $devgen = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\Tools\*\x64\devgen.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($devgen) {
        & $devgen.FullName /add /bus ROOT /hardwareid Root\QlinkSuperDisplay | Out-Null
        & pnputil /scan-devices | Out-Null
    } else {
        Write-Warning "Driver staged in Windows Driver Store. Run devgen/SwDeviceCreate to instantiate Root\QlinkSuperDisplay if not created automatically."
    }
}

Write-Host "Qlink Virtual Super Display driver installed! Daily Qlink Host usage requires zero UAC." -ForegroundColor Green
