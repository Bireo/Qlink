import SwiftUI
import UIKit

/// Global programmatic orientation manager for Qlink iOS / iPadOS.
/// - iPhone: Portrait on Home; explicit Portrait / Landscape toggle inside Remote Session.
/// - iPad: Native free rotation (Portrait, UpsideDown, LandscapeLeft, LandscapeRight) across both Home and Remote Session.
final class QlinkOrientationManager {
    @MainActor
    static var isPad: Bool {
        UIDevice.current.userInterfaceIdiom == .pad
    }

    static var mask: UIInterfaceOrientationMask = UIDevice.current.userInterfaceIdiom == .pad ? .all : .portrait

    @MainActor
    static func currentWindowBounds() -> CGRect {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let win = scenes.flatMap { $0.windows }.first(where: { $0.isKeyWindow }) ?? scenes.first?.windows.first
        if let bounds = win?.bounds, bounds.width > 0, bounds.height > 0 {
            return bounds
        }
        return UIScreen.main.bounds
    }

    @MainActor
    static func isCurrentWindowLandscape() -> Bool {
        let b = currentWindowBounds()
        return b.width > b.height
    }

    @MainActor
    static func setLandscape(
        _ landscape: Bool,
        completion: ((Bool) -> Void)? = nil,
        onRejected: (() -> Void)? = nil
    ) {
        let target: UIInterfaceOrientationMask = landscape ? .landscape : .portrait
        let beforeLand = isCurrentWindowLandscape()
        // On iPad, always keep `.all` supported so physical rotation & Stage Manager never lock up,
        // while still honoring explicit rotation requests when supported by the scene.
        mask = isPad ? .all : target
        var reportedRejected = false
        let notifyRejected: @MainActor () -> Void = {
            guard !reportedRejected else { return }
            reportedRejected = true
            onRejected?()
        }
        if #available(iOS 16.0, *) {
            let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            if scenes.isEmpty {
                notifyRejected()
            }
            for windowScene in scenes {
                windowScene.keyWindow?.rootViewController?.setNeedsUpdateOfSupportedInterfaceOrientations()
                let prefs = UIWindowScene.GeometryPreferences.iOS(interfaceOrientations: target)
                windowScene.requestGeometryUpdate(prefs) { _ in
                    Task { @MainActor in
                        notifyRejected()
                    }
                }
            }
        } else if !isPad {
            let val = landscape ? UIInterfaceOrientation.landscapeRight.rawValue : UIInterfaceOrientation.portrait.rawValue
            UIDevice.current.setValue(val, forKey: "orientation")
            UIViewController.attemptRotationToDeviceOrientation()
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
            let settledLand = isCurrentWindowLandscape()
            completion?(settledLand)
            if landscape != beforeLand && settledLand != landscape {
                notifyRejected()
            }
        }
    }

    @MainActor
    static func resetToHomeDefault() {
        if isPad {
            mask = .all
            if #available(iOS 16.0, *) {
                for scene in UIApplication.shared.connectedScenes {
                    guard let windowScene = scene as? UIWindowScene else { continue }
                    windowScene.keyWindow?.rootViewController?.setNeedsUpdateOfSupportedInterfaceOrientations()
                }
            }
        } else {
            setLandscape(false)
        }
    }
}

final class QlinkAppDelegate: NSObject, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        supportedInterfaceOrientationsFor window: UIWindow?
    ) -> UIInterfaceOrientationMask {
        QlinkOrientationManager.mask
    }
}

@main
struct QlinkApp: App {
    @UIApplicationDelegateAdaptor(QlinkAppDelegate.self) private var appDelegate

    var body: some Scene {
        WindowGroup {
            RemoteDesktopView()
        }
    }
}
