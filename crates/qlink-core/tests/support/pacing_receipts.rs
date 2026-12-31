//! Test-only completion timing. Keep payload sizes, packet counts and all
//! existing queue thresholds unchanged. No native codec or display is involved.
use std::time::{Duration, Instant};

#[derive(Default)]
struct Frame {
    mask: u128,
    received: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Receipts(Vec<Frame>);

pub(super) fn tag(pkt: &mut [u8], frame: u64, index: usize, count: usize) {
    assert!(index < count && count <= 128);
    pkt[1..9].copy_from_slice(&frame.to_be_bytes());
    pkt[9] = index as u8;
    pkt[10] = count as u8;
}

impl Receipts {
    pub fn record(&mut self, pkt: &[u8]) {
        let frame = u64::from_be_bytes(pkt[1..9].try_into().unwrap()) as usize;
        let index = pkt[9];
        let count = pkt[10];
        assert!(index < count && count <= 128);
        if self.0.len() <= frame {
            self.0.resize_with(frame + 1, Frame::default);
        }
        let slot = &mut self.0[frame];
        slot.mask |= 1u128 << index;
        if slot.received.is_none() && slot.mask.count_ones() == u32::from(count) {
            slot.received = Some(Instant::now());
        }
    }

    pub fn report(
        &self,
        direction: &str,
        sent: &[Instant],
        start: Instant,
        end: Instant,
        bytes: usize,
        queue_p95: f64,
    ) {
        // Both workers stop at bulk completion. Only grade frames for which
        // the full 100 ms observation period was available before shutdown.
        let mut times = Vec::new();
        let mut eligible = 0;
        for (frame, tx) in sent.iter().enumerate() {
            if end.saturating_duration_since(*tx) < Duration::from_millis(100) {
                continue;
            }
            eligible += 1;
            if let Some(rx) = self.0.get(frame).and_then(|f| f.received) {
                if rx <= end {
                    times.push(rx.duration_since(*tx).as_micros() as u64);
                }
            }
        }
        times.sort_unstable();
        assert!(!times.is_empty(), "no complete frame during bulk transfer");
        let p = |n: usize| times[(times.len() * n).div_ceil(100) - 1];
        let ms = end.duration_since(start).as_secs_f64() * 1000.;
        let data = serde_json::json!({
            "direction":direction,"bytes":bytes,"bulk_ms":ms,
            "bulk_kbps":bytes as f64 * 8. / ms,"queue_p95_ms":queue_p95,
            "sent":sent.len(),"eligible":eligible,"complete":times.len(),
            "over_100ms_or_missing":eligible - times.partition_point(|&t| t <= 100_000),
            "frame_p50_us":p(50),"frame_p95_us":p(95),"frame_p99_us":p(99)
        });
        println!("C1_RECEIPTS {data}");
    }
}
