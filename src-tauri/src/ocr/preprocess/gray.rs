/// Reusable 8-bit grayscale image buffer (`0` = black, `255` = white).
/// Capacity is retained across frames to avoid per-frame heap allocations.
#[derive(Clone, Debug, Default)]
pub struct GrayBuffer {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl GrayBuffer {
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            data: Vec::with_capacity(bytes),
            width: 0,
            height: 0,
        }
    }

    pub fn resize_fill(&mut self, width: u32, height: u32, fill: u8) {
        self.width = width;
        self.height = height;
        let len = (width as usize) * (height as usize);
        self.data.clear();
        self.data.resize(len, fill);
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.data.is_empty()
    }
}

/// Bilinear 2x upscaling into `dst` (reusing `dst`'s allocation).
pub fn upscale_2x_bilinear(src: &GrayBuffer, dst: &mut GrayBuffer) {
    let sw = src.width as usize;
    let sh = src.height as usize;
    if sw == 0 || sh == 0 {
        dst.resize_fill(0, 0, 255);
        return;
    }
    let dw = sw * 2;
    let dh = sh * 2;
    dst.resize_fill(dw as u32, dh as u32, 255);

    for dy in 0..dh {
        let sy_f = (dy as isize) - 1;
        let y0 = (sy_f.div_euclid(2)).clamp(0, (sh - 1) as isize) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = if sy_f.rem_euclid(2) == 0 { 1u32 } else { 3u32 };

        let row0 = &src.data[y0 * sw..(y0 + 1) * sw];
        let row1 = &src.data[y1 * sw..(y1 + 1) * sw];
        let dst_row = &mut dst.data[dy * dw..(dy + 1) * dw];

        for (dx, dst_pixel) in dst_row.iter_mut().enumerate() {
            let sx_f = (dx as isize) - 1;
            let x0 = (sx_f.div_euclid(2)).clamp(0, (sw - 1) as isize) as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = if sx_f.rem_euclid(2) == 0 { 1u32 } else { 3u32 };

            let top = u32::from(row0[x0]) * (4 - wx) + u32::from(row0[x1]) * wx;
            let bot = u32::from(row1[x0]) * (4 - wx) + u32::from(row1[x1]) * wx;
            let val = (top * (4 - wy) + bot * wy + 8) >> 4;
            *dst_pixel = val.min(255) as u8;
        }
    }
}
