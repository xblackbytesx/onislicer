// SPDX-License-Identifier: AGPL-3.0-or-later
//! Slice-based occupancy voxelization (robust on non-manifold / bad-normal meshes — same technique as
//! `oni-support`'s `SolidGrid`, but a fresh grid **padded on all 6 faces** so the inner-shell
//! distance transform and isosurface are well defined right up to the model boundary).
//!
//! Cubic isotropic voxels. The grid is built in the mesh's **local** frame: the model is translated
//! into the positive octant for slicing (the slicer samples world Z from the plate up), and `origin`
//! records the local-frame position of voxel `(0,0,0)`'s center-minus-half-cell so the surface
//! extractor can map cells back to local coordinates.

use glam::{Vec2, Vec3};
use oni_geo::{Mesh, PositionedModel};
use oni_slice::{CpuSlicer, SliceParams, Slicer};
use oni_types::{AntiAlias, Mirror, Resolution};

pub struct VoxelGrid {
    pub(crate) nx: usize,
    pub(crate) ny: usize,
    pub(crate) nz: usize,
    pub(crate) cell: f32,
    /// Local-frame position of the grid origin; voxel `(i,j,k)` center = `origin + (i+0.5, j+0.5,
    /// k+0.5) * cell`.
    pub(crate) origin: Vec3,
    pub(crate) occ: Vec<bool>, // len nx*ny*nz, index = (k*ny + j)*nx + i
}

impl VoxelGrid {
    /// Wrap an occupancy mask that was voxelized elsewhere.
    ///
    /// Exists so a region found by another pass — a resin trap or suction cup from
    /// `oni_slice::trap` — can be run through [`crate::dt`] + [`crate::surface_nets`] to get its
    /// actual surface. Those detectors can't call into this crate (it depends on `oni-slice`, not
    /// the other way round), so they hand back a mask and the caller meshes it here.
    ///
    /// `occ` must be `nx * ny * nz` long, indexed `(k * ny + j) * nx + i`.
    pub fn from_occupancy(
        origin: Vec3,
        cell: f32,
        nx: usize,
        ny: usize,
        nz: usize,
        occ: Vec<bool>,
    ) -> Option<Self> {
        (occ.len() == nx * ny * nz && nx > 0 && ny > 0 && nz > 0).then_some(Self {
            nx,
            ny,
            nz,
            cell: cell.max(1e-3),
            origin,
            occ,
        })
    }

    /// Voxelize `mesh` at cubic pitch `cell` with `pad_cells` empty cells around every face.
    /// `cell` is a whole number of micrometers ([`oni_slice::whole_um_cell`]), so that a slice
    /// is exactly one cell high. Returns `None` if the mesh has no bounding box (empty).
    pub fn build(mesh: &Mesh, cell: f32, pad_cells: usize) -> Option<VoxelGrid> {
        let bb = mesh.aabb()?;
        let size = bb.size();
        let cell = cell.max(1e-3);
        let pad = pad_cells as f32 * cell;
        let origin = bb.min - Vec3::splat(pad);
        let nx = ((size.x + 2.0 * pad) / cell).ceil() as usize + 1;
        let ny = ((size.y + 2.0 * pad) / cell).ceil() as usize + 1;
        let nz = ((size.z + 2.0 * pad) / cell).ceil() as usize + 1;
        if nx == 0 || ny == 0 || nz == 0 {
            return None;
        }

        // Shift the model into the positive octant so the slicer (which samples world Z from 0 up)
        // covers it with `pad` of empty space below.
        let mut pm = PositionedModel::new(mesh.clone());
        pm.translate(-origin);

        let params = SliceParams {
            resolution: Resolution::new(nx as u32, ny as u32),
            pixel_size_um: (cell * 1000.0, cell * 1000.0),
            layer_height_um: (cell * 1000.0).round().max(1.0) as u32,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            // Geometry analysis, not an exposure: the shell must be carved from the model as
            // modeled, so the print-time light-bleed correction never applies here.
            xy_compensation_mm: [0.0, 0.0],
        };
        let slicer = CpuSlicer::new(&pm);
        let mut occ = vec![false; nx * ny * nz];
        for k in 0..nz {
            if let Ok(layer) = slicer.slice_layer(k as u32, &params) {
                let base = k * ny * nx;
                for (idx, &px) in layer.bitmap.pixels.iter().enumerate() {
                    if idx < nx * ny && px != 0 {
                        occ[base + idx] = true;
                    }
                }
            }
        }
        Some(VoxelGrid {
            nx,
            ny,
            nz,
            cell,
            origin,
            occ,
        })
    }

    /// Local-frame world position of a lattice point (voxel-index coordinates; voxel centers are at
    /// integer lattice coordinates).
    #[inline]
    pub(crate) fn lattice_to_local(&self, l: Vec3) -> Vec3 {
        self.origin + (l + Vec3::splat(0.5)) * self.cell
    }
}
