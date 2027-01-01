import SwiftUI
import UIKit

/// iOS 16-compatible selective corner rounding shape (replaces iOS 17+ UnevenRoundedRectangle).
struct SelectiveCornerShape: Shape {
    let corners: UIRectCorner
    let radius: CGFloat

    func path(in rect: CGRect) -> Path {
        let p = UIBezierPath(
            roundedRect: rect,
            byRoundingCorners: corners,
            cornerRadii: CGSize(width: radius, height: radius)
        )
        return Path(p.cgPath)
    }
}

/// Authentic iOS 26 Liquid Glass styling using Apple's official `.glassEffect` API
/// on Xcode 26 / iOS 26+ with optical specular fallback on iOS 16–18.
struct LiquidGlassModifier<S: InsettableShape>: ViewModifier {
    let shape: S
    let tint: Color
    let interactive: Bool

    func body(content: Content) -> some View {
        #if compiler(>=6.2)
        if #available(iOS 26.0, *) {
            content
                .glassEffect(
                    interactive ? .regular.interactive() : .regular,
                    in: shape
                )
        } else {
            fallbackGlass(content)
        }
        #else
        fallbackGlass(content)
        #endif
    }

    private func fallbackGlass(_ content: Content) -> some View {
        // High-craft single-pass optical Liquid Glass simulation for iOS/iPadOS 16-18:
        // One frosted blur layer + merged specular tint gradient + refractive rim + light shadow.
        content
            .background {
                ZStack {
                    shape.fill(.ultraThinMaterial)
                    shape.fill(
                        LinearGradient(
                            colors: [
                                Color.white.opacity(0.56),
                                Color.white.opacity(0.20),
                                tint.opacity(0.08)
                            ],
                            startPoint: .top,
                            endPoint: .bottom
                        )
                    )
                }
            }
            .overlay {
                shape.strokeBorder(
                    LinearGradient(
                        colors: [
                            Color.white.opacity(0.94),
                            Color.white.opacity(0.36),
                            Color(red: 0.68, green: 0.78, blue: 0.96).opacity(0.42)
                        ],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    ),
                    lineWidth: 1.0
                )
            }
    }
}

/// Dark-surface native iOS 26 Liquid Glass modifier for remote desktop floating HUD/controls.
struct DarkLiquidGlassModifier<S: InsettableShape>: ViewModifier {
    let shape: S
    let interactive: Bool

    func body(content: Content) -> some View {
        #if compiler(>=6.2)
        if #available(iOS 26.0, *) {
            content
                .glassEffect(
                    interactive
                        ? .regular.tint(Color.black.opacity(0.32)).interactive()
                        : .regular.tint(Color.black.opacity(0.32)),
                    in: shape
                )
        } else {
            fallbackDarkGlass(content)
        }
        #else
        fallbackDarkGlass(content)
        #endif
    }

    private func fallbackDarkGlass(_ content: Content) -> some View {
        content
            .background(.ultraThinMaterial, in: shape)
            .overlay {
                shape.strokeBorder(Color.white.opacity(0.20), lineWidth: 0.9)
            }
            .shadow(color: Color.black.opacity(0.28), radius: 10, x: 0, y: 4)
            .environment(\.colorScheme, .dark)
    }
}

/// Wraps grouped controls in Apple's official iOS 26 `GlassEffectContainer` for smooth glass morphing.
struct AdaptiveGlassContainer<Content: View>: View {
    var spacing: CGFloat = 12
    @ViewBuilder let content: () -> Content

    var body: some View {
        #if compiler(>=6.2)
        if #available(iOS 26.0, *) {
            GlassEffectContainer(spacing: spacing) {
                content()
            }
        } else {
            content()
        }
        #else
        content()
        #endif
    }
}

extension View {
    func liquidGlass<S: InsettableShape>(
        in shape: S,
        tint: Color = Color(red: 0.18, green: 0.47, blue: 1.0),
        interactive: Bool = true
    ) -> some View {
        modifier(LiquidGlassModifier(shape: shape, tint: tint, interactive: interactive))
    }

    func liquidGlassCapsule(interactive: Bool = true) -> some View {
        liquidGlass(in: Capsule(), interactive: interactive)
    }

    func liquidGlassCircle(interactive: Bool = true) -> some View {
        liquidGlass(in: Circle(), interactive: interactive)
    }

    func darkLiquidGlass<S: InsettableShape>(
        in shape: S,
        interactive: Bool = true
    ) -> some View {
        modifier(DarkLiquidGlassModifier(shape: shape, interactive: interactive))
    }

    /// Applies Apple's soft rounded typography (SF Pro Rounded) on iOS 16.1+ while staying iOS 16.0-safe.
    @ViewBuilder
    func applyRoundedFont() -> some View {
        if #available(iOS 16.1, *) {
            self.fontDesign(.rounded)
        } else {
            self
        }
    }
}

/// Circular Liquid Glass Back / Icon button matching iOS 26 screenshots.
struct LiquidGlassBackButton: View {
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: "chevron.left")
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(Color(red: 0.10, green: 0.12, blue: 0.18))
                .frame(width: 42, height: 42)
                .liquidGlassCircle()
        }
        .buttonStyle(.plain)
    }
}

/// Tactile Apple spring press button style.
struct AppleSpringButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? 0.96 : 1.0)
            .opacity(configuration.isPressed ? 0.92 : 1.0)
            .animation(.spring(response: 0.24, dampingFraction: 0.72), value: configuration.isPressed)
    }
}

/// Static online status dot (zero idle `.repeatForever` redraws so ProMotion LTPO can rest).
struct OnlinePulseDot: View {
    let online: Bool
    var size: CGFloat = 7

    var body: some View {
        Circle()
            .fill(online ? Color(red: 0.19, green: 0.82, blue: 0.35) : Color(red: 0.56, green: 0.60, blue: 0.66))
            .frame(width: size, height: size)
    }
}

/// Official Qlink 3D mascot brand icon — automatically adapts to Light & Dark mode via Asset Catalog.
struct QlinkLogoView: View {
    let size: CGFloat
    var darkStyle: Bool? = nil
    var animated: Bool = false

    @Environment(\.colorScheme) private var systemColorScheme
    @State private var floatUp = false

    private var useDark: Bool {
        darkStyle ?? (systemColorScheme == .dark)
    }

    private var resolvedLogoImage: Image {
        if let catalogImg = UIImage(named: "QlinkLogo") {
            return Image(uiImage: catalogImg)
        }
        let primaryName = useDark ? "QlinkLogo" : "QlinkLogoLight"
        let fallbackName = useDark ? "QlinkLogoLight" : "QlinkLogo"
        if let path = Bundle.main.path(forResource: primaryName, ofType: "png")
            ?? Bundle.main.path(forResource: fallbackName, ofType: "png"),
           let fileImg = UIImage(contentsOfFile: path) {
            return Image(uiImage: fileImg)
        }
        return Image("QlinkLogo")
    }

    var body: some View {
        let radius = size * 0.23
        resolvedLogoImage
            .resizable()
            .interpolation(.high)
            .aspectRatio(contentMode: .fill)
            .frame(width: size, height: size)
            .environment(\.colorScheme, useDark ? .dark : .light)
            .clipShape(RoundedRectangle(cornerRadius: radius, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: radius, style: .continuous)
                    .strokeBorder(useDark ? Color.white.opacity(0.14) : Color.black.opacity(0.08), lineWidth: 0.8)
            )
            .background(
                RoundedRectangle(cornerRadius: radius, style: .continuous)
                    .fill(useDark ? Color.black : Color.white)
                    .shadow(color: Color.black.opacity(useDark ? 0.30 : 0.12), radius: 9, x: 0, y: 4)
            )
            .offset(y: animated && floatUp ? -1.8 : 0)
            .animation(.easeInOut(duration: 0.24), value: useDark)
            .onAppear {
                guard animated else { return }
                withAnimation(.easeInOut(duration: 2.2).repeatForever(autoreverses: true)) {
                    floatUp = true
                }
            }
    }
}

/// Crisp procedural Windows 11 silk bloom (PC) and modern iPhone/Android silhouette (Mobile) card artwork.
struct DeviceWallpaperArt: View {
    let isDesktop: Bool
    let online: Bool

    var body: some View {
        GeometryReader { geo in
            if isDesktop {
                ZStack {
                    LinearGradient(
                        colors: online
                            ? [Color(red: 0.02, green: 0.06, blue: 0.16), Color(red: 0.04, green: 0.14, blue: 0.37), Color(red: 0.01, green: 0.04, blue: 0.11)]
                            : [Color(red: 0.13, green: 0.16, blue: 0.22), Color(red: 0.19, green: 0.23, blue: 0.30), Color(red: 0.11, green: 0.14, blue: 0.19)],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    )
                    let dim = min(geo.size.width, geo.size.height)
                    Circle()
                        .fill(
                            RadialGradient(
                                colors: [online ? Color(red: 0.25, green: 0.65, blue: 1.0) : Color(red: 0.46, green: 0.52, blue: 0.62), .clear],
                                center: .center,
                                startRadius: 2,
                                endRadius: dim * 0.72
                            )
                        )
                        .frame(width: dim * 1.35, height: dim * 1.35)
                        .offset(x: -dim * 0.16, y: -dim * 0.08)

                    Circle()
                        .fill(
                            RadialGradient(
                                colors: [online ? Color(red: 0.11, green: 0.36, blue: 1.0) : Color(red: 0.32, green: 0.38, blue: 0.48), .clear],
                                center: .center,
                                startRadius: 2,
                                endRadius: dim * 0.65
                            )
                        )
                        .frame(width: dim * 1.2, height: dim * 1.2)
                        .offset(x: dim * 0.18, y: dim * 0.14)

                    Circle()
                        .fill(
                            RadialGradient(
                                colors: [online ? Color(red: 0.48, green: 0.84, blue: 1.0).opacity(0.85) : Color.white.opacity(0.24), .clear],
                                center: .center,
                                startRadius: 1,
                                endRadius: dim * 0.45
                            )
                        )
                        .frame(width: dim * 0.85, height: dim * 0.85)
                        .offset(x: 0, y: -dim * 0.05)
                }
            } else {
                ZStack {
                    LinearGradient(
                        colors: [Color(red: 0.84, green: 0.91, blue: 0.99), Color(red: 0.75, green: 0.85, blue: 0.98)],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    )
                    let pw = geo.size.width * 0.34
                    let ph = geo.size.height * 0.82
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .fill(
                            LinearGradient(
                                colors: [Color(red: 0.40, green: 0.67, blue: 1.0), Color(red: 0.18, green: 0.44, blue: 0.96)],
                                startPoint: .topLeading,
                                endPoint: .bottomTrailing
                            )
                        )
                        .frame(width: pw, height: ph)
                        .overlay(alignment: .top) {
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .fill(Color.white.opacity(0.35))
                                .frame(width: max(8, pw - 8), height: ph * 0.38)
                                .padding(.top, 4)
                        }
                }
            }
        }
        .clipped()
    }
}

/// Decodes and downsamples base64 PC desktop wallpaper JPEG/PNG asynchronously off the Main Thread
/// with bounded memory limits so device lists never hitch or freeze the UI thread.
private final class WallpaperDecodeCache {
    static let shared = WallpaperDecodeCache()
    private let cache: NSCache<NSString, UIImage> = {
        let c = NSCache<NSString, UIImage>()
        c.countLimit = 24
        c.totalCostLimit = 16 * 1024 * 1024
        return c
    }()
    private let decodeQueue = DispatchQueue(label: "io.qlink.ios.wallpaper.decode", qos: .utility)

    private func cacheKey(for raw: String) -> NSString {
        NSString(string: String(raw.prefix(64)) + "_\(raw.count)")
    }

    func cachedImage(for dataUri: String?) -> UIImage? {
        guard let raw = dataUri, !raw.isEmpty else { return nil }
        return cache.object(forKey: cacheKey(for: raw))
    }

    func decodeAsync(dataUri: String?, completion: @escaping @Sendable (UIImage?) -> Void) {
        guard let raw = dataUri, !raw.isEmpty else {
            completion(nil)
            return
        }
        let key = cacheKey(for: raw)
        if let hit = cache.object(forKey: key) {
            completion(hit)
            return
        }
        decodeQueue.async { [weak self] in
            guard let self else { return }
            let b64: String
            if let comma = raw.firstIndex(of: ",") {
                b64 = String(raw[raw.index(after: comma)...])
            } else {
                b64 = raw
            }
            guard let data = Data(base64Encoded: b64, options: .ignoreUnknownCharacters),
                  let rawImg = UIImage(data: data) else {
                completion(nil)
                return
            }
            // Downsample large desktop wallpapers (e.g. 1080p/4K) to card-friendly thumbnail size
            let maxDim: CGFloat = 480
            let img: UIImage
            let maxSide = max(rawImg.size.width, rawImg.size.height)
            if maxSide > maxDim {
                let scale = maxDim / maxSide
                let targetSize = CGSize(width: rawImg.size.width * scale, height: rawImg.size.height * scale)
                let renderer = UIGraphicsImageRenderer(size: targetSize)
                img = renderer.image { _ in
                    rawImg.draw(in: CGRect(origin: .zero, size: targetSize))
                }
            } else {
                img = rawImg
            }
            let cost = Int(img.size.width * img.size.height * img.scale * img.scale * 4)
            self.cache.setObject(img, forKey: key, cost: cost)
            completion(img)
        }
    }
}

struct DeviceRealWallpaperView: View {
    let wallpaperB64: String?
    let isDesktop: Bool
    let online: Bool
    @State private var decodedImage: UIImage?

    var body: some View {
        let activeImage = decodedImage ?? WallpaperDecodeCache.shared.cachedImage(for: wallpaperB64)
        GeometryReader { geo in
            if let img = activeImage {
                ZStack {
                    Image(uiImage: img)
                        .resizable()
                        .aspectRatio(contentMode: .fill)
                        .frame(width: geo.size.width, height: geo.size.height)
                        .saturation(online ? 1.0 : 0.25)
                        .brightness(online ? 0.0 : -0.18)
                        .clipped()
                    LinearGradient(
                        colors: [Color.black.opacity(0.06), Color.black.opacity(0.28)],
                        startPoint: .top,
                        endPoint: .bottom
                    )
                }
            } else {
                DeviceWallpaperArt(isDesktop: isDesktop, online: online)
            }
        }
        .clipped()
        .task(id: wallpaperB64) {
            if let hit = WallpaperDecodeCache.shared.cachedImage(for: wallpaperB64) {
                decodedImage = hit
                return
            }
            let uri = wallpaperB64
            let img: UIImage? = await withCheckedContinuation { cont in
                WallpaperDecodeCache.shared.decodeAsync(dataUri: uri) { result in
                    cont.resume(returning: result)
                }
            }
            if !Task.isCancelled {
                decodedImage = img
            }
        }
    }
}

/// UU-Remote style sleek modeled mouse button icon (highlights Left / Middle / Right without any text).
struct UuMouseButtonIcon: View {
    enum Zone { case left, middle, right }
    let zone: Zone
    var size: CGFloat = 24

    var body: some View {
        let w = size * 0.72
        let h = size
        let accent = Color(red: 0.22, green: 0.74, blue: 1.0)

        ZStack {
            // Outer sculpted mouse body shell
            RoundedRectangle(cornerRadius: w * 0.48, style: .continuous)
                .fill(Color.white.opacity(0.14))
                .frame(width: w, height: h)

            // Top button halves clipped inside the mouse body
            VStack(spacing: 0) {
                HStack(spacing: 1.2) {
                    Rectangle()
                        .fill(zone == .left ? accent : Color.white.opacity(0.20))
                    Rectangle()
                        .fill(zone == .right ? accent : Color.white.opacity(0.20))
                }
                .frame(height: h * 0.44)
                Rectangle()
                    .fill(Color.white.opacity(0.08))
            }
            .frame(width: w, height: h)
            .clipShape(RoundedRectangle(cornerRadius: w * 0.48, style: .continuous))

            // Subtle horizontal waist divider
            Rectangle()
                .fill(Color.black.opacity(0.32))
                .frame(width: w, height: 1.0)
                .offset(y: -h * 0.06)

            // Center scroll wheel pill (highlighted bright when .middle)
            Capsule()
                .fill(zone == .middle ? accent : Color.white.opacity(0.85))
                .frame(width: max(2.6, w * 0.20), height: h * 0.23)
                .shadow(color: zone == .middle ? accent.opacity(0.65) : .clear, radius: 3)
                .offset(y: -h * 0.22)

            // Crisp outer rim
            RoundedRectangle(cornerRadius: w * 0.48, style: .continuous)
                .strokeBorder(Color.white.opacity(0.72), lineWidth: 1.2)
                .frame(width: w, height: h)
        }
        .frame(width: size, height: size)
    }
}

/// Pure minimalist 4-bar network signal indicator (shown when detailed HUD stats are OFF).
struct NetworkSignalBarsView: View {
    let connected: Bool
    let rttMs: Float
    var lossPct: Float = 0

    private var activeBars: Int {
        guard connected, rttMs.isFinite, rttMs > 0, rttMs < 3_600_000 else { return 0 }
        if rttMs >= 160 || lossPct >= 8 { return 1 }
        if rttMs >= 85 || lossPct >= 3 { return 2 }
        if rttMs >= 35 || lossPct >= 1 { return 3 }
        return 4
    }

    private var barColor: Color {
        guard connected else { return Color(red: 1.0, green: 0.62, blue: 0.04) }
        switch activeBars {
        case 4: return Color(red: 0.19, green: 0.82, blue: 0.35)
        case 3: return Color(red: 0.52, green: 0.85, blue: 0.24)
        case 2: return Color(red: 1.0, green: 0.62, blue: 0.04)
        default: return Color(red: 1.0, green: 0.27, blue: 0.23)
        }
    }

    var body: some View {
        HStack(alignment: .bottom, spacing: 2.2) {
            ForEach(1...4, id: \.self) { idx in
                RoundedRectangle(cornerRadius: 1.2, style: .continuous)
                    .fill(idx <= activeBars ? barColor : Color.white.opacity(0.26))
                    .frame(width: 3.0, height: CGFloat(4 + idx * 3))
            }
        }
        .frame(height: 16, alignment: .bottom)
    }
}

// Use only space that is neither visible chrome nor a hardware safe inset.
enum WaitingStatusGeometry {
    static func centerShift(trailingReserve: CGFloat, bottomReserve: CGFloat,
                            safeTrailing: CGFloat, safeBottom: CGFloat) -> CGSize {
        CGSize(width: max(0, trailingReserve - safeTrailing) / 2,
               height: max(0, bottomReserve - safeBottom) / 2)
    }
}

/// Exact Image-2 pure-black connecting overlay with rotating white dual-arc spinner, small Chinese status, & "退出远控" pill.
struct IOSBlackConnectingOverlay: View {
    let statusText: String
    var stageIndex: Int = -1
    var showReconnect: Bool = false
    var onReconnect: (() -> Void)? = nil
    var contentInsets = EdgeInsets()
    var statusCenterShift = CGSize.zero
    let onExit: () -> Void
    @State private var spinning = false

    var body: some View {
        let trimmedStatus = statusText.trimmingCharacters(in: .whitespacesAndNewlines)
        let displayStatus = trimmedStatus.isEmpty ? "连接信令服务..." : trimmedStatus
        ZStack {
            Color.black.ignoresSafeArea()
            GeometryReader { geo in
                ScrollView(.vertical, showsIndicators: false) {
                    statusContent(displayStatus: displayStatus)
                        .frame(width: geo.size.width)
                        .frame(minHeight: geo.size.height)
                }
            }
            .padding(contentInsets)
        }
    }

    @ViewBuilder
    private func statusContent(displayStatus: String) -> some View {
        StatusLayout(statusCenterShift: statusCenterShift) {
            ZStack {
                if showReconnect {
                    Image(systemName: "wifi.exclamationmark")
                        .font(.system(size: 24, weight: .semibold))
                        .foregroundStyle(Color.orange.opacity(0.92))
                        .frame(width: 44, height: 44)
                        .background(Color.white.opacity(0.10), in: Circle())
                } else {
                    ZStack {
                        Circle()
                            .trim(from: 0.04, to: 0.42)
                            .stroke(Color.white, style: StrokeStyle(lineWidth: 2.8, lineCap: .round))
                        Circle()
                            .trim(from: 0.54, to: 0.92)
                            .stroke(Color.white, style: StrokeStyle(lineWidth: 2.8, lineCap: .round))
                    }
                    .frame(width: 34, height: 34)
                    .rotationEffect(.degrees(spinning ? 360 : 0))
                    .onAppear {
                        withAnimation(.linear(duration: 1.0).repeatForever(autoreverses: false)) {
                            spinning = true
                        }
                    }
                    .onDisappear {
                        spinning = false
                    }
                }
            }

            Text(displayStatus)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(.white.opacity(0.86))
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 28)
                .transaction { $0.animation = nil }

            VStack(spacing: 0) {
                if stageIndex >= 0 && !showReconnect {
                    HStack(spacing: 6) {
                        ForEach(0..<5, id: \.self) { idx in
                            let isCurrent = idx == stageIndex
                            let isDone = idx < stageIndex
                            Capsule()
                                .fill(
                                    isCurrent
                                        ? Color(red: 0.22, green: 0.52, blue: 1.0)
                                        : (isDone ? Color.white.opacity(0.75) : Color.white.opacity(0.22))
                                )
                                .frame(width: isCurrent ? 16 : 5, height: 5)
                        }
                    }
                    .padding(.top, 12)
                    .animation(.easeInOut(duration: 0.22), value: stageIndex)
                }
            }

            VStack(spacing: 10) {
                if showReconnect, let onReconnect {
                    Button(action: onReconnect) {
                        Text("重新连接")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(width: 136, height: 40)
                            .background(Color(red: 0.0, green: 0.48, blue: 1.0), in: Capsule())
                    }
                    .buttonStyle(.plain)
                }

                Button(action: onExit) {
                    Text("退出远控")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 136, height: 40)
                        .background(Color(white: 0.22), in: Capsule())
                }
                .buttonStyle(.plain)
            }
        }
    }

    // Status text, not the combined height of the spinner and buttons, is the anchor.
    // The footer can move toward the bottom in short windows before scrolling is needed.
    private enum StatusGeometry {
        static func minimumHeight(_ sizes: [CGSize]) -> CGFloat {
            sizes.reduce(CGFloat.zero) { $0 + $1.height } + 14 + 8
        }

        static func visualShift(requested: CGSize, tops: [CGFloat], sizes: [CGSize]) -> CGSize {
            // In a very short or scrolling viewport retain the existing footer clearance.
            let spare = max(0, tops[3] - (tops[2] + sizes[2].height + 8))
            return CGSize(width: requested.width, height: min(requested.height, spare))
        }

        static func tops(in bounds: CGRect, sizes s: [CGSize]) -> [CGFloat] {
            let lastTextTop = bounds.maxY - s[1].height - s[2].height - 8 - s[3].height
            let textTop = min(max(bounds.midY - s[1].height / 2, bounds.minY + s[0].height + 14), lastTextTop)
            let indicatorTop = textTop + s[1].height
            let footerTop = max(indicatorTop + s[2].height + 8, bounds.maxY - 72 - s[3].height)
            return [textTop - 14 - s[0].height, textTop, indicatorTop, footerTop]
        }
    }

    private struct StatusLayout: Layout {
        let statusCenterShift: CGSize
        private func sizes(_ subviews: Subviews, width: CGFloat) -> [CGSize] {
            let fit = ProposedViewSize(width: width, height: nil)
            return subviews.map { $0.sizeThatFits(fit) }
        }

        func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
            let width = proposal.width.flatMap { $0.isFinite ? $0 : nil }
                ?? subviews.map { $0.sizeThatFits(.unspecified).width }.max() ?? 0
            let s = sizes(subviews, width: width)
            let minHeight = StatusGeometry.minimumHeight(s)
            let height = proposal.height.flatMap { $0.isFinite ? $0 : nil } ?? minHeight
            return CGSize(width: width, height: max(height, minHeight))
        }

        func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
            let s = sizes(subviews, width: bounds.width)
            let tops = StatusGeometry.tops(in: bounds, sizes: s)
            let fit = ProposedViewSize(width: bounds.width, height: nil)
            let shift = StatusGeometry.visualShift(requested: statusCenterShift, tops: tops, sizes: s)
            for (index, pair) in zip(subviews, tops).enumerated() {
                // The fourth row contains the buttons. Never move their rendered or hit-test bounds.
                let dx = index < 3 ? shift.width : 0
                let dy = index < 3 ? shift.height : 0
                pair.0.place(at: CGPoint(x: bounds.midX + dx, y: pair.1 + dy), anchor: .top, proposal: fit)
            }
        }
    }
}

/// Clean pure-black overlay for one-click Remote Host Update (matches IOSBlackConnectingOverlay aesthetic).
struct IOSBlackHostUpdateOverlay: View {
    let statusText: String
    let progress: Double // 0.0 ... 1.0
    let stageIndex: Int  // 0 checking, 1 downloading, 2 verifying, 3 installing, 4 restarting
    let failed: Bool
    let onDismiss: () -> Void
    let onExit: () -> Void
    @State private var spinning = false

    private var stageIconName: String {
        switch stageIndex {
        case 0: return "magnifyingglass"
        case 1: return "arrow.down"
        case 2: return "checkmark.shield"
        case 3: return "gearshape"
        default: return "arrow.triangle.2.circlepath"
        }
    }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            VStack(spacing: 0) {
                Spacer()

                ZStack {
                    if failed {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.system(size: 30, weight: .medium))
                            .foregroundStyle(Color(red: 1.0, green: 0.45, blue: 0.40))
                    } else {
                        ZStack {
                            Circle()
                                .trim(from: 0.04, to: 0.42)
                                .stroke(Color.white, style: StrokeStyle(lineWidth: 2.8, lineCap: .round))
                            Circle()
                                .trim(from: 0.54, to: 0.92)
                                .stroke(Color.white, style: StrokeStyle(lineWidth: 2.8, lineCap: .round))
                        }
                        .rotationEffect(.degrees(spinning ? 360 : 0))

                        Image(systemName: stageIconName)
                            .font(.system(size: 14.5, weight: .semibold))
                            .foregroundStyle(.white.opacity(0.92))
                    }
                }
                .frame(width: 40, height: 40)
                .onAppear {
                    withAnimation(.linear(duration: 1.0).repeatForever(autoreverses: false)) {
                        spinning = true
                    }
                }

                Text(statusText.isEmpty ? "正在准备更新被控端..." : statusText)
                    .font(.system(size: 13.5, weight: .medium))
                    .foregroundStyle(.white.opacity(0.90))
                    .multilineTextAlignment(.center)
                    .padding(.top, 16)
                    .padding(.horizontal, 30)

                if !failed {
                    GeometryReader { geo in
                        ZStack(alignment: .leading) {
                            Capsule()
                                .fill(Color.white.opacity(0.16))
                            Capsule()
                                .fill(Color(red: 0.22, green: 0.56, blue: 1.0))
                                .frame(width: max(8, geo.size.width * min(1.0, max(0.02, progress))))
                        }
                    }
                    .frame(width: 176, height: 4)
                    .padding(.top, 14)
                    .animation(.easeOut(duration: 0.22), value: progress)

                    HStack(spacing: 6) {
                        ForEach(0..<5, id: \.self) { idx in
                            let isCurrent = idx == stageIndex
                            let isDone = idx < stageIndex
                            Capsule()
                                .fill(
                                    isCurrent
                                        ? Color(red: 0.22, green: 0.56, blue: 1.0)
                                        : (isDone ? Color.white.opacity(0.75) : Color.white.opacity(0.22))
                                )
                                .frame(width: isCurrent ? 16 : 5, height: 5)
                        }
                    }
                    .padding(.top, 12)
                    .animation(.easeInOut(duration: 0.22), value: stageIndex)
                }

                Spacer()

                VStack(spacing: 10) {
                    if failed {
                        Button(action: onDismiss) {
                            Text("返回桌面")
                                .font(.system(size: 14, weight: .semibold))
                                .foregroundStyle(.white)
                                .frame(width: 136, height: 40)
                                .background(Color(red: 0.0, green: 0.48, blue: 1.0), in: Capsule())
                        }
                        .buttonStyle(.plain)
                    } else {
                        Button(action: onExit) {
                            Text("退出远控")
                                .font(.system(size: 14, weight: .semibold))
                                .foregroundStyle(.white)
                                .frame(width: 136, height: 40)
                                .background(Color(white: 0.22), in: Capsule())
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.bottom, 72)
            }
        }
    }
}

/// Native Windows 11 scale dynamic virtual cursor (compact, crisp, animated loading states, minimal obstruction).
/// `shapeId`: 0=Arrow, 1=IBeam, 2=Hand, 3=Wait(animated), 4=Crosshair, 5=SizeNS, 6=SizeWE, 7=SizeNWSE, 8=SizeNESW,
/// 9=SizeAll, 10=No, 11=AppStarting(arrow+animated ring), 12=MiddleClickAutoScroll
struct RemoteCursorArrowView: View {
    var shapeId: Int = 0
    var isDragging: Bool = false
    @State private var spinBusy = false

    var hotspotOffset: CGSize {
        switch shapeId {
        // Arrow tip at (0.8, 0.8) inside 11.5x16.5 frame -> center (5.75, 8.25) => exact offset (4.95, 7.45)
        case 0: return CGSize(width: 4.95, height: 7.45)
        // Pointing hand tip at top-left ~(3.5, 1.5) inside 14x15 frame -> center (7.0, 7.5) => (3.5, 6.0)
        case 2: return CGSize(width: 3.5, height: 6.0)
        // AppStarting HStack: 11 + 1 + 9 = 21.0 wide x 16.5 tall -> center (10.5, 8.25) => (9.7, 7.45)
        case 11: return CGSize(width: 9.7, height: 7.45)
        default: return .zero
        }
    }

    private var arrowPath: Path {
        Path { p in
            p.move(to: CGPoint(x: 0.8, y: 0.8))
            p.addLine(to: CGPoint(x: 0.8, y: 13.8))
            p.addLine(to: CGPoint(x: 3.9, y: 10.9))
            p.addLine(to: CGPoint(x: 6.2, y: 15.6))
            p.addLine(to: CGPoint(x: 7.8, y: 14.8))
            p.addLine(to: CGPoint(x: 5.5, y: 10.1))
            p.addLine(to: CGPoint(x: 10.0, y: 10.1))
            p.closeSubpath()
        }
    }

    var body: some View {
        let dragBlue = Color(red: 0.08, green: 0.52, blue: 1.0)
        ZStack {
            switch shapeId {
            case 1: // Slim native Windows 11 I-Beam
                ZStack {
                    Path { p in
                        p.move(to: CGPoint(x: 2.5, y: 1.0)); p.addLine(to: CGPoint(x: 8.5, y: 1.0))
                        p.move(to: CGPoint(x: 5.5, y: 1.0)); p.addLine(to: CGPoint(x: 5.5, y: 14.5))
                        p.move(to: CGPoint(x: 2.5, y: 14.5)); p.addLine(to: CGPoint(x: 8.5, y: 14.5))
                    }
                    .stroke(
                        isDragging ? dragBlue : Color.white.opacity(0.92),
                        style: StrokeStyle(lineWidth: isDragging ? 2.9 : 2.6, lineCap: .round)
                    )
                    Path { p in
                        p.move(to: CGPoint(x: 2.5, y: 1.0)); p.addLine(to: CGPoint(x: 8.5, y: 1.0))
                        p.move(to: CGPoint(x: 5.5, y: 1.0)); p.addLine(to: CGPoint(x: 5.5, y: 14.5))
                        p.move(to: CGPoint(x: 2.5, y: 14.5)); p.addLine(to: CGPoint(x: 8.5, y: 14.5))
                    }
                    .stroke(Color.black.opacity(0.92), style: StrokeStyle(lineWidth: 1.15, lineCap: .round))
                }
                .frame(width: 11, height: 15.5)

            case 2: // Compact refined Windows 11 pointing hand
                Image(systemName: "hand.point.up.left.fill")
                    .font(.system(size: 13.5, weight: .regular))
                    .foregroundStyle(isDragging ? Color(red: 0.86, green: 0.94, blue: 1.0) : .white)
                    .frame(width: 14, height: 15)
                    .shadow(color: isDragging ? dragBlue : .black.opacity(0.95), radius: isDragging ? 1.05 : 0.65, x: 0, y: 0)
                    .shadow(color: isDragging ? dragBlue.opacity(0.6) : .black.opacity(0.4), radius: isDragging ? 1.8 : 1.2, x: 0.3, y: 0.7)

            case 3: // Smoothly animated Windows 11 Busy / Wait spinner
                ZStack {
                    Circle().stroke(Color.white.opacity(0.28), lineWidth: 2.0)
                    Circle()
                        .trim(from: 0.0, to: 0.72)
                        .stroke(
                            AngularGradient(
                                colors: [dragBlue, Color(red: 0.35, green: 0.78, blue: 1.0)],
                                center: .center
                            ),
                            style: StrokeStyle(lineWidth: 2.0, lineCap: .round)
                        )
                        .rotationEffect(.degrees(spinBusy ? 360 : 0))
                }
                .frame(width: 13, height: 13)
                .onAppear {
                    spinBusy = false
                    withAnimation(.linear(duration: 0.85).repeatForever(autoreverses: false)) {
                        spinBusy = true
                    }
                }

            case 4: // Fine Crosshair
                ZStack {
                    Path { p in
                        p.move(to: CGPoint(x: 7, y: 0.5)); p.addLine(to: CGPoint(x: 7, y: 13.5))
                        p.move(to: CGPoint(x: 0.5, y: 7)); p.addLine(to: CGPoint(x: 13.5, y: 7))
                    }
                    .stroke(isDragging ? dragBlue : Color.white.opacity(0.9), lineWidth: isDragging ? 2.8 : 2.2)
                    Path { p in
                        p.move(to: CGPoint(x: 7, y: 0.5)); p.addLine(to: CGPoint(x: 7, y: 13.5))
                        p.move(to: CGPoint(x: 0.5, y: 7)); p.addLine(to: CGPoint(x: 13.5, y: 7))
                    }
                    .stroke(Color.black.opacity(0.92), lineWidth: 1.0)
                }
                .frame(width: 14, height: 14)

            case 5, 6, 7, 8: // Slim Resize double-arrows (NS, WE, NWSE, NESW)
                let deg: Double = (shapeId == 5) ? 0 : (shapeId == 6 ? 90 : (shapeId == 7 ? -45 : 45))
                Image(systemName: "arrow.up.and.down")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(isDragging ? Color(red: 0.86, green: 0.94, blue: 1.0) : .white)
                    .rotationEffect(.degrees(deg))
                    .shadow(color: isDragging ? dragBlue : .black.opacity(0.95), radius: isDragging ? 1.05 : 0.7, x: 0, y: 0)

            case 9: // Slim 4-way Move / SizeAll
                Image(systemName: "arrow.up.and.down.and.arrow.left.and.right")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(isDragging ? Color(red: 0.86, green: 0.94, blue: 1.0) : .white)
                    .shadow(color: isDragging ? dragBlue : .black.opacity(0.95), radius: isDragging ? 1.05 : 0.7, x: 0, y: 0)

            case 10: // Compact Forbidden / No
                Image(systemName: "nosign")
                    .font(.system(size: 12.5, weight: .bold))
                    .foregroundStyle(Color(red: 0.92, green: 0.22, blue: 0.22))
                    .background(Color.white.opacity(0.95).clipShape(Circle()).padding(1.5))

            case 11: // AppStarting: compact arrow + animated mini blue spinner
                HStack(alignment: .top, spacing: 1) {
                    arrowPath
                        .fill(Color.white)
                        .overlay(
                            arrowPath.stroke(
                                isDragging ? dragBlue : Color.black.opacity(0.9),
                                lineWidth: isDragging ? 1.35 : 0.9
                            )
                        )
                        .frame(width: 11, height: 16.5, alignment: .topLeading)
                    ZStack {
                        Circle().stroke(Color.white.opacity(0.28), lineWidth: 1.5)
                        Circle()
                            .trim(from: 0.0, to: 0.7)
                            .stroke(Color(red: 0.14, green: 0.58, blue: 1.0), style: StrokeStyle(lineWidth: 1.5, lineCap: .round))
                            .rotationEffect(.degrees(spinBusy ? 360 : 0))
                    }
                    .frame(width: 9, height: 9)
                    .padding(.top, 1)
                }
                .onAppear {
                    spinBusy = false
                    withAnimation(.linear(duration: 0.85).repeatForever(autoreverses: false)) {
                        spinBusy = true
                    }
                }

            case 12: // Middle-Click Auto-Scroll Compass (native Windows middle-button icon)
                ZStack {
                    Circle()
                        .fill(Color.white.opacity(0.86))
                        .overlay(Circle().stroke(Color.black.opacity(0.65), lineWidth: 0.9))
                        .frame(width: 17, height: 17)
                    Circle()
                        .fill(Color.black.opacity(0.85))
                        .frame(width: 2.6, height: 2.6)
                    Image(systemName: "arrowtriangle.up.fill").font(.system(size: 3.4)).foregroundStyle(.black.opacity(0.82)).offset(y: -5.2)
                    Image(systemName: "arrowtriangle.down.fill").font(.system(size: 3.4)).foregroundStyle(.black.opacity(0.82)).offset(y: 5.2)
                    Image(systemName: "arrowtriangle.left.fill").font(.system(size: 3.4)).foregroundStyle(.black.opacity(0.82)).offset(x: -5.2)
                    Image(systemName: "arrowtriangle.right.fill").font(.system(size: 3.4)).foregroundStyle(.black.opacity(0.82)).offset(x: 5.2)
                }

            default: // Compact native Windows 11 crisp arrow
                arrowPath
                    .fill(Color.white)
                    .overlay(
                        arrowPath.stroke(
                            isDragging ? dragBlue : Color.black.opacity(0.9),
                            lineWidth: isDragging ? 1.4 : 0.9
                        )
                    )
                    .frame(width: 11.5, height: 16.5, alignment: .topLeading)
            }
        }
        .shadow(
            color: isDragging ? Color(red: 0.10, green: 0.54, blue: 1.0).opacity(0.82) : .black.opacity(0.32),
            radius: isDragging ? 2.2 : 1.0,
            x: isDragging ? 0 : 0.25,
            y: isDragging ? 0 : 0.5
        )
        .shadow(
            color: isDragging ? Color(red: 0.14, green: 0.58, blue: 1.0).opacity(0.42) : .clear,
            radius: isDragging ? 4.5 : 0,
            x: 0,
            y: 0
        )
        .allowsHitTesting(false)
    }
}

/// Smooth shimmer skeleton card for initial device list load.
struct DeviceCardSkeletonView: View {
    @State private var shimmer = false

    var body: some View {
        HStack(spacing: 0) {
            Rectangle()
                .fill(Color(red: 0.90, green: 0.92, blue: 0.95))
                .frame(width: 136, height: 92)
                .clipShape(SelectiveCornerShape(corners: [.topLeft, .bottomLeft], radius: 16))
            VStack(alignment: .leading, spacing: 10) {
                RoundedRectangle(cornerRadius: 6)
                    .fill(Color(red: 0.90, green: 0.92, blue: 0.95))
                    .frame(width: 112, height: 15)
                RoundedRectangle(cornerRadius: 5)
                    .fill(Color(red: 0.93, green: 0.94, blue: 0.96))
                    .frame(width: 82, height: 11)
            }
            .padding(.horizontal, 14)
            Spacer()
        }
        .frame(height: 92)
        .background(Color.white, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .opacity(shimmer ? 0.52 : 1.0)
        .onAppear {
            withAnimation(.easeInOut(duration: 0.9).repeatForever(autoreverses: true)) {
                shimmer = true
            }
        }
    }
}

/// Dedicated pan recognizer subclass so multiple edge-swipe hosts never block each other.
private final class EdgeSwipePanGestureRecognizer: UIPanGestureRecognizer {}

/// Non-blocking UIView anchor that attaches a window-level left-edge pan recognizer.
/// Because `isUserInteractionEnabled = false`, it NEVER blocks taps on leading buttons (e.g. Back),
/// and because `shouldReceive(touch)` captures the true initial touch-down X before pan hysteresis,
/// left-to-right swipes succeed reliably even over ScrollViews / Lists.
private final class EdgeSwipeAnchorView: UIView {
    var onWindowChanged: ((UIWindow?) -> Void)?

    override func willMove(toWindow newWindow: UIWindow?) {
        super.willMove(toWindow: newWindow)
        if newWindow == nil {
            onWindowChanged?(nil)
        }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        onWindowChanged?(window)
    }
}

private struct ScreenEdgePanStrip: UIViewRepresentable {
    var enabled: Bool
    let onChanged: (CGFloat) -> Void
    let onEnded: (CGFloat, CGFloat) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(enabled: enabled, onChanged: onChanged, onEnded: onEnded)
    }

    func makeUIView(context: Context) -> EdgeSwipeAnchorView {
        let view = EdgeSwipeAnchorView(frame: .zero)
        view.backgroundColor = .clear
        view.isUserInteractionEnabled = false
        let coordinator = context.coordinator
        coordinator.anchorView = view
        view.onWindowChanged = { [weak coordinator] win in
            coordinator?.attach(to: win)
        }
        return view
    }

    func updateUIView(_ uiView: EdgeSwipeAnchorView, context: Context) {
        let coordinator = context.coordinator
        coordinator.anchorView = uiView
        coordinator.enabled = enabled
        coordinator.onChanged = onChanged
        coordinator.onEnded = onEnded
        coordinator.pan?.isEnabled = enabled
        if uiView.window != nil && coordinator.attachedWindow !== uiView.window {
            coordinator.attach(to: uiView.window)
        }
    }

    static func dismantleUIView(_ uiView: EdgeSwipeAnchorView, coordinator: Coordinator) {
        uiView.onWindowChanged = nil
        coordinator.detach()
    }

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var enabled: Bool
        var onChanged: (CGFloat) -> Void
        var onEnded: (CGFloat, CGFloat) -> Void
        weak var anchorView: EdgeSwipeAnchorView?
        weak var attachedWindow: UIWindow?
        var pan: EdgeSwipePanGestureRecognizer?

        private static let edgeHitWidth: CGFloat = 44

        init(enabled: Bool, onChanged: @escaping (CGFloat) -> Void, onEnded: @escaping (CGFloat, CGFloat) -> Void) {
            self.enabled = enabled
            self.onChanged = onChanged
            self.onEnded = onEnded
        }

        deinit {
            detach()
        }

        func attach(to window: UIWindow?) {
            if attachedWindow === window { return }
            detach()
            guard let window else { return }
            let recognizer = EdgeSwipePanGestureRecognizer(target: self, action: #selector(handlePan(_:)))
            recognizer.maximumNumberOfTouches = 1
            recognizer.cancelsTouchesInView = true
            recognizer.delaysTouchesBegan = false
            recognizer.isEnabled = enabled
            recognizer.delegate = self
            window.addGestureRecognizer(recognizer)
            self.pan = recognizer
            self.attachedWindow = window
        }

        func detach() {
            if let recognizer = pan {
                recognizer.view?.removeGestureRecognizer(recognizer)
                recognizer.delegate = nil
            }
            pan = nil
            attachedWindow = nil
        }

        private func isPointInLeadingEdge(_ pt: CGPoint, bounds: CGRect) -> Bool {
            guard bounds.width > 0, bounds.height > 0 else { return false }
            return pt.y >= 0 && pt.y <= bounds.height && pt.x >= -8 && pt.x <= Self.edgeHitWidth
        }

        func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
            guard enabled,
                  let anchor = anchorView,
                  anchor.window != nil,
                  !anchor.isHidden,
                  anchor.alpha > 0.01 else { return false }
            if touch.view is UISlider { return false }
            let pt = touch.location(in: anchor)
            return isPointInLeadingEdge(pt, bounds: anchor.bounds)
        }

        func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
            guard enabled,
                  let pan = gestureRecognizer as? UIPanGestureRecognizer,
                  let anchor = anchorView,
                  let root = anchor.window else { return false }
            let cur = pan.location(in: anchor)
            let trAnchor = pan.translation(in: anchor)
            let start = CGPoint(x: cur.x - trAnchor.x, y: cur.y - trAnchor.y)
            guard isPointInLeadingEdge(start, bounds: anchor.bounds) else { return false }
            let v = pan.velocity(in: root)
            let tr = pan.translation(in: root)
            let rightwardByVelocity = v.x > 25 && v.x > abs(v.y) * 1.05
            let rightwardByTranslation = tr.x > 5 && tr.x > abs(tr.y) * 1.05
            return rightwardByVelocity || rightwardByTranslation
        }

        func gestureRecognizer(
            _ gestureRecognizer: UIGestureRecognizer,
            shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
        ) -> Bool {
            return false
        }

        func gestureRecognizer(
            _ gestureRecognizer: UIGestureRecognizer,
            shouldBeRequiredToFailBy otherGestureRecognizer: UIGestureRecognizer
        ) -> Bool {
            guard enabled,
                  let anchor = anchorView,
                  anchor.window != nil,
                  !(otherGestureRecognizer is EdgeSwipePanGestureRecognizer) else { return false }
            let loc = gestureRecognizer.location(in: anchor)
            guard isPointInLeadingEdge(loc, bounds: anchor.bounds) else { return false }
            if otherGestureRecognizer is UIPanGestureRecognizer {
                return true
            }
            let typeName = String(describing: type(of: otherGestureRecognizer))
            return typeName.contains("Pan") || typeName.contains("Drag") || typeName.contains("Scroll")
        }

        @objc func handlePan(_ gr: UIPanGestureRecognizer) {
            guard let root = gr.view else { return }
            let t = gr.translation(in: root)
            let dx = max(0, t.x)
            let vx = gr.velocity(in: root).x
            switch gr.state {
            case .began, .changed:
                onChanged(dx)
            case .ended:
                onEnded(dx, vx)
            case .cancelled, .failed:
                onEnded(0, 0)
            default:
                break
            }
        }
    }
}

/// Interactive iOS left-edge swipe-right-to-go-back modifier (no haptic feedback).
/// Uses a non-blocking window-level pan recognizer anchored to the view's leading 44pt edge
/// so ScrollViews NEVER cancel it, buttons stay tappable, and it can NEVER get stuck halfway.
/// Strictly NEVER attach to `IOSRemoteWorkspaceShell`.
struct EdgeSwipeBackModifier: ViewModifier {
    var enabled: Bool = true
    var onProgress: ((CGFloat) -> Void)? = nil
    let onBack: () -> Void

    @State private var dragOffset: CGFloat = 0
    @State private var isDragging = false
    @State private var isPopping = false

    func body(content: Content) -> some View {
        let screenW = max(320, QlinkOrientationManager.currentWindowBounds().width)
        content
            .offset(x: dragOffset)
            .transaction { tx in
                if isDragging { tx.animation = nil }
            }
            .background {
                ScreenEdgePanStrip(
                    enabled: enabled && !isPopping,
                    onChanged: { dx in
                        guard !isPopping else { return }
                        isDragging = true
                        dragOffset = dx
                        let prog = min(1, max(0, dx / screenW))
                        onProgress?(prog)
                    },
                    onEnded: { dx, vx in
                        guard !isPopping else { return }
                        let shouldPop = dx >= screenW * 0.22 || (dx >= 24 && vx >= 320)
                        isDragging = false
                        if shouldPop {
                            isPopping = true
                            withAnimation(.interactiveSpring(response: 0.22, dampingFraction: 0.94)) {
                                dragOffset = screenW
                                onProgress?(1.0)
                            }
                            DispatchQueue.main.asyncAfter(deadline: .now() + 0.18) {
                                // Reset offset inside the same non-animated transaction so both
                                // removed overlays and persistent views (e.g. action drawer) stay aligned.
                                var tx = Transaction()
                                tx.disablesAnimations = true
                                withTransaction(tx) {
                                    onProgress?(0)
                                    onBack()
                                    dragOffset = 0
                                    isPopping = false
                                }
                            }
                        } else {
                            withAnimation(.interactiveSpring(response: 0.26, dampingFraction: 0.88)) {
                                dragOffset = 0
                                onProgress?(0)
                            }
                        }
                    }
                )
            }
            .onChange(of: enabled) { isEnabled in
                if !isEnabled {
                    dragOffset = 0
                    isDragging = false
                    isPopping = false
                }
            }
            .onDisappear {
                dragOffset = 0
                isDragging = false
                isPopping = false
                onProgress?(0)
            }
    }
}

extension View {
    func edgeSwipeBack(
        enabled: Bool = true,
        onProgress: ((CGFloat) -> Void)? = nil,
        onBack: @escaping () -> Void
    ) -> some View {
        modifier(EdgeSwipeBackModifier(enabled: enabled, onProgress: onProgress, onBack: onBack))
    }
}
