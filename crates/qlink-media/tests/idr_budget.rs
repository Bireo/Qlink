//! 验证 IDR 帧扩散窗口按线速计算，解除关键帧洪泛死循环。
//!
//! 旧行为：`is_keyframe` 上限钉死在 28 ms，一个 300 KB 的 IDR 在 12 Mbps 中继上
//! 需要约 200 ms 的线上时间，却被压缩进 28 ms → 瞬时 7 倍超发 → 路径队列全溢 →
//! IDR 分片成批丢失 → 接收侧等不齐 → 再要一个 IDR。正反馈死循环。

use qlink_media::pacer::MicroPacer;
use std::time::Duration;

#[test]
fn keyframe_spread_covers_wire_time_on_slow_links() {
    // 300 KB IDR over a 12 Mbps relay needs ~200 ms of wire time.
    let spread = MicroPacer::compute_spread_window(300 * 1024, 12_000, true);
    assert!(
        spread >= Duration::from_millis(150),
        "300KB IDR at 12Mbps must be spread over >=150ms, got {spread:?}"
    );
    // ...and must still fit the receiver's 320ms keyframe assembly budget.
    assert!(
        spread <= Duration::from_millis(220),
        "keyframe spread must stay within the KEYFRAME_EXPIRE budget, got {spread:?}"
    );
}

#[test]
fn small_keyframe_on_fast_link_stays_prompt() {
    let spread = MicroPacer::compute_spread_window(40 * 1024, 40_000, true);
    assert!(
        spread <= Duration::from_millis(16),
        "small LAN IDR must stay fast, got {spread:?}"
    );
}

#[test]
fn pframe_spread_never_exceeds_a_frame_interval_budget() {
    let spread = MicroPacer::compute_spread_window(120 * 1024, 2_000, false);
    assert!(
        spread <= Duration::from_millis(16),
        "P-frames must stay tight, got {spread:?}"
    );
}

#[test]
fn wire_speed_below_floor_is_clamped() {
    // 低于 1 Mbps 的地板：仍然不能超出关键帧预算。
    let spread = MicroPacer::compute_spread_window(100_000, 500, true);
    assert!(
        spread <= Duration::from_millis(220),
        "sub-floor link must still respect the keyframe budget, got {spread:?}"
    );
}
