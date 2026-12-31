"""Compare paired C1 release test binaries, retaining failures and missing routes."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import statistics
import subprocess

BUDGET = {"upload_wan": 10, "upload_lan": 4, "download_wan": 10}
ROOT = Path(__file__).resolve().parents[1] / "crates/qlink-core"


def run(path, smooth):
    env = {**os.environ, "QLINK_SMOOTH_WAN": "1" if smooth else "0"}
    proc = subprocess.run([str(path), "bulk", "--test-threads=1", "--nocapture"],
                          cwd=ROOT, text=True, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, timeout=90, env=env)
    rows = {}
    for data in re.findall(r"C1_RECEIPTS (\{[^\n]+\})", proc.stdout):
        row = json.loads(data)
        case = row["direction"]
        if (case not in BUDGET or case in rows or
                not 0 < row["complete"] <= row["eligible"] <= row["sent"] or
                not 0 <= row["over_100ms_or_missing"] <= row["eligible"] or
                not 0 <= row["frame_p50_us"] <= row["frame_p95_us"] <= row["frame_p99_us"] or
                not all(math.isfinite(row[k]) and row[k] >= 0
                        for k in ("bulk_kbps", "queue_p95_ms", "bulk_ms"))):
            raise ValueError(f"inconsistent measurements {row}")
        rows[case] = row
    if not rows or (not proc.returncode and
                    (rows.keys() != BUDGET.keys() or "test result: ok. 2 passed;" not in proc.stdout)):
        raise ValueError(f"missing C1 probes (exit {proc.returncode})")
    return {"ok": proc.returncode == 0, "cases": rows}


def summary(pairs):
    data = {}
    for role in ("base", "new"):
        report = data[role] = {"passed_both_tests": sum(p[role]["ok"] for p in pairs)}
        for case, budget in BUDGET.items():
            rows = [p[role]["cases"][case] for p in pairs if case in p[role]["cases"]]
            if not rows:
                report[case] = {"missing": len(pairs)}
                continue
            item = dict(missing=len(pairs) - len(rows),
                        exceeded=sum(r["queue_p95_ms"] >= budget for r in rows),
                        eligible=sum(r["eligible"] for r in rows),
                        over_100ms_or_missing=sum(r["over_100ms_or_missing"] for r in rows))
            for key in ("queue_p95_ms", "frame_p95_us", "frame_p99_us", "bulk_kbps"):
                item[key] = round(statistics.median(r[key] for r in rows), 3)
            report[case] = item
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "new", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--pairs", type=int, default=10)
    parser.add_argument("--smooth-wan", action="store_true", help="enable QLINK_SMOOTH_WAN only for new")
    args = parser.parse_args()
    if not 2 <= args.pairs <= 100 or args.output.exists():
        parser.error("select 2..100 pairs and a fresh output file")
    paths = {n: getattr(args, n).resolve(strict=True) for n in ("base", "new")}
    if not args.smooth_wan and paths["base"].samefile(paths["new"]):
        parser.error("use two release test executables, or add --smooth-wan")
    report = dict(binary_sha256={k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in paths.items()},
                  smooth_wan=args.smooth_wan, attempted_pairs=args.pairs, pairs=[])
    for i in range(args.pairs):
        order = ("new", "base") if i % 2 else ("base", "new")
        row = {key: run(paths[key], args.smooth_wan and key == "new") for key in order}
        report["pairs"].append(row)
        report["summary"] = summary(report["pairs"])
        args.output.write_text(json.dumps(report, indent=2, allow_nan=False), encoding="utf-8")
        print(f"{i+1}/{args.pairs}", {k: v["ok"] for k, v in row.items()}, flush=True)
    print(json.dumps(report["summary"], indent=2))
    if any(not pair["new"]["ok"] for pair in report["pairs"]):
        raise SystemExit("candidate missed a C1 gate; see the report")


if __name__ == "__main__":
    main()
