// SPDX-License-Identifier: AGPL-3.0-or-later
//! A coarse occupancy grid of the model, for finding islands.
//!
//! Triangle-level tests are fragile on sculpted, non-manifold or bad-normal STLs (the kind people
//! actually print): they miss surfaces and misjudge inside from outside. Slicing the model fills
//! cross-sections solidly regardless of mesh quality. Its cells are far too coarse to judge whether
//! a support touches the model; that is [`FineSolid`](crate::fine::FineSolid)'s job.

use crate::fine::for_each_index;
use glam::Vec2;
use oni_geo::PositionedModel;
use oni_slice::{whole_um_cell, CpuSlicer, SliceParams, Slicer};
use oni_types::{AntiAlias, Mirror, Resolution};

/// Cap per-axis cell count (bounds memory: 320³ ≈ 33 M booleans ≈ 33 MB).
const MAX_CELLS_PER_AXIS: f32 = 320.0;
const MIN_CELL_MM: f32 = 0.25;

/// Occupancy grid. Z origin is the plate (0); `(ox, oy)` is the world XY of cell (0, 0).
pub struct SolidGrid {
    ox: f32,
    oy: f32,
    cell: f32,
    nx: usize,
    ny: usize,
    nz: usize,
    occ: Vec<bool>, // len nx*ny*nz, index = (k*ny + j)*nx + i
}

impl SolidGrid {
    /// Voxelize a positioned model by slicing it at an adaptive cell size.
    pub fn build(model: &PositionedModel) -> SolidGrid {
        Self::from_slicer(model, &CpuSlicer::new(model))
    }

    /// [`Self::build`] with `model`'s slicer already made: preparing one is a good part of the
    /// work on a dense mesh.
    pub(crate) fn from_slicer(model: &PositionedModel, slicer: &CpuSlicer) -> SolidGrid {
        let empty = SolidGrid {
            ox: 0.0,
            oy: 0.0,
            cell: 1.0,
            nx: 0,
            ny: 0,
            nz: 0,
            occ: Vec::new(),
        };
        let Some(bb) = model.world_aabb() else {
            return empty;
        };
        let size = bb.size();
        let max_dim = size.x.max(size.y).max(bb.max.z).max(1.0);
        let cell = whole_um_cell((max_dim / MAX_CELLS_PER_AXIS).max(MIN_CELL_MM));
        let pad = cell;
        let ox = bb.min.x - pad;
        let oy = bb.min.y - pad;
        let nx = (((size.x + 2.0 * pad) / cell).ceil() as usize + 1).max(1);
        let ny = (((size.y + 2.0 * pad) / cell).ceil() as usize + 1).max(1);
        let nz = ((bb.max.z / cell).ceil() as usize + 1).max(1);

        let params = SliceParams {
            resolution: Resolution::new(nx as u32, ny as u32),
            pixel_size_um: (cell * 1000.0, cell * 1000.0),
            layer_height_um: (cell * 1000.0).round().max(1.0) as u32,
            plate_origin_mm: Vec2::new(ox, oy),
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            // Geometry analysis, not an exposure: collision/overhang detection must see the true
            // surface, so the print-time light-bleed correction never applies here.
            xy_compensation_mm: [0.0, 0.0],
        };
        let occ = for_each_index(nz, |k| match slicer.slice_layer(k as u32, &params) {
            Ok(layer) => layer.bitmap.pixels.iter().map(|&px| px != 0).collect(),
            Err(_) => vec![false; nx * ny],
        })
        .concat();
        SolidGrid {
            ox,
            oy,
            cell,
            nx,
            ny,
            nz,
            occ,
        }
    }

    pub fn dims(&self) -> (usize, usize, usize) {
        (self.nx, self.ny, self.nz)
    }
    pub fn cell(&self) -> f32 {
        self.cell
    }
    pub fn origin_xy(&self) -> (f32, f32) {
        (self.ox, self.oy)
    }
    /// World Z at the center of layer `k`.
    pub fn layer_z(&self, k: usize) -> f32 {
        (k as f32 + 0.5) * self.cell
    }
    /// The solid mask for layer `k` (`ny*nx`, row-major).
    pub fn layer(&self, k: usize) -> &[bool] {
        let base = k * self.ny * self.nx;
        &self.occ[base..base + self.nx * self.ny]
    }
}

#[cfg(test)]
impl SolidGrid {
    /// Build a grid directly from an occupancy vector (index `(k*ny + j)*nx + i`), origin at
    /// world (0, 0) — lets detection/routing tests state exact cell patterns instead of relying
    /// on mesh rasterization.
    pub(crate) fn from_raw(
        nx: usize,
        ny: usize,
        nz: usize,
        cell: f32,
        occ: Vec<bool>,
    ) -> SolidGrid {
        assert_eq!(occ.len(), nx * ny * nz);
        SolidGrid {
            ox: 0.0,
            oy: 0.0,
            cell,
            nx,
            ny,
            nz,
            occ,
        }
    }
}
