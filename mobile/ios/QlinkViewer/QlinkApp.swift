import SwiftUI
import UIKit

/// Global programmatic orientation manager for Qlink iOS (Portrait by default; Landscape toggle in Remote Session).
final class QlinkOrientationManager {
    static var mask: UIInterfaceOrientationMask = .portrait

    @MainActor
    static func setLandscape(_ landscape: Bool) {
        let target: UIInterfaceOrientationMask = landscape ? .landscape : .portrait
        mask = target
        if #available(iOS 16.0, *) {
            for scene in UIApplication.shared.connectedScenes {
                guard let windowScene = scene as? UIWindowScene else { continue }
                let prefs = UIWindowScene.GeometryPreferences.iOS(interfaceOrientations: target)
                windowScene.requestGeometryUpdate(prefs) { _ in }
                windowScene.keyWindow?.rootViewController?.setNeedsUpdateOfSupportedInterfaceOrientations()
            }
        } else {
            let val = landscape ? UIInterfaceOrientation.landscapeRight.rawValue : UIInterfaceOrientation.portrait.rawValue
            UIDevice.current.setValue(val, forKey: "orientation")
            UIViewController.attemptRotationToDeviceOrientation()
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
                .preferredColorScheme(.light)
        }
    }
}
