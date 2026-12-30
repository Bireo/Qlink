#if os(macOS)
import AppKit
import Foundation
import QlinkCore
import SwiftUI

// MARK: - 1:1 Port of `crates/qlink-viewer-win/src/ui_config.rs`

/// 浮动控制栏主展示模式（对应 `BarMode`）。
enum MacBarMode: String, Codable, CaseIterable, Equatable {
    case topBar = "top_bar"
    case sideRail = "side_rail"
    case floatingBall = "floating_ball"
}

/// UI 层展开的 4 项形态选择（顶部横条 / 左侧栏 / 右侧栏 / 悬浮球）。
enum MacBarLayoutChoice: String, CaseIterable, Identifiable, Equatable {
    case topBar
    case leftRail
    case rightRail
    case floatingBall

    var id: String { rawValue }

    var label: String {
        switch self {
        case .topBar: return "顶部横条"
        case .leftRail: return "左侧栏"
        case .rightRail: return "右侧栏"
        case .floatingBall: return "悬浮球"
        }
    }

    var symbolName: String {
        switch self {
        case .topBar: return "menubar.rectangle"
        case .leftRail: return "sidebar.left"
        case .rightRail: return "sidebar.right"
        case .floatingBall: return "circle.circle.fill"
        }
    }
}

/// `TopBar` 水平停靠位置（对应 `TopBarAlign`）。
enum MacTopBarAlign: String, Codable, CaseIterable, Equatable {
    case left
    case center
    case right
    case custom

    var label: String {
        switch self {
        case .left: return "靠左"
        case .center: return "居中"
        case .right: return "靠右"
        case .custom: return "自定义"
        }
    }
}

/// `SideRail` 与 `FloatingBall` 的屏幕停靠边（对应 `SideEdge`）。
enum MacSideEdge: String, Codable, CaseIterable, Equatable {
    case left
    case right

    var label: String {
        switch self {
        case .left: return "左侧"
        case .right: return "右侧"
        }
    }
}

/// 4 套内置工具栏内容预设（对应 `ToolbarPreset`）。
enum MacBarPreset: String, Codable, CaseIterable, Identifiable, Equatable {
    case standard
    case minimal
    case gaming
    case office

    var id: String { rawValue }

    var label: String {
        switch self {
        case .standard: return "标准"
        case .minimal: return "极简"
        case .gaming: return "游戏"
        case .office: return "办公"
        }
    }
}

/// 工具项分组（用于 408×508 布局自定义展示与归类）。
enum MacToolbarGroup: String, CaseIterable, Equatable {
    case screen = "屏幕"
    case quality = "画质"
    case audio = "音视频"
    case security = "安全"
    case tools = "快捷工具"
    case window = "窗口控制"
}

/// 全部 30 个可自定义工具按钮（已移除在 macOS AVSampleBufferDisplayLayer 上无效的空壳垂直同步项）。
enum MacToolbarItemId: String, Codable, CaseIterable, Hashable, Identifiable {
    case displays
    case vddExtend = "vdd_extend"
    case vddSolo = "vdd_solo"
    case netStats = "net_stats"
    case quality
    case mute
    case files
    case privacy
    case fullscreen
    case clipboard
    case annotate
    case clearAnnotate = "clear_annotate"
    case viewOnly = "view_only"
    case mouseLock = "mouse_lock"
    case mic
    case hostMute = "host_mute"
    case refreshIdr = "refresh_idr"
    case netHud = "net_hud"
    case scaleFill = "scale_fill"
    case relayAssist = "relay_assist"
    case lockOnDisconnect = "lock_on_disconnect"
    case autoUnlock = "auto_unlock"
    case showDesktop = "show_desktop"
    case showAllWindows = "show_all_windows"
    case switchWindow = "switch_window"
    case taskManager = "task_manager"
    case sendCad = "send_cad"
    case lockHost = "lock_host"
    case minimize
    case pin

    var id: String { rawValue }

    static let all: [MacToolbarItemId] = [
        .displays,
        .vddExtend,
        .vddSolo,
        .netStats,
        .quality,
        .mute,
        .files,
        .privacy,
        .fullscreen,
        .clipboard,
        .annotate,
        .clearAnnotate,
        .viewOnly,
        .mouseLock,
        .mic,
        .hostMute,
        .refreshIdr,
        .netHud,
        .scaleFill,
        .relayAssist,
        .lockOnDisconnect,
        .autoUnlock,
        .showDesktop,
        .showAllWindows,
        .switchWindow,
        .taskManager,
        .sendCad,
        .lockHost,
        .minimize,
        .pin,
    ]

    var label: String {
        switch self {
        case .displays: return "切换屏幕"
        case .vddExtend: return "扩展虚屏"
        case .vddSolo: return "独占熄屏"
        case .netStats: return "网络状态"
        case .quality: return "画质帧率"
        case .mute: return "声音静音"
        case .files: return "下载目录"
        case .privacy: return "隐私防窥"
        case .fullscreen: return "画面全屏"
        case .clipboard: return "剪贴板"
        case .annotate: return "屏幕批注"
        case .clearAnnotate: return "清除批注"
        case .viewOnly: return "仅观看"
        case .mouseLock: return "游戏锁鼠"
        case .mic: return "麦克风"
        case .hostMute: return "被控静音"
        case .refreshIdr: return "刷新画面"
        case .netHud: return "左上角浮窗"
        case .scaleFill: return "拉伸铺满"
        case .relayAssist: return "中转辅助"
        case .lockOnDisconnect: return "断开锁屏"
        case .autoUnlock: return "自动解锁"
        case .showDesktop: return "显示桌面"
        case .showAllWindows: return "多任务"
        case .switchWindow: return "切换窗口"
        case .taskManager: return "任务管理"
        case .sendCad: return "CAD"
        case .lockHost: return "锁定电脑"
        case .minimize: return "最小化"
        case .pin: return "自动隐藏"
        }
    }

    var shortLabel: String {
        switch self {
        case .displays: return "切屏"
        case .vddExtend: return "+虚屏"
        case .vddSolo: return "熄屏"
        case .netStats: return "网络"
        case .quality: return "画质"
        case .mute: return "声音"
        case .files: return "文件"
        case .privacy: return "防窥"
        case .fullscreen: return "全屏"
        case .clipboard: return "剪贴"
        case .annotate: return "批注"
        case .clearAnnotate: return "清批"
        case .viewOnly: return "仅看"
        case .mouseLock: return "锁鼠"
        case .mic: return "麦"
        case .hostMute: return "端静"
        case .refreshIdr: return "刷新"
        case .netHud: return "浮窗"
        case .scaleFill: return "铺满"
        case .relayAssist: return "中转"
        case .lockOnDisconnect: return "断锁"
        case .autoUnlock: return "解锁"
        case .showDesktop: return "桌面"
        case .showAllWindows: return "多窗"
        case .switchWindow: return "切窗"
        case .taskManager: return "任务"
        case .sendCad: return "CAD"
        case .lockHost: return "锁屏"
        case .minimize: return "最小"
        case .pin: return "固定"
        }
    }

    var sfSymbol: String {
        switch self {
        case .displays: return "display.2"
        case .vddExtend: return "rectangle.badge.plus"
        case .vddSolo: return "display.trianglebadge.exclamationmark"
        case .netStats: return "waveform.path.ecg"
        case .quality: return "slider.horizontal.3"
        case .mute: return "speaker.wave.2.fill"
        case .files: return "folder.fill"
        case .privacy: return "eye.slash.fill"
        case .fullscreen: return "arrow.up.left.and.arrow.down.right"
        case .clipboard: return "doc.on.clipboard"
        case .annotate: return "pencil.tip.crop.circle"
        case .clearAnnotate: return "eraser.fill"
        case .viewOnly: return "eye.fill"
        case .mouseLock: return "cursorarrow.and.square.on.square.dashed"
        case .mic: return "mic.fill"
        case .hostMute: return "speaker.slash.fill"
        case .refreshIdr: return "arrow.clockwise"
        case .netHud: return "gauge.with.dots.needle.33percent"
        case .scaleFill: return "arrow.up.left.and.down.right.magnifyingglass"
        case .relayAssist: return "antenna.radiowaves.left.and.right"
        case .lockOnDisconnect: return "lock.rotation"
        case .autoUnlock: return "lock.open.fill"
        case .showDesktop: return "macwindow.on.rectangle"
        case .showAllWindows: return "square.grid.2x2"
        case .switchWindow: return "rectangle.on.rectangle"
        case .taskManager: return "list.bullet.rectangle"
        case .sendCad: return "keyboard.badge.ellipsis"
        case .lockHost: return "lock.fill"
        case .minimize: return "minus.rectangle"
        case .pin: return "pin.fill"
        }
    }

    var group: MacToolbarGroup {
        switch self {
        case .displays, .vddExtend, .vddSolo, .scaleFill:
            return .screen
        case .netStats, .quality, .refreshIdr, .netHud, .relayAssist:
            return .quality
        case .mute, .mic, .hostMute:
            return .audio
        case .privacy, .viewOnly, .lockOnDisconnect, .autoUnlock, .lockHost:
            return .security
        case .files, .clipboard, .annotate, .clearAnnotate, .mouseLock, .showDesktop, .showAllWindows, .switchWindow, .taskManager, .sendCad:
            return .tools
        case .fullscreen, .minimize, .pin:
            return .window
        }
    }

    var isControllerOnly: Bool {
        switch self {
        case .displays, .vddExtend, .vddSolo, .files, .privacy, .clipboard, .mouseLock,
             .mic, .hostMute, .lockOnDisconnect, .autoUnlock, .showDesktop, .showAllWindows,
             .switchWindow, .taskManager, .sendCad, .lockHost:
            return true
        default:
            return false
        }
    }

    var macShortcutHint: String? {
        switch self {
        case .fullscreen: return "⌃⌘F"
        case .mouseLock: return "⌃⌥⇧"
        case .annotate: return "⌥⌘A"
        case .privacy: return "⌥⌘P"
        case .refreshIdr: return "⌘R"
        case .files: return "⇧⌘F"
        default: return nil
        }
    }
}

struct MacToolbarItemEntry: Codable, Equatable, Identifiable {
    let id: MacToolbarItemId
    var enabled: Bool
}

/// macOS 远控窗口快捷键速查条目（对齐 macOS `Cmd` 惯例）。
struct MacViewerShortcutSpec: Identifiable, Equatable {
    let id: String
    let title: String
    let macKeys: String
    let description: String

    static let all: [MacViewerShortcutSpec] = [
        MacViewerShortcutSpec(id: "hub", title: "打开/收起控制中心", macKeys: "⌘K", description: "呼出 408×508 悬浮胶囊控制中心"),
        MacViewerShortcutSpec(id: "fullscreen", title: "切换全屏", macKeys: "⌃⌘F", description: "进入或退出 macOS 原生全屏窗口"),
        MacViewerShortcutSpec(id: "mouse_lock", title: "退出游戏锁鼠", macKeys: "Esc / ⌃⌥⇧", description: "立即释放鼠标捕获并恢复系统光标"),
        MacViewerShortcutSpec(id: "annotate", title: "开关屏幕批注", macKeys: "⌥⌘A", description: "切换白板画笔叠加与远程同步"),
        MacViewerShortcutSpec(id: "privacy", title: "开关隐私防窥", macKeys: "⌥⌘P", description: "远程开启或关闭防窥黑屏遮罩"),
        MacViewerShortcutSpec(id: "refresh_idr", title: "刷新关键帧", macKeys: "⌘R", description: "请求远端重新发送 IDR 关键帧"),
        MacViewerShortcutSpec(id: "files", title: "文件传输抽屉", macKeys: "⇧⌘F", description: "展开或收起右侧文件传输抽屉"),
        MacViewerShortcutSpec(id: "close", title: "关闭子面板/窗口", macKeys: "⌘W", description: "关闭当前窗口或退出远控会话"),
    ]
}

/// 可持久化、可单测的远控 UI 布局配置模型（对应 `ViewerUiConfig`）。
struct MacViewerUiConfig: Codable, Equatable {
    static let storageKey = "qlink.mac.viewerUiConfig.v2"

    var version: UInt32
    var mode: MacBarMode
    var topbarAlign: MacTopBarAlign
    var customXRatio: Double
    var customYRatio: Double
    var sideEdge: MacSideEdge
    var railYRatio: Double
    var ballYRatio: Double
    var pinned: Bool
    var desktopNetHud: Bool
    var items: [MacToolbarItemEntry]

    private enum CodingKeys: String, CodingKey {
        case version
        case mode
        case topbarAlign
        case customXRatio
        case customYRatio
        case sideEdge
        case railYRatio
        case ballYRatio
        case pinned
        case desktopNetHud
        case items
    }

    private struct RawToolbarItemEntry: Decodable {
        let id: String
        let enabled: Bool
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.version = try c.decode(UInt32.self, forKey: .version)
        self.mode = try c.decode(MacBarMode.self, forKey: .mode)
        self.topbarAlign = try c.decode(MacTopBarAlign.self, forKey: .topbarAlign)
        self.customXRatio = try c.decode(Double.self, forKey: .customXRatio)
        self.customYRatio = try c.decode(Double.self, forKey: .customYRatio)
        self.sideEdge = try c.decode(MacSideEdge.self, forKey: .sideEdge)
        self.railYRatio = try c.decode(Double.self, forKey: .railYRatio)
        self.ballYRatio = try c.decode(Double.self, forKey: .ballYRatio)
        self.pinned = try c.decode(Bool.self, forKey: .pinned)
        self.desktopNetHud = try c.decode(Bool.self, forKey: .desktopNetHud)
        // Skip retired toolbar IDs (e.g. legacy "vsync") without discarding saved user layout.
        let rawItems = try c.decode([RawToolbarItemEntry].self, forKey: .items)
        self.items = rawItems.compactMap { entry in
            guard let id = MacToolbarItemId(rawValue: entry.id) else { return nil }
            return MacToolbarItemEntry(id: id, enabled: entry.enabled)
        }
    }

    init(
        version: UInt32 = 2,
        mode: MacBarMode = .topBar,
        topbarAlign: MacTopBarAlign = .center,
        customXRatio: Double = 0.5,
        customYRatio: Double = 0.015,
        sideEdge: MacSideEdge = .right,
        railYRatio: Double = 0.48,
        ballYRatio: Double = 0.42,
        pinned: Bool = true,
        desktopNetHud: Bool = false,
        items: [MacToolbarItemEntry]? = nil
    ) {
        self.version = version
        self.mode = mode
        self.topbarAlign = topbarAlign
        self.customXRatio = customXRatio
        self.customYRatio = customYRatio
        self.sideEdge = sideEdge
        self.railYRatio = railYRatio
        self.ballYRatio = ballYRatio
        self.pinned = pinned
        self.desktopNetHud = desktopNetHud
        self.items = items ?? Self.presetEntries(for: .standard)
        self.normalize()
    }

    static var `default`: MacViewerUiConfig {
        MacViewerUiConfig()
    }

    var layoutChoice: MacBarLayoutChoice {
        get {
            switch mode {
            case .topBar: return .topBar
            case .sideRail: return sideEdge == .left ? .leftRail : .rightRail
            case .floatingBall: return .floatingBall
            }
        }
        set {
            switch newValue {
            case .topBar:
                mode = .topBar
            case .leftRail:
                mode = .sideRail
                sideEdge = .left
            case .rightRail:
                mode = .sideRail
                sideEdge = .right
            case .floatingBall:
                mode = .floatingBall
            }
        }
    }

    mutating func normalize() {
        let prevVer = version
        version = 2
        customXRatio = min(0.98, max(0.02, customXRatio))
        customYRatio = min(0.94, max(0.0, customYRatio))
        railYRatio = min(0.88, max(0.12, railYRatio))
        ballYRatio = min(0.90, max(0.10, ballYRatio))

        var seen = Set<MacToolbarItemId>()
        items = items.filter { seen.insert($0.id).inserted }
        for itemId in MacToolbarItemId.all where !seen.contains(itemId) {
            let defaultOn = (prevVer < 2 && itemId == .pin)
            items.append(MacToolbarItemEntry(id: itemId, enabled: defaultOn))
        }
    }

    static func enabledOrder(for preset: MacBarPreset) -> [MacToolbarItemId] {
        switch preset {
        case .standard:
            return [.displays, .vddExtend, .vddSolo, .netStats, .quality, .mute, .files, .privacy, .fullscreen, .pin]
        case .minimal:
            return [.displays, .netStats, .quality, .mute, .fullscreen, .pin]
        case .gaming:
            return [.netStats, .quality, .mouseLock, .mute, .refreshIdr, .fullscreen, .pin]
        case .office:
            return [.displays, .netStats, .quality, .mute, .files, .clipboard, .privacy, .annotate, .showDesktop, .fullscreen, .pin]
        }
    }

    static func presetEntries(for preset: MacBarPreset) -> [MacToolbarItemEntry] {
        let enabledOrder = enabledOrder(for: preset)
        let enabledSet = Set(enabledOrder)
        var next = enabledOrder.map { MacToolbarItemEntry(id: $0, enabled: true) }
        for itemId in MacToolbarItemId.all where !enabledSet.contains(itemId) {
            next.append(MacToolbarItemEntry(id: itemId, enabled: false))
        }
        return next
    }

    mutating func applyPreset(_ preset: MacBarPreset) {
        items = Self.presetEntries(for: preset)
    }

    func activePreset() -> MacBarPreset? {
        let current = enabledItems
        for preset in MacBarPreset.allCases {
            if Self.enabledOrder(for: preset) == current {
                return preset
            }
        }
        return nil
    }

    var enabledItems: [MacToolbarItemId] {
        items.filter(\.enabled).map(\.id)
    }

    func visibleItems(viewOnly: Bool, showNetHud: Bool) -> [MacToolbarItemId] {
        enabledItems
            .filter { !(viewOnly && $0.isControllerOnly) }
            .filter { !(showNetHud && $0 == .netStats) }
    }

    mutating func toggleItem(_ id: MacToolbarItemId) {
        guard let idx = items.firstIndex(where: { $0.id == id }) else { return }
        items[idx].enabled.toggle()
    }

    @discardableResult
    mutating func moveItem(_ id: MacToolbarItemId, delta: Int) -> Bool {
        guard let idx = items.firstIndex(where: { $0.id == id }) else { return false }
        let target = idx + delta
        guard target >= 0 && target < items.count else { return false }
        items.swapAt(idx, target)
        return true
    }

    mutating func resetToDefaults() {
        self = Self.default
    }

    static func load(from defaults: UserDefaults = .standard) -> MacViewerUiConfig {
        guard let data = defaults.data(forKey: storageKey),
              var decoded = try? JSONDecoder().decode(MacViewerUiConfig.self, from: data) else {
            return .default
        }
        decoded.normalize()
        return decoded
    }

    func save(to defaults: UserDefaults = .standard) {
        var copy = self
        copy.normalize()
        if let data = try? JSONEncoder().encode(copy) {
            defaults.set(data, forKey: Self.storageKey)
        }
    }

    static func resetStored(in defaults: UserDefaults = .standard) {
        defaults.removeObject(forKey: storageKey)
    }
}

// MARK: - Control Hub Tabs, Quality Tiers & Session UI State

enum MacHubTab: Int, CaseIterable, Identifiable {
    case quick = 0
    case quality = 1
    case screen = 2
    case security = 3
    case tools = 4
    case network = 5
    case layout = 6

    var id: Int { rawValue }

    var label: String {
        switch self {
        case .quick: return "快捷"
        case .quality: return "画质"
        case .screen: return "屏幕"
        case .security: return "安全"
        case .tools: return "工具"
        case .network: return "网络"
        case .layout: return "布局"
        }
    }
}

enum MacQualityTier: Int, CaseIterable, Identifiable {
    case auto = 0
    case smooth = 1
    case hd = 2
    case uhd = 3
    case original = 4
    case ultra4k = 5

    var id: Int { rawValue }

    var title: String {
        switch self {
        case .auto: return "自动"
        case .smooth: return "流畅"
        case .hd: return "高清"
        case .uhd: return "超清"
        case .original: return "原画"
        case .ultra4k: return "4K"
        }
    }

    var subtitle: String {
        switch self {
        case .auto: return "智能"
        case .smooth: return "6M"
        case .hd: return "14M"
        case .uhd: return "24M"
        case .original: return "40M"
        case .ultra4k: return "60M"
        }
    }

    var bitrateKbps: UInt32 {
        switch self {
        case .auto: return 0
        case .smooth: return 6_000
        case .hd: return 14_000
        case .uhd: return 24_000
        case .original: return 40_000
        case .ultra4k: return 60_000
        }
    }

    var defaultScalePct: UInt32 {
        self == .smooth ? 75 : 100
    }

    static func fromPresetName(_ name: String) -> MacQualityTier {
        switch name {
        case "流畅": return .smooth
        case "高清": return .hd
        case "超清": return .uhd
        case "原画": return .original
        case "4K": return .ultra4k
        default: return .auto
        }
    }
}

enum MacFpsTier: UInt32, CaseIterable, Identifiable {
    case fps30 = 30
    case fps60 = 60
    case fps90 = 90
    case fps120 = 120
    case fps144 = 144
    case unlimited = 999

    var id: UInt32 { rawValue }

    var label: String {
        self == .unlimited ? "无限制" : "\(rawValue)"
    }

    var shortChipLabel: String {
        self == .unlimited ? "无限制" : "\(rawValue)fps"
    }
}

enum MacViewerActivePopup: Equatable {
    case none
    case controlHub(MacHubTab)
    case quickCapsule
    case sessionInfo
}

enum MacAnnotationColorPreset: UInt32, CaseIterable, Identifiable {
    case crimson = 0xFFFF_3B5C
    case skyBlue = 0xFF0A_84FF
    case emerald = 0xFF30_D158
    case amber = 0xFFFF_D60A
    case pureWhite = 0xFFF8_FAFC

    var id: UInt32 { rawValue }

    var label: String {
        switch self {
        case .crimson: return "珊瑚红"
        case .skyBlue: return "晴空蓝"
        case .emerald: return "荧光绿"
        case .amber: return "亮琥珀"
        case .pureWhite: return "纯白"
        }
    }

    var color: Color {
        Color(
            red: Double((rawValue >> 16) & 0xFF) / 255.0,
            green: Double((rawValue >> 8) & 0xFF) / 255.0,
            blue: Double(rawValue & 0xFF) / 255.0
        )
    }
}

struct MacAnnotationStroke: Identifiable, Equatable {
    let id: UInt64
    let colorArgb: UInt32
    let thickness: Float
    var points: [CGPoint] // Normalized (0...1, 0...1)
}

enum MacClipboardSyncMode: String, CaseIterable, Identifiable {
    case bidirectional
    case sendOnly = "send_only"
    case receiveOnly = "receive_only"
    case disabled

    var id: String { rawValue }

    var label: String {
        switch self {
        case .bidirectional: return "双向同步"
        case .sendOnly: return "仅发送到远端"
        case .receiveOnly: return "仅接收远端"
        case .disabled: return "已禁用"
        }
    }

    var shortLabel: String {
        switch self {
        case .bidirectional: return "双向"
        case .sendOnly: return "仅发"
        case .receiveOnly: return "仅收"
        case .disabled: return "禁用"
        }
    }
}

@MainActor
final class MacRemoteSessionState: ObservableObject {
    @Published var uiConfig: MacViewerUiConfig {
        didSet { uiConfig.save() }
    }
    @Published var activePopup: MacViewerActivePopup = .none
    @Published var lastHubTab: MacHubTab = .quick
    @Published var securityWallpaperViewOpen: Bool = false

    // Video & Quality
    @Published var qualityTier: MacQualityTier = .auto
    @Published var targetFps: MacFpsTier = .fps60
    @Published var trueColor444: Bool = false
    @Published var scalePct: UInt32 = 100
    @Published var scaleFill: Bool = false
    @Published var relayAssist: Bool = false
    @Published var localBackingScaleFactor: CGFloat = 1.0
    @Published var localScreenRefreshHz: Int = 60

    // Audio, Input & Security
    @Published var viewOnly: Bool = false
    @Published var audioMuted: Bool = false
    @Published var micEnabled: Bool = false
    @Published var hostMuted: Bool = false
    @Published var restoreMuteOnExit: Bool = true
    @Published var lockOnDisconnect: Bool = false
    @Published var autoUnlockEnabled: Bool = false
    @Published var autoUnlockConfigured: Bool = false
    @Published var privacyActive: Bool = false
    @Published var privacyWallpaperId: String = "tech_grid"
    @Published var clipboardMode: MacClipboardSyncMode = .bidirectional
    @Published var mapCommandToCtrl: Bool = true
    @Published var mouseLocked: Bool = false
    @Published var isFullscreen: Bool = false

    // Virtual Display (Windows Host VDD)
    @Published var vddSoloActive: Bool = false
    @Published var vddStatusText: String = "就绪"

    // HUD, Drawers & Modals
    @Published var showNetHud: Bool = false
    @Published var showFileDrawer: Bool = false
    @Published var showPortForwardModal: Bool = false
    @Published var autoTestRunning: Bool = false

    // Screen Annotations
    @Published var annotateMode: Bool = false
    @Published var annotationColor: MacAnnotationColorPreset = .crimson
    @Published var annotationThickness: Float = 4.0
    @Published var annotationStrokes: [MacAnnotationStroke] = []
    @Published var nextAnnotationStrokeId: UInt64 = 1

    // Subtle inline toast feedback & persistent actionable banners
    @Published var feedbackBanner: String? = nil
    @Published var micFailureBanner: String? = nil
    @Published var unlockFailureBanner: String? = nil
    @Published var pendingPowerConfirm: String? = nil // "reboot" | "shutdown" | "update_host"
    @Published var hostUpdateActive: Bool = false
    @Published var hostUpdateStatusText: String = ""
    @Published var hostUpdateProgress: Double = 0.0
    @Published var hostUpdateStageIndex: Int = 0
    @Published var hostUpdateFailed: Bool = false
    @Published var hostUpdateAwaitingReconnect: Bool = false
    @Published var hostUpdateSawDisconnect: Bool = false
    private(set) var hostUpdateStartingVersion: String = ""
    private(set) var hostUpdateExpectedVersion: String = ""
    private var feedbackClearTask: Task<Void, Never>?
    private var powerConfirmClearTask: Task<Void, Never>?
    private var hostUpdateAckTask: Task<Void, Never>?

    func startRemoteHostUpdate(bridge: QlinkBridge) {
        guard bridge.isConnected, !hostUpdateActive else { return }
        hostUpdateStartingVersion = bridge.hostAppVersion
        hostUpdateExpectedVersion = ""
        hostUpdateAckTask?.cancel()
        hostUpdateActive = true
        hostUpdateFailed = false
        hostUpdateAwaitingReconnect = false
        hostUpdateSawDisconnect = false
        hostUpdateStageIndex = 0
        hostUpdateProgress = 0.04
        hostUpdateStatusText = "正在向被控端请求更新..."
        closePopup()
        bridge.sendHostCommand(action: QLINK_HOST_ACTION_UPDATE_HOST, enabled: true, arg: "")
        hostUpdateAckTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 12_000_000_000)
            guard let self, !Task.isCancelled, self.hostUpdateActive, self.hostUpdateStageIndex == 0, !self.hostUpdateAwaitingReconnect, !self.hostUpdateFailed else { return }
            self.hostUpdateFailed = true
            self.hostUpdateStatusText = "被控端未响应更新指令（旧版被控端需先手动升级一次）"
        }
    }

    func dismissRemoteHostUpdate() {
        hostUpdateAckTask?.cancel()
        hostUpdateAckTask = nil
        hostUpdateActive = false
        hostUpdateFailed = false
        hostUpdateAwaitingReconnect = false
        hostUpdateSawDisconnect = false
        hostUpdateStatusText = ""
        hostUpdateProgress = 0
        hostUpdateStageIndex = 0
        hostUpdateStartingVersion = ""
        hostUpdateExpectedVersion = ""
    }

    // A resumed transport is not evidence that the update installed.
    static func updateVersionComponents(_ raw: String) -> [Int]? {
        var value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if value.hasPrefix("v") || value.hasPrefix("V") { value.removeFirst() }
        let pieces = value.split(separator: ".", omittingEmptySubsequences: false)
        guard (2...4).contains(pieces.count), pieces.allSatisfy({ !$0.isEmpty && $0.allSatisfy { $0.isASCII && $0.isNumber } }) else { return nil }
        let nums = pieces.compactMap { Int($0) }
        guard nums.count == pieces.count else { return nil }
        return nums + Array(repeating: 0, count: 4 - nums.count)
    }

    func isHostUpdateVersionVerified(_ current: String) -> Bool {
        guard let installed = Self.updateVersionComponents(current) else { return false }
        if let expected = Self.updateVersionComponents(hostUpdateExpectedVersion) {
            return !installed.lexicographicallyPrecedes(expected)
        }
        guard let starting = Self.updateVersionComponents(hostUpdateStartingVersion) else { return false }
        return starting.lexicographicallyPrecedes(installed)
    }

    static func formatUnlockFailureMessage(_ rawDetail: String) -> String {
        let detail = rawDetail.trimmingCharacters(in: .whitespacesAndNewlines)
        if detail.contains("SECURE_DESKTOP_PRIVILEGE_REQUIRED") {
            return "自动解锁失败：被控端需开启「系统服务 (QlinkHostService)」权限才能在 Windows 锁屏界面输入密码，请在被控端重新安装或开启服务模式"
        }
        if detail.contains("UNLOCK_STILL_LOCKED") {
            return "自动解锁失败：已投递解锁凭据但系统仍处于锁屏，请检查 Windows 登录密码/PIN 是否正确或锁屏输入框焦点"
        }
        if detail.contains("UNLOCK_DESKTOP_ATTACH_FAILED") {
            return "自动解锁失败：无法附着到 Windows 安全桌面（Winlogon），请确认被控端服务权限正常后重试"
        }
        if detail.localizedCaseInsensitiveContains("empty unlock credential") {
            return "自动解锁失败：尚未为该设备设置解锁密码"
        }
        if detail.localizedCaseInsensitiveContains("not locked") {
            return "远端电脑当前未锁屏，无需自动解锁"
        }
        if detail.isEmpty {
            return "自动解锁失败，请检查被控端锁屏密码或系统服务权限"
        }
        return "自动解锁失败：\(detail)"
    }

    func handleHostStatusMessage(_ msg: String) {
        switch msg {
        case "input_handoff_pending":
            showFeedback("等待上一会话安全释放输入，请稍后重试")
            return
        case "input_release_pending":
            showFeedback("正在安全释放按键，暂缓输入")
            return
        case "input_handoff_resolved":
            showFeedback("上一会话输入释放完成")
            return
        default: break
        }

        if msg.hasPrefix("unlock_failed:") {
            let detail = String(msg.dropFirst("unlock_failed:".count))
            feedbackClearTask?.cancel()
            feedbackBanner = nil
            unlockFailureBanner = Self.formatUnlockFailureMessage(detail)
            return
        }
        if msg.hasPrefix("sr_progress:") {
            let body = String(msg.dropFirst("sr_progress:".count))
            if body.hasPrefix("creating") {
                showFeedback("正在启动虚拟超级屏...")
            } else if body.hasPrefix("switching") {
                showFeedback("正在切换超分分辨率...")
            } else if body.hasPrefix("encoding") {
                showFeedback("正在同步高清画面...")
            }
            return
        }
        if msg.hasPrefix("resolution_error:") {
            let reason = String(msg.dropFirst("resolution_error:".count)).trimmingCharacters(in: .whitespacesAndNewlines)
            showFeedback(reason.isEmpty ? "分辨率切换失败" : reason)
            return
        }
        if msg.hasPrefix("host_update:") {
            guard hostUpdateActive, !hostUpdateFailed else { return }
            let parts = msg.split(separator: ":", maxSplits: 3, omittingEmptySubsequences: false).map(String.init)
            let phase = parts.count > 1 ? parts[1] : ""
            guard ["checking", "up_to_date", "downloading", "verifying", "installing", "restarting", "error"].contains(phase) else { return }
            hostUpdateAckTask?.cancel()
            hostUpdateAckTask = nil
            let rawPct = parts.count > 2 ? (Double(parts[2]) ?? 0) : 0
            let pct = rawPct.isFinite ? min(100, max(0, rawPct)) : 0
            let detail = parts.count > 3 ? parts[3] : ""
            switch phase {
            case "checking":
                guard hostUpdateStageIndex == 0 else { return }
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 0
                hostUpdateProgress = 0.08
                hostUpdateStatusText = "正在检查最新版本..."
            case "up_to_date":
                guard hostUpdateStageIndex == 0 else { return }
                dismissRemoteHostUpdate()
                showFeedback(detail.isEmpty ? "被控端已是最新版本" : "被控端已是最新版本 v\(detail)")
            case "downloading":
                guard hostUpdateStageIndex <= 1 else { return }
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 1
                hostUpdateProgress = max(0.08, min(0.90, pct / 100.0))
                let pctInt = Int(pct.rounded())
                hostUpdateStatusText = detail.isEmpty ? "正在下载更新包 (\(pctInt)%)" : "正在下载 v\(detail) (\(pctInt)%)"
            case "verifying":
                guard hostUpdateStageIndex <= 2 else { return }
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 2
                hostUpdateProgress = 0.92
                hostUpdateStatusText = "正在校验安装包..."
            case "installing":
                guard hostUpdateStageIndex <= 3 else { return }
                if Self.updateVersionComponents(detail) != nil { hostUpdateExpectedVersion = detail }
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 3
                hostUpdateProgress = 0.95
                hostUpdateAwaitingReconnect = true
                hostUpdateStatusText = detail.isEmpty ? "正在安装更新..." : "正在安装 v\(detail)..."
            case "restarting":
                if Self.updateVersionComponents(detail) != nil { hostUpdateExpectedVersion = detail }
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 4
                hostUpdateProgress = 0.98
                hostUpdateAwaitingReconnect = true
                hostUpdateStatusText = "被控端重启中，完成后自动恢复连接..."
            case "error":
                hostUpdateActive = true
                hostUpdateFailed = true
                hostUpdateAwaitingReconnect = false
                hostUpdateStatusText = detail.isEmpty ? "更新失败，请稍后重试" : "更新失败：\(detail)"
            default:
                break
            }
        }
    }

    init(uiConfig: MacViewerUiConfig = MacViewerUiConfig.load()) {
        self.uiConfig = uiConfig
        self.showNetHud = uiConfig.desktopNetHud
    }

    var qualityChipTitle: String {
        "\(qualityTier.title)·\(targetFps.shortChipLabel)"
    }

    var visibleToolbarItems: [MacToolbarItemId] {
        uiConfig.visibleItems(viewOnly: viewOnly, showNetHud: showNetHud)
    }

    func toggleControlHub(tab: MacHubTab? = nil) {
        let targetTab = tab ?? lastHubTab
        if case .controlHub(let cur) = activePopup, tab == nil || cur == targetTab {
            activePopup = .none
        } else {
            lastHubTab = targetTab
            if targetTab != .security {
                securityWallpaperViewOpen = false
            }
            activePopup = .controlHub(targetTab)
        }
    }

    func openControlHub(tab: MacHubTab) {
        lastHubTab = tab
        if tab != .security {
            securityWallpaperViewOpen = false
        }
        activePopup = .controlHub(tab)
    }

    func closePopup() {
        activePopup = .none
        pendingPowerConfirm = nil
    }

    /// Handles `QlinkBridge.onMicCaptureStateChanged`:
    /// - Clean stops (`active == false`, `errorMessage == nil` or empty) update `micEnabled = false`
    ///   without raising a false error banner.
    /// - Real failures (`active == false` with non-empty `errorMessage`) clear transient feedback
    ///   and surface the actionable `micFailureBanner`.
    func handleMicCaptureStateChanged(active: Bool, errorMessage: String?) {
        micEnabled = active
        if active {
            micFailureBanner = nil
            return
        }
        if let detail = errorMessage?.trimmingCharacters(in: .whitespacesAndNewlines), !detail.isEmpty {
            feedbackClearTask?.cancel()
            feedbackBanner = nil
            micFailureBanner = detail
        }
    }

    func showFeedback(_ message: String) {
        feedbackBanner = message
        feedbackClearTask?.cancel()
        feedbackClearTask = Task {
            try? await Task.sleep(nanoseconds: 2_800_000_000)
            if !Task.isCancelled {
                feedbackBanner = nil
            }
        }
    }

    func armOrConfirmPower(_ action: String) -> Bool {
        if pendingPowerConfirm == action {
            pendingPowerConfirm = nil
            powerConfirmClearTask?.cancel()
            return true
        }
        pendingPowerConfirm = action
        powerConfirmClearTask?.cancel()
        powerConfirmClearTask = Task {
            try? await Task.sleep(nanoseconds: 5_000_000_000)
            if !Task.isCancelled {
                pendingPowerConfirm = nil
            }
        }
        return false
    }

    func undoLastAnnotation() {
        guard !annotationStrokes.isEmpty else { return }
        annotationStrokes.removeLast()
    }

    func clearAllAnnotations(bridge: QlinkBridge) {
        annotationStrokes.removeAll()
        bridge.clearAnnotations()
        showFeedback("已清除全部屏幕批注")
    }

    func appendCompletedStroke(_ points: [CGPoint], bridge: QlinkBridge) {
        guard points.count >= 1 else { return }
        let strokeId = nextAnnotationStrokeId
        nextAnnotationStrokeId &+= 1
        let stroke = MacAnnotationStroke(
            id: strokeId,
            colorArgb: annotationColor.rawValue,
            thickness: annotationThickness,
            points: points
        )
        annotationStrokes.append(stroke)
        if annotationStrokes.count > 120 {
            annotationStrokes.removeFirst(annotationStrokes.count - 120)
        }
        var flat: [Float] = []
        flat.reserveCapacity(points.count * 2)
        for p in points {
            flat.append(Float(min(1, max(0, p.x))))
            flat.append(Float(min(1, max(0, p.y))))
        }
        bridge.sendAnnotationStroke(
            strokeId: strokeId,
            colorArgb: annotationColor.rawValue,
            thickness: annotationThickness,
            pointsXy: flat
        )
    }
}

// MARK: - Safe Display Selection & Resolution Mode Helpers (Non-Contiguous Display ID Safe)

/// Pure helpers for looking up, labeling, cycling, and listing resolution modes for remote displays
/// without assuming contiguous 0..N-1 `RemoteDisplayInfo.index` values.
enum MacDisplaySelectionHelper {
    static let fallbackResolutionModes: [String] = [
        "3840x2160",
        "2560x1440",
        "1920x1080",
        "1600x900",
        "1280x720",
    ]

    /// Finds the active display by matching `display.index == activeIndex` (never indexing the array directly).
    static func activeDisplay(
        in displays: [RemoteDisplayInfo],
        activeIndex: UInt32
    ) -> RemoteDisplayInfo? {
        displays.first(where: { $0.index == activeIndex })
    }

    /// 1-based ordinal position (1...displays.count) of the active display for human-readable UI badges.
    static func activeOrdinal(
        in displays: [RemoteDisplayInfo],
        activeIndex: UInt32
    ) -> Int {
        guard !displays.isEmpty else { return 1 }
        if let pos = displays.firstIndex(where: { $0.index == activeIndex }) {
            return pos + 1
        }
        return 1
    }

    /// Cycles by array position (never modular arithmetic on `activeIndex`) and returns the target display's real `index`.
    static func cycledDisplayIndex(
        in displays: [RemoteDisplayInfo],
        activeIndex: UInt32,
        step: Int
    ) -> UInt32? {
        guard !displays.isEmpty else { return nil }
        let count = displays.count
        guard count > 1 else { return displays[0].index }
        let currentPos = displays.firstIndex(where: { $0.index == activeIndex }) ?? 0
        let normalizedStep = ((step % count) + count) % count
        let nextPos = (currentPos + normalizedStep) % count
        return displays[nextPos].index
    }

    /// Returns all supported resolution modes for the active display without 3-mode truncation,
    /// deduplicated in host order and followed by `"restore"`.
    static func resolutionModes(
        in displays: [RemoteDisplayInfo],
        activeIndex: UInt32
    ) -> [String] {
        let rawModes: [String]
        if let active = activeDisplay(in: displays, activeIndex: activeIndex),
           let modes = active.supported_modes, !modes.isEmpty {
            rawModes = modes
        } else {
            rawModes = fallbackResolutionModes
        }
        var seen = Set<String>()
        var result: [String] = []
        for mode in rawModes {
            let trimmed = mode.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty, trimmed != "restore", seen.insert(trimmed).inserted else { continue }
            result.append(trimmed)
        }
        if result.isEmpty {
            result = fallbackResolutionModes
        }
        result.append("restore")
        return result
    }
}
#endif
