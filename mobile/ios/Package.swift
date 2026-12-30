// swift-tools-version: 6.0

import Foundation
import PackageDescription

let libsDir = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent()
    .appendingPathComponent("libs")
    .path

let package = Package(
    name: "Qlink",
    platforms: [
        .iOS(.v16),
    ],
    products: [
        .library(
            name: "Qlink",
            targets: ["QlinkViewer"]
        ),
    ],
    targets: [
        .systemLibrary(
            name: "QlinkCore",
            path: "QlinkCore"
        ),
        .target(
            name: "QlinkViewer",
            dependencies: ["QlinkCore"],
            path: "QlinkViewer",
            exclude: [
                "Info.plist",
                "Info-Dev.plist",
                "LaunchScreen.storyboard",
                "Assets.xcassets",
                "DevMonitorOverlay.swift",
                "QlinkMulticast.entitlements.example",
            ],
            linkerSettings: [
                .linkedLibrary("resolv"),
                .unsafeFlags([
                    "-L\(libsDir)",
                    "-lqlink_mobile_ffi",
                    "-Xlinker", "-platform_version",
                    "-Xlinker", "ios",
                    "-Xlinker", "16.0",
                    "-Xlinker", "26.5",
                ]),
            ]
        ),
    ],
    swiftLanguageModes: [.v5]
)
