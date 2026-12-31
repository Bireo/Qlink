//! Bytewise multiply-XOR for the existing 0x12 media erasure code.
//! The coefficient is constant over a whole shard. Two 16-byte shuffle tables
//! are enough by distributivity over XOR (Plank, Greenan & Miller, FAST '13).
//! The wire format, coefficients, parity budget and decoding order are unchanged.

#[repr(align(32))]
#[derive(Clone, Copy)]
struct Products {
    lo: [u8; 16],
    hi: [u8; 16],
}

const fn products() -> [Products; 256] {
    let (exp, log) = super::build_gf256_tables();
    let mut tables = [Products {
        lo: [0; 16],
        hi: [0; 16],
    }; 256];
    let mut c = 1;
    while c < 256 {
        let base = log[c] as usize;
        let mut i = 1;
        while i < 16 {
            tables[c].lo[i] = exp[base + log[i] as usize];
            tables[c].hi[i] = exp[base + log[i << 4] as usize];
            i += 1;
        }
        c += 1;
    }
    tables
}

static PRODUCTS: [Products; 256] = products();

#[inline]
fn scalar(dst: &mut [u8], src: &[u8], table: &Products) {
    for (d, &s) in dst.iter_mut().zip(src) {
        *d ^= table.lo[usize::from(s & 15)] ^ table.hi[usize::from(s >> 4)];
    }
}

#[inline]
pub(super) fn add(dst: &mut [u8], src: &[u8], coefficient: u8) {
    let table = &PRODUCTS[usize::from(coefficient)];
    let len = dst.len().min(src.len());
    if len >= 32 {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU feature is verified above. The kernel uses only complete chunks.
            return unsafe { add_avx2(&mut dst[..len], &src[..len], table) };
        }
        #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
        return add_neon(&mut dst[..len], &src[..len], table);
    }
    scalar(dst, src, table);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn add_avx2(dst: &mut [u8], src: &[u8], table: &Products) {
    use std::arch::x86_64::*;
    let (out, out_tail) = dst.as_chunks_mut::<32>();
    let (input, in_tail) = src.as_chunks::<32>();
    // SAFETY: the two arrays always have 16 readable bytes, and each input/output
    // chunk has 32 bytes. Loads/stores accept unaligned addresses. Slices do not alias.
    unsafe {
        let lo = _mm256_broadcastsi128_si256(_mm_loadu_si128(table.lo.as_ptr().cast()));
        let hi = _mm256_broadcastsi128_si256(_mm_loadu_si128(table.hi.as_ptr().cast()));
        let mask = _mm256_set1_epi8(15);
        for (d, s) in out.iter_mut().zip(input) {
            let x = _mm256_loadu_si256(s.as_ptr().cast());
            let acc = _mm256_loadu_si256(d.as_ptr().cast());
            let l = _mm256_shuffle_epi8(lo, _mm256_and_si256(x, mask));
            let h = _mm256_shuffle_epi8(hi, _mm256_and_si256(_mm256_srli_epi16::<4>(x), mask));
            _mm256_storeu_si256(
                d.as_mut_ptr().cast(),
                _mm256_xor_si256(acc, _mm256_xor_si256(l, h)),
            );
        }
    }
    scalar(out_tail, in_tail, table);
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
fn add_neon(dst: &mut [u8], src: &[u8], table: &Products) {
    use std::arch::aarch64::*;
    let (out, out_tail) = dst.as_chunks_mut::<16>();
    let (input, in_tail) = src.as_chunks::<16>();
    // SAFETY: NEON is a compile-time target feature, each load/store covers
    // exactly one 16-byte array, and Rust guarantees exclusive output access.
    unsafe {
        let lo = vld1q_u8(table.lo.as_ptr());
        let hi = vld1q_u8(table.hi.as_ptr());
        let mask = vdupq_n_u8(15);
        for (d, s) in out.iter_mut().zip(input) {
            let x = vld1q_u8(s.as_ptr());
            let l = vqtbl1q_u8(lo, vandq_u8(x, mask));
            let h = vqtbl1q_u8(hi, vshrq_n_u8::<4>(x));
            let acc = vld1q_u8(d.as_ptr());
            vst1q_u8(d.as_mut_ptr(), veorq_u8(acc, veorq_u8(l, h)));
        }
    }
    scalar(out_tail, in_tail, table);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fec::{gf_mul, gf_mul_add_slice};

    #[test]
    fn every_media_coefficient_matches_reference_for_all_byte_values() {
        let input: Vec<u8> = (0..=255).collect();
        for c in 0..=255 {
            let expected: Vec<u8> = input.iter().map(|&b| 0x5a ^ gf_mul(b, c)).collect();
            let mut dispatched = vec![0x5a; 256];
            gf_mul_add_slice(&mut dispatched, &input, c);
            assert_eq!(dispatched, expected, "dispatched coefficient {c}");
            let mut portable = vec![0x5a; 256];
            scalar(&mut portable, &input, &PRODUCTS[usize::from(c)]);
            assert_eq!(portable, expected, "portable coefficient {c}");
        }
    }

    #[test]
    fn unaligned_chunks_short_operands_and_all_tail_lengths_match_reference() {
        let input: Vec<u8> = (0..1500).map(|i| (i * 79 + 43) as u8).collect();
        for len in (0..=97).chain([511, 1083, 1100, 1140, 1410, 1420]) {
            for (src_len, dst_len) in [(len, len), (len, len + 1), (len + 1, len)] {
                for c in [0, 1, 2, 13, 137, 255] {
                    let mut dst = vec![0xb3; dst_len + 6];
                    let mut reference = dst.clone();
                    for i in 0..len {
                        reference[i + 3] ^= gf_mul(input[i + 1], c);
                    }
                    gf_mul_add_slice(&mut dst[3..3 + dst_len], &input[1..1 + src_len], c);
                    assert_eq!(dst, reference, "src={src_len} dst={dst_len} c={c}");
                }
            }
        }
    }
}
