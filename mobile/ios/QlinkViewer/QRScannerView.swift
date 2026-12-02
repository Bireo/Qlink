import AVFoundation
import SwiftUI
import UIKit

/// Native AVFoundation QR Scanner for authorizing Windows desktop QR login.
struct QRScannerView: View {
    let onDetected: (String) -> Void
    let onClose: () -> Void

    @State private var permissionDenied = false
    @State private var showManual = false
    @State private var manualCode = ""

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            if !permissionDenied && !showManual {
                QRCameraRepresentable(
                    onDetected: onDetected,
                    onPermissionDenied: { permissionDenied = true }
                )
                .ignoresSafeArea()

                VStack(spacing: 18) {
                    RoundedRectangle(cornerRadius: 24, style: .continuous)
                        .strokeBorder(Color(red: 0.18, green: 0.47, blue: 1.0), lineWidth: 2.5)
                        .frame(width: 236, height: 236)
                        .background(Color.white.opacity(0.03), in: RoundedRectangle(cornerRadius: 24, style: .continuous))
                    Text("对准电脑端 Qlink 登录二维码")
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                        .background(Color.black.opacity(0.55), in: Capsule())
                }
            } else {
                VStack(spacing: 14) {
                    Text(permissionDenied ? "需要相机权限以扫码授权" : "手动输入二维码口令")
                        .font(.headline)
                        .foregroundStyle(.white)
                    Text("请前往系统设置开启相机权限，或粘贴电脑端二维码口令（qlink://qr-login/...）")
                        .font(.footnote)
                        .foregroundStyle(Color.white.opacity(0.75))
                        .multilineTextAlignment(.center)
                    TextField("qlink://qr-login/...", text: $manualCode)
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
                    .background(Color(red: 0.18, green: 0.47, blue: 1.0), in: RoundedRectangle(cornerRadius: 12))
                    .foregroundStyle(.white)
                    .font(.headline)
                    .disabled(manualCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
                .padding(22)
                .background(Color(red: 0.11, green: 0.14, blue: 0.20), in: RoundedRectangle(cornerRadius: 22))
                .padding(.horizontal, 26)
            }

            VStack {
                HStack {
                    Button(action: onClose) {
                        Image(systemName: "chevron.left")
                            .font(.system(size: 17, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(width: 40, height: 40)
                            .background(Color.black.opacity(0.5), in: Circle())
                    }
                    Spacer()
                    Text("扫码授权电脑登录")
                        .font(.headline)
                        .foregroundStyle(.white)
                    Spacer()
                    Button(showManual ? "扫码" : "手动") {
                        showManual.toggle()
                    }
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(Color(red: 0.54, green: 0.75, blue: 1.0))
                }
                .padding(.horizontal, 16)
                .padding(.top, 10)
                Spacer()
            }
        }
    }
}

private struct QRCameraRepresentable: UIViewControllerRepresentable {
    let onDetected: (String) -> Void
    let onPermissionDenied: () -> Void

    func makeUIViewController(context: Context) -> QRCameraController {
        let vc = QRCameraController()
        vc.onDetected = onDetected
        vc.onPermissionDenied = onPermissionDenied
        return vc
    }

    func updateUIViewController(_ uiViewController: QRCameraController, context: Context) {}
}

private final class QRCameraController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    var onDetected: ((String) -> Void)?
    var onPermissionDenied: (() -> Void)?

    private let session = AVCaptureSession()
    private var previewLayer: AVCaptureVideoPreviewLayer?
    private var didDetect = false

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        checkAndStart()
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

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            self?.session.startRunning()
        }
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        previewLayer?.frame = view.bounds
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        if session.isRunning {
            DispatchQueue.global(qos: .utility).async { [weak self] in
                self?.session.stopRunning()
            }
        }
    }

    func metadataOutput(
        _ output: AVCaptureMetadataOutput,
        didOutput metadataObjects: [AVMetadataObject],
        from connection: AVCaptureConnection
    ) {
        guard !didDetect,
              let obj = metadataObjects.first as? AVMetadataMachineReadableCodeObject,
              let text = obj.stringValue,
              !text.isEmpty else { return }
        didDetect = true
        session.stopRunning()
        onDetected?(text)
    }
}
