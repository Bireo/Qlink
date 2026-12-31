"""Check local VideoToolbox startup policy; no screen capture or device operation."""
import argparse
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
src = (ROOT / "Sources/MacHostEngine.swift").read_text(encoding="utf-8")
ap = argparse.ArgumentParser()
ap.add_argument("--source-only", action="store_true")
args = ap.parse_args()
start = src.index("enum MacVTSetup {")
end = src.index("/// Hardware VideoToolbox real-time", start)
setup = src[start:end]
encoder = src[src.index("final class MacVideoToolboxEncoder {"):src.index("    private func encodedPacket(")]
fields = ["RealTime", "AllowFrameReordering", "MaxFrameDelayCount", "PrioritizeEncodingSpeedOverQuality",
          "MaxKeyFrameIntervalDuration", "ProfileLevel", "H264EntropyMode", "AverageBitRate",
          "DataRateLimits", "ExpectedFrameRate", "MaxKeyFrameInterval"]
for field in fields:
    assert "setChecked(s, key: kVTCompressionPropertyKey_" + field + "," in encoder, field
assert encoder.count("VTSessionSetProperty(") == 1
assert "let status = VTSessionSetProperty(" in encoder
assert "prewarm: { VTCompressionSessionPrepareToEncodeFrames($0) }" in encoder
assert "discard: { VTCompressionSessionInvalidate($0) }, replace: create" in encoder
assert "self.session = result.session" in encoder and "VT session ready" not in encoder
assert "if accepted, let packet, lastPublishedCodecGeneration != receipt.generation" in encoder
assert "guard buildCooldown.allows(target" in encoder
assert "if let target = deferredBuildTarget" in encoder and "buildCooldown.failed(target" in encoder
assert "deferredBuildTarget = result.prewarmed ? nil :" in encoder
print("PASS: 11 distinct VT property keys, checked prewarm and finite failure handling wired")
if not args.source_only:
    swift = shutil.which("swift")
    if not swift:
        raise RuntimeError("Swift unavailable; cannot execute production policy fixtures")
    program = """
import Foundation
""" + setup + """
func run(_ prepareStatus: Int32, _ available: Bool) -> ([String], Int?, Bool?) {
    var events: [String] = []
    let value = MacVTSetup.condition(1, configure: { events.append("configure" + String($0)) },
        prewarm: { events.append("prepare" + String($0)); return prepareStatus },
        discard: { events.append("discard" + String($0)) },
        replace: { events.append("replace"); return available ? 2 : nil },
        onFailure: { events.append("error" + String($0)) })
    return (events, value?.session, value?.prewarmed)
}
let good = run(0, false)
precondition(good.0 == ["configure1","prepare1"] && good.1 == 1 && good.2 == true)
let salvage = run(-12900, true)
precondition(salvage.0 == ["configure1","prepare1","discard1","error-12900","replace","configure2"] && salvage.1 == 2 && salvage.2 == false)
let fail = run(-12999, false)
precondition(fail.0 == ["configure1","prepare1","discard1","error-12999","replace"] && fail.1 == nil && fail.2 == nil)
let a = MacVTBuildCooldown.Target(width: 640, height: 480, codec: 1, software: false)
let b = MacVTBuildCooldown.Target(width: 1280, height: 720, codec: 1, software: false)
var gate = MacVTBuildCooldown()
precondition(gate.allows(a, now: 0))
gate.failed(a, now: 10)
precondition(!gate.allows(a, now: 10))
precondition(!gate.allows(a, now: 10.499))
precondition(gate.allows(a, now: 10.5))
precondition(gate.allows(b, now: 10))
gate = MacVTBuildCooldown()
precondition(gate.allows(a, now: 10))
print("PASS: 3 preparation paths and 6 retry-policy assertions; no real codec or screen capture")
"""
    with tempfile.TemporaryDirectory() as tmp:
        fixture = Path(tmp) / "vt_setup.swift"
        fixture.write_text(program, encoding="utf-8")
        subprocess.run([swift, str(fixture)], check=True)
