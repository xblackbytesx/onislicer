// SPDX-License-Identifier: AGPL-3.0-or-later
//! **Print-resolution island detection** — the authoritative "will a piece print detached?" check.
//!
//! [`crate::trap::detect_preflight`] also finds islands, but on a ≥0.3 mm voxel grid. At a 35 µm
//! layer height with 19 µm pixels that grid is ~250× coarser than the print, so it can only see
//! *gross* detachment — a whole floating object, not the 0.2 mm fleck that actually drops into the
//! vat. Confirmed empirically against UVtools on a real plate: the coarse pass reported 1 island
//! where the exported file contained 122. The two are a deliberate pair, not duplicates:
//!
//! - the **voxel pass** is the fast interactive check, run on demand while you edit;
//! - **this** pass runs on the exact layers being exported, so what it reports is what will print.
//!
//! **Run-based, not pixel-based.** A 12K layer is 59 M pixels and a print is thousands of layers, so
//! per-pixel connected-component labeling is out of the question. Each row is first reduced to its
//! runs of lit pixels (background skipped 8 bytes at a time, as the RLE encoder does); the in-layer
//! labeling and the grounding test then both work on *runs*, making the cost proportional to the
//! model's perimeter rather than the plate's area.
//!
//! Grounding follows the voxel pass's semantics exactly: a component is grounded if it touches the
//! plate (layer 0) or overlaps **any** lit pixel of the layer below, and then *every* component —
//! grounded or not — grounds the next layer. So a floating column is reported once, at its base,
//! where a support tip belongs, rather than on every layer it spans.

use crate::bitmap::LayerBitmap;
use crate::grip::{Base, Grip, Strip};
use crate::rle::run_len;
use crate::slicer::{SliceParams, SlicedLayer};
use glam::Vec2;
use oni_types::Mirror;

/// Cap on the number of islands kept in detail. The count keeps rising past this; only the stored
/// positions stop, so a pathological model can't grow an unbounded list (or an unusable browser).
const MAX_REPORTED: usize = 1024;

/// Tuning for [`IslandScanner`].
#[derive(Debug, Clone, Copy)]
pub struct IslandParams {
    /// Ungrounded components smaller than this (mm²) are counted as **specks** rather than reported
    /// individually.
    ///
    /// A **physical** threshold, for the same reason the resin-trap thickness guard is one: pixel
    /// pitch varies from 19 µm to 50 µm across machines, so a pixel count would mean something
    /// different on every printer. A single lit pixel at 19 × 24 µm is 0.00046 mm² — invariably the
    /// leading edge of an overhang, which fuses to the material beside and above it. Those are real
    /// detections, not false ones, which is why they are still **counted**; they just aren't worth
    /// a marker each.
    pub min_area_mm2: f32,
}

impl Default for IslandParams {
    fn default() -> Self {
        Self { min_area_mm2: 0.05 }
    }
}

/// One island found at print resolution: cured material with nothing beneath it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintIsland {
    /// Layer index it first appears on.
    pub layer: u32,
    /// That layer's Z (µm).
    pub z_um: u32,
    /// World XY of the component's centroid (mm) — where a support tip belongs.
    pub pos_mm: Vec2,
    pub area_mm2: f32,
}

/// What a whole-print scan found.
#[derive(Debug, Clone, Default)]
pub struct IslandScan {
    /// Islands at or above `min_area_mm2`, in layer order (capped at [`MAX_REPORTED`] entries).
    pub islands: Vec<PrintIsland>,
    /// Ungrounded components below the area threshold — reported as a count so the number can be
    /// reconciled against tools like UVtools, which list every one.
    pub specks: u32,
    /// What each piece of the print stands on, the hardest pulled first. Only from a scanner
    /// [`with_bases`](IslandScanner::with_bases).
    pub bases: Vec<Base>,
}

impl IslandScan {
    /// Total ungrounded components found, specks included.
    pub fn total(&self) -> u32 {
        self.islands.len() as u32 + self.specks
    }

    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

/// A maximal run of lit pixels on one row: `[x0, x1)`.
#[derive(Clone, Copy)]
struct Run {
    y: u32,
    x0: u32,
    x1: u32,
}

impl Run {
    #[inline]
    fn len(&self) -> u32 {
        self.x1 - self.x0
    }
}

/// One layer's runs, grouped by row: `row_start[y]..row_start[y + 1]` indexes `runs`.
#[derive(Default)]
struct Runs2d {
    runs: Vec<Run>,
    row_start: Vec<u32>,
}

impl Runs2d {
    #[inline]
    fn row(&self, y: usize) -> (usize, usize) {
        (self.row_start[y] as usize, self.row_start[y + 1] as usize)
    }
}

/// All the island search needs of one layer: its lit runs, and which of them are one piece. Making it
/// is most of the work and needs nothing but the layer, so it can happen on any thread.
pub struct LayerRuns {
    index: u32,
    z_um: u32,
    runs: Runs2d,
    /// Union-find over `runs`.
    parts: Vec<u32>,
}

impl LayerRuns {
    pub fn of(layer: &SlicedLayer) -> Self {
        let mut runs = Runs2d::default();
        extract_runs(&layer.bitmap, &mut runs);
        // Union runs that overlap one another between adjacent rows.
        let mut parts: Vec<u32> = (0..runs.runs.len() as u32).collect();
        for y in 1..layer.bitmap.height as usize {
            let (a0, a1) = runs.row(y - 1);
            let (b0, b1) = runs.row(y);
            overlaps(&runs.runs[a0..a1], &runs.runs[b0..b1], |i, j| {
                union(&mut parts, (a0 + i) as u32, (b0 + j) as u32);
            });
        }
        Self {
            index: layer.index,
            z_um: layer.z_um,
            runs,
            parts,
        }
    }
}

/// Streaming island detector. Push every layer in order; the layers themselves are never retained
/// (only the previous layer's runs), so memory stays flat regardless of print height.
pub struct IslandScanner {
    cfg: IslandParams,
    width: u32,
    height: u32,
    pixel_mm: (f32, f32),
    origin_mm: Vec2,
    mirror: Mirror,
    px_area_mm2: f32,
    /// The runs of the layer below.
    prev: Runs2d,
    started: bool,
    scan: IslandScan,
    grip: Option<Grip>,
}

impl IslandScanner {
    pub fn new(params: &SliceParams, cfg: IslandParams) -> Self {
        let pixel_mm = params.pixel_mm();
        Self {
            cfg,
            width: params.resolution.x,
            height: params.resolution.y,
            pixel_mm,
            origin_mm: params.plate_origin_mm,
            mirror: params.mirror,
            px_area_mm2: pixel_mm.0 * pixel_mm.1,
            prev: Runs2d::default(),
            started: false,
            scan: IslandScan::default(),
            grip: None,
        }
    }

    /// Also follow how hard the print pulls on what it stands on.
    pub fn with_bases(mut self) -> Self {
        self.grip = Some(Grip::default());
        self
    }

    /// Feed one sliced layer. Must be called in ascending layer order.
    pub fn push(&mut self, layer: &SlicedLayer) {
        self.push_runs(LayerRuns::of(layer));
    }

    /// [`Self::push`] for a layer whose runs were taken from it before.
    pub fn push_runs(&mut self, layer: LayerRuns) {
        let LayerRuns {
            index,
            z_um,
            runs: cur,
            parts: mut uf,
        } = layer;
        let n = cur.runs.len();
        if n == 0 {
            // A blank layer grounds nothing; keep it so the next layer sees an empty base.
            if let Some(grip) = &mut self.grip {
                grip.layer(index, false, &[], &[]);
            }
            self.prev = cur;
            self.started = true;
            return;
        }

        // 1) Ground the runs that sit on lit material from the layer below (everything on layer 0
        //    rests on the plate).
        let mut grounded = vec![false; n];
        let on_plate = index == 0 || !self.started;
        let mut touches: Vec<(u32, u32)> = Vec::new();
        if on_plate {
            grounded.fill(true);
        } else {
            for y in 0..self.height as usize {
                let (a0, a1) = cur.row(y);
                let (b0, b1) = self.prev.row(y);
                overlaps(&cur.runs[a0..a1], &self.prev.runs[b0..b1], |i, j| {
                    grounded[a0 + i] = true;
                    if self.grip.is_some() {
                        touches.push(((a0 + i) as u32, (b0 + j) as u32));
                    }
                });
            }
        }

        if let Some(mut grip) = self.grip.take() {
            let runs = cur.runs.iter().enumerate();
            let strips: Vec<Strip> = runs
                .map(|(i, r)| {
                    let a = self.pixel_to_world(r.x0 as f32, r.y as f32).as_dvec2();
                    let b = self
                        .pixel_to_world(r.x1 as f32, (r.y + 1) as f32)
                        .as_dvec2();
                    Strip {
                        part: find(&mut uf, i as u32) as usize,
                        lo: a.min(b),
                        hi: a.max(b),
                    }
                })
                .collect();
            grip.layer(index, on_plate, &strips, &touches);
            self.grip = Some(grip);
        }

        // 2) Fold each component together and report the ungrounded ones.
        let mut acc: Vec<Option<Component>> = vec![None; n];
        for (i, &is_grounded) in grounded.iter().enumerate() {
            let root = find(&mut uf, i as u32) as usize;
            let run = cur.runs[i];
            let len = run.len() as f64;
            let slot = acc[root].get_or_insert(Component::default());
            slot.area_px += run.len() as u64;
            // Sum of pixel-center coordinates, weighted by the run's length.
            slot.sum_x += (run.x0 as f64 + len * 0.5) * len;
            slot.sum_y += (run.y as f64 + 0.5) * len;
            slot.grounded |= is_grounded;
        }
        for comp in acc.into_iter().flatten() {
            if comp.grounded {
                continue;
            }
            let area_mm2 = comp.area_px as f32 * self.px_area_mm2;
            if area_mm2 < self.cfg.min_area_mm2 {
                self.scan.specks += 1;
                continue;
            }
            if self.scan.islands.len() < MAX_REPORTED {
                let a = comp.area_px as f64;
                let pos = self.pixel_to_world((comp.sum_x / a) as f32, (comp.sum_y / a) as f32);
                self.scan.islands.push(PrintIsland {
                    layer: index,
                    z_um,
                    pos_mm: pos,
                    area_mm2,
                });
            } else {
                self.scan.specks += 1;
            }
        }

        // 3) Every component grounds the next layer, so a floating stack is flagged once at its base.
        self.prev = cur;
        self.started = true;
    }

    pub fn finish(mut self) -> IslandScan {
        self.scan.bases = self.grip.map(Grip::finish).unwrap_or_default();
        self.scan
    }

    /// Pixel center → world XY (mm). The rasterizer applies `mirror` to the bitmap in place, so the
    /// stored coordinates are display coordinates and have to be flipped back first.
    fn pixel_to_world(&self, px: f32, py: f32) -> Vec2 {
        let x = if self.mirror.flip_x() {
            self.width as f32 - px
        } else {
            px
        };
        let y = if self.mirror.flip_y() {
            self.height as f32 - py
        } else {
            py
        };
        Vec2::new(
            self.origin_mm.x + x * self.pixel_mm.0,
            self.origin_mm.y + y * self.pixel_mm.1,
        )
    }
}

#[derive(Default, Clone)]
struct Component {
    area_px: u64,
    sum_x: f64,
    sum_y: f64,
    grounded: bool,
}

/// Reduce a layer to per-row runs of lit (nonzero) pixels.
///
/// On a typical plate well over 95 % of every layer is empty, and skipping that is most of the scan.
fn extract_runs(bm: &LayerBitmap, out: &mut Runs2d) {
    out.runs.clear();
    out.row_start.clear();
    let w = bm.width as usize;
    for y in 0..bm.height as usize {
        out.row_start.push(out.runs.len() as u32);
        let row = &bm.pixels[y * w..(y + 1) * w];
        let mut x = 0usize;
        loop {
            x += run_len(&row[x..], 0);
            if x >= w {
                break;
            }
            let x0 = x;
            while x < w && row[x] != 0 {
                x += run_len(&row[x..], row[x]);
            }
            out.runs.push(Run {
                y: y as u32,
                x0: x0 as u32,
                x1: x as u32,
            });
        }
    }
    out.row_start.push(out.runs.len() as u32);
}

/// Call `f(i, j)` for every pair of overlapping runs between two sorted, non-overlapping run lists
/// (indices are relative to each slice). Advancing whichever run ends first finds every pair,
/// including one run spanning several of the other's.
fn overlaps(a: &[Run], b: &[Run], mut f: impl FnMut(usize, usize)) {
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        if a[i].x0 < b[j].x1 && b[j].x0 < a[i].x1 {
            f(i, j);
        }
        if a[i].x1 <= b[j].x1 {
            i += 1;
        } else {
            j += 1;
        }
    }
}

fn find(uf: &mut [u32], mut i: u32) -> u32 {
    while uf[i as usize] != i {
        // Path halving — keeps the trees flat without a second pass.
        uf[i as usize] = uf[uf[i as usize] as usize];
        i = uf[i as usize];
    }
    i
}

fn union(uf: &mut [u32], a: u32, b: u32) {
    let (ra, rb) = (find(uf, a), find(uf, b));
    if ra != rb {
        uf[ra.max(rb) as usize] = ra.min(rb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_types::{AntiAlias, Resolution};

    fn params(w: u32, h: u32) -> SliceParams {
        SliceParams {
            resolution: Resolution::new(w, h),
            pixel_size_um: (100.0, 100.0), // 0.1 mm pixels → 0.01 mm² each
            layer_height_um: 50,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
        }
    }

    /// Build a layer from a closure over (x, y).
    fn layer(index: u32, w: u32, h: u32, f: impl Fn(u32, u32) -> bool) -> SlicedLayer {
        let mut bm = LayerBitmap::new(w, h);
        for y in 0..h {
            for x in 0..w {
                if f(x, y) {
                    let i = bm.idx(x, y);
                    bm.pixels[i] = 255;
                }
            }
        }
        SlicedLayer {
            index,
            z_um: (index + 1) * 50,
            bitmap: bm,
        }
    }

    /// A column resting on the plate is never an island, however tall.
    #[test]
    fn grounded_column_is_not_an_island() {
        let p = params(32, 32);
        let mut s = IslandScanner::new(&p, IslandParams::default());
        for k in 0..10 {
            s.push(&layer(k, 32, 32, |x, y| {
                (10..20).contains(&x) && (10..20).contains(&y)
            }));
        }
        assert!(s.finish().is_empty());
    }

    /// A block that starts in mid-air is flagged **once**, at its base layer — the spot a support
    /// tip belongs — not on every layer it spans.
    #[test]
    fn floating_block_is_flagged_once_at_its_base() {
        let p = params(32, 32);
        let mut s = IslandScanner::new(&p, IslandParams::default());
        for k in 0..10 {
            s.push(&layer(k, 32, 32, |x, y| {
                k >= 5 && (10..20).contains(&x) && (10..20).contains(&y)
            }));
        }
        let out = s.finish();
        assert_eq!(out.islands.len(), 1, "one island, at the base layer");
        assert_eq!(out.islands[0].layer, 5);
        // 10×10 pixels at 0.1 mm = 1 mm², centered at pixel (15, 15) = 1.5 mm.
        assert!((out.islands[0].area_mm2 - 1.0).abs() < 1e-3);
        assert!((out.islands[0].pos_mm.x - 1.5).abs() < 0.05);
        assert!((out.islands[0].pos_mm.y - 1.5).abs() < 0.05);
    }

    /// Two separate floating blocks on one layer are two islands — the run labeling must not merge
    /// components that never touch.
    #[test]
    fn disjoint_floating_blocks_are_separate_islands() {
        let p = params(64, 32);
        let mut s = IslandScanner::new(&p, IslandParams::default());
        s.push(&layer(0, 64, 32, |_, _| false));
        s.push(&layer(1, 64, 32, |x, y| {
            (5..15).contains(&y) && ((5..15).contains(&x) || (40..50).contains(&x))
        }));
        assert_eq!(s.finish().islands.len(), 2);
    }

    /// A U shape is one component even though its two arms only meet through the row below them —
    /// the vertical run merging has to connect them.
    #[test]
    fn u_shape_is_one_component() {
        let p = params(32, 32);
        let mut s = IslandScanner::new(&p, IslandParams::default());
        s.push(&layer(0, 32, 32, |_, _| false));
        s.push(&layer(1, 32, 32, |x, y| {
            let arms = (5..8).contains(&x) || (14..17).contains(&x);
            (arms && (5..15).contains(&y)) || ((5..17).contains(&x) && (15..18).contains(&y))
        }));
        assert_eq!(s.finish().islands.len(), 1, "the U is a single island");
    }

    /// Sub-threshold flecks are counted, not listed: they're real detections (the leading pixel of
    /// an overhang) but not worth a marker each. The count is what makes our number reconcilable
    /// with tools that list every one.
    #[test]
    fn tiny_flecks_are_counted_as_specks() {
        let p = params(32, 32);
        let mut s = IslandScanner::new(&p, IslandParams::default());
        s.push(&layer(0, 32, 32, |_, _| false));
        // A single 0.01 mm² pixel, far under the 0.05 mm² threshold.
        s.push(&layer(1, 32, 32, |x, y| x == 20 && y == 20));
        let out = s.finish();
        assert!(out.islands.is_empty(), "not listed individually");
        assert_eq!(out.specks, 1, "but still counted");
        assert_eq!(out.total(), 1);
    }

    /// An overhang growing sideways off a grounded wall stays grounded as long as it overlaps the
    /// layer below — only the part with nothing beneath it counts.
    #[test]
    fn overlapping_overhang_stays_grounded() {
        let p = params(64, 32);
        let mut s = IslandScanner::new(&p, IslandParams::default());
        for k in 0..8 {
            // Each layer extends 2 px further right, but always overlaps the previous one.
            let right = 20 + k * 2;
            s.push(&layer(k, 64, 32, move |x, y| {
                (10..=right).contains(&x) && (10..20).contains(&y)
            }));
        }
        assert!(
            s.finish().is_empty(),
            "a connected overhang is not an island"
        );
    }

    /// **Infill's cross-build struts must not print detached.** A cubic lattice's X and Y rods run
    /// across the build direction, so each one's underside is an overhang; rotate the model and a rod
    /// becomes a long shallow beam whose cross-section migrates layer by layer. The structural claim
    /// is that neither detaches — every rod meets the two families it crosses at a node, and under
    /// any rotation each node has arms leading downward, so the lattice is one downward-connected
    /// network anchored to the shell where it clips. This slices it for real and checks.
    ///
    /// **Differential on purpose**: the assertion is that infill adds no island the same model lacks
    /// without it. An absolute "zero islands" would measure the *mesh* as much as the lattice — a
    /// box's triangulation diagonal can graze a scan line and emit a spurious one-pixel row, which
    /// would fail the test for a reason that has nothing to do with infill.
    ///
    /// With and without a drain hole, which used to cut struts in half and leave the upper halves
    /// hanging (`oni_geo::infill_cut`).
    #[test]
    fn infill_struts_never_print_as_islands() {
        use crate::multi::MultiSlicer;
        use crate::slicer::Slicer;
        use glam::Vec3;
        use oni_geo::{DrainHole, Infill, InfillPattern, Mesh, Triangle};

        /// A box from `lo` to `hi`, wound outward.
        fn cuboid(lo: Vec3, hi: Vec3) -> Mesh {
            let c = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
            let (a, b) = (lo, hi);
            let v = [
                c(a.x, a.y, a.z),
                c(b.x, a.y, a.z),
                c(b.x, b.y, a.z),
                c(a.x, b.y, a.z),
                c(a.x, a.y, b.z),
                c(b.x, a.y, b.z),
                c(b.x, b.y, b.z),
                c(a.x, b.y, b.z),
            ];
            #[rustfmt::skip]
            let faces = [
                [0, 2, 1], [0, 3, 2], // bottom
                [4, 5, 6], [4, 6, 7], // top
                [0, 1, 5], [0, 5, 4], // -Y
                [2, 3, 7], [2, 7, 6], // +Y
                [1, 2, 6], [1, 6, 5], // +X
                [0, 4, 7], [0, 7, 3], // -X
            ];
            Mesh::new(
                faces
                    .iter()
                    .map(|f| Triangle::new(v[f[0]], v[f[1]], v[f[2]]))
                    .collect(),
            )
        }

        // 50 µm pixels, 35 µm layers — a real Saturn-class pitch. The two must stay *incommensurate*:
        // at 50/50 the cuboid's 45° diagonal lands on a pixel row every single layer, which turns a
        // measure-zero rasterizer degeneracy into a systematic one and buries the signal under 27
        // one-pixel artifact rows that infill has no part in.
        let p = SliceParams {
            resolution: Resolution::new(240, 240),
            pixel_size_um: (100.0, 100.0),
            layer_height_um: 70,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
        };

        // Axis-aligned (rods exactly horizontal — the flat-overhang worst case) and tilted (each rod
        // a shallow migrating beam, which is what a rotated model actually prints).
        for rot_deg in [[0.0f32; 3], [18.0, 27.0, 0.0]] {
            let rot = rot_deg.map(f32::to_radians);
            let count = |infill: Option<Infill>, drilled: bool| {
                let mut pm = oni_geo::place_on_plate(
                    cuboid(Vec3::ZERO, Vec3::splat(20.0)),
                    Vec3::ONE,
                    rot,
                    Vec3::new(12.0, 12.0, 0.0),
                );
                pm.hollow_shell = Some(cuboid(Vec3::splat(2.0), Vec3::splat(18.0)).into());
                pm.infill = infill;
                if drilled {
                    // Up from the underside, ending halfway along the struts it meets.
                    pm.drain_holes.push(DrainHole {
                        a: Vec3::new(11.0, 12.0, -0.5),
                        b: Vec3::new(12.0, 12.0, 11.0),
                        radius_mm: 1.5,
                    });
                }
                let layers = (pm.world_aabb().unwrap().max.z / 0.07).ceil() as u32 + 1;
                let slicer = MultiSlicer::new(&[pm]);
                let mut s = IslandScanner::new(&p, IslandParams::default());
                for k in 0..layers {
                    if let Ok(l) = slicer.slice_layer(k, &p) {
                        s.push(&l);
                    }
                }
                s.finish().total()
            };

            for drilled in [false, true] {
                let bare = count(None, drilled);
                let filled = count(
                    Some(Infill {
                        pattern: InfillPattern::Cubic,
                        cell_mm: 5.0,
                        strut_mm: 1.0,
                    }),
                    drilled,
                );
                assert!(
                    filled <= bare,
                    "infill detached at rotation {rot_deg:?}, drilled {drilled}: \
                     {bare} island(s) hollow → {filled} infilled"
                );
            }
        }
    }
}
