"""Static integration contracts for the Apple client. Not an emulator or a device test."""
import argparse
import subprocess
from pathlib import Path


def main():
    cli = argparse.ArgumentParser()
    cli.add_argument("--revision", help="e.g. HEAD to demonstrate the pre-repair failures")
    args = cli.parse_args()
    root = Path(__file__).resolve().parents[3]
    def read(p):
        if args.revision:
            return subprocess.check_output(["git", "show", f"{args.revision}:{p}"], cwd=root).decode()
        return (root / p).read_text(encoding="utf-8")
    prefix = "mobile/ios/QlinkViewer/"
    bridge = read(prefix + "QlinkBridge.swift")
    layer = read(prefix + "H264DisplayLayerView.swift")
    files = read(prefix + "FileTransferView.swift")
    agent = read(prefix + "MobileFileAgent.swift")
    ui = read(prefix + "Remote/RemoteActionDrawer.swift")
    ios_terminal_ui = read(prefix + "Remote/RemoteOverlaysAndModals.swift")
    ios_workspace = read(prefix + "Remote/RemoteWorkspaceShell.swift")
    ios_root = read(prefix + "RemoteDesktopView.swift")
    ios_store = read(prefix + "Remote/RemoteSessionState.swift")
    mac_terminal_ui = read("apps/macos/Sources/MacTerminalView.swift")
    mac_files = read("apps/macos/Sources/MacFileTransferView.swift")
    mac_forwards = read("apps/macos/Sources/MacOverlays.swift")
    mac_account = read("apps/macos/Sources/MacAccountStore.swift")
    mac_app = read("apps/macos/Sources/QlinkMacApp.swift")
    mac_remote = read("apps/macos/Sources/MacRemoteWindowView.swift")
    h = read("mobile/ios/QlinkCore/qlink_mobile.h")
    canonical = read("crates/qlink-mobile-ffi/include/qlink_mobile.h")
    rust = read("crates/qlink-mobile-ffi/src/lib.rs")
    def has(s, *needles):
        return all(k in s for k in needles)
    def section(s, a, b):
        if a not in s or b not in s[s.index(a):]:
            return ""
        return s[s.index(a):s.index(b, s.index(a)+len(a))]
    stage = section(bridge, "case QLINK_STATE_CONNECTING_PROGRESS:", "case QLINK_STATE_CONNECTING:")
    pres = section(bridge, "var displayFps: Float", "var segmentedSumMs")
    terminal = section(bridge, 'case "pty_opening":', 'case "file_progress":')
    resume = section(files, "private func resumePausedTransfer", "private func uploadFile")
    confirmed = section(files, 'presenting: pendingDeleteEntry', ".fileImporter(")
    more = section(files, "private func loadNextRemotePage", "private func friendlyErrorMessage")
    stale_page = section(more, "guard loadSeq == reqSeq, activeDeviceId == targetId else {", "}")
    active = "setConnectionAttemptActive(true)"
    inactive = "setConnectionAttemptActive(false)"
    outer_start = section(bridge, "case QLINK_STATE_CONNECTING:", "case QLINK_STATE_CONNECTED:")
    outer_ready = section(bridge, "case QLINK_STATE_CONNECTED:", "case QLINK_STATE_ERROR:")
    outer_error = section(bridge, "case QLINK_STATE_ERROR:", "case QLINK_STATE_DISCONNECTED:")
    outer_end = section(bridge, "case QLINK_STATE_DISCONNECTED:", "default:")
    lifecycle = section(bridge, 'case "connection_lifecycle":', 'case "telemetry_ex":')
    start = section(bridge, "func connect(hubUrl:", "func setAssistCode(")
    close = section(bridge, "private func disconnectDesktop(", "deinit {")
    host_reset = section(bridge, "private func clearDesktopHostStatus()", "private func desktopTransportUnavailable()")
    host_status = section(bridge, 'case "host_status":', 'case "auth_challenge":')
    pty_fence = section(bridge, "private struct PtyEventFence", "/// C stores this opaque integer")
    pty_open = section(bridge, "func openPty(", "func writePty(")
    pty_close = section(bridge, "func closePty(", "func startPortForward(")
    pty_io = section(bridge, "func writePty(", "func closePty(")
    pty_owner = section(bridge, "private struct PtyViewIdentity", "/// One native desktop transport")
    resolution = section(ui, "private var screenPage:", "private var screenScalePage:")
    scoped_feedback = section(bridge, "video.onNeedIdr =", "#if os(iOS)")
    receipt_reader = section(bridge, "struct HostResolutionReceipt:", "struct RemoteTelemetry:")
    tools_scope = section(bridge, "fileprivate final class ToolAccountScope", "/// Thread-safe holder for high-frequency")
    tools_barrier = section(bridge, "func captureToolsRequestReceipt(", "func startPortForward(")
    bulk = section(bridge, "func startPortForward(", "// MARK: - Network Diagnostics")
    forward_stop = section(bridge, "func stopPortForward(", "func listRemoteDirPage(")
    pause = section(bridge, "func pauseFileTransfer(", "// MARK: - Network Diagnostics")
    def captured_bulk_calls(source):
        # Count actual UI call sites and require their immutable caller receipt argument.
        import re
        out = []
        for m in re.finditer(r"bridge\.(?:listRemoteDirPage|listRemoteDir|downloadRemoteFile|uploadLocalFile|startPortForward)\(", source):
            start = m.end(); depth = 1; end = start
            while end < len(source) and depth:
                if source[end] == "(": depth += 1
                elif source[end] == ")": depth -= 1
                end += 1
            out.append("receipt:" in source[start:end])
        return out
    bulk_ui_calls = captured_bulk_calls(mac_files + mac_forwards + files + ios_terminal_ui)
    checks = {
        "native headers identical incl new generation symbol": h.splitlines() == canonical.splitlines() and
            has(h, "qlink_client_connection_epoch", "QLINK_STATE_CONNECTING_PROGRESS", "qlink_client_disconnect_desktop", "qlink_client_transport_attempt"),
        "Rust produces, Swift consumes request + attempt + session": has(rust, '"connection_lifecycle"', '"connection_epoch"', '"transport_attempt"') and
            has(bridge, "qlink_client_connection_epoch(h)", "desktopEventFence.bind(epoch)", "desktopEventFence.accepts(obj)"),
        "phase detail cannot reset media": has(stage, "statusText") and "resetForNewSession" not in stage,
        "typed connection gate holds pending core attempt and progress": has(bridge,
            "@Published private(set) var connectionAttemptActive = false", "if connectionAttemptActive != active") and
            has(start, "if isCoreReady", inactive, active, "pendingConnectRequest = PendingConnectRequest") and
            has(outer_start, active) and has(stage, active, "if !bridge.isConnected"),
        "transport close is retry/backoff until typed termination": has(lifecycle,
            "desktopEventFence.update(stamp)", "desktopEventFence.isClosed", active, "desktopTransportUnavailable()") and
            has(bridge, "isClosed: Bool { isBound && stamp?.epoch == expected", "value.follows(stamp)") and
            has(outer_ready, inactive) and has(outer_error, inactive, "ticket.revoke()", "desktopTicket = nil") and
            has(outer_end, inactive, "ticket.revoke()", "desktopTicket = nil") and has(close, inactive, "desktopTicket?.revoke()"),
        "host version cannot survive new transport or explicit disconnect": has(host_reset,
            'hostAppVersion = ""', 'lastUpdateResult = ""', 'hostOsPlatform = ""') and
            "hostStatusMessageSeq =" not in host_reset and has(outer_start, "desktopTransportUnavailable()") and
            has(start, "clearDesktopHostStatus()", "desktopEventFence = DesktopEventFence()") and has(close, "clearDesktopHostStatus()"),
        "new version comes from fenced current host metadata": has(bridge,
            "@Published private(set) var hostAppVersion", "desktopEventFence.accepts(obj)") and
            has(host_status, 'obj["host_app_version"] as? String', "!appVer.trimmingCharacters", "hostAppVersion = appVer"),
        "native ticket bounded to desktop request": has(bridge, 'UnsafeMutableRawPointer(bitPattern: ticket.id)',
            "DesktopCallbackTicket.lookup(ud)", "ticket.withMedia", "bridge.desktopTicket === ticket", "desktopTicket?.revoke()"),
        "actual boundary precedes main-queue delivery": has(bridge, "ticket.transition(up: false)", "transportUp != up", "active && transportUp"),
        "Apple renderer not receive/submit fallback": has(pres, "renderedFps ?? 0") and "submittedFps" not in pres and
            has(bridge, "loadVideoPerformanceMetrics", "m.totalNumberOfFrames - m.numberOfDroppedFrames", "rendererCadence.observe"),
        "nil, 0 and stale are distinct UI paths": has(ui, "fresh ?", "t.renderedFps.map", "估算帧延时") and "硬编/硬解" not in section(ui, "private var networkStatusPage:", "private func kv"),
        "gestures do not flush the media pipeline": "_viewportGestureActive" not in layer and "setViewportGestureActive" not in layer and
            has(layer, "if waitingForKeyframe && !isIdr", "if !layer.isReadyForMoreMediaData", "layer.requiresFlushToResumeDecoding"),
        "PTY ready/output/error bound to operation": has(terminal, 'case "pty_ready":', 'case "pty_output":', "!chunk.isEmpty", "ptyConnected = true") and
            has(bridge, "ptyEventFence.accepts(kind: kind, event: obj)", "ptyRequestGeneration == generation") and
            has(pty_fence, "epoch == acceptedEpoch", "sid == sessionId"),
        "PTY caller ticket bound before native open and close has separate generation": has(pty_open,
            "let closingTicket = advancePtyRequestGeneration()", "qlink_client_pty_close_with_ticket(h, closingTicket)",
            "let generation = advancePtyRequestGeneration()", "ptyEventFence.begin(ticket: generation, sessionId: sessionId)",
            "qlink_client_pty_open_with_ticket(h, cHub, cTarget, cSid, cols, rows, forceRelay, generation)") and
            pty_open.index("ptyEventFence.invalidate()") < pty_open.index("qlink_client_pty_close_with_ticket(h, closingTicket)") < pty_open.index("ptyEventFence.begin(") < pty_open.index("qlink_client_pty_open_with_ticket(") and
            has(h, "qlink_client_pty_open_with_ticket", "qlink_client_pty_close_with_ticket", "uint64_t request_ticket") and has(rust, "request_ticket: u64", 'event["request_ticket"]'),
        "PTY gate rejects missing, legacy and stale-caller ticket": has(pty_fence, "guard requestTicket != 0", 'positive("request_ticket")',
            "ticket == requestTicket", 'positive("pty_epoch")', "epoch > latestEpoch", "acceptedEpoch == nil") and
            "ptySawEpoch" not in bridge and "qlink_client_pty_open(h," not in bridge,
        "PTY close/exit/error invalidate ticket before more events": has(pty_fence, 'case "pty_error", "pty_exit":', "invalidate()", "requestTicket = 0") and
            has(pty_close, "advancePtyRequestGeneration()", "ptyEventFence.invalidate()", "qlink_client_pty_close_with_ticket(h, closingTicket)") and
            pty_close.index("ptyEventFence.invalidate()") < pty_close.index("qlink_client_pty_close_with_ticket(h, closingTicket)") and
            has(close, "if closeAllTools", "closePty()"),
        "PTY write resize and close match original caller/owner not latest target": has(pty_io, "let ticket = ptyEventFence.requestTicket",
            "qlink_client_pty_write_with_ticket(h, $0, ticket)", "qlink_client_pty_resize_with_ticket(h, cols, rows, ticket)", "ptyCallerMatches(") and
            has(pty_owner, "self.targetId != targetId", "self.owner != owner", "self.requestTicket != requestTicket") and
            has(pty_close, "requireActiveTicket: false") and has(bridge, "identity.matches(targetId:", "ptyEventFence.requestTicket != requestTicket"),
        "both Apple terminal views bind owner ticket and filter stale output": has(ios_terminal_ui, "terminalOwner = UUID()", "bridge.openPtyTicket(",
            "owner: terminalOwner, requestTicket: ticket", 'ownsOutput ? bridge.ptyOutput : ""', "closeOwnedTerminal()") and
            has(mac_terminal_ui, "terminalOwner = UUID()", "bridge.openPtyTicket(", "owner: terminalOwner, requestTicket: ticket", 'ownsView ? bridge.ptyOutput : ""', "attachTask?.cancel()", "bridge.closePty(owner: terminalOwner, requestTicket: terminalRequestTicket)"),
        "PTY immediate exit/failure cannot display perpetual connecting": has(bridge, "var ptyPhase: PtySessionPhase", "ptyPhase = .opening", "ptyPhase = .ready", "ptyPhase = .failed", "ptyPhase = .exited") and
            has(ios_terminal_ui, "bridge.ptyPhase == .exited", "bridge.ptyPhase == .failed"),
        "desktop-only disconnect preserves tools while explicit logout revokes old scope": has(close,
            "if closeAllTools", "qlink_client_disconnect_desktop(h)", "qlink_client_disconnect(h)", "toolAccountScope.revoke()", "closePty()", "eventTicket?.revoke()", "activeFileTransfer = nil") and
            has(bridge, "guard bridge.eventTicket === token", "scope === toolAccountScope", "guard scope.isActive", "awaitToolAccountBarrier(receipt, handle: h)") and
            has(rust, "emit_event_json_for_registration", "close_forwards_bound_to") and has(mac_account, "bridgeRef?.disconnectAll()") and has(mac_app, "bridge.disconnectAll()") and has(ios_root, "bridge.disconnectAll()"),
        "assist code commands use captured challenge not new transport": has(bridge, "struct AssistChallengeReceipt: Hashable", "var assistChallengeReceipt: AssistChallengeReceipt?",
            "AssistChallengeReceipt.read(obj)", "assistChallengeReceipt == challenge", "qlink_client_submit_assist_code_for_transport(", "challenge.challengeGeneration") and
            "qlink_client_submit_assist_code(h," not in bridge and has(ios_workspace, "presenting: presentedAssistChallenge", "submitAssistCode(assistCodeDraft, challenge: receipt)") and has(mac_remote, "submitAssistCode(code, challenge: displayed)"),
        "native decoder feedback has immutable lane before submission": has(bridge, "final class DesktopMediaLane", "mediaLane?.revoke()",
            "qlink_client_transport_attempt(h, epoch)", "ticket.withMediaLane", "videoController.hasSubmittedFrame(on: connectedLane)") and
            has(scoped_feedback, "qlink_client_request_idr_for_transport", "qlink_client_request_codec_fallback_for_transport",
                "qlink_client_record_decode_present_for_transport", "qlink_client_record_local_drop_for_transport") and
            has(layer, "pendingUnits.append((annexB, independent, rtpTs90k, generation, codec, lane))", "consumerMediaLane = unit?.5", "activeMediaLane === lane", "onFirstFrameSubmitted?(lane)", "onDecodeSubmit?(lane,", "self.isCurrentMediaLane(lane)") and
            has(bridge, "mediaCallbacks.onTransportStarted?(lane)", "mediaCallbacks.onTransportEnded?()"),
        "Host resolution receipt never built from cached telemetry": has(receipt_reader, 'u32("host_reported_active_width")', 'u32("host_reported_active_height")', 'u32("host_reported_active_display")', 'event["host_reported_encoder_name"]') and
            has(rust, '"host_reported_active_width": st.active_width', '"host_reported_active_height": st.active_height', '"host_reported_encoder_name": st.encoder_name') and
            has(host_status, "HostResolutionReceipt.read(obj", "!parsed.isEmpty") and has(host_reset, "updateHostResolutionReceipt(nil)"),
        "sample resolution measured from actual clean aperture and accepted enqueue": has(layer,
            "usePixelAspectRatio: false, useCleanAperture: true", "layer.enqueue(sampleBuf)", "_submittedVideoReceipt = encodedFormatSize.map", "submittedMediaLane = lane", "generation == expectedGen, activeMediaLane === lane") and
            layer.index("layer.enqueue(sampleBuf)") < layer.index("_submittedVideoReceipt = encodedFormatSize.map") and
            has(layer, "guard stillCurrent else", "if paramChanged || formatDesc == nil"),
        "resolution UI unknown does not fabricate native output or 1080p display": has(ui, "isNativeConfirmed", "store.confirmedResolutionDisplay(bridge: bridge)", "active: isNativeConfirmed") and
            has(resolution, "hostNativeW", "reportedModes", "it.4 == nil && activeDisp == nil") and 'device_name: "DISPLAY1"' not in resolution and
            has(ios_store, "hostResolutionReceipt", "submittedVideoReceipt") and "active: !isSrActive" not in ui,
        "tool requests pin original account generation before native dispatch": has(tools_scope,
            "fileprivate final class ToolAccountScope", "generation != UInt64.max", "pinnedGeneration == generation", "nativeGenerationAtCapture") and
            has(tools_barrier, "let scope = owner?.scope ?? toolAccountScope", "scope === toolAccountScope", "guard isToolsRequestCurrent(receipt)", "qlink_client_tools_generation(handle)", "receipt.scope.bind(generation)") and
            tools_barrier.index("guard isToolsRequestCurrent(receipt)") < tools_barrier.index("qlink_client_tools_generation(handle)") and
            has(close, "nextScope.bind(qlink_client_tools_generation(h))", "qlink_client_disconnect(h)"),
        "all four async Apple bulk entries carry exact captured native generation": has(bulk,
            "receipt: ToolRequestReceipt", "let toolsGeneration = try await awaitToolAccountBarrier(receipt, handle: h)",
            "qlink_client_port_forward_start_for_tools_generation(h, cHub, cTarget, localPort, cRHost, remotePort, forceRelay, &buf, buf.count, toolsGeneration)",
            "qlink_client_list_dir_page_for_tools_generation(h, cHub, cTarget, cPath, cursor, limit, cQuery, forceRelay, toolsGeneration)",
            "qlink_client_file_download_for_tools_generation(h, cHub, cTarget, cRemote, cLocal, forceRelay, &err, err.count, toolsGeneration)",
            "qlink_client_file_upload_for_tools_generation(h, cHub, cTarget, cLocal, cRemote, forceRelay, &err, err.count, toolsGeneration)") and
            bulk.count("let toolsGeneration = try await awaitToolAccountBarrier(receipt, handle: h)") == 4 and
            all(old not in bulk for old in ("qlink_client_port_forward_start(h,", "qlink_client_list_dir_page(h,", "qlink_client_file_download(h,", "qlink_client_file_upload(h,")),
        "all Apple bulk UI calls use receipt and old window cannot recapture new owner": len(bulk_ui_calls) == 14 and all(bulk_ui_calls) and
            has(mac_files, "State(initialValue: bridge.captureToolsRequestReceipt())", "toolsReceipt: ToolRequestReceipt", "previous?.toolsReceipt", "receipt: owner.toolsReceipt", "receipt: ctx.toolsReceipt", "ownedBy: viewToolsReceipt") and
            has(mac_forwards, "State(initialValue: bridge.captureToolsRequestReceipt())", "ownedBy: viewToolsReceipt") and
            has(files, "State(initialValue: bridge.captureToolsRequestReceipt())", "ownedBy: viewToolsReceipt") and
            has(ios_terminal_ui, "State(initialValue: bridge.captureToolsRequestReceipt())", "ownedBy: viewToolsReceipt"),
        "pause and stop reject stale row generation instead of operating on current account": has(forward_stop,
            "let generation = entry.toolsGeneration", "toolAccountScope.nativeGeneration == generation", "$0.operationID == entry.operationID", "qlink_client_port_forward_stop_for_tools_generation(h, entry.localPort, generation)") and
            has(pause, "let generation = progress.toolsGeneration", "toolAccountScope.nativeGeneration == generation", "active.toolsGeneration == generation", "active.remotePath == progress.remotePath", "qlink_client_file_pause_for_tools_generation(h, generation)") and
            has(mac_files, "bridge.pauseFileTransfer(prog)", "prog.toolsGeneration == nil") and has(mac_forwards, "bridge.stopPortForward(entry)", "entry.toolsGeneration == nil") and
            has(files, "bridge.pauseFileTransfer(prog)", "prog.toolsGeneration == nil") and has(ios_terminal_ui, "bridge.stopPortForward(pf)", "pf.toolsGeneration == nil"),
        "native progress and cancelled directory scopes cannot spill into replacement account": has(bridge,
            'obj["tools_generation"] as? NSNumber', "toolAccountScope.nativeGeneration == generation", 'parsed.error_kind == "scope_changed"') and
            has(mac_files, "!(p2pError is CancellationError)", "bridge.isToolsRequestCurrent(toolsReceipt)") and
            has(files, "if error is CancellationError", "bridge.isToolsRequestCurrent(receipt)") and has(rust, '"tools_generation"', "qlink_client_tools_generation", "qlink_client_file_pause_for_tools_generation"),
        "denial precedes fallback and empty UI": has(files, 'if p2pErrKind != "permission_denied"', "} else if loading && entries.isEmpty",
            "hasListedDirectory && filteredEntries.isEmpty", "if listing.permissionNeeded {"),
        "malformed listing cannot default empty": has(bridge, "entries = try c.decode([RemoteDirEntry].self") and
            has(agent, "guard decoded.entries != nil || decoded.permission_needed == true"),
        "stale pagination cannot mutate newer loading state": bool(stale_page) and "return" in stale_page and
            "loadingMore" not in stale_page and "guard loadSeq == reqSeq, activeDeviceId == targetId else { return }" in section(more, "} catch {", "if loadSeq == reqSeq"),
        "resume identity scoped to peer and revision": has(files, "String(entry.modified_unix_s)", "SHA256.hash(data: encoded)",
            "paused.targetId == activeDeviceId") and has(resume, "activeDeviceId == task.targetId", "targetId: task.targetId"),
        "atomic replacement preserves prior file on move failure": "replaceItemAt(finalURL, withItemAt: partURL)" in files and
            "removeItem(at: finalURL)" not in files,
        "confirmations cannot apply to a different device/path": has(confirmed, "request.owner == actionOwner") and
            has(files, "pendingUploadOwner = actionOwner", "pendingCreateOwner = actionOwner"),
    }
    for name, ok in checks.items():
        print(("PASS" if ok else "FAIL") + ": " + name)
    passed = sum(checks.values())
    print(f"{passed}/{len(checks)} static contracts; Swift SDK compilation and devices NOT covered")
    raise SystemExit(0 if passed == len(checks) else 1)


if __name__ == "__main__":
    main()
