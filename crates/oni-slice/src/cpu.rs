// SPDX-License-Identifier: AGPL-3.0-or-later
//! CPU reference slicer: active-edge-table scanline fill with analytic X coverage and
//! supersampled-Y anti-aliasing. This is the correctness oracle the future GPU backend is
//! validated against.

use crate::bitmap::LayerBitmap;
use crate::slicer::{SliceError, SliceParams, SlicedLayer, Slicer};
use crate::timings::SliceTimings;
use glam::{Vec2, Vec3};
use oni_geo::{intersect_triangle_z, PositionedModel};
use oni_types::AntiAlias;
use std::sync::Arc;
use std::time::Instant;

/// One non-horizontal edge of a cross-section, in pixel space, stored bottom-to-top.
struct Edge {
    y_lo: f32,
    y_hi: f32,
    x_lo: f32,
    dxdy: f32,
    /// What crossing this edge does to the scanline's state: see [`Crossing::step`].
    step: i8,
}

impl Edge {
    /// `a → b` is the segment as [`intersect_triangle_z`] oriented it (by the face's winding), so
    /// whether it runs up or down the image says whether a scanline enters or leaves the surface
    /// here. `carve` marks an edge of the hollow shell, `parity` one of a surface filled even-odd.
    fn new(a: Vec2, b: Vec2, carve: bool, parity: bool) -> Option<Edge> {
        let (lo, hi) = if a.y <= b.y { (a, b) } else { (b, a) };
        let dy = hi.y - lo.y;
        if dy.abs() < 1e-9 {
            return None; // horizontal: contributes nothing to scanline crossings
        }
        let step = if carve {
            Crossing::CARVE
        } else if parity {
            Crossing::PARITY
        } else if a.y <= b.y {
            1
        } else {
            -1
        };
        Some(Edge {
            y_lo: lo.y,
            y_hi: hi.y,
            x_lo: lo.x,
            dxdy: (hi.x - lo.x) / dy,
            step,
        })
    }
}

/// How many times an unbalanced scanline is re-sampled slightly higher before it is filled as
/// found. One nudge clears a vertex; the second covers two vertices stacked within the first.
const SCAN_RETRIES: u32 = 2;

/// Where a scanline crosses one edge.
#[derive(Clone, Copy)]
struct Crossing {
    x: f32,
    /// `+1` / `-1`: a body edge, signed by the direction the surface runs (the winding-number
    /// contribution). [`Crossing::CARVE`]: an edge of the hollow shell, which toggles "inside the
    /// cavity" instead. [`Crossing::PARITY`]: an edge of a surface filled even-odd, which toggles
    /// "inside by parity".
    step: i8,
}

impl Crossing {
    const CARVE: i8 = 0;
    const PARITY: i8 = 2;
}

/// Which of a group's surfaces are filled by parity (even-odd) rather than winding number.
enum Parity {
    /// Every surface by winding number.
    None,
    /// Every surface by parity: support solids, which are our own clean, non-overlapping
    /// manifolds, so the orientation-free rule is exact for them.
    All,
    /// Per shell of the model, by height: a shell is filled by parity on the layers that cross
    /// one of its faces whose orientation disagrees with the rest (see
    /// [`oni_geo::WindingFaults`]), by winding number elsewhere. The hollow shell, after the
    /// body triangles, is never in it.
    Layers {
        /// Shell of every body triangle.
        shell: Vec<u32>,
        /// Per shell, the merged world-Z ranges of its suspect faces (inclusive).
        ranges: Vec<Vec<(f32, f32)>>,
    },
}

impl Parity {
    /// For the model's own mesh: suspect faces' heights are taken from `body`, its world-space
    /// triangles.
    fn for_body(faults: Option<&oni_geo::WindingFaults>, body: &[[Vec3; 3]]) -> Self {
        let Some(f) = faults else {
            return Parity::None;
        };
        if f.everywhere {
            return Parity::All;
        }
        let shells = f.shell.iter().map(|&s| s as usize + 1).max().unwrap_or(0);
        let mut ranges: Vec<Vec<(f32, f32)>> = vec![Vec::new(); shells];
        for &i in &f.suspect {
            let t = &body[i as usize];
            let lo = t[0].z.min(t[1].z).min(t[2].z);
            let hi = t[0].z.max(t[1].z).max(t[2].z);
            ranges[f.shell[i as usize] as usize].push((lo, hi));
        }
        for r in &mut ranges {
            r.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut merged: Vec<(f32, f32)> = Vec::with_capacity(r.len());
            for &(lo, hi) in r.iter() {
                match merged.last_mut() {
                    Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
                    _ => merged.push((lo, hi)),
                }
            }
            *r = merged;
        }
        Parity::Layers {
            shell: f.shell.clone(),
            ranges,
        }
    }

    /// Which shells are on parity at `plane_z`; empty unless [`Parity::Layers`].
    fn shells_at(&self, plane_z: f32, out: &mut Vec<bool>) {
        out.clear();
        if let Parity::Layers { ranges, .. } = self {
            out.extend(
                ranges
                    .iter()
                    .map(|r| r.iter().any(|&(lo, hi)| lo <= plane_z && plane_z <= hi)),
            );
        }
    }

    /// Whether body triangle `ti` is filled by parity, given [`Self::shells_at`] for this layer.
    fn of(&self, ti: usize, hot: &[bool]) -> bool {
        match self {
            Parity::None => false,
            Parity::All => true,
            Parity::Layers { shell, .. } => shell
                .get(ti)
                .is_some_and(|&s| hot.get(s as usize).copied().unwrap_or(false)),
        }
    }
}

/// One fill region: a set of world-space triangles with its Z extent (for per-layer culling).
///
/// Region 0 is the model: its own mesh, filled as `parity` says, with the hollow shell (triangles from
/// `carve_from` on) cut back out of it. Each realized support solid is a further region. Regions
/// are **ORed** together, so anything that overlaps across regions unions.
///
/// Within the model, what unions depends on the rule (see [`PositionedModel::body_winding_faults`]):
/// by winding number, shells that overlap or nest inside one mesh stay solid; even-odd, the
/// fallback on the layers where a shell's faces disagree about which side is outside, cancels
/// them. The two are tracked side by side and unioned, so a clean shell on a broken one still
/// prints solid.
///
/// The shell is cut out by its **own** parity, whatever the body's rule and independent of the
/// body's winding number. Adding its winding to the body's would leave the cavity filled wherever
/// two body shells overlap (2 - 1 is still non-zero), and parity does not care which way the
/// shell happens to be wound.
struct TriGroup {
    tris: Vec<[Vec3; 3]>,
    /// Index of the first hollow-shell triangle; `tris.len()` when there is no shell.
    carve_from: usize,
    parity: Parity,
    z_min: f32,
    z_max: f32,
}

impl TriGroup {
    /// `None` when there is nothing to fill.
    fn new(tris: Vec<[Vec3; 3]>, carve_from: usize, parity: Parity) -> Option<Self> {
        if tris.is_empty() {
            return None;
        }
        let (mut z_min, mut z_max) = (f32::INFINITY, f32::NEG_INFINITY);
        for t in &tris {
            for v in t {
                z_min = z_min.min(v.z);
                z_max = z_max.max(v.z);
            }
        }
        Some(Self {
            tris,
            carve_from,
            parity,
            z_min,
            z_max,
        })
    }
}

/// CPU slicer holding world-space triangle groups baked once from a [`PositionedModel`].
pub struct CpuSlicer {
    groups: Vec<TriGroup>,
    /// The hollow shell on its own, plus the lattice to put inside it — present only when the model
    /// has both. Group 0 already composites shell-carves-model into the printed wall; this is the
    /// *cavity* that carving leaves behind, which is the region the lattice is allowed to fill.
    cavity: Option<(TriGroup, oni_geo::InfillField, glam::Mat4)>,
    z_min: f32,
    z_max: f32,
    /// Phase timers (shared across a [`MultiSlicer`](crate::MultiSlicer)'s sub-slicers). A measurement
    /// aid only; defaults to a private accumulator for standalone use.
    pub(crate) timings: Arc<SliceTimings>,
}

impl CpuSlicer {
    pub fn new(model: &PositionedModel) -> Self {
        // The model: its own mesh, then the hollow shell that is cut back out of it.
        let mut body = model.outer_world_triangles();
        let carve_from = body.len();
        body.extend(model.shell_world_triangles());
        let parity = Parity::for_body(model.body_winding_faults(), &body[..carve_from]);
        let mut groups: Vec<TriGroup> = TriGroup::new(body, carve_from, parity)
            .into_iter()
            .collect();
        groups.extend(
            model
                .support_solid_triangles()
                .into_iter()
                .filter_map(|tris| {
                    let n = tris.len();
                    TriGroup::new(tris, n, Parity::All)
                }),
        );
        let (mut z_min, mut z_max) = (0.0, 0.0);
        if !groups.is_empty() {
            z_min = groups.iter().map(|g| g.z_min).fold(f32::INFINITY, f32::min);
            z_max = groups
                .iter()
                .map(|g| g.z_max)
                .fold(f32::NEG_INFINITY, f32::max);
        }
        // Bake the shell separately when there's a lattice to put in it. The inverse transform comes
        // along because the lattice is evaluated in the model's **own** frame — otherwise moving or
        // rotating the object would slide the infill through it.
        let cavity = match (model.infill, model.hollow_shell.as_ref()) {
            (Some(infill), Some(shell)) if !shell.is_empty() => {
                let tris = model.shell_world_triangles();
                let n = tris.len();
                // Struts a drain hole cuts are left out whole, or their upper halves would hang in
                // the air. The holes themselves are erased later, from the whole plate.
                let field = oni_geo::InfillField::new(infill, &model.transform, &model.drain_holes);
                TriGroup::new(tris, n, Parity::All).map(|g| (g, field, model.transform.inverse()))
            }
            _ => None,
        };
        Self {
            groups,
            cavity,
            z_min,
            z_max,
            timings: Arc::new(SliceTimings::default()),
        }
    }

    /// Number of world-space triangles this slicer scans per layer (incl. supports + hollow shell).
    pub fn triangle_count(&self) -> usize {
        self.groups.iter().map(|g| g.tris.len()).sum()
    }

    /// Rasterize this model's cross-section at `plane_z` and **OR** it into `bmp` (pixel max), in
    /// world orientation: no mirror is applied. `bmp` must be `params.resolution` in size.
    ///
    /// Compositing into a caller-owned bitmap is what lets [`MultiSlicer`](crate::MultiSlicer)
    /// union several objects into one frame (rather than allocating a full panel per object and
    /// OR-ing them together), and leaving the mirror to the caller keeps every world-space pass
    /// that follows (drain holes, compensation) in the frame its coordinates are in.
    pub(crate) fn rasterize_into(&self, plane_z: f32, params: &SliceParams, bmp: &mut LayerBitmap) {
        let w = params.resolution.x as usize;
        let h = params.resolution.y as usize;
        debug_assert_eq!((bmp.width as usize, bmp.height as usize), (w, h));
        if w == 0 || h == 0 {
            return;
        }
        let f = params.antialias.factor().max(1) as usize;
        let inv_f = 1.0 / f as f32;
        let grayscale = matches!(params.antialias, AntiAlias::Grayscale { .. });

        // Buffers reused across groups (a supported model can have many small solid groups).
        let mut edges: Vec<Edge> = Vec::new();
        let mut active: Vec<usize> = Vec::new();
        let mut xs: Vec<Crossing> = Vec::new();
        let mut cov = vec![0f32; w];
        let mut hot: Vec<bool> = Vec::new();

        // Each group is an independent fill region, ORed into the layer (pixel max — the same
        // composite `MultiSlicer` uses across objects). That's what makes overlapping support
        // solids union into solid material; a single even-odd pass over everything would XOR the
        // overlaps into hollow voids.
        // The cavity is filled as one more group, but gated: only pixels the lattice claims get
        // written, so the shell's interior contributes struts instead of solid material. Gating at
        // write time is what keeps this allocation-free — a full-resolution cavity mask would be
        // 59 MB per layer on a 12K panel.
        let cavity_pass = self
            .cavity
            .as_ref()
            .map(|(g, infill, inv)| (g, infill, inv));
        for (group, gate) in self
            .groups
            .iter()
            .map(|g| (g, None))
            .chain(cavity_pass.map(|(g, infill, inv)| (g, Some((infill, inv)))))
        {
            if plane_z < group.z_min || plane_z > group.z_max {
                continue; // group not present on this layer
            }

            // --- Phase 1: triangle scan — build cross-section edges in pixel space. ---
            let t_scan = Instant::now();
            group.parity.shells_at(plane_z, &mut hot);
            edges.clear();
            // Pixel bbox of the cross-section, so we only zero/scan the content region (the plate
            // is mostly empty). Tracked from every segment endpoint, so it conservatively covers
            // the fill.
            let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
            let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
            for (ti, tri) in group.tris.iter().enumerate() {
                let zmin = tri[0].z.min(tri[1].z).min(tri[2].z);
                let zmax = tri[0].z.max(tri[1].z).max(tri[2].z);
                if plane_z < zmin || plane_z > zmax {
                    continue;
                }
                if let Some(seg) = intersect_triangle_z(tri, plane_z) {
                    let a = params.world_to_pixel(seg.a);
                    let b = params.world_to_pixel(seg.b);
                    min_x = min_x.min(a.x).min(b.x);
                    max_x = max_x.max(a.x).max(b.x);
                    min_y = min_y.min(a.y).min(b.y);
                    max_y = max_y.max(a.y).max(b.y);
                    let carve = ti >= group.carve_from;
                    if let Some(e) = Edge::new(a, b, carve, !carve && group.parity.of(ti, &hot)) {
                        edges.push(e);
                    }
                }
            }
            self.timings
                .add_tri_scan(t_scan.elapsed().as_nanos() as u64);
            if edges.is_empty() {
                continue;
            }
            // `total_cmp`, not `partial_cmp().unwrap_or(Equal)`: the latter is not a total order once
            // a NaN is present, and the std sort may panic on an inconsistent comparator.
            edges.sort_by(|a, b| a.y_lo.total_cmp(&b.y_lo));

            // Clamp the content bbox to the grid: only rows [py0,py1) / columns [px0,px1) can be lit.
            let px0 = (min_x.floor().max(0.0) as usize).min(w);
            let px1 = ((max_x.ceil().max(0.0) as usize) + 1).min(w);
            let py0 = (min_y.floor().max(0.0) as usize).min(h);
            let py1 = ((max_y.ceil().max(0.0) as usize) + 1).min(h);

            // --- Phase 2: rasterize — active-edge-table scanline fill, ORed into the bitmap. ---
            let t_raster = Instant::now();
            active.clear();
            let mut next = 0usize;

            for row in py0..py1 {
                for c in &mut cov[px0..px1] {
                    *c = 0.0;
                }
                for k in 0..f {
                    let mut scan_y = row as f32 + (k as f32 + 0.5) * inv_f;
                    // A closed surface is entered as often as it is left, so a scanline whose
                    // crossings do not balance has lost one: it passes through a contour vertex
                    // that two triangles computed a rounding step apart, in the sliver where one
                    // edge has ended and the next has not begun. Filling it unbalanced drops the
                    // row or fills the space between parts. Sample a hair higher instead, clear
                    // of the vertex. The nudge is far below a sub-scanline, so the edge list
                    // still advances monotonically; a surface that is really open stays
                    // unbalanced and is filled as found after the retries.
                    let nudge = (scan_y.abs() * 16.0 * f32::EPSILON).max(1e-3);
                    for attempt in 0..=SCAN_RETRIES {
                        // Activate edges that have started (sorted by y_lo, scan_y only grows).
                        while next < edges.len() && edges[next].y_lo <= scan_y {
                            active.push(next);
                            next += 1;
                        }
                        // Retire edges fully below the scanline.
                        active.retain(|&e| edges[e].y_hi > scan_y);
                        let (mut wind, mut carves, mut flips) = (0i32, 0u32, 0u32);
                        for &e in &active {
                            match edges[e].step {
                                Crossing::CARVE => carves += 1,
                                Crossing::PARITY => flips += 1,
                                s => wind += s as i32,
                            }
                        }
                        let balanced = carves % 2 == 0 && flips % 2 == 0 && wind == 0;
                        if balanced || attempt == SCAN_RETRIES {
                            break;
                        }
                        scan_y += nudge;
                    }
                    if active.is_empty() {
                        continue;
                    }
                    xs.clear();
                    for &e in &active {
                        let ed = &edges[e];
                        xs.push(Crossing {
                            x: ed.x_lo + (scan_y - ed.y_lo) * ed.dxdy,
                            step: ed.step,
                        });
                    }
                    xs.sort_by(|a, b| a.x.total_cmp(&b.x));
                    // Walk the crossings left to right, tracking the winding number of the shells
                    // filled by it, the parity of those filled even-odd, and whether we are
                    // inside the hollow shell; emit a span for each stretch that is body (either
                    // rule) and not cavity.
                    // Nothing is filled past the last crossing, so an open or damaged surface
                    // can at worst mis-fill between two of its own edges, never across the plate.
                    let (mut winding, mut in_parity, mut in_cavity, mut solid) =
                        (0i32, false, false, false);
                    let mut span_start = 0.0f32;
                    for c in &xs {
                        match c.step {
                            Crossing::CARVE => in_cavity = !in_cavity,
                            Crossing::PARITY => in_parity = !in_parity,
                            s => winding += s as i32,
                        }
                        let now = (winding != 0 || in_parity) && !in_cavity;
                        if now && !solid {
                            span_start = c.x;
                        } else if solid && !now {
                            add_span_coverage(&mut cov, span_start, c.x, inv_f, w);
                        }
                        solid = now;
                    }
                }

                let base = row * w;
                let out = &mut bmp.pixels[base + px0..base + px1];
                match gate {
                    // The cavity: keep only what the lattice fills. Walked incrementally — the
                    // world position steps by one pixel pitch, so the model-local position steps by
                    // a constant vector, and a per-pixel matrix multiply becomes three adds.
                    Some((infill, inv)) => {
                        let (mx, my) = params.pixel_mm();
                        let world0 = Vec3::new(
                            params.plate_origin_mm.x + (px0 as f32 + 0.5) * mx,
                            params.plate_origin_mm.y + (row as f32 + 0.5) * my,
                            plane_z,
                        );
                        let mut p = inv.transform_point3(world0);
                        let step = inv.transform_vector3(Vec3::new(mx, 0.0, 0.0));
                        for (dst, &c) in out.iter_mut().zip(&cov[px0..px1]) {
                            // Binary inside the shell: infill is interior, so its edges gain
                            // nothing from anti-aliasing.
                            if c >= 0.5 && infill.is_solid(p) {
                                *dst = 255;
                            }
                            p += step;
                        }
                    }
                    None if grayscale => {
                        for (dst, &c) in out.iter_mut().zip(&cov[px0..px1]) {
                            *dst = (*dst).max((c.clamp(0.0, 1.0) * 255.0).round() as u8);
                        }
                    }
                    None => {
                        for (dst, &c) in out.iter_mut().zip(&cov[px0..px1]) {
                            if c >= 0.5 {
                                *dst = 255;
                            }
                        }
                    }
                }
            }
            self.timings
                .add_raster(t_raster.elapsed().as_nanos() as u64);
        }
    }
}

/// Accumulate the fractional horizontal coverage of span `[xa, xb)` into `cov`, weighted by
/// `weight` (= 1/subsamples). Handles partially covered boundary pixels analytically.
fn add_span_coverage(cov: &mut [f32], xa: f32, xb: f32, weight: f32, w: usize) {
    let (mut xa, mut xb) = if xa <= xb { (xa, xb) } else { (xb, xa) };
    xa = xa.max(0.0);
    xb = xb.min(w as f32);
    if xb <= xa {
        return;
    }
    let c0 = xa.floor() as usize;
    let c1 = ((xb.ceil() as i64 - 1).max(0) as usize).min(w - 1);
    for (i, cv) in cov[c0..=c1].iter_mut().enumerate() {
        let c = (c0 + i) as f32;
        let left = xa.max(c);
        let right = xb.min(c + 1.0);
        let frac = right - left;
        if frac > 0.0 {
            *cv += frac * weight;
        }
    }
}

impl Slicer for CpuSlicer {
    fn z_extent_mm(&self) -> (f32, f32) {
        (self.z_min, self.z_max)
    }

    fn slice_layer(&self, z_index: u32, params: &SliceParams) -> Result<SlicedLayer, SliceError> {
        if params.layer_height_um == 0 {
            return Err(SliceError::InvalidParams("layer height is zero".into()));
        }
        let plane_z = params.plane_z_mm(z_index);
        let mut bitmap = LayerBitmap::new(params.resolution.x, params.resolution.y);
        self.rasterize_into(plane_z, params, &mut bitmap);
        // Mirror once, after every group has composited.
        bitmap.mirror(params.mirror);
        let z_um = z_index
            .saturating_add(1)
            .saturating_mul(params.layer_height_um);
        Ok(SlicedLayer {
            index: z_index,
            z_um,
            bitmap,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::{Mesh, Triangle};
    use oni_types::{AntiAlias, Mirror, Resolution};

    /// An axis-aligned box from (0,0,0) to (size) as 12 triangles.
    fn box_mesh(sx: f32, sy: f32, sz: f32) -> Mesh {
        let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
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
        t.extend(quad(0, 3, 2, 1)); // bottom
        t.extend(quad(4, 5, 6, 7)); // top
        t.extend(quad(0, 1, 5, 4)); // front
        t.extend(quad(2, 3, 7, 6)); // back
        t.extend(quad(1, 2, 6, 5)); // right
        t.extend(quad(0, 4, 7, 3)); // left
        Mesh::new(t)
    }

    fn params(res: u32, pitch_um: f32) -> SliceParams {
        SliceParams {
            xy_compensation_mm: [0.0, 0.0],
            resolution: Resolution::new(res, res),
            pixel_size_um: (pitch_um, pitch_um),
            layer_height_um: 100,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
        }
    }

    /// A flat face lying exactly on a layer's middle breaks the tie Lychee's way: a face where
    /// material ends is still cured on that layer, a face where material starts waits for the next.
    #[test]
    fn faces_on_the_cutting_height_break_ties_like_lychee() {
        let p = params(40, 100.0); // 0.1 mm layers: layer 2 is cut at its middle, 0.25 mm
        let lit = |m: &PositionedModel, layer: u32| {
            CpuSlicer::new(m)
                .slice_layer(layer, &p)
                .unwrap()
                .bitmap
                .pixels
                .iter()
                .any(|&v| v > 0)
        };
        // Ends exactly at 0.25 mm: layer 2 still cures it.
        let ends = PositionedModel::new(box_mesh(2.0, 2.0, 0.25));
        assert!(lit(&ends, 2));
        assert!(!lit(&ends, 3));
        // Starts exactly at 0.25 mm: layer 2 stays empty, layer 3 cures it.
        let mut raised = box_mesh(2.0, 2.0, 1.0);
        for t in &mut raised.triangles {
            for v in &mut t.vertices {
                v.z += 0.25;
            }
        }
        let starts = PositionedModel::new(raised);
        assert!(!lit(&starts, 2));
        assert!(lit(&starts, 3));
    }

    /// The lattice must actually add material inside the cavity — and only inside it.
    ///
    /// Sliced mid-cavity, a hollow box is a ring of wall around empty space. Turning on infill has to
    /// put struts in that space, and has to leave the wall and the outside untouched. A gate that
    /// silently did nothing would pass the drainage test in `trap.rs` for the wrong reason, so this
    /// pins the other half.
    #[test]
    fn infill_fills_the_cavity_and_only_the_cavity() {
        let p = params(200, 100.0); // 0.1 mm pixels over 20 mm
        let mut pm = PositionedModel::new(box_mesh(20.0, 20.0, 20.0));
        let mut shell = box_mesh(16.0, 16.0, 16.0);
        for t in &mut shell.triangles {
            for v in &mut t.vertices {
                *v += Vec3::splat(2.0);
            }
        }
        pm.hollow_shell = Some(shell.into());

        let lit = |m: &PositionedModel| {
            CpuSlicer::new(m)
                .slice_layer(100, &p) // z ≈ 10.05 mm, mid-cavity
                .unwrap()
                .bitmap
                .pixels
                .iter()
                .filter(|&&v| v > 0)
                .count()
        };

        let hollow = lit(&pm);
        pm.infill = Some(oni_geo::Infill {
            pattern: oni_geo::InfillPattern::Cubic,
            cell_mm: 4.0,
            strut_mm: 1.2,
        });
        let filled = lit(&pm);

        assert!(
            filled > hollow,
            "infill added nothing: {hollow} → {filled} lit pixels"
        );
        // A sparse lattice is a long way from refilling the cavity — the whole point is stiffening
        // without paying the resin and peel-force cost of a solid part.
        let solid = 200 * 200;
        assert!(
            filled < hollow + (solid - hollow) / 2,
            "lattice filled over half the cavity ({hollow} → {filled}) — that's not sparse"
        );
    }

    #[test]
    fn slices_a_solid_box() {
        // 10x10x2mm box, 100um pitch -> 100x100 px grid, box spans 0..10mm == 0..100px.
        let model = PositionedModel::new(box_mesh(10.0, 10.0, 2.0));
        let slicer = CpuSlicer::new(&model);
        let p = params(100, 100.0);
        let layer = slicer.slice_layer(5, &p).unwrap();
        // A 10mm square at 100um pitch fills ~100x100 px. Expect a large lit area.
        let lit = layer.bitmap.lit_pixels();
        assert!(lit > 9000, "expected near-full layer, got {lit} lit pixels");
        // Corners just inside the box should be lit; a pixel well outside should be dark.
        assert_eq!(layer.bitmap.get(50, 50), 255);
    }

    #[test]
    fn z_extent_matches_box() {
        let model = PositionedModel::new(box_mesh(5.0, 5.0, 3.0));
        let slicer = CpuSlicer::new(&model);
        let (zmin, zmax) = slicer.z_extent_mm();
        assert!((zmin - 0.0).abs() < 1e-4 && (zmax - 3.0).abs() < 1e-4);
    }

    #[test]
    fn empty_above_model() {
        let model = PositionedModel::new(box_mesh(5.0, 5.0, 1.0));
        let slicer = CpuSlicer::new(&model);
        let p = params(60, 100.0);
        // Layer index 50 -> z ~5mm, above the 1mm box: blank.
        let layer = slicer.slice_layer(50, &p).unwrap();
        assert!(layer.bitmap.is_blank());
    }

    /// `m` moved by `(x, y, z)`.
    fn moved(m: &Mesh, x: f32, y: f32, z: f32) -> Mesh {
        m.transformed(&oni_geo::Mat4::from_translation(Vec3::new(x, y, z)))
    }

    /// Several meshes concatenated into one triangle soup, as a single STL would hold them.
    fn soup(parts: &[Mesh]) -> Mesh {
        Mesh::new(
            parts
                .iter()
                .flat_map(|m| m.triangles.iter().copied())
                .collect(),
        )
    }

    /// `m` with every face reversed.
    fn inside_out(m: &Mesh) -> Mesh {
        Mesh::new(
            m.triangles
                .iter()
                .map(|t| Triangle::new(t.vertices[0], t.vertices[2], t.vertices[1]))
                .collect(),
        )
    }

    /// Lit pixels and the middle row of layer `z_index`, at 0.1 mm pixels on a 30 x 20 mm plate.
    fn mid_row(mesh: Mesh, z_index: u32) -> (usize, Vec<u8>) {
        let p = SliceParams {
            resolution: Resolution::new(300, 200),
            ..params(1, 100.0)
        };
        let layer = CpuSlicer::new(&PositionedModel::new(mesh))
            .slice_layer(z_index, &p)
            .unwrap();
        let row = (0..300).map(|x| layer.bitmap.get(x, 100)).collect();
        (layer.bitmap.lit_pixels(), row)
    }

    /// The bug this rule exists for: two shells of one mesh that overlap must print as their
    /// union. Kitbashed models and pre-supported files are full of these, and an even-odd fill
    /// printed every overlap as a void.
    #[test]
    fn overlapping_shells_in_one_mesh_union() {
        let cube = box_mesh(10.0, 10.0, 10.0);
        let mesh = soup(&[moved(&cube, 5.0, 5.0, 0.0), moved(&cube, 10.0, 5.0, 0.0)]);
        assert!(mesh.is_consistently_wound());
        let (lit, row) = mid_row(mesh, 50);
        assert_eq!(row[75], 255, "first cube alone");
        assert_eq!(row[125], 255, "the overlap must stay solid");
        assert_eq!(row[175], 255, "second cube alone");
        assert_eq!(row[25], 0, "left of both");
        assert_eq!(row[225], 0, "right of both");
        assert_eq!(lit, 150 * 100, "exactly the union's footprint");
    }

    /// A solid sitting wholly inside another (an eyeball in a head) is still solid, and so is a
    /// shell that appears twice.
    #[test]
    fn nested_and_duplicated_shells_stay_solid() {
        let outer = moved(&box_mesh(10.0, 10.0, 10.0), 5.0, 5.0, 0.0);
        let inner = moved(&box_mesh(4.0, 4.0, 4.0), 8.0, 8.0, 3.0);
        let (lit, row) = mid_row(soup(&[outer.clone(), inner]), 50);
        assert_eq!(row[100], 255, "inside the nested solid");
        assert_eq!(lit, 100 * 100);

        let (lit, _) = mid_row(soup(&[outer.clone(), outer]), 50);
        assert_eq!(lit, 100 * 100, "a doubled shell must not cancel itself");
    }

    /// A cavity modeled into the mesh, with its walls facing into the void as a correct export
    /// has them, stays empty: the winding numbers cancel there.
    #[test]
    fn a_modelled_cavity_stays_empty() {
        let outer = moved(&box_mesh(10.0, 10.0, 10.0), 5.0, 5.0, 0.0);
        let void = inside_out(&moved(&box_mesh(4.0, 4.0, 4.0), 8.0, 8.0, 3.0));
        let mesh = soup(&[outer, void]);
        assert!(mesh.is_consistently_wound());
        let (lit, row) = mid_row(mesh, 50);
        assert_eq!(row[100], 0, "the cavity");
        assert_eq!(row[60], 255, "the wall");
        assert_eq!(lit, 100 * 100 - 40 * 40);
    }

    /// A mesh exported entirely inside out has winding -1 everywhere inside: still solid.
    #[test]
    fn an_inside_out_mesh_still_fills() {
        let mesh = inside_out(&moved(&box_mesh(10.0, 10.0, 10.0), 5.0, 5.0, 0.0));
        assert!(mesh.is_consistently_wound());
        assert_eq!(mid_row(mesh, 50).0, 100 * 100);
    }

    /// The hollow shell carves its cavity out of the body even where the body's winding number is
    /// 2. Summing the shell's winding into the body's would leave 2 - 1 = 1 there: a "hollowed"
    /// model printed solid exactly where its parts overlap.
    #[test]
    fn the_hollow_shell_carves_through_overlapping_body_shells() {
        let cube = box_mesh(10.0, 10.0, 10.0);
        let body = soup(&[moved(&cube, 5.0, 5.0, 0.0), moved(&cube, 10.0, 5.0, 0.0)]);
        // A cavity spanning x 7..18: it runs through the single, the doubled and the single part.
        let shell = moved(&box_mesh(11.0, 6.0, 6.0), 7.0, 7.0, 2.0);
        let p = SliceParams {
            resolution: Resolution::new(300, 200),
            ..params(1, 100.0)
        };
        // Whichever way the shell is wound, and whichever rule the body gets.
        for shell in [shell.clone(), inside_out(&shell)] {
            let mut pm = PositionedModel::new(body.clone());
            pm.hollow_shell = Some(shell.into());
            let layer = CpuSlicer::new(&pm).slice_layer(50, &p).unwrap();
            for x in [80, 125, 170] {
                assert_eq!(layer.bitmap.get(x, 100), 0, "cavity at x = {x}");
            }
            assert_eq!(layer.bitmap.get(60, 100), 255, "wall");
            assert_eq!(layer.bitmap.lit_pixels(), 150 * 100 - 110 * 60);
        }
    }

    /// `mesh` with both triangles of the face whose corners all satisfy `on_face` reversed.
    fn flip_face(mesh: &Mesh, on_face: impl Fn(Vec3) -> bool) -> Mesh {
        let mut tris = mesh.triangles.clone();
        let mut n = 0;
        for t in &mut tris {
            if t.vertices.iter().all(|&v| on_face(v)) {
                let v = t.vertices;
                *t = Triangle::new(v[0], v[2], v[1]);
                n += 1;
            }
        }
        assert_eq!(n, 2, "one box face is two triangles");
        Mesh::new(tris)
    }

    /// A shell with a flipped face has no trustworthy winding number: counted by sign, the row
    /// through the flipped face leaves the first box at +2 and bridges the gap to the second.
    /// That shell, and only that shell, is filled even-odd instead.
    #[test]
    fn a_shell_with_a_flipped_face_falls_back_to_even_odd() {
        // The first box's +X face (the one facing the second box) is reversed.
        let a = flip_face(&moved(&box_mesh(4.0, 10.0, 10.0), 5.0, 5.0, 0.0), |v| {
            v.x > 8.9
        });
        let b = moved(&box_mesh(4.0, 10.0, 10.0), 15.0, 5.0, 0.0);
        let mesh = soup(&[a, b]);
        assert!(!mesh.is_consistently_wound());
        let p = SliceParams {
            resolution: Resolution::new(300, 200),
            ..params(1, 100.0)
        };
        let pm = PositionedModel::new(mesh);
        let faults = pm.body_winding_faults().expect("a flipped face");
        assert_eq!(
            faults.suspect,
            [8, 9],
            "the flipped face, not its neighbors"
        );
        assert_ne!(faults.shell[0], faults.shell[12], "two shells");
        assert!(!faults.everywhere);
        let layer = CpuSlicer::new(&pm).slice_layer(50, &p).unwrap();
        assert_eq!(layer.bitmap.get(70, 100), 255, "first box");
        assert_eq!(layer.bitmap.get(170, 100), 255, "second box");
        for y in 0..200 {
            assert_eq!(layer.bitmap.get(120, y), 0, "gap bridged on row {y}");
        }
        assert_eq!(layer.bitmap.lit_pixels(), 2 * 40 * 100);
    }

    /// The V3 Cones of Calibration bug: raised letters (clean shells) overlap a base whose own
    /// surface has a flipped face somewhere else. Deciding the rule for the whole mesh put the
    /// letters on parity too, and every overlap with the base cancelled into a sealed pocket.
    #[test]
    fn a_clean_shell_overlapping_a_broken_one_stays_solid() {
        // Base x 5..15, with its far (-Y) face flipped; a letter x 12..18 sunk into its side.
        let base = flip_face(&moved(&box_mesh(10.0, 10.0, 10.0), 5.0, 5.0, 0.0), |v| {
            v.y < 5.1
        });
        let letter = moved(&box_mesh(6.0, 4.0, 10.0), 12.0, 8.0, 0.0);
        let mesh = soup(&[base, letter]);
        // Mirrored (every shell's volume changes sign), the letter is still not a cavity.
        let mirror = glam::Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
        let mirrored = Mesh::new(mesh.transformed(&mirror).triangles);
        for m in [&mesh, &mirrored] {
            let faults = m.winding_faults().expect("a flipped face");
            assert!(!faults.everywhere, "the letter is not a cavity");
            assert!(
                faults.suspect.iter().all(|&i| i < 12),
                "the base's face only"
            );
        }
        let (lit, row) = mid_row(mesh, 50);
        assert_eq!(row[100], 255, "base alone");
        assert_eq!(row[135], 255, "the overlap must stay solid");
        assert_eq!(row[165], 255, "letter alone");
        assert_eq!(lit, 100 * 100 + 30 * 40, "exactly the union's footprint");
    }

    /// What the cones actually had: the base's only flipped faces sit high up, far from the
    /// letters. A flipped face breaks the winding count only on layers crossing it, so every
    /// other layer keeps the union, inside the broken shell too.
    #[test]
    fn a_flipped_face_only_costs_the_layers_it_crosses() {
        // Base x 5..15 with its top (z = 10) flipped; a letter x 12..18 sunk into its side.
        let base = flip_face(&moved(&box_mesh(10.0, 10.0, 10.0), 5.0, 5.0, 0.0), |v| {
            v.z > 9.9
        });
        let letter = moved(&box_mesh(6.0, 4.0, 4.0), 12.0, 8.0, 3.0);
        let mesh = soup(&[base, letter]);
        let faults = mesh.winding_faults().expect("a flipped face");
        assert_eq!(faults.suspect, [2, 3], "the top face only");
        let (lit, row) = mid_row(mesh, 50);
        assert_eq!(row[135], 255, "the overlap must stay solid");
        assert_eq!(lit, 100 * 100 + 30 * 40, "exactly the union's footprint");
    }

    /// The exception: a cleanly wound inward-facing shell is a modeled cavity. Once the body
    /// around it has a flipped face, only parity can carve it (filled by winding number alone,
    /// -1 is solid), so the whole mesh stays on parity, as before.
    #[test]
    fn a_modelled_cavity_in_a_broken_body_stays_empty() {
        let outer = flip_face(&moved(&box_mesh(10.0, 10.0, 10.0), 5.0, 5.0, 0.0), |v| {
            v.y < 5.1
        });
        let void = inside_out(&moved(&box_mesh(4.0, 4.0, 4.0), 8.0, 8.0, 3.0));
        let mesh = soup(&[outer, void]);
        let pm = PositionedModel::new(mesh.clone());
        assert!(pm.body_winding_faults().unwrap().everywhere);
        let (lit, row) = mid_row(mesh, 50);
        assert_eq!(row[100], 0, "the cavity");
        assert_eq!(lit, 100 * 100 - 40 * 40);
    }

    /// A scanline that lands exactly on a contour vertex can lose a crossing: the two triangles
    /// sharing that vertex each compute it, a rounding step apart, so one edge has already ended
    /// and the next has not begun. Unpaired, the row either vanished or filled the space
    /// *between* parts. This sphere, at this placement and layer, hits it on row 4198 (found by
    /// diffing whole-plate output); every row of a round cross-section must be one unbroken span
    /// about as wide as its neighbors.
    #[test]
    fn a_scanline_through_a_contour_vertex_is_not_dropped() {
        let ball = moved(&oni_geo::Primitive::Sphere.build(18.0), 15.0, 75.0, 9.0);
        let p = SliceParams {
            resolution: Resolution::new(1300, 4500),
            layer_height_um: 50,
            ..params(1, 19.0)
        };
        let layer = CpuSlicer::new(&PositionedModel::new(ball))
            .slice_layer(126, &p)
            .unwrap();
        let width = |y: u32| (0..1300).filter(|&x| layer.bitmap.get(x, y) > 0).count() as i64;
        let rows: Vec<u32> = (0..4500).filter(|&y| width(y) > 0).collect();
        let (top, bottom) = (rows[0], *rows.last().unwrap());
        assert!(
            bottom - top > 800,
            "the cross-section should be ~900 rows tall"
        );
        for y in top + 1..bottom {
            let (w, prev) = (width(y), width(y - 1));
            assert!(
                (w - prev).abs() <= prev / 4 + 40,
                "row {y} is {w} px wide next to a {prev} px row"
            );
        }
    }

    #[test]
    fn support_solids_union_with_the_model_instead_of_xor() {
        // A support solid deliberately overlaps the model (tips penetrate, on-model bases embed).
        // Each solid is its own even-odd fill region ORed onto the model's — a single merged pass
        // XOR-cancels the overlap and prints the junction HOLLOW (the old "slightly hollow
        // pillars" bug). The overlap pixel must stay lit.
        use oni_geo::{support::SupportStructure, Mat4};
        let mut model = PositionedModel::new(box_mesh(10.0, 10.0, 2.0));
        // A closed 2×2×2 solid straddling the slab's top at its center: overlap region z ∈ [1, 2].
        let column =
            box_mesh(2.0, 2.0, 2.0).transformed(&Mat4::from_translation(Vec3::new(4.0, 4.0, 1.0)));
        model.supports = Some(
            SupportStructure {
                solids: vec![column],
                ..Default::default()
            }
            .into(),
        );
        let slicer = CpuSlicer::new(&model);
        let p = params(100, 100.0);
        // Layer 15 → z = 1.55 mm: inside BOTH the slab (0..2) and the support solid (1..3).
        let layer = slicer.slice_layer(15, &p).unwrap();
        assert_eq!(
            layer.bitmap.get(50, 50),
            255,
            "model∩support overlap must stay solid (union, not XOR)"
        );
        // And above the slab (z = 2.55 mm) the support alone still prints.
        let above = slicer.slice_layer(25, &p).unwrap();
        assert_eq!(above.bitmap.get(50, 50), 255, "support-only region lit");
        assert_eq!(above.bitmap.get(10, 10), 0, "outside the support: dark");
    }
}
