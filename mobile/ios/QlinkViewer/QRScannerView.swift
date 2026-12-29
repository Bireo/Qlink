import AVFoundation
import AudioToolbox
import SwiftUI
import UIKit

/// Detected QR code target mapped into preview screen coordinates for real-time multi-QR disambiguation.
private struct DetectedQRTarget: Identifiable, Equatable {
    let id: String
    let rawValue: String
    let rect: CGRect
    let isValidQlink: Bool
}

private enum QRScanPhase: Equatable {
    case scanning
    case verifying(String)
    case verified
    case failed(String)
}

/// Typed verification result so Swift never requires `String: Error`.
enum QRVerifyResult {
    case success
    case failure(String)
}

/// Refined Apple iOS 26 Liquid Glass QR Scanner with:
/// - Multi-QR detection & strict Qlink login QR filtering (auto-ignores unrelated QR codes;
///   highlights multiple valid Qlink QRs and lets user aim-center or tap the exact target)
/// - Graceful post-scan verification loading card (never vanishes in 1 frame!)
/// - Inline retry on expired/invalid QR without exiting the scanner
struct QRScannerView: View {
    let onVerify: (String) async -> QRVerifyResult
    let onClose: () -> Void

    @State private var permissionDenied = false
    @State private var cameraAuthStatus: AVAuthorizationStatus = AVCaptureDevice.authorizationStatus(for: .video)
    @State private var showManual = false
    @State private var manualCode = ""
    @State private var torchOn = false
    @State private var phase: QRScanPhase = .scanning
    @State private var scanSessionToken = UUID()
    @State private var verifyTask: Task<Void, Never>? = nil
    @State private var detectedTargets: [DetectedQRTarget] = []
    @State private var sweepProgress: CGFloat = 0
    @State private var pulseRing = false
    @State private var ignoredQrCount = 0
    @State private var multipleValidCount = 0

    private let frameSize: CGFloat = 252

    private var isVerifyingOrDone: Bool {
        switch phase {
        case .verifying, .verified: return true
        default: return false
        }
    }

    private var isCameraActive: Bool {
        if case .scanning = phase { return !permissionDenied && !showManual }
        return false
    }

    var body: some View {
        GeometryReader { geo in
            let topInset = geo.safeAreaInsets.top
            let bottomInset = geo.safeAreaInsets.bottom
            let fullWidth = geo.size.width
            let fullHeight = geo.size.height + topInset + bottomInset
            // Full-screen coordinates match `QRCameraRepresentable.ignoresSafeArea()` 1:1 (zero 59pt Dynamic Island shift!)
            let reticleCenter = CGPoint(
                x: fullWidth * 0.5,
                y: fullHeight * 0.44
            )
            let reticleRect = CGRect(
                x: reticleCenter.x - frameSize * 0.5,
                y: reticleCenter.y - frameSize * 0.5,
                width: frameSize,
                height: frameSize
            )

            ZStack {
                Color.black.ignoresSafeArea()

                if !permissionDenied && !showManual {
                    QRCameraRepresentable(
                        torchOn: $torchOn,
                        isRunning: isCameraActive,
                        sessionToken: scanSessionToken,
                        reticleCenter: reticleCenter,
                        reticleSize: frameSize,
                        onTargetsUpdated: { targets in
                            detectedTargets = targets
                            ignoredQrCount = targets.filter { !$0.isValidQlink }.count
                            multipleValidCount = targets.filter { $0.isValidQlink }.count
                        },
                        onLockedValidQr: { raw in
                            beginVerification(raw: raw)
                        },
                        onPermissionDenied: {
                            cameraAuthStatus = AVCaptureDevice.authorizationStatus(for: .video)
                            permissionDenied = true
                        }
                    )
                    .frame(width: fullWidth, height: fullHeight)

                    // Soft dark frosted scrim with rounded viewfinder aperture
                    QRScannerMaskOverlay(reticleRect: reticleRect, isDimmed: phase != .scanning)
                        .frame(width: fullWidth, height: fullHeight)
                        .allowsHitTesting(false)
                        .animation(.easeOut(duration: 0.28), value: phase)

                    // Real-time multi-QR visual overlays in exact 1:1 full-screen camera coordinates
                    if phase == .scanning {
                        ForEach(detectedTargets) { target in
                            if target.isValidQlink {
                                Button {
                                    beginVerification(raw: target.rawValue)
                                } label: {
                                    ZStack {
                                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                                            .strokeBorder(Color(red: 0.14, green: 0.60, blue: 1.0), lineWidth: 2.5)
                                            .background(
                                                RoundedRectangle(cornerRadius: 12, style: .continuous)
                                                    .fill(Color(red: 0.08, green: 0.52, blue: 1.0).opacity(0.16))
                                            )
                                        if multipleValidCount > 1 {
                                            Image(systemName: "arrow.up.right.circle.fill")
                                                .font(.system(size: 24, weight: .semibold))
                                                .foregroundStyle(.white, Color(red: 0.08, green: 0.52, blue: 1.0))
                                                .shadow(color: .black.opacity(0.35), radius: 6)
                                        }
                                    }
                                }
                                .buttonStyle(.plain)
                                .frame(
                                    width: max(46, target.rect.width + 12),
                                    height: max(46, target.rect.height + 12)
                                )
                                .position(x: target.rect.midX, y: target.rect.midY)
                                .transition(.opacity)
                            } else {
                                // Subtle muted marker on ignored non-Qlink QR so user sees why it wasn't scanned
                                RoundedRectangle(cornerRadius: 10, style: .continuous)
                                    .strokeBorder(
                                        Color.white.opacity(0.36),
                                        style: StrokeStyle(lineWidth: 1.5, dash: [5, 4])
                                    )
                                    .frame(
                                        width: max(36, target.rect.width + 6),
                                        height: max(36, target.rect.height + 6)
                                    )
                                    .position(x: target.rect.midX, y: target.rect.midY)
                                    .allowsHitTesting(false)
                            }
                        }
                    }

                    // Precision minimalist viewfinder frame
                    ZStack {
                        RoundedRectangle(cornerRadius: 28, style: .continuous)
                            .strokeBorder(reticleBorderColor, lineWidth: phase == .scanning ? 1.0 : 2.0)

                        QRCornerArcs(color: reticleCornerColor)
                            .scaleEffect(phase == .scanning ? 1.0 : 0.96)
                            .animation(.spring(response: 0.34, dampingFraction: 0.78), value: phase)

                        // Delicate translucent light veil sweep (scanning state only)
                        if phase == .scanning {
                            GeometryReader { inner in
                                VStack(spacing: 0) {
                                    LinearGradient(
                                        colors: [
                                            Color(red: 0.25, green: 0.66, blue: 1.0).opacity(0.0),
                                            Color(red: 0.25, green: 0.66, blue: 1.0).opacity(0.14),
                                            Color(red: 0.45, green: 0.80, blue: 1.0).opacity(0.42),
                                        ],
                                        startPoint: .top,
                                        endPoint: .bottom
                                    )
                                    .frame(height: 54)
                                    Capsule()
                                        .fill(
                                            LinearGradient(
                                                colors: [
                                                    Color.white.opacity(0.0),
                                                    Color(red: 0.50, green: 0.84, blue: 1.0).opacity(0.92),
                                                    Color.white.opacity(0.95),
                                                    Color(red: 0.50, green: 0.84, blue: 1.0).opacity(0.92),
                                                    Color.white.opacity(0.0),
                                                ],
                                                startPoint: .leading,
                                                endPoint: .trailing
                                            )
                                        )
                                        .frame(height: 1.6)
                                        .shadow(color: Color(red: 0.28, green: 0.72, blue: 1.0).opacity(0.8), radius: 8)
                                }
                                .padding(.horizontal, 14)
                                .offset(y: -54 + sweepProgress * (inner.size.height + 24))
                            }
                            .clipShape(RoundedRectangle(cornerRadius: 28, style: .continuous))
                            .onAppear {
                                sweepProgress = 0
                                withAnimation(.easeInOut(duration: 2.2).repeatForever(autoreverses: false)) {
                                    sweepProgress = 1
                                }
                            }
                        }

                        // Post-scan loading / success / inline error card centered in viewfinder
                        if case .verifying(let statusMsg) = phase {
                            VStack(spacing: 14) {
                                ZStack {
                                    Circle()
                                        .stroke(Color(red: 0.22, green: 0.64, blue: 1.0).opacity(0.25), lineWidth: 2)
                                        .frame(width: 60, height: 60)
                                        .scaleEffect(pulseRing ? 1.24 : 0.96)
                                        .opacity(pulseRing ? 0.0 : 0.9)
                                        .animation(.easeOut(duration: 1.15).repeatForever(autoreverses: false), value: pulseRing)
                                    Circle()
                                        .fill(Color(red: 0.12, green: 0.52, blue: 1.0).opacity(0.18))
                                        .frame(width: 54, height: 54)
                                    ProgressView()
                                        .progressViewStyle(.circular)
                                        .tint(.white)
                                        .scaleEffect(1.18)
                                }
                                .onAppear { pulseRing = true }
                                .onDisappear { pulseRing = false }

                                VStack(spacing: 4) {
                                    Text(statusMsg)
                                        .font(.system(size: 14.5, weight: .semibold))
                                        .foregroundStyle(.white)
                                    Text("安全加密校验中")
                                        .font(.system(size: 11.5))
                                        .foregroundStyle(Color.white.opacity(0.68))
                                }
                            }
                            .padding(.horizontal, 24)
                            .padding(.vertical, 22)
                            .darkLiquidGlass(in: RoundedRectangle(cornerRadius: 22, style: .continuous), interactive: false)
                            .transition(.scale(scale: 0.9).combined(with: .opacity))
                        } else if case .verified = phase {
                            VStack(spacing: 10) {
                                Image(systemName: "checkmark.circle.fill")
                                    .font(.system(size: 44, weight: .medium))
                                    .foregroundStyle(Color(red: 0.22, green: 0.86, blue: 0.48))
                                Text("识别成功")
                                    .font(.system(size: 14.5, weight: .semibold))
                                    .foregroundStyle(.white)
                            }
                            .padding(.horizontal, 26)
                            .padding(.vertical, 22)
                            .darkLiquidGlass(in: RoundedRectangle(cornerRadius: 22, style: .continuous), interactive: false)
                            .transition(.scale(scale: 0.9).combined(with: .opacity))
                        } else if case .failed(let reason) = phase {
                            VStack(spacing: 12) {
                                Image(systemName: "exclamationmark.triangle.fill")
                                    .font(.system(size: 28, weight: .medium))
                                    .foregroundStyle(Color(red: 1.0, green: 0.72, blue: 0.18))
                                Text(reason)
                                    .font(.system(size: 12.5, weight: .medium))
                                    .foregroundStyle(.white.opacity(0.92))
                                    .multilineTextAlignment(.center)
                                    .lineLimit(3)
                                Button {
                                    restartScanning()
                                } label: {
                                    Text("重新扫码")
                                        .font(.system(size: 13, weight: .semibold))
                                        .foregroundStyle(.white)
                                        .padding(.horizontal, 18)
                                        .padding(.vertical, 8)
                                        .background(Color(red: 0.08, green: 0.52, blue: 1.0), in: Capsule())
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.horizontal, 20)
                            .padding(.vertical, 18)
                            .frame(maxWidth: frameSize - 24)
                            .darkLiquidGlass(in: RoundedRectangle(cornerRadius: 22, style: .continuous), interactive: true)
                            .transition(.scale(scale: 0.92).combined(with: .opacity))
                        }
                    }
                    .frame(width: frameSize, height: frameSize)
                    .position(reticleCenter)
                    .animation(.spring(response: 0.34, dampingFraction: 0.84), value: phase)

                    // Status caption pill cleanly positioned beneath the viewfinder
                    VStack(spacing: 10) {
                        HStack(spacing: 6) {
                            Image(systemName: statusIcon)
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(statusAccent)
                            Text(statusCaption)
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(.white.opacity(0.94))
                        }
                        .padding(.horizontal, 16)
                        .padding(.vertical, 9)
                        .darkLiquidGlass(in: Capsule(), interactive: false)
                    }
                    .position(x: fullWidth * 0.5, y: reticleRect.maxY + 38)
                    .animation(.easeOut(duration: 0.2), value: ignoredQrCount)
                    .animation(.easeOut(duration: 0.2), value: multipleValidCount)

                    // Unified Bottom Liquid Glass Dock (Torch + Manual Code)
                    VStack {
                        Spacer()
                        HStack(spacing: 24) {
                            Button {
                                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                torchOn.toggle()
                            } label: {
                                VStack(spacing: 6) {
                                    Image(systemName: torchOn ? "flashlight.on.fill" : "flashlight.off.fill")
                                        .font(.system(size: 18, weight: .medium))
                                        .foregroundStyle(torchOn ? Color(red: 1.0, green: 0.84, blue: 0.24) : .white)
                                        .frame(width: 48, height: 48)
                                        .background(
                                            (torchOn ? Color(red: 1.0, green: 0.84, blue: 0.24).opacity(0.22) : Color.white.opacity(0.10)),
                                            in: Circle()
                                        )
                                    Text(torchOn ? "关闭照明" : "轻触照亮")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundStyle(.white.opacity(0.86))
                                }
                            }
                            .buttonStyle(.plain)
                            .disabled(phase != .scanning)
                            .opacity(phase == .scanning ? 1.0 : 0.45)

                            Button {
                                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                torchOn = false
                                withAnimation(.spring(response: 0.3, dampingFraction: 0.86)) {
                                    showManual = true
                                }
                            } label: {
                                VStack(spacing: 6) {
                                    Image(systemName: "keyboard")
                                        .font(.system(size: 18, weight: .medium))
                                        .foregroundStyle(.white)
                                        .frame(width: 48, height: 48)
                                        .background(Color.white.opacity(0.10), in: Circle())
                                    Text("输入口令")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundStyle(.white.opacity(0.86))
                                }
                            }
                            .buttonStyle(.plain)
                            .disabled(phase != .scanning)
                            .opacity(phase == .scanning ? 1.0 : 0.45)
                        }
                        .padding(.horizontal, 26)
                        .padding(.vertical, 14)
                        .darkLiquidGlass(in: Capsule(), interactive: true)
                        .padding(.bottom, max(28, bottomInset + 14))
                    }
                } else {
                    // Clean Dark Liquid Glass Manual Input / Camera Permission Card
                    VStack(spacing: 16) {
                        Image(systemName: permissionDenied ? "camera.fill" : "qrcode")
                            .font(.system(size: 30, weight: .medium))
                            .foregroundStyle(Color(red: 0.32, green: 0.72, blue: 1.0))
                            .frame(width: 58, height: 58)
                            .background(Color(red: 0.14, green: 0.54, blue: 1.0).opacity(0.16), in: Circle())

                        VStack(spacing: 6) {
                            Text(permissionDenied ? "需要相机权限以扫码授权" : "手动输入二维码口令")
                                .font(.headline)
                                .foregroundStyle(.white)
                            Text(
                                permissionDenied
                                ? (cameraAuthStatus == .restricted
                                    ? "当前设备受系统策略限制无法使用相机，可粘贴下方口令完成登录。"
                                    : "请在「设置 → Qlink → 相机」中开启相机权限，返回后将自动恢复扫码；也可粘贴下方口令完成登录。")
                                : "请粘贴电脑端 Qlink 登录二维码口令（qlink://qr-login?id=...）"
                            )
                                .font(.footnote)
                                .foregroundStyle(Color.white.opacity(0.76))
                                .multilineTextAlignment(.center)
                        }

                        if permissionDenied {
                            Button {
                                if let settingsURL = URL(string: UIApplication.openSettingsURLString) {
                                    UIApplication.shared.open(settingsURL)
                                }
                            } label: {
                                Label("前往系统设置开启相机", systemImage: "gearshape.fill")
                                    .font(.subheadline.weight(.semibold))
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 13)
                                    .background(Color(red: 0.08, green: 0.52, blue: 1.0), in: Capsule())
                                    .foregroundStyle(.white)
                            }
                            .buttonStyle(.plain)
                        }

                        TextField("qlink://qr-login?id=...", text: $manualCode)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .padding(.horizontal, 14)
                            .padding(.vertical, 12)
                            .background(Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                            .overlay(
                                RoundedRectangle(cornerRadius: 14, style: .continuous)
                                    .strokeBorder(Color.white.opacity(0.16), lineWidth: 0.8)
                            )
                            .foregroundStyle(.white)

                        if case .failed(let reason) = phase {
                            Text(reason)
                                .font(.caption)
                                .foregroundStyle(Color(red: 1.0, green: 0.45, blue: 0.42))
                                .multilineTextAlignment(.center)
                        }

                        Button {
                            let trimmed = manualCode.trimmingCharacters(in: .whitespacesAndNewlines)
                            guard !trimmed.isEmpty, !isVerifyingOrDone else { return }
                            if !permissionDenied { showManual = false }
                            beginVerification(raw: trimmed)
                        } label: {
                            HStack(spacing: 8) {
                                if case .verifying(let msg) = phase {
                                    ProgressView().tint(.white)
                                    Text(msg)
                                        .font(.subheadline.weight(.semibold))
                                } else {
                                    Text("校验并继续授权")
                                        .font(.subheadline.weight(.semibold))
                                }
                            }
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 13)
                            .background(Color(red: 0.08, green: 0.52, blue: 1.0), in: Capsule())
                            .foregroundStyle(.white)
                        }
                        .buttonStyle(.plain)
                        .disabled(isVerifyingOrDone || manualCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                    .padding(24)
                    .darkLiquidGlass(in: RoundedRectangle(cornerRadius: 26, style: .continuous), interactive: true)
                    .padding(.horizontal, 26)
                }

                // Minimalist Top Navigation Bar
                VStack {
                    HStack {
                        Button {
                            verifyTask?.cancel()
                            onClose()
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 15, weight: .semibold))
                                .foregroundStyle(.white)
                                .frame(width: 40, height: 40)
                                .darkLiquidGlass(in: Circle(), interactive: true)
                        }
                        .buttonStyle(.plain)

                        Spacer()

                        Text("扫码登录电脑")
                            .font(.system(size: 16.5, weight: .semibold))
                            .foregroundStyle(.white)

                        Spacer()

                        if !permissionDenied {
                            Button {
                                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                torchOn = false
                                withAnimation(.spring(response: 0.3, dampingFraction: 0.86)) {
                                    showManual.toggle()
                                    if !showManual { restartScanning() }
                                }
                            } label: {
                                Text(showManual ? "扫码" : "口令")
                                    .font(.system(size: 13.5, weight: .medium))
                                    .foregroundStyle(.white.opacity(0.92))
                                    .padding(.horizontal, 13)
                                    .frame(height: 36)
                                    .darkLiquidGlass(in: Capsule(), interactive: true)
                            }
                            .buttonStyle(.plain)
                            .disabled(isVerifyingOrDone)
                            .opacity(isVerifyingOrDone ? 0.45 : 1.0)
                        } else {
                            Color.clear.frame(width: 40, height: 40)
                        }
                    }
                    .padding(.horizontal, 16)
                    .padding(.top, topInset + 10)
                    Spacer()
                }
            }
            .frame(width: fullWidth, height: fullHeight)
            .ignoresSafeArea()
        }
        .onAppear {
            refreshCameraPermission(resumeIfAuthorized: true)
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.willEnterForegroundNotification)) { _ in
            refreshCameraPermission(resumeIfAuthorized: true)
        }
        .onDisappear {
            verifyTask?.cancel()
            verifyTask = nil
        }
    }

    private func refreshCameraPermission(resumeIfAuthorized: Bool) {
        let status = AVCaptureDevice.authorizationStatus(for: .video)
        cameraAuthStatus = status
        switch status {
        case .authorized:
            if permissionDenied {
                permissionDenied = false
                if resumeIfAuthorized {
                    showManual = false
                    restartScanning()
                }
            }
        case .denied, .restricted:
            permissionDenied = true
        case .notDetermined:
            permissionDenied = false
        @unknown default:
            break
        }
    }

    private var reticleBorderColor: Color {
        switch phase {
        case .scanning: return Color.white.opacity(0.20)
        case .verifying: return Color(red: 0.25, green: 0.68, blue: 1.0).opacity(0.75)
        case .verified: return Color(red: 0.20, green: 0.85, blue: 0.48).opacity(0.95)
        case .failed: return Color(red: 1.0, green: 0.68, blue: 0.20).opacity(0.85)
        }
    }

    private var reticleCornerColor: Color {
        switch phase {
        case .scanning: return Color.white.opacity(0.92)
        case .verifying: return Color(red: 0.28, green: 0.72, blue: 1.0)
        case .verified: return Color(red: 0.20, green: 0.86, blue: 0.48)
        case .failed: return Color(red: 1.0, green: 0.70, blue: 0.20)
        }
    }

    private var statusIcon: String {
        switch phase {
        case .scanning:
            if multipleValidCount > 1 { return "viewfinder.circle.fill" }
            if ignoredQrCount > 0 { return "line.3.horizontal.decrease.circle.fill" }
            return "qrcode.viewfinder"
        case .verifying: return "lock.shield.fill"
        case .verified: return "checkmark.seal.fill"
        case .failed: return "exclamationmark.circle.fill"
        }
    }

    private var statusAccent: Color {
        switch phase {
        case .scanning:
            if multipleValidCount > 1 { return Color(red: 0.30, green: 0.74, blue: 1.0) }
            if ignoredQrCount > 0 { return Color(red: 1.0, green: 0.76, blue: 0.26) }
            return Color(red: 0.48, green: 0.80, blue: 1.0)
        case .verifying: return Color(red: 0.30, green: 0.74, blue: 1.0)
        case .verified: return Color(red: 0.22, green: 0.86, blue: 0.48)
        case .failed: return Color(red: 1.0, green: 0.70, blue: 0.22)
        }
    }

    private var statusCaption: String {
        switch phase {
        case .scanning:
            if multipleValidCount > 1 {
                return "发现 \(multipleValidCount) 个 Qlink 登录码，请对准或轻点目标"
            }
            if ignoredQrCount > 0 {
                return "已过滤无关二维码，请对准电脑端 Qlink 登录码"
            }
            return "请对准电脑端 Qlink 登录二维码"
        case .verifying:
            return "已锁定 Qlink 登录码，正在建立安全授权..."
        case .verified:
            return "校验通过，即将进入授权确认"
        case .failed:
            return "二维码校验未通过"
        }
    }

    private func restartScanning() {
        detectedTargets = []
        ignoredQrCount = 0
        multipleValidCount = 0
        phase = .scanning
        scanSessionToken = UUID()
    }

    private func beginVerification(raw: String) {
        guard !isVerifyingOrDone else { return }
        torchOn = false
        detectedTargets = []
        AudioServicesPlaySystemSound(1057)
        UIImpactFeedbackGenerator(style: .medium).impactOccurred()

        withAnimation(.spring(response: 0.32, dampingFraction: 0.84)) {
            phase = .verifying("已识别 Qlink 二维码")
        }

        verifyTask?.cancel()
        verifyTask = Task { @MainActor in
            let startedAt = Date()
            try? await Task.sleep(nanoseconds: 240_000_000)
            guard !Task.isCancelled else { return }
            if case .verifying = phase {
                withAnimation(.easeInOut(duration: 0.18)) {
                    phase = .verifying("正在校验登录会话...")
                }
            }
            let result = await onVerify(raw)
            guard !Task.isCancelled else { return }
            // Guarantee a smooth, legible loading progression (~680ms min) so recognition never blinks away!
            let elapsed = Date().timeIntervalSince(startedAt)
            if elapsed < 0.68 {
                let remainNs = UInt64((0.68 - elapsed) * 1_000_000_000)
                try? await Task.sleep(nanoseconds: remainNs)
            }
            guard !Task.isCancelled else { return }
            switch result {
            case .success:
                UINotificationFeedbackGenerator().notificationOccurred(.success)
                withAnimation(.spring(response: 0.28, dampingFraction: 0.82)) {
                    phase = .verified
                }
                try? await Task.sleep(nanoseconds: 240_000_000)
                guard !Task.isCancelled else { return }
                onClose()
            case .failure(let msg):
                UINotificationFeedbackGenerator().notificationOccurred(.error)
                withAnimation(.spring(response: 0.3, dampingFraction: 0.84)) {
                    phase = .failed(msg.isEmpty ? "二维码已失效，请刷新电脑端二维码后重试" : msg)
                }
            }
        }
    }
}

private struct QRScannerMaskOverlay: View {
    let reticleRect: CGRect
    let isDimmed: Bool

    var body: some View {
        GeometryReader { geo in
            Path { path in
                path.addRect(CGRect(origin: .zero, size: geo.size))
                path.addRoundedRect(in: reticleRect, cornerSize: CGSize(width: 28, height: 28))
            }
            .fill(Color.black.opacity(isDimmed ? 0.72 : 0.50), style: FillStyle(eoFill: true))
        }
    }
}

private struct QRCornerArcs: View {
    let color: Color
    private let len: CGFloat = 28
    private let radius: CGFloat = 26
    private let width: CGFloat = 3.2

    var body: some View {
        Canvas { ctx, size in
            let w = size.width
            let h = size.height
            let r = radius
            let l = len
            let inset: CGFloat = 1.6
            let style = StrokeStyle(lineWidth: width, lineCap: .round, lineJoin: .round)

            var p = Path()
            // Top-left
            p.move(to: CGPoint(x: inset, y: l))
            p.addLine(to: CGPoint(x: inset, y: r))
            p.addQuadCurve(to: CGPoint(x: r, y: inset), control: CGPoint(x: inset, y: inset))
            p.addLine(to: CGPoint(x: l, y: inset))
            // Top-right
            p.move(to: CGPoint(x: w - l, y: inset))
            p.addLine(to: CGPoint(x: w - r, y: inset))
            p.addQuadCurve(to: CGPoint(x: w - inset, y: r), control: CGPoint(x: w - inset, y: inset))
            p.addLine(to: CGPoint(x: w - inset, y: l))
            // Bottom-left
            p.move(to: CGPoint(x: inset, y: h - l))
            p.addLine(to: CGPoint(x: inset, y: h - r))
            p.addQuadCurve(to: CGPoint(x: r, y: h - inset), control: CGPoint(x: inset, y: h - inset))
            p.addLine(to: CGPoint(x: l, y: h - inset))
            // Bottom-right
            p.move(to: CGPoint(x: w - l, y: h - inset))
            p.addLine(to: CGPoint(x: w - r, y: h - inset))
            p.addQuadCurve(to: CGPoint(x: w - inset, y: h - r), control: CGPoint(x: w - inset, y: h - inset))
            p.addLine(to: CGPoint(x: w - inset, y: h - l))

            ctx.stroke(p, with: .color(color), style: style)
        }
        .shadow(color: color.opacity(0.45), radius: 6)
    }
}

private struct QRCameraRepresentable: UIViewControllerRepresentable {
    @Binding var torchOn: Bool
    let isRunning: Bool
    let sessionToken: UUID
    let reticleCenter: CGPoint
    let reticleSize: CGFloat
    let onTargetsUpdated: ([DetectedQRTarget]) -> Void
    let onLockedValidQr: (String) -> Void
    let onPermissionDenied: () -> Void

    func makeUIViewController(context: Context) -> QRCameraController {
        let vc = QRCameraController()
        vc.onTargetsUpdated = onTargetsUpdated
        vc.onLockedValidQr = onLockedValidQr
        vc.onPermissionDenied = onPermissionDenied
        vc.reticleCenter = reticleCenter
        vc.reticleSize = reticleSize
        return vc
    }

    func updateUIViewController(_ uiViewController: QRCameraController, context: Context) {
        uiViewController.reticleCenter = reticleCenter
        uiViewController.reticleSize = reticleSize
        uiViewController.setTorch(enabled: torchOn)
        uiViewController.syncScanningState(isRunning: isRunning, token: sessionToken)
    }
}

private final class QRCameraController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    var onTargetsUpdated: (([DetectedQRTarget]) -> Void)?
    var onLockedValidQr: ((String) -> Void)?
    var onPermissionDenied: (() -> Void)?
    var reticleCenter: CGPoint = .zero
    var reticleSize: CGFloat = 252

    private let session = AVCaptureSession()
    private let sessionQueue = DispatchQueue(label: "io.qlink.ios.qr.session", qos: .userInitiated)
    private var previewLayer: AVCaptureVideoPreviewLayer?
    private var videoDevice: AVCaptureDevice?
    private var sessionConfigured = false
    private var didLock = false
    private var activeToken = UUID()
    private var candidateRaw: String?
    private var candidateFirstSeen: CFTimeInterval = 0
    private var lastNonEmptyAt: CFTimeInterval = 0

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        checkAndStart()
    }

    func setTorch(enabled: Bool) {
        guard let dev = videoDevice, dev.hasTorch else { return }
        let targetMode: AVCaptureDevice.TorchMode = enabled ? .on : .off
        guard dev.torchMode != targetMode else { return }
        do {
            try dev.lockForConfiguration()
            defer { dev.unlockForConfiguration() }
            dev.torchMode = targetMode
        } catch {
            // Safely ignore transient camera lock contention without throwing Obj-C NSGenericException.
        }
    }

    func syncScanningState(isRunning: Bool, token: UUID) {
        if token != activeToken {
            activeToken = token
            didLock = false
            candidateRaw = nil
            candidateFirstSeen = 0
        }
        guard sessionConfigured else { return }
        sessionQueue.async { [weak self] in
            guard let self else { return }
            if isRunning && !self.session.isRunning {
                self.session.startRunning()
            } else if !isRunning && self.session.isRunning {
                self.session.stopRunning()
            }
        }
    }

    private func checkAndStart() {
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            configureSession()
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { [weak self] granted in
                DispatchQueue.main.async {
                    if granted { self?.configureSession() } else { self?.onPermissionDenied?() }
                }
            }
        default:
            DispatchQueue.main.async { self.onPermissionDenied?() }
        }
    }

    private func configureSession() {
        guard let device = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: device),
              session.canAddInput(input) else {
            onPermissionDenied?()
            return
        }
        videoDevice = device
        session.addInput(input)

        let output = AVCaptureMetadataOutput()
        guard session.canAddOutput(output) else { return }
        session.addOutput(output)
        output.setMetadataObjectsDelegate(self, queue: .main)
        output.metadataObjectTypes = [.qr]

        let preview = AVCaptureVideoPreviewLayer(session: session)
        preview.videoGravity = .resizeAspectFill
        preview.frame = view.bounds
        view.layer.addSublayer(preview)
        previewLayer = preview
        sessionConfigured = true
        updatePreviewOrientation()

        sessionQueue.async { [weak self] in
            self?.session.startRunning()
        }
    }

    private func updatePreviewOrientation() {
        guard let conn = previewLayer?.connection, conn.isVideoOrientationSupported else { return }
        let io = view.window?.windowScene?.interfaceOrientation
            ?? (UIApplication.shared.connectedScenes.first as? UIWindowScene)?.interfaceOrientation
            ?? .portrait
        switch io {
        case .portrait: conn.videoOrientation = .portrait
        case .portraitUpsideDown: conn.videoOrientation = .portraitUpsideDown
        case .landscapeLeft: conn.videoOrientation = .landscapeLeft
        case .landscapeRight: conn.videoOrientation = .landscapeRight
        default: conn.videoOrientation = .portrait
        }
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        previewLayer?.frame = view.bounds
        updatePreviewOrientation()
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        setTorch(enabled: false)
        sessionQueue.async { [weak self] in
            self?.session.stopRunning()
        }
    }

    func metadataOutput(
        _ output: AVCaptureMetadataOutput,
        didOutput metadataObjects: [AVMetadataObject],
        from connection: AVCaptureConnection
    ) {
        guard !didLock, let previewLayer else { return }
        let now = CACurrentMediaTime()

        var targets: [DetectedQRTarget] = []
        var seenIds = Set<String>()
        for obj in metadataObjects {
            guard let readable = obj as? AVMetadataMachineReadableCodeObject,
                  let raw = readable.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !raw.isEmpty else { continue }
            let transformed = previewLayer.transformedMetadataObject(for: readable)
            let rect = transformed?.bounds ?? CGRect(x: reticleCenter.x - 40, y: reticleCenter.y - 40, width: 80, height: 80)
            let isValid = HubAccountClient.isValidQlinkLoginQr(raw)
            let dedupKey = "\(isValid ? "V" : "I"):\(raw)"
            if seenIds.insert(dedupKey).inserted {
                targets.append(DetectedQRTarget(id: dedupKey, rawValue: raw, rect: rect, isValidQlink: isValid))
            }
        }

        if targets.isEmpty {
            if now - lastNonEmptyAt > 0.35 {
                candidateRaw = nil
                onTargetsUpdated?([])
            }
            return
        }
        lastNonEmptyAt = now
        onTargetsUpdated?(targets)

        let validTargets = targets.filter { $0.isValidQlink }
        guard !validTargets.isEmpty else {
            candidateRaw = nil
            return
        }

        let center = (reticleCenter == .zero)
            ? CGPoint(x: view.bounds.midX, y: view.bounds.midY)
            : reticleCenter
        let sortedByCenter = validTargets.sorted { lhs, rhs in
            hypot(lhs.rect.midX - center.x, lhs.rect.midY - center.y)
                < hypot(rhs.rect.midX - center.x, rhs.rect.midY - center.y)
        }
        guard let best = sortedByCenter.first else { return }
        let distFromCenter = hypot(best.rect.midX - center.x, best.rect.midY - center.y)

        // When multiple valid Qlink QRs are in view, only auto-lock if one is clearly centered
        // inside the viewfinder aperture (otherwise user can tap any highlighted valid QR box!).
        if validTargets.count > 1 && distFromCenter > reticleSize * 0.42 {
            candidateRaw = nil
            return
        }

        let dwellNeeded: CFTimeInterval = validTargets.count > 1 ? 0.42 : 0.16
        if candidateRaw == best.rawValue {
            if now - candidateFirstSeen >= dwellNeeded {
                didLock = true
                sessionQueue.async { [weak self] in
                    self?.session.stopRunning()
                }
                onLockedValidQr?(best.rawValue)
            }
        } else {
            candidateRaw = best.rawValue
            candidateFirstSeen = now
        }
    }
}
