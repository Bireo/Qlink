# Qlink S0 Baseline Runner & Report Generator
# Executes observational decision-log unit tests, multi-controller oscillation reproduction,
# logging ON/OFF distribution equivalence check, and aggregates baseline_v0.json + Markdown report.

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptDir
Set-Location $repoRoot

if (Test-Path ".\scripts\dev-env.ps1") {
    . .\scripts\dev-env.ps1
}

$outDir = Join-Path $repoRoot "results\s0_baseline"
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
$env:QLINK_S0_OUT_DIR = $outDir

Write-Host "=== [S0-1] Running qlink-media metrics unit tests ===" -ForegroundColor Cyan
cargo test -p qlink-media --lib metrics -- --nocapture
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "`n=== [S0-2] Running S0 oscillation reproduction & distribution equivalence ===" -ForegroundColor Cyan
cargo test -p qlink-media --test s0_baseline_oscillation -- --nocapture --test-threads=1
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "`n=== [S0-3] Running existing latency/pacer & governor baseline regression ===" -ForegroundColor Cyan
cargo test -p qlink-media --lib governor -- --nocapture
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$weakJson = Get-Content -Raw -Path (Join-Path $outDir "weak_net_baseline.json") | ConvertFrom-Json
$lanJson  = Get-Content -Raw -Path (Join-Path $outDir "lan_baseline.json") | ConvertFrom-Json
$eqJson   = Get-Content -Raw -Path (Join-Path $outDir "overhead_equivalence.json") | ConvertFrom-Json

$baselineV0 = @{
    generated_at = (Get-Date).ToString("o")
    stage = "S0"
    weak_net = $weakJson
    lan_normal = $lanJson
    logging_equivalence = $eqJson
}
Set-Content -Path (Join-Path $outDir "baseline_v0.json") -Value ($baselineV0 | ConvertTo-Json -Depth 8) -Encoding UTF8

$md = @()
$md += "# Qlink S0 Baseline v0 Report"
$md += ""
$md += "- Generated: $((Get-Date).ToString('yyyy-MM-dd HH:mm:ss'))"
$md += "- Stage: **S0 (Observational Instrumentation & Baseline Only — Zero Behavior Change)**"
$md += ""
$md += "## 1. Weak Network Oscillation Baseline (10 Mbps / 128 KiB Queue / 120ms RTT / 5% Loss / 25ms Jitter)"
$md += ""
$md += "| Metric | Value |"
$md += "|---|---:|"
$md += "| Duration | $($weakJson.duration_secs) s |"
$md += "| Total Frames / Dropped | $($weakJson.total_frames) / $($weakJson.dropped_frames) ($($weakJson.drop_ratio_percent)%) |"
$md += "| IDR Requests / Emitted | $($weakJson.idr_requests) / $($weakJson.idr_emitted) ($($weakJson.idr_per_min) / min) |"
$md += "| Bitrate (kbps) mean / p50 / p95 | $($weakJson.bitrate_kbps.mean) / $($weakJson.bitrate_kbps.p50) / $($weakJson.bitrate_kbps.p95) |"
$md += "| Latency (ms) p50 / p95 / p99 | $($weakJson.latency_ms.p50) / $($weakJson.latency_ms.p95) / $($weakJson.latency_ms.p99) |"
$md += "| Total Decision Events | $($weakJson.total_decision_events) |"
$md += "| Multi-Writer Conflicts (<= 1s) | **$($weakJson.multi_writer_conflicts)** |"
$md += ""
$md += "## 2. LAN Normal Baseline (1 Gbps / 1ms RTT / 0% Loss)"
$md += ""
$md += "| Metric | Value |"
$md += "|---|---:|"
$md += "| Total Frames / Dropped | $($lanJson.total_frames) / $($lanJson.dropped_frames) ($($lanJson.drop_ratio_percent)%) |"
$md += "| IDR Emitted | $($lanJson.idr_emitted) ($($lanJson.idr_per_min) / min) |"
$md += "| Bitrate (kbps) mean / p50 / p95 | $($lanJson.bitrate_kbps.mean) / $($lanJson.bitrate_kbps.p50) / $($lanJson.bitrate_kbps.p95) |"
$md += "| Latency (ms) p50 / p95 / p99 | $($lanJson.latency_ms.p50) / $($lanJson.latency_ms.p95) / $($lanJson.latency_ms.p99) |"
$md += ""
$md += "## 3. S0 Decision Logging Equivalence & Overhead (OFF vs ON)"
$md += ""
$md += "- Bitrate Mean Delta: **$($eqJson.bitrate_mean_delta_kbps) kbps**"
$md += "- Latency P95 Delta: **$($eqJson.latency_p95_delta_ms) ms**"
$md += "- Per-Frame Logging Overhead: **$($eqJson.per_frame_overhead_ms) ms** (Gate: `< 0.5 ms`)"
$md += "- Distribution Equivalent: **$($eqJson.equivalent)**"

$reportPath = Join-Path $outDir "S0_BASELINE_REPORT.md"
Set-Content -Path $reportPath -Value ($md -join "`r`n") -Encoding UTF8

Write-Host "`nS0 Baseline complete -> $reportPath" -ForegroundColor Green
