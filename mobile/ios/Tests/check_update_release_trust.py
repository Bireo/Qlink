"""Exercise the actual Apple release gates using synthetic Ed25519 keys only.
No real update, URLSession, Gatekeeper, OS package launch or production key.
Requires Swift + CryptoKit. --emit-only prepares a fixture without passing tests.
"""
from pathlib import Path
import argparse
import shutil
import subprocess
import tempfile


def extract(path: Path, start: str, end: str) -> str:
    source = path.read_text(encoding="utf-8")
    a = source.index(start)
    b = source.index(end, a)
    return source[a:b].strip() + "\n"


def verify_embedded_root_consistency(repo: Path) -> str:
    expected = "a31fe0610fffabdd5970c1721163ac68fbaaeac1ddde6485d0c33ddf0fb4fe13"
    targets = [
        ("crates/qlink-net/src/update_trust.rs", expected),
        ("mobile/ios/project.yml", expected),
        ("mobile/ios/QlinkViewer/AppUpdater.swift", expected),
        ("apps/macos/Sources/MacAppUpdater.swift", expected),
        ("mobile/android/app/build.gradle.kts", expected),
        ("mobile/android/app/src/main/java/io/qlink/viewer/AppUpdater.kt", expected),
        ("mobile/ios/QlinkViewer/Info.plist", "<key>QlinkUpdateRootPublicKey</key>"),
        ("mobile/ios/QlinkViewer/Info-Dev.plist", "<key>QlinkUpdateRootPublicKey</key>"),
        ("apps/macos/Info.plist", "<key>QlinkUpdateRootPublicKey</key>"),
        ("mobile/android/app/src/main/AndroidManifest.xml", 'android:name="io.qlink.update.ROOT_PUBLIC_KEY"'),
    ]
    for rel, needle in targets:
        text = (repo / rel).read_text(encoding="utf-8")
        if needle not in text:
            raise SystemExit(f"{rel} missing expected release root wiring: {needle}")
    return expected


def main() -> None:
    cli = argparse.ArgumentParser()
    cli.add_argument("--emit-only", type=Path)
    args = cli.parse_args()
    repo = Path(__file__).resolve().parents[3]
    verify_embedded_root_consistency(repo)
    mac = extract(repo / "apps/macos/Sources/MacAppUpdater.swift", "private enum MacReleaseTrust {", "\nstruct MacUpdateInfo")
    ios = extract(repo / "mobile/ios/QlinkViewer/AppUpdater.swift", "private enum IOSReleaseTrust {", "\nstruct UpdatePlatformAsset")
    code = "import Foundation\nimport CryptoKit\n" + mac + ios + r"""
private func hx(_ data: Data) -> String { data.map { String(format: "%02x", $0) }.joined() }
@main private struct Entry {
    static func main() throws {
        let fixtureKey = try Curve25519.Signing.PrivateKey(rawRepresentation: Data(repeating: 77, count: 32))
        let root = hx(fixtureKey.publicKey.rawRepresentation)
        let sha = String(repeating: "a", count: 64)
        var passed = 0
        func check(_ result: Bool, _ name: String) {
            guard result else { fatalError(name) }
            passed += 1
        }
        func sig(_ version: String, _ file: String, _ hash: String, _ min: String) throws -> String {
            try hx(fixtureKey.signature(for: Data("QLINK-UPDATE-V2\n\(version)\n\(file)\n\(hash)\n\(min)".utf8)))
        }
"""
    for platform, ext, gate in (("macOS", "dmg", "MacReleaseTrust"), ("iOS", "ipa", "IOSReleaseTrust")):
        block = r"""
        do {
            let name = "Qlink-PLATFORM-2.4.0.EXT"
            let url = "https://github.com/Bireo/Qlink/releases/download/v2.4.0/\(name)"
            let latest = "https://github.com/Bireo/Qlink/releases/latest/download/\(name)"
            let signature = try sig("2.4.0", name, sha, "2.0.0")
            func good(version: String = "2.4.0", current: String = "2.3.2", min: String = "2.0.0", source: String? = nil, digest: String? = nil, size: Int64 = 123456, proof: String? = nil, pin: String? = nil, noRoot: Bool = false, dev: Bool = false) -> Bool {
                GATE.verify(version: version, current: current, minimum: min, source: source ?? url,
                    sha256: digest ?? sha, size: size, signature: proof ?? signature, root: noRoot ? nil : (pin ?? root), dev: dev) != nil
            }
            check(good(), "PLATFORM signed prod")
            let authorizedLatest = GATE.verify(version: "2.4.0", current: "2.3.2", minimum: "2.0.0", source: latest, sha256: sha, size: 123456, signature: signature, root: root, dev: false)
            check(authorizedLatest?.url.absoluteString == url, "PLATFORM signed latest normalized")
            check(!good(noRoot: true), "PLATFORM no root")
            check(!good(pin: String(repeating: "b", count: 64)), "PLATFORM wrong root")
            check(!good(proof: ""), "PLATFORM missing signature")
            check(!good(digest: ""), "PLATFORM missing hash")
            check(!good(digest: String(repeating: "b", count: 64)), "PLATFORM tampered hash")
            check(!good(size: 0), "PLATFORM empty length")
            check(!good(size: 9 * 1024 * 1024 * 1024), "PLATFORM excessive length")
            check(!good(current: "2.4.0"), "PLATFORM same release")
            check(!good(current: "2.5.0"), "PLATFORM downgrade")
            check(!good(min: "2.4.0"), "PLATFORM incompatible minimum")
            check(!good(current: "2.3.2-dev", dev: true), "PLATFORM prod-to-dev blocked")
            check(!good(source: url.replacingOccurrences(of: "/Bireo/", with: "/Other/")), "PLATFORM foreign repo")
            check(!good(source: url.replacingOccurrences(of: name, with: "Qlink-OTHER-2.4.0.bin")), "PLATFORM cross asset")
            check(!good(version: "2.4.0-unknown"), "PLATFORM unknown version")
            let devName = "Qlink-Dev-PLATFORM-2.4.0-dev2.EXT"
            let devSig = try sig("2.4.0-dev2", devName, sha, "2.0.0")
            let devUrl = "https://github.com/Bireo/Qlink/releases/download/v2.4.0-dev2/\(devName)"
            check(good(version: "2.4.0-dev2", current: "2.4.0-dev", source: devUrl, proof: devSig, dev: true), "PLATFORM signed dev")
            check(GATE.allowedTransport(URL(string: url)), "PLATFORM official transport")
            check(GATE.allowedTransport(URL(string: "https://release-assets.githubusercontent.com/fixture")), "PLATFORM GitHub CDN")
            check(!GATE.allowedTransport(URL(string: "https://ghproxy.net/\(url)")), "PLATFORM reject mirror")
            let manifest = URL(string: GATE.manifestURL)
            let tagged = URL(string: "https://github.com/Bireo/Qlink/releases/download/v2.4.0/update-manifest.json")
            let cdn = URL(string: "https://release-assets.githubusercontent.com/fixture?format=binary")
            check(GATE.allowedRedirect(from: manifest, to: tagged), "PLATFORM manifest resolves release tag")
            check(GATE.allowedRedirect(from: URL(string: url), to: cdn), "PLATFORM authorized asset redirects to CDN")
            check(!GATE.allowedRedirect(from: cdn, to: tagged), "PLATFORM no CDN origin")
            check(!GATE.allowedRedirect(from: manifest, to: URL(string: url)), "PLATFORM manifest cannot become installer")
            check(!GATE.allowedRedirect(from: URL(string: url), to: tagged), "PLATFORM pinned asset cannot become manifest")
            check(!GATE.allowedRedirect(from: manifest, to: URL(string: "https://github.com/Bireo/Qlink/releases/download/other/update-manifest.json")), "PLATFORM invalid tag")
            check(!GATE.allowedTransport(URL(string: "http://github.com/Bireo/Qlink/releases/latest")), "PLATFORM HTTP rejected")
            check(!GATE.allowedTransport(URL(string: "https://github.com/Other/Qlink/releases/latest")), "PLATFORM other repo rejected")
            check(!GATE.allowedTransport(URL(string: "https://evil.example/\(url)")), "PLATFORM untrusted redirect rejected")
            check(GATE.root(infoValue: nil) == GATE.defaultRootPublicKey, "PLATFORM nil root falls back")
            check(GATE.root(infoValue: "") == GATE.defaultRootPublicKey, "PLATFORM empty root falls back")
            check(GATE.root(infoValue: "$(QLINK_UPDATE_ROOT_PUBKEY)") == GATE.defaultRootPublicKey, "PLATFORM unexpanded var falls back")
            check(GATE.root(infoValue: "  \(root)  ") == root, "PLATFORM non-empty root trims")
            check(GATE.root(infoValue: "bad-key") == "bad-key", "PLATFORM malformed root preserved for fail-closed")
            check(!good(pin: GATE.root(infoValue: "bad-key")), "PLATFORM malformed root fails verify")
        }
"""
        code += block.replace("PLATFORM", platform).replace("EXT", ext).replace("GATE", gate)
    code += '        print("passed", passed, "synthetic CryptoKit release-gate assertions")\n        precondition(passed == 70)\n    }\n}\n'
    if args.emit_only is not None:
        args.emit_only.write_text(code, encoding="utf-8")
        print("Generated 70 synthetic Swift assertions; zero executed")
        return
    swiftc = shutil.which("swiftc")
    if not swiftc:
        raise SystemExit("swiftc unavailable; no passing tests")
    with tempfile.TemporaryDirectory(prefix="qlink-update-trust-") as temp:
        fixture = Path(temp) / "TrustSuite.swift"
        output = Path(temp) / "run"
        fixture.write_text(code, encoding="utf-8")
        subprocess.run([swiftc, "-swift-version", "5", "-parse-as-library", str(fixture),
                        "-module-cache-path", str(Path(temp) / "cache"), "-o", str(output)], check=True)
        subprocess.run([str(output)], check=True)


if __name__ == "__main__":
    main()
