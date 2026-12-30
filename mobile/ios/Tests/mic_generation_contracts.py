"""Swift-only mic transport/generation fixture. No AVFoundation, real mic or remote Host."""
from pathlib import Path
import argparse
import os
import shutil
import subprocess
import tempfile


def main():
    cli = argparse.ArgumentParser()
    cli.add_argument("--emit-only", type=Path, help="write exact extracted Swift fixture; do not execute it")
    cli.add_argument("--static-only", action="store_true", help="verify production wiring without a Swift toolchain")
    args = cli.parse_args()
    root = Path(__file__).resolve().parents[3]
    bridge_path = root / "mobile/ios/QlinkViewer/QlinkBridge.swift"
    s = bridge_path.read_text(encoding="utf-8")

    def section(first, last):
        begin = s.index(first)
        return s[begin:s.index(last, begin + len(first))]

    tap = section("nonisolated private static func installMicTap", "func sendMouseAbs")
    enable = section("func setMicCaptureEnabled(", "private func failMicRequest")
    start = section("private func startMicEngineInternal", "nonisolated private static func installMicTap")
    direct = section("func sendMicPcm(", "func requestIdr()")
    disconnect = section("private func disconnectDesktop(", "    deinit {")
    connect = section("func connect(hubUrl:", "let cbs = QlinkCallbacks")
    deinit = s[s.rindex("    deinit {"):]
    receipt = section("final class DesktopMediaLane:", "/// C stores this opaque integer")
    chunker = section("private final class MicPcmChunker:", "/// Isolated high-frequency telemetry")
    header = (root / "mobile/ios/QlinkCore/qlink_mobile.h").read_bytes()
    canonical = (root / "crates/qlink-mobile-ffi/include/qlink_mobile.h").read_bytes()
    # The canonical header contract is byte-exact in the source checkout (Git may normalize CRLF).
    assertions = {
        "header mirrors canonical": header.replace(b"\r\n", b"\n") == canonical.replace(b"\r\n", b"\n"),
        "generation-aware ABI declared": b"qlink_client_set_mic_generation_for_transport" in header and
            b"qlink_client_send_mic_pcm_for_transport_generation" in header,
        "tap exclusively uses original receipt": "receipt: DesktopMicCaptureReceipt" in tap and
            "mediaCallbacks.rawHandle" not in tap and "guard receipt.isActive" in tap,
        "no legacy mic sender in production": "qlink_client_send_mic_pcm(" not in s and
            "qlink_client_send_mic_pcm_for_transport(" not in s,
        "tap uses generation-scoped native writer": "qlink_client_send_mic_pcm_for_transport_generation" in tap,
        "direct sender cannot bypass mic permission/receipt": all(k in direct for k in
            ["desiredMicEnabled", "micCaptureEngine != nil", "receipt.isActive",
             "qlink_client_send_mic_pcm_for_transport_generation"]) and "let h = handle" not in direct,
        "original lane reserved before requesting permission": enable.index("lane.reserveMicCapture") < enable.index("requestRecordPermission") and
            "self.micCaptureReceipt === receipt" in enable,
        "native enable is a mandatory synchronous gate before tap": start.index("guard receipt.activate()") < start.index("Self.installMicTap"),
        "explicit disable precedes tap removal": enable.index("micCaptureReceipt?.revoke()") < enable.index("eng.inputNode.removeTap"),
        "connect replacement revokes original generation before old ticket": connect.index("setMicCaptureEnabled(false") < connect.index("desktopTicket?.revoke()"),
        "disconnect revokes original generation before old ticket": disconnect.index("setMicCaptureEnabled(false") < disconnect.index("desktopTicket?.revoke()"),
        "destroy revokes original generation before old ticket and native handle": deinit.index("micCaptureReceipt?.revoke()") < deinit.index("desktopTicket?.revoke()") < deinit.index("qlink_client_destroy(h)"),
        "transport boundary local retirement avoids native callback reentry": "activeMicGeneration = nil\n        nativeMicEnabled = false\n        micGenerationControl = nil\n        handle = nil" in receipt,
        "local mic generation rejects old caller and requires enabled native gate": "activeMicGeneration == generation" in receipt and "nativeMicEnabled else" in receipt,
        "native stale invalidates receipt, failed fragments discarded": "if result == 1, revoke() { onNativeStale?(self) }" in receipt and
            "self.micCaptureReceipt === stale" in enable and "guard accepted else" in chunker and "pending.removeAll(keepingCapacity: true)" in chunker,
        "stale enabled state cannot silently re-enable on replacement transport": "if enabled, desiredMicEnabled" in enable and
            "if micCaptureReceipt?.isActive == true { return }" in enable and
            "setMicCaptureEnabled(false, deactivateOnStop: false, notifyIfActive: true)\n            return" in enable,
    }
    for title, ok in assertions.items():
        if not ok:
            raise AssertionError(title)
    print(f"PASS {len(assertions)} mic source/wiring assertions; no microphone/Host activity")
    if args.static_only:
        return

    source = "import Foundation\n" + section("typealias ScopedMicGenerationControl", "/// C stores this opaque integer") + chunker
    source += r'''
private final class StaleCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var value = 0
    func increment() { lock.lock(); value += 1; lock.unlock() }
    var count: Int { lock.lock(); defer { lock.unlock() }; return value }
}
private final class Fixture: @unchecked Sendable {
    struct Gate: Equatable {
        let handle: UInt
        let epoch: UInt64
        let attempt: UInt64
        let generation: UInt64
        let enabled: Bool
    }
    struct Packet: Equatable {
        let gate: Gate
        let pcm: [Int16]
    }
    private let lock = NSLock()
    private var gates: [Gate] = []
    private var packets: [Packet] = []
    private var gateResult: Int32 = 0
    private var packetResult: Int32 = 0
    func setGateResult(_ rc: Int32) { lock.lock(); gateResult = rc; lock.unlock() }
    func setPacketResult(_ rc: Int32) { lock.lock(); packetResult = rc; lock.unlock() }
    var gateEvents: [Gate] { lock.lock(); defer { lock.unlock() }; return gates }
    var micPackets: [Packet] { lock.lock(); defer { lock.unlock() }; return packets }
    func control(_ h: OpaquePointer, _ e: UInt64, _ a: UInt64, _ g: UInt64, _ on: Bool) -> Int32 {
        lock.lock(); defer { lock.unlock() }
        gates.append(Gate(handle: UInt(bitPattern: h), epoch: e, attempt: a, generation: g, enabled: on))
        return gateResult
    }
    func write(_ h: OpaquePointer, _ p: UnsafePointer<Int16>, _ n: Int, _ e: UInt64, _ a: UInt64, _ g: UInt64) -> Int32 {
        lock.lock(); defer { lock.unlock() }
        if packetResult == 0 {
            packets.append(Packet(gate: Gate(handle: UInt(bitPattern: h), epoch: e, attempt: a, generation: g, enabled: true),
                                  pcm: Array(UnsafeBufferPointer(start: p, count: n))))
        }
        return packetResult
    }
}
@main private struct Entry {
    static func main() {
        var n = 0
        func check(_ ok: Bool, _ label: String) { precondition(ok, label); n += 1 }
        let fixture = Fixture()
        let handle = OpaquePointer(bitPattern: 0x5050)!
        let lane = DesktopMediaLane(handle: handle, connectionEpoch: 10, transportAttempt: 7)
        let first = lane.reserveMicCapture(control: fixture.control)!
        let firstGeneration = first.generation
        check(firstGeneration > 0, "nonzero local generation")
        check(fixture.gateEvents.isEmpty, "reservation before permission does not enable native capture")
        check(lane.reserveMicCapture(control: fixture.control) == nil, "cannot replace unretired generation")
        let tiny: [Int16] = [1,2]
        check(tiny.withUnsafeBufferPointer { first.send($0.baseAddress!, sampleCount: $0.count, using: fixture.write) } == false,
              "permission pending cannot send")
        check(first.activate(), "native activation accepted")
        check(first.activate() && fixture.gateEvents.count == 1, "activation idempotent")
        check(fixture.gateEvents[0] == Fixture.Gate(handle: 0x5050, epoch: 10, attempt: 7, generation: firstGeneration, enabled: true),
              "immutable captured scope")
        let chunker = MicPcmChunker(chunkFrames: 2, channels: 2)
        func push(_ samples: [Int16], _ chunker: MicPcmChunker, _ receipt: DesktopMicCaptureReceipt) {
            samples.withUnsafeBufferPointer {
                chunker.push(ptr: $0.baseAddress!, sampleCount: $0.count, receipt: receipt, using: fixture.write)
            }
        }
        push([1], chunker, first)
        check(fixture.micPackets.isEmpty, "partial chunk not sent")
        push([2,3,4,5,6], chunker, first)
        check(fixture.micPackets.count == 1 && fixture.micPackets[0].pcm == [1,2,3,4],
              "exact synthetic PCM framing")
        first.revoke()
        check(!first.isActive && fixture.gateEvents.last == Fixture.Gate(handle: 0x5050, epoch: 10, attempt: 7,
                                                                         generation: firstGeneration, enabled: false),
              "off synchronously disables exact native generation")
        let staleNotifications = StaleCounter()
        let second = lane.reserveMicCapture(control: fixture.control,
                                            onNativeStale: { _ in staleNotifications.increment() })!
        check(second.generation > firstGeneration && second.activate(), "same transport on creates newer generation")
        let gateCount = fixture.gateEvents.count
        first.revoke()
        push([7,8], chunker, first)
        check(fixture.gateEvents.count == gateCount && fixture.micPackets.count == 1 && second.isActive,
              "retained old tap and old stop cannot route to or disable new mic")
        let newChunker = MicPcmChunker(chunkFrames: 2, channels: 2)
        push([9,10,11,12], newChunker, second)
        check(fixture.micPackets.last?.pcm == [9,10,11,12]
              && fixture.micPackets.last?.gate.generation == second.generation,
              "new capture has no stale fragment")
        fixture.setPacketResult(-2)
        push([13], newChunker, second)
        push([14,15,16,17,18], newChunker, second)
        fixture.setPacketResult(0)
        push([21,22,23,24], newChunker, second)
        check(fixture.micPackets.last?.pcm == [21,22,23,24], "failed chunk discards buffered residual")
        fixture.setPacketResult(1)
        check(!tiny.withUnsafeBufferPointer { second.send($0.baseAddress!, sampleCount: $0.count, using: fixture.write) }
              && !second.isActive, "native stale response revokes old capture")
        _ = tiny.withUnsafeBufferPointer { second.send($0.baseAddress!, sampleCount: $0.count, using: fixture.write) }
        check(staleNotifications.count == 1, "native stale cleanup invoked once for original receipt")
        fixture.setPacketResult(0)
        let denied = lane.reserveMicCapture(control: fixture.control)!
        fixture.setGateResult(-3)
        check(!denied.activate() && !denied.isActive, "native gate failure never permits tap")
        fixture.setGateResult(0)
        let pending = lane.reserveMicCapture(control: fixture.control)!
        let beforeBoundary = fixture.gateEvents.count
        lane.revoke()
        check(!pending.isActive && !pending.activate() && fixture.gateEvents.count == beforeBoundary,
              "transport ended during permission cannot reopen or call native callback")
        let replacement = DesktopMediaLane(handle: handle, connectionEpoch: 10, transportAttempt: 8)
        let current = replacement.reserveMicCapture(control: fixture.control)!
        check(current.activate(), "fresh transport explicit enable")
        check(!tiny.withUnsafeBufferPointer { pending.send($0.baseAddress!, sampleCount: $0.count, using: fixture.write) },
              "late old permission/tap cannot lookup replacement handle even if same pointer")
        check(tiny.withUnsafeBufferPointer { current.send($0.baseAddress!, sampleCount: $0.count, using: fixture.write) }
              && fixture.micPackets.last?.gate.attempt == 8, "replacement owns only its original attempt")
        replacement.revoke()
        check(!current.isActive, "transport callback local revocation fences active tap")
        check(DesktopMediaLane(handle: handle, connectionEpoch: 0, transportAttempt: 1)
                  .reserveMicCapture(control: fixture.control) == nil, "unknown native epoch cannot reserve")
        // Deterministic in-flight handoff: stop serializes behind an already admitted native send;
        // afterwards, no old callback can reach the writer. No audio device is opened.
        let concurrent = DesktopMediaLane(handle: handle, connectionEpoch: 12, transportAttempt: 1)
        let owned = concurrent.reserveMicCapture(control: fixture.control)!
        check(owned.activate(), "concurrent fixture gate")
        let entered = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
        let sendDone = DispatchSemaphore(value: 0), stopStarted = DispatchSemaphore(value: 0)
        let stopDone = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {
            let local: [Int16] = [31,32]
            _ = local.withUnsafeBufferPointer {
                owned.send($0.baseAddress!, sampleCount: $0.count) { _,_,_,_,_,_ in
                    entered.signal()
                    precondition(release.wait(timeout: .now() + 5) == .success)
                    return 0
                }
            }
            sendDone.signal()
        }
        check(entered.wait(timeout: .now() + 5) == .success, "native send admitted")
        DispatchQueue.global().async {
            stopStarted.signal()
            owned.revoke()
            stopDone.signal()
        }
        check(stopStarted.wait(timeout: .now() + 5) == .success, "stop invoked concurrently")
        check(stopDone.wait(timeout: .now() + 0.05) == .timedOut, "stop waits for admitted native handoff")
        release.signal()
        check(sendDone.wait(timeout: .now() + 5) == .success && stopDone.wait(timeout: .now() + 5) == .success,
              "off completes after admitted handoff and native disable")
        check(!owned.isActive && !tiny.withUnsafeBufferPointer { owned.send($0.baseAddress!, sampleCount: $0.count, using: fixture.write) },
              "no late send after off returned")
        print("PASS", n, "extracted production Swift mic-generation assertions")
    }
}
'''
    if args.emit_only:
        args.emit_only.write_text(source, encoding="utf-8")
        print("Wrote exact Swift fixture; Swift assertions NOT executed")
        return

    swiftc = shutil.which("swiftc")
    if not swiftc:
        raise SystemExit("swiftc unavailable; Swift fixture NOT executed")
    with tempfile.TemporaryDirectory(prefix="qlink-mic-generation-") as tmp:
        inp = Path(tmp) / "MicGeneration.swift"
        out = Path(tmp) / ("run.exe" if os.name == "nt" else "run")
        inp.write_text(source, encoding="utf-8")
        subprocess.run([swiftc, "-swift-version", "5", "-parse-as-library", str(inp),
                        "-module-cache-path", str(Path(tmp) / "cache"), "-o", str(out)], check=True)
        subprocess.run([str(out)], check=True)


if __name__ == "__main__":
    main()
