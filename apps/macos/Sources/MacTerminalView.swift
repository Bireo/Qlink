#if os(macOS)
import AppKit
import SwiftUI

struct RemoteTerminalLaunch: Identifiable, Hashable, Codable {
    let targetDeviceId: String
    let displayName: String
    var sessionId: String = QlinkBridge.defaultPtySessionId
    var forceRelay: Bool = false

    var id: String { "\(targetDeviceId):\(sessionId)" }
}

/// Native macOS VT/ANSI remote terminal view wired to `QlinkBridge.openPty/writePty/resizePty/closePty`.
/// Publicly reusable by both `MacMainView` (via standalone `remote-terminal` window) and M5 `MacRemoteWindowView`.
struct MacTerminalView: View {
    @ObservedObject var bridge: QlinkBridge
    let hubWsUrl: String
    let targetDeviceId: String
    let targetDisplayName: String
    var sessionId: String = QlinkBridge.defaultPtySessionId
    var forceRelay: Bool = false
    var onClose: (() -> Void)? = nil

    @State private var commandInput: String = ""
    @State private var multilineMode: Bool = false
    @State private var fontSize: CGFloat = 13
    @State private var currentCols: UInt16 = 96
    @State private var currentRows: UInt16 = 28
    @State private var isConnecting: Bool = false
    @State private var terminalOwner = UUID()
    @State private var terminalRequestTicket: UInt64? = nil
    @State private var attachAttempt = UUID()
    @State private var attachTask: Task<Void, Never>? = nil
    @State private var clearedOffset: Int = 0
    @State private var commandHistory: [String] = []
    @State private var historyIndex: Int = -1

    init(
        bridge: QlinkBridge,
        hubWsUrl: String,
        targetDeviceId: String,
        targetDisplayName: String = "",
        sessionId: String = QlinkBridge.defaultPtySessionId,
        forceRelay: Bool = false,
        onClose: (() -> Void)? = nil
    ) {
        self.bridge = bridge
        self.hubWsUrl = hubWsUrl
        self.targetDeviceId = targetDeviceId
        self.targetDisplayName = targetDisplayName
        self.sessionId = sessionId
        self.forceRelay = forceRelay
        self.onClose = onClose
    }

    private var ownsView: Bool {
        bridge.ptyMatches(targetId: targetDeviceId, sessionId: sessionId, owner: terminalOwner)
    }
    private var ownsConnected: Bool {
        guard bridge.ptyConnected, let ticket = terminalRequestTicket else { return false }
        return bridge.ptyMatches(targetId: targetDeviceId, sessionId: sessionId, owner: terminalOwner, requestTicket: ticket)
    }
    private var ownedOutput: String { ownsView ? bridge.ptyOutput : "" }

    private var visibleRawOutput: String {
        let raw = ownedOutput
        guard clearedOffset > 0, clearedOffset <= raw.count else {
            return raw
        }
        let idx = raw.index(raw.startIndex, offsetBy: clearedOffset)
        return String(raw[idx...])
    }

    var body: some View {
        VStack(spacing: 0) {
            // Top Terminal Bar
            HStack(spacing: 10) {
                HStack(spacing: 7) {
                    Circle()
                        .fill(ownsConnected ? Color(hex: 0x30D158) : (isConnecting ? Color(hex: 0xFF9F0A) : Color(hex: 0xFF453A)))
                        .frame(width: 8, height: 8)
                    Text(targetDisplayName.isEmpty ? targetDeviceId : targetDisplayName)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(.white)
                    Text("· \(currentCols)×\(currentRows)")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(Color.white.opacity(0.6))
                    Text("· 会话 \(sessionId)")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(Color.white.opacity(0.5))
                }

                Spacer()

                // Font Size Controls
                HStack(spacing: 4) {
                    Button {
                        fontSize = max(10, fontSize - 1)
                    } label: {
                        Image(systemName: "textformat.size.smaller")
                            .font(.system(size: 12))
                    }
                    .buttonStyle(.borderless)
                    .foregroundStyle(.white.opacity(0.85))
                    .help("减小字号")

                    Text("\(Int(fontSize))pt")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.75))
                        .frame(width: 34)

                    Button {
                        fontSize = min(22, fontSize + 1)
                    } label: {
                        Image(systemName: "textformat.size.larger")
                            .font(.system(size: 12))
                    }
                    .buttonStyle(.borderless)
                    .foregroundStyle(.white.opacity(0.85))
                    .help("增大字号")
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(Color.white.opacity(0.08), in: Capsule())

                Button("Ctrl+C") {
                    sendPtyPayload("\u{03}")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .tint(.orange)
                .disabled(!ownsConnected)
                .help("发送中断信号 (SIGINT)")

                Button("清屏") {
                    clearedOffset = ownedOutput.count
                }
                .buttonStyle(.bordered)
                .controlSize(.small)

                Button(ownsConnected ? "重连" : "连接") {
                    connectPty()
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(isConnecting || targetDeviceId.isEmpty)

                if let onClose {
                    Button("关闭") {
                        cancelAttachAndClose()
                        onClose()
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .background(Color(hex: 0x161B22))

            Divider().overlay(Color.white.opacity(0.1))

            if ownsView, let err = bridge.ptyError, !err.isEmpty {
                HStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                    Text(err)
                        .font(.system(size: 12))
                        .foregroundStyle(.white)
                    Spacer()
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 7)
                .background(Color.orange.opacity(0.22))
            }

            // ANSI Terminal Output Viewport with dynamic cols x rows GeometryReader
            GeometryReader { geo in
                ScrollViewReader { proxy in
                    ScrollView {
                        let rendered = MacAnsiRenderer.parse(visibleRawOutput, fontSize: fontSize)
                        Text(rendered.characters.isEmpty ? AttributedString(isConnecting ? "正在打开远程 PTY 终端..." : "等待终端输出...") : rendered)
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(14)
                        Color.clear
                            .frame(height: 1)
                            .id("pty-bottom-anchor")
                    }
                    .onChange(of: ownedOutput.count) { _ in
                        withAnimation(.easeOut(duration: 0.1)) {
                            proxy.scrollTo("pty-bottom-anchor", anchor: .bottom)
                        }
                    }
                }
                .onChange(of: geo.size) { newSize in
                    syncTerminalDimensions(for: newSize)
                }
                .onAppear {
                    syncTerminalDimensions(for: geo.size)
                }
            }
            .background(Color(hex: 0x0D1117))

            Divider().overlay(Color.white.opacity(0.1))

            // Quick Key Bar + Command Input Bar
            VStack(spacing: 8) {
                HStack(spacing: 6) {
                    quickKeyBtn("Tab", payload: "\t")
                    quickKeyBtn("Esc", payload: "\u{1B}")
                    quickKeyBtn("Ctrl+D", payload: "\u{04}")
                    quickKeyBtn("Ctrl+Z", payload: "\u{1A}")
                    quickKeyBtn("Ctrl+L", payload: "\u{0C}")
                    quickKeyBtn("↑", payload: "\u{1B}[A")
                    quickKeyBtn("↓", payload: "\u{1B}[B")
                    quickKeyBtn("←", payload: "\u{1B}[D")
                    quickKeyBtn("→", payload: "\u{1B}[C")

                    Spacer()

                    Toggle("多行模式", isOn: $multilineMode)
                        .toggleStyle(.checkbox)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.white.opacity(0.8))
                }

                HStack(alignment: .bottom, spacing: 8) {
                    Text("$")
                        .font(.system(size: 13, weight: .bold, design: .monospaced))
                        .foregroundStyle(Color(hex: 0x38BDF8))
                        .padding(.bottom, 6)

                    if multilineMode {
                        TextEditor(text: $commandInput)
                            .font(.system(size: fontSize, design: .monospaced))
                            .frame(height: 64)
                            .scrollContentBackground(.hidden)
                            .padding(6)
                            .background(Color(hex: 0x161B22), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Color.white.opacity(0.14), lineWidth: 1))
                            .foregroundStyle(.white)
                    } else {
                        TextField("输入命令后按 Enter 发送（支持历史/多行切换）...", text: $commandInput)
                            .textFieldStyle(.plain)
                            .font(.system(size: fontSize, design: .monospaced))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 7)
                            .background(Color(hex: 0x161B22), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Color.white.opacity(0.14), lineWidth: 1))
                            .onSubmit { sendCommandInput() }
                    }

                    Button("发送") {
                        sendCommandInput()
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.regular)
                    .disabled(!ownsConnected)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .background(Color(hex: 0x12161E))
        }
        .frame(minWidth: 720, minHeight: 460)
        .onAppear {
            if !targetDeviceId.isEmpty && !ownsConnected {
                connectPty()
            }
        }
        .onDisappear { cancelAttachAndClose() }
        .onChange(of: targetDeviceId) { _ in resetForNewTerminal() }
        .onChange(of: sessionId) { _ in resetForNewTerminal() }
    }

    private func quickKeyBtn(_ title: String, payload: String) -> some View {
        Button(title) { sendPtyPayload(payload) }
            .buttonStyle(.bordered)
            .controlSize(.mini)
            .disabled(!ownsConnected)
    }

    private func sendPtyPayload(_ payload: String) {
        guard ownsConnected, let ticket = terminalRequestTicket else { return }
        bridge.writePty(payload, targetId: targetDeviceId, sessionId: sessionId,
                        owner: terminalOwner, requestTicket: ticket)
    }

    private func syncTerminalDimensions(for size: CGSize) {
        let charW = max(6.5, fontSize * 0.61)
        let lineH = max(13.0, fontSize * 1.35)
        guard size.width.isFinite, size.height.isFinite else { return }
        let nextCols = UInt16(max(40, min(240, ((size.width - 28) / charW).rounded(.towardZero))))
        let nextRows = UInt16(max(12, min(80, ((size.height - 28) / lineH).rounded(.towardZero))))
        if nextCols != currentCols || nextRows != currentRows {
            currentCols = nextCols
            currentRows = nextRows
            if ownsConnected, let ticket = terminalRequestTicket {
                bridge.resizePty(cols: nextCols, rows: nextRows, targetId: targetDeviceId,
                                 sessionId: sessionId, owner: terminalOwner, requestTicket: ticket)
            }
        }
    }

    private func cancelAttachAndClose() {
        attachAttempt = UUID()
        attachTask?.cancel()
        attachTask = nil
        isConnecting = false
        // Scope even when a new window reuses the same Host-side terminal id. The
        // old view may disappear after the replacement's native attach succeeded.
        bridge.closePty(owner: terminalOwner, requestTicket: terminalRequestTicket)
        terminalRequestTicket = nil
    }

    private func resetForNewTerminal() {
        cancelAttachAndClose()
        commandInput = ""
        clearedOffset = 0
        commandHistory.removeAll(keepingCapacity: true)
        historyIndex = -1
        if !targetDeviceId.isEmpty { connectPty() }
    }

    private func connectPty() {
        guard !targetDeviceId.isEmpty, !isConnecting else { return }
        // Explicit reconnect reattaches the same persistent Host terminal using a new
        // local owner/request; it cannot be targeted by the old view's late completion.
        cancelAttachAndClose()
        terminalOwner = UUID()
        let owner = terminalOwner
        let attempt = UUID()
        let target = targetDeviceId
        let sid = sessionId
        attachAttempt = attempt
        clearedOffset = 0
        isConnecting = true
        attachTask = Task { @MainActor in
            guard !Task.isCancelled, attachAttempt == attempt else { return }
            let ticket = await bridge.openPtyTicket(
                hubUrl: hubWsUrl, targetId: target, sessionId: sid,
                cols: currentCols, rows: currentRows, forceRelay: forceRelay, owner: owner
            )
            guard !Task.isCancelled, attachAttempt == attempt, terminalOwner == owner else { return }
            terminalRequestTicket = ticket
            isConnecting = false
            attachTask = nil
            if let ticket, bridge.ptyConnected,
               bridge.ptyMatches(targetId: target, sessionId: sid, owner: owner, requestTicket: ticket) {
                bridge.resizePty(cols: currentCols, rows: currentRows, targetId: target,
                                 sessionId: sid, owner: owner, requestTicket: ticket)
            }
        }
    }

    private func sendCommandInput() {
        guard ownsConnected else { return }
        let cmd = commandInput
        guard !cmd.isEmpty else {
            sendPtyPayload("\r")
            return
        }
        commandHistory.insert(cmd, at: 0)
        if commandHistory.count > 50 {
            commandHistory = Array(commandHistory.prefix(50))
        }
        historyIndex = -1
        sendPtyPayload(cmd + "\r")
        commandInput = ""
    }
}

// MARK: - Basic ANSI SGR Parser for SwiftUI AttributedString

enum MacAnsiRenderer {
    static func parse(_ raw: String, fontSize: CGFloat) -> AttributedString {
        var result = AttributedString()
        var currentFg = Color(hex: 0xE6EDF3)
        var currentBg: Color? = nil
        var isBold = false

        let normalized = raw.replacingOccurrences(of: "\r\n", with: "\n")
        var idx = normalized.startIndex

        func appendChunk(_ text: String) {
            guard !text.isEmpty else { return }
            var chunk = AttributedString(text)
            chunk.font = .system(size: fontSize, weight: isBold ? .bold : .regular, design: .monospaced)
            chunk.foregroundColor = currentFg
            if let bg = currentBg {
                chunk.backgroundColor = bg
            }
            result.append(chunk)
        }

        while idx < normalized.endIndex {
            if normalized[idx] == "\u{1B}" {
                let nextIdx = normalized.index(after: idx)
                if nextIdx < normalized.endIndex && normalized[nextIdx] == "[" {
                    // CSI sequence ESC [ ... final_byte
                    var cursor = normalized.index(after: nextIdx)
                    while cursor < normalized.endIndex {
                        let scalar = normalized[cursor].unicodeScalars.first?.value ?? 0
                        if scalar >= 0x40 && scalar <= 0x7E {
                            let paramStr = String(normalized[normalized.index(after: nextIdx)..<cursor])
                            if normalized[cursor] == "m" {
                                applySgr(paramStr, fg: &currentFg, bg: &currentBg, bold: &isBold)
                            }
                            idx = normalized.index(after: cursor)
                            break
                        }
                        cursor = normalized.index(after: cursor)
                    }
                    if cursor >= normalized.endIndex {
                        idx = normalized.endIndex
                    }
                    continue
                } else if nextIdx < normalized.endIndex && normalized[nextIdx] == "]" {
                    // OSC sequence terminated by BEL (\u{07}) or ST (ESC \)
                    var cursor = normalized.index(after: nextIdx)
                    while cursor < normalized.endIndex {
                        if normalized[cursor] == "\u{07}" {
                            cursor = normalized.index(after: cursor)
                            break
                        }
                        cursor = normalized.index(after: cursor)
                    }
                    idx = cursor
                    continue
                } else {
                    idx = nextIdx
                    continue
                }
            }

            if let escIdx = normalized[idx...].firstIndex(of: "\u{1B}") {
                appendChunk(String(normalized[idx..<escIdx]))
                idx = escIdx
            } else {
                appendChunk(String(normalized[idx...]))
                break
            }
        }

        return result
    }

    private static func applySgr(_ paramsRaw: String, fg: inout Color, bg: inout Color?, bold: inout Bool) {
        let codes = paramsRaw.isEmpty ? [0] : paramsRaw.split(separator: ";").compactMap { Int($0) }
        for code in codes {
            switch code {
            case 0:
                fg = Color(hex: 0xE6EDF3)
                bg = nil
                bold = false
            case 1:
                bold = true
            case 22:
                bold = false
            case 39:
                fg = Color(hex: 0xE6EDF3)
            case 49:
                bg = nil
            case 30...37:
                fg = ansiColor(code - 30, bright: false)
            case 90...97:
                fg = ansiColor(code - 90, bright: true)
            case 40...47:
                bg = ansiColor(code - 40, bright: false)
            case 100...107:
                bg = ansiColor(code - 100, bright: true)
            default:
                break
            }
        }
    }

    private static func ansiColor(_ idx: Int, bright: Bool) -> Color {
        switch (idx, bright) {
        case (0, false): return Color(hex: 0x484F58)
        case (0, true):  return Color(hex: 0x6E7681)
        case (1, false): return Color(hex: 0xFF7B72)
        case (1, true):  return Color(hex: 0xFFA198)
        case (2, false): return Color(hex: 0x3FB950)
        case (2, true):  return Color(hex: 0x56D364)
        case (3, false): return Color(hex: 0xD29922)
        case (3, true):  return Color(hex: 0xE3B341)
        case (4, false): return Color(hex: 0x58A6FF)
        case (4, true):  return Color(hex: 0x79C0FF)
        case (5, false): return Color(hex: 0xBC8CFF)
        case (5, true):  return Color(hex: 0xD2A8FF)
        case (6, false): return Color(hex: 0x39C5CF)
        case (6, true):  return Color(hex: 0x56D4DD)
        case (7, false): return Color(hex: 0xB1BAC4)
        case (7, true):  return Color(hex: 0xF0F6FC)
        default:         return Color(hex: 0xE6EDF3)
        }
    }
}
#endif
