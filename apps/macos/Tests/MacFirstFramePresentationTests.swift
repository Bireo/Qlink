import XCTest
@testable import Qlink

final class MacFirstFramePresentationTests: XCTestCase {
    private func presentation(status: String = "", connected: Bool = false,
                              attempt: Bool = false, challenge: Bool = false,
                              authError: String? = nil, capture: String = "") -> MacFirstFramePresentation {
        MacFirstFramePresentation.resolve(status: status, connected: connected,
                                          attemptActive: attempt, authChallenge: challenge,
                                          authError: authError, captureReason: capture)
    }

    func testCaptureAndEncoderFailuresAreTerminalWithoutRawCodes() {
        let capture = presentation(connected: true, capture: "capture_start_failed:capture_open:display=2")
        let encoder = presentation(connected: true, capture: "capture_start_failed:encoder_open:display=1")
        XCTAssertTrue(capture.terminal)
        XCTAssertTrue(encoder.terminal)
        XCTAssertEqual(capture.primaryText, "被控端画面采集无法启动")
        XCTAssertEqual(encoder.primaryText, "被控端视频编码器无法启动")
        XCTAssertNil(capture.errorMessage)
        XCTAssertNil(encoder.errorMessage)
        let unknown = presentation(connected: true, capture: "capture_start_failed:future_stage:display=6")
        XCTAssertTrue(unknown.terminal)
        XCTAssertEqual(unknown.primaryText, "被控端视频启动失败")
    }

    func testRecoverableCaptureWarningsDoNotInventTerminalFailure() {
        let warning = presentation(connected: true, capture: "first_frame_timeout:display=0")
        let noEncoder = presentation(connected: true, capture: "first_frame_timeout:no_encoder:display=1")
        let unlock = presentation(connected: true, capture: "winlogon_requires_service")
        XCTAssertFalse(warning.terminal)
        XCTAssertFalse(noEncoder.terminal)
        XCTAssertFalse(unlock.terminal)
        XCTAssertEqual(warning.primaryText, "被控端画面采集超时")
        XCTAssertEqual(noEncoder.primaryText, "被控端视频编码器暂未就绪")
        XCTAssertEqual(unlock.primaryText, "被控端需要系统服务权限")
        XCTAssertFalse(presentation(connected: true).terminal)
    }

    func testTypedConnectionStateNotLocalizedWordsDeterminesEnd() {
        XCTAssertFalse(presentation(status: "线路探测失败，正在重试", attempt: true).terminal)
        XCTAssertTrue(presentation(status: "连接已结束").terminal)
        XCTAssertTrue(presentation().terminal)
        XCTAssertFalse(presentation(attempt: true).terminal)
    }

    func testCurrentAuthChallengeTakesPrecedenceAndPreservesExistingError() {
        let auth = presentation(status: "验证中", challenge: true, authError: "请重新输入",
                                capture: "capture_start_failed:encoder_open:display=1")
        XCTAssertFalse(auth.terminal)
        XCTAssertEqual(auth.primaryText, "验证中")
        XCTAssertEqual(auth.errorMessage, "请重新输入")
        let rejected = presentation(status: "连接已结束", authError: "验证未通过")
        XCTAssertTrue(rejected.terminal)
        XCTAssertEqual(rejected.primaryText, "验证未通过")
        XCTAssertNil(rejected.errorMessage)
    }

    func testStaleCaptureReasonCannotBecomeTerminalOnNewTransportAttempt() {
        let stale = presentation(status: "新连接", attempt: true,
                                 capture: "capture_start_failed:encoder_open:display=1")
        XCTAssertFalse(stale.terminal)
        XCTAssertEqual(stale.primaryText, "新连接")
    }

    func testOnlyCurrentProducerTerminalFailureCanCoverAnEarlierFrame() {
        let fatal = "capture_start_failed:encoder_open:display=1"
        XCTAssertTrue(MacFirstFramePresentation.shouldShow(hasFirstFrame: false, connected: false, captureReason: ""))
        XCTAssertTrue(MacFirstFramePresentation.shouldShow(hasFirstFrame: true, connected: true, captureReason: fatal))
        XCTAssertFalse(MacFirstFramePresentation.shouldShow(hasFirstFrame: true, connected: false, captureReason: fatal))
        XCTAssertFalse(MacFirstFramePresentation.shouldShow(hasFirstFrame: true, connected: true, captureReason: "first_frame_timeout:display=0"))
        XCTAssertFalse(MacFirstFramePresentation.shouldShow(hasFirstFrame: true, connected: true, captureReason: "unknown"))
        XCTAssertFalse(MacFirstFramePresentation.shouldShow(hasFirstFrame: true, connected: true, captureReason: ""))
    }

    func testAssistDraftDoesNotFollowAReplacementChallenge() {
        let a = AssistChallengeReceipt(connectionEpoch: 5, transportAttempt: 2, challengeGeneration: 1)
        let b = AssistChallengeReceipt(connectionEpoch: 5, transportAttempt: 2, challengeGeneration: 2)
        var owner = MacAssistDraftOwner<AssistChallengeReceipt>()
        XCTAssertTrue(owner.synchronize(to: a))
        XCTAssertTrue(owner.permitsSubmission(displayed: a, latest: a, required: true))
        XCTAssertFalse(owner.isCurrent(displayed: a, latest: b, required: true))
        XCTAssertFalse(owner.permitsSubmission(displayed: a, latest: b, required: true))
        XCTAssertTrue(owner.synchronize(to: b))
        XCTAssertFalse(owner.clear(for: a))
        XCTAssertEqual(owner.receipt, b)
        XCTAssertTrue(owner.permitsSubmission(displayed: b, latest: b, required: true))
    }

    func testAssistReceiptRequiresEveryTransportIdentityField() {
        let a = AssistChallengeReceipt(connectionEpoch: 1, transportAttempt: 1, challengeGeneration: 1)
        let otherEpoch = AssistChallengeReceipt(connectionEpoch: 2, transportAttempt: 1, challengeGeneration: 1)
        let otherAttempt = AssistChallengeReceipt(connectionEpoch: 1, transportAttempt: 2, challengeGeneration: 1)
        let otherChallenge = AssistChallengeReceipt(connectionEpoch: 1, transportAttempt: 1, challengeGeneration: 2)
        var owner = MacAssistDraftOwner<AssistChallengeReceipt>()
        owner.synchronize(to: a)
        for stale in [otherEpoch, otherAttempt, otherChallenge] {
            XCTAssertFalse(owner.permitsSubmission(displayed: a, latest: stale, required: true))
            XCTAssertFalse(owner.permitsSubmission(displayed: stale, latest: a, required: true))
            XCTAssertFalse(owner.clear(for: stale))
        }
        XCTAssertFalse(owner.permitsSubmission(displayed: a, latest: a, required: false))
        XCTAssertFalse(owner.permitsSubmission(displayed: a, latest: nil, required: true))
    }

    func testAssistDraftPreservedOnlyForTheSameUnacceptedChallenge() {
        let a = AssistChallengeReceipt(connectionEpoch: 2, transportAttempt: 3, challengeGeneration: 4)
        var owner = MacAssistDraftOwner<AssistChallengeReceipt>()
        XCTAssertTrue(owner.synchronize(to: a))
        XCTAssertFalse(owner.synchronize(to: a))
        // Same native challenge still owns the draft following a queue rejection.
        XCTAssertTrue(owner.permitsSubmission(displayed: a, latest: a, required: true))
        // Accepted send consumes our draft, but is not itself authentication success.
        XCTAssertTrue(owner.clear(for: a))
        XCTAssertFalse(owner.permitsSubmission(displayed: a, latest: a, required: true))
        XCTAssertFalse(owner.clear(for: a))
    }

    func testAssistCloseInvalidatesDraftAndDelayedCancellation() {
        let a = AssistChallengeReceipt(connectionEpoch: 2, transportAttempt: 1, challengeGeneration: 4)
        let b = AssistChallengeReceipt(connectionEpoch: 3, transportAttempt: 1, challengeGeneration: 1)
        var owner = MacAssistDraftOwner<AssistChallengeReceipt>()
        owner.synchronize(to: a)
        XCTAssertTrue(owner.synchronize(to: nil))
        XCTAssertFalse(owner.isCurrent(displayed: a, latest: nil, required: false))
        XCTAssertFalse(owner.permitsSubmission(displayed: a, latest: a, required: true))
        owner.synchronize(to: b)
        XCTAssertFalse(owner.isCurrent(displayed: a, latest: b, required: true))
        XCTAssertFalse(owner.clear(for: a))
        XCTAssertEqual(owner.receipt, b)
    }
    func testRecoveredCaptureUsesExistingConnectionStatusWithoutExtraText() {
        let recovered = presentation(status: "正在同步远程画面...", connected: true)
        XCTAssertFalse(recovered.terminal)
        XCTAssertEqual(recovered.primaryText, "正在同步远程画面...")
        XCTAssertNil(recovered.errorMessage)
    }
}