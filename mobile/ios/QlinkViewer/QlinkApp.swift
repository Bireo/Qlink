import SwiftUI
import UIKit

/// Authoritative Root `UIHostingController` for Qlink iOS / iPadOS.
/// UIKit only queries `prefersPointerLocked` on the window's root view controller (or a child
/// explicitly returned by `childViewControllerForPointerLock`, which stock `UIHostingController`
/// does not expose). Hosting `RemoteDesktopView` directly in this root controller ensures real
/// OS-level pointer lock and live `UIPointerLockState` tracking with zero ObjC swizzling.
@MainActor
final class QlinkRootHostingController<Content: View>: UIHostingController<Content> {
    override var prefersPointerLocked: Bool {
        QlinkPointerLockManager.shared.isPointerLockPreferred
    }

    override var supportedInterfaceOrientations: UIInterfaceOrientationMask {
        QlinkOrientationManager.mask
    }
}

/// Manages real UIKit Pointer Lock requests and observes `UIPointerLockState.didChangeNotification`
/// so callers know whether iOS/iPadOS actually granted hardware pointer capture.
final class QlinkPointerLockManager: ObservableObject {
    static let shared = QlinkPointerLockManager()

    @Published private(set) var isPointerLockPreferred: Bool = false
    @Published private(set) var isSystemLocked: Bool = false

    private weak var rootController: UIViewController?
    private var lockObserver: NSObjectProtocol?

    private init() {
        lockObserver = NotificationCenter.default.addObserver(
            forName: UIPointerLockState.didChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.refreshSystemLockState()
            }
        }
    }

    @MainActor
    func attachRootController(_ vc: UIViewController, scene: UIWindowScene) {
        rootController = vc
        isSystemLocked = scene.pointerLockState?.isLocked ?? false
        vc.setNeedsUpdateOfPrefersPointerLocked()
    }

    @MainActor
    func refreshSystemLockState() {
        let locked = UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .contains { $0.pointerLockState?.isLocked == true }
        if isSystemLocked != locked {
            isSystemLocked = locked
        }
    }

    @MainActor
    static func setLocked(_ locked: Bool) {
        let mgr = shared
        if mgr.isPointerLockPreferred != locked {
            mgr.isPointerLockPreferred = locked
        }
        mgr.rootController?.setNeedsUpdateOfPrefersPointerLocked()
        for scene in UIApplication.shared.connectedScenes {
            guard let ws = scene as? UIWindowScene else { continue }
            for win in ws.windows {
                var vc = win.rootViewController
                while let cur = vc {
                    cur.setNeedsUpdateOfPrefersPointerLocked()
                    vc = cur.presentedViewController
                }
            }
        }
        mgr.refreshSystemLockState()
    }
}

/// Global programmatic orientation manager for Qlink iOS / iPadOS.
/// - iPhone: Portrait on Home; explicit Portrait / Landscape toggle inside Remote Session.
/// - iPad: Native free rotation (Portrait, UpsideDown, LandscapeLeft, LandscapeRight) across both Home and Remote Session.
@MainActor
final class QlinkOrientationManager {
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

final class QlinkSceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene else { return }
        let rootVC = QlinkRootHostingController(rootView: RemoteDesktopView())
        let win = UIWindow(windowScene: windowScene)
        win.rootViewController = rootVC
        win.makeKeyAndVisible()
        self.window = win
        QlinkPointerLockManager.shared.attachRootController(rootVC, scene: windowScene)
    }

    func sceneDidBecomeActive(_ scene: UIScene) {
        QlinkPointerLockManager.shared.refreshSystemLockState()
    }
}

@main
final class QlinkAppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        true
    }

    func application(
        _ application: UIApplication,
        configurationForConnecting connectingSceneSession: UISceneSession,
        options: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: "Default Configuration", sessionRole: connectingSceneSession.role)
        config.delegateClass = QlinkSceneDelegate.self
        return config
    }

    func application(
        _ application: UIApplication,
        supportedInterfaceOrientationsFor window: UIWindow?
    ) -> UIInterfaceOrientationMask {
        QlinkOrientationManager.mask
    }
}
