import SwiftUI
import UIKit

struct IOSShortcutTile: Identifiable, Equatable, Codable {
    let id: String
    let topLabel: String
    let subLabel: String
    let vks: [UInt32]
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

/// Compact Flat Tri-Modal Keyboard Panel (Zero Liquid Glass):
/// - Enforces `viewOnly` guard
/// - One-shot sticky modifiers (`Ctrl/Shift/Alt/Win`) by default + optional lock mode (`锁定修饰`)
/// - Shifted keycap labels (`!@#$%^&*()` & `_+{}|:"<>?~`)
/// - Clipboard paste + custom shortcut presets
struct IOSTriModalKeyboardPanel: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var store: RemoteSessionStore
    var isLandscape: Bool = false
    let onClose: () -> Void

    @State private var activeTab = 0 // 0=输入法 1=快捷键 2=电脑键盘
    @State private var imeShouldFocus = true
    @State private var dockCollapsed = false
    @State private var editingShortcuts = false
    @State private var showAddShortcut = false
    @State private var shortcuts = iosDefaultShortcuts

    @State private var lockModifiers = false
    @State private var fnPage = false
    @State private var ctrlHeld = false
    @State private var shiftHeld = false
    @State private var altHeld = false
    @State private var winHeld = false

    private func ensureControllable() -> Bool {
        if store.viewOnly {
            store.showTransientToast("当前为仅观看模式，无法发送按键")
            return false
        }
        return true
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

    var body: some View {
        Group {
            if activeTab == 0 {
                // Zero-Obstruction IME Dock:
                // Keep the Sentinel UITextView invisible (1x1) so the ENTIRE viewing viewport above the
                // system keyboard stays 100% unobstructed; dock only a slim, translucent, collapsible
                // mini action capsule tucked neatly to the right edge!
                let pillH: CGFloat = 28
                ZStack(alignment: .trailing) {
                    IOSLiveImeProxyView(
                        placeholder: "",
                        shouldFocus: imeShouldFocus,
                        fontSize: 12,
                        onCommitText: { text in
                            guard ensureControllable(), !text.isEmpty else { return }
                            bridge.sendText(text)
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
                            if activeTab == 0 && imeShouldFocus {
                                imeShouldFocus = false
                                releaseSticky()
                                onClose()
                            }
                        }
                    )
                    .frame(width: 1, height: 1)
                    .opacity(0.01)
                    .allowsHitTesting(false)

                    HStack(spacing: 4) {
                        if dockCollapsed {
                            Button {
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
                            Button {
                                guard ensureControllable() else { return }
                                if let clip = UIPasteboard.general.string, !clip.isEmpty {
                                    bridge.sendText(clip)
                                    store.showTransientToast("已粘贴剪贴板")
                                } else {
                                    bridge.sendMultiChord([0x11, 0x56])
                                }
                            } label: {
                                Image(systemName: "doc.on.clipboard")
                                    .font(.system(size: 11.5, weight: .medium))
                                    .foregroundStyle(.white)
                                    .frame(width: pillH, height: pillH)
                                    .background(Color.white.opacity(0.10), in: Circle())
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
                }
                .frame(maxWidth: .infinity, alignment: .trailing)
                .onAppear {
                    imeShouldFocus = true
                }
            } else {
                VStack(spacing: 0) {
                    // Compact Header Tabs + Close Button
                    HStack(spacing: 0) {
                        ForEach([(0, "输入法"), (1, "快捷键"), (2, "电脑键盘")], id: \.0) { idx, title in
                            let sel = activeTab == idx
                            Button {
                                releaseSticky()
                                withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                    activeTab = idx
                                }
                                if idx == 0 {
                                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { imeShouldFocus = true }
                                } else {
                                    imeShouldFocus = false
                                }
                            } label: {
                                VStack(spacing: 4) {
                                    Text(title)
                                        .font(.system(size: 12.5, weight: sel ? .semibold : .medium))
                                        .foregroundStyle(sel ? RemotePalette.primaryBlue : Color.white.opacity(0.78))
                                    Capsule()
                                        .fill(sel ? RemotePalette.primaryBlue : Color.clear)
                                        .frame(width: 28, height: 2)
                                }
                                .frame(maxWidth: .infinity)
                                .padding(.top, 6)
                            }
                            .buttonStyle(.plain)
                        }

                        Button {
                            guard ensureControllable() else { return }
                            if let clip = UIPasteboard.general.string, !clip.isEmpty {
                                bridge.sendText(clip)
                                store.showTransientToast("已粘贴手机剪贴板文本")
                            } else {
                                bridge.sendMultiChord([0x11, 0x56])
                            }
                        } label: {
                            Text("粘贴")
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 8)
                                .frame(height: 24)
                                .background(RemotePalette.cardSurfaceAlt, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .padding(.trailing, 6)

                        Button {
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
                    .frame(height: isLandscape ? 32 : 36)

                    RemoteRowDividerView()

                    if activeTab == 1 {
                        shortcutsTabBody
                    } else {
                        pcKeyboardTabBody
                    }
                }
                .padding(.bottom, isLandscape ? 4 : 6)
                .remoteFlatSurface(
                    in: RoundedRectangle(cornerRadius: 14, style: .continuous),
                    fill: RemotePalette.drawerBg.opacity(0.97)
                )
                .frame(maxWidth: isLandscape ? 680 : .infinity)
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
        return VStack(spacing: 6) {
            let row1 = Array(shortcuts.prefix(5))
            let row2 = Array(shortcuts.dropFirst(5).prefix(6))

            HStack(spacing: 5) {
                Button {
                    withAnimation { editingShortcuts.toggle() }
                } label: {
                    VStack(spacing: 2) {
                        Image(systemName: editingShortcuts ? "checkmark" : "pencil")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(RemotePalette.primaryBlue)
                        Text(editingShortcuts ? "完成" : "编辑")
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(RemotePalette.primaryBlue)
                    }
                    .frame(maxWidth: .infinity)
                    .frame(height: 44)
                    .background(RemotePalette.cardSurface, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
                .buttonStyle(.plain)

                ForEach(row1) { tile in
                    shortcutTileView(tile)
                }
            }

            HStack(spacing: 5) {
                ForEach(row2) { tile in
                    shortcutTileView(tile)
                }
                if editingShortcuts {
                    Button { showAddShortcut.toggle() } label: {
                        Text("+ 新增")
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(maxWidth: .infinity)
                            .frame(height: 44)
                            .background(RemotePalette.primaryBlue, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    .buttonStyle(.plain)

                    if shortcuts != iosDefaultShortcuts {
                        Button { shortcuts = iosDefaultShortcuts } label: {
                            Text("恢复")
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(.white)
                                .frame(maxWidth: .infinity)
                                .frame(height: 44)
                                .background(RemotePalette.cardSurfaceAlt, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    }
                }
            }

            if showAddShortcut && editingShortcuts {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(extraPresets.filter { p in !shortcuts.contains(where: { $0.id == p.id }) }) { preset in
                            Button("+ \(preset.subLabel) (\(preset.topLabel))") {
                                shortcuts.append(preset)
                            }
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 5)
                            .background(RemotePalette.cardSurfaceAlt, in: Capsule())
                        }
                    }
                }
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 8)
    }

    private func shortcutTileView(_ tile: IOSShortcutTile) -> some View {
        Button {
            if editingShortcuts {
                shortcuts.removeAll { $0.id == tile.id }
            } else {
                guard ensureControllable() else { return }
                store.triggerHapticClick()
                bridge.sendMultiChord(tile.vks)
            }
        } label: {
            ZStack(alignment: .topTrailing) {
                VStack(spacing: 1.5) {
                    Text(tile.topLabel)
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(.white)
                        .lineLimit(1)
                    Text(tile.subLabel)
                        .font(.system(size: 9))
                        .foregroundStyle(Color.white.opacity(0.72))
                        .lineLimit(1)
                }
                .frame(maxWidth: .infinity)
                .frame(height: 44)
                .background(RemotePalette.cardSurface, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .strokeBorder(editingShortcuts ? RemotePalette.dangerRed : RemotePalette.border, lineWidth: 0.7)
                }

                if editingShortcuts {
                    Image(systemName: "minus.circle.fill")
                        .font(.system(size: 11))
                        .foregroundStyle(RemotePalette.dangerRed)
                        .padding(2)
                }
            }
        }
        .buttonStyle(.plain)
    }

    private var pcKeyboardTabBody: some View {
        let numRow: [(String, UInt32)] = shiftHeld
            ? [("!", 0x31), ("@", 0x32), ("#", 0x33), ("$", 0x34), ("%", 0x35), ("^", 0x36), ("&", 0x37), ("*", 0x38), ("(", 0x39), (")", 0x30)]
            : [("1", 0x31), ("2", 0x32), ("3", 0x33), ("4", 0x34), ("5", 0x35), ("6", 0x36), ("7", 0x37), ("8", 0x38), ("9", 0x39), ("0", 0x30)]
        let symRow: [(String, UInt32)] = shiftHeld
            ? [("_", 0xBD), ("+", 0xBB), ("{", 0xDB), ("}", 0xDD), ("|", 0xDC), (":", 0xBA), ("\"", 0xDE), ("<", 0xBC), (">", 0xBE), ("?", 0xBF)]
            : [("-", 0xBD), ("=", 0xBB), ("[", 0xDB), ("]", 0xDD), ("\\", 0xDC), (";", 0xBA), ("'", 0xDE), (",", 0xBC), (".", 0xBE), ("/", 0xBF)]

        return VStack(spacing: 4) {
            HStack(spacing: 4) {
                pcCap("Esc") { tapKey(0x1B) }
                pcCap("Tab") { tapKey(0x09) }
                pcCap("Ctrl", active: ctrlHeld) { toggleMod(vk: 0x11, state: $ctrlHeld) }
                pcCap("Shift", active: shiftHeld) { toggleMod(vk: 0x10, state: $shiftHeld) }
                pcCap("Alt", active: altHeld) { toggleMod(vk: 0x12, state: $altHeld) }
                pcCap("Win", active: winHeld) { toggleMod(vk: 0x5B, state: $winHeld) }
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
                    .padding(.horizontal, 7)
                    .frame(height: 29)
                    .background(
                        lockModifiers ? RemotePalette.primaryBlue : RemotePalette.cardSurface,
                        in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                    )
                }
                .buttonStyle(.plain)
            }

            if !fnPage {
                pcRow(numRow)
                pcRow([("Q", 0x51), ("W", 0x57), ("E", 0x45), ("R", 0x52), ("T", 0x54), ("Y", 0x59), ("U", 0x55), ("I", 0x49), ("O", 0x4F), ("P", 0x50)])
                pcRow([("A", 0x41), ("S", 0x53), ("D", 0x44), ("F", 0x46), ("G", 0x47), ("H", 0x48), ("J", 0x4A), ("K", 0x4B), ("L", 0x4C), ("⌫", 0x08)])
                HStack(spacing: 4) {
                    ForEach([("Z", UInt32(0x5A)), ("X", 0x58), ("C", 0x43), ("V", 0x56), ("B", 0x42), ("N", 0x4E), ("M", 0x4D)], id: \.0) { k in
                        pcCap(k.0) { tapKey(k.1) }
                    }
                    pcCap("Space") { tapKey(0x20) }.frame(minWidth: 46)
                    pcCap("↵") { tapKey(0x0D) }.frame(minWidth: 36)
                    pcCap("Fn/符", accent: true) { fnPage = true }.frame(minWidth: 42)
                }
            } else {
                pcRow([("F1", 0x70), ("F2", 0x71), ("F3", 0x72), ("F4", 0x73), ("F5", 0x74), ("F6", 0x75), ("F7", 0x76), ("F8", 0x77), ("F9", 0x78), ("F10", 0x79), ("F11", 0x7A), ("F12", 0x7B)])
                pcRow([("Caps", 0x14), ("Ins", 0x2D), ("Del", 0x2E), ("Home", 0x24), ("End", 0x23), ("PgUp", 0x21), ("PgDn", 0x22), ("Prt", 0x2C), ("ScrLk", 0x91), ("Pause", 0x13)])
                pcRow(symRow)
                HStack(spacing: 4) {
                    pcCap(shiftHeld ? "~" : "`") { tapKey(0xC0) }
                    pcCap("←") { tapKey(0x25) }
                    pcCap("↑") { tapKey(0x26) }
                    pcCap("↓") { tapKey(0x28) }
                    pcCap("→") { tapKey(0x27) }
                    pcCap("Space") { tapKey(0x20) }.frame(minWidth: 48)
                    pcCap("↵") { tapKey(0x0D) }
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
                pcCap(item.0) { tapKey(item.1) }
            }
        }
    }

    private func pcCap(_ label: String, active: Bool = false, accent: Bool = false, action: @escaping () -> Void) -> some View {
        let fill: Color = active
            ? RemotePalette.primaryBlue
            : (accent ? RemotePalette.cardSurfaceAlt : RemotePalette.cardSurface)
        return Button(action: action) {
            Text(label)
                .font(.system(size: label.count > 3 ? 9.5 : 11.5, weight: .medium))
                .foregroundStyle(.white)
                .lineLimit(1)
                .frame(maxWidth: .infinity)
                .frame(height: 29)
                .background(fill, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .strokeBorder(active ? Color.white.opacity(0.28) : RemotePalette.border, lineWidth: 0.5)
                )
        }
        .buttonStyle(.plain)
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
    let placeholderLabel = UILabel()

    override init(frame: CGRect, textContainer: NSTextContainer?) {
        super.init(frame: frame, textContainer: textContainer)
        backgroundColor = .clear
        textColor = .white
        tintColor = UIColor.systemBlue
        autocorrectionType = .no
        autocapitalizationType = .none
        spellCheckingType = .no
        smartQuotesType = .no
        smartDashesType = .no
        smartInsertDeleteType = .no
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

    override func layoutSubviews() {
        super.layoutSubviews()
        placeholderLabel.frame = bounds.inset(by: UIEdgeInsets(top: 0, left: 2, bottom: 0, right: 2))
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
        updatePlaceholderVisibility()
    }
}

private struct IOSLiveImeProxyView: UIViewRepresentable {
    let placeholder: String
    let shouldFocus: Bool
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
        tv.resetToSentinel()
        return tv
    }

    func updateUIView(_ tv: SentinelImeTextView, context: Context) {
        let coord = context.coordinator
        coord.onCommitText = onCommitText
        coord.onBackspace = onBackspace
        coord.onEnter = onEnter
        coord.onSystemDismiss = onSystemDismiss
        tv.font = .systemFont(ofSize: fontSize)
        tv.placeholderLabel.font = .systemFont(ofSize: fontSize)
        tv.placeholderLabel.text = placeholder
        // Only auto-focus on rising edge (or first appear), NEVER fight UIKit after user
        // taps the system keyboard's own dismiss button!
        let risingEdge = shouldFocus && !coord.lastShouldFocus
        coord.lastShouldFocus = shouldFocus
        if risingEdge && !tv.isFirstResponder {
            coord.suppressEndEditingCallback = false
            DispatchQueue.main.async {
                if tv.window != nil && coord.lastShouldFocus && !tv.isFirstResponder {
                    tv.becomeFirstResponder()
                }
            }
        } else if !shouldFocus && tv.isFirstResponder {
            coord.suppressEndEditingCallback = true
            DispatchQueue.main.async {
                tv.resignFirstResponder()
            }
        }
    }

    final class Coordinator: NSObject, UITextViewDelegate {
        var onCommitText: (String) -> Void
        var onBackspace: () -> Void
        var onEnter: () -> Void
        var onSystemDismiss: () -> Void
        var lastShouldFocus = false
        var suppressEndEditingCallback = false
        private var resetting = false
        private var lastBackspaceAt: CFAbsoluteTime = 0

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
                // Flush any stray text first, then send native VK_RETURN while keeping keyboard open!
                let pending = (tv.text ?? "").replacingOccurrences(of: SentinelImeTextView.sentinel, with: "")
                if !pending.isEmpty {
                    onCommitText(pending)
                    resetting = true
                    tv.resetToSentinel()
                    resetting = false
                }
                onEnter()
                return false
            }
            if text.isEmpty && range.length > 0 {
                // Deleting sentinel directly via delegate path (some third-party iOS keyboards like WeType)
                let current = tv.text ?? ""
                if current == SentinelImeTextView.sentinel || range.location == 0 {
                    fireBackspaceDedup()
                    resetting = true
                    tv.resetToSentinel()
                    resetting = false
                    return false
                }
            }
            return true
        }

        func textViewDidChange(_ textView: UITextView) {
            guard !resetting, let tv = textView as? SentinelImeTextView else { return }
            tv.updatePlaceholderVisibility()
            // Wait while user is composing Pinyin/Bopomofo/Kana candidates!
            if tv.markedTextRange != nil {
                return
            }
            let raw = tv.text ?? ""
            let committed = raw.replacingOccurrences(of: SentinelImeTextView.sentinel, with: "")
            if !committed.isEmpty {
                let parts = committed.split(separator: "\n", omittingEmptySubsequences: false)
                for (idx, part) in parts.enumerated() {
                    if !part.isEmpty {
                        onCommitText(String(part))
                    }
                    if idx + 1 < parts.count {
                        onEnter()
                    }
                }
            }
            resetting = true
            tv.resetToSentinel()
            resetting = false
        }
    }
}
