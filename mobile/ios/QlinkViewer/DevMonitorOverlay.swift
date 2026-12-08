import SwiftUI

private struct IOSDevEventRow: Identifiable {
    let id: UInt64
    let level: String
    let domain: String
    let action: String
    let outcome: String
    let durationMs: UInt64
    let tag: String
    let dataSummary: String
}

struct DevMonitorOverlay: View {
    let hubHttp: String
    let token: String
    let deviceId: String
    @ObservedObject var bridge: QlinkBridge
    let onToast: (String) -> Void

    @State private var open = false
    @State private var tab = 0 // 0=实时 1=事件 2=异常
    @State private var filter = "all"
    @State private var dragOffset: CGSize = .zero
    @State private var position: CGPoint = CGPoint(x: 68, y: 120)

    @State private var lastSeq: UInt64 = 0
    @State private var errorCount = 0
    @State private var warnCount = 0
    @State private var markCount = 0
    @State private var snapDict: [String: Any]? = nil
    @State private var snapSessionId: String = ""
    @State private var events: [IOSDevEventRow] = []
    @State private var busyAction: String? = nil
    @State private var autoTestRunning = false
    @State private var autoTestStageText = ""
    @State private var autoTestPct = 0
    @State private var autoTestLastRunId = ""
    @State private var stage7Enabled = true
    @State private var stage7FileCount = 0
    @State private var stage7PcapCount = 0
    @State private var stage7Bytes: Int64 = 0

    var body: some View {
        if DevTelemetry.isDevChannel {
            GeometryReader { geo in
                let liveFps = Double(bridge.telemetry.fps)
                let liveRtt = Double(bridge.telemetry.rttMs)
                let snapFps = (snapDict?["fps"] as? NSNumber)?.doubleValue ?? 0
                let snapRtt = (snapDict?["rtt_ms"] as? NSNumber)?.doubleValue ?? 0
                let fps = bridge.isConnected && liveFps > 0.5 ? liveFps : snapFps
                let rtt = bridge.isConnected && liveRtt > 0.5 ? liveRtt : snapRtt
                let dotColor: Color = (errorCount > 0 || rtt >= 120)
                    ? Color.red
                    : (rtt >= 60 ? Color.orange : Color.green)

                Button {
                    open = true
                } label: {
                    HStack(spacing: 6) {
                        Circle()
                            .fill(dotColor)
                            .frame(width: 7, height: 7)
                        Text("DEV")
                            .font(.system(size: 11, weight: .bold, design: .monospaced))
                            .foregroundStyle(Color(red: 0.22, green: 0.74, blue: 0.97))
                        if fps > 0.5 {
                            Text("\(Int(fps.rounded()))f \(Int(rtt.rounded()))ms")
                                .font(.system(size: 10, design: .monospaced))
                                .foregroundStyle(.white)
                        }
                        if errorCount > 0 {
                            Text("E\(errorCount)")
                                .font(.system(size: 10, weight: .bold, design: .monospaced))
                                .foregroundStyle(Color(red: 0.99, green: 0.65, blue: 0.65))
                        }
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Color(red: 0.06, green: 0.09, blue: 0.16).opacity(0.92), in: Capsule())
                    .overlay(
                        Capsule().stroke(
                            errorCount > 0 ? Color.red.opacity(0.85) : Color(red: 0.22, green: 0.74, blue: 0.97).opacity(0.75),
                            lineWidth: 1
                        )
                    )
                    .shadow(color: .black.opacity(0.35), radius: 6, y: 3)
                }
                .position(
                    x: min(max(48, position.x + dragOffset.width), max(48, geo.size.width - 48)),
                    y: min(max(70, position.y + dragOffset.height), max(70, geo.size.height - 70))
                )
                .gesture(
                    DragGesture()
                        .onChanged { val in dragOffset = val.translation }
                        .onEnded { val in
                            position = CGPoint(
                                x: min(max(48, position.x + val.translation.width), max(48, geo.size.width - 48)),
                                y: min(max(70, position.y + val.translation.height), max(70, geo.size.height - 70))
                            )
                            dragOffset = .zero
                        }
                )
            }
            .zIndex(99)
            .task(id: open) {
                while !Task.isCancelled {
                    await pollOnceAsync()
                    try? await Task.sleep(nanoseconds: open ? 1_000_000_000 : 2_500_000_000)
                }
            }
            .sheet(isPresented: $open) {
                sheetBody
                    .presentationDetents([.large])
                    .presentationDragIndicator(.visible)
            }
        }
    }

    private func pollOnceAsync() async {
        let seqSnapshot = lastSeq
        let atRaw = bridge.autoTestStatusJson()
        let (s7Raw, raw) = await Task.detached(priority: .utility) {
            (DevTelemetry.getStage7StatusJSON(), DevTelemetry.poll(sinceSeq: seqSnapshot))
        }.value
        if let atData = atRaw.data(using: .utf8),
           let atObj = try? JSONSerialization.jsonObject(with: atData) as? [String: Any] {
            let runningNow = (atObj["running"] as? Bool) ?? false
            let pctNow = (atObj["progress_pct"] as? NSNumber)?.intValue ?? 0
            let idxNow = (atObj["stage_idx"] as? NSNumber)?.intValue ?? 0
            let totalNow = (atObj["stage_total"] as? NSNumber)?.intValue ?? 14
            let nameNow = (atObj["stage_name"] as? String) ?? ""
            let runIdNow = (atObj["run_id"] as? String) ?? ""
            let wasRunning = autoTestRunning
            autoTestRunning = runningNow
            autoTestPct = pctNow
            autoTestStageText = nameNow.isEmpty ? "" : "S\(idxNow)/\(totalNow) \(nameNow) (\(pctNow)%)"
            if wasRunning && !runningNow && !runIdNow.isEmpty && runIdNow != autoTestLastRunId {
                autoTestLastRunId = runIdNow
                onToast("全功能自测完成，正在自动上传全量日志...")
                runUpload(sliceOnly: false, key: "auto_full")
            }
        }
        if let s7Data = s7Raw.data(using: .utf8),
           let s7 = (try? JSONSerialization.jsonObject(with: s7Data)) as? [String: Any] {
            if let en = s7["enabled"] as? Bool { stage7Enabled = en }
            if let fc = s7["file_count"] as? NSNumber { stage7FileCount = fc.intValue }
            if let pc = s7["pcap_count"] as? NSNumber { stage7PcapCount = pc.intValue }
            if let tb = s7["total_bytes"] as? NSNumber { stage7Bytes = tb.int64Value }
        }
        guard let data = raw.data(using: .utf8),
              let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else { return }
        if let v = obj["error_count"] as? NSNumber { errorCount = v.intValue }
        if let v = obj["warn_count"] as? NSNumber { warnCount = v.intValue }
        if let v = obj["mark_count"] as? NSNumber { markCount = v.intValue }
        if let snap = obj["latest_snapshot"] as? [String: Any] {
            if let d = snap["data"] as? [String: Any] { snapDict = d }
            if let sid = snap["session_id"] as? String { snapSessionId = sid }
        }
        if let latest = (obj["latest_seq"] as? NSNumber)?.uint64Value, latest > lastSeq {
            lastSeq = latest
        }
        if let arr = obj["events"] as? [[String: Any]], !arr.isEmpty {
            var incoming: [IOSDevEventRow] = []
            incoming.reserveCapacity(arr.count)
            for e in arr {
                let seq = (e["seq"] as? NSNumber)?.uint64Value ?? 0
                let lvl = (e["level"] as? String) ?? "INFO"
                let dom = (e["domain"] as? String) ?? ""
                let act = (e["action"] as? String) ?? ""
                let out = (e["outcome"] as? String) ?? "ok"
                let dur = (e["duration_ms"] as? NSNumber)?.uint64Value ?? 0
                let tag = (e["tag"] as? String) ?? ""
                var dataStr = ""
                if let d = e["data"], !(d is NSNull) {
                    if JSONSerialization.isValidJSONObject(d),
                       let jb = try? JSONSerialization.data(withJSONObject: d),
                       let s = String(data: jb, encoding: .utf8) {
                        dataStr = String(s.prefix(220))
                    } else if let s = d as? String {
                        dataStr = String(s.prefix(220))
                    } else {
                        dataStr = String(String(describing: d).prefix(220))
                    }
                }
                incoming.append(IOSDevEventRow(id: seq, level: lvl, domain: dom, action: act, outcome: out, durationMs: dur, tag: tag, dataSummary: dataStr))
            }
            let merged = events + incoming
            events = merged.count > 300 ? Array(merged.suffix(300)) : merged
        }
    }

    private var sheetBody: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Qlink Dev 诊断台")
                    .font(.headline.weight(.bold))
                    .foregroundStyle(Color(red: 0.22, green: 0.74, blue: 0.97))
                Spacer()
                Text("E:\(errorCount)  W:\(warnCount)  M:\(markCount)")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(Color.gray)
            }

            // Manual-only actions + 1-click full AutoTest
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    devBtn(autoTestRunning ? "停止自测(\(autoTestPct)%)" : "一键全功能自测", tint: autoTestRunning ? .red : .green) {
                        if autoTestRunning {
                            bridge.stopAutoTest()
                            onToast("正在安全停止自测并恢复默认画质...")
                        } else {
                            let rc = bridge.startAutoTest()
                            if rc == 0 {
                                autoTestRunning = true
                                onToast("已启动 v3.0 极限高压混沌自测（35M原画/20次狂切/120Hz输入/64MiB双向文件/20s全通道满载）")
                            } else if rc == -1 {
                                onToast("请先连接一台电脑后再启动自测")
                            } else {
                                onToast("自测已在运行中")
                            }
                        }
                    }
                    devBtn("打点异常", tint: .orange) {
                        DevTelemetry.markAnomaly("ios_manual_mark")
                        markCount += 1
                        onToast("已打点异常书签 (-60s/+15s)")
                    }
                    devBtn(stage7Enabled ? "暂停抓包(\(stage7Bytes / 1024)K)" : "开启抓包", tint: stage7Enabled ? .teal : .gray) {
                        let next = !stage7Enabled
                        DevTelemetry.setStage7Capture(enabled: next, rawIp: false)
                        stage7Enabled = next
                        onToast(next ? "已开启 iOS 全链路抓包(.pcapng + 8段QPC + ClockSync)" : "已暂停抓包并落盘缓冲")
                    }
                    devBtn("清抓包", tint: Color(.gray)) {
                        let n = DevTelemetry.clearStage7Capture()
                        stage7FileCount = 0
                        stage7PcapCount = 0
                        stage7Bytes = 0
                        onToast("已清空 \(n) 个旧抓包文件，可直接开始新一轮手机控电脑实测")
                    }
                    devBtn(busyAction == "slice" ? "上传中..." : "上传切片", tint: .blue) {
                        runUpload(sliceOnly: true, key: "slice")
                    }
                    devBtn(busyAction == "full" ? "上传中..." : "上传全量", tint: Color(.darkGray)) {
                        runUpload(sliceOnly: false, key: "full")
                    }
                    devBtn("分享本地ZIP", tint: Color(.darkGray)) {
                        do {
                            let url = try DevTelemetry.exportZipURL(sliceOnly: false)
                            DevTelemetry.presentShareSheet(for: url)
                        } catch {
                            onToast(error.localizedDescription)
                        }
                    }
                    devBtn("清空", tint: Color(.gray)) {
                        DevTelemetry.clear()
                        events = []
                        errorCount = 0
                        warnCount = 0
                        markCount = 0
                    }
                }
            }

            Text(
                stage7Enabled
                    ? "● 内置抓包录制中：\(stage7FileCount) 文件（\(stage7PcapCount) .pcapng）· \(stage7Bytes / 1024) KB（导出/上传 ZIP 自动包含）"
                    : "○ 内置抓包已暂停"
            )
                .font(.system(size: 10, design: .monospaced))
                .foregroundStyle(stage7Enabled ? Color.green : Color.gray)

            if !autoTestStageText.isEmpty {
                Text(autoTestRunning ? "▶ 正在自测：\(autoTestStageText)（全量日志自动落盘）" : "✓ 上次自测：\(autoTestStageText)")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(autoTestRunning ? Color.green : Color.gray)
            }

            Picker("视图", selection: $tab) {
                Text("实时状态").tag(0)
                Text("事件流(\(events.count))").tag(1)
                Text("异常摘要").tag(2)
            }
            .pickerStyle(.segmented)

            if tab == 0 {
                liveMetricsTab
            } else if tab == 1 {
                eventsTab
            } else {
                anomaliesTab
            }
        }
        .padding(14)
        .background(Color(red: 0.04, green: 0.07, blue: 0.13).ignoresSafeArea())
        .preferredColorScheme(.dark)
    }

    private func runUpload(sliceOnly: Bool, key: String) {
        guard busyAction == nil else { return }
        busyAction = key
        Task {
            do {
                let msg = try await DevTelemetry.uploadZipToHub(
                    hubHttp: hubHttp,
                    token: token,
                    deviceId: deviceId,
                    sessionId: snapSessionId,
                    sliceOnly: sliceOnly
                )
                await MainActor.run {
                    busyAction = nil
                    onToast(msg)
                }
            } catch {
                await MainActor.run {
                    busyAction = nil
                    onToast(error.localizedDescription)
                }
            }
        }
    }

    @ViewBuilder
    private var liveMetricsTab: some View {
        if let d = snapDict {
            let rows: [(String, String)] = [
                ("RTT / 端到端", String(format: "%.1f ms / %.1f ms", (d["rtt_ms"] as? NSNumber)?.doubleValue ?? 0, (d["frame_delay_ms"] as? NSNumber)?.doubleValue ?? 0)),
                ("五段延迟(采/编/网/解/显)", String(format: "%.1f/%.1f/%.1f/%.1f/%.1f ms", (d["cap_p50_ms"] as? NSNumber)?.doubleValue ?? 0, (d["enc_p50_ms"] as? NSNumber)?.doubleValue ?? 0, (d["net_fec_p50_ms"] as? NSNumber)?.doubleValue ?? 0, (d["dec_p50_ms"] as? NSNumber)?.doubleValue ?? 0, (d["present_p50_ms"] as? NSNumber)?.doubleValue ?? 0)),
                ("FPS / 码率", String(format: "%.1f fps / %.0f kbps", (d["fps"] as? NSNumber)?.doubleValue ?? 0, (d["kbps"] as? NSNumber)?.doubleValue ?? 0)),
                ("丢包 / FEC不可恢复", String(format: "%.2f%% / %.2f%%", (d["loss_pct"] as? NSNumber)?.doubleValue ?? 0, (d["fec_unrec_pct"] as? NSNumber)?.doubleValue ?? 0)),
                ("本地丢帧 / FEC恢复", "\((d["local_drop_frames"] as? NSNumber)?.intValue ?? 0) / \((d["fec_recovered"] as? NSNumber)?.intValue ?? 0)"),
                ("路由 / PathEpoch", "\((d["route"] as? String) ?? "-") (ep=\((d["path_epoch"] as? NSNumber)?.intValue ?? 0))"),
                ("编解码 / 采集", "\((d["codec"] as? String) ?? "-") · \((d["encoder_name"] as? String) ?? "-") · \((d["capture_mode"] as? String) ?? "-")"),
                ("分辨率 / BPP", String(format: "%dx%d · bpp=%.3f", (d["active_width"] as? NSNumber)?.intValue ?? 0, (d["active_height"] as? NSNumber)?.intValue ?? 0, (d["bpp"] as? NSNumber)?.doubleValue ?? 0)),
                ("QUIC CWND / 拥塞 / MTU", "\(((d["cwnd_bytes"] as? NSNumber)?.intValue ?? 0) / 1024) KB / \((d["congestion_events"] as? NSNumber)?.intValue ?? 0) / \((d["mtu"] as? NSNumber)?.intValue ?? 0)"),
                ("双端 IP / 热状态", "\((d["host_ip"] as? String) ?? "-") ↔ \((d["client_ip"] as? String) ?? "-") · T=\((d["thermal_level"] as? NSNumber)?.intValue ?? 0)"),
            ]
            ScrollView {
                VStack(spacing: 6) {
                    ForEach(rows, id: \.0) { k, v in
                        HStack {
                            Text(k).font(.caption).foregroundStyle(Color.gray)
                            Spacer()
                            Text(v).font(.system(size: 11, design: .monospaced)).foregroundStyle(.white)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 8)
                        .background(Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
                    }
                }
            }
        } else {
            Text("当前未建立远控连接（空载期所有按钮/API/网络事件仍在持续落盘记录）。")
                .font(.caption)
                .foregroundStyle(.gray)
                .padding(.top, 12)
            Spacer()
        }
    }

    @ViewBuilder
    private var eventsTab: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach([("all", "全部"), ("err", "错误"), ("ui", "UI"), ("api", "API"), ("conn", "连接"), ("mark", "打点")], id: \.0) { k, label in
                    Button(label) { filter = k }
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                        .background(filter == k ? Color.blue : Color.white.opacity(0.1), in: Capsule())
                }
            }
        }
        let list = events.reversed().filter { e in
            switch filter {
            case "err": return e.level == "ERROR" || e.level == "WARN" || e.outcome == "err"
            case "ui": return e.domain.hasPrefix("ui.")
            case "api": return e.domain.hasPrefix("http.")
            case "conn": return e.domain.hasPrefix("conn.") || e.domain.hasPrefix("ffi.") || e.domain.hasPrefix("net.")
            case "mark": return e.tag == "USER_MARK"
            default: return true
            }
        }
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 5) {
                ForEach(list) { e in
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Text(e.level)
                                .font(.system(size: 10, weight: .bold, design: .monospaced))
                                .foregroundStyle(e.level == "ERROR" ? .red : (e.level == "WARN" ? .yellow : .cyan))
                            Text("\(e.domain)/\(e.action)")
                                .font(.system(size: 11, design: .monospaced))
                                .foregroundStyle(.white)
                            if e.durationMs > 0 {
                                Text("\(e.durationMs)ms")
                                    .font(.system(size: 10, design: .monospaced))
                                    .foregroundStyle(.gray)
                            }
                            if !e.tag.isEmpty {
                                Text("[\(e.tag)]")
                                    .font(.system(size: 10, weight: .bold, design: .monospaced))
                                    .foregroundStyle(.orange)
                            }
                        }
                        if !e.dataSummary.isEmpty {
                            Text(e.dataSummary)
                                .font(.system(size: 10, design: .monospaced))
                                .foregroundStyle(.gray)
                                .lineLimit(2)
                        }
                    }
                    .padding(7)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 6))
                }
            }
        }
    }

    @ViewBuilder
    private var anomaliesTab: some View {
        let list = events.reversed().filter { !$0.tag.isEmpty || $0.level == "ERROR" || $0.level == "WARN" }
        if list.isEmpty {
            Text("暂未检测到异常事件或根因标签。")
                .font(.caption)
                .foregroundStyle(.gray)
                .padding(.top, 12)
            Spacer()
        } else {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 6) {
                    ForEach(Array(list.prefix(60))) { e in
                        VStack(alignment: .leading, spacing: 3) {
                            Text("[\(e.tag.isEmpty ? e.level : e.tag)] \(e.domain)/\(e.action)")
                                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                                .foregroundStyle(Color(red: 0.99, green: 0.65, blue: 0.65))
                            if !e.dataSummary.isEmpty {
                                Text(e.dataSummary)
                                    .font(.system(size: 10, design: .monospaced))
                                    .foregroundStyle(.gray)
                                    .lineLimit(2)
                            }
                        }
                        .padding(8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.red.opacity(0.1), in: RoundedRectangle(cornerRadius: 6))
                    }
                }
            }
        }
    }

    private func devBtn(_ title: String, tint: Color, action: @escaping () -> Void) -> some View {
        Button(title, action: action)
            .disabled(busyAction != nil)
            .font(.caption2.weight(.semibold))
            .foregroundStyle(.white)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(tint, in: RoundedRectangle(cornerRadius: 8))
    }
}
