import QlinkCore
import SwiftUI
import UIKit

struct IOSShortcutTile: Identifiable, Equatable, Codable {
    let id: String
    let topLabel: String
    var subLabel: String
    let vks: [UInt32]
    var customName: String? = nil

    var displayTitle: String {
        let custom = customName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return custom.isEmpty ? topLabel : custom
    }
    var displaySubtitle: String {
        let custom = customName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return custom.isEmpty ? subLabel : topLabel
    }
}

let iosDefaultShortcuts: [IOSShortcutTile] = [
    IOSShortcutTile(id: "caps", topLabel: "Caps", subLabel: "大小写", vks: [0x14]),
    IOSShortcutTile(id: "copy", topLabel: "Ctrl+C", subLabel: "复制", vks: [0x11, 0x43]),
    IOSShortcutTile(id: "paste", topLabel: "Ctrl+V", subLabel: "粘贴", vks: [0x11, 0x56]),
    IOSShortcutTile(id: "cut", topLabel: "Ctrl+X", subLabel: "剪切", vks: [0x11, 0x58]),
    IOSShortcutTile(id: "all", topLabel: "Ctrl+A", subLabel: "全选", vks: [0x11, 0x41]),
    IOSShortcutTile(id: "undo", topLabel: "Ctrl+Z", subLabel: "撤销", vks: [0x11, 0x5A]),
    IOSShortcutTile(id: "save", topLabel: "Ctrl+S", subLabel: "保存", vks: [0x11, 0x53]),
    IOSShortcutTile(id: "alt_tab", topLabel: "Alt+Tab", subLabel: "切应用", vks: [0x12, 0x09]),
    IOSShortcutTile(id: "desk", topLabel: "Win+D", subLabel: "桌面", vks: [0x5B, 0x44]),
    IOSShortcutTile(id: "task", topLabel: "Ctrl+Shift+Esc", subLabel: "任务管理", vks: [0x11, 0x10, 0x1B]),
    IOSShortcutTile(id: "cad", topLabel: "Ctrl+Alt+Del", subLabel: "安全菜单", vks: [0x11, 0x12, 0x2E]),
]

private let iosCustomShortcutsDefaultsKey = "qlink.custom.shortcuts.v1"
private let iosCustomShortcutsEditedFlag = "qlink.custom.shortcuts.edited.v2"

private func loadIOSPersistedShortcuts() -> [IOSShortcutTile] {
    let wasEdited = UserDefaults.standard.bool(forKey: iosCustomShortcutsEditedFlag)
    guard let data = UserDefaults.standard.data(forKey: iosCustomShortcutsDefaultsKey),
          let decoded = try? JSONDecoder().decode([IOSShortcutTile].self, from: data) else {
        return iosDefaultShortcuts
    }
    if decoded.isEmpty && !wasEdited {
        return iosDefaultShortcuts
    }
    return decoded
}

private func saveIOSPersistedShortcuts(_ tiles: [IOSShortcutTile]) {
    UserDefaults.standard.set(true, forKey: iosCustomShortcutsEditedFlag)
    if let data = try? JSONEncoder().encode(tiles) {
        UserDefaults.standard.set(data, forKey: iosCustomShortcutsDefaultsKey)
    }
}

private struct IOSPickedKey: Equatable, Identifiable {
    let vk: UInt32
    let label: String
    var id: UInt32 { vk }
}

private func iosIsModifierVk(_ vk: UInt32) -> Bool {
    vk == 0x11 || vk == 0x10 || vk == 0x12 || vk == 0x5B
}

private func iosOrderedChordVks(_ vks: [UInt32]) -> [UInt32] {
    let mods = vks.filter { iosIsModifierVk($0) }
    let normals = vks.filter { !iosIsModifierVk($0) }
    return mods + normals
}

private struct IOSHandwritingSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State private var draft = ""
    @State private var errorMessage: String?
    let send: (String) -> Int32

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 12) {
                Text("请在 iPad 设置中开启 Apple Pencil「随手写」。在下方书写并核对文字，点发送后输入到远程电脑。")
                    .foregroundStyle(.secondary)
                TextEditor(text: $draft)
                    .font(.title3)
                    .padding(8)
                    .overlay(RoundedRectangle(cornerRadius: 12).stroke(Color.secondary.opacity(0.4)))
                    .accessibilityLabel("手写文字")
                if let errorMessage { Text(errorMessage).foregroundStyle(.red) }
            }
            .padding()
            .navigationTitle("手写输入")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("发送") {
                        switch send(draft) {
                        case 1: dismiss()
                        case -1: errorMessage = "文字超过 128 KB，请分段发送"
                        default: errorMessage = "发送失败，请检查连接后重试"
                        }
                    }
                    .disabled(draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
        .preferredColorScheme(.dark)
    }
}

/// Compact tri-modal keyboard with one-shot modifiers, clipboard and custom shortcuts.
struct IOSTriModalKeyboardPanel: View {
    @Environment(\.scenePhase) private var scenePhase
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var store: RemoteSessionStore
    var isLandscape: Bool = false
    let onClose: () -> Void

    @State private var activeTab = 0 // 0=输入法 1=快捷键 2=电脑键盘
    @State private var imeShouldFocus = true
    @State private var imeFocusTrigger: Int = 0
    @State private var dockCollapsed = false
    @State private var showClipboardHistory = false
    @State private var showHandwriting = false
    @State private var hasClipboardString = UIPasteboard.general.hasStrings
    @State private var editingShortcuts = false
    @State private var showAddShortcut = false
    @State private var shortcuts = loadIOSPersistedShortcuts()
    @State private var shortcutPage = 0
    @State private var customPickMode = false
    @State private var pickedKeys: [IOSPickedKey] = []
    @State private var customShortcutName = ""
    @State private var renamingTile: IOSShortcutTile? = nil
    @State private var renameDraft = ""
    @State private var showSaveCustomAlert = false
    @Namespace private var tabIndicatorNs

    @State private var lockModifiers = false
    @State private var fnPage = false
    @State private var ctrlHeld = false
    @State private var shiftHeld = false
    @State private var altHeld = false
    @State private var winHeld = false

    private func ensureControllable() -> Bool {
        !store.viewOnly && store.showKeyboard && !store.isPipMode && bridge.isConnected
    }

    private func releaseSticky() {
        if ctrlHeld { bridge.sendKey(vk: 0x11, pressed: false); ctrlHeld = false }
        if shiftHeld { bridge.sendKey(vk: 0x10, pressed: false); shiftHeld = false }
        if altHeld { bridge.sendKey(vk: 0x12, pressed: false); altHeld = false }
        if winHeld { bridge.sendKey(vk: 0x5B, pressed: false); winHeld = false }
    }

    private func toggleMod(vk: UInt32, state: Binding<Bool>) {
        guard ensureControllable() else { return }
        store.triggerHapticClick()
        state.wrappedValue.toggle()
        bridge.sendKey(vk: vk, pressed: state.wrappedValue)
    }

    private func togglePickedKey(label: String, vk: UInt32) {
        store.triggerHapticClick()
        if let idx = pickedKeys.firstIndex(where: { $0.vk == vk }) {
            pickedKeys.remove(at: idx)
        } else if pickedKeys.count < 4 {
            pickedKeys.append(IOSPickedKey(vk: vk, label: label))
        }
    }

    private func savePickedCustomShortcut() {
        guard !pickedKeys.isEmpty else { return }
        let ordered = pickedKeys.sorted { lhs, rhs in
            let lm = iosIsModifierVk(lhs.vk)
            let rm = iosIsModifierVk(rhs.vk)
            if lm != rm { return lm }
            return false
        }
        let comboLabel = ordered.map(\.label).joined(separator: "+")
        let trimmedName = customShortcutName.trimmingCharacters(in: .whitespacesAndNewlines)
        let customDisplay: String? = trimmedName.isEmpty ? nil : String(trimmedName.prefix(10))
        let tile = IOSShortcutTile(
            id: "custom_\(Int(Date().timeIntervalSince1970 * 1000))",
            topLabel: comboLabel,
            subLabel: customDisplay ?? "自定义",
            vks: ordered.map(\.vk),
            customName: customDisplay
        )
        shortcuts.append(tile)
        saveIOSPersistedShortcuts(shortcuts)
        let pageCap = isLandscape ? 18 : 12
        let targetPage = max(0, (shortcuts.count - 1) / pageCap)
        pickedKeys.removeAll()
        customShortcutName = ""
        withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
            customPickMode = false
            editingShortcuts = false
            activeTab = 1
            shortcutPage = targetPage
        }
    }

    private func commitTileRename() {
        guard let target = renamingTile,
              let idx = shortcuts.firstIndex(where: { $0.id == target.id }) else {
            renamingTile = nil
            return
        }
        let trimmed = renameDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        shortcuts[idx].customName = trimmed.isEmpty ? nil : String(trimmed.prefix(10))
        saveIOSPersistedShortcuts(shortcuts)
        renamingTile = nil
        renameDraft = ""
    }

    private func executeShortcutTile(_ tile: IOSShortcutTile) {
        guard ensureControllable() else { return }
        store.triggerHapticClick()
        let vkSet = Set(tile.vks)
        if vkSet == Set([0x11, 0x12, 0x2E]) {
            bridge.sendHostCommand(action: QLINK_HOST_ACTION_QUALITY, enabled: true, arg: "sys:cad")
            return
        }
        let ordered = iosOrderedChordVks(tile.vks)
        guard !ordered.isEmpty else { return }
        // Do not release a modifier owned by the sticky-key row.
        let transient = ordered.filter { vk in
            !(vk == 0x11 && ctrlHeld || vk == 0x10 && shiftHeld ||
              vk == 0x12 && altHeld || vk == 0x5B && winHeld)
        }
        bridge.sendMultiChord(transient)
    }

    private func handlePcKeyAction(label: String, vk: UInt32) {
        if customPickMode {
            togglePickedKey(label: label, vk: vk)
        } else {
            tapKey(vk)
        }
    }

    private func pickedOrderIndex(for vk: UInt32) -> Int? {
        guard customPickMode else { return nil }
        return pickedKeys.firstIndex(where: { $0.vk == vk }).map { $0 + 1 }
    }

    private func tapKey(_ vk: UInt32) {
        guard ensureControllable() else { return }
        store.triggerHapticClick()
        bridge.sendKey(vk: vk, pressed: true)
        bridge.sendKey(vk: vk, pressed: false)
        if !lockModifiers && (ctrlHeld || shiftHeld || altHeld || winHeld) {
            releaseSticky()
        }
    }

    /// Silent variant used by system-keyboard IME callbacks (Backspace/Enter) so we NEVER
    /// fire a second Qlink haptic on top of the system keyboard's own key-press vibration!
    private func tapKeySilent(_ vk: UInt32) {
        guard ensureControllable() else { return }
        bridge.sendKey(vk: vk, pressed: true)
        bridge.sendKey(vk: vk, pressed: false)
        if !lockModifiers && (ctrlHeld || shiftHeld || altHeld || winHeld) {
            releaseSticky()
        }
    }

    private func commitPastedText(_ raw: String, fromNativePasteButton: Bool = false) {
        guard ensureControllable(), bridge.isConnected else { return }
        let text = IOSClipboardHistoryStore.normalize(raw)
        guard !text.isEmpty else {
            store.showTransientToast(fromNativePasteButton ? "剪贴板暂无可用文字" : "剪贴板没有可用文字，请检查粘贴权限")
            return
        }
        releaseSticky()
        switch bridge.sendText(text) {
        case 1:
            store.triggerHapticClick()
            store.clipboardHistory.record(text)
            showClipboardHistory = false
            store.showTransientToast("已发送剪贴板文字")
        case -1:
            store.showTransientToast("文字超过 128 KB，请分段粘贴")
        default:
            store.showTransientToast("文字未发送，请检查连接后重试")
        }
    }

    @ViewBuilder
    private func pasteButton(iconOnly: Bool, height: CGFloat) -> some View {
        if hasClipboardString {
            if iconOnly {
                PasteButton(payloadType: String.self) { strings in
                    Task { @MainActor in
                        guard ensureControllable(), bridge.isConnected else { return }
                        commitPastedText(strings.joined(separator: "\n"), fromNativePasteButton: true)
                    }
                }
                .labelStyle(.iconOnly)
                .buttonBorderShape(.capsule)
                .controlSize(.mini)
                .tint(Color.white.opacity(0.20))
                .foregroundStyle(.white)
                .environment(\.colorScheme, .dark)
                .frame(height: height)
                .fixedSize()
                .accessibilityLabel("粘贴本机剪贴板文字")
            } else {
                PasteButton(payloadType: String.self) { strings in
                    Task { @MainActor in
                        guard ensureControllable(), bridge.isConnected else { return }
                        commitPastedText(strings.joined(separator: "\n"), fromNativePasteButton: true)
                    }
                }
                .labelStyle(.titleAndIcon)
                .buttonBorderShape(.capsule)
                .controlSize(.mini)
                .tint(Color.white.opacity(0.20))
                .foregroundStyle(.white)
                .environment(\.colorScheme, .dark)
                .frame(height: height)
                .fixedSize()
                .accessibilityLabel("粘贴本机剪贴板文字")
            }
        } else {
            Button {
                guard ensureControllable(), bridge.isConnected else { return }
                let nowHasText = UIPasteboard.general.hasStrings
                hasClipboardString = nowHasText
                if nowHasText {
                    store.showTransientToast("已检测到剪贴板文字，请再次轻点粘贴")
                } else {
                    store.showTransientToast("剪贴板暂无可用文字")
                }
            } label: {
                HStack(spacing: 3) {
                    Image(systemName: "doc.on.clipboard")
                        .font(.system(size: iconOnly ? 14 : 11.5, weight: .medium))
                        .symbolRenderingMode(.monochrome)
                    if !iconOnly { Text("粘贴").font(.system(size: 11, weight: .medium)) }
                }
                .foregroundStyle(Color.white.opacity(0.60))
                .fixedSize()
                .frame(width: iconOnly ? height : 56, height: height)
                .background(Color.white.opacity(0.10), in: Capsule())
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("剪贴板暂无可用文字")
        }
    }

    private func pasteHistoryItem(_ item: IOSClipboardHistoryItem) {
        commitPastedText(item.text)
    }

    var body: some View {
        Group {
            if activeTab == 0 {
                // Zero-Obstruction IME Dock:
                // Keep the Sentinel UITextView in a valid non-zero frame (44x32) with allowsHitTesting(false)
                // so iPadOS UIKit never rejects first-responder focus while leaving the viewport unobstructed.
                let pillH: CGFloat = 28
                VStack(alignment: .trailing, spacing: 6) {
                    if showClipboardHistory {
                        IOSClipboardHistoryPanelView(
                            isLandscape: isLandscape,
                            onSelectItem: { item in pasteHistoryItem(item) },
                            onClose: {
                                withAnimation(.easeOut(duration: 0.16)) {
                                    showClipboardHistory = false
                                }
                            }
                        )
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                    }

                    ZStack(alignment: .trailing) {
                        IOSLiveImeProxyView(
                            placeholder: "",
                            shouldFocus: imeShouldFocus && !showHandwriting,
                            focusTrigger: imeFocusTrigger,
                            fontSize: 12,
                            onCommitText: { text in
                                guard ensureControllable(), !text.isEmpty else { return }
                                let result = bridge.sendText(text)
                                if result != 1 {
                                    store.showTransientToast(result == -1 ? "文字超过 128 KB，请分段发送" : "文字未发送，请检查连接")
                                }
                            },
                            onBackspace: {
                                tapKeySilent(0x08)
                            },
                            onEnter: {
                                tapKeySilent(0x0D)
                            },
                            onSystemDismiss: {
                                // User tapped the system keyboard's own dismiss button (`v`): sync state
                                // immediately so SwiftUI never forces the keyboard back open!
                                if activeTab == 0 && imeShouldFocus && !showHandwriting {
                                    imeShouldFocus = false
                                    showClipboardHistory = false
                                    releaseSticky()
                                    onClose()
                                }
                            }
                        )
                        .frame(width: 44, height: 32)
                        .opacity(0.01)
                        .allowsHitTesting(false)

                        HStack(spacing: 4) {
                            if dockCollapsed {
                                Button {
                                    imeShouldFocus = true
                                    imeFocusTrigger &+= 1
                                    withAnimation(.spring(response: 0.22, dampingFraction: 0.85)) {
                                        dockCollapsed = false
                                    }
                                } label: {
                                    Image(systemName: "chevron.left")
                                        .font(.system(size: 11, weight: .bold))
                                        .foregroundStyle(.white.opacity(0.9))
                                        .frame(width: pillH, height: pillH)
                                }
                                .buttonStyle(.plain)
                            } else {
                                if QlinkOrientationManager.isPad {
                                    Button {
                                        guard ensureControllable(), bridge.isConnected else { return }
                                        imeShouldFocus = false
                                        showClipboardHistory = false
                                        releaseSticky()
                                        showHandwriting = true
                                    } label: {
                                        Image(systemName: "pencil.tip")
                                            .font(.system(size: 14, weight: .medium))
                                            .foregroundStyle(.white)
                                            .frame(width: pillH, height: pillH)
                                            .background(Color.white.opacity(0.10), in: Circle())
                                    }
                                    .buttonStyle(.plain)
                                    .accessibilityLabel("手写输入")
                                }
                                pasteButton(iconOnly: true, height: pillH)

                                Button {
                                    store.triggerHapticClick()
                                    withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                        showClipboardHistory.toggle()
                                    }
                                } label: {
                                    Image(systemName: "clock.arrow.circlepath")
                                        .font(.system(size: 10.5, weight: .medium))
                                        .foregroundStyle(showClipboardHistory ? RemotePalette.primaryBlue : .white.opacity(0.88))
                                        .frame(width: pillH, height: pillH)
                                        .background(
                                            showClipboardHistory ? Color.white.opacity(0.22) : Color.white.opacity(0.10),
                                            in: Circle()
                                        )
                                }
                                .buttonStyle(.plain)

                                Button {
                                    tapKey(0x1B)
                                } label: {
                                    Text("Esc")
                                        .font(.system(size: 10.5, weight: .semibold))
                                        .foregroundStyle(.white)
                                        .padding(.horizontal, 7)
                                        .frame(height: pillH)
                                        .background(Color.white.opacity(0.10), in: Capsule())
                                }
                                .buttonStyle(.plain)

                                Button {
                                    imeShouldFocus = false
                                    showClipboardHistory = false
                                    withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                        activeTab = 2
                                    }
                                } label: {
                                    Image(systemName: "keyboard")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundStyle(.white)
                                        .frame(width: pillH, height: pillH)
                                        .background(Color.white.opacity(0.10), in: Circle())
                                }
                                .buttonStyle(.plain)

                                Button {
                                    imeShouldFocus = false
                                    showClipboardHistory = false
                                    releaseSticky()
                                    onClose()
                                } label: {
                                    Image(systemName: "chevron.down")
                                        .font(.system(size: 11, weight: .bold))
                                        .foregroundStyle(.white)
                                        .frame(width: pillH, height: pillH)
                                        .background(Color.white.opacity(0.10), in: Circle())
                                }
                                .buttonStyle(.plain)

                                Button {
                                    withAnimation(.spring(response: 0.22, dampingFraction: 0.85)) {
                                        dockCollapsed = true
                                    }
                                } label: {
                                    Image(systemName: "chevron.right")
                                        .font(.system(size: 10, weight: .bold))
                                        .foregroundStyle(.white.opacity(0.7))
                                        .frame(width: 20, height: pillH)
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(.horizontal, dockCollapsed ? 2 : 5)
                        .padding(.vertical, 3)
                        .remoteFlatSurface(
                            in: Capsule(),
                            fill: RemotePalette.drawerBg.opacity(dockCollapsed ? 0.65 : 0.82)
                        )
                        .contentShape(Capsule())
                        .onTapGesture {
                            guard !showHandwriting else { return }
                            imeShouldFocus = true
                            imeFocusTrigger &+= 1
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .trailing)

            } else {
                let isPad = QlinkOrientationManager.isPad
                let fixedHeaderH: CGFloat = isPad ? 42 : (isLandscape ? 34 : 38)
                let fixedBodyH: CGFloat = isPad ? (isLandscape ? 236 : 244) : (isLandscape ? 174 : 184)
                VStack(spacing: 0) {
                    // Unified Fixed Header: Morphs cleanly into compact key-picker bar when customPickMode is active (0pt height jump!)
                    if customPickMode && activeTab == 2 {
                        HStack(spacing: 6) {
                            Text("\(pickedKeys.count)/4")
                                .font(.system(size: 11, weight: .bold).monospacedDigit())
                                .foregroundStyle(RemotePalette.primaryBlue)
                                .padding(.leading, 10)

                            ScrollView(.horizontal, showsIndicators: false) {
                                HStack(spacing: 4) {
                                    if pickedKeys.isEmpty {
                                        Text("点选按键")
                                            .font(.system(size: 11))
                                            .foregroundStyle(Color.white.opacity(0.5))
                                    } else {
                                        ForEach(Array(pickedKeys.enumerated()), id: \.element.id) { idx, item in
                                            Button {
                                                withAnimation(.spring(response: 0.22, dampingFraction: 0.85)) {
                                                    pickedKeys.removeAll { $0.vk == item.vk }
                                                }
                                            } label: {
                                                HStack(spacing: 2.5) {
                                                    Text("\(idx + 1).\(item.label)")
                                                        .font(.system(size: 10, weight: .semibold))
                                                    Image(systemName: "xmark")
                                                        .font(.system(size: 7.5, weight: .bold))
                                                }
                                                .foregroundStyle(.white)
                                                .padding(.horizontal, 6.5)
                                                .frame(height: 22)
                                                .background(RemotePalette.primaryBlue, in: Capsule())
                                            }
                                            .buttonStyle(.plain)
                                        }
                                    }
                                }
                            }

                            Button("取消") {
                                withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                    pickedKeys.removeAll()
                                    customShortcutName = ""
                                    customPickMode = false
                                    activeTab = 1
                                }
                            }
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(Color.white.opacity(0.8))
                            .padding(.horizontal, 8)
                            .frame(height: 24)
                            .background(RemotePalette.cardSurface, in: Capsule())
                            .buttonStyle(.plain)

                            Button("保存") {
                                customShortcutName = ""
                                showSaveCustomAlert = true
                            }
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 10)
                            .frame(height: 24)
                            .background(
                                pickedKeys.isEmpty ? RemotePalette.cardSurfaceAlt.opacity(0.55) : RemotePalette.primaryBlue,
                                in: Capsule()
                            )
                            .disabled(pickedKeys.isEmpty)
                            .buttonStyle(.plain)
                            .padding(.trailing, 10)
                        }
                        .frame(height: fixedHeaderH)
                        .transition(.opacity)
                    } else {
                        HStack(spacing: 0) {
                            ForEach([(0, "输入法"), (1, "快捷键"), (2, "电脑键盘")], id: \.0) { idx, title in
                                let sel = activeTab == idx
                                Button {
                                    releaseSticky()
                                    showClipboardHistory = false
                                    withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                        customPickMode = false
                                        activeTab = idx
                                    }
                                    imeShouldFocus = idx == 0
                                    if idx == 0 { imeFocusTrigger &+= 1 }
                                } label: {
                                    VStack(spacing: 4) {
                                        Text(title)
                                            .font(.system(size: 12.5, weight: sel ? .semibold : .medium))
                                            .foregroundStyle(sel ? RemotePalette.primaryBlue : Color.white.opacity(0.78))
                                        if sel {
                                            Capsule()
                                                .fill(RemotePalette.primaryBlue)
                                                .frame(width: 28, height: 2)
                                                .matchedGeometryEffect(id: "kbTabPill", in: tabIndicatorNs)
                                        } else {
                                            Color.clear.frame(width: 28, height: 2)
                                        }
                                    }
                                    .frame(maxWidth: .infinity)
                                    .padding(.top, 6)
                                }
                                .buttonStyle(.plain)
                            }

                            pasteButton(iconOnly: false, height: 24)
                                .padding(.trailing, 4)

                            Button {
                                store.triggerHapticClick()
                                withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                    showClipboardHistory.toggle()
                                }
                            } label: {
                                Image(systemName: "clock.arrow.circlepath")
                                    .font(.system(size: 11, weight: .semibold))
                                    .foregroundStyle(showClipboardHistory ? .white : Color.white.opacity(0.85))
                                    .frame(width: 24, height: 24)
                                    .background(
                                        showClipboardHistory ? RemotePalette.primaryBlue : RemotePalette.cardSurfaceAlt,
                                        in: Circle()
                                    )
                            }
                            .buttonStyle(.plain)
                            .padding(.trailing, 6)

                            Button {
                                showClipboardHistory = false
                                releaseSticky()
                                onClose()
                            } label: {
                                Image(systemName: "chevron.down")
                                    .font(.system(size: 12, weight: .bold))
                                    .foregroundStyle(.white)
                                    .frame(width: 26, height: 26)
                                    .background(RemotePalette.cardSurfaceAlt, in: Circle())
                            }
                            .buttonStyle(.plain)
                            .padding(.trailing, 10)
                        }
                        .frame(height: fixedHeaderH)
                        .transition(.opacity)
                    }

                    RemoteRowDividerView()

                    ZStack {
                        if activeTab == 1 {
                            shortcutsTabBody
                                .transition(.asymmetric(insertion: .move(edge: .leading).combined(with: .opacity), removal: .opacity))
                        } else {
                            pcKeyboardTabBody
                                .transition(.asymmetric(insertion: .move(edge: .trailing).combined(with: .opacity), removal: .opacity))
                        }
                    }
                    .frame(height: fixedBodyH)
                    .clipped()
                }
                .padding(.bottom, isLandscape ? 4 : 6)
                .remoteFlatSurface(
                    in: RoundedRectangle(cornerRadius: 16, style: .continuous),
                    fill: RemotePalette.drawerBg.opacity(0.97)
                )
                .frame(maxWidth: isPad ? (isLandscape ? 860 : 720) : (isLandscape ? 680 : .infinity))
                .overlay(alignment: .topTrailing) {
                    if showClipboardHistory {
                        IOSClipboardHistoryPanelView(
                            isLandscape: isLandscape,
                            onSelectItem: { item in pasteHistoryItem(item) },
                            onClose: {
                                withAnimation(.easeOut(duration: 0.16)) {
                                    showClipboardHistory = false
                                }
                            }
                        )
                        .padding(.top, fixedHeaderH + 6)
                        .padding(.trailing, 10)
                        .transition(.opacity.combined(with: .scale(scale: 0.96, anchor: .topTrailing)))
                    }
                }
                .alert("重命名快捷键", isPresented: Binding(
                    get: { renamingTile != nil },
                    set: { if !$0 { renamingTile = nil } }
                )) {
                    TextField("输入名称（留空恢复默认）", text: $renameDraft)
                    Button("取消", role: .cancel) { renamingTile = nil }
                    Button("保存") { commitTileRename() }
                }
                .alert("命名快捷键", isPresented: $showSaveCustomAlert) {
                    TextField("自定义名称（可选）", text: $customShortcutName)
                    Button("取消", role: .cancel) { showSaveCustomAlert = false }
                    Button("保存") {
                        showSaveCustomAlert = false
                        savePickedCustomShortcut()
                    }
                }
            }
        }
        .sheet(isPresented: $showHandwriting, onDismiss: {
            if activeTab == 0 && ensureControllable() && bridge.isConnected {
                imeShouldFocus = true
                imeFocusTrigger &+= 1
            }
        }) {
            IOSHandwritingSheet { text in
                guard ensureControllable(), bridge.isConnected else { return 0 }
                return bridge.sendText(text)
            }
        }
        .onAppear {
            hasClipboardString = UIPasteboard.general.hasStrings
        }
        .onReceive(NotificationCenter.default.publisher(for: UIPasteboard.changedNotification)) { _ in
            hasClipboardString = UIPasteboard.general.hasStrings
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.willEnterForegroundNotification)) { _ in
            hasClipboardString = UIPasteboard.general.hasStrings
        }
        .onChange(of: store.viewOnly) { if $0 { showHandwriting = false } }
        .onChange(of: bridge.isConnected) { if !$0 { showHandwriting = false } }
        .onChange(of: scenePhase) { phase in
            if phase == .active {
                hasClipboardString = UIPasteboard.general.hasStrings
            } else {
                releaseSticky()
            }
        }
        .onDisappear { releaseSticky() }
    }

    private var shortcutsTabBody: some View {
        let extraPresets: [IOSShortcutTile] = [
            IOSShortcutTile(id: "find", topLabel: "Ctrl+F", subLabel: "查找", vks: [0x11, 0x46]),
            IOSShortcutTile(id: "redo", topLabel: "Ctrl+Y", subLabel: "重做", vks: [0x11, 0x59]),
            IOSShortcutTile(id: "close_w", topLabel: "Alt+F4", subLabel: "关闭窗口", vks: [0x12, 0x73]),
            IOSShortcutTile(id: "run", topLabel: "Win+R", subLabel: "运行", vks: [0x5B, 0x52]),
            IOSShortcutTile(id: "exp", topLabel: "Win+E", subLabel: "资源管理", vks: [0x5B, 0x45]),
            IOSShortcutTile(id: "snip", topLabel: "Win+Shift+S", subLabel: "截图", vks: [0x5B, 0x10, 0x53]),
        ]
        let isPad = QlinkOrientationManager.isPad
        let colCount = isPad ? (isLandscape ? 6 : 5) : (isLandscape ? 6 : 4)
        let perPage = isPad ? (isLandscape ? 18 : 15) : (isLandscape ? 18 : 12)
        let pages: [[IOSShortcutTile]] = {
            if shortcuts.isEmpty { return [[]] }
            return stride(from: 0, to: shortcuts.count, by: perPage).map {
                Array(shortcuts[$0..<min($0 + perPage, shortcuts.count)])
            }
        }()
        let safePageCount = max(1, pages.count)
        let gridCols = Array(repeating: GridItem(.flexible(), spacing: isPad ? 7 : 5), count: colCount)
        let tileH: CGFloat = isPad ? 48 : (isLandscape ? 37 : 40)
        return VStack(spacing: 5) {
            HStack(spacing: 6) {
                Button {
                    withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                        editingShortcuts.toggle()
                        if !editingShortcuts { showAddShortcut = false }
                    }
                } label: {
                    HStack(spacing: 3.5) {
                        Image(systemName: editingShortcuts ? "checkmark" : "pencil")
                            .font(.system(size: 10.5, weight: .semibold))
                        Text(editingShortcuts ? "完成" : "管理")
                            .font(.system(size: 11, weight: .medium))
                    }
                    .foregroundStyle(RemotePalette.primaryBlue)
                    .padding(.horizontal, 9)
                    .frame(height: 24)
                    .background(RemotePalette.cardSurface, in: Capsule())
                }
                .buttonStyle(.plain)

                Button {
                    releaseSticky()
                    pickedKeys.removeAll()
                    customShortcutName = ""
                    withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                        customPickMode = true
                        editingShortcuts = false
                        showAddShortcut = false
                        activeTab = 2
                    }
                } label: {
                    HStack(spacing: 3.5) {
                        Image(systemName: "plus")
                            .font(.system(size: 10.5, weight: .bold))
                        Text("新建")
                            .font(.system(size: 11, weight: .semibold))
                    }
                    .foregroundStyle(.white)
                    .padding(.horizontal, 10)
                    .frame(height: 24)
                    .background(RemotePalette.primaryBlue, in: Capsule())
                }
                .buttonStyle(.plain)

                if editingShortcuts {
                    Button {
                        withAnimation(.spring(response: 0.22, dampingFraction: 0.86)) {
                            showAddShortcut.toggle()
                        }
                    } label: {
                        Text(showAddShortcut ? "返回列表" : "预设")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 8)
                            .frame(height: 24)
                            .background(RemotePalette.cardSurfaceAlt, in: Capsule())
                    }
                    .buttonStyle(.plain)

                    if shortcuts != iosDefaultShortcuts {
                        Button {
                            withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                shortcuts = iosDefaultShortcuts
                                shortcutPage = 0
                            }
                            saveIOSPersistedShortcuts(shortcuts)
                        } label: {
                            Text("重置")
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(Color.white.opacity(0.85))
                                .padding(.horizontal, 8)
                                .frame(height: 24)
                                .background(RemotePalette.cardSurface, in: Capsule())
                        }
                        .buttonStyle(.plain)
                    }
                }
                Spacer()
                if safePageCount > 1 && !showAddShortcut {
                    HStack(spacing: 4) {
                        ForEach(0..<safePageCount, id: \.self) { idx in
                            Capsule()
                                .fill(shortcutPage == idx ? RemotePalette.primaryBlue : Color.white.opacity(0.28))
                                .frame(width: shortcutPage == idx ? 14 : 5, height: 5)
                                .animation(.spring(response: 0.28, dampingFraction: 0.82), value: shortcutPage)
                                .onTapGesture {
                                    withAnimation(.spring(response: 0.28, dampingFraction: 0.84)) {
                                        shortcutPage = idx
                                    }
                                }
                        }
                    }
                }
            }

            if showAddShortcut && editingShortcuts {
                let avail = extraPresets.filter { p in !shortcuts.contains(where: { $0.id == p.id }) }
                if avail.isEmpty {
                    Spacer()
                    Text("已添加全部常用预设")
                        .font(.system(size: 11.5))
                        .foregroundStyle(Color.white.opacity(0.5))
                    Spacer()
                } else {
                    LazyVGrid(columns: gridCols, spacing: 5) {
                        ForEach(avail) { preset in
                            Button {
                                withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                    shortcuts.append(preset)
                                }
                                saveIOSPersistedShortcuts(shortcuts)
                            } label: {
                                VStack(spacing: 1) {
                                    Text("+ \(preset.subLabel)")
                                        .font(.system(size: 10.5, weight: .semibold))
                                        .foregroundStyle(.white)
                                        .lineLimit(1)
                                    Text(preset.topLabel)
                                        .font(.system(size: 9))
                                        .foregroundStyle(Color.white.opacity(0.68))
                                        .lineLimit(1)
                                }
                                .frame(maxWidth: .infinity)
                                .frame(height: tileH)
                                .background(RemotePalette.cardSurfaceAlt, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    Spacer(minLength: 0)
                }
            } else {
                TabView(selection: $shortcutPage) {
                    ForEach(0..<safePageCount, id: \.self) { pIdx in
                        let pageTiles = pages[pIdx]
                        VStack {
                            LazyVGrid(columns: gridCols, spacing: 5) {
                                ForEach(pageTiles) { tile in
                                    shortcutTileView(tile, height: tileH)
                                }
                            }
                            Spacer(minLength: 0)
                        }
                        .tag(pIdx)
                    }
                }
                .tabViewStyle(.page(indexDisplayMode: .never))
                .onChange(of: safePageCount) { count in
                    if shortcutPage >= count {
                        shortcutPage = max(0, count - 1)
                    }
                }
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
    }

    private func shortcutTileView(_ tile: IOSShortcutTile, height: CGFloat) -> some View {
        ZStack(alignment: .topTrailing) {
            VStack(spacing: 1) {
                Text(tile.displayTitle)
                    .font(.system(size: tile.displayTitle.count > 10 ? 9 : 10, weight: .semibold))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                    .minimumScaleFactor(0.75)
                Text(tile.displaySubtitle)
                    .font(.system(size: 8.5))
                    .foregroundStyle(Color.white.opacity(0.68))
                    .lineLimit(1)
                    .minimumScaleFactor(0.75)
            }
            .padding(.horizontal, 3)
            .frame(maxWidth: .infinity)
            .frame(height: height)
            .background(RemotePalette.cardSurface, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay {
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(editingShortcuts ? RemotePalette.primaryBlue.opacity(0.75) : RemotePalette.border, lineWidth: 0.7)
            }
            .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
            .onTapGesture {
                if editingShortcuts {
                    renameDraft = tile.customName ?? tile.subLabel
                    renamingTile = tile
                } else {
                    executeShortcutTile(tile)
                }
            }
            .onLongPressGesture(minimumDuration: 0.35) {
                store.triggerHapticClick()
                renameDraft = tile.customName ?? tile.subLabel
                renamingTile = tile
            }

            if editingShortcuts {
                Button {
                    withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                        shortcuts.removeAll { $0.id == tile.id }
                    }
                    saveIOSPersistedShortcuts(shortcuts)
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 13))
                        .foregroundStyle(RemotePalette.dangerRed)
                        .background(Circle().fill(Color.black.opacity(0.65)).padding(2))
                }
                .buttonStyle(.plain)
                .offset(x: 3, y: -3)
            }
        }
    }

    private var customShortcutPickerBar: some View {
        VStack(spacing: 5) {
            HStack(spacing: 5) {
                Text("联动按键 (\(pickedKeys.count)/4)")
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(RemotePalette.primaryBlue)

                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 4) {
                        if pickedKeys.isEmpty {
                            Text("点选下方电脑键盘按键（最多 4 键同时联动）")
                                .font(.system(size: 10))
                                .foregroundStyle(Color.white.opacity(0.55))
                        } else {
                            ForEach(Array(pickedKeys.enumerated()), id: \.element.id) { idx, item in
                                Button {
                                    pickedKeys.removeAll { $0.vk == item.vk }
                                } label: {
                                    HStack(spacing: 3) {
                                        Text("\(idx + 1).\(item.label)")
                                            .font(.system(size: 10, weight: .semibold))
                                        Image(systemName: "xmark")
                                            .font(.system(size: 8, weight: .bold))
                                    }
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 7)
                                    .padding(.vertical, 3.5)
                                    .background(RemotePalette.primaryBlue, in: Capsule())
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                }

                if !pickedKeys.isEmpty {
                    Button("清空") { pickedKeys.removeAll() }
                        .font(.system(size: 10, weight: .medium))
                        .foregroundStyle(Color.white.opacity(0.75))
                        .buttonStyle(.plain)
                }
            }

            HStack(spacing: 6) {
                TextField("按钮备注名（可选）", text: $customShortcutName)
                    .font(.system(size: 11))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 8)
                    .frame(height: 26)
                    .background(RemotePalette.cardSurface, in: RoundedRectangle(cornerRadius: 6, style: .continuous))

                Button("取消") {
                    pickedKeys.removeAll()
                    customShortcutName = ""
                    customPickMode = false
                    activeTab = 1
                }
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(Color.white.opacity(0.8))
                .padding(.horizontal, 10)
                .frame(height: 26)
                .background(RemotePalette.cardSurface, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .buttonStyle(.plain)

                Button("保存到快捷键") {
                    savePickedCustomShortcut()
                }
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.white)
                .padding(.horizontal, 10)
                .frame(height: 26)
                .background(
                    pickedKeys.isEmpty ? RemotePalette.cardSurfaceAlt.opacity(0.6) : RemotePalette.primaryBlue,
                    in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                )
                .disabled(pickedKeys.isEmpty)
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 5)
        .background(Color.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    private var pcKeyboardTabBody: some View {
        let numRow: [(String, UInt32)] = (shiftHeld && !customPickMode)
            ? [("!", 0x31), ("@", 0x32), ("#", 0x33), ("$", 0x34), ("%", 0x35), ("^", 0x36), ("&", 0x37), ("*", 0x38), ("(", 0x39), (")", 0x30)]
            : [("1", 0x31), ("2", 0x32), ("3", 0x33), ("4", 0x34), ("5", 0x35), ("6", 0x36), ("7", 0x37), ("8", 0x38), ("9", 0x39), ("0", 0x30)]
        let symRow: [(String, UInt32)] = (shiftHeld && !customPickMode)
            ? [("_", 0xBD), ("+", 0xBB), ("{", 0xDB), ("}", 0xDD), ("|", 0xDC), (":", 0xBA), ("\"", 0xDE), ("<", 0xBC), (">", 0xBE), ("?", 0xBF)]
            : [("-", 0xBD), ("=", 0xBB), ("[", 0xDB), ("]", 0xDD), ("\\", 0xDC), (";", 0xBA), ("'", 0xDE), (",", 0xBC), (".", 0xBE), ("/", 0xBF)]

        return VStack(spacing: 4) {
            HStack(spacing: 4) {
                pcCap("Esc", active: pickedOrderIndex(for: 0x1B) != nil, badge: pickedOrderIndex(for: 0x1B)) {
                    handlePcKeyAction(label: "Esc", vk: 0x1B)
                }
                pcCap("Tab", active: pickedOrderIndex(for: 0x09) != nil, badge: pickedOrderIndex(for: 0x09)) {
                    handlePcKeyAction(label: "Tab", vk: 0x09)
                }
                pcCap("Ctrl", active: customPickMode ? (pickedOrderIndex(for: 0x11) != nil) : ctrlHeld, badge: pickedOrderIndex(for: 0x11)) {
                    if customPickMode { togglePickedKey(label: "Ctrl", vk: 0x11) }
                    else { toggleMod(vk: 0x11, state: $ctrlHeld) }
                }
                pcCap("Shift", active: customPickMode ? (pickedOrderIndex(for: 0x10) != nil) : shiftHeld, badge: pickedOrderIndex(for: 0x10)) {
                    if customPickMode { togglePickedKey(label: "Shift", vk: 0x10) }
                    else { toggleMod(vk: 0x10, state: $shiftHeld) }
                }
                pcCap("Alt", active: customPickMode ? (pickedOrderIndex(for: 0x12) != nil) : altHeld, badge: pickedOrderIndex(for: 0x12)) {
                    if customPickMode { togglePickedKey(label: "Alt", vk: 0x12) }
                    else { toggleMod(vk: 0x12, state: $altHeld) }
                }
                pcCap("Win", active: customPickMode ? (pickedOrderIndex(for: 0x5B) != nil) : winHeld, badge: pickedOrderIndex(for: 0x5B)) {
                    if customPickMode { togglePickedKey(label: "Win", vk: 0x5B) }
                    else { toggleMod(vk: 0x5B, state: $winHeld) }
                }
                if !customPickMode {
                    Button {
                        lockModifiers.toggle()
                        if !lockModifiers { releaseSticky() }
                    } label: {
                        HStack(spacing: 2) {
                            Image(systemName: lockModifiers ? "lock.fill" : "lock.open")
                                .font(.system(size: 9.5))
                            Text("锁定")
                                .font(.system(size: 10, weight: .medium))
                        }
                        .foregroundStyle(lockModifiers ? .white : RemotePalette.textSecondary)
                        .padding(.horizontal, QlinkOrientationManager.isPad ? 10 : 6)
                        .frame(height: QlinkOrientationManager.isPad ? 40 : 29)
                        .background(
                            lockModifiers ? RemotePalette.primaryBlue : RemotePalette.cardSurface,
                            in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                        )
                    }
                    .buttonStyle(.plain)

                    Button {
                        releaseSticky()
                        pickedKeys.removeAll()
                        customShortcutName = ""
                        customPickMode = true
                    } label: {
                        Text("+快捷")
                            .font(.system(size: QlinkOrientationManager.isPad ? 11.5 : 9.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, QlinkOrientationManager.isPad ? 10 : 6)
                            .frame(height: QlinkOrientationManager.isPad ? 40 : 29)
                            .background(RemotePalette.primaryBlue.opacity(0.9), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
            }

            if !fnPage {
                pcRow(numRow)
                pcRow([("Q", 0x51), ("W", 0x57), ("E", 0x45), ("R", 0x52), ("T", 0x54), ("Y", 0x59), ("U", 0x55), ("I", 0x49), ("O", 0x4F), ("P", 0x50)])
                pcRow([("A", 0x41), ("S", 0x53), ("D", 0x44), ("F", 0x46), ("G", 0x47), ("H", 0x48), ("J", 0x4A), ("K", 0x4B), ("L", 0x4C), ("⌫", 0x08)])
                HStack(spacing: 4) {
                    ForEach([("Z", UInt32(0x5A)), ("X", 0x58), ("C", 0x43), ("V", 0x56), ("B", 0x42), ("N", 0x4E), ("M", 0x4D)], id: \.0) { k in
                        pcCap(k.0, active: pickedOrderIndex(for: k.1) != nil, badge: pickedOrderIndex(for: k.1)) {
                            handlePcKeyAction(label: k.0, vk: k.1)
                        }
                    }
                    pcCap("Space", active: pickedOrderIndex(for: 0x20) != nil, badge: pickedOrderIndex(for: 0x20)) {
                        handlePcKeyAction(label: "Space", vk: 0x20)
                    }.frame(minWidth: 46)
                    pcCap("↵", active: pickedOrderIndex(for: 0x0D) != nil, badge: pickedOrderIndex(for: 0x0D)) {
                        handlePcKeyAction(label: "Enter", vk: 0x0D)
                    }.frame(minWidth: 36)
                    pcCap("Fn/符", accent: true) { fnPage = true }.frame(minWidth: 42)
                }
            } else {
                pcRow([("F1", 0x70), ("F2", 0x71), ("F3", 0x72), ("F4", 0x73), ("F5", 0x74), ("F6", 0x75), ("F7", 0x76), ("F8", 0x77), ("F9", 0x78), ("F10", 0x79), ("F11", 0x7A), ("F12", 0x7B)])
                pcRow([("Caps", 0x14), ("Ins", 0x2D), ("Del", 0x2E), ("Home", 0x24), ("End", 0x23), ("PgUp", 0x21), ("PgDn", 0x22), ("Prt", 0x2C), ("ScrLk", 0x91), ("Pause", 0x13)])
                pcRow(symRow)
                HStack(spacing: 4) {
                    let tildeLbl = (shiftHeld && !customPickMode) ? "~" : "`"
                    pcCap(tildeLbl, active: pickedOrderIndex(for: 0xC0) != nil, badge: pickedOrderIndex(for: 0xC0)) {
                        handlePcKeyAction(label: "`", vk: 0xC0)
                    }
                    pcCap("←", active: pickedOrderIndex(for: 0x25) != nil, badge: pickedOrderIndex(for: 0x25)) { handlePcKeyAction(label: "←", vk: 0x25) }
                    pcCap("↑", active: pickedOrderIndex(for: 0x26) != nil, badge: pickedOrderIndex(for: 0x26)) { handlePcKeyAction(label: "↑", vk: 0x26) }
                    pcCap("↓", active: pickedOrderIndex(for: 0x28) != nil, badge: pickedOrderIndex(for: 0x28)) { handlePcKeyAction(label: "↓", vk: 0x28) }
                    pcCap("→", active: pickedOrderIndex(for: 0x27) != nil, badge: pickedOrderIndex(for: 0x27)) { handlePcKeyAction(label: "→", vk: 0x27) }
                    pcCap("Space", active: pickedOrderIndex(for: 0x20) != nil, badge: pickedOrderIndex(for: 0x20)) {
                        handlePcKeyAction(label: "Space", vk: 0x20)
                    }.frame(minWidth: 48)
                    pcCap("↵", active: pickedOrderIndex(for: 0x0D) != nil, badge: pickedOrderIndex(for: 0x0D)) {
                        handlePcKeyAction(label: "Enter", vk: 0x0D)
                    }
                    pcCap("ABC", accent: true) { fnPage = false }.frame(minWidth: 42)
                }
            }
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 6)
    }

    private func pcRow(_ keys: [(String, UInt32)]) -> some View {
        HStack(spacing: 3.5) {
            ForEach(Array(keys.enumerated()), id: \.offset) { _, item in
                let badge = pickedOrderIndex(for: item.1)
                pcCap(item.0, active: badge != nil, badge: badge) {
                    handlePcKeyAction(label: item.0 == "⌫" ? "Back" : item.0, vk: item.1)
                }
            }
        }
    }

    private func pcCap(_ label: String, active: Bool = false, accent: Bool = false, badge: Int? = nil, action: @escaping () -> Void) -> some View {
        let isPad = QlinkOrientationManager.isPad
        let fill: Color = active
            ? RemotePalette.primaryBlue
            : (accent ? RemotePalette.cardSurfaceAlt : RemotePalette.cardSurface)
        return Button(action: action) {
            ZStack(alignment: .topTrailing) {
                Text(label)
                    .font(.system(size: isPad ? (label.count > 3 ? 11.5 : 14) : (label.count > 3 ? 9.5 : 11.5), weight: .medium))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                    .frame(maxWidth: .infinity)
                    .frame(height: isPad ? 40 : 29)
                    .background(fill, in: RoundedRectangle(cornerRadius: isPad ? 8 : 6, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: isPad ? 8 : 6, style: .continuous)
                            .strokeBorder(active ? Color.white.opacity(0.35) : RemotePalette.border, lineWidth: 0.6)
                    )
                if let b = badge {
                    Text("\(b)")
                        .font(.system(size: 8, weight: .bold))
                        .foregroundStyle(RemotePalette.primaryBlue)
                        .frame(width: 12, height: 12)
                        .background(Color.white, in: Circle())
                        .offset(x: -1, y: 1)
                }
            }
        }
        .buttonStyle(.plain)
    }
}

private struct IOSClipboardHistoryPanelView: View {
    @ObservedObject private var history = IOSClipboardHistoryStore.shared
    let isLandscape: Bool
    let onSelectItem: (IOSClipboardHistoryItem) -> Void
    let onClose: () -> Void

    var body: some View {
        let isPad = QlinkOrientationManager.isPad
        let panelW: CGFloat = isPad ? (isLandscape ? 360 : 340) : (isLandscape ? 320 : 286)
        let listMaxH: CGFloat = isPad ? (isLandscape ? 190 : 210) : (isLandscape ? 128 : 172)

        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Text("剪贴板历史")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(.white)
                Spacer()
                if !history.items.isEmpty {
                    Button("清空") {
                        history.clearAll()
                    }
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(RemotePalette.warningOrange)
                    .buttonStyle(.plain)
                }
                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.system(size: 9.5, weight: .bold))
                        .foregroundStyle(.white.opacity(0.75))
                        .frame(width: 20, height: 20)
                        .background(Color.white.opacity(0.12), in: Circle())
                }
                .buttonStyle(.plain)
            }

            if history.items.isEmpty {
                Text("暂无剪贴板记录")
                    .font(.system(size: 11))
                    .foregroundStyle(Color.white.opacity(0.5))
                    .frame(maxWidth: .infinity, alignment: .center)
                    .padding(.vertical, 16)
            } else {
                ScrollView(showsIndicators: true) {
                    VStack(spacing: 4) {
                        ForEach(history.items) { item in
                            HStack(spacing: 6) {
                                Text(item.text.replacingOccurrences(of: "\n", with: " "))
                                    .font(.system(size: 11))
                                    .foregroundStyle(.white.opacity(0.92))
                                    .lineLimit(2)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .contentShape(Rectangle())
                                    .onTapGesture {
                                        onSelectItem(item)
                                    }

                                Button {
                                    history.remove(id: item.id)
                                } label: {
                                    Image(systemName: "xmark")
                                        .font(.system(size: 8.5, weight: .bold))
                                        .foregroundStyle(.white.opacity(0.55))
                                        .frame(width: 20, height: 20)
                                        .background(Color.white.opacity(0.08), in: Circle())
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.horizontal, 8)
                            .padding(.vertical, 6)
                            .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                }
                .frame(maxHeight: listMaxH)
            }
        }
        .padding(10)
        .frame(width: panelW)
        .darkLiquidGlass(in: RoundedRectangle(cornerRadius: 14, style: .continuous), interactive: false)
    }
}

/// Sentinel-anchored real-time UIKit IME proxy:
/// - Keeps a zero-width sentinel (`\u{200B}`) so native iOS Backspace (`⌫`) works even on an empty field
///   (including continuous long-press delete) without interfering with Chinese Pinyin marked-text editing.
/// - Intercepts system Return/Enter (`↵`) -> sends native `VK_RETURN` directly to Host while keeping keyboard focused.
/// - Commits finalized English/Chinese/Emoji characters live as soon as `markedTextRange == nil`.
private final class SentinelImeTextView: UITextView {
    static let sentinel = "\u{200B}"
    var onEmptyBackspace: (() -> Void)?
    var onMovedToWindow: ((SentinelImeTextView) -> Void)?
    var onInterceptPaste: ((String) -> Void)?
    let placeholderLabel = UILabel()

    override init(frame: CGRect, textContainer: NSTextContainer?) {
        super.init(frame: frame, textContainer: textContainer)
        backgroundColor = .clear
        textColor = .white
        tintColor = UIColor.systemBlue
        keyboardAppearance = .dark
        inputAssistantItem.leadingBarButtonGroups = []
        inputAssistantItem.trailingBarButtonGroups = []
        autocorrectionType = .no
        autocapitalizationType = .none
        spellCheckingType = .no
        smartQuotesType = .no
        smartDashesType = .no
        smartInsertDeleteType = .no
        if #available(iOS 17.0, *) {
            inlinePredictionType = .no
        }
        #if compiler(>=6.0)
        if #available(iOS 18.0, *) {
            writingToolsBehavior = .none
        }
        #endif
        returnKeyType = .default
        isScrollEnabled = false
        textContainerInset = UIEdgeInsets(top: 7, left: 0, bottom: 7, right: 0)
        self.textContainer.lineFragmentPadding = 0
        self.textContainer.maximumNumberOfLines = 1
        self.textContainer.lineBreakMode = .byTruncatingHead
        text = Self.sentinel

        placeholderLabel.textColor = UIColor.white.withAlphaComponent(0.46)
        placeholderLabel.lineBreakMode = .byTruncatingTail
        placeholderLabel.isUserInteractionEnabled = false
        addSubview(placeholderLabel)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            onMovedToWindow?(self)
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        placeholderLabel.frame = bounds.inset(by: UIEdgeInsets(top: 0, left: 2, bottom: 0, right: 2))
    }

    override func paste(_ sender: Any?) {
        if let raw = UIPasteboard.general.string, !raw.isEmpty {
            onInterceptPaste?(raw)
        } else {
            resetToSentinel()
        }
    }

    func updatePlaceholderVisibility() {
        let stripped = (text ?? "").replacingOccurrences(of: Self.sentinel, with: "")
        placeholderLabel.isHidden = !stripped.isEmpty || markedTextRange != nil
    }

    override func deleteBackward() {
        // Let iOS handle Backspace inside active Chinese Pinyin / Japanese / Korean pre-edit composition!
        if markedTextRange != nil {
            super.deleteBackward()
            updatePlaceholderVisibility()
            return
        }
        let stripped = (text ?? "").replacingOccurrences(of: Self.sentinel, with: "")
        if stripped.isEmpty {
            // Field is empty -> immediately forward native VK_BACK to Host PC (supports hold-to-repeat)!
            onEmptyBackspace?()
            resetToSentinel()
            return
        }
        super.deleteBackward()
        updatePlaceholderVisibility()
    }

    func resetToSentinel() {
        text = Self.sentinel
        selectedRange = NSRange(location: Self.sentinel.utf16.count, length: 0)
        undoManager?.removeAllActions()
        updatePlaceholderVisibility()
    }
}

private struct IOSLiveImeProxyView: UIViewRepresentable {
    let placeholder: String
    let shouldFocus: Bool
    let focusTrigger: Int
    let fontSize: CGFloat
    let onCommitText: (String) -> Void
    let onBackspace: () -> Void
    let onEnter: () -> Void
    let onSystemDismiss: () -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(
            onCommitText: onCommitText,
            onBackspace: onBackspace,
            onEnter: onEnter,
            onSystemDismiss: onSystemDismiss
        )
    }

    func makeUIView(context: Context) -> SentinelImeTextView {
        let tv = SentinelImeTextView()
        tv.delegate = context.coordinator
        tv.font = .systemFont(ofSize: fontSize)
        tv.placeholderLabel.font = .systemFont(ofSize: fontSize)
        tv.placeholderLabel.text = placeholder
        tv.onEmptyBackspace = { [weak coord = context.coordinator] in
            coord?.fireBackspaceDedup()
        }
        tv.onMovedToWindow = { [weak coord = context.coordinator] view in
            coord?.retryFocusIfNeeded(view)
        }
        tv.onInterceptPaste = { [weak coord = context.coordinator, weak tv] raw in
            guard let tv else { return }
            coord?.handleInterceptPaste(raw, tv: tv)
        }
        tv.resetToSentinel()
        return tv
    }

    func updateUIView(_ tv: SentinelImeTextView, context: Context) {
        let coord = context.coordinator
        coord.onCommitText = onCommitText
        coord.onBackspace = onBackspace
        coord.onEnter = onEnter
        coord.onSystemDismiss = onSystemDismiss
        // Reassigning text attributes during composition can invalidate marked text.
        if tv.markedTextRange == nil && tv.font?.pointSize != fontSize {
            tv.font = .systemFont(ofSize: fontSize)
            tv.placeholderLabel.font = tv.font
        }
        if tv.placeholderLabel.text != placeholder { tv.placeholderLabel.text = placeholder }
        // Only auto-focus on rising edge, focusTrigger bump, or window attachment—never fight UIKit after user
        // taps the system keyboard's own dismiss button!
        let risingEdge = shouldFocus && !coord.lastShouldFocus
        let triggerBumped = shouldFocus && (coord.lastFocusTrigger != focusTrigger)
        coord.lastShouldFocus = shouldFocus
        coord.lastFocusTrigger = focusTrigger
        if risingEdge || triggerBumped {
            coord.retryFocusIfNeeded(tv)
        } else if !shouldFocus && tv.isFirstResponder {
            coord.suppressEndEditingCallback = true
            DispatchQueue.main.async { [weak tv, weak coord] in
                guard coord?.lastShouldFocus == false else { return }
                tv?.resignFirstResponder()
            }
        }
    }

    static func dismantleUIView(_ tv: SentinelImeTextView, coordinator: Coordinator) {
        coordinator.lastShouldFocus = false
        tv.delegate = nil
        tv.resignFirstResponder()
    }

    @MainActor
    final class Coordinator: NSObject, UITextViewDelegate {
        var onCommitText: (String) -> Void
        var onBackspace: () -> Void
        var onEnter: () -> Void
        var onSystemDismiss: () -> Void
        var lastShouldFocus = false
        var lastFocusTrigger = 0
        var suppressEndEditingCallback = false
        private var resetting = false
        private var lastSyncedText: String = ""
        private var idleCompactTask: Task<Void, Never>? = nil
        private var lastBackspaceAt: CFAbsoluteTime = 0
        private var lastPasteText: String = ""
        private var lastPasteAt: CFAbsoluteTime = 0

        init(
            onCommitText: @escaping (String) -> Void,
            onBackspace: @escaping () -> Void,
            onEnter: @escaping () -> Void,
            onSystemDismiss: @escaping () -> Void
        ) {
            self.onCommitText = onCommitText
            self.onBackspace = onBackspace
            self.onEnter = onEnter
            self.onSystemDismiss = onSystemDismiss
        }

        func retryFocusIfNeeded(_ tv: SentinelImeTextView) {
            guard lastShouldFocus && !tv.isFirstResponder else { return }
            suppressEndEditingCallback = false
            DispatchQueue.main.async { [weak self, weak tv] in
                guard let self, let tv, tv.window != nil, self.lastShouldFocus, !tv.isFirstResponder else { return }
                if !tv.becomeFirstResponder() {
                    // One retry after a presentation transition, never after user dismissal.
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { [weak self, weak tv] in
                        guard let self, let tv, self.lastShouldFocus, tv.window != nil, !tv.isFirstResponder else { return }
                        tv.becomeFirstResponder()
                    }
                }
            }
        }

        func scheduleSafeReset(_ tv: SentinelImeTextView) {
            idleCompactTask?.cancel()
            idleCompactTask = nil
            lastSyncedText = ""
            resetting = true
            tv.resetToSentinel()
            resetting = false
            DispatchQueue.main.async { [weak self, weak tv] in
                guard let self, let tv, tv.markedTextRange == nil else { return }
                if tv.textInputMode?.primaryLanguage == "dictation" { return }
                if (tv.text ?? "") != SentinelImeTextView.sentinel && self.lastSyncedText.isEmpty {
                    self.resetting = true
                    tv.resetToSentinel()
                    self.resetting = false
                }
            }
        }

        private func scheduleIdleCompaction(_ tv: SentinelImeTextView) {
            guard lastSyncedText.count >= 64 || idleCompactTask != nil else { return }
            idleCompactTask?.cancel()
            idleCompactTask = Task { @MainActor [weak self, weak tv] in
                try? await Task.sleep(nanoseconds: 1_800_000_000)
                guard !Task.isCancelled, let self, let tv else { return }
                // Never overwrite tv.text while iOS Dictation or Pinyin marked-text composition is active!
                if tv.markedTextRange != nil || tv.textInputMode?.primaryLanguage == "dictation" {
                    return
                }
                if self.lastSyncedText.count >= 64 {
                    self.scheduleSafeReset(tv)
                }
            }
        }

        private func emitTextWithNewlines(_ text: String) {
            let parts = text.split(separator: "\n", omittingEmptySubsequences: false)
            for (idx, part) in parts.enumerated() {
                if !part.isEmpty {
                    onCommitText(String(part))
                }
                if idx + 1 < parts.count {
                    onEnter()
                }
            }
        }

        private func syncDeltaText(_ target: String) {
            if target == lastSyncedText { return }
            // Diff by Swift Extended Grapheme Clusters (`Character`) so deleting a multi-scalar
            // Emoji (e.g. ZWJ family, flag, keycap) sends exactly ONE Backspace instead of eating
            // adjacent characters to the left.
            let oldChars = Array(lastSyncedText)
            let newChars = Array(target)
            var common = 0
            let minLen = min(oldChars.count, newChars.count)
            while common < minLen && oldChars[common] == newChars[common] {
                common += 1
            }
            let deleteCount = min(oldChars.count - common, 64)
            if deleteCount > 0 {
                for _ in 0..<deleteCount {
                    onBackspace()
                }
            }
            if common < newChars.count {
                let inserted = String(newChars[common...])
                emitTextWithNewlines(inserted)
            }
            lastSyncedText = target
        }

        func handleInterceptPaste(_ raw: String, tv: SentinelImeTextView) {
            let normalized = IOSClipboardHistoryStore.normalize(raw)
            guard !normalized.isEmpty else {
                scheduleSafeReset(tv)
                return
            }
            IOSClipboardHistoryStore.shared.record(normalized)
            guard IOSClipboardHistoryStore.shared.canCommitPaste(normalized) else {
                scheduleSafeReset(tv)
                return
            }
            lastPasteText = normalized
            lastPasteAt = CFAbsoluteTimeGetCurrent()
            onCommitText(normalized)
            scheduleSafeReset(tv)
        }

        func fireBackspaceDedup() {
            let now = CFAbsoluteTimeGetCurrent()
            if now - lastBackspaceAt < 0.018 {
                return
            }
            lastBackspaceAt = now
            onBackspace()
        }

        func textViewDidEndEditing(_ textView: UITextView) {
            guard !suppressEndEditingCallback, lastShouldFocus else {
                suppressEndEditingCallback = false
                return
            }
            lastShouldFocus = false
            DispatchQueue.main.async { [weak self] in
                self?.onSystemDismiss()
            }
        }

        func textView(_ textView: UITextView, shouldChangeTextIn range: NSRange, replacementText text: String) -> Bool {
            guard let tv = textView as? SentinelImeTextView else { return true }
            if textView.markedTextRange != nil {
                return true
            }
            if text == "\n" {
                // Flush any delta first, then send native VK_RETURN while keeping keyboard open!
                let current = IOSClipboardHistoryStore.normalize(
                    (tv.text ?? "").replacingOccurrences(of: SentinelImeTextView.sentinel, with: "")
                )
                syncDeltaText(current)
                onEnter()
                if tv.textInputMode?.primaryLanguage != "dictation" {
                    scheduleSafeReset(tv)
                }
                return false
            }
            if text.isEmpty && range.length > 0 {
                // Deleting sentinel directly via delegate path (some third-party iOS keyboards like WeType)
                let current = tv.text ?? ""
                if current == SentinelImeTextView.sentinel || (lastSyncedText.isEmpty && range.location == 0) {
                    fireBackspaceDedup()
                    scheduleSafeReset(tv)
                    return false
                }
            }
            return true
        }

        func textViewDidChange(_ textView: UITextView) {
            guard !resetting, let tv = textView as? SentinelImeTextView else { return }
            tv.updatePlaceholderVisibility()
            // Wait while user is composing Pinyin/Bopomofo/Kana/Voice pre-edit candidates!
            if tv.markedTextRange != nil {
                return
            }
            let raw = tv.text ?? ""
            let committed = raw.replacingOccurrences(of: SentinelImeTextView.sentinel, with: "")
            let normalized = IOSClipboardHistoryStore.normalize(committed)
            let now = CFAbsoluteTimeGetCurrent()
            if !(normalized == lastPasteText && (now - lastPasteAt) < 0.40) {
                syncDeltaText(normalized)
            }
            // Stream delta without mutating tv.text so iOS System Dictation & continuous CJK IME
            // NEVER abort after the first character! Compact only after idle pause when not dictating.
            if normalized.isEmpty && raw != SentinelImeTextView.sentinel && tv.textInputMode?.primaryLanguage != "dictation" {
                scheduleSafeReset(tv)
            } else {
                scheduleIdleCompaction(tv)
            }
        }
    }
}
