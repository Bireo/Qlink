"""Apple Phase2 production-extracted media logic + wiring guard; no real host, screen or network.

Run python3 -B mobile/ios/Tests/apple_media_clock_contracts.py on a Swift host.
--emit-only emits the deterministic Swift fixture but does NOT count as a Swift test pass.
"""
from pathlib import Path
import argparse
import os
import shutil
import subprocess
import tempfile


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--emit-only", type=Path)
    args = ap.parse_args()
    root = Path(__file__).resolve().parents[3]
    mac = (root / "apps/macos/Sources/MacHostEngine.swift").read_text(encoding="utf-8")
    layer = (root / "mobile/ios/QlinkViewer/H264DisplayLayerView.swift").read_text(encoding="utf-8")
    host_logic = mac[mac.index("// Pure media contracts:"):mac.index("/// Hardware VideoToolbox real-time")]
    apple_logic = layer[layer.index("struct AppleRtpPresentationClock"):layer.index("/// Zero-copy Apple VideoToolbox")]
    checks = {
        "synthetic source frames use CMClock host time": "CMTime(seconds: CFAbsoluteTimeGetCurrent()" not in mac and
            "CMTime(seconds: now, preferredTimescale: 90_000)" not in mac and mac.count("pts: CMClockGetTime(CMClockGetHostTimeClock())") == 1 and
            "let now = CMClockGetTime(CMClockGetHostTimeClock())" in mac,
        "host clock continuous across replacement, relative RTP wire wraps": mac.count("MacHostMediaTimeline()") == 1 and
            "CMTime(value: Int64(receipt.pts90k), timescale: 90_000)" in mac and "receipt.rtp90k" in mac,
        "actual native admission is required for keyframe receipt": "guard rc == 1 else { return false }" in mac and
            "!receipt.forced || packet.independent" in mac and "keyframeGate.complete(receipt" in mac,
        "sync and asynchronous encode drop both fail receipt": "infoFlagsOut: &infoFlags" in mac and
            "status != noErr || infoFlags.contains(.frameDropped)" in mac and "!flags.contains(.frameDropped)" in mac and
            mac.count("packet: nil, capDelta10us: 0, encDelta10us: 0") == 2,
        "actual complete NAL and parameter sets decide independent frame": "classifier.observe(first:" in mac and
            "guard classifier.hasVcl" in mac and "required.isSubset(of: seen)" in mac and "nalUnitHeaderLengthOut: &headerLength" in mac and
            "contiguousLength == totalLength" in mac and "CMBlockBufferCopyDataBytes" in mac,
        "encoder generation invalidates before native callback drain": mac.index("keyframeGate.resetEncoder()", mac.index("private func tearDownLocked")) <
            mac.index("VTCompressionSessionCompleteFrames", mac.index("private func tearDownLocked")),
        "capture is armed before start await and revoked before stop await": mac.index("captureScope = scope", mac.index("func startOne")) <
            mac.index("try await candidate.startCapture()", mac.index("func startOne")) and
            "oldScope?.revoke()" in mac and "let previous = capturePipeline\n        capturePipeline = nil" in mac,
        "heavy encoder drain is deferred after logical capture revocation": "if let oldScope { encoder.revokeCapture(oldScope) }" in mac and
            "currentEncoder.releaseRevokedSession()" in mac and "if revoked { tearDownLocked() }" in mac,
        "video/audio source identity and real complete screen only": "self.stream === stream ? captureScope : nil" in mac and
            "guard status == .complete" in mac and "status != .idle, pixelScope === scope" in mac and
            "guard lastCapturedTicks.map({ ptsTicks > $0 })" in mac and "scope.withActive({ onAudioPcm(chunk, scope.hostMediaGeneration)" in mac,
        "static cached frame/keepalive require original source receipt": "self.pixelScope === scope" in mac and
            "encoder.encode(pixelBuffer: pb, pts: now, scope: scope)" in mac and "captureScope === scope" in mac,
        "old async recovery/config cannot update replaced scope": "captureRequests.accepts(recoveryExpected)" not in mac and
            "recoveryExpected.map { !captureRequests.accepts($0) }" in mac and
            "recoveryExpected: expected" in mac and mac.count("guard captureScope === scope else") >= 3,
        "only native-matched event starts new authorized host scope": "hostMediaFence.acceptStarted(sessionId: sid, eventGeneration: eventGeneration," in mac and
            mac.count("qlink_host_media_generation(h)") == 1 and "hostMediaGeneration: hostGeneration" in mac and
            'obj["host_media_view_allowed"]' in mac and "if nativeGeneration == 0" in mac and
            "hostMediaFence.end(sessionId: sid, generation: eventGeneration)" in mac,
        "every output uses its original host generation not latest legacy transport": "scope.hostMediaGeneration)" in mac and
            "qlink_host_push_video_nalu_v2_for_generation(" in mac and "data.count,\n                        receiptGeneration" in mac and
            "qlink_host_push_audio_pcm_for_generation(h, 48_000, 2, base, samples.count, receiptGeneration)" in mac and
            "qlink_host_push_video_nalu_v2(" not in mac and "qlink_host_push_audio_pcm(" not in mac,
        "scoped encoder control replaces unscoped callback without losing IDR": "cbs.on_encoder_config = nil" in mac and
            'type == "encoder_config"' in mac and 'obj["request_idr"]' in mac and
            "if reqIdr { pipeline.requestKeyframe(retriggerIfPending: true) }" in mac,
        "host media permission intersection and exact synchronized C declaration": 'obj["host_media_audio_allowed"]' in mac and
            "captureSystemAudio && hostMediaFence.audioAllowed" in mac and
            (root / "crates/qlink-mobile-ffi/include/qlink_mobile_host.h").read_bytes() ==
            (root / "mobile/ios/QlinkCore/qlink_mobile_host.h").read_bytes() and
            "qlink_host_push_audio_pcm_for_generation" in (root / "mobile/ios/QlinkCore/qlink_mobile_host.h").read_text(encoding="utf-8"),
        "renderer uses source clock without old fixed-IDR reset": "presentationClock.advance(rtpTs90k)" in layer and
            "lastRtpTs90k" not in layer and "monotonicPts90k" not in layer,
    }
    for name, passed in checks.items():
        print(("PASS " if passed else "FAIL ") + name)
    print(f"{sum(checks.values())}/{len(checks)} source wiring checks")
    if not all(checks.values()):
        raise SystemExit(1)
    src = "import Foundation\nimport CoreFoundation\n" + host_logic + apple_logic + r"""
@main struct Entry {
    static func main() {
        var n = 0
        func check(_ ok: @autoclosure () -> Bool, _ name: String) {
            precondition(ok(), name)
            n += 1
        }
        check(MacHostMediaTimeline.ticks(-1) == nil, "negative clock rejected")
        check(MacHostMediaTimeline.ticks(.infinity) == nil, "infinite clock rejected")
        check(MacHostMediaTimeline.ticks(.nan) == nil, "NaN clock rejected")
        check(MacHostMediaTimeline.ticks(1.0) == 90_000, "host seconds to 90k")
        var clock = MacHostMediaTimeline()
        check(clock.admit(pts: 9_000_000, hostNow: 9_000_100) == 0, "first capture origin")
        check(clock.admit(pts: 9_000_750, hostNow: 9_000_750) == 750, "synthetic keepalive host-domain")
        check(clock.admit(pts: 9_000_300, hostNow: 9_000_751) == nil, "late real frame cannot poison anchor")
        check(clock.admit(pts: 9_000_750, hostNow: 9_000_752) == nil, "duplicate source rejected")
        check(clock.admit(pts: 63_000_000_000_000, hostNow: 9_001_500) == nil, "old wall-clock synthetic rejected")
        check(clock.admit(pts: 9_001_500, hostNow: 9_001_550) == 1_500, "motion after static no jump")
        check(clock.admit(pts: 9_010_000, hostNow: 9_005_000) == nil, "foreign future capture rejected")
        check(clock.admit(pts: 9_003_000, hostNow: 9_003_016) == 3_000, "continuous timeline across capture/rebuild")
        check(clock.admit(pts: 9_004_000, hostNow: 9_200_001) == nil, "stale screen capture rejected")
        let origin: UInt64 = 7_000_000
        var long = MacHostMediaTimeline()
        check(long.admit(pts: origin, hostNow: origin) == 0, "long session origin")
        let wrap = UInt64(UInt32.max) + 1
        check(long.admit(pts: origin + wrap - 16, hostNow: origin + wrap - 16) == wrap - 16, "pre-wrap 90k")
        check(long.admit(pts: origin + wrap + 16, hostNow: origin + wrap + 16) == wrap + 16, "post-wrap 90k")
        let wire = MacEncodeReceipt(generation: 1, sequence: 1, forced: false, pts90k: wrap + 16)
        check(wire.rtp90k == 16, "32-bit wire wrapping not reset")

        var requests = MacCaptureRequestFence()
        let a = requests.advance(), b = requests.advance()
        check(!requests.accepts(a) && requests.accepts(b), "late start request invalidated")
        let scopeA = MacCaptureReceipt(generation: b, hostMediaGeneration: 7), fallback = MacCaptureReceipt(generation: b, hostMediaGeneration: 7)
        check(scopeA !== fallback && scopeA.isActive && fallback.isActive, "fallback distinct source even same generation")
        var delivered = 0
        check(scopeA.withActive({ delivered += 1; return true }) == true && delivered == 1, "active source accepted before await start completes")
        scopeA.revoke()
        check(scopeA.withActive({ delivered += 1; return true }) == nil && delivered == 1, "revoked callback cannot publish")
        check(fallback.withActive({ delivered += 1; return true }) == true && delivered == 2, "fallback can publish")
        _ = requests.advance()
        check(!requests.accepts(b), "stop invalidates pending start")
        fallback.revoke()
        check(!fallback.isActive, "stop revokes capture source")

        var hostFence = MacHostMediaEventFence()
        check(MacHostMediaEventFence.readGeneration(["host_media_generation": NSNumber(value: true)]) == nil, "boolean is not native generation")
        check(MacHostMediaEventFence.readGeneration(["host_media_generation": NSNumber(value: -1)]) == nil, "negative rejected")
        check(MacHostMediaEventFence.readGeneration(["host_media_generation": NSNumber(value: 1.5)]) == nil, "fractional rejected")
        check(MacHostMediaEventFence.readGeneration(["host_media_generation": NSNumber(value: 0)]) == nil, "zero generation invalid")
        check(MacHostMediaEventFence.readGeneration(["host_media_generation": NSNumber(value: UInt64.max)]) == UInt64.max, "full uint64 JSON generation")
        check(!hostFence.acceptStarted(sessionId: "file-only", eventGeneration: 7, nativeGeneration: 7, viewAllowed: false, audioAllowed: false), "file-only cannot open desktop capture")
        check(!hostFence.acceptStarted(sessionId: "same-sid", eventGeneration: 7, nativeGeneration: 8, viewAllowed: true, audioAllowed: true), "old event cannot claim new native session")
        check(!hostFence.acceptStarted(sessionId: nil, eventGeneration: 8, nativeGeneration: 8, viewAllowed: true, audioAllowed: true), "missing native SID rejected")
        check(hostFence.acceptStarted(sessionId: "same-sid", eventGeneration: 8, nativeGeneration: 8, viewAllowed: true, audioAllowed: true), "exact native session starts")
        check(!hostFence.acceptStarted(sessionId: "same-sid", eventGeneration: 8, nativeGeneration: 8, viewAllowed: true, audioAllowed: true), "duplicate start cannot restart capture")
        check(hostFence.matches(sessionId: "same-sid", generation: 8), "scoped current host command accepted")
        check(hostFence.audioAllowed, "permitted audio remains available to user toggle")
        check(!hostFence.matches(sessionId: "same-sid", generation: nil), "legacy/unscoped event rejected")
        let originalNative = MacCaptureReceipt(generation: 1, hostMediaGeneration: 8)
        check(hostFence.acceptStarted(sessionId: "same-sid", eventGeneration: 9, nativeGeneration: 9, viewAllowed: true, audioAllowed: false), "same SID next generation is distinct authorization")
        check(!hostFence.audioAllowed && hostFence.activeGeneration == 9, "missing native audio permission does not disable video")
        check(!hostFence.end(sessionId: "same-sid", generation: 8) && hostFence.activeGeneration == 9, "old end cannot stop replacement")
        check(originalNative.hostMediaGeneration == 8, "queued source retains exact prior native generation")
        originalNative.revoke()
        check(originalNative.withActive({ true }) == nil, "old platform source revoked")
        check(hostFence.end(sessionId: "same-sid", generation: 9), "current end accepted")
        check(!hostFence.audioAllowed && hostFence.activeGeneration == nil, "closed session cannot retain audio permission")
        check(!hostFence.acceptStarted(sessionId: "same-sid", eventGeneration: 9, nativeGeneration: 9, viewAllowed: true, audioAllowed: true), "closed generation cannot restart even if SID reused")

        var gate = MacKeyframeDeliveryGate()
        gate.resetEncoder()
        let startup = gate.begin(pts90k: 0, now: 1)!
        check(startup.forced && gate.pending && gate.mayDeliver(startup), "force armed until actual result")
        check(gate.begin(pts90k: 750, now: 1.01) == nil, "no dependent submission behind unconfirmed IDR")
        gate.complete(startup, independent: false, accepted: false, now: 1.01)
        check(gate.pending && gate.begin(pts90k: 1_500, now: 1.02) == nil, "async drop rearm with bounded retry")
        let nonIDR = gate.begin(pts90k: 2_250, now: 1.07)!
        check(nonIDR.forced, "failed first encode forces next")
        gate.complete(nonIDR, independent: false, accepted: true, now: 1.08)
        check(gate.pending, "not independent cannot acknowledge even if accepted")
        let queueRejected = gate.begin(pts90k: 3_000, now: 1.14)!
        gate.complete(queueRejected, independent: true, accepted: false, now: 1.15)
        check(gate.pending, "native rc0 or rc2 cannot acknowledge actual NAL")
        let success = gate.begin(pts90k: 3_750, now: 1.21)!
        check(gate.mayDeliver(success), "rearmed IDR admitted")
        gate.complete(success, independent: true, accepted: true, now: 1.22)
        check(!gate.pending, "accepted independent native frame resolves force")
        check(!gate.request(now: 1.3), "only genuinely accepted keyframe throttles duplicate requests")
        let normal = gate.begin(pts90k: 4_500, now: 1.31)!
        check(!normal.forced && gate.mayDeliver(normal), "normal P after confirmed IDR")
        gate.complete(normal, independent: false, accepted: true, now: 1.32)
        check(gate.request(now: 1.8), "later explicit keyframe request")
        let stale = gate.begin(pts90k: 5_250, now: 1.81)!
        gate.resetEncoder()
        let fresh = gate.begin(pts90k: 6_000, now: 1.82)!
        check(!gate.mayDeliver(stale), "old encoder callback prohibited")
        gate.complete(stale, independent: true, accepted: true, now: 1.83)
        check(gate.pending && gate.mayDeliver(fresh), "old success cannot clear new force")
        gate.complete(fresh, independent: true, accepted: true, now: 1.84)
        let p1 = gate.begin(pts90k: 6_750, now: 1.85)!, p2 = gate.begin(pts90k: 7_500, now: 1.86)!
        check(!gate.mayDeliver(p2) && gate.pending, "out-of-order P cannot skip dependent frame")
        check(!gate.mayDeliver(p1), "late P cannot publish after recovery armed")
        let recovered = gate.begin(pts90k: 8_250, now: 1.9)!
        check(recovered.forced && gate.mayDeliver(recovered), "recovery IDR bridge out-of-order gap")
        gate.complete(recovered, independent: true, accepted: true, now: 1.91)
        let lostP = gate.begin(pts90k: 9_000, now: 1.92)!
        gate.complete(lostP, independent: false, accepted: false, now: 1.93)
        check(gate.pending, "native lost P reference re-arms IDR")
        check(!gate.mayDeliver(lostP), "duplicate failure cannot corrupt current generation")

        var avc = MacEncodedNALClassifier(hevc: false)
        check(avc.observe(first: 0x67, length: 8) && !avc.independent, "SPS alone not keyframe")
        check(avc.observe(first: 0x65, length: 8) && avc.independent, "actual H264 IDR NAL")
        check(avc.observe(first: 0x41, length: 8) && !avc.independent, "mixed dependent NAL never independent")
        var hevc = MacEncodedNALClassifier(hevc: true)
        check(!hevc.observe(first: 19 << 1, length: 1), "truncated HEVC NAL rejected")
        check(!hevc.observe(first: 0x80, length: 2), "forbidden bit rejected")
        check(hevc.observe(first: 19 << 1, length: 3) && hevc.independent, "actual HEVC IDR")
        var hevcDelta = MacEncodedNALClassifier(hevc: true)
        check(hevcDelta.observe(first: 1 << 1, length: 3) && hevcDelta.hasVcl && !hevcDelta.independent, "HEVC delta not IDR")

        func picture(_ bytes: [UInt8], header: Int, hevc: Bool = false) -> (data: Data, independent: Bool)? {
            bytes.withUnsafeBufferPointer { MacEncodedNALClassifier.annexBPicture($0, lengthBytes: header, hevc: hevc) }
        }
        check(picture([0, 0, 0, 2, 0x65, 0xaa], header: 4)?.data == Data([0, 0, 0, 1, 0x65, 0xaa]), "actual AVCC-to-AnnexB exact bytes")
        check(picture([0, 2, 0x65, 0xaa], header: 2)?.independent == true, "two-byte length header accepted")
        check(picture([3, 19 << 1, 1, 0x33], header: 1, hevc: true)?.independent == true, "one-byte HEVC length header accepted")
        check(picture([0, 0, 0, 10, 0x65, 0xaa], header: 4) == nil, "truncated NAL rejected")
        check(picture([0, 0, 0, 2, 0x65, 0xaa, 0], header: 4) == nil, "trailing partial header cannot publish partial IDR")
        check(picture([0, 0, 0, 2, 0x67, 0xaa], header: 4) == nil, "parameter-only packet is not video receipt")
        check(picture([0, 2, 0x65, 1, 0, 2, 0x41, 2], header: 2)?.independent == false, "mixed actual packet is not independent")
        check(picture([0, 0, 0, 0, 0x65], header: 4) == nil, "empty NAL rejected")

        var render = AppleRtpPresentationClock()
        check(render.advance(90_000) == 1_000, "first receiver local PTS")
        check(render.advance(90_750) == 1_750, "120Hz true source interval including ordinary IDR")
        check(render.advance(90_000) == 2_750 && render.lastRtp90k == 90_750, "late sender PTS not new anchor")
        check(render.advance(91_500) == 3_500, "next valid frame advances by actual interval not late delta")
        check(render.advance(91_500) == 3_501 && render.lastRtp90k == 91_500, "duplicate does not move anchor")
        var renderWrap = AppleRtpPresentationClock()
        check(renderWrap.advance(UInt32.max - 15) == 1_000, "receiver pre-wrap")
        check(renderWrap.advance(16) == 1_032, "receiver wrap forward 32 ticks")
        check(renderWrap.advance(17) == 1_033, "next post-wrap frame")
        print("passed \(n) production Apple media clock/keyframe/source assertions")
    }
}
"""
    if args.emit_only:
        args.emit_only.write_text(src, encoding="utf-8")
        print("Generated production Swift fixture; no Swift assertions executed")
        return
    swiftc = shutil.which("swiftc")
    if not swiftc:
        raise SystemExit("swiftc unavailable; not a passing Swift test")
    with tempfile.TemporaryDirectory(prefix="qlink-apple-media-") as tmp:
        inp = Path(tmp) / "MediaClockContracts.swift"
        out = Path(tmp) / ("run.exe" if os.name == "nt" else "run")
        inp.write_text(src, encoding="utf-8")
        subprocess.run([swiftc, "-swift-version", "5", "-parse-as-library", str(inp),
                        "-module-cache-path", str(Path(tmp) / "cache"), "-o", str(out)], check=True)
        subprocess.run([str(out)], check=True)


if __name__ == "__main__":
    main()
