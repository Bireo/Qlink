//! Eight-pixel kernels. A column pair shares the same chroma in both rows.
//! Unaligned loads allow pitched decoder buffers and subviews of larger frames.

use std::arch::x86_64::*;

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn pack8(value: __m256i) -> __m128i {
    let words = _mm_packus_epi32(
        _mm256_castsi256_si128(value),
        _mm256_extracti128_si256::<1>(value),
    );
    _mm_packus_epi16(words, words)
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn dot(
    br: __m256i,
    ga: __m256i,
    br_weights: __m256i,
    ga_weights: __m256i,
    offset: i32,
) -> __m128i {
    let rgb = _mm256_add_epi32(
        _mm256_madd_epi16(br, br_weights),
        _mm256_madd_epi16(ga, ga_weights),
    );
    let biased = _mm256_add_epi32(rgb, _mm256_set1_epi32(offset * 256 + 128));
    pack8(_mm256_srli_epi32::<8>(biased))
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn quad_mean(a: __m256i, b: __m256i) -> __m256i {
    let pair = _mm256_add_epi16(a, b);
    let sum = _mm256_add_epi16(pair, _mm256_shuffle_epi32::<0xb1>(pair));
    _mm256_srli_epi16::<2>(_mm256_add_epi16(sum, _mm256_set1_epi16(2)))
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn encode_rows<const HD: bool>(
    top: &[u8],
    bottom: &[u8],
    y0: &mut [u8],
    y1: &mut [u8],
    uv: &mut [u8],
) -> usize {
    let end = (top.len().min(bottom.len()) / 4)
        .min(y0.len())
        .min(y1.len())
        .min(uv.len())
        & !7;
    let (yb, yg, yr) = if HD { (16, 157, 47) } else { (25, 129, 66) };
    let (ur, ug, vb, vg) = if HD {
        (-26, -86, -10, -102)
    } else {
        (-38, -74, -18, -94)
    };
    let br_mask = _mm256_set1_epi32(0x00ff00ff);
    let y_br = _mm256_set1_epi32(yb | yr << 16);
    let y_ga = _mm256_set1_epi32(yg);
    // Adjacent 32-bit lanes have identical quad means. Alternate U and V
    // coefficients to produce interleaved UV directly, ignoring alpha.
    let uv_br = _mm256_setr_epi16(
        112, ur, vb, 112, 112, ur, vb, 112, 112, ur, vb, 112, 112, ur, vb, 112,
    );
    let uv_ga = _mm256_setr_epi16(ug, 0, vg, 0, ug, 0, vg, 0, ug, 0, vg, 0, ug, 0, vg, 0);
    for x in (0..end).step_by(8) {
        // SAFETY: end rounds down the shortest row capacity to blocks of
        // eight pixels, so each load spans 32 bytes and each store spans 8.
        let a = _mm256_loadu_si256(top.as_ptr().add(x * 4).cast());
        let b = _mm256_loadu_si256(bottom.as_ptr().add(x * 4).cast());
        let br0 = _mm256_and_si256(a, br_mask);
        let br1 = _mm256_and_si256(b, br_mask);
        let ga0 = _mm256_srli_epi16::<8>(a);
        let ga1 = _mm256_srli_epi16::<8>(b);
        _mm_storel_epi64(y0.as_mut_ptr().add(x).cast(), dot(br0, ga0, y_br, y_ga, 16));
        _mm_storel_epi64(y1.as_mut_ptr().add(x).cast(), dot(br1, ga1, y_br, y_ga, 16));
        let chroma = dot(quad_mean(br0, br1), quad_mean(ga0, ga1), uv_br, uv_ga, 128);
        _mm_storel_epi64(uv.as_mut_ptr().add(x).cast(), chroma);
    }
    end
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn clip_studio(value: __m256i) -> __m256i {
    let shifted = _mm256_srai_epi32::<8>(value);
    _mm256_min_epi32(
        _mm256_max_epi32(shifted, _mm256_setzero_si256()),
        _mm256_set1_epi32(255),
    )
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn clip_hd(value: __m256) -> __m256i {
    let half = _mm256_set1_ps(0.5);
    let positive = _mm256_cmp_ps::<_CMP_GE_OQ>(value, half);
    let rounded = _mm256_cvttps_epi32(_mm256_add_ps(value, half));
    _mm256_and_si256(
        _mm256_castps_si256(positive),
        _mm256_min_epi32(rounded, _mm256_set1_epi32(255)),
    )
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn bgra(b: __m256i, g: __m256i, r: __m256i) -> __m256i {
    _mm256_or_si256(
        _mm256_or_si256(b, _mm256_slli_epi32::<8>(g)),
        _mm256_or_si256(_mm256_slli_epi32::<16>(r), _mm256_set1_epi32(-0x01000000)),
    )
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn studio_y(y: __m256i) -> __m256i {
    _mm256_max_epi32(
        _mm256_sub_epi32(y, _mm256_set1_epi32(16)),
        _mm256_setzero_si256(),
    )
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn decode_rows<const HD: bool, const FULL: bool>(
    y0: &[u8],
    y1: &[u8],
    uv: &[u8],
    top: &mut [u8],
    bottom: &mut [u8],
) -> usize {
    let end = (top.len().min(bottom.len()) / 4)
        .min(y0.len())
        .min(y1.len())
        .min(uv.len())
        & !7;
    for x in (0..end).step_by(8) {
        // SAFETY: each input covers at least end bytes, and each destination
        // covers at least end * 4 bytes. All offsets stay within the row.
        let bytes = _mm_loadl_epi64(uv.as_ptr().add(x).cast());
        let chroma = _mm256_sub_epi32(_mm256_cvtepu8_epi32(bytes), _mm256_set1_epi32(128));
        let u = _mm256_shuffle_epi32::<0xa0>(chroma);
        let v = _mm256_shuffle_epi32::<0xf5>(chroma);
        for (ys, out) in [(y0, &mut *top), (y1, &mut *bottom)] {
            let y = _mm256_cvtepu8_epi32(_mm_loadl_epi64(ys.as_ptr().add(x).cast()));
            let pixels = if HD {
                let scale = _mm256_set1_ps(if FULL { 1.0 } else { 255.0 / 224.0 });
                let u = _mm256_mul_ps(_mm256_cvtepi32_ps(u), scale);
                let v = _mm256_mul_ps(_mm256_cvtepi32_ps(v), scale);
                let y = if FULL {
                    _mm256_cvtepi32_ps(y)
                } else {
                    _mm256_mul_ps(
                        _mm256_cvtepi32_ps(studio_y(y)),
                        _mm256_set1_ps(255.0 / 219.0),
                    )
                };
                let b = _mm256_add_ps(y, _mm256_mul_ps(u, _mm256_set1_ps(1.8556)));
                let g = _mm256_sub_ps(y, _mm256_mul_ps(u, _mm256_set1_ps(0.187324)));
                let g = _mm256_sub_ps(g, _mm256_mul_ps(v, _mm256_set1_ps(0.468124)));
                let r = _mm256_add_ps(y, _mm256_mul_ps(v, _mm256_set1_ps(1.5748)));
                bgra(clip_hd(b), clip_hd(g), clip_hd(r))
            } else {
                let c = _mm256_mullo_epi32(studio_y(y), _mm256_set1_epi32(298));
                let c = _mm256_add_epi32(c, _mm256_set1_epi32(128));
                let b = _mm256_add_epi32(c, _mm256_mullo_epi32(u, _mm256_set1_epi32(516)));
                let g = _mm256_sub_epi32(c, _mm256_mullo_epi32(u, _mm256_set1_epi32(100)));
                let g = _mm256_sub_epi32(g, _mm256_mullo_epi32(v, _mm256_set1_epi32(208)));
                let r = _mm256_add_epi32(c, _mm256_mullo_epi32(v, _mm256_set1_epi32(409)));
                bgra(clip_studio(b), clip_studio(g), clip_studio(r))
            };
            _mm256_storeu_si256(out.as_mut_ptr().add(x * 4).cast(), pixels);
        }
    }
    end
}
