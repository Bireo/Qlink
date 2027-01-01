//! Row-pair scaler used only when capture and encode dimensions differ.
//! Keep the legacy 16.16 bilinear sampling grid and the v2 nearest grid.

pub(super) struct Scaler {
    src: (usize, usize),
    dst: (usize, usize),
    columns: Vec<usize>,
    pair: Vec<u8>,
}

impl Scaler {
    pub(super) fn new<const HD: bool>(src: (usize, usize), dst: (usize, usize)) -> Self {
        let (sw, _) = src;
        let (w, _) = dst;
        let columns = if HD {
            (0..w).map(|x| x * sw / w * 4).collect()
        } else {
            let step = ((sw - 1) << 16) / (w - 1);
            (0..w).map(|x| x * step).collect()
        };
        Self {
            src,
            dst,
            columns,
            pair: vec![0; w * 8],
        }
    }

    pub(super) fn rows<const HD: bool>(
        &mut self,
        src: &[u8],
        pitch: usize,
        row: usize,
    ) -> (&[u8], &[u8]) {
        let (sw, sh) = self.src;
        let (w, h) = self.dst;
        for (i, out) in self.pair.chunks_exact_mut(w * 4).enumerate() {
            if HD {
                let y = (row + i) * sh / h;
                let line = &src[y * pitch..][..sw * 4];
                for (pixel, &offset) in out.chunks_exact_mut(4).zip(&self.columns) {
                    pixel.copy_from_slice(&line[offset..offset + 4]);
                }
                continue;
            }
            let pos = (row + i) * (((sh - 1) << 16) / (h - 1));
            let y = pos >> 16;
            let dy = ((pos >> 8) & 255) as u64;
            let top = &src[y * pitch..][..sw * 4];
            let bottom = &src[(y + 1).min(sh - 1) * pitch..][..sw * 4];
            for (pixel, &x) in out.chunks_exact_mut(4).zip(&self.columns) {
                let left = x >> 16;
                let right = (left + 1).min(sw - 1);
                let dx = ((x >> 8) & 255) as u64;
                let tl = (256 - dx) * (256 - dy) >> 8;
                let tr = dx * (256 - dy) >> 8;
                let bl = (256 - dx) * dy >> 8;
                let br = 256 - tl - tr - bl;
                // Four 16-bit lanes, each bounded by 255*256 + 128. The
                // rounding bias cannot carry into a neighbouring component.
                let sum = expand(top, left) * tl
                    + expand(top, right) * tr
                    + expand(bottom, left) * bl
                    + expand(bottom, right) * br
                    + 0x0080_0080_0080_0080;
                let lanes = (sum >> 8) & 0x00ff_00ff_00ff_00ff;
                let packed = (lanes | (lanes >> 24)) as u32;
                pixel.copy_from_slice(&packed.to_le_bytes());
            }
        }
        self.pair.split_at(w * 4)
    }
}

#[inline]
fn expand(line: &[u8], x: usize) -> u64 {
    let pixel = u32::from_le_bytes(line[x * 4..][..4].try_into().unwrap()) as u64;
    (pixel & 0x00ff_00ff) | ((pixel & 0xff00_ff00) << 24)
}
