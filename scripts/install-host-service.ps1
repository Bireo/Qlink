<#
.SYNOPSIS
    Installs Qlink Windows Host as a privileged Windows SYSTEM Scheduled Task / Service
    so it runs on boot, survives lock screens, and can control UAC / Secure Desktop prompts.
.EXAMPLE
    # Run in an elevated (Administrator) PowerShell:
    .\scripts\install-host-service.ps1 -HubUrl "wss://hub.example.com/ws" -AssistCode "849-271"
#>
param(
    [string]$BinaryPath = "D:\Tool\qlink-target\release\qlink-host-win.exe",
    [string]$HubUrl = "ws://127.0.0.1:9000/ws",
    [string]$AssistCode = "",
    [switch]$PrivacyScreen,
    [switch]$MuteHost
)

$ErrorActionPreference = "Stop"

# Ensure Administrator privileges
$currentPrincipal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $currentPrincipal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Error "Please run this script as Administrator (required for SYSTEM / UAC-capable installation)."
    exit 1
}

if (-not (Test-Path $BinaryPath)) {
    Write-Error "Host binary not found at $BinaryPath. Run .\scripts\build-release.ps1 first."
    exit 1
}

$argsList = @("--hub-url", $HubUrl)
if ($AssistCode -ne "") { $argsList += @("--assist-code", $AssistCode) }
if ($PrivacyScreen) { $argsList += "--privacy-screen" }
if ($MuteHost) { $argsList += "--mute-host" }
$argString = $argsList -join " "

$taskName = "QlinkHostDaemon"
$action = New-ScheduledTaskAction -Execute $BinaryPath -Argument $argString
$trigger = New-ScheduledTaskTrigger -AtStartup
$principal = New-ScheduledTaskPrincipal -UserId "SYSTEM" -LogonType ServiceAccount -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)

Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName $taskName

Write-Host ""
Write-Host "Qlink Host installed & started under SYSTEM (Highest / UAC-capable)!" -ForegroundColor Green
Write-Host "  Task Name : $taskName"
Write-Host "  Binary    : $BinaryPath"
Write-Host "  Args      : $argString"
