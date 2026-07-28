// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pre-flight geometry checks: **resin traps** and **islands** — mirror-image failures found from
//! one voxelization of the final printable geometry.
//!
//! A **resin trap** is empty space fully enclosed by cured material (a hollow with no drain): resin
//! can't escape it, causing suction delamination on peel or a blowout. An **island** is the opposite
//! — cured material with no path down to the build plate: it prints detached and falls into the vat.
//!
//! Both come from a single occupancy grid built through [`MultiSlicer`] (the same compositor the
//! exporter uses, so the hollow shell, drain holes **and** any supports/raft are all reflected).
//! [`detect_resin_traps`] flood-fills the *empty* cells from the grid boundary — any empty cell it
//! can't reach is enclosed = a **trap** (so adding a drain hole opens a channel and clears it).
//! [`detect_preflight`] additionally floods the *solid* cells (26-connected) up from the plate — any
//! solid cell it can't reach is floating = an **island** (so a support pillar to the plate grounds
//! it and clears it). Because islands need the supports attached to see what anchors the model but
//! traps are unaffected by thin exterior geometry, one grid serves both.
//!
//! The grid is padded one empty cell on all six faces (the exterior is a single connected shell to
//! seed the trap flood from), shifted up so the plate sits at grid layer ~1. Results are in the
//! models' own world frame.

use crate::multi::MultiSlicer;
use crate::slicer::{SliceParams, Slicer};
use glam::{Vec2, Vec3};
use oni_geo::{Aabb, PositionedModel};
use oni_types::{AntiAlias, Mirror, Resolution};

/// One detected enclosed void (resin trap), in world coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResinTrap {
    /// World-space bounding box of the enclosed empty region.
    pub aabb: Aabb,
    /// World centroid (cell-count-weighted), a good spot to anchor a drain hole.
    pub centroid: Vec3,
    /// Approximate trapped volume (voxel count × cell³), mm³.
    pub volume_mm3: f32,
}

/// One detected **island** — a **localized spot** where cured material first appears with no path
/// down to the plate below it, so it prints detached. This is the per-layer anchor point (where a
/// support tip belongs), not the whole floating volume: a big unsupported overhang yields one point
/// at its first layer, and a fully-floating object a handful of points at its lowest features — so
/// each is a discrete "missing support here" location you can jump the camera to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Island {
    /// World position of the missing-support spot.
    pub pos: Vec3,
}

/// Both pre-flight findings from a single voxelization of the final printable geometry.
#[derive(Debug, Clone, Default)]
pub struct PreflightReport {
    pub traps: Vec<ResinTrap>,
    pub islands: Vec<Island>,
}

/// Detection tuning (shared by traps + islands).
#[derive(Debug, Clone, Copy)]
pub struct TrapParams {
    /// Ignore regions smaller than this (mm³) — voxel-scale specks aren't print failures.
    pub min_volume_mm3: f32,
    /// Per-axis cell cap (bounds memory: 256³ ≈ 16 M cells × a few masks ≈ tens of MB).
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

/// The voxelized occupancy grid of the final printable geometry, plus the frame data to map cells
/// back to world coordinates. `occ` is indexed `(k*ny + j)*nx + i`; `(ox, oy)` is the world XY of
/// cell (0,0)'s min corner; the whole grid is shifted up by `shift_z` (subtract it to un-shift Z),
/// with a one-cell empty margin on every face.
struct Occupancy {
    occ: Vec<bool>,
    nx: usize,
    ny: usize,
    nz: usize,
    cell: f32,
    ox: f32,
    oy: f32,
    shift_z: f32,
}

/// Voxelize `models` (each positioned, with hollow shell + drain holes + any supports attached)
/// through the export compositor, so the grid reflects exactly what prints. `None` for no geometry.
fn build_occupancy(models: &[PositionedModel], params: &TrapParams) -> Option<Occupancy> {
    // Size the grid to the **full printable geometry** (base mesh + hollow shell + supports/raft),
    // not just the base mesh — `world_aabb` alone drops the supports/raft, so island grounding
    // would never see what actually anchors the model (and the whole model would read as floating).
    let bb = full_world_aabb(models)?;
    let size = bb.size();
    let max_dim = size.x.max(size.y).max(size.z).max(1.0);
    let cell = (max_dim / params.max_cells_per_axis as f32).max(params.min_cell_mm);

    // Pad one empty cell on every face. Shift everything up so the padded grid's floor sits at world
    // z = 0 (the slicer measures layers from z = 0): the shifted geometry rests at z = cell, leaving
    // an empty layer beneath it, and the raft/support base lands one cell up = the plate band.
    let shift_z = cell - bb.min.z;
    let ox = bb.min.x - cell;
    let oy = bb.min.y - cell;
    let span = |extent: f32| ((extent + 2.0 * cell) / cell).ceil() as usize + 1;
    let (nx, ny, nz) = (span(size.x), span(size.y), span(size.z));
    if nx == 0 || ny == 0 || nz == 0 {
        return None;
    }

    let shifted: Vec<PositionedModel> = models.iter().map(|m| shifted_up(m, shift_z)).collect();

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
        // Never compensate here: this voxelization is a **geometry analysis** (traps + islands), so
        // it must see the model as modelled. Applying the exposure correction would shrink walls and
        // could open a false drain channel or detach a feature that prints fine.
        xy_compensation_mm: [0.0, 0.0],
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
    Some(Occupancy {
        occ,
        nx,
        ny,
        nz,
        cell,
        ox,
        oy,
        shift_z,
    })
}

/// World-space AABB over the **full printable geometry** (`world_triangles` = base mesh + hollow
/// shell + supports/raft solids), for sizing the occupancy grid. `world_aabb` alone covers only the
/// base mesh.
fn full_world_aabb(models: &[PositionedModel]) -> Option<Aabb> {
    let mut verts = models.iter().flat_map(|m| m.world_triangles()).flatten();
    let first = verts.next()?;
    let mut bb = Aabb::from_point(first);
    for v in verts {
        bb.expand(v);
    }
    Some(bb)
}

/// Translate a positioned model's **entire** printable geometry up by `dz`: the base mesh + hollow
/// shell move via the transform, but the world-space `supports.solids` and `drain_holes` don't —
/// they must be translated explicitly, or the grid shift would desync them from the model (leaving
/// the supports a cell below the model, so it reads as ungrounded).
fn shifted_up(m: &PositionedModel, dz: f32) -> PositionedModel {
    let mut m = m.clone();
    m.translate(Vec3::new(0.0, 0.0, dz));
    if let Some(sup) = m.supports.as_mut() {
        let t = glam::Mat4::from_translation(Vec3::new(0.0, 0.0, dz));
        for solid in &mut sup.solids {
            *solid = solid.transformed(&t);
        }
    }
    for hole in &mut m.drain_holes {
        hole.a.z += dz;
        hole.b.z += dz;
    }
    m
}

/// Detect resin traps in the union of `models`. Empty when there's no geometry.
pub fn detect_resin_traps(models: &[PositionedModel], params: &TrapParams) -> Vec<ResinTrap> {
    match build_occupancy(models, params) {
        Some(g) => traps_in_occupancy(&g, params),
        None => Vec::new(),
    }
}

/// The full pre-flight: one voxelization of the final printable geometry (model + hollow + drain +
/// **supports/raft**), then extract **both** enclosed voids (traps) and ungrounded solid (islands).
/// Supports must be attached for the island grounding to see what actually anchors the model; they
/// don't affect traps (thin exterior geometry can't seal a cavity), so one grid serves both.
pub fn detect_preflight(models: &[PositionedModel], params: &TrapParams) -> PreflightReport {
    match build_occupancy(models, params) {
        Some(g) => PreflightReport {
            traps: traps_in_occupancy(&g, params),
            islands: islands_in_occupancy(&g),
        },
        None => PreflightReport::default(),
    }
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
                let (aabb, centroid, volume_mm3) = region_from_cells(&comp, cell, ox, oy, shift_z);
                traps.push(ResinTrap {
                    aabb,
                    centroid,
                    volume_mm3,
                });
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

/// `traps_in_occupancy` / `islands_in_occupancy`: adapt the packed [`Occupancy`] to the arg-list
/// cores below (which the unit tests drive directly on hand-built grids).
fn traps_in_occupancy(g: &Occupancy, params: &TrapParams) -> Vec<ResinTrap> {
    detect_in_occupancy(
        &g.occ, g.nx, g.ny, g.nz, g.cell, g.ox, g.oy, g.shift_z, params,
    )
}
fn islands_in_occupancy(g: &Occupancy) -> Vec<Island> {
    islands_in_grid(&g.occ, g.nx, g.ny, g.nz, g.cell, g.ox, g.oy, g.shift_z)
}

/// Drop island components smaller than this many cells — a stray edge voxel (the AA "any coverage =
/// solid" thickens outlines) isn't a real missing support.
const MIN_ISLAND_CELLS: usize = 2;

/// **Per-layer island detection** — one localized anchor point per spot where a support is missing.
/// Sweeping up, a **grounded mask is carried from the layer below** (3×3-dilated so steep-but-
/// attached features stay grounded on the coarse grid — the support detector's tolerance). On each
/// layer, 2D-flood the solid into connected components: a component is grounded if it's on the plate
/// band (real z ≈ 0) or touches a carried-grounded cell; an **ungrounded** one emits an island point
/// at its centroid. Then *every* cell of the layer becomes grounded for the next — so a floating
/// column is flagged once at its base (not all the way up), and a big unsupported overhang gets one
/// point at its first layer. That's the "put a tip here" semantics, and — run on the final geometry
/// with supports attached — it flags exactly the spots existing supports *don't* already anchor.
#[allow(clippy::too_many_arguments)]
fn islands_in_grid(
    occ: &[bool],
    nx: usize,
    ny: usize,
    nz: usize,
    cell: f32,
    ox: f32,
    oy: f32,
    shift_z: f32,
) -> Vec<Island> {
    let n2 = nx * ny;
    let mut grounded = vec![false; n2]; // carried-up grounded mask (per layer)
    let mut visited = vec![false; n2];
    let mut stack: Vec<usize> = Vec::new();
    let mut comp: Vec<usize> = Vec::new();
    let mut islands = Vec::new();
    for k in 0..nz {
        let base = k * n2;
        let layer = &occ[base..base + n2];
        let real_z = (k as f32 + 0.5) * cell - shift_z;
        let on_plate = real_z <= cell; // this layer touches the build plate → grounded
        let mut new_grounded = vec![false; n2];
        visited.iter_mut().for_each(|v| *v = false);
        for start in 0..n2 {
            if !layer[start] || visited[start] {
                continue;
            }
            comp.clear();
            stack.clear();
            stack.push(start);
            visited[start] = true;
            let mut comp_grounded = on_plate;
            while let Some(c) = stack.pop() {
                comp.push(c);
                if grounded[c] {
                    comp_grounded = true;
                }
                let (x, y) = (c % nx, c / nx);
                let mut visit = |nc: usize, st: &mut Vec<usize>| {
                    if layer[nc] && !visited[nc] {
                        visited[nc] = true;
                        st.push(nc);
                    }
                };
                if x > 0 {
                    visit(c - 1, &mut stack);
                }
                if x + 1 < nx {
                    visit(c + 1, &mut stack);
                }
                if y > 0 {
                    visit(c - nx, &mut stack);
                }
                if y + 1 < ny {
                    visit(c + nx, &mut stack);
                }
            }
            if !comp_grounded && comp.len() >= MIN_ISLAND_CELLS {
                let (mut sx, mut sy) = (0.0f64, 0.0f64);
                for &c in &comp {
                    sx += (c % nx) as f64;
                    sy += (c / nx) as f64;
                }
                let m = comp.len() as f64;
                let px = (sx / m) as f32 + 0.5;
                let py = (sy / m) as f32 + 0.5;
                islands.push(Island {
                    pos: Vec3::new(ox + px * cell, oy + py * cell, real_z),
                });
            }
            for &c in &comp {
                new_grounded[c] = true;
            }
        }
        grounded = dilate3x3(&new_grounded, nx, ny);
    }
    islands
}

/// 3×3 dilation of a per-layer mask (separable), so the carried-up grounded mask tolerates a
/// steep feature drifting one cell sideways per layer without re-flagging it as a fresh island.
fn dilate3x3(mask: &[bool], nx: usize, ny: usize) -> Vec<bool> {
    let mut h = vec![false; mask.len()];
    for j in 0..ny {
        let row = j * nx;
        for i in 0..nx {
            h[row + i] =
                mask[row + i] || (i > 0 && mask[row + i - 1]) || (i + 1 < nx && mask[row + i + 1]);
        }
    }
    let mut out = vec![false; mask.len()];
    for j in 0..ny {
        let row = j * nx;
        for i in 0..nx {
            out[row + i] =
                h[row + i] || (j > 0 && h[row - nx + i]) || (j + 1 < ny && h[row + nx + i]);
        }
    }
    out
}

/// World-frame `(aabb, centroid, volume)` for a component's cells. Cell `(i,j,k)` spans the shifted
/// box `[ox+i·cell, ox+(i+1)·cell] × … × [k·cell, (k+1)·cell]`; Z is un-shifted by `shift_z`.
fn region_from_cells(
    cells: &[(usize, usize, usize)],
    cell: f32,
    ox: f32,
    oy: f32,
    shift_z: f32,
) -> (Aabb, Vec3, f32) {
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
    (
        Aabb { min, max },
        Vec3::new((sx / m) as f32, (sy / m) as f32, (sz / m) as f32),
        cells.len() as f32 * cell * cell * cell,
    )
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

    // --- Islands (ungrounded solid) ---

    /// Islands with `shift_z = 1` (= one cell), matching the real detector where a plate-resting
    /// model's base lands one cell above the empty bottom pad. So the plate band is grid layer 1.
    fn detect_islands(occ: &[bool], nx: usize, ny: usize, nz: usize) -> Vec<Island> {
        islands_in_grid(occ, nx, ny, nz, 1.0, 0.0, 0.0, 1.0)
    }

    #[test]
    fn grounded_column_is_not_an_island() {
        // A solid column from the plate band (k=1) up: connected to the plate → grounded.
        let (nx, ny, nz) = (5, 5, 10);
        let occ = grid(nx, ny, nz, |i, j, k| {
            i == 2 && j == 2 && (1..=8).contains(&k)
        });
        assert!(
            detect_islands(&occ, nx, ny, nz).is_empty(),
            "a grounded column is fine"
        );
    }

    #[test]
    fn floating_block_is_an_island() {
        // A 2×2×2 block up at k=5..6 with an empty gap below it → one island point at its base
        // layer (k=5 → world z = k+0.5 - shift_z = 4.5), centred over the block (i,j ≈ 2.5+0.5).
        let (nx, ny, nz) = (7, 7, 10);
        let occ = grid(nx, ny, nz, |i, j, k| {
            (2..=3).contains(&i) && (2..=3).contains(&j) && (5..=6).contains(&k)
        });
        let is = detect_islands(&occ, nx, ny, nz);
        assert_eq!(is.len(), 1, "one anchor point at the block's base");
        assert!(
            (is[0].pos.z - 4.5).abs() < 1e-3,
            "point at the base layer, got {}",
            is[0].pos.z
        );
        assert!((is[0].pos.x - 3.0).abs() < 0.6 && (is[0].pos.y - 3.0).abs() < 0.6);
    }

    #[test]
    fn island_clears_once_a_pillar_grounds_it() {
        // Same floating block, now with a column down to the plate band → grounded, no island.
        let (nx, ny, nz) = (7, 7, 10);
        let block = |i: usize, j: usize, k: usize| {
            (2..=3).contains(&i) && (2..=3).contains(&j) && (5..=6).contains(&k)
        };
        let pillar = |i: usize, j: usize, k: usize| i == 2 && j == 2 && (1..=5).contains(&k);
        let occ = grid(nx, ny, nz, |i, j, k| block(i, j, k) || pillar(i, j, k));
        assert!(
            detect_islands(&occ, nx, ny, nz).is_empty(),
            "a pillar to the plate grounds the block"
        );
    }

    #[test]
    fn floating_mesh_end_to_end_is_an_island() {
        // A solid box floating 5 mm above the plate (no supports) → prints detached → island.
        let floater = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::splat(8.0));
        let pm = PositionedModel::new(floater);
        let report = detect_preflight(std::slice::from_ref(&pm), &TrapParams::default());
        assert!(!report.islands.is_empty(), "a floating box is flagged");
        assert!(report.traps.is_empty(), "a solid box has no cavity");

        // The same box resting on the plate is grounded → no island.
        let grounded = box_mesh(Vec3::ZERO, Vec3::splat(8.0));
        let pm = PositionedModel::new(grounded);
        assert!(
            detect_preflight(std::slice::from_ref(&pm), &TrapParams::default())
                .islands
                .is_empty(),
            "a plate-resting box is grounded"
        );
    }

    #[test]
    fn support_solid_grounds_a_floating_model() {
        // Regression: the occupancy grid must be sized to include the (world-space) support solids
        // and shift them together with the model — otherwise a supported model reads as one giant
        // floating island. A box floating at z=5 with a pillar solid from the plate up to it must
        // ground; without the pillar it must flag.
        let floater = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::splat(6.0));
        let mut pm = PositionedModel::new(floater);
        assert!(
            !detect_preflight(std::slice::from_ref(&pm), &TrapParams::default())
                .islands
                .is_empty(),
            "unsupported floater is flagged"
        );

        // A pillar from the plate (z=0) up into the floater grounds it.
        let pillar = box_mesh(Vec3::new(2.5, 2.5, 0.0), Vec3::new(1.0, 1.0, 5.5));
        pm.supports = Some(oni_geo::support::SupportStructure {
            solids: vec![pillar],
            ..Default::default()
        });
        assert!(
            detect_preflight(std::slice::from_ref(&pm), &TrapParams::default())
                .islands
                .is_empty(),
            "a support solid from the plate must ground the floater"
        );
    }
}
