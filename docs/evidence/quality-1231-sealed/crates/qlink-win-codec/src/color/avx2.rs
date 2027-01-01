//! Eight BGRA pixels per vector. The caller checks AVX2 support once per frame.
//! Bounds use visible row lengths, including the final unpadded UV row.
use std::arch::x86_64::*;

#[inline]
#[target_feature(enable = "avx2")]
fn pack8(x: __m256i) -> __m128i {
    let words = _mm_packus_epi32(_mm256_castsi256_si128(x), _mm256_extracti128_si256::<1>(x));
    _mm_packus_epi16(words, words)
}

// Each 32-bit lane holds B,R or G,A as two 16-bit integers. The alpha
// coefficient is zero. No intermediate sum exceeds 1020 per component.
#[inline]
#[target_feature(enable = "avx2")]
fn luma<const HD: bool>(br: __m256i, ga: __m256i) -> __m128i {
    let (b, g, r) = if HD { (16, 157, 47) } else { (25, 129, 66) };
    let br = _mm256_madd_epi16(br, _mm256_set1_epi32(b | r << 16));
    let g = _mm256_madd_epi16(ga, _mm256_set1_epi32(g));
    let bias = _mm256_set1_epi32((16 << 8) + 128);
    pack8(_mm256_srli_epi32::<8>(_mm256_add_epi32(
        _mm256_add_epi32(br, g),
        bias,
    )))
}

#[inline]
#[target_feature(enable = "avx2")]
fn average_quad(top: __m256i, bottom: __m256i) -> __m256i {
    let pair = _mm256_add_epi16(top, bottom);
    let quad = _mm256_add_epi16(pair, _mm256_shuffle_epi32::<0xb1>(pair));
    // Adjacent 32-bit lanes now contain the same 2x2 mean. Apply U
    // coefficients in even lanes and V coefficients in odd lanes.
    _mm256_srli_epi16::<2>(_mm256_add_epi16(quad, _mm256_set1_epi16(2)))
}

#[inline]
#[target_feature(enable = "avx2")]
fn chroma<const HD: bool>(br: __m256i, ga: __m256i) -> __m128i {
    let (ur, ug, vb, vg) = if HD {
        (-26, -86, -10, -102)
    } else {
        (-38, -74, -18, -94)
    };
    let br_coeff = _mm256_setr_epi16(
        112, ur, vb, 112, 112, ur, vb, 112, 112, ur, vb, 112, 112, ur, vb, 112,
    );
    let ga_coeff = _mm256_setr_epi16(ug, 0, vg, 0, ug, 0, vg, 0, ug, 0, vg, 0, ug, 0, vg, 0);
    let sum = _mm256_add_epi32(
        _mm256_madd_epi16(br, br_coeff),
        _mm256_madd_epi16(ga, ga_coeff),
    );
    let bias = _mm256_set1_epi32((128 << 8) + 128);
    pack8(_mm256_srli_epi32::<8>(_mm256_add_epi32(sum, bias)))
}

/// # Safety
/// The current CPU must support AVX2.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn encode_rows<const HD: bool>(
    top: &[u8],
    bottom: &[u8],
    y0: &mut [u8],
    y1: &mut [u8],
    uv: &mut [u8],
) -> usize {
    let end = y0
        .len()
        .min(y1.len())
        .min(uv.len())
        .min(top.len() / 4)
        .min(bottom.len() / 4)
        & !7;
    let mask = _mm256_set1_epi32(0x00ff00ff);
    for x in (0..end).step_by(8) {
        // SAFETY: x+8 <= end, so both sources include 4*(x+8) bytes.
        // Unaligned loads cover exactly 32 bytes per row.
        let (a, b) = unsafe {
            (
                _mm256_loadu_si256(top.as_ptr().add(x * 4).cast()),
                _mm256_loadu_si256(bottom.as_ptr().add(x * 4).cast()),
            )
        };
        let (br0, br1) = (_mm256_and_si256(a, mask), _mm256_and_si256(b, mask));
        let (ga0, ga1) = (_mm256_srli_epi16::<8>(a), _mm256_srli_epi16::<8>(b));
        let c = chroma::<HD>(average_quad(br0, br1), average_quad(ga0, ga1));
        // SAFETY: all three disjoint destination slices include [x, x+8).
        unsafe {
            _mm_storel_epi64(y0.as_mut_ptr().add(x).cast(), luma::<HD>(br0, ga0));
            _mm_storel_epi64(y1.as_mut_ptr().add(x).cast(), luma::<HD>(br1, ga1));
            _mm_storel_epi64(uv.as_mut_ptr().add(x).cast(), c);
        }
    }
    end
}

#[inline]
#[target_feature(enable = "avx2")]
fn bgra(b: __m256i, g: __m256i, r: __m256i) -> __m256i {
    let gb = _mm256_or_si256(b, _mm256_slli_epi32::<8>(g));
    let ar = _mm256_or_si256(_mm256_set1_epi32(-0x1000000), _mm256_slli_epi32::<16>(r));
    _mm256_or_si256(gb, ar)
}

#[inline]
#[target_feature(enable = "avx2")]
fn clip601(v: __m256i) -> __m256i {
    let scaled = _mm256_srai_epi32::<8>(v);
    _mm256_min_epi32(
        _mm256_set1_epi32(255),
        _mm256_max_epi32(_mm256_setzero_si256(), scaled),
    )
}

#[inline]
#[target_feature(enable = "avx2")]
fn clip709(v: __m256) -> __m256i {
    // Keep the scalar round-away-from-zero result for positive values;
    // explicitly mask below 0.5 so adding 0.5 cannot round up from below.
    let half = _mm256_set1_ps(0.5);
    let nonzero = _mm256_cmp_ps::<_CMP_GE_OQ>(v, half);
    let rounded = _mm256_cvttps_epi32(_mm256_add_ps(v, half));
    _mm256_and_si256(
        _mm256_castps_si256(nonzero),
        _mm256_min_epi32(rounded, _mm256_set1_epi32(255)),
    )
}

#[inline]
#[target_feature(enable = "avx2")]
fn convert<const HD: bool>(y: __m256i, u: __m256i, v: __m256i) -> __m256i {
    let y = _mm256_max_epi32(
        _mm256_setzero_si256(),
        _mm256_sub_epi32(y, _mm256_set1_epi32(16)),
    );
    if HD {
        // Keep the same f32 operation order (especially the two green
        // subtractions). No FMA or approximate fixed-point substitution.
        let y = _mm256_mul_ps(_mm256_cvtepi32_ps(y), _mm256_set1_ps(255.0 / 219.0));
        let u = _mm256_mul_ps(_mm256_cvtepi32_ps(u), _mm256_set1_ps(255.0 / 224.0));
        let v = _mm256_mul_ps(_mm256_cvtepi32_ps(v), _mm256_set1_ps(255.0 / 224.0));
        let b = _mm256_add_ps(y, _mm256_mul_ps(_mm256_set1_ps(1.8556), u));
        let g = _mm256_sub_ps(y, _mm256_mul_ps(_mm256_set1_ps(0.187324), u));
        let g = _mm256_sub_ps(g, _mm256_mul_ps(_mm256_set1_ps(0.468124), v));
        let r = _mm256_add_ps(y, _mm256_mul_ps(_mm256_set1_ps(1.5748), v));
        bgra(clip709(b), clip709(g), clip709(r))
    } else {
        let c = _mm256_add_epi32(
            _mm256_mullo_epi32(y, _mm256_set1_epi32(298)),
            _mm256_set1_epi32(128),
        );
        let b = _mm256_add_epi32(c, _mm256_mullo_epi32(u, _mm256_set1_epi32(516)));
        let g = _mm256_sub_epi32(c, _mm256_mullo_epi32(u, _mm256_set1_epi32(100)));
        let g = _mm256_sub_epi32(g, _mm256_mullo_epi32(v, _mm256_set1_epi32(208)));
        let r = _mm256_add_epi32(c, _mm256_mullo_epi32(v, _mm256_set1_epi32(409)));
        bgra(clip601(b), clip601(g), clip601(r))
    }
}

/// # Safety
/// The current CPU must support AVX2.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn decode_rows<const HD: bool>(
    y0: &[u8],
    y1: &[u8],
    uv: &[u8],
    top: &mut [u8],
    bottom: &mut [u8],
) -> usize {
    let end = y0
        .len()
        .min(y1.len())
        .min(uv.len())
        .min(top.len() / 4)
        .min(bottom.len() / 4)
        & !7;
    for x in (0..end).step_by(8) {
        // SAFETY: each input includes [x, x+8). The loads use eight bytes,
        // including when x+8 == end and the final row has no padding.
        let (a, b, chroma) = unsafe {
            (
                _mm256_cvtepu8_epi32(_mm_loadl_epi64(y0.as_ptr().add(x).cast())),
                _mm256_cvtepu8_epi32(_mm_loadl_epi64(y1.as_ptr().add(x).cast())),
                _mm256_cvtepu8_epi32(_mm_loadl_epi64(uv.as_ptr().add(x).cast())),
            )
        };
        let chroma = _mm256_sub_epi32(chroma, _mm256_set1_epi32(128));
        let u = _mm256_shuffle_epi32::<0xa0>(chroma);
        let v = _mm256_shuffle_epi32::<0xf5>(chroma);
        // SAFETY: 4*(x+8) is bounded by both destination slice lengths.
        unsafe {
            _mm256_storeu_si256(top.as_mut_ptr().add(x * 4).cast(), convert::<HD>(a, u, v));
            _mm256_storeu_si256(
                bottom.as_mut_ptr().add(x * 4).cast(),
                convert::<HD>(b, u, v),
            );
        }
    }
    end
}
