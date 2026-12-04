import SwiftUI
import UIKit

private let updBrandBlue = Color(red: 0.0, green: 0.478, blue: 1.0)
private let updBrandBlueSoft = Color(red: 0.91, green: 0.949, blue: 1.0)
private let updTextPrimary = Color(red: 0.114, green: 0.114, blue: 0.122)
private let updTextSecondary = Color(red: 0.431, green: 0.431, blue: 0.451)
private let updCardBg = Color(red: 0.961, green: 0.961, blue: 0.969)
private let updDangerRed = Color(red: 1.0, green: 0.231, blue: 0.188)

struct AppUpdateSheet: View {
    @ObservedObject var manager: AppUpdateManager
    let hubHttp: String
    let onToast: (String) -> Void

    @State private var showSourceOptions = false

    private var shareSheetPresented: Binding<Bool> {
        Binding(
            get: { manager.shareFileURL != nil },
            set: { presented in
                if !presented { manager.shareFileURL = nil }
            }
        )
    }

    var body: some View {
        if let manifest = manager.pendingManifest {
            NavigationStack {
                ScrollView {
                    VStack(alignment: .leading, spacing: 16) {
                        headerSection(manifest: manifest)
                        notesSection(manifest: manifest)
                        statusSection(manifest: manifest)
                        actionsSection(manifest: manifest)
                        selfSignHintCard
                    }
                    .padding(20)
                }
                .background(Color.white)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    if !manifest.isMandatory && !manager.downloadPhase.isBusy {
                        ToolbarItem(placement: .navigationBarTrailing) {
                            Button("稍后再说") {
                                manager.dismissForSession()
                            }
                            .foregroundStyle(updTextSecondary)
                        }
                    }
                }
            }
            .interactiveDismissDisabled(manifest.isMandatory || manager.downloadPhase.isBusy)
            .sheet(isPresented: shareSheetPresented) {
                if let fileURL = manager.shareFileURL {
                    ActivityShareSheet(items: [fileURL])
                }
            }
            .confirmationDialog(
                "选择 AltStore / SideStore 更新源操作",
                isPresented: $showSourceOptions,
                titleVisibility: .visible
            ) {
                Button("在 AltStore 中添加自动更新源") {
                    manager.openInSignerStore(scheme: "altstore", hubHttp: hubHttp, onToast: onToast)
                }
                Button("在 SideStore 中添加自动更新源") {
                    manager.openInSignerStore(scheme: "sidestore", hubHttp: hubHttp, onToast: onToast)
                }
                Button("复制更新源链接（JSON）") {
                    manager.copyAltStoreSource(hubHttp: hubHttp, onToast: onToast)
                }
                Button("取消", role: .cancel) {}
            } message: {
                Text("添加到 AltStore / SideStore 后，可在自签工具内自动检测新版本并一键重签升级。")
            }
        }
    }

    private func headerSection(manifest: UpdateManifest) -> some View {
        HStack(spacing: 14) {
            ZStack {
                Circle()
                    .fill(updBrandBlueSoft)
                    .frame(width: 48, height: 48)
                Image(systemName: "arrow.down.app.fill")
                    .font(.system(size: 22, weight: .semibold))
                    .foregroundStyle(updBrandBlue)
            }
            VStack(alignment: .leading, spacing: 3) {
                Text(manifest.isMandatory ? "发现重要安全更新" : "发现 Qlink 新版本")
                    .font(.headline.weight(.bold))
                    .foregroundStyle(updTextPrimary)
                Text("v\(manager.currentVersion) → v\(manifest.version) · 自签 IPA")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(updBrandBlue)
            }
            Spacer()
        }
    }

    private func notesSection(manifest: UpdateManifest) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("更新内容")
                .font(.caption.weight(.semibold))
                .foregroundStyle(updTextSecondary)
            Text(manifest.displayNotes)
                .font(.subheadline)
                .foregroundStyle(updTextPrimary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(14)
                .background(updCardBg, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
    }

    @ViewBuilder
    private func statusSection(manifest: UpdateManifest) -> some View {
        switch manager.downloadPhase {
        case .idle:
            if let sz = manifest.ios?.size, sz > 0 {
                Text("IPA 安装包大小：约 \(AppUpdateManager.formatByteSize(sz))")
                    .font(.caption)
                    .foregroundStyle(updTextSecondary)
            }
        case .downloading(let downloaded, let total):
            VStack(alignment: .leading, spacing: 8) {
                if total > 0 {
                    let frac = min(max(Double(downloaded) / Double(total), 0), 1)
                    ProgressView(value: frac)
                        .tint(updBrandBlue)
                    Text("正在下载 IPA \(Int(frac * 100))%（\(AppUpdateManager.formatByteSize(downloaded)) / \(AppUpdateManager.formatByteSize(total))）")
                        .font(.caption)
                        .foregroundStyle(updTextSecondary)
                } else {
                    ProgressView()
                        .tint(updBrandBlue)
                    Text("正在下载 IPA（已下载 \(AppUpdateManager.formatByteSize(downloaded))）")
                        .font(.caption)
                        .foregroundStyle(updTextSecondary)
                }
            }
        case .verifying:
            HStack(spacing: 8) {
                ProgressView().tint(updBrandBlue)
                Text("正在校验 IPA 完整性...")
                    .font(.caption)
                    .foregroundStyle(updTextSecondary)
            }
        case .ready:
            Label("IPA 已下载并校验完成，请选择发送到轻松签 / 巨魔 / SideStore 完成重签升级。", systemImage: "checkmark.circle.fill")
                .font(.caption)
                .foregroundStyle(updBrandBlue)
        case .failed(let msg):
            Label(msg, systemImage: "exclamationmark.triangle.fill")
                .font(.caption)
                .foregroundStyle(updDangerRed)
        }
    }

    private func actionsSection(manifest: UpdateManifest) -> some View {
        VStack(spacing: 10) {
            switch manager.downloadPhase {
            case .downloading, .verifying:
                Button {
                    manager.cancelDownload()
                } label: {
                    Text("取消下载")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(updTextPrimary)
                        .frame(maxWidth: .infinity)
                        .frame(height: 46)
                        .background(updCardBg, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                }
            case .ready(let fileURL):
                Button {
                    manager.shareFileURL = fileURL
                } label: {
                    Label("发送到签名工具 / 存储到文件", systemImage: "square.and.arrow.up")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(.white)
                        .frame(maxWidth: .infinity)
                        .frame(height: 48)
                        .background(updBrandBlue, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                }
            default:
                Button {
                    manager.downloadAndPrepareIpa()
                } label: {
                    Label(
                        {
                            if case .failed = manager.downloadPhase {
                                return "重新下载新版 IPA"
                            }
                            return "下载新版 IPA 并发送到签名工具"
                        }(),
                        systemImage: "arrow.down.circle.fill"
                    )
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.white)
                    .frame(maxWidth: .infinity)
                    .frame(height: 48)
                    .background(updBrandBlue, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                }
            }

            if !manager.downloadPhase.isBusy {
                HStack(spacing: 10) {
                    Button {
                        showSourceOptions = true
                    } label: {
                        Label("AltStore / SideStore 源", systemImage: "sparkles")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(updBrandBlue)
                            .frame(maxWidth: .infinity)
                            .frame(height: 40)
                            .background(updBrandBlueSoft, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }

                    Button {
                        manager.openIpaInSafari(hubHttp: hubHttp, onToast: onToast)
                    } label: {
                        Label("Safari 下载", systemImage: "safari")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(updTextPrimary)
                            .frame(maxWidth: .infinity)
                            .frame(height: 40)
                            .background(updCardBg, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                }

                if !manifest.isMandatory {
                    Button {
                        manager.skipVersion(manifest.version, onToast: onToast)
                    } label: {
                        Text("忽略此版本")
                            .font(.caption)
                            .foregroundStyle(updTextSecondary)
                            .padding(.top, 4)
                    }
                }
            }
        }
    }

    private var selfSignHintCard: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("自签 IPA 升级说明")
                .font(.caption.weight(.semibold))
                .foregroundStyle(updTextSecondary)
            Text("• 轻松签 / 全能签 / 巨魔（TrollStore）：点上方主按钮下载 IPA，在系统分享菜单选择对应工具即可覆盖安装，数据与账号设置不会丢失。\n• AltStore / SideStore：点击「AltStore / SideStore 源」添加一次官方更新源后，可自动检测并一键重签升级。")
                .font(.caption2)
                .foregroundStyle(updTextSecondary)
                .lineSpacing(3)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(updCardBg.opacity(0.75), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }
}

private struct ActivityShareSheet: UIViewControllerRepresentable {
    let items: [Any]

    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: items, applicationActivities: nil)
    }

    func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}
