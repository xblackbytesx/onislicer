// SPDX-License-Identifier: AGPL-3.0-or-later
//! The slicer backend trait and its parameters/outputs.

use crate::bitmap::LayerBitmap;
use glam::Vec2;
use oni_types::{AntiAlias, Mirror, Resolution};

/// The cell size to use for an analysis grid that wants cubes of about `cell_mm`: the next whole
/// micrometer up.
///
/// Such a grid is built by slicing at a layer height of one cell, and a layer height is a whole
/// number of micrometers. With a cell that is not, layer and cell drift apart by up to half a
/// micrometer each, which over a few hundred cells puts everything near the top of a tall model
/// a fraction of a millimeter off. Up, so a cap on the number of cells still holds.
pub fn whole_um_cell(cell_mm: f32) -> f32 {
    // The slack keeps a cell that is whole but for f32 rounding (0.3) as it is.
    (cell_mm * 1000.0 - 0.01).ceil().max(1.0) / 1000.0
}

/// Everything a slicer needs to rasterize a layer, independent of the model.
#[derive(Debug, Clone, Copy)]
pub struct SliceParams {
    /// Output pixel grid (the printer's LCD resolution).
    pub resolution: Resolution,
    /// Physical pixel pitch in micrometers `(x, y)`.
    pub pixel_size_um: (f32, f32),
    /// Layer height in micrometers.
    pub layer_height_um: u32,
    /// World XY (millimeters) that maps to pixel (0, 0). Usually the plate's front-left corner.
    pub plate_origin_mm: Vec2,
    /// Optical mirror applied to the output bitmap.
    pub mirror: Mirror,
    /// Anti-aliasing mode.
    pub antialias: AntiAlias,
    /// **X/Y size compensation** in millimeters, per axis `[x, y]`: how much to grow (positive) or
    /// shrink (negative) the exposed area, to cancel UV light bleed. Converted to whole pixels per
    /// axis using [`Self::pixel_size_um`], so non-square pixels get the right count on each axis.
    /// `[0.0, 0.0]` = disabled (no work done at all).
    ///
    /// Applied to the **composited** layer (see `MultiSlicer::slice_layer`), never per object —
    /// eroding objects separately and then unioning them would carve a false seam where two parts
    /// touch. Analysis paths that build their own params (pre-flight voxelization) leave this at
    /// zero on purpose: they must see true geometry, not the exposure correction.
    pub xy_compensation_mm: [f32; 2],
}

impl SliceParams {
    pub fn layer_height_mm(&self) -> f32 {
        self.layer_height_um as f32 / 1000.0
    }

    /// The height (mm) at which layer `z_index` is cut: exactly the middle of the layer, the same
    /// height Lychee cuts at (its layers matched ours pixel for pixel, 2026-12-04). A flat face
    /// lying exactly on it is decided by `oni_geo::intersect_triangle_z`'s on-plane rule, never
    /// by moving the cut: even a half-micron offset shifts every sloped outline.
    pub fn plane_z_mm(&self, z_index: u32) -> f32 {
        (z_index as f32 + 0.5) * self.layer_height_mm()
    }

    /// Pixel pitch in millimeters `(x, y)`.
    pub fn pixel_mm(&self) -> (f32, f32) {
        (self.pixel_size_um.0 / 1000.0, self.pixel_size_um.1 / 1000.0)
    }

    /// Map a world XY point (mm) into fractional pixel coordinates.
    pub fn world_to_pixel(&self, p: Vec2) -> Vec2 {
        let (mx, my) = self.pixel_mm();
        Vec2::new(
            (p.x - self.plate_origin_mm.x) / mx,
            (p.y - self.plate_origin_mm.y) / my,
        )
    }

    /// Physical build area in millimeters `(x, y)`.
    pub fn build_size_mm(&self) -> (f32, f32) {
        let (mx, my) = self.pixel_mm();
        (self.resolution.x as f32 * mx, self.resolution.y as f32 * my)
    }
}

/// One rasterized layer.
#[derive(Debug, Clone)]
pub struct SlicedLayer {
    /// Zero-based layer index.
    pub index: u32,
    /// Absolute Z height of this layer's top surface, in micrometers.
    pub z_um: u32,
    pub bitmap: LayerBitmap,
}

#[derive(Debug, thiserror::Error)]
pub enum SliceError {
    #[error("slicing cancelled")]
    Cancelled,
    #[error("invalid slice parameters: {0}")]
    InvalidParams(String),
    #[error("layer sink error: {0}")]
    Sink(String),
}

/// A slicing backend. Construct one per model (so it can bake/upload the geometry once), then
/// rasterize individual layers. Implementors must be `Send + Sync` so the driver can run layers
/// in parallel.
pub trait Slicer: Send + Sync {
    /// World-space Z extent of the (positioned) model, in millimeters `(min, max)`.
    fn z_extent_mm(&self) -> (f32, f32);

    /// Rasterize a single layer by index.
    fn slice_layer(&self, z_index: u32, params: &SliceParams) -> Result<SlicedLayer, SliceError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Layer heights are whole micrometers, so a grid cell must be too, or the voxel layers drift
    /// from the slices they are read from. Never finer than asked, and a whole one is left alone.
    #[test]
    fn a_grid_cell_is_a_whole_number_of_micrometers() {
        assert_eq!(whole_um_cell(0.3), 0.3);
        assert_eq!(whole_um_cell(0.05), 0.05);
        assert_eq!(whole_um_cell(0.0), 0.001);
        for i in 1..4000 {
            let asked = i as f32 * 0.000_737;
            let cell = whole_um_cell(asked);
            let um = (cell * 1000.0).round();
            assert_eq!(cell, um / 1000.0, "{asked}");
            assert!(
                cell > asked - 2e-5 && cell < asked + 0.0011,
                "{asked}: {cell}"
            );
        }
    }
}
