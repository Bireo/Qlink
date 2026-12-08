<#
.SYNOPSIS
    Stage 7 Dual-Machine Evidence Capture Launcher (Host or Viewer).
.DESCRIPTION
    Configures unified Stage 7 full-stack observability (`perf_trace` 8-stage QPC + ClockSync,
    `wire_tap` Wireshark `.pcapng` + `wire_events.jsonl`, `sqc_decisions.jsonl`, 5s OS
    `sys_resources.jsonl`, `manifest.json`, and optional native Windows `pktmon` NIC/TUN capture),
    launches the target Qlink binary or Desktop app, waits for completion, and archives a
    self-contained Stage 7 evidence folder/ZIP ready for `stage7_verify_bundle.py`.
.EXAMPLE
    # Host machine (LAN run):
    .\scripts\perf\run_stage7_dual_machine.ps1 -Role host -Scenario N1_LAN_TEXT -Exe .\qlink-host-win.exe -ExtraArgs @("--hub-url","wss://...")
    # Viewer machine (with OS pktmon capture & 5% weaknet):
    .\scripts\perf\run_stage7_dual_machine.ps1 -Role viewer -Scenario N3_POOR_5PCT -Exe .\qlink-viewer-win.exe -EnablePktmon -ExtraArgs @("--target","<ID>")
#>
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("host", "viewer", "desktop")]
    [string]$Role,

    [string]$Scenario = "N1_LAN_TEXT",
    [string]$OutRoot = "results\stage7_runs",
    [string]$Exe = "",
    [string[]]$ExtraArgs = @(),
    [switch]$EnablePktmon,
    [switch]$RawIp,
    [string]$ForceVendor = "",
    [hashtable]$ExtraEnv = @{},
    [switch]$ZipOutput
)

$ErrorActionPreference = "Stop"
$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$runDir = Join-Path $OutRoot "${Scenario}__${Role}__${stamp}"
New-Item -ItemType Directory -Force -Path $runDir | Out-Null
$absRunDir = (Resolve-Path $runDir).Path

# Record OS, GPU, NIC, and Git metadata for evidence chain traceability
$sysMeta = @{
    role = $Role
    scenario = $Scenario
    started_iso = (Get-Date -Format "o")
    computer_name = $env:COMPUTERNAME
    os_caption = (Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue).Caption
    os_version = [System.Environment]::OSVersion.VersionString
    gpus = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | ForEach-Object {
        @{ name = $_.Name; driver = $_.DriverVersion; status = $_.Status }
    })
    git_head = (git rev-parse --short HEAD 2>$null)
    git_dirty = [bool](git status --porcelain 2>$null)
    raw_ip = [bool]$RawIp
    pktmon = [bool]$EnablePktmon
    force_vendor = $ForceVendor
    extra_env = $ExtraEnv
}
$sysMeta | ConvertTo-Json -Depth 5 | Out-File -FilePath (Join-Path $absRunDir "machine_meta_${Role}.json") -Encoding utf8

# Set unified Stage 7 capture environment variables
$env:QLINK_STAGE7_CAPTURE = "1"
$env:QLINK_STAGE7_DIR = $absRunDir
$env:QLINK_STAGE7_ROLE = $Role
$env:QLINK_PERF_TRACE = "1"
$env:QLINK_PERF_TRACE_DIR = $absRunDir
$env:QLINK_PERF_TRACE_ROLE = $Role
$env:QLINK_WIRE_CAPTURE = "1"
$env:QLINK_WIRE_CAPTURE_DIR = $absRunDir
$env:QLINK_WIRE_CAPTURE_ROLE = $Role
if ($RawIp) { $env:QLINK_WIRE_CAPTURE_RAW_IP = "1" } else { Remove-Item Env:QLINK_WIRE_CAPTURE_RAW_IP -ErrorAction SilentlyContinue }
if ($ForceVendor) { $env:QLINK_PERF_FORCE_VENDOR = $ForceVendor }
foreach ($k in $ExtraEnv.Keys) {
    Set-Item -Path "Env:$k" -Value ([string]$ExtraEnv[$k])
}

$pktmonScript = Join-Path $PSScriptRoot "stage7_pktmon_capture.ps1"
$pktmonActive = $false

try {
    if ($EnablePktmon) {
        & $pktmonScript -Action Start -OutDir $absRunDir
        $pktmonActive = $true
    }

    if ($Exe -and (Test-Path $Exe)) {
        Write-Host "[Stage7] Launching $Exe ($Role) -> evidence dir: $absRunDir" -ForegroundColor Cyan
        $proc = Start-Process -FilePath $Exe -ArgumentList $ExtraArgs -PassThru -NoNewWindow
        $proc.WaitForExit()
        Write-Host "[Stage7] Process exited with code $($proc.ExitCode)" -ForegroundColor Yellow
    } else {
        Write-Host "[Stage7] Capture env armed in current shell -> $absRunDir" -ForegroundColor Green
        Write-Host "  QLINK_STAGE7_CAPTURE=1"
        Write-Host "  QLINK_STAGE7_DIR=$absRunDir"
        Write-Host "  QLINK_STAGE7_ROLE=$Role"
        Write-Host "Press ENTER once your Qlink $Role test session has finished..." -ForegroundColor Cyan
        [void](Read-Host)
    }
}
finally {
    if ($pktmonActive) {
        try {
            & $pktmonScript -Action Stop -OutDir $absRunDir
        } catch {
            Write-Warning "pktmon stop failed: $_"
        }
    }
}

$files = Get-ChildItem -Path $absRunDir -File | Select-Object Name, Length
Write-Host "`n[Stage7] Collected evidence files in ${absRunDir}:" -ForegroundColor Green
$files | Format-Table -AutoSize

if ($ZipOutput) {
    $zipPath = "${absRunDir}.zip"
    if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
    Compress-Archive -Path (Join-Path $absRunDir "*") -DestinationPath $zipPath
    Write-Host "[Stage7] Archived bundle -> $zipPath" -ForegroundColor Green
}
