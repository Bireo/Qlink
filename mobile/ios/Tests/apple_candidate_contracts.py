"""Run with python -B on a Swift host. No project/package builds, signing, installs or network.

The production Swift definitions are extracted verbatim. This tests pure behavior and syntax,
not AVFoundation SDK typechecking, UI behavior, network speed or physical display output.
"""
from pathlib import Path
import argparse
import os
import shutil
import subprocess
import tempfile


def main():
    cli = argparse.ArgumentParser()
    cli.add_argument("--emit-only", type=Path, help="write the extracted Swift fixture without executing it")
    args = cli.parse_args()
    root = Path(__file__).resolve().parents[1]
    src = root / "QlinkViewer"
    swiftc = shutil.which("swiftc")
    if not swiftc and args.emit_only is None:
        raise SystemExit("swiftc unavailable; not a passing test")
    files = sorted(str(f) for f in src.rglob("*.swift"))
    if args.emit_only is None:
        subprocess.run([swiftc, "-frontend", "-parse", *files], check=True)
        print(f"parsed {len(files)} production Swift sources")
    s = (src / "QlinkBridge.swift").read_text(encoding="utf-8")
    # Only Apple-independent production declarations; a mock owner has no transport or secrets.
    def block(start, end):
        return s[s.index(start):s.index(end)]
    source = "import Foundation\n#if canImport(CoreGraphics)\nimport CoreGraphics\n#endif\n" + block("struct RemoteDirEntry:", "struct RemoteDisplayInfo:")
    source += block("struct RemoteDisplayInfo:", "struct StunProbeResult:")
    display_source = (src / "H264DisplayLayerView.swift").read_text(encoding="utf-8")
    source += display_source[display_source.index("struct SubmittedVideoReceipt:"):display_source.index("/// Zero-copy Apple VideoToolbox")]
    source += block("private struct RendererCadence", "/// Thread-safe holder for high-frequency")
    # Separate UI contract: source wiring only; do not count these as real rotations.
    workspace = (src / "Remote/RemoteWorkspaceShell.swift").read_text(encoding="utf-8")
    def function(name):
        a = workspace.index("    private func " + name + "(")
        return workspace[a:workspace.index("\n    }\n", a)]
    entry = function("handleShellAppear")
    manual = function("toggleOrientation")
    resume = function("handleFirstVideoFrameChange")
    rotation_contracts = {
        "entry does not request rotation": "setLandscape(" not in entry and "preferredSessionLandscape" not in entry,
        "entry observes actual orientation": "isCurrentWindowLandscape()" in entry and "store.isLandscape = actualLand" in entry,
        "manual rotation remains explicit": "setLandscape(" in manual and "let nextLand = !QlinkOrientationManager.isCurrentWindowLandscape()" in manual,
        "snapshot rotation only in resume": 0 <= resume.find("if store.backgroundSuspendState == .autoResuming")
            < resume.find("if let snap = store.sessionSnapshot")
            < resume.find("if !QlinkOrientationManager.isPad && snap.isLandscape !=")
            < resume.find("setLandscape(snap.isLandscape)"),
    }
    for name, passed in rotation_contracts.items():
        if not passed:
            raise AssertionError(name)
    print("4/4 orientation wiring checks (not an iPhone or iPad rotation test)")
    overlay = (src / "LiquidGlass.swift").read_text(encoding="utf-8")
    assert "WaitingStatusGeometry.centerShift(trailingReserve: videoTrailPad," in workspace
    assert "statusCenterShift: statusCenterShift," in workspace
    assert "let dx = index < 3 ? shift.width : 0" in overlay
    assert "let dy = index < 3 ? shift.height : 0" in overlay
    h = overlay.index("enum WaitingStatusGeometry {")
    source += overlay[h:overlay.index("/// Exact Image-2 pure-black connecting overlay", h)]
    geom = overlay.index("    private enum StatusGeometry")
    source += overlay[geom:overlay.index("    private struct StatusLayout: Layout", geom)]
    source += """
@MainActor final class QlinkBridge {}
@MainActor private func run() throws {
    var n = 0
    func check(_ ok: Bool, _ name: String) {
        precondition(ok, name)
        n += 1
    }
    let a = NSObject(), b = NSObject()
    var rates = RendererCadence()
    func observed(_ owner: NSObject, _ count: Int?, _ t: TimeInterval) -> Float? {
        rates.observe(layer: ObjectIdentifier(owner), count: count, at: t)
    }
    check(observed(a, 200, 1) == nil, "warmup")
    check(observed(a, 260, 1.5) == 120, "delta FPS")
    check(observed(a, 260, 2) == 0, "measured zero")
    check(observed(b, 260, 2.5) == nil, "layer replacement")
    check(observed(b, 1, 3) == nil, "counter reset")
    check(observed(b, 16, 3.5) == 30, "new layer interval")
    check(observed(b, 108, 15) == nil, "background gap")
    check(observed(b, nil, 15.5) == nil, "missing metrics")
    check(observed(b, 110, 16) == nil, "warmup after unavailable")
    rates.reset()
    check(observed(b, 120, 17) == nil, "new session")
    var t = RemoteTelemetry()
    t.fps = 120; t.submittedFps = 90
    check(t.renderedFps == nil && t.displayFps == 0, "must not invent presentation")
    t.renderedFps = 0
    check(t.renderedFps == 0 && t.displayFps == 0, "measured zero not replaced")
    t.renderedFps = 60
    check(t.displayFps == 60, "measured rate")
    let owner = QlinkBridge()
    let one = DesktopCallbackTicket.make(owner)
    let u1 = UnsafeMutableRawPointer(bitPattern: one.id)!
    check(DesktopCallbackTicket.lookup(u1) === one, "live ticket")
    var deliveries = 0
    one.withMedia { _ in deliveries += 1 }
    check(deliveries == 0, "no early media")
    one.transition(up: true) {}
    one.withMedia { _ in deliveries += 1 }
    check(deliveries == 1, "media admitted")
    one.revoke()
    check(DesktopCallbackTicket.lookup(u1) == nil, "late callback cannot dereference old owner")
    one.withMedia { _ in deliveries += 1 }
    check(deliveries == 1, "already-looked-up revoked ticket cannot deliver")
    let two = DesktopCallbackTicket.make(owner)
    check(two.id != one.id, "no identity reuse")
    two.transition(up: true) {}
    two.withMedia { _ in deliveries += 1 }
    check(deliveries == 2, "replacement untouched")
    var resets = 0
    two.transition(up: false) { resets += 1 }
    two.transition(up: false) { resets += 1 }
    check(resets == 1, "media reset once per established transport")
    two.withMedia { _ in deliveries += 1 }
    check(deliveries == 2, "no media after terminal boundary")
    two.revoke()
    let fakeHandle = OpaquePointer(bitPattern: 0x1234)!
    let mediaTicket = DesktopCallbackTicket.make(owner, mediaHandle: fakeHandle)
    let firstLane = mediaTicket.transition(up: true, makeLane: { handle in
        DesktopMediaLane(handle: handle, connectionEpoch: 10, transportAttempt: 1)
    }, resetIfNeeded: {})!
    var mediaCalls = 0
    firstLane.withHandle { handle, epoch, attempt in
        check(handle == fakeHandle && epoch == 10 && attempt == 1, "captured native lane")
        mediaCalls += 1
    }
    mediaTicket.withMediaLane { _, lane in check(lane === firstLane, "media admission captures exact lane") }
    mediaTicket.transition(up: false) { check(!firstLane.isActive, "old lane revoked before reset") }
    firstLane.withHandle { _, _, _ in mediaCalls += 1 }
    check(mediaCalls == 1, "old decode feedback cannot touch new native tracker")
    let secondLane = mediaTicket.transition(up: true, makeLane: { handle in
        DesktopMediaLane(handle: handle, connectionEpoch: 10, transportAttempt: 2)
    }, resetIfNeeded: {})!
    secondLane.withHandle { _, epoch, attempt in
        check(epoch == 10 && attempt == 2, "retry has new scoped native attempt")
        mediaCalls += 1
    }
    check(secondLane !== firstLane && mediaCalls == 2, "separate retry lane survives")
    mediaTicket.revoke()
    secondLane.withHandle { _, _, _ in mediaCalls += 1 }
    check(!secondLane.isActive && mediaCalls == 2, "desktop replacement revokes captured handle")
    let unknownLane = DesktopMediaLane(handle: fakeHandle, connectionEpoch: 0, transportAttempt: 0)
    unknownLane.withHandle { _, _, _ in mediaCalls += 1 }
    check(unknownLane.isActive && mediaCalls == 2, "unmeasured native stamp cannot record or command")
    unknownLane.revoke()
    let oldToolScope = ToolAccountScope(), newToolScope = ToolAccountScope()
    check(oldToolScope.isActive && newToolScope.isActive, "tool account active initially")
    check(oldToolScope.nativeGeneration == nil && oldToolScope.bind(0), "initial native generation zero is valid")
    let oldReceipt = ToolRequestReceipt(scope: oldToolScope, nativeGenerationAtCapture: oldToolScope.nativeGeneration)
    check(oldReceipt.nativeGenerationAtCapture == 0, "old action captures original native zero")
    check(oldToolScope.bind(0) && !oldToolScope.bind(1), "one account scope cannot be rebound to new generation")
    check(!newToolScope.bind(UInt64.max) && newToolScope.nativeGeneration == nil, "null sentinel cannot authorize")
    let pendingReceipt = ToolRequestReceipt(scope: newToolScope, nativeGenerationAtCapture: nil)
    oldToolScope.revoke()
    check(!oldToolScope.isActive && newToolScope.isActive, "logout revokes old queued tools only")
    check(!oldReceipt.scope.bind(1) && oldReceipt.scope.nativeGeneration == nil, "late old worker may not rebind after logout")
    check(pendingReceipt.scope.bind(1) && pendingReceipt.scope.nativeGeneration == 1, "same unbound new account receipt resolves after barrier")
    check(pendingReceipt.scope !== oldReceipt.scope && oldReceipt.nativeGenerationAtCapture == 0, "old action remains tied to its account")
    check(!pendingReceipt.scope.bind(2), "new account cannot silently consume future generation")
    let oldPort = PortForwardEntry(localPort: 18080, remoteHost: "fixture", remotePort: 8080, summary: "old", toolsGeneration: 0)
    let newPort = PortForwardEntry(localPort: 18080, remoteHost: "fixture", remotePort: 8080, summary: "new", toolsGeneration: 1)
    let legacyPort = PortForwardEntry(localPort: 18080, remoteHost: "fixture", remotePort: 8080, summary: "unknown", toolsGeneration: nil)
    check(oldPort.id == newPort.id && oldPort.operationID != newPort.operationID && oldPort.toolsGeneration != newPort.toolsGeneration, "reused port number is not original row identity")
    check(legacyPort.toolsGeneration == nil, "legacy unknown port generation stays unknown")
    var row = FileTransferProgress(direction: "download", name: "fixture", remotePath: "/x", localPath: "/tmp/x", doneBytes: 0, totalBytes: 10, speedBps: 0, resumedFrom: 0, state: "running")
    check(row.toolsGeneration == nil, "optimistic progress cannot pause native before receipt")
    row.toolsGeneration = 0
    check(row.toolsGeneration == 0 && row.toolsGeneration != pendingReceipt.scope.nativeGeneration, "old progress zero is valid but not new-account control")
    var fence = DesktopEventFence()
    func event(_ ep: UInt64, _ attempt: UInt64, _ phase: String, _ sid: String) -> [String: Any] {
        ["connection_epoch": NSNumber(value: ep), "transport_attempt": NSNumber(value: attempt),
         "phase": phase, "session_id": sid]
    }
    let current = event(7, 1, "connected", "X")
    check(!fence.accepts(current), "unbound desktop")
    fence.update(DesktopEventFence.Stamp(current)!)
    check(!fence.accepts(current), "FFI not yet bound")
    fence.bind(7)
    check(fence.accepts(current), "matching early desktop event retained")
    check(!fence.accepts(event(6, 1, "connected", "X")), "old request ignored")
    check(!fence.accepts(event(7, 1, "connected", "Y")), "old session ignored")
    check(fence.update(DesktopEventFence.Stamp(event(7, 1, "closed", "X"))!), "accept current transport closing")
    check(fence.isClosed && !fence.accepts(current), "closed desktop")
    check(!fence.update(DesktopEventFence.Stamp(current)!), "reject late lifecycle")
    check(!fence.accepts(current), "late connected cannot reopen closed attempt")
    let later = event(7, 2, "connected", "Y")
    check(fence.update(DesktopEventFence.Stamp(later)!), "accept new transport lifecycle")
    check(fence.accepts(later) && !fence.accepts(current) && !fence.isClosed, "new transport only")
    check(!fence.update(DesktopEventFence.Stamp(event(7, 1, "closed", "X"))!) && !fence.isClosed, "old attempt cannot cancel active transport")
    check(!fence.update(DesktopEventFence.Stamp(event(8, 5, "closed", "Z"))!) && !fence.isClosed, "different request cannot spoof closure")
    var earlyFence = DesktopEventFence()
    check(earlyFence.update(DesktopEventFence.Stamp(event(7, 1, "closed", "X"))!) && !earlyFence.isClosed, "unbound closure cannot change visible attempt")
    earlyFence.bind(8)
    check(!earlyFence.isClosed, "old closure discarded on native epoch binding")
    var matchingFence = DesktopEventFence()
    check(matchingFence.update(DesktopEventFence.Stamp(event(7, 1, "closed", "X"))!) && !matchingFence.isClosed, "early current closure held pending bind")
    matchingFence.bind(7)
    check(matchingFence.isClosed, "bound current closure owns backoff interval")
    var ptyFence = PtyEventFence()
    func ptyEvent(_ ticket: UInt64?, _ epoch: UInt64, sid: String = "ios-main") -> [String: Any] {
        var obj: [String: Any] = ["session_id": sid, "pty_epoch": NSNumber(value: epoch)]
        if let ticket { obj["request_ticket"] = NSNumber(value: ticket) }
        return obj
    }
    ptyFence.begin(ticket: 11, sessionId: "ios-main")
    check(!ptyFence.accepts(kind: "pty_ready", event: ptyEvent(11, 1)), "PTY cannot become ready before opening")
    check(!ptyFence.accepts(kind: "pty_opening", event: ptyEvent(nil, 1)), "missing caller ticket")
    check(!ptyFence.accepts(kind: "pty_opening", event: ptyEvent(0, 1)), "legacy caller ticket not associated with active request")
    check(ptyFence.accepts(kind: "pty_opening", event: ptyEvent(11, 1)), "original opening")
    check(ptyFence.accepts(kind: "pty_ready", event: ptyEvent(11, 1)), "original ready")
    // New target deliberately reuses the same Host session id, as normal mobile UI does.
    ptyFence.begin(ticket: 12, sessionId: "ios-main")
    check(!ptyFence.accepts(kind: "pty_opening", event: ptyEvent(11, 8)), "high-epoch old queued opening cannot bind new target")
    check(!ptyFence.accepts(kind: "pty_ready", event: ptyEvent(11, 1)), "old queued ready cannot revive target")
    check(!ptyFence.accepts(kind: "pty_output", event: ptyEvent(11, 1)), "old output cannot enter new target view")
    check(!ptyFence.accepts(kind: "pty_error", event: ptyEvent(11, 1)), "old error cannot close new target")
    check(!ptyFence.accepts(kind: "pty_opening", event: ptyEvent(12, 2, sid: "wrong")), "session id preserved and checked")
    check(!ptyFence.accepts(kind: "pty_opening", event: ptyEvent(12, 1)), "native current epoch monotonic")
    check(ptyFence.accepts(kind: "pty_opening", event: ptyEvent(12, 2)), "new target native open")
    check(!ptyFence.accepts(kind: "pty_opening", event: ptyEvent(12, 3)), "duplicate opening cannot reset active state")
    check(!ptyFence.accepts(kind: "pty_ready", event: ptyEvent(12, 3)), "new ticket with wrong native epoch")
    check(ptyFence.accepts(kind: "pty_output", event: ptyEvent(12, 2)), "only exact ticket sid epoch delivers output")
    check(ptyFence.accepts(kind: "pty_exit", event: ptyEvent(12, 2)), "exact exit accepted")
    check(!ptyFence.accepts(kind: "pty_ready", event: ptyEvent(12, 2)) && ptyFence.requestTicket == 0, "exit invalidates old event delivery")
    ptyFence.begin(ticket: 13, sessionId: "ios-main")
    check(ptyFence.accepts(kind: "pty_opening", event: ptyEvent(13, 3)), "next terminal")
    check(ptyFence.accepts(kind: "pty_error", event: ptyEvent(13, 3)), "exact error accepted")
    check(!ptyFence.accepts(kind: "pty_output", event: ptyEvent(13, 3)), "late output after error rejected")
    ptyFence.begin(ticket: 14, sessionId: "ios-main")
    ptyFence.invalidate()
    check(!ptyFence.accepts(kind: "pty_opening", event: ptyEvent(14, 4)), "explicit close rejects queued opening")
    ptyFence.begin(ticket: 15, sessionId: "ios-main")
    check(!ptyFence.accepts(kind: "pty_opening", event: ptyEvent(14, 100)), "explicit close then another target fences stale high epoch")
    check(ptyFence.accepts(kind: "pty_opening", event: ptyEvent(15, 4)), "stale opening never raises current native highwater")
    check(ptyFence.accepts(kind: "pty_ready", event: ptyEvent(15, 4)), "replacement terminal remains usable")
    let ownerA = UUID(), ownerB = UUID()
    let viewA = PtyViewIdentity(targetId: "A", sessionId: "ios-main", owner: ownerA, requestTicket: 11)
    let viewB = PtyViewIdentity(targetId: "A", sessionId: "ios-main", owner: ownerB, requestTicket: 12)
    check(viewA.matches(targetId: "A", sessionId: "ios-main", owner: ownerA, requestTicket: 11), "exact terminal sheet owner")
    check(!viewB.matches(targetId: "A", sessionId: "ios-main", owner: ownerA, requestTicket: 11), "old same-target window cannot close replacement")
    check(!viewB.matches(targetId: "A", sessionId: "ios-main", owner: ownerA, requestTicket: nil), "old pending same-target window cannot read or close")
    check(!viewB.matches(targetId: "A", sessionId: "ios-main", owner: ownerB, requestTicket: 11), "old same-owner async ticket rejected")
    check(!viewB.matches(targetId: "B", sessionId: "ios-main", owner: ownerB, requestTicket: 12), "different target cannot command")
    check(viewB.matches(targetId: "A", sessionId: "ios-main", owner: ownerB, requestTicket: 12), "new owner can still command")
    let display = RemoteDisplayInfo(index: 2, device_name: "synthetic", friendly_name: "Fixture",
        width: 1920, height: 1080, refresh_hz: 144, scale_pct: 100, is_primary: true,
        is_virtual: false, native_width: 1920, native_height: 1080)
    let receiptAt = Date(timeIntervalSince1970: 123)
    var report: [String: Any] = ["auth_accepted": true,
        "host_reported_active_width": NSNumber(value: 2560), "host_reported_active_height": NSNumber(value: 1440),
        "host_reported_active_display": NSNumber(value: 2), "host_reported_encoder_name": "GPU Spatial SR"]
    func readHost() -> HostResolutionReceipt? { HostResolutionReceipt.read(report, displays: [display], observedAt: receiptAt) }
    check(readHost()?.width == 2560 && readHost()?.height == 1440 && readHost()?.displayIndex == 2, "complete raw host receipt")
    check(readHost()?.encoderName == "GPU Spatial SR" && readHost()?.observedAt == receiptAt, "raw encoder label and event time")
    let submitted = SubmittedVideoReceipt(submittedAt: receiptAt.addingTimeInterval(1), width: 2560, height: 1440)
    check(submitted.width == readHost()?.width && submitted.height == readHost()?.height, "transport and sample dimensions explicit")
    report["host_reported_active_width"] = nil
    report["active_width"] = NSNumber(value: 2560)
    check(readHost() == nil, "cached telemetry cannot substitute raw receipt")
    report["host_reported_active_width"] = NSNumber(value: 0)
    check(readHost() == nil, "unknown raw width")
    report["host_reported_active_width"] = NSNumber(value: -1)
    check(readHost() == nil, "negative raw width cannot wrap")
    report["host_reported_active_width"] = NSNumber(value: 2560.5)
    check(readHost() == nil, "fractional raw width rejected")
    report["host_reported_active_width"] = NSNumber(value: 2560)
    report["host_reported_encoder_name"] = ""
    report["encoder_name"] = "cached SR"
    check(readHost() == nil, "missing actual encoder not filled from cache")
    report["host_reported_encoder_name"] = "GPU Spatial SR"
    report["host_reported_active_display"] = NSNumber(value: 9)
    check(readHost() == nil, "guessed active display rejected")
    report["host_reported_active_display"] = NSNumber(value: 2)
    check(HostResolutionReceipt.read(report, displays: [display, display], observedAt: receiptAt) == nil, "ambiguous duplicate display id rejected")
    report["auth_accepted"] = false
    check(readHost() == nil, "unaccepted host metadata is not a resolution receipt")
    var challengeEvent: [String: Any] = ["connection_epoch": 7, "transport_attempt": 2, "challenge_generation": 3]
    let initialChallenge = AssistChallengeReceipt.read(challengeEvent)
    check(initialChallenge?.connectionEpoch == 7 && initialChallenge?.transportAttempt == 2 && initialChallenge?.challengeGeneration == 3, "exact challenge receipt")
    challengeEvent["challenge_generation"] = 4
    check(AssistChallengeReceipt.read(challengeEvent) != initialChallenge, "new challenge invalidates old prompt")
    challengeEvent["challenge_generation"] = nil
    check(AssistChallengeReceipt.read(challengeEvent) == nil, "missing native challenge cannot permit scoped submit")
    challengeEvent["challenge_generation"] = 0
    check(AssistChallengeReceipt.read(challengeEvent) == nil, "zero challenge invalid")
    challengeEvent["challenge_generation"] = NSNumber(value: 3.5)
    check(AssistChallengeReceipt.read(challengeEvent) == nil, "fractional challenge rejected")
    let decoder = JSONDecoder()
    func parse(_ json: String) -> RemoteDirPage? {
        try? decoder.decode(RemoteDirPage.self, from: Data(json.utf8))
    }
    check(parse("{}") == nil, "missing entries are not an empty directory")
    check(parse(#"{"path":"/","entries":"invalid"}"#) == nil, "bad directory type")
    check(parse(#"{"path":"/","entries":[]}"#)?.entries.isEmpty == true, "valid empty")
    check(parse(#"{"path":"/","entries":[],"error_kind":"permission_denied","error":"denied"}"#)?.error_kind == "permission_denied", "preserves denial")
    print("passed", n, "production-code assertions")
}
private func checkConnectingGeometry() {
    var cases = 0
    let heights: [CGFloat] = [88, 160, 270, 340, 665, 760, 1000]
    let labels: [CGFloat] = [16, 32, 80]
    for canvas in heights {
        for text in labels {
            for failed in [false, true] {
                let icon: CGFloat = failed ? 44 : 34, indicator: CGFloat = failed ? 0 : 17, footer: CGFloat = failed ? 90 : 40
                let s = [icon, text, indicator, footer].map { CGSize(width: 146, height: $0) }
                let minimum = StatusGeometry.minimumHeight(s)
                precondition(minimum == icon + 14 + text + indicator + 8 + footer)
                let bounds = CGRect(x: 13, y: 31, width: 320, height: max(canvas, minimum))
                let y = StatusGeometry.tops(in: bounds, sizes: s)
                precondition(y.count == 4 && y[0] >= bounds.minY && y[3] + footer <= bounds.maxY)
                precondition(y[0] + icon + 14 == y[1] && y[1] + text == y[2] && y[2] + indicator + 8 <= y[3])
                let centered = bounds.midY - text / 2
                if centered - icon - 14 >= bounds.minY && centered + text + indicator + 8 + footer <= bounds.maxY {
                    precondition(y[1] + text / 2 == bounds.midY, "text must be at the safe stage midpoint")
                }
                if bounds.maxY - footer - 72 >= y[2] + indicator + 8 {
                    precondition(y[3] == bounds.maxY - footer - 72, "retain existing spacious bottom margin")
                }
                cases += 1
            }
        }
    }
    precondition(cases == 42)
    print("42/42 synthetic production geometry cases (not rendered screenshots)")
    var waits = 0
    // The oracle is the full safe rectangle, computed without using any toolbar values.
    for pad in [false, true] {
        for landscape in [false, true] {
            for expanded in [false, true] {
                for notchSafe in [CGFloat.zero, CGFloat(24)] {
                    let width: CGFloat = pad ? (landscape ? 1024 : 768) : (landscape ? 844 : 390)
                    let height: CGFloat = pad ? (landscape ? 768 : 1024) : (landscape ? 390 : 844)
                    let lead: CGFloat = landscape ? notchSafe : 0, top: CGFloat = landscape ? 0 : 48
                    let trail: CGFloat = landscape ? notchSafe : 0, bottom: CGFloat = 20
                    let reserveX: CGFloat = landscape && expanded ? (pad ? 58 : 48) + trail : 0
                    let reserveY: CGFloat = !landscape && expanded ? (pad ? 52 : 44) + bottom : 0
                    let bounds = CGRect(x: lead, y: top, width: width - lead - max(trail, reserveX),
                                        height: height - top - max(bottom, reserveY))
                    let s = [34, 18, 17, 40].map { CGSize(width: 146, height: CGFloat($0)) }
                    let tops = StatusGeometry.tops(in: bounds, sizes: s)
                    let request = WaitingStatusGeometry.centerShift(trailingReserve: reserveX, bottomReserve: reserveY,
                                                                   safeTrailing: trail, safeBottom: bottom)
                    let shift = StatusGeometry.visualShift(requested: request, tops: tops, sizes: s)
                    precondition(bounds.midX + shift.width == (width + lead - trail) / 2)
                    precondition(tops[1] + s[1].height / 2 + shift.height == (height + top - bottom) / 2)
                    precondition(tops[2] + shift.height + s[2].height + 8 <= tops[3])
                    waits += 1
                }
            }
        }
    }
    let s = [44, 48, 0, 90].map { CGSize(width: 146, height: CGFloat($0)) }
    let tiny = CGRect(x: 0, y: 0, width: 260, height: StatusGeometry.minimumHeight(s))
    let tinyTops = StatusGeometry.tops(in: tiny, sizes: s)
    precondition(StatusGeometry.visualShift(requested: CGSize(width: 0, height: 26),
                                            tops: tinyTops, sizes: s).height == 0)
    precondition(waits == 16)
    print("17/17 synthetic hidden-chrome status geometry cases; no live presentation")
}
@main private struct Entry {
    @MainActor static func main() throws { try run(); checkConnectingGeometry() }
}
"""
    if args.emit_only is not None:
        args.emit_only.write_text(source, encoding="utf-8")
        print("Wrote standalone Swift fixture; no Swift assertions executed")
        return
    with tempfile.TemporaryDirectory(prefix="qlink-apple-") as tmp:
        inp = Path(tmp) / "ContractSuite.swift"
        out = Path(tmp) / ("run.exe" if os.name == "nt" else "run")
        inp.write_text(source, encoding="utf-8")
        subprocess.run([swiftc, "-swift-version", "5", "-parse-as-library", str(inp),
                        "-module-cache-path", str(Path(tmp) / "cache"), "-o", str(out)], check=True)
        subprocess.run([str(out)], check=True)


if __name__ == "__main__":
    main()
