// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pre-flight geometry checks: **resin traps** and **islands** — mirror-image failures read off one
//! voxelization of the printable geometry.
//!
//! A **resin trap** is empty space fully enclosed by cured material (a hollow with no drain): resin
//! can't escape it, causing suction delamination on peel or a blowout. An **island** is the opposite
//! — cured material with no path down to the build plate: it prints detached and falls into the vat.
//!
//! Both come from one call, [`detect_preflight`], and one grid frame built through [`MultiSlicer`] (the same compositor the exporter
//! uses), but from **two different masks of it**:
//!
//! - The trap check floods the *empty* cells from the grid boundary over the **model-only**
//!   mask — base mesh + hollow shell + drain holes, **supports and raft excluded**. Any empty cell
//!   it can't reach is enclosed = a trap (so adding a drain hole opens a channel and clears it).
//! - The island check goes layer by layer over the **full** mask, supports
//!   included: grounding has to see what actually anchors the model.
//!
//! **Why traps exclude the supports** (2026-07, from a real heavily-supported plate): they used to
//! share one mask, on the assumption that "thin exterior geometry can't seal a cavity". It can. At
//! the 0.3 mm cell floor a braced support forest rasterizes into closed walls — every surface is
//! fattened by the over-sealing rule below — and the channel between two pillars becomes an
//! unreachable empty region, reported as a tall razor-thin trap standing in open air beside the
//! model. It is not one in any useful sense: resin drains freely between real pillars, and the only
//! remedy the UI offers is a drain hole, which you cannot drill into the gap between two supports.
//! A trap is a property of the **model's** geometry — the thing a drain hole can actually fix.
//!
//! The second mask costs a second rasterizing pass, but the cheaper one: the model-only pass skips
//! the tessellated support soup, which typically outweighs the model itself.
//!
//! The grid is padded one empty cell on all six faces (the exterior is a single connected shell to
//! seed the trap flood from), shifted up so the plate sits at grid layer ~1. Results are in the
//! models' own world frame.

use crate::multi::MultiSlicer;
use crate::slicer::{whole_um_cell, SliceParams, Slicer};
use glam::{Vec2, Vec3};
use oni_geo::{Aabb, PositionedModel};
use oni_types::{AntiAlias, Mirror, Resolution};
use std::sync::atomic::{AtomicBool, Ordering};

/// The **shape** of a detected void, as a compact local voxel mask.
///
/// Kept so the UI can draw the cavity itself rather than a bounding box: an enclosed pocket's box
/// tells you roughly where it is, the mask tells you what it *is*. Cropped to the region's own extent
/// with one empty cell of padding on every face, which is what lets an isosurface close cleanly
/// around it.
#[derive(Debug, Clone, PartialEq)]
pub struct VoxelBlob {
    /// World position of cell `(0,0,0)`'s minimum corner.
    pub origin: Vec3,
    pub cell: f32,
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    /// Occupancy, indexed `(k*ny + j)*nx + i`.
    pub occ: Vec<bool>,
}

impl VoxelBlob {
    /// Crop a component's cells into their own padded local grid, mapped back to world space.
    fn from_cells(
        cells: &[(usize, usize, usize)],
        cell: f32,
        ox: f32,
        oy: f32,
        shift_z: f32,
    ) -> Self {
        let (mut lo, mut hi) = (
            (usize::MAX, usize::MAX, usize::MAX),
            (0usize, 0usize, 0usize),
        );
        for &(i, j, k) in cells {
            lo = (lo.0.min(i), lo.1.min(j), lo.2.min(k));
            hi = (hi.0.max(i), hi.1.max(j), hi.2.max(k));
        }
        // One empty cell of margin all round so the extracted surface closes instead of running off
        // the edge of the grid.
        let (nx, ny, nz) = (hi.0 - lo.0 + 3, hi.1 - lo.1 + 3, hi.2 - lo.2 + 3);
        let mut occ = vec![false; nx * ny * nz];
        for &(i, j, k) in cells {
            let (x, y, z) = (i - lo.0 + 1, j - lo.1 + 1, k - lo.2 + 1);
            occ[(z * ny + y) * nx + x] = true;
        }
        Self {
            origin: Vec3::new(
                ox + (lo.0 as f32 - 1.0) * cell,
                oy + (lo.1 as f32 - 1.0) * cell,
                (lo.2 as f32 - 1.0) * cell - shift_z,
            ),
            cell,
            nx,
            ny,
            nz,
            occ,
        }
    }
}

impl VoxelBlob {
    /// Is world point `p` in one of its cells?
    pub fn holds(&self, p: Vec3) -> bool {
        let c = ((p - self.origin) / self.cell).floor();
        let size = [self.nx, self.ny, self.nz];
        if c.min_element() < 0.0 || (0..3).any(|a| c[a] >= size[a] as f32) {
            return false;
        }
        let (i, j, k) = (c.x as usize, c.y as usize, c.z as usize);
        self.occ[(k * self.ny + j) * self.nx + i]
    }
}

/// One detected enclosed void (resin trap), in world coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ResinTrap {
    /// World-space bounding box of the enclosed empty region.
    pub aabb: Aabb,
    /// World centroid (cell-count-weighted), a good spot to anchor a drain hole.
    pub centroid: Vec3,
    /// Approximate trapped volume (voxel count × cell³), mm³.
    pub volume_mm3: f32,
    /// The cavity's actual shape, for drawing it instead of its box.
    pub shape: VoxelBlob,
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

/// One detected **suction cup**: a pocket that is sealed on the plate side while it is printed, so
/// that every peel pulls a vacuum in it.
///
/// Unlike a [`ResinTrap`] it is open in the finished part, toward the film; the trouble is only
/// during the print. A hollow open toward the *plate* is not one: resin follows in from behind.
#[derive(Debug, Clone, PartialEq)]
pub struct SuctionCup {
    /// World-space bounding box of the pocket.
    pub aabb: Aabb,
    /// World centroid.
    pub centroid: Vec3,
    /// Approximate pocket volume (voxel count × cell³), mm³.
    pub volume_mm3: f32,
    /// Largest cross-section on one layer (mm²). The pull scales with this and not with the volume.
    pub area_mm2: f32,
    /// The pocket's actual shape, for drawing it instead of its box.
    pub shape: VoxelBlob,
}

impl SuctionCup {
    /// A smaller cup pulls at most about 10 N, whatever its depth: a perfect vacuum is 0.1 N/mm².
    pub const SERIOUS_AREA_MM2: f32 = 100.0;

    /// Worth telling the user about unasked.
    pub fn is_serious(&self) -> bool {
        self.area_mm2 >= Self::SERIOUS_AREA_MM2
    }

    /// Where a vent does its work: inside the pocket, `above` mm over its lowest point, which is
    /// the side of the plate. In the middle of the pocket there.
    pub fn vent_spot(&self, above: f32) -> Vec3 {
        let s = &self.shape;
        // The blob has an empty layer below the pocket.
        let k = (1 + (above / s.cell) as usize).min(s.nz - 2);
        let cells: Vec<Vec2> = (0..s.nx * s.ny)
            .filter(|c| s.occ[k * s.nx * s.ny + c])
            .map(|c| Vec2::new((c % s.nx) as f32 + 0.5, (c / s.nx) as f32 + 0.5))
            .collect();
        let middle = cells.iter().sum::<Vec2>() / cells.len().max(1) as f32;
        // A crescent's middle lies outside it: take the pocket's own nearest cell.
        let at = cells
            .into_iter()
            .min_by(|a, b| {
                a.distance_squared(middle)
                    .total_cmp(&b.distance_squared(middle))
            })
            .unwrap_or(middle);
        s.origin + Vec3::new(at.x, at.y, k as f32 + 0.5) * s.cell
    }
}

/// All pre-flight findings from a single voxelization of the final printable geometry.
#[derive(Debug, Clone, Default)]
pub struct PreflightReport {
    pub traps: Vec<ResinTrap>,
    pub cups: Vec<SuctionCup>,
    pub islands: Vec<Island>,
}

/// Detection tuning (shared by traps + islands).
#[derive(Debug, Clone, Copy)]
pub struct TrapParams {
    /// Ignore regions smaller than this (mm³) — voxel-scale specks aren't print failures.
    pub min_volume_mm3: f32,
    /// Ignore voids thinner than this (mm) in **every** direction — a void that is nowhere thicker
    /// than this is a rasterization artifact, not a cup.
    ///
    /// The voxelizer deliberately over-seals (any nonzero coverage = solid, see `build_occupancy`),
    /// so two model surfaces passing within about a cell get bridged: a crevice that is wide open in
    /// reality — a tail resting against a body — can read as sealed at both ends.
    ///
    /// Deliberately a **physical** threshold rather than a voxel count. Cells range from the 0.3 mm
    /// floor on a miniature to ~0.8 mm on a full-plate print, so a fixed "erode once" rule would
    /// silently get 3× more aggressive as models grow and start discarding millimeter-scale voids.
    /// Expressed in mm the rule means the same thing at every size — and at coarse resolution, where
    /// a single cell already exceeds it, it correctly becomes a no-op.
    pub min_thickness_mm: f32,
    /// Ignore suction cups smaller than this (mm³).
    ///
    /// Not filtered by `min_thickness_mm`: a narrow pocket still pulls over its whole area.
    pub min_cup_volume_mm3: f32,
    /// Ignore suction cups sealed for less than this (mm). The lattice of a presupported file's
    /// raft makes dozens under 1.5 mm, and the floor of a hollow part up to its vent makes one.
    pub min_cup_height_mm: f32,
    /// Per-axis cell cap (bounds memory: 256³ ≈ 16 M cells × a few masks ≈ tens of MB).
    pub max_cells_per_axis: usize,
    /// Floor on the voxel edge (mm); the grid never gets finer than this even for tiny models.
    pub min_cell_mm: f32,
}

impl Default for TrapParams {
    fn default() -> Self {
        Self {
            min_volume_mm3: 1.0,
            // Well under the 1.9 mm default hollow wall (so real cavities are never at risk) and
            // above the 0.3 mm cell floor (so it can actually filter at fine resolutions).
            min_thickness_mm: 0.5,
            min_cup_volume_mm3: 2.0,
            min_cup_height_mm: 2.0,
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
    /// **Model only** — base mesh + hollow shell + drain holes, with supports/raft deliberately
    /// left out. What the trap flood reads (see the module doc for why).
    occ_model: Vec<bool>,
    /// **Everything that prints**, supports and raft included — what island grounding reads.
    occ_full: Vec<bool>,
    nx: usize,
    ny: usize,
    nz: usize,
    cell: f32,
    ox: f32,
    oy: f32,
    shift_z: f32,
}

/// Voxelize `models` through the export compositor into **one frame, two masks**: the model-only
/// mask that traps and cups read, and the everything-that-prints mask that islands read. `None` for
/// no geometry.
///
/// One frame for both: sizing always comes from the full geometry, so cell size, origin, `shift_z`
/// and dimensions are identical between the masks and the index math stays single-sourced. The
/// model-only mask just carries extra empty margin where the supports were, which is harmless — it
/// is exterior, and the trap flood reaches it from the boundary.
fn build_occupancy(
    models: &[PositionedModel],
    params: &TrapParams,
    cancelled: &AtomicBool,
) -> Option<Occupancy> {
    // Size the grid to the **full printable geometry** (base mesh + hollow shell + supports/raft),
    // not just the base mesh — `world_aabb` alone drops the supports/raft, so island grounding
    // would never see what actually anchors the model (and the whole model would read as floating).
    let bb = full_world_aabb(models)?;
    let size = bb.size();
    let max_dim = size.x.max(size.y).max(size.z).max(1.0);
    let cell = whole_um_cell((max_dim / params.max_cells_per_axis as f32).max(params.min_cell_mm));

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

    // The trap grid sees the model as modeled — hollow shell and drain holes in, supports and raft
    // out. A trap is a property of the *model's* geometry: it's what a drain hole can fix. Supports
    // are dropped *before* the shift, since `shifted_up` transforms every support solid and this
    // mask has no use for them.
    let model_only: Vec<PositionedModel> = models
        .iter()
        .map(|m| {
            let mut bare = m.clone();
            bare.supports = None;
            shifted_up(&bare, shift_z)
        })
        .collect();
    let full: Vec<PositionedModel> = models.iter().map(|m| shifted_up(m, shift_z)).collect();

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
        // it must see the model as modeled. Applying the exposure correction would shrink walls and
        // could open a false drain channel or detach a feature that prints fine.
        xy_compensation_mm: [0.0, 0.0],
    };
    let fill = |slicer: &MultiSlicer, k: usize, occ: &mut [bool]| {
        if let Ok(layer) = slicer.slice_layer(k as u32, &sp) {
            let base = k * ny * nx;
            for (idx, &px) in layer.bitmap.pixels.iter().enumerate() {
                if px != 0 {
                    occ[base + idx] = true;
                }
            }
        }
    };

    let model_slicer = MultiSlicer::new(&model_only);
    // Without supports the two masks are the same, and one pass makes both.
    let bare = models.iter().all(|m| m.supports.is_none());
    let full_slicer = (!bare).then(|| MultiSlicer::new(&full));
    let mut occ_model = vec![false; nx * ny * nz];
    let mut occ_full = vec![false; if bare { 0 } else { nx * ny * nz }];
    for k in 0..nz {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        fill(&model_slicer, k, &mut occ_model);
        if let Some(s) = &full_slicer {
            fill(s, k, &mut occ_full);
        }
    }
    if bare {
        occ_full = occ_model.clone();
    }
    Some(Occupancy {
        occ_model,
        occ_full,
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
    if let Some(sup) = m.supports.as_ref() {
        // Only the solids are sliced, so only they are carried over (moved): the shared structure
        // itself stays untouched, and the tips/pillars/points aren't copied for nothing.
        let t = glam::Mat4::from_translation(Vec3::new(0.0, 0.0, dz));
        m.supports = Some(std::sync::Arc::new(oni_geo::SupportStructure {
            solids: sup.solids.iter().map(|s| s.transformed(&t)).collect(),
            ..Default::default()
        }));
    }
    for hole in &mut m.drain_holes {
        hole.a.z += dz;
        hole.b.z += dz;
    }
    m
}

/// The full pre-flight: voxelize the final printable geometry once, then find enclosed voids
/// (traps), pockets sealed on the plate side (cups) and ungrounded solid (islands). Supports must be
/// attached for the island grounding to see what actually anchors the model; traps and cups read
/// the model without them (see [`Occupancy`]). Empty when there's no geometry.
///
/// Traps and cups work from one flood of the outside, so they can never disagree about what
/// counts as outside.
pub fn detect_preflight(models: &[PositionedModel], params: &TrapParams) -> PreflightReport {
    detect_preflight_unless(models, params, &AtomicBool::new(false))
}

/// Like [`detect_preflight`], but gives up once `cancelled` is set. What it returns then means
/// nothing: the caller has to look at the flag.
pub fn detect_preflight_unless(
    models: &[PositionedModel],
    params: &TrapParams,
    cancelled: &AtomicBool,
) -> PreflightReport {
    let Some(g) = build_occupancy(models, params, cancelled) else {
        return PreflightReport::default();
    };
    let Occupancy {
        nx,
        ny,
        nz,
        cell,
        ox,
        oy,
        shift_z,
        ..
    } = g;
    let occ = &g.occ_model;
    let exterior = exterior_mask(occ, nx, ny, nz);
    PreflightReport {
        traps: traps_in_grid(occ, &exterior, nx, ny, nz, cell, ox, oy, shift_z, params),
        cups: cups_in_grid(occ, &exterior, nx, ny, nz, cell, ox, oy, shift_z, params),
        islands: islands_in_grid(&g.occ_full, nx, ny, nz, cell, ox, oy, shift_z),
    }
}

/// The flood-fill core, split out so it can be unit-tested on hand-built occupancy. `occ` is indexed
/// `(k*ny + j)*nx + i`, and so is `exterior` ([`exterior_mask`]); `(ox, oy)` is the world XY of cell
/// (0,0)'s min corner and `shift_z` un-shifts
/// the detection frame back to world Z. Assumes the grid is padded (a one-cell empty margin all
/// around), so the whole exterior is reachable from the boundary.
#[allow(clippy::too_many_arguments)]
fn traps_in_grid(
    occ: &[bool],
    exterior: &[bool],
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

    let mut stack: Vec<(usize, usize, usize)> = Vec::new();

    // Every empty cell the exterior flood missed is trapped; group into connected components.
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
                // Thin-void guard: a void that is nowhere thicker than `min_thickness_mm` is an
                // artifact of the over-sealing voxelizer bridging two near-touching surfaces, not a
                // cup. Volume alone can't tell them apart — a one-cell-thick sheet spanning a whole
                // model has plenty of volume.
                if thickness_cells(&comp, nx, ny, nz) as f32 * cell < params.min_thickness_mm {
                    continue;
                }
                let (aabb, centroid, volume_mm3) = region_from_cells(&comp, cell, ox, oy, shift_z);
                traps.push(ResinTrap {
                    aabb,
                    centroid,
                    volume_mm3,
                    shape: VoxelBlob::from_cells(&comp, cell, ox, oy, shift_z),
                });
            }
        }
    }
    // Biggest first — the most important one to drain.
    traps.sort_by(|a, b| b.volume_mm3.total_cmp(&a.volume_mm3));
    traps
}

/// The up-to-six 6-connected neighbors of a cell, clipped to the grid.
fn neighbours6(
    i: usize,
    j: usize,
    k: usize,
    nx: usize,
    ny: usize,
    nz: usize,
) -> impl Iterator<Item = (usize, usize, usize)> {
    [
        (i > 0).then(|| (i - 1, j, k)),
        (i + 1 < nx).then_some((i + 1, j, k)),
        (j > 0).then(|| (i, j - 1, k)),
        (j + 1 < ny).then_some((i, j + 1, k)),
        (k > 0).then(|| (i, j, k - 1)),
        (k + 1 < nz).then_some((i, j, k + 1)),
    ]
    .into_iter()
    .flatten()
}

/// Approximate thickness of a component, in cells — how deep its fattest part is.
///
/// A multi-source 6-connected BFS inward from the component's own surface gives every cell its
/// city-block distance to the outside (surface cells are 1). The deepest cell sits at `d_max`, so
/// the component is about `2·d_max − 1` cells thick. Even thicknesses read one cell low (a 2-thick
/// slab has no interior, so it reports 1) — that errs toward *dropping*, the safe direction for a
/// filter whose job is removing artifacts.
///
/// Membership is a set over the component's own cells rather than a grid-sized scratch buffer:
/// components are small next to the grid (which can be 16 M cells), so this keeps the pre-flight's
/// memory budget where the doc says it is.
fn thickness_cells(comp: &[(usize, usize, usize)], nx: usize, ny: usize, nz: usize) -> usize {
    use std::collections::{HashMap, HashSet, VecDeque};
    let idx = |i: usize, j: usize, k: usize| (k * ny + j) * nx + i;
    let inside: HashSet<usize> = comp.iter().map(|&(i, j, k)| idx(i, j, k)).collect();

    // Seed every cell that touches the outside — fewer than six in-component neighbors means either
    // a neighboring solid cell or the grid edge.
    let mut dist: HashMap<usize, usize> = HashMap::new();
    let mut queue: VecDeque<(usize, usize, usize)> = VecDeque::new();
    for &(i, j, k) in comp {
        let inner = neighbours6(i, j, k, nx, ny, nz)
            .filter(|&(a, b, c)| inside.contains(&idx(a, b, c)))
            .count();
        if inner < 6 {
            dist.insert(idx(i, j, k), 1);
            queue.push_back((i, j, k));
        }
    }

    let mut d_max = 0;
    while let Some((i, j, k)) = queue.pop_front() {
        let d = dist[&idx(i, j, k)];
        d_max = d_max.max(d);
        for (a, b, c) in neighbours6(i, j, k, nx, ny, nz) {
            let nc = idx(a, b, c);
            if inside.contains(&nc) && !dist.contains_key(&nc) {
                dist.insert(nc, d + 1);
                queue.push_back((a, b, c));
            }
        }
    }
    // A component with no surface cells is impossible (the grid is padded), but don't underflow.
    (2 * d_max).saturating_sub(1)
}

/// Detect **suction cups**: pockets the print has sealed from everything but the film.
///
/// The print hangs from the plate and its newest layer lies on the film. A hollow whose newest
/// layer is a closed ring is shut off by the film below it, so what counts is whether anything can
/// get in **from the plate side**, through what is already printed. If so, resin or air simply
/// follows as the plate lifts. If not, every peel pulls a vacuum over the hollow's whole area.
///
/// So this follows the print layer by layer and keeps, for the empty space printed around so far,
/// which of it connects to the outside **without using any later layer**:
///
/// - a bowl standing upright, or a tube standing on the plate, is sealed until it is finished: a
///   cup (the plate closes the tube, which is why it is no channel while printing);
/// - a shell open toward the plate and held clear of it on supports is never sealed, however big it
///   is: resin flows in from behind;
/// - a vent ends the cup at the layer where it opens, so only what lies before it is reported;
/// - space that never reaches the outside at all is a [`ResinTrap`] and left to that pass.
///
/// UVtools draws the same line (its first pass runs up from the plate). Until 2026-12-28 this had
/// it upside down and flagged every hollow presupported part with an open underside.
///
/// It reads the **model-only** mask, like the traps and for the same reason: the remedy is a hole,
/// and there is no drilling one into the gap between supports or a raft's lattice cells.
#[allow(clippy::too_many_arguments)]
fn cups_in_grid(
    occ: &[bool],
    exterior: &[bool],
    nx: usize,
    ny: usize,
    nz: usize,
    cell: f32,
    ox: f32,
    oy: f32,
    shift_z: f32,
    params: &TrapParams,
) -> Vec<SuctionCup> {
    const NONE: u32 = u32::MAX;
    /// Open to the outside by way of what is printed so far.
    const OPEN: u32 = 0;
    let n2 = nx * ny;

    /// A pocket sealed so far.
    #[derive(Default)]
    struct Pocket {
        cells: Vec<(usize, usize, usize)>,
        /// Largest total cross-section on one layer, in cells.
        max_area: usize,
    }

    fn root(parent: &mut [u32], mut i: u32) -> u32 {
        while parent[i as usize] != i {
            parent[i as usize] = parent[parent[i as usize] as usize];
            i = parent[i as usize];
        }
        i
    }
    // The lower number wins, so whatever joins OPEN becomes OPEN.
    fn join(parent: &mut [u32], a: u32, b: u32) {
        let (a, b) = (root(parent, a), root(parent, b));
        parent[a.max(b) as usize] = a.min(b);
    }

    let mut out: Vec<SuctionCup> = Vec::new();
    let mut close = |p: Pocket| {
        let volume = p.cells.len() as f32 * cell * cell * cell;
        let Some(&(i, j, k)) = p.cells.first() else {
            return;
        };
        // One connected space, so any cell of it tells whether it is a trap.
        if !exterior[k * n2 + j * nx + i] || volume < params.min_cup_volume_mm3 {
            return;
        }
        let (aabb, centroid, volume_mm3) = region_from_cells(&p.cells, cell, ox, oy, shift_z);
        if aabb.size().z < params.min_cup_height_mm {
            return;
        }
        out.push(SuctionCup {
            aabb,
            centroid,
            volume_mm3,
            area_mm2: p.max_area as f32 * cell * cell,
            shape: VoxelBlob::from_cells(&p.cells, cell, ox, oy, shift_z),
        });
    };

    // The plate is solid: start at the first layer whose middle is above it. A gap between the
    // plate and the model leaves an empty layer there, which is open.
    let start = (0..nz)
        .find(|&k| (k as f32 + 0.5) * cell > shift_z)
        .unwrap_or(nz);

    // Per cell of a layer: `OPEN`, a pocket's place in `pockets` + 1, or `NONE` where solid.
    let mut below = vec![NONE; n2];
    let mut pockets: Vec<Pocket> = Vec::new();
    let mut label = vec![NONE; n2];
    let mut stack: Vec<usize> = Vec::new();
    for k in start..nz {
        let solid = &occ[k * n2..(k + 1) * n2];
        // Nodes: OPEN, the pockets so far, then this layer's holes.
        let first_hole = pockets.len() as u32 + 1;
        let mut parent: Vec<u32> = (0..first_hole).collect();
        label.fill(NONE);
        for seed in 0..n2 {
            if solid[seed] || label[seed] != NONE {
                continue;
            }
            let hole = parent.len() as u32;
            parent.push(hole);
            label[seed] = hole;
            stack.push(seed);
            while let Some(c) = stack.pop() {
                let (x, y) = (c % nx, c / nx);
                if x == 0 || y == 0 || x + 1 == nx || y + 1 == ny {
                    join(&mut parent, hole, OPEN);
                }
                if below[c] != NONE {
                    join(&mut parent, hole, below[c]);
                }
                for (nx_, ny_, _) in neighbours6(x, y, 0, nx, ny, 1) {
                    let n = ny_ * nx + nx_;
                    if !solid[n] && label[n] == NONE {
                        label[n] = hole;
                        stack.push(n);
                    }
                }
            }
        }

        // What each node became: OPEN, or a pocket that goes on.
        let mut place = vec![NONE; parent.len()];
        place[OPEN as usize] = OPEN;
        let mut next: Vec<Pocket> = Vec::new();
        for hole in first_hole..parent.len() as u32 {
            let r = root(&mut parent, hole) as usize;
            if place[r] == NONE {
                next.push(Pocket::default());
                place[r] = next.len() as u32;
            }
        }
        for (i, mut p) in pockets.drain(..).enumerate() {
            let r = root(&mut parent, i as u32 + 1) as usize;
            match place[r] {
                // It opened on this layer, or was closed over: either way it ends here.
                OPEN | NONE => close(p),
                n => {
                    let q = &mut next[n as usize - 1];
                    q.cells.append(&mut p.cells);
                    q.max_area = q.max_area.max(p.max_area);
                }
            }
        }
        let mut area = vec![0usize; next.len()];
        for c in 0..n2 {
            below[c] = NONE;
            if label[c] == NONE {
                continue;
            }
            let to = place[root(&mut parent, label[c]) as usize];
            below[c] = to;
            if to != OPEN {
                next[to as usize - 1].cells.push((c % nx, c / nx, k));
                area[to as usize - 1] += 1;
            }
        }
        for (p, a) in next.iter_mut().zip(area) {
            p.max_area = p.max_area.max(a);
        }
        pockets = next;
    }
    pockets.into_iter().for_each(&mut close);
    out.sort_by(|a, b| b.area_mm2.total_cmp(&a.area_mm2));
    out
}

/// Empty cells reachable from the grid boundary — everything "outside" the geometry.
///
/// Shared by the trap pass (unreachable empty = enclosed = a trap) and the cup pass (a cup *is*
/// reachable, which is exactly what distinguishes it from a trap), so the two can never disagree
/// about what counts as outside.
fn exterior_mask(occ: &[bool], nx: usize, ny: usize, nz: usize) -> Vec<bool> {
    let idx = |i: usize, j: usize, k: usize| (k * ny + j) * nx + i;
    let mut exterior = vec![false; nx * ny * nz];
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
    exterior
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
pub fn dilate3x3(mask: &[bool], nx: usize, ny: usize) -> Vec<bool> {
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
        traps_in_grid(
            occ,
            &exterior_mask(occ, nx, ny, nz),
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

    fn resin_traps(pm: &PositionedModel) -> Vec<ResinTrap> {
        detect_preflight(std::slice::from_ref(pm), &TrapParams::default()).traps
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
        pm.hollow_shell = Some(inner.into());

        let traps = resin_traps(&pm);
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
            resin_traps(&pm).is_empty(),
            "a drained cavity must no longer trap"
        );
    }

    /// **The support-forest false positive** (2026-07, from a real cali-dragon plate): a cage of
    /// support pillars enclosing open air must NOT read as a resin trap, while a genuinely sealed
    /// model cavity in the same scene still must.
    ///
    /// At the 0.3 mm cell floor, pillars fattened by the "any coverage = solid" rule close the gaps
    /// between them into walls, and the channel between them becomes an unreachable empty region.
    /// It is not a trap in any useful sense: resin drains freely between real pillars, and you
    /// cannot drill a drain hole into the gap — the only remedy the UI offers.
    #[test]
    fn a_support_cage_around_open_air_is_not_a_trap() {
        // A support cage enclosing a 1.5 mm column of open air: four braced walls around it, the
        // raft below and the model above. Each piece is its own solid, as `realize` emits them.
        // Deliberately sealed by construction rather than by relying on voxel over-seal, so the
        // test states the invariant directly: **supports enclosing air are never a trap**, however
        // tightly they close. The void is 1.5 mm across, far above `min_thickness_mm`, so only
        // excluding supports can clear it — the thickness guard must not be what saves this.
        let solids = vec![
            box_mesh(Vec3::new(0.4, 0.4, 0.0), Vec3::new(2.7, 0.6, 12.0)), // wall -Y
            box_mesh(Vec3::new(0.4, 2.5, 0.0), Vec3::new(2.7, 0.6, 12.0)), // wall +Y
            box_mesh(Vec3::new(0.4, 1.0, 0.0), Vec3::new(0.6, 1.5, 12.0)), // wall -X
            box_mesh(Vec3::new(2.5, 1.0, 0.0), Vec3::new(0.6, 1.5, 12.0)), // wall +X
            box_mesh(Vec3::new(0.4, 0.4, 0.0), Vec3::new(2.7, 2.7, 0.6)),  // raft slab below
            box_mesh(Vec3::new(0.4, 0.4, 11.4), Vec3::new(2.7, 2.7, 0.6)), // model above
        ];

        // A hollowed box elsewhere on the plate, sealed → exactly one *real* trap to find.
        let outer = box_mesh(Vec3::new(10.0, 0.0, 0.0), Vec3::splat(10.0));
        let inner = box_mesh(Vec3::new(12.0, 2.0, 2.0), Vec3::splat(6.0));
        let mut pm = PositionedModel::new(outer);
        pm.hollow_shell = Some(inner.into());
        pm.supports = Some(
            oni_geo::support::SupportStructure {
                solids,
                ..Default::default()
            }
            .into(),
        );

        let traps = resin_traps(&pm);
        assert_eq!(
            traps.len(),
            1,
            "the model's cavity is a trap; the support cage is not — got {} traps at {:?}",
            traps.len(),
            traps.iter().map(|t| t.centroid).collect::<Vec<_>>(),
        );
        // And it's the model's cavity, not the cage (which sits down at x < 2).
        assert!(
            traps[0].centroid.x > 10.0,
            "trap should be the model cavity, got centroid {:?}",
            traps[0].centroid
        );
    }

    /// The thickness guard is **physical**, not a voxel count: the same one-cell-thick void is
    /// dropped when a cell is finer than `min_thickness_mm` and kept when a cell already exceeds it.
    /// A bare one-step erosion would drop both, silently discarding millimeter-scale voids on large
    /// prints where cells are coarse.
    #[test]
    fn thin_void_filter_is_a_physical_threshold_not_a_cell_count() {
        // A 1-cell-thick sealed slot: 6 wide × 6 deep × 1 tall, inside a solid block.
        let (nx, ny, nz) = (11, 11, 11);
        let solid = |i: usize, j: usize, k: usize| {
            (1..=9).contains(&i) && (1..=9).contains(&j) && (1..=9).contains(&k)
        };
        let slot =
            |i: usize, j: usize, k: usize| (2..=7).contains(&i) && (2..=7).contains(&j) && k == 5;
        let occ = grid(nx, ny, nz, |i, j, k| solid(i, j, k) && !slot(i, j, k));

        let at_cell = |cell: f32| {
            traps_in_grid(
                &occ,
                &exterior_mask(&occ, nx, ny, nz),
                nx,
                ny,
                nz,
                cell,
                0.0,
                0.0,
                0.0,
                &TrapParams {
                    min_volume_mm3: 0.0,
                    min_thickness_mm: 0.5,
                    ..Default::default()
                },
            )
        };
        // Fine cells: the slot is 0.2 mm thick — under the threshold, so it's a rasterization
        // artifact and gets dropped.
        assert!(
            at_cell(0.2).is_empty(),
            "a 0.2 mm-thick void is below the 0.5 mm threshold"
        );
        // Coarse cells: the very same slot is now 1 mm thick — a real void, and kept.
        assert_eq!(
            at_cell(1.0).len(),
            1,
            "a 1 mm-thick void is above the threshold and must survive"
        );
    }

    /// **A lattice must not turn a drained cavity back into a trap.** This is the whole reason resin
    /// slicers ship open strut lattices rather than the surface patterns FDM favours, and it's
    /// checkable here because the infill is evaluated inside the slicer's compositor — the trap flood
    /// voxelizes through the same path, so it sees the struts without any extra plumbing.
    #[test]
    fn a_strut_lattice_does_not_re_trap_a_drained_cavity() {
        let outer = box_mesh(Vec3::ZERO, Vec3::splat(20.0));
        let inner = box_mesh(Vec3::splat(2.0), Vec3::splat(16.0));
        let mut pm = PositionedModel::new(outer);
        pm.hollow_shell = Some(inner.into());
        pm.drain_holes.push(oni_geo::DrainHole {
            a: Vec3::new(10.0, 10.0, 20.5),
            b: Vec3::new(10.0, 10.0, 10.0),
            radius_mm: 1.5,
        });
        assert!(
            resin_traps(&pm).is_empty(),
            "baseline: the drained cavity is clear"
        );

        pm.infill = Some(oni_geo::Infill {
            pattern: oni_geo::InfillPattern::Cubic,
            cell_mm: 5.0,
            strut_mm: 1.0,
        });
        assert!(
            resin_traps(&pm).is_empty(),
            "a sparse strut lattice leaves the cavity open — resin still drains past it"
        );
    }

    // --- Suction cups (pockets sealed on the plate side) ---

    /// Cups on a grid of 1 mm cells whose layer 1 rests on the plate.
    fn detect_cups(occ: &[bool], nx: usize, ny: usize, nz: usize) -> Vec<SuctionCup> {
        cups_above(occ, nx, ny, nz, 1.0)
    }

    /// The same with the plate at `plate_z` (mm) in the grid.
    fn cups_above(occ: &[bool], nx: usize, ny: usize, nz: usize, plate_z: f32) -> Vec<SuctionCup> {
        let exterior = exterior_mask(occ, nx, ny, nz);
        cups_in_grid(
            occ,
            &exterior,
            nx,
            ny,
            nz,
            1.0,
            0.0,
            0.0,
            plate_z,
            &TrapParams {
                min_cup_volume_mm3: 0.0,
                min_cup_height_mm: 0.0,
                ..Default::default()
            },
        )
    }

    const N: usize = 11;
    fn ring(i: usize, j: usize) -> bool {
        (3..=7).contains(&i) && (3..=7).contains(&j)
    }
    fn core(i: usize, j: usize) -> bool {
        (4..=6).contains(&i) && (4..=6).contains(&j)
    }

    /// The defining case: a bowl standing upright. Open in the finished part, but sealed by its
    /// own floor and the film while its walls are printed.
    #[test]
    fn an_upright_bowl_is_a_cup() {
        let occ = grid(N, N, N, |i, j, k| match k {
            1 => ring(i, j),
            2..=7 => ring(i, j) && !core(i, j),
            _ => false,
        });
        assert!(detect(&occ, N, N, N).is_empty(), "it is not a trap");
        let cups = detect_cups(&occ, N, N, N);
        assert_eq!(cups.len(), 1);
        assert_eq!(cups[0].volume_mm3, 54.0, "3x3 over layers 2..=7");
        assert_eq!(cups[0].area_mm2, 9.0);
        assert_eq!((cups[0].aabb.min.z, cups[0].aabb.max.z), (1.0, 7.0));
        // On supports it is just as sealed.
        assert_eq!(cups_above(&occ, N, N, N, 0.0).len(), 1);
    }

    /// The same bowl upside down lets resin in from behind once it is clear of the plate, which is
    /// how hollow presupported parts are made. Standing on the plate, the plate seals it.
    #[test]
    fn a_shell_open_toward_the_plate_is_a_cup_only_on_the_plate() {
        let occ = grid(N, N, N, |i, j, k| match k {
            1..=6 => ring(i, j) && !core(i, j),
            7 => ring(i, j),
            _ => false,
        });
        assert!(cups_above(&occ, N, N, N, 0.0).is_empty());
        let cups = detect_cups(&occ, N, N, N);
        assert_eq!(cups.len(), 1);
        assert_eq!(cups[0].volume_mm3, 54.0);
    }

    /// A tube is no channel while the plate closes its end.
    #[test]
    fn a_tube_is_a_cup_only_on_the_plate() {
        let occ = grid(N, N, N, |i, j, k| {
            (1..=7).contains(&k) && ring(i, j) && !core(i, j)
        });
        assert_eq!(detect_cups(&occ, N, N, N).len(), 1);
        assert!(cups_above(&occ, N, N, N, 0.0).is_empty());
    }

    /// A vent ends the cup where it opens, on every branch: only the layers before it are sealed.
    #[test]
    fn a_vent_ends_the_cup() {
        let bowl = |vent_k: usize| {
            grid(N, N, N, |i, j, k| {
                let vent = k == vent_k && j == 5 && i == 3;
                (1..=8).contains(&k) && ring(i, j) && (k == 1 || !core(i, j)) && !vent
            })
        };
        assert!(
            detect_cups(&bowl(2), N, N, N).is_empty(),
            "a vent at the floor"
        );
        let cups = detect_cups(&bowl(5), N, N, N);
        assert_eq!(cups.len(), 1);
        assert_eq!(cups[0].volume_mm3, 27.0, "layers 2, 3 and 4");
        // A vent at the rim is too late.
        assert_eq!(detect_cups(&bowl(8), N, N, N)[0].volume_mm3, 54.0);
    }

    /// Two hollows that join on the way up pull as one, and the total area on a layer counts.
    #[test]
    fn joined_hollows_are_one_cup() {
        let (nx, ny, nz) = (15, 9, 12);
        let hole = |i: usize, j: usize, k: usize| {
            (3..=5).contains(&j)
                && match k {
                    2..=4 => (3..=5).contains(&i) || (9..=11).contains(&i),
                    5 => (3..=11).contains(&i),
                    // And they part again.
                    6..=8 => (3..=5).contains(&i) || (9..=11).contains(&i),
                    _ => false,
                }
        };
        let block = |i: usize, j: usize, k: usize| {
            (2..=12).contains(&i) && (2..=6).contains(&j) && (1..=8).contains(&k)
        };
        let occ = grid(nx, ny, nz, |i, j, k| block(i, j, k) && !hole(i, j, k));
        let cups = detect_cups(&occ, nx, ny, nz);
        assert_eq!(cups.len(), 1);
        assert_eq!(cups[0].volume_mm3, (6 * 18 + 27) as f32);
        assert_eq!(cups[0].area_mm2, 27.0);
        // A way in through the left one frees the right one too, from where they join.
        let occ = grid(nx, ny, nz, |i, j, k| {
            block(i, j, k) && !hole(i, j, k) && !(k == 2 && i == 2 && j == 4)
        });
        let cups = detect_cups(&occ, nx, ny, nz);
        assert_eq!(cups.len(), 1);
        assert_eq!(cups[0].volume_mm3, 27.0);
        assert!(cups[0].aabb.min.x >= 9.0, "the right one, until they join");
    }

    /// Only a pull that can hurt a print is worth telling about.
    #[test]
    fn a_cup_is_serious_by_area_and_a_shallow_one_is_none() {
        let cup = |side: f32, high: f32| {
            let floor = box_mesh(Vec3::ZERO, Vec3::new(side + 4.0, side + 4.0, 2.0));
            let wall = |x: f32, y: f32, w: f32, d: f32| {
                box_mesh(Vec3::new(x, y, 1.9), Vec3::new(w, d, high + 0.1))
            };
            let models = [
                floor,
                wall(0.0, 0.0, side + 4.0, 2.0),
                wall(0.0, side + 2.0, side + 4.0, 2.0),
                wall(0.0, 0.0, 2.0, side + 4.0),
                wall(side + 2.0, 0.0, 2.0, side + 4.0),
            ]
            .map(PositionedModel::new);
            let cups = detect_preflight(&models, &TrapParams::default()).cups;
            if cups.is_empty() {
                return None;
            }
            assert_eq!(cups.len(), 1, "{side} x {high}");
            let spot = cups[0].vent_spot(1.0);
            assert!((spot.x - spot.y).abs() < 0.5 && (spot.x - side * 0.5 - 2.0).abs() < 0.5);
            assert!(spot.z > 2.0 && spot.z < 4.0, "near the floor: {spot}");
            Some(cups[0].is_serious())
        };
        assert_eq!(cup(20.0, 10.0), Some(true));
        assert_eq!(cup(7.0, 10.0), Some(false), "narrow");
        assert_eq!(cup(20.0, 1.2), None, "shallow");
    }

    /// Both kinds of void carry their **shape**, not just a box — that mask is what lets the UI draw
    /// the cavity itself. An L-shaped trap is the test: its bounding box is nearly twice its volume,
    /// so a mask that merely echoed the box would show up here as a filled corner.
    #[test]
    fn detected_voids_carry_their_shape_not_just_a_box() {
        let (nx, ny, nz) = (13, 13, 13);
        let solid = |i: usize, j: usize, k: usize| {
            (1..=11).contains(&i) && (1..=11).contains(&j) && (1..=11).contains(&k)
        };
        // An L: one arm along X, one along Y, sharing a corner. The far corner stays solid.
        let arm = |i: usize, j: usize, k: usize| {
            (5..=7).contains(&k)
                && (((3..=9).contains(&i) && (3..=5).contains(&j))
                    || ((3..=5).contains(&i) && (3..=9).contains(&j)))
        };
        let occ = grid(nx, ny, nz, |i, j, k| solid(i, j, k) && !arm(i, j, k));

        let traps = detect(&occ, nx, ny, nz);
        assert_eq!(traps.len(), 1);
        let shape = &traps[0].shape;
        let filled = shape.occ.iter().filter(|&&b| b).count();

        // The mask holds exactly the void's cells…
        assert_eq!(filled as f32 * shape.cell.powi(3), traps[0].volume_mm3);
        // …and is genuinely sparser than its own bounding box: an L fills well under three quarters
        // of the box it sits in, so this fails loudly if the shape ever degrades to the box.
        let box_cells = (shape.nx - 2) * (shape.ny - 2) * (shape.nz - 2);
        assert!(
            (filled as f32) < 0.75 * box_cells as f32,
            "L-shape filled {filled} of {box_cells} box cells — that's a box, not a shape"
        );
        // Padded by one empty cell all round, so an isosurface can close around it.
        assert!(shape.occ[0..shape.nx].iter().all(|&b| !b), "padding row");
    }

    /// A fully enclosed void belongs to the trap pass and must not also be counted as a cup —
    /// the two detectors partition the failure modes rather than overlapping.
    #[test]
    fn a_sealed_void_is_a_trap_and_not_a_cup() {
        let (nx, ny, nz) = (11, 11, 11);
        let solid = |i: usize, j: usize, k: usize| {
            (1..=9).contains(&i) && (1..=9).contains(&j) && (1..=9).contains(&k)
        };
        let core = |i: usize, j: usize, k: usize| {
            (4..=6).contains(&i) && (4..=6).contains(&j) && (4..=6).contains(&k)
        };
        let occ = grid(nx, ny, nz, |i, j, k| solid(i, j, k) && !core(i, j, k));
        assert_eq!(detect(&occ, nx, ny, nz).len(), 1, "still a trap");
        assert!(
            detect_cups(&occ, nx, ny, nz).is_empty(),
            "and not double-reported as a cup"
        );
    }

    /// Supports and raft are excluded from the cup mask for the same reason as traps: a lattice
    /// raft's cells are textbook cup geometry, but there is no drain hole you can drill into one.
    #[test]
    fn a_support_cage_pocket_is_not_reported_as_a_cup() {
        // A lidded box built entirely from support solids — cup-shaped, but not the model's problem.
        let walls = vec![
            box_mesh(Vec3::new(0.4, 0.4, 0.0), Vec3::new(2.7, 0.6, 12.0)),
            box_mesh(Vec3::new(0.4, 2.5, 0.0), Vec3::new(2.7, 0.6, 12.0)),
            box_mesh(Vec3::new(0.4, 1.0, 0.0), Vec3::new(0.6, 1.5, 12.0)),
            box_mesh(Vec3::new(2.5, 1.0, 0.0), Vec3::new(0.6, 1.5, 12.0)),
            box_mesh(Vec3::new(0.4, 0.4, 11.4), Vec3::new(2.7, 2.7, 0.6)),
        ];
        let mut pm = PositionedModel::new(box_mesh(Vec3::new(10.0, 0.0, 0.0), Vec3::splat(10.0)));
        pm.supports = Some(
            oni_geo::support::SupportStructure {
                solids: walls,
                ..Default::default()
            }
            .into(),
        );
        let report = detect_preflight(std::slice::from_ref(&pm), &TrapParams::default());
        assert!(
            report.cups.is_empty(),
            "support geometry must not raise cups: {:?}",
            report.cups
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
        // layer (k=5 → world z = k+0.5 - shift_z = 4.5), centered over the block (i,j ≈ 2.5+0.5).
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
        pm.supports = Some(
            oni_geo::support::SupportStructure {
                solids: vec![pillar],
                ..Default::default()
            }
            .into(),
        );
        assert!(
            detect_preflight(std::slice::from_ref(&pm), &TrapParams::default())
                .islands
                .is_empty(),
            "a support solid from the plate must ground the floater"
        );
    }

    /// The built-in primitives claim, in their own tooltips, that the **dome** and the **tube** are
    /// suction cups standing on the plate and not on supports. Those are assertions about *this*
    /// detector, so they get checked here rather than trusted in a UI string.
    ///
    /// It also moves the cup detector off synthetic grids for once: a lathed hemispherical shell is
    /// real tessellated geometry going through the real voxelizer.
    #[test]
    fn the_primitives_demonstrate_what_they_claim_to() {
        use oni_geo::Primitive;

        let placed = |p: Primitive| {
            let mut m = oni_geo::place_on_plate(
                p.build(20.0),
                oni_geo::Vec3::ONE,
                [0.0; 3],
                oni_geo::Vec3::new(30.0, 30.0, 0.0),
            );
            m.drop_to_plate();
            m
        };
        let params = TrapParams::default();

        for p in [Primitive::Dome, Primitive::Tube] {
            let on_plate = detect_preflight(&[placed(p)], &params);
            assert_eq!(on_plate.cups.len(), 1, "{p:?}");
            assert!(on_plate.cups[0].is_serious(), "{p:?}");
            assert!(on_plate.traps.is_empty(), "{p:?} is open once finished");

            let mut raised = placed(p);
            raised.translate(Vec3::new(0.0, 0.0, 5.0));
            let raised = detect_preflight(&[raised], &params);
            assert!(raised.cups.is_empty(), "{p:?} lets resin in from below");
            assert!(raised.traps.is_empty(), "{p:?}");
        }

        // And the baseline: a solid shape with no cavity at all must be quiet on both counts.
        let cube = detect_preflight(&[placed(Primitive::Cube)], &params);
        assert!(
            cube.cups.is_empty() && cube.traps.is_empty(),
            "a solid cube has no cavity to flag"
        );
    }
}
