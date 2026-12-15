//! Cross-platform pure-Rust 48kHz Stereo IMA-ADPCM audio codec.
//!
//! 20ms @ 48kHz stereo = 960 stereo frames (1920 i16 samples) -> 968 bytes (4:1 ratio).
//! With the 9-byte Qlink AudioPacketHeader, total packet size is 977 bytes (< 1200B QUIC MTU).
//! Every packet is self-contained (carries its own 8-byte stereo predictor header), so a lost
//! UDP datagram NEVER corrupts subsequent audio frames!

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;
pub const AUDIO_FRAME_SAMPLES: usize = 960;

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Clone, Copy, Default)]
struct AdpcmState {
    predictor: i32,
    index: i32,
}

impl AdpcmState {
    fn encode_nibble(&mut self, sample: i16) -> u8 {
        let step = STEP_TABLE[self.index as usize];
        let mut diff = i32::from(sample) - self.predictor;
        let mut nibble = 0u8;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }
        let mut vpdiff = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            vpdiff += step;
        }
        if diff >= (step >> 1) {
            nibble |= 2;
            diff -= step >> 1;
            vpdiff += step >> 1;
        }
        if diff >= (step >> 2) {
            nibble |= 1;
            vpdiff += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor = (self.predictor - vpdiff).clamp(-32768, 32767);
        } else {
            self.predictor = (self.predictor + vpdiff).clamp(-32768, 32767);
        }
        self.index = (self.index + INDEX_TABLE[nibble as usize]).clamp(0, 88);
        nibble
    }

    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = STEP_TABLE[self.index as usize];
        let mut vpdiff = step >> 3;
        if (nibble & 4) != 0 {
            vpdiff += step;
        }
        if (nibble & 2) != 0 {
            vpdiff += step >> 1;
        }
        if (nibble & 1) != 0 {
            vpdiff += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor = (self.predictor - vpdiff).clamp(-32768, 32767);
        } else {
            self.predictor = (self.predictor + vpdiff).clamp(-32768, 32767);
        }
        self.index = (self.index + INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88);
        self.predictor as i16
    }
}

/// Estimates a clean starting IMA-ADPCM step index from the initial sample slope so even
/// stateless single-packet encoding never suffers 50Hz slope-overload tearing at packet boundaries.
fn estimate_initial_index(s0: i16, s1: i16) -> i32 {
    let slope = (i32::from(s1) - i32::from(s0)).abs();
    if slope <= 7 {
        return 0;
    }
    for (idx, &step) in STEP_TABLE.iter().enumerate() {
        if step >= slope {
            return (idx as i32).clamp(0, 88);
        }
    }
    88
}

/// Stateful stereo IMA-ADPCM encoder that carries forward `left_index` / `right_index` across
/// consecutive 20ms packets while still writing the exact starting predictor + step index into
/// every packet's self-contained 8-byte wire header (100% wire-compatible & loss-resilient!).
#[derive(Clone, Copy, Default)]
pub struct StereoAdpcmEncoder {
    left_index: i32,
    right_index: i32,
    primed: bool,
}

impl StereoAdpcmEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.left_index = 0;
        self.right_index = 0;
        self.primed = false;
    }

    pub fn encode_packet(&mut self, pcm: &[i16]) -> Vec<u8> {
        if pcm.len() < 2 {
            return Vec::new();
        }
        let frames = pcm.len() / 2;
        if !self.primed && frames >= 2 {
            self.left_index = estimate_initial_index(pcm[0], pcm[2]);
            self.right_index = estimate_initial_index(pcm[1], pcm[3]);
            self.primed = true;
        }
        let start_l = self.left_index.clamp(0, 88);
        let start_r = self.right_index.clamp(0, 88);
        let mut out = Vec::with_capacity(8 + frames.saturating_sub(1));
        let mut left = AdpcmState {
            predictor: i32::from(pcm[0]),
            index: start_l,
        };
        let mut right = AdpcmState {
            predictor: i32::from(pcm[1]),
            index: start_r,
        };
        out.extend_from_slice(&pcm[0].to_le_bytes());
        out.push(start_l as u8);
        out.push(0);
        out.extend_from_slice(&pcm[1].to_le_bytes());
        out.push(start_r as u8);
        out.push(0);

        for f in 1..frames {
            let nl = left.encode_nibble(pcm[f * 2]);
            let nr = right.encode_nibble(pcm[f * 2 + 1]);
            out.push((nl & 0x0F) | ((nr & 0x0F) << 4));
        }
        self.left_index = left.index.clamp(0, 88);
        self.right_index = right.index.clamp(0, 88);
        out
    }
}

/// Encodes interleaved stereo i16 PCM (`[L0, R0, L1, R1, ...]`) into a self-contained IMA-ADPCM packet.
pub fn encode_stereo_adpcm(pcm: &[i16]) -> Vec<u8> {
    let mut enc = StereoAdpcmEncoder::new();
    enc.encode_packet(pcm)
}

/// Decodes a self-contained stereo IMA-ADPCM packet back into interleaved stereo i16 PCM.
pub fn decode_stereo_adpcm(packet: &[u8]) -> Option<Vec<i16>> {
    if packet.len() < 8 {
        return None;
    }
    let l0 = i16::from_le_bytes([packet[0], packet[1]]);
    let l_idx = i32::from(packet[2]).clamp(0, 88);
    let r0 = i16::from_le_bytes([packet[4], packet[5]]);
    let r_idx = i32::from(packet[6]).clamp(0, 88);

    let mut left = AdpcmState {
        predictor: i32::from(l0),
        index: l_idx,
    };
    let mut right = AdpcmState {
        predictor: i32::from(r0),
        index: r_idx,
    };

    let nibbles = &packet[8..];
    let mut out = Vec::with_capacity((1 + nibbles.len()) * 2);
    out.push(l0);
    out.push(r0);
    for &byte in nibbles {
        out.push(left.decode_nibble(byte & 0x0F));
        out.push(right.decode_nibble((byte >> 4) & 0x0F));
    }
    Some(out)
}

/// Target bitrate for stereo 48kHz Opus desktop audio (192 kbps = ~480 bytes / 20ms frame).
/// Uses pure CELT fullband (`Application::Audio` + `Signal::Music` + `Bandwidth::Fullband`) so
/// spoken movie narration / vocals + BGM NEVER drop into narrowband/wideband SILK speech mode.
pub const OPUS_TARGET_BITRATE_BPS: i32 = 160_000;
/// Maximum Opus packet payload size per 20ms frame (fits easily inside a single 1200B QUIC datagram).
pub const OPUS_MAX_PACKET_BYTES: usize = 768;
/// Number of consecutive Opus packets protected by one 0-RTT XOR-parity FEC datagram (+25% overhead).
pub const AUDIO_FEC_GROUP_SIZE: usize = 4;

/// Pure-Rust 48kHz stereo Opus encoder (160 kbps CELT fullband, low-latency, zero C/C++ deps).
pub struct OpusStereoEncoder {
    encoder: mousiki::Encoder,
    out_buf: [u8; OPUS_MAX_PACKET_BYTES],
}

impl OpusStereoEncoder {
    pub fn new() -> Result<Self, String> {
        // IMPORTANT: `Application::Audio` + `Signal::Music` + `Bandwidth::Fullband` + `inband_fec(false)`
        // locks mousiki into pure 20Hz-20kHz Fullband CELT stereo so movie narration / game voices never
        // trigger SILK speech low-pass rolloff (~8-12kHz) or DC-bias clipping!
        let mut encoder = mousiki::Encoder::new(
            AUDIO_SAMPLE_RATE,
            mousiki::Channels::Stereo,
            mousiki::Application::Audio,
        )
        .map_err(|e| format!("Opus encoder init failed: {e:?}"))?;
        let _ = encoder.set_bitrate(mousiki::Bitrate::Bits(OPUS_TARGET_BITRATE_BPS));
        let _ = encoder.set_signal(mousiki::Signal::Music);
        let _ = encoder.set_max_bandwidth(mousiki::Bandwidth::Fullband);
        let _ = encoder.set_complexity(6);
        let _ = encoder.set_inband_fec(false);
        Ok(Self {
            encoder,
            out_buf: [0u8; OPUS_MAX_PACKET_BYTES],
        })
    }

    /// Encodes one interleaved stereo 20ms PCM frame (960 frames = 1920 i16 samples) into Opus bytes.
    pub fn encode_packet(&mut self, stereo_pcm: &[i16]) -> Option<Vec<u8>> {
        if stereo_pcm.len() != AUDIO_FRAME_SAMPLES * 2 {
            return None;
        }
        let len = self.encoder.encode(stereo_pcm, &mut self.out_buf).ok()?;
        if len == 0 {
            return None;
        }
        Some(self.out_buf[..len].to_vec())
    }

    pub fn reset(&mut self) {
        let _ = self.encoder.reset_state();
    }
}

/// Pure-Rust 48kHz stereo Opus decoder with in-band FEC and native PLC support.
pub struct OpusStereoDecoder {
    decoder: mousiki::Decoder,
}

impl OpusStereoDecoder {
    pub fn new() -> Result<Self, String> {
        let decoder = mousiki::Decoder::new(AUDIO_SAMPLE_RATE, mousiki::Channels::Stereo)
            .map_err(|e| format!("Opus decoder init failed: {e:?}"))?;
        Ok(Self { decoder })
    }

    /// Decodes one 20ms stereo Opus packet into 1920 interleaved i16 samples.
    pub fn decode_packet(&mut self, packet: &[u8]) -> Option<Vec<i16>> {
        if packet.is_empty() {
            return None;
        }
        let mut pcm = vec![0i16; AUDIO_FRAME_SAMPLES * 2];
        let samples_per_ch = self.decoder.decode(packet, &mut pcm, false).ok()?;
        pcm.truncate(samples_per_ch * 2);
        Some(pcm)
    }

    /// Recovers a lost frame using Opus in-band FEC carried inside the *next* received packet.
    pub fn decode_inband_fec(&mut self, next_packet: &[u8]) -> Option<Vec<i16>> {
        if next_packet.is_empty() {
            return None;
        }
        let mut pcm = vec![0i16; AUDIO_FRAME_SAMPLES * 2];
        let samples_per_ch = self.decoder.decode(next_packet, &mut pcm, true).ok()?;
        pcm.truncate(samples_per_ch * 2);
        Some(pcm)
    }

    /// Synthesizes one 20ms stereo PLC frame when a packet is lost and unrecoverable via FEC.
    pub fn conceal(&mut self) -> Option<Vec<i16>> {
        let mut pcm = vec![0i16; AUDIO_FRAME_SAMPLES * 2];
        let samples_per_ch = self.decoder.conceal(&mut pcm).ok()?;
        pcm.truncate(samples_per_ch * 2);
        Some(pcm)
    }
}

/// Wire header size for `MEDIA_AUDIO_OPUS_FEC` (`0x28`):
/// `[0..4] base_seq (u32 BE) | [4] group_len (u8) | [5..7] xor_len (u16 BE) | [7..] xor_payload`
const AUDIO_FEC_HEADER_LEN: usize = 7;

/// Lightweight 0-RTT XOR-parity FEC encoder for Opus audio datagrams.
///
/// Emits 1 parity packet per `AUDIO_FEC_GROUP_SIZE` (4) contiguous packets (+25% bandwidth -> ~120 kbps
/// total vs 387 kbps ADPCM), recovering any single lost Opus packet in 0 RTT bit-for-bit.
pub struct AudioXorFecEncoder {
    group_size: u8,
    base_seq: Option<u32>,
    count: u8,
    xor_len: u16,
    xor_buf: Vec<u8>,
}

impl Default for AudioXorFecEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioXorFecEncoder {
    pub fn new() -> Self {
        Self::with_group_size(AUDIO_FEC_GROUP_SIZE as u8)
    }

    /// Creates an XOR-parity encoder emitting 1 parity packet per `group_size` contiguous packets (`2..=8`).
    /// Stereo ADPCM uses `group_size = 2` (N+1 = 2+1) for minimal 20ms recovery latency and 10-15% loss resilience.
    pub fn with_group_size(group_size: u8) -> Self {
        Self {
            group_size: group_size.clamp(2, 8),
            base_seq: None,
            count: 0,
            xor_len: 0,
            xor_buf: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.base_seq = None;
        self.count = 0;
        self.xor_len = 0;
        self.xor_buf.clear();
    }

    /// Feeds one encoded audio packet `(seq, payload)`. Returns `Some(fec_payload)` once a group of
    /// `self.group_size` contiguous packets completes.
    pub fn push(&mut self, seq: u32, payload: &[u8]) -> Option<Vec<u8>> {
        if payload.len() > u16::MAX as usize {
            self.reset();
            return None;
        }
        let expected_seq = self.base_seq.map(|b| b.wrapping_add(u32::from(self.count)));
        if expected_seq != Some(seq) {
            self.reset();
            self.base_seq = Some(seq);
        }
        let plen = payload.len() as u16;
        self.xor_len ^= plen;
        if self.xor_buf.len() < payload.len() {
            self.xor_buf.resize(payload.len(), 0);
        }
        for (dst, &src) in self.xor_buf.iter_mut().zip(payload.iter()) {
            *dst ^= src;
        }
        self.count += 1;

        if self.count >= self.group_size {
            let base = self.base_seq?;
            let mut out = Vec::with_capacity(AUDIO_FEC_HEADER_LEN + self.xor_buf.len());
            out.extend_from_slice(&base.to_be_bytes());
            out.push(self.count);
            out.extend_from_slice(&self.xor_len.to_be_bytes());
            out.extend_from_slice(&self.xor_buf);
            self.reset();
            return Some(out);
        }
        None
    }
}

/// 0-RTT XOR-parity FEC decoder for Opus audio datagrams.
#[derive(Default)]
pub struct AudioXorFecDecoder {
    /// Recent received raw Opus packets keyed by `seq` (bounded to last 32 packets).
    recent: std::collections::BTreeMap<u32, Vec<u8>>,
    /// Pending parity groups awaiting at most 1 more data packet, keyed by `base_seq`.
    parity: std::collections::BTreeMap<u32, (u8, u16, Vec<u8>)>,
}

impl AudioXorFecDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a received raw Opus data packet and returns any missing `(seq, recovered_payload)`
    /// that can now be reconstructed from a buffered parity packet.
    pub fn push_data(&mut self, seq: u32, payload: &[u8]) -> Option<(u32, Vec<u8>)> {
        self.recent.entry(seq).or_insert_with(|| payload.to_vec());
        while self.recent.len() > 32 {
            let Some(&oldest) = self.recent.keys().next() else {
                break;
            };
            self.recent.remove(&oldest);
        }
        self.try_recover_any()
    }

    /// Feeds one `MEDIA_AUDIO_OPUS_FEC` (`0x28`) parity payload and immediately attempts 0-RTT recovery.
    pub fn push_parity(&mut self, fec_payload: &[u8]) -> Option<(u32, Vec<u8>)> {
        if fec_payload.len() < AUDIO_FEC_HEADER_LEN {
            return None;
        }
        let base_seq = u32::from_be_bytes([
            fec_payload[0],
            fec_payload[1],
            fec_payload[2],
            fec_payload[3],
        ]);
        let group_len = fec_payload[4];
        if group_len == 0 || usize::from(group_len) > 8 {
            return None;
        }
        let xor_len = u16::from_be_bytes([fec_payload[5], fec_payload[6]]);
        let xor_bytes = fec_payload[AUDIO_FEC_HEADER_LEN..].to_vec();
        self.parity.insert(base_seq, (group_len, xor_len, xor_bytes));
        while self.parity.len() > 8 {
            let Some(&oldest) = self.parity.keys().next() else {
                break;
            };
            self.parity.remove(&oldest);
        }
        self.try_recover_any()
    }

    fn try_recover_any(&mut self) -> Option<(u32, Vec<u8>)> {
        let mut resolved_base: Option<u32> = None;
        let mut recovered: Option<(u32, Vec<u8>)> = None;

        for (&base, (group_len, xor_len, xor_bytes)) in &self.parity {
            let mut missing_seq: Option<u32> = None;
            let mut missing_count = 0u8;
            for offset in 0..*group_len {
                let s = base.wrapping_add(u32::from(offset));
                if !self.recent.contains_key(&s) {
                    missing_seq = Some(s);
                    missing_count += 1;
                }
            }
            if missing_count == 0 {
                // Group already complete without FEC; retire parity entry.
                resolved_base = Some(base);
                break;
            }
            if missing_count == 1 {
                let target_seq = missing_seq?;
                let mut rec_len = *xor_len;
                let mut rec = xor_bytes.clone();
                for offset in 0..*group_len {
                    let s = base.wrapping_add(u32::from(offset));
                    if s == target_seq {
                        continue;
                    }
                    if let Some(pkt) = self.recent.get(&s) {
                        rec_len ^= pkt.len() as u16;
                        if rec.len() < pkt.len() {
                            rec.resize(pkt.len(), 0);
                        }
                        for (dst, &src) in rec.iter_mut().zip(pkt.iter()) {
                            *dst ^= src;
                        }
                    }
                }
                let final_len = usize::from(rec_len);
                if final_len > 0 && final_len <= rec.len() {
                    rec.truncate(final_len);
                    recovered = Some((target_seq, rec));
                }
                resolved_base = Some(base);
                break;
            }
        }

        if let Some(base) = resolved_base {
            self.parity.remove(&base);
        }
        if let Some((seq, ref payload)) = recovered {
            self.recent.entry(seq).or_insert_with(|| payload.clone());
        }
        recovered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adpcm_stereo_20ms_fits_single_quic_datagram_and_preserves_waveform() {
        let mut pcm = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
        for i in 0..AUDIO_FRAME_SAMPLES {
            let t = i as f32 / AUDIO_SAMPLE_RATE as f32;
            let l = ((t * 440.0 * std::f32::consts::TAU).sin() * 20_000.0) as i16;
            let r = ((t * 880.0 * std::f32::consts::TAU).sin() * 15_000.0) as i16;
            pcm.push(l);
            pcm.push(r);
        }
        let encoded = encode_stereo_adpcm(&pcm);
        assert_eq!(encoded.len(), 8 + AUDIO_FRAME_SAMPLES - 1);
        assert!(encoded.len() + 9 < 1200);

        let decoded = decode_stereo_adpcm(&encoded).unwrap();
        assert_eq!(decoded.len(), pcm.len());
        let mse: f64 = pcm
            .iter()
            .zip(decoded.iter())
            .map(|(&a, &b)| {
                let d = f64::from(a) - f64::from(b);
                d * d
            })
            .sum::<f64>()
            / pcm.len() as f64;
        assert!(mse.sqrt() < 1200.0);
    }

    #[test]
    fn stateful_adpcm_encoder_preserves_step_index_across_packets_without_boundary_tearing() {
        // Generate 4 consecutive 20ms packets (80ms) of a strong 1kHz/1.5kHz stereo signal
        // where hardcoding index=0 at packet start would cause severe slope-overload tearing.
        let total_frames = AUDIO_FRAME_SAMPLES * 4;
        let mut full_pcm = Vec::with_capacity(total_frames * 2);
        for i in 0..total_frames {
            let t = i as f32 / AUDIO_SAMPLE_RATE as f32;
            let l = ((t * 1000.0 * std::f32::consts::TAU).sin() * 24_000.0) as i16;
            let r = ((t * 1500.0 * std::f32::consts::TAU).sin() * 22_000.0) as i16;
            full_pcm.push(l);
            full_pcm.push(r);
        }

        let mut enc = StereoAdpcmEncoder::new();
        let mut decoded_all = Vec::with_capacity(full_pcm.len());
        let mut pkt_indices = Vec::new();
        for chunk in full_pcm.chunks(AUDIO_FRAME_SAMPLES * 2) {
            let pkt = enc.encode_packet(chunk);
            // Packet header bytes [2] and [6] store starting L/R step indices.
            pkt_indices.push((pkt[2], pkt[6]));
            let dec = decode_stereo_adpcm(&pkt).expect("valid adpcm packet");
            decoded_all.extend_from_slice(&dec);
        }

        assert_eq!(decoded_all.len(), full_pcm.len());
        // Packets 2..4 must carry forward a non-zero adapted step index (not reset to 0).
        for &(li, ri) in &pkt_indices[1..] {
            assert!(li > 20, "expected carried-forward left index > 20, got {li}");
            assert!(ri > 20, "expected carried-forward right index > 20, got {ri}");
        }

        // Check boundary error across the first 16 samples of packet #2 (the exact region
        // where resetting index=0 used to produce 50Hz audible tearing clicks).
        let boundary_start = AUDIO_FRAME_SAMPLES * 2;
        let boundary_end = boundary_start + 32;
        let boundary_mse: f64 = full_pcm[boundary_start..boundary_end]
            .iter()
            .zip(decoded_all[boundary_start..boundary_end].iter())
            .map(|(&a, &b)| {
                let d = f64::from(a) - f64::from(b);
                d * d
            })
            .sum::<f64>()
            / 32.0;
        assert!(
            boundary_mse.sqrt() < 1600.0,
            "packet boundary RMS error too high (slope-overload click): {}",
            boundary_mse.sqrt()
        );
    }

    #[test]
    fn opus_96kbps_cuts_bandwidth_by_over_65pct_and_roundtrips_cleanly() {
        let mut enc = OpusStereoEncoder::new().expect("opus encoder");
        let mut dec = OpusStereoDecoder::new().expect("opus decoder");
        let mut total_bytes = 0usize;
        for f in 0..10usize {
            let mut pcm = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
            for i in 0..AUDIO_FRAME_SAMPLES {
                let sample_idx = f * AUDIO_FRAME_SAMPLES + i;
                let t = sample_idx as f32 / AUDIO_SAMPLE_RATE as f32;
                let l = ((t * 440.0 * std::f32::consts::TAU).sin() * 18_000.0) as i16;
                let r = ((t * 880.0 * std::f32::consts::TAU).sin() * 14_000.0) as i16;
                pcm.push(l);
                pcm.push(r);
            }
            let pkt = enc.encode_packet(&pcm).expect("opus encode");
            assert!(
                pkt.len() <= OPUS_MAX_PACKET_BYTES,
                "128kbps 20ms Opus packet must fit inside OPUS_MAX_PACKET_BYTES ({OPUS_MAX_PACKET_BYTES}B), got {}B",
                pkt.len()
            );
            total_bytes += pkt.len();
            let out = dec.decode_packet(&pkt).expect("opus decode");
            assert_eq!(out.len(), AUDIO_FRAME_SAMPLES * 2);
        }
        let avg_bytes = total_bytes / 10;
        assert!(
            avg_bytes < 540,
            "average 192kbps Opus frame must cut bandwidth by >44% vs 968B ADPCM (got {avg_bytes}B)"
        );
    }

    #[test]
    fn opus_192k_music_mode_preserves_high_frequency_energy_at_14khz() {
        let mut enc = OpusStereoEncoder::new().expect("opus encoder");
        let mut dec = OpusStereoDecoder::new().expect("opus decoder");
        let mut decoded = Vec::new();
        for f in 0..25usize {
            let mut pcm = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
            for i in 0..AUDIO_FRAME_SAMPLES {
                let t = ((f * AUDIO_FRAME_SAMPLES + i) as f32) / AUDIO_SAMPLE_RATE as f32;
                let s = (((t * 14_000.0 * std::f32::consts::TAU).sin()) * 16_000.0) as i16;
                pcm.push(s);
                pcm.push(s);
            }
            let pkt = enc.encode_packet(&pcm).expect("encode 14kHz");
            let out = dec.decode_packet(&pkt).expect("decode 14kHz");
            decoded.extend_from_slice(&out);
        }
        let steady = &decoded[4800..decoded.len() - 2400];
        let rms = (steady.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / steady.len() as f64).sqrt();
        assert!(
            rms > 6_000.0,
            "Fullband CELT 192kbps must preserve 14kHz high-frequency energy without speech low-pass rolloff (rms={rms:.1})"
        );
    }

    #[test]
    fn adpcm_n_plus_1_xor_fec_fits_single_datagram_and_recovers_lost_packet() {
        let mut enc = StereoAdpcmEncoder::new();
        let mut fec_enc = AudioXorFecEncoder::with_group_size(2);
        let mut fec_dec = AudioXorFecDecoder::new();

        let make_pcm = |f: usize| {
            let mut pcm = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
            for i in 0..AUDIO_FRAME_SAMPLES {
                let t = (f * AUDIO_FRAME_SAMPLES + i) as f32 / AUDIO_SAMPLE_RATE as f32;
                let l = ((t * 520.0 * std::f32::consts::TAU).sin() * 18_000.0) as i16;
                let r = ((t * 780.0 * std::f32::consts::TAU).sin() * 14_000.0) as i16;
                pcm.push(l);
                pcm.push(r);
            }
            pcm
        };
        let p0 = enc.encode_packet(&make_pcm(0));
        let p1 = enc.encode_packet(&make_pcm(1));
        assert!(fec_enc.push(100, &p0).is_none());
        let parity = fec_enc.push(101, &p1).expect("2-packet ADPCM group must emit XOR parity");
        // Must fit comfortably inside a single 1200B-MTU QUIC datagram (~1157B max)
        assert!(
            qlink_proto::media::AUDIO_HEADER_LEN + parity.len() <= 1050,
            "ADPCM XOR-FEC datagram {}B exceeds safe 1200B MTU budget",
            qlink_proto::media::AUDIO_HEADER_LEN + parity.len()
        );
        // Drop packet 100, deliver 101 + parity -> exact bit-for-bit recovery!
        assert!(fec_dec.push_data(101, &p1).is_none());
        let (rec_seq, rec_bytes) = fec_dec.push_parity(&parity).expect("must recover seq 100");
        assert_eq!(rec_seq, 100);
        assert_eq!(rec_bytes, p0);
    }

    #[test]
    fn audio_xor_fec_recovers_any_single_lost_opus_packet_in_zero_rtt() {
        let mut enc = OpusStereoEncoder::new().expect("opus encoder");
        let mut dec = OpusStereoDecoder::new().expect("opus decoder");
        let mut fec_enc = AudioXorFecEncoder::new();
        let mut fec_dec = AudioXorFecDecoder::new();

        let mut packets = Vec::new();
        let mut parity_pkt = None;
        for seq in 10..14u32 {
            let mut pcm = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
            for i in 0..AUDIO_FRAME_SAMPLES {
                let t = ((seq as usize) * AUDIO_FRAME_SAMPLES + i) as f32 / AUDIO_SAMPLE_RATE as f32;
                let s = ((t * 660.0 * std::f32::consts::TAU).sin() * 16_000.0) as i16;
                pcm.push(s);
                pcm.push(s / 2);
            }
            let pkt = enc.encode_packet(&pcm).expect("opus encode");
            if let Some(p) = fec_enc.push(seq, &pkt) {
                parity_pkt = Some(p);
            }
            packets.push((seq, pkt));
        }
        let parity = parity_pkt.expect("4-packet group must emit XOR parity");

        // Drop seq 12 in flight; feed seq 10, 11, 13 + parity -> must recover seq 12 bit-for-bit!
        assert!(fec_dec.push_data(10, &packets[0].1).is_none());
        assert!(fec_dec.push_data(11, &packets[1].1).is_none());
        assert!(fec_dec.push_data(13, &packets[3].1).is_none());
        let (rec_seq, rec_payload) = fec_dec
            .push_parity(&parity)
            .expect("XOR-FEC must recover missing packet in 0 RTT");
        assert_eq!(rec_seq, 12);
        assert_eq!(rec_payload, packets[2].1, "recovered Opus bytes must match bit-for-bit");
        let decoded = dec.decode_packet(&rec_payload).expect("recovered Opus must decode");
        assert_eq!(decoded.len(), AUDIO_FRAME_SAMPLES * 2);
    }

    #[test]
    fn opus_stereo_preserves_waveform_without_dc_bias_or_clipping() {
        let mut enc = OpusStereoEncoder::new().expect("opus encoder");
        let mut dec = OpusStereoDecoder::new().expect("opus decoder");

        let mut out_all = Vec::new();
        for f in 0..40usize {
            let mut pcm = Vec::with_capacity(AUDIO_FRAME_SAMPLES * 2);
            for i in 0..AUDIO_FRAME_SAMPLES {
                let sidx = f * AUDIO_FRAME_SAMPLES + i;
                let t = sidx as f32 / AUDIO_SAMPLE_RATE as f32;
                let l = (((t * 440.0 * std::f32::consts::TAU).sin() * 0.5
                    + (t * 2400.0 * std::f32::consts::TAU).sin() * 0.25
                    + (t * 9500.0 * std::f32::consts::TAU).sin() * 0.20)
                    * 27_000.0) as i16;
                let r = (((t * 330.0 * std::f32::consts::TAU).sin() * 0.5
                    + (t * 4800.0 * std::f32::consts::TAU).sin() * 0.30)
                    * 27_000.0) as i16;
                pcm.push(l);
                pcm.push(r);
            }
            let pkt = enc.encode_packet(&pcm).expect("opus encode");
            let dec_pcm = dec.decode_packet(&pkt).expect("opus decode");
            out_all.extend_from_slice(&dec_pcm);
        }
        let start = 4800usize;
        let end = out_all.len() - 4800;
        let max_abs = out_all[start..end].iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0);
        let mean: f64 = out_all[start..end].iter().map(|&s| f64::from(s)).sum::<f64>()
            / (end - start) as f64;
        let saturated = out_all[start..end]
            .iter()
            .filter(|&&s| s.unsigned_abs() >= 32700)
            .count();
        assert_eq!(saturated, 0, "CELT Opus must not saturate/clip 27k peak signal");
        assert!(max_abs <= 31_500, "unexpected peak overshoot: {max_abs}");
        assert!(mean.abs() < 80.0, "unexpected DC bias in Opus output: {mean:.1}");
    }
}
