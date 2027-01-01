import AppKit
import Carbon.HIToolbox
import CryptoKit
import Darwin
import XCTest
@testable import Qlink

/// Milestone 6（M6）macOS 全量核心能力黑盒/单元回归测试套件。
/// 覆盖：
/// 1. `MacKeyCodeMap` 双向键码映射（含 Mac/Win 修饰键模式、F1–F20、方向键、控制键与无冲突校验）
/// 2. `MacViewerUiConfig` 移植准确性（4 预设、30 工具项、normalize、4 形态布局、UserDefaults 持久化、6 档画质/帧率与 4 剪贴板模式）
/// 3. `MacAccountStore`（客户端锁屏 PIN）& `HubAccountClient`（PoW / ControlSessionResult / AccountSession）& `MacPrivacyWallpaperPreset`（14 壁纸）
/// 4. `MacSystemServices` & `QlinkBridge` FFI 边界（本机 MAC、代理设空、已安装应用扫描、硬件快照、Keychain 临时凭据生命周期）
/// 5. `Qlink.app` 宿主 Bundle 元信息、隐私权限描述键与 RGBA 图标通道断言
final class QlinkMacFeatureTests: XCTestCase {

    func testMacThemeResolutionInLightAndDarkSystemAppearance() {
        for systemIsDark in [false, true] {
            XCTAssertFalse(QThemeMode.light.resolvesDark(systemIsDark: systemIsDark))
            XCTAssertTrue(QThemeMode.dark.resolvesDark(systemIsDark: systemIsDark))
            XCTAssertEqual(QThemeMode.system.resolvesDark(systemIsDark: systemIsDark), systemIsDark)
        }
    }

    // MARK: - 1. MacKeyCodeMap 双向键码映射测试

    func testKeyCodeMapLettersAndDigitsRoundTrip() {
        let letterPairs: [(Int, UInt32)] = [
            (kVK_ANSI_A, 0x41), (kVK_ANSI_B, 0x42), (kVK_ANSI_C, 0x43), (kVK_ANSI_D, 0x44),
            (kVK_ANSI_E, 0x45), (kVK_ANSI_F, 0x46), (kVK_ANSI_G, 0x47), (kVK_ANSI_H, 0x48),
            (kVK_ANSI_I, 0x49), (kVK_ANSI_J, 0x4A), (kVK_ANSI_K, 0x4B), (kVK_ANSI_L, 0x4C),
            (kVK_ANSI_M, 0x4D), (kVK_ANSI_N, 0x4E), (kVK_ANSI_O, 0x4F), (kVK_ANSI_P, 0x50),
            (kVK_ANSI_Q, 0x51), (kVK_ANSI_R, 0x52), (kVK_ANSI_S, 0x53), (kVK_ANSI_T, 0x54),
            (kVK_ANSI_U, 0x55), (kVK_ANSI_V, 0x56), (kVK_ANSI_W, 0x57), (kVK_ANSI_X, 0x58),
            (kVK_ANSI_Y, 0x59), (kVK_ANSI_Z, 0x5A),
        ]
        for (macKey, expectedVK) in letterPairs {
            let vk = MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(macKey), mapCommandToCtrl: true)
            XCTAssertEqual(vk, expectedVK, "Mac letter key \(macKey) 映射 VK 错误")
            let roundTrip = MacKeyCodeMap.macKeyCode(fromWindowsVK: vk, mapCtrlToCommand: false)
            XCTAssertEqual(roundTrip, CGKeyCode(macKey), "VK 0x\(String(vk, radix: 16)) 往返映射不一致")
        }

        let digitPairs: [(Int, UInt32)] = [
            (kVK_ANSI_0, 0x30), (kVK_ANSI_1, 0x31), (kVK_ANSI_2, 0x32), (kVK_ANSI_3, 0x33),
            (kVK_ANSI_4, 0x34), (kVK_ANSI_5, 0x35), (kVK_ANSI_6, 0x36), (kVK_ANSI_7, 0x37),
            (kVK_ANSI_8, 0x38), (kVK_ANSI_9, 0x39),
        ]
        for (macKey, expectedVK) in digitPairs {
            let vk = MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(macKey), mapCommandToCtrl: false)
            XCTAssertEqual(vk, expectedVK, "Mac digit key \(macKey) 映射 VK 错误")
            XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: vk), CGKeyCode(macKey))
        }
    }

    func testKeyCodeMapFunctionKeysF1ToF20RoundTrip() {
        let fKeyPairs: [(Int, UInt32)] = [
            (kVK_F1, 0x70), (kVK_F2, 0x71), (kVK_F3, 0x72), (kVK_F4, 0x73),
            (kVK_F5, 0x74), (kVK_F6, 0x75), (kVK_F7, 0x76), (kVK_F8, 0x77),
            (kVK_F9, 0x78), (kVK_F10, 0x79), (kVK_F11, 0x7A), (kVK_F12, 0x7B),
            (kVK_F13, 0x7C), (kVK_F14, 0x7D), (kVK_F15, 0x7E), (kVK_F16, 0x7F),
            (kVK_F17, 0x80), (kVK_F18, 0x81), (kVK_F19, 0x82), (kVK_F20, 0x83),
        ]
        var seenVKs = Set<UInt32>()
        for (macKey, expectedVK) in fKeyPairs {
            let vk = MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(macKey), mapCommandToCtrl: true)
            XCTAssertEqual(vk, expectedVK)
            XCTAssertTrue(seenVKs.insert(vk).inserted, "F1-F20 存在 VK 冲突: \(vk)")
            XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: vk), CGKeyCode(macKey))
        }
        XCTAssertEqual(seenVKs.count, 20)
    }

    func testKeyCodeMapNavigationControlAndModifiersModes() {
        let navAndControl: [(Int, UInt32)] = [
            (kVK_Return, 0x0D),
            (kVK_Tab, 0x09),
            (kVK_Space, 0x20),
            (kVK_Delete, 0x08),        // macOS Backspace
            (kVK_ForwardDelete, 0x2E), // VK_DELETE
            (kVK_Escape, 0x1B),
            (kVK_LeftArrow, 0x25),
            (kVK_UpArrow, 0x26),
            (kVK_RightArrow, 0x27),
            (kVK_DownArrow, 0x28),
            (kVK_Home, 0x24),
            (kVK_End, 0x23),
            (kVK_PageUp, 0x21),
            (kVK_PageDown, 0x22),
            (kVK_Help, 0x2D),
        ]
        for (macKey, expectedVK) in navAndControl {
            let vk = MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(macKey), mapCommandToCtrl: true)
            XCTAssertEqual(vk, expectedVK)
            XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: vk), CGKeyCode(macKey))
        }

        // Mac 模式（Cmd -> Ctrl）与 Win 模式（Cmd -> Win）映射
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_Command), mapCommandToCtrl: true), 0xA2)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_RightCommand), mapCommandToCtrl: true), 0xA3)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_Command), mapCommandToCtrl: false), 0x5B)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_RightCommand), mapCommandToCtrl: false), 0x5C)

        // Ctrl / Shift / Alt 映射及反向 Mac/Win 模式切换
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_Shift), mapCommandToCtrl: true), 0xA0)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_RightShift), mapCommandToCtrl: true), 0xA1)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_Control), mapCommandToCtrl: true), 0xA2)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_RightControl), mapCommandToCtrl: true), 0xA3)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_Option), mapCommandToCtrl: true), 0xA4)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_RightOption), mapCommandToCtrl: true), 0xA5)

        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0xA2, mapCtrlToCommand: false), CGKeyCode(kVK_Control))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0xA2, mapCtrlToCommand: true), CGKeyCode(kVK_Command))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0xA3, mapCtrlToCommand: false), CGKeyCode(kVK_RightControl))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0xA3, mapCtrlToCommand: true), CGKeyCode(kVK_RightCommand))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0x5B, mapCtrlToCommand: false), CGKeyCode(kVK_Command))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0x5C, mapCtrlToCommand: false), CGKeyCode(kVK_RightCommand))

        // 修饰键标志位判定
        XCTAssertEqual(MacKeyCodeMap.modifierFlag(forWindowsVK: 0xA0), .maskShift)
        XCTAssertEqual(MacKeyCodeMap.modifierFlag(forWindowsVK: 0xA2, mapCtrlToCommand: false), .maskControl)
        XCTAssertEqual(MacKeyCodeMap.modifierFlag(forWindowsVK: 0xA2, mapCtrlToCommand: true), .maskCommand)
        XCTAssertEqual(MacKeyCodeMap.modifierFlag(forWindowsVK: 0xA4), .maskAlternate)
        XCTAssertEqual(MacKeyCodeMap.modifierFlag(forWindowsVK: 0x5B), .maskCommand)
        XCTAssertTrue(MacKeyCodeMap.isModifierVK(0xA2))
        XCTAssertFalse(MacKeyCodeMap.isModifierVK(0x41))

        // 未知键返回 0 / nil
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: 0xFFFF, mapCommandToCtrl: true), 0)
        XCTAssertNil(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0xFFFF))
    }

    func testKeyCodeMapPrimaryKeysHaveNoConflictsInWinDirectMode() {
        // 校验全部核心主键（不含主动复用 VK 的 KeypadEnter/KeypadEquals 与修饰键合流）无碰撞
        let distinctMacKeys: [Int] = [
            kVK_ANSI_A, kVK_ANSI_B, kVK_ANSI_C, kVK_ANSI_D, kVK_ANSI_E, kVK_ANSI_F,
            kVK_ANSI_G, kVK_ANSI_H, kVK_ANSI_I, kVK_ANSI_J, kVK_ANSI_K, kVK_ANSI_L,
            kVK_ANSI_M, kVK_ANSI_N, kVK_ANSI_O, kVK_ANSI_P, kVK_ANSI_Q, kVK_ANSI_R,
            kVK_ANSI_S, kVK_ANSI_T, kVK_ANSI_U, kVK_ANSI_V, kVK_ANSI_W, kVK_ANSI_X,
            kVK_ANSI_Y, kVK_ANSI_Z,
            kVK_ANSI_0, kVK_ANSI_1, kVK_ANSI_2, kVK_ANSI_3, kVK_ANSI_4,
            kVK_ANSI_5, kVK_ANSI_6, kVK_ANSI_7, kVK_ANSI_8, kVK_ANSI_9,
            kVK_ANSI_Minus, kVK_ANSI_Equal, kVK_ANSI_LeftBracket, kVK_ANSI_RightBracket,
            kVK_ANSI_Backslash, kVK_ANSI_Semicolon, kVK_ANSI_Quote, kVK_ANSI_Comma,
            kVK_ANSI_Period, kVK_ANSI_Slash, kVK_ANSI_Grave, kVK_ISO_Section,
            kVK_Return, kVK_Tab, kVK_Space, kVK_Delete, kVK_ForwardDelete, kVK_Escape,
            kVK_LeftArrow, kVK_UpArrow, kVK_RightArrow, kVK_DownArrow,
            kVK_Home, kVK_End, kVK_PageUp, kVK_PageDown, kVK_Help,
            kVK_F1, kVK_F2, kVK_F3, kVK_F4, kVK_F5, kVK_F6, kVK_F7, kVK_F8, kVK_F9, kVK_F10,
            kVK_F11, kVK_F12, kVK_F13, kVK_F14, kVK_F15, kVK_F16, kVK_F17, kVK_F18, kVK_F19, kVK_F20,
            kVK_Shift, kVK_RightShift, kVK_Control, kVK_RightControl, kVK_Option, kVK_RightOption,
            kVK_Command, kVK_RightCommand, kVK_CapsLock,
            kVK_ANSI_Keypad0, kVK_ANSI_Keypad1, kVK_ANSI_Keypad2, kVK_ANSI_Keypad3,
            kVK_ANSI_Keypad4, kVK_ANSI_Keypad5, kVK_ANSI_Keypad6, kVK_ANSI_Keypad7,
            kVK_ANSI_Keypad8, kVK_ANSI_Keypad9, kVK_ANSI_KeypadMultiply, kVK_ANSI_KeypadPlus,
            kVK_ANSI_KeypadMinus, kVK_ANSI_KeypadDecimal, kVK_ANSI_KeypadDivide, kVK_ANSI_KeypadClear,
        ]
        var vkToMac: [UInt32: Int] = [:]
        for macKey in distinctMacKeys {
            let vk = MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(macKey), mapCommandToCtrl: false)
            XCTAssertNotEqual(vk, 0, "Mac keyCode \(macKey) 不应映射为 0")
            if let existing = vkToMac[vk] {
                XCTFail("VK 0x\(String(vk, radix: 16)) 存在映射冲突: \(existing) vs \(macKey)")
            }
            vkToMac[vk] = macKey
        }
    }

    // MARK: - 2. MacViewerUiConfig 移植准确性测试

    func testViewerUiConfigToolbarCompletenessAndFourPresets() {
        XCTAssertEqual(MacToolbarItemId.all.count, 30)
        XCTAssertEqual(MacToolbarItemId.allCases.count, 30)
        XCTAssertEqual(Set(MacToolbarItemId.all).count, 30)
        XCTAssertEqual(Set(MacToolbarItemId.all), Set(MacToolbarItemId.allCases))

        for item in MacToolbarItemId.all {
            XCTAssertFalse(item.label.isEmpty, "\(item.rawValue) 缺少 label")
            XCTAssertFalse(item.shortLabel.isEmpty, "\(item.rawValue) 缺少 shortLabel")
            XCTAssertFalse(item.sfSymbol.isEmpty, "\(item.rawValue) 缺少 sfSymbol")
        }

        XCTAssertEqual(MacBarPreset.allCases.count, 4)
        var config = MacViewerUiConfig.default
        for preset in MacBarPreset.allCases {
            config.applyPreset(preset)
            XCTAssertEqual(config.items.count, 30, "预设 \(preset.rawValue) 应保留完整 30 个工具项")
            XCTAssertEqual(Set(config.items.map(\.id)).count, 30)
            XCTAssertEqual(config.activePreset(), preset)
            XCTAssertEqual(config.enabledItems, MacViewerUiConfig.enabledOrder(for: preset))
        }
    }

    func testViewerUiConfigNormalizeLayoutChoiceAndPersistence() throws {
        let suiteName = "io.qlink.macos.tests.uiconfig.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        // 测试去重、缺失回填（含 v1 -> v2 自动补开 .pin）和比例裁剪
        var broken = MacViewerUiConfig(
            version: 1,
            mode: .sideRail,
            topbarAlign: .left,
            customXRatio: -2.0,
            customYRatio: 5.0,
            sideEdge: .left,
            railYRatio: 0.01,
            ballYRatio: 0.99,
            pinned: false,
            desktopNetHud: true,
            items: [
                MacToolbarItemEntry(id: .displays, enabled: true),
                MacToolbarItemEntry(id: .displays, enabled: false), // 重复项应被去重
                MacToolbarItemEntry(id: .quality, enabled: true),
            ]
        )
        broken.normalize()
        XCTAssertEqual(broken.version, 2)
        XCTAssertEqual(broken.items.count, 30)
        XCTAssertEqual(broken.items.filter { $0.id == .displays }.count, 1)
        XCTAssertTrue(broken.items.first(where: { $0.id == .displays })?.enabled == true)
        XCTAssertEqual(broken.customXRatio, 0.02, accuracy: 0.0001)
        XCTAssertEqual(broken.customYRatio, 0.94, accuracy: 0.0001)
        XCTAssertEqual(broken.railYRatio, 0.12, accuracy: 0.0001)
        XCTAssertEqual(broken.ballYRatio, 0.90, accuracy: 0.0001)

        // 4 形态布局切换
        XCTAssertEqual(MacBarLayoutChoice.allCases.map(\.label), ["顶部横条", "左侧栏", "右侧栏", "悬浮球"])
        broken.layoutChoice = .topBar
        XCTAssertEqual(broken.mode, .topBar)
        XCTAssertEqual(broken.layoutChoice, .topBar)

        broken.layoutChoice = .leftRail
        XCTAssertEqual(broken.mode, .sideRail)
        XCTAssertEqual(broken.sideEdge, .left)
        XCTAssertEqual(broken.layoutChoice, .leftRail)

        broken.layoutChoice = .rightRail
        XCTAssertEqual(broken.mode, .sideRail)
        XCTAssertEqual(broken.sideEdge, .right)
        XCTAssertEqual(broken.layoutChoice, .rightRail)

        broken.layoutChoice = .floatingBall
        XCTAssertEqual(broken.mode, .floatingBall)
        XCTAssertEqual(broken.layoutChoice, .floatingBall)

        // UserDefaults JSON 编解码往返与恢复默认
        broken.applyPreset(.gaming)
        broken.desktopNetHud = true
        broken.save(to: defaults)

        let reloaded = MacViewerUiConfig.load(from: defaults)
        XCTAssertEqual(reloaded, broken)
        XCTAssertEqual(reloaded.activePreset(), .gaming)

        var resetConfig = reloaded
        resetConfig.resetToDefaults()
        XCTAssertEqual(resetConfig, MacViewerUiConfig.default)

        MacViewerUiConfig.resetStored(in: defaults)
        XCTAssertEqual(MacViewerUiConfig.load(from: defaults), MacViewerUiConfig.default)
    }

    func testViewerUiTiersAndClipboardModes() {
        // 6 档画质
        XCTAssertEqual(MacQualityTier.allCases.count, 6)
        XCTAssertEqual(
            MacQualityTier.allCases.map { "\($0.title) \($0.subtitle)" },
            ["自动 智能", "流畅 6M", "高清 14M", "超清 24M", "原画 40M", "4K 60M"]
        )
        XCTAssertEqual(MacQualityTier.ultra4k.bitrateKbps, 60_000)
        XCTAssertEqual(MacQualityTier.smooth.defaultScalePct, 75)
        XCTAssertEqual(MacQualityTier.fromPresetName("4K"), .ultra4k)

        // 6 档帧率
        XCTAssertEqual(MacFpsTier.allCases.count, 6)
        XCTAssertEqual(MacFpsTier.allCases.map(\.label), ["30", "60", "90", "120", "144", "无限制"])

        // 4 种剪贴板模式
        XCTAssertEqual(MacClipboardSyncMode.allCases.count, 4)
        XCTAssertEqual(
            MacClipboardSyncMode.allCases.map(\.rawValue),
            ["bidirectional", "send_only", "receive_only", "disabled"]
        )

        // 7 个控制中心 Tab
        XCTAssertEqual(MacHubTab.allCases.count, 7)
        XCTAssertEqual(MacHubTab.allCases.map(\.label), ["快捷", "画质", "屏幕", "安全", "工具", "网络", "布局"])
    }

    // MARK: - 3. MacAccountStore & HubAccountClient & MacPrivacyWallpaperPreset 测试

    @MainActor
    func testAccountStoreClientLockPinLifecycle() {
        let ud = UserDefaults.standard
        let lockEnabledKey = "qlink.mac.clientLockEnabled"
        let lockPinHashKey = "qlink.mac.clientLockPinHash"
        let prevEnabled = ud.object(forKey: lockEnabledKey)
        let prevHash = ud.object(forKey: lockPinHashKey)
        defer {
            if let prevEnabled { ud.set(prevEnabled, forKey: lockEnabledKey) } else { ud.removeObject(forKey: lockEnabledKey) }
            if let prevHash { ud.set(prevHash, forKey: lockPinHashKey) } else { ud.removeObject(forKey: lockPinHashKey) }
        }

        ud.removeObject(forKey: lockEnabledKey)
        ud.removeObject(forKey: lockPinHashKey)

        let store = MacAccountStore()
        XCTAssertFalse(store.clientLockEnabled)
        XCTAssertFalse(store.isClientLocked)

        // 长度边界校验与不一致拒绝
        let tooShort = store.setClientLockPin(currentPin: "", newPin: "123", confirmPin: "123")
        XCTAssertFalse(tooShort.ok)
        let tooLong = store.setClientLockPin(currentPin: "", newPin: "123456789", confirmPin: "123456789")
        XCTAssertFalse(tooLong.ok)
        let mismatch = store.setClientLockPin(currentPin: "", newPin: "2580", confirmPin: "0852")
        XCTAssertFalse(mismatch.ok)

        // 设置 6 位合法 PIN（并测试 4 位与 8 位格式函数）
        XCTAssertTrue(qValidateClientPinFormat("1234").ok)
        XCTAssertTrue(qValidateClientPinFormat("12345678").ok)
        let setRes = store.setClientLockPin(currentPin: "", newPin: "246810", confirmPin: "246810")
        XCTAssertTrue(setRes.ok, setRes.error ?? "")
        XCTAssertTrue(store.clientLockEnabled)
        XCTAssertFalse(store.clientLockPinHash.isEmpty)

        // 锁定 -> 错误 PIN 拒绝 -> 正确 PIN 解锁
        store.lockClientNow()
        XCTAssertTrue(store.isClientLocked)
        XCTAssertFalse(store.verifyAndUnlockClient(pin: "000000"))
        XCTAssertTrue(store.isClientLocked)
        XCTAssertTrue(store.verifyAndUnlockClient(pin: "246810"))
        XCTAssertFalse(store.isClientLocked)

        // 错误 PIN 禁止关闭锁屏，正确 PIN 成功关闭
        let disableWrong = store.disableClientLock(currentPin: "999999")
        XCTAssertFalse(disableWrong.ok)
        XCTAssertTrue(store.clientLockEnabled)

        let disableOk = store.disableClientLock(currentPin: "246810")
        XCTAssertTrue(disableOk.ok)
        XCTAssertFalse(store.clientLockEnabled)
        XCTAssertFalse(store.isClientLocked)
    }

    func testPrivacyWallpaperPresetsAndResolution() {
        let presets = MacPrivacyWallpaperPreset.allPresets
        XCTAssertEqual(presets.count, 14)

        let imagePresets = presets.dropLast()
        XCTAssertEqual(imagePresets.count, 13)
        for preset in imagePresets {
            let assetName = try? XCTUnwrap(preset.assetName)
            XCTAssertNotNil(assetName)
            if let assetName {
                let image = NSImage(named: assetName)
                XCTAssertNotNil(image, "隐私壁纸资源缺失: \(assetName)")
                XCTAssertGreaterThan(image?.size.width ?? 0, 0)
                XCTAssertGreaterThan(image?.size.height ?? 0, 0)
            }
        }

        let solidBlack = presets.last
        XCTAssertEqual(solidBlack?.id, "solid_black")
        XCTAssertTrue(solidBlack?.isSolidBlack == true)
        XCTAssertNil(solidBlack?.assetName)

        // 兼容 Windows "00_..." ~ "12_..."、无前缀名称与 "solid_black" 解析
        let expectedPairs: [(String, String)] = [
            ("00_tech_grid", "tech_grid"),
            ("01_pixel_city.jpg", "pixel_city"),
            ("02_oled_black", "oled_black"),
            ("03_cyber_rain", "cyber_rain"),
            ("04_crt_green", "crt_green"),
            ("05_deep_space", "deep_space"),
            ("06_rainy_window", "rainy_window"),
            ("07_aurora_forest", "aurora_forest"),
            ("08_retro_handheld", "retro_handheld"),
            ("09_synthwave", "synthwave"),
            ("10_ink_zen", "ink_zen"),
            ("11_warm_study", "warm_study"),
            ("12_ceramic_day", "ceramic_day"),
            ("tech_grid", "tech_grid"),
            ("ceramic_day", "ceramic_day"),
            ("solid_black", "solid_black"),
            ("13_solid_black", "solid_black"),
            ("black", "solid_black"),
        ]
        for (raw, expectedId) in expectedPairs {
            XCTAssertEqual(MacPrivacyWallpaperPreset.resolve(raw).id, expectedId, "解析 \(raw) 失败")
        }
        XCTAssertEqual(MacPrivacyWallpaperPreset.resolve(nil).id, "tech_grid")
    }

    func testHubAccountClientPowAndModelsDecoding() throws {
        // 1. PoW 求解前导零验证（8 bit & 12 bit）
        for bits in [8, 12] {
            let challenge = PowChallenge(
                challenge_id: "pow-\(bits)",
                prefix: "qlink-feature-pow-\(bits)",
                difficulty: bits,
                expires_at: 4_102_444_800,
                sig: "sig-\(bits)"
            )
            let nonce = try HubAccountClient.solvePowChallenge(challenge)
            let digest = SHA256.hash(data: Data("\(challenge.prefix):\(nonce)".utf8))
            let zeroBits = leadingZeroBits(digest)
            XCTAssertGreaterThanOrEqual(zeroBits, bits, "PoW 难度 \(bits) 求解结果前导零不足")
        }

        // 2. ControlSessionResult（含 nudges[]）JSON 解码
        let controlJson = """
        {
          "ok": true,
          "in_control": true,
          "busy": false,
          "controlled_by_id": "QL-CTRL-001",
          "controlled_by_name": "MacBook Pro",
          "active_target_id": "QL-WIN-001",
          "chaining_blocked": false,
          "nudges": [
            {
              "id": "nudge-100",
              "from_device_id": "QL-REQ-002",
              "from_name": "Windows 工作站",
              "created_at_ms": 1765949900000,
              "message": "需要使用这台电脑"
            }
          ]
        }
        """
        let controlResult = try JSONDecoder().decode(
            HubAccountClient.ControlSessionResult.self,
            from: Data(controlJson.utf8)
        )
        XCTAssertEqual(controlResult.ok, true)
        XCTAssertEqual(controlResult.in_control, true)
        XCTAssertEqual(controlResult.controlled_by_id, "QL-CTRL-001")
        XCTAssertEqual(controlResult.nudges?.count, 1)
        XCTAssertEqual(controlResult.nudges?.first?.id, "nudge-100")
        XCTAssertEqual(controlResult.nudges?.first?.from_name, "Windows 工作站")
        XCTAssertEqual(controlResult.nudges?.first?.message, "需要使用这台电脑")

        // 3. AccountSession JSON 解码
        let sessionJson = """
        {
          "sid": "sess_abc_123",
          "created_at_ms": 1765940000000,
          "exp_secs": 604800
        }
        """
        let session = try JSONDecoder().decode(AccountSession.self, from: Data(sessionJson.utf8))
        XCTAssertEqual(session.sid, "sess_abc_123")
        XCTAssertEqual(session.id, "sess_abc_123")
        XCTAssertEqual(session.created_at_ms, 1_765_940_000_000)
        XCTAssertEqual(session.exp_secs, 604_800)

        // 4. URL 规范化回归
        XCTAssertEqual(HubAccountClient.normalizeHttp("wss://example.com/ws"), "https://example.com")
        XCTAssertEqual(HubAccountClient.httpToWs("https://example.com/"), "wss://example.com/ws")
    }

    // MARK: - 4. MacSystemServices & QlinkBridge FFI 边界测试

    func testBridgeMacInterfacesProxyAndSystemServices() {
        // 本机网卡与 MAC 枚举 FFI
        let nics = QlinkBridge.getLocalMacAddresses()
        for nic in nics {
            XCTAssertFalse(nic.name.isEmpty)
            XCTAssertFalse(nic.mac.isEmpty)
        }

        // 代理环境变量 FFI 设置与清空（不崩溃且支持空字符串/nil）
        QlinkBridge.setProxyUrl("http://127.0.0.1:7890")
        QlinkBridge.setProxyUrl("")
        QlinkBridge.setProxyUrl(nil)

        // 扫描已安装应用（limit: 20）
        let apps = MacSystemServices.shared.scanInstalledApps(limit: 20)
        XCTAssertLessThanOrEqual(apps.count, 20)
        XCTAssertGreaterThan(apps.count, 0, "macOS 应能扫描到系统应用")
        for app in apps {
            XCTAssertFalse(app.name.isEmpty)
            XCTAssertTrue(app.target.hasSuffix(".app"))
        }

        // 采集本机硬件快照
        let snapshot = MacSystemServices.shared.collectHardwareSnapshot()
        XCTAssertFalse(snapshot.cpu.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        XCTAssertFalse(snapshot.gpu.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        XCTAssertFalse(snapshot.osVersion.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        XCTAssertFalse(snapshot.screen.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        XCTAssertGreaterThanOrEqual(snapshot.cpuCores, 1)
        XCTAssertGreaterThanOrEqual(snapshot.ramGb, 1)

        let dict = snapshot.toDictionary()
        XCTAssertEqual(dict["cpu"] as? String, snapshot.cpu)
        XCTAssertEqual(dict["gpu"] as? String, snapshot.gpu)
        XCTAssertEqual(dict["ram_gb"] as? Int, snapshot.ramGb)
    }

    func testSystemServicesKeychainUnlockCredentialRoundTrip() throws {
        let testDeviceId = "QL-TEST-UNIT-\(UUID().uuidString)"
        let services = MacSystemServices.shared
        defer {
            _ = services.deleteUnlockCredential(deviceId: testDeviceId)
        }

        XCTAssertFalse(services.hasUnlockCredential(deviceId: testDeviceId))

        let saved = services.saveUnlockCredential(
            deviceId: testDeviceId,
            username: "qlink_unit_user",
            password: "UnitTest#Password!2026"
        )
        try XCTSkipUnless(saved, "当前测试宿主 Keychain 写入不可用时跳过")

        XCTAssertTrue(services.hasUnlockCredential(deviceId: testDeviceId))
        let loaded = try XCTUnwrap(services.loadUnlockCredential(deviceId: testDeviceId))
        XCTAssertEqual(loaded.deviceId, testDeviceId)
        XCTAssertEqual(loaded.username, "qlink_unit_user")
        XCTAssertEqual(loaded.password, "UnitTest#Password!2026")

        XCTAssertTrue(services.deleteUnlockCredential(deviceId: testDeviceId))
        XCTAssertFalse(services.hasUnlockCredential(deviceId: testDeviceId))
        XCTAssertNil(services.loadUnlockCredential(deviceId: testDeviceId))
    }

    // MARK: - 5. 构建产物 Info.plist 与图标资源程序化断言

    func testHostBundleMetadataPermissionsAndAppIconAlpha() throws {
        let bundle = Bundle.main
        // 确认在 Qlink.app 宿主环境下运行
        try XCTSkipUnless(bundle.bundleIdentifier == "io.qlink.macos", "未在 io.qlink.macos 宿主下运行")

        XCTAssertEqual(bundle.bundleIdentifier, "io.qlink.macos")
        XCTAssertEqual(bundle.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String, "Qlink")
        XCTAssertEqual(bundle.object(forInfoDictionaryKey: "CFBundleName") as? String, "Qlink")

        let requiredUsageKeys = [
            "NSScreenCaptureUsageDescription",
            "NSMicrophoneUsageDescription",
            "NSLocalNetworkUsageDescription",
            "NSAppleEventsUsageDescription",
        ]
        for key in requiredUsageKeys {
            let value = bundle.object(forInfoDictionaryKey: key) as? String
            XCTAssertFalse((value ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, "缺少 Info.plist 权限键: \(key)")
        }

        // 校验品牌图资源存在（Asset Catalog 中名称为 "QlinkLogo"，含浅/深外观变体）
        XCTAssertNotNil(NSImage(named: "QlinkLogo"))

        // 校验 AppIcon.icns 存在且包含透明边距（RGBA Alpha 通道，防止白底满幅方块回归）
        let icnsUrl = try XCTUnwrap(bundle.url(forResource: "AppIcon", withExtension: "icns"), "Qlink.app 缺少 AppIcon.icns")
        let iconImage = try XCTUnwrap(NSImage(contentsOf: icnsUrl), "无法加载 AppIcon.icns")
        let bitmap = iconImage.representations
            .compactMap { $0 as? NSBitmapImageRep }
            .max { $0.pixelsWide < $1.pixelsWide }
        let rep = try XCTUnwrap(bitmap, "AppIcon.icns 中未找到位图表示")
        XCTAssertTrue(rep.hasAlpha, "AppIcon 必须包含 Alpha 透明通道")
        let cornerColor = rep.colorAt(x: 0, y: 0)
        XCTAssertLessThan(cornerColor?.alphaComponent ?? 1.0, 0.05, "AppIcon 四角应保持透明留白而非不透明底色")
    }

    // MARK: - 6. Challenger 经验性边界与回归测试

    func testKeyCodeMapAllModifiersAndSpecialKeys() {
        // 媒体键与小键盘特殊键映射
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_Mute), mapCommandToCtrl: true), 0xAD)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_VolumeDown), mapCommandToCtrl: true), 0xAE)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_VolumeUp), mapCommandToCtrl: true), 0xAF)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_ISO_Section), mapCommandToCtrl: false), 0xE2)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_ANSI_KeypadEnter), mapCommandToCtrl: false), 0x0D)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_ANSI_KeypadEquals), mapCommandToCtrl: false), 0xBB)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_ANSI_KeypadClear), mapCommandToCtrl: false), 0x90)
        XCTAssertEqual(MacKeyCodeMap.windowsVK(fromMacKeyCode: UInt16(kVK_CapsLock), mapCommandToCtrl: false), 0x14)

        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0xAD), CGKeyCode(kVK_Mute))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0xAE), CGKeyCode(kVK_VolumeDown))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0xAF), CGKeyCode(kVK_VolumeUp))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0xE2), CGKeyCode(kVK_ISO_Section))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0x6C), CGKeyCode(kVK_ANSI_KeypadEnter))
        XCTAssertEqual(MacKeyCodeMap.macKeyCode(fromWindowsVK: 0x14), CGKeyCode(kVK_CapsLock))
        XCTAssertEqual(MacKeyCodeMap.modifierFlag(forWindowsVK: 0x14), .maskAlphaShift)
    }

    func testViewerUiConfigCorruptedJsonFallbackAndExtremeNumericNormalize() throws {
        let suiteName = "io.qlink.macos.tests.uiconfig.corrupt.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        // 1. 损坏 JSON / 非法枚举 / 空 JSON 对象均应安全回退为默认配置
        for badJson in ["", "{not-json", "{}", "{\"mode\":\"non_existent_mode\"}", "[]"] {
            defaults.set(Data(badJson.utf8), forKey: MacViewerUiConfig.storageKey)
            let loaded = MacViewerUiConfig.load(from: defaults)
            XCTAssertEqual(loaded, MacViewerUiConfig.default, "损坏 JSON '\(badJson)' 未正确回退默认配置")
        }

        // 2. 极端浮点（NaN / +/-Infinity / 越界值）归一化保护
        var extreme = MacViewerUiConfig(
            version: 2,
            mode: .topBar,
            topbarAlign: .custom,
            customXRatio: .nan,
            customYRatio: .infinity,
            sideEdge: .left,
            railYRatio: -.infinity,
            ballYRatio: 999.0,
            pinned: true,
            desktopNetHud: false,
            items: []
        )
        extreme.normalize()
        XCTAssertTrue(extreme.customXRatio.isFinite && extreme.customXRatio >= 0.02 && extreme.customXRatio <= 0.98)
        XCTAssertTrue(extreme.customYRatio.isFinite && extreme.customYRatio >= 0.0 && extreme.customYRatio <= 0.94)
        XCTAssertTrue(extreme.railYRatio.isFinite && extreme.railYRatio >= 0.12 && extreme.railYRatio <= 0.88)
        XCTAssertTrue(extreme.ballYRatio.isFinite && extreme.ballYRatio >= 0.10 && extreme.ballYRatio <= 0.90)
        XCTAssertEqual(extreme.items.count, 30)
    }

    func testPrivacyWallpaperResolveVariantsAndEdgeCases() {
        XCTAssertEqual(MacPrivacyWallpaperPreset.resolve("").id, "tech_grid")
        XCTAssertEqual(MacPrivacyWallpaperPreset.resolve("   \n\t  ").id, "tech_grid")
        XCTAssertEqual(MacPrivacyWallpaperPreset.resolve("02-OLED-BLACK.JPG").id, "oled_black")
        XCTAssertEqual(MacPrivacyWallpaperPreset.resolve("03_Cyber_Rain.png").id, "cyber_rain")
        // 路径前缀与 .jpeg 扩展名变体亦应准确解析而非误回退至默认壁纸
        XCTAssertEqual(MacPrivacyWallpaperPreset.resolve("02_oled_black.jpeg").id, "oled_black")
        XCTAssertEqual(MacPrivacyWallpaperPreset.resolve("/assets/05_deep_space.jpg").id, "deep_space")
    }

    @MainActor
    func testClientLockPinRejectsNonNumericAndInvalidLengthInputs() {
        let ud = UserDefaults.standard
        let lockEnabledKey = "qlink.mac.clientLockEnabled"
        let lockPinHashKey = "qlink.mac.clientLockPinHash"
        let prevEnabled = ud.object(forKey: lockEnabledKey)
        let prevHash = ud.object(forKey: lockPinHashKey)
        defer {
            if let prevEnabled { ud.set(prevEnabled, forKey: lockEnabledKey) } else { ud.removeObject(forKey: lockEnabledKey) }
            if let prevHash { ud.set(prevHash, forKey: lockPinHashKey) } else { ud.removeObject(forKey: lockPinHashKey) }
        }
        ud.removeObject(forKey: lockEnabledKey)
        ud.removeObject(forKey: lockPinHashKey)

        let store = MacAccountStore()
        // 非法长度（<4 或 >8）与纯空白应拒绝
        for invalidLen in ["", "   ", "1", "123", "123456789", "1234567890"] {
            XCTAssertFalse(qValidateClientPinFormat(invalidLen).ok, "PIN '\(invalidLen)' 长度非法但通过校验")
            XCTAssertFalse(store.setClientLockPin(currentPin: "", newPin: invalidLen, confirmPin: invalidLen).ok)
        }

        // 非数字 / 含内部空格 / 特殊符号 / Emoji 应拒绝
        for invalidChars in ["abcd", "12 34", "!@#$", "一二三四", "😀😀😀😀", "12a4"] {
            XCTAssertFalse(qValidateClientPinFormat(invalidChars).ok, "PIN '\(invalidChars)' 含非数字字符但通过校验")
            XCTAssertFalse(store.setClientLockPin(currentPin: "", newPin: invalidChars, confirmPin: invalidChars).ok)
        }
    }

    func testPowChallengeRejectsImpossibleAndNegativeDifficultyFast() {
        // 负难度不应静默通过
        let negativeChallenge = PowChallenge(
            challenge_id: "pow-neg",
            prefix: "qlink-neg",
            difficulty: -4,
            expires_at: 4_102_444_800,
            sig: "sig"
        )
        XCTAssertThrowsError(try HubAccountClient.solvePowChallenge(negativeChallenge)) { _ in }

        // 超出 SHA-256 极限（>256 bit）或极端难度不应空转 2_000_000 次才超时，应立即拒绝
        let impossibleChallenge = PowChallenge(
            challenge_id: "pow-257",
            prefix: "qlink-257",
            difficulty: 257,
            expires_at: 4_102_444_800,
            sig: "sig"
        )
        let start = Date()
        XCTAssertThrowsError(try HubAccountClient.solvePowChallenge(impossibleChallenge))
        let elapsed = Date().timeIntervalSince(start)
        XCTAssertLessThan(elapsed, 0.05, "极端 PoW 难度 257 未快速拒绝，空转耗时 \(elapsed)s")
    }

    @MainActor
    func testAccountStoreControlHeartbeatWeakSelfAndDeallocation() async {
        weak var weakStore: MacAccountStore?
        autoreleasepool {
            let store = MacAccountStore()
            weakStore = store
            store.startControlHeartbeat(targetDeviceId: "QL-TEST-TARGET")
            XCTAssertEqual(store.activeControlTargetId, "QL-TEST-TARGET")
            store.logout()
            XCTAssertNil(store.activeControlTargetId, "logout() 后应立即清理 activeControlTargetId 避免租约状态残留")
            XCTAssertTrue(store.activeNudges.isEmpty)
        }
        await Task.yield()
        try? await Task.sleep(nanoseconds: 50_000_000)
        XCTAssertNil(weakStore, "MacAccountStore 不应因 controlHeartbeatTimer 产生循环引用泄漏")
    }

    @MainActor
    func testRemoteCanvasViewMouseLockRequiresKeyWindowAndDeinitSafe() {
        let controller = H264DisplayLayerController()
        weak var weakView: MacVideoDisplayView.RemoteCanvasNSView?
        var exitCallCount = 0

        autoreleasepool {
            let view = MacVideoDisplayView.RemoteCanvasNSView(controller: controller)
            weakView = view
            view.onExitMouseLock = { exitCallCount += 1 }
            // 未挂载到 KeyWindow 时，setMouseLocked(true) 必须不激活锁定，防止脱控死锁
            view.setMouseLocked(true)
            view.isHidden = true
            view.viewDidHide()
        }
        XCTAssertNil(weakView, "RemoteCanvasNSView 应可正常 deinit 无内存泄漏")
        XCTAssertEqual(exitCallCount, 0)
    }

    @MainActor
    func testAccountStoreApplyProxySyncsHubAccountClientSession() {
        let ud = UserDefaults.standard
        let proxyKey = "qlink.mac.proxyConfig"
        let prevProxy = ud.data(forKey: proxyKey)
        let prevSession = HubAccountClient.httpSession
        defer {
            if let prevProxy { ud.set(prevProxy, forKey: proxyKey) } else { ud.removeObject(forKey: proxyKey) }
            HubAccountClient.httpSession = prevSession
            QlinkBridge.setProxyUrl("")
        }
        let store = MacAccountStore()
        store.proxyConfig = MacProxyConfig(mode: .http, host: "127.0.0.1", port: "7890", username: "", password: "")
        store.applyProxyConfiguration()
        XCTAssertTrue(HubAccountClient.httpSession === store.configuredHttpSession, "MacAccountStore 代理配置必须同步注入 HubAccountClient.httpSession")
        let dict = HubAccountClient.httpSession.configuration.connectionProxyDictionary
        XCTAssertEqual(dict?[kCFNetworkProxiesHTTPProxy as String] as? String, "127.0.0.1")
        XCTAssertEqual(dict?[kCFNetworkProxiesHTTPPort as String] as? Int, 7890)
    }

    func testPrivacyPaneSettingsURLsAndLazyFileAccessErrorMapping() {
        XCTAssertEqual(
            MacPrivacyPane.inputMonitoring.settingsURL?.absoluteString,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
        )
        XCTAssertEqual(
            MacPrivacyPane.localNetwork.settingsURL?.absoluteString,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork"
        )
        XCTAssertEqual(
            MacPrivacyPane.microphone.settingsURL?.absoluteString,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
        )

        let eperm = NSError(domain: NSPOSIXErrorDomain, code: Int(EPERM), userInfo: nil)
        let eacces = NSError(domain: NSPOSIXErrorDomain, code: Int(EACCES), userInfo: nil)
        let cocoaNoPerm = NSError(domain: NSCocoaErrorDomain, code: NSFileReadNoPermissionError, userInfo: nil)
        let notFound = NSError(domain: NSPOSIXErrorDomain, code: Int(ENOENT), userInfo: nil)

        XCTAssertTrue(MacSystemServices.isFilePermissionDeniedError(eperm))
        XCTAssertTrue(MacSystemServices.isFilePermissionDeniedError(eacces))
        XCTAssertTrue(MacSystemServices.isFilePermissionDeniedError(cocoaNoPerm))
        XCTAssertFalse(MacSystemServices.isFilePermissionDeniedError(notFound))

        let desktopPath = (NSHomeDirectory() as NSString).appendingPathComponent("Desktop")
        let warn = MacSystemServices.filePermissionWarning(for: eperm, path: desktopPath)
        XCTAssertNotNil(warn)
        XCTAssertTrue(warn?.contains("桌面") == true)
        XCTAssertNil(MacSystemServices.filePermissionWarning(for: notFound, path: desktopPath))
    }

    @MainActor
    func testAutoUnlockPreferencePersistenceAndUnlockFailureMapping() {
        let devId = "QL-TEST-AUTOUNLOCK-\(UUID().uuidString)"
        let services = MacSystemServices.shared
        defer { services.clearAutoUnlockEnabled(deviceId: devId) }

        XCTAssertFalse(services.isAutoUnlockEnabled(deviceId: devId))
        services.setAutoUnlockEnabled(true, deviceId: devId)
        XCTAssertTrue(services.isAutoUnlockEnabled(deviceId: devId))
        services.setAutoUnlockEnabled(false, deviceId: devId)
        XCTAssertFalse(services.isAutoUnlockEnabled(deviceId: devId))

        let state = MacRemoteSessionState()
        state.handleHostStatusMessage("unlock_failed:SECURE_DESKTOP_PRIVILEGE_REQUIRED: OpenInputDesktop denied")
        XCTAssertTrue(state.unlockFailureBanner?.contains("QlinkHostService") == true)

        state.handleHostStatusMessage("unlock_failed:UNLOCK_STILL_LOCKED: still locked")
        XCTAssertTrue(state.unlockFailureBanner?.contains("仍处于锁屏") == true)

        state.handleHostStatusMessage("unlock_failed:UNLOCK_DESKTOP_ATTACH_FAILED(0x00000005)")
        XCTAssertTrue(state.unlockFailureBanner?.contains("Winlogon") == true)
    }

    func testViewerUiConfigMigratesLegacyRetiredVsyncItemWithoutResettingLayout() throws {
        let suiteName = "io.qlink.macos.tests.uiconfig.legacyvsync.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let legacyJson = """
        {
          "version": 2,
          "mode": "floating_ball",
          "topbarAlign": "right",
          "customXRatio": 0.5,
          "customYRatio": 0.02,
          "sideEdge": "left",
          "railYRatio": 0.4,
          "ballYRatio": 0.65,
          "pinned": false,
          "desktopNetHud": true,
          "items": [
            { "id": "displays", "enabled": true },
            { "id": "vsync", "enabled": true },
            { "id": "quality", "enabled": true }
          ]
        }
        """
        defaults.set(Data(legacyJson.utf8), forKey: MacViewerUiConfig.storageKey)
        let loaded = MacViewerUiConfig.load(from: defaults)
        XCTAssertEqual(loaded.mode, .floatingBall)
        XCTAssertEqual(loaded.sideEdge, .left)
        XCTAssertTrue(loaded.desktopNetHud)
        XCTAssertEqual(loaded.items.count, 30)
        XCTAssertTrue(loaded.enabledItems.contains(.displays))
        XCTAssertTrue(loaded.enabledItems.contains(.quality))
    }

    func testDisplaySelectionHelperNonContiguousIdsAndFullResolutionModes() {
        let modes9 = [
            "3840x2160", "3440x1440", "2560x1440", "2560x1080",
            "1920x1200", "1920x1080", "1600x900", "1920x1080"
        ]
        let displays: [RemoteDisplayInfo] = [
            RemoteDisplayInfo(
                index: 1,
                device_name: "\\\\.\\DISPLAY2",
                friendly_name: "Studio Display",
                width: 5120,
                height: 2880,
                refresh_hz: 60,
                scale_pct: 200,
                is_primary: true,
                supported_modes: ["5120x2880", "2560x1440"]
            ),
            RemoteDisplayInfo(
                index: 4,
                device_name: "\\\\.\\DISPLAY5",
                friendly_name: "ProMotion Panel",
                width: 3456,
                height: 2234,
                refresh_hz: 120,
                scale_pct: 200,
                is_primary: false,
                supported_modes: ["3456x2234", "2560x1600", "1920x1200", "1680x1050"]
            ),
            RemoteDisplayInfo(
                index: 9,
                device_name: "\\\\.\\DISPLAY10",
                friendly_name: "Virtual HDR",
                width: 3840,
                height: 2160,
                refresh_hz: 120,
                scale_pct: 150,
                is_primary: false,
                supported_modes: modes9
            ),
        ]

        // Non-contiguous lookup must match by display.index (never direct array index)
        XCTAssertEqual(MacDisplaySelectionHelper.activeDisplay(in: displays, activeIndex: 1)?.friendly_name, "Studio Display")
        XCTAssertEqual(MacDisplaySelectionHelper.activeDisplay(in: displays, activeIndex: 4)?.friendly_name, "ProMotion Panel")
        XCTAssertEqual(MacDisplaySelectionHelper.activeDisplay(in: displays, activeIndex: 9)?.friendly_name, "Virtual HDR")
        XCTAssertNil(MacDisplaySelectionHelper.activeDisplay(in: displays, activeIndex: 0))
        XCTAssertNil(MacDisplaySelectionHelper.activeDisplay(in: displays, activeIndex: 99))

        // 1-based ordinal labels follow array position, not raw display.index
        XCTAssertEqual(MacDisplaySelectionHelper.activeOrdinal(in: displays, activeIndex: 1), 1)
        XCTAssertEqual(MacDisplaySelectionHelper.activeOrdinal(in: displays, activeIndex: 4), 2)
        XCTAssertEqual(MacDisplaySelectionHelper.activeOrdinal(in: displays, activeIndex: 9), 3)
        XCTAssertEqual(MacDisplaySelectionHelper.activeOrdinal(in: displays, activeIndex: 77), 1)

        // Cycling advances/wraps by array position, yielding real display.index IDs
        XCTAssertEqual(MacDisplaySelectionHelper.cycledDisplayIndex(in: displays, activeIndex: 1, step: 1), 4)
        XCTAssertEqual(MacDisplaySelectionHelper.cycledDisplayIndex(in: displays, activeIndex: 4, step: 1), 9)
        XCTAssertEqual(MacDisplaySelectionHelper.cycledDisplayIndex(in: displays, activeIndex: 9, step: 1), 1)
        XCTAssertEqual(MacDisplaySelectionHelper.cycledDisplayIndex(in: displays, activeIndex: 1, step: -1), 9)
        XCTAssertEqual(MacDisplaySelectionHelper.cycledDisplayIndex(in: displays, activeIndex: 9, step: -1), 4)
        XCTAssertNil(MacDisplaySelectionHelper.cycledDisplayIndex(in: [], activeIndex: 0, step: 1))

        // Resolution modes preserve all unique modes (no 3-mode prefix truncation) + trailing "restore"
        let resolved = MacDisplaySelectionHelper.resolutionModes(in: displays, activeIndex: 9)
        XCTAssertEqual(
            resolved,
            ["3840x2160", "3440x1440", "2560x1440", "2560x1080", "1920x1200", "1920x1080", "1600x900", "restore"]
        )
    }

    @MainActor
    func testHostUpdateVersionAndUnsolicitedStatusGuards() {
        XCTAssertEqual(MacRemoteSessionState.updateVersionComponents("v2.3.2"), [2, 3, 2, 0])
        XCTAssertEqual(MacRemoteSessionState.updateVersionComponents("2.10"), [2, 10, 0, 0])
        XCTAssertNil(MacRemoteSessionState.updateVersionComponents("unknown"))
        XCTAssertNil(MacRemoteSessionState.updateVersionComponents("2..2"))
        XCTAssertNil(MacRemoteSessionState.updateVersionComponents("2.3.2-dev"))
        let state = MacRemoteSessionState()
        XCTAssertFalse(state.isHostUpdateVersionVerified("2.3.2"))
        state.handleHostStatusMessage("host_update:installing:96:2.3.2")
        XCTAssertFalse(state.hostUpdateActive)
        XCTAssertFalse(state.hostUpdateAwaitingReconnect)
    }

    func testRemoteTelemetryDisplayFpsAndSegmentedLatencyConsistency() {
        var t = RemoteTelemetry()
        t.fps = 58.0
        t.submittedFps = 0
        t.renderedFps = nil
        XCTAssertNil(t.renderedFps)
        XCTAssertEqual(t.displayFps, 0, accuracy: 0.01)

        t.submittedFps = 118.0
        XCTAssertNil(t.renderedFps)
        XCTAssertEqual(t.displayFps, 0, accuracy: 0.01)
        t.renderedFps = 0
        XCTAssertEqual(t.renderedFps, 0)
        XCTAssertEqual(t.displayFps, 0, accuracy: 0.01)

        t.renderedFps = 120.0
        XCTAssertEqual(t.displayFps, 120.0, accuracy: 0.01)

        t.capP50Ms = 2.5
        t.encP50Ms = 4.0
        t.netFecP50Ms = 8.5
        t.decP50Ms = 1.2
        t.presentP50Ms = 1.8
        XCTAssertEqual(t.segmentedSumMs, 18.0, accuracy: 0.01)

        // When frameDelayMs <= 0.5, displayFrameDelayMs falls back to additive segmentedSumMs
        t.frameDelayMs = 0.0
        XCTAssertEqual(t.displayFrameDelayMs, 18.0, accuracy: 0.01)

        // When measured frameDelayMs > 0.5, displayFrameDelayMs reports measured delay directly
        t.frameDelayMs = 19.6
        XCTAssertEqual(t.displayFrameDelayMs, 19.6, accuracy: 0.01)
    }

    @MainActor
    func testMicCaptureStateChangedCleanStopVsFailureBanner() {
        let state = MacRemoteSessionState()
        state.micEnabled = true
        state.feedbackBanner = "已开启麦克风语音透传"

        // Clean stop (nil errorMessage) must NOT raise micFailureBanner
        state.handleMicCaptureStateChanged(active: false, errorMessage: nil)
        XCTAssertFalse(state.micEnabled)
        XCTAssertNil(state.micFailureBanner)

        // Clean stop with empty/whitespace errorMessage must NOT raise micFailureBanner
        state.micEnabled = true
        state.handleMicCaptureStateChanged(active: false, errorMessage: "   \n ")
        XCTAssertFalse(state.micEnabled)
        XCTAssertNil(state.micFailureBanner)

        // Real failure must revert micEnabled, clear feedbackBanner, and display error banner
        state.micEnabled = true
        state.feedbackBanner = "正在请求麦克风权限..."
        state.handleMicCaptureStateChanged(active: false, errorMessage: "麦克风音频会话初始化失败")
        XCTAssertFalse(state.micEnabled)
        XCTAssertNil(state.feedbackBanner)
        XCTAssertEqual(state.micFailureBanner, "麦克风音频会话初始化失败")

        // Successful activation clears prior micFailureBanner
        state.handleMicCaptureStateChanged(active: true, errorMessage: nil)
        XCTAssertTrue(state.micEnabled)
        XCTAssertNil(state.micFailureBanner)
    }

    func testMacAppUpdaterOnlyAllowsOfficialGitHubEntryPoints() {
        let canonicalDmg = "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink-macOS-2.3.0.dmg"
        let canonicalManifest = "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json"

        // Official GitHub Releases URLs are accepted
        XCTAssertTrue(MacAppUpdater.isOfficialGitHubReleaseURL(canonicalDmg))
        XCTAssertTrue(MacAppUpdater.isOfficialGitHubReleaseURL(canonicalManifest))

        // Aliyun /downloads/, HTTP downgrade, and foreign domains are strictly blocked
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL("https://8.156.41.13/downloads/Qlink-macOS-2.3.0.dmg"))
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL("https://qlinkapp.top/downloads/Qlink-macOS-2.3.0.dmg"))
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL("https://github.com/Bireo/Qlink/downloads/Qlink-macOS-2.3.0.dmg"))
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL("http://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink-macOS-2.3.0.dmg"))
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL("https://evil.example.com/https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink-macOS-2.3.0.dmg"))
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL("https://github.com/OtherRepo/Qlink/releases/download/v2.3.0/Qlink-macOS-2.3.0.dmg"))
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL(""))

        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL("https://ghproxy.net/\(canonicalDmg)"))
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL("https://objects.githubusercontent.com/asset"))
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL("https://github.com/Bireo/Qlink/issues"))
        XCTAssertFalse(MacAppUpdater.isOfficialGitHubReleaseURL(canonicalDmg + "?source=other"))
    }

    func testMacAppUpdaterChannelVersionOrderingAndContentTypeFiltering() throws {
        XCTAssertTrue(MacAppUpdater.isVersionNewer("2.10.0", than: "2.9.0"))
        XCTAssertTrue(MacAppUpdater.isVersionNewer("2.4.0-dev11", than: "2.4.0-dev2"))
        XCTAssertFalse(MacAppUpdater.isVersionNewer("2.4.0-dev2", than: "2.3.0"))
        XCTAssertFalse(MacAppUpdater.isVersionNewer("2.4.0", than: "2.3.0-dev1"))
        XCTAssertFalse(MacAppUpdater.isVersionNewer("2.4.0.1", than: "2.3.0"))
        let direct = try XCTUnwrap(URL(string: "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink-macOS-2.3.0.dmg"))

        // Content-Type filter rejects HTML/JSON error pages and accepts binary DMG
        let htmlResp = HTTPURLResponse(
            url: direct,
            statusCode: 200,
            httpVersion: "HTTP/1.1",
            headerFields: ["Content-Type": "text/html; charset=utf-8"]
        )
        let jsonResp = HTTPURLResponse(
            url: direct,
            statusCode: 200,
            httpVersion: "HTTP/1.1",
            headerFields: ["Content-Type": "application/json"]
        )
        let dmgResp = HTTPURLResponse(
            url: direct,
            statusCode: 200,
            httpVersion: "HTTP/1.1",
            headerFields: ["Content-Type": "application/octet-stream"]
        )
        XCTAssertTrue(MacAppUpdater.isRejectedBinaryContentType(htmlResp))
        XCTAssertTrue(MacAppUpdater.isRejectedBinaryContentType(jsonResp))
        XCTAssertFalse(MacAppUpdater.isRejectedBinaryContentType(dmgResp))
    }

    func testMacHostMediaEventFenceAndTimelineGuardGenerations() {
        var fence = MacHostMediaEventFence()
        // Missing/zero/boolean generations must be rejected.
        XCTAssertNil(MacHostMediaEventFence.readGeneration([:]))
        XCTAssertNil(MacHostMediaEventFence.readGeneration(["host_media_generation": 0]))
        XCTAssertNil(MacHostMediaEventFence.readGeneration(["host_media_generation": true]))
        XCTAssertEqual(MacHostMediaEventFence.readGeneration(["host_media_generation": 4]), 4)

        // Cannot start when view is disallowed or native generation mismatches event generation.
        XCTAssertFalse(fence.acceptStarted(sessionId: "s1", eventGeneration: 1, nativeGeneration: 1, viewAllowed: false, audioAllowed: true))
        XCTAssertFalse(fence.acceptStarted(sessionId: "s1", eventGeneration: 1, nativeGeneration: 2, viewAllowed: true, audioAllowed: true))
        XCTAssertTrue(fence.acceptStarted(sessionId: "s1", eventGeneration: 2, nativeGeneration: 2, viewAllowed: true, audioAllowed: true))
        XCTAssertTrue(fence.matches(sessionId: "s1", generation: 2))

        // Replaying or ending with stale session/generation must not clear active generation.
        XCTAssertFalse(fence.acceptStarted(sessionId: "s1", eventGeneration: 2, nativeGeneration: 2, viewAllowed: true, audioAllowed: true))
        XCTAssertFalse(fence.end(sessionId: "s1", generation: 1))
        XCTAssertEqual(fence.activeGeneration, 2)
        XCTAssertTrue(fence.end(sessionId: "s1", generation: 2))
        XCTAssertNil(fence.activeGeneration)

        XCTAssertNil(MacHostMediaTimeline.ticks(Double.nan))
        XCTAssertNil(MacHostMediaTimeline.ticks(-1.0))
        XCTAssertEqual(MacHostMediaTimeline.ticks(1.5), 135_000)
    }

    // MARK: - Helpers

    private func leadingZeroBits(_ digest: SHA256.Digest) -> Int {
        var bits = 0
        for byte in digest {
            if byte == 0 {
                bits += 8
            } else {
                bits += byte.leadingZeroBitCount
                break
            }
        }
        return bits
    }
}
