#if os(macOS)
import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// 1:1 macOS adaptation of Windows `apps/desktop/src/components/AccountSecurityView.tsx`.
struct MacAccountSecurityView: View {
    @ObservedObject var account: MacAccountStore
    @ObservedObject var hostManager: MacHostManager
    let palette: QPalette

    // Inline profile editing
    @State private var editingProfile: Bool = false
    @State private var displayDraft: String = ""
    @State private var bioDraft: String = ""
    @State private var avatarDraft: String = ""
    @State private var savingProfile: Bool = false

    // Email binding
    @State private var bindOpen: Bool = false
    @State private var bindTarget: String = ""
    @State private var bindCode: String = ""
    @State private var bindCooldown: Int = 0
    @State private var bindBusy: Bool = false
    @State private var bindTimer: Timer? = nil

    // Password change
    @State private var showPwForm: Bool = false
    @State private var curPw: String = ""
    @State private var newPw: String = ""
    @State private var confirmPw: String = ""
    @State private var pwBusy: Bool = false

    // TOTP 2FA Wizard
    @State private var totpSecret: String? = nil
    @State private var totpUri: String? = nil
    @State private var totpQrImage: NSImage? = nil
    @State private var totpCodeDraft: String = ""
    @State private var totpBusy: Bool = false
    @State private var totpCopied: Bool = false
    @State private var showTotpDisable: Bool = false
    @State private var showRegenRecovery: Bool = false
    @State private var regenCodeDraft: String = ""
    @State private var recoveryCodes: [String]? = nil

    // Active sessions & Logout all
    @State private var showSessions: Bool = false
    @State private var sessionsList: [AccountSession] = []
    @State private var sessionsBusy: Bool = false
    @State private var confirmLogoutAll: Bool = false
    @State private var logoutAllBusy: Bool = false

    // Client Lock PIN
    @State private var showLockConfig: Bool = false
    @State private var lockCurPin: String = ""
    @State private var lockNewPin: String = ""
    @State private var lockConfirmPin: String = ""

    // Assist code & Privacy Wallpapers
    @State private var showCustomAssist: Bool = false
    @State private var customAssistDraft: String = ""
    @State private var showPrivacyWallpapers: Bool = false

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text("账号与安全")
                        .font(.system(size: 22, weight: .bold))
                        .foregroundStyle(palette.textPrimary)

                    if let user = account.user {
                        profileCard(user)
                        securityLevelCard(user, scrollProxy: proxy)
                        accountProtectionCard(user)
                        deviceSecurityCard
                    }
                }
                .padding(.bottom, 26)
            }
        }
        .onAppear {
            if let u = account.user {
                displayDraft = u.display_name.isEmpty ? u.username : u.display_name
                bioDraft = u.bio ?? ""
                avatarDraft = u.avatar ?? ""
                bindTarget = u.email ?? ""
            }
            customAssistDraft = account.customAssistCode
        }
        .onDisappear {
            bindTimer?.invalidate()
        }
    }

    // MARK: - 1. Profile Hero Card

    private func profileCard(_ user: AccountUser) -> some View {
        let checkEmail = (user.email_verified == true)
        return VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 14) {
                QUserAvatarView(
                    avatar: editingProfile ? avatarDraft : user.avatar,
                    displayName: editingProfile ? displayDraft : (user.display_name.isEmpty ? user.username : user.display_name),
                    size: 48
                )

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 8) {
                        Text(user.display_name.isEmpty ? user.username : user.display_name)
                            .font(.system(size: 15.5, weight: .semibold))
                            .foregroundStyle(palette.textPrimary)
                        HStack(spacing: 4) {
                            Image(systemName: checkEmail ? "checkmark.seal.fill" : "exclamationmark.circle")
                                .font(.system(size: 10.5))
                            Text(checkEmail ? "邮箱已验证" : "未绑定邮箱")
                                .font(.system(size: 11, weight: .semibold))
                        }
                        .foregroundStyle(checkEmail ? palette.greenText : palette.textSecondary)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2)
                        .background(checkEmail ? palette.greenSoft : palette.bgSubtle, in: Capsule())
                    }
                    Text(user.email ?? user.username)
                        .font(.system(size: 12.5))
                        .foregroundStyle(palette.textSecondary)
                    if let bio = user.bio, !bio.isEmpty, !editingProfile {
                        Text(bio)
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textTertiary)
                    }
                }

                Spacer()

                Button(editingProfile ? "收起" : "编辑资料") {
                    if editingProfile {
                        displayDraft = user.display_name.isEmpty ? user.username : user.display_name
                        bioDraft = user.bio ?? ""
                        avatarDraft = user.avatar ?? ""
                        editingProfile = false
                    } else {
                        editingProfile = true
                    }
                }
                .buttonStyle(.bordered)
                .controlSize(.small)

                Button("退出登录", role: .destructive) {
                    hostManager.stopHosting()
                    account.logout()
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }

            if editingProfile {
                Divider().overlay(palette.borderHairline)
                VStack(alignment: .leading, spacing: 10) {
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
                                avatarDraft = em
                            } label: {
                                Text(em.isEmpty ? "首字母" : em)
                                    .font(.system(size: em.isEmpty ? 11.5 : 15))
                                    .padding(.horizontal, em.isEmpty ? 8 : 6)
                                    .frame(height: 28)
                                    .background(avatarDraft == em ? palette.accent : palette.bgSubtle, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                    .foregroundStyle(avatarDraft == em ? .white : palette.textPrimary)
                            }
                            .buttonStyle(.plain)
                        }
                    }

                    HStack(spacing: 8) {
                        TextField("账号昵称", text: $displayDraft)
                            .textFieldStyle(.roundedBorder)
                        TextField("个性签名（可选）", text: $bioDraft)
                            .textFieldStyle(.roundedBorder)
                        Button(savingProfile ? "保存中..." : "保存") {
                            saveInlineProfile()
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(savingProfile || displayDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                }
            }
        }
        .padding(16)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
    }

    // MARK: - 2. Security Level Score Card (3 Checks: 0/3 ~ 3/3)

    private func securityLevelCard(_ user: AccountUser, scrollProxy: ScrollViewProxy) -> some View {
        let checkEmail = (user.email_verified == true)
        let checkPassword = (user.has_password != false)
        let checkTotp = (user.totp_enabled == true)
        let score = (checkEmail ? 1 : 0) + (checkPassword ? 1 : 0) + (checkTotp ? 1 : 0)
        let levelLabel = score >= 3 ? "高" : (score == 2 ? "中" : "低")
        let levelColor = score >= 3 ? palette.green : (score == 2 ? palette.orange : palette.red)
        let levelSoft = score >= 3 ? palette.greenSoft : (score == 2 ? palette.orangeSoft : palette.redSoft)

        return VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 12) {
                ZStack {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(levelSoft)
                        .frame(width: 36, height: 36)
                    Image(systemName: "checkmark.shield.fill")
                        .font(.system(size: 17))
                        .foregroundStyle(levelColor)
                }

                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 8) {
                        Text("账号安全等级")
                            .font(.system(size: 14.5, weight: .semibold))
                            .foregroundStyle(palette.textPrimary)
                        Text("\(levelLabel)（\(score)/3）")
                            .font(.system(size: 11.5, weight: .bold))
                            .foregroundStyle(levelColor)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 2)
                            .background(levelSoft, in: Capsule())
                    }
                    Text(score == 3 ? "核心安全防护已全部就绪" : "完成以下验证项以提升账号防护等级")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.textSecondary)
                }
                Spacer()
            }

            // Progress bar
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule()
                        .fill(palette.bgSubtle)
                        .frame(height: 6)
                    Capsule()
                        .fill(levelColor)
                        .frame(width: max(20, geo.size.width * CGFloat(score) / 3.0), height: 6)
                        .animation(.easeOut(duration: 0.25), value: score)
                }
            }
            .frame(height: 6)

            LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible())], spacing: 8) {
                checkCell(title: "已绑定验证邮箱", done: checkEmail, actionLabel: "去绑定") {
                    bindOpen = true
                    bindTarget = user.email ?? ""
                    withAnimation { scrollProxy.scrollTo("row-email", anchor: .center) }
                }
                checkCell(title: "已设置登录密码", done: checkPassword, actionLabel: "去设置") {
                    showPwForm = true
                    withAnimation { scrollProxy.scrollTo("row-password", anchor: .center) }
                }
                checkCell(title: "两步验证 2FA", done: checkTotp, actionLabel: "去开启") {
                    withAnimation { scrollProxy.scrollTo("row-totp", anchor: .center) }
                    if totpSecret == nil { startTotpSetup() }
                }
            }
        }
        .padding(16)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
    }

    private func checkCell(title: String, done: Bool, actionLabel: String, action: @escaping () -> Void) -> some View {
        HStack {
            HStack(spacing: 6) {
                Image(systemName: done ? "checkmark.circle.fill" : "exclamationmark.circle.fill")
                    .font(.system(size: 13))
                    .foregroundStyle(done ? palette.green : palette.orange)
                Text(title)
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
                    .lineLimit(1)
            }
            Spacer()
            if done {
                Text("已完成")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(palette.greenText)
            } else {
                Button(actionLabel, action: action)
                    .buttonStyle(.bordered)
                    .controlSize(.mini)
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    // MARK: - 3. Account Protection Card (Email / Password / TOTP / Sessions / Logout All)

    private func accountProtectionCard(_ user: AccountUser) -> some View {
        let checkPassword = (user.has_password != false)
        let totpEnabled = (user.totp_enabled == true)
        return VStack(alignment: .leading, spacing: 12) {
            // Email Binding Row
            HStack {
                rowTitle(symbol: "envelope.fill", title: "绑定邮箱", subtitle: user.email.map { "\($0)\(user.email_verified == true ? " · 已验证" : "")" } ?? "未绑定")
                Spacer()
                Button(bindOpen ? "收起" : (user.email_verified == true ? "更换" : "验证绑定")) {
                    bindOpen.toggle()
                    bindTarget = user.email ?? ""
                    bindCode = ""
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
            .id("row-email")

            if bindOpen {
                VStack(spacing: 8) {
                    HStack(spacing: 8) {
                        TextField("输入邮箱地址", text: $bindTarget)
                            .textFieldStyle(.roundedBorder)
                        Button(bindCooldown > 0 ? "\(bindCooldown)s" : "发送验证码") {
                            sendBindOtp()
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                        .disabled(bindBusy || bindCooldown > 0)
                    }
                    HStack(spacing: 8) {
                        TextField("6 位验证码", text: $bindCode)
                            .textFieldStyle(.roundedBorder)
                            .font(.system(size: 13, design: .monospaced))
                            .onChange(of: bindCode) { val in
                                let filtered = String(val.filter(\.isNumber).prefix(6))
                                if filtered != val { bindCode = filtered }
                            }
                        Button("确认绑定") {
                            verifyBindOtp()
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(bindBusy || bindCode.count != 6)
                    }
                }
                .padding(12)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            }

            Divider().overlay(palette.borderHairline)

            // Password Change Row
            HStack {
                rowTitle(symbol: "key.fill", title: checkPassword ? "修改登录密码" : "设置登录密码", subtitle: checkPassword ? "修改后其他登录设备将自动下线" : "建议设置至少 8 位高强度密码")
                Spacer()
                Button(showPwForm ? "收起" : (checkPassword ? "修改密码" : "设置密码")) {
                    showPwForm.toggle()
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
            .id("row-password")

            if showPwForm {
                VStack(spacing: 8) {
                    if checkPassword {
                        SecureField("当前密码", text: $curPw)
                            .textFieldStyle(.roundedBorder)
                    }
                    HStack(spacing: 8) {
                        SecureField("新密码（至少 8 位）", text: $newPw)
                            .textFieldStyle(.roundedBorder)
                        SecureField("确认新密码", text: $confirmPw)
                            .textFieldStyle(.roundedBorder)
                        Button(pwBusy ? "保存中..." : "确定") {
                            submitChangePassword(requireCurrent: checkPassword)
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(pwBusy)
                    }
                }
                .padding(12)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            }

            Divider().overlay(palette.borderHairline)

            // TOTP 2FA Row
            HStack {
                rowTitle(
                    symbol: "shield.lefthalf.filled",
                    title: "两步验证 (TOTP)",
                    subtitle: totpEnabled
                        ? "已开启 · 剩余 \(user.recovery_codes_remaining ?? 0) 个一次性恢复码"
                        : "登录与重置密码时启用动态口令保护"
                )
                Spacer()
                if totpEnabled {
                    HStack(spacing: 8) {
                        Button(showRegenRecovery ? "取消" : "重新生成恢复码") {
                            showRegenRecovery.toggle()
                            showTotpDisable = false
                            regenCodeDraft = ""
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)

                        Button(showTotpDisable ? "取消" : "关闭 2FA", role: .destructive) {
                            showTotpDisable.toggle()
                            showRegenRecovery = false
                            totpCodeDraft = ""
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                } else {
                    Button(totpSecret != nil ? "收起" : "开启 2FA") {
                        startTotpSetup()
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(totpBusy)
                }
            }
            .id("row-totp")

            if let secret = totpSecret, !totpEnabled {
                HStack(alignment: .top, spacing: 14) {
                    ZStack {
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .fill(Color.white)
                            .frame(width: 142, height: 142)
                        if let qr = totpQrImage {
                            Image(nsImage: qr)
                                .resizable()
                                .interpolation(.none)
                                .frame(width: 126, height: 126)
                        } else {
                            ProgressView()
                        }
                    }

                    VStack(alignment: .leading, spacing: 9) {
                        Text("使用验证器 App（如 Google Authenticator / 1Password）扫描二维码，或手动复制密钥：")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textSecondary)

                        HStack(spacing: 8) {
                            Text(formattedTotpSecret(secret))
                                .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                                .foregroundStyle(palette.textPrimary)
                                .padding(.horizontal, 9)
                                .padding(.vertical, 5)
                                .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                            Button(totpCopied ? "已复制" : "复制密钥") {
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(secret, forType: .string)
                                totpCopied = true
                                account.showToast("已复制 TOTP 密钥")
                                DispatchQueue.main.asyncAfter(deadline: .now() + 2) { totpCopied = false }
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)

                            if let uri = totpUri {
                                Button("复制 URI") {
                                    NSPasteboard.general.clearContents()
                                    NSPasteboard.general.setString(uri, forType: .string)
                                    account.showToast("已复制 otpauth URI")
                                }
                                .buttonStyle(.plain)
                                .font(.system(size: 11.5))
                                .foregroundStyle(palette.accent)
                            }
                        }

                        HStack(spacing: 8) {
                            TextField("输入 6 位动态验证码", text: $totpCodeDraft)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13, design: .monospaced))
                                .frame(width: 180)
                                .onChange(of: totpCodeDraft) { val in
                                    let f = String(val.filter(\.isNumber).prefix(6))
                                    if f != val { totpCodeDraft = f }
                                }
                            Button("确认开启") {
                                confirmTotpSetup()
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                            .disabled(totpBusy || totpCodeDraft.count != 6)
                        }
                    }
                }
                .padding(12)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            }

            if let codes = recoveryCodes, !codes.isEmpty {
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("一次性恢复码（仅展示一次，共 \(codes.count) 个）")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(palette.textPrimary)
                            Text("丢失验证器时可用任意恢复码登录或关闭 2FA，每个仅能使用一次")
                                .font(.system(size: 11.5))
                                .foregroundStyle(palette.textSecondary)
                        }
                        Spacer()
                        Button("复制全部") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(codes.joined(separator: "\n"), forType: .string)
                            account.showToast("已复制全部 \(codes.count) 个一次性恢复码")
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }

                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible())], spacing: 6) {
                        ForEach(codes, id: \.self) { rc in
                            Button {
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(rc, forType: .string)
                                account.showToast("已复制恢复码 \(rc)")
                            } label: {
                                Text(rc)
                                    .font(.system(size: 12, weight: .semibold, design: .monospaced))
                                    .foregroundStyle(palette.textPrimary)
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 6)
                                    .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                            }
                            .buttonStyle(.plain)
                        }
                    }

                    HStack {
                        Spacer()
                        Button("我已妥善保存") {
                            recoveryCodes = nil
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    }
                }
                .padding(12)
                .background(palette.greenSoft.opacity(0.65), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            }

            if showRegenRecovery && totpEnabled {
                HStack(spacing: 8) {
                    TextField("输入 6 位动态码或 8 位恢复码", text: $regenCodeDraft)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 13, design: .monospaced))
                    Button("确认重新生成") {
                        regenerateRecoveryCodes()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .disabled(totpBusy || regenCodeDraft.trimmingCharacters(in: .whitespaces).count < 6)
                }
                .padding(12)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            }

            if showTotpDisable && totpEnabled {
                HStack(spacing: 8) {
                    TextField("输入 6 位动态码或 8 位恢复码以关闭 2FA", text: $totpCodeDraft)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 13, design: .monospaced))
                    Button("确认关闭", role: .destructive) {
                        disableTotp()
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(palette.red)
                    .controlSize(.small)
                    .disabled(totpBusy || totpCodeDraft.trimmingCharacters(in: .whitespaces).count < 6)
                }
                .padding(12)
                .background(palette.redSoft.opacity(0.6), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            }

            Divider().overlay(palette.borderHairline)

            // Active Sessions Management
            HStack {
                rowTitle(symbol: "desktopcomputer.and.iphone", title: "活跃登录会话", subtitle: "查看已登录设备并支持单会话踢下线")
                Spacer()
                Button(showSessions ? "收起" : (sessionsBusy ? "加载中..." : "管理会话")) {
                    toggleSessionsList()
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(sessionsBusy)
            }

            if showSessions {
                VStack(spacing: 6) {
                    if sessionsList.isEmpty {
                        Text("暂无其他活跃登录会话")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textTertiary)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 10)
                    } else {
                        ForEach(sessionsList) { s in
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text("会话 \(String(s.sid.prefix(8)))")
                                        .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                                        .foregroundStyle(palette.textPrimary)
                                    Text("登录时间：\(formatSessionTime(s.created_at_ms))")
                                        .font(.system(size: 11.5))
                                        .foregroundStyle(palette.textSecondary)
                                }
                                Spacer()
                                Button("下线", role: .destructive) {
                                    revokeSession(s)
                                }
                                .buttonStyle(.bordered)
                                .controlSize(.mini)
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 7)
                            .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                }
                .padding(10)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            }

            Divider().overlay(palette.borderHairline)

            // Logout All Sessions
            HStack {
                rowTitle(symbol: "rectangle.portrait.and.arrow.right", title: "下线全部登录设备", subtitle: "退出所有设备（含本机）登录态", iconColor: palette.red)
                Spacer()
                if confirmLogoutAll {
                    HStack(spacing: 8) {
                        Button("取消") { confirmLogoutAll = false }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                            .disabled(logoutAllBusy)
                        Button(logoutAllBusy ? "处理中..." : "确认全部下线", role: .destructive) {
                            logoutAllDevices()
                        }
                        .buttonStyle(.borderedProminent)
                        .tint(palette.red)
                        .controlSize(.small)
                        .disabled(logoutAllBusy)
                    }
                } else {
                    Button("全部下线", role: .destructive) {
                        confirmLogoutAll = true
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
        }
        .padding(16)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
    }

    // MARK: - 4. Device & Host Security Card (Lock PIN + Remote Assist + File Transfer + 14 Privacy Wallpapers)

    private var deviceSecurityCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            // Client Lock PIN
            HStack {
                rowTitle(symbol: "lock.fill", title: "客户端锁定 PIN", subtitle: account.clientLockEnabled ? "已开启 · 锁定时需 4~8 位 PIN 解锁" : "未开启 · 保护本机控制台与设备列表")
                Spacer()
                Toggle("", isOn: Binding(
                    get: { account.clientLockEnabled },
                    set: { next in
                        if next {
                            if !account.clientLockPinHash.isEmpty {
                                account.clientLockEnabled = true
                                account.showToast("已开启客户端锁定")
                            } else {
                                showLockConfig = true
                            }
                        } else {
                            showLockConfig = true
                        }
                    }
                ))
                .toggleStyle(.switch)
                .labelsHidden()

                Button {
                    withAnimation(.easeOut(duration: 0.18)) { showLockConfig.toggle() }
                } label: {
                    Image(systemName: showLockConfig ? "chevron.up" : "chevron.down")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(palette.textSecondary)
                }
                .buttonStyle(.plain)
            }

            if showLockConfig {
                VStack(alignment: .leading, spacing: 8) {
                    Text(account.clientLockPinHash.isEmpty ? "设置 4~8 位解锁 PIN 码" : "输入当前 PIN 修改或关闭客户端锁定")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.textSecondary)

                    if !account.clientLockPinHash.isEmpty {
                        SecureField("当前锁屏 PIN 码", text: $lockCurPin)
                            .textFieldStyle(.roundedBorder)
                    }
                    HStack(spacing: 8) {
                        SecureField("新 PIN（4~8 位）", text: $lockNewPin)
                            .textFieldStyle(.roundedBorder)
                        SecureField("确认新 PIN", text: $lockConfirmPin)
                            .textFieldStyle(.roundedBorder)
                    }
                    HStack(spacing: 8) {
                        Button(account.clientLockPinHash.isEmpty ? "保存并开启" : "更新并开启") {
                            let res = account.setClientLockPin(currentPin: lockCurPin, newPin: lockNewPin, confirmPin: lockConfirmPin)
                            if res.ok {
                                lockCurPin = ""
                                lockNewPin = ""
                                lockConfirmPin = ""
                                showLockConfig = false
                                account.showToast("客户端锁屏 PIN 已设置并启用")
                            } else {
                                account.showToast(res.error ?? "设置失败")
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)

                        if account.clientLockEnabled {
                            Button {
                                account.lockClientNow()
                            } label: {
                                Label("立即锁定", systemImage: "lock.fill")
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)

                            Spacer()

                            Button("关闭锁定", role: .destructive) {
                                let res = account.disableClientLock(currentPin: lockCurPin)
                                if res.ok {
                                    lockCurPin = ""
                                    showLockConfig = false
                                    account.showToast("已关闭客户端锁定")
                                } else {
                                    account.showToast(res.error ?? "验证失败")
                                }
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }
                    }
                }
                .padding(12)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            }

            Divider().overlay(palette.borderHairline)

            // Allow same-account auto-approve & hosting
            HStack {
                rowTitle(symbol: "display", title: "允许同账号设备控制本机", subtitle: "开启后同账号设备免协助码直连此 Mac")
                Spacer()
                Toggle("", isOn: Binding(
                    get: { hostManager.isHosting },
                    set: { enabled in
                        if enabled {
                            if account.assistAuthMode == "custom_fixed", !account.customAssistCode.isEmpty {
                                hostManager.setCustomAssistCode(account.customAssistCode)
                            }
                            hostManager.startHosting(hubHttp: account.hubHttp, deviceName: account.localDeviceName)
                            account.showToast("已开启本机远程被控服务")
                        } else {
                            hostManager.stopHosting()
                            account.showToast("已暂停本机被控服务")
                        }
                    }
                ))
                .toggleStyle(.switch)
                .labelsHidden()
            }

            Divider().overlay(palette.borderHairline)

            // Allow remote assist (synced via applyPolicyFlags)
            HStack {
                rowTitle(symbol: "shield.checkered", title: "允许他人远程协助", subtitle: "关闭后拒绝外部设备发起协助连接")
                Spacer()
                Toggle("", isOn: Binding(
                    get: { hostManager.allowRemoteAssist },
                    set: { val in
                        hostManager.allowRemoteAssist = val
                        hostManager.applyPolicyFlags()
                        account.showToast(val ? "已允许他人远程协助" : "已暂停他人远程协助")
                    }
                ))
                .toggleStyle(.switch)
                .labelsHidden()
            }

            // Assist Code Policy
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("协助验证码策略")
                        .font(.system(size: 13.5, weight: .medium))
                        .foregroundStyle(palette.textPrimary)
                    Text("当前验证码：\(hostManager.assistCode)")
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(palette.textSecondary)
                }
                Spacer()
                Picker("", selection: $account.assistAuthMode) {
                    Text("临时验证码").tag("temp_only")
                    Text("固定安全码").tag("custom_fixed")
                }
                .labelsHidden()
                .frame(width: 120)
                .onChange(of: account.assistAuthMode) { mode in
                    if mode == "custom_fixed" {
                        if !account.customAssistCode.isEmpty {
                            hostManager.setCustomAssistCode(account.customAssistCode)
                            account.showToast("已切换至固定安全码")
                        } else {
                            showCustomAssist = true
                        }
                    } else {
                        hostManager.refreshAssistCode()
                        account.showToast("已切换为临时验证码")
                    }
                }

                Button("自定义") {
                    showCustomAssist.toggle()
                }
                .buttonStyle(.bordered)
                .controlSize(.small)

                Button {
                    hostManager.refreshAssistCode()
                    account.assistAuthMode = "temp_only"
                    account.showToast("安全码已刷新")
                } label: {
                    Image(systemName: "arrow.clockwise")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }

            if showCustomAssist {
                HStack(spacing: 8) {
                    TextField("4~16 位字母或数字固定安全码", text: $customAssistDraft)
                        .textFieldStyle(.roundedBorder)
                        .font(.system(size: 13, design: .monospaced))
                    Button("应用") {
                        let clean = customAssistDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                        guard clean.count >= 4 else {
                            account.showToast("安全码至少需要 4 位")
                            return
                        }
                        account.customAssistCode = clean
                        account.assistAuthMode = "custom_fixed"
                        hostManager.setCustomAssistCode(clean)
                        showCustomAssist = false
                        account.showToast("自定义安全码已生效")
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                }
                .padding(10)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }

            Divider().overlay(palette.borderHairline)

            // Allow file transfer during assist
            HStack {
                rowTitle(symbol: "folder.fill", title: "协同时允许文件传输", subtitle: "实时同步至被控端文件传输策略")
                Spacer()
                Toggle("", isOn: Binding(
                    get: { hostManager.allowFileTransfer },
                    set: { val in
                        hostManager.allowFileTransfer = val
                        hostManager.applyPolicyFlags()
                        account.showToast(val ? "已允许协同文件传输" : "已禁用协同文件传输")
                    }
                ))
                .toggleStyle(.switch)
                .labelsHidden()
            }

            Divider().overlay(palette.borderHairline)

            // Privacy Screen Default & 14 Wallpapers Picker
            HStack {
                rowTitle(symbol: "eye.slash.fill", title: "被控默认开启防窥隐私屏", subtitle: "防旁人窥视物理屏幕 · 物理屏按 ⌘⌥P 可退出")
                Spacer()
                Button {
                    withAnimation(.easeOut(duration: 0.18)) { showPrivacyWallpapers.toggle() }
                } label: {
                    HStack(spacing: 5) {
                        Text(MacPrivacyWallpaperPreset.resolve(hostManager.privacyWallpaperId).label)
                            .font(.system(size: 12, weight: .medium))
                        Image(systemName: showPrivacyWallpapers ? "chevron.up" : "chevron.down")
                            .font(.system(size: 10.5))
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .background(palette.bgSubtle, in: Capsule())
                }
                .buttonStyle(.plain)

                Toggle("", isOn: Binding(
                    get: { hostManager.privacyCurtainActive },
                    set: { enabled in
                        hostManager.setPrivacyScreen(enabled: enabled, wallpaperId: hostManager.privacyWallpaperId)
                    }
                ))
                .toggleStyle(.switch)
                .labelsHidden()
            }

            if showPrivacyWallpapers || true {
                VStack(alignment: .leading, spacing: 8) {
                    Text("防窥屏壁纸选择（共 \(MacPrivacyWallpaperPreset.allPresets.count) 种，按 ⌘⌥P 可随时解除）")
                        .font(.system(size: 11.5))
                        .foregroundStyle(palette.textSecondary)

                    LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 8), count: 7), spacing: 8) {
                        ForEach(MacPrivacyWallpaperPreset.allPresets) { preset in
                            let selected = (hostManager.privacyWallpaperId == preset.id)
                            Button {
                                hostManager.privacyWallpaperId = preset.id
                                if hostManager.privacyCurtainActive {
                                    hostManager.privacyCurtain.updateWallpaper(preset.id)
                                }
                                account.showToast("隐私壁纸已设为「\(preset.label)」")
                            } label: {
                                VStack(spacing: 4) {
                                    ZStack(alignment: .topTrailing) {
                                        if let assetName = preset.assetName, let img = NSImage(named: assetName) {
                                            Image(nsImage: img)
                                                .resizable()
                                                .aspectRatio(contentMode: .fill)
                                                .frame(height: 46)
                                                .clipped()
                                        } else {
                                            ZStack {
                                                Color.black
                                                Image(systemName: "lock.fill")
                                                    .font(.system(size: 13))
                                                    .foregroundStyle(.white.opacity(0.8))
                                            }
                                            .frame(height: 46)
                                        }

                                        if selected {
                                            Image(systemName: "checkmark.circle.fill")
                                                .font(.system(size: 13))
                                                .foregroundStyle(.white, palette.accent)
                                                .padding(3)
                                        }
                                    }
                                    .clipShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 7, style: .continuous)
                                            .strokeBorder(selected ? palette.accent : palette.borderHairline, lineWidth: selected ? 2 : 1)
                                    )

                                    Text(preset.label)
                                        .font(.system(size: 10.5, weight: selected ? .semibold : .regular))
                                        .foregroundStyle(selected ? palette.accent : palette.textSecondary)
                                        .lineLimit(1)
                                }
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
                .padding(12)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
        }
        .padding(16)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
    }

    private func rowTitle(symbol: String, title: String, subtitle: String, iconColor: Color? = nil) -> some View {
        HStack(spacing: 11) {
            ZStack {
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(palette.bgSubtle)
                    .frame(width: 30, height: 30)
                Image(systemName: symbol)
                    .font(.system(size: 13.5, weight: .medium))
                    .foregroundStyle(iconColor ?? palette.accent)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.system(size: 13.5, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
                Text(subtitle)
                    .font(.system(size: 12))
                    .foregroundStyle(palette.textSecondary)
            }
        }
    }

    // MARK: - Actions

    private func pickAvatarImage() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.png, .jpeg, .heic, .webP]
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        guard panel.runModal() == .OK, let url = panel.url, let img = NSImage(contentsOf: url) else { return }
        let target = NSSize(width: 160, height: 160)
        guard let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil, pixelsWide: 160, pixelsHigh: 160,
            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
            colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
        ) else { return }
        rep.size = target
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        let s = max(target.width / max(1, img.size.width), target.height / max(1, img.size.height))
        let dw = img.size.width * s
        let dh = img.size.height * s
        img.draw(in: NSRect(x: (160 - dw) * 0.5, y: (160 - dh) * 0.5, width: dw, height: dh), from: .zero, operation: .copy, fraction: 1)
        NSGraphicsContext.restoreGraphicsState()
        if let jpeg = rep.representation(using: .jpeg, properties: [.compressionFactor: 0.82]) {
            avatarDraft = "data:image/jpeg;base64," + jpeg.base64EncodedString()
        }
    }

    private func saveInlineProfile() {
        let clean = displayDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else {
            account.showToast("昵称不能为空")
            return
        }
        savingProfile = true
        Task {
            do {
                try await account.updateProfile(displayName: clean, bio: bioDraft.trimmingCharacters(in: .whitespacesAndNewlines), avatar: avatarDraft)
                await MainActor.run {
                    savingProfile = false
                    editingProfile = false
                }
            } catch {
                await MainActor.run {
                    savingProfile = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func sendBindOtp() {
        let email = bindTarget.trimmingCharacters(in: .whitespacesAndNewlines)
        if let invalid = qValidateEmailOnly(email) {
            account.showToast(invalid)
            return
        }
        bindBusy = true
        Task {
            do {
                let res = try await HubAccountClient.sendBindCode(hubHttp: account.hubHttp, token: account.token, target: email, channel: "email")
                await MainActor.run {
                    bindBusy = false
                    bindCooldown = 60
                    account.showToast("验证码已发送至 \(res.masked_target ?? email)")
                    bindTimer?.invalidate()
                    bindTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { t in
                        Task { @MainActor in
                            if bindCooldown > 0 { bindCooldown -= 1 }
                            else { t.invalidate() }
                        }
                    }
                }
            } catch {
                await MainActor.run {
                    bindBusy = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func verifyBindOtp() {
        let email = bindTarget.trimmingCharacters(in: .whitespacesAndNewlines)
        guard bindCode.count == 6 else { return }
        bindBusy = true
        Task {
            do {
                let updated = try await HubAccountClient.verifyBind(hubHttp: account.hubHttp, token: account.token, target: email, code: bindCode, channel: "email")
                await MainActor.run {
                    account.user = updated
                    bindBusy = false
                    bindOpen = false
                    bindCode = ""
                    account.showToast("邮箱已验证绑定")
                }
            } catch {
                await MainActor.run {
                    bindBusy = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func submitChangePassword(requireCurrent: Bool) {
        if requireCurrent && curPw.isEmpty {
            account.showToast("请输入当前密码")
            return
        }
        guard newPw.count >= 8 else {
            account.showToast("新密码至少 8 位")
            return
        }
        guard newPw == confirmPw else {
            account.showToast("两次输入的新密码不一致")
            return
        }
        pwBusy = true
        Task {
            do {
                let (newToken, newUser) = try await HubAccountClient.changePassword(
                    hubHttp: account.hubHttp,
                    token: account.token,
                    currentPassword: curPw,
                    newPassword: newPw
                )
                await MainActor.run {
                    account.token = newToken
                    account.user = newUser
                    pwBusy = false
                    curPw = ""
                    newPw = ""
                    confirmPw = ""
                    showPwForm = false
                    account.showToast("密码已更新，其他设备已自动下线")
                }
            } catch {
                await MainActor.run {
                    pwBusy = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func startTotpSetup() {
        if totpSecret != nil {
            totpSecret = nil
            totpUri = nil
            totpQrImage = nil
            totpCodeDraft = ""
            return
        }
        totpBusy = true
        Task {
            do {
                let res = try await HubAccountClient.totpSetup(hubHttp: account.hubHttp, token: account.token)
                let qr = QQrImageGenerator.makeImage(from: res.otpauth_uri, size: 148)
                await MainActor.run {
                    totpSecret = res.secret
                    totpUri = res.otpauth_uri
                    totpQrImage = qr
                    totpBusy = false
                }
            } catch {
                await MainActor.run {
                    totpBusy = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func confirmTotpSetup() {
        guard totpCodeDraft.count == 6 else { return }
        totpBusy = true
        Task {
            do {
                let codes = try await HubAccountClient.totpConfirm(hubHttp: account.hubHttp, token: account.token, code: totpCodeDraft)
                let refreshed = try? await HubAccountClient.me(hubHttp: account.hubHttp, token: account.token)
                await MainActor.run {
                    totpBusy = false
                    totpSecret = nil
                    totpUri = nil
                    totpQrImage = nil
                    totpCodeDraft = ""
                    if let refreshed { account.user = refreshed }
                    if !codes.isEmpty { recoveryCodes = codes }
                    account.showToast("已开启两步验证，请妥善保存恢复码")
                }
            } catch {
                await MainActor.run {
                    totpBusy = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func regenerateRecoveryCodes() {
        let code = regenCodeDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard code.count >= 6 else { return }
        totpBusy = true
        Task {
            do {
                let codes = try await HubAccountClient.totpRegenerateRecoveryCodes(hubHttp: account.hubHttp, token: account.token, code: code)
                let refreshed = try? await HubAccountClient.me(hubHttp: account.hubHttp, token: account.token)
                await MainActor.run {
                    totpBusy = false
                    showRegenRecovery = false
                    regenCodeDraft = ""
                    if let refreshed { account.user = refreshed }
                    recoveryCodes = codes
                    account.showToast("已重新生成 \(codes.count) 个一次性恢复码")
                }
            } catch {
                await MainActor.run {
                    totpBusy = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func disableTotp() {
        let code = totpCodeDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard code.count >= 6 else { return }
        totpBusy = true
        Task {
            do {
                try await HubAccountClient.totpDisable(hubHttp: account.hubHttp, token: account.token, code: code)
                let refreshed = try? await HubAccountClient.me(hubHttp: account.hubHttp, token: account.token)
                await MainActor.run {
                    totpBusy = false
                    showTotpDisable = false
                    totpCodeDraft = ""
                    recoveryCodes = nil
                    if let refreshed { account.user = refreshed }
                    account.showToast("已关闭两步验证")
                }
            } catch {
                await MainActor.run {
                    totpBusy = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func toggleSessionsList() {
        if showSessions {
            showSessions = false
            return
        }
        sessionsBusy = true
        Task {
            do {
                let list = try await HubAccountClient.listSessions(hubHttp: account.hubHttp, token: account.token)
                await MainActor.run {
                    sessionsBusy = false
                    sessionsList = list
                    showSessions = true
                }
            } catch {
                await MainActor.run {
                    sessionsBusy = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func revokeSession(_ s: AccountSession) {
        Task {
            do {
                _ = try await HubAccountClient.revokeSession(hubHttp: account.hubHttp, token: account.token, sessionId: s.sid)
                await MainActor.run {
                    sessionsList.removeAll { $0.sid == s.sid }
                    account.showToast("已下线会话 \(String(s.sid.prefix(8)))")
                }
            } catch {
                await MainActor.run {
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func logoutAllDevices() {
        logoutAllBusy = true
        Task {
            do {
                try await HubAccountClient.logoutAll(hubHttp: account.hubHttp, token: account.token)
                await MainActor.run {
                    logoutAllBusy = false
                    hostManager.stopHosting()
                    account.logout()
                }
            } catch {
                await MainActor.run {
                    logoutAllBusy = false
                    account.showToast(error.localizedDescription)
                }
            }
        }
    }

    private func formattedTotpSecret(_ raw: String) -> String {
        let clean = raw.replacingOccurrences(of: " ", with: "")
        var groups: [String] = []
        var idx = clean.startIndex
        while idx < clean.endIndex {
            let next = clean.index(idx, offsetBy: 4, limitedBy: clean.endIndex) ?? clean.endIndex
            groups.append(String(clean[idx..<next]))
            idx = next
        }
        return groups.joined(separator: " ")
    }

    private func formatSessionTime(_ ms: UInt64) -> String {
        let date = Date(timeIntervalSince1970: Double(ms) / 1000.0)
        let df = DateFormatter()
        df.dateFormat = "yyyy-MM-dd HH:mm"
        return df.string(from: date)
    }
}
#endif
