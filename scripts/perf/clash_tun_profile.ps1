<#
.SYNOPSIS
  Qlink Stage 1 Isolated Clash / Mihomo TUN Test Wrapper (Windows)
.DESCRIPTION
  Launches or stops an isolated Mihomo/Clash Meta core instance using `clash_tun_rules.yaml`
  in a temporary config directory (never modifies user's daily Clash Verge/CFW config),
  verifies TUN adapter state, and restores routing cleanly on `-Action Reset`.
.EXAMPLE
  .\scripts\perf\clash_tun_profile.ps1 -Action Status
  .\scripts\perf\clash_tun_profile.ps1 -Action Start -Mode tun_fakeip -MihomoExe C:\Tools\mihomo.exe
  .\scripts\perf\clash_tun_profile.ps1 -Action Reset
#>

param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("Start", "Status", "Reset")]
    [string]$Action,

    [ValidateSet("tun_fakeip", "tun_strict_mtu1400")]
    [string]$Mode = "tun_fakeip",

    [string]$MihomoExe = "mihomo.exe",

    [string]$WorkDir = "$env:TEMP\qlink-stage1-clash-tun"
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$templateYaml = Join-Path $scriptDir "clash_tun_rules.yaml"
$pidFile = Join-Path $WorkDir "mihomo.pid"

function Show-TunAdapters {
    Write-Host "=== Active TUN / Virtual Adapters ===" -ForegroundColor Cyan
    Get-NetAdapter -ErrorAction SilentlyContinue |
        Where-Object { $_.InterfaceDescription -match "Wintun|Meta|Clash|Mihomo|TAP|WireGuard" -or $_.Name -match "Meta|Clash|TUN" } |
        Select-Object Name, Status, InterfaceDescription, LinkSpeed |
        Format-Table -AutoSize
}

if ($Action -eq "Status") {
    Show-TunAdapters
    if (Test-Path $pidFile) {
        $savedPid = (Get-Content -Raw $pidFile).Trim()
        $proc = Get-Process -Id $savedPid -ErrorAction SilentlyContinue
        if ($proc) {
            Write-Host "Isolated mihomo running (PID=$savedPid)" -ForegroundColor Green
        } else {
            Write-Host "Stale PID file ($savedPid), process not running." -ForegroundColor Yellow
        }
    } else {
        Write-Host "No isolated Stage 1 Clash TUN process tracked." -ForegroundColor Gray
    }
    exit 0
}

if ($Action -eq "Reset") {
    if (Test-Path $pidFile) {
        $savedPid = (Get-Content -Raw $pidFile).Trim()
        Stop-Process -Id $savedPid -Force -ErrorAction SilentlyContinue
        Remove-Item -Force $pidFile -ErrorAction SilentlyContinue
        Write-Host "Stopped isolated mihomo PID=$savedPid" -ForegroundColor Green
    } else {
        Write-Host "No tracked Stage 1 Clash TUN PID to stop." -ForegroundColor Yellow
    }
    Start-Sleep -Milliseconds 500
    Show-TunAdapters
    exit 0
}

# Action == Start
$cmd = Get-Command $MihomoExe -ErrorAction SilentlyContinue
if (-not $cmd) {
    throw "Mihomo/Clash executable not found: '$MihomoExe'. Pass -MihomoExe <path> on an isolated test machine."
}

New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
$cfgPath = Join-Path $WorkDir "config.yaml"
$yaml = Get-Content -Raw -Path $templateYaml
if ($Mode -eq "tun_strict_mtu1400") {
    $yaml = $yaml -replace "mtu:\s*1500", "mtu: 1400"
    $yaml = $yaml -replace "strict-route:\s*false", "strict-route: true"
}
Set-Content -Path $cfgPath -Value $yaml -Encoding UTF8

Write-Host "Starting isolated Clash TUN ($Mode) -> $cfgPath" -ForegroundColor Cyan
$proc = Start-Process -FilePath $cmd.Source -ArgumentList @("-d", $WorkDir, "-f", $cfgPath) -PassThru -WindowStyle Hidden
Set-Content -Path $pidFile -Value $proc.Id -Encoding ASCII
Start-Sleep -Seconds 2
Show-TunAdapters
Write-Host "Clash TUN started (PID=$($proc.Id)). Run '.\scripts\perf\clash_tun_profile.ps1 -Action Reset' when done." -ForegroundColor Green
