"""Check release clients, build requirements and deployment templates offline.

Run with --nginx /path/to/nginx to exercise the actual rewrite on loopback.
No public server or GitHub asset is contacted, and redirects are never followed.
"""
import argparse
import http.client
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
LATEST = "https://github.com/Bireo/Qlink/releases/latest/download/"
MANIFEST = LATEST + "update-manifest.json"
NGINX = {
    "deploy/nginx-hub-qlinkapp.conf": 3,
    "deploy/nginx-qlink-hub.conf": 2,
    "deploy/setup-aliyun.sh": 1,
    "deploy/provision-ecs.sh": 1,
}
RULE = "rewrite ^/downloads/(.*)$ " + LATEST + "$1? redirect;"


def read(path):
    return (ROOT / path).read_text(encoding="utf-8-sig")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify_clients():
    rust = "crates/qlink-net/src/"
    desktop = "apps/desktop/src-tauri/src/lib.rs"
    host = "crates/qlink-host-win/src/remote_update.rs"
    ios = "mobile/ios/QlinkViewer/AppUpdater.swift"
    mac = "apps/macos/Sources/MacAppUpdater.swift"
    android = "mobile/android/app/src/main/java/io/qlink/viewer/AppUpdater.kt"
    roles = {
        rust + "update_trust.rs": [MANIFEST, "official_windows_asset"],
        rust + "update_http.rs": ["WINHTTP_OPTION_REDIRECT_POLICY_NEVER", "follow(UPDATE_MANIFEST_URL", "check_release_bytes("],
        desktop: ["update_http::fetch_manifest()", "update_http::download_installer(", "authorize_pending_desktop_update("],
        host: ["update_http::fetch_manifest()", "update_http::download_installer(", "verify_signed_windows_image("],
        "apps/desktop/src/api/hub.ts": ['invoke<string>("fetch_update_manifest")'],
        "apps/desktop/src/components/DesktopOverlays.tsx": ["native.downloadUpdateFile(fileName,", "native.openReleaseDownload(fileName)"],
        ios: [MANIFEST, "allowedRedirect(from:", "IOSReleaseTrust.verify(", LATEST + "altstore-source.json"],
        mac: [MANIFEST, "allowedRedirect(from:", "MacReleaseTrust.verify("],
        android: [MANIFEST, "httpGetText(PROD_MANIFEST_URL)", "verifyReleaseProof(", "instanceFollowRedirects = false"],
    }
    for path, expected in roles.items():
        src = read(path)
        # Restrict this check to the implementation. Negative fixtures deliberately
        # contain disallowed URLs and must remain in the regression suites.
        if path in (desktop, host):
            src = re.split(r"(?m)^mod (?:red_team_tests|tests) \{", src, maxsplit=1)[0]
        if path == desktop:
            src = src[src.index("struct UpdateDownloadProgress"):]
        for item in expected:
            require(item in src, f"{path} is missing {item}")
        for item in ("gh-proxy.", "ghproxy.", "api.github.com/repos/Bireo/Qlink/releases",
                     "/api/update/dev", "/api/update/latest", "/api/qlink/dl/"):
            require(item not in src, f"{path} contains a forbidden update route")
        if path in (desktop, host, ios, mac, android, rust + "update_trust.rs"):
            require("https://qlinkapp.top/downloads/" not in src and "8.156.41.13/downloads/" not in src,
                    f"{path} still references a local installer URL")
    hub = read("crates/qlink-hub/src/lib.rs")
    require("QLINK_UPDATE_MANIFEST_FILE" not in hub and "QLINK_DEV_UPDATE_MANIFEST_FILE" not in hub,
            "Hub must not synthesize or serve local update metadata")
    require("StatusCode::FOUND" in hub and LATEST + "altstore-source.json" in hub, "Hub redirect missing")
    edge = read("deploy/cf-hub/src/index.ts")
    route = "const redirect = legacyReleaseRedirect(request.method, url);"
    require(route in edge and "if (redirect) return redirect;" in edge
            and edge.index(route) < edge.index("const stub = env.QLINK_HUB"),
            "Edge redirects must run before forwarding to the Hub")
    legacy = read("deploy/cf-hub/src/release-redirect.ts")
    require("fetch(" not in legacy and legacy.count("Response.redirect(") == 2, "Edge must only redirect legacy downloads")


def verify_builds():
    release = read(".github/workflows/release-all.yml")
    ios = release.split("\n  ios-ipa:\n", 1)[1].split("\n  macos-dmg:\n", 1)[0]
    mac = release.split("\n  macos-dmg:\n", 1)[1].split("\n  windows-setup:\n", 1)[0]
    require(re.search(r"(?m)^\s*runs-on:\s*macos-26\s*$", ios), "iOS requires the macos-26 runner")
    for token in ("xcrun --sdk iphoneos --show-sdk-version", 'test "${XCODE_VERSION%%.*}" -ge 26',
                  'test "${IOS_SDK%%.*}" -ge 26', "DTSDKName", "-verify_arch arm64"):
        require(token in ios, f"iOS missing {token}")
    require('.glassEffect(' in read("mobile/ios/QlinkViewer/LiquidGlass.swift"), "Native iOS glass effect missing")
    require('ARCHS="arm64 x86_64" ONLY_ACTIVE_ARCH=NO' in mac, "Universal macOS build missing")
    check = 'lipo "$STAGE/Qlink.app/Contents/MacOS/Qlink" -verify_arch arm64 x86_64'
    require(check in mac and mac.index(check) < mac.index("hdiutil create"), "Check both Mach-O slices before packaging")


def verify_nginx_templates():
    blocks = []
    for path, count in NGINX.items():
        src = read(path)
        if path.endswith("setup-aliyun.sh"):
            require(r"/downloads/(.*)\$ " in src and r"\$1? redirect;" in src, f"{path} shell expansion")
            src = src.replace(r"\$", "$")
        matches = re.findall(r"location\s+\^~\s+/downloads/\s*\{([^{}]*)\}", src)
        require(len(matches) == count, f"{path} expected {count} download redirects")
        for body in matches:
            require(body.strip() == RULE, f"{path} download path must be a direct unconditional 302")
            blocks.append("location ^~ /downloads/ {\n" + body + "}\n")
    require(LATEST + "{re.legacy.1} 302" in read("deploy/Caddyfile"), "Caddy legacy redirect missing")
    return blocks


def exercise_nginx(executable, blocks):
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    with tempfile.TemporaryDirectory(prefix="qlink-redirect-") as tmp:
        work = Path(tmp)
        (work / "logs").mkdir()
        (work / "temp").mkdir()  # Root for the Windows build’s default HTTP temp paths.
        with socket.socket() as candidate:
            candidate.bind(("127.0.0.1", 0))
            port = candidate.getsockname()[1]
        servers = []
        for i, block in enumerate(blocks):
            servers.append(f"server {{ listen 127.0.0.1:{port}; server_name qlink-{i}.test;\n"
                           + block + "\nlocation / { return 404; }\n}\n")
        conf = ("worker_processes 1;\npid logs/redirect.pid;\nevents {worker_connections 128;}\n"
                "http {\naccess_log off;\n" + "".join(servers) + "}\n")
        (work / "redirect.conf").write_text(conf, encoding="utf-8")
        cmd = [str(executable.resolve()), "-p", work.as_posix() + "/", "-c", "redirect.conf"]
        check = subprocess.run(cmd + ["-t"], cwd=tmp, capture_output=True, timeout=8, creationflags=flags)
        require(check.returncode == 0, "nginx -t failed " + check.stderr.decode(errors="replace"))
        process = subprocess.Popen(cmd + ["-g", "daemon off;"], cwd=tmp, creationflags=flags)
        try:
            for _ in range(100):
                if (work / "logs/redirect.pid").is_file():
                    try:
                        with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                            break
                    except OSError:
                        pass
                time.sleep(0.05)
            else:
                raise RuntimeError("isolated nginx did not start")
            cases = [
                ("GET", "", ""),
                ("GET", "Qlink_2.4.0_x64-setup.exe?ignored=1", "Qlink_2.4.0_x64-setup.exe"),
                ("HEAD", "Qlink-iOS-2.4.0.ipa", "Qlink-iOS-2.4.0.ipa"),
                ("GET", "altstore-source.json", "altstore-source.json"),
            ]
            for i in range(len(blocks)):
                for method, path, result in cases:
                    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
                    try:
                        conn.request(method, "/downloads/" + path, headers={"Host": f"qlink-{i}.test"})
                        response = conn.getresponse()
                        require(response.status == 302, f"expected 302, got {response.status}")
                        require(response.getheader("Location") == LATEST + result, "unexpected Location header")
                        require(len(response.read(1024)) < 1024, "unexpected response body")
                    finally:
                        conn.close()
            print(f"Verified {len(blocks) * len(cases)} loopback redirects")
        finally:
            if (work / "logs/redirect.pid").is_file():
                subprocess.run(cmd + ["-s", "quit"], cwd=tmp, timeout=5, creationflags=flags)
            try:
                process.wait(timeout=6)
            except subprocess.TimeoutExpired:
                process.terminate()
                process.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--nginx", type=Path)
    args = parser.parse_args()
    verify_clients()
    verify_builds()
    blocks = verify_nginx_templates()
    print(f"Checked official update sources, release build guards and {len(blocks)} Nginx locations")
    if args.nginx:
        exercise_nginx(args.nginx, blocks)


if __name__ == "__main__":
    main()
