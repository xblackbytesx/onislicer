// SPDX-License-Identifier: AGPL-3.0-or-later
//! Resin-trap (enclosed-void) pre-flight detection.
//!
//! A **resin trap** is a pocket of empty space fully enclosed by cured material: uncured resin can't
//! escape it during the print, causing suction-cup delamination on peel or a pressure blowout. The
//! classic case is a model hollowed with no drain hole — the cavity is sealed.
//!
//! Detection voxelizes the **final printable geometry** — the model with its hollow cavity carved
//! and its drain channels cut — into a 3D occupancy grid, then flood-fills the *empty* cells from
//! the grid boundary. Any empty cell the flood can't reach is enclosed → a trap. Crucially the grid
//! is built through [`MultiSlicer`], the same compositor the exporter uses, so the hollow shell
//! (carved even-odd) **and** the drain holes (`erase_drain_holes` subtracts them from the composited
//! layer) are both reflected: adding a drain hole opens a channel from the cavity to the boundary,
//! the flood reaches it, and the trap clears — exactly the "did my drain actually release it?" loop.
//!
//! The grid is padded one empty cell on all six faces so the exterior is a single connected shell to
//! seed from (a cavity open only at the model's base still counts as drained). Supports are **not**
//! included: they don't seal cavities and detection should be independent of support state. Results
//! come back in the models' own world frame.

use crate::multi::MultiSlicer;
use crate::slicer::{SliceParams, Slicer};
use glam::{Vec2, Vec3};
use oni_geo::{Aabb, PositionedModel};
use oni_types::{AntiAlias, Mirror, Resolution};

/// One detected enclosed void, in world coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResinTrap {
    /// World-space bounding box of the enclosed empty region.
    pub aabb: Aabb,
    /// World centroid (cell-count-weighted), a good spot to anchor a drain hole.
    pub centroid: Vec3,
    /// Approximate trapped volume (voxel count × cell³), mm³.
    pub volume_mm3: f32,
}

/// Detection tuning.
#[derive(Debug, Clone, Copy)]
pub struct TrapParams {
    /// Ignore voids smaller than this (mm³) — voxel-scale specks aren't print failures.
    pub min_volume_mm3: f32,
    /// Per-axis cell cap (bounds memory: 256³ ≈ 16 M cells × 2 masks ≈ 33 MB).
    pub max_cells_per_axis: usize,
    /// Floor on the voxel edge (mm); the grid never gets finer than this even for tiny models.
    pub min_cell_mm: f32,
}

impl Default for TrapParams {
    fn default() -> Self {
        Self {
            min_volume_mm3: 1.0,
            max_cells_per_axis: 256,
            min_cell_mm: 0.3,
        }
    }
}

/// Detect resin traps in the union of `models` (each already positioned, with its hollow shell +
/// drain holes attached; supports are ignored). Empty when there's no geometry.
pub fn detect_resin_traps(models: &[PositionedModel], params: &TrapParams) -> Vec<ResinTrap> {
    let bb = models
        .iter()
        .filter_map(|m| m.world_aabb())
        .reduce(|a, b| a.union(&b));
    let Some(bb) = bb else {
        return Vec::new();
    };
    let size = bb.size();
    let max_dim = size.x.max(size.y).max(size.z).max(1.0);
    let cell = (max_dim / params.max_cells_per_axis as f32).max(params.min_cell_mm);

    // Pad one empty cell on every face. Shift the models up so the padded grid's floor sits at world
    // z = 0 (the slicer measures layers from z = 0): the shifted model rests at z = cell, leaving an
    // empty layer beneath it, so a cavity open only at the base connects to the exterior.
    let shift_z = cell - bb.min.z;
    let ox = bb.min.x - cell;
    let oy = bb.min.y - cell;
    let span = |extent: f32| ((extent + 2.0 * cell) / cell).ceil() as usize + 1;
    let (nx, ny, nz) = (span(size.x), span(size.y), span(size.z));
    if nx == 0 || ny == 0 || nz == 0 {
        return Vec::new();
    }

    let shifted: Vec<PositionedModel> = models
        .iter()
        .map(|m| {
            let mut m = m.clone();
            m.translate(Vec3::new(0.0, 0.0, shift_z));
            m
        })
        .collect();

    let sp = SliceParams {
        resolution: Resolution::new(nx as u32, ny as u32),
        pixel_size_um: (cell * 1000.0, cell * 1000.0),
        layer_height_um: (cell * 1000.0).round().max(1.0) as u32,
        plate_origin_mm: Vec2::new(ox, oy),
        mirror: Mirror::None,
        // Anti-alias, treating any nonzero coverage as solid. The scanline fill drops a whole row
        // when a triangle-diagonal cross-section endpoint lands exactly on the row's single scan
        // line (even crossings cancel) — at coarse voxel resolution that 1-row gap tunnels through
        // a wall and a sealed cavity leaks. Multiple sub-scanlines per row mean at least one avoids
        // the degeneracy, so the cell is marked solid: walls stay watertight (the safe direction —
        // it can only over-seal edge cells, never open a false channel through solid material).
        antialias: AntiAlias::Grayscale { samples: 4 },
    };
    let slicer = MultiSlicer::new(&shifted);
    let mut occ = vec![false; nx * ny * nz];
    for k in 0..nz {
        if let Ok(layer) = slicer.slice_layer(k as u32, &sp) {
            let base = k * ny * nx;
            for (idx, &px) in layer.bitmap.pixels.iter().enumerate() {
                if px != 0 {
                    occ[base + idx] = true;
                }
            }
        }
    }

    detect_in_occupancy(&occ, nx, ny, nz, cell, ox, oy, shift_z, params)
}

/// The flood-fill core, split out so it can be unit-tested on hand-built occupancy. `occ` is indexed
/// `(k*ny + j)*nx + i`; `(ox, oy)` is the world XY of cell (0,0)'s min corner and `shift_z` un-shifts
/// the detection frame back to world Z. Assumes the grid is padded (a one-cell empty margin all
/// around), so the whole exterior is reachable from the boundary.
#[allow(clippy::too_many_arguments)]
fn detect_in_occupancy(
    occ: &[bool],
    nx: usize,
    ny: usize,
    nz: usize,
    cell: f32,
    ox: f32,
    oy: f32,
    shift_z: f32,
    params: &TrapParams,
) -> Vec<ResinTrap> {
    let idx = |i: usize, j: usize, k: usize| (k * ny + j) * nx + i;
    let n = nx * ny * nz;

    // 1) Flood the exterior: empty cells reachable from the boundary.
    let mut exterior = vec![false; n];
    let mut stack: Vec<(usize, usize, usize)> = Vec::new();
    let seed = |i: usize, j: usize, k: usize, ext: &mut [bool], st: &mut Vec<_>| {
        let c = idx(i, j, k);
        if !occ[c] && !ext[c] {
            ext[c] = true;
            st.push((i, j, k));
        }
    };
    for j in 0..ny {
        for i in 0..nx {
            seed(i, j, 0, &mut exterior, &mut stack);
            seed(i, j, nz - 1, &mut exterior, &mut stack);
        }
    }
    for k in 0..nz {
        for i in 0..nx {
            seed(i, 0, k, &mut exterior, &mut stack);
            seed(i, ny - 1, k, &mut exterior, &mut stack);
        }
        for j in 0..ny {
            seed(0, j, k, &mut exterior, &mut stack);
            seed(nx - 1, j, k, &mut exterior, &mut stack);
        }
    }
    flood(occ, &mut exterior, &mut stack, nx, ny, nz);

    // 2) Every empty cell the exterior flood missed is trapped; group into connected components.
    let mut trapped = vec![false; n]; // scratch: cells already assigned to a component
    let mut traps = Vec::new();
    let cell3 = cell * cell * cell;
    let min_cells = (params.min_volume_mm3 / cell3).ceil() as usize;
    let min_cells = min_cells.max(4); // never let a stray voxel count as a trap
    for k0 in 0..nz {
        for j0 in 0..ny {
            for i0 in 0..nx {
                let c = idx(i0, j0, k0);
                if occ[c] || exterior[c] || trapped[c] {
                    continue;
                }
                // New component: collect it.
                let mut comp: Vec<(usize, usize, usize)> = Vec::new();
                stack.clear();
                stack.push((i0, j0, k0));
                trapped[c] = true;
                while let Some((i, j, k)) = stack.pop() {
                    comp.push((i, j, k));
                    let mut visit = |ni: usize, nj: usize, nk: usize| {
                        let nc = idx(ni, nj, nk);
                        if !occ[nc] && !exterior[nc] && !trapped[nc] {
                            trapped[nc] = true;
                            stack.push((ni, nj, nk));
                        }
                    };
                    if i > 0 {
                        visit(i - 1, j, k);
                    }
                    if i + 1 < nx {
                        visit(i + 1, j, k);
                    }
                    if j > 0 {
                        visit(i, j - 1, k);
                    }
                    if j + 1 < ny {
                        visit(i, j + 1, k);
                    }
                    if k > 0 {
                        visit(i, j, k - 1);
                    }
                    if k + 1 < nz {
                        visit(i, j, k + 1);
                    }
                }
                if comp.len() < min_cells {
                    continue;
                }
                traps.push(trap_from_cells(&comp, cell, ox, oy, shift_z));
            }
        }
    }
    // Biggest first — the most important one to drain.
    traps.sort_by(|a, b| b.volume_mm3.total_cmp(&a.volume_mm3));
    traps
}

/// 6-connected flood over empty cells, marking `reached`.
fn flood(
    occ: &[bool],
    reached: &mut [bool],
    stack: &mut Vec<(usize, usize, usize)>,
    nx: usize,
    ny: usize,
    nz: usize,
) {
    let idx = |i: usize, j: usize, k: usize| (k * ny + j) * nx + i;
    while let Some((i, j, k)) = stack.pop() {
        let mut visit = |ni: usize, nj: usize, nk: usize, st: &mut Vec<_>| {
            let nc = idx(ni, nj, nk);
            if !occ[nc] && !reached[nc] {
                reached[nc] = true;
                st.push((ni, nj, nk));
            }
        };
        if i > 0 {
            visit(i - 1, j, k, stack);
        }
        if i + 1 < nx {
            visit(i + 1, j, k, stack);
        }
        if j > 0 {
            visit(i, j - 1, k, stack);
        }
        if j + 1 < ny {
            visit(i, j + 1, k, stack);
        }
        if k > 0 {
            visit(i, j, k - 1, stack);
        }
        if k + 1 < nz {
            visit(i, j, k + 1, stack);
        }
    }
}

/// Build a world-frame trap from a component's cells. Cell `(i,j,k)` spans world (shifted) box
/// `[ox+i·cell, ox+(i+1)·cell] × … × [k·cell, (k+1)·cell]`; the Z is un-shifted by `shift_z`.
fn trap_from_cells(
    cells: &[(usize, usize, usize)],
    cell: f32,
    ox: f32,
    oy: f32,
    shift_z: f32,
) -> ResinTrap {
    let (mut i0, mut j0, mut k0) = (usize::MAX, usize::MAX, usize::MAX);
    let (mut i1, mut j1, mut k1) = (0usize, 0usize, 0usize);
    let (mut sx, mut sy, mut sz) = (0.0f64, 0.0f64, 0.0f64);
    for &(i, j, k) in cells {
        i0 = i0.min(i);
        j0 = j0.min(j);
        k0 = k0.min(k);
        i1 = i1.max(i);
        j1 = j1.max(j);
        k1 = k1.max(k);
        sx += ox as f64 + (i as f64 + 0.5) * cell as f64;
        sy += oy as f64 + (j as f64 + 0.5) * cell as f64;
        sz += (k as f64 + 0.5) * cell as f64 - shift_z as f64;
    }
    let m = cells.len() as f64;
    let min = Vec3::new(
        ox + i0 as f32 * cell,
        oy + j0 as f32 * cell,
        k0 as f32 * cell - shift_z,
    );
    let max = Vec3::new(
        ox + (i1 + 1) as f32 * cell,
        oy + (j1 + 1) as f32 * cell,
        (k1 + 1) as f32 * cell - shift_z,
    );
    ResinTrap {
        aabb: Aabb { min, max },
        centroid: Vec3::new((sx / m) as f32, (sy / m) as f32, (sz / m) as f32),
        volume_mm3: cells.len() as f32 * cell * cell * cell,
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

    /// A padded grid: `nx*ny*nz` with a guaranteed empty one-cell margin, so callers only fill the
    /// interior. `f(i,j,k) = true` marks solid.
    fn grid(nx: usize, ny: usize, nz: usize, f: impl Fn(usize, usize, usize) -> bool) -> Vec<bool> {
        let mut occ = vec![false; nx * ny * nz];
        for k in 1..nz - 1 {
            for j in 1..ny - 1 {
                for i in 1..nx - 1 {
                    occ[(k * ny + j) * nx + i] = f(i, j, k);
                }
            }
        }
        occ
    }

    fn detect(occ: &[bool], nx: usize, ny: usize, nz: usize) -> Vec<ResinTrap> {
        detect_in_occupancy(
            occ,
            nx,
            ny,
            nz,
            1.0,
            0.0,
            0.0,
            0.0,
            &TrapParams {
                min_volume_mm3: 0.0,
                ..Default::default()
            },
        )
    }

    #[test]
    fn sealed_cavity_is_a_trap() {
        // A 9³ solid block with a 3³ hollow core: the core is enclosed → one trap.
        let (nx, ny, nz) = (11, 11, 11);
        let solid = |i: usize, j: usize, k: usize| {
            (1..=9).contains(&i) && (1..=9).contains(&j) && (1..=9).contains(&k)
        };
        let core = |i: usize, j: usize, k: usize| {
            (4..=6).contains(&i) && (4..=6).contains(&j) && (4..=6).contains(&k)
        };
        let occ = grid(nx, ny, nz, |i, j, k| solid(i, j, k) && !core(i, j, k));
        let traps = detect(&occ, nx, ny, nz);
        assert_eq!(traps.len(), 1, "the sealed core is one trap");
        assert_eq!(traps[0].volume_mm3, 27.0, "3×3×3 cells at 1 mm");
    }

    #[test]
    fn cavity_with_a_channel_to_the_boundary_is_not_a_trap() {
        // Same block + core, but a column of the wall above the core is empty (a drain channel to
        // the top) — the core now connects to the exterior, so nothing is trapped.
        let (nx, ny, nz) = (11, 11, 11);
        let solid = |i: usize, j: usize, k: usize| {
            (1..=9).contains(&i) && (1..=9).contains(&j) && (1..=9).contains(&k)
        };
        let core = |i: usize, j: usize, k: usize| {
            (4..=6).contains(&i) && (4..=6).contains(&j) && (4..=6).contains(&k)
        };
        // Empty a vertical channel at (5,5) from the core up through the top wall.
        let channel = |i: usize, j: usize, k: usize| i == 5 && j == 5 && (7..=9).contains(&k);
        let occ = grid(nx, ny, nz, |i, j, k| {
            solid(i, j, k) && !core(i, j, k) && !channel(i, j, k)
        });
        assert!(
            detect(&occ, nx, ny, nz).is_empty(),
            "a drained cavity is not a trap"
        );
    }

    #[test]
    fn solid_and_empty_grids_have_no_traps() {
        let (nx, ny, nz) = (9, 9, 9);
        assert!(detect(&grid(nx, ny, nz, |_, _, _| false), nx, ny, nz).is_empty());
        assert!(detect(&grid(nx, ny, nz, |_, _, _| true), nx, ny, nz).is_empty());
    }

    #[test]
    fn two_sealed_cavities_are_two_traps() {
        // Two 2×2×2 cavities (8 cells each, above the min-cell floor), kept apart by a solid
        // divider, inside one solid block → two distinct traps.
        let (nx, ny, nz) = (17, 9, 9);
        let solid = |i: usize, j: usize, k: usize| {
            (1..=15).contains(&i) && (1..=7).contains(&j) && (1..=7).contains(&k)
        };
        let core = |i: usize, j: usize, k: usize| {
            ((3..=4).contains(&i) || (11..=12).contains(&i))
                && (3..=4).contains(&j)
                && (3..=4).contains(&k)
        };
        let occ = grid(nx, ny, nz, |i, j, k| solid(i, j, k) && !core(i, j, k));
        assert_eq!(detect(&occ, nx, ny, nz).len(), 2);
    }

    #[test]
    fn hollowed_box_traps_until_drained_end_to_end() {
        // The real integration path: a solid box with a nested inner shell (our hollowing) slices
        // to a walled cavity → trapped; a drain-hole capsule from the top into the cavity clears it.
        let outer = box_mesh(Vec3::ZERO, Vec3::splat(10.0));
        let inner = box_mesh(Vec3::splat(2.0), Vec3::splat(6.0)); // cavity [2,8]³
        let mut pm = PositionedModel::new(outer);
        pm.hollow_shell = Some(inner);

        let traps = detect_resin_traps(std::slice::from_ref(&pm), &TrapParams::default());
        assert_eq!(traps.len(), 1, "sealed hollow cavity must be flagged");
        let t = &traps[0];
        assert!(
            t.centroid.z > 2.0 && t.centroid.z < 8.0,
            "centroid in the cavity"
        );
        assert!(
            t.volume_mm3 > 100.0,
            "≈6³ = 216 mm³ cavity, got {}",
            t.volume_mm3
        );

        // Drill a drain hole down the middle from just above the top into the cavity.
        pm.drain_holes.push(oni_geo::DrainHole {
            a: Vec3::new(5.0, 5.0, 10.5),
            b: Vec3::new(5.0, 5.0, 5.0),
            radius_mm: 1.0,
        });
        assert!(
            detect_resin_traps(std::slice::from_ref(&pm), &TrapParams::default()).is_empty(),
            "a drained cavity must no longer trap"
        );
    }
}
