#if os(macOS)
import Foundation
import GameController

/// Native macOS GameController (`GCController`) → Qlink XInput-compatible bridge.
/// Polls up to 4 connected Xbox / PlayStation / Switch / MFi controllers at 60Hz and sends
/// deltas to the remote Windows Host via `QlinkBridge.sendGamepad(...)`.
@MainActor
final class MacGamepadBridge {
    private struct Snapshot: Equatable {
        var buttons: UInt32 = 0
        var lt: UInt32 = 0
        var rt: UInt32 = 0
        var lx: Int32 = 0
        var ly: Int32 = 0
        var rx: Int32 = 0
        var ry: Int32 = 0

        var isNeutral: Bool {
            buttons == 0 && lt == 0 && rt == 0 && lx == 0 && ly == 0 && rx == 0 && ry == 0
        }
    }

    private weak var bridge: QlinkBridge?
    private var pollTimer: Timer?
    private var lastSnapshots: [UInt32: Snapshot] = [:]
    private var observers: [NSObjectProtocol] = []
    private var onStatusChange: ((String) -> Void)?

    func start(bridge: QlinkBridge, onStatusChange: ((String) -> Void)? = nil) {
        stop()
        self.bridge = bridge
        self.onStatusChange = onStatusChange

        GCController.startWirelessControllerDiscovery(completionHandler: nil)

        let connObs = NotificationCenter.default.addObserver(
            forName: .GCControllerDidConnect,
            object: nil,
            queue: .main
        ) { [weak self] note in
            let name = (note.object as? GCController)?.vendorName ?? "游戏手柄"
            self?.onStatusChange?("已连接手柄：\(name)（直通中）")
        }
        let discObs = NotificationCenter.default.addObserver(
            forName: .GCControllerDidDisconnect,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            self?.onStatusChange?("游戏手柄已断开")
        }
        observers = [connObs, discObs]

        if let first = GCController.controllers().first {
            onStatusChange?("已检测到手柄：\(first.vendorName ?? "游戏手柄")")
        }

        pollTimer = Timer.scheduledTimer(withTimeInterval: 1.0 / 60.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.pollControllers()
            }
        }
    }

    func stop() {
        pollTimer?.invalidate()
        pollTimer = nil
        for obs in observers {
            NotificationCenter.default.removeObserver(obs)
        }
        observers.removeAll()
        GCController.stopWirelessControllerDiscovery()

        if let bridge {
            for (slot, snap) in lastSnapshots where !snap.isNeutral {
                bridge.sendGamepad(slot: slot, buttons: 0, leftTrigger: 0, rightTrigger: 0, leftX: 0, leftY: 0, rightX: 0, rightY: 0)
            }
        }
        lastSnapshots.removeAll()
        bridge = nil
        onStatusChange = nil
    }

    private func pollControllers() {
        guard let bridge, bridge.isConnected else { return }
        let controllers = Array(GCController.controllers().prefix(4))
        var activeSlots = Set<UInt32>()

        for (idx, controller) in controllers.enumerated() {
            guard let gp = controller.extendedGamepad else { continue }
            let slot = UInt32(idx)
            activeSlots.insert(slot)

            var buttons: UInt32 = 0
            if gp.dpad.up.isPressed { buttons |= 0x0001 }
            if gp.dpad.down.isPressed { buttons |= 0x0002 }
            if gp.dpad.left.isPressed { buttons |= 0x0004 }
            if gp.dpad.right.isPressed { buttons |= 0x0008 }
            if gp.buttonMenu.isPressed { buttons |= 0x0010 }
            if gp.buttonOptions?.isPressed == true { buttons |= 0x0020 }
            if gp.leftThumbstickButton?.isPressed == true { buttons |= 0x0040 }
            if gp.rightThumbstickButton?.isPressed == true { buttons |= 0x0080 }
            if gp.leftShoulder.isPressed { buttons |= 0x0100 }
            if gp.rightShoulder.isPressed { buttons |= 0x0200 }
            if gp.buttonA.isPressed { buttons |= 0x1000 }
            if gp.buttonB.isPressed { buttons |= 0x2000 }
            if gp.buttonX.isPressed { buttons |= 0x4000 }
            if gp.buttonY.isPressed { buttons |= 0x8000 }

            let lt = UInt32(max(0, min(255, Int((gp.leftTrigger.value * 255.0).rounded()))))
            let rt = UInt32(max(0, min(255, Int((gp.rightTrigger.value * 255.0).rounded()))))
            let lx = Self.quantizeAxis(gp.leftThumbstick.xAxis.value)
            let ly = Self.quantizeAxis(gp.leftThumbstick.yAxis.value)
            let rx = Self.quantizeAxis(gp.rightThumbstick.xAxis.value)
            let ry = Self.quantizeAxis(gp.rightThumbstick.yAxis.value)

            let snap = Snapshot(buttons: buttons, lt: lt, rt: rt, lx: lx, ly: ly, rx: rx, ry: ry)
            if lastSnapshots[slot] != snap {
                lastSnapshots[slot] = snap
                bridge.sendGamepad(
                    slot: slot,
                    buttons: snap.buttons,
                    leftTrigger: snap.lt,
                    rightTrigger: snap.rt,
                    leftX: snap.lx,
                    leftY: snap.ly,
                    rightX: snap.rx,
                    rightY: snap.ry
                )
            }
        }

        // Release any unplugged slots cleanly
        for (slot, prev) in lastSnapshots where !activeSlots.contains(slot) {
            if !prev.isNeutral {
                bridge.sendGamepad(slot: slot, buttons: 0, leftTrigger: 0, rightTrigger: 0, leftX: 0, leftY: 0, rightX: 0, rightY: 0)
            }
            lastSnapshots.removeValue(forKey: slot)
        }
    }

    private static func quantizeAxis(_ raw: Float) -> Int32 {
        // Apply light 4% deadzone to prevent idle analog drift
        if abs(raw) < 0.04 { return 0 }
        let clamped = max(-1.0, min(1.0, raw))
        return Int32((clamped * 32767.0).rounded())
    }
}
#endif
