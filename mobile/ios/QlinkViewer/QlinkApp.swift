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
/// - iPhone: portrait on Home and follow the first desktop frame on entry.
/// - iPad: Native free rotation (Portrait, UpsideDown, LandscapeLeft, LandscapeRight) across both Home and Remote Session.
@MainActor
final class QlinkOrientationManager {
    static var isPad: Bool {
        UIDevice.current.userInterfaceIdiom == .pad
    }

    static var mask: UIInterfaceOrientationMask = UIDevice.current.userInterfaceIdiom == .pad ? .all : .portrait
    private static var orientationRequest: UInt64 = 0

    static var activeScene: UIWindowScene? {
        let windows = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            .filter { $0.session.role == .windowApplication }
        return windows.first { $0.activationState == .foregroundActive && $0.windows.contains(where: { $0.isKeyWindow }) }
            ?? windows.first { $0.activationState == .foregroundActive }
            ?? windows.first { $0.activationState == .foregroundInactive }
    }

    static func orientForDesktop(aspect: CGFloat, completion: ((Bool) -> Void)? = nil) {
        guard aspect.isFinite, aspect > 1.05, let scene = activeScene else { return }
        if isPad {
            // Leave split windows and Stage Manager under the user's control.
            let window = currentWindowBounds().size
            let display = scene.screen.bounds.size
            guard abs(min(window.width, window.height) - min(display.width, display.height)) < 2,
                  abs(max(window.width, window.height) - max(display.width, display.height)) < 2,
                  window.height > window.width else { return }
        }
        setLandscape(true, completion: completion)
    }

    @MainActor
    static func currentWindowBounds() -> CGRect {
        let scene = activeScene
        let win = scene?.windows.first(where: { $0.isKeyWindow }) ?? scene?.windows.first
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
        orientationRequest &+= 1
        let request = orientationRequest
        let target: UIInterfaceOrientationMask = landscape ? .landscape : .portrait
        let beforeLand = isCurrentWindowLandscape()
        // On iPad, always keep `.all` supported so physical rotation & Stage Manager never lock up,
        // while still honoring explicit rotation requests when supported by the scene.
        mask = isPad ? .all : target
        var reportedRejected = false
        let notifyRejected: @MainActor () -> Void = {
            guard request == orientationRequest, !reportedRejected else { return }
            reportedRejected = true
            onRejected?()
        }
        if #available(iOS 16.0, *) {
            if let windowScene = activeScene {
                windowScene.keyWindow?.rootViewController?.setNeedsUpdateOfSupportedInterfaceOrientations()
                let prefs = UIWindowScene.GeometryPreferences.iOS(interfaceOrientations: target)
                windowScene.requestGeometryUpdate(prefs) { _ in
                    Task { @MainActor in notifyRejected() }
                }
            } else {
                notifyRejected()
            }
        } else if !isPad {
            let val = landscape ? UIInterfaceOrientation.landscapeRight.rawValue : UIInterfaceOrientation.portrait.rawValue
            UIDevice.current.setValue(val, forKey: "orientation")
            UIViewController.attemptRotationToDeviceOrientation()
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
            guard request == orientationRequest else { return }
            let settledLand = isCurrentWindowLandscape()
            completion?(settledLand)
            if landscape != beforeLand && settledLand != landscape {
                notifyRejected()
            }
        }
    }

    @MainActor
    static func resetToHomeDefault() {
        orientationRequest &+= 1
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

@MainActor
enum QlinkSceneWindowFactory {
    static func bootstrapWindow(for windowScene: UIWindowScene) -> UIWindow {
        let rootVC = QlinkRootHostingController(rootView: RemoteDesktopView())
        let win = UIWindow(windowScene: windowScene)
        // Match LaunchScreen background color to avoid any visible flash on first frame.
        win.backgroundColor = UIColor(named: "LaunchBackground") ?? .white
        win.rootViewController = rootVC
        win.makeKeyAndVisible()
        QlinkPointerLockManager.shared.attachRootController(rootVC, scene: windowScene)
        return win
    }
}

@objc(QlinkSceneDelegate)
final class QlinkSceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let windowScene = scene as? UIWindowScene,
              windowScene.session.role == .windowApplication else { return }
        if let existing = self.window, existing.rootViewController != nil {
            existing.makeKeyAndVisible()
            return
        }
        if let existing = windowScene.windows.first(where: { $0.rootViewController is QlinkRootHostingController<RemoteDesktopView> }) {
            self.window = existing
            existing.makeKeyAndVisible()
            if let rootVC = existing.rootViewController {
                QlinkPointerLockManager.shared.attachRootController(rootVC, scene: windowScene)
            }
            return
        }
        self.window = QlinkSceneWindowFactory.bootstrapWindow(for: windowScene)
    }

    func sceneDidBecomeActive(_ scene: UIScene) {
        QlinkPointerLockManager.shared.refreshSystemLockState()
    }
}

@main
final class QlinkAppDelegate: UIResponder, UIApplicationDelegate {
    private var fallbackWindows: [ObjectIdentifier: UIWindow] = [:]
    nonisolated(unsafe) private var sceneObservers: [NSObjectProtocol] = []

    deinit {
        let nc = NotificationCenter.default
        for observer in sceneObservers {
            nc.removeObserver(observer)
        }
    }

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        let nc = NotificationCenter.default
        sceneObservers.append(
            nc.addObserver(forName: UIScene.willConnectNotification, object: nil, queue: .main) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.ensureFallbackWindows(for: UIApplication.shared, allowQlinkDelegateFallback: true)
                }
            }
        )
        sceneObservers.append(
            nc.addObserver(forName: UIScene.didActivateNotification, object: nil, queue: .main) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.ensureFallbackWindows(for: UIApplication.shared, allowQlinkDelegateFallback: true)
                }
            }
        )
        sceneObservers.append(
            nc.addObserver(forName: UIScene.didDisconnectNotification, object: nil, queue: .main) { [weak self] note in
                let sceneKey = (note.object as? UIWindowScene).map(ObjectIdentifier.init)
                Task { @MainActor [weak self] in
                    if let sceneKey {
                        self?.fallbackWindows.removeValue(forKey: sceneKey)
                    }
                }
            }
        )

        ensureFallbackWindows(for: application, allowQlinkDelegateFallback: false)
        DispatchQueue.main.async { [weak self] in
            self?.ensureFallbackWindows(for: application, allowQlinkDelegateFallback: true)
        }
        return true
    }

    @MainActor
    private func ensureFallbackWindows(for application: UIApplication, allowQlinkDelegateFallback: Bool) {
        for scene in application.connectedScenes {
            guard let windowScene = scene as? UIWindowScene,
                  windowScene.session.role == .windowApplication else { continue }
            let key = ObjectIdentifier(windowScene)
            let hasRootWindow = windowScene.windows.contains { $0.rootViewController != nil }
            let hasQlinkDelegate = windowScene.delegate is QlinkSceneDelegate
            if hasQlinkDelegate && hasRootWindow {
                fallbackWindows.removeValue(forKey: key)
                continue
            }
            if hasQlinkDelegate && !allowQlinkDelegateFallback {
                continue
            }
            if let existingFallback = fallbackWindows[key], existingFallback.rootViewController != nil {
                continue
            }
            // Recover stale persisted scene sessions after upgrade when UIKit skips QlinkSceneDelegate
            // or leaves every window without a rootViewController.
            fallbackWindows[key] = QlinkSceneWindowFactory.bootstrapWindow(for: windowScene)
        }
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
