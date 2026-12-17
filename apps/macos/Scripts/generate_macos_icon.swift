#!/usr/bin/env swift

import AppKit
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

// Generates macOS AppIcon.appiconset (32-bit RGBA PNGs with transparent margin,
// Apple continuous-curvature Squircle mask, and soft drop shadow) from the
// official Qlink 3D mascot artwork (`AppIcon-1024.png`).

struct IconSlot {
    let filename: String
    let pointSize: Int
    let scale: Int
    var pixelSize: Int { pointSize * scale }
}

let slots: [IconSlot] = [
    IconSlot(filename: "icon_16x16.png", pointSize: 16, scale: 1),
    IconSlot(filename: "icon_16x16@2x.png", pointSize: 16, scale: 2),
    IconSlot(filename: "icon_32x32.png", pointSize: 32, scale: 1),
    IconSlot(filename: "icon_32x32@2x.png", pointSize: 32, scale: 2),
    IconSlot(filename: "icon_128x128.png", pointSize: 128, scale: 1),
    IconSlot(filename: "icon_128x128@2x.png", pointSize: 128, scale: 2),
    IconSlot(filename: "icon_256x256.png", pointSize: 256, scale: 1),
    IconSlot(filename: "icon_256x256@2x.png", pointSize: 256, scale: 2),
    IconSlot(filename: "icon_512x512.png", pointSize: 512, scale: 1),
    IconSlot(filename: "icon_512x512@2x.png", pointSize: 512, scale: 2),
]

/// Builds an Apple-style continuous-curvature squircle path inside `rect`.
/// Uses smooth 3-segment cubic Bezier corners matching macOS Big Sur+ icon templates.
func makeContinuousSquirclePath(in rect: CGRect, cornerRadius r: CGFloat) -> CGPath {
    let minX = rect.minX
    let maxX = rect.maxX
    let minY = rect.minY
    let maxY = rect.maxY

    // Standard continuous-corner Bezier factors (equivalent to SwiftUI RoundedRectangle(..., style: .continuous))
    let maxR = min(rect.width, rect.height) * 0.5
    let radius = min(r, maxR)
    let p = min(radius * 1.52866483, maxR)
    let a = radius * 1.08849323
    let b = radius * 0.86840689
    let c = radius * 0.63149399
    let d = radius * 0.37282392
    let e = radius * 0.16906013
    let f = radius * 0.07491176

    let path = CGMutablePath()

    // Start on bottom edge before bottom-right corner (CoreGraphics Y-up)
    path.move(to: CGPoint(x: maxX - p, y: minY))

    // Bottom-right corner
    path.addCurve(
        to: CGPoint(x: maxX - c, y: minY + f),
        control1: CGPoint(x: maxX - a, y: minY),
        control2: CGPoint(x: maxX - b, y: minY)
    )
    path.addCurve(
        to: CGPoint(x: maxX - f, y: minY + c),
        control1: CGPoint(x: maxX - d, y: minY + e),
        control2: CGPoint(x: maxX - e, y: minY + d)
    )
    path.addCurve(
        to: CGPoint(x: maxX, y: minY + p),
        control1: CGPoint(x: maxX, y: minY + b),
        control2: CGPoint(x: maxX, y: minY + a)
    )

    // Right edge -> Top-right corner
    path.addLine(to: CGPoint(x: maxX, y: maxY - p))
    path.addCurve(
        to: CGPoint(x: maxX - f, y: maxY - c),
        control1: CGPoint(x: maxX, y: maxY - a),
        control2: CGPoint(x: maxX, y: maxY - b)
    )
    path.addCurve(
        to: CGPoint(x: maxX - c, y: maxY - f),
        control1: CGPoint(x: maxX - e, y: maxY - d),
        control2: CGPoint(x: maxX - d, y: maxY - e)
    )
    path.addCurve(
        to: CGPoint(x: maxX - p, y: maxY),
        control1: CGPoint(x: maxX - b, y: maxY),
        control2: CGPoint(x: maxX - a, y: maxY)
    )

    // Top edge -> Top-left corner
    path.addLine(to: CGPoint(x: minX + p, y: maxY))
    path.addCurve(
        to: CGPoint(x: minX + c, y: maxY - f),
        control1: CGPoint(x: minX + a, y: maxY),
        control2: CGPoint(x: minX + b, y: maxY)
    )
    path.addCurve(
        to: CGPoint(x: minX + f, y: maxY - c),
        control1: CGPoint(x: minX + d, y: maxY - e),
        control2: CGPoint(x: minX + e, y: maxY - d)
    )
    path.addCurve(
        to: CGPoint(x: minX, y: maxY - p),
        control1: CGPoint(x: minX, y: maxY - b),
        control2: CGPoint(x: minX, y: maxY - a)
    )

    // Left edge -> Bottom-left corner
    path.addLine(to: CGPoint(x: minX, y: minY + p))
    path.addCurve(
        to: CGPoint(x: minX + f, y: minY + c),
        control1: CGPoint(x: minX, y: minY + a),
        control2: CGPoint(x: minX, y: minY + b)
    )
    path.addCurve(
        to: CGPoint(x: minX + c, y: minY + f),
        control1: CGPoint(x: minX + e, y: minY + d),
        control2: CGPoint(x: minX + d, y: minY + e)
    )
    path.addCurve(
        to: CGPoint(x: minX + p, y: minY),
        control1: CGPoint(x: minX + b, y: minY),
        control2: CGPoint(x: minX + a, y: minY)
    )

    path.closeSubpath()
    return path
}

func makeRgbaContext(size: Int) -> CGContext? {
    let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
    let bitmapInfo = CGBitmapInfo.byteOrder32Big.rawValue | CGImageAlphaInfo.premultipliedLast.rawValue
    return CGContext(
        data: nil,
        width: size,
        height: size,
        bitsPerComponent: 8,
        bytesPerRow: size * 4,
        space: colorSpace,
        bitmapInfo: bitmapInfo
    )
}

func writePng(_ cgImage: CGImage, to url: URL) throws {
    guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil) else {
        throw NSError(domain: "IconGen", code: 1, userInfo: [NSLocalizedDescriptionKey: "Failed to create PNG destination: \(url.path)"])
    }
    CGImageDestinationAddImage(dest, cgImage, nil)
    if !CGImageDestinationFinalize(dest) {
        throw NSError(domain: "IconGen", code: 2, userInfo: [NSLocalizedDescriptionKey: "Failed to write PNG: \(url.path)"])
    }
}

let scriptURL = URL(fileURLWithPath: #filePath).resolvingSymlinksInPath()
let repoRoot = scriptURL
    .deletingLastPathComponent() // Scripts
    .deletingLastPathComponent() // macos
    .deletingLastPathComponent() // apps
    .deletingLastPathComponent() // Qlink

let sourceIconURL = repoRoot
    .appendingPathComponent("mobile/ios/QlinkViewer/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png")
let outputDirURL = repoRoot
    .appendingPathComponent("apps/macos/Assets.xcassets/AppIcon.appiconset")

guard let srcNSImage = NSImage(contentsOf: sourceIconURL),
      let srcCGImage = srcNSImage.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
    fputs("error: failed to load source icon at \(sourceIconURL.path)\n", stderr)
    exit(1)
}

let canvasSize = 1024
let iconExtent: CGFloat = 824.0
let margin: CGFloat = (CGFloat(canvasSize) - iconExtent) * 0.5 // 100.0 px
let iconRect = CGRect(x: margin, y: margin, width: iconExtent, height: iconExtent)
let squircleRadius = iconExtent * 0.2237 // ~184.33 px
let squirclePath = makeContinuousSquirclePath(in: iconRect, cornerRadius: squircleRadius)

guard let masterCtx = makeRgbaContext(size: canvasSize) else {
    fputs("error: failed to create master RGBA context\n", stderr)
    exit(1)
}

masterCtx.clear(CGRect(x: 0, y: 0, width: canvasSize, height: canvasSize))
masterCtx.interpolationQuality = .high
masterCtx.setAllowsAntialiasing(true)
masterCtx.setShouldAntialias(true)

// 1. Draw soft outer drop shadow beneath the squircle silhouette
masterCtx.saveGState()
masterCtx.setShadow(
    offset: CGSize(width: 0, height: -12),
    blur: 24,
    color: CGColor(srgbRed: 0, green: 0, blue: 0, alpha: 0.26)
)
masterCtx.setFillColor(CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 1))
masterCtx.addPath(squirclePath)
masterCtx.fillPath()
masterCtx.restoreGState()

// 2. Clip to the Apple continuous Squircle and draw the official 3D Qlink mascot artwork
masterCtx.saveGState()
masterCtx.addPath(squirclePath)
masterCtx.clip()
masterCtx.draw(srcCGImage, in: iconRect)
masterCtx.restoreGState()

// 3. Subtle hairline border so light silver edge separates cleanly on light wallpapers
masterCtx.saveGState()
masterCtx.addPath(squirclePath)
masterCtx.setStrokeColor(CGColor(srgbRed: 15.0 / 255.0, green: 23.0 / 255.0, blue: 42.0 / 255.0, alpha: 0.06))
masterCtx.setLineWidth(1.5)
masterCtx.strokePath()
masterCtx.restoreGState()

guard let masterImage = masterCtx.makeImage() else {
    fputs("error: failed to render master icon CGImage\n", stderr)
    exit(1)
}

try FileManager.default.createDirectory(at: outputDirURL, withIntermediateDirectories: true)

for slot in slots {
    let px = slot.pixelSize
    let destURL = outputDirURL.appendingPathComponent(slot.filename)
    if px == canvasSize {
        try writePng(masterImage, to: destURL)
    } else {
        guard let ctx = makeRgbaContext(size: px) else {
            fputs("error: failed to create \(px)x\(px) RGBA context\n", stderr)
            exit(1)
        }
        ctx.clear(CGRect(x: 0, y: 0, width: px, height: px))
        ctx.interpolationQuality = .high
        ctx.setAllowsAntialiasing(true)
        ctx.setShouldAntialias(true)
        ctx.draw(masterImage, in: CGRect(x: 0, y: 0, width: px, height: px))
        guard let scaled = ctx.makeImage() else {
            fputs("error: failed to scale \(slot.filename)\n", stderr)
            exit(1)
        }
        try writePng(scaled, to: destURL)
    }
    print("generated \(slot.filename) (\(px)x\(px) RGBA)")
}

let contentsEntries: [[String: String]] = slots.map { slot in
    [
        "filename": slot.filename,
        "idiom": "mac",
        "scale": "\(slot.scale)x",
        "size": "\(slot.pointSize)x\(slot.pointSize)",
    ]
}
let contentsPayload: [String: Any] = [
    "images": contentsEntries,
    "info": [
        "author": "xcode",
        "version": 1,
    ],
]
let jsonData = try JSONSerialization.data(withJSONObject: contentsPayload, options: [.prettyPrinted, .sortedKeys])
try jsonData.write(to: outputDirURL.appendingPathComponent("Contents.json"))
print("updated Contents.json successfully")
