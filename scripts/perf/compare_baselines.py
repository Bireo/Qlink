#!/usr/bin/env python3
"""
Qlink Stage 1 Cross-Stage A/B Baseline Comparator (compare_baselines.py)
Compares two `matrix_summary.json` files (Before vs After) and produces a structured
JSON + Markdown A/B regression report across all 4x3x4 cells (P50 / P95 / P99).
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any, Dict, List, Tuple


METRICS_SPEC: List[Tuple[str, str, bool]] = [
    # (dot_path, label, lower_is_better)
    ("latency_ms.e2e_total.p50", "E2E P50 (ms)", True),
    ("latency_ms.e2e_total.p95", "E2E P95 (ms)", True),
    ("latency_ms.e2e_total.p99", "E2E P99 (ms)", True),
    ("frame_intervals.interval_ms.p95", "Interval P95 (ms)", True),
    ("frame_intervals.interval_ms.p99", "Interval P99 (ms)", True),
    ("frame_intervals.long_frame_gt50ms_pct", "Long >50ms (%)", True),
    ("frame_intervals.stall_time_pct", "Stall Time (%)", True),
    ("quality.vmaf.p50", "VMAF P50", False),
    ("quality.ssim_all.p50", "SSIM P50", False),
]


def get_nested(obj: Dict[str, Any], path: str) -> Any:
    cur: Any = obj
    for part in path.split("."):
        if not isinstance(cur, dict) or part not in cur:
            return None
        cur = cur[part]
    return cur


def compare_matrices(base: Dict[str, Any], cand: Dict[str, Any]) -> Dict[str, Any]:
    base_cells = base.get("cells", {})
    cand_cells = cand.get("cells", {})
    all_keys = sorted(set(base_cells.keys()) | set(cand_cells.keys()))

    diffs: Dict[str, Any] = {}
    regressions = 0
    improvements = 0

    for key in all_keys:
        bc = base_cells.get(key)
        cc = cand_cells.get(key)
        if (
            not bc
            or not cc
            or bc.get("status") not in ("measured", "partial_quality_measured")
            or cc.get("status") not in ("measured", "partial_quality_measured")
        ):
            diffs[key] = {
                "status": "skipped",
                "base_status": bc.get("status") if bc else "missing",
                "cand_status": cc.get("status") if cc else "missing",
            }
            continue

        cell_diff: Dict[str, Any] = {"status": "compared", "metrics": {}}
        for path, label, lower_better in METRICS_SPEC:
            bv = get_nested(bc, path)
            cv = get_nested(cc, path)
            if bv is None or cv is None:
                continue
            bv_f, cv_f = float(bv), float(cv)
            delta = round(cv_f - bv_f, 4)
            pct = round((delta * 100.0 / bv_f), 2) if abs(bv_f) > 1e-9 else 0.0
            if abs(delta) < 1e-6:
                verdict = "same"
            elif (delta < 0 and lower_better) or (delta > 0 and not lower_better):
                verdict = "improved"
                improvements += 1
            else:
                verdict = "regressed"
                regressions += 1
            cell_diff["metrics"][path] = {
                "label": label,
                "before": bv_f,
                "after": cv_f,
                "delta": delta,
                "delta_pct": pct,
                "verdict": verdict,
            }
        diffs[key] = cell_diff

    return {
        "before_label": base.get("baseline_id", "before"),
        "after_label": cand.get("baseline_id", "after"),
        "summary": {
            "cells_total": len(all_keys),
            "cells_compared": sum(1 for v in diffs.values() if v.get("status") == "compared"),
            "metric_improvements": improvements,
            "metric_regressions": regressions,
        },
        "cells": diffs,
    }


def render_markdown(report: Dict[str, Any]) -> str:
    lines = [
        f"# Qlink A/B Performance Comparison: `{report['before_label']}` -> `{report['after_label']}`",
        "",
        f"- Cells compared: **{report['summary']['cells_compared']} / {report['summary']['cells_total']}**",
        f"- Metric improvements: **{report['summary']['metric_improvements']}** | Regressions: **{report['summary']['metric_regressions']}**",
        "",
        "| Cell | Metric | Before | After | Delta | Verdict |",
        "| :--- | :--- | ---: | ---: | ---: | :---: |",
    ]
    for key, cell in report["cells"].items():
        if cell.get("status") != "compared":
            continue
        for _, m in cell["metrics"].items():
            lines.append(
                f"| `{key}` | {m['label']} | {m['before']} | {m['after']} | {m['delta']:+} ({m['delta_pct']:+}%) | {m['verdict']} |"
            )
    return "\n".join(lines) + "\n"


def run_self_test() -> int:
    before = {
        "baseline_id": "stage1",
        "cells": {
            "H1_NVENC__N1_LAN__C1_TEXT": {
                "status": "measured",
                "latency_ms": {"e2e_total": {"p50": 18.0, "p95": 24.0, "p99": 30.0}},
                "frame_intervals": {"interval_ms": {"p95": 17.5, "p99": 22.0}, "long_frame_gt50ms_pct": 1.2, "stall_time_pct": 0.8},
                "quality": {"vmaf": {"p50": 92.0}, "ssim_all": {"p50": 0.98}},
            }
        },
    }
    after = {
        "baseline_id": "stage2",
        "cells": {
            "H1_NVENC__N1_LAN__C1_TEXT": {
                "status": "measured",
                "latency_ms": {"e2e_total": {"p50": 14.0, "p95": 19.0, "p99": 23.0}},
                "frame_intervals": {"interval_ms": {"p95": 16.9, "p99": 18.0}, "long_frame_gt50ms_pct": 0.1, "stall_time_pct": 0.05},
                "quality": {"vmaf": {"p50": 95.5}, "ssim_all": {"p50": 0.99}},
            }
        },
    }
    rep = compare_matrices(before, after)
    assert rep["summary"]["metric_improvements"] == 9, rep["summary"]
    assert rep["summary"]["metric_regressions"] == 0, rep["summary"]
    md = render_markdown(rep)
    assert "E2E P99 (ms)" in md and "improved" in md
    print("compare_baselines.py self-test: PASS")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Compare two Qlink Stage 1 baseline matrix summaries")
    ap.add_argument("before", nargs="?", type=Path)
    ap.add_argument("after", nargs="?", type=Path)
    ap.add_argument("--out-md", type=Path, default=None)
    ap.add_argument("--out-json", type=Path, default=None)
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()

    if args.self_test:
        return run_self_test()
    if not args.before or not args.after:
        ap.error("Provide <before.json> <after.json> or --self-test")

    base = json.loads(args.before.read_text(encoding="utf-8-sig"))
    cand = json.loads(args.after.read_text(encoding="utf-8-sig"))
    rep = compare_matrices(base, cand)
    md = render_markdown(rep)

    if args.out_json:
        args.out_json.parent.mkdir(parents=True, exist_ok=True)
        args.out_json.write_text(json.dumps(rep, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    if args.out_md:
        args.out_md.parent.mkdir(parents=True, exist_ok=True)
        args.out_md.write_text(md, encoding="utf-8")
    else:
        print(md)
    return 0


if __name__ == "__main__":
    sys.exit(main())
