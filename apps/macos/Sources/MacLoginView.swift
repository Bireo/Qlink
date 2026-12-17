#if os(macOS)
import AppKit
import SwiftUI

extension Notification.Name {
    static let qlinkToggleServerModal = Notification.Name("qlink.mac.toggleServerModal")
    static let qlinkOpenSettings = Notification.Name("qlink.mac.openSettings")
    static let qlinkOpenDevMonitor = Notification.Name("qlink.mac.openDevMonitor")
}

/// 1:1 macOS adaptation of Windows `apps/desktop/src/components/LoginView.tsx` (920×680):
/// - Left 336pt frosted ice-blue QR login pane (real `/api/auth/qr/create` + polling + high-contrast overlay)
/// - Right pure minimal Apple grouped-input auth form (OTP / Password / Register / Reset)
/// - Includes Terms & Privacy checkbox + modal, phone-number friendly block, 6-digit register OTP flow,
///   Cmd+Shift+S server switcher, and 428 PoW transparent retry feedback.
struct MacLoginView: View {
    @ObservedObject var account: MacAccountStore
    let palette: QPalette

    enum AuthMode { case otp, password, register, reset }
    enum LegalDocKind: Identifiable {
        case terms, privacy
        var id: Int { self == .terms ? 1 : 2 }
    }

    @State private var mode: AuthMode = .otp
    @State private var accountInput: String = ""
    @State private var codeInput: String = ""
    @State private var passwordInput: String = ""
    @State private var totpInput: String = ""
    @State private var showPw: Bool = false
    @State private var needTotp: Bool = false
    @State private var agreedLegal: Bool = true
    @State private var busy: Bool = false
    @State private var sendingOtp: Bool = false
    @State private var cooldown: Int = 0
    @State private var errorText: String? = nil
    @State private var sentHint: String? = nil
    @State private var powStatusHint: String? = nil

    // QR state
    @State private var qrImage: NSImage? = nil
    @State private var qrId: String = ""
    @State private var pollSecret: String = ""
    @State private var qrState: String = "loading" // loading | pending | scanned | expired | unavailable
    @State private var qrPollTask: Task<Void, Never>? = nil
    @State private var cooldownTimer: Timer? = nil
    @State private var qrPulse: Bool = false

    // Server modal (double-click brand logo or Cmd+Shift+S)
    @State private var showServerModal: Bool = false
    @State private var serverInput: String = ""
    @State private var serverError: String? = nil

    // Legal document modal
    @State private var legalModal: LegalDocKind? = nil

    private var heading: String {
        switch mode {
        case .register: return "创建账号"
        case .reset: return "重置密码"
        case .otp, .password: return "登录"
        }
    }

    private var subheading: String {
        switch mode {
        case .register: return "使用邮箱注册 Qlink"
        case .password: return "使用邮箱或账号密码继续"
        case .reset: return "验证邮箱后设置新密码"
        case .otp: return "使用邮箱验证码登录"
        }
    }

    private var primaryLabel: String {
        switch mode {
        case .register: return "注册"
        case .reset: return "确认重置"
        case .otp, .password: return "登录"
        }
    }

    var body: some View {
        HStack(spacing: 0) {
            // Left 336pt: Frosted Ice-Blue QR Login Pane
            ZStack {
                LinearGradient(
                    colors: palette.isDark
                        ? [Color(hex: 0x161B26), Color(hex: 0x131722), Color(hex: 0x151A25)]
                        : [Color(hex: 0xF1F5FE), Color(hex: 0xF4F6FC), Color(hex: 0xF2F5FB)],
                    startPoint: .topLeading,
                    endPoint: .bottomTrailing
                )

                // Ambient glow behind QR card
                Circle()
                    .fill(palette.accent.opacity(palette.isDark ? 0.14 : 0.09))
                    .frame(width: 240, height: 240)
                    .blur(radius: 42)
                    .scaleEffect(qrPulse ? 1.06 : 0.96)

                VStack(spacing: 22) {
                    HStack(spacing: 11) {
                        QlinkBrandMark(size: 40, isDark: palette.isDark)
                        Text("Qlink")
                            .font(.system(size: 28, weight: .bold, design: .rounded))
                            .foregroundStyle(palette.textPrimary)
                    }
                    .onTapGesture(count: 2) {
                        openServerSwitcher()
                    }
                    .help("双击或按 ⌘⇧S 配置自定义中继服务器")

                    // QR Card (matches `.qr-card`)
                    ZStack {
                        RoundedRectangle(cornerRadius: 18, style: .continuous)
                            .fill(Color.white)
                            .shadow(color: Color.black.opacity(palette.isDark ? 0.42 : 0.08), radius: 18, y: 8)
                            .overlay(
                                RoundedRectangle(cornerRadius: 18, style: .continuous)
                                    .strokeBorder(palette.borderCard, lineWidth: 1)
                            )

                        if let img = qrImage {
                            Image(nsImage: img)
                                .resizable()
                                .interpolation(.none)
                                .aspectRatio(contentMode: .fit)
                                .padding(14)
                        } else {
                            ProgressView()
                                .controlSize(.regular)
                        }

                        if qrState == "loading" && qrImage != nil {
                            qrOverlay {
                                ProgressView().controlSize(.small)
                                Text("生成二维码...")
                                    .font(.system(size: 12.5, weight: .medium))
                                    .foregroundStyle(palette.isDark ? Color.white : Color(hex: 0x1D1D1F))
                            }
                        } else if qrState == "scanned" {
                            qrOverlay {
                                Image(systemName: "checkmark.circle.fill")
                                    .font(.system(size: 32))
                                    .foregroundStyle(Color(hex: 0x34C759))
                                Text("已扫描")
                                    .font(.system(size: 14, weight: .semibold))
                                    .foregroundStyle(palette.isDark ? Color.white : Color(hex: 0x1D1D1F))
                                Text("请在手机端确认登录")
                                    .font(.system(size: 12))
                                    .foregroundStyle(palette.isDark ? Color.white.opacity(0.75) : Color(hex: 0x6E6E73))
                            }
                        } else if qrState == "expired" || qrState == "unavailable" {
                            qrOverlay {
                                Text(qrState == "expired" ? "二维码已失效" : "暂无法加载二维码")
                                    .font(.system(size: 13, weight: .semibold))
                                    .foregroundStyle(palette.isDark ? Color.white : Color(hex: 0x1D1D1F))
                                Button("点击刷新") {
                                    loadFreshQr()
                                }
                                .buttonStyle(.borderedProminent)
                                .controlSize(.small)
                            }
                        }
                    }
                    .frame(width: 192, height: 192)
                    .onTapGesture {
                        if qrState != "loading" {
                            loadFreshQr()
                            account.showToast("正在刷新登录二维码...")
                        }
                    }

                    HStack(spacing: 6) {
                        Circle()
                            .fill(qrState == "pending" || qrState == "scanned" ? palette.green : palette.orange)
                            .frame(width: 6, height: 6)
                            .scaleEffect(qrPulse ? 1.3 : 0.9)
                        Text("使用手机端 Qlink 扫码登录 · 点击二维码刷新")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textSecondary)
                    }
                    .multilineTextAlignment(.center)
                }
                .padding(.horizontal, 28)
            }
            .frame(width: 336)
            .overlay(alignment: .trailing) {
                Rectangle()
                    .fill(palette.borderHairline)
                    .frame(width: 1)
            }

            // Right Pane: Pure Minimal Apple Auth Form
            ZStack {
                (palette.isDark ? Color(hex: 0x12151C) : Color.white)

                VStack(spacing: 0) {
                    Spacer()

                    VStack(alignment: .leading, spacing: 18) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(heading)
                                .font(.system(size: 26, weight: .bold))
                                .foregroundStyle(palette.textPrimary)
                            Text(subheading)
                                .font(.system(size: 13.5))
                                .foregroundStyle(palette.textSecondary)
                        }

                        // Apple Grouped Rounded Input Card (matches `.login-grouped-card`)
                        VStack(spacing: 0) {
                            HStack {
                                TextField(
                                    mode == .password ? "邮箱或用户名" : "请输入邮箱地址",
                                    text: $accountInput
                                )
                                .textFieldStyle(.plain)
                                .font(.system(size: 14))
                                .onChange(of: accountInput) { _ in
                                    if errorText != nil { errorText = nil }
                                }
                                .onSubmit { submitAuth() }
                            }
                            .padding(.horizontal, 14)
                            .frame(height: 46)

                            if mode == .otp || mode == .register || mode == .reset {
                                Divider().overlay(palette.borderHairline)
                                HStack(spacing: 10) {
                                    TextField("6 位邮箱验证码", text: $codeInput)
                                        .textFieldStyle(.plain)
                                        .font(.system(size: 14, design: .monospaced))
                                        .onChange(of: codeInput) { val in
                                            let filtered = String(val.filter(\.isNumber).prefix(6))
                                            if filtered != val { codeInput = filtered }
                                            if errorText != nil { errorText = nil }
                                        }
                                        .onSubmit { submitAuth() }

                                    Rectangle()
                                        .fill(palette.borderHairline)
                                        .frame(width: 1, height: 20)

                                    Button {
                                        sendCode()
                                    } label: {
                                        if sendingOtp {
                                            ProgressView().controlSize(.small)
                                        } else {
                                            Text(cooldown > 0 ? "\(cooldown)s" : "获取验证码")
                                                .font(.system(size: 13, weight: .medium))
                                                .foregroundStyle(cooldown > 0 ? palette.textTertiary : palette.accent)
                                        }
                                    }
                                    .buttonStyle(.plain)
                                    .disabled(cooldown > 0 || sendingOtp)
                                    .frame(minWidth: 74)
                                }
                                .padding(.horizontal, 14)
                                .frame(height: 46)
                            }

                            if mode == .register || mode == .password || mode == .reset {
                                Divider().overlay(palette.borderHairline)
                                HStack(spacing: 8) {
                                    Group {
                                        if showPw {
                                            TextField(
                                                mode == .password ? "密码" : "设置密码（至少 8 位）",
                                                text: $passwordInput
                                            )
                                        } else {
                                            SecureField(
                                                mode == .password ? "密码" : "设置密码（至少 8 位）",
                                                text: $passwordInput
                                            )
                                        }
                                    }
                                    .textFieldStyle(.plain)
                                    .font(.system(size: 14))
                                    .onChange(of: passwordInput) { _ in
                                        if errorText != nil { errorText = nil }
                                    }
                                    .onSubmit { submitAuth() }

                                    Button {
                                        showPw.toggle()
                                    } label: {
                                        Image(systemName: showPw ? "eye" : "eye.slash")
                                            .font(.system(size: 14))
                                            .foregroundStyle(palette.textTertiary)
                                    }
                                    .buttonStyle(.plain)
                                }
                                .padding(.horizontal, 14)
                                .frame(height: 46)
                            }

                            if needTotp {
                                Divider().overlay(palette.borderHairline)
                                HStack(spacing: 8) {
                                    Image(systemName: "lock.shield.fill")
                                        .font(.system(size: 13))
                                        .foregroundStyle(palette.accent)
                                    TextField("6 位两步验证动态码或 8 位恢复码", text: $totpInput)
                                        .textFieldStyle(.plain)
                                        .font(.system(size: 14, design: .monospaced))
                                        .onChange(of: totpInput) { val in
                                            let filtered = String(val.uppercased().filter { $0.isLetter || $0.isNumber || $0 == "-" }.prefix(9))
                                            if filtered != val { totpInput = filtered }
                                        }
                                        .onSubmit { submitAuth() }
                                }
                                .padding(.horizontal, 14)
                                .frame(height: 46)
                            }
                        }
                        .background(palette.bgInput, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 13, style: .continuous)
                                .strokeBorder(palette.borderCard, lineWidth: 1)
                        )

                        if mode != .register {
                            HStack {
                                Button {
                                    withAnimation(.easeOut(duration: 0.16)) {
                                        needTotp.toggle()
                                        if !needTotp { totpInput = "" }
                                    }
                                } label: {
                                    HStack(spacing: 4) {
                                        Image(systemName: needTotp ? "checkmark.shield.fill" : "shield")
                                            .font(.system(size: 11.5))
                                        Text(needTotp ? "收起两步验证码" : "已开启两步验证？点击提前填写动态码")
                                            .font(.system(size: 11.5, weight: .medium))
                                    }
                                    .foregroundStyle(palette.accent)
                                }
                                .buttonStyle(.plain)
                                Spacer()
                            }
                        }

                        if let msg = errorText ?? powStatusHint ?? sentHint {
                            Text(msg)
                                .font(.system(size: 12.5))
                                .foregroundStyle(errorText != nil ? palette.red : palette.accent)
                                .fixedSize(horizontal: false, vertical: true)
                        }

                        // Primary Button (matches `.login-primary-btn`)
                        Button {
                            submitAuth()
                        } label: {
                            HStack(spacing: 8) {
                                if busy {
                                    ProgressView()
                                        .controlSize(.small)
                                        .tint(.white)
                                }
                                Text(primaryLabel)
                                    .font(.system(size: 14.5, weight: .semibold))
                            }
                            .foregroundStyle(.white)
                            .frame(maxWidth: .infinity)
                            .frame(height: 44)
                            .background(
                                RoundedRectangle(cornerRadius: 12, style: .continuous)
                                    .fill((busy || !agreedLegal) ? palette.accent.opacity(0.58) : palette.accent)
                            )
                        }
                        .buttonStyle(.plain)
                        .disabled(busy)

                        // Mode Switch Links (matches `.login-links-row`)
                        HStack(spacing: 12) {
                            Spacer()
                            switch mode {
                            case .otp:
                                modeLink("使用密码登录") { switchMode(.password) }
                                Text("·").foregroundStyle(palette.textTertiary)
                                modeLink("创建账号") { switchMode(.register) }
                            case .password:
                                modeLink("使用验证码登录") { switchMode(.otp) }
                                Text("·").foregroundStyle(palette.textTertiary)
                                modeLink("创建账号") { switchMode(.register) }
                                Text("·").foregroundStyle(palette.textTertiary)
                                modeLink("忘记密码") { switchMode(.reset) }
                            case .register:
                                Text("已有账号？")
                                    .font(.system(size: 12.5))
                                    .foregroundStyle(palette.textSecondary)
                                modeLink("返回登录") { switchMode(.otp) }
                            case .reset:
                                modeLink("返回登录") { switchMode(.password) }
                            }
                            Spacer()
                        }
                    }
                    .frame(width: 344)

                    Spacer()

                    // Bottom-Anchored Agreement Bar + Server Node Link
                    VStack(spacing: 10) {
                        HStack(spacing: 7) {
                            Button {
                                agreedLegal.toggle()
                                if agreedLegal && errorText == "请先阅读并同意《用户协议》与《隐私政策》" {
                                    errorText = nil
                                }
                            } label: {
                                ZStack {
                                    RoundedRectangle(cornerRadius: 5, style: .continuous)
                                        .fill(agreedLegal ? palette.accent : Color.clear)
                                        .frame(width: 16, height: 16)
                                        .overlay(
                                            RoundedRectangle(cornerRadius: 5, style: .continuous)
                                                .strokeBorder(agreedLegal ? palette.accent : palette.textTertiary, lineWidth: 1.4)
                                        )
                                    if agreedLegal {
                                        Image(systemName: "checkmark")
                                            .font(.system(size: 9.5, weight: .bold))
                                            .foregroundStyle(.white)
                                    }
                                }
                            }
                            .buttonStyle(.plain)

                            HStack(spacing: 2) {
                                Text("同意")
                                    .foregroundStyle(palette.textSecondary)
                                Button("《用户协议》") {
                                    legalModal = .terms
                                }
                                .buttonStyle(.plain)
                                .foregroundStyle(palette.accent)
                                Text("与")
                                    .foregroundStyle(palette.textSecondary)
                                Button("《隐私政策》") {
                                    legalModal = .privacy
                                }
                                .buttonStyle(.plain)
                                .foregroundStyle(palette.accent)
                            }
                            .font(.system(size: 12))
                        }

                        HStack {
                            Text("端到端 Ed25519 加密 · 四级免费直连")
                                .font(.system(size: 11))
                                .foregroundStyle(palette.textTertiary)
                            Spacer()
                            Button("服务器节点 (⌘⇧S)") {
                                openServerSwitcher()
                            }
                            .buttonStyle(.plain)
                            .font(.system(size: 11))
                            .foregroundStyle(palette.textTertiary)
                        }
                    }
                    .padding(.horizontal, 28)
                    .padding(.bottom, 16)
                }
            }
        }
        .ignoresSafeArea(.container, edges: .top)
        .onAppear {
            loadFreshQr()
            withAnimation(.easeInOut(duration: 1.4).repeatForever(autoreverses: true)) {
                qrPulse = true
            }
        }
        .onDisappear {
            qrPollTask?.cancel()
            cooldownTimer?.invalidate()
        }
        .onReceive(NotificationCenter.default.publisher(for: .qlinkToggleServerModal)) { _ in
            if showServerModal {
                showServerModal = false
            } else {
                openServerSwitcher()
            }
        }
        .sheet(item: $legalModal) { item in
            MacLegalDocumentModal(
                kind: item == .terms ? .terms : .privacy,
                palette: palette,
                showAgreeButton: true,
                onAgree: {
                    agreedLegal = true
                    if errorText == "请先阅读并同意《用户协议》与《隐私政策》" {
                        errorText = nil
                    }
                },
                onClose: { legalModal = nil }
            )
        }
        .sheet(isPresented: $showServerModal) {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("中继服务器地址")
                        .font(.system(size: 15.5, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    Spacer()
                    Button { showServerModal = false } label: {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(palette.textTertiary)
                    }
                    .buttonStyle(.plain)
                }
                Text("输入自建或私有 Qlink Hub 地址（支持 https:// 或域名）")
                    .font(.system(size: 12))
                    .foregroundStyle(palette.textSecondary)
                TextField("https://8.156.41.13", text: $serverInput)
                    .textFieldStyle(.roundedBorder)
                    .font(.system(size: 13, design: .monospaced))
                if let serverError {
                    Text(serverError)
                        .font(.system(size: 12))
                        .foregroundStyle(palette.red)
                }
                HStack {
                    Button("恢复默认") {
                        serverInput = HubAccountClient.defaultHubHttp
                        serverError = nil
                    }
                    Spacer()
                    Button("取消") { showServerModal = false }
                    Button("保存并切换") {
                        let check = qValidateHubHttpUrl(serverInput)
                        guard check.ok else {
                            serverError = check.error
                            return
                        }
                        account.hubHttp = check.value
                        showServerModal = false
                        loadFreshQr()
                        account.showToast("已切换中继服务器")
                    }
                    .buttonStyle(.borderedProminent)
                }
            }
            .padding(20)
            .frame(width: 420)
        }
    }

    @ViewBuilder
    private func qrOverlay<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        VStack(spacing: 6) {
            content()
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(
            (palette.isDark ? Color(hex: 0x161B26, alpha: 0.92) : Color.white.opacity(0.92)),
            in: RoundedRectangle(cornerRadius: 18, style: .continuous)
        )
    }

    private func openServerSwitcher() {
        serverInput = account.hubHttp
        serverError = nil
        showServerModal = true
    }

    private func modeLink(_ title: String, action: @escaping () -> Void) -> some View {
        Button(title, action: action)
            .buttonStyle(.plain)
            .font(.system(size: 12.5, weight: .medium))
            .foregroundStyle(palette.accent)
    }

    private func switchMode(_ next: AuthMode) {
        mode = next
        errorText = nil
        sentHint = nil
        powStatusHint = nil
        codeInput = ""
        passwordInput = ""
        totpInput = ""
        needTotp = false
        showPw = false
    }

    private func isTotpChallengeError(_ msg: String) -> Bool {
        msg.contains("TOTP_REQUIRED")
            || msg.contains("动态验证码")
            || msg.contains("两步验证")
            || msg.contains("2FA")
    }

    private func isValidTotpOrRecovery(_ raw: String) -> Bool {
        let v = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if v.count == 6 && v.allSatisfy(\.isNumber) { return true }
        let stripped = v.replacingOccurrences(of: "-", with: "")
        return stripped.count == 8 && stripped.allSatisfy { $0.isLetter || $0.isNumber }
    }

    private func loadFreshQr() {
        qrPollTask?.cancel()
        qrState = "loading"
        qrPollTask = Task {
            do {
                let created = try await account.createQrSession()
                await MainActor.run {
                    self.qrId = created.qr_id
                    self.pollSecret = created.poll_secret
                    self.qrImage = QQrImageGenerator.makeImage(from: created.qr_uri, size: 176)
                    self.qrState = "pending"
                }
                while !Task.isCancelled {
                    try? await Task.sleep(nanoseconds: 1_600_000_000)
                    if Task.isCancelled { break }
                    let st = try await account.pollQrStatus(qrId: created.qr_id, pollSecret: created.poll_secret)
                    if st.status == "scanned" {
                        await MainActor.run { self.qrState = "scanned" }
                    } else if st.status == "expired" {
                        await MainActor.run { self.qrState = "expired" }
                        break
                    } else if st.status == "confirmed", let tok = st.token, let u = st.user {
                        await account.finishAuth(token: tok, user: u)
                        break
                    }
                }
            } catch {
                if !Task.isCancelled {
                    await MainActor.run { self.qrState = "unavailable" }
                }
            }
        }
    }

    private func sendCode() {
        let email = accountInput.trimmingCharacters(in: .whitespacesAndNewlines)
        if let invalid = qValidateEmailOnly(email) {
            errorText = invalid
            return
        }
        sendingOtp = true
        errorText = nil
        sentHint = nil
        powStatusHint = "正在请求验证码（若触发安全校验将自动完成 PoW 验证）..."
        Task {
            do {
                let purpose = mode == .reset ? "reset" : "login"
                let res = try await account.sendEmailCode(email: email, purpose: purpose)
                await MainActor.run {
                    sendingOtp = false
                    powStatusHint = nil
                    let target = res.masked_target ?? email
                    sentHint = "验证码已发送至邮箱 \(target)"
                    account.showToast("验证码已发送至 \(target)")
                    cooldown = 60
                    cooldownTimer?.invalidate()
                    cooldownTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { t in
                        Task { @MainActor in
                            if cooldown > 0 { cooldown -= 1 }
                            else { t.invalidate() }
                        }
                    }
                }
            } catch {
                await MainActor.run {
                    sendingOtp = false
                    powStatusHint = nil
                    errorText = error.localizedDescription
                }
            }
        }
    }

    private func submitAuth() {
        errorText = nil
        guard agreedLegal else {
            errorText = "请先阅读并同意《用户协议》与《隐私政策》"
            return
        }
        let acc = accountInput.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanCode = codeInput.trimmingCharacters(in: .whitespacesAndNewlines)

        switch mode {
        case .otp:
            if let invalid = qValidateEmailOnly(acc) { errorText = invalid; return }
            guard cleanCode.count == 6, cleanCode.allSatisfy(\.isNumber) else {
                errorText = "请输入 6 位数字验证码"
                return
            }
            if needTotp && !isValidTotpOrRecovery(totpInput) {
                errorText = "请输入 6 位动态码或 8 位恢复码"
                return
            }
        case .register:
            if let invalid = qValidateEmailOnly(acc) { errorText = invalid; return }
            guard cleanCode.count == 6, cleanCode.allSatisfy(\.isNumber) else {
                errorText = "请输入 6 位数字验证码"
                return
            }
            guard passwordInput.count >= 8 else {
                errorText = "请设置至少 8 位密码"
                return
            }
        case .password:
            guard !acc.isEmpty else {
                errorText = "请输入邮箱或用户名"
                return
            }
            if let phoneCheck = qValidateEmailOnly(acc), phoneCheck.contains("手机号") {
                errorText = phoneCheck
                return
            }
            guard !passwordInput.isEmpty else {
                errorText = "请输入密码"
                return
            }
            if needTotp && !isValidTotpOrRecovery(totpInput) {
                errorText = "请输入 6 位动态码或 8 位恢复码"
                return
            }
        case .reset:
            if let invalid = qValidateEmailOnly(acc) { errorText = invalid; return }
            guard cleanCode.count == 6, cleanCode.allSatisfy(\.isNumber) else {
                errorText = "请输入 6 位数字验证码"
                return
            }
            guard passwordInput.count >= 8 else {
                errorText = "请设置至少 8 位新密码"
                return
            }
            if needTotp && !isValidTotpOrRecovery(totpInput) {
                errorText = "请输入 6 位动态码或 8 位恢复码"
                return
            }
        }

        let cleanTotp = totpInput.trimmingCharacters(in: .whitespacesAndNewlines)
        let totpOpt: String? = cleanTotp.isEmpty ? nil : cleanTotp

        busy = true
        powStatusHint = "正在安全验证并登录..."
        Task {
            do {
                switch mode {
                case .otp:
                    try await account.loginWithCode(email: acc, code: cleanCode, totpCode: totpOpt)
                case .password:
                    try await account.loginWithPassword(username: acc, password: passwordInput, totpCode: totpOpt)
                case .register:
                    try await account.registerAccount(email: acc, password: passwordInput, code: cleanCode)
                    await MainActor.run { account.showToast("账号创建成功，欢迎使用 Qlink") }
                case .reset:
                    try await account.resetPassword(email: acc, code: cleanCode, newPassword: passwordInput, totpCode: totpOpt)
                    await MainActor.run { account.showToast("密码已重置并自动登录") }
                }
                await MainActor.run {
                    busy = false
                    powStatusHint = nil
                }
            } catch {
                await MainActor.run {
                    busy = false
                    powStatusHint = nil
                    let msg = error.localizedDescription
                    if isTotpChallengeError(msg) {
                        needTotp = true
                    }
                    if (mode == .otp || mode == .reset) && needTotp && (msg.contains("已过期") || msg.contains("不存在")) {
                        errorText = "邮箱验证码已被首次校验消耗，请保持 2FA 动态码已填写，重新获取一次邮箱验证码后再点击登录。"
                    } else {
                        errorText = msg.replacingOccurrences(of: "TOTP_REQUIRED:", with: "").trimmingCharacters(in: .whitespaces)
                    }
                }
            }
        }
    }
}
#endif
