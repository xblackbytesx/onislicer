// SPDX-License-Identifier: AGPL-3.0-or-later
//! The per-layer bitmap. Always 8bpp grayscale, row-major, top row first.

/// One layer's image: `width * height` bytes, 0 = uncured, 255 = fully cured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerBitmap {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl LayerBitmap {
    /// All-zero (blank) bitmap.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0u8; width as usize * height as usize],
        }
    }

    #[inline]
    pub fn idx(&self, x: u32, y: u32) -> usize {
        y as usize * self.width as usize + x as usize
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> u8 {
        self.pixels[self.idx(x, y)]
    }

    #[inline]
    pub fn set(&mut self, x: u32, y: u32, v: u8) {
        let i = self.idx(x, y);
        self.pixels[i] = v;
    }

    /// Fill an inclusive horizontal span on row `y` with `v` (clamped to the bitmap).
    pub fn fill_span(&mut self, y: u32, x0: u32, x1: u32, v: u8) {
        if y >= self.height || self.width == 0 {
            return;
        }
        let x1 = x1.min(self.width - 1);
        if x0 > x1 {
            return;
        }
        let base = y as usize * self.width as usize;
        for x in x0..=x1 {
            self.pixels[base + x as usize] = v;
        }
    }

    pub fn is_blank(&self) -> bool {
        self.pixels.iter().all(|&p| p == 0)
    }

    /// Number of non-zero (lit) pixels — handy for tests and stats.
    pub fn lit_pixels(&self) -> usize {
        self.pixels.iter().filter(|&&p| p != 0).count()
    }

    /// Mirror horizontally in place.
    pub fn flip_x(&mut self) {
        let w = self.width as usize;
        for row in self.pixels.chunks_exact_mut(w) {
            row.reverse();
        }
    }

    /// Mirror vertically in place.
    pub fn flip_y(&mut self) {
        let w = self.width as usize;
        let h = self.height as usize;
        for y in 0..h / 2 {
            let (top, bottom) = (y * w, (h - 1 - y) * w);
            for x in 0..w {
                self.pixels.swap(top + x, bottom + x);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_and_flip() {
        let mut b = LayerBitmap::new(4, 2);
        b.fill_span(0, 1, 2, 255);
        assert_eq!(b.lit_pixels(), 2);
        b.flip_x();
        // columns 1,2 -> columns 1,2 mirrored to 2,1 (still middle two)
        assert_eq!(b.get(1, 0), 255);
        assert_eq!(b.get(2, 0), 255);
        assert_eq!(b.get(0, 0), 0);
    }
}
