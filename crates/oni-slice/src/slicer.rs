// SPDX-License-Identifier: AGPL-3.0-or-later
//! The slicer backend trait and its parameters/outputs.

use crate::bitmap::LayerBitmap;
use glam::Vec2;
use oni_types::{AntiAlias, Mirror, Resolution};

/// How far below the middle of each layer it is cut (mm): half a micron, far above f32 noise at
/// any build height and far below anything a printer can show. See [`SliceParams::plane_z_mm`].
pub const TIE_NUDGE_MM: f32 = 0.0005;

/// Everything a slicer needs to rasterize a layer, independent of the model.
#[derive(Debug, Clone, Copy)]
pub struct SliceParams {
    /// Output pixel grid (the printer's LCD resolution).
    pub resolution: Resolution,
    /// Physical pixel pitch in micrometres `(x, y)`.
    pub pixel_size_um: (f32, f32),
    /// Layer height in micrometres.
    pub layer_height_um: u32,
    /// World XY (millimetres) that maps to pixel (0, 0). Usually the plate's front-left corner.
    pub plate_origin_mm: Vec2,
    /// Optical mirror applied to the output bitmap.
    pub mirror: Mirror,
    /// Anti-aliasing mode.
    pub antialias: AntiAlias,
    /// **X/Y size compensation** in millimetres, per axis `[x, y]`: how much to grow (positive) or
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

    /// The height (mm) at which layer `z_index` is cut: the middle of the layer, lowered by
    /// [`TIE_NUDGE_MM`].
    ///
    /// The nudge only matters for a flat face lying *exactly* on the middle, which CAD models hit
    /// often (a face at 5.65 mm is the middle of a 20 µm layer). Such a face covers exactly half the
    /// layer, so neither choice is more correct; cutting just below it breaks the tie the way
    /// Lychee does: a face where material starts is left for the next layer, a face where it ends
    /// is still cured. Measured on Lychee 8.0.5's own file, 4 of 4 ties (2026-12-04).
    pub fn plane_z_mm(&self, z_index: u32) -> f32 {
        (z_index as f32 + 0.5) * self.layer_height_mm() - TIE_NUDGE_MM
    }

    /// Pixel pitch in millimetres `(x, y)`.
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

    /// Physical build area in millimetres `(x, y)`.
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
    /// Absolute Z height of this layer's top surface, in micrometres.
    pub z_um: u32,
    pub bitmap: LayerBitmap,
}

/// What a slicer backend can do — used to pick a backend and validate jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlicerCaps {
    pub grayscale: bool,
    pub gpu: bool,
    pub max_resolution: Option<Resolution>,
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
    /// World-space Z extent of the (positioned) model, in millimetres `(min, max)`.
    fn z_extent_mm(&self) -> (f32, f32);

    /// Rasterize a single layer by index.
    fn slice_layer(&self, z_index: u32, params: &SliceParams) -> Result<SlicedLayer, SliceError>;

    fn capabilities(&self) -> SlicerCaps;
}
