<#
.SYNOPSIS
  Qlink Stage 1 Reproducible 4x3x4 Baseline Runner & Report Generator
.DESCRIPTION
  Executes isolated observational verification & local available matrix measurements:
    1. Rust lock-free perf_trace unit test & S0 ON/OFF distribution equivalence gate
    2. Python analyzer / quality / comparator self-tests
    3. Synthetic 4-class content generation (C1_TEXT, C2_TABLE, C3_SCROLL, C4_VIDEO, CALIB_BLINK)
    4. Local quality pipeline (VMAF + SSIM All/Y/U/V P50/P95/P99) across locally available encoders
    5. Optional import of dual-host JSONL traces (`-TraceRoot`) into full 4x3x4 `matrix_summary.json`
       and `BASELINE_REPORT.md` (cells lacking physical hardware/WAN are explicitly marked `需实测`).
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File .\scripts\perf\run_stage1_matrix.ps1 -BaselineId stage1_baseline
#>

param(
    [string]$BaselineId = "stage1_baseline",
    [string]$TraceRoot = "",
    [int]$ContentDurationSec = 3,
    [switch]$SkipCargoTests,
    [switch]$SkipQualityEval
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent (Split-Path -Parent $scriptDir)
Set-Location $repoRoot

if (Test-Path ".\scripts\dev-env.ps1") {
    . .\scripts\dev-env.ps1
}

$outDir = Join-Path $repoRoot "results\baselines\$BaselineId"
$contentDir = Join-Path $repoRoot "results\baselines\test_content"
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

$gitCommit = (git rev-parse --short HEAD 2>$null)
if (-not $gitCommit) { $gitCommit = "unknown" }
$gitBranch = (git rev-parse --abbrev-ref HEAD 2>$null)
if (-not $gitBranch) { $gitBranch = "unknown" }
$gitDirty = [bool](git status --porcelain 2>$null)

$gpus = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -notmatch "Virtual Display|IddDriver|Parsec|GameViewer|Oray|AskLink" } |
    ForEach-Object { @{ name = $_.Name; driver_version = $_.DriverVersion } })

$hasNvenc = ($gpus | Where-Object { $_.name -match "NVIDIA" }).Count -gt 0
$hasAmf   = ($gpus | Where-Object { $_.name -match "AMD|Radeon" }).Count -gt 0
$hasQsv   = ($gpus | Where-Object { $_.name -match "Intel" }).Count -gt 0

Write-Host "=== [Stage1-1] Environment & Hardware Probe ===" -ForegroundColor Cyan
Write-Host "Commit: $gitCommit ($gitBranch, dirty=$gitDirty) | NVENC=$hasNvenc AMF=$hasAmf QSV=$hasQsv SW=True"

$traceUnitPass = "skipped"
$s0Equiv = $null
if (-not $SkipCargoTests) {
    Write-Host "`n=== [Stage1-2] Lock-free perf_trace unit test & overhead gate ===" -ForegroundColor Cyan
    cargo test -p qlink-media --lib perf_trace -- --nocapture
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $traceUnitPass = $true

    Write-Host "`n=== [Stage1-3] Running S0 oscillation & ON/OFF equivalence baseline ===" -ForegroundColor Cyan
    powershell -ExecutionPolicy Bypass -File .\scripts\run-s0-baseline.ps1
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $s0Path = Join-Path $repoRoot "results\s0_baseline\baseline_v0.json"
    if (Test-Path $s0Path) {
        $s0Equiv = Get-Content -Raw $s0Path | ConvertFrom-Json
    }
}

Write-Host "`n=== [Stage1-4] Python Measurement Toolchain Self-Tests ===" -ForegroundColor Cyan
python .\scripts\perf\analyze_trace.py --self-test
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
python .\scripts\perf\compare_baselines.py --self-test
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
python .\scripts\perf\eval_quality.py --self-test
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "`n=== [Stage1-5] Generating 4 Privacy-Safe Synthetic Content Sources + Calibration Target ===" -ForegroundColor Cyan
python .\scripts\perf\gen_test_content.py --out-dir $contentDir --duration $ContentDurationSec
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# Build 4 x 3 x 4 matrix structure
$hwList = @(
    @{ id = "H1_NVENC"; label = "NVIDIA NVENC (RTX 3060)"; available = $hasNvenc; ffmpeg_enc = "h264_nvenc"; extra_args = @("-preset","p4","-tune","ull","-rc","cbr","-b:v","12M","-maxrate","12M","-bufsize","2M","-pix_fmt","yuv420p") },
    @{ id = "H2_AMF";   label = "AMD AMF (Radeon)";        available = $hasAmf;   ffmpeg_enc = "h264_amf";   extra_args = @("-usage","ultralowlatency","-rc","cbr","-b:v","12M","-maxrate","12M","-bufsize","2M","-pix_fmt","yuv420p") },
    @{ id = "H3_QSV";   label = "Intel QSV";               available = $hasQsv;   ffmpeg_enc = "h264_qsv";   extra_args = @("-preset","veryfast","-b:v","12M","-maxrate","12M","-bufsize","2M","-pix_fmt","yuv420p") },
    @{ id = "H4_SW";    label = "Software H.264 (CPU)";    available = $true;     ffmpeg_enc = "libx264";    extra_args = @("-preset","veryfast","-tune","zerolatency","-b:v","12M","-maxrate","12M","-bufsize","2M","-pix_fmt","yuv420p") }
)
$netList = @(
    @{ id = "N1_LAN";       label = "LAN (0% loss / 1ms RTT / 1Gbps)";             kbps = "12M" },
    @{ id = "N2_METRO_WAN"; label = "Metro WAN (0.5% loss / 30ms RTT / 10ms jit)"; kbps = "8M"  },
    @{ id = "N3_POOR_NET";  label = "Poor Net (5-10% loss / 80ms jit / 2Mbps)";    kbps = "2M"  }
)
$contentList = @("C1_TEXT", "C2_TABLE", "C3_SCROLL", "C4_VIDEO")

$cells = [ordered]@{}
$tmpEncDir = Join-Path $env:TEMP "qlink-stage1-enc-$BaselineId"
New-Item -ItemType Directory -Force -Path $tmpEncDir | Out-Null

foreach ($hw in $hwList) {
    foreach ($net in $netList) {
        foreach ($cid in $contentList) {
            $cellKey = "$($hw.id)__$($net.id)__$cid"
            $cell = [ordered]@{
                hardware = $hw.id
                network  = $net.id
                content  = $cid
                status   = "needs_field_test"
                note     = "需实测"
                latency_ms = $null
                frame_intervals = $null
                quality = $null
            }

            # 1) Import real trace if provided under TraceRoot\<cellKey>\*.jsonl
            if ($TraceRoot -and (Test-Path (Join-Path $TraceRoot $cellKey))) {
                $tOut = Join-Path $outDir "trace_$cellKey.json"
                python .\scripts\perf\analyze_trace.py (Join-Path $TraceRoot $cellKey) --out $tOut | Out-Null
                if ($LASTEXITCODE -eq 0 -and (Test-Path $tOut)) {
                    $tData = Get-Content -Raw $tOut | ConvertFrom-Json
                    $cell.latency_ms = $tData.latency_ms
                    $cell.frame_intervals = $tData.frame_intervals
                    $cell.status = "measured"
                    $cell.note = "实测 (Trace)"
                }
            }

            # 2) Run real offline codec VMAF+SSIM quality baseline on locally available HW at target bitrate tier
            if (-not $SkipQualityEval -and $hw.available) {
                $refFile = Join-Path $contentDir "${cid}_1920x1080_60fps.mp4"
                $distFile = Join-Path $tmpEncDir "${cellKey}.mp4"
                $qOut = Join-Path $tmpEncDir "${cellKey}_qual.json"
                if (Test-Path $refFile) {
                    $rate = $net.kbps
                    $encArgs = @("-y","-hide_banner","-loglevel","error","-i",$refFile,"-c:v",$hw.ffmpeg_enc)
                    foreach ($a in $hw.extra_args) {
                        if ($a -eq "12M") { $encArgs += $rate } else { $encArgs += $a }
                    }
                    $encArgs += $distFile
                    $prevEap = $ErrorActionPreference
                    $ErrorActionPreference = "Continue"
                    $encErr = (& ffmpeg @encArgs 2>&1 | Out-String).Trim()
                    $encCode = $LASTEXITCODE
                    $ErrorActionPreference = $prevEap
                    if ($encCode -eq 0 -and (Test-Path $distFile)) {
                        python .\scripts\perf\eval_quality.py --ref $refFile --dist $distFile --out $qOut | Out-Null
                        if ($LASTEXITCODE -eq 0 -and (Test-Path $qOut)) {
                            $cell.quality = Get-Content -Raw $qOut | ConvertFrom-Json
                            if ($cell.status -ne "measured") {
                                $cell.status = "partial_quality_measured"
                                $cell.note = "画质实测(本机 $($hw.ffmpeg_enc)); 端到端网络延迟需双机实测"
                            }
                        }
                    } elseif ($cell.status -ne "measured") {
                        $shortErr = ($encErr -split "`r?`n" | Select-Object -First 1)
                        if ($shortErr.Length -gt 80) { $shortErr = $shortErr.Substring(0, 80) }
                        $cell.note = "需实测 ($($hw.ffmpeg_enc) 不可用: $shortErr)"
                    }
                }
            } elseif (-not $hw.available) {
                $cell.note = "需实测 (本机无 $($hw.id) 硬件)"
            }
            $cells[$cellKey] = $cell
        }
    }
}

Remove-Item -Recurse -Force $tmpEncDir -ErrorAction SilentlyContinue

# Write meta.json, calibration.json, direct_connect.json, matrix_summary.json
$metaObj = [ordered]@{
    baseline_id = $BaselineId
    generated_at = (Get-Date).ToString("o")
    git_commit = $gitCommit
    git_branch = $gitBranch
    git_dirty = $gitDirty
    os = [System.Environment]::OSVersion.VersionString
    gpus = $gpus
    hardware_available = @{ H1_NVENC = $hasNvenc; H2_AMF = $hasAmf; H3_QSV = $hasQsv; H4_SW = $true }
    perf_trace_unit_test_pass = $traceUnitPass
    s0_baseline = $s0Equiv
}
Set-Content -Path (Join-Path $outDir "meta.json") -Value ($metaObj | ConvertTo-Json -Depth 10) -Encoding UTF8

$calibObj = [ordered]@{
    status = "needs_field_test"
    method = "240fps_high_speed_camera_or_photodiode"
    camera_fps = 240
    camera_quantization_sigma_ms = 1.20
    recommended_flips = 30
    target_mean_uncertainty_ms = 1.0
    measured_g2g_mean_ms = $null
    software_t_cap_to_display_mean_ms = $null
    hw_display_offset_ms = $null
    note = "需实测：播放 results/baselines/test_content/CALIB_BLINK_1920x1080_60fps.mp4 并按 scripts/perf/README.md 执行 240fps/LED 物理校准后填入。"
}
Set-Content -Path (Join-Path $outDir "calibration.json") -Value ($calibObj | ConvertTo-Json -Depth 6) -Encoding UTF8

$directObj = [ordered]@{
    status = "needs_field_test"
    nat_matrix = @(
        @{ nat_pair = "LAN"; samples = 0; status = "需实测" },
        @{ nat_pair = "Cone <-> Cone"; samples = 0; status = "需实测" },
        @{ nat_pair = "Cone <-> Symmetric (5G)"; samples = 0; status = "需实测" },
        @{ nat_pair = "Symmetric <-> Symmetric"; samples = 0; status = "需实测" },
        @{ nat_pair = "IPv6 Direct"; samples = 0; status = "需实测" },
        @{ nat_pair = "Clash TUN (Fake-IP)"; samples = 0; status = "需实测" }
    )
    note = "在双机真实公网/5G/Clash TUN 环境启用 QLINK_PERF_TRACE=1 连测 10 次后，使用 analyze_trace.py 汇总写入本文件。"
}
Set-Content -Path (Join-Path $outDir "direct_connect.json") -Value ($directObj | ConvertTo-Json -Depth 6) -Encoding UTF8

$matrixObj = [ordered]@{
    schema_version = "stage1.matrix.v1"
    baseline_id = $BaselineId
    generated_at = $metaObj.generated_at
    git_commit = $gitCommit
    cells = $cells
}
Set-Content -Path (Join-Path $outDir "matrix_summary.json") -Value ($matrixObj | ConvertTo-Json -Depth 12) -Encoding UTF8

# Render BASELINE_REPORT.md
$md = @()
$md += "# Qlink Stage 1 性能与画质基线报告（``$BaselineId``）"
$md += ""
$md += "- **生成时间**：$($metaObj.generated_at)"
$md += "- **代码基线**：``$gitBranch`` @ ``$gitCommit``（dirty=``$gitDirty``）"
$md += "- **本机硬件探测**：NVENC=``$hasNvenc`` | AMD AMF=``$hasAmf`` | Intel QSV=``$hasQsv`` | Software=``True``"
$md += "- **无锁埋点门禁**：``perf_trace`` 单测通过=``$traceUnitPass``（热路径 < 5us，默认关闭 < 20ns）"
if ($s0Equiv) {
    $md += "- **S0 弱网/LAN 等价性**：弱网丢帧率 ``$($s0Equiv.weak_net.drop_ratio_percent)%``，多写者冲突 ``$($s0Equiv.weak_net.multi_writer_conflicts)``，ON/OFF 延迟 P95 差 ``$($s0Equiv.logging_equivalence.latency_p95_delta_ms) ms``（等价=``$($s0Equiv.logging_equivalence.equivalent)``）"
}
$md += "- **物理端到端校准（240fps / LED）**：``需实测``（详见 ``calibration.json`` 与 ``scripts/perf/README.md``）"
$md += ""
$md += "## 1. 4×3×4 硬件 × 网络 × 内容矩阵汇总（全部含 P50 / P95 / P99）"
$md += ""
$md += "| 单元 (HW × NET × CONTENT) | 端到端 E2E (ms) P50/P95/P99 | 帧间隔 (ms) P50/P95/P99 | 长帧(>50ms) / 卡顿率 | VMAF P50/P95/P99 (Mean) | SSIM All P50/P95/P99 | SSIM U/V P50 | 状态 |"
$md += "| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :--- |"

foreach ($k in $cells.Keys) {
    $c = $cells[$k]
    $e2eStr = "需实测"
    $ivStr  = "需实测"
    $stStr  = "需实测"
    if ($c.latency_ms -and $c.latency_ms.e2e_total.count -gt 0) {
        $e = $c.latency_ms.e2e_total
        $e2eStr = "$($e.p50) / $($e.p95) / $($e.p99)"
    }
    if ($c.frame_intervals -and $c.frame_intervals.active_intervals_count -gt 0) {
        $iv = $c.frame_intervals.interval_ms
        $ivStr = "$($iv.p50) / $($iv.p95) / $($iv.p99)"
        $stStr = "$($c.frame_intervals.long_frame_gt50ms_pct)% / $($c.frame_intervals.stall_time_pct)%"
    }
    $vmafStr = "需实测"
    $ssimStr = "需实测"
    $uvStr   = "需实测"
    if ($c.quality -and $c.quality.vmaf.count -gt 0) {
        $v = $c.quality.vmaf
        $s = $c.quality.ssim_all
        $vmafStr = "$($v.p50) / $($v.p95) / $($v.p99) ($($v.mean))"
        $ssimStr = "$($s.p50) / $($s.p95) / $($s.p99)"
        $uvStr   = "$($c.quality.ssim_u.p50) / $($c.quality.ssim_v.p50)"
    }
    $md += "| ``$k`` | $e2eStr | $ivStr | $stStr | $vmafStr | $ssimStr | $uvStr | $($c.note) |"
}

$md += ""
$md += "## 2. 直连统计矩阵（按 NAT 组合）"
$md += ""
$md += "| NAT 组合 | 样本数 | 初连直连率 | 升级 P2P 率 | 候选收集 P50/P95/P99 | 信令 P50/P95/P99 | 打洞 P50/P95/P99 | 握手 P50/P95/P99 | 首帧 P50/P95/P99 | 断连/重连/切路 | 状态 |"
$md += "| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :--- |"
foreach ($row in $directObj.nat_matrix) {
    $md += "| ``$($row.nat_pair)`` | $($row.samples) | — | — | — | — | — | — | — | — | $($row.status) |"
}

$md += ""
$md += "## 3. 主观 5 分制评分记录表（需实测人工盲评填入）"
$md += ""
$md += "| 场景单元 | 文本/表格清晰度 (1-5) | 动态/滚动观感 (1-5) | 流畅度/跟手性 (1-5) | 弱网恢复表现 (1-5) | 综合 MOS (1-5) | 备注 |"
$md += "| :--- | :---: | :---: | :---: | :---: | :---: | :--- |"
$md += "| ``H1_NVENC × N1_LAN × C1_TEXT`` | 需实测 | 需实测 | 需实测 | 需实测 | 需实测 | — |"
$md += "| ``H1_NVENC × N3_POOR_NET × C3_SCROLL`` | 需实测 | 需实测 | 需实测 | 需实测 | 需实测 | — |"
$md += "| ``H2_AMF × N2_METRO_WAN × C4_VIDEO`` | 需实测 | 需实测 | 需实测 | 需实测 | 需实测 | — |"
$md += "| ``H3_QSV × N2_METRO_WAN × C1_TEXT`` | 需实测 | 需实测 | 需实测 | 需实测 | 需实测 | — |"
$md += "| ``H4_SW × N1_LAN × C2_TABLE`` | 需实测 | 需实测 | 需实测 | 需实测 | 需实测 | — |"
$md += ""
$md += "## 4. 后续阶段 A/B 回归命令"
$md += ""
$md += '```powershell'
$md += "python .\scripts\perf\compare_baselines.py .\results\baselines\$BaselineId\matrix_summary.json .\results\baselines\<next_stage>\matrix_summary.json --out-md .\results\baselines\ab_diff.md"
$md += '```'

$reportPath = Join-Path $outDir "BASELINE_REPORT.md"
Set-Content -Path $reportPath -Value ($md -join "`r`n") -Encoding UTF8
Write-Host "`nStage 1 baseline artifacts written -> $outDir" -ForegroundColor Green
