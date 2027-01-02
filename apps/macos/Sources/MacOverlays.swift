#if os(macOS)
import AppKit
import SwiftUI
import UniformTypeIdentifiers

// MARK: - 1. Cold-Start Splash Screen (`QlinkLaunchSplash` 1:1 Port)

struct MacLaunchSplashView: View {
    let progress: Double
    let palette: QPalette
    var label: String = "正在启动 Qlink"

    @State private var pulseScale: CGFloat = 0.94
    @State private var glowOpacity: Double = 0.45

    private var appVersion: String {
        (Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String) ?? "2.3.3"
    }

    var body: some View {
        ZStack {
            palette.bgWindow.ignoresSafeArea()

            // Soft sky-blue ambient radial glows
            Circle()
                .fill(Color(hex: 0x007AFF, alpha: palette.isDark ? 0.22 : 0.14))
                .frame(width: 440, height: 440)
                .blur(radius: 85)
                .offset(x: -140, y: -90)
                .opacity(glowOpacity)

            Circle()
                .fill(Color(hex: 0x38BDF8, alpha: palette.isDark ? 0.18 : 0.12))
                .frame(width: 360, height: 360)
                .blur(radius: 75)
                .offset(x: 150, y: 110)
                .opacity(glowOpacity)

            VStack(spacing: 22) {
                HStack(spacing: 16) {
                    QlinkBrandMark(size: 68, isDark: palette.isDark)
                        .scaleEffect(pulseScale)
                    VStack(alignment: .leading, spacing: 5) {
                        HStack(spacing: 8) {
                            Text("Qlink")
                                .font(.system(size: 34, weight: .bold, design: .rounded))
                                .foregroundStyle(palette.textPrimary)
                            QChannelBadge(palette: palette)
                        }
                        Text("v\(appVersion) · 端到端加密远程控制")
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(palette.textSecondary)
                    }
                }

                // Smooth blue gradient progress track
                ZStack(alignment: .leading) {
                    Capsule()
                        .fill(palette.bgSubtle)
                        .frame(width: 240, height: 5)
                    Capsule()
                        .fill(
                            LinearGradient(
                                colors: [Color(hex: 0x38BDF8), palette.accent],
                                startPoint: .leading,
                                endPoint: .trailing
                            )
                        )
                        .frame(width: max(18, 240 * min(1.0, max(0.06, progress))), height: 5)
                        .animation(.easeOut(duration: 0.25), value: progress)
                }

                Text(label)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(palette.textTertiary)
            }
        }
        .onAppear {
            withAnimation(.easeInOut(duration: 1.1).repeatForever(autoreverses: true)) {
                pulseScale = 1.03
                glowOpacity = 0.85
            }
        }
    }
}

// MARK: - 2. Client Lock Screen (`ClientLockScreen` 1:1 Port)

struct MacClientLockScreen: View {
    @ObservedObject var account: MacAccountStore
    let palette: QPalette

    @State private var pinInput: String = ""
    @State private var errorText: String? = nil
    @State private var failedCount: Int = 0
    @State private var lockoutSeconds: Int = 0
    @State private var lockoutTimer: Timer? = nil

    var body: some View {
        ZStack {
            Rectangle()
                .fill(.ultraThinMaterial)
                .ignoresSafeArea()
            (palette.isDark ? Color.black.opacity(0.45) : Color.white.opacity(0.35))
                .ignoresSafeArea()

            VStack(spacing: 16) {
                ZStack {
                    Circle()
                        .fill(palette.accentSoft)
                        .frame(width: 52, height: 52)
                    Image(systemName: "lock.fill")
                        .font(.system(size: 21, weight: .semibold))
                        .foregroundStyle(palette.accent)
                }

                HStack(spacing: 8) {
                    QlinkBrandMark(size: 24, isDark: palette.isDark)
                    Text("Qlink 客户端已锁定")
                        .font(.system(size: 17, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                }

                Text("输入 4~8 位安全锁屏 PIN 码以恢复访问主控台与设置")
                    .font(.system(size: 12.5))
                    .foregroundStyle(palette.textSecondary)
                    .multilineTextAlignment(.center)

                SecureField(
                    lockoutSeconds > 0 ? "已锁定，请等待 \(lockoutSeconds)s" : "请输入锁屏 PIN 码",
                    text: $pinInput
                )
                .textFieldStyle(.roundedBorder)
                .disabled(lockoutSeconds > 0)
                .onSubmit { attemptUnlock() }

                if let err = errorText {
                    Text(err)
                        .font(.system(size: 12))
                        .foregroundStyle(palette.red)
                }

                Button {
                    attemptUnlock()
                } label: {
                    Text(lockoutSeconds > 0 ? "请等待 \(lockoutSeconds)s" : "解锁客户端")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(maxWidth: .infinity)
                        .frame(height: 36)
                        .background(
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .fill((lockoutSeconds > 0 || pinInput.isEmpty) ? palette.accent.opacity(0.5) : palette.accent)
                        )
                }
                .buttonStyle(.plain)
                .disabled(lockoutSeconds > 0 || pinInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            .padding(26)
            .frame(width: 340)
            .background(palette.bgCardSolid, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
            .shadow(color: Color.black.opacity(0.24), radius: 28, y: 12)
        }
        .onDisappear {
            lockoutTimer?.invalidate()
        }
    }

    private func attemptUnlock() {
        guard lockoutSeconds == 0 else { return }
        let clean = pinInput.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        if account.verifyAndUnlockClient(pin: clean) {
            pinInput = ""
            errorText = nil
            failedCount = 0
        } else {
            failedCount += 1
            pinInput = ""
            if failedCount >= 5 {
                let wait = min(120, 30 * (1 << ((failedCount - 5) / 3)))
                lockoutSeconds = wait
                errorText = "连续输入错误 \(failedCount) 次，请 \(wait) 秒后再试"
                lockoutTimer?.invalidate()
                lockoutTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { t in
                    Task { @MainActor in
                        if lockoutSeconds > 0 {
                            lockoutSeconds -= 1
                        } else {
                            t.invalidate()
                            errorText = nil
                        }
                    }
                }
            } else {
                errorText = "解锁密码错误（剩余 \(5 - failedCount) 次尝试）"
            }
        }
    }
}

// MARK: - 3. Legal Document Modal

struct MacLegalDocumentModal: View {
    enum DocKind { case terms, privacy }
    @State var kind: DocKind
    let palette: QPalette
    var showAgreeButton: Bool = false
    var onAgree: (() -> Void)? = nil
    var onClose: () -> Void

    private var doc: QLegalDocs.Document {
        kind == .terms ? QLegalDocs.userAgreement : QLegalDocs.privacyPolicy
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 3) {
                    Text(doc.title)
                        .font(.system(size: 16, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    Text("生效日期：\(doc.effectiveDate) · \(QLegalDocs.operatorName)")
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textTertiary)
                }
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 18))
                        .foregroundStyle(palette.textTertiary)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 14)

            Divider().overlay(palette.borderHairline)

            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text(doc.summary)
                        .font(.system(size: 12.5))
                        .foregroundStyle(palette.textSecondary)
                        .lineSpacing(4)

                    ForEach(doc.sections) { sec in
                        VStack(alignment: .leading, spacing: 5) {
                            Text(sec.heading)
                                .font(.system(size: 13.5, weight: .semibold))
                                .foregroundStyle(palette.textPrimary)
                            ForEach(sec.paragraphs, id: \.self) { p in
                                Text(p)
                                    .font(.system(size: 12.5))
                                    .foregroundStyle(palette.textSecondary)
                                    .lineSpacing(4)
                            }
                        }
                    }
                }
                .padding(20)
            }

            Divider().overlay(palette.borderHairline)

            HStack {
                Button("切换查看\(kind == .terms ? "《隐私保护指引》" : "《软件许可及服务协议》")") {
                    kind = (kind == .terms ? .privacy : .terms)
                }
                .buttonStyle(.plain)
                .font(.system(size: 12.5, weight: .medium))
                .foregroundStyle(palette.accent)

                Spacer()

                if showAgreeButton {
                    Button("我已阅读并同意") {
                        onAgree?()
                        onClose()
                    }
                    .buttonStyle(.borderedProminent)
                } else {
                    Button("我知道了") {
                        onClose()
                    }
                    .buttonStyle(.borderedProminent)
                }
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 12)
        }
        .frame(width: 560, height: 480)
        .background(palette.bgCardSolid)
    }
}

// MARK: - 4. Profile Edit Modal (`ProfileEditModal` 1:1 Port)

enum MacAvatarPresets {
    static let all: [String] = ["", "🚀", "💻", "🎮", "⚡", "🌟", "🦊", "🐱", "🎨"]
}

struct MacProfileEditModal: View {
    @ObservedObject var account: MacAccountStore
    let palette: QPalette
    var onClose: () -> Void

    @State private var editing: Bool = false
    @State private var displayName: String = ""
    @State private var bio: String = ""
    @State private var avatar: String = ""
    @State private var saving: Bool = false
    @State private var errorMsg: String? = nil

    var body: some View {
        let user = account.user
        let effectiveName = displayName.isEmpty ? (user?.display_name ?? user?.username ?? "Q") : displayName
        VStack(spacing: 0) {
            HStack {
                Button(editing ? "返回" : "关闭") {
                    if editing {
                        editing = false
                        errorMsg = nil
                    } else {
                        onClose()
                    }
                }
                .buttonStyle(.bordered)
                .controlSize(.small)

                Spacer()

                Text(editing ? "编辑个人信息" : "个人信息")
                    .font(.system(size: 15, weight: .bold))
                    .foregroundStyle(palette.textPrimary)

                Spacer()

                if editing {
                    Button(saving ? "保存中..." : "保存") {
                        saveProfile()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .disabled(saving || displayName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                } else {
                    Button("编辑资料") {
                        editing = true
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                }
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Divider().overlay(palette.borderHairline)

            VStack(spacing: 16) {
                VStack(spacing: 8) {
                    QUserAvatarView(avatar: editing ? avatar : user?.avatar, displayName: effectiveName, size: 68, showShadow: true)
                    Text(user?.display_name ?? user?.username ?? "用户")
                        .font(.system(size: 17, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    HStack(spacing: 8) {
                        let isAdmin = user?.isAdminAccount ?? false
                        Text(isAdmin ? "管理员" : "个人用户")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(isAdmin ? palette.accent : palette.textSecondary)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 2)
                            .background(isAdmin ? palette.accentSoft : palette.bgSubtle, in: Capsule())
                        Text("已绑定 \(account.devices.count) 台设备")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textSecondary)
                    }
                }
                .padding(.top, 6)

                if !editing {
                    VStack(spacing: 0) {
                        kvRow("昵称", user?.display_name.isEmpty == false ? (user?.display_name ?? "") : (user?.username ?? ""))
                        Divider().overlay(palette.borderHairline)
                        kvRow("账号", user?.email ?? user?.phone ?? user?.username ?? "—")
                        Divider().overlay(palette.borderHairline)
                        kvRow("个性签名", (user?.bio?.isEmpty == false) ? (user?.bio ?? "") : "未设置")
                        Divider().overlay(palette.borderHairline)
                        kvRow("账号角色", (user?.isAdminAccount ?? false) ? "系统管理员" : "标准成员")
                    }
                    .padding(.horizontal, 14)
                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                } else {
                    VStack(alignment: .leading, spacing: 12) {
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Text("头像图标")
                                    .font(.system(size: 12, weight: .medium))
                                    .foregroundStyle(palette.textSecondary)
                                Spacer()
                                Button("上传本地图片...") {
                                    pickAvatarImage()
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.mini)
                            }
                            HStack(spacing: 6) {
                                ForEach(MacAvatarPresets.all, id: \.self) { em in
                                    Button {
                                        avatar = em
                                    } label: {
                                        Text(em.isEmpty ? "首字母" : em)
                                            .font(.system(size: em.isEmpty ? 11.5 : 16))
                                            .padding(.horizontal, em.isEmpty ? 8 : 6)
                                            .frame(height: 30)
                                            .background(avatar == em ? palette.accent : palette.bgSubtle, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                            .foregroundStyle(avatar == em ? .white : palette.textPrimary)
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                        }

                        VStack(alignment: .leading, spacing: 4) {
                            Text("昵称")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(palette.textSecondary)
                            TextField("请输入昵称", text: $displayName)
                                .textFieldStyle(.roundedBorder)
                        }

                        VStack(alignment: .leading, spacing: 4) {
                            Text("个性签名")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(palette.textSecondary)
                            TextField("介绍一下自己（可选）", text: $bio)
                                .textFieldStyle(.roundedBorder)
                        }

                        if let err = errorMsg {
                            Text(err)
                                .font(.system(size: 12))
                                .foregroundStyle(palette.red)
                        }
                    }
                }
            }
            .padding(20)
        }
        .frame(width: 440)
        .background(palette.bgCardSolid)
        .onAppear {
            displayName = user?.display_name.isEmpty == false ? (user?.display_name ?? "") : (user?.username ?? "")
            bio = user?.bio ?? ""
            avatar = user?.avatar ?? ""
        }
    }

    private func kvRow(_ k: String, _ v: String) -> some View {
        HStack {
            Text(k)
                .font(.system(size: 12.5))
                .foregroundStyle(palette.textSecondary)
            Spacer()
            Text(v)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(palette.textPrimary)
                .lineLimit(1)
        }
        .padding(.vertical, 10)
    }

    private func pickAvatarImage() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.png, .jpeg, .heic, .webP]
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url, let img = NSImage(contentsOf: url) else { return }

        // Scale down to 160x160 JPEG data URI so payload fits Hub limits cleanly
        let target = NSSize(width: 160, height: 160)
        guard let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: 160,
            pixelsHigh: 160,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .deviceRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        ) else { return }
        rep.size = target
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        NSGraphicsContext.current?.imageInterpolation = .high
        let s = max(target.width / max(1, img.size.width), target.height / max(1, img.size.height))
        let dw = img.size.width * s
        let dh = img.size.height * s
        img.draw(in: NSRect(x: (160 - dw) * 0.5, y: (160 - dh) * 0.5, width: dw, height: dh), from: .zero, operation: .copy, fraction: 1)
        NSGraphicsContext.restoreGraphicsState()
        if let jpeg = rep.representation(using: .jpeg, properties: [.compressionFactor: 0.82]) {
            avatar = "data:image/jpeg;base64," + jpeg.base64EncodedString()
        }
    }

    private func saveProfile() {
        let cleanName = String(displayName.trimmingCharacters(in: .whitespacesAndNewlines).prefix(32))
        guard !cleanName.isEmpty else { return }
        saving = true
        errorMsg = nil
        Task {
            do {
                try await account.updateProfile(
                    displayName: cleanName,
                    bio: String(bio.trimmingCharacters(in: .whitespacesAndNewlines).prefix(120)),
                    avatar: avatar
                )
                await MainActor.run {
                    saving = false
                    editing = false
                }
            } catch {
                await MainActor.run {
                    saving = false
                    errorMsg = error.localizedDescription
                }
            }
        }
    }
}

// MARK: - 5. Device More Tools Modal (`DeviceMoreToolsModal` 1:1 Port)

struct MacDeviceMoreToolsModal: View {
    let device: AccountDevice
    let isSelf: Bool
    let palette: QPalette
    var onClose: () -> Void
    var onEnterPrivacy: () -> Void
    var onEnterGamepad: () -> Void
    var onLockHost: () -> Void
    var onSendWol: () -> Void
    var onOpenEdit: () -> Void
    var onRemotePower: (_ action: String) -> Void

    @State private var confirmPowerAction: String? = nil

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                ZStack {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(palette.accentSoft)
                        .frame(width: 34, height: 34)
                    Image(systemName: "sparkles")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(palette.accent)
                }
                VStack(alignment: .leading, spacing: 1) {
                    Text("更多功能")
                        .font(.system(size: 15.5, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    Text("\(device.displayLabel) · \(device.online ? "在线" : "离线")")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.textSecondary)
                }
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 18))
                        .foregroundStyle(palette.textTertiary)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Divider().overlay(palette.borderHairline)

            VStack(alignment: .leading, spacing: 12) {
                Text("连接模式")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(palette.textSecondary)

                LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 10) {
                    toolTile(
                        title: "隐私黑屏",
                        desc: "远端黑屏静音防旁观",
                        symbol: "eye.slash.fill",
                        tint: palette.indigo,
                        bg: palette.indigoSoft,
                        disabled: !device.online || isSelf
                    ) {
                        onClose()
                        onEnterPrivacy()
                    }

                    toolTile(
                        title: "手柄模式",
                        desc: "手柄与语音透传",
                        symbol: "gamecontroller.fill",
                        tint: palette.purple,
                        bg: palette.purpleSoft,
                        disabled: !device.online || isSelf
                    ) {
                        onClose()
                        onEnterGamepad()
                    }
                }

                Text("电源与安全")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(palette.textSecondary)
                    .padding(.top, 4)

                LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 10) {
                    toolTile(
                        title: "远程锁屏",
                        desc: "立即锁定远端屏幕",
                        symbol: "lock.fill",
                        tint: palette.orange,
                        bg: palette.orangeSoft,
                        disabled: !device.online || isSelf
                    ) {
                        onClose()
                        onLockHost()
                    }

                    toolTile(
                        title: "远程唤醒 (WoL)",
                        desc: (device.mac_address?.isEmpty == false) ? "唤醒 \(device.mac_address!)" : "先配置 MAC 地址",
                        symbol: "bolt.fill",
                        tint: palette.green,
                        bg: palette.greenSoft,
                        disabled: false
                    ) {
                        onClose()
                        if let mac = device.mac_address, !mac.isEmpty {
                            onSendWol()
                        } else {
                            onOpenEdit()
                        }
                    }

                    if !isSelf {
                        toolTile(
                            title: "重启",
                            desc: "远程重启该设备",
                            symbol: "arrow.counterclockwise",
                            tint: palette.orange,
                            bg: palette.orangeSoft,
                            disabled: !device.online
                        ) {
                            confirmPowerAction = "reboot"
                        }

                        toolTile(
                            title: "关机",
                            desc: "远程关闭该设备",
                            symbol: "power",
                            tint: palette.red,
                            bg: palette.redSoft,
                            disabled: !device.online
                        ) {
                            confirmPowerAction = "shutdown"
                        }
                    }
                }

                if let pending = confirmPowerAction {
                    HStack(spacing: 10) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .foregroundStyle(palette.red)
                        Text("确认远程\(pending == "reboot" ? "重启" : "关机")「\(device.displayLabel)」吗？请确保重要文件已保存。")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textPrimary)
                        Spacer()
                        Button("取消") { confirmPowerAction = nil }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        Button("确认\(pending == "reboot" ? "重启" : "关机")", role: .destructive) {
                            let act = pending
                            confirmPowerAction = nil
                            onClose()
                            onRemotePower(act)
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(palette.red)
                        .controlSize(.small)
                    }
                    .padding(10)
                    .background(palette.redSoft, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                }
            }
            .padding(18)
        }
        .frame(width: 440)
        .background(palette.bgCardSolid)
    }

    private func toolTile(
        title: String,
        desc: String,
        symbol: String,
        tint: Color,
        bg: Color,
        disabled: Bool,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 11) {
                ZStack {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(bg)
                        .frame(width: 36, height: 36)
                    Image(systemName: symbol)
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(tint)
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(title == "关机" ? palette.red : palette.textPrimary)
                    Text(desc)
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textSecondary)
                        .lineLimit(1)
                }
                Spacer()
            }
            .padding(11)
            .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(palette.borderHairline, lineWidth: 1))
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .opacity(disabled ? 0.45 : 1.0)
    }
}

// MARK: - 6. Port Forward Modal (`PortForwardModal` + Live `QlinkBridge.startPortForward/stopPortForward`)

struct MacPortForwardModal: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var account: MacAccountStore
    let device: AccountDevice
    let palette: QPalette
    var onClose: () -> Void
    @State private var viewToolsReceipt: ToolRequestReceipt

    init(bridge: QlinkBridge, account: MacAccountStore, device: AccountDevice, palette: QPalette, onClose: @escaping () -> Void) {
        self.bridge = bridge
        self.account = account
        self.device = device
        self.palette = palette
        self.onClose = onClose
        self._viewToolsReceipt = State(initialValue: bridge.captureToolsRequestReceipt())
    }

    @State private var localPortDraft: String = "18080"
    @State private var remoteHostDraft: String = "127.0.0.1"
    @State private var remotePortDraft: String = "8080"
    @State private var forceRelayForward: Bool = false
    @State private var starting: Bool = false
    @State private var errorText: String? = nil

    var body: some View {
        let currentOwner = bridge.isToolsRequestCurrent(viewToolsReceipt)
        let savedSpecs = currentOwner ? (account.portForwardSpecs[device.device_id] ?? []) : []
        let scopedForwards = currentOwner ? bridge.portForwards : []
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                ZStack {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(palette.accentSoft)
                        .frame(width: 34, height: 34)
                    Image(systemName: "network")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(palette.accent)
                }
                VStack(alignment: .leading, spacing: 1) {
                    Text("端口映射")
                        .font(.system(size: 15.5, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    Text("\(device.displayLabel) · QUIC 加密转发")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.textSecondary)
                }
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 18))
                        .foregroundStyle(palette.textTertiary)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Divider().overlay(palette.borderHairline)

            VStack(alignment: .leading, spacing: 14) {
                VStack(alignment: .leading, spacing: 8) {
                    Text("新建隧道映射规则")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(palette.textSecondary)

                    HStack(spacing: 8) {
                        VStack(alignment: .leading, spacing: 3) {
                            Text("本地端口").font(.system(size: 11)).foregroundStyle(palette.textTertiary)
                            TextField("18080", text: $localPortDraft)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13, design: .monospaced))
                                .frame(width: 86)
                        }
                        VStack(alignment: .leading, spacing: 3) {
                            Text("目标地址").font(.system(size: 11)).foregroundStyle(palette.textTertiary)
                            TextField("127.0.0.1", text: $remoteHostDraft)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13, design: .monospaced))
                        }
                        VStack(alignment: .leading, spacing: 3) {
                            Text("目标端口").font(.system(size: 11)).foregroundStyle(palette.textTertiary)
                            TextField("8080", text: $remotePortDraft)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13, design: .monospaced))
                                .frame(width: 86)
                        }
                    }

                    HStack {
                        Toggle("强制经中继服务器转发", isOn: $forceRelayForward)
                            .toggleStyle(.checkbox)
                            .font(.system(size: 12.5))
                        Spacer()
                        Button {
                            startForward()
                        } label: {
                            HStack(spacing: 5) {
                                if starting {
                                    ProgressView().controlSize(.small)
                                } else {
                                    Image(systemName: "play.fill").font(.system(size: 11))
                                }
                                Text(starting ? "启动中..." : "启动映射")
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(starting || !device.online)
                    }

                    if let err = errorText {
                        Text(err)
                            .font(.system(size: 12))
                            .foregroundStyle(palette.red)
                    }
                }
                .padding(12)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))

                // Active running forwards
                VStack(alignment: .leading, spacing: 8) {
                    Text("已运行隧道 (\(scopedForwards.count))")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(palette.textSecondary)

                    if scopedForwards.isEmpty {
                        Text(device.online ? "当前无活动端口映射，点击「启动映射」实时打通本地端口" : "目标设备离线，无法启动实时端口映射")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textTertiary)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 14)
                            .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    } else {
                        ScrollView {
                            VStack(spacing: 6) {
                                ForEach(scopedForwards) { entry in
                                    HStack(spacing: 10) {
                                        Circle()
                                            .fill(palette.green)
                                            .frame(width: 8, height: 8)
                                        VStack(alignment: .leading, spacing: 2) {
                                            Text("127.0.0.1:\(entry.localPort)  →  \(entry.remoteHost):\(entry.remotePort)")
                                                .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                                                .foregroundStyle(palette.textPrimary)
                                            if !entry.summary.isEmpty {
                                                Text(entry.summary)
                                                    .font(.system(size: 11))
                                                    .foregroundStyle(palette.textTertiary)
                                                    .lineLimit(1)
                                            }
                                        }
                                        Spacer()
                                        Button("复制地址") {
                                            NSPasteboard.general.clearContents()
                                            NSPasteboard.general.setString("127.0.0.1:\(entry.localPort)", forType: .string)
                                            account.showToast("已复制本地监听地址 127.0.0.1:\(entry.localPort)")
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.mini)

                                        Button("停止", role: .destructive) {
                                            if bridge.stopPortForward(entry) {
                                                account.showToast("已停止端口 :\(entry.localPort) 映射")
                                            }
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.mini)
                                        .disabled(entry.toolsGeneration == nil)
                                    }
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 8)
                                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                }
                            }
                        }
                        .frame(maxHeight: 160)
                    }
                }

                // Saved preset rules
                if !savedSpecs.isEmpty {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("预设映射规则")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(palette.textSecondary)
                        ForEach(savedSpecs, id: \.self) { spec in
                            HStack {
                                Text(spec)
                                    .font(.system(size: 12, design: .monospaced))
                                    .foregroundStyle(palette.textPrimary)
                                Spacer()
                                Button("填入并启动") {
                                    let check = qValidateForwardSpec(spec)
                                    if check.ok {
                                        localPortDraft = "\(check.localPort)"
                                        remoteHostDraft = check.remoteHost
                                        remotePortDraft = "\(check.remotePort)"
                                        startForward()
                                    }
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.mini)
                                .disabled(starting || !device.online)

                                Button {
                                    let next = savedSpecs.filter { $0 != spec }
                                    account.savePortForwardSpecs(for: device.device_id, specs: next)
                                } label: {
                                    Image(systemName: "trash")
                                        .font(.system(size: 11.5))
                                        .foregroundStyle(palette.textTertiary)
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                }
            }
            .padding(18)

            Divider().overlay(palette.borderHairline)

            HStack {
                Spacer()
                Button("完成") { onClose() }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 12)
        }
        .frame(width: 490)
        .background(palette.bgCardSolid)
        .onAppear {
            forceRelayForward = account.effectiveForcePureRelay
        }
    }

    private func startForward() {
        let raw = "\(localPortDraft.trimmingCharacters(in: .whitespaces)):\(remoteHostDraft.trimmingCharacters(in: .whitespaces)):\(remotePortDraft.trimmingCharacters(in: .whitespaces))"
        let check = qValidateForwardSpec(raw)
        guard check.ok else {
            errorText = check.error
            return
        }
        errorText = nil
        starting = true
        let hubWs = HubAccountClient.httpToWs(account.hubHttp)
        let targetId = device.device_id
        let relay = (account.hubHealth?.allow_pure_relay ?? account.allowPureRelayFromHub) && (forceRelayForward || account.forcePureRelay)
        let toolsReceipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        guard bridge.isToolsRequestCurrent(toolsReceipt) else { starting = false; return }
        Task {
            do {
                let entry = try await bridge.startPortForward(
                    hubUrl: hubWs,
                    targetId: targetId,
                    localPort: check.localPort,
                    remoteHost: check.remoteHost,
                    remotePort: check.remotePort,
                    forceRelay: relay, receipt: toolsReceipt
                )
                await MainActor.run {
                    guard bridge.isToolsRequestCurrent(toolsReceipt) else { return }
                    starting = false
                    var specs = account.portForwardSpecs[targetId] ?? []
                    if !specs.contains(check.spec) {
                        specs.append(check.spec)
                        account.savePortForwardSpecs(for: targetId, specs: specs)
                    }
                    account.showToast("端口映射已启动：127.0.0.1:\(entry.localPort)")
                }
            } catch {
                await MainActor.run {
                    guard bridge.isToolsRequestCurrent(toolsReceipt) else { return }
                    starting = false
                    errorText = error.localizedDescription
                }
            }
        }
    }
}

// MARK: - 7. Quick Launch Modal (2-Tab: 电脑桌面应用 + 高级快捷方式 7 项)

struct MacQuickLaunchModal: View {
    let installedApps: [InstalledDesktopApp]
    let existingTargets: Set<String>
    let palette: QPalette
    var onAddMany: ([MacQuickLaunchItem]) -> Void
    var onClose: () -> Void

    enum Tab { case apps, presets }
    struct PresetDef: Identifiable {
        let kind: String
        let label: String
        let desc: String
        let needParam: String?
        let symbol: String
        var id: String { kind }
    }

    private let presetDefs: [PresetDef] = [
        PresetDef(kind: "privacy", label: "隐私黑屏", desc: "远端黑屏静音防旁观", needParam: nil, symbol: "eye.slash.fill"),
        PresetDef(kind: "view_only", label: "仅观看", desc: "只看不控，避免误触键鼠", needParam: nil, symbol: "eye.fill"),
        PresetDef(kind: "gamepad", label: "手柄模式", desc: "透传手柄与语音麦克风", needParam: nil, symbol: "gamecontroller.fill"),
        PresetDef(kind: "shell", label: "远程终端", desc: "直达指定名称的终端会话", needParam: "会话名（如 main / dev）", symbol: "terminal.fill"),
        PresetDef(kind: "files", label: "远端目录", desc: "一键打开远端常用文件夹", needParam: "远端目录（如 DESKTOP）", symbol: "folder.fill"),
        PresetDef(kind: "forward", label: "端口映射", desc: "连接时自动建立端口转发", needParam: "规则（如 18080:127.0.0.1:8080）", symbol: "network"),
        PresetDef(kind: "desktop", label: "标准桌面", desc: "使用当前画质直接进入桌面", needParam: nil, symbol: "play.fill"),
    ]

    private let fallbackApps: [InstalledDesktopApp] = [
        InstalledDesktopApp(name: "Google Chrome", target: "chrome.exe", icon: nil),
        InstalledDesktopApp(name: "Visual Studio Code", target: "Code.exe", icon: nil),
        InstalledDesktopApp(name: "Microsoft Edge", target: "msedge.exe", icon: nil),
        InstalledDesktopApp(name: "微信", target: "WeChat.exe", icon: nil),
        InstalledDesktopApp(name: "任务管理器", target: "taskmgr.exe", icon: nil),
        InstalledDesktopApp(name: "终端 Terminal", target: "wt.exe", icon: nil),
    ]

    @State private var tab: Tab = .apps
    @State private var search: String = ""
    @State private var selectedTargets: Set<String> = []
    @State private var selectedKind: String = "privacy"
    @State private var presetName: String = "隐私黑屏"
    @State private var presetParam: String = ""
    @State private var errorMsg: String? = nil

    private var catalog: [InstalledDesktopApp] {
        installedApps.isEmpty ? fallbackApps : installedApps
    }

    private var filteredApps: [InstalledDesktopApp] {
        let q = search.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !q.isEmpty else { return catalog }
        return catalog.filter { $0.name.lowercased().contains(q) || $0.target.lowercased().contains(q) }
    }

    private var activePreset: PresetDef {
        presetDefs.first(where: { $0.kind == selectedKind }) ?? presetDefs[0]
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Button("取消") { onClose() }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                Spacer()
                Text("添加快捷启动")
                    .font(.system(size: 15, weight: .bold))
                    .foregroundStyle(palette.textPrimary)
                Spacer()
                if tab == .apps {
                    Button("添加\(selectedTargets.isEmpty ? "" : " (\(selectedTargets.count))")") {
                        let picked = catalog.filter { selectedTargets.contains($0.target) }
                        let items = picked.map { app in
                            MacQuickLaunchItem(
                                id: "app_\(UUID().uuidString.prefix(8))",
                                kind: "app",
                                name: String(app.name.prefix(32)),
                                param: app.target,
                                icon: app.icon
                            )
                        }
                        onAddMany(items)
                        onClose()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .disabled(selectedTargets.isEmpty)
                } else {
                    Button("添加") {
                        let cleanParam = presetParam.trimmingCharacters(in: .whitespacesAndNewlines)
                        if selectedKind == "forward" {
                            let check = qValidateForwardSpec(cleanParam)
                            if !check.ok {
                                errorMsg = check.error
                                return
                            }
                        }
                        let cleanName = presetName.trimmingCharacters(in: .whitespacesAndNewlines)
                        let item = MacQuickLaunchItem(
                            id: "ql_\(UUID().uuidString.prefix(8))",
                            kind: selectedKind,
                            name: String((cleanName.isEmpty ? activePreset.label : cleanName).prefix(24)),
                            param: cleanParam,
                            icon: nil
                        )
                        onAddMany([item])
                        onClose()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                }
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Divider().overlay(palette.borderHairline)

            VStack(spacing: 12) {
                Picker("", selection: $tab) {
                    Text("电脑桌面应用").tag(Tab.apps)
                    Text("高级快捷方式").tag(Tab.presets)
                }
                .pickerStyle(.segmented)

                if tab == .apps {
                    HStack(spacing: 6) {
                        Image(systemName: "magnifyingglass")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textTertiary)
                        TextField("查找应用", text: $search)
                            .textFieldStyle(.plain)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 7)
                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 9, style: .continuous))

                    ScrollView {
                        LazyVStack(spacing: 0) {
                            if filteredApps.isEmpty {
                                Text("未找到匹配的桌面应用")
                                    .font(.system(size: 12.5))
                                    .foregroundStyle(palette.textTertiary)
                                    .padding(.vertical, 32)
                            } else {
                                ForEach(filteredApps) { app in
                                    let already = existingTargets.contains(app.target)
                                    let checked = selectedTargets.contains(app.target) || already
                                    Button {
                                        guard !already else { return }
                                        if selectedTargets.contains(app.target) {
                                            selectedTargets.remove(app.target)
                                        } else {
                                            selectedTargets.insert(app.target)
                                        }
                                    } label: {
                                        HStack(spacing: 11) {
                                            Image(systemName: checked ? "checkmark.circle.fill" : "circle")
                                                .font(.system(size: 16))
                                                .foregroundStyle(checked ? palette.accent : palette.textTertiary)

                                            if let b64 = app.icon, let img = qDecodeDataUriImage(b64) {
                                                Image(nsImage: img)
                                                    .resizable()
                                                    .aspectRatio(contentMode: .fit)
                                                    .frame(width: 26, height: 26)
                                                    .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
                                            } else {
                                                ZStack {
                                                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                                                        .fill(palette.accentSoft)
                                                        .frame(width: 26, height: 26)
                                                    Text(String(app.name.prefix(1)).uppercased())
                                                        .font(.system(size: 12, weight: .bold))
                                                        .foregroundStyle(palette.accent)
                                                }
                                            }

                                            VStack(alignment: .leading, spacing: 1) {
                                                Text(app.name)
                                                    .font(.system(size: 13.5, weight: .medium))
                                                    .foregroundStyle(palette.textPrimary)
                                                Text(app.target)
                                                    .font(.system(size: 11, design: .monospaced))
                                                    .foregroundStyle(palette.textTertiary)
                                                    .lineLimit(1)
                                            }
                                            Spacer()
                                            if already {
                                                Text("已添加")
                                                    .font(.system(size: 11))
                                                    .foregroundStyle(palette.textTertiary)
                                            }
                                        }
                                        .padding(.horizontal, 12)
                                        .padding(.vertical, 9)
                                        .contentShape(Rectangle())
                                    }
                                    .buttonStyle(.plain)
                                    .opacity(already ? 0.55 : 1.0)
                                    Divider().overlay(palette.borderHairline)
                                }
                            }
                        }
                    }
                    .frame(height: 290)
                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                } else {
                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 8) {
                        ForEach(presetDefs) { def in
                            let isSelected = (selectedKind == def.kind)
                            Button {
                                selectedKind = def.kind
                                presetName = def.label
                                presetParam = ""
                                errorMsg = nil
                            } label: {
                                HStack(spacing: 10) {
                                    Image(systemName: def.symbol)
                                        .font(.system(size: 14, weight: .semibold))
                                        .foregroundStyle(isSelected ? .white : palette.accent)
                                        .frame(width: 28, height: 28)
                                        .background(isSelected ? palette.accent : palette.accentSoft, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(def.label)
                                            .font(.system(size: 13, weight: .semibold))
                                            .foregroundStyle(palette.textPrimary)
                                        Text(def.desc)
                                            .font(.system(size: 11))
                                            .foregroundStyle(palette.textSecondary)
                                            .lineLimit(1)
                                    }
                                    Spacer()
                                }
                                .padding(9)
                                .background(isSelected ? palette.accentSoft : palette.bgSubtle, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 11, style: .continuous)
                                        .strokeBorder(isSelected ? palette.accent : palette.borderHairline, lineWidth: 1)
                                )
                            }
                            .buttonStyle(.plain)
                        }
                    }

                    VStack(alignment: .leading, spacing: 8) {
                        VStack(alignment: .leading, spacing: 3) {
                            Text("快捷名称").font(.system(size: 11.5)).foregroundStyle(palette.textSecondary)
                            TextField("输入名称", text: $presetName).textFieldStyle(.roundedBorder)
                        }
                        if let placeholder = activePreset.needParam {
                            VStack(alignment: .leading, spacing: 3) {
                                Text("启动参数").font(.system(size: 11.5)).foregroundStyle(palette.textSecondary)
                                TextField(placeholder, text: $presetParam)
                                    .textFieldStyle(.roundedBorder)
                                    .font(.system(size: 12.5, design: .monospaced))
                            }
                        }
                        if let err = errorMsg {
                            Text(err).font(.system(size: 12)).foregroundStyle(palette.red)
                        }
                    }
                }
            }
            .padding(18)
        }
        .frame(width: 520)
        .background(palette.bgCardSolid)
    }
}

// MARK: - 8. Device Info Inspector Modal (`DeviceInfoModal` + Keychain Windows Auto-Unlock)

struct MacDeviceInfoModal: View {
    let device: AccountDevice
    let isSelf: Bool
    let palette: QPalette
    var onClose: () -> Void
    var onOpenDetail: (() -> Void)? = nil
    var onFileTransfer: (() -> Void)? = nil
    var onEdit: (() -> Void)? = nil
    var onRemove: (() async -> Void)? = nil
    var onToast: (String) -> Void

    @State private var confirmRemove: Bool = false
    @State private var removing: Bool = false
    @State private var unlockPassword: String = ""
    @State private var hasSavedUnlock: Bool = false
    @State private var showUnlockPw: Bool = false

    private var isMobile: Bool { qIsMobileOs(device.os_name) }
    private var isWindowsPc: Bool { qIsWindowsOs(device.os_name) }

    var body: some View {
        let hw = device.hardware
        let emptyLabel = isMobile ? "暂未上报" : "等待上报"
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                QOsTileIcon(osName: device.os_name, online: device.online, size: 34)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(device.displayLabel)
                            .font(.system(size: 15.5, weight: .bold))
                            .foregroundStyle(palette.textPrimary)
                        if isSelf {
                            Text("本机")
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(palette.accent)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 1.5)
                                .background(palette.accentSoft, in: Capsule())
                        }
                    }
                    Text(device.online ? "当前在线" : "当前离线")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.textSecondary)
                }
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 18))
                        .foregroundStyle(palette.textTertiary)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Divider().overlay(palette.borderHairline)

            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    VStack(spacing: 0) {
                        infoKv("设备编号", value: device.formattedShortId, mono: true, copyValue: device.short_id ?? device.device_id)
                        Divider().overlay(palette.borderHairline)
                        infoKv(isMobile ? "系统" : "操作系统", value: hw?.os_version ?? device.os_name)
                        Divider().overlay(palette.borderHairline)
                        infoKv(isMobile ? "芯片" : "处理器", value: hw?.cpu ?? emptyLabel)
                        Divider().overlay(palette.borderHairline)
                        infoKv(isMobile ? "机型" : "显卡", value: hw?.gpu ?? emptyLabel)
                        Divider().overlay(palette.borderHairline)
                        infoKv("内存", value: hw?.ram_gb.map { "\($0) GB" } ?? "—")
                        Divider().overlay(palette.borderHairline)
                        infoKv(isMobile ? "屏幕" : "显示器", value: hw?.screen ?? "—")
                        Divider().overlay(palette.borderHairline)
                        infoKv("局域网 IP", value: hw?.lan_ip ?? "—", mono: true)
                        if !isMobile, let mac = device.mac_address, !mac.isEmpty {
                            Divider().overlay(palette.borderHairline)
                            infoKv("MAC 地址", value: mac, mono: true)
                        }
                    }
                    .padding(.horizontal, 12)
                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))

                    if isWindowsPc {
                        VStack(alignment: .leading, spacing: 10) {
                            HStack(spacing: 6) {
                                Image(systemName: "lock.fill")
                                    .font(.system(size: 13))
                                    .foregroundStyle(palette.accent)
                                Text("自动解锁被控端 (Windows)")
                                    .font(.system(size: 13.5, weight: .semibold))
                                    .foregroundStyle(palette.textPrimary)
                                Text(hasSavedUnlock ? "已保存凭据" : "未设置")
                                    .font(.system(size: 11, weight: .semibold))
                                    .foregroundStyle(hasSavedUnlock ? palette.greenText : palette.textTertiary)
                                    .padding(.horizontal, 7)
                                    .padding(.vertical, 2)
                                    .background(hasSavedUnlock ? palette.greenSoft : palette.bgCard, in: Capsule())
                                Spacer()
                            }

                            Text("安全保存在本机 macOS 钥匙串（Keychain），仅在远控 Windows 锁屏时自动下发当前登录用户的解锁密码。")
                                .font(.system(size: 11.5))
                                .foregroundStyle(palette.textSecondary)

                            HStack(spacing: 6) {
                                Group {
                                    if showUnlockPw {
                                        TextField(hasSavedUnlock ? "已保存密码，输入新密码可覆盖" : "输入 Windows 登录密码", text: $unlockPassword)
                                    } else {
                                        SecureField(hasSavedUnlock ? "已保存密码，输入新密码可覆盖" : "输入 Windows 登录密码", text: $unlockPassword)
                                    }
                                }
                                .textFieldStyle(.roundedBorder)

                                Button {
                                    showUnlockPw.toggle()
                                } label: {
                                    Image(systemName: showUnlockPw ? "eye" : "eye.slash")
                                        .foregroundStyle(palette.textSecondary)
                                }
                                .buttonStyle(.plain)

                                Button("保存") {
                                    guard !unlockPassword.isEmpty else {
                                        onToast("请输入 Windows 登录密码")
                                        return
                                    }
                                    let wasSaved = hasSavedUnlock
                                    if MacSystemServices.shared.saveUnlockCredential(
                                        deviceId: device.device_id,
                                        username: "",
                                        password: unlockPassword
                                    ) {
                                        if !wasSaved {
                                            MacSystemServices.shared.setAutoUnlockEnabled(true, deviceId: device.device_id)
                                        }
                                        hasSavedUnlock = true
                                        unlockPassword = ""
                                        onToast("已安全保存至 macOS 钥匙串")
                                    } else {
                                        onToast("保存钥匙串凭据失败")
                                    }
                                }
                                .buttonStyle(.borderedProminent)
                                .controlSize(.small)
                                .disabled(unlockPassword.isEmpty)
                            }

                            if hasSavedUnlock {
                                HStack {
                                    Spacer()
                                    Button("清除已保存凭据") {
                                        _ = MacSystemServices.shared.deleteUnlockCredential(deviceId: device.device_id)
                                        hasSavedUnlock = false
                                        unlockPassword = ""
                                        onToast("已清除钥匙串中的解锁凭据")
                                    }
                                    .buttonStyle(.plain)
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(palette.red)
                                }
                            }
                        }
                        .padding(12)
                        .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                }
                .padding(18)
            }
            .frame(maxHeight: 420)

            Divider().overlay(palette.borderHairline)

            HStack(spacing: 8) {
                if !isSelf, let onRemove {
                    if confirmRemove {
                        Button(removing ? "移除中..." : "确认移除", role: .destructive) {
                            removing = true
                            Task {
                                await onRemove()
                                await MainActor.run {
                                    removing = false
                                    onClose()
                                }
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(palette.red)
                        .controlSize(.small)
                        .disabled(removing)

                        Button("取消") { confirmRemove = false }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                    } else {
                        Button("移除设备", role: .destructive) {
                            confirmRemove = true
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }

                Spacer()

                if let onEdit {
                    Button("编辑") {
                        onClose()
                        onEdit()
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
                if let onFileTransfer {
                    Button("文件传输") {
                        onClose()
                        onFileTransfer()
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
                if let onOpenDetail {
                    Button("打开设备主页") {
                        onClose()
                        onOpenDetail()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                } else {
                    Button("关闭") { onClose() }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                }
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 12)
        }
        .frame(width: 440)
        .background(palette.bgCardSolid)
        .onAppear {
            hasSavedUnlock = MacSystemServices.shared.hasUnlockCredential(deviceId: device.device_id)
        }
    }

    private func infoKv(_ label: String, value: String, mono: Bool = false, copyValue: String? = nil) -> some View {
        HStack {
            Text(label)
                .font(.system(size: 12.5))
                .foregroundStyle(palette.textSecondary)
            Spacer()
            HStack(spacing: 6) {
                Text(value)
                    .font(mono ? .system(size: 12.5, design: .monospaced) : .system(size: 12.5, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
                    .lineLimit(1)
                if let copyValue {
                    Button {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(copyValue, forType: .string)
                        onToast("已复制设备编号")
                    } label: {
                        Image(systemName: "doc.on.doc")
                            .font(.system(size: 11.5))
                            .foregroundStyle(palette.textSecondary)
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .padding(.vertical, 9)
    }
}

// MARK: - 9. Device Edit Modal (`DeviceEditModal`: Alias, MAC, Confirm Remove)

struct MacDeviceEditModal: View {
    let device: AccountDevice
    let isSelf: Bool
    let palette: QPalette
    var onSave: (_ alias: String, _ macAddress: String?) async -> Void
    var onRemove: (() async -> Void)? = nil
    var onClose: () -> Void
    var onToast: (String) -> Void

    @State private var aliasDraft: String = ""
    @State private var macDraft: String = ""
    @State private var saving: Bool = false
    @State private var confirmRemove: Bool = false
    @State private var removing: Bool = false
    @State private var errorMsg: String? = nil

    private var isMobile: Bool { qIsMobileOs(device.os_name) }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                QOsTileIcon(osName: device.os_name, online: device.online, size: 30)
                VStack(alignment: .leading, spacing: 1) {
                    Text("设备信息管理")
                        .font(.system(size: 15, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    Text("ID \(device.formattedShortId)")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(palette.textSecondary)
                }
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 18))
                        .foregroundStyle(palette.textTertiary)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Divider().overlay(palette.borderHairline)

            VStack(alignment: .leading, spacing: 12) {
                VStack(alignment: .leading, spacing: 4) {
                    Text("设备备注名称")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(palette.textSecondary)
                    TextField("输入设备备注名", text: $aliasDraft)
                        .textFieldStyle(.roundedBorder)
                }

                if !isMobile {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("网卡 MAC 地址（用于远程唤醒 WoL）")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(palette.textSecondary)
                        TextField("AA:BB:CC:DD:EE:FF", text: $macDraft)
                            .textFieldStyle(.roundedBorder)
                            .font(.system(size: 13, design: .monospaced))
                    }
                }

                if let err = errorMsg {
                    Text(err).font(.system(size: 12)).foregroundStyle(palette.red)
                }
            }
            .padding(18)

            Divider().overlay(palette.borderHairline)

            HStack {
                if !isSelf, let onRemove {
                    if confirmRemove {
                        Button(removing ? "移除中..." : "确认移除？", role: .destructive) {
                            removing = true
                            Task {
                                await onRemove()
                                await MainActor.run {
                                    removing = false
                                    onClose()
                                }
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(palette.red)
                        .controlSize(.small)
                        .disabled(removing)

                        Button("取消") { confirmRemove = false }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                    } else {
                        Button("移除设备", role: .destructive) {
                            confirmRemove = true
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }

                Spacer()

                Button("取消") { onClose() }
                    .buttonStyle(.bordered)
                    .controlSize(.small)

                Button(saving ? "保存中..." : "保存") {
                    saveChanges()
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(saving)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 12)
        }
        .frame(width: 400)
        .background(palette.bgCardSolid)
        .onAppear {
            aliasDraft = device.alias.isEmpty ? device.hostname : device.alias
            macDraft = device.mac_address ?? ""
        }
    }

    private func saveChanges() {
        var nextMac: String? = nil
        if !isMobile {
            let check = qValidateMacAddress(macDraft)
            if !check.ok {
                errorMsg = check.error
                onToast(check.error ?? "MAC 格式无效")
                return
            }
            nextMac = check.value
        }
        errorMsg = nil
        saving = true
        let cleanAlias = String(aliasDraft.trimmingCharacters(in: .whitespacesAndNewlines).prefix(40))
        Task {
            await onSave(cleanAlias, nextMac)
            await MainActor.run {
                saving = false
                onClose()
            }
        }
    }
}

// MARK: - 10. Add Favorite Modal (2-Tab) + Empty Favorites Vector Illustration

struct MacEmptyFavoritesIllustration: View {
    let palette: QPalette

    var body: some View {
        ZStack {
            Canvas { ctx, size in
                let w = size.width
                let h = size.height
                // Back flap
                var back = Path()
                back.move(to: CGPoint(x: w * 0.19, y: h * 0.37))
                back.addLine(to: CGPoint(x: w * 0.28, y: h * 0.18))
                back.addLine(to: CGPoint(x: w * 0.65, y: h * 0.14))
                back.addLine(to: CGPoint(x: w * 0.54, y: h * 0.30))
                back.closeSubpath()
                ctx.fill(back, with: .color(Color(hex: 0xB7D9FF)))

                // Right wing
                var wing = Path()
                wing.move(to: CGPoint(x: w * 0.81, y: h * 0.37))
                wing.addLine(to: CGPoint(x: w * 0.90, y: h * 0.50))
                wing.addLine(to: CGPoint(x: w * 0.81, y: h * 0.54))
                wing.closeSubpath()
                ctx.fill(wing, with: .color(Color(hex: 0xA2CEFF)))

                // Box body
                let boxRect = CGRect(x: w * 0.19, y: h * 0.37, width: w * 0.62, height: h * 0.49)
                let boxPath = Path(roundedRect: boxRect, cornerRadius: 6)
                ctx.fill(boxPath, with: .color(palette.isDark ? Color(hex: 0x3B82F6, alpha: 0.35) : Color(hex: 0xC2E0FF)))
            }
            .frame(width: 96, height: 86)

            Image(systemName: "star.fill")
                .font(.system(size: 20, weight: .bold))
                .foregroundStyle(.white)
                .offset(y: 9)
        }
        .frame(width: 96, height: 86)
    }
}

struct MacAddFavoriteModal: View {
    @ObservedObject var account: MacAccountStore
    let palette: QPalette
    var onClose: () -> Void

    enum Tab { case partner, account }

    @State private var tab: Tab = .partner
    @State private var partnerId: String = ""
    @State private var partnerAlias: String = ""
    @State private var partnerNote: String = ""

    private var desktopDevices: [AccountDevice] {
        account.devices.filter { !qIsMobileOs($0.os_name) }
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "star.fill")
                    .foregroundStyle(palette.accent)
                Text("添加收藏设备")
                    .font(.system(size: 15, weight: .bold))
                    .foregroundStyle(palette.textPrimary)
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 18))
                        .foregroundStyle(palette.textTertiary)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 14)

            Divider().overlay(palette.borderHairline)

            VStack(spacing: 14) {
                Picker("", selection: $tab) {
                    Text("添加伙伴设备").tag(Tab.partner)
                    Text("从我的设备选择").tag(Tab.account)
                }
                .pickerStyle(.segmented)

                if tab == .partner {
                    VStack(alignment: .leading, spacing: 10) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("伙伴设备 ID").font(.system(size: 12)).foregroundStyle(palette.textSecondary)
                            TextField("9 位设备 ID 或 QL-...", text: $partnerId)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13, design: .monospaced))
                        }
                        VStack(alignment: .leading, spacing: 4) {
                            Text("备注名称").font(.system(size: 12)).foregroundStyle(palette.textSecondary)
                            TextField("例如：公司办公电脑 / 同事笔记本", text: $partnerAlias)
                                .textFieldStyle(.roundedBorder)
                        }
                        VStack(alignment: .leading, spacing: 4) {
                            Text("备注说明（可选）").font(.system(size: 12)).foregroundStyle(palette.textSecondary)
                            TextField("用途或位置说明", text: $partnerNote)
                                .textFieldStyle(.roundedBorder)
                        }
                    }
                } else {
                    if desktopDevices.isEmpty {
                        Text("当前账号下暂无已绑定桌面设备")
                            .font(.system(size: 12.5))
                            .foregroundStyle(palette.textTertiary)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 32)
                    } else {
                        ScrollView {
                            VStack(spacing: 6) {
                                ForEach(desktopDevices) { d in
                                    HStack(spacing: 10) {
                                        QOsTileIcon(osName: d.os_name, online: d.online, size: 28)
                                        VStack(alignment: .leading, spacing: 1) {
                                            Text(d.displayLabel)
                                                .font(.system(size: 13.5, weight: .medium))
                                                .foregroundStyle(palette.textPrimary)
                                            Text(d.formattedShortId)
                                                .font(.system(size: 11.5, design: .monospaced))
                                                .foregroundStyle(palette.textTertiary)
                                        }
                                        Spacer()
                                        Button {
                                            Task { await account.toggleFavorite(device: d) }
                                        } label: {
                                            HStack(spacing: 4) {
                                                Image(systemName: (d.is_favorite == true) ? "star.fill" : "star")
                                                    .foregroundStyle((d.is_favorite == true) ? Color(hex: 0xF59E0B) : palette.textSecondary)
                                                Text((d.is_favorite == true) ? "已收藏" : "收藏")
                                            }
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.small)
                                    }
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 8)
                                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                }
                            }
                        }
                        .frame(maxHeight: 220)
                    }
                }
            }
            .padding(18)

            Divider().overlay(palette.borderHairline)

            HStack {
                Spacer()
                Button("关闭") { onClose() }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                if tab == .partner {
                    Button("添加收藏") {
                        let cleanId = partnerId.trimmingCharacters(in: .whitespacesAndNewlines)
                        guard !cleanId.isEmpty else {
                            account.showToast("请输入有效的设备 ID")
                            return
                        }
                        let cleanAlias = partnerAlias.trimmingCharacters(in: .whitespacesAndNewlines)
                        account.addPartnerFavorite(
                            deviceId: cleanId,
                            alias: cleanAlias.isEmpty ? "设备 \(qFormatShortId(cleanId))" : String(cleanAlias.prefix(40)),
                            note: String(partnerNote.trimmingCharacters(in: .whitespacesAndNewlines).prefix(80))
                        )
                        account.showToast("已添加收藏设备")
                        onClose()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .disabled(partnerId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 12)
        }
        .frame(width: 420)
        .background(palette.bgCardSolid)
    }
}

// MARK: - 11. Control Session Busy Conflict Modal & Remote Nudge Banner

struct MacBusyConflictModal: View {
    let conflict: MacBusyConflictInfo
    let palette: QPalette
    var onNudge: () -> Void
    var onForceTakeover: () -> Void
    var onCancel: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 10) {
                ZStack {
                    Circle()
                        .fill(palette.orangeSoft)
                        .frame(width: 36, height: 36)
                    Image(systemName: "person.2.wave.2.fill")
                        .font(.system(size: 16))
                        .foregroundStyle(palette.orange)
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text("设备正在被控")
                        .font(.system(size: 15.5, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    Text("当前仅支持一对一远程控制")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.textSecondary)
                }
            }

            Text("「\(conflict.targetDisplayName)」当前正在被「\(conflict.controlledByName)」控制中。您可以向对方发送让权提醒，或直接强制接管并断开对方连接。")
                .font(.system(size: 13))
                .foregroundStyle(palette.textSecondary)
                .lineSpacing(3)

            HStack(spacing: 8) {
                Button("取消", action: onCancel)
                    .buttonStyle(.bordered)
                Spacer()
                Button {
                    onNudge()
                } label: {
                    Label("提醒对方 (Nudge)", systemImage: "bell.badge.fill")
                }
                .buttonStyle(.bordered)

                Button(role: .destructive) {
                    onForceTakeover()
                } label: {
                    Text("强制接管")
                }
                .buttonStyle(.borderedProminent)
                .tint(palette.red)
            }
        }
        .padding(20)
        .frame(width: 430)
        .background(palette.bgCardSolid)
    }
}

struct MacRemoteNudgeBanner: View {
    let nudge: HubAccountClient.ControlNudgeItem
    var onDismiss: () -> Void
    var onReleaseControl: (() -> Void)? = nil

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: "bell.badge.fill")
                .font(.system(size: 16))
                .foregroundStyle(.orange)

            VStack(alignment: .leading, spacing: 2) {
                Text("「\(nudge.from_name)」请求接管当前控制中的设备")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(.primary)
                if let msg = nudge.message, !msg.isEmpty {
                    Text(msg)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                }
            }

            Spacer()

            if let onReleaseControl {
                Button("主动让权并退出", action: onReleaseControl)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
            }

            Button("知道了", action: onDismiss)
                .buttonStyle(.bordered)
                .controlSize(.small)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .macGlassSurface(
            cornerRadius: 12,
            interactive: false,
            tint: nil,
            borderColor: Color.orange.opacity(0.45),
            borderWidth: 1,
            activeBorderColor: Color.orange.opacity(0.50),
            fallbackTint: nil
        )
        .shadow(color: Color.black.opacity(0.18), radius: 14, y: 6)
    }
}
#endif
