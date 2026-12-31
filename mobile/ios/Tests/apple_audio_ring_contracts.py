"""Run production and pinned baseline PCM rings without audio devices, endpoints or app side effects.

macOS/Xcode: python3 -B mobile/ios/Tests/apple_audio_ring_contracts.py [--tsan]
Other systems: --emit-only PATH validates wiring and emits Swift, not a runtime pass.
The verification checkout fetches full history so the PCM oracle is an immutable, known baseline.
"""
import argparse
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[3]
SOURCE = "mobile/ios/QlinkViewer/LowLatencyAudioEngine.swift"
BASE = "57edaa6c7930e6a9c0dc68e84970c570927f70c7"


def ring(source):
    match = re.search(r"^private final class AudioRingBuffer \{.*?^\}", source, re.S | re.M)
    if not match:
        raise ValueError("production PCM ring not found")
    return match.group()


def admission(source):
    match = re.search(r"^private final class AudioPlaybackAdmission \{.*?^\}", source, re.S | re.M)
    if not match:
        raise ValueError("production audio admission not found")
    return match.group()


FIXTURE = r"""
private extension AudioRingBuffer {
    func holdWriter(_ block: () -> Void) {
        os_unfair_lock_lock(stageLock); defer { os_unfair_lock_unlock(stageLock) }; block()
    }
    func holdReset(_ block: () -> Void) {
        os_unfair_lock_lock(resetGate); defer { os_unfair_lock_unlock(resetGate) }; block()
    }
}

private typealias Render = (Int, UnsafeMutablePointer<Float>, UnsafeMutablePointer<Float>?) -> Void
private func pull(_ render: Render, _ n: Int, right: Bool = true) -> [Float] {
    var l = [Float](repeating: .nan, count: n)
    var r = [Float](repeating: .nan, count: n)
    l.withUnsafeMutableBufferPointer { lp in
        r.withUnsafeMutableBufferPointer { rp in
            render(n, lp.baseAddress!, right ? rp.baseAddress! : nil)
        }
    }
    return right ? l + r : l
}

private func withGateHeld(_ hold: @escaping (@escaping () -> Void) -> Void, _ run: () -> Void) {
    let entered = DispatchSemaphore(value: 0), release = DispatchSemaphore(value: 0)
    let left = DispatchSemaphore(value: 0)
    DispatchQueue.global().async {
        hold {
            entered.signal()
            precondition(release.wait(timeout: .now() + 10) == .success, "render waited for a contended gate")
        }
        left.signal()
    }
    precondition(entered.wait(timeout: .now() + 10) == .success)
    run()
    release.signal()
    precondition(left.wait(timeout: .now() + 10) == .success)
}

@main private enum AudioFixture {
    static func main() {
        var checks = 0
        func check(_ result: Bool, _ name: String) {
            precondition(result, name); checks += 1
        }
        let new = AudioRingBuffer(), old = BaselineAudioRingBuffer()
        var rng: UInt32 = 8_127
        func next() -> UInt32 { rng = rng &* 1_664_525 &+ 1_013_904_223; return rng }
        func writeBoth(_ frames: Int, _ channels: Int) {
            let pcm = (0..<(frames * channels)).map { _ in Int16(truncatingIfNeeded: next() >> 16) }
            old.write(samples: pcm, channels: channels)
            new.write(samples: pcm, channels: channels)
        }
        func compare(_ frames: Int, _ name: String, right: Bool = true) {
            let a = pull(new.render, frames, right: right), b = pull(old.render, frames, right: right)
            check(a == b && a.allSatisfy { $0.isFinite && abs($0) <= 1.0 }, name)
        }
        compare(127, "empty")
        writeBoth(2_159, 1); compare(480, "under prime")
        writeBoth(1, 1); compare(512, "exact prime, mono duplication and fade")
        writeBoth(1_920, 2); compare(512, "stereo and interpolation")
        compare(4_096, "underflow across the end of PCM")
        writeBoth(959, 2); compare(64, "under resume minimum")
        writeBoth(1, 2); compare(128, "resume and fade")
        new.reset(); old.reset(); compare(111, "reset")
        // No pull in between; the 180ms high-water trim must remain packet-based.
        for n in [960, 480, 1_920, 960, 2_649, 333, 2_222, 1_111] { writeBoth(n, 2) }
        compare(2_048, "batched packets and backlog trimming")
        compare(2_800, "remaining samples after trimmed batch")
        // Mismatch in ring wrapping, fractional stepping or soft trims will cause a
        // bit-level divergence across repeated irregular mono/stereo source blocks.
        for i in 0..<700 {
            let burst = 1 + Int(next() % 3)
            for _ in 0..<burst { writeBoth(1 + Int(next() % 1_440), next() % 3 == 0 ? 1 : 2) }
            compare(1 + Int(next() % 1_920), "differential sequence \(i)", right: i % 7 != 0)
            if i % 109 == 108 { old.reset(); new.reset() }
        }
        new.reset(); old.reset(); writeBoth(30_000, 1)
        compare(960, "oversized single packet keeps newest samples")
        new.reset(); old.reset(); writeBoth(3_600, 2)
        compare(480, "prefill render-owned runway")
        withGateHeld({ block in new.holdWriter(block) }) {
            compare(480, "existing stereo audio remains bit-identical while producer is held")
        }
        withGateHeld({ block in new.holdReset(block) }) {
            let a = pull(new.render, 480)
            check(a.allSatisfy { $0 == 0 }, "reset exclusion initializes entire output, never waits")
        }
        compare(480, "reset-gate contention did not advance reader")
        writeBoth(960, 2); new.reset(); old.reset()
        compare(4_096, "flush discards both published and uncollected prior PCM")

        // Force the bounded slot to wrap while the consumer is paused. It must
        // discard stale PCM, publish only the newest retained suffix, and recover.
        let over = AudioRingBuffer()
        let stale = [Int16](repeating: -16_384, count: 16_384)
        let fresh = [Int16](repeating: 16_384, count: 4_000)
        over.write(samples: stale, channels: 1)
        over.write(samples: fresh, channels: 1)
        let output = pull(over.render, 960)
        check(output.allSatisfy { $0.isFinite && $0 >= 0 && $0 <= 0.5 } &&
              output[512] == 0.5 && output[1_472] == 0.5, "staging overflow retains recent stereo PCM")
        let tail = AudioRingBuffer()
        tail.write(samples: stale, channels: 1)
        tail.write(samples: Array(fresh.prefix(960)), channels: 1)
        let ramp = pull(tail.render, 3_600, right: false)
        check(ramp[512] == -0.5 && ramp[2_700] == 0.5, "partial old packet retained at staged wrap")

        // Bounded local concurrency; run additionally under --tsan to check ownership.
        let race = AudioRingBuffer(), g = DispatchGroup()
        let packet = [Int16](repeating: 4_096, count: 960)
        for _ in 0..<2 {
            g.enter(); DispatchQueue.global().async {
                for _ in 0..<300 { race.write(samples: packet, channels: 1) }
                g.leave()
            }
        }
        g.enter(); DispatchQueue.global().async {
            for _ in 0..<80 { race.reset() }; g.leave()
        }
        for _ in 0..<400 {
            let a = pull(race.render, 256)
            precondition(a.allSatisfy { $0.isFinite && $0 >= 0 && $0 <= 0.125 })
        }
        check(g.wait(timeout: .now() + 30) == .success, "concurrent writers and resets completed")
        race.reset()
        check(pull(race.render, 256).allSatisfy { $0 == 0 }, "final reset clear")

        // Use actual production admission, rings and its serial command queue.
        // The synthetic backend observes graph intents but does not use any audio device.
        let owner = AudioPlaybackAdmission()
        var epochs = [UInt64]()
        var buffers = [AudioRingBuffer]()
        var commands = [String]()
        func start(_ epoch: UInt64, _ ring: AudioRingBuffer) {
            guard owner.isCurrent(epoch) else { return }
            epochs.append(epoch); buffers.append(ring); commands.append("start")
            owner.completeStart(epoch, success: true)
        }
        owner.write(samples: [Int16](repeating: -16_384, count: 3_000), channels: 1, start: start)
        owner.queue.sync {
            check(commands == ["start"], "one initial graph start")
            check(pull(buffers[0].render, 480, right: false)[300] == -0.5, "old generation has its own PCM")
        }
        let oldEpoch = owner.queue.sync { epochs[0] }
        let oldBuffer = owner.queue.sync { buffers[0] }
        owner.queue.suspend()
        owner.observeRunning { epoch in
            if owner.isCurrent(epoch) { commands.append("stale-reset") }
        }
        owner.retire { commands.append("retire") }
        owner.write(samples: [Int16](repeating: 16_384, count: 3_000), channels: 1, start: start)
        owner.completeStart(oldEpoch, success: false) // completion from retired graph cannot reopen it
        owner.write(samples: [Int16](repeating: 16_384, count: 960), channels: 1, start: start)
        owner.observeRunning { _ in commands.append("not-running-yet") }
        check(pull(oldBuffer.render, 512).allSatisfy { $0 == 0 }, "retirement silences old graph before queued stop")
        owner.queue.resume()
        owner.queue.sync {
            check(commands == ["start", "retire", "start"], "stale events ignored and FIFO one replacement start")
            check(epochs[0] != epochs[1] && buffers[0] !== buffers[1], "unique replacement ring ownership")
            check(pull(buffers[1].render, 512, right: false)[300] == 0.5, "first new PCM survives asynchronous retirement")
        }
        owner.retire { commands.append("retire") }
        owner.write(samples: packet, channels: 1) { epoch, _ in
            commands.append("failed-start")
            owner.completeStart(epoch, success: false)
        }
        owner.queue.sync {}
        owner.write(samples: packet, channels: 1, start: start)
        owner.queue.sync {
            check(Array(commands.suffix(3)) == ["retire", "failed-start", "start"], "failed current start can retry on PCM")
        }
        owner.queue.suspend()
        owner.retire { commands.append("retire") }
        owner.write(samples: packet, channels: 1, start: start) // obsolete pending start
        owner.retire { commands.append("retire") }
        owner.write(samples: [Int16](repeating: 16_384, count: 3_000), channels: 1, start: start)
        owner.queue.resume()
        owner.queue.sync {
            check(Array(commands.suffix(3)) == ["retire", "retire", "start"], "retirement cannot be reordered past a pending start")
            check(pull(buffers.last!.render, 512, right: false)[300] == 0.5, "replacement buffers are not overwritten by pending start")
        }
        print("Apple production PCM ring and admission: \(checks) deterministic/liveness checks passed plus local concurrency exercise; no device or latency benchmark")
    }
}
"""


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--emit-only", type=Path)
    ap.add_argument("--tsan", action="store_true")
    args = ap.parse_args()
    source = (ROOT / SOURCE).read_text(encoding="utf-8")
    production = ring(source)
    baseline = ring(subprocess.check_output(["git", "show", f"{BASE}:{SOURCE}"], cwd=ROOT).decode())
    collector = production[production.index("private func collectPublished()"):production.index("private func updatePrimingAfterWrite()")]
    renderer = production[production.index("func render(frameCount:"):]
    for code in (collector, renderer):
        if "os_unfair_lock_lock(" in code or "os_unfair_lock_trylock(" not in code:
            raise SystemExit("audio pull cannot wait on a mutex")
    if "collectPublished()" not in renderer or ".allocate(" in renderer + collector:
        raise SystemExit("audio pull must use preallocated handoff")
    print("Verified production render wiring (not a runtime result).", flush=True)
    src = ("import Foundation\nimport os\n" + baseline.replace("class AudioRingBuffer", "class BaselineAudioRingBuffer", 1)
           + "\n" + production + "\n" + admission(source) + "\n" + FIXTURE)
    if args.emit_only:
        args.emit_only.write_text(src, encoding="utf-8")
        print("Swift emitted; native compile/behavior NOT executed.")
        return
    with tempfile.TemporaryDirectory() as temp:
        d = Path(temp)
        file, exe = d / "fixture.swift", d / "audio-ring"
        file.write_text(src, encoding="utf-8")
        flags = ["-sanitize=thread"] if args.tsan else []
        subprocess.run(["swiftc", "-parse-as-library", "-swift-version", "5", "-O", *flags, str(file), "-o", str(exe)], check=True)
        subprocess.run([str(exe)], check=True, timeout=75)


if __name__ == "__main__":
    main()
