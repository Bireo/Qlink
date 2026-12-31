#if os(macOS)
import AppKit
import SwiftUI

struct MacDevTelemetryEvent: Identifiable, Equatable {
    let seq: UInt64
    let tsMs: UInt64
    let level: String
    let phase: String
    let domain: String
    let action: String
    let outcome: String
    let durationMs: UInt64
    let traceId: String
    let tag: String
    let sessionId: String
    let data: [String: Any]
    let rawJson: String

    var id: UInt64 { seq }

    static func == (lhs: MacDevTelemetryEvent, rhs: MacDevTelemetryEvent) -> Bool {
        lhs.seq == rhs.seq
    }

    init?(dict: [String: Any]) {
        guard let seqNum = (dict["seq"] as? NSNumber)?.uint64Value else { return nil }
        self.seq = seqNum
        self.tsMs = (dict["ts_ms"] as? NSNumber)?.uint64Value ?? 0
        self.level = (dict["level"] as? String) ?? "INFO"
        self.phase = (dict["phase"] as? String) ?? "IDLE"
        self.domain = (dict["domain"] as? String) ?? ""
        self.action = (dict["action"] as? String) ?? ""
        self.outcome = (dict["outcome"] as? String) ?? ""
        self.durationMs = (dict["duration_ms"] as? NSNumber)?.uint64Value ?? 0
        self.traceId = (dict["trace_id"] as? String) ?? ""
        self.tag = (dict["tag"] as? String) ?? ""
        self.sessionId = (dict["session_id"] as? String) ?? ""
        self.data = (dict["data"] as? [String: Any]) ?? [:]
        if let rawData = try? JSONSerialization.data(withJSONObject: dict, options: [.prettyPrinted, .sortedKeys]),
           let str = String(data: rawData, encoding: .utf8) {
            self.rawJson = str
        } else {
            self.rawJson = "{}"
        }
    }
}

/// 1:1 macOS adaptation of Windows `apps/desktop/src/components/DevMonitorDrawer.tsx`:
/// Real-time blackbox event stream, anomaly aggregation, ZIP export/upload, and `#if QLINK_DEV_CHANNEL` 10-Stage AutoTest.
struct MacDevMonitorView: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    @ObservedObject var hostManager: MacHostManager
    @ObservedObject var account: MacAccountStore
    @Environment(\.colorScheme) private var systemColorScheme
    private var palette: QPalette {
        QPalette(isDark: account.themeMode.resolvesDark(systemIsDark: systemColorScheme == .dark))
    }
    var onClose: (() -> Void)? = nil

    init(
        bridge: QlinkBridge,
        hostManager: MacHostManager,
        account: MacAccountStore,
        onClose: (() -> Void)? = nil
    ) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self.hostManager = hostManager
        self.account = account
        self.onClose = onClose
    }

    enum Tab: String, CaseIterable {
        case dashboard = "实时连接"
        case events = "全量流"
        case anomalies = "病因汇总"
    }

    enum FilterKind: String, CaseIterable {
        case all = "全部"
        case err = "错误/告警"
        case ui = "按钮/UI"
        case api = "API"
        case conn = "连接态"
        case mark = "异常锚点"
    }

    @State private var tab: Tab = .dashboard
    @State private var filter: FilterKind = .all
    @State private var query: String = ""
    @State private var events: [MacDevTelemetryEvent] = []
    @State private var latestSeq: UInt64 = 0
    @State private var errorCount: Int = 0
    @State private var warnCount: Int = 0
    @State private var markCount: Int = 0
    @State private var hostSnap: MacDevTelemetryEvent? = nil
    @State private var viewerSnap: MacDevTelemetryEvent? = nil
    @State private var expandedSeq: UInt64? = nil
    @State private var busyAction: String? = nil
    @State private var statusBanner: (isError: Bool, text: String)? = nil
    @State private var pollTimer: Timer? = nil

    // AutoTest state (populated under #if QLINK_DEV_CHANNEL)
    @State private var autoTestRunning: Bool = false
    @State private var autoTestSummaryText: String = ""
    @State private var autoTestStages: [[String: Any]] = []

    private var filteredEvents: [MacDevTelemetryEvent] {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return events.filter { ev in
            switch filter {
            case .all: break
            case .err:
                if ev.level != "ERROR" && ev.level != "WARN" { return false }
            case .ui:
                if !ev.domain.hasPrefix("ui.") { return false }
            case .api:
                if !ev.domain.hasPrefix("http.") && !ev.domain.hasPrefix("ipc.") { return false }
            case .conn:
                if ev.phase != "CONNECTED" && ev.domain != "conn_snapshot" { return false }
            case .mark:
                if ev.domain != "user_mark" { return false }
            }
            guard !q.isEmpty else { return true }
            return ev.domain.lowercased().contains(q)
                || ev.action.lowercased().contains(q)
                || ev.tag.lowercased().contains(q)
                || ev.traceId.lowercased().contains(q)
                || ev.rawJson.lowercased().contains(q)
        }.reversed()
    }

    private var anomalyGroups: [(tag: String, count: Int, latest: MacDevTelemetryEvent)] {
        var map: [String: (Int, MacDevTelemetryEvent)] = [:]
        for ev in events {
            let key = !ev.tag.isEmpty ? ev.tag : (ev.level == "ERROR" ? "ERROR" : "")
            guard !key.isEmpty else { continue }
            if let existing = map[key] {
                map[key] = (existing.0 + 1, ev)
            } else {
                map[key] = (1, ev)
            }
        }
        return map.map { (tag: $0.key, count: $0.value.0, latest: $0.value.1) }
            .sorted { $0.count > $1.count }
    }

    private var activeSessionId: String {
        if let sid = viewerSnap?.sessionId, !sid.isEmpty { return sid }
        if let sid = hostSnap?.sessionId, !sid.isEmpty { return sid }
        return ""
    }

    var body: some View {
        VStack(spacing: 0) {
            // Header Bar
            HStack(spacing: 12) {
                HStack(spacing: 8) {
                    Image(systemName: "waveform.path.ecg")
                        .font(.system(size: 16, weight: .bold))
                        .foregroundStyle(Color(hex: 0x38BDF8))
                    Text(DevTelemetry.isDevChannel ? "Qlink Dev 实时全链路监测台" : "Qlink 黑匣子诊断监测台")
                        .font(.system(size: 15, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    QChannelBadge(palette: palette)
                }

                HStack(spacing: 6) {
                    Text("\(events.count) 条事件")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(palette.accent)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(palette.accentSoft, in: Capsule())

                    if errorCount > 0 {
                        Text("\(errorCount) 错")
                            .font(.system(size: 11, weight: .bold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 3)
                            .background(palette.red, in: Capsule())
                    }
                    if warnCount > 0 {
                        Text("\(warnCount) 警")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(Color.black)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 3)
                            .background(palette.orange, in: Capsule())
                    }
                    if markCount > 0 {
                        Text("\(markCount) 标记")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(palette.orange)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 3)
                            .background(palette.orangeSoft, in: Capsule())
                    }
                }

                Spacer()

                Picker("", selection: $tab) {
                    Text("实时连接").tag(Tab.dashboard)
                    Text("全量流 (\(events.count))").tag(Tab.events)
                    Text("病因汇总 (\(anomalyGroups.count))").tag(Tab.anomalies)
                }
                .pickerStyle(.segmented)
                .frame(width: 290)

                if let onClose {
                    Button("关闭", action: onClose)
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                }
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 12)
            .background(palette.bgTitlebar)

            Divider().overlay(palette.borderHairline)

            if let banner = statusBanner {
                HStack {
                    Image(systemName: banner.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                        .foregroundStyle(banner.isError ? palette.red : palette.green)
                    Text(banner.text)
                        .font(.system(size: 12))
                        .foregroundStyle(palette.textPrimary)
                    Spacer()
                    Button { statusBanner = nil } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 11))
                            .foregroundStyle(palette.textTertiary)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
                .background(banner.isError ? palette.redSoft : palette.greenSoft)
            }

            // Tab Content
            Group {
                switch tab {
                case .dashboard:
                    dashboardTab
                case .events:
                    eventsTab
                case .anomalies:
                    anomaliesTab
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(palette.bgCanvas)

            Divider().overlay(palette.borderHairline)

            // Bottom Toolbar
            HStack(spacing: 8) {
                Button("标记当前异常") {
                    _ = DevTelemetry.markAnomaly("用户手动标记异常")
                    pollOnce()
                    statusBanner = (false, "已打上异常锚点（USER_MARK），导出切片将锁定前60秒+后15秒")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)

                Button(busyAction == "upload-slice" ? "上传中..." : "上传异常切片") {
                    uploadDiag(sliceOnly: true)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(busyAction != nil)

                Button(busyAction == "upload-full" ? "上传中..." : "上传完整诊断包") {
                    uploadDiag(sliceOnly: false)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(busyAction != nil)

                Button("本地导出切片 ZIP") {
                    exportDiag(sliceOnly: true)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(busyAction != nil)

                Button("本地导出完整 ZIP") {
                    exportDiag(sliceOnly: false)
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(busyAction != nil)

                Button("复制最近异常") {
                    copyRecentAnomalies()
                }
                .buttonStyle(.bordered)
                .controlSize(.small)

                Spacer()

                Button("清空视图", role: .destructive) {
                    events.removeAll()
                    latestSeq = 0
                    errorCount = 0
                    warnCount = 0
                    markCount = 0
                    DevTelemetry.clear()
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .background(palette.bgTitlebar)
        }
        .frame(minWidth: 840, minHeight: 560)
        .onAppear {
            pollOnce()
            pollTimer = Timer.scheduledTimer(withTimeInterval: 0.8, repeats: true) { _ in
                Task { @MainActor in
                    pollOnce()
                }
            }
        }
        .onDisappear {
            pollTimer?.invalidate()
            pollTimer = nil
        }
    }

    // MARK: - Tab 1: Dashboard

    private var dashboardTab: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                metricCard(
                    title: "被控端 Host 实时快照（macOS ScreenCaptureKit + VideoToolbox）",
                    snap: hostSnap,
                    fallbackStatus: hostManager.isHosting
                        ? "\(hostManager.hostStateText) · 帧数 \(hostManager.pushedVideoFrames)"
                        : "未开启被控端"
                )

                metricCard(
                    title: "本机作为控制端快照（macOS Viewer）",
                    snap: viewerSnap,
                    fallbackStatus: bridge.isConnected
                        ? String(format: "%@ · %@ · 估算帧延迟 %.1f ms · RTT %.1f ms · %.1f Mbps", telemetryStore.telemetry.routeName, telemetryStore.telemetry.renderedFps.map { String(format: "%.0f fps", $0) } ?? "— fps", telemetryStore.telemetry.displayFrameDelayMs, telemetryStore.telemetry.rttMs, telemetryStore.telemetry.kbps / 1000.0)
                        : "未连接 / 无实时视频流"
                )

                // 10-Stage AutoTest Section (#if QLINK_DEV_CHANNEL)
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Label("10 阶段极限全功能自测 (AutoTest)", systemImage: "bolt.shield.fill")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(palette.textPrimary)
                        Spacer()
                        #if QLINK_DEV_CHANNEL
                        if autoTestRunning {
                            Button("停止自测", role: .destructive) {
                                bridge.stopAutoTest()
                                autoTestRunning = false
                                refreshAutoTestStatus()
                                statusBanner = (false, "已停止 10 阶段 AutoTest")
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        }
                        Button(autoTestRunning ? "运行中..." : "启动 10 阶段 AutoTest") {
                            let rc = bridge.startAutoTest()
                            if rc == 0 {
                                autoTestRunning = true
                                statusBanner = (false, "已启动 10 阶段极限全功能自测")
                                refreshAutoTestStatus()
                            } else {
                                statusBanner = (true, "启动 AutoTest 失败 (rc=\(rc))：请先建立有效远控会话")
                            }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(autoTestRunning)
                        #else
                        Text("仅 Debug / 内测通道可用")
                            .font(.system(size: 11.5))
                            .foregroundStyle(palette.textTertiary)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(palette.bgSubtle, in: Capsule())
                        #endif
                    }

                    #if QLINK_DEV_CHANNEL
                    if !autoTestSummaryText.isEmpty {
                        Text(autoTestSummaryText)
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(palette.accent)
                    }
                    if autoTestStages.isEmpty {
                        Text("覆盖 10 个核心压测阶段（P50/P95/P99 帧延迟、FEC 恢复、码率自适应、多轮切档、键鼠/PTY/文件并发与断网重连）。")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textSecondary)
                    } else {
                        LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 8) {
                            ForEach(Array(autoTestStages.enumerated()), id: \.offset) { idx, st in
                                let name = (st["name"] as? String) ?? "Stage \(idx + 1)"
                                let verdict = (st["verdict"] as? String) ?? ((st["passed"] as? Bool) == true ? "PASS" : "RUNNING")
                                let p50 = (st["p50_ms"] as? NSNumber)?.doubleValue
                                let p95 = (st["p95_ms"] as? NSNumber)?.doubleValue
                                let p99 = (st["p99_ms"] as? NSNumber)?.doubleValue
                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("\(idx + 1). \(name)")
                                            .font(.system(size: 12, weight: .semibold))
                                            .foregroundStyle(palette.textPrimary)
                                        if let p50, let p95, let p99 {
                                            Text(String(format: "p50=%.1fms · p95=%.1fms · p99=%.1fms", p50, p95, p99))
                                                .font(.system(size: 11, design: .monospaced))
                                                .foregroundStyle(palette.textSecondary)
                                        }
                                    }
                                    Spacer()
                                    Text(verdict)
                                        .font(.system(size: 10.5, weight: .bold))
                                        .foregroundStyle(verdict.contains("PASS") ? palette.greenText : palette.accent)
                                        .padding(.horizontal, 7)
                                        .padding(.vertical, 2)
                                        .background(verdict.contains("PASS") ? palette.greenSoft : palette.accentSoft, in: Capsule())
                                }
                                .padding(9)
                                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                            }
                        }
                    }
                    #else
                    Text("当前为 Release 正式版构建，10-Stage AutoTest 压测器已按发行版规范禁用；本地诊断日志记录与 ZIP 导出仍可正常使用。")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.textSecondary)
                    #endif
                }
                .padding(14)
                .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
            }
            .padding(18)
        }
    }

    private func metricCard(title: String, snap: MacDevTelemetryEvent?, fallbackStatus: String) -> some View {
        let d = snap?.data ?? [:]
        func num(_ key: String, digits: Int = 1) -> String {
            if let v = d[key] as? NSNumber {
                return String(format: "%.\(digits)f", v.doubleValue)
            }
            return "-"
        }
        return VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(title)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(palette.textPrimary)
                Spacer()
                Text(snap != nil ? "\(String(describing: d["route"] ?? "连接中")) · SID:\(snap!.sessionId.prefix(8))" : fallbackStatus)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(snap != nil ? palette.greenText : palette.textSecondary)
            }

            LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible())], spacing: 8) {
                statCell("RTT (Host/View)", "\(num("host_rtt_ms")) / \(num("rtt_ms")) ms")
                statCell("FPS (编/渲)", "\(num("fps", digits: 0)) / \(num("rendered_fps", digits: 0))")
                statCell("真丢包 (下/原)", "\(num("host_dl_loss_pct", digits: 2))% / \(num("raw_dl_loss_pct", digits: 2))%")
                statCell("码率 (kbps)", "\(num("bitrate_target_kbps", digits: 0)) / \(num("bitrate_video_kbps", digits: 0))")
                statCell("五段 p50 (采/编)", "\(num("cap_p50_ms")) / \(num("enc_p50_ms")) ms")
                statCell("网+FEC / 解码提交 / 显", "\(num("net_fec_p50_ms")) / \(num("dec_p50_ms")) / \(num("present_p50_ms")) ms")
                statCell("本地掉帧 / FEC败", "\(d["local_drop_frames"] ?? "-") / \(d["fec_unrec_frames"] ?? "-")")
                statCell("编码格式", "\(d["codec"] ?? telemetryStore.telemetry.codecName)")
            }
        }
        .padding(14)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
    }

    private func statCell(_ label: String, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(label)
                .font(.system(size: 10.5))
                .foregroundStyle(palette.textTertiary)
            Text(value)
                .font(.system(size: 12, weight: .semibold, design: .monospaced))
                .foregroundStyle(palette.textPrimary)
                .lineLimit(1)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(8)
        .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    // MARK: - Tab 2: Events Stream

    private var eventsTab: some View {
        VStack(spacing: 0) {
            HStack(spacing: 6) {
                ForEach(FilterKind.allCases, id: \.self) { k in
                    Button(k.rawValue) {
                        filter = k
                    }
                    .buttonStyle(.plain)
                    .font(.system(size: 11.5, weight: filter == k ? .semibold : .regular))
                    .foregroundStyle(filter == k ? .white : palette.textSecondary)
                    .padding(.horizontal, 9)
                    .padding(.vertical, 4)
                    .background(filter == k ? palette.accent : palette.bgSubtle, in: Capsule())
                }

                Spacer()

                TextField("过滤域名/动作/错误/trace_id...", text: $query)
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 220)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 10)

            Divider().overlay(palette.borderHairline)

            if filteredEvents.isEmpty {
                VStack(spacing: 8) {
                    Image(systemName: "doc.text.magnifyingglass")
                        .font(.system(size: 30))
                        .foregroundStyle(palette.textTertiary)
                    Text("暂无匹配的遥测事件")
                        .font(.system(size: 13))
                        .foregroundStyle(palette.textTertiary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(filteredEvents) { ev in
                            VStack(alignment: .leading, spacing: 6) {
                                HStack(spacing: 8) {
                                    Text(formatTimestamp(ev.tsMs))
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(palette.textTertiary)
                                    Text(ev.level)
                                        .font(.system(size: 11, weight: .bold, design: .monospaced))
                                        .foregroundStyle(ev.level == "ERROR" ? palette.red : (ev.level == "WARN" ? palette.orange : palette.accent))
                                    Text(ev.domain)
                                        .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                                        .foregroundStyle(palette.indigo)
                                    Text(ev.action)
                                        .font(.system(size: 11.5, design: .monospaced))
                                        .foregroundStyle(palette.textPrimary)
                                        .lineLimit(1)
                                    Spacer()
                                    Text(ev.outcome == "ok" ? "✓" : "✗ \(ev.outcome)")
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(ev.outcome == "ok" ? palette.greenText : palette.red)
                                    if ev.durationMs > 0 {
                                        Text("\(ev.durationMs)ms")
                                            .font(.system(size: 11, design: .monospaced))
                                            .foregroundStyle(palette.textTertiary)
                                    }
                                    if !ev.tag.isEmpty {
                                        Text(ev.tag)
                                            .font(.system(size: 10, weight: .bold))
                                            .foregroundStyle(.white)
                                            .padding(.horizontal, 5)
                                            .padding(.vertical, 1)
                                            .background(palette.red, in: RoundedRectangle(cornerRadius: 4, style: .continuous))
                                    }
                                }
                                .contentShape(Rectangle())
                                .onTapGesture {
                                    expandedSeq = (expandedSeq == ev.seq) ? nil : ev.seq
                                }

                                if expandedSeq == ev.seq {
                                    Text(ev.rawJson)
                                        .font(.system(size: 10.5, design: .monospaced))
                                        .foregroundStyle(palette.textSecondary)
                                        .textSelection(.enabled)
                                        .padding(8)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                }
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 7)
                            .background(
                                ev.level == "ERROR"
                                    ? palette.redSoft.opacity(0.45)
                                    : (ev.domain == "user_mark" ? palette.orangeSoft.opacity(0.5) : Color.clear)
                            )
                            Divider().overlay(palette.borderHairline)
                        }
                    }
                }
            }
        }
    }

    // MARK: - Tab 3: Anomalies

    private var anomaliesTab: some View {
        ScrollView {
            VStack(spacing: 10) {
                if anomalyGroups.isEmpty {
                    Text("当前无异常告警记录")
                        .font(.system(size: 13))
                        .foregroundStyle(palette.textTertiary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 60)
                } else {
                    ForEach(anomalyGroups, id: \.tag) { grp in
                        VStack(alignment: .leading, spacing: 5) {
                            HStack {
                                Text(grp.tag)
                                    .font(.system(size: 13.5, weight: .bold))
                                    .foregroundStyle(palette.red)
                                Spacer()
                                Text("累计 \(grp.count) 次")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(palette.textPrimary)
                            }
                            Text("最近一次：\(grp.latest.domain) · \(grp.latest.action) (\(grp.latest.outcome)) · \(formatTimestamp(grp.latest.tsMs))")
                                .font(.system(size: 12))
                                .foregroundStyle(palette.textSecondary)
                        }
                        .padding(12)
                        .background(palette.redSoft.opacity(0.5), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 11, style: .continuous).strokeBorder(palette.red.opacity(0.35), lineWidth: 1))
                    }
                }
            }
            .padding(16)
        }
    }

    // MARK: - Telemetry Actions

    private func pollOnce() {
        let raw = DevTelemetry.poll(sinceSeq: latestSeq)
        guard let data = raw.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            refreshAutoTestStatus()
            return
        }
        if let seq = (obj["latest_seq"] as? NSNumber)?.uint64Value, seq > latestSeq {
            latestSeq = seq
        }
        if let ec = (obj["error_count"] as? NSNumber)?.intValue { errorCount = ec }
        if let wc = (obj["warn_count"] as? NSNumber)?.intValue { warnCount = wc }
        if let mc = (obj["mark_count"] as? NSNumber)?.intValue { markCount = mc }
        if let hs = obj["latest_host_snapshot"] as? [String: Any], let parsed = MacDevTelemetryEvent(dict: hs) {
            hostSnap = parsed
        }
        if let vs = obj["latest_viewer_snapshot"] as? [String: Any], let parsed = MacDevTelemetryEvent(dict: vs) {
            viewerSnap = parsed
        }
        if let arr = obj["events"] as? [[String: Any]], !arr.isEmpty {
            let parsed = arr.compactMap { MacDevTelemetryEvent(dict: $0) }
            if !parsed.isEmpty {
                events.append(contentsOf: parsed)
                if events.count > 800 {
                    events = Array(events.suffix(800))
                }
            }
        }
        refreshAutoTestStatus()
    }

    private func refreshAutoTestStatus() {
        #if QLINK_DEV_CHANNEL
        let raw = bridge.autoTestStatusJson()
        guard let data = raw.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return }
        if let running = obj["running"] as? Bool {
            autoTestRunning = running
        }
        if let summary = obj["summary"] as? String {
            autoTestSummaryText = summary
        }
        if let stages = obj["stages"] as? [[String: Any]] {
            autoTestStages = stages
        }
        #endif
    }

    private func exportDiag(sliceOnly: Bool) {
        busyAction = sliceOnly ? "export-slice" : "export-full"
        do {
            let url = try DevTelemetry.exportZipURL(sliceOnly: sliceOnly)
            DevTelemetry.presentShareSheet(for: url)
            statusBanner = (false, "已导出\(sliceOnly ? "异常切片" : "完整")诊断包：\(url.lastPathComponent)")
        } catch {
            statusBanner = (true, error.localizedDescription)
        }
        busyAction = nil
    }

    private func uploadDiag(sliceOnly: Bool) {
        busyAction = sliceOnly ? "upload-slice" : "upload-full"
        let hubHttp = account.hubHttp
        let token = account.token
        let devId = hostManager.localDeviceId
        let sid = activeSessionId
        Task {
            do {
                let msg = try await DevTelemetry.uploadZipToHub(
                    hubHttp: hubHttp,
                    token: token,
                    deviceId: devId,
                    sessionId: sid,
                    sliceOnly: sliceOnly
                )
                await MainActor.run {
                    busyAction = nil
                    statusBanner = (false, msg)
                }
            } catch {
                await MainActor.run {
                    busyAction = nil
                    statusBanner = (true, error.localizedDescription)
                }
            }
        }
    }

    private func copyRecentAnomalies() {
        let errs = events.filter { $0.level == "ERROR" || $0.level == "WARN" || !$0.tag.isEmpty }.suffix(50)
        let text = errs.map(\.rawJson).joined(separator: "\n")
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text.isEmpty ? "暂无异常记录" : text, forType: .string)
        statusBanner = (false, "已复制最近 \(errs.count) 条异常/告警 JSON")
    }

    private func formatTimestamp(_ ms: UInt64) -> String {
        guard ms > 0 else { return "--:--:--" }
        let df = DateFormatter()
        df.dateFormat = "HH:mm:ss"
        return df.string(from: Date(timeIntervalSince1970: Double(ms) / 1000.0))
    }
}
#endif
