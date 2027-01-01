"""Compare paired C1 release test binaries, retaining failures and missing routes."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import random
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
    return parse(proc.stdout, proc.returncode)


def parse(output, exit_code):
    rows = {}
    for data in re.findall(r"C1_RECEIPTS (\{[^\n]+\})", output):
        row = json.loads(data)
        case = row["direction"]
        if (case not in BUDGET or case in rows or
                not 0 < row["complete"] <= row["eligible"] <= row["sent"] or
                not row["eligible"] - row["complete"] <= row["over_100ms_or_missing"] <= row["eligible"] or
                row.get("missing_frames", row["eligible"] - row["complete"]) != row["eligible"] - row["complete"] or
                not row["bytes"] > 0 or
                not 0 <= row["frame_p50_us"] <= row["frame_p95_us"] <= row["frame_p99_us"] or
                not all(math.isfinite(row[k]) and row[k] >= 0
                        for k in ("bulk_kbps", "queue_p95_ms", "bulk_ms"))):
            raise ValueError(f"inconsistent measurements {row}")
        if (row["bulk_ms"] == 0 or
                not math.isclose(row["bulk_kbps"], row["bytes"] * 8 / row["bulk_ms"], rel_tol=1e-6)):
            raise ValueError(f"file size and elapsed time disagree for {case}")
        rows[case] = row
    if not rows or (not exit_code and
                    (rows.keys() != BUDGET.keys() or "test result: ok. 2 passed;" not in output)):
        raise ValueError(f"missing C1 probes (exit {exit_code})")
    return {"ok": exit_code == 0, "cases": rows}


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
                        missing_frames=sum(r["eligible"] - r["complete"] for r in rows),
                        over_100ms_or_missing=sum(r["over_100ms_or_missing"] for r in rows))
            for key in ("queue_p95_ms", "frame_p95_us", "frame_p99_us", "bulk_kbps"):
                item[key] = round(statistics.median(r[key] for r in rows), 3)
            report[case] = item
    return data


def paired_changes(pairs):
    """Bootstrap complete pairs, keeping measured threshold failures in the sample."""
    rng = random.Random(1231)
    result = {}
    for case in BUDGET:
        samples = [(p["base"]["cases"][case], p["new"]["cases"][case]) for p in pairs
                   if all(case in p[k]["cases"] for k in ("base", "new"))]
        item = result[case] = {"matched_pairs": len(samples)}
        if not samples:
            continue
        if len({r["bytes"] for pair in samples for r in pair}) != 1:
            raise ValueError(f"different payload sizes in {case}")
        for key in ("queue_p95_ms", "frame_p95_us", "frame_p99_us", "bulk_kbps"):
            # Zero baseline makes a relative change undefined. The absolute
            # measurements and gate failures are still present in the report.
            if any(a[key] <= 0 for a, _ in samples):
                continue
            deltas = [100 * (b[key] / a[key] - 1) for a, b in samples]
            change = {"median_change_pct": round(statistics.median(deltas), 2)}
            if len(deltas) >= 2:
                boot = sorted(statistics.median(rng.choices(deltas, k=len(deltas))) for _ in range(4000))
                change["ci95_pct"] = [round(boot[i], 2) for i in (99, 3899)]
            item[key] = change
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "new", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--pairs", type=int, default=10)
    parser.add_argument("--smooth-wan", action="store_true", help="enable QLINK_SMOOTH_WAN only for new")
    parser.add_argument("--require-on-time", action="store_true",
                        help="also fail if any eligible candidate frame is missing or over 100 ms")
    args = parser.parse_args()
    if not 2 <= args.pairs <= 100 or args.output.exists():
        parser.error("select 2..100 pairs and a fresh output file")
    paths = {n: getattr(args, n).resolve(strict=True) for n in ("base", "new")}
    if not args.smooth_wan and paths["base"].samefile(paths["new"]):
        parser.error("use two release test executables, or add --smooth-wan")
    report = dict(binary_sha256={k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in paths.items()},
                  smooth_wan=args.smooth_wan, require_on_time=args.require_on_time,
                  attempted_pairs=args.pairs, pairs=[])
    for i in range(args.pairs):
        order = ("new", "base") if i % 2 else ("base", "new")
        row = {key: run(paths[key], args.smooth_wan and key == "new") for key in order}
        report["pairs"].append(row)
        report["summary"] = summary(report["pairs"])
        if i + 1 == args.pairs:
            report["paired"] = paired_changes(report["pairs"])
        args.output.write_text(json.dumps(report, indent=2, allow_nan=False), encoding="utf-8")
        print(f"{i+1}/{args.pairs}", {k: v["ok"] for k, v in row.items()}, flush=True)
    print(json.dumps(report["summary"], indent=2))
    if any(not pair["new"]["ok"] for pair in report["pairs"]):
        raise SystemExit("candidate missed a C1 gate; see the report")
    if args.require_on_time and any(
            report["summary"]["new"][case]["over_100ms_or_missing"] for case in BUDGET):
        raise SystemExit("candidate exceeded the frame deadline; see the report")


if __name__ == "__main__":
    main()
