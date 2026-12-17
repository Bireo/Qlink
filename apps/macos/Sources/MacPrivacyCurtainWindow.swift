#if os(macOS)
import AppKit
import Carbon.HIToolbox
import CoreGraphics
import Foundation

struct MacPrivacyWallpaperPreset: Identifiable, Equatable, Hashable {
    let id: String
    let label: String
    let assetName: String?

    var isSolidBlack: Bool { assetName == nil }

    static let allPresets: [MacPrivacyWallpaperPreset] = [
        MacPrivacyWallpaperPreset(id: "tech_grid", label: "科技网格", assetName: "tech_grid"),
        MacPrivacyWallpaperPreset(id: "pixel_city", label: "深夜像素", assetName: "pixel_city"),
        MacPrivacyWallpaperPreset(id: "oled_black", label: "OLED极简", assetName: "oled_black"),
        MacPrivacyWallpaperPreset(id: "cyber_rain", label: "霓虹雨夜", assetName: "cyber_rain"),
        MacPrivacyWallpaperPreset(id: "crt_green", label: "CRT终端", assetName: "crt_green"),
        MacPrivacyWallpaperPreset(id: "deep_space", label: "深空星环", assetName: "deep_space"),
        MacPrivacyWallpaperPreset(id: "rainy_window", label: "雨夜窗景", assetName: "rainy_window"),
        MacPrivacyWallpaperPreset(id: "aurora_forest", label: "极光雪林", assetName: "aurora_forest"),
        MacPrivacyWallpaperPreset(id: "retro_handheld", label: "复古掌机", assetName: "retro_handheld"),
        MacPrivacyWallpaperPreset(id: "synthwave", label: "蒸汽波网", assetName: "synthwave"),
        MacPrivacyWallpaperPreset(id: "ink_zen", label: "水墨禅意", assetName: "ink_zen"),
        MacPrivacyWallpaperPreset(id: "warm_study", label: "暖光书房", assetName: "warm_study"),
        MacPrivacyWallpaperPreset(id: "ceramic_day", label: "磨砂陶瓷", assetName: "ceramic_day"),
        MacPrivacyWallpaperPreset(id: "solid_black", label: "纯黑息屏", assetName: nil),
    ]

    static func resolve(_ raw: String?) -> MacPrivacyWallpaperPreset {
        let trimmed = (raw ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return allPresets[0]
        }

        // Strip query/fragment if any, then take the trailing path component
        let withoutQuery = trimmed.split(whereSeparator: { $0 == "?" || $0 == "#" }).first.map(String.init) ?? trimmed
        let lastComponent = withoutQuery.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? withoutQuery
        var normalized = lastComponent
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()

        // Strip known image extensions from the end
        for ext in [".jpeg", ".jpg", ".png", ".webp"] {
            if normalized.hasSuffix(ext) {
                normalized = String(normalized.dropLast(ext.count))
                break
            }
        }

        normalized = normalized
            .replacingOccurrences(of: "-", with: "_")
            .replacingOccurrences(of: " ", with: "_")

        if normalized.isEmpty {
            return allPresets[0]
        }
        if normalized == "solid_black" || normalized == "black" || normalized == "blank" || normalized == "13_solid_black" {
            return allPresets.last!
        }

        // Strip leading "00_" .. "99_" prefix from Windows asset filenames
        if normalized.count > 3 {
            let prefix = normalized.prefix(2)
            let third = normalized[normalized.index(normalized.startIndex, offsetBy: 2)]
            if prefix.allSatisfy(\.isNumber), third == "_" {
                normalized = String(normalized.dropFirst(3))
            }
        }

        if normalized == "solid_black" || normalized == "black" || normalized == "blank" {
            return allPresets.last!
        }

        if let exact = allPresets.first(where: { $0.id == normalized }) {
            return exact
        }
        return allPresets[0]
    }
}

/// Borderless fullscreen privacy curtain window shown across all local displays when a remote
/// viewer activates Privacy Screen on macOS Host.
///
/// Key properties:
/// - `ignoresMouseEvents = true`: ensures remote `CGEvent` mouse clicks pass straight through to the real desktop.
/// - `windowNumber` exported as `CGWindowID` so `MacScreenCapturePipeline` excludes these windows via
///   `SCContentFilter(display:excludingWindows:)`, keeping the remote stream completely visible.
/// - Local `Cmd+Option+P` global & local hotkeys let the physical operator exit at any time.
@MainActor
final class MacPrivacyCurtainController: ObservableObject {
    @Published private(set) var isActive: Bool = false
    @Published private(set) var activePreset: MacPrivacyWallpaperPreset = MacPrivacyWallpaperPreset.allPresets[0]

    var windowNumbers: [CGWindowID] {
        windows.compactMap { win in
            let num = win.windowNumber
            return num > 0 ? CGWindowID(num) : nil
        }
    }

    var onVisibilityChanged: ((_ active: Bool, _ windowIDs: [CGWindowID]) -> Void)?
    var onLocalExitRequested: (() -> Void)?

    private var windows: [NSWindow] = []
    private var localKeyMonitor: Any?
    private var globalKeyMonitor: Any?
    private var screenObserver: NSObjectProtocol?

    init() {}

    deinit {
        if let localKeyMonitor {
            NSEvent.removeMonitor(localKeyMonitor)
        }
        if let globalKeyMonitor {
            NSEvent.removeMonitor(globalKeyMonitor)
        }
        if let screenObserver {
            NotificationCenter.default.removeObserver(screenObserver)
        }
    }

    func show(wallpaperId: String? = nil) {
        if let wallpaperId, !wallpaperId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            activePreset = MacPrivacyWallpaperPreset.resolve(wallpaperId)
        }
        if isActive {
            refreshWindowContents()
            onVisibilityChanged?(true, windowNumbers)
            return
        }

        isActive = true
        rebuildWindows()
        installMonitors()
        onVisibilityChanged?(true, windowNumbers)
    }

    func updateWallpaper(_ wallpaperId: String) {
        activePreset = MacPrivacyWallpaperPreset.resolve(wallpaperId)
        if isActive {
            refreshWindowContents()
        }
    }

    func hide() {
        guard isActive || !windows.isEmpty else { return }
        isActive = false
        removeMonitors()
        tearDownWindows()
        onVisibilityChanged?(false, [])
    }

    private func rebuildWindows() {
        tearDownWindows()
        for screen in NSScreen.screens {
            let win = makeCurtainWindow(for: screen, preset: activePreset)
            win.orderFrontRegardless()
            windows.append(win)
        }
    }

    private func refreshWindowContents() {
        for (idx, win) in windows.enumerated() {
            let isPrimary = idx == 0
            win.contentView = makeContentView(frame: NSRect(origin: .zero, size: win.frame.size), preset: activePreset, showHint: isPrimary)
        }
    }

    private func tearDownWindows() {
        for win in windows {
            win.orderOut(nil)
            win.close()
        }
        windows.removeAll()
    }

    private func makeCurtainWindow(for screen: NSScreen, preset: MacPrivacyWallpaperPreset) -> NSWindow {
        let frame = screen.frame
        let win = NSWindow(
            contentRect: frame,
            styleMask: [.borderless],
            backing: .buffered,
            defer: false,
            screen: screen
        )
        win.level = .screenSaver
        win.backgroundColor = .black
        win.isOpaque = true
        win.hasShadow = false
        win.ignoresMouseEvents = true
        win.isReleasedWhenClosed = false
        win.sharingType = .none
        win.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        let isPrimary = (screen == NSScreen.main || screen == NSScreen.screens.first)
        win.contentView = makeContentView(frame: NSRect(origin: .zero, size: frame.size), preset: preset, showHint: isPrimary)
        return win
    }

    private func makeContentView(frame: NSRect, preset: MacPrivacyWallpaperPreset, showHint: Bool) -> NSView {
        let root = NSView(frame: frame)
        root.wantsLayer = true
        root.layer?.backgroundColor = NSColor.black.cgColor

        if let assetName = preset.assetName, let image = NSImage(named: assetName) {
            let imageView = NSImageView(frame: root.bounds)
            imageView.autoresizingMask = [.width, .height]
            imageView.image = image
            imageView.imageScaling = .scaleProportionallyUpOrDown
            imageView.imageAlignment = .alignCenter
            root.addSubview(imageView)

            let dimOverlay = NSView(frame: root.bounds)
            dimOverlay.autoresizingMask = [.width, .height]
            dimOverlay.wantsLayer = true
            dimOverlay.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.22).cgColor
            root.addSubview(dimOverlay)
        }

        if showHint {
            let pillWidth: CGFloat = 390
            let pillHeight: CGFloat = 46
            let pillFrame = NSRect(
                x: max(16, (frame.width - pillWidth) * 0.5),
                y: 44,
                width: pillWidth,
                height: pillHeight
            )
            let pill = NSVisualEffectView(frame: pillFrame)
            pill.autoresizingMask = [.minXMargin, .maxXMargin, .maxYMargin]
            pill.material = .hudWindow
            pill.blendingMode = .withinWindow
            pill.state = .active
            pill.wantsLayer = true
            pill.layer?.cornerRadius = 23
            pill.layer?.masksToBounds = true
            pill.layer?.borderWidth = 1
            pill.layer?.borderColor = NSColor.white.withAlphaComponent(0.18).cgColor

            let label = NSTextField(labelWithString: "Qlink 防窥屏已开启（\(preset.label)）· 按 ⌘⌥P 退出")
            label.font = NSFont.systemFont(ofSize: 13, weight: .medium)
            label.textColor = NSColor.white.withAlphaComponent(0.92)
            label.alignment = .center
            label.frame = NSRect(x: 16, y: 13, width: pillWidth - 32, height: 20)
            pill.addSubview(label)
            root.addSubview(pill)
        }

        return root
    }

    private func installMonitors() {
        removeMonitors()

        localKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            if Self.isExitShortcut(event) {
                Task { @MainActor [weak self] in
                    self?.triggerLocalExit()
                }
                return nil
            }
            return event
        }

        globalKeyMonitor = NSEvent.addGlobalMonitorForEvents(matching: .keyDown) { [weak self] event in
            if Self.isExitShortcut(event) {
                Task { @MainActor [weak self] in
                    self?.triggerLocalExit()
                }
            }
        }

        screenObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.isActive else { return }
                self.rebuildWindows()
                self.onVisibilityChanged?(true, self.windowNumbers)
            }
        }
    }

    private func removeMonitors() {
        if let localKeyMonitor {
            NSEvent.removeMonitor(localKeyMonitor)
            self.localKeyMonitor = nil
        }
        if let globalKeyMonitor {
            NSEvent.removeMonitor(globalKeyMonitor)
            self.globalKeyMonitor = nil
        }
        if let screenObserver {
            NotificationCenter.default.removeObserver(screenObserver)
            self.screenObserver = nil
        }
    }

    private func triggerLocalExit() {
        hide()
        onLocalExitRequested?()
    }

    private static func isExitShortcut(_ event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        let hasCmdOpt = flags.contains(.command) && flags.contains(.option)
            && !flags.contains(.control) && !flags.contains(.shift)
        return hasCmdOpt && Int(event.keyCode) == kVK_ANSI_P
    }
}
#endif
