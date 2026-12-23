// SPDX-License-Identifier: AGPL-3.0-or-later
//! A rasterized occupancy grid of the model, used for **robust** collision queries during routing.
//!
//! Triangle-level ray/parity tests are fragile on sculpted, non-manifold or bad-normal STLs (the
//! kind people actually print) — they miss surfaces and misjudge inside/outside, which is what let
//! pillars and bridges slip through the model. Voxelizing the model by slicing it (the slicer fills
//! cross-sections solidly regardless of mesh quality) gives a reliable "is this point solid / what's
//! the first solid below" query that routing builds on. Built once per generation, freed after.

use glam::{Vec2, Vec3};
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
        let slicer = CpuSlicer::new(model);
        let mut occ = vec![false; nx * ny * nz];
        for k in 0..nz {
            if let Ok(layer) = slicer.slice_layer(k as u32, &params) {
                let base = k * ny * nx;
                for (idx, &px) in layer.bitmap.pixels.iter().enumerate() {
                    if px != 0 {
                        occ[base + idx] = true;
                    }
                }
            }
        }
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

    fn cell_xy(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let i = ((x - self.ox) / self.cell).floor();
        let j = ((y - self.oy) / self.cell).floor();
        if i < 0.0 || j < 0.0 {
            return None;
        }
        let (i, j) = (i as usize, j as usize);
        (i < self.nx && j < self.ny).then_some((i, j))
    }

    /// Is world point `p` inside the model?
    #[cfg(test)]
    fn solid_at(&self, p: Vec3) -> bool {
        let Some((i, j)) = self.cell_xy(p.x, p.y) else {
            return false;
        };
        let k = (p.z / self.cell).floor();
        if k < 0.0 {
            return false;
        }
        let k = k as usize;
        k < self.nz && self.occ[(k * self.ny + j) * self.nx + i]
    }

    /// World Z of the highest solid cell strictly below `z` at `(x, y)` (skips the cell containing
    /// `z`, i.e. the contact's own surface), or `None` if the column is clear down to the plate.
    pub fn highest_solid_below(&self, x: f32, y: f32, z: f32) -> Option<f32> {
        let (i, j) = self.cell_xy(x, y)?;
        let kz = ((z / self.cell).floor() as i64).min(self.nz as i64);
        let mut k = kz - 1;
        while k >= 0 {
            let ku = k as usize;
            if self.occ[(ku * self.ny + j) * self.nx + i] {
                return Some(self.layer_z(ku));
            }
            k -= 1;
        }
        None
    }

    /// Like [`Self::highest_solid_below`] but **radius-aware**: the highest solid strictly below `z`
    /// within radius `r` of `(x, y)` — i.e. the highest obstruction a column of radius `r` descending
    /// here would touch with its *body*, not just its centerline. `None` if a disc of radius `r` is
    /// clear all the way to the plate. This is what stops a pillar clipping geometry beside it.
    /// The center may lie off the grid — the disc body can still reach solid cells inside it.
    pub fn highest_solid_below_radius(&self, x: f32, y: f32, z: f32, r: f32) -> Option<f32> {
        let kz = ((z / self.cell).floor() as i64).min(self.nz as i64);
        let mut k = kz - 1;
        while k >= 0 {
            if self.disc_solid(x, y, k as usize, r) {
                return Some(self.layer_z(k as usize));
            }
            k -= 1;
        }
        None
    }

    /// Is any solid cell within radius `r` of world point `p` (in the disc at `p`'s own layer)? Used
    /// to body-check an angled tip / strut along its length.
    pub fn solid_near(&self, p: Vec3, r: f32) -> bool {
        let k = (p.z / self.cell).floor();
        if k < 0.0 {
            return false;
        }
        let k = k as usize;
        k < self.nz && self.disc_solid(p.x, p.y, k, r)
    }

    /// Does the disc of radius `r` centered at world `(x, y)` overlap any solid cell on layer `k`?
    /// Exact disc-vs-cell-square test (clamp the query point to each candidate cell's box), so a body
    /// reaching *into* a cell counts even when that cell's center is just past `r`. The candidate
    /// range comes from the disc's world extent, **not** the center cell — a center just off the
    /// grid edge (e.g. a routed column beside the model's bbox) must still see the cells its body
    /// reaches into; the old center-on-grid gate let such a column graze a boundary face unnoticed.
    fn disc_solid(&self, x: f32, y: f32, k: usize, r: f32) -> bool {
        let span = |c: f32, origin: f32, n: usize| -> Option<(usize, usize)> {
            let a = (((c - r - origin) / self.cell).floor() as i64).max(0);
            let b = (((c + r - origin) / self.cell).floor() as i64).min(n as i64 - 1);
            (a <= b).then_some((a as usize, b as usize))
        };
        let Some((i0, i1)) = span(x, self.ox, self.nx) else {
            return false;
        };
        let Some((j0, j1)) = span(y, self.oy, self.ny) else {
            return false;
        };
        let r2 = r * r;
        let base = k * self.ny * self.nx;
        for jj in j0..=j1 {
            let cy0 = self.oy + jj as f32 * self.cell;
            let dy = y.clamp(cy0, cy0 + self.cell) - y;
            let row = base + jj * self.nx;
            for ii in i0..=i1 {
                if !self.occ[row + ii] {
                    continue;
                }
                let cx0 = self.ox + ii as f32 * self.cell;
                let dx = x.clamp(cx0, cx0 + self.cell) - x;
                if dx * dx + dy * dy <= r2 {
                    return true;
                }
            }
        }
        false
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

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::{Mesh, Triangle};

    fn box_mesh(min: Vec3, size: Vec3) -> Mesh {
        let v = |dx: f32, dy: f32, dz: f32| Vec3::new(min.x + dx, min.y + dy, min.z + dz);
        let (sx, sy, sz) = (size.x, size.y, size.z);
        let p = [
            v(0.0, 0.0, 0.0),
            v(sx, 0.0, 0.0),
            v(sx, sy, 0.0),
            v(0.0, sy, 0.0),
            v(0.0, 0.0, sz),
            v(sx, 0.0, sz),
            v(sx, sy, sz),
            v(0.0, sy, sz),
        ];
        let quad = |a, b, c, d| {
            [
                Triangle::new(p[a], p[b], p[c]),
                Triangle::new(p[a], p[c], p[d]),
            ]
        };
        let mut t = Vec::new();
        for q in [
            quad(0, 3, 2, 1),
            quad(4, 5, 6, 7),
            quad(0, 1, 5, 4),
            quad(2, 3, 7, 6),
            quad(1, 2, 6, 5),
            quad(0, 4, 7, 3),
        ] {
            t.extend(q);
        }
        Mesh::new(t)
    }

    #[test]
    fn occupancy_inside_outside() {
        let model = PositionedModel::new(box_mesh(Vec3::ZERO, Vec3::new(10.0, 10.0, 6.0)));
        let g = SolidGrid::build(&model);
        assert!(
            g.solid_at(Vec3::new(5.0, 5.0, 3.0)),
            "center should be solid"
        );
        assert!(
            !g.solid_at(Vec3::new(5.0, 5.0, 9.0)),
            "above the box is empty"
        );
        assert!(
            !g.solid_at(Vec3::new(20.0, 5.0, 3.0)),
            "outside XY is empty"
        );
        // A point above the box: the highest solid below it is the box top (~6 mm).
        let top = g.highest_solid_below(5.0, 5.0, 9.0).expect("box is below");
        assert!((top - 6.0).abs() < 0.6, "box top ~6mm, got {top}");
    }

    #[test]
    fn disc_query_reaches_in_from_an_off_grid_center() {
        // A column centered just outside the grid whose disc body reaches the box face must still
        // report the obstruction (a routed column beside the model's bbox otherwise grazes it).
        let model = PositionedModel::new(box_mesh(Vec3::ZERO, Vec3::new(10.0, 10.0, 6.0)));
        let g = SolidGrid::build(&model);
        assert!(
            g.cell_xy(-0.3, 5.0).is_none(),
            "test premise: center is off the grid"
        );
        let top = g.highest_solid_below_radius(-0.3, 5.0, 9.0, 0.6);
        assert!(top.is_some(), "disc overlapping the box face must be seen");
        assert!(
            (top.unwrap() - 6.0).abs() < 0.6,
            "obstruction is the box top, got {top:?}"
        );
        // Far away stays clear.
        assert!(g.highest_solid_below_radius(-5.0, 5.0, 9.0, 0.6).is_none());
    }
}
