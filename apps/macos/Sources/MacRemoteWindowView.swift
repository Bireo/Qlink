#if os(macOS)
import AppKit
import AVFoundation
import Carbon.HIToolbox
import QlinkCore
import SwiftUI

/// Existing first-frame overlay presentation, derived from typed transport state.
/// Host failure detail is localized in the existing status chip; it is not a retry signal.
struct MacFirstFramePresentation: Equatable {
    let primaryText: String
    let errorMessage: String?
    let terminal: Bool

    /// After an earlier frame, only a current connected producer's explicit
    /// startup failure may cover the old picture. A recoverable or stale signal may not.
    static func shouldShow(hasFirstFrame: Bool, connected: Bool, captureReason: String) -> Bool {
        !hasFirstFrame || (connected &&
            captureReason.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("capture_start_failed:"))
    }

    static func resolve(status: String, connected: Bool, attemptActive: Bool,
                        authChallenge: Bool, authError: String?, captureReason: String) -> Self {
        let fallback = connected ? "正在同步远程画面..." : "连接已结束"
        let text = status.trimmingCharacters(in: .whitespacesAndNewlines)
        let auth = authError?.trimmingCharacters(in: .whitespacesAndNewlines)
        if authChallenge {
            // An active verification challenge has its own existing sheet.
            return Self(primaryText: text.isEmpty ? "等待协助验证" : text,
                        errorMessage: auth, terminal: false)
        }
        if !connected {
            if attemptActive {
                return Self(primaryText: text.isEmpty ? "正在连接..." : text,
                            errorMessage: auth, terminal: false)
            }
            // The remote window is launched after connect() is invoked.
            // Inactive + disconnected means no automatic connection work remains.
            return Self(primaryText: auth.flatMap { $0.isEmpty ? nil : $0 } ??
                            (text.isEmpty ? fallback : text),
                        errorMessage: nil, terminal: true)
        }
        let reason = captureReason.trimmingCharacters(in: .whitespacesAndNewlines)
        if reason.hasPrefix("capture_start_failed:") {
            let message: String
            if reason.hasPrefix("capture_start_failed:capture_open:") {
                message = "被控端画面采集无法启动"
            } else if reason.hasPrefix("capture_start_failed:encoder_open:") {
                message = "被控端视频编码器无法启动"
            } else {
                message = "被控端视频启动失败"
            }
            return Self(primaryText: message, errorMessage: nil, terminal: true)
        }
        // A live transport may be waiting on capture or a keyframe. Do not
        // conflate those recoverable warnings with a terminal startup failure.
        let activeText: String
        if reason == "winlogon_requires_service" {
            activeText = "被控端需要系统服务权限"
        } else if reason.hasPrefix("first_frame_timeout:no_encoder:") {
            activeText = "被控端视频编码器暂未就绪"
        } else if reason.hasPrefix("first_frame_timeout:") {
            activeText = "被控端画面采集超时"
        } else {
            activeText = text.isEmpty ? fallback : text
        }
        return Self(primaryText: activeText, errorMessage: nil, terminal: false)
    }
}

/// Tracks only the challenge receipt owning the in-memory text field, never its
/// contents. The displayed receipt must still be the bridge's current challenge.
struct MacAssistDraftOwner<Receipt: Equatable> {
    private(set) var receipt: Receipt? = nil

    @discardableResult
    mutating func synchronize(to next: Receipt?) -> Bool {
        guard receipt != next else { return false }
        receipt = next
        return true
    }

    func isCurrent(displayed: Receipt, latest: Receipt?, required: Bool) -> Bool {
        required && latest == displayed
    }

    func permitsSubmission(displayed: Receipt, latest: Receipt?, required: Bool) -> Bool {
        receipt == displayed && isCurrent(displayed: displayed, latest: latest, required: required)
    }

    /// A stale accepted-submit callback may clear only its own draft.
    @discardableResult
    mutating func clear(for displayed: Receipt) -> Bool {
        guard receipt == displayed else { return false }
        receipt = nil
        return true
    }
}

struct MacRemoteWindowView: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var account: MacAccountStore
    let targetDeviceId: String
    let targetDisplayName: String
    let forceRelay: Bool
    var initialViewOnly: Bool = false
    var initialPrivacyScreen: Bool = false
    var initialMuteHost: Bool = false
    var initialGamepad: Bool = false
    var initialMic: Bool = false
    var onDisconnect: () -> Void

    @Environment(\.dismiss) private var dismiss
    @Environment(\.openWindow) private var openWindow
    @Environment(\.colorScheme) private var systemColorScheme

    @StateObject private var session = MacRemoteSessionState()
    @State private var assistCodeInput: String = ""
    @State private var assistDraftOwner = MacAssistDraftOwner<AssistChallengeReceipt>()
    @State private var lastClipboardSyncText: String = ""
    @State private var lastPasteboardChangeCount: Int = NSPasteboard.general.changeCount
    @State private var clipboardTimer: Timer? = nil
    @State private var hostWindow: NSWindow? = nil
    @State private var windowObservers: [NSObjectProtocol] = []
    @State private var localShortcutMonitor: Any? = nil
    @State private var appliedInitialRemoteActions: Bool = false
    @State private var autoUnlockSentForCurrentLock: Bool = false
    @State private var didCleanupSession: Bool = false
    @State private var activeForceRelay: Bool = false
    @State private var gamepadBridge = MacGamepadBridge()

    private var isAuditCapsuleMode: Bool {
        #if DEBUG
        if targetDeviceId.hasPrefix("audit-") {
            return true
        }
        if ProcessInfo.processInfo.environment["QLINK_UI_AUDIT"]?.lowercased() == "remote_capsule" {
            return true
        }
        let args = CommandLine.arguments
        if let idx = args.firstIndex(of: "--ui-audit"), idx + 1 < args.count {
            return args[idx + 1].trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == "remote_capsule"
        }
        return false
        #else
        return false
        #endif
    }

    private var targetDeviceRecord: AccountDevice? {
        account.devices.first(where: { $0.device_id == targetDeviceId })
    }

    private var targetOsName: String {
        targetDeviceRecord?.os_name ?? "Windows"
    }

    private var resolvedPalette: QPalette {
        let isDark: Bool
        switch account.themeMode {
        case .light: isDark = false
        case .dark: isDark = true
        case .system: isDark = (systemColorScheme == .dark)
        }
        return QPalette(isDark: isDark)
    }

    var body: some View {
        GeometryReader { geo in
            ZStack {
                Color.black.ignoresSafeArea()

                HStack(spacing: 0) {
                    ZStack {
                        #if DEBUG
                        if isAuditCapsuleMode && !bridge.hasFirstVideoFrame {
                            auditSimulatedRemoteDesktop
                        }
                        #endif

                        MacVideoDisplayView(
                            controller: bridge.videoController,
                            bridge: bridge,
                            mapCommandToCtrl: session.mapCommandToCtrl,
                            keyMapping: account.macKeyMapping,
                            inputEnabled: !session.viewOnly,
                            scaleFill: session.scaleFill,
                            mouseLocked: session.mouseLocked,
                            cursorShapeId: bridge.cursorShapeId,
                            remoteCursorVisible: bridge.remoteCursorVisible,
                            annotateMode: session.annotateMode,
                            annotationColorArgb: session.annotationColor.rawValue,
                            annotationThickness: session.annotationThickness,
                            completedStrokes: session.annotationStrokes,
                            onExitMouseLock: {
                                if session.mouseLocked {
                                    session.mouseLocked = false
                                    session.showFeedback("已退出游戏锁鼠模式")
                                }
                            },
                            onCompleteAnnotationStroke: { pts in
                                session.appendCompletedStroke(pts, bridge: bridge)
                            },
                            onDisplayPropertiesChanged: { scale, maxHz in
                                if abs(session.localBackingScaleFactor - scale) > 0.001 {
                                    session.localBackingScaleFactor = scale
                                }
                                if session.localScreenRefreshHz != maxHz {
                                    session.localScreenRefreshHz = maxHz
                                }
                            }
                        )
                        .opacity((!bridge.hasFirstVideoFrame && isAuditCapsuleMode) ? 0.01 : 1.0)

                        if session.hostUpdateActive && !isAuditCapsuleMode {
                            MacBlackHostUpdateOverlay(
                                statusText: session.hostUpdateStatusText,
                                progress: session.hostUpdateProgress,
                                stageIndex: session.hostUpdateStageIndex,
                                failed: session.hostUpdateFailed,
                                onDismiss: { session.dismissRemoteHostUpdate() },
                                onExit: {
                                    session.dismissRemoteHostUpdate()
                                    exitRemoteSession()
                                }
                            )
                            .transition(.opacity)
                        } else if !isAuditCapsuleMode && MacFirstFramePresentation.shouldShow(
                            hasFirstFrame: bridge.hasFirstVideoFrame,
                            connected: bridge.isConnected,
                            captureReason: bridge.captureBlockedReason
                        ) {
                            let firstFrame = MacFirstFramePresentation.resolve(
                                status: bridge.statusText,
                                connected: bridge.isConnected,
                                attemptActive: bridge.connectionAttemptActive,
                                authChallenge: bridge.authChallengeRequired,
                                authError: bridge.authRejectedMessage,
                                captureReason: bridge.captureBlockedReason
                            )
                            MacRemoteConnectingOverlay(
                                statusText: firstFrame.primaryText,
                                targetDeviceId: targetDeviceId,
                                targetDisplayName: targetDisplayName,
                                isConnected: bridge.isConnected,
                                authChallengeRequired: bridge.authChallengeRequired,
                                errorMessage: firstFrame.errorMessage,
                                onCancel: { exitRemoteSession() }
                            )
                            // Restart the existing overlay only on a terminal/active
                            // transition and leave terminal arcs static, not an endless spinner.
                            .id(firstFrame.terminal)
                            .transaction { transaction in
                                if firstFrame.terminal {
                                    transaction.animation = nil
                                    transaction.disablesAnimations = true
                                }
                            }
                            .transition(.opacity)
                        } else {
                            connectedOverlays(in: CGSize(
                                width: session.showFileDrawer ? max(400, geo.size.width - 360) : geo.size.width,
                                height: geo.size.height
                            ))
                        }

                        if bridge.authChallengeRequired, let displayed = bridge.assistChallengeReceipt {
                            MacAssistCodeModal(
                                codeInput: Binding(
                                    get: {
                                        assistDraftOwner.permitsSubmission(
                                            displayed: displayed, latest: bridge.assistChallengeReceipt,
                                            required: bridge.authChallengeRequired
                                        ) ? assistCodeInput : ""
                                    },
                                    set: { value in
                                        guard assistDraftOwner.isCurrent(
                                            displayed: displayed, latest: bridge.assistChallengeReceipt,
                                            required: bridge.authChallengeRequired
                                        ) else { return }
                                        if assistDraftOwner.synchronize(to: displayed) {
                                            assistCodeInput = ""
                                        }
                                        assistCodeInput = value
                                    }
                                ),
                                onCancel: {
                                    guard assistDraftOwner.isCurrent(
                                        displayed: displayed, latest: bridge.assistChallengeReceipt,
                                        required: bridge.authChallengeRequired
                                    ) else { return }
                                    clearAssistDraft(for: displayed)
                                    exitRemoteSession()
                                },
                                onSubmit: { submitAssist(for: displayed) }
                            )
                            .id(displayed)
                        }
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)

                    if session.showFileDrawer {
                        Divider()
                        VStack(spacing: 0) {
                            HStack {
                                Label("远程文件传输", systemImage: "folder.fill")
                                    .font(.system(size: 13.5, weight: .semibold))
                                Spacer()
                                Button {
                                    withAnimation(.easeInOut(duration: 0.2)) {
                                        session.showFileDrawer = false
                                    }
                                } label: {
                                    Image(systemName: "xmark.circle.fill")
                                        .foregroundStyle(.secondary)
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 10)
                            Divider()
                            MacFileTransferView(
                                bridge: bridge,
                                account: account,
                                palette: resolvedPalette,
                                initialDeviceId: targetDeviceId,
                                isCompactDrawer: true
                            )
                        }
                        .frame(width: 360)
                        .background(.regularMaterial)
                        .transition(.move(edge: .trailing))
                    }
                }
            }
        }
        .background(MacWindowAccessor { win in
            guard !didCleanupSession else { return }
            if hostWindow !== win {
                hostWindow = win
                installWindowObservers(for: win)
            }
        })
        .frame(minWidth: 960, minHeight: 620)
        .navigationTitle("Qlink 远控 — \(targetDisplayName.isEmpty ? targetDeviceId : targetDisplayName)")
        .sheet(isPresented: $session.showPortForwardModal) {
            MacPortForwardModal(
                bridge: bridge,
                account: account,
                device: resolvedDeviceForModal(),
                palette: resolvedPalette,
                onClose: { session.showPortForwardModal = false }
            )
        }
        .sheet(isPresented: Binding(
            get: { session.activePopup == .sessionInfo },
            set: { open in if !open && session.activePopup == .sessionInfo { session.closePopup() } }
        )) {
            MacSessionInfoModal(
                bridge: bridge,
                targetDeviceId: targetDeviceId,
                targetDisplayName: targetDisplayName,
                onClose: { session.closePopup() }
            )
        }
        .onAppear {
            synchronizeAssistDraft()
            setupSessionOnAppear()
        }
        .onChange(of: bridge.assistChallengeReceipt) { _ in synchronizeAssistDraft() }
        .onChange(of: bridge.authChallengeRequired) { _ in synchronizeAssistDraft() }
        .onChange(of: bridge.isConnected) { connected in
            if connected {
                applyInitialRemoteActionsIfConnected()
                if bridge.hostSessionLocked {
                    triggerAutoUnlockIfNeeded(force: false)
                }
            } else {
                autoUnlockSentForCurrentLock = false
                if session.hostUpdateActive && session.hostUpdateAwaitingReconnect {
                    session.hostUpdateSawDisconnect = true
                    session.hostUpdateStageIndex = 4
                    session.hostUpdateStatusText = "被控端安装重启中，正在自动重连..."
                }
            }
        }
        .onChange(of: bridge.hostStatusMessageSeq) { _ in
            session.handleHostStatusMessage(bridge.lastHostStatusMessage)
        }
        .onChange(of: bridge.hasFirstVideoFrame) { _ in finishRemoteHostUpdateIfVerified() }
        .onChange(of: bridge.hostAppVersion) { _ in finishRemoteHostUpdateIfVerified() }
        .task(id: session.hostUpdateAwaitingReconnect) {
            guard session.hostUpdateActive && session.hostUpdateAwaitingReconnect && !isAuditCapsuleMode else { return }
            let startedAt = ProcessInfo.processInfo.systemUptime
            while !Task.isCancelled && session.hostUpdateActive && session.hostUpdateAwaitingReconnect {
                try? await Task.sleep(nanoseconds: 3_500_000_000)
                guard !Task.isCancelled && session.hostUpdateActive && session.hostUpdateAwaitingReconnect else { break }
                finishRemoteHostUpdateIfVerified()
                guard session.hostUpdateActive && session.hostUpdateAwaitingReconnect else { break }
                if ProcessInfo.processInfo.systemUptime - startedAt > 120 {
                    session.hostUpdateFailed = true
                    session.hostUpdateAwaitingReconnect = false
                    session.hostUpdateStatusText = bridge.isConnected && bridge.hasFirstVideoFrame
                        ? "已恢复连接，更新版本未确认"
                        : "等待被控端重启超时，请检查被控电脑状态"
                    break
                }
                if !bridge.isConnected && !bridge.connectionAttemptActive {
                    session.hostUpdateSawDisconnect = true
                    session.hostUpdateStageIndex = 4
                    session.hostUpdateStatusText = "等待被控端重启完成，正在自动重连..."
                    bridge.connect(
                        hubUrl: HubAccountClient.httpToWs(account.hubHttp),
                        targetId: targetDeviceId,
                        forceRelay: activeForceRelay,
                        relayAssist: session.relayAssist,
                        allowPureRelay: account.allowPureRelayFromHub
                    )
                }
            }
        }
        .onChange(of: bridge.hostSessionLocked) { locked in
            if locked {
                triggerAutoUnlockIfNeeded(force: false)
            } else {
                autoUnlockSentForCurrentLock = false
                session.unlockFailureBanner = nil
            }
        }
        .onDisappear {
            _ = assistDraftOwner.synchronize(to: nil)
            assistCodeInput = ""
            cleanupSessionOnDisappear()
        }
    }

    // MARK: - Connected Overlays (Toolbar / 408×508 Control Hub / Net HUD / Annotation / Nudge)

    @ViewBuilder
    private func connectedOverlays(in viewportSize: CGSize) -> some View {
        let actions = buildActionHandler()

        ZStack {
            // 1. 4 形态浮动控制栏
            MacFloatingControlBar(
                bridge: bridge,
                session: session,
                containerSize: viewportSize,
                isAuditMode: isAuditCapsuleMode,
                actions: actions
            )

            // 2. 左上角 Net HUD 紧凑实时浮层
            if session.showNetHud {
                VStack {
                    HStack {
                        MacRemoteNetHudOverlay(
                            bridge: bridge,
                            session: session,
                            isAuditMode: isAuditCapsuleMode
                        ) {
                            session.toggleControlHub(tab: .network)
                        }
                        .padding(.leading, hudLeadingInset)
                        .padding(.top, hudTopInset(for: viewportSize))
                        Spacer()
                    }
                    Spacer()
                }
                .transition(.opacity.combined(with: .move(edge: .top)))
            }

            // 3. 屏幕批注浮动工具条
            if session.annotateMode {
                VStack {
                    Spacer()
                    MacAnnotationToolbar(
                        session: session,
                        onUndo: { session.undoLastAnnotation() },
                        onClear: { session.clearAllAnnotations(bridge: bridge) },
                        onClose: { session.annotateMode = false }
                    )
                    .padding(.bottom, 22)
                }
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }

            // 4. 408×508 7-Tab 悬浮胶囊控制中心
            if case .controlHub = session.activePopup {
                MacViewerControlHub(
                    bridge: bridge,
                    session: session,
                    targetDeviceId: targetDeviceId,
                    targetOsName: targetOsName,
                    isAuditMode: isAuditCapsuleMode,
                    actions: actions
                )
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: controlHubAlignment)
                .padding(controlHubInsets)
                .transition(.scale(scale: 0.96).combined(with: .opacity))
            }

            // 5. Nudge 让权提醒横幅 + 游戏锁鼠提示 + 操作反馈胶囊
            VStack(spacing: 8) {
                if !account.activeNudges.isEmpty {
                    ForEach(account.activeNudges) { nudge in
                        MacRemoteNudgeBanner(
                            nudge: nudge,
                            onDismiss: { account.dismissNudge(id: nudge.id) },
                            onReleaseControl: { exitRemoteSession() }
                        )
                        .frame(maxWidth: 520)
                    }
                }

                if session.mouseLocked {
                    HStack(spacing: 8) {
                        Image(systemName: "cursorarrow.and.square.on.square.dashed")
                            .foregroundStyle(Color(hex: 0x64D2FF))
                        Text("已锁定鼠标（相对位移模式）· 按 Esc 或 ⌃⌥⇧ 退出锁定")
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(.white)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 7)
                    .macGlassSurface(in: Capsule(), interactive: false, tint: Color.black.opacity(0.36), borderColor: Color.white.opacity(0.16), borderWidth: 0.8)
                }

                if let micErr = session.micFailureBanner {
                    HStack(spacing: 10) {
                        Image(systemName: "mic.slash.fill")
                            .font(.system(size: 13))
                            .foregroundStyle(Color(hex: 0xFF9F0A))
                        Text(micErr)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(.white)
                            .fixedSize(horizontal: false, vertical: true)
                        Spacer(minLength: 4)
                        if micErr.contains("权限") || MacSystemServices.shared.microphoneAuthorizationStatus() != .authorized {
                            Button("前往麦克风设置") {
                                MacSystemServices.shared.openSystemPrivacyPane(.microphone)
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.mini)
                        }
                        Button {
                            session.micFailureBanner = nil
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(Color.white.opacity(0.7))
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .frame(maxWidth: 560)
                    .background(Color(red: 0.14, green: 0.11, blue: 0.08).opacity(0.92), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color(hex: 0xFF9F0A).opacity(0.45), lineWidth: 0.9))
                    .shadow(color: Color.black.opacity(0.32), radius: 12, y: 4)
                }

                if let unlockErr = session.unlockFailureBanner {
                    HStack(spacing: 10) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.system(size: 13))
                            .foregroundStyle(Color(hex: 0xFF6961))
                        Text(unlockErr)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(.white)
                            .fixedSize(horizontal: false, vertical: true)
                        Spacer(minLength: 4)
                        if bridge.hostSessionLocked && session.autoUnlockConfigured && !session.viewOnly {
                            Button("重试解锁") {
                                session.unlockFailureBanner = nil
                                triggerAutoUnlockIfNeeded(force: true)
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.mini)
                        }
                        Button {
                            session.unlockFailureBanner = nil
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(Color.white.opacity(0.7))
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .frame(maxWidth: 580)
                    .background(Color(red: 0.16, green: 0.09, blue: 0.10).opacity(0.92), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Color(hex: 0xFF6961).opacity(0.45), lineWidth: 0.9))
                    .shadow(color: Color.black.opacity(0.32), radius: 12, y: 4)
                }

                if let msg = session.feedbackBanner {
                    Text(msg)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 7)
                        .macGlassSurface(in: Capsule(), interactive: false, tint: Color.black.opacity(0.34), borderColor: Color.white.opacity(0.15), borderWidth: 0.8)
                        .shadow(color: Color.black.opacity(0.28), radius: 10, y: 4)
                }

                Spacer()
            }
            .padding(.top, 58)
            .padding(.horizontal, 20)
        }
        .animation(.spring(response: 0.25, dampingFraction: 0.88), value: session.activePopup)
        .animation(.easeInOut(duration: 0.18), value: session.showNetHud)
        .animation(.easeInOut(duration: 0.18), value: session.annotateMode)
    }

    private var hudLeadingInset: CGFloat {
        (session.uiConfig.mode != .topBar && session.uiConfig.sideEdge == .left) ? 62 : 14
    }

    private func hudTopInset(for viewportSize: CGSize) -> CGFloat {
        let topBarVisible = session.uiConfig.pinned || session.activePopup != .none
        if session.uiConfig.mode == .topBar
            && topBarVisible
            && (session.uiConfig.topbarAlign == .left
                || (session.uiConfig.topbarAlign == .center && viewportSize.width < 1500)) {
            return 56
        }
        return 12
    }

    private var controlHubAlignment: Alignment {
        switch session.uiConfig.mode {
        case .topBar:
            switch session.uiConfig.topbarAlign {
            case .left: return .topLeading
            case .right: return .topTrailing
            case .center, .custom: return .top
            }
        case .sideRail, .floatingBall:
            return session.uiConfig.sideEdge == .left ? .leading : .trailing
        }
    }

    private var controlHubInsets: EdgeInsets {
        switch session.uiConfig.mode {
        case .topBar:
            return EdgeInsets(top: 56, leading: 14, bottom: 14, trailing: 14)
        case .sideRail, .floatingBall:
            let leftPad: CGFloat = session.uiConfig.sideEdge == .left ? 62 : 14
            let rightPad: CGFloat = session.uiConfig.sideEdge == .right ? 62 : 14
            return EdgeInsets(top: 14, leading: leftPad, bottom: 14, trailing: rightPad)
        }
    }

    // MARK: - Debug UI Audit Simulated Desktop Backdrop

    #if DEBUG
    private var auditSimulatedRemoteDesktop: some View {
        ZStack {
            LinearGradient(
                colors: [
                    Color(red: 0.08, green: 0.13, blue: 0.24),
                    Color(red: 0.11, green: 0.22, blue: 0.38),
                    Color(red: 0.06, green: 0.10, blue: 0.18),
                ],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
            .ignoresSafeArea()

            Circle()
                .fill(Color(hex: 0x0A84FF).opacity(0.28))
                .frame(width: 420, height: 420)
                .blur(radius: 90)
                .offset(x: -180, y: -110)

            Circle()
                .fill(Color(hex: 0x38BDF8).opacity(0.22))
                .frame(width: 360, height: 360)
                .blur(radius: 80)
                .offset(x: 190, y: 120)

            // 模拟远端桌面窗口纹理，便于审查 408×508 Liquid Glass 透视毛玻璃效果
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 10) {
                    Circle().fill(Color.red.opacity(0.75)).frame(width: 10, height: 10)
                    Circle().fill(Color.yellow.opacity(0.75)).frame(width: 10, height: 10)
                    Circle().fill(Color.green.opacity(0.75)).frame(width: 10, height: 10)
                    Text("STUDIO-WORKSTATION — Windows 11 Pro (3840×2160)")
                        .font(.system(size: 12, weight: .medium, design: .monospaced))
                        .foregroundStyle(Color.white.opacity(0.75))
                    Spacer()
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(Color.white.opacity(0.06))

                HStack(spacing: 16) {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(Color.white.opacity(0.08))
                        .frame(width: 180, height: 220)
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(Color.white.opacity(0.06))
                        .frame(maxWidth: .infinity)
                        .frame(height: 220)
                }
                .padding(.horizontal, 16)
                .padding(.bottom, 16)
            }
            .frame(width: 680, height: 310)
            .background(Color.black.opacity(0.32), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(Color.white.opacity(0.14), lineWidth: 1))
        }
    }
    #endif

    // MARK: - Lifecycle & Action Wiring

    private func finishRemoteHostUpdateIfVerified() {
        guard session.hostUpdateActive, session.hostUpdateAwaitingReconnect,
              session.hostUpdateSawDisconnect, bridge.isConnected, bridge.hasFirstVideoFrame,
              session.isHostUpdateVersionVerified(bridge.hostAppVersion) else { return }
        session.dismissRemoteHostUpdate()
        session.showFeedback("被控端更新完成，已自动恢复连接")
    }

    private func setupSessionOnAppear() {
        didCleanupSession = false
        appliedInitialRemoteActions = false
        autoUnlockSentForCurrentLock = false
        activeForceRelay = forceRelay
        if let win = hostWindow {
            MacRemoteWindowView.applyWindowDisplayProperties(from: win, to: session)
        }
        session.micFailureBanner = nil
        session.unlockFailureBanner = nil
        session.mapCommandToCtrl = account.mapCommandToCtrlDefault
        session.viewOnly = initialViewOnly
        session.qualityTier = MacQualityTier.fromPresetName(account.defaultQualityPreset)
        session.privacyActive = initialPrivacyScreen || account.defaultPrivacyScreen
        session.hostMuted = initialMuteHost || account.muteHostOnControl
        session.micEnabled = initialMic || account.remoteMicDefault
        let hasUnlockCred = MacSystemServices.shared.hasUnlockCredential(deviceId: targetDeviceId)
        session.autoUnlockConfigured = hasUnlockCred
        session.autoUnlockEnabled = hasUnlockCred && MacSystemServices.shared.isAutoUnlockEnabled(deviceId: targetDeviceId)
        session.clipboardMode = MacClipboardSyncMode(rawValue: account.clipboardDirection) ?? .bidirectional

        // Bind mic capture callback BEFORE any initial setMicCaptureEnabled(true) so denied/failed
        // starts immediately revert micEnabled and present the Settings deep-link banner, while
        // clean stops (errorMessage == nil/empty) never pop a false failure banner.
        let sessionRef = session
        bridge.onMicCaptureStateChanged = { [weak sessionRef] active, errorMessage in
            sessionRef?.handleMicCaptureStateChanged(active: active, errorMessage: errorMessage)
        }

        if isAuditCapsuleMode {
            session.showNetHud = true
            session.openControlHub(tab: .quick)
        } else {
            bridge.setHostCursorVisible(initialViewOnly)
            if account.isLoggedIn && account.activeControlTargetId != targetDeviceId {
                account.startControlHeartbeat(targetDeviceId: targetDeviceId)
            }
            if bridge.isConnected {
                applyInitialRemoteActionsIfConnected()
            }
        }

        bridge.onRemoteClipboard = { text in
            guard session.clipboardMode == .bidirectional || session.clipboardMode == .receiveOnly else { return }
            guard !text.isEmpty, text != lastClipboardSyncText else { return }
            if account.clipboardBlockSensitive && Self.looksSensitiveClipboard(text) {
                session.showFeedback("已拦截远端疑似敏感剪贴板内容")
                return
            }
            lastClipboardSyncText = text
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setString(text, forType: .string)
            lastPasteboardChangeCount = pb.changeCount
        }

        startClipboardMonitor()
        installLocalShortcutMonitor()
        if (initialGamepad || account.gamepadEnabled) && !session.viewOnly && !isAuditCapsuleMode {
            gamepadBridge.start(bridge: bridge) { msg in
                session.showFeedback(msg)
            }
        }
    }

    private func applyInitialRemoteActionsIfConnected() {
        guard !isAuditCapsuleMode, !appliedInitialRemoteActions, bridge.isConnected else { return }
        appliedInitialRemoteActions = true
        applyDefaultQualityPresetIfNeeded()
        if session.privacyActive && !session.viewOnly {
            let wp = MacPrivacyWallpaperPreset.resolve(session.privacyWallpaperId).id
            bridge.sendHostCommand(action: QLINK_HOST_ACTION_PRIVACY_SCREEN, enabled: true, arg: wp)
        }
        if session.hostMuted && !session.viewOnly {
            bridge.sendHostCommand(action: QLINK_HOST_ACTION_MUTE_HOST, enabled: true)
        }
        if session.micEnabled && !session.viewOnly {
            let micAuth = MacSystemServices.shared.microphoneAuthorizationStatus()
            if micAuth == .denied || micAuth == .restricted {
                session.micEnabled = false
                session.micFailureBanner = "未授予麦克风权限，请在「系统设置 → 隐私与安全性 → 麦克风」中允许 Qlink 访问"
            } else {
                bridge.setMicCaptureEnabled(true)
            }
        }
        if bridge.hostSessionLocked {
            triggerAutoUnlockIfNeeded(force: false)
        }
        if (initialGamepad || account.gamepadEnabled) && !session.viewOnly {
            session.showFeedback("已启用游戏手柄映射（支持 Xbox / PS / Switch 手柄）")
        }
    }

    private func triggerAutoUnlockIfNeeded(force: Bool) {
        guard !isAuditCapsuleMode,
              !session.viewOnly,
              bridge.isConnected,
              bridge.hostSessionLocked,
              session.autoUnlockEnabled else {
            return
        }
        if !force && autoUnlockSentForCurrentLock {
            return
        }
        guard let cred = MacSystemServices.shared.loadUnlockCredential(deviceId: targetDeviceId),
              !cred.password.isEmpty else {
            session.autoUnlockConfigured = false
            session.autoUnlockEnabled = false
            MacSystemServices.shared.setAutoUnlockEnabled(false, deviceId: targetDeviceId)
            return
        }
        autoUnlockSentForCurrentLock = true
        session.unlockFailureBanner = nil
        bridge.sendHostCommand(action: QLINK_HOST_ACTION_UNLOCK_SESSION, enabled: true, arg: cred.password)
        session.showFeedback("检测到远端锁屏，已自动发送解锁凭据")
    }

    private func applyDefaultQualityPresetIfNeeded() {
        switch account.defaultQualityPreset {
        case "流畅":
            session.qualityTier = .smooth
            session.scalePct = session.qualityTier.defaultScalePct
            pushQualityIntent()
        case "高清":
            session.qualityTier = .hd
            session.scalePct = session.qualityTier.defaultScalePct
            pushQualityIntent()
        case "超清":
            session.qualityTier = .uhd
            session.scalePct = session.qualityTier.defaultScalePct
            pushQualityIntent()
        case "原画":
            session.qualityTier = .original
            session.scalePct = session.qualityTier.defaultScalePct
            pushQualityIntent()
        default:
            break
        }
    }

    private func cleanupSessionOnDisappear() {
        bridge.onMicCaptureStateChanged = nil
        bridge.setMicCaptureEnabled(false)
        gamepadBridge.stop()
        clipboardTimer?.invalidate()
        clipboardTimer = nil

        if let mon = localShortcutMonitor {
            NSEvent.removeMonitor(mon)
            localShortcutMonitor = nil
        }
        for obs in windowObservers {
            NotificationCenter.default.removeObserver(obs)
        }
        windowObservers.removeAll()
        hostWindow = nil

        if session.mouseLocked {
            session.mouseLocked = false
            CGAssociateMouseAndMouseCursorPosition(1)
            NSCursor.unhide()
        }

        guard !didCleanupSession else { return }
        didCleanupSession = true

        if !isAuditCapsuleMode {
            let isStillCurrentSession = (account.activeControlTargetId == nil || account.activeControlTargetId == targetDeviceId)
            if isStillCurrentSession {
                bridge.disconnect()
                onDisconnect()
            }
        }
    }

    private func startClipboardMonitor() {
        clipboardTimer?.invalidate()
        lastPasteboardChangeCount = NSPasteboard.general.changeCount
        clipboardTimer = Timer.scheduledTimer(withTimeInterval: 0.9, repeats: true) { _ in
            Task { @MainActor in
                guard !isAuditCapsuleMode,
                      bridge.isConnected,
                      !session.viewOnly,
                      session.clipboardMode == .bidirectional || session.clipboardMode == .sendOnly else {
                    return
                }
                let pb = NSPasteboard.general
                guard pb.changeCount != lastPasteboardChangeCount else { return }
                lastPasteboardChangeCount = pb.changeCount
                guard let txt = pb.string(forType: .string), !txt.isEmpty, txt != lastClipboardSyncText else {
                    return
                }
                if account.clipboardBlockSensitive && Self.looksSensitiveClipboard(txt) {
                    session.showFeedback("已拦截疑似敏感内容自动同步到远端")
                    return
                }
                lastClipboardSyncText = txt
                bridge.sendClipboard(txt)
            }
        }
    }

    private static func looksSensitiveClipboard(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.contains("BEGIN PRIVATE KEY")
            || trimmed.contains("BEGIN RSA PRIVATE KEY")
            || trimmed.contains("BEGIN OPENSSH PRIVATE KEY")
            || trimmed.hasPrefix("ghp_")
            || trimmed.hasPrefix("sk-")
            || trimmed.hasPrefix("QLT1.") {
            return true
        }
        if trimmed.count >= 16 && trimmed.count <= 24 && trimmed.allSatisfy({ $0.isNumber || $0 == " " || $0 == "-" }) {
            let digits = trimmed.filter(\.isNumber)
            if digits.count >= 13 && digits.count <= 19 {
                return true
            }
        }
        return false
    }

    private func installWindowObservers(for win: NSWindow) {
        for obs in windowObservers {
            NotificationCenter.default.removeObserver(obs)
        }
        windowObservers.removeAll()

        let sessionRef = session
        sessionRef.isFullscreen = win.styleMask.contains(.fullScreen)
        MacRemoteWindowView.applyWindowDisplayProperties(from: win, to: sessionRef)

        let enterObs = NotificationCenter.default.addObserver(
            forName: NSWindow.didEnterFullScreenNotification,
            object: win,
            queue: .main
        ) { [weak sessionRef] _ in
            Task { @MainActor [weak sessionRef] in
                sessionRef?.isFullscreen = true
            }
        }
        let exitObs = NotificationCenter.default.addObserver(
            forName: NSWindow.didExitFullScreenNotification,
            object: win,
            queue: .main
        ) { [weak sessionRef] _ in
            Task { @MainActor [weak sessionRef] in
                sessionRef?.isFullscreen = false
            }
        }
        let screenObs = NotificationCenter.default.addObserver(
            forName: NSWindow.didChangeScreenNotification,
            object: win,
            queue: .main
        ) { [weak win, weak sessionRef] _ in
            Task { @MainActor [weak win, weak sessionRef] in
                guard let win, let sessionRef else { return }
                MacRemoteWindowView.applyWindowDisplayProperties(from: win, to: sessionRef)
            }
        }
        let backingObs = NotificationCenter.default.addObserver(
            forName: NSWindow.didChangeBackingPropertiesNotification,
            object: win,
            queue: .main
        ) { [weak win, weak sessionRef] _ in
            Task { @MainActor [weak win, weak sessionRef] in
                guard let win, let sessionRef else { return }
                MacRemoteWindowView.applyWindowDisplayProperties(from: win, to: sessionRef)
            }
        }
        let screenParamsObs = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification,
            object: nil,
            queue: .main
        ) { [weak win, weak sessionRef] _ in
            Task { @MainActor [weak win, weak sessionRef] in
                guard let win, let sessionRef else { return }
                MacRemoteWindowView.applyWindowDisplayProperties(from: win, to: sessionRef)
            }
        }
        windowObservers = [enterObs, exitObs, screenObs, backingObs, screenParamsObs]
    }

    @MainActor
    private static func applyWindowDisplayProperties(from win: NSWindow, to session: MacRemoteSessionState) {
        let scale = win.backingScaleFactor > 0
            ? win.backingScaleFactor
            : (win.screen?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 1.0)
        let maxHz: Int
        if #available(macOS 12.0, *) {
            maxHz = max(30, win.screen?.maximumFramesPerSecond ?? NSScreen.main?.maximumFramesPerSecond ?? 60)
        } else {
            maxHz = 60
        }
        if abs(session.localBackingScaleFactor - scale) > 0.001 {
            session.localBackingScaleFactor = scale
        }
        if session.localScreenRefreshHz != maxHz {
            session.localScreenRefreshHz = maxHz
        }
    }

    private func installLocalShortcutMonitor() {
        if let mon = localShortcutMonitor {
            NSEvent.removeMonitor(mon)
        }
        localShortcutMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            guard let win = hostWindow, event.window === win else { return event }
            let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            let key = Int(event.keyCode)

            // ⌘K: 呼出/收起 408×508 控制中心
            if flags == .command && key == kVK_ANSI_K {
                Task { @MainActor in session.toggleControlHub() }
                return nil
            }
            // ⌘R: 刷新关键帧
            if flags == .command && key == kVK_ANSI_R {
                Task { @MainActor in
                    bridge.requestIdr()
                    session.showFeedback("已请求刷新关键帧")
                }
                return nil
            }
            // ⇧⌘F: 文件传输抽屉
            if flags == [.command, .shift] && key == kVK_ANSI_F {
                Task { @MainActor in
                    withAnimation(.easeInOut(duration: 0.2)) {
                        session.showFileDrawer.toggle()
                    }
                }
                return nil
            }
            // ⌥⌘A: 屏幕批注
            if flags == [.command, .option] && key == kVK_ANSI_A {
                Task { @MainActor in
                    session.annotateMode.toggle()
                    session.showFeedback(session.annotateMode ? "已开启屏幕批注" : "已关闭屏幕批注")
                }
                return nil
            }
            // ⌥⌘P: 隐私防窥屏
            if flags == [.command, .option] && key == kVK_ANSI_P {
                Task { @MainActor in togglePrivacyScreen() }
                return nil
            }
            return event
        }
    }

    private func buildActionHandler() -> MacRemoteActionHandler {
        MacRemoteActionHandler(
            onExitSession: { exitRemoteSession() },
            onMinimizeWindow: { hostWindow?.miniaturize(nil) },
            onToggleFullscreen: { hostWindow?.toggleFullScreen(nil) },
            onToggleMute: {
                session.audioMuted.toggle()
                bridge.audioOutputMuted = session.audioMuted
            },
            onToggleMic: {
                if session.micEnabled {
                    session.micEnabled = false
                    session.micFailureBanner = nil
                    bridge.setMicCaptureEnabled(false)
                    session.showFeedback("已关闭麦克风")
                } else {
                    let auth = MacSystemServices.shared.microphoneAuthorizationStatus()
                    if auth == .denied || auth == .restricted {
                        session.micEnabled = false
                        session.micFailureBanner = "未授予麦克风权限，请在「系统设置 → 隐私与安全性 → 麦克风」中允许 Qlink 访问"
                    } else {
                        session.micFailureBanner = nil
                        session.micEnabled = true
                        bridge.setMicCaptureEnabled(true)
                        // Note: if startMicEngineInternal fails synchronously, onMicCaptureStateChanged
                        // already reverted session.micEnabled to false and set micFailureBanner.
                        if session.micEnabled {
                            session.showFeedback(auth == .authorized ? "已开启麦克风语音透传" : "正在请求麦克风权限...")
                        }
                    }
                }
            },
            onToggleViewOnly: {
                session.viewOnly.toggle()
                if session.viewOnly && session.mouseLocked {
                    session.mouseLocked = false
                }
                bridge.setHostCursorVisible(session.viewOnly)
                session.showFeedback(session.viewOnly ? "已切换为仅观看模式" : "已恢复远程键鼠控制")
            },
            onToggleHostMute: {
                session.hostMuted.toggle()
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_MUTE_HOST, enabled: session.hostMuted)
                session.showFeedback(session.hostMuted ? "已静音被控端" : "已取消被控端静音")
            },
            onToggleRestoreMuteOnExit: {
                session.restoreMuteOnExit.toggle()
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_RESTORE_MUTE_EXIT, enabled: session.restoreMuteOnExit)
            },
            onToggleLockOnDisconnect: {
                session.lockOnDisconnect.toggle()
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_LOCK_ON_EXIT, enabled: session.lockOnDisconnect)
            },
            onToggleAutoUnlock: {
                let hasCred = MacSystemServices.shared.hasUnlockCredential(deviceId: targetDeviceId)
                session.autoUnlockConfigured = hasCred
                if !hasCred {
                    session.autoUnlockEnabled = false
                    MacSystemServices.shared.setAutoUnlockEnabled(false, deviceId: targetDeviceId)
                    session.showFeedback("请先在主窗口设备详情中配置 Windows 自动解锁凭据")
                } else {
                    session.autoUnlockEnabled.toggle()
                    MacSystemServices.shared.setAutoUnlockEnabled(session.autoUnlockEnabled, deviceId: targetDeviceId)
                    session.showFeedback(session.autoUnlockEnabled ? "已开启自动解锁" : "已关闭自动解锁")
                    if session.autoUnlockEnabled && bridge.isConnected && bridge.hostSessionLocked {
                        triggerAutoUnlockIfNeeded(force: true)
                    }
                }
            },
            onUnlockHostNow: {
                guard !session.viewOnly else { return }
                if let cred = MacSystemServices.shared.loadUnlockCredential(deviceId: targetDeviceId),
                   !cred.password.isEmpty {
                    session.unlockFailureBanner = nil
                    bridge.sendHostCommand(action: QLINK_HOST_ACTION_UNLOCK_SESSION, enabled: true, arg: cred.password)
                    session.showFeedback("已发送远程锁屏解锁指令")
                } else {
                    session.showFeedback("未配置该设备的钥匙串解锁凭据")
                }
            },
            onTogglePrivacy: { togglePrivacyScreen() },
            onSelectPrivacyWallpaper: { wpId in
                let resolved = MacPrivacyWallpaperPreset.resolve(wpId)
                session.privacyWallpaperId = resolved.id
                session.privacyActive = true
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_PRIVACY_SCREEN, enabled: true, arg: resolved.id)
                session.showFeedback("已切换防窥壁纸：\(resolved.label)")
            },
            onSetClipboardMode: { mode in
                session.clipboardMode = mode
                session.showFeedback("剪贴板策略：\(mode.label)")
            },
            onToggleNetHud: {
                session.showNetHud.toggle()
                session.uiConfig.desktopNetHud = session.showNetHud
            },
            onToggleMouseLock: {
                guard !session.viewOnly else {
                    session.showFeedback("仅观看模式下无法锁定鼠标")
                    return
                }
                session.mouseLocked.toggle()
                if session.mouseLocked {
                    session.annotateMode = false
                    session.showFeedback("已开启游戏锁鼠（按 Esc 或 ⌃⌥⇧ 退出）")
                } else {
                    session.showFeedback("已退出游戏锁鼠")
                }
            },
            onToggleAnnotate: {
                session.annotateMode.toggle()
                if session.annotateMode {
                    session.mouseLocked = false
                }
                session.showFeedback(session.annotateMode ? "已进入屏幕批注模式" : "已退出屏幕批注模式")
            },
            onClearAnnotations: {
                session.clearAllAnnotations(bridge: bridge)
            },
            onToggleScaleFill: {
                session.scaleFill.toggle()
                session.showFeedback(session.scaleFill ? "已切换为铺满视口 (Fill)" : "已切换为适应窗口 (Contain)")
            },
            onSetScalePct: { pct in
                session.scalePct = pct
                pushQualityIntent()
            },
            onSetQualityTier: { tier in
                session.qualityTier = tier
                session.scalePct = tier.defaultScalePct
                pushQualityIntent()
                session.showFeedback("画质已切换：\(tier.title) (\(tier.subtitle))")
            },
            onSetFpsTier: { fps in
                session.targetFps = fps
                pushQualityIntent()
                session.showFeedback("目标帧率：\(fps.label)")
            },
            onSetTrueColor444: { enable444 in
                session.trueColor444 = enable444
                pushQualityIntent()
                session.showFeedback(enable444 ? "已开启真彩 4:4:4" : "已切换为常规 4:2:0")
            },
            onToggleRelayAssist: {
                session.relayAssist.toggle()
                if isAuditCapsuleMode {
                    session.showFeedback(session.relayAssist ? "已实时开启中转辅助（无断连切换）" : "已实时关闭中转辅助（直连优先）")
                    return
                }
                if activeForceRelay || !bridge.isConnected {
                    activeForceRelay = false
                    session.showFeedback(session.relayAssist ? "正在重连并启用中转辅助..." : "正在退出强制中转并切回直连优先...")
                    bridge.disconnect()
                    bridge.connect(
                        hubUrl: HubAccountClient.httpToWs(account.hubHttp),
                        targetId: targetDeviceId,
                        forceRelay: false,
                        relayAssist: session.relayAssist,
                        allowPureRelay: account.allowPureRelayFromHub
                    )
                } else {
                    // 0ms hot-switch over control stream: zero disconnect, zero black screen.
                    bridge.setRelayAssistHotToggle(session.relayAssist)
                    session.showFeedback(session.relayAssist ? "已实时开启中转辅助（无断连切换）" : "已实时关闭中转辅助（直连优先）")
                }
            },
            onRequestIdr: {
                bridge.requestIdr()
                session.showFeedback("已刷新画面关键帧")
            },
            onSwitchDisplay: { displayId in
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_SWITCH_DISPLAY, enabled: true, arg: "\(displayId)")
                let label: String
                if let disp = MacDisplaySelectionHelper.activeDisplay(in: bridge.displays, activeIndex: displayId),
                   !disp.friendly_name.isEmpty {
                    label = disp.friendly_name
                } else {
                    let ord = MacDisplaySelectionHelper.activeOrdinal(in: bridge.displays, activeIndex: displayId)
                    label = "显示器 \(ord)"
                }
                session.showFeedback("正在切换至 \(label)")
            },
            onPrevDisplay: {
                if let next = MacDisplaySelectionHelper.cycledDisplayIndex(
                    in: bridge.displays,
                    activeIndex: bridge.activeDisplayIndex,
                    step: -1
                ) {
                    bridge.sendHostCommand(action: QLINK_HOST_ACTION_SWITCH_DISPLAY, enabled: true, arg: "\(next)")
                }
            },
            onNextDisplay: {
                if let next = MacDisplaySelectionHelper.cycledDisplayIndex(
                    in: bridge.displays,
                    activeIndex: bridge.activeDisplayIndex,
                    step: 1
                ) {
                    bridge.sendHostCommand(action: QLINK_HOST_ACTION_SWITCH_DISPLAY, enabled: true, arg: "\(next)")
                }
            },
            onSetResolution: { mode in
                let arg = mode.hasPrefix("sr:") ? mode : "\(bridge.activeDisplayIndex):\(mode)"
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_SET_RESOLUTION, enabled: true, arg: arg)
                let label: String
                switch mode {
                case "sr:4k": label = "正在开启 4K 超分..."
                case "sr:2k": label = "正在开启 2K 超分..."
                case "sr:off", "restore": label = "正在还原原生分辨率..."
                default: label = "正在切换分辨率至 \(mode)..."
                }
                session.showFeedback(label)
            },
            onVddExtend: {
                triggerVirtualDisplay(mode: "extend")
            },
            onVddSolo: {
                triggerVirtualDisplay(mode: "solo")
            },
            onVddDestroyAll: {
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_DESTROY_VIRTUAL_DISPLAY, enabled: false, arg: "all")
                session.vddSoloActive = false
                session.vddStatusText = "已关闭"
                session.showFeedback("已请求关闭远端虚拟屏")
            },
            onOpenFileDrawer: {
                withAnimation(.easeInOut(duration: 0.2)) {
                    session.showFileDrawer.toggle()
                }
            },
            onOpenLocalDownloads: {
                let dir = account.defaultDownloadDir
                try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
                NSWorkspace.shared.open(URL(fileURLWithPath: dir))
            },
            onOpenTerminalWindow: {
                openWindow(
                    id: "remote-terminal",
                    value: RemoteTerminalLaunch(
                        targetDeviceId: targetDeviceId,
                        displayName: targetDisplayName,
                        sessionId: QlinkBridge.defaultPtySessionId,
                        forceRelay: activeForceRelay
                    )
                )
            },
            onOpenPortForwardModal: {
                session.closePopup()
                session.showPortForwardModal = true
            },
            onOpenSessionInfo: {
                session.activePopup = .sessionInfo
            },
            onSendShortcutChord: { vks in
                guard !session.viewOnly else { return }
                bridge.sendMultiChord(vks)
            },
            onOpenTaskManager: {
                guard !session.viewOnly else { return }
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_OPEN_TASK_MANAGER, enabled: true)
            },
            onLockHost: {
                guard !session.viewOnly else { return }
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_LOCK, enabled: true)
                session.showFeedback("已发送锁定远端屏幕指令")
            },
            onLaunchRemoteApp: { target, label in
                guard !session.viewOnly else { return }
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_LAUNCH_APP, enabled: true, arg: target)
                session.showFeedback("已请求打开远端\(label)")
            },
            onRebootHost: {
                guard !session.viewOnly else { return }
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_REBOOT, enabled: true)
                session.showFeedback("已发送远程重启指令")
            },
            onShutdownHost: {
                guard !session.viewOnly else { return }
                bridge.sendHostCommand(action: QLINK_HOST_ACTION_SHUTDOWN, enabled: true)
                session.showFeedback("已发送远程关机指令")
            },
            onUpdateHost: {
                guard !session.viewOnly else { return }
                session.startRemoteHostUpdate(bridge: bridge)
            },
            onToggleAutoTest: {
                #if QLINK_DEV_CHANNEL
                if session.autoTestRunning {
                    bridge.stopAutoTest()
                    session.autoTestRunning = false
                    session.showFeedback("已停止 Dev 全功能自测")
                } else {
                    let rc = bridge.startAutoTest()
                    session.autoTestRunning = (rc == 0)
                    session.showFeedback(rc == 0 ? "已启动 10 阶段全功能自测" : "无法启动自测 (code=\(rc))")
                }
                #endif
            },
            onSelectLayoutChoice: { choice in
                session.uiConfig.layoutChoice = choice
                session.showFeedback("工具栏已切换为：\(choice.label)")
            },
            onSelectTopBarAlign: { align in
                session.uiConfig.mode = .topBar
                session.uiConfig.topbarAlign = align
            },
            onTogglePinned: {
                session.uiConfig.pinned.toggle()
            },
            onApplyPreset: { preset in
                session.uiConfig.applyPreset(preset)
                session.showFeedback("已应用「\(preset.label)」预设")
            },
            onResetLayoutDefaults: {
                session.uiConfig.resetToDefaults()
                session.showNetHud = session.uiConfig.desktopNetHud
                session.showFeedback("已恢复默认工具栏布局")
            }
        )
    }

    private func togglePrivacyScreen() {
        guard !session.viewOnly else { return }
        session.privacyActive.toggle()
        let wp = session.privacyActive ? MacPrivacyWallpaperPreset.resolve(session.privacyWallpaperId).id : ""
        bridge.sendHostCommand(action: QLINK_HOST_ACTION_PRIVACY_SCREEN, enabled: session.privacyActive, arg: wp)
        session.showFeedback(session.privacyActive ? "已开启远端隐私防窥屏" : "已关闭远端隐私防窥屏")
    }

    private func pushQualityIntent() {
        bridge.setQualityIntent(
            mode: 0,
            manualBitrateKbps: session.qualityTier.bitrateKbps,
            maxFps: session.targetFps.rawValue,
            manualScalePct: session.scalePct,
            allow444: session.trueColor444
        )
    }

    private func triggerVirtualDisplay(mode: String) {
        let low = targetOsName.lowercased()
        if low.contains("mac") || low.contains("darwin") {
            session.showFeedback("macOS 被控端暂不支持虚拟显示器扩展（受系统 DriverKit 限制）")
            return
        }
        let activeScreen = hostWindow?.screen ?? NSScreen.main
        let screenSize = activeScreen?.frame.size ?? CGSize(width: 1920, height: 1080)
        let scale = hostWindow?.backingScaleFactor
            ?? activeScreen?.backingScaleFactor
            ?? session.localBackingScaleFactor
        let screenMaxHz: Int
        if #available(macOS 12.0, *) {
            screenMaxHz = max(30, activeScreen?.maximumFramesPerSecond ?? session.localScreenRefreshHz)
        } else {
            screenMaxHz = max(30, session.localScreenRefreshHz)
        }
        let reqW = (max(1280, Int((screenSize.width * scale).rounded())) & ~1)
        let reqH = (max(720, Int((screenSize.height * scale).rounded())) & ~1)
        let reqFps = session.targetFps == .unlimited
            ? min(240, max(60, screenMaxHz))
            : min(240, max(30, Int(session.targetFps.rawValue)))
        let payload: [String: Any] = [
            "width": reqW,
            "height": reqH,
            "refresh_hz": reqFps,
            "scale_pct": 100,
            "mode": mode,
            "hdr": false,
            "auto_destroy_on_exit": true,
        ]
        if let data = try? JSONSerialization.data(withJSONObject: payload),
           let json = String(data: data, encoding: .utf8) {
            bridge.sendHostCommand(action: QLINK_HOST_ACTION_CREATE_VIRTUAL_DISPLAY, enabled: true, arg: json)
            session.vddSoloActive = (mode == "solo")
            session.vddStatusText = mode == "solo" ? "独占熄屏" : "扩展运行中"
            session.showFeedback(mode == "solo" ? "已请求虚拟屏独占熄屏" : "已请求创建扩展虚拟屏")
        }
    }

    private func synchronizeAssistDraft() {
        let current = bridge.authChallengeRequired ? bridge.assistChallengeReceipt : nil
        if assistDraftOwner.synchronize(to: current) || current == nil {
            assistCodeInput = ""
        }
    }

    private func clearAssistDraft(for displayed: AssistChallengeReceipt) {
        if assistDraftOwner.clear(for: displayed) {
            assistCodeInput = ""
        }
    }

    private func submitAssist(for displayed: AssistChallengeReceipt) {
        guard assistDraftOwner.permitsSubmission(
            displayed: displayed, latest: bridge.assistChallengeReceipt,
            required: bridge.authChallengeRequired
        ) else {
            // Clear only the obsolete draft, never a newer modal's fresh input.
            clearAssistDraft(for: displayed)
            return
        }
        let code = assistCodeInput.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !code.isEmpty else { return }
        // Accepted means the precise scoped command was queued, not authorized.
        // Preserve Bridge's existing authentication outcome and wait for Host.
        if bridge.submitAssistCode(code, challenge: displayed) {
            clearAssistDraft(for: displayed)
        } else if !assistDraftOwner.isCurrent(displayed: displayed, latest: bridge.assistChallengeReceipt,
                                               required: bridge.authChallengeRequired) {
            clearAssistDraft(for: displayed)
        }
        // Same-challenge queue rejection retains input for an intentional retry;
        // receipt replacement/close clears it through the observers above.
    }

    private func exitRemoteSession() {
        if session.mouseLocked {
            session.mouseLocked = false
            CGAssociateMouseAndMouseCursorPosition(1)
            NSCursor.unhide()
        }
        if !didCleanupSession {
            didCleanupSession = true
            if !isAuditCapsuleMode {
                bridge.disconnect()
                onDisconnect()
            }
        }
        dismiss()
    }

    private func resolvedDeviceForModal() -> AccountDevice {
        if let existing = targetDeviceRecord {
            return existing
        }
        return AccountDevice(
            device_id: targetDeviceId,
            short_id: nil,
            hostname: targetDisplayName.isEmpty ? targetDeviceId : targetDisplayName,
            os_name: "Windows",
            alias: targetDisplayName,
            allow_control: true,
            is_favorite: false,
            online: true,
            host_online: true,
            in_control: true,
            controlled_by_id: nil,
            controlled_by_name: nil,
            control_since_ms: nil,
            wallpaper_b64: nil,
            hardware: nil,
            installed_apps: nil
        )
    }
}

private struct MacBlackHostUpdateOverlay: View {
    let statusText: String
    let progress: Double
    let stageIndex: Int
    let failed: Bool
    let onDismiss: () -> Void
    let onExit: () -> Void
    @State private var spinning = false

    private var stageIconName: String {
        switch stageIndex {
        case 0: return "magnifyingglass"
        case 1: return "arrow.down"
        case 2: return "checkmark.shield"
        case 3: return "gearshape"
        default: return "arrow.triangle.2.circlepath"
        }
    }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            VStack(spacing: 0) {
                Spacer()
                ZStack {
                    if failed {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.system(size: 30, weight: .medium))
                            .foregroundStyle(Color(red: 1.0, green: 0.45, blue: 0.40))
                    } else {
                        ZStack {
                            Circle()
                                .trim(from: 0.04, to: 0.42)
                                .stroke(Color.white, style: StrokeStyle(lineWidth: 2.8, lineCap: .round))
                            Circle()
                                .trim(from: 0.54, to: 0.92)
                                .stroke(Color.white, style: StrokeStyle(lineWidth: 2.8, lineCap: .round))
                        }
                        .rotationEffect(.degrees(spinning ? 360 : 0))

                        Image(systemName: stageIconName)
                            .font(.system(size: 14.5, weight: .semibold))
                            .foregroundStyle(.white.opacity(0.92))
                    }
                }
                .frame(width: 40, height: 40)
                .onAppear {
                    withAnimation(.linear(duration: 1.0).repeatForever(autoreverses: false)) {
                        spinning = true
                    }
                }

                Text(statusText.isEmpty ? "正在准备更新被控端..." : statusText)
                    .font(.system(size: 13.5, weight: .medium))
                    .foregroundStyle(.white.opacity(0.90))
                    .multilineTextAlignment(.center)
                    .padding(.top, 16)
                    .padding(.horizontal, 30)

                if !failed {
                    GeometryReader { geo in
                        ZStack(alignment: .leading) {
                            Capsule().fill(Color.white.opacity(0.16))
                            Capsule()
                                .fill(Color(red: 0.22, green: 0.56, blue: 1.0))
                                .frame(width: max(8, geo.size.width * min(1.0, max(0.02, progress))))
                        }
                    }
                    .frame(width: 196, height: 4)
                    .padding(.top, 14)
                    .animation(.easeOut(duration: 0.22), value: progress)

                    HStack(spacing: 6) {
                        ForEach(0..<5, id: \.self) { idx in
                            let isCurrent = idx == stageIndex
                            let isDone = idx < stageIndex
                            Capsule()
                                .fill(
                                    isCurrent
                                        ? Color(red: 0.22, green: 0.56, blue: 1.0)
                                        : (isDone ? Color.white.opacity(0.75) : Color.white.opacity(0.22))
                                )
                                .frame(width: isCurrent ? 16 : 5, height: 5)
                        }
                    }
                    .padding(.top, 12)
                    .animation(.easeInOut(duration: 0.22), value: stageIndex)
                }

                Spacer()

                Button(action: failed ? onDismiss : onExit) {
                    Text(failed ? "返回桌面" : "退出远控")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 136, height: 38)
                        .background(failed ? Color(red: 0.0, green: 0.48, blue: 1.0) : Color(white: 0.22), in: Capsule())
                }
                .buttonStyle(.plain)
                .padding(.bottom, 64)
            }
        }
    }
}

private struct MacWindowAccessor: NSViewRepresentable {
    var onResolve: (NSWindow) -> Void

    func makeNSView(context: Context) -> NSView {
        let v = NSView()
        DispatchQueue.main.async {
            if let win = v.window {
                onResolve(win)
            }
        }
        return v
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        DispatchQueue.main.async {
            if let win = nsView.window {
                onResolve(win)
            }
        }
    }
}
#endif
