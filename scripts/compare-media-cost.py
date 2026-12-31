"""Compare two release builds of qlink-media's media_cost example on one computer."""
import argparse
import csv
import hashlib
import json
import platform
import random
import statistics
import subprocess
from pathlib import Path


IDENTITY = ("frame_bytes", "frames", "wire_bytes", "wire_check")
METRICS = [f"{op}_p{p}_ns" for op in ("enc", "dec") for p in (50, 95, 99)]
CASES = ("rs_single", "rs_lan", "rs_wan", "rs_recover", "rs_idr",
         "rlnc_delta", "rlnc_wan", "rlnc_idr")


def run(exe, frames):
    completed = subprocess.run([str(exe), str(frames)], stdout=subprocess.PIPE,
                               text=True, check=True, timeout=300)
    rows = list(csv.DictReader(completed.stdout.splitlines()))
    if [r["case"] for r in rows] != list(CASES):
        raise ValueError("incomplete or unexpected benchmark output")
    for row in rows:
        if not row["wire_check"] or any(int(row[k]) <= 0 for k in (*IDENTITY[:3], *METRICS)):
            raise ValueError(f"empty or nonpositive measurement {row}")
        for op in ("enc", "dec"):
            times = [int(row[f"{op}_p{p}_ns"]) for p in (50, 95, 99)]
            if times != sorted(times):
                raise ValueError("unordered percentiles")
    return {r["case"]: r for r in rows}


def summarize(pairs):
    # Each observation is one paired run. Frames in the same run are correlated.
    rng = random.Random(1231)
    result = {}
    for case in CASES:
        rows = [(pair["base"][case], pair["new"][case]) for pair in pairs]
        if len({tuple(row[k] for k in IDENTITY) for pair in rows for row in pair}) != 1:
            raise ValueError(f"workload or wire mismatch in {case}")
        summary = {k: rows[0][0][k] for k in IDENTITY}
        for metric in METRICS:
            a = [int(old[metric]) for old, _ in rows]
            b = [int(new[metric]) for _, new in rows]
            ratios = [100 * (1 - new / old) for old, new in zip(a, b)]
            boot = sorted(statistics.median(rng.choices(ratios, k=len(ratios))) for _ in range(4000))
            summary[metric] = dict(base=statistics.median(a), new=statistics.median(b),
                                   paired_reduction_pct=round(statistics.median(ratios), 2),
                                   ci95_pct=[round(boot[i], 2) for i in (99, 3899)])
        result[case] = summary
    return result


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("base", type=Path)
    ap.add_argument("new", type=Path)
    ap.add_argument("output", type=Path)
    ap.add_argument("--pairs", type=int, default=20)
    ap.add_argument("--frames", type=int, default=1200)
    args = ap.parse_args()
    if not 2 <= args.pairs <= 200 or not 100 <= args.frames <= 100000:
        ap.error("pairs must be 2..200, frames must be 100..100000")
    if args.output.exists():
        ap.error("use a fresh output path")
    exe = {role: getattr(args, role).resolve(strict=True) for role in ("base", "new")}
    if exe["base"].samefile(exe["new"]):
        ap.error("select two distinct binaries")
    report = dict(cpu=platform.processor(), arch=platform.machine(),
                  binary_sha256={key: hashlib.sha256(p.read_bytes()).hexdigest() for key, p in exe.items()},
                  pairs=[], frames=args.frames, attempted_pairs=args.pairs)
    for i in range(args.pairs):
        order = ["base", "new"] if i % 2 == 0 else ["new", "base"]
        report["pairs"].append({role: run(exe[role], args.frames) for role in order})
        print(f"{i+1}/{args.pairs}", flush=True)
    report["summary"] = summarize(report["pairs"])
    args.output.write_text(json.dumps(report, indent=2), encoding="utf-8")
    for case, summary in report["summary"].items():
        print(case, *[f"{metric} {summary[metric]['base']} -> {summary[metric]['new']}"
                      for metric in ["enc_p95_ns", "dec_p95_ns"]])


if __name__ == "__main__":
    main()
