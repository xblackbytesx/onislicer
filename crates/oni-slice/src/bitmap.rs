// SPDX-License-Identifier: AGPL-3.0-or-later
//! The per-layer bitmap. Always 8bpp grayscale, row-major, top row first.

use oni_types::Mirror;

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

    /// Inclusive bounding box of lit pixels as `(x0, y0, x1, y1)`, or `None` if blank. Layers
    /// typically cover a small fraction of the panel, so callers use this to avoid touching the
    /// whole (often 50+ megapixel) frame.
    pub fn lit_bounds(&self) -> Option<(u32, u32, u32, u32)> {
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
        let w = self.width as usize;
        if w == 0 {
            return None; // `chunks_exact(0)` would panic, and there is nothing to bound anyway
        }
        // Scanning a 90+ Mpx panel byte-by-byte is the dominant cost of compensation, and most rows
        // are entirely blank, so reject those a machine word at a time before looking closer.
        for (y, row) in self.pixels.chunks_exact(w).enumerate() {
            let (words, tail) = row.as_chunks::<8>();
            if words.iter().all(|c| u64::from_ne_bytes(*c) == 0) && tail.iter().all(|&p| p == 0) {
                continue;
            }
            let Some(first) = row.iter().position(|&p| p != 0) else {
                continue;
            };
            let last = row.iter().rposition(|&p| p != 0).unwrap_or(first);
            x0 = x0.min(first as u32);
            x1 = x1.max(last as u32);
            y0 = y0.min(y as u32);
            y1 = y as u32;
        }
        (x0 != u32::MAX).then_some((x0, y0, x1, y1))
    }

    /// **X/Y size compensation**: grow (`radius > 0`) or shrink (`radius < 0`) the exposed area by a
    /// whole number of pixels per axis, to cancel UV light bleed (cured resin spreads past the lit
    /// pixel, so parts print oversized and holes undersized).
    ///
    /// This is **grayscale** morphology — dilate takes the local max, erode the local min — which is
    /// what makes it correct under `AntiAlias::Grayscale`: partial-coverage edge pixels shrink or
    /// grow smoothly instead of being forced to 0/255. For binary layers it degenerates to the
    /// obvious thing. The structuring element is a rectangle, so the two axes are **separable**
    /// (horizontal pass, then vertical) and each carries its own radius *and its own sign* — a
    /// non-square panel legitimately needs different pixel counts per axis.
    ///
    /// Outside the bitmap counts as empty, which is physically right: nothing exists past the panel.
    /// `(0, 0)` returns immediately, so the default costs nothing.
    ///
    /// **Caveat (inherent to the technique, shared with every slicer that offers it):** eroding
    /// removes features thinner than twice the radius. Keep compensation to a few pixels.
    pub fn compensate(&mut self, rx: i32, ry: i32) {
        if (rx == 0 && ry == 0) || self.width == 0 || self.height == 0 {
            return;
        }
        // Work only around the lit region (plus the growth margin) rather than the whole panel.
        let Some((bx0, by0, bx1, by1)) = self.lit_bounds() else {
            return; // blank layer: nothing to grow or shrink
        };
        let (mx, my) = (rx.unsigned_abs(), ry.unsigned_abs());
        let x0 = bx0.saturating_sub(mx);
        let y0 = by0.saturating_sub(my);
        let x1 = (bx1 + mx).min(self.width - 1);
        let y1 = (by1 + my).min(self.height - 1);

        // Both passes run over the padded bbox only. That padding makes the sub-range edges exact
        // rather than approximate: every pixel outside the lit bbox is 0 by definition, so treating
        // "off the end of the range" as empty is precisely right.
        //
        // **The optimization that makes this shippable:** morphology only changes a pixel whose
        // window is non-uniform, i.e. one within `r` of a value *transition*. A part's interior is
        // uniform, so recomputing only near transitions turns O(area · r) into O(perimeter · r).
        // Measured on a 94 Mpx 16K layer with a large part: ~500 ms → single-digit ms.
        let (w, h) = (self.width as usize, self.height as usize);
        let (x0, y0) = (x0 as usize, y0 as usize);
        let (x1, y1) = (x1 as usize, y1 as usize);
        let (mx, my) = (mx as usize, my as usize);
        let sx = x1 - x0 + 1;

        if rx != 0 {
            let grow = rx > 0;
            let mut orig = vec![0u8; sx];
            let mut dirty = vec![false; sx];
            for y in y0..=y1 {
                let base = y * w + x0;
                orig.copy_from_slice(&self.pixels[base..base + sx]);
                if !mark_dirty(&orig, mx, &mut dirty) {
                    continue; // uniform row: the window can't change anything
                }
                for (i, _) in dirty.iter().enumerate().filter(|(_, d)| **d) {
                    self.pixels[base + i] = span_extreme(&orig, i, mx, grow);
                }
            }
        }

        if ry != 0 {
            let grow = ry > 0;
            // A row can only change if it sits within `my` of a row that differs from its neighbor.
            let mut row_changes = vec![false; y1 - y0 + 1];
            for y in (y0 + 1)..=y1 {
                let (a, b) = ((y - 1) * w + x0, y * w + x0);
                row_changes[y - y0] = self.pixels[a..a + sx] != self.pixels[b..b + sx];
            }
            let mut dirty_rows = vec![false; y1 - y0 + 1];
            let any = mark_dirty_flags(&row_changes, my, &mut dirty_rows);
            if any {
                let mut acc = vec![0u8; sx];
                // Snapshot each contiguous run of dirty rows (plus its `my` margin) so the window
                // still reads pre-pass values while we overwrite in place. Runs hug part edges, so
                // these bands are tiny compared with the layer.
                let mut y = y0;
                while y <= y1 {
                    if !dirty_rows[y - y0] {
                        y += 1;
                        continue;
                    }
                    let start = y;
                    while y <= y1 && dirty_rows[y - y0] {
                        y += 1;
                    }
                    let end = y - 1;
                    let lo = start.saturating_sub(my).max(y0);
                    let hi = (end + my).min(y1);
                    let mut band = vec![0u8; (hi - lo + 1) * sx];
                    for (k, yy) in (lo..=hi).enumerate() {
                        let b = yy * w + x0;
                        band[k * sx..(k + 1) * sx].copy_from_slice(&self.pixels[b..b + sx]);
                    }
                    for yy in start..=end {
                        let out = yy * w + x0;
                        // A window overhanging the padded bbox sees empty space: a shrink zeroes the
                        // row, a grow simply has nothing extra to pull in.
                        if !grow && (yy < y0 + my || yy + my > y1 || yy < my || yy + my >= h) {
                            self.pixels[out..out + sx].fill(0);
                            continue;
                        }
                        // The part of the window inside the band; near the panel's first rows it
                        // reaches past row 0, where there is nothing.
                        let first = yy.saturating_sub(my).max(lo) - lo;
                        let last = (yy + my).min(hi) - lo;
                        acc.copy_from_slice(&band[first * sx..(first + 1) * sx]);
                        for row in first + 1..=last {
                            let src = &band[row * sx..(row + 1) * sx];
                            for (a, b) in acc.iter_mut().zip(src.iter()) {
                                *a = if grow { (*a).max(*b) } else { (*a).min(*b) };
                            }
                        }
                        self.pixels[out..out + sx].copy_from_slice(&acc);
                    }
                }
            }
        }
    }

    /// Number of non-zero (lit) pixels — handy for tests and stats.
    pub fn lit_pixels(&self) -> usize {
        self.pixels.iter().filter(|&&p| p != 0).count()
    }

    /// Apply the printer's optical mirror in place (a no-op for [`Mirror::None`]).
    pub fn mirror(&mut self, m: Mirror) {
        if m.flip_x() {
            self.flip_x();
        }
        if m.flip_y() {
            self.flip_y();
        }
    }

    /// Mirror horizontally in place.
    pub fn flip_x(&mut self) {
        let w = self.width as usize;
        if w == 0 {
            return;
        }
        for row in self.pixels.chunks_exact_mut(w) {
            row.reverse();
        }
    }

    /// Mirror vertically in place. Swaps whole rows (a `memcpy`-speed `swap_with_slice`) rather than
    /// bytes, which matters at 50-90 Mpx per layer.
    pub fn flip_y(&mut self) {
        let w = self.width as usize;
        let h = self.height as usize;
        for y in 0..h / 2 {
            let (head, tail) = self.pixels.split_at_mut((h - 1 - y) * w);
            head[y * w..(y + 1) * w].swap_with_slice(&mut tail[..w]);
        }
    }
}

/// Min/max of `src[i-r ..= i+r]`. A window overhanging either end sees empty space: a shrink
/// returns 0 (material pulls back from the boundary), a grow just clamps.
#[inline]
fn span_extreme(src: &[u8], i: usize, r: usize, grow: bool) -> u8 {
    let n = src.len();
    if !grow && (i < r || i + r >= n) {
        return 0;
    }
    let (lo, hi) = (i.saturating_sub(r), (i + r).min(n - 1));
    let slice = &src[lo..=hi];
    if grow {
        slice.iter().copied().max().unwrap_or(0)
    } else {
        slice.iter().copied().min().unwrap_or(0)
    }
}

/// Flag every index within `r` of a **value transition** in `src` — the only places a window can be
/// non-uniform, hence the only outputs that can differ from the input. Returns whether any was set.
fn mark_dirty(src: &[u8], r: usize, out: &mut [bool]) -> bool {
    let n = src.len();
    out.fill(false);
    let mut any = false;
    for i in 1..n {
        if src[i] != src[i - 1] {
            any = true;
            // The transition sits between i-1 and i, so both sides' windows are affected.
            let lo = (i - 1).saturating_sub(r);
            let hi = (i + r).min(n - 1);
            out[lo..=hi].fill(true);
        }
    }
    any
}

/// [`mark_dirty`] over a pre-computed "this row differs from the previous one" flag list.
fn mark_dirty_flags(changes: &[bool], r: usize, out: &mut [bool]) -> bool {
    let n = changes.len();
    out.fill(false);
    let mut any = false;
    for (i, _) in changes.iter().enumerate().filter(|(_, c)| **c) {
        any = true;
        let lo = (i.saturating_sub(1)).saturating_sub(r);
        let hi = (i + r).min(n - 1);
        out[lo..=hi].fill(true);
    }
    any
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flip_y_swaps_rows() {
        let mut b = LayerBitmap::new(3, 3);
        b.fill_span(0, 0, 2, 7);
        b.set(1, 1, 9);
        b.flip_y();
        assert_eq!(&b.pixels[6..9], &[7, 7, 7], "top row moved to the bottom");
        assert_eq!(b.get(1, 1), 9, "the middle row of an odd height stays put");
        assert_eq!(&b.pixels[0..3], &[0, 0, 0]);
    }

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

    /// Solid `w`×`h` square centered in a 40×40 bitmap.
    fn square(side: u32) -> LayerBitmap {
        let mut b = LayerBitmap::new(40, 40);
        let lo = (40 - side) / 2;
        for y in lo..lo + side {
            b.fill_span(y, lo, lo + side - 1, 255);
        }
        b
    }

    #[test]
    fn compensation_zero_is_a_no_op() {
        let b = square(20);
        let mut c = b.clone();
        c.compensate(0, 0);
        assert_eq!(b, c, "the default must not touch a single pixel");
    }

    #[test]
    fn negative_radius_shrinks_the_square() {
        let mut b = square(20);
        b.compensate(-2, -2);
        // 2 px off every edge: 20 -> 16 per side.
        assert_eq!(b.lit_pixels(), 16 * 16);
        let (x0, y0, x1, y1) = b.lit_bounds().unwrap();
        assert_eq!((x1 - x0 + 1, y1 - y0 + 1), (16, 16));
    }

    #[test]
    fn positive_radius_grows_the_square() {
        let mut b = square(20);
        b.compensate(2, 2);
        assert_eq!(b.lit_pixels(), 24 * 24);
    }

    #[test]
    fn axes_are_independent() {
        // Non-square panels need a different pixel count per axis — shrink X only.
        let mut b = square(20);
        b.compensate(-3, 0);
        let (x0, y0, x1, y1) = b.lit_bounds().unwrap();
        assert_eq!(x1 - x0 + 1, 14, "X shrank by 3 per side");
        assert_eq!(y1 - y0 + 1, 20, "Y untouched");
    }

    #[test]
    fn erode_enlarges_an_interior_hole() {
        // The whole point of the feature: light bleed closes holes, so shrinking the solid opens
        // them back up.
        let mut b = square(20);
        for y in 18..22 {
            b.fill_span(y, 18, 21, 0); // punch a 4x4 hole in the middle
        }
        let before = b.lit_pixels();
        b.compensate(-1, -1);
        // Outer edge loses a ring AND the hole grows: 18x18 solid minus a 6x6 hole.
        assert_eq!(b.lit_pixels(), 18 * 18 - 6 * 6);
        assert!(b.lit_pixels() < before);
    }

    #[test]
    fn grayscale_edges_shrink_by_local_minimum() {
        // Anti-aliased coverage must survive as coverage, not be forced to 0/255.
        let mut b = LayerBitmap::new(9, 3);
        b.fill_span(1, 3, 5, 255);
        b.set(2, 1, 128); // soft edge pixel just outside the solid run
        b.compensate(-1, 0);
        // Erode = local min, so the soft pixel pulls its neighbor down rather than snapping.
        assert_eq!(b.get(3, 1), 128);
        assert_eq!(b.get(4, 1), 255, "interior untouched");
    }

    /// The definition: the extreme over the whole window, one axis after the other, with nothing
    /// but empty space outside the bitmap.
    fn compensate_by_definition(b: &LayerBitmap, rx: i32, ry: i32) -> LayerBitmap {
        let pass = |src: &LayerBitmap, r: i32, dx: i64, dy: i64| {
            let mut out = src.clone();
            for y in 0..src.height {
                for x in 0..src.width {
                    let window = (-i64::from(r.abs())..=i64::from(r.abs())).map(|k| {
                        let (px, py) = (i64::from(x) + k * dx, i64::from(y) + k * dy);
                        let inside = (0..i64::from(src.width)).contains(&px)
                            && (0..i64::from(src.height)).contains(&py);
                        if inside {
                            src.get(px as u32, py as u32)
                        } else {
                            0
                        }
                    });
                    let v = if r > 0 { window.max() } else { window.min() };
                    out.set(x, y, v.unwrap());
                }
            }
            out
        };
        pass(&pass(b, rx, 1, 0), ry, 0, 1)
    }

    #[test]
    fn compensation_matches_its_definition_up_to_every_edge() {
        // Gray blocks that touch each edge and corner of the panel, and one in the middle. A part
        // within the growth of the panel's first rows used to panic.
        let blocks = [
            (0, 0, 3, 2),
            (9, 0, 12, 4),
            (4, 1, 6, 5),
            (0, 7, 2, 10),
            (13, 12, 15, 13),
            (5, 6, 11, 9),
            (0, 0, 15, 13),
        ];
        for &(x0, y0, x1, y1) in &blocks {
            let mut b = LayerBitmap::new(16, 14);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    b.set(x, y, 100 + ((x * 31 + y * 17) % 156) as u8);
                }
            }
            for rx in -3..=3 {
                for ry in -3..=3 {
                    let mut c = b.clone();
                    c.compensate(rx, ry);
                    assert_eq!(
                        c,
                        compensate_by_definition(&b, rx, ry),
                        "block {x0},{y0}..{x1},{y1} by {rx},{ry}"
                    );
                }
            }
        }
    }

    #[test]
    fn blank_layer_is_untouched() {
        let mut b = LayerBitmap::new(16, 16);
        b.compensate(-2, 2);
        assert!(b.is_blank());
    }
}
