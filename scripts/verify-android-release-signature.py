"""Fail-closed production Android signing gate (no key or secret values logged).

The expected SHA-256 is the public certificate digest of a previously trusted
production APK, not the APK's SHA-256. Provision the pin independently; never
derive it from the candidate being verified.
"""
import argparse
import os
import re
import sys
from pathlib import Path


class SigningGateError(ValueError):
    pass


def fingerprint(value):
    value = (value or "").strip()
    if re.fullmatch(r"[0-9a-fA-F]{64}", value):
        return value.lower()
    if re.fullmatch(r"(?:[0-9a-fA-F]{2}:){31}[0-9a-fA-F]{2}", value):
        return value.replace(":", "").lower()
    raise SigningGateError("Missing or invalid pinned production certificate SHA-256.")


def verify_preflight(env):
    fingerprint(env.get("QLINK_ANDROID_RELEASE_CERT_SHA256"))
    required = (
        "ANDROID_KEYSTORE_B64",
        "QLINK_ANDROID_KEYSTORE_PASSWORD",
        "QLINK_ANDROID_KEY_ALIAS",
    )
    if any(not (env.get(name) or "").strip() for name in required):
        raise SigningGateError("Persistent production keystore, store password and alias are required.")


def verify_apksigner_report(report, expected):
    expected = fingerprint(expected)
    # A report is only trustworthy after apksigner itself has exited successfully.
    counts = re.findall(r"(?mi)^Number of signers:\s*(\d+)\s*$", report)
    certs = re.findall(
        r"(?mi)^Signer #(\d+) certificate SHA-256 digest:\s*([^\r\n]+)$", report
    )
    if counts != ["1"] or len(certs) != 1 or certs[0][0] != "1":
        raise SigningGateError("Expected exactly one verified production signer.")
    if fingerprint(certs[0][1]) != expected:
        raise SigningGateError("APK certificate does not match the pinned production signer.")
    modern = re.search(
        r"(?mi)^Verified using v(?:2|3(?:\.1)?) scheme\b[^\r\n]*:\s*true\s*$",
        report,
    )
    if not modern:
        raise SigningGateError("A verified Android APK Signature Scheme v2 or newer is required.")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("preflight")
    check = sub.add_parser("verify")
    check.add_argument("report", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.action == "preflight":
            verify_preflight(os.environ)
        else:
            verify_apksigner_report(
                args.report.read_text(encoding="utf-8"),
                os.environ.get("QLINK_ANDROID_RELEASE_CERT_SHA256"),
            )
    except (SigningGateError, OSError, UnicodeError) as exc:
        print("Production signing gate blocked: " + str(exc), file=sys.stderr)
        return 1
    print("Production Android signing gate passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())