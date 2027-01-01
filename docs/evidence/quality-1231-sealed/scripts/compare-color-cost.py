"""Paired Windows CPU color conversion benchmark against the local v2.3.2 tree."""
import argparse
import csv
import hashlib
import json
import os
import platform
from pathlib import Path
import random
import shutil
import statistics
import subprocess

ROOT = Path(__file__).resolve().parents[1]
CODEC = Path("crates/qlink-win-codec")
BASELINE = "426926e4e88218f2fae5a5038d4b4f2d2a97858e"
EXAMPLE = Path("examples/color_cost.rs")
COLOR = Path("src/color.rs")
CASES = {f"{op}_{matrix}_{height}": 1920 * 1080 * factor * (height // 1080)**2 // 2
         for op, factor in (("bgra_to_nv12", 3), ("nv12_to_bgra", 8))
         for matrix in (601, 709) for height in (1080, 2160)}
CASES.update({f"scale_{matrix}_1080_to_720": 1280 * 720 * 3 // 2 for matrix in (601, 709)})
TIMING = ("p50_ns", "p95_ns", "p99_ns", "max_ns")


def build(destination, original):
    # Use the same compiler flags, input generator and scoring for both.
    # Put the original in its own new directory without touching a worktree.
    suffix = ".exe" if os.name == "nt" else ""
    (destination / "src").mkdir(parents=True)
    (destination / "examples").mkdir()
    shutil.copyfile(ROOT / CODEC / EXAMPLE, destination / EXAMPLE)
    if original:
        data = subprocess.check_output(["git", "show", BASELINE + ":" + (CODEC / COLOR).as_posix()],
                                       cwd=ROOT)
        (destination / COLOR).write_bytes(data)
    else:
        shutil.copyfile(ROOT / CODEC / COLOR, destination / COLOR)
        shutil.copytree(ROOT / CODEC / "src/color", destination / "src/color")
    exe = destination / ("color_cost" + suffix)
    flags = ["rustc", "--edition=2021", "-C", "opt-level=3", "-C", "codegen-units=1"]
    subprocess.run([*flags, str(EXAMPLE), "-o", str(exe)], cwd=destination, check=True)
    if not original:
        # Run the exhaustive color checks and the row/stride edge cases.
        check = destination / ("reference_checks" + suffix)
        subprocess.run([*flags, "--test", str(COLOR), "-o", str(check)], cwd=destination, check=True)
        for mode in ("native", "scalar"):
            env = os.environ.copy()
            env.pop("QLINK_TEST_SCALAR_COLOR", None)
            if mode == "scalar":
                env["QLINK_TEST_SCALAR_COLOR"] = "1"
            tests = subprocess.run([str(check), "reference_tests::", "--include-ignored",
                                    "--nocapture", "--test-threads=1"], cwd=destination, env=env,
                                   text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=180)
            path = destination / f"verification-{mode}.log"
            path.write_text(tests.stdout, encoding="utf-8")
            if (tests.returncode or "test result: ok. 7 passed; 0 failed; 0 ignored;" not in tests.stdout or
                    tests.stdout.count("exact YUV triples 16777216") != 2 or
                    tests.stdout.count("exact RGB triples 16777216") != 2 or
                    tests.stdout.count("color kernel avx2=") != 1 or
                    (mode == "scalar" and "color kernel avx2=false" not in tests.stdout)):
                raise ValueError(f"incomplete color verification, see {path}")
            print(f"{mode} 7 reference checks passed, AVX2={ 'color kernel avx2=true' in tests.stdout }",
                  flush=True)
    return exe


def sample(executable, frames, pattern):
    completed = subprocess.run([str(executable), str(frames), pattern], text=True, check=True,
                               stdout=subprocess.PIPE, timeout=1200)
    rows = {}
    for raw in csv.DictReader(completed.stdout.splitlines()):
        case = raw["case"]
        if case in rows or case not in CASES:
            raise ValueError(f"duplicate or unknown case {case}")
        times = [int(raw[k]) for k in TIMING]
        if (int(raw["frames"]) != frames or int(raw["output_bytes"]) != CASES[case]
                or min(times) <= 0 or times != sorted(times) or len(raw["check"]) != 16):
            raise ValueError(f"invalid sample {case}")
        rows[case] = {"check": raw["check"], **dict(zip(TIMING, times))}
    if rows.keys() != CASES.keys():
        raise ValueError("incomplete color benchmark")
    return rows


def summarize(pairs):
    rng = random.Random(1231)
    summary = {}
    for case in CASES:
        if len({p[k][case]["check"] for p in pairs for k in ("base", "new")}) != 1:
            raise ValueError(f"changed conversion output in {case}")
        summary[case] = {"output_bytes": CASES[case], "check": pairs[0]["new"][case]["check"]}
        for metric in TIMING:
            a, b = [[p[k][case][metric] for p in pairs] for k in ("base", "new")]
            reductions = [100 * (1 - y / x) for x, y in zip(a, b)]
            boot = sorted(statistics.median(rng.choices(reductions, k=len(reductions)))
                          for _ in range(4000))
            summary[case][metric] = dict(base=statistics.median(a), new=statistics.median(b),
                                          paired_reduction_pct=round(statistics.median(reductions), 2),
                                          ci95_pct=[round(boot[i], 2) for i in (99, 3899)])
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new evidence directory, outside the source trees")
    parser.add_argument("--pairs", type=int, default=20)
    parser.add_argument("--frames", type=int, default=80)
    parser.add_argument("--pattern", choices=("desktop", "noise"), default="desktop",
                        help="window-like limited-range content or independent full-byte noise")
    parser.add_argument("--verify-only", action="store_true",
                        help="run both optimized reference sweeps without any timing or Git baseline")
    args = parser.parse_args()
    dest = args.output.resolve()
    if not 2 <= args.pairs <= 100 or not 10 <= args.frames <= 1000 or dest.exists():
        parser.error("select 2..100 pairs, 10..1000 frames and a new output directory")
    if dest.is_relative_to(ROOT / CODEC):
        parser.error("select a directory outside qlink-win-codec")
    dest.mkdir(parents=True)
    if args.verify_only:
        build(dest / "new", False)
        return
    exe = {k: build(dest / k, k == "base") for k in ("base", "new")}
    report = dict(base_commit=BASELINE, compiler=subprocess.check_output(["rustc", "-V"], text=True).strip(),
                  cpu=platform.processor(), arch=platform.machine(), frames=args.frames, pattern=args.pattern,
                  binary_sha256={k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in exe.items()},
                  attempted_pairs=args.pairs, pairs=[])
    report["source_sha256"] = {
        path.relative_to(dest).as_posix(): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in sorted(dest.rglob("*.rs"))
    }
    report["native_avx2"] = "color kernel avx2=true" in (
        dest / "new/verification-native.log"
    ).read_text(encoding="utf-8")
    path = dest / "results.json"
    for i in range(args.pairs):
        order = ("new", "base") if i % 2 else ("base", "new")
        pair = {k: sample(exe[k], args.frames, args.pattern) for k in order}
        report["pairs"].append(pair)
        path.write_text(json.dumps(report, indent=2, allow_nan=False), encoding="utf-8")
        for case in CASES:
            if pair["base"][case]["check"] != pair["new"][case]["check"]:
                raise ValueError(f"conversion mismatch in {case}")
        print(f"{i+1}/{args.pairs} pairs", flush=True)
    report["summary"] = summarize(report["pairs"])
    path.write_text(json.dumps(report, indent=2, allow_nan=False), encoding="utf-8")
    for case, result in report["summary"].items():
        print(case, result["p95_ns"])


if __name__ == "__main__":
    main()
