//! Test-only completion timing. Keep payload sizes, packet counts and all
//! existing queue thresholds unchanged. No native codec or display is involved.
use qlink_media::pacer::DatagramSink;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

// Each test enqueues at most six seconds of 60 Hz frames, with no NACK or
// retransmission in the synthetic source. Count entry into the QUIC API
// separately from actual arrival at the sink. Successful enqueue is not an ACK.
#[derive(Default)]
struct Dispatch {
    attempted: AtomicUsize,
    accepted: AtomicUsize,
}

pub(super) struct Source {
    frames: Vec<(Instant, usize)>,
    dispatched: Arc<[Dispatch]>,
}

impl Source {
    pub fn push(&mut self, shards: usize) {
        assert!(self.frames.len() < self.dispatched.len());
        self.frames.push((Instant::now(), shards));
    }
}

pub(super) fn sender(conn: quinn::Connection) -> (Source, DatagramSink) {
    let dispatched: Arc<[Dispatch]> = (0..512).map(|_| Dispatch::default()).collect();
    let sink = Arc::clone(&dispatched);
    let source = Source {
        frames: Vec::with_capacity(360),
        dispatched,
    };
    let send: DatagramSink = Arc::new(move |pkt| {
        let frame = u64::from_be_bytes(pkt[1..9].try_into().unwrap()) as usize;
        let d = &sink[frame];
        d.attempted.fetch_add(1, Ordering::Relaxed);
        if conn.send_datagram(pkt).is_ok() {
            d.accepted.fetch_add(1, Ordering::Relaxed);
        }
    });
    (source, send)
}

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
        source: &Source,
        start: Instant,
        end: Instant,
        bytes: usize,
        queue_p95: f64,
    ) {
        // Both workers stop at bulk completion. Only grade frames for which
        // the full 100 ms observation period was available before shutdown.
        let mut times = Vec::new();
        let mut eligible = 0;
        let mut not_dispatched = 0;
        let mut rejected = 0;
        let mut accepted_not_seen = 0;
        let mut first_incomplete = None;
        for (frame, &(tx, shards)) in source.frames.iter().enumerate() {
            if end.saturating_duration_since(tx) < Duration::from_millis(100) {
                continue;
            }
            eligible += 1;
            if let Some(rx) = self.0.get(frame).and_then(|f| f.received) {
                if rx <= end {
                    times.push(rx.duration_since(tx).as_micros() as u64);
                    continue;
                }
            }
            let attempts = source.dispatched[frame].attempted.load(Ordering::Relaxed);
            let accepted = source.dispatched[frame].accepted.load(Ordering::Relaxed);
            let seen = self
                .0
                .get(frame)
                .map_or(0, |slot| slot.mask.count_ones() as usize);
            assert!(seen <= accepted && accepted <= attempts && attempts <= shards);
            not_dispatched += shards - attempts;
            rejected += attempts - accepted;
            accepted_not_seen += accepted - seen;
            if first_incomplete.is_none() {
                first_incomplete = Some(serde_json::json!({
                    "frame": frame, "shards": shards, "attempts": attempts, "accepted": accepted,
                    "seen": seen, "age_at_stop_us": end.duration_since(tx).as_micros()
                }));
            }
        }
        times.sort_unstable();
        assert!(!times.is_empty(), "no complete frame during bulk transfer");
        let p = |n: usize| times[(times.len() * n).div_ceil(100) - 1];
        let ms = end.duration_since(start).as_secs_f64() * 1000.;
        let data = serde_json::json!({
            "direction":direction,"bytes":bytes,"bulk_ms":ms,
            "bulk_kbps":bytes as f64 * 8. / ms,"queue_p95_ms":queue_p95,
            "sent":source.frames.len(),"eligible":eligible,"complete":times.len(),
            "missing_frames":eligible - times.len(), "first_incomplete":first_incomplete,
            "not_dispatched_shards":not_dispatched,"rejected_shards":rejected,
            "accepted_not_seen_shards":accepted_not_seen,
            "over_100ms_or_missing":eligible - times.partition_point(|&t| t <= 100_000),
            "frame_p50_us":p(50),"frame_p95_us":p(95),"frame_p99_us":p(99)
        });
        println!("C1_RECEIPTS {data}");
    }
}
