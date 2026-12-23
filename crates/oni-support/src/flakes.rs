// SPDX-License-Identifier: AGPL-3.0-or-later
//! Loose pieces too thin for [`FineSolid`] to see: at the print's own layer height they start with
//! nothing below them, and join the rest of the model within one of its thicker layers.

use crate::fine::{for_each_index, FineSolid};
use oni_slice::{CpuSlicer, IslandParams, IslandScanner, SlicedLayer, Slicer};

/// Layers looked at in one go. Each batch also reads the layer below its first.
const BATCH: usize = 32;

/// One loose piece, as it is on its first printed layer.
pub(crate) struct Flake {
    /// The layer of the [`FineSolid`] in which it shows up.
    pub layer: usize,
    /// Its underside (mm).
    pub z: f32,
    /// Its pixels on the [`FineSolid`]'s raster.
    pub pixels: Vec<usize>,
}

/// The loose pieces of a print in layers of `layer_um`, from the plate up. The size that counts is
/// the one the print check reports, so what is listed there is what is anchored here.
pub(crate) fn find(slicer: &CpuSlicer, solid: &FineSolid, layer_um: u32) -> Vec<Flake> {
    let (nx, _, nz) = solid.dims();
    let dz = solid.layer_height();
    let height = layer_um as f32 / 1000.0;
    if nz == 0 || layer_um == 0 {
        return Vec::new();
    }
    let params = solid.slice_params(layer_um);
    let layers = (nz as f32 * dz / height).ceil() as usize;
    let found = for_each_index(layers.div_ceil(BATCH), |b| {
        let first = b * BATCH;
        let mut scanner = IslandScanner::new(&params, IslandParams::default());
        let mut kept: Vec<SlicedLayer> = Vec::new();
        let mut flakes = Vec::new();
        for n in first.saturating_sub(1)..(first + BATCH).min(layers) {
            let Ok(layer) = slicer.slice_layer(n as u32, &params) else {
                continue;
            };
            scanner.push(&layer);
            kept.push(layer);
        }
        for i in scanner.finish().islands {
            // The scanner takes what it is shown first for the plate, so that is never listed.
            let Some(l) = kept.iter().find(|l| l.index == i.layer) else {
                continue;
            };
            let lit = |p: usize| l.bitmap.pixels[p] != 0;
            let Some(start) = solid.nearest_pixel(i.pos_mm, lit) else {
                continue;
            };
            // Sliced through the middle of each layer, on both rasters.
            let middle = (i.layer as f32 + 0.5) * height;
            flakes.push(Flake {
                layer: ((middle / dz - 0.5).ceil().max(0.0) as usize).min(nz - 1),
                z: i.layer as f32 * height,
                pixels: piece(start, nx, l.bitmap.pixels.len(), lit),
            });
        }
        flakes
    });
    found.into_iter().flatten().collect()
}

/// The pixels joined to `start` side by side.
fn piece(start: usize, nx: usize, len: usize, lit: impl Fn(usize) -> bool) -> Vec<usize> {
    let mut out = vec![start];
    let mut seen = std::collections::HashSet::from([start]);
    let mut at = 0;
    while at < out.len() {
        let i = out[at];
        // The raster has an empty border, so no neighbor wraps to another row.
        for n in [i.wrapping_sub(1), i + 1, i.wrapping_sub(nx), i + nx] {
            if n < len && lit(n) && seen.insert(n) {
                out.push(n);
            }
        }
        at += 1;
    }
    out
}
