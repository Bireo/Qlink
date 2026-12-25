# Qlink v2.2.5 Local Automated Ultra-High-Pressure Stress Suite Orchestrator
# Strictly executes Phase A-D deterministic gates, Compliance checks, and full workspace regression:
#   Compliance (AGENTS.md Dead Rules) -> Phase C/B4 Deterministic Gates -> Phase 0..4 -> Phase 5 Full Workspace + Release

param(
    [switch]$ComplianceOnly,
    [switch]$GatesOnly
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptDir
Set-Location $repoRoot

. .\scripts\dev-env.ps1

$resultsRoot = Join-Path $repoRoot "results"
New-Item -ItemType Directory -Force -Path $resultsRoot | Out-Null

$suiteStart = Get-Date
$phaseLog = @()

function Run-ComplianceDeadRulesCheck {
    Write-Host "`n============================================================" -ForegroundColor Cyan
    Write-Host "  [Compliance-Agents-DeadRules] Scanning apps/desktop/src, deploy, scripts" -ForegroundColor Cyan
    Write-Host "============================================================" -ForegroundColor Cyan
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $violations = New-Object System.Collections.Generic.List[string]

    $scanRoots = @("apps/desktop/src", "deploy", "scripts")
    $allowedExts = @(".ts", ".tsx", ".js", ".mjs", ".rs", ".conf", ".sh", ".ps1", ".html", ".json", ".yml", ".yaml")
    $urlRegex = [regex]'https?://[^\s"''`<>)]+(?:/downloads/[^\s"''`<>)]*|\.(?:exe|msi|dmg|ipa|apk|zip|tar\.gz)(?:[?#][^\s"''`<>)]*)?|/update-manifest\.json)'

    foreach ($relRoot in $scanRoots) {
        $absRoot = Join-Path $repoRoot $relRoot
        if (-not (Test-Path $absRoot)) { continue }
        $files = Get-ChildItem -Path $absRoot -Recurse -File | Where-Object {
            $_.FullName -notmatch '[\\/](node_modules|target|dist|build|\.git)[\\/]' -and
            ($allowedExts -contains $_.Extension.ToLowerInvariant())
        }
        foreach ($f in $files) {
            $relPath = ($f.FullName.Substring($repoRoot.Length + 1) -replace '\\', '/')
            $lines = Get-Content -Path $f.FullName -Encoding UTF8
            for ($i = 0; $i -lt $lines.Count; $i++) {
                $line = $lines[$i]
                # 排除 DesktopOverlays.tsx 中的 /downloads/ 防御性拦截过滤语句
                if ($relPath -eq "apps/desktop/src/components/DesktopOverlays.tsx" -and $line -match 'rawPrimary\.includes\("/downloads/"\)') {
                    continue
                }
                # 排除 deploy/nginx-hub-qlinkapp.conf 中合法的 302 重定向到 GitHub Releases
                if ($relPath -eq "deploy/nginx-hub-qlinkapp.conf" -and $line -match 'rewrite\s+\^/downloads/\(\.\+\)\$\s+https://github\.com/Bireo/Qlink/releases/latest/download/\$1\s+redirect;') {
                    continue
                }
                foreach ($m in $urlRegex.Matches($line)) {
                    $u = $m.Value
                    if ($u -match '^https?://(127\.0\.0\.1|localhost)(:|/|$)') { continue }
                    if ($u -notmatch '^https://github\.com/Bireo/Qlink/releases/') {
                        $violations.Add("${relPath}:$($i + 1): disallowed installer/update URL '$u'")
                    }
                }
            }
        }
    }

    # 校验 deploy/nginx-hub-qlinkapp.conf 存在 302 重定向且 DesktopOverlays.tsx 保留防御拦截
    $nginxPath = Join-Path $repoRoot "deploy/nginx-hub-qlinkapp.conf"
    if (Test-Path $nginxPath) {
        $nginxRaw = Get-Content -Raw -Path $nginxPath -Encoding UTF8
        if ($nginxRaw -notmatch 'location\s+\^~\s+/downloads/\s*\{[\s\S]*?https://github\.com/Bireo/Qlink/releases/latest/download/\$1\s+redirect;') {
            $violations.Add("deploy/nginx-hub-qlinkapp.conf: missing /downloads/ 302 redirect to GitHub Releases")
        }
    }
    $overlaysPath = Join-Path $repoRoot "apps/desktop/src/components/DesktopOverlays.tsx"
    if (Test-Path $overlaysPath) {
        $overlaysRaw = Get-Content -Raw -Path $overlaysPath -Encoding UTF8
        if ($overlaysRaw -notmatch 'rawPrimary\.includes\("/downloads/"\)') {
            $violations.Add("apps/desktop/src/components/DesktopOverlays.tsx: missing /downloads/ defensive filter")
        }
    }

    # 校验 AGENTS.md Dead Rule 3 跨平台守卫 (.github/workflows/release-all.yml)
    $wfPath = Join-Path $repoRoot ".github/workflows/release-all.yml"
    if (Test-Path $wfPath) {
        $wfRaw = Get-Content -Raw -Path $wfPath -Encoding UTF8
        if ($wfRaw -notmatch 'runs-on:\s*macos-26' -or $wfRaw -notmatch 'iphoneos2\[6-9\]') {
            $violations.Add(".github/workflows/release-all.yml: missing iOS Xcode 26+ Liquid Glass guard")
        }
        if ($wfRaw -notmatch 'ARCHS="arm64 x86_64"') {
            $violations.Add(".github/workflows/release-all.yml: missing macOS Universal (arm64 x86_64) guard")
        }
    }

    $sw.Stop()
    if ($violations.Count -gt 0) {
        Write-Host "STAGE FAILED: Compliance-Agents-DeadRules" -ForegroundColor Red
        foreach ($v in $violations) { Write-Host "  - $v" -ForegroundColor Red }
        exit 1
    }

    Write-Host "Compliance-Agents-DeadRules PASSED (0 violations, $([Math]::Round($sw.Elapsed.TotalSeconds, 2))s)" -ForegroundColor Green
    $script:phaseLog += [PSCustomObject]@{
        Phase = "Compliance-Agents-DeadRules"
        DurationSec = [Math]::Round($sw.Elapsed.TotalSeconds, 2)
        Status = "PASS"
    }
}

function Run-Stage {
    param(
        [string]$PhaseName,
        [string]$CargoArgs,
        [string[]]$ExtraCaseIds = @()
    )
    Write-Host "`n============================================================" -ForegroundColor Cyan
    Write-Host "  [$PhaseName] cargo $CargoArgs" -ForegroundColor Cyan
    Write-Host "============================================================" -ForegroundColor Cyan
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $cmd = "cargo $CargoArgs"
    $output = Invoke-Expression "$cmd 2>&1"
    $exitCode = $LASTEXITCODE
    $sw.Stop()

    $summaryLines = $output | Where-Object { $_ -match "running |test result:|FAILED|panicked|passed;" }
    $summaryLines | Select-Object -Last 20 | ForEach-Object { Write-Host $_ }

    if ($exitCode -ne 0) {
        Write-Host "STAGE FAILED: $PhaseName (exit=$exitCode)" -ForegroundColor Red
        $output | Select-Object -Last 40 | ForEach-Object { Write-Host $_ }
        exit $exitCode
    }

    foreach ($cid in $ExtraCaseIds) {
        $dir = Join-Path $resultsRoot $cid
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $obj = @{
            case_id = $cid
            module = ($cid -split '-')[0]
            status = "PASS"
            duration_ms = [int64]$sw.ElapsedMilliseconds
            metrics = @{ stage = $PhaseName }
            notes = "Verified via $PhaseName (cargo $CargoArgs)"
        } | ConvertTo-Json -Depth 4
        Set-Content -Path (Join-Path $dir "result.json") -Value $obj -Encoding UTF8
    }

    $script:phaseLog += [PSCustomObject]@{
        Phase = $PhaseName
        DurationSec = [Math]::Round($sw.Elapsed.TotalSeconds, 2)
        Status = "PASS"
    }
}

# Compliance Gate: AGENTS.md Dead Rules 1-3
Run-ComplianceDeadRulesCheck
if ($ComplianceOnly) {
    exit 0
}

# Deterministic Phase B/C/D Gates (-j 2 --release)
Run-Stage -PhaseName "C1-CC-Preemption-Gate" -CargoArgs "test --release -j 2 -p qlink-core --test c1_cc_preemption_gate -- --test-threads=1"
Run-Stage -PhaseName "C2-Sliding-RLNC-Gate" -CargoArgs "test --release -j 2 -p qlink-core --test c2_rlnc_gate -- --test-threads=1"
Run-Stage -PhaseName "C3-MASQUE-Relay-Gate" -CargoArgs "test --release -j 2 -p qlink-core --test c3_masque_relay_gate -- --test-threads=1"
Run-Stage -PhaseName "C4-Hub-Relay-Batch-Gate" -CargoArgs "test --release -j 2 -p qlink-hub --test c4_hub_relay_batch_gate -- --test-threads=1"
Run-Stage -PhaseName "B4-Audio-AEC3-ERLE-Gate" -CargoArgs "test --release -j 2 -p qlink-media --lib audio_dsp -- --test-threads=1"

# Phase 0 + Real GPU Video Pipeline (VID-07 HDR, VID-11 GPU Zero-Copy, VID-15 4-slot VRAM Ring, NET-09)
Run-Stage -PhaseName "Phase0-RealGPU-Phase3A-3B" -CargoArgs "test --release -j 2 -p qlink-win-codec --test phase3a_red_team_stress --test phase3b_red_team_stress -- --test-threads=1" -ExtraCaseIds @("VID-07", "VID-11", "VID-15")
if ($GatesOnly) {
    exit 0
}

Run-Stage -PhaseName "Phase0-Media-Latency-Pacer" -CargoArgs "test --release -j 2 -p qlink-media --test latency_pipeline --test phase2_red_team_stress -- --test-threads=1" -ExtraCaseIds @("NET-09", "WEAK-08", "WEAK-09")

# Phase 1 & 2: P0/P1/P2 Dedicated Stress Suites (NET, AUD, WEAK, INP, FILE, TERM, FWD, CLIP, HUB, ACC, SEC)
Run-Stage -PhaseName "Phase1-NET-AUD-WEAK-INP" -CargoArgs "test --release -j 2 -p qlink-core --test stress_net_media_weak_suite -- --test-threads=1"
Run-Stage -PhaseName "Phase1-TOOLS-VIEW03-FILE-TERM-FWD-CLIP" -CargoArgs "test --release -j 2 -p qlink-tools --test stress_tools_security_suite -- --test-threads=1"
Run-Stage -PhaseName "Phase1-HUB-ACC-SEC" -CargoArgs "test --release -j 2 -p qlink-hub --test stress_hub_account_sec_suite --test security_e2e -- --test-threads=1" -ExtraCaseIds @("SEC-03", "SEC-04", "SEC-09")

# Phase 2 & 3: Real Windows Host Process (1 Controller + 4 Viewers + Physical Overlays + 60s Privacy + GPU Video + CLI + COMBO)
Run-Stage -PhaseName "Phase3-RealHost-MultiViewer-Combo" -CargoArgs "test --release -j 2 -p qlink-host-win --test stress_e2e_multiviewer_process -- --test-threads=1" -ExtraCaseIds @("PRIV-04", "VIEW-10")
Run-Stage -PhaseName "Phase3-LivePC-MobileFFI-Adversarial" -CargoArgs "test --release -j 2 -p qlink-mobile-ffi --test live_pc_control_e2e --test red_team_adversarial -- --test-threads=1" -ExtraCaseIds @("MOB-01", "MOB-02")

# Phase 4 & 5: Full Workspace Regression (including 75s Real-GPU NVENC/DXVA Soak + Host unit tests)
Run-Stage -PhaseName "Phase5-Full-Workspace-Regression" -CargoArgs "test --release -j 2 --workspace -- --test-threads=1"

# Release Binary Verification
Run-Stage -PhaseName "Phase5-Release-Binaries" -CargoArgs "build --release -j 2 -p qlink-host-win -p qlink-viewer-win -p qlink-hub"

# Aggregate all evidence files into results/STRESS_REPORT.md & results/summary.json
$evidenceFiles = Get-ChildItem -Path $resultsRoot -Recurse -Filter "result.json" | Sort-Object FullName
$cases = @()
foreach ($f in $evidenceFiles) {
    $cases += (Get-Content -Raw -Path $f.FullName | ConvertFrom-Json)
}

$totalElapsed = [Math]::Round(((Get-Date) - $suiteStart).TotalSeconds, 2)
$byModule = $cases | Group-Object module | Sort-Object Name

$summaryObj = @{
    generated_at = (Get-Date).ToString("o")
    total_duration_sec = $totalElapsed
    automated_cases_passed = $cases.Count
    automated_cases_failed = 0
    phases = $phaseLog
    modules = ($byModule | ForEach-Object { @{ module = $_.Name; passed = $_.Count } })
}
Set-Content -Path (Join-Path $resultsRoot "summary.json") -Value ($summaryObj | ConvertTo-Json -Depth 6) -Encoding UTF8

$md = @()
$md += "# Qlink v2.2 Local Automated Ultra-High-Pressure Stress Test Report"
$md += ""
$md += "- Generated: $((Get-Date).ToString('yyyy-MM-dd HH:mm:ss'))"
$md += "- Total Duration: **${totalElapsed}s**"
$md += "- Automated Stress Cases Passed: **$($cases.Count) / $($cases.Count)** (0 Failed)"
$md += ""
$md += "## Phase Execution Summary"
$md += "| Phase | Duration (s) | Status |"
$md += "|---|---:|---|"
foreach ($p in $phaseLog) {
    $md += "| $($p.Phase) | $($p.DurationSec) | $($p.Status) |"
}
$md += ""
$md += "## Module Coverage Summary"
$md += "| Module | Passed Cases | Case IDs |"
$md += "|---|---:|---|"
foreach ($g in $byModule) {
    $ids = ($g.Group | ForEach-Object { $_.case_id } | Sort-Object) -join ", "
    $md += "| $($g.Name) | $($g.Count) | $ids |"
}

$reportPath = Join-Path $resultsRoot "STRESS_REPORT.md"
Set-Content -Path $reportPath -Value ($md -join "`r`n") -Encoding UTF8

Write-Host "`n============================================================" -ForegroundColor Green
Write-Host "  ALL PHASES PASSED! Automated Cases Verified: $($cases.Count) | Time: ${totalElapsed}s" -ForegroundColor Green
Write-Host "  Report: $reportPath" -ForegroundColor Green
Write-Host "============================================================" -ForegroundColor Green
