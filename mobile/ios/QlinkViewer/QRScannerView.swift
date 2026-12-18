import AVFoundation
import AudioToolbox
import SwiftUI
import UIKit

/// Native AVFoundation QR Scanner with laser scan animation, flashlight torch,
/// crisp system sound + haptic lock-on feedback, and manual fallback.
struct QRScannerView: View {
    let onDetected: (String) -> Void
    let onClose: () -> Void

    @State private var permissionDenied = false
    @State private var showManual = false
    @State private var manualCode = ""
    @State private var torchOn = false
    @State private var scanLocked = false
    @State private var beamDown = false

    private let frameSize: CGFloat = 246

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            if !permissionDenied && !showManual {
                QRCameraRepresentable(
                    torchOn: $torchOn,
                    onDetected: { raw in
                        guard !scanLocked else { return }
                        scanLocked = true
                        // Crisp Apple scan feedback sound + success haptic
                        AudioServicesPlaySystemSound(1057)
                        UINotificationFeedbackGenerator().notificationOccurred(.success)
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.22) {
                            onDetected(raw)
                        }
                    },
                    onPermissionDenied: { permissionDenied = true }
                )
                .ignoresSafeArea()

                // Translucent dark vignette with rounded transparent viewfinder cutout
                QRScannerMaskOverlay(frameSize: frameSize)
                    .ignoresSafeArea()
                    .allowsHitTesting(false)

                // Viewfinder Reticle + Animated Laser Scan Beam + Hints
                VStack(spacing: 22) {
                    ZStack {
                        // Subtle inner border
                        RoundedRectangle(cornerRadius: 24, style: .continuous)
                            .strokeBorder(
                                (scanLocked ? Color(red: 0.20, green: 0.82, blue: 0.44) : Color.white.opacity(0.22)),
                                lineWidth: scanLocked ? 2.4 : 1.0
                            )
                            .frame(width: frameSize, height: frameSize)

                        // Glowing Apple corner brackets
                        QRCornerBrackets(
                            color: scanLocked
                                ? Color(red: 0.20, green: 0.85, blue: 0.45)
                                : Color(red: 0.14, green: 0.54, blue: 1.0)
                        )
                        .frame(width: frameSize, height: frameSize)
                        .scaleEffect(scanLocked ? 0.96 : 1.0)
                        .animation(.spring(response: 0.24, dampingFraction: 0.72), value: scanLocked)

                        // Smooth sweeping laser scan line
                        if !scanLocked {
                            VStack(spacing: 0) {
                                Rectangle()
                                    .fill(
                                        LinearGradient(
                                            colors: [
                                                Color(red: 0.14, green: 0.56, blue: 1.0).opacity(0.0),
                                                Color(red: 0.14, green: 0.56, blue: 1.0).opacity(0.28),
                                            ],
                                            startPoint: .top,
                                            endPoint: .bottom
                                        )
                                    )
                                    .frame(height: 36)
                                Capsule()
                                    .fill(
                                        LinearGradient(
                                            colors: [
                                                Color(red: 0.22, green: 0.65, blue: 1.0).opacity(0.15),
                                                Color(red: 0.30, green: 0.78, blue: 1.0),
                                                Color(red: 0.22, green: 0.65, blue: 1.0).opacity(0.15),
                                            ],
                                            startPoint: .leading,
                                            endPoint: .trailing
                                        )
                                    )
                                    .frame(height: 2.5)
                                    .shadow(color: Color(red: 0.16, green: 0.62, blue: 1.0).opacity(0.85), radius: 6, y: 0)
                            }
                            .frame(width: frameSize - 24)
                            .offset(y: beamDown ? (frameSize * 0.40) : -(frameSize * 0.42))
                            .onAppear {
                                beamDown = false
                                withAnimation(.easeInOut(duration: 1.85).repeatForever(autoreverses: true)) {
                                    beamDown = true
                                }
                            }
                        } else {
                            Image(systemName: "checkmark.circle.fill")
                                .font(.system(size: 46, weight: .semibold))
                                .foregroundStyle(Color(red: 0.22, green: 0.86, blue: 0.48))
                                .transition(.scale.combined(with: .opacity))
                        }
                    }
                    .clipShape(RoundedRectangle(cornerRadius: 24, style: .continuous))

                    VStack(spacing: 14) {
                        Text(scanLocked ? "识别成功，正在授权..." : "将电脑端 Qlink 登录二维码放入框内")
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 18)
                            .padding(.vertical, 9)
                            .background(.ultraThinMaterial, in: Capsule())
                            .environment(\.colorScheme, .dark)

                        Button {
                            UIImpactFeedbackGenerator(style: .light).impactOccurred()
                            torchOn.toggle()
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: torchOn ? "flashlight.on.fill" : "flashlight.off.fill")
                                    .font(.system(size: 14, weight: .semibold))
                                Text(torchOn ? "关闭手电筒" : "打开手电筒")
                                    .font(.footnote.weight(.medium))
                            }
                            .foregroundStyle(torchOn ? Color.yellow : Color.white.opacity(0.9))
                            .padding(.horizontal, 16)
                            .padding(.vertical, 9)
                            .background(
                                (torchOn ? Color.yellow.opacity(0.18) : Color.white.opacity(0.14)),
                                in: Capsule()
                            )
                        }
                        .buttonStyle(.plain)
                    }
                }
            } else {
                VStack(spacing: 14) {
                    Text(permissionDenied ? "需要相机权限以扫码授权" : "手动输入二维码口令")
                        .font(.headline)
                        .foregroundStyle(.white)
                    Text("请前往系统设置开启相机权限，或粘贴电脑端二维码口令（qlink://qr-login?id=...）")
                        .font(.footnote)
                        .foregroundStyle(Color.white.opacity(0.75))
                        .multilineTextAlignment(.center)
                    TextField("qlink://qr-login?id=...", text: $manualCode)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .padding(12)
                        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 12))
                        .foregroundStyle(.white)
                    Button("继续授权") {
                        let trimmed = manualCode.trimmingCharacters(in: .whitespacesAndNewlines)
                        if !trimmed.isEmpty { onDetected(trimmed) }
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 12)
                    .background(Color(red: 0.0, green: 0.478, blue: 1.0), in: Capsule())
                    .foregroundStyle(.white)
                    .font(.headline)
                    .disabled(manualCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
                .padding(22)
                .background(Color(red: 0.11, green: 0.14, blue: 0.20), in: RoundedRectangle(cornerRadius: 22))
                .padding(.horizontal, 26)
            }

            // Top Navigation Bar
            VStack {
                HStack {
                    Button(action: onClose) {
                        Image(systemName: "chevron.left")
                            .font(.system(size: 17, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(width: 40, height: 40)
                            .background(Color.black.opacity(0.45), in: Circle())
                    }
                    Spacer()
                    Text("扫码登录电脑")
                        .font(.headline)
                        .foregroundStyle(.white)
                    Spacer()
                    Button(showManual ? "扫码" : "手动") {
                        showManual.toggle()
                    }
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(Color(red: 0.54, green: 0.78, blue: 1.0))
                    .padding(.horizontal, 12)
                    .padding(.vertical, 7)
                    .background(Color.black.opacity(0.4), in: Capsule())
                }
                .padding(.horizontal, 16)
                .padding(.top, 10)
                Spacer()
            }
        }
    }
}

private struct QRScannerMaskOverlay: View {
    let frameSize: CGFloat

    var body: some View {
        GeometryReader { geo in
            let rect = CGRect(
                x: (geo.size.width - frameSize) / 2,
                y: (geo.size.height - frameSize) / 2 - 42,
                width: frameSize,
                height: frameSize
            )
            Path { path in
                path.addRect(CGRect(origin: .zero, size: geo.size))
                path.addRoundedRect(in: rect, cornerSize: CGSize(width: 24, height: 24))
            }
            .fill(Color.black.opacity(0.56), style: FillStyle(eoFill: true))
        }
    }
}

private struct QRCornerBrackets: View {
    let color: Color
    private let len: CGFloat = 26
    private let radius: CGFloat = 20
    private let width: CGFloat = 4

    var body: some View {
        Canvas { ctx, size in
            let w = size.width
            let h = size.height
            let r = radius
            let l = len
            let style = StrokeStyle(lineWidth: width, lineCap: .round, lineJoin: .round)

            var p = Path()
            // Top-left
            p.move(to: CGPoint(x: 2, y: l))
            p.addLine(to: CGPoint(x: 2, y: r))
            p.addQuadCurve(to: CGPoint(x: r, y: 2), control: CGPoint(x: 2, y: 2))
            p.addLine(to: CGPoint(x: l, y: 2))
            // Top-right
            p.move(to: CGPoint(x: w - l, y: 2))
            p.addLine(to: CGPoint(x: w - r, y: 2))
            p.addQuadCurve(to: CGPoint(x: w - 2, y: r), control: CGPoint(x: w - 2, y: 2))
            p.addLine(to: CGPoint(x: w - 2, y: l))
            // Bottom-left
            p.move(to: CGPoint(x: 2, y: h - l))
            p.addLine(to: CGPoint(x: 2, y: h - r))
            p.addQuadCurve(to: CGPoint(x: r, y: h - 2), control: CGPoint(x: 2, y: h - 2))
            p.addLine(to: CGPoint(x: l, y: h - 2))
            // Bottom-right
            p.move(to: CGPoint(x: w - l, y: h - 2))
            p.addLine(to: CGPoint(x: w - r, y: h - 2))
            p.addQuadCurve(to: CGPoint(x: w - 2, y: h - r), control: CGPoint(x: w - 2, y: h - 2))
            p.addLine(to: CGPoint(x: w - 2, y: h - l))

            ctx.stroke(p, with: .color(color), style: style)
        }
        .shadow(color: color.opacity(0.65), radius: 5)
    }
}

private struct QRCameraRepresentable: UIViewControllerRepresentable {
    @Binding var torchOn: Bool
    let onDetected: (String) -> Void
    let onPermissionDenied: () -> Void

    func makeUIViewController(context: Context) -> QRCameraController {
        let vc = QRCameraController()
        vc.onDetected = onDetected
        vc.onPermissionDenied = onPermissionDenied
        return vc
    }

    func updateUIViewController(_ uiViewController: QRCameraController, context: Context) {
        uiViewController.setTorch(enabled: torchOn)
    }
}

private final class QRCameraController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    var onDetected: ((String) -> Void)?
    var onPermissionDenied: (() -> Void)?

    private let session = AVCaptureSession()
    private var previewLayer: AVCaptureVideoPreviewLayer?
    private var videoDevice: AVCaptureDevice?
    private var didDetect = false

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        checkAndStart()
    }

    func setTorch(enabled: Bool) {
        guard let dev = videoDevice, dev.hasTorch else { return }
        try? dev.lockForConfiguration()
        dev.torchMode = enabled ? .on : .off
        dev.unlockForConfiguration()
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
        updatePreviewOrientation()

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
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
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            self?.session.stopRunning()
        }
    }

    func metadataOutput(
        _ output: AVCaptureMetadataOutput,
        didOutput metadataObjects: [AVMetadataObject],
        from connection: AVCaptureConnection
    ) {
        guard !didDetect,
              let obj = metadataObjects.first as? AVMetadataMachineReadableCodeObject,
              let raw = obj.stringValue, !raw.isEmpty else { return }
        didDetect = true
        session.stopRunning()
        onDetected?(raw)
    }
}
