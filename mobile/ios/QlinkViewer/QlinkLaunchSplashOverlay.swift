import SwiftUI
import UIKit

/// Pixel-matched handoff overlay for `LaunchScreen.storyboard`.
/// Uses identical Size Class positioning and width rules across iPhone, iPad,
/// Portrait, Landscape, Split View, and Stage Manager so the transition from the
/// OS launch screen to the live app has zero jump and zero artificial wait.
struct QlinkLaunchSplashOverlay: View {
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @Environment(\.verticalSizeClass) private var verticalSizeClass

    private var lockupImage: UIImage? {
        if let img = UIImage(named: "LaunchLockup") {
            return img
        }
        if let path = Bundle.main.path(forResource: "LaunchLockup@3x", ofType: "png"),
           let img = UIImage(contentsOfFile: path) {
            return img
        }
        return nil
    }

    var body: some View {
        let isRegularPad = (horizontalSizeClass == .regular && verticalSizeClass == .regular)
        let isCompactHeight = (verticalSizeClass == .compact)
        let yRatio: CGFloat = isRegularPad ? 0.44 : (isCompactHeight ? 0.46 : 0.36)
        let targetWidth: CGFloat = isRegularPad ? 292 : 224

        GeometryReader { geo in
            let maxAllowedWidth = max(120, geo.size.width - 48)
            let resolvedWidth = min(targetWidth, maxAllowedWidth)
            let resolvedHeight = resolvedWidth * (260.0 / 900.0)

            ZStack {
                Color.white
                if let uiImage = lockupImage {
                    Image(uiImage: uiImage)
                        .resizable()
                        .interpolation(.high)
                        .aspectRatio(contentMode: .fit)
                        .frame(width: resolvedWidth, height: resolvedHeight)
                        .position(x: geo.size.width * 0.5, y: geo.size.height * yRatio)
                }
            }
            .frame(width: geo.size.width, height: geo.size.height)
        }
        .ignoresSafeArea()
        .accessibilityHidden(true)
    }
}
