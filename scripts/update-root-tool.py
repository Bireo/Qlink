#!/usr/bin/env python3
"""Offline Ed25519 update-root key management and manifest signing/verification utility.

Security invariants:
- Private keys/seeds must NEVER be printed, logged, or stored inside a repository worktree.
- Canonical signature payload (v2):
    "QLINK-UPDATE-V2\\n{version}\\n{file_name}\\n{sha256_lower}\\n{min_version}"
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import tempfile
from pathlib import Path

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import (
    Ed25519PrivateKey,
    Ed25519PublicKey,
)
from cryptography.hazmat.primitives.serialization import (
    Encoding,
    NoEncryption,
    PrivateFormat,
    PublicFormat,
)

DEFAULT_KEY_PATH = Path(r"E:\qlink-cache\offline-keys\qlink-update-root.key")
DEFAULT_PUB_PATH = Path(r"E:\qlink-cache\offline-keys\qlink-update-root.pub")
MIN_UPDATE_BYTES = 100_000
MAX_UPDATE_BYTES = 8 * 1024 * 1024 * 1024

_VERSION_RE = re.compile(
    r"^[vV]?(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})(?:-dev([1-9][0-9]{0,8})?)?$"
)


def parse_version(raw: str) -> tuple[tuple[int, int, int], int, bool, str] | None:
    s = raw.strip()
    m = _VERSION_RE.match(s)
    if not m:
        return None
    core = (int(m.group(1)), int(m.group(2)), int(m.group(3)))
    if "-dev" in s:
        rank = int(m.group(4)) if m.group(4) else 0
        dev = True
    else:
        rank = (1 << 64) - 1
        dev = False
    normalized = s.lstrip("vV")
    return (core, rank, dev, normalized)


def expected_file_name(platform_key: str, version: str) -> str:
    parsed = parse_version(version)
    if parsed is None:
        raise ValueError(f"Unsupported Qlink version: {version!r}")
    _, _, dev, norm = parsed
    prefix = "Qlink-Dev" if dev else "Qlink"
    pk = platform_key.lower()
    if pk in ("windows", "windows-x86_64"):
        return f"{prefix}_{norm}_x64-setup.exe"
    if pk == "android":
        return f"{prefix}-Android-{norm}.apk"
    if pk in ("macos", "darwin"):
        return f"{prefix}-macOS-{norm}.dmg"
    if pk == "ios":
        return f"{prefix}-iOS-{norm}.ipa"
    raise ValueError(f"Unsupported platform key: {platform_key!r}")


def canonical_message(version: str, file_name: str, sha256_hex: str, min_version: str) -> bytes:
    sha = sha256_hex.strip().lower()
    if len(sha) != 64 or any(c not in "0123456789abcdef" for c in sha):
        raise ValueError("sha256 must be 64 hex characters")
    msg = (
        f"QLINK-UPDATE-V2\n"
        f"{version.strip()}\n"
        f"{file_name.strip()}\n"
        f"{sha}\n"
        f"{min_version.strip()}"
    )
    return msg.encode("utf-8")


def _is_inside_git_repo(path: Path) -> bool:
    resolved = path.resolve()
    for parent in [resolved, *resolved.parents]:
        if (parent / ".git").exists():
            return True
    return False


def _load_private_key(path: Path) -> Ed25519PrivateKey:
    raw = path.read_text(encoding="utf-8").strip()
    if len(raw) != 64 or any(c not in "0123456789abcdefABCDEF" for c in raw):
        raise ValueError(f"Invalid Ed25519 private seed format in {path}")
    seed = bytes.fromhex(raw)
    return Ed25519PrivateKey.from_private_bytes(seed)


def _public_hex(priv: Ed25519PrivateKey) -> str:
    pub = priv.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
    return pub.hex()


def cmd_keygen(args: argparse.Namespace) -> int:
    key_path = Path(args.out_key)
    pub_path = Path(args.out_pub)
    if _is_inside_git_repo(key_path):
        raise SystemExit(
            f"REFUSED: private key path {key_path} is inside a git repository worktree."
        )
    key_path.parent.mkdir(parents=True, exist_ok=True)
    pub_path.parent.mkdir(parents=True, exist_ok=True)

    if key_path.exists():
        priv = _load_private_key(key_path)
        status = "existing"
    else:
        priv = Ed25519PrivateKey.generate()
        seed_bytes = priv.private_bytes(Encoding.Raw, PrivateFormat.Raw, NoEncryption())
        fd = os.open(str(key_path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            os.write(fd, (seed_bytes.hex() + "\n").encode("ascii"))
        finally:
            os.close(fd)
        status = "generated"

    pub_hex = _public_hex(priv)
    pub_path.write_text(pub_hex + "\n", encoding="utf-8")
    print(f"status={status}")
    print(f"pubkey={pub_hex}")
    print(f"pub_file={pub_path}")
    print(f"key_file_present={key_path.is_file()}")
    return 0


def _collect_platform_entries(doc: dict) -> list[tuple[str, dict]]:
    entries: list[tuple[str, dict]] = []
    platforms = doc.get("platforms")
    if isinstance(platforms, dict):
        for k, v in platforms.items():
            if isinstance(v, dict) and k.lower() in (
                "windows",
                "windows-x86_64",
                "android",
                "macos",
                "darwin",
                "ios",
            ):
                entries.append((k, v))
    for k in ("windows", "android", "macos", "ios"):
        v = doc.get(k)
        if isinstance(v, dict):
            entries.append((k, v))
    return entries


def cmd_sign_manifest(args: argparse.Namespace) -> int:
    key_path = Path(args.key)
    manifest_path = Path(args.manifest)
    priv = _load_private_key(key_path)
    doc = json.loads(manifest_path.read_text(encoding="utf-8"))
    version = str(doc.get("version", "")).strip()
    min_version = str(doc.get("min_version", "")).strip()
    if parse_version(version) is None or parse_version(min_version) is None:
        raise SystemExit("Manifest must contain valid 'version' and 'min_version'")

    entries = _collect_platform_entries(doc)
    if not entries:
        raise SystemExit("No platform entries found in manifest")

    for platform_key, asset in entries:
        asset_version = str(asset.get("version") or version).strip()
        file_name = expected_file_name(platform_key, asset_version)
        sha256_hex = str(asset.get("sha256", "")).strip().lower()
        size = int(asset.get("size", 0))
        if not (MIN_UPDATE_BYTES <= size <= MAX_UPDATE_BYTES):
            raise SystemExit(f"{platform_key}: size {size} out of valid bounds")
        msg = canonical_message(asset_version, file_name, sha256_hex, min_version)
        sig_hex = priv.sign(msg).hex()
        asset["ed25519_sig"] = sig_hex

    out_path = manifest_path if args.in_place else Path(args.out or manifest_path)
    out_path.write_text(
        json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(f"signed_platforms={len(entries)} pubkey={_public_hex(priv)} out={out_path}")
    return 0


def _resolve_pubkey(args: argparse.Namespace) -> bytes:
    if args.pubkey:
        raw = args.pubkey.strip()
    elif args.pub_file:
        raw = Path(args.pub_file).read_text(encoding="utf-8").strip()
    else:
        raw = DEFAULT_PUB_PATH.read_text(encoding="utf-8").strip()
    if len(raw) != 64 or any(c not in "0123456789abcdefABCDEF" for c in raw):
        raise SystemExit("Public key must be exactly 64 hex characters")
    return bytes.fromhex(raw)


def verify_manifest_doc(doc: dict, pub_bytes: bytes) -> int:
    pub = Ed25519PublicKey.from_public_bytes(pub_bytes)
    version = str(doc.get("version", "")).strip()
    min_version = str(doc.get("min_version", "")).strip()
    parsed_top = parse_version(version)
    parsed_min = parse_version(min_version)
    if parsed_top is None or parsed_min is None:
        raise ValueError("Invalid top-level 'version' or 'min_version'")
    entries = _collect_platform_entries(doc)
    if not entries:
        raise ValueError("No platform entries found in manifest")

    verified = 0
    for platform_key, asset in entries:
        asset_version = str(asset.get("version") or version).strip()
        parsed_asset = parse_version(asset_version)
        if parsed_asset is None:
            raise ValueError(f"{platform_key}: invalid version {asset_version!r}")
        if (parsed_asset[0], parsed_asset[1]) < (parsed_min[0], parsed_min[1]):
            raise ValueError(f"{platform_key}: version below min_version")
        file_name = expected_file_name(platform_key, asset_version)
        url = str(asset.get("url", "")).strip()
        norm = parsed_asset[3]
        dev = parsed_asset[2]
        canonical_url = f"https://github.com/Bireo/Qlink/releases/download/v{norm}/{file_name}"
        latest_url = f"https://github.com/Bireo/Qlink/releases/latest/download/{file_name}"
        if url != canonical_url and not (not dev and url == latest_url):
            raise ValueError(f"{platform_key}: unofficial or mismatched url {url!r}")
        size = asset.get("size")
        if not isinstance(size, int) or not (MIN_UPDATE_BYTES <= size <= MAX_UPDATE_BYTES):
            raise ValueError(f"{platform_key}: invalid size {size!r}")
        sha = str(asset.get("sha256", "")).strip().lower()
        sig_hex = str(asset.get("ed25519_sig") or doc.get("ed25519_sig") or "").strip()
        if len(sig_hex) != 128 or any(c not in "0123456789abcdefABCDEF" for c in sig_hex):
            raise ValueError(f"{platform_key}: invalid ed25519_sig")
        msg = canonical_message(asset_version, file_name, sha, min_version)
        try:
            pub.verify(bytes.fromhex(sig_hex), msg)
        except InvalidSignature as exc:
            raise ValueError(f"{platform_key}: signature verification failed") from exc
        verified += 1
    return verified


def cmd_verify_manifest(args: argparse.Namespace) -> int:
    pub_bytes = _resolve_pubkey(args)
    doc = json.loads(Path(args.manifest).read_text(encoding="utf-8"))
    count = verify_manifest_doc(doc, pub_bytes)
    print(f"verified_platforms={count} pubkey={pub_bytes.hex()}")
    return 0


def cmd_self_test(_args: argparse.Namespace) -> int:
    with tempfile.TemporaryDirectory(prefix="qlink-root-selftest-") as tmp:
        tmp_dir = Path(tmp)
        key_file = tmp_dir / "test.key"
        pub_file = tmp_dir / "test.pub"
        priv = Ed25519PrivateKey.generate()
        seed = priv.private_bytes(Encoding.Raw, PrivateFormat.Raw, NoEncryption())
        key_file.write_text(seed.hex() + "\n", encoding="utf-8")
        pub_hex = _public_hex(priv)
        pub_file.write_text(pub_hex + "\n", encoding="utf-8")

        manifest = {
            "version": "2.4.0",
            "min_version": "2.0.0",
            "platforms": {
                "windows": {
                    "url": "https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink_2.4.0_x64-setup.exe",
                    "sha256": "a" * 64,
                    "size": 1_234_567,
                },
                "android": {
                    "url": "https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink-Android-2.4.0.apk",
                    "sha256": "b" * 64,
                    "size": 2_345_678,
                },
                "macos": {
                    "url": "https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink-macOS-2.4.0.dmg",
                    "sha256": "c" * 64,
                    "size": 3_456_789,
                },
                "ios": {
                    "url": "https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink-iOS-2.4.0.ipa",
                    "sha256": "d" * 64,
                    "size": 4_567_890,
                },
            },
        }
        mpath = tmp_dir / "update-manifest.json"
        mpath.write_text(json.dumps(manifest), encoding="utf-8")

        cmd_sign_manifest(
            argparse.Namespace(key=str(key_file), manifest=str(mpath), in_place=True, out=None)
        )
        signed_doc = json.loads(mpath.read_text(encoding="utf-8"))
        assert verify_manifest_doc(signed_doc, bytes.fromhex(pub_hex)) == 4

        # Tampering SHA-256 must fail verification
        tampered = json.loads(mpath.read_text(encoding="utf-8"))
        tampered["platforms"]["windows"]["sha256"] = "e" * 64
        try:
            verify_manifest_doc(tampered, bytes.fromhex(pub_hex))
            raise AssertionError("Tampered manifest unexpectedly verified")
        except ValueError:
            pass
    print("update-root-tool self-test passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Qlink offline Ed25519 update-root tool")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_kg = sub.add_parser("keygen", help="Generate or inspect offline Ed25519 root keypair")
    p_kg.add_argument("--out-key", default=str(DEFAULT_KEY_PATH))
    p_kg.add_argument("--out-pub", default=str(DEFAULT_PUB_PATH))
    p_kg.set_defaults(func=cmd_keygen)

    p_sign = sub.add_parser("sign-manifest", help="Sign platform entries in update-manifest.json")
    p_sign.add_argument("--key", default=str(DEFAULT_KEY_PATH))
    p_sign.add_argument("--manifest", required=True)
    p_sign.add_argument("--out", default=None)
    p_sign.add_argument("--in-place", action="store_true")
    p_sign.set_defaults(func=cmd_sign_manifest)

    p_ver = sub.add_parser("verify-manifest", help="Verify signed update-manifest.json")
    p_ver.add_argument("--manifest", required=True)
    p_ver.add_argument("--pubkey", default=None)
    p_ver.add_argument("--pub-file", default=None)
    p_ver.set_defaults(func=cmd_verify_manifest)

    p_st = sub.add_parser("self-test", help="Run synthetic sign/verify roundtrip self-test")
    p_st.set_defaults(func=cmd_self_test)

    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
