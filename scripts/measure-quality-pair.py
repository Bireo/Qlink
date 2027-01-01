"""Rebuild and compare the same deterministic workloads at v2.3.2 and local HEAD.

Only reads committed Git sources. Uses local Cargo caches and isolated output
trees. The optional loopback test uses no external hub, target or devices.
"""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

ROOT = Path(__file__).resolve().parents[1]
BASELINE = "426926e4e88218f2fae5a5038d4b4f2d2a97858e"
C1 = "crates/qlink-core/tests/c1_cc_preemption_gate.rs"
HELPERS = (
    "crates/qlink-media/examples/media_cost.rs",
    "crates/qlink-media/examples/aec_cost.rs",
    "crates/qlink-core/tests/support/frame_timer.rs",
    "crates/qlink-core/tests/support/pacing_receipts.rs",
)
SCRIPTS = {
    "media_cost": "scripts/compare-media-cost.py",
    "aec_cost": "scripts/compare-aec-cost.py",
    "c1_quality_compare": "scripts/compare-concurrent-media.py",
}


def command(*args, cwd=ROOT):
    return subprocess.check_output(args, text=True, cwd=cwd).strip()


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def snapshot(repo, commit, extra=()):
    archive = repo.with_suffix(".zip")
    subprocess.run(["git", "archive", "--format=zip", "--output", str(archive), commit,
                    "Cargo.lock", "Cargo.toml", "crates", "proto", *extra], cwd=ROOT, check=True)
    with zipfile.ZipFile(archive) as z:
        z.extractall(repo)
    return {"commit": commit, "snapshot_sha256": sha(archive),
            "lockfile_sha256": sha(repo / "Cargo.lock")}


def legacy_probe(source):
    # v2.3.2 has no bulk activity API. Remove only its two wiring lines in
    # each transfer direction. Keep the timing, receipts and criteria intact.
    for line in ("    let activity = coordinator.lock().unwrap().bulk_activity();\n",
                 "        pacer.set_bulk_activity(activity);\n"):
        if source.splitlines(keepends=True).count(line) != 2:
            raise ValueError("C1 wiring changed, review the v2.3.2 compatibility adapter")
        source = "".join(row for row in source.splitlines(keepends=True) if row != line)
    return source


def prepare(output, candidate):
    base, new = output / "base", output / "new"
    info = {"base": snapshot(base, BASELINE),
            "new": snapshot(new, candidate, SCRIPTS.values()),
            "compiler": command("rustc", "-Vv"), "cargo": command("cargo", "-V")}
    for rel in HELPERS:
        dst = base / rel
        dst.parent.mkdir(exist_ok=True, parents=True)
        if dst.exists():
            raise FileExistsError(dst)
        shutil.copyfile(new / rel, dst)
    probe = (new / C1).read_text(encoding="utf-8")
    for role, src in (("base", legacy_probe(probe)), ("new", probe)):
        path = output / role / "crates/qlink-core/tests/c1_quality_compare.rs"
        with path.open("x", encoding="utf-8", newline="\n") as target:
            target.write(src)
        info[role]["c1_probe_sha256"] = sha(path)
    info["shared_workload_sha256"] = {rel: sha(new / rel) for rel in HELPERS}
    return info


def compile_program(repo, target, name, jobs):
    if name == "c1_quality_compare":
        args = ["test", "--no-run", "-p", "qlink-core", "--test"]
    else:
        args = ["build", "-p", "qlink-media", "--example"]
    build = ["cargo", *args, name, "--jobs", str(jobs), "--release", "--locked",
             "--offline", "--target-dir", str(target), "--message-format=json-render-diagnostics"]
    lines = subprocess.check_output(build, cwd=repo, text=True, encoding="utf-8")
    messages = [json.loads(line) for line in lines.splitlines()]
    paths = [Path(msg["executable"]) for msg in messages if msg["reason"] == "compiler-artifact"
             and msg.get("executable") and msg["target"]["name"] == name]
    if len(paths) != 1 or not paths[0].is_file():
        raise ValueError(f"expected one executable for {name}, got {paths}")
    return paths[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new evidence directory outside this worktree")
    parser.add_argument("--pairs", default=20, type=int)
    parser.add_argument("--jobs", default=2, type=int)
    parser.add_argument("--prepare-only", action="store_true",
                        help="export sources and record identities without building or measuring")
    parser.add_argument("--include-loopback", action="store_true",
                        help="also run C1 synthetic QUIC transfers through the loopback proxy")
    args = parser.parse_args()
    output = args.output.resolve()
    if output.is_relative_to(ROOT) or output.exists():
        parser.error("use a fresh output directory outside this worktree")
    if not 2 <= args.pairs <= 100 or not 1 <= args.jobs <= 32:
        parser.error("select 2..100 pairs and 1..32 build jobs")
    candidate = command("git", "rev-parse", "--verify", "HEAD")
    print(f"Measuring committed HEAD {candidate} against {BASELINE}", flush=True)
    output.mkdir(parents=True)
    info = prepare(output, candidate)
    manifest = output / "build.json"
    manifest.write_text(json.dumps(info, indent=2), encoding="utf-8")
    if args.prepare_only:
        return
    programs = ["media_cost", "aec_cost"]
    if args.include_loopback:
        programs.append("c1_quality_compare")
    for role in ("base", "new"):
        repo = output / role
        for name in programs:
            built = compile_program(repo, output / f"target-{role}", name, args.jobs)
            info[role][name] = {"path": built.relative_to(output).as_posix(), "sha256": sha(built)}
            manifest.write_text(json.dumps(info, indent=2), encoding="utf-8")
    # Finish both compilation passes before starting the first timed measurement.
    for name in programs:
        paths = [output / info[role][name]["path"] for role in ("base", "new")]
        extra = ["--require-on-time"] if name == "c1_quality_compare" else []
        subprocess.run([sys.executable, "-B", output / "new" / SCRIPTS[name], *paths,
                        output / f"{name}.json", "--pairs", str(args.pairs), *extra],
                       cwd=output, check=True)


if __name__ == "__main__":
    main()
