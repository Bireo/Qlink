//! Storage and recovery for conventional video shards. All code here is local to
//! a single frame. The wire representation is owned by reed-solomon-simd.
use bytes::{Bytes, BytesMut};
use reed_solomon_simd::ReedSolomonDecoder;
use std::collections::BTreeMap;

/// A decoder typically has one frame being displayed and one being decoded.
/// Keep a spare for assembly. A slot can only be reclaimed after *all* readers
/// of the previous frozen Bytes have finished. No cross-session global pool.
#[derive(Default)]
pub(super) struct FrameBuffers {
    slots: [BytesMut; 3],
    next: usize,
}

impl FrameBuffers {
    const MAX_CACHED: usize = 256 * 1024;

    fn take(&mut self, bytes: usize) -> BytesMut {
        if bytes > Self::MAX_CACHED {
            return BytesMut::with_capacity(bytes);
        }
        for slot in &mut self.slots {
            if slot.try_reclaim(bytes) {
                return slot.split_off(0);
            }
        }
        let slot = &mut self.slots[self.next];
        *slot = BytesMut::with_capacity(bytes.next_power_of_two());
        let frame = slot.split_off(0);
        self.next = (self.next + 1) % self.slots.len();
        frame
    }
}

/// Most frames arrive in order. Keep that prefix dense, without allocating a
/// full vector for a late shard of a large frame that may never complete.
#[derive(Default)]
pub(super) struct DataShards {
    prefix: Vec<Bytes>,
    later: BTreeMap<usize, Bytes>,
}

impl DataShards {
    pub(super) fn insert(&mut self, index: usize, payload: Bytes, k: usize) {
        if index == self.prefix.len() {
            if self.prefix.is_empty() {
                self.prefix.reserve_exact(k.min(64));
            }
            self.prefix.push(payload);
            while !self.later.is_empty() {
                let Some(next) = self.later.remove(&self.prefix.len()) else {
                    break;
                };
                self.prefix.push(next);
            }
        } else if index > self.prefix.len() {
            self.later.entry(index).or_insert(payload);
        }
        // Retransmissions always leave the first copy untouched.
    }

    pub(super) fn len(&self) -> usize {
        self.prefix.len() + self.later.len()
    }

    pub(super) fn missing(&self, end: usize) -> impl Iterator<Item = usize> + '_ {
        (self.prefix.len()..end).filter(|idx| !self.later.contains_key(idx))
    }

    fn get(&self, index: usize) -> Option<&Bytes> {
        self.prefix.get(index).or_else(|| self.later.get(&index))
    }

    fn iter(&self) -> impl Iterator<Item = (usize, &Bytes)> {
        self.prefix
            .iter()
            .enumerate()
            .chain(self.later.iter().map(|(&i, b)| (i, b)))
    }

    /// One missing original and one repair shard are common on video calls.
    /// Re-encode the received originals with the missing slot zeroed. XORing
    /// this parity with the received parity leaves just the missing shard's
    /// contribution. The coefficient comes from the same encoder, using a
    /// single unit symbol in that slot (no assumptions about the code matrix).
    fn recover_one(&self, k: usize, m: usize, parity_index: usize, parity: &[u8]) -> Option<Bytes> {
        use reed_solomon_simd::engine::{tables, GF_MODULUS};
        use reed_solomon_simd::ReedSolomonEncoder;

        // The dense prefix ends at the first hole, and there is only one.
        let missing = self.prefix.len();
        let mut encoder = ReedSolomonEncoder::new(k, m, 2).ok()?;
        for index in 0..k {
            encoder
                .add_original_shard([u8::from(index == missing), 0])
                .ok()?;
        }
        let coefficient = {
            let result = encoder.encode().ok()?;
            u16::from_le_bytes(result.recovery(parity_index)?.try_into().ok()?)
        };
        if coefficient == 0 {
            return None;
        }

        let mut restored = vec![0; parity.len()];
        encoder.reset(k, m, parity.len()).ok()?;
        for index in 0..k {
            let shard = if index == missing {
                &restored[..]
            } else {
                self.get(index)?.as_ref()
            };
            encoder.add_original_shard(shard).ok()?;
        }
        let result = encoder.encode().ok()?;
        let recomputed = result.recovery(parity_index)?;
        let tables = tables::get_exp_log();
        let inverse = GF_MODULUS - tables.log[coefficient as usize];

        // reed-solomon-simd 3.x lays out the low then high byte planes per
        // 64-byte chunk, including the final even-length partial chunk.
        for ((dst, received), known) in restored
            .chunks_mut(64)
            .zip(parity.chunks(64))
            .zip(recomputed.chunks(64))
        {
            let n = dst.len() / 2;
            for i in 0..n {
                let delta =
                    u16::from_le_bytes([received[i] ^ known[i], received[i + n] ^ known[i + n]]);
                let value = tables::mul(delta, inverse, &tables.exp, &tables.log);
                [dst[i], dst[i + n]] = value.to_le_bytes();
            }
        }
        Some(Bytes::from(restored))
    }

    /// Concatenate only the valid bytes. A one-shard frame can be delivered
    /// straight from the received datagram without copying its payload.
    pub(super) fn assemble(
        mut self,
        buffers: &mut FrameBuffers,
        parity: &BTreeMap<usize, Bytes>,
        k: usize,
        m: usize,
        shard_len: usize,
        frame_len: usize,
    ) -> Option<Bytes> {
        if frame_len == 0 || frame_len > k.checked_mul(shard_len)? {
            return None;
        }
        // For small and medium frames the full decoder's fixed setup cost
        // dominates a single erasure. Keep the general decoder for larger
        // frames, more than one loss, or an unsupported encoder layout.
        if self.len() + 1 == k
            && parity.len() == 1
            && k + m <= 128
            && shard_len <= 1420
            && shard_len % 2 == 0
        {
            let (&index, bytes) = parity.first_key_value()?;
            if let Some(restored) = self.recover_one(k, m, index, bytes) {
                self.insert(self.prefix.len(), restored, k);
            }
        }
        if self.prefix.len() == k {
            if k == 1 {
                let mut frame = self.prefix.pop()?;
                frame.truncate(frame_len);
                return Some(frame);
            }
            let mut frame = buffers.take(k * shard_len);
            for shard in &self.prefix {
                frame.extend_from_slice(shard);
            }
            frame.truncate(frame_len);
            return Some(frame.freeze());
        }

        // Use borrowed slices from the decoder. Avoid building a second map
        // and a separate owned allocation for every repaired shard.
        let mut decoder = ReedSolomonDecoder::new(k, m, shard_len).ok()?;
        for (index, bytes) in self.iter() {
            decoder.add_original_shard(index, bytes).ok()?;
        }
        for (&index, bytes) in parity {
            decoder.add_recovery_shard(index, bytes).ok()?;
        }
        let recovered = decoder.decode().ok()?;
        let mut frame = buffers.take(k * shard_len);
        for i in 0..k {
            frame.extend_from_slice(match self.get(i) {
                Some(data) => data.as_ref(),
                None => recovered.restored_original(i)?,
            });
        }
        frame.truncate(frame_len);
        Some(frame.freeze())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unordered_prefix_bridge_ignores_duplicate_shards() {
        let mut data = DataShards::default();
        data.insert(2047, Bytes::from_static(b"last"), 2048);
        assert_eq!(data.prefix.capacity(), 0);
        data.insert(1, Bytes::from_static(b"bar"), 2048);
        data.insert(1, Bytes::from_static(b"dup"), 2048);
        assert_eq!(data.missing(4).collect::<Vec<_>>(), [0, 2, 3]);
        data.insert(0, Bytes::from_static(b"foo"), 2048);
        data.insert(0, Bytes::from_static(b"dup"), 2048);
        assert_eq!(data.len(), 3);
        assert_eq!(data.prefix.len(), 2);
        assert_eq!(data.get(0).unwrap().as_ref(), b"foo");
        assert_eq!(data.get(1).unwrap().as_ref(), b"bar");
        assert_eq!(data.missing(4).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(data.missing(1).count(), 0);
    }

    #[test]
    fn received_single_shard_reuses_storage_and_removes_padding() {
        let mut data = DataShards::default();
        let payload = Bytes::from_static(b"abc\0");
        let ptr = payload.as_ptr();
        data.insert(0, payload, 1);
        let frame = data
            .assemble(&mut FrameBuffers::default(), &BTreeMap::new(), 1, 0, 4, 3)
            .unwrap();
        assert_eq!(ptr, frame.as_ptr());
        assert_eq!(frame.as_ref(), b"abc");
    }

    #[test]
    fn every_one_erasure_position_matches_the_original_including_byte_plane_tails() {
        // Use the reference public encoder so the fixture is independent of
        // Qlink's packetization. Include zero samples and compact tails.
        for (k, m) in [(1, 1), (2, 1), (3, 2), (7, 3), (11, 6), (17, 13)] {
            for n in [2, 4, 30, 62, 64, 66, 128, 512, 1094, 1100, 1410, 1420] {
                let originals: Vec<Bytes> = (0..k)
                    .map(|i| {
                        Bytes::from(
                            (0..n)
                                .map(|j| ((i * 171 + j * 37) % 256) as u8)
                                .collect::<Vec<_>>(),
                        )
                    })
                    .collect();
                let recovery = reed_solomon_simd::encode(k, m, &originals).unwrap();
                for missing in 0..k {
                    let mut data = DataShards::default();
                    for i in (0..k).rev() {
                        if i != missing {
                            data.insert(i, originals[i].clone(), k);
                        }
                    }
                    for (idx, parity) in recovery.iter().enumerate() {
                        let repaired = data.recover_one(k, m, idx, parity).unwrap();
                        assert!(
                            repaired == originals[missing],
                            "k={k} m={m} bytes={n} missing={missing} parity={idx}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn single_erasure_and_general_decoder_match_on_either_side_of_cutoff() {
        for (k, m) in [(1, 1), (30, 6), (99, 29), (100, 29), (151, 36)] {
            let n = 1094;
            let input: Vec<u8> = (0..n * k)
                .map(|i| ((i * 13 + i / 71) % 251) as u8)
                .collect();
            let parity = reed_solomon_simd::encode(k, m, input.chunks(n)).unwrap();
            for missing in [0, k / 2, k - 1] {
                for slot in [0, m / 2, m - 1] {
                    let mut data = DataShards::default();
                    for (i, shard) in input.chunks(n).enumerate() {
                        if i != missing {
                            data.insert(i, Bytes::copy_from_slice(shard), k);
                        }
                    }
                    let parity = BTreeMap::from([(slot, Bytes::copy_from_slice(&parity[slot]))]);
                    let output = data
                        .assemble(
                            &mut FrameBuffers::default(),
                            &parity,
                            k,
                            m,
                            n,
                            input.len() - 1,
                        )
                        .unwrap();
                    assert!(
                        output.as_ref() == &input[..input.len() - 1],
                        "k={k} m={m} missing={missing} parity={slot}"
                    );
                }
            }
        }
    }

    #[test]
    fn buffers_reuse_released_capacity_without_modifying_in_flight_frames() {
        let mut pool = FrameBuffers::default();
        let mut first = pool.take(32_820);
        first.resize(32_820, 12);
        let ptr = first.as_ptr();
        let displayed = first.freeze();
        let mut second = pool.take(32_820);
        second.resize(32_820, 13);
        assert_ne!(second.as_ptr(), ptr);
        assert!(displayed.iter().all(|b| *b == 12));
        drop(displayed);
        let mut third = pool.take(49_500);
        assert_eq!(third.as_ptr(), ptr);
        assert!(third.is_empty());
        third.resize(49_500, 14);
        assert!(second.iter().all(|b| *b == 13));
        let keep = second.freeze();
        for v in 0..30 {
            let mut busy = pool.take(32_820);
            busy.resize(32_820, v);
            assert!(keep.iter().all(|b| *b == 13));
        }
        let before = pool.next;
        drop(pool.take(FrameBuffers::MAX_CACHED + 1));
        assert_eq!(pool.next, before, "do not retain unusually large keyframes");
    }
}
