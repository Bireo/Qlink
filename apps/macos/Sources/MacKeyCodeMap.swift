#if os(macOS)
import AppKit
import Carbon.HIToolbox
import Foundation

/// Normalized modifier mapping options shared between Settings UI (`MacKeyMappingConfig`)
/// and remote keyboard forwarding (`MacKeyCodeMap`).
struct MacKeyMappingOption: Equatable, Codable {
    var winKey: MacModifierTarget
    var altKey: MacModifierTarget
    var ctrlKey: MacModifierTarget

    init(
        winKey: MacModifierTarget = .command,
        altKey: MacModifierTarget = .option,
        ctrlKey: MacModifierTarget = .control
    ) {
        self.winKey = winKey
        self.altKey = altKey
        self.ctrlKey = ctrlKey
    }

    init(config: MacKeyMappingConfig) {
        self.winKey = config.winKey
        self.altKey = config.altKey
        self.ctrlKey = config.ctrlKey
    }

    static let `default` = MacKeyMappingOption()
}

/// Bidirectional keyboard mapping between macOS Carbon/CGKeyCode and Windows Virtual Key (VK) codes
/// used on the Qlink wire protocol.
enum MacKeyCodeMap {
    /// Maps a macOS hardware keyCode (`NSEvent.keyCode`) to a Windows `VK_*` code, applying both
    /// the quick `mapCommandToCtrl` toggle and detailed `MacKeyMappingOption` modifier overrides.
    static func windowsVK(
        fromMacKeyCode keyCode: UInt16,
        mapCommandToCtrl: Bool,
        keyMapping: MacKeyMappingOption
    ) -> UInt32 {
        let code = Int(keyCode)
        let isRight: Bool
        let sourceMod: MacModifierTarget?
        switch code {
        case kVK_Command:
            sourceMod = .command
            isRight = false
        case kVK_RightCommand:
            sourceMod = .command
            isRight = true
        case kVK_Option:
            sourceMod = .option
            isRight = false
        case kVK_RightOption:
            sourceMod = .option
            isRight = true
        case kVK_Control:
            sourceMod = .control
            isRight = false
        case kVK_RightControl:
            sourceMod = .control
            isRight = true
        default:
            sourceMod = nil
            isRight = false
        }

        if let mod = sourceMod {
            if mapCommandToCtrl && mod == .command && keyMapping == .default {
                return isRight ? 0xA3 : 0xA2 // VK_RCONTROL / VK_LCONTROL
            }
            if keyMapping.ctrlKey == mod {
                return isRight ? 0xA3 : 0xA2 // VK_RCONTROL / VK_LCONTROL
            }
            if keyMapping.altKey == mod {
                return isRight ? 0xA5 : 0xA4 // VK_RMENU / VK_LMENU
            }
            if keyMapping.winKey == mod {
                return isRight ? 0x5C : 0x5B // VK_RWIN / VK_LWIN
            }
            return windowsVK(fromMacKeyCode: keyCode, mapCommandToCtrl: mapCommandToCtrl)
        }

        return windowsVK(fromMacKeyCode: keyCode, mapCommandToCtrl: mapCommandToCtrl)
    }

    static func windowsVK(
        fromMacKeyCode keyCode: UInt16,
        mapCommandToCtrl: Bool,
        keyMapping: MacKeyMappingConfig
    ) -> UInt32 {
        windowsVK(
            fromMacKeyCode: keyCode,
            mapCommandToCtrl: mapCommandToCtrl,
            keyMapping: MacKeyMappingOption(config: keyMapping)
        )
    }

    /// Maps a macOS hardware keyCode (`NSEvent.keyCode`) to a Windows `VK_*` code.
    /// When `mapCommandToCtrl` is true, Left/Right Command map to Left/Right Control for ergonomic
    /// Mac-to-Windows shortcuts (⌘C -> Ctrl+C, ⌘V -> Ctrl+V, etc.).
    static func windowsVK(fromMacKeyCode keyCode: UInt16, mapCommandToCtrl: Bool) -> UInt32 {
        switch Int(keyCode) {
        // Letters (ANSI layout)
        case kVK_ANSI_A: return 0x41
        case kVK_ANSI_B: return 0x42
        case kVK_ANSI_C: return 0x43
        case kVK_ANSI_D: return 0x44
        case kVK_ANSI_E: return 0x45
        case kVK_ANSI_F: return 0x46
        case kVK_ANSI_G: return 0x47
        case kVK_ANSI_H: return 0x48
        case kVK_ANSI_I: return 0x49
        case kVK_ANSI_J: return 0x4A
        case kVK_ANSI_K: return 0x4B
        case kVK_ANSI_L: return 0x4C
        case kVK_ANSI_M: return 0x4D
        case kVK_ANSI_N: return 0x4E
        case kVK_ANSI_O: return 0x4F
        case kVK_ANSI_P: return 0x50
        case kVK_ANSI_Q: return 0x51
        case kVK_ANSI_R: return 0x52
        case kVK_ANSI_S: return 0x53
        case kVK_ANSI_T: return 0x54
        case kVK_ANSI_U: return 0x55
        case kVK_ANSI_V: return 0x56
        case kVK_ANSI_W: return 0x57
        case kVK_ANSI_X: return 0x58
        case kVK_ANSI_Y: return 0x59
        case kVK_ANSI_Z: return 0x5A

        // Top-row digits
        case kVK_ANSI_0: return 0x30
        case kVK_ANSI_1: return 0x31
        case kVK_ANSI_2: return 0x32
        case kVK_ANSI_3: return 0x33
        case kVK_ANSI_4: return 0x34
        case kVK_ANSI_5: return 0x35
        case kVK_ANSI_6: return 0x36
        case kVK_ANSI_7: return 0x37
        case kVK_ANSI_8: return 0x38
        case kVK_ANSI_9: return 0x39

        // Punctuation & symbols
        case kVK_ANSI_Minus: return 0xBD         // VK_OEM_MINUS
        case kVK_ANSI_Equal: return 0xBB         // VK_OEM_PLUS
        case kVK_ANSI_LeftBracket: return 0xDB   // VK_OEM_4
        case kVK_ANSI_RightBracket: return 0xDD  // VK_OEM_6
        case kVK_ANSI_Backslash: return 0xDC     // VK_OEM_5
        case kVK_ANSI_Semicolon: return 0xBA     // VK_OEM_1
        case kVK_ANSI_Quote: return 0xDE         // VK_OEM_7
        case kVK_ANSI_Comma: return 0xBC         // VK_OEM_COMMA
        case kVK_ANSI_Period: return 0xBE        // VK_OEM_PERIOD
        case kVK_ANSI_Slash: return 0xBF         // VK_OEM_2
        case kVK_ANSI_Grave: return 0xC0         // VK_OEM_3
        case kVK_ISO_Section: return 0xE2        // VK_OEM_102

        // Control & whitespace
        case kVK_Return: return 0x0D             // VK_RETURN
        case kVK_Tab: return 0x09                // VK_TAB
        case kVK_Space: return 0x20              // VK_SPACE
        case kVK_Delete: return 0x08             // VK_BACK (macOS Delete = Backspace)
        case kVK_ForwardDelete: return 0x2E      // VK_DELETE
        case kVK_Escape: return 0x1B             // VK_ESCAPE

        // Navigation
        case kVK_LeftArrow: return 0x25
        case kVK_UpArrow: return 0x26
        case kVK_RightArrow: return 0x27
        case kVK_DownArrow: return 0x28
        case kVK_Home: return 0x24
        case kVK_End: return 0x23
        case kVK_PageUp: return 0x21
        case kVK_PageDown: return 0x22
        case kVK_Help: return 0x2D               // VK_INSERT

        // Function keys
        case kVK_F1: return 0x70
        case kVK_F2: return 0x71
        case kVK_F3: return 0x72
        case kVK_F4: return 0x73
        case kVK_F5: return 0x74
        case kVK_F6: return 0x75
        case kVK_F7: return 0x76
        case kVK_F8: return 0x77
        case kVK_F9: return 0x78
        case kVK_F10: return 0x79
        case kVK_F11: return 0x7A
        case kVK_F12: return 0x7B
        case kVK_F13: return 0x7C
        case kVK_F14: return 0x7D
        case kVK_F15: return 0x7E
        case kVK_F16: return 0x7F
        case kVK_F17: return 0x80
        case kVK_F18: return 0x81
        case kVK_F19: return 0x82
        case kVK_F20: return 0x83

        // Media / volume
        case kVK_Mute: return 0xAD               // VK_VOLUME_MUTE
        case kVK_VolumeDown: return 0xAE         // VK_VOLUME_DOWN
        case kVK_VolumeUp: return 0xAF           // VK_VOLUME_UP

        // Modifiers
        case kVK_Shift: return 0xA0              // VK_LSHIFT
        case kVK_RightShift: return 0xA1         // VK_RSHIFT
        case kVK_Control: return 0xA2            // VK_LCONTROL
        case kVK_RightControl: return 0xA3       // VK_RCONTROL
        case kVK_Option: return 0xA4             // VK_LMENU (Alt)
        case kVK_RightOption: return 0xA5        // VK_RMENU
        case kVK_Command: return mapCommandToCtrl ? 0xA2 : 0x5B       // VK_LCONTROL or VK_LWIN
        case kVK_RightCommand: return mapCommandToCtrl ? 0xA3 : 0x5C  // VK_RCONTROL or VK_RWIN
        case kVK_CapsLock: return 0x14           // VK_CAPITAL

        // Numpad
        case kVK_ANSI_Keypad0: return 0x60
        case kVK_ANSI_Keypad1: return 0x61
        case kVK_ANSI_Keypad2: return 0x62
        case kVK_ANSI_Keypad3: return 0x63
        case kVK_ANSI_Keypad4: return 0x64
        case kVK_ANSI_Keypad5: return 0x65
        case kVK_ANSI_Keypad6: return 0x66
        case kVK_ANSI_Keypad7: return 0x67
        case kVK_ANSI_Keypad8: return 0x68
        case kVK_ANSI_Keypad9: return 0x69
        case kVK_ANSI_KeypadMultiply: return 0x6A
        case kVK_ANSI_KeypadPlus: return 0x6B
        case kVK_ANSI_KeypadEnter: return 0x0D
        case kVK_ANSI_KeypadMinus: return 0x6D
        case kVK_ANSI_KeypadDecimal: return 0x6E
        case kVK_ANSI_KeypadDivide: return 0x6F
        case kVK_ANSI_KeypadEquals: return 0xBB
        case kVK_ANSI_KeypadClear: return 0x90   // VK_NUMLOCK
        default: return 0
        }
    }

    /// Maps a Windows `VK_*` code received by macOS Host to a macOS `CGKeyCode` for `CGEvent`.
    static func macKeyCode(fromWindowsVK vk: UInt32, mapCtrlToCommand: Bool = false) -> CGKeyCode? {
        switch vk {
        // Letters
        case 0x41: return CGKeyCode(kVK_ANSI_A)
        case 0x42: return CGKeyCode(kVK_ANSI_B)
        case 0x43: return CGKeyCode(kVK_ANSI_C)
        case 0x44: return CGKeyCode(kVK_ANSI_D)
        case 0x45: return CGKeyCode(kVK_ANSI_E)
        case 0x46: return CGKeyCode(kVK_ANSI_F)
        case 0x47: return CGKeyCode(kVK_ANSI_G)
        case 0x48: return CGKeyCode(kVK_ANSI_H)
        case 0x49: return CGKeyCode(kVK_ANSI_I)
        case 0x4A: return CGKeyCode(kVK_ANSI_J)
        case 0x4B: return CGKeyCode(kVK_ANSI_K)
        case 0x4C: return CGKeyCode(kVK_ANSI_L)
        case 0x4D: return CGKeyCode(kVK_ANSI_M)
        case 0x4E: return CGKeyCode(kVK_ANSI_N)
        case 0x4F: return CGKeyCode(kVK_ANSI_O)
        case 0x50: return CGKeyCode(kVK_ANSI_P)
        case 0x51: return CGKeyCode(kVK_ANSI_Q)
        case 0x52: return CGKeyCode(kVK_ANSI_R)
        case 0x53: return CGKeyCode(kVK_ANSI_S)
        case 0x54: return CGKeyCode(kVK_ANSI_T)
        case 0x55: return CGKeyCode(kVK_ANSI_U)
        case 0x56: return CGKeyCode(kVK_ANSI_V)
        case 0x57: return CGKeyCode(kVK_ANSI_W)
        case 0x58: return CGKeyCode(kVK_ANSI_X)
        case 0x59: return CGKeyCode(kVK_ANSI_Y)
        case 0x5A: return CGKeyCode(kVK_ANSI_Z)

        // Digits
        case 0x30: return CGKeyCode(kVK_ANSI_0)
        case 0x31: return CGKeyCode(kVK_ANSI_1)
        case 0x32: return CGKeyCode(kVK_ANSI_2)
        case 0x33: return CGKeyCode(kVK_ANSI_3)
        case 0x34: return CGKeyCode(kVK_ANSI_4)
        case 0x35: return CGKeyCode(kVK_ANSI_5)
        case 0x36: return CGKeyCode(kVK_ANSI_6)
        case 0x37: return CGKeyCode(kVK_ANSI_7)
        case 0x38: return CGKeyCode(kVK_ANSI_8)
        case 0x39: return CGKeyCode(kVK_ANSI_9)

        // Symbols
        case 0xBD: return CGKeyCode(kVK_ANSI_Minus)
        case 0xBB: return CGKeyCode(kVK_ANSI_Equal)
        case 0xDB: return CGKeyCode(kVK_ANSI_LeftBracket)
        case 0xDD: return CGKeyCode(kVK_ANSI_RightBracket)
        case 0xDC: return CGKeyCode(kVK_ANSI_Backslash)
        case 0xBA: return CGKeyCode(kVK_ANSI_Semicolon)
        case 0xDE: return CGKeyCode(kVK_ANSI_Quote)
        case 0xBC: return CGKeyCode(kVK_ANSI_Comma)
        case 0xBE: return CGKeyCode(kVK_ANSI_Period)
        case 0xBF: return CGKeyCode(kVK_ANSI_Slash)
        case 0xC0: return CGKeyCode(kVK_ANSI_Grave)
        case 0xE2: return CGKeyCode(kVK_ISO_Section)

        // Control & editing
        case 0x08: return CGKeyCode(kVK_Delete)
        case 0x09: return CGKeyCode(kVK_Tab)
        case 0x0D: return CGKeyCode(kVK_Return)
        case 0x1B: return CGKeyCode(kVK_Escape)
        case 0x20: return CGKeyCode(kVK_Space)
        case 0x2E: return CGKeyCode(kVK_ForwardDelete)

        // Navigation
        case 0x25: return CGKeyCode(kVK_LeftArrow)
        case 0x26: return CGKeyCode(kVK_UpArrow)
        case 0x27: return CGKeyCode(kVK_RightArrow)
        case 0x28: return CGKeyCode(kVK_DownArrow)
        case 0x24: return CGKeyCode(kVK_Home)
        case 0x23: return CGKeyCode(kVK_End)
        case 0x21: return CGKeyCode(kVK_PageUp)
        case 0x22: return CGKeyCode(kVK_PageDown)
        case 0x2D: return CGKeyCode(kVK_Help)

        // Function keys
        case 0x70: return CGKeyCode(kVK_F1)
        case 0x71: return CGKeyCode(kVK_F2)
        case 0x72: return CGKeyCode(kVK_F3)
        case 0x73: return CGKeyCode(kVK_F4)
        case 0x74: return CGKeyCode(kVK_F5)
        case 0x75: return CGKeyCode(kVK_F6)
        case 0x76: return CGKeyCode(kVK_F7)
        case 0x77: return CGKeyCode(kVK_F8)
        case 0x78: return CGKeyCode(kVK_F9)
        case 0x79: return CGKeyCode(kVK_F10)
        case 0x7A: return CGKeyCode(kVK_F11)
        case 0x7B: return CGKeyCode(kVK_F12)
        case 0x7C: return CGKeyCode(kVK_F13)
        case 0x7D: return CGKeyCode(kVK_F14)
        case 0x7E: return CGKeyCode(kVK_F15)
        case 0x7F: return CGKeyCode(kVK_F16)
        case 0x80: return CGKeyCode(kVK_F17)
        case 0x81: return CGKeyCode(kVK_F18)
        case 0x82: return CGKeyCode(kVK_F19)
        case 0x83: return CGKeyCode(kVK_F20)

        // Media / volume
        case 0xAD: return CGKeyCode(kVK_Mute)
        case 0xAE: return CGKeyCode(kVK_VolumeDown)
        case 0xAF: return CGKeyCode(kVK_VolumeUp)

        // Modifiers
        case 0x10, 0xA0: return CGKeyCode(kVK_Shift)
        case 0xA1: return CGKeyCode(kVK_RightShift)
        case 0x11, 0xA2: return CGKeyCode(mapCtrlToCommand ? kVK_Command : kVK_Control)
        case 0xA3: return CGKeyCode(mapCtrlToCommand ? kVK_RightCommand : kVK_RightControl)
        case 0x12, 0xA4: return CGKeyCode(kVK_Option)
        case 0xA5: return CGKeyCode(kVK_RightOption)
        case 0x5B: return CGKeyCode(kVK_Command)
        case 0x5C: return CGKeyCode(kVK_RightCommand)
        case 0x14: return CGKeyCode(kVK_CapsLock)

        // Numpad
        case 0x60: return CGKeyCode(kVK_ANSI_Keypad0)
        case 0x61: return CGKeyCode(kVK_ANSI_Keypad1)
        case 0x62: return CGKeyCode(kVK_ANSI_Keypad2)
        case 0x63: return CGKeyCode(kVK_ANSI_Keypad3)
        case 0x64: return CGKeyCode(kVK_ANSI_Keypad4)
        case 0x65: return CGKeyCode(kVK_ANSI_Keypad5)
        case 0x66: return CGKeyCode(kVK_ANSI_Keypad6)
        case 0x67: return CGKeyCode(kVK_ANSI_Keypad7)
        case 0x68: return CGKeyCode(kVK_ANSI_Keypad8)
        case 0x69: return CGKeyCode(kVK_ANSI_Keypad9)
        case 0x6A: return CGKeyCode(kVK_ANSI_KeypadMultiply)
        case 0x6B: return CGKeyCode(kVK_ANSI_KeypadPlus)
        case 0x6C: return CGKeyCode(kVK_ANSI_KeypadEnter)
        case 0x6D: return CGKeyCode(kVK_ANSI_KeypadMinus)
        case 0x6E: return CGKeyCode(kVK_ANSI_KeypadDecimal)
        case 0x6F: return CGKeyCode(kVK_ANSI_KeypadDivide)
        case 0x90: return CGKeyCode(kVK_ANSI_KeypadClear)
        default: return nil
        }
    }

    /// Returns the `CGEventFlags` bit corresponding to a Windows modifier VK code.
    static func modifierFlag(forWindowsVK vk: UInt32, mapCtrlToCommand: Bool = false) -> CGEventFlags? {
        switch vk {
        case 0x10, 0xA0, 0xA1: return .maskShift
        case 0x11, 0xA2, 0xA3: return mapCtrlToCommand ? .maskCommand : .maskControl
        case 0x12, 0xA4, 0xA5: return .maskAlternate
        case 0x5B, 0x5C: return .maskCommand
        case 0x14: return .maskAlphaShift
        default: return nil
        }
    }

    static func isModifierVK(_ vk: UInt32) -> Bool {
        modifierFlag(forWindowsVK: vk, mapCtrlToCommand: false) != nil
    }
}
#endif
