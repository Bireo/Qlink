"""Compare the aec_cost example on one CPU using paired runs and exact sample equality."""
import argparse
import csv
import hashlib
import json
from pathlib import Path
import platform
import random
import statistics
import subprocess

SCENARIOS = ("echo", "double_talk", "path_change", "near_only")
QUANTILES = ("p50_ns", "p95_ns", "p99_ns", "max_ns")


def run(exe, frames):
    raw = subprocess.check_output([str(exe), str(frames)], text=True, timeout=180)
    rows = list(csv.DictReader(raw.splitlines()))
    if tuple(row["case"] for row in rows) != SCENARIOS:
        raise ValueError("unexpected workloads")
    for row in rows:
        times = [int(row[k]) for k in QUANTILES]
        if (int(row["frames"]) != frames or min(times) <= 0 or sorted(times) != times
                or not 0 <= int(row["over_2ms"]) <= frames or int(row["mean_ns"]) <= 0):
            raise ValueError("invalid audio measurement")
    return {row["case"]: {k: int(v) for k, v in row.items() if k != "case"} for row in rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("base", "new", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--pairs", type=int, default=20)
    parser.add_argument("--frames", type=int, default=600)
    args = parser.parse_args()
    if not 2 <= args.pairs <= 100 or not 100 <= args.frames <= 10000:
        parser.error("use 2..100 pairs of 100..10000 frames per workload")
    if args.output.exists():
        parser.error("choose a fresh output path")
    exe = {role: getattr(args, role).resolve(strict=True) for role in ("base", "new")}
    if exe["base"].samefile(exe["new"]):
        parser.error("specify distinct binaries")
    pcm = [subprocess.check_output([str(path), str(args.frames), "--pcm"], timeout=180)
           for path in exe.values()]
    expected = len(SCENARIOS) * 480 * 2 * args.frames
    if any(len(data) != expected for data in pcm) or pcm[0] != pcm[1]:
        raise ValueError("processing changed the number or value of output samples")
    report = dict(cpu=platform.processor(), arch=platform.machine(), frames=args.frames,
                  matched_samples=expected // 2,
                  binary_sha256={k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in exe.items()},
                  pairs=[], summary={})
    for index in range(args.pairs):
        order = ("new", "base") if index % 2 else ("base", "new")
        report["pairs"].append({k: run(exe[k], args.frames) for k in order})
        print(f"{index + 1}/{args.pairs}", flush=True)
    rng = random.Random(1231)
    for scenario in SCENARIOS:
        stats = report["summary"][scenario] = {}
        for key in ("mean_ns", *QUANTILES):
            base, new = ([p[role][scenario][key] for p in report["pairs"]] for role in ("base", "new"))
            savings = [100 * (1 - after / before) for before, after in zip(base, new)]
            boot = sorted(statistics.median(rng.choices(savings, k=len(savings))) for _ in range(4000))
            stats[key] = dict(base=statistics.median(base), new=statistics.median(new),
                              paired_reduction_pct=round(statistics.median(savings), 2),
                              ci95_pct=[round(boot[i], 2) for i in (99, 3899)])
        stats["over_2ms"] = {k: sum(p[k][scenario]["over_2ms"] for p in report["pairs"]) for k in exe}
        print(scenario, stats["p95_ns"], "over_2ms", stats["over_2ms"])
    args.output.write_text(json.dumps(report, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
