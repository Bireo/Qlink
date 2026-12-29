# Run from PowerShell 7. Each trial starts a fresh test process and verifies
# real runtime activation (`EXP_FLAG_TRIGGER:<NAME>=<N>` with N > 0) per flag.
# Passing unit suites still requires real-device validation before default-on.
[CmdletBinding()]
param([string]$EvidenceDir = (Join-Path ([IO.Path]::GetTempPath()) ("qlink-matrix-" + [guid]::NewGuid())))
$ErrorActionPreference = 'Stop'

$mediaOpt = @('--config','profile.test.package.qlink-media.opt-level=2')
function New-SuiteCmd([string[]]$ArgsList, [ValidateSet('trigger_probe','regression')][string]$Role = 'trigger_probe') {
    [pscustomobject]@{ Args = $ArgsList; Role = $Role }
}
$trials = [ordered]@{
    QLINK_ADAPTIVE_CWND      = @(
        (New-SuiteCmd @('-p','qlink-net','--lib','congestion_cc::') 'trigger_probe')
    )
    QLINK_SMOOTH_WAN         = @(
        (New-SuiteCmd (@('-p','qlink-media','--lib','pacer::') + $mediaOpt) 'trigger_probe')
    )
    QLINK_OUTPUT_DEADLINE    = @(
        (New-SuiteCmd (@('-p','qlink-media','--lib','nack') + $mediaOpt) 'regression'),
        (New-SuiteCmd @('-p','qlink-core','--lib','output_deadline') 'trigger_probe')
    )
    QLINK_STRICT_WIRE_BUDGET = @(
        (New-SuiteCmd (@('-p','qlink-media','--lib','feedback::') + $mediaOpt) 'regression'),
        (New-SuiteCmd (@('-p','qlink-host-win','--bin','qlink-host-win','exp_flag_strict_wire_budget') + $mediaOpt) 'trigger_probe')
    )
    QLINK_FRAME_AGE          = @(
        (New-SuiteCmd (@('-p','qlink-media','--lib','age_limit') + $mediaOpt) 'regression'),
        (New-SuiteCmd (@('-p','qlink-host-win','--bin','qlink-host-win','exp_flag_frame_age') + $mediaOpt) 'trigger_probe')
    )
    QLINK_NORMALIZE_CONTENT  = @(
        (New-SuiteCmd (@('-p','qlink-media','--lib','operating_point::') + $mediaOpt) 'trigger_probe'),
        (New-SuiteCmd (@('-p','qlink-host-win','--bin','qlink-host-win','exp_flag_normalize_content') + $mediaOpt) 'trigger_probe')
    )
    QLINK_STABLE_UPSCALE     = @(
        (New-SuiteCmd (@('-p','qlink-media','--lib','operating_point::') + $mediaOpt) 'trigger_probe')
    )
}

$saved = @{}
foreach ($name in @($trials.Keys) + 'QLINK_EVIDENCE_DIR') {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name,'Process')
}
$runs = [Collections.Generic.List[object]]::new()
$trialSummaries = [Collections.Generic.List[object]]::new()
$EvidenceDir = [IO.Path]::GetFullPath($EvidenceDir)
if (Test-Path -LiteralPath $EvidenceDir) { throw 'Choose a new evidence directory' }
[void][IO.Directory]::CreateDirectory($EvidenceDir)
Write-Output "Evidence $EvidenceDir"
Push-Location (Join-Path $PSScriptRoot '..')
try {
    foreach ($trial in @('default') + @($trials.Keys) + 'combined') {
        foreach ($name in $trials.Keys) {
            $value = if ($trial -eq $name -or $trial -eq 'combined') {'1'} else {'0'}
            [Environment]::SetEnvironmentVariable($name,$value,'Process')
        }
        $env:QLINK_EVIDENCE_DIR = Join-Path $EvidenceDir $trial
        $suites = if ($trials.Contains($trial)) { @($trial) } else { @($trials.Keys) + 'e2e' }
        $done = @{}
        $trialTriggers = [ordered]@{}
        $trialPassedTotal = 0

        $expectedEnabled = if ($trial -eq 'default') {
            @()
        } elseif ($trial -eq 'combined') {
            @($trials.Keys)
        } else {
            @($trial)
        }

        foreach ($suite in $suites) {
            $cmdList = if ($suite -eq 'e2e') {
                @(New-SuiteCmd @('-p','qlink-core','--test','e2e_session','e2e_') 'regression')
            } else {
                @($trials[$suite])
            }
            foreach ($entry in $cmdList) {
                $params = @($entry.Args)
                $id = $params -join ' '
                if ($done[$id]) { continue }
                $done[$id] = $true

                $log = & cargo test --offline @params -- --test-threads=1 --nocapture 2>&1
                $exit = $LASTEXITCODE
                $lines = @($log | ForEach-Object { [string]$_ })
                $summary = ($lines | Select-String 'test result: ok\. ([1-9][0-9]*) passed; 0 failed' | Select-Object -Last 1)
                if ($exit -ne 0 -or !$summary) {
                    $lines | Select-Object -Last 30 | Write-Output
                    throw "Failed or empty test selection: $trial $id"
                }

                $suiteTriggers = [ordered]@{}
                foreach ($line in $lines) {
                    foreach ($m in [regex]::Matches($line, 'EXP_FLAG_TRIGGER:(QLINK_[A-Z0-9_]+)=([0-9]+)')) {
                        $flagName = $m.Groups[1].Value
                        $flagCount = [int64]$m.Groups[2].Value
                        if (-not $suiteTriggers.Contains($flagName)) { $suiteTriggers[$flagName] = [int64]0 }
                        $suiteTriggers[$flagName] += $flagCount
                        if (-not $trialTriggers.Contains($flagName)) { $trialTriggers[$flagName] = [int64]0 }
                        $trialTriggers[$flagName] += $flagCount
                    }
                }
                $passedCount = [int]$summary.Matches[0].Groups[1].Value
                $trialPassedTotal += $passedCount
                $suiteTriggerTotal = [int64]0
                $suiteUnexpected = [Collections.Generic.List[string]]::new()
                foreach ($flagName in $suiteTriggers.Keys) {
                    $cnt = [int64]$suiteTriggers[$flagName]
                    $suiteTriggerTotal += $cnt
                    if ($flagName -notin $expectedEnabled -and $cnt -gt 0) {
                        $suiteUnexpected.Add("$flagName=$cnt")
                    }
                }

                $suiteVerified = if ($entry.Role -eq 'regression' -or $trial -eq 'default') {
                    ($suiteUnexpected.Count -eq 0)
                } else {
                    ($suiteTriggerTotal -gt 0 -and $suiteUnexpected.Count -eq 0)
                }

                $runs.Add([pscustomobject]@{
                    trial               = $trial
                    suite               = $id
                    suite_role          = $entry.Role
                    passed              = $passedCount
                    trigger_counts      = $suiteTriggers
                    trigger_count       = $suiteTriggerTotal
                    unexpected_triggers = @($suiteUnexpected)
                    triggers_verified   = $suiteVerified
                })
            }
        }

        $missingFlags = [Collections.Generic.List[string]]::new()
        $unexpectedFlags = [Collections.Generic.List[string]]::new()
        $enabledCounts = [ordered]@{}
        $trialTriggerCount = [int64]0
        foreach ($flag in $expectedEnabled) {
            $cnt = if ($trialTriggers.Contains($flag)) { [int64]$trialTriggers[$flag] } else { [int64]0 }
            $enabledCounts[$flag] = $cnt
            $trialTriggerCount += $cnt
            if ($cnt -le 0) {
                $missingFlags.Add($flag)
            }
        }
        foreach ($flag in $trialTriggers.Keys) {
            $cnt = [int64]$trialTriggers[$flag]
            if ($flag -notin $expectedEnabled -and $cnt -gt 0) {
                $unexpectedFlags.Add("$flag=$cnt")
            }
        }
        $triggersVerified = ($missingFlags.Count -eq 0 -and $unexpectedFlags.Count -eq 0)

        $trialSummaries.Add([pscustomobject]@{
            trial               = $trial
            passed_total        = $trialPassedTotal
            enabled_flags       = @($expectedEnabled)
            trigger_counts      = if ($expectedEnabled.Count -gt 0) { $enabledCounts } else { $trialTriggers }
            trigger_count       = $trialTriggerCount
            triggers_verified   = $triggersVerified
            missing_triggers    = @($missingFlags)
            unexpected_triggers = @($unexpectedFlags)
        })

        if (-not $triggersVerified) {
            $reasons = [Collections.Generic.List[string]]::new()
            if ($missingFlags.Count -gt 0) {
                $reasons.Add("zero triggers recorded for enabled [$($missingFlags -join ', ')]")
            }
            if ($unexpectedFlags.Count -gt 0) {
                $reasons.Add("disabled flag leaked triggers [$($unexpectedFlags -join ', ')]")
            }
            throw "Trigger verification FAILED for trial '$trial': $($reasons -join '; ')"
        }

        $flagSummary = if ($expectedEnabled.Count -gt 0) {
            ($expectedEnabled | ForEach-Object { "$_=$($enabledCounts[$_])" }) -join ', '
        } else {
            'none (baseline)'
        }
        Write-Output "$trial PASS (triggers_verified=$triggersVerified trigger_count=$trialTriggerCount flags: $flagSummary)"
    }
} finally {
    Pop-Location
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name,$saved[$name],'Process') }
    $matrix = [pscustomobject]@{
        evidence_dir = $EvidenceDir
        trials       = @($trialSummaries)
        runs         = @($runs)
    }
    ConvertTo-Json -InputObject $matrix -Depth 6 | Set-Content -LiteralPath (Join-Path $EvidenceDir 'matrix.json') -Encoding utf8
}
