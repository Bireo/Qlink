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

/// Encodes interleaved stereo i16 PCM (`[L0, R0, L1, R1, ...]`) into a self-contained IMA-ADPCM packet.
pub fn encode_stereo_adpcm(pcm: &[i16]) -> Vec<u8> {
    if pcm.len() < 2 {
        return Vec::new();
    }
    let frames = pcm.len() / 2;
    let mut out = Vec::with_capacity(8 + frames.saturating_sub(1));
    let mut left = AdpcmState {
        predictor: i32::from(pcm[0]),
        index: 0,
    };
    let mut right = AdpcmState {
        predictor: i32::from(pcm[1]),
        index: 0,
    };
    out.extend_from_slice(&pcm[0].to_le_bytes());
    out.push(0);
    out.push(0);
    out.extend_from_slice(&pcm[1].to_le_bytes());
    out.push(0);
    out.push(0);

    for f in 1..frames {
        let nl = left.encode_nibble(pcm[f * 2]);
        let nr = right.encode_nibble(pcm[f * 2 + 1]);
        out.push((nl & 0x0F) | ((nr & 0x0F) << 4));
    }
    out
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
}
