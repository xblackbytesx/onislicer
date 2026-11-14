// SPDX-License-Identifier: AGPL-3.0-or-later
//! 3D model hollowing for OniSlicer.
//!
//! Offsets an **inner shell** inward from the surface by a uniform `wall_mm`, so the print is a shell.
//! Pipeline: slice-based **voxelization** (robust on bad meshes) → interior **distance transform** →
//! **surface-nets** isosurface at `interior_distance = wall`. The result is just *more triangles*: the
//! slicer cuts the shell's interior out of the body by the shell's own parity, whichever way the
//! shell is wound, so the wall prints solid and the cavity empty. The outer mesh is never touched —
//! only the hidden inner shell comes from voxels.
//!
//! **Resolution is deterministic + device-independent**: the voxel `cell` is a pure function of
//! `(model size, wall)` with fixed caps compiled in — the *same* input yields the *same* geometry on
//! every machine (a weaker device is only slower). Clean-room: built from the standard chamfer-DT /
//! surface-nets algorithms.

pub mod dt;
pub mod surface_nets;
pub mod voxel;

use oni_geo::Mesh;
use voxel::VoxelGrid;

/// Target voxels across one wall thickness (sets the ideal cell size).
const VOXELS_PER_WALL: f32 = 4.0;
/// Fixed worst-case grid cap (bounds peak memory; identical on every device). 400³ ≈ 64 MB occupancy.
const MAX_CELLS_PER_AXIS: f32 = 400.0;
/// Floor on cell size (mm) regardless of how thin the wall is.
const MIN_CELL_MM: f32 = 0.05;

/// Result of a hollow operation.
pub struct HollowOutcome {
    /// The inner-shell mesh (in the input mesh's frame), or `None` if the model is too thin to hollow
    /// at this wall thickness (no interior deeper than `wall`).
    pub shell: Option<Mesh>,
    /// True when the fixed grid cap forced a coarser-than-ideal voxel size (the hidden inner shell is
    /// less smooth, but still identical across devices; the outer surface is unaffected).
    pub under_resolved: bool,
}

impl HollowOutcome {
    fn empty() -> Self {
        Self {
            shell: None,
            under_resolved: false,
        }
    }
}

/// Hollow `mesh` to a uniform `wall_mm` wall, returning the inner shell (mesh-local coordinates).
pub fn hollow(mesh: &Mesh, wall_mm: f32) -> HollowOutcome {
    let wall = wall_mm.max(MIN_CELL_MM);
    let Some(bb) = mesh.aabb() else {
        return HollowOutcome::empty();
    };
    let s = bb.size();
    let max_dim = s.x.max(s.y).max(s.z).max(1e-3);

    // Deterministic resolution: ideal = wall/4, floored by the fixed per-axis cap (large models) and a
    // hard minimum. Pure function of (max_dim, wall) → identical on every device.
    let ideal = wall / VOXELS_PER_WALL;
    let cap = max_dim / MAX_CELLS_PER_AXIS;
    let cell = ideal.max(cap).max(MIN_CELL_MM);
    let under_resolved = cell > ideal * 1.001;
    let pad_cells = (wall / cell).ceil() as usize + 2;

    let Some(grid) = VoxelGrid::build(mesh, cell, pad_cells) else {
        return HollowOutcome::empty();
    };
    let dist = dt::interior_distance_mm(&grid);
    let tris = surface_nets::extract(&grid, &dist, wall);
    HollowOutcome {
        shell: (!tris.is_empty()).then(|| Mesh::new(tris)),
        under_resolved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;
    use oni_geo::{Mesh, Triangle};

    /// Axis-aligned box `[min, min+size]` (12 triangles); winding irrelevant to the voxelizer.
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
        let quad = |a: usize, b: usize, c: usize, d: usize| {
            [
                Triangle::new(p[a], p[b], p[c]),
                Triangle::new(p[a], p[c], p[d]),
            ]
        };
        let mut t = Vec::new();
        t.extend(quad(0, 3, 2, 1));
        t.extend(quad(4, 5, 6, 7));
        t.extend(quad(0, 1, 5, 4));
        t.extend(quad(2, 3, 7, 6));
        t.extend(quad(1, 2, 6, 5));
        t.extend(quad(0, 4, 7, 3));
        Mesh::new(t)
    }

    #[test]
    fn cube_hollows_to_an_inset_shell() {
        let cube = box_mesh(Vec3::ZERO, Vec3::splat(20.0));
        let out = hollow(&cube, 2.0);
        let shell = out.shell.expect("20mm cube should hollow at a 2mm wall");
        assert!(!out.under_resolved);
        let bb = shell.aabb().expect("shell has geometry");
        // Inner cavity ≈ [2, 18] on every axis (allow chamfer + voxel slack).
        for axis in 0..3 {
            let (mn, mx) = (bb.min.to_array()[axis], bb.max.to_array()[axis]);
            assert!(
                (1.4..=2.7).contains(&mn),
                "inner wall min on axis {axis} = {mn}"
            );
            assert!(
                (17.3..=18.6).contains(&mx),
                "inner wall max on axis {axis} = {mx}"
            );
        }
    }

    #[test]
    fn too_thin_to_hollow_returns_none() {
        // 3 mm thick slab can't hold a 2 mm wall on both faces (needs > 4 mm).
        let slab = box_mesh(Vec3::ZERO, Vec3::new(20.0, 20.0, 3.0));
        assert!(hollow(&slab, 2.0).shell.is_none());
    }

    #[test]
    fn resolution_is_deterministic() {
        let cube = box_mesh(Vec3::ZERO, Vec3::splat(20.0));
        let a = hollow(&cube, 2.0).shell.unwrap();
        let b = hollow(&cube, 2.0).shell.unwrap();
        assert_eq!(
            a.triangles.len(),
            b.triangles.len(),
            "same input → same geometry"
        );
    }

    #[test]
    fn very_thin_wall_warns_but_still_hollows() {
        // 0.1 mm wall → ideal cell 0.025 mm is below MIN_CELL_MM (0.05) → clamped/coarsened. (A tiny
        // model so the test stays light; the per-axis cap path produces the same `under_resolved`.)
        let cube = box_mesh(Vec3::ZERO, Vec3::splat(5.0));
        let out = hollow(&cube, 0.1);
        assert!(
            out.under_resolved,
            "sub-MIN_CELL wall should report under-resolved"
        );
        assert!(out.shell.is_some(), "still produces a shell");
    }
}
