import SwiftUI
import UIKit

enum IOSKeymapWidgetType: String, Codable {
    case singleKey, comboKey, radialWheel, mouseButton, scrollWheel, keyboardTrigger, joystick
}

enum IOSKeyTriggerMode: String, Codable, CaseIterable, Identifiable {
    case hold
    case toggle
    case tap

    var id: String { rawValue }
    var label: String {
        switch self {
        case .hold: return "按住"
        case .toggle: return "锁定"
        case .tap: return "点按"
        }
    }
}

enum IOSCamera3DTriggerMode: String, Codable, CaseIterable, Identifiable {
    case followMouse, holdLeft, holdRight, holdMiddle
    var id: String { rawValue }
    var label: String {
        switch self {
        case .followMouse: return "跟随鼠标移动"
        case .holdLeft: return "左键按住拖拽"
        case .holdRight: return "右键按住拖拽"
        case .holdMiddle: return "中键按住拖拽"
        }
    }
}

enum IOSCamera3DZone: String, Codable, CaseIterable, Identifiable {
    case fullscreen, rightHalf
    var id: String { rawValue }
    var label: String { self == .fullscreen ? "全屏" : "右半屏" }
}

struct IOSRadialSector: Codable, Equatable, Identifiable {
    var id: String { "\(label)_\(vks.map(String.init).joined(separator: "_"))" }
    var label: String
    var vks: [UInt32]
}

struct IOSKeymapWidget: Codable, Identifiable, Equatable {
    let id: String
    let type: IOSKeymapWidgetType
    var label: String
    /// Landscape normalized position (0..1)
    var xNorm: CGFloat
    var yNorm: CGFloat
    /// Independent Portrait normalized position (0..1); nil falls back to safe portrait mapping of xNorm/yNorm
    var portraitXNorm: CGFloat? = nil
    var portraitYNorm: CGFloat? = nil
    var sizePt: CGFloat
    var vks: [UInt32]
    var mouseButton: UInt32
    var sectors: [IOSRadialSector]
    var triggerMode: IOSKeyTriggerMode = .hold
    var sprintOnEdge: Bool = false

    func posNorm(isLandscape: Bool) -> CGPoint {
        if isLandscape {
            return CGPoint(x: xNorm, y: yNorm)
        }
        let px = portraitXNorm ?? min(0.90, max(0.10, xNorm))
        let py = portraitYNorm ?? min(0.86, max(0.14, yNorm))
        return CGPoint(x: px, y: py)
    }

    mutating func setPosNorm(_ pt: CGPoint, isLandscape: Bool) {
        let cx = min(0.95, max(0.05, pt.x))
        let cy = min(0.90, max(0.11, pt.y))
        if isLandscape {
            xNorm = cx
            yNorm = cy
        } else {
            portraitXNorm = cx
            portraitYNorm = cy
        }
    }

    init(
        id: String,
        type: IOSKeymapWidgetType,
        label: String,
        xNorm: CGFloat,
        yNorm: CGFloat,
        portraitXNorm: CGFloat? = nil,
        portraitYNorm: CGFloat? = nil,
        sizePt: CGFloat,
        vks: [UInt32],
        mouseButton: UInt32,
        sectors: [IOSRadialSector],
        triggerMode: IOSKeyTriggerMode = .hold,
        sprintOnEdge: Bool = false
    ) {
        self.id = id
        self.type = type
        self.label = label
        self.xNorm = xNorm
        self.yNorm = yNorm
        self.portraitXNorm = portraitXNorm
        self.portraitYNorm = portraitYNorm
        self.sizePt = sizePt
        self.vks = vks
        self.mouseButton = mouseButton
        self.sectors = sectors
        self.triggerMode = triggerMode
        self.sprintOnEdge = sprintOnEdge
    }

    private enum CodingKeys: String, CodingKey {
        case id, type, label, xNorm, yNorm, portraitXNorm, portraitYNorm, sizePt, vks, mouseButton, sectors, triggerMode, sprintOnEdge
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        type = try c.decode(IOSKeymapWidgetType.self, forKey: .type)
        label = try c.decode(String.self, forKey: .label)
        xNorm = try c.decode(CGFloat.self, forKey: .xNorm)
        yNorm = try c.decode(CGFloat.self, forKey: .yNorm)
        portraitXNorm = try c.decodeIfPresent(CGFloat.self, forKey: .portraitXNorm)
        portraitYNorm = try c.decodeIfPresent(CGFloat.self, forKey: .portraitYNorm)
        sizePt = try c.decode(CGFloat.self, forKey: .sizePt)
        vks = try c.decodeIfPresent([UInt32].self, forKey: .vks) ?? []
        mouseButton = try c.decodeIfPresent(UInt32.self, forKey: .mouseButton) ?? 1
        sectors = try c.decodeIfPresent([IOSRadialSector].self, forKey: .sectors) ?? []
        triggerMode = try c.decodeIfPresent(IOSKeyTriggerMode.self, forKey: .triggerMode) ?? .hold
        sprintOnEdge = try c.decodeIfPresent(Bool.self, forKey: .sprintOnEdge) ?? false
    }
}

struct IOSCamera3DConfig: Codable, Equatable {
    var enabled: Bool = false
    var triggerMode: IOSCamera3DTriggerMode = .followMouse
    var zone: IOSCamera3DZone = .fullscreen
    var sensitivityX: Double = 1.0
    var sensitivityY: Double = 1.0
    var autoHideVirtualKeys: Bool = false
    var disableGameCanvasClick: Bool = false
}

struct IOSKeymapProfile: Codable, Identifiable, Equatable {
    let id: String
    var name: String
    var widgets: [IOSKeymapWidget]
    var camera3D: IOSCamera3DConfig
}

@MainActor
final class IOSKeymapStore: ObservableObject {
    @Published var profiles: [IOSKeymapProfile] = []
    @Published var activeProfileId: String = "fps_default"
    private let key = "qlink.ios.keymap.profiles.v1"

    init() {
        load()
    }

    var activeProfile: IOSKeymapProfile {
        profiles.first(where: { $0.id == activeProfileId }) ?? profiles[0]
    }

    func saveProfile(_ updated: IOSKeymapProfile) {
        if let idx = profiles.firstIndex(where: { $0.id == updated.id }) {
            profiles[idx] = updated
        } else {
            profiles.append(updated)
        }
        activeProfileId = updated.id
        persist()
    }

    func selectProfile(_ id: String) {
        if profiles.contains(where: { $0.id == id }) {
            activeProfileId = id
            persist()
        }
    }

    @discardableResult
    func createProfile(name: String, basedOn template: IOSKeymapProfile? = nil) -> IOSKeymapProfile {
        let newId = "custom_\(UUID().uuidString.prefix(8))"
        let cleanName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let profile = IOSKeymapProfile(
            id: newId,
            name: cleanName.isEmpty ? "自定义方案 \(profiles.count + 1)" : cleanName,
            widgets: template?.widgets ?? [],
            camera3D: template?.camera3D ?? IOSCamera3DConfig()
        )
        profiles.append(profile)
        activeProfileId = profile.id
        persist()
        return profile
    }

    func duplicateProfile(_ id: String) {
        guard let src = profiles.first(where: { $0.id == id }) else { return }
        _ = createProfile(name: "\(src.name) 副本", basedOn: src)
    }

    func deleteProfile(_ id: String) {
        guard profiles.count > 1 else { return }
        profiles.removeAll { $0.id == id }
        if !profiles.contains(where: { $0.id == activeProfileId }) {
            activeProfileId = profiles[0].id
        }
        persist()
    }

    func resetDefaults() {
        profiles = Self.defaultProfiles()
        activeProfileId = profiles[0].id
        persist()
    }

    private func load() {
        if let data = UserDefaults.standard.data(forKey: key),
           let decoded = try? JSONDecoder().decode([IOSKeymapProfile].self, from: data),
           !decoded.isEmpty {
            profiles = decoded
        } else {
            profiles = Self.defaultProfiles()
        }
        let savedActive = UserDefaults.standard.string(forKey: "qlink.ios.keymap.active") ?? profiles[0].id
        activeProfileId = profiles.contains(where: { $0.id == savedActive }) ? savedActive : profiles[0].id
    }

    private func persist() {
        if let data = try? JSONEncoder().encode(profiles) {
            UserDefaults.standard.set(data, forKey: key)
        }
        UserDefaults.standard.set(activeProfileId, forKey: "qlink.ios.keymap.active")
    }

    nonisolated static func defaultProfiles() -> [IOSKeymapProfile] {
        [
            fpsPreset(),
            mmoPreset(),
            officePreset(),
        ]
    }

    nonisolated static func fpsPreset() -> IOSKeymapProfile {
        IOSKeymapProfile(
            id: "fps_default",
            name: "FPS / 3D 射击",
            widgets: [
                IOSKeymapWidget(
                    id: "joy_wasd",
                    type: .joystick,
                    label: "WASD",
                    xNorm: 0.16,
                    yNorm: 0.70,
                    sizePt: 132,
                    vks: [0x57, 0x41, 0x53, 0x44],
                    mouseButton: 1,
                    sectors: [],
                    triggerMode: .hold,
                    sprintOnEdge: true
                ),
                IOSKeymapWidget(id: "fire", type: .mouseButton, label: "开火", xNorm: 0.85, yNorm: 0.62, sizePt: 60, vks: [], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "aim", type: .mouseButton, label: "瞄准", xNorm: 0.74, yNorm: 0.50, sizePt: 52, vks: [], mouseButton: 2, sectors: []),
                IOSKeymapWidget(id: "jump", type: .singleKey, label: "跳", xNorm: 0.88, yNorm: 0.80, sizePt: 52, vks: [0x20], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "crouch", type: .singleKey, label: "蹲 C", xNorm: 0.76, yNorm: 0.82, sizePt: 48, vks: [0x43], mouseButton: 1, sectors: [], triggerMode: .toggle),
                IOSKeymapWidget(id: "reload", type: .singleKey, label: "R", xNorm: 0.86, yNorm: 0.42, sizePt: 48, vks: [0x52], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "interact", type: .singleKey, label: "F", xNorm: 0.66, yNorm: 0.68, sizePt: 46, vks: [0x46], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "bag", type: .singleKey, label: "Tab", xNorm: 0.12, yNorm: 0.34, sizePt: 46, vks: [0x09], mouseButton: 1, sectors: []),
            ],
            camera3D: IOSCamera3DConfig(
                enabled: true,
                triggerMode: .followMouse,
                zone: .rightHalf,
                sensitivityX: 1.0,
                sensitivityY: 1.0,
                autoHideVirtualKeys: false,
                disableGameCanvasClick: false
            )
        )
    }

    nonisolated static func mmoPreset() -> IOSKeymapProfile {
        IOSKeymapProfile(
            id: "mmo_arpg",
            name: "MMO / ARPG 动作",
            widgets: [
                IOSKeymapWidget(
                    id: "joy_mmo",
                    type: .joystick,
                    label: "WASD",
                    xNorm: 0.16,
                    yNorm: 0.70,
                    sizePt: 132,
                    vks: [0x57, 0x41, 0x53, 0x44],
                    mouseButton: 1,
                    sectors: [],
                    triggerMode: .hold,
                    sprintOnEdge: true
                ),
                IOSKeymapWidget(id: "atk", type: .mouseButton, label: "普攻", xNorm: 0.86, yNorm: 0.74, sizePt: 62, vks: [], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "dodge", type: .singleKey, label: "闪避", xNorm: 0.73, yNorm: 0.82, sizePt: 50, vks: [0x10], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "sk_q", type: .singleKey, label: "Q", xNorm: 0.74, yNorm: 0.62, sizePt: 50, vks: [0x51], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "sk_e", type: .singleKey, label: "E", xNorm: 0.82, yNorm: 0.50, sizePt: 50, vks: [0x45], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "sk_r", type: .singleKey, label: "R", xNorm: 0.90, yNorm: 0.44, sizePt: 50, vks: [0x52], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "sk_1", type: .singleKey, label: "1", xNorm: 0.58, yNorm: 0.82, sizePt: 44, vks: [0x31], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "sk_2", type: .singleKey, label: "2", xNorm: 0.65, yNorm: 0.82, sizePt: 44, vks: [0x32], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "sk_space", type: .singleKey, label: "跳", xNorm: 0.90, yNorm: 0.60, sizePt: 46, vks: [0x20], mouseButton: 1, sectors: []),
            ],
            camera3D: IOSCamera3DConfig(
                enabled: true,
                triggerMode: .holdRight,
                zone: .rightHalf,
                sensitivityX: 1.0,
                sensitivityY: 1.0,
                autoHideVirtualKeys: false,
                disableGameCanvasClick: false
            )
        )
    }

    nonisolated static func officePreset() -> IOSKeymapProfile {
        IOSKeymapProfile(
            id: "codex",
            name: "办公效率",
            widgets: [
                IOSKeymapWidget(
                    id: "wheel_edit",
                    type: .radialWheel,
                    label: "效率轮盘",
                    xNorm: 0.18,
                    yNorm: 0.44,
                    sizePt: 146,
                    vks: [],
                    mouseButton: 1,
                    sectors: [
                        IOSRadialSector(label: "复制", vks: [0x11, 0x43]),
                        IOSRadialSector(label: "全选", vks: [0x11, 0x41]),
                        IOSRadialSector(label: "截屏", vks: [0x5B, 0x10, 0x53]),
                        IOSRadialSector(label: "撤回", vks: [0x11, 0x5A]),
                        IOSRadialSector(label: "粘贴", vks: [0x11, 0x56]),
                    ]
                ),
                IOSKeymapWidget(
                    id: "wheel_confirm",
                    type: .radialWheel,
                    label: "确认轮盘",
                    xNorm: 0.17,
                    yNorm: 0.74,
                    sizePt: 112,
                    vks: [],
                    mouseButton: 1,
                    sectors: [
                        IOSRadialSector(label: "Enter", vks: [0x0D]),
                        IOSRadialSector(label: "Esc", vks: [0x1B]),
                    ]
                ),
                IOSKeymapWidget(id: "m_left", type: .mouseButton, label: "左键", xNorm: 0.36, yNorm: 0.80, sizePt: 52, vks: [], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "m_mid", type: .mouseButton, label: "中键", xNorm: 0.45, yNorm: 0.80, sizePt: 52, vks: [], mouseButton: 3, sectors: []),
                IOSKeymapWidget(id: "m_right", type: .mouseButton, label: "右键", xNorm: 0.54, yNorm: 0.80, sizePt: 52, vks: [], mouseButton: 2, sectors: []),
                IOSKeymapWidget(id: "k_back", type: .singleKey, label: "Back", xNorm: 0.80, yNorm: 0.34, sizePt: 50, vks: [0x08], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "k_kb", type: .keyboardTrigger, label: "键盘", xNorm: 0.89, yNorm: 0.34, sizePt: 50, vks: [], mouseButton: 1, sectors: []),
                IOSKeymapWidget(id: "k_scroll", type: .scrollWheel, label: "滚轮", xNorm: 0.86, yNorm: 0.58, sizePt: 60, vks: [], mouseButton: 1, sectors: []),
            ],
            camera3D: IOSCamera3DConfig()
        )
    }
}

// MARK: - Graphics Components (Radial Wheel & WASD Virtual Joystick)

struct IOSRadialWheelGraphic: View {
    let sectors: [IOSRadialSector]
    let highlighted: Int
    let sizePt: CGFloat

    private var sectorCount: Int { max(1, sectors.count) }
    private var sweepDegrees: Double { 360.0 / Double(sectorCount) }

    var body: some View {
        ZStack {
            Circle()
                .fill(Color.black.opacity(0.66))
                .overlay(Circle().strokeBorder(Color.white.opacity(0.22), lineWidth: 1.0))
                .frame(width: sizePt, height: sizePt)

            wheelCanvas
                .frame(width: sizePt, height: sizePt)

            sectorLabels

            centerCancelBadge
        }
        .frame(width: sizePt, height: sizePt)
    }

    private var wheelCanvas: some View {
        let count = sectorCount
        let sweep = sweepDegrees
        return Canvas { ctx, sz in
            let center = CGPoint(x: sz.width * 0.5, y: sz.height * 0.5)
            let r: CGFloat = min(sz.width, sz.height) * 0.5
            if highlighted >= 0 && highlighted < count {
                let startDeg = -90.0 + Double(highlighted) * sweep
                let endDeg = -90.0 + Double(highlighted + 1) * sweep
                var p = Path()
                p.move(to: center)
                p.addArc(
                    center: center,
                    radius: r,
                    startAngle: .degrees(startDeg),
                    endAngle: .degrees(endDeg),
                    clockwise: false
                )
                p.closeSubpath()
                ctx.fill(p, with: .color(RemotePalette.primaryBlue.opacity(0.78)))
            }
            let innerR = r * 0.34
            for i in 0..<count {
                let rad = (-90.0 + Double(i) * sweep) * .pi / 180.0
                let cosVal = CGFloat(cos(rad))
                let sinVal = CGFloat(sin(rad))
                var line = Path()
                line.move(to: CGPoint(x: center.x + innerR * cosVal, y: center.y + innerR * sinVal))
                line.addLine(to: CGPoint(x: center.x + r * cosVal, y: center.y + r * sinVal))
                ctx.stroke(line, with: .color(Color.white.opacity(0.28)), lineWidth: 1.0)
            }
        }
    }

    private var sectorLabels: some View {
        let sweep = sweepDegrees
        let lr: CGFloat = sizePt * 0.32
        let fontSize: CGFloat = max(9, sizePt * 0.08)
        return ForEach(Array(sectors.enumerated()), id: \.offset) { idx, sec in
            let rad = (-90.0 + (Double(idx) + 0.5) * sweep) * .pi / 180.0
            let dx = lr * CGFloat(cos(rad))
            let dy = lr * CGFloat(sin(rad))
            Text(sec.label)
                .font(.system(size: fontSize, weight: .semibold))
                .foregroundStyle(.white)
                .lineLimit(1)
                .offset(x: dx, y: dy)
        }
    }

    private var centerCancelBadge: some View {
        let badgeSize = sizePt * 0.30
        let iconSize = max(10, sizePt * 0.09)
        return Image(systemName: "xmark")
            .font(.system(size: iconSize, weight: .semibold))
            .foregroundStyle(.white.opacity(0.85))
            .frame(width: badgeSize, height: badgeSize)
            .background(RemotePalette.cardSurfaceAlt, in: Circle())
    }
}

struct IOSVirtualJoystickGraphic: View {
    let sizePt: CGFloat
    let vector: CGPoint // normalized (-1...1)
    let active: Bool
    let sprinting: Bool
    let sprintEnabled: Bool

    var body: some View {
        let knobSize = sizePt * 0.40
        let travel = sizePt * 0.30
        ZStack {
            Circle()
                .fill(Color.black.opacity(active ? 0.55 : 0.44))
                .overlay(
                    Circle().strokeBorder(
                        sprinting ? RemotePalette.warningOrange : (active ? RemotePalette.primaryBlue : Color.white.opacity(0.28)),
                        lineWidth: active ? 1.8 : 1.1
                    )
                )
                .frame(width: sizePt, height: sizePt)

            // Cardinal WASD hints
            Text("W").font(.system(size: 10, weight: .bold)).foregroundStyle(vector.y < -0.25 ? RemotePalette.primaryBlue : Color.white.opacity(0.55))
                .offset(y: -sizePt * 0.37)
            Text("S").font(.system(size: 10, weight: .bold)).foregroundStyle(vector.y > 0.25 ? RemotePalette.primaryBlue : Color.white.opacity(0.55))
                .offset(y: sizePt * 0.37)
            Text("A").font(.system(size: 10, weight: .bold)).foregroundStyle(vector.x < -0.25 ? RemotePalette.primaryBlue : Color.white.opacity(0.55))
                .offset(x: -sizePt * 0.37)
            Text("D").font(.system(size: 10, weight: .bold)).foregroundStyle(vector.x > 0.25 ? RemotePalette.primaryBlue : Color.white.opacity(0.55))
                .offset(x: sizePt * 0.37)

            if sprintEnabled && sprinting {
                Text("冲刺")
                    .font(.system(size: 9, weight: .bold))
                    .foregroundStyle(RemotePalette.warningOrange)
                    .offset(y: -sizePt * 0.56)
            }

            // Thumb puck
            Circle()
                .fill(
                    sprinting
                        ? RemotePalette.warningOrange.opacity(0.92)
                        : (active ? RemotePalette.primaryBlue.opacity(0.92) : Color.white.opacity(0.32))
                )
                .overlay(Circle().strokeBorder(Color.white.opacity(0.55), lineWidth: 1.0))
                .frame(width: knobSize, height: knobSize)
                .offset(x: vector.x * travel, y: vector.y * travel)
        }
        .frame(width: sizePt, height: sizePt)
    }
}

// MARK: - Native UIKit Multi-Touch Keymap Runtime Engine (UU远程-Grade Zero-Conflict Multi-Touch)

@MainActor
private final class IOSKeymapVisualState: ObservableObject {
    @Published var pressedIds: Set<String> = []
    @Published var toggledIds: Set<String> = []
    @Published var joystickVectors: [String: CGPoint] = [:]
    @Published var joystickSprinting: Set<String> = []
    @Published var radialHighlights: [String: Int] = [:]
    @Published var scrollThumbOffsets: [String: CGFloat] = [:]
    @Published var keysTemporarilyHidden: Bool = false
}

struct IOSKeymapRuntimeOverlay: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var store: RemoteSessionStore
    let profile: IOSKeymapProfile
    let onOpenKeyboard: () -> Void
    let onMouseButton: (UInt32, Bool) -> Void
    let onCameraTransform: (CGPoint, CGFloat?) -> Void
    var onCanvasTap: ((Float, Float) -> Void)? = nil
    var onIndirectPointerTouch: ((Set<UITouch>, UIEvent?, UITouch.Phase) -> Void)? = nil
    var releaseToken: Int = 0

    @StateObject private var visual = IOSKeymapVisualState()

    var body: some View {
        GeometryReader { geo in
            let isLandscapeLayout = geo.size.width > geo.size.height
            ZStack {
                // Visual widget layer (purely rendered; all multi-touch routed by UIKit surface above)
                if !visual.keysTemporarilyHidden {
                    ForEach(profile.widgets) { w in
                        let pos = w.posNorm(isLandscape: isLandscapeLayout)
                        IOSKeymapWidgetVisual(
                            widget: w,
                            scale: store.keymapScale,
                            pressed: visual.pressedIds.contains(w.id),
                            toggled: visual.toggledIds.contains(w.id),
                            joyVec: visual.joystickVectors[w.id] ?? .zero,
                            joySprint: visual.joystickSprinting.contains(w.id),
                            radialIdx: visual.radialHighlights[w.id] ?? -1,
                            scrollThumbOffset: visual.scrollThumbOffsets[w.id] ?? 0
                        )
                        .opacity(max(0.15, store.keymapOpacity))
                        .position(x: pos.x * geo.size.width, y: pos.y * geo.size.height)
                    }
                    .allowsHitTesting(false)
                }

                // True multi-touch UIKit router: passes empty-area touches directly through to video canvas!
                IOSKeymapMultiTouchSurface(
                    profile: profile,
                    scale: store.keymapScale,
                    cameraSensitivity: store.cameraSensitivity,
                    viewOnly: store.viewOnly,
                    keysHidden: visual.keysTemporarilyHidden,
                    isLandscapeLayout: isLandscapeLayout,
                    bridge: bridge,
                    store: store,
                    visual: visual,
                    onOpenKeyboard: onOpenKeyboard,
                    onMouseButton: onMouseButton,
                    onCameraTransform: onCameraTransform,
                    onCanvasTap: onCanvasTap,
                    onIndirectPointerTouch: onIndirectPointerTouch,
                    releaseToken: releaseToken
                )

                // Req 7: Quick hide/show toggle — ONLY eye icon, NO text!
                if profile.camera3D.autoHideVirtualKeys {
                    VStack {
                        HStack {
                            Spacer()
                            Button {
                                withAnimation(.easeOut(duration: 0.16)) {
                                    visual.keysTemporarilyHidden.toggle()
                                }
                            } label: {
                                Image(systemName: visual.keysTemporarilyHidden ? "eye" : "eye.slash")
                                    .font(.system(size: 14, weight: .semibold))
                                    .foregroundStyle(.white)
                                    .frame(width: 34, height: 34)
                                    .remoteFlatSurface(in: Circle(), fill: Color.black.opacity(0.68))
                            }
                            .buttonStyle(.plain)
                            .padding(.trailing, 10)
                            .padding(.top, 8)
                        }
                        Spacer()
                    }
                }
            }
        }
        .ignoresSafeArea(.keyboard)
    }
}

private struct IOSKeymapWidgetVisual: View {
    let widget: IOSKeymapWidget
    let scale: Double
    let pressed: Bool
    let toggled: Bool
    let joyVec: CGPoint
    let joySprint: Bool
    let radialIdx: Int
    var scrollThumbOffset: CGFloat = 0

    var body: some View {
        let sz = widget.sizePt * scale
        let active = pressed || toggled
        switch widget.type {
        case .joystick:
            IOSVirtualJoystickGraphic(
                sizePt: sz,
                vector: joyVec,
                active: pressed,
                sprinting: joySprint,
                sprintEnabled: widget.sprintOnEdge
            )

        case .radialWheel:
            // Req 7: Collapsed compact circular trigger button at rest; expands into radial wheel on press-and-hold,
            // and collapses back on release!
            if pressed {
                IOSRadialWheelGraphic(sectors: widget.sectors, highlighted: radialIdx, sizePt: sz)
                    .transition(.scale(scale: 0.45).combined(with: .opacity))
            } else {
                let compactSize: CGFloat = 46 * min(1.25, max(0.85, scale))
                let badgeText = widget.label.isEmpty
                    ? (widget.sectors.first?.label ?? "轮盘")
                    : widget.label
                VStack(spacing: 2) {
                    Image(systemName: "circle.grid.cross")
                        .font(.system(size: compactSize * 0.34, weight: .medium))
                        .foregroundStyle(.white.opacity(0.92))
                    Text(badgeText)
                        .font(.system(size: 8.5, weight: .semibold))
                        .foregroundStyle(.white.opacity(0.85))
                        .lineLimit(1)
                }
                .frame(width: compactSize, height: compactSize)
                .background(Color.black.opacity(0.62), in: Circle())
                .overlay(
                    Circle().strokeBorder(Color.white.opacity(0.22), lineWidth: 0.9)
                )
            }

        case .mouseButton:
            let zone: UuMouseButtonIcon.Zone = widget.mouseButton == 2 ? .right : (widget.mouseButton == 3 ? .middle : .left)
            ZStack {
                VStack(spacing: 1) {
                    UuMouseButtonIcon(zone: zone, size: sz * 0.44)
                    if !widget.label.isEmpty {
                        Text(widget.label)
                            .font(.system(size: max(8, sz * 0.17), weight: .semibold))
                            .foregroundStyle(.white.opacity(0.92))
                            .lineLimit(1)
                    }
                }
                .frame(width: sz, height: sz)
                .remoteFilledPill(
                    in: Circle(),
                    fill: active ? RemotePalette.primaryBlue : Color.black.opacity(0.60)
                )
                .overlay(
                    Circle().strokeBorder(
                        toggled ? RemotePalette.warningOrange : (active ? Color.white.opacity(0.5) : Color.white.opacity(0.18)),
                        lineWidth: toggled ? 2.0 : 0.8
                    )
                )
            }

        case .scrollWheel:
            // Req 6: Visible movable slider thumb inside rounded dark track (NO arrow-only buttons!)
            let trackW = max(30, sz * 0.50)
            let trackH = max(108, sz * 1.45)
            let thumbH = max(36, trackH * 0.35)
            ZStack {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(Color.black.opacity(pressed ? 0.80 : 0.62))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(Color.white.opacity(0.16), lineWidth: 0.8)
                    )
                    .frame(width: trackW, height: trackH)
                VStack(spacing: 4) {
                    Image(systemName: "arrowtriangle.up.fill")
                        .font(.system(size: 6.5))
                        .foregroundStyle(RemotePalette.primaryBlue)
                    Circle()
                        .fill(RemotePalette.primaryBlue)
                        .frame(width: 4.5, height: 4.5)
                    Image(systemName: "arrowtriangle.down.fill")
                        .font(.system(size: 6.5))
                        .foregroundStyle(RemotePalette.primaryBlue)
                }
                .frame(width: trackW - 6, height: thumbH)
                .background(Color(white: 0.86), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                .offset(y: scrollThumbOffset)
            }

        case .keyboardTrigger:
            Image(systemName: "keyboard")
                .font(.system(size: sz * 0.38, weight: .medium))
                .foregroundStyle(.white)
                .frame(width: sz, height: sz)
                .remoteFlatSurface(in: Circle(), fill: pressed ? RemotePalette.primaryBlue : Color.black.opacity(0.60))

        case .singleKey, .comboKey:
            ZStack(alignment: .bottom) {
                Text(widget.label)
                    .font(.system(size: widget.label.count > 4 ? max(8.5, sz * 0.18) : max(10, sz * 0.24), weight: .semibold))
                    .foregroundStyle(.white)
                    .multilineTextAlignment(.center)
                    .lineLimit(2)
                    .minimumScaleFactor(0.7)
                    .padding(.horizontal, 4)
                    .frame(width: sz, height: sz)
                    .remoteFilledPill(
                        in: Circle(),
                        fill: active ? RemotePalette.primaryBlue : Color.black.opacity(0.60)
                    )
                    .overlay(
                        Circle().strokeBorder(
                            toggled ? RemotePalette.warningOrange : (active ? Color.white.opacity(0.55) : Color.white.opacity(0.20)),
                            lineWidth: toggled ? 2.0 : 0.9
                        )
                    )
                if widget.triggerMode == .toggle {
                    Circle()
                        .fill(toggled ? RemotePalette.warningOrange : Color.white.opacity(0.35))
                        .frame(width: 5, height: 5)
                        .offset(y: -4)
                }
            }
        }
    }
}

private struct IOSKeymapMultiTouchSurface: UIViewRepresentable {
    let profile: IOSKeymapProfile
    let scale: Double
    let cameraSensitivity: Double
    let viewOnly: Bool
    let keysHidden: Bool
    let isLandscapeLayout: Bool
    let bridge: QlinkBridge
    let store: RemoteSessionStore
    let visual: IOSKeymapVisualState
    let onOpenKeyboard: () -> Void
    let onMouseButton: (UInt32, Bool) -> Void
    let onCameraTransform: (CGPoint, CGFloat?) -> Void
    let onCanvasTap: ((Float, Float) -> Void)?
    let onIndirectPointerTouch: ((Set<UITouch>, UIEvent?, UITouch.Phase) -> Void)?
    let releaseToken: Int

    func makeUIView(context: Context) -> IOSKeymapMultiTouchUIView {
        let v = IOSKeymapMultiTouchUIView()
        updateUIView(v, context: context)
        return v
    }

    func updateUIView(_ uiView: IOSKeymapMultiTouchUIView, context: Context) {
        let profileChanged = uiView.profile.id != profile.id
            || uiView.profile.widgets != profile.widgets
            || uiView.profile.camera3D != profile.camera3D
            || uiView.isLandscapeLayout != isLandscapeLayout
        let releaseTriggered = uiView.lastReleaseToken != releaseToken
        if profileChanged || releaseTriggered || (viewOnly && !uiView.viewOnly) || (keysHidden && !uiView.keysHidden) {
            uiView.releaseAllInputs()
        }
        uiView.lastReleaseToken = releaseToken
        uiView.profile = profile
        uiView.widgetScale = scale
        uiView.cameraSensitivity = cameraSensitivity
        uiView.viewOnly = viewOnly
        uiView.keysHidden = keysHidden
        uiView.isLandscapeLayout = isLandscapeLayout
        uiView.bridge = bridge
        uiView.store = store
        uiView.visual = visual
        uiView.onOpenKeyboard = onOpenKeyboard
        uiView.onMouseButton = onMouseButton
        uiView.onCameraTransform = onCameraTransform
        uiView.onCanvasTap = onCanvasTap
        uiView.onIndirectPointerTouch = onIndirectPointerTouch
    }
}

@MainActor
private final class IOSKeymapMultiTouchUIView: UIView {
    var profile: IOSKeymapProfile = IOSKeymapStore.fpsPreset()
    var widgetScale: Double = 1.0
    var cameraSensitivity: Double = 1.0
    var viewOnly: Bool = false
    var keysHidden: Bool = false
    var isLandscapeLayout: Bool = true
    weak var bridge: QlinkBridge?
    weak var store: RemoteSessionStore?
    weak var visual: IOSKeymapVisualState?
    var onOpenKeyboard: (() -> Void)?
    var onCanvasTap: ((Float, Float) -> Void)?
    var onIndirectPointerTouch: ((Set<UITouch>, UIEvent?, UITouch.Phase) -> Void)?
    var onMouseButton: ((UInt32, Bool) -> Void)?
    var onCameraTransform: ((CGPoint, CGFloat?) -> Void)?
    private var cameraViewport = false
    private var cameraSpan: CGFloat = 0
    private var cameraZooming = false
    var lastReleaseToken: Int = 0

    private enum TouchRole {
        case widget(IOSKeymapWidget, lastScrollY: CGFloat, joyVks: Set<UInt32>)
        case camera3D(startPt: CGPoint, lastPt: CGPoint, totalTravel: CGFloat, holdBtn: UInt32, accumX: Double, accumY: Double)
        case forwardedPointer
    }

    private var activeTouches: [ObjectIdentifier: TouchRole] = [:]
    private var vkRefCount: [UInt32: Int] = [:]
    private var mouseRefCount: [UInt32: Int] = [:]
    private var toggledWidgets: [String: IOSKeymapWidget] = [:]

    override init(frame: CGRect) {
        super.init(frame: frame)
        isMultipleTouchEnabled = true
        isOpaque = false
        backgroundColor = .clear
    }
    required init?(coder: NSCoder) { fatalError() }

    override func willMove(toWindow newWindow: UIWindow?) {
        super.willMove(toWindow: newWindow)
        if newWindow == nil {
            releaseAllInputs()
        }
    }

    private func widgetCenter(_ w: IOSKeymapWidget) -> CGPoint {
        let p = w.posNorm(isLandscape: isLandscapeLayout)
        return CGPoint(x: p.x * bounds.width, y: p.y * bounds.height)
    }

    private func hitWidget(at pt: CGPoint) -> IOSKeymapWidget? {
        guard !keysHidden else { return nil }
        for w in profile.widgets.reversed() {
            let center = widgetCenter(w)
            let sz = w.sizePt * widgetScale
            if w.type == .scrollWheel {
                let halfW = max(20, sz * 0.28) + 10
                let halfH = max(56, sz * 0.72) + 10
                if abs(pt.x - center.x) <= halfW && abs(pt.y - center.y) <= halfH {
                    return w
                }
            } else if w.type == .radialWheel {
                // Collapsed compact trigger button hit radius (expands on press-and-hold)
                let compactR = 26 * min(1.25, max(0.85, widgetScale)) + 6
                if hypot(pt.x - center.x, pt.y - center.y) <= compactR {
                    return w
                }
            } else {
                let radius = sz * 0.5 + 8
                if hypot(pt.x - center.x, pt.y - center.y) <= radius {
                    return w
                }
            }
        }
        return nil
    }

    private func inCameraZone(_ pt: CGPoint) -> Bool {
        guard profile.camera3D.enabled && !viewOnly else { return false }
        if profile.camera3D.zone == .rightHalf {
            return pt.x >= bounds.width * 0.5
        }
        return true
    }

    private func isIndirectPointerEvent(_ event: UIEvent?) -> Bool {
        if let touches = event?.allTouches, !touches.isEmpty {
            return touches.allSatisfy { $0.type == .indirectPointer }
        }
        if #available(iOS 13.4, *), let t = event?.type, t == .hover || t == .scroll {
            return true
        }
        return false
    }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        guard bounds.contains(point) else { return false }
        // Never block hardware mouse hover or scroll-wheel/trackpad scroll events from reaching the video canvas.
        if #available(iOS 13.4, *), let t = event?.type, t == .hover || t == .scroll {
            return false
        }
        if hitWidget(at: point) != nil {
            return true
        }
        // Pass indirect trackpad/mouse events straight through to the canvas (keep finger touches
        // routed to camera3D even when a Bluetooth mouse is paired/idle).
        if isIndirectPointerEvent(event) {
            return false
        }
        if inCameraZone(point) {
            return true
        }
        return false
    }

    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        guard !isHidden, isUserInteractionEnabled, alpha > 0.01 else { return nil }
        return self.point(inside: point, with: event) ? self : nil
    }

    private func pressVk(_ vk: UInt32) {
        let next = (vkRefCount[vk] ?? 0) + 1
        vkRefCount[vk] = next
        if next == 1 {
            bridge?.sendKey(vk: vk, pressed: true)
        }
    }

    private func releaseVk(_ vk: UInt32) {
        guard let cur = vkRefCount[vk], cur > 0 else { return }
        let next = cur - 1
        if next == 0 {
            vkRefCount.removeValue(forKey: vk)
            bridge?.sendKey(vk: vk, pressed: false)
        } else {
            vkRefCount[vk] = next
        }
    }

    private func tapChord(_ keys: [UInt32]) {
        for key in keys { pressVk(key) }
        for key in keys.reversed() { releaseVk(key) }
    }

    private func pressMouse(_ btn: UInt32) {
        let next = (mouseRefCount[btn] ?? 0) + 1
        mouseRefCount[btn] = next
        if next == 1 {
            onMouseButton?(btn, true)
        }
    }

    private func releaseMouse(_ btn: UInt32) {
        guard let cur = mouseRefCount[btn], cur > 0 else { return }
        let next = cur - 1
        if next == 0 {
            mouseRefCount.removeValue(forKey: btn)
            onMouseButton?(btn, false)
        } else {
            mouseRefCount[btn] = next
        }
    }

    func releaseAllInputs() {
        cameraViewport = false
        cameraSpan = 0
        activeTouches.removeAll()
        toggledWidgets.removeAll()
        for (vk, count) in vkRefCount where count > 0 {
            bridge?.sendKey(vk: vk, pressed: false)
        }
        vkRefCount.removeAll()
        for (btn, count) in mouseRefCount where count > 0 {
            onMouseButton?(btn, false)
        }
        mouseRefCount.removeAll()
        visual?.pressedIds.removeAll()
        visual?.toggledIds.removeAll()
        visual?.joystickVectors.removeAll()
        visual?.joystickSprinting.removeAll()
        visual?.radialHighlights.removeAll()
        visual?.scrollThumbOffsets.removeAll()
    }

    private func radialSectorIndex(for w: IOSKeymapWidget, touchPt: CGPoint) -> Int {
        let count = w.sectors.count
        guard count > 0 else { return -1 }
        let center = widgetCenter(w)
        let sz = w.sizePt * widgetScale
        let dx = touchPt.x - center.x
        let dy = touchPt.y - center.y
        if hypot(dx, dy) < sz * 0.16 { return -1 }
        var deg = atan2(dy, dx) * 180 / .pi + 90
        if deg < 0 { deg += 360 }
        return min(count - 1, max(0, Int(deg / (360.0 / Double(count)))))
    }

    private func computeJoystick(for w: IOSKeymapWidget, touchPt: CGPoint) -> (vec: CGPoint, vks: Set<UInt32>, sprinting: Bool) {
        let center = widgetCenter(w)
        let maxR = max(20, w.sizePt * widgetScale * 0.42)
        let dx = touchPt.x - center.x
        let dy = touchPt.y - center.y
        let dist = hypot(dx, dy)
        let clampedR = min(dist, maxR)
        let nx = dist > 0.001 ? (dx / dist) * (clampedR / maxR) : 0
        let ny = dist > 0.001 ? (dy / dist) * (clampedR / maxR) : 0
        let normMag = clampedR / maxR

        var desired = Set<UInt32>()
        var sprinting = false
        if normMag >= 0.22 {
            // Map 8-way directions cleanly to WASD (or custom 4-key order [up, left, down, right])
            let upVk = w.vks.count >= 4 ? w.vks[0] : 0x57
            let leftVk = w.vks.count >= 4 ? w.vks[1] : 0x41
            let downVk = w.vks.count >= 4 ? w.vks[2] : 0x53
            let rightVk = w.vks.count >= 4 ? w.vks[3] : 0x44
            if ny < -0.32 { desired.insert(upVk) }
            if ny > 0.32 { desired.insert(downVk) }
            if nx < -0.32 { desired.insert(leftVk) }
            if nx > 0.32 { desired.insert(rightVk) }
            if w.sprintOnEdge && normMag >= 0.88 && desired.contains(upVk) {
                desired.insert(0x10) // Shift sprint
                sprinting = true
            }
        }
        return (CGPoint(x: nx, y: ny), desired, sprinting)
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        for t in touches {
            let pt = t.location(in: self)
            let tid = ObjectIdentifier(t)
            if let w = hitWidget(at: pt) {
                if w.type == .keyboardTrigger {
                    store?.triggerHapticClick()
                    visual?.pressedIds.insert(w.id)
                    activeTouches[tid] = .widget(w, lastScrollY: pt.y, joyVks: [])
                    continue
                }
                guard !viewOnly else { continue }
                store?.triggerHapticClick()
                visual?.pressedIds.insert(w.id)

                switch w.type {
                case .joystick:
                    let res = computeJoystick(for: w, touchPt: pt)
                    for vk in res.vks { pressVk(vk) }
                    visual?.joystickVectors[w.id] = res.vec
                    if res.sprinting { visual?.joystickSprinting.insert(w.id) }
                    activeTouches[tid] = .widget(w, lastScrollY: pt.y, joyVks: res.vks)

                case .radialWheel:
                    visual?.radialHighlights[w.id] = radialSectorIndex(for: w, touchPt: pt)
                    activeTouches[tid] = .widget(w, lastScrollY: pt.y, joyVks: [])

                case .scrollWheel:
                    activeTouches[tid] = .widget(w, lastScrollY: pt.y, joyVks: [])

                case .mouseButton:
                    if w.triggerMode == .toggle {
                        if toggledWidgets[w.id] != nil {
                            toggledWidgets.removeValue(forKey: w.id)
                            visual?.toggledIds.remove(w.id)
                            releaseMouse(w.mouseButton)
                        } else {
                            toggledWidgets[w.id] = w
                            visual?.toggledIds.insert(w.id)
                            pressMouse(w.mouseButton)
                        }
                    } else if w.triggerMode == .tap {
                        pressMouse(w.mouseButton)
                        releaseMouse(w.mouseButton)
                    } else {
                        pressMouse(w.mouseButton)
                    }
                    activeTouches[tid] = .widget(w, lastScrollY: pt.y, joyVks: [])

                case .singleKey, .comboKey:
                    if w.triggerMode == .toggle {
                        if toggledWidgets[w.id] != nil {
                            toggledWidgets.removeValue(forKey: w.id)
                            visual?.toggledIds.remove(w.id)
                            for vk in w.vks.reversed() { releaseVk(vk) }
                        } else {
                            toggledWidgets[w.id] = w
                            visual?.toggledIds.insert(w.id)
                            for vk in w.vks { pressVk(vk) }
                        }
                    } else if w.triggerMode == .tap {
                        tapChord(w.vks)
                    } else {
                        for vk in w.vks { pressVk(vk) }
                    }
                    activeTouches[tid] = .widget(w, lastScrollY: pt.y, joyVks: [])

                case .keyboardTrigger:
                    break
                }
            } else if t.type == .indirectPointer {
                // UIKit's `event?.allTouches` can be empty during `point(inside:)`, causing
                // `inCameraZone` to claim an indirect mouse/trackpad click. NEVER drop it:
                // forward directly to the underlying video canvas!
                activeTouches[tid] = .forwardedPointer
                onIndirectPointerTouch?([t], event, .began)
            } else if inCameraZone(pt) {
                let holdBtn: UInt32
                switch profile.camera3D.triggerMode {
                case .holdLeft: holdBtn = 1
                case .holdRight: holdBtn = 2
                case .holdMiddle: holdBtn = 3
                case .followMouse: holdBtn = 0
                }
                activeTouches[tid] = .camera3D(
                    startPt: pt,
                    lastPt: pt,
                    totalTravel: 0,
                    holdBtn: holdBtn,
                    accumX: 0,
                    accumY: 0
                )
            }
        }
        updateCameraViewport(event)
    }

    // Only free camera contacts count. Holding a joystick or key while looking
    // around must never be interpreted as a pinch.
    private func updateCameraViewport(_ event: UIEvent?) {
        let contacts = (event?.touches(for: self) ?? []).filter { touch in
            guard let role = activeTouches[ObjectIdentifier(touch)], case .camera3D = role else { return false }
            return touch.phase != .ended && touch.phase != .cancelled
        }
        guard contacts.count == 2 else { cameraSpan = 0; return }
        if !cameraViewport {
            cameraViewport = true
            for role in activeTouches.values {
                if case .camera3D(_, _, let travel, let button, _, _) = role, travel >= 4, button > 0 {
                    releaseMouse(button)
                }
            }
        }
        let points = contacts.map { $0.location(in: nil) }
        let center = CGPoint(x: (points[0].x + points[1].x) / 2, y: (points[0].y + points[1].y) / 2)
        let span = max(1, hypot(points[0].x - points[1].x, points[0].y - points[1].y))
        if cameraSpan == 0 {
            cameraSpan = span
            cameraZooming = false
            onCameraTransform?(center, nil)
        } else {
            let ratio = span / cameraSpan
            if abs(ratio - 1) >= 0.05 { cameraZooming = true }
            onCameraTransform?(center, cameraZooming ? ratio : 1)
            if cameraZooming { cameraSpan = span }
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        updateCameraViewport(event)
        for t in touches {
            let tid = ObjectIdentifier(t)
            guard let role = activeTouches[tid] else { continue }
            let pt = t.location(in: self)

            switch role {
            case .widget(let w, let lastScrollY, let prevJoyVks):
                guard !viewOnly else { continue }
                switch w.type {
                case .joystick:
                    let res = computeJoystick(for: w, touchPt: pt)
                    for vk in prevJoyVks.subtracting(res.vks) { releaseVk(vk) }
                    for vk in res.vks.subtracting(prevJoyVks) { pressVk(vk) }
                    visual?.joystickVectors[w.id] = res.vec
                    if res.sprinting { visual?.joystickSprinting.insert(w.id) }
                    else { visual?.joystickSprinting.remove(w.id) }
                    activeTouches[tid] = .widget(w, lastScrollY: lastScrollY, joyVks: res.vks)

                case .radialWheel:
                    visual?.radialHighlights[w.id] = radialSectorIndex(for: w, touchPt: pt)

                case .scrollWheel:
                    let center = widgetCenter(w)
                    let maxTravel = max(28, (max(108, w.sizePt * widgetScale * 1.45) - 36) * 0.5 - 4)
                    visual?.scrollThumbOffsets[w.id] = min(maxTravel, max(-maxTravel, pt.y - center.y))
                    let dy = pt.y - lastScrollY
                    if abs(dy) >= 10 {
                        bridge?.sendMouseWheel(dx: 0, dy: dy > 0 ? -120 : 120)
                        activeTouches[tid] = .widget(w, lastScrollY: pt.y, joyVks: prevJoyVks)
                    }

                default:
                    break
                }

            case .camera3D(let startPt, let lastPt, var travel, let holdBtn, var accumX, var accumY):
                if cameraViewport { continue }
                let stepDx = pt.x - lastPt.x
                let stepDy = pt.y - lastPt.y
                let stepMag = hypot(stepDx, stepDy)
                let wasDragging = travel >= 4.0
                travel += stepMag
                if !wasDragging && travel >= 4.0 && holdBtn > 0 {
                    pressMouse(holdBtn)
                }
                if travel >= 4.0 {
                    accumX += Double(stepDx) * profile.camera3D.sensitivityX * cameraSensitivity * 1.45
                    accumY += Double(stepDy) * profile.camera3D.sensitivityY * cameraSensitivity * 1.45
                    let intX = Int32(accumX.rounded(.towardZero))
                    let intY = Int32(accumY.rounded(.towardZero))
                    if intX != 0 || intY != 0 {
                        accumX -= Double(intX)
                        accumY -= Double(intY)
                        bridge?.sendMouseRel(dx: intX, dy: intY)
                    }
                }
                activeTouches[tid] = .camera3D(
                    startPt: startPt,
                    lastPt: pt,
                    totalTravel: travel,
                    holdBtn: holdBtn,
                    accumX: accumX,
                    accumY: accumY
                )

            case .forwardedPointer:
                onIndirectPointerTouch?([t], event, .moved)
            }
        }
    }

    private func finishTouches(_ touches: Set<UITouch>, event: UIEvent?, cancelled: Bool) {
        for t in touches {
            let tid = ObjectIdentifier(t)
            guard let role = activeTouches.removeValue(forKey: tid) else { continue }
            let pt = t.location(in: self)

            switch role {
            case .widget(let w, _, let joyVks):
                visual?.pressedIds.remove(w.id)
                switch w.type {
                case .joystick:
                    for vk in joyVks { releaseVk(vk) }
                    visual?.joystickVectors.removeValue(forKey: w.id)
                    visual?.joystickSprinting.remove(w.id)

                case .radialWheel:
                    let idx = visual?.radialHighlights.removeValue(forKey: w.id) ?? -1
                    if !cancelled && !viewOnly && idx >= 0 && idx < w.sectors.count {
                        store?.triggerHapticClick()
                        tapChord(w.sectors[idx].vks)
                    }

                case .mouseButton:
                    if w.triggerMode == .hold {
                        releaseMouse(w.mouseButton)
                    }

                case .singleKey, .comboKey:
                    if w.triggerMode == .hold {
                        for vk in w.vks.reversed() { releaseVk(vk) }
                    }

                case .keyboardTrigger:
                    if !cancelled {
                        onOpenKeyboard?()
                    }

                case .scrollWheel:
                    visual?.scrollThumbOffsets.removeValue(forKey: w.id)
                }

            case .camera3D(let startPt, _, let travel, let holdBtn, _, _):
                if cameraViewport { continue }
                if travel >= 4.0 && holdBtn > 0 {
                    releaseMouse(holdBtn)
                } else if !cancelled && travel < 4.0 && !profile.camera3D.disableGameCanvasClick {
                    let nx = Float(max(0, min(1, startPt.x / max(1, bounds.width))))
                    let ny = Float(max(0, min(1, startPt.y / max(1, bounds.height))))
                    onCanvasTap?(nx, ny)
                }

            case .forwardedPointer:
                onIndirectPointerTouch?([t], event, cancelled ? .cancelled : .ended)
            }
        }
        if cameraViewport {
            cameraSpan = 0
            cameraViewport = activeTouches.values.contains { role in
                if case .camera3D = role { return true }
                return false
            }
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        finishTouches(touches, event: event, cancelled: false)
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        finishTouches(touches, event: event, cancelled: true)
    }
}

// MARK: - UU远程-Style Immersive Visual Keymap Editor

struct IOSKeymapEditorView: View {
    @ObservedObject var keymapStore: IOSKeymapStore
    let onDismiss: () -> Void

    @State private var editingProfileId: String = ""
    @State private var nameDraft: String = ""
    @State private var widgets: [IOSKeymapWidget] = []
    @State private var camera3D: IOSCamera3DConfig = IOSCamera3DConfig()
    @State private var selectedWidgetId: String? = nil
    @State private var dragStartNorms: [String: CGPoint] = [:]
    @State private var draggingWidgetId: String? = nil
    @State private var collapsedTopBar = false
    @State private var activeModal: EditorModal = .none
    @State private var showRename = false
    @State private var showWidgetRename = false
    @State private var widgetLabelDraft = ""
    @State private var showTemplates = false
    @State private var showClearConfirm = false

    enum EditorModal: Equatable {
        case none
        case single(rebindId: String?)
        case combo
        case camera3D
        case radialEdit(widgetId: String)
    }

    private var selectedIndex: Int? {
        guard let id = selectedWidgetId else { return nil }
        return widgets.firstIndex(where: { $0.id == id })
    }

    private func nextSpawnPoint() -> (CGFloat, CGFloat) {
        let count = widgets.count
        let col = count % 4
        let row = (count / 4) % 3
        let x = min(0.84, max(0.16, 0.32 + CGFloat(col) * 0.12))
        let y = min(0.76, max(0.26, 0.36 + CGFloat(row) * 0.14))
        return (x, y)
    }

    private func snap(_ v: CGFloat, step: CGFloat = 0.02) -> CGFloat {
        (v / step).rounded() * step
    }

    var body: some View {
        GeometryReader { geo in
            ZStack {
                // Darkened overlay over live remote screen + subtle alignment grid
                Color.black.opacity(0.62)
                    .ignoresSafeArea()
                    .onTapGesture {
                        withAnimation(.easeOut(duration: 0.14)) {
                            selectedWidgetId = nil
                        }
                    }

                // Subtle snap grid + center crosshair while dragging
                Canvas { ctx, sz in
                    let cols = 12
                    let rows = 8
                    let gridColor = Color.white.opacity(draggingWidgetId != nil ? 0.10 : 0.05)
                    for i in 1..<cols {
                        let x = sz.width * CGFloat(i) / CGFloat(cols)
                        var p = Path()
                        p.move(to: CGPoint(x: x, y: 0))
                        p.addLine(to: CGPoint(x: x, y: sz.height))
                        ctx.stroke(p, with: .color(gridColor), lineWidth: 0.5)
                    }
                    for j in 1..<rows {
                        let y = sz.height * CGFloat(j) / CGFloat(rows)
                        var p = Path()
                        p.move(to: CGPoint(x: 0, y: y))
                        p.addLine(to: CGPoint(x: sz.width, y: y))
                        ctx.stroke(p, with: .color(gridColor), lineWidth: 0.5)
                    }
                    if let did = draggingWidgetId, let w = widgets.first(where: { $0.id == did }) {
                        let p = w.posNorm(isLandscape: sz.width > sz.height)
                        let cx = p.x * sz.width
                        let cy = p.y * sz.height
                        var hLine = Path()
                        hLine.move(to: CGPoint(x: 0, y: cy))
                        hLine.addLine(to: CGPoint(x: sz.width, y: cy))
                        var vLine = Path()
                        vLine.move(to: CGPoint(x: cx, y: 0))
                        vLine.addLine(to: CGPoint(x: cx, y: sz.height))
                        ctx.stroke(hLine, with: .color(RemotePalette.primaryBlue.opacity(0.55)), style: StrokeStyle(lineWidth: 0.8, dash: [4, 4]))
                        ctx.stroke(vLine, with: .color(RemotePalette.primaryBlue.opacity(0.55)), style: StrokeStyle(lineWidth: 0.8, dash: [4, 4]))
                    }
                }
                .allowsHitTesting(false)

                // Visual indicator for 3D Camera control zone
                if camera3D.enabled {
                    let isRight = camera3D.zone == .rightHalf
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(RemotePalette.primaryBlue.opacity(0.08))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .strokeBorder(RemotePalette.primaryBlue.opacity(0.38), style: StrokeStyle(lineWidth: 1, dash: [6, 5]))
                        )
                        .overlay(alignment: .bottomTrailing) {
                            Text("3D视角区 · \(camera3D.zone.label)")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(RemotePalette.primaryBlue)
                                .padding(.horizontal, 8)
                                .padding(.vertical, 4)
                                .background(Color.black.opacity(0.55), in: Capsule())
                                .padding(10)
                        }
                        .frame(
                            width: isRight ? geo.size.width * 0.48 : geo.size.width - 16,
                            height: geo.size.height - 16
                        )
                        .position(
                            x: isRight ? geo.size.width * 0.75 : geo.size.width * 0.5,
                            y: geo.size.height * 0.5
                        )
                        .allowsHitTesting(false)
                }

                // Empty canvas hint
                if widgets.isEmpty {
                    VStack(spacing: 8) {
                        Image(systemName: "hand.point.up.left.fill")
                            .font(.system(size: 28))
                            .foregroundStyle(RemotePalette.primaryBlue)
                        Text("点击顶部「+ 摇杆 / + 按键 / 模板」添加虚拟控件")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(.white)
                        Text("拖动控件自由摆放 · 点选控件可调节大小、触发方式或重绑按键")
                            .font(.system(size: 11))
                            .foregroundStyle(RemotePalette.textSecondary)
                    }
                    .padding(18)
                    .background(RemotePalette.drawerBg.opacity(0.86), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .allowsHitTesting(false)
                }

                // Draggable Editable Widgets — Independent Portrait & Landscape layout coordinates (Req 7)
                let editorIsLandscape = geo.size.width > geo.size.height
                ForEach($widgets) { $w in
                    let isSelected = selectedWidgetId == w.id
                    let curPos = w.posNorm(isLandscape: editorIsLandscape)
                    editableWidgetTile(w: w, isSelected: isSelected)
                        .contentShape(Rectangle())
                        .onTapGesture {
                            withAnimation(.easeOut(duration: 0.14)) {
                                selectedWidgetId = w.id
                            }
                        }
                        .highPriorityGesture(
                            DragGesture(minimumDistance: 4, coordinateSpace: .named("keymapEditorCanvas"))
                                .onChanged { val in
                                    if dragStartNorms[w.id] == nil {
                                        dragStartNorms[w.id] = w.posNorm(isLandscape: editorIsLandscape)
                                        selectedWidgetId = w.id
                                        draggingWidgetId = w.id
                                    }
                                    if let origin = dragStartNorms[w.id] {
                                        let rawX = origin.x + val.translation.width / max(1, geo.size.width)
                                        let rawY = origin.y + val.translation.height / max(1, geo.size.height)
                                        w.setPosNorm(CGPoint(x: rawX, y: rawY), isLandscape: editorIsLandscape)
                                    }
                                }
                                .onEnded { _ in
                                    let p = w.posNorm(isLandscape: editorIsLandscape)
                                    w.setPosNorm(
                                        CGPoint(x: snap(p.x, step: 0.01), y: snap(p.y, step: 0.01)),
                                        isLandscape: editorIsLandscape
                                    )
                                    dragStartNorms.removeValue(forKey: w.id)
                                    draggingWidgetId = nil
                                }
                        )
                        .position(x: curPos.x * geo.size.width, y: curPos.y * geo.size.height)
                }

                // Top Safe-Area Collapsible UU远程 Editor Bar
                VStack(spacing: 0) {
                    if !collapsedTopBar {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 6) {
                                Button { showRename = true } label: {
                                    HStack(spacing: 4) {
                                        Text(nameDraft.isEmpty ? "自定义" : nameDraft)
                                            .font(.system(size: 12, weight: .semibold))
                                            .foregroundStyle(.white)
                                            .lineLimit(1)
                                        Image(systemName: "pencil")
                                            .font(.system(size: 10))
                                            .foregroundStyle(RemotePalette.textSecondary)
                                    }
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 6)
                                    .background(RemotePalette.cardSurfaceAlt, in: Capsule())
                                }
                                .buttonStyle(.plain)

                                editorChip("+ 摇杆", icon: "circle.circle") {
                                    let p = nextSpawnPoint()
                                    let joy = IOSKeymapWidget(
                                        id: "joy_\(UUID().uuidString.prefix(6))",
                                        type: .joystick,
                                        label: "WASD",
                                        xNorm: min(0.24, p.0),
                                        yNorm: max(0.60, p.1),
                                        sizePt: 130,
                                        vks: [0x57, 0x41, 0x53, 0x44],
                                        mouseButton: 1,
                                        sectors: [],
                                        triggerMode: .hold,
                                        sprintOnEdge: true
                                    )
                                    widgets.append(joy)
                                    selectedWidgetId = joy.id
                                }

                                editorChip("+ 按键", icon: "plus") { activeModal = .single(rebindId: nil) }
                                editorChip("+ 组合键", icon: "command") { activeModal = .combo }
                                editorChip("3D视角", icon: "scope", highlighted: camera3D.enabled) { activeModal = .camera3D }
                                editorChip("模板", icon: "square.grid.2x2") { showTemplates = true }
                                editorChip("清空", icon: "trash") { showClearConfirm = true }
                                editorChip("取消") { onDismiss() }

                                Button {
                                    keymapStore.saveProfile(
                                        IOSKeymapProfile(
                                            id: editingProfileId.isEmpty ? keymapStore.activeProfile.id : editingProfileId,
                                            name: nameDraft.isEmpty ? "自定义" : nameDraft,
                                            widgets: widgets,
                                            camera3D: camera3D
                                        )
                                    )
                                    onDismiss()
                                } label: {
                                    Text("保存")
                                        .font(.system(size: 11.5, weight: .bold))
                                        .foregroundStyle(.white)
                                        .padding(.horizontal, 14)
                                        .padding(.vertical, 6)
                                        .background(RemotePalette.primaryBlue, in: Capsule())
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 7)
                        }
                        .background(RemotePalette.drawerBg.opacity(0.96))
                        .overlay(alignment: .bottom) {
                            Rectangle().fill(RemotePalette.border).frame(height: 0.6)
                        }
                    }

                    Button {
                        withAnimation(.easeOut(duration: 0.16)) {
                            collapsedTopBar.toggle()
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: collapsedTopBar ? "chevron.down" : "chevron.up")
                                .font(.system(size: 10.5, weight: .bold))
                            if collapsedTopBar {
                                Text("展开编辑栏").font(.system(size: 10, weight: .medium))
                            }
                        }
                        .foregroundStyle(.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 4)
                        .background(RemotePalette.drawerBg.opacity(0.92), in: Capsule())
                        .padding(.top, 3)
                    }
                    .buttonStyle(.plain)

                    // Smart Auto-Dodge Selected Widget Property Inspector:
                    // Automatically hides while dragging and docks opposite the selected widget (top if widget is near bottom) so it NEVER blocks editing!
                    if let idx = selectedIndex, draggingWidgetId == nil {
                        let wPos = widgets[idx].posNorm(isLandscape: editorIsLandscape)
                        let dockAtTop = wPos.y > 0.52

                        if dockAtTop {
                            selectedInspectorBar(index: idx)
                                .frame(maxWidth: 460)
                                .padding(.horizontal, 12)
                                .padding(.top, 6)
                                .transition(.move(edge: .top).combined(with: .opacity))
                            Spacer()
                        } else {
                            Spacer()
                            selectedInspectorBar(index: idx)
                                .frame(maxWidth: 460)
                                .padding(.horizontal, 12)
                                .padding(.bottom, max(8, geo.safeAreaInsets.bottom > 0 ? 4 : 8))
                                .transition(.move(edge: .bottom).combined(with: .opacity))
                        }
                    } else {
                        Spacer()
                    }
                }

                // Sub-modals
                switch activeModal {
                case .none:
                    EmptyView()
                case .camera3D:
                    IOSCamera3DSettingsView(config: $camera3D) { activeModal = .none }
                case .single(let rebindId):
                    IOSKeyPickerView(
                        isCombo: false,
                        rebindOnlyKey: rebindId != nil,
                        onAdd: { picked in
                            if let rid = rebindId, let idx = widgets.firstIndex(where: { $0.id == rid }) {
                                widgets[idx].label = picked.label
                                widgets[idx].vks = picked.vks
                                widgets[idx].mouseButton = picked.mouseButton
                            } else {
                                var placed = picked
                                let pt = nextSpawnPoint()
                                placed.xNorm = pt.0
                                placed.yNorm = pt.1
                                widgets.append(placed)
                                selectedWidgetId = placed.id
                            }
                            activeModal = .none
                        },
                        onBack: { activeModal = .none }
                    )
                case .combo:
                    IOSKeyPickerView(
                        isCombo: true,
                        rebindOnlyKey: false,
                        onAdd: { picked in
                            var placed = picked
                            let pt = nextSpawnPoint()
                            placed.xNorm = pt.0
                            placed.yNorm = pt.1
                            widgets.append(placed)
                            selectedWidgetId = placed.id
                            activeModal = .none
                        },
                        onBack: { activeModal = .none }
                    )
                case .radialEdit(let wid):
                    if let idx = widgets.firstIndex(where: { $0.id == wid }) {
                        IOSRadialSectorEditorView(sectors: $widgets[idx].sectors) {
                            activeModal = .none
                        }
                    }
                }
            }
            .coordinateSpace(name: "keymapEditorCanvas")
        }
        .onAppear {
            let cur = keymapStore.activeProfile
            editingProfileId = cur.id
            nameDraft = cur.name
            widgets = cur.widgets
            camera3D = cur.camera3D
        }
        .alert("重命名按键方案", isPresented: $showRename) {
            TextField("方案名称", text: $nameDraft)
            Button("确定", role: .none) {}
            Button("取消", role: .cancel) {}
        }
        .alert("修改控件名称", isPresented: $showWidgetRename) {
            TextField("按钮文字", text: $widgetLabelDraft)
            Button("确定") {
                if let idx = selectedIndex {
                    let clean = widgetLabelDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !clean.isEmpty { widgets[idx].label = clean }
                }
            }
            Button("取消", role: .cancel) {}
        }
        .confirmationDialog("应用内置操控模板", isPresented: $showTemplates, titleVisibility: .visible) {
            Button("FPS / 3D 射击 (摇杆 + 右半屏视角)") {
                let p = IOSKeymapStore.fpsPreset()
                widgets = p.widgets
                camera3D = p.camera3D
                selectedWidgetId = nil
            }
            Button("MMO / ARPG 动作 (摇杆 + 技能弧形)") {
                let p = IOSKeymapStore.mmoPreset()
                widgets = p.widgets
                camera3D = p.camera3D
                selectedWidgetId = nil
            }
            Button("办公效率 (效率轮盘 + 鼠标 + 滚轮)") {
                let p = IOSKeymapStore.officePreset()
                widgets = p.widgets
                camera3D = p.camera3D
                selectedWidgetId = nil
            }
            Button("取消", role: .cancel) {}
        } message: {
            Text("将替换当前画布中的虚拟控件，点击右上角「保存」后生效。")
        }
        .alert("清空当前全部虚拟按键？", isPresented: $showClearConfirm) {
            Button("取消", role: .cancel) {}
            Button("清空", role: .destructive) {
                widgets.removeAll()
                selectedWidgetId = nil
            }
        }
    }

    @ViewBuilder
    private func editableWidgetTile(w: IOSKeymapWidget, isSelected: Bool) -> some View {
        ZStack(alignment: .topTrailing) {
            Group {
                switch w.type {
                case .joystick:
                    IOSVirtualJoystickGraphic(
                        sizePt: w.sizePt,
                        vector: .zero,
                        active: isSelected,
                        sprinting: false,
                        sprintEnabled: w.sprintOnEdge
                    )
                case .radialWheel:
                    IOSRadialWheelGraphic(sectors: w.sectors, highlighted: -1, sizePt: w.sizePt)
                        .overlay(
                            Circle().strokeBorder(
                                isSelected ? Color.white : RemotePalette.primaryBlue.opacity(0.7),
                                lineWidth: isSelected ? 2.2 : 1.0
                            )
                        )
                case .scrollWheel:
                    ZStack {
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .fill(RemotePalette.cardSurface.opacity(0.92))
                            .overlay(
                                RoundedRectangle(cornerRadius: 10, style: .continuous)
                                    .strokeBorder(isSelected ? Color.white : RemotePalette.primaryBlue, lineWidth: isSelected ? 2.2 : 1.3)
                            )
                            .frame(width: max(30, w.sizePt * 0.50), height: max(108, w.sizePt * 1.45))
                        VStack(spacing: 4) {
                            Image(systemName: "arrowtriangle.up.fill").font(.system(size: 6.5)).foregroundStyle(RemotePalette.primaryBlue)
                            Circle().fill(RemotePalette.primaryBlue).frame(width: 4.5, height: 4.5)
                            Image(systemName: "arrowtriangle.down.fill").font(.system(size: 6.5)).foregroundStyle(RemotePalette.primaryBlue)
                        }
                        .frame(width: max(24, w.sizePt * 0.40), height: 38)
                        .background(Color(white: 0.86), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                case .mouseButton:
                    let zone: UuMouseButtonIcon.Zone = w.mouseButton == 2 ? .right : (w.mouseButton == 3 ? .middle : .left)
                    VStack(spacing: 1) {
                        UuMouseButtonIcon(zone: zone, size: w.sizePt * 0.42)
                        Text(w.label).font(.system(size: 9.5, weight: .semibold)).foregroundStyle(.white).lineLimit(1)
                    }
                    .frame(width: w.sizePt, height: w.sizePt)
                    .background(RemotePalette.cardSurface.opacity(0.92), in: Circle())
                    .overlay(Circle().strokeBorder(isSelected ? Color.white : RemotePalette.primaryBlue, lineWidth: isSelected ? 2.2 : 1.3))
                default:
                    VStack(spacing: 1) {
                        Text(w.label)
                            .font(.system(size: w.label.count > 4 ? 9.5 : 11.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .multilineTextAlignment(.center)
                            .lineLimit(2)
                            .minimumScaleFactor(0.7)
                            .padding(.horizontal, 4)
                        if w.triggerMode != .hold {
                            Text(w.triggerMode.label)
                                .font(.system(size: 8, weight: .bold))
                                .foregroundStyle(RemotePalette.warningOrange)
                        }
                    }
                    .frame(width: w.sizePt, height: w.sizePt)
                    .background(RemotePalette.cardSurface.opacity(0.92), in: Circle())
                    .overlay(Circle().strokeBorder(isSelected ? Color.white : RemotePalette.primaryBlue, lineWidth: isSelected ? 2.2 : 1.3))
                }
            }
            .shadow(color: isSelected ? RemotePalette.primaryBlue.opacity(0.6) : .clear, radius: 6)

            if isSelected {
                Button {
                    widgets.removeAll { $0.id == w.id }
                    if selectedWidgetId == w.id { selectedWidgetId = nil }
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 9.5, weight: .bold))
                        .foregroundStyle(.white)
                        .frame(width: 20, height: 20)
                        .background(RemotePalette.dangerRed, in: Circle())
                }
                .buttonStyle(.plain)
                .offset(x: 4, y: -4)
            }
        }
    }

    private func selectedInspectorBar(index: Int) -> some View {
        let w = widgets[index]
        let widgetId = w.id
        let minSize: CGFloat = (w.type == .joystick || w.type == .radialWheel) ? 92 : 36
        let maxSize: CGFloat = (w.type == .joystick || w.type == .radialWheel) ? 190 : 96

        return VStack(spacing: 7) {
            HStack(spacing: 8) {
                Text("已选中：\(w.label)")
                    .font(.system(size: 12, weight: .bold))
                    .foregroundStyle(.white)
                    .lineLimit(1)

                Spacer()

                if w.type == .singleKey {
                    inspectorMiniBtn("重绑按键") { activeModal = .single(rebindId: widgetId) }
                } else if w.type == .radialWheel {
                    inspectorMiniBtn("编辑扇区") { activeModal = .radialEdit(widgetId: widgetId) }
                }

                inspectorMiniBtn("改名") {
                    widgetLabelDraft = w.label
                    showWidgetRename = true
                }

                inspectorMiniBtn("复制") {
                    guard let cur = widgets.first(where: { $0.id == widgetId }) else { return }
                    let copy = IOSKeymapWidget(
                        id: "dup_\(UUID().uuidString.prefix(6))",
                        type: cur.type,
                        label: cur.label,
                        xNorm: min(0.92, cur.xNorm + 0.07),
                        yNorm: min(0.86, cur.yNorm + 0.05),
                        sizePt: cur.sizePt,
                        vks: cur.vks,
                        mouseButton: cur.mouseButton,
                        sectors: cur.sectors,
                        triggerMode: cur.triggerMode,
                        sprintOnEdge: cur.sprintOnEdge
                    )
                    widgets.append(copy)
                    selectedWidgetId = copy.id
                }

                Button {
                    widgets.removeAll { $0.id == widgetId }
                    selectedWidgetId = nil
                } label: {
                    Text("删除")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(RemotePalette.dangerRed, in: Capsule())
                }
                .buttonStyle(.plain)

                Button {
                    withAnimation(.easeOut(duration: 0.14)) {
                        selectedWidgetId = nil
                    }
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 10.5, weight: .bold))
                        .foregroundStyle(RemotePalette.textSecondary)
                        .frame(width: 24, height: 24)
                        .background(RemotePalette.cardSurfaceAlt, in: Circle())
                }
                .buttonStyle(.plain)
            }

            HStack(spacing: 12) {
                // Size slider (ID-safe binding so delete animations can never index out of bounds)
                HStack(spacing: 6) {
                    Text("大小 \(Int(w.sizePt))")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(RemotePalette.textSecondary)
                        .frame(width: 54, alignment: .leading)
                    Slider(
                        value: Binding(
                            get: {
                                Double(widgets.first(where: { $0.id == widgetId })?.sizePt ?? w.sizePt)
                            },
                            set: { newVal in
                                if let i = widgets.firstIndex(where: { $0.id == widgetId }) {
                                    widgets[i].sizePt = CGFloat(newVal)
                                }
                            }
                        ),
                        in: Double(minSize)...Double(maxSize)
                    )
                    .tint(RemotePalette.primaryBlue)
                }

                // Trigger mode or Sprint toggle
                if w.type == .joystick {
                    Toggle("外圈冲刺", isOn: Binding(
                        get: { widgets.first(where: { $0.id == widgetId })?.sprintOnEdge ?? w.sprintOnEdge },
                        set: { newVal in
                            if let i = widgets.firstIndex(where: { $0.id == widgetId }) {
                                widgets[i].sprintOnEdge = newVal
                            }
                        }
                    ))
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(.white)
                    .tint(RemotePalette.primaryBlue)
                    .fixedSize()
                } else if w.type == .singleKey || w.type == .comboKey || w.type == .mouseButton {
                    HStack(spacing: 3) {
                        ForEach(IOSKeyTriggerMode.allCases) { m in
                            let currentMode = widgets.first(where: { $0.id == widgetId })?.triggerMode ?? w.triggerMode
                            let sel = currentMode == m
                            Button(m.label) {
                                if let i = widgets.firstIndex(where: { $0.id == widgetId }) {
                                    widgets[i].triggerMode = m
                                }
                            }
                            .font(.system(size: 10.5, weight: sel ? .bold : .medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 4)
                            .background(sel ? RemotePalette.primaryBlue : RemotePalette.cardSurfaceAlt, in: Capsule())
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .remoteFlatSurface(
            in: RoundedRectangle(cornerRadius: 12, style: .continuous),
            fill: RemotePalette.drawerBg.opacity(0.96)
        )
    }

    private func inspectorMiniBtn(_ title: String, action: @escaping () -> Void) -> some View {
        Button(title, action: action)
            .font(.system(size: 11, weight: .medium))
            .foregroundStyle(.white)
            .padding(.horizontal, 8.5)
            .padding(.vertical, 4)
            .background(RemotePalette.cardSurfaceAlt, in: Capsule())
            .buttonStyle(.plain)
    }

    private func editorChip(_ title: String, icon: String? = nil, highlighted: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 3.5) {
                if let icon {
                    Image(systemName: icon).font(.system(size: 10, weight: .semibold))
                }
                Text(title).font(.system(size: 11, weight: .medium))
            }
            .foregroundStyle(.white)
            .padding(.horizontal, 9)
            .padding(.vertical, 6)
            .background(highlighted ? RemotePalette.primaryBlue : RemotePalette.cardSurfaceAlt, in: Capsule())
        }
        .buttonStyle(.plain)
    }
}

// MARK: - 3D Camera Settings Modal

private struct IOSCamera3DSettingsView: View {
    @Binding var config: IOSCamera3DConfig
    let onBack: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "3D 视角控制", onBack: onBack)
            ScrollView {
                VStack(spacing: 10) {
                    VStack(spacing: 0) {
                        RemoteSwitchRowView(title: "开启 3D 视角控制", icon: "scope", isOn: $config.enabled)
                    }
                    .remoteCard()

                    RemoteSectionHeader(title: "触发方式与区域")
                    VStack(spacing: 0) {
                        RemoteSegmentedBarView(
                            options: IOSCamera3DTriggerMode.allCases.enumerated().map { .init($0.offset, $0.element.label) },
                            selectedIndex: IOSCamera3DTriggerMode.allCases.firstIndex(of: config.triggerMode) ?? 0,
                            height: 34
                        ) { idx in
                            config.triggerMode = IOSCamera3DTriggerMode.allCases[idx]
                        }
                        .padding(10)

                        RemoteRowDividerView()
                        HStack {
                            Text("控制区域").font(.system(size: 13, weight: .medium)).foregroundStyle(.white)
                            Spacer()
                            RemoteSegmentedBarView(
                                options: IOSCamera3DZone.allCases.enumerated().map { .init($0.offset, $0.element.label) },
                                selectedIndex: IOSCamera3DZone.allCases.firstIndex(of: config.zone) ?? 0,
                                height: 30
                            ) { idx in
                                config.zone = IOSCamera3DZone.allCases[idx]
                            }
                            .frame(width: 156)
                        }
                        .padding(.horizontal, 11)
                        .padding(.vertical, 8)

                        RemoteRowDividerView()
                        RemoteSliderRowView(title: "X轴灵敏度", value: $config.sensitivityX, range: 0.2...3.0, valueLabel: String(format: "%.1fx", config.sensitivityX))
                        RemoteRowDividerView()
                        RemoteSliderRowView(title: "Y轴灵敏度", value: $config.sensitivityY, range: 0.2...3.0, valueLabel: String(format: "%.1fx", config.sensitivityY))
                    }
                    .remoteCard()

                    RemoteSectionHeader(title: "交互防误触")
                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "显示快捷隐藏键位按钮",
                            subtitle: "在右上角提供一键隐藏/恢复虚拟按键的胶囊，方便过场动画与界面操作。",
                            isOn: $config.autoHideVirtualKeys
                        )
                        RemoteRowDividerView()
                        RemoteSwitchRowView(
                            title: "禁用视角区单击穿透",
                            subtitle: "在 3D 视角控制区内轻触不发送左键点击，仅滑动控制视角，防止 FPS 误开枪。",
                            isOn: $config.disableGameCanvasClick
                        )
                    }
                    .remoteCard()
                }
                .padding(.horizontal, 12)
                .padding(.bottom, 20)
            }
        }
        .background(RemotePalette.drawerBg.ignoresSafeArea())
    }
}

// MARK: - Complete Full PC Key Picker (Single Key / Combo / Mouse / Wheels / Joystick)

private struct IOSKeyPickerView: View {
    let isCombo: Bool
    let rebindOnlyKey: Bool
    let onAdd: (IOSKeymapWidget) -> Void
    let onBack: () -> Void

    @State private var tab = 0
    @State private var comboKeys: [(String, UInt32)] = []

    private let quickGameKeys: [(String, UInt32)] = [
        ("W", 0x57), ("A", 0x41), ("S", 0x53), ("D", 0x44), ("Space", 0x20), ("Shift", 0x10), ("Ctrl", 0x11),
        ("Q", 0x51), ("E", 0x45), ("R", 0x52), ("F", 0x46), ("G", 0x47), ("C", 0x43), ("V", 0x56),
        ("1", 0x31), ("2", 0x32), ("3", 0x33), ("4", 0x34), ("5", 0x35), ("6", 0x36), ("Tab", 0x09),
        ("Esc", 0x1B), ("Alt", 0x12), ("Z", 0x5A), ("X", 0x58), ("B", 0x42), ("M", 0x4D), ("Enter", 0x0D),
    ]

    private let fullKeyboardKeys: [(String, UInt32)] = [
        ("Esc", 0x1B), ("F1", 0x70), ("F2", 0x71), ("F3", 0x72), ("F4", 0x73), ("F5", 0x74), ("F6", 0x75),
        ("F7", 0x76), ("F8", 0x77), ("F9", 0x78), ("F10", 0x79), ("F11", 0x7A), ("F12", 0x7B), ("Del", 0x2E),
        ("`", 0xC0), ("1", 0x31), ("2", 0x32), ("3", 0x33), ("4", 0x34), ("5", 0x35), ("6", 0x36),
        ("7", 0x37), ("8", 0x38), ("9", 0x39), ("0", 0x30), ("-", 0xBD), ("=", 0xBB), ("Back", 0x08),
        ("Tab", 0x09), ("Q", 0x51), ("W", 0x57), ("E", 0x45), ("R", 0x52), ("T", 0x54), ("Y", 0x59),
        ("U", 0x55), ("I", 0x49), ("O", 0x4F), ("P", 0x50), ("[", 0xDB), ("]", 0xDD), ("\\", 0xDC),
        ("Caps", 0x14), ("A", 0x41), ("S", 0x53), ("D", 0x44), ("F", 0x46), ("G", 0x47), ("H", 0x48),
        ("J", 0x4A), ("K", 0x4B), ("L", 0x4C), (";", 0xBA), ("'", 0xDE), ("Enter", 0x0D), ("Home", 0x24),
        ("Shift", 0x10), ("Z", 0x5A), ("X", 0x58), ("C", 0x43), ("V", 0x56), ("B", 0x42), ("N", 0x4E),
        ("M", 0x4D), (",", 0xBC), (".", 0xBE), ("/", 0xBF), ("↑", 0x26), ("PgUp", 0x21), ("End", 0x23),
        ("Ctrl", 0x11), ("Win", 0x5B), ("Alt", 0x12), ("Space", 0x20), ("←", 0x25), ("↓", 0x28), ("→", 0x27),
        ("Ins", 0x2D), ("PgDn", 0x22),
    ]

    var body: some View {
        let tabs: [String] = rebindOnlyKey
            ? ["常用游戏", "完整键盘"]
            : (isCombo ? ["常用组合", "完整键盘"] : ["常用游戏", "完整键盘", "鼠标与滚轮", "摇杆与轮盘"])

        VStack(spacing: 0) {
            RemoteDrawerHeaderView(
                title: rebindOnlyKey ? "重绑单个按键" : (isCombo ? "添加组合键 (2-4键)" : "添加虚拟控件"),
                onBack: onBack
            ) {
                if isCombo {
                    HStack(spacing: 6) {
                        Button("清空") { comboKeys.removeAll() }
                            .font(.system(size: 11.5))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 5)
                            .background(RemotePalette.cardSurfaceAlt, in: Capsule())
                        Button("保存") {
                            guard comboKeys.count >= 2 else { return }
                            onAdd(
                                IOSKeymapWidget(
                                    id: "combo_\(UUID().uuidString.prefix(6))",
                                    type: .comboKey,
                                    label: comboKeys.map(\.0).joined(separator: "+"),
                                    xNorm: 0.5,
                                    yNorm: 0.5,
                                    sizePt: 54,
                                    vks: comboKeys.map(\.1),
                                    mouseButton: 1,
                                    sectors: []
                                )
                            )
                        }
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 11)
                        .padding(.vertical, 5)
                        .background(comboKeys.count >= 2 ? RemotePalette.primaryBlue : Color.gray.opacity(0.4), in: Capsule())
                    }
                }
            }

            if isCombo {
                HStack(spacing: 6) {
                    let count = max(2, min(4, comboKeys.count))
                    ForEach(0..<count, id: \.self) { i in
                        let item = i < comboKeys.count ? comboKeys[i] : nil
                        Text(item?.0 ?? "点击下方添加")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(item == nil ? RemotePalette.textSecondary : .white)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(
                                item != nil ? RemotePalette.primaryBlue.opacity(0.35) : RemotePalette.cardSurface,
                                in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                            )
                        if i < count - 1 { Text("+").foregroundStyle(RemotePalette.textSecondary) }
                    }
                }
                .padding(.vertical, 6)
            }

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 14) {
                    ForEach(Array(tabs.enumerated()), id: \.offset) { idx, t in
                        Button { tab = idx } label: {
                            VStack(spacing: 3) {
                                Text(t)
                                    .font(.system(size: 13, weight: tab == idx ? .semibold : .medium))
                                    .foregroundStyle(tab == idx ? RemotePalette.primaryBlue : RemotePalette.textSecondary)
                                Capsule()
                                    .fill(tab == idx ? RemotePalette.primaryBlue : Color.clear)
                                    .frame(width: 24, height: 2)
                            }
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
            }

            ScrollView {
                VStack(spacing: 10) {
                    if tab == 0 {
                        keyGrid(quickGameKeys)
                    } else if tab == 1 {
                        keyGrid(fullKeyboardKeys)
                    } else if tab == 2 {
                        HStack(spacing: 8) {
                            ForEach([("左键", UInt32(1)), ("右键", 2), ("中键", 3)], id: \.0) { m in
                                Button {
                                    onAdd(IOSKeymapWidget(id: "m_\(UUID().uuidString.prefix(6))", type: .mouseButton, label: m.0, xNorm: 0.5, yNorm: 0.5, sizePt: 52, vks: [], mouseButton: m.1, sectors: []))
                                } label: {
                                    Text(m.0)
                                        .font(.system(size: 13, weight: .semibold))
                                        .foregroundStyle(.white)
                                        .frame(maxWidth: .infinity)
                                        .frame(height: 46)
                                        .remoteCard()
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        Button {
                            onAdd(IOSKeymapWidget(id: "scroll_\(UUID().uuidString.prefix(6))", type: .scrollWheel, label: "双向滚轮", xNorm: 0.80, yNorm: 0.55, sizePt: 60, vks: [], mouseButton: 1, sectors: []))
                        } label: {
                            HStack(spacing: 8) {
                                Image(systemName: "arrow.up.arrow.down.circle").foregroundStyle(RemotePalette.primaryBlue)
                                Text("双向滚轮胶囊").font(.system(size: 13, weight: .medium)).foregroundStyle(.white)
                            }
                            .frame(maxWidth: .infinity)
                            .frame(height: 44)
                            .remoteCard()
                        }
                        .buttonStyle(.plain)
                    } else {
                        VStack(spacing: 0) {
                            RemoteNavRowView(title: "WASD 虚拟方向摇杆", icon: "circle.circle", subtitle: "360° 平滑映射 8 方向移动，支持外圈自动 Shift 冲刺") {
                                onAdd(IOSKeymapWidget(
                                    id: "joy_\(UUID().uuidString.prefix(6))",
                                    type: .joystick,
                                    label: "WASD",
                                    xNorm: 0.16,
                                    yNorm: 0.70,
                                    sizePt: 132,
                                    vks: [0x57, 0x41, 0x53, 0x44],
                                    mouseButton: 1,
                                    sectors: [],
                                    triggerMode: .hold,
                                    sprintOnEdge: true
                                ))
                            }
                            RemoteRowDividerView()
                            RemoteNavRowView(title: "办公效率轮盘", icon: "circle.grid.cross", subtitle: "复制 / 粘贴 / 全选 / 撤回 / 截屏 扇形轮盘") {
                                onAdd(IOSKeymapWidget(
                                    id: "wheel_\(UUID().uuidString.prefix(6))",
                                    type: .radialWheel,
                                    label: "效率轮盘",
                                    xNorm: 0.25,
                                    yNorm: 0.5,
                                    sizePt: 140,
                                    vks: [],
                                    mouseButton: 1,
                                    sectors: [
                                        IOSRadialSector(label: "复制", vks: [0x11, 0x43]),
                                        IOSRadialSector(label: "全选", vks: [0x11, 0x41]),
                                        IOSRadialSector(label: "截屏", vks: [0x5B, 0x10, 0x53]),
                                        IOSRadialSector(label: "撤回", vks: [0x11, 0x5A]),
                                        IOSRadialSector(label: "粘贴", vks: [0x11, 0x56]),
                                    ]
                                ))
                            }
                            RemoteRowDividerView()
                            RemoteNavRowView(title: "数字技能轮盘 (1-4)", icon: "dial.medium", subtitle: "单指滑动快速释放 1 / 2 / 3 / 4 号技能或切枪") {
                                onAdd(IOSKeymapWidget(
                                    id: "wheel_num_\(UUID().uuidString.prefix(6))",
                                    type: .radialWheel,
                                    label: "技能轮盘",
                                    xNorm: 0.75,
                                    yNorm: 0.5,
                                    sizePt: 132,
                                    vks: [],
                                    mouseButton: 1,
                                    sectors: [
                                        IOSRadialSector(label: "1", vks: [0x31]),
                                        IOSRadialSector(label: "2", vks: [0x32]),
                                        IOSRadialSector(label: "3", vks: [0x33]),
                                        IOSRadialSector(label: "4", vks: [0x34]),
                                    ]
                                ))
                            }
                            RemoteRowDividerView()
                            RemoteNavRowView(title: "呼出键盘快捷键", icon: "keyboard", subtitle: "画布常驻拉起底部三模态键盘") {
                                onAdd(IOSKeymapWidget(id: "kb_\(UUID().uuidString.prefix(6))", type: .keyboardTrigger, label: "键盘", xNorm: 0.85, yNorm: 0.35, sizePt: 50, vks: [], mouseButton: 1, sectors: []))
                            }
                        }
                        .remoteCard()
                    }
                }
                .padding(12)
            }
        }
        .background(RemotePalette.drawerBg.ignoresSafeArea())
    }

    private func keyGrid(_ keys: [(String, UInt32)]) -> some View {
        LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 5), count: 7), spacing: 5) {
            ForEach(Array(keys.enumerated()), id: \.offset) { _, k in
                Button {
                    if isCombo {
                        if comboKeys.count < 4 { comboKeys.append(k) }
                    } else {
                        onAdd(IOSKeymapWidget(id: "k_\(UUID().uuidString.prefix(6))", type: .singleKey, label: k.0, xNorm: 0.5, yNorm: 0.5, sizePt: 50, vks: [k.1], mouseButton: 1, sectors: []))
                    }
                } label: {
                    Text(k.0)
                        .font(.system(size: k.0.count > 3 ? 10 : 12, weight: .semibold))
                        .foregroundStyle(.white)
                        .lineLimit(1)
                        .minimumScaleFactor(0.75)
                        .frame(maxWidth: .infinity)
                        .frame(height: 36)
                        .background(RemotePalette.cardSurface, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(RemotePalette.border, lineWidth: 0.6))
                }
                .buttonStyle(.plain)
            }
        }
    }
}

// MARK: - Radial Wheel Sector Editor

private struct IOSRadialSectorEditorView: View {
    @Binding var sectors: [IOSRadialSector]
    let onBack: () -> Void

    private let quickPresets: [(String, [UInt32])] = [
        ("复制", [0x11, 0x43]),
        ("粘贴", [0x11, 0x56]),
        ("撤回", [0x11, 0x5A]),
        ("全选", [0x11, 0x41]),
        ("保存", [0x11, 0x53]),
        ("Enter", [0x0D]),
        ("Esc", [0x1B]),
        ("截屏", [0x5B, 0x10, 0x53]),
        ("切窗", [0x12, 0x09]),
        ("1", [0x31]),
        ("2", [0x32]),
        ("3", [0x33]),
        ("4", [0x34]),
        ("Q", [0x51]),
        ("E", [0x45]),
        ("R", [0x52]),
    ]

    var body: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "编辑轮盘扇区 (\(sectors.count)/8)", onBack: onBack)
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    RemoteSectionHeader(title: "当前扇区 (至少保留 2 个)")
                    VStack(spacing: 0) {
                        ForEach(Array(sectors.enumerated()), id: \.offset) { idx, sec in
                            HStack {
                                Text("\(idx + 1). \(sec.label)")
                                    .font(.system(size: 13.5, weight: .medium))
                                    .foregroundStyle(.white)
                                Spacer()
                                if sectors.count > 2 {
                                    Button {
                                        sectors.remove(at: idx)
                                    } label: {
                                        Image(systemName: "minus.circle.fill")
                                            .foregroundStyle(RemotePalette.dangerRed)
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 10)
                            if idx < sectors.count - 1 { RemoteRowDividerView() }
                        }
                    }
                    .remoteCard()

                    if sectors.count < 8 {
                        RemoteSectionHeader(title: "快速添加扇区")
                        LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 6), count: 4), spacing: 6) {
                            ForEach(Array(quickPresets.enumerated()), id: \.offset) { _, p in
                                Button {
                                    if sectors.count < 8 {
                                        sectors.append(IOSRadialSector(label: p.0, vks: p.1))
                                    }
                                } label: {
                                    Text("+ \(p.0)")
                                        .font(.system(size: 12, weight: .medium))
                                        .foregroundStyle(.white)
                                        .frame(maxWidth: .infinity)
                                        .frame(height: 36)
                                        .background(RemotePalette.cardSurface, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                }
                .padding(12)
            }
        }
        .background(RemotePalette.drawerBg.ignoresSafeArea())
    }
}
