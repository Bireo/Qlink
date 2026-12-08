#!/usr/bin/env python3
"""
Qlink Stage 1 Video Quality Evaluator (eval_quality.py)
Computes frame-level and aggregate VMAF + SSIM (All / Y / U / V) with P50 / P95 / P99 / Mean / Min
using local `ffmpeg` (`libvmaf` + `ssim` filters). Never touches real user desktop recordings.
"""

from __future__ import annotations

import argparse
import json
import math
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any, Dict, List


def percentile(sorted_vals: List[float], p: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return round(sorted_vals[0], 4)
    idx = (p / 100.0) * (len(sorted_vals) - 1)
    lo = int(math.floor(idx))
    hi = int(math.ceil(idx))
    if lo == hi:
        return round(sorted_vals[lo], 4)
    frac = idx - lo
    return round(sorted_vals[lo] * (1.0 - frac) + sorted_vals[hi] * frac, 4)


def summarize(vals: List[float]) -> Dict[str, Any]:
    s = sorted(v for v in vals if math.isfinite(v))
    if not s:
        return {"count": 0, "mean": 0.0, "min": 0.0, "p50": 0.0, "p95": 0.0, "p99": 0.0}
    return {
        "count": len(s),
        "mean": round(sum(s) / len(s), 4),
        "min": round(s[0], 4),
        "p50": percentile(s, 50.0),
        "p95": percentile(s, 95.0),
        "p99": percentile(s, 99.0),
    }


def ffmpeg_escape_path(p: Path) -> str:
    # Escape backslashes and colons for ffmpeg filtergraph options on Windows
    return str(p.resolve()).replace("\\", "/").replace(":", "\\:")


def evaluate_pair(ref_path: Path, dist_path: Path, ffmpeg_bin: str = "ffmpeg", n_threads: int = 4) -> Dict[str, Any]:
    ref_abs = str(ref_path.resolve())
    dist_abs = str(dist_path.resolve())
    with tempfile.TemporaryDirectory(prefix="qlink_vmaf_") as tmpdir:
        vmaf_log = Path(tmpdir) / "vmaf.json"
        ssim_log = Path(tmpdir) / "ssim.log"

        # Use simple relative log filenames inside `cwd=tmpdir` so Windows libvmaf avoids
        # drive-letter colon escaping and non-ASCII user profile path issues.
        filter_complex = (
            "[0:v]setpts=PTS-STARTPTS,split=2[d1][d2];"
            "[1:v]setpts=PTS-STARTPTS,split=2[r1][r2];"
            f"[d1][r1]libvmaf=log_fmt=json:log_path=vmaf.json:n_threads={n_threads};"
            "[d2][r2]ssim=stats_file=ssim.log"
        )
        cmd = [
            ffmpeg_bin,
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            dist_abs,
            "-i",
            ref_abs,
            "-lavfi",
            filter_complex,
            "-f",
            "null",
            "-",
        ]
        proc = subprocess.run(cmd, cwd=tmpdir, capture_output=True, text=True)
        if proc.returncode != 0:
            raise RuntimeError(f"ffmpeg failed ({proc.returncode}): {proc.stderr.strip()}")

        vmaf_scores: List[float] = []
        if vmaf_log.exists():
            vdata = json.loads(vmaf_log.read_text(encoding="utf-8"))
            for fr in vdata.get("frames", []):
                sc = fr.get("metrics", {}).get("vmaf")
                if sc is not None:
                    vmaf_scores.append(float(sc))

        ssim_y: List[float] = []
        ssim_u: List[float] = []
        ssim_v: List[float] = []
        ssim_all: List[float] = []
        pat = re.compile(r"Y:([0-9.]+)\s+U:([0-9.]+)\s+V:([0-9.]+)\s+All:([0-9.]+)")
        if ssim_log.exists():
            for line in ssim_log.read_text(encoding="utf-8", errors="ignore").splitlines():
                m = pat.search(line)
                if m:
                    ssim_y.append(float(m.group(1)))
                    ssim_u.append(float(m.group(2)))
                    ssim_v.append(float(m.group(3)))
                    ssim_all.append(float(m.group(4)))

        return {
            "reference": str(ref_path.name),
            "distorted": str(dist_path.name),
            "vmaf": summarize(vmaf_scores),
            "ssim_all": summarize(ssim_all),
            "ssim_y": summarize(ssim_y),
            "ssim_u": summarize(ssim_u),
            "ssim_v": summarize(ssim_v),
        }


def run_self_test(ffmpeg_bin: str) -> int:
    with tempfile.TemporaryDirectory(prefix="qlink_qual_test_") as tmpdir:
        ref = Path(tmpdir) / "ref.mp4"
        dist = Path(tmpdir) / "dist.mp4"
        subprocess.run(
            [
                ffmpeg_bin,
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=30:duration=1",
                "-c:v",
                "libx264",
                "-crf",
                "0",
                "-pix_fmt",
                "yuv420p",
                str(ref),
            ],
            check=True,
        )
        subprocess.run(
            [
                ffmpeg_bin,
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                str(ref),
                "-c:v",
                "libx264",
                "-crf",
                "26",
                "-pix_fmt",
                "yuv420p",
                str(dist),
            ],
            check=True,
        )
        res = evaluate_pair(ref, dist, ffmpeg_bin=ffmpeg_bin)
        assert res["vmaf"]["count"] >= 25, res
        assert 50.0 < res["vmaf"]["p50"] <= 100.0, res
        assert 0.80 < res["ssim_all"]["p50"] <= 1.0, res
        print(
            f"eval_quality.py self-test: PASS (VMAF p50={res['vmaf']['p50']}, "
            f"SSIM p50={res['ssim_all']['p50']}, U={res['ssim_u']['p50']}, V={res['ssim_v']['p50']})"
        )
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Evaluate VMAF + SSIM (Y/U/V/All) for Qlink Stage 1")
    ap.add_argument("--ref", type=Path, help="Reference lossless/master video path")
    ap.add_argument("--dist", type=Path, help="Distorted/recorded viewer test-window video path")
    ap.add_argument("--ffmpeg", type=str, default="ffmpeg")
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--out", type=Path, default=None)
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()

    if args.self_test:
        return run_self_test(args.ffmpeg)
    if not args.ref or not args.dist:
        ap.error("--ref and --dist are required unless --self-test is set")

    result = evaluate_pair(args.ref, args.dist, ffmpeg_bin=args.ffmpeg, n_threads=args.threads)
    text = json.dumps(result, indent=2, ensure_ascii=False)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(text + "\n", encoding="utf-8")
        print(f"Wrote quality metrics -> {args.out}")
    else:
        print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
