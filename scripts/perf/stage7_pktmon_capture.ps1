<#
.SYNOPSIS
    Stage 7 Windows Native OS-Layer Packet Capture via pktmon (Zero Third-Party Dependencies).
.DESCRIPTION
    Captures real NIC / Clash TUN / loopback UDP & TCP packets at the Windows networking stack
    using built-in `pktmon.exe`, converts `.etl` into standard Wireshark `.pcapng`, and exports
    OS packet-drop counters (`pktmon counters`) to cross-check NIC/TUN loss vs Qlink app drops.
.EXAMPLE
    .\scripts\perf\stage7_pktmon_capture.ps1 -Action Start -OutDir E:\stage7-runs\lan_run1
    .\scripts\perf\stage7_pktmon_capture.ps1 -Action Stop  -OutDir E:\stage7-runs\lan_run1
#>
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("Start", "Stop", "Status", "Reset")]
    [string]$Action,

    [string]$OutDir = "$env:TEMP\qlink-stage7-pktmon",
    [int]$PktSizeBytes = 128,
    [int[]]$Ports = @()
)

$ErrorActionPreference = "Stop"

function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $p = New-Object Security.Principal.WindowsPrincipal($id)
    return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not (Get-Command pktmon.exe -ErrorAction SilentlyContinue)) {
    Write-Error "pktmon.exe not found (requires Windows 10 2004+ / Windows 11)."
    exit 1
}

if ($Action -in @("Start", "Stop", "Reset") -and -not (Test-IsAdmin)) {
    Write-Error "pktmon $Action requires an elevated (Administrator) PowerShell session."
    exit 1
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$etlPath = Join-Path $OutDir "os_pktmon.etl"
$pcapPath = Join-Path $OutDir "os_pktmon.pcapng"
$countersPath = Join-Path $OutDir "os_pktmon_counters.txt"
$compPath = Join-Path $OutDir "os_pktmon_components.txt"

switch ($Action) {
    "Status" {
        & pktmon.exe status
    }
    "Reset" {
        & pktmon.exe stop 2>$null | Out-Null
        & pktmon.exe filter remove 2>$null | Out-Null
        & pktmon.exe reset 2>$null | Out-Null
        Write-Host "[Stage7 pktmon] Reset complete." -ForegroundColor Green
    }
    "Start" {
        & pktmon.exe stop 2>$null | Out-Null
        & pktmon.exe filter remove 2>$null | Out-Null
        & pktmon.exe reset 2>$null | Out-Null

        # Snapshot NIC & TUN adapter list for Clash TUN / physical NIC binding audits
        & pktmon.exe list --json | Out-File -FilePath $compPath -Encoding utf8

        if ($Ports.Count -gt 0) {
            foreach ($pt in $Ports) {
                & pktmon.exe filter add "QlinkUDP_$pt" -t UDP -p $pt | Out-Null
                & pktmon.exe filter add "QlinkTCP_$pt" -t TCP -p $pt | Out-Null
            }
        } else {
            # Capture all UDP (QUIC/STUN/Disco/Relay) + TLS/WS signaling TCP 443/8443/9000
            & pktmon.exe filter add "QlinkAllUDP" -t UDP | Out-Null
            & pktmon.exe filter add "QlinkSig443" -t TCP -p 443 | Out-Null
            & pktmon.exe filter add "QlinkSig9000" -t TCP -p 9000 | Out-Null
        }

        Write-Host "[Stage7 pktmon] Starting OS-layer capture -> $etlPath (snaplen=$PktSizeBytes B)..." -ForegroundColor Cyan
        & pktmon.exe start --capture --pkt-size $PktSizeBytes --comp nics --file-name $etlPath --log-mode circular --file-size 256
        if ($LASTEXITCODE -ne 0) {
            throw "pktmon start failed with exit code $LASTEXITCODE"
        }
        Write-Host "[Stage7 pktmon] Active. Run your Qlink dual-machine session, then execute -Action Stop." -ForegroundColor Green
    }
    "Stop" {
        Write-Host "[Stage7 pktmon] Collecting NIC/TUN drop counters..." -ForegroundColor Cyan
        & pktmon.exe counters | Out-File -FilePath $countersPath -Encoding utf8
        & pktmon.exe stop | Out-Null
        & pktmon.exe filter remove 2>$null | Out-Null

        if (Test-Path $etlPath) {
            Write-Host "[Stage7 pktmon] Converting $etlPath -> $pcapPath ..." -ForegroundColor Cyan
            & pktmon.exe etl2pcap $etlPath --out $pcapPath
            if ($LASTEXITCODE -eq 0 -and (Test-Path $pcapPath)) {
                $sz = (Get-Item $pcapPath).Length
                Write-Host "[Stage7 pktmon] Exported $pcapPath ($sz bytes) & $countersPath" -ForegroundColor Green
            } else {
                Write-Warning "pktmon etl2pcap returned code $LASTEXITCODE; raw ETL preserved at $etlPath"
            }
        } else {
            Write-Warning "No ETL file found at $etlPath"
        }
    }
}
