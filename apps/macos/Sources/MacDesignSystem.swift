#if os(macOS)
import AppKit
import CoreImage.CIFilterBuiltins
import CryptoKit
import SwiftUI

/// Exact color palette & visual tokens ported 1:1 from `apps/desktop/src/styles/apple.css`
/// (Qlink Apple macOS Sequoia / iOS 26 Liquid Glass Design System, 920×680 Integrated).
enum QThemeMode: String, CaseIterable, Codable {
    case light
    case dark
    case system

    func resolvesDark(systemIsDark: Bool) -> Bool {
        switch self {
        case .light: return false
        case .dark: return true
        case .system: return systemIsDark
        }
    }

    var label: String {
        switch self {
        case .light: return "浅色"
        case .dark: return "深色"
        case .system: return "跟随系统"
        }
    }
}

struct QPalette {
    let isDark: Bool

    var bgWindow: Color { isDark ? Color(hex: 0x12151C) : Color(hex: 0xF3F5F9) }
    var bgTitlebar: Color { isDark ? Color(hex: 0x161A22) : Color(hex: 0xEDF0F6) }
    var bgSidebar: Color { isDark ? Color(hex: 0x161A22, alpha: 0.94) : Color(hex: 0xEEF2F9, alpha: 0.92) }
    var bgCanvas: Color { isDark ? Color(hex: 0x12151C) : Color(hex: 0xF5F7FB) }
    var bgCard: Color { isDark ? Color(hex: 0x1C212C, alpha: 0.92) : Color(hex: 0xFFFFFF, alpha: 0.94) }
    var bgCardSolid: Color { isDark ? Color(hex: 0x1C212C) : Color(hex: 0xFFFFFF) }
    var bgSubtle: Color { isDark ? Color.white.opacity(0.055) : Color(hex: 0x0F172A, alpha: 0.042) }
    var bgHover: Color { isDark ? Color.white.opacity(0.085) : Color(hex: 0x0F172A, alpha: 0.06) }
    var bgActive: Color { isDark ? Color(hex: 0x0A84FF, alpha: 0.22) : Color(hex: 0x007AFF, alpha: 0.13) }
    var bgInput: Color { isDark ? Color(hex: 0x222836, alpha: 0.95) : Color(hex: 0xFFFFFF, alpha: 0.96) }

    var borderHairline: Color { isDark ? Color.white.opacity(0.072) : Color(hex: 0x0F172A, alpha: 0.068) }
    var borderCard: Color { isDark ? Color.white.opacity(0.095) : Color(hex: 0x0F172A, alpha: 0.085) }

    var textPrimary: Color { isDark ? Color(hex: 0xF4F6FB) : Color(hex: 0x141821) }
    var textSecondary: Color { isDark ? Color(hex: 0xAEB8CC) : Color(hex: 0x515B6F) }
    var textTertiary: Color { isDark ? Color(hex: 0x7D889E) : Color(hex: 0x808B9F) }

    var accent: Color { isDark ? Color(hex: 0x0A84FF) : Color(hex: 0x007AFF) }
    var accentHover: Color { isDark ? Color(hex: 0x3B9EFF) : Color(hex: 0x0066D6) }
    var accentSoft: Color { isDark ? Color(hex: 0x0A84FF, alpha: 0.22) : Color(hex: 0x007AFF, alpha: 0.12) }
    var green: Color { isDark ? Color(hex: 0x30D158) : Color(hex: 0x34C759) }
    var greenText: Color { isDark ? Color(hex: 0x4ADE80) : Color(hex: 0x15803D) }
    var greenSoft: Color { isDark ? Color(hex: 0x30D158, alpha: 0.16) : Color(hex: 0x34C759, alpha: 0.14) }
    var red: Color { isDark ? Color(hex: 0xFF453A) : Color(hex: 0xFF3B30) }
    var redSoft: Color { isDark ? Color(hex: 0xFF453A, alpha: 0.18) : Color(hex: 0xFF3B30, alpha: 0.11) }
    var orange: Color { isDark ? Color(hex: 0xFF9F0A) : Color(hex: 0xFF9500) }
    var orangeSoft: Color { isDark ? Color(hex: 0xFF9F0A, alpha: 0.18) : Color(hex: 0xFF9500, alpha: 0.12) }
    var indigo: Color { isDark ? Color(hex: 0x7D7AFF) : Color(hex: 0x5856D6) }
    var indigoSoft: Color { isDark ? Color(hex: 0x5E5CE6, alpha: 0.2) : Color(hex: 0x5856D6, alpha: 0.12) }
    var purple: Color { isDark ? Color(hex: 0xBF5AF2) : Color(hex: 0xAF52DE) }
    var purpleSoft: Color { isDark ? Color(hex: 0xBF5AF2, alpha: 0.2) : Color(hex: 0xAF52DE, alpha: 0.12) }
    var teal: Color { isDark ? Color(hex: 0x2DD4BF) : Color(hex: 0x0D9488) }
    var tealSoft: Color { isDark ? Color(hex: 0x2DD4BF, alpha: 0.18) : Color(hex: 0x0D9488, alpha: 0.13) }

    var shadowCard: Color { isDark ? Color.black.opacity(0.34) : Color(hex: 0x0F172A, alpha: 0.055) }
}

extension Color {
    init(hex: UInt32, alpha: Double = 1.0) {
        let r = Double((hex >> 16) & 0xFF) / 255.0
        let g = Double((hex >> 8) & 0xFF) / 255.0
        let b = Double(hex & 0xFF) / 255.0
        self.init(.sRGB, red: r, green: g, blue: b, opacity: alpha)
    }
}

/// Brand mark matching Windows `QlinkBrandSvg` / bundled `QlinkLogo` image asset.
struct QlinkBrandMark: View {
    var size: CGFloat = 32
    var isDark: Bool = false

    var body: some View {
        let assetName = isDark ? "QlinkLogo" : "QlinkLogoLight"
        Group {
            if let nsImg = NSImage(named: assetName) ?? NSImage(named: "QlinkLogo") {
                Image(nsImage: nsImg)
                    .resizable()
                    .interpolation(.high)
                    .aspectRatio(contentMode: .fill)
            } else {
                ZStack {
                    RoundedRectangle(cornerRadius: size * 0.24, style: .continuous)
                        .fill(
                            LinearGradient(
                                colors: [Color(hex: 0x36A2FF), Color(hex: 0x0066FF)],
                                startPoint: .topLeading,
                                endPoint: .bottomTrailing
                            )
                        )
                    Image(systemName: "bolt.fill")
                        .font(.system(size: size * 0.5, weight: .bold))
                        .foregroundStyle(.white)
                }
            }
        }
        .frame(width: size, height: size)
        .clipShape(RoundedRectangle(cornerRadius: size * 0.23, style: .continuous))
        .shadow(
            color: isDark ? Color.black.opacity(0.42) : Color(hex: 0x0F172A, alpha: 0.12),
            radius: size * 0.25,
            y: size * 0.08
        )
    }
}

/// Release / Dev channel badge shown beside Qlink brand wordmark.
struct QChannelBadge: View {
    let palette: QPalette
    var onOpenMonitor: (() -> Void)? = nil

    var body: some View {
        #if QLINK_DEV_CHANNEL
        Button {
            onOpenMonitor?()
        } label: {
            Text("内测版")
                .font(.system(size: 10, weight: .bold))
                .foregroundStyle(Color(hex: 0x38BDF8))
                .padding(.horizontal, 6.5)
                .padding(.vertical, 2)
                .background(Color(hex: 0x38BDF8, alpha: 0.16), in: Capsule())
                .overlay(Capsule().strokeBorder(Color(hex: 0x38BDF8, alpha: 0.35), lineWidth: 0.8))
        }
        .buttonStyle(.plain)
        .help("点击打开开发者实时监测台 (⌘⇧D)")
        #else
        Text("正式版")
            .font(.system(size: 10, weight: .semibold))
            .foregroundStyle(palette.textTertiary)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(palette.bgSubtle, in: Capsule())
        #endif
    }
}

/// User avatar supporting emoji preset, uploaded base64 image data URI, or initial fallback.
struct QUserAvatarView: View {
    let avatar: String?
    let displayName: String
    var size: CGFloat = 30
    var showShadow: Bool = false

    var body: some View {
        ZStack {
            Circle()
                .fill(
                    LinearGradient(
                        colors: [Color(hex: 0x0A84FF), Color(hex: 0x5E5CE6)],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    )
                )

            if let raw = avatar?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty {
                if raw.hasPrefix("data:image"), let img = qDecodeDataUriImage(raw) {
                    Image(nsImage: img)
                        .resizable()
                        .aspectRatio(contentMode: .fill)
                        .clipShape(Circle())
                } else {
                    Text(raw)
                        .font(.system(size: size * 0.48))
                }
            } else {
                Text(String((displayName.isEmpty ? "Q" : displayName).prefix(1)).uppercased())
                    .font(.system(size: size * 0.42, weight: .bold))
                    .foregroundStyle(.white)
            }
        }
        .frame(width: size, height: size)
        .shadow(
            color: showShadow ? Color(hex: 0x0A84FF, alpha: 0.28) : .clear,
            radius: showShadow ? 10 : 0,
            y: showShadow ? 4 : 0
        )
    }
}

/// Matches Windows `OsTileIcon` (rounded colored OS badge used in sidebar & All Devices list).
struct QOsTileIcon: View {
    let osName: String
    let online: Bool
    var size: CGFloat = 22

    private var kind: String {
        let low = osName.lowercased()
        if low.contains("mac") || low.contains("darwin") { return "macos" }
        if low.contains("ios") || low.contains("iphone") || low.contains("ipad") { return "ios" }
        if low.contains("android") { return "android" }
        if low.contains("linux") { return "linux" }
        return "windows"
    }

    private var gradientColors: [Color] {
        guard online else {
            return [Color.gray.opacity(0.32), Color.gray.opacity(0.22)]
        }
        switch kind {
        case "macos": return [Color(hex: 0x3B82F6), Color(hex: 0x1D4ED8)]
        case "ios": return [Color(hex: 0x6366F1), Color(hex: 0x4338CA)]
        case "android": return [Color(hex: 0x22C55E), Color(hex: 0x15803D)]
        case "linux": return [Color(hex: 0xF59E0B), Color(hex: 0xD97706)]
        default: return [Color(hex: 0x0EA5E9), Color(hex: 0x0284C7)]
        }
    }

    private var symbolName: String {
        switch kind {
        case "macos": return "laptopcomputer"
        case "ios": return "iphone"
        case "android": return "smartphone"
        case "linux": return "terminal"
        default: return "desktopcomputer"
        }
    }

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: size * 0.28, style: .continuous)
                .fill(LinearGradient(colors: gradientColors, startPoint: .topLeading, endPoint: .bottomTrailing))
            Image(systemName: symbolName)
                .font(.system(size: size * 0.52, weight: .semibold))
                .foregroundStyle(online ? .white : .secondary)
        }
        .frame(width: size, height: size)
    }
}

/// Matches Windows `.nav-icon-pill` (colored squircle icon badge for sidebar navigation items).
struct QNavIconPill: View {
    enum Tone { case accent, indigo, teal, amber }
    let symbol: String
    let tone: Tone
    var size: CGFloat = 22

    private var bg: Color {
        switch tone {
        case .accent: return Color(hex: 0x007AFF).opacity(0.14)
        case .indigo: return Color(hex: 0x5856D6).opacity(0.14)
        case .teal: return Color(hex: 0x0D9488).opacity(0.15)
        case .amber: return Color(hex: 0xF59E0B).opacity(0.16)
        }
    }

    private var fg: Color {
        switch tone {
        case .accent: return Color(hex: 0x007AFF)
        case .indigo: return Color(hex: 0x5856D6)
        case .teal: return Color(hex: 0x0D9488)
        case .amber: return Color(hex: 0xD97706)
        }
    }

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .fill(bg)
            Image(systemName: symbol)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(fg)
        }
        .frame(width: size, height: size)
    }
}

/// Matches Windows `AnimatedPulseDot` online status indicator.
struct QPulseDot: View {
    let online: Bool
    var size: CGFloat = 6
    @State private var pulsing = false

    var body: some View {
        ZStack {
            if online {
                Circle()
                    .fill(Color(hex: 0x34C759))
                    .frame(width: size, height: size)
                    .scaleEffect(pulsing ? 2.2 : 1.0)
                    .opacity(pulsing ? 0.0 : 0.5)
                    .onAppear {
                        withAnimation(.easeOut(duration: 2.0).repeatForever(autoreverses: false)) {
                            pulsing = true
                        }
                    }
            }
            Circle()
                .fill(online ? Color(hex: 0x34C759) : Color.gray.opacity(0.45))
                .frame(width: size, height: size)
        }
        .frame(width: size + 4, height: size + 4)
    }
}

/// Matches Windows `.status-badge` pill (`在线` / `离线` / `被控中`).
struct QStatusBadge: View {
    enum State { case online, offline, busy }
    let state: State
    let palette: QPalette

    var body: some View {
        HStack(spacing: 5) {
            if state == .busy {
                Circle()
                    .fill(palette.orange)
                    .frame(width: 6, height: 6)
            } else {
                QPulseDot(online: state == .online, size: 6)
            }
            Text(state == .busy ? "被控中" : (state == .online ? "在线" : "离线"))
                .font(.system(size: 11.5, weight: .semibold))
        }
        .foregroundStyle(
            state == .busy ? palette.orange : (state == .online ? palette.greenText : palette.textTertiary)
        )
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(
            state == .busy ? palette.orangeSoft : (state == .online ? palette.greenSoft : palette.bgSubtle),
            in: Capsule()
        )
    }
}

/// Generates crisp QR code NSImage using CoreImage for Windows-parity LoginView & TOTP 2FA setup.
enum QQrImageGenerator {
    private static let context = CIContext()

    static func makeImage(from text: String, size: CGFloat = 176) -> NSImage? {
        guard let data = text.data(using: .utf8) else { return nil }
        let filter = CIFilter.qrCodeGenerator()
        filter.message = data
        filter.correctionLevel = "M"
        guard let output = filter.outputImage else { return nil }
        let scaleX = size / output.extent.size.width
        let scaleY = size / output.extent.size.height
        let transformed = output.transformed(by: CGAffineTransform(scaleX: scaleX, y: scaleY))
        guard let cgImg = context.createCGImage(transformed, from: transformed.extent) else { return nil }
        return NSImage(cgImage: cgImg, size: NSSize(width: size, height: size))
    }
}

// MARK: - Legal Docs (1:1 Port of `apps/desktop/src/data/legalDocs.ts`)

enum QLegalDocs {
    struct Section: Identifiable {
        let id: String
        let heading: String
        let paragraphs: [String]
    }

    struct Document {
        let title: String
        let effectiveDate: String
        let summary: String
        let sections: [Section]
    }

    static let operatorName = "轻连 Qlink 团队"
    static let domain = "qlinkapp.top"

    static let userAgreement = Document(
        title: "轻连 Qlink 软件许可及服务协议",
        effectiveDate: "2026 年 12 月 9 日",
        summary: "欢迎使用轻连 Qlink 软件及服务。为保障您的合法权益，请在使用前仔细阅读本协议全部内容，特别是涉及合法授权边界、免责声明与账号安全的相关条款。如您未满 18 周岁，请在法定监护人陪同下阅读并决定是否使用。",
        sections: [
            Section(id: "s1", heading: "一、协议的范围与生效", paragraphs: [
                "1.1 本协议是您与轻连 Qlink 团队（官方站点：https://qlinkapp.top）之间，就下载、安装、注册、登录及使用轻连 Qlink 软件及相关网络服务所订立的协议。",
                "1.2 您通过点击同意、完成账号注册或实际使用轻连 Qlink 服务，即视为您已充分阅读、理解并接受本协议以及《轻连 Qlink 隐私保护指引》的全部内容。",
            ]),
            Section(id: "s2", heading: "二、关于本服务", paragraphs: [
                "2.1 轻连 Qlink 为您提供跨平台低延迟远程桌面音视频传输、键鼠与触控输入、游戏手柄映射、文件传输、远程终端及端口转发等功能。",
                "2.2 服务遵循直连优先原则，优先建立局域网、IPv6 或点对点加密通道；在复杂网络环境下可按需通过中继节点协助建立或维持连接，以保障基础可用性。",
                "2.3 为持续改善稳定性与安全性，我们可能会对软件功能、传输协议或兼容范围进行迭代升级，并通过官网或应用内更新提示向您提供新版本。",
            ]),
            Section(id: "s3", heading: "三、账号安全与设备密钥", paragraphs: [
                "3.1 您应使用合法有效的联系方式完成注册，并妥善保管账号密码、验证码、协助码及设备授权凭证，避免向无关第三方泄露或出借。",
                "3.2 每台设备均在本地独立生成 Ed25519 非对称密钥对，私钥仅保留于本地设备中且不上传服务器，用于建立远程会话时的双向身份核验。",
                "3.3 如发现账号或受控设备存在异常登录或未经授权的操作风险，请立即在设备管理中解除绑定、修改密码或关闭本机被控权限。",
            ]),
            Section(id: "s4", heading: "四、用户行为规范与合法授权", paragraphs: [
                "4.1 您承诺仅在本人合法拥有，或已取得设备合法使用人明确同意的设备上启用被控服务、发起远程控制、访问文件或执行终端命令。",
                "4.2 您不得利用本服务实施未经授权的入侵控制、信息窃取、恶意程序传播、电信网络诈骗或任何违反国家法律法规及公序良俗的行为。",
                "4.3 如经核实存在违反本协议或法律法规的情形，我们有权视情节采取限制功能、中止或终止服务等措施，并依法配合有关主管部门的合规核查。",
            ]),
            Section(id: "s5", heading: "五、会话安全与使用风险提示", paragraphs: [
                "5.1 远程会话采用端到端加密通信机制，服务器不解密、不录制、不留存您的屏幕画面、音频流、剪贴板或文件明文。",
                "5.2 使用远程关机、重启、锁屏、防窥隐私屏或远程终端等高权限功能前，请务必确认远端重要文档与数据已妥善保存；因误操作导致的数据丢失或设备中断由操作方自行承担。",
                "5.3 因基础运营商链路波动、防火墙策略调整、第三方云基础设施异常或不可抗力导致的服务中断或延迟上升，我们将尽力协助恢复，并在法律允许范围内免除连带责任。",
            ]),
            Section(id: "s6", heading: "六、知识产权、开源声明与争议解决", paragraphs: [
                "6.1 轻连 Qlink 核心客户端代码遵循 MIT 开源协议发布。任何主体不得冒用官方名义分发植入恶意代码的篡改安装包。",
                "6.2 您可随时在软件内解除设备绑定、撤回系统权限或申请注销账号；注销申请核验通过后，我们将在 15 个工作日内完成账号及关联数据的删除处理。",
                "6.3 本协议的成立、生效、履行与争议解决均适用中华人民共和国法律。如发生争议，双方应先友好协商；协商不成的，可依法向有管辖权的人民法院提起诉讼。",
            ]),
        ]
    )

    static let privacyPolicy = Document(
        title: "轻连 Qlink 隐私保护指引",
        effectiveDate: "2026 年 12 月 9 日",
        summary: "轻连 Qlink 团队高度重视您的个人信息与隐私安全。本指引遵循合法、正当、必要和诚信原则，向您清晰说明我们收集的信息范围、系统权限用途、安全保护措施以及您享有的各项权利。",
        sections: [
            Section(id: "p1", heading: "一、我们如何收集和使用您的信息", paragraphs: [
                "1.1 账号注册与登录：仅收集您主动提供的电子邮箱及单向加盐哈希后的密码摘要（不保存明文密码），用于身份核验、登录鉴权与密码找回。",
                "1.2 设备绑定与连接协商：为实现设备列表同步与直连打洞，仅处理设备唯一标识、Ed25519 公钥指纹、设备备注名、系统及屏幕基础参数与临时网络候选地址；连接协商结束后临时地址信息即从内存中清除。",
                "1.3 会话内容零留存：您的远程屏幕画面、系统音频、麦克风语音、剪贴板内容、文件传输数据及远程终端指令均通过端到端加密传输，服务器无法解密，亦不会录制、缓存或留存任何明文内容。",
                "1.4 本地诊断日志：故障排查所需的脱敏运行日志仅保存在您本机设备中，不会在后台静默上传，仅在您主动触发导出时生成本地诊断包。",
            ]),
            Section(id: "p2", heading: "二、系统权限调用说明", paragraphs: [
                "2.1 桌面端：屏幕采集与硬件编码（传输本机桌面画面）、系统音频回环（同步电脑声音）、键鼠与手柄输入注入（响应合法远程操作）、本地文件读写（仅在您主动发起文件传输时使用）。上述能力均可在应用设置中随时关闭。",
                "2.2 移动端：网络与本地网络权限（发现局域网设备并建立低延迟直连）、相机权限（仅扫码授权登录或快捷连接时申请）、麦克风权限（仅主动开启远程语音时申请）、存储与安装权限（仅用于文件传输及您确认升级官方安装包）。您可随时在系统设置中管理或撤回授权。",
            ]),
            Section(id: "p3", heading: "三、信息存储、安全保护与第三方基础设施", paragraphs: [
                "3.1 境内存储与本地安全：账号基础信息依法存储于中国境内服务器；本地会话凭证分别依托 Windows DPAPI、macOS/iOS Keychain 与 Android 应用私有沙盒进行加密保护。",
                "3.2 零广告与零商业追踪：轻连 Qlink 不接入任何第三方商业广告 SDK 或用户行为画像统计 SDK。",
                "3.3 必要基础设施说明：我们仅使用必要的云网络基础设施提供公网打洞（STUN）、轻量信令协商、严格受限网络下的无状态密文中继及安装包分发服务，上述设施均不接触会话明文。",
            ]),
            Section(id: "p4", heading: "四、您的权利与未成年人保护", paragraphs: [
                "4.1 依据《中华人民共和国个人信息保护法》，您享有查询、更正个人信息、解绑设备、撤回系统权限以及彻底注销账号的权利。",
                "4.2 您可在应用内直接解绑设备或调整安全设置；如需提交账号注销或隐私相关咨询，可通过官网（https://qlinkapp.top）提供的服务通道联系我们，我们将在 15 个工作日内核验并回复处理结果。",
                "4.3 未满 18 周岁的未成年人应在法定监护人的同意和指导下使用本软件及相关服务。",
            ]),
        ]
    )
}

// MARK: - Formatting & Validation Utilities

func qFormatShortId(_ raw: String) -> String {
    let digits = raw.filter(\.isNumber)
    if digits.count == 9 {
        let a = digits.prefix(3)
        let b = digits.dropFirst(3).prefix(3)
        let c = digits.suffix(3)
        return "\(a) \(b) \(c)"
    }
    return raw
}

func qFormatElapsedClock(since startDate: Date, now: Date = Date()) -> String {
    let secs = max(0, Int(now.timeIntervalSince(startDate)))
    let h = secs / 3600
    let m = (secs % 3600) / 60
    let s = secs % 60
    return String(format: "%02d:%02d:%02d", h, m, s)
}

func qFormatBytes(_ bytes: UInt64) -> String {
    if bytes < 1024 { return "\(bytes) B" }
    let kb = Double(bytes) / 1024.0
    if kb < 1024.0 { return String(format: "%.1f KB", kb) }
    let mb = kb / 1024.0
    if mb < 1024.0 { return String(format: "%.2f MB", mb) }
    let gb = mb / 1024.0
    return String(format: "%.2f GB", gb)
}

func qIsMobileOs(_ osName: String) -> Bool {
    let lower = osName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    return lower.contains("ios")
        || lower.contains("android")
        || lower.contains("ipad")
        || lower.contains("iphone")
}

func qIsWindowsOs(_ osName: String) -> Bool {
    let lower = osName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    return lower.contains("win") && !qIsMobileOs(osName)
}

func qValidateEmailOnly(_ raw: String) -> String? {
    let v = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    if v.isEmpty { return "请输入邮箱地址" }
    let digits = v.replacingOccurrences(of: " ", with: "").replacingOccurrences(of: "-", with: "")
    if let _ = digits.range(of: "^(1[3-9]\\d{9}|\\+[1-9]\\d{7,14})$", options: .regularExpression) {
        return "手机号登录暂已下线，请使用邮箱登录"
    }
    if v.range(of: "^[^\\s@]+@[^\\s@]+\\.[^\\s@]+$", options: .regularExpression) == nil {
        return "请输入有效的邮箱地址"
    }
    return nil
}

func qValidateMacAddress(_ raw: String) -> (ok: Bool, value: String, error: String?) {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    if trimmed.isEmpty { return (true, "", nil) }
    let hex = trimmed.replacingOccurrences(of: "[:-]", with: "", options: .regularExpression)
    guard hex.count == 12, hex.allSatisfy(\.isHexDigit) else {
        return (false, "", "MAC 地址格式无效（示例：AA:BB:CC:DD:EE:FF）")
    }
    let upper = hex.uppercased()
    var groups: [String] = []
    var idx = upper.startIndex
    for _ in 0..<6 {
        let next = upper.index(idx, offsetBy: 2)
        groups.append(String(upper[idx..<next]))
        idx = next
    }
    return (true, groups.joined(separator: ":"), nil)
}

func qValidateForwardSpec(_ raw: String) -> (ok: Bool, localPort: UInt16, remoteHost: String, remotePort: UInt16, spec: String, error: String?) {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    let parts = trimmed.split(separator: ":", omittingEmptySubsequences: false).map(String.init)
    guard parts.count == 3,
          let lPort = UInt16(parts[0].trimmingCharacters(in: .whitespaces)), lPort > 0,
          let rPort = UInt16(parts[2].trimmingCharacters(in: .whitespaces)), rPort > 0 else {
        return (false, 0, "", 0, "", "格式应为 本地端口:目标地址:目标端口，例如 18080:127.0.0.1:8080")
    }
    let rHost = parts[1].trimmingCharacters(in: .whitespaces)
    guard !rHost.isEmpty, !rHost.contains(" ") else {
        return (false, 0, "", 0, "", "目标地址不能为空")
    }
    return (true, lPort, rHost, rPort, "\(lPort):\(rHost):\(rPort)", nil)
}

func qSanitizeRemoteFilename(_ raw: String) -> String? {
    let base = raw
        .trimmingCharacters(in: .whitespacesAndNewlines)
        .components(separatedBy: CharacterSet(charactersIn: "/\\")).last ?? ""
    guard !base.isEmpty, base != ".", base != "..", !base.contains("\0") else {
        return nil
    }
    let forbidden = CharacterSet(charactersIn: "<>:\"|?*")
    if base.rangeOfCharacter(from: forbidden) != nil {
        return nil
    }
    return base
}

func qValidateClientPinFormat(_ raw: String) -> (ok: Bool, value: String, error: String?) {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    guard trimmed.count >= 4, trimmed.count <= 8 else {
        return (false, "", "锁屏 PIN 码需为 4~8 位数字")
    }
    guard trimmed.unicodeScalars.allSatisfy({ $0.value >= 0x30 && $0.value <= 0x39 }) else {
        return (false, "", "锁屏 PIN 码仅支持 4~8 位纯数字")
    }
    return (true, trimmed, nil)
}

func qHashClientPin(_ pin: String) -> String {
    var saltBytes = [UInt8](repeating: 0, count: 16)
    _ = SecRandomCopyBytes(kSecRandomDefault, saltBytes.count, &saltBytes)
    let saltHex = saltBytes.map { String(format: "%02x", $0) }.joined()
    let digest = SHA256.hash(data: Data("\(saltHex):\(pin)".utf8))
    let digestHex = digest.map { String(format: "%02x", $0) }.joined()
    return "\(saltHex):\(digestHex)"
}

func qVerifyClientPin(_ pin: String, storedHash: String) -> Bool {
    let parts = storedHash.split(separator: ":", maxSplits: 1).map(String.init)
    guard parts.count == 2 else { return false }
    let saltHex = parts[0]
    let expected = parts[1]
    let digest = SHA256.hash(data: Data("\(saltHex):\(pin)".utf8))
    let actual = digest.map { String(format: "%02x", $0) }.joined()
    return actual == expected
}

private let qDecodedDataUriCache: NSCache<NSString, NSImage> = {
    let cache = NSCache<NSString, NSImage>()
    cache.countLimit = 48
    return cache
}()

func qDecodeDataUriImage(_ raw: String) -> NSImage? {
    let key = raw as NSString
    if let cached = qDecodedDataUriCache.object(forKey: key) {
        return cached
    }
    let cleaned = raw.components(separatedBy: ",").last ?? raw
    guard let data = Data(base64Encoded: cleaned), let img = NSImage(data: data) else { return nil }
    qDecodedDataUriCache.setObject(img, forKey: key)
    return img
}

func qParseAssistInvite(_ raw: String, selfShortId: String? = nil, selfDeviceId: String? = nil) -> (deviceId: String, assistCode: String?)? {
    guard raw.contains("Qlink") || raw.contains("QL-") || raw.contains("设备ID") else { return nil }
    let lines = raw.components(separatedBy: .newlines)
    var foundId: String? = nil
    var foundCode: String? = nil
    for line in lines {
        if line.contains("设备ID：") || line.contains("设备ID:") {
            foundId = line.components(separatedBy: CharacterSet(charactersIn: "：:")).last?.trimmingCharacters(in: .whitespacesAndNewlines)
        } else if line.contains("验证码：") || line.contains("验证码:") {
            foundCode = line.components(separatedBy: CharacterSet(charactersIn: "：:")).last?.trimmingCharacters(in: .whitespacesAndNewlines)
        }
    }
    guard let id = foundId, !id.isEmpty else { return nil }
    let norm = id.replacingOccurrences(of: " ", with: "").uppercased()
    if let s1 = selfShortId?.replacingOccurrences(of: " ", with: "").uppercased(), !s1.isEmpty, norm == s1 {
        return nil
    }
    if let s2 = selfDeviceId?.replacingOccurrences(of: " ", with: "").uppercased(), !s2.isEmpty, norm == s2 {
        return nil
    }
    return (id, foundCode)
}

func qValidateHubHttpUrl(_ raw: String) -> (ok: Bool, value: String, error: String?) {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    if trimmed.isEmpty {
        return (true, HubAccountClient.defaultHubHttp, nil)
    }
    let normalized = HubAccountClient.normalizeHttp(trimmed)
    guard let url = URL(string: normalized), let host = url.host, !host.isEmpty else {
        return (false, "", "请输入有效的服务器地址（如 https://8.156.41.13）")
    }
    return (true, normalized, nil)
}

// MARK: - Native macOS 26 Liquid Glass (.glassEffect) + macOS 13–15 .ultraThinMaterial Fallback

/// Reusable Liquid Glass surface modifier matching Qlink's iOS 26 `.glassEffect` convention:
/// uses native Apple `.glassEffect` on Xcode 26 / macOS 26+, falling back to `.ultraThinMaterial`
/// with a subtle specular gradient and hairline border on macOS 13–15.
struct MacGlassSurfaceModifier<S: InsettableShape>: ViewModifier {
    let shape: S
    let interactive: Bool
    let tint: Color?
    let borderColor: Color
    let borderWidth: CGFloat
    let activeBorderColor: Color?
    let fallbackTint: Color?

    func body(content: Content) -> some View {
        #if compiler(>=6.2)
        if #available(macOS 26.0, *) {
            nativeGlass(content)
        } else {
            fallbackGlass(content)
        }
        #else
        fallbackGlass(content)
        #endif
    }

    #if compiler(>=6.2)
    @available(macOS 26.0, *)
    @ViewBuilder
    private func nativeGlass(_ content: Content) -> some View {
        if let tint {
            content
                .glassEffect(
                    interactive ? .regular.tint(tint).interactive() : .regular.tint(tint),
                    in: shape
                )
                .overlay {
                    if let activeBorderColor {
                        shape.strokeBorder(activeBorderColor, lineWidth: borderWidth)
                    }
                }
        } else {
            content
                .glassEffect(
                    interactive ? .regular.interactive() : .regular,
                    in: shape
                )
                .overlay {
                    if let activeBorderColor {
                        shape.strokeBorder(activeBorderColor, lineWidth: borderWidth)
                    }
                }
        }
    }
    #endif

    private func fallbackGlass(_ content: Content) -> some View {
        content
            .background {
                ZStack {
                    shape.fill(.ultraThinMaterial)
                    if let fallbackTint {
                        shape.fill(fallbackTint)
                    }
                    shape.fill(
                        LinearGradient(
                            colors: [Color.white.opacity(0.08), Color.clear],
                            startPoint: .top,
                            endPoint: .bottom
                        )
                    )
                }
            }
            .clipShape(shape)
            .overlay {
                shape.strokeBorder(activeBorderColor ?? borderColor, lineWidth: borderWidth)
            }
    }
}

extension View {
    func macGlassSurface(
        cornerRadius: CGFloat = 14,
        interactive: Bool = false,
        tint: Color? = Color.black.opacity(0.28),
        borderColor: Color = Color.white.opacity(0.15),
        borderWidth: CGFloat = 0.9,
        activeBorderColor: Color? = nil,
        fallbackTint: Color? = Color(red: 0.08, green: 0.10, blue: 0.14).opacity(0.64)
    ) -> some View {
        modifier(
            MacGlassSurfaceModifier(
                shape: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous),
                interactive: interactive,
                tint: tint,
                borderColor: borderColor,
                borderWidth: borderWidth,
                activeBorderColor: activeBorderColor,
                fallbackTint: fallbackTint
            )
        )
    }

    func macGlassSurface<S: InsettableShape>(
        in shape: S,
        interactive: Bool = false,
        tint: Color? = Color.black.opacity(0.28),
        borderColor: Color = Color.white.opacity(0.16),
        borderWidth: CGFloat = 0.9,
        activeBorderColor: Color? = nil,
        fallbackTint: Color? = Color(red: 0.08, green: 0.10, blue: 0.14).opacity(0.64)
    ) -> some View {
        modifier(
            MacGlassSurfaceModifier(
                shape: shape,
                interactive: interactive,
                tint: tint,
                borderColor: borderColor,
                borderWidth: borderWidth,
                activeBorderColor: activeBorderColor,
                fallbackTint: fallbackTint
            )
        )
    }
}
#endif
