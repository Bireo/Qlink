//! CPU fallback when capture and output sizes differ. Row pairs are
//! resampled into a small reusable buffer so the same NV12 encoder can
//! handle both native and scaled images. Keep each matrix's old filter.

pub(super) struct Scaler {
    input_height: usize,
    height: usize,
    horizontal: Horizontal,
    scratch: Vec<u8>,
}

enum Horizontal {
    Nearest(Vec<usize>),
    Linear(Vec<Tap>),
}

struct Tap {
    left: usize,
    right: usize,
    fraction: u64,
}

impl Scaler {
    pub(super) fn new<const HD: bool>(sw: usize, sh: usize, width: usize, height: usize) -> Self {
        let horizontal = if HD {
            Horizontal::Nearest((0..width).map(|x| x * sw / width * 4).collect())
        } else {
            let step = ((sw - 1) << 16) / (width - 1);
            Horizontal::Linear(
                (0..width)
                    .map(|x| {
                        let pos = x * step;
                        let left = pos >> 16;
                        Tap {
                            left: left * 4,
                            right: (left + 1).min(sw - 1) * 4,
                            fraction: ((pos >> 8) & 255) as u64,
                        }
                    })
                    .collect(),
            )
        };
        Self {
            input_height: sh,
            height,
            horizontal,
            scratch: vec![0; width * 8],
        }
    }

    pub(super) fn rows(&mut self, src: &[u8], pitch: usize, row: usize) -> (&[u8], &[u8]) {
        let half = self.scratch.len() / 2;
        for (i, dst) in self.scratch.chunks_exact_mut(half).enumerate() {
            let y = row + i;
            match &self.horizontal {
                Horizontal::Nearest(offsets) => {
                    let source = &src[y * self.input_height / self.height * pitch..];
                    for (pixel, &p) in dst.chunks_exact_mut(4).zip(offsets) {
                        pixel.copy_from_slice(&source[p..p + 4]);
                    }
                }
                Horizontal::Linear(taps) => {
                    let step = ((self.input_height - 1) << 16) / (self.height - 1);
                    let pos = y * step;
                    let first = pos >> 16;
                    let second = (first + 1).min(self.input_height - 1);
                    let top = &src[first * pitch..];
                    let bottom = &src[second * pitch..];
                    let fy = ((pos >> 8) & 255) as u64;
                    for (pixel, tap) in dst.chunks_exact_mut(4).zip(taps) {
                        pixel.copy_from_slice(&interpolate(top, bottom, tap, fy));
                    }
                }
            }
        }
        self.scratch.split_at(half)
    }
}

#[inline]
fn expand(row: &[u8], offset: usize) -> u64 {
    let value = u64::from(u32::from_le_bytes(
        row[offset..offset + 4].try_into().unwrap(),
    ));
    // Put B, R, G and A in the low byte of independent 16-bit lanes.
    (value & 0x00ff_00ff) | ((value & 0xff00_ff00) << 24)
}

#[inline]
fn interpolate(top: &[u8], bottom: &[u8], tap: &Tap, fy: u64) -> [u8; 4] {
    let fx = tap.fraction;
    let tl = (256 - fx) * (256 - fy) >> 8;
    let tr = fx * (256 - fy) >> 8;
    let bl = (256 - fx) * fy >> 8;
    let br = 256 - tl - tr - bl;
    // Nonnegative weights sum to exactly 256. The largest rounded
    // channel is 255 * 256 + 128 = 65408, with no cross-lane carries.
    let sum = expand(top, tap.left) * tl
        + expand(top, tap.right) * tr
        + expand(bottom, tap.left) * bl
        + expand(bottom, tap.right) * br
        + 0x0080_0080_0080_0080;
    let lanes = (sum >> 8) & 0x00ff_00ff_00ff_00ff;
    ((lanes | (lanes >> 24)) as u32).to_le_bytes()
}
