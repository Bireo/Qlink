import CryptoKit
import XCTest
@testable import Qlink

final class QlinkMacSmokeTests: XCTestCase {
    func testBridgeMacDefaultsAndLocalMacEnumeration() {
        XCTAssertEqual(QlinkBridge.defaultPtySessionId, "mac-main")
        let nics = QlinkBridge.getLocalMacAddresses()
        // On macOS host at least one interface should have a MAC address or return an array cleanly
        for nic in nics {
            XCTAssertFalse(nic.name.isEmpty)
            XCTAssertFalse(nic.mac.isEmpty)
        }
    }

    func testPowChallengeSolverProducesValidDigest() throws {
        let challenge = PowChallenge(
            challenge_id: "smoke-test-id",
            prefix: "qlink-smoke-prefix",
            difficulty: 8,
            expires_at: 4_102_444_800,
            sig: "smoke-sig"
        )
        let nonce = try QlinkBridgePowHelper.solve(challenge)
        let digest = SHA256.hash(data: Data("\(challenge.prefix):\(nonce)".utf8))
        let firstByte = digest.withUnsafeBytes { $0.first ?? 0xFF }
        XCTAssertEqual(firstByte, 0)
    }

    func testPrivacyWallpaperAssetsExistInMainBundle() {
        let expectedIds = [
            "tech_grid",
            "pixel_city",
            "oled_black",
            "cyber_rain",
            "crt_green",
            "deep_space",
            "rainy_window",
            "aurora_forest",
            "retro_handheld",
            "synthwave",
            "ink_zen",
            "warm_study",
            "ceramic_day",
        ]
        for assetName in expectedIds {
            XCTAssertNotNil(NSImage(named: assetName), "Missing PrivacyThumbs asset: \(assetName)")
        }
        XCTAssertNotNil(NSImage(named: "QlinkLogo"))
    }
}

private enum QlinkBridgePowHelper {
    static func solve(_ challenge: PowChallenge) throws -> String {
        try HubAccountClient.solvePowChallenge(challenge)
    }
}
