"""Run a read-only Rust smoke suite from pre-built test executables.

This tool does not invoke Cargo, start a host, install software or authorize a
release. Nothing here proves that an old executable was built from HEAD. Use
a separate build receipt plus the source/content hash when testing a fresh
candidate. Set all temporary directories to the new report directory.
"""
import argparse
import hashlib
import json
import os
import re
import subprocess
import tempfile
from datetime import datetime, timezone
from pathlib import Path


SELECTORS = {
    "proto": [
        ("capability::tests::", 7),
        ("quality::tests::", 5),
    ],
    "core": [
        ("attempt::tests::", 3),
        ("epoch_rtt_baseline_resets", 1),
    ],
    "net": [
        ("classify_route_public_ipv6", 1),
        ("classify_path_hotspot", 1),
    ],
    "media": [
        ("governor::tests::", 10),
        ("idr::tests::", 1),
        ("pipeline::frame_queue_tests::", 7),
    ],
}
RESULT = re.compile(
    r"test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;"
    r" (\d+) measured; (\d+) filtered out;"
)


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def parse_result(exit_code, output, minimum):
    match = RESULT.search(output)
    if match is None:
        return {"status": "INCOMPLETE", "reason": "No test-result summary"}
    label, passed, failed, ignored, measured, filtered = match.groups()
    passed, failed, ignored, measured, filtered = map(int, (passed, failed, ignored, measured, filtered))
    if exit_code or label != "ok" or failed:
        status = "FAIL"
    elif passed < minimum or ignored:
        status = "INCOMPLETE"
    else:
        status = "PASS"
    return {
        "status": status,
        "passed": passed,
        "failed": failed,
        "ignored": ignored,
        "measured": measured,
        "filtered_out": filtered,
        "minimum_expected_passed": minimum,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary-root", type=Path, required=True)
    parser.add_argument("--output-root", type=Path, required=True)
    for group in SELECTORS:
        parser.add_argument("--" + group, required=True, help="Explicit executable filename within --binary-root")
    args = parser.parse_args(argv)
    binary_root = args.binary_root.resolve(strict=True)
    output_root = args.output_root.resolve()
    binaries = {}
    for group in SELECTORS:
        name = getattr(args, group)
        if Path(name).name != name or not name.lower().endswith(".exe"):
            parser.error("Expected explicit .exe filename for " + group)
        binary = (binary_root / name).resolve(strict=True)
        if not binary.is_file() or binary.parent != binary_root:
            parser.error("Executable is outside the explicitly selected root")
        binaries[group] = binary
    output_root.mkdir(parents=True, exist_ok=True)
    out = Path(tempfile.mkdtemp(prefix="offline-smoke-", dir=output_root))
    env = dict(os.environ)
    env.update(TEMP=str(out), TMP=str(out), TMPDIR=str(out), RUST_TEST_THREADS="1")
    report = {
        "schema": 1,
        "generated_utc": datetime.now(timezone.utc).isoformat(),
        "scope": "selected prebuilt Rust executables; no source provenance attested",
        "release_qualification": False,
        "executables": {},
        "results": [],
    }
    accepted = True
    for group, binary in binaries.items():
        digest_before = sha256(binary)
        record = {"filename": binary.name, "sha256": digest_before}
        report["executables"][group] = record
        for i, (selector, minimum) in enumerate(SELECTORS[group]):
            entry = {"group": group, "selector": selector}
            try:
                completed = subprocess.run(
                    [str(binary), selector, "--test-threads=1"],
                    cwd=out,
                    env=env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    timeout=45,
                    check=False,
                )
                output = completed.stdout.decode("utf-8", errors="replace")
                entry["exit_code"] = completed.returncode
                entry.update(parse_result(completed.returncode, output, minimum))
            except (subprocess.TimeoutExpired, OSError) as exc:
                output = str(exc)
                entry.update(status="INCOMPLETE", reason="Test process timed out or failed to start")
            log_path = out / f"{group}-{i}.txt"
            log_path.write_text(output, encoding="utf-8")
            entry["log"] = log_path.name
            report["results"].append(entry)
            accepted = accepted and entry["status"] == "PASS"
            print(group, selector, entry["status"], entry.get("passed", "-"))
        record["unchanged_after_test"] = sha256(binary) == digest_before
        accepted = accepted and record["unchanged_after_test"]
    report["selected_smoke_result"] = "PASS" if accepted else "BLOCKED"
    (out / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print("Report:", out / "report.json")
    return 0 if accepted else 1


if __name__ == "__main__":
    raise SystemExit(main())