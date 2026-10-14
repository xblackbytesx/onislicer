// SPDX-License-Identifier: AGPL-3.0-or-later
//! CPU reference slicer: active-edge-table scanline fill with analytic X coverage and
//! supersampled-Y anti-aliasing. This is the correctness oracle the future GPU backend is
//! validated against.

use crate::bitmap::LayerBitmap;
use crate::slicer::{SliceError, SliceParams, SlicedLayer, Slicer, SlicerCaps};
use crate::timings::SliceTimings;
use glam::{Vec2, Vec3};
use oni_geo::{intersect_triangle_z, PositionedModel};
use oni_types::AntiAlias;
use std::sync::Arc;
use std::time::Instant;

/// One non-horizontal edge of a cross-section, in pixel space, oriented bottom-to-top.
struct Edge {
    y_lo: f32,
    y_hi: f32,
    x_lo: f32,
    dxdy: f32,
}

impl Edge {
    fn new(a: Vec2, b: Vec2) -> Option<Edge> {
        let (lo, hi) = if a.y <= b.y { (a, b) } else { (b, a) };
        let dy = hi.y - lo.y;
        if dy.abs() < 1e-9 {
            return None; // horizontal: contributes nothing to scanline crossings
        }
        Some(Edge {
            y_lo: lo.y,
            y_hi: hi.y,
            x_lo: lo.x,
            dxdy: (hi.x - lo.x) / dy,
        })
    }
}

/// One even-odd fill region: a set of world-space triangles with its Z extent (for per-layer
/// culling). Group 0 is the model + hollow shell; each realized support solid is its own group, so
/// overlapping solids OR together instead of XOR-cancelling (see
/// [`PositionedModel::slice_groups`]).
struct TriGroup {
    tris: Vec<[Vec3; 3]>,
    z_min: f32,
    z_max: f32,
}

/// CPU slicer holding world-space triangle groups baked once from a [`PositionedModel`].
pub struct CpuSlicer {
    groups: Vec<TriGroup>,
    /// The hollow shell on its own, plus the lattice to put inside it — present only when the model
    /// has both. Group 0 already composites shell-carves-model into the printed wall; this is the
    /// *cavity* that carving leaves behind, which is the region the lattice is allowed to fill.
    cavity: Option<(TriGroup, oni_geo::Infill, glam::Mat4)>,
    z_min: f32,
    z_max: f32,
    /// Phase timers (shared across a [`MultiSlicer`](crate::MultiSlicer)'s sub-slicers). A measurement
    /// aid only; defaults to a private accumulator for standalone use.
    pub(crate) timings: Arc<SliceTimings>,
}

impl CpuSlicer {
    pub fn new(model: &PositionedModel) -> Self {
        let mut z_min = f32::INFINITY;
        let mut z_max = f32::NEG_INFINITY;
        let mut any = false;
        let groups: Vec<TriGroup> = model
            .slice_groups()
            .into_iter()
            .filter(|tris| !tris.is_empty())
            .map(|tris| {
                let mut g_min = f32::INFINITY;
                let mut g_max = f32::NEG_INFINITY;
                for t in &tris {
                    for v in t {
                        g_min = g_min.min(v.z);
                        g_max = g_max.max(v.z);
                    }
                }
                any = true;
                z_min = z_min.min(g_min);
                z_max = z_max.max(g_max);
                TriGroup {
                    tris,
                    z_min: g_min,
                    z_max: g_max,
                }
            })
            .collect();
        if !any {
            z_min = 0.0;
            z_max = 0.0;
        }
        // Bake the shell separately when there's a lattice to put in it. The inverse transform comes
        // along because the lattice is evaluated in the model's **own** frame — otherwise moving or
        // rotating the object would slide the infill through it.
        let cavity = match (model.infill, model.hollow_shell.as_ref()) {
            (Some(infill), Some(shell)) if !shell.is_empty() => {
                let tris: Vec<[Vec3; 3]> = shell
                    .triangles
                    .iter()
                    .map(|t| {
                        [
                            model.transform.transform_point3(t.vertices[0]),
                            model.transform.transform_point3(t.vertices[1]),
                            model.transform.transform_point3(t.vertices[2]),
                        ]
                    })
                    .collect();
                let (mut g_min, mut g_max) = (f32::INFINITY, f32::NEG_INFINITY);
                for t in &tris {
                    for v in t {
                        g_min = g_min.min(v.z);
                        g_max = g_max.max(v.z);
                    }
                }
                Some((
                    TriGroup {
                        tris,
                        z_min: g_min,
                        z_max: g_max,
                    },
                    infill,
                    model.transform.inverse(),
                ))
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
        let mut xs: Vec<f32> = Vec::new();
        let mut cov = vec![0f32; w];

        // Each group is an independent even-odd region, ORed into the layer (pixel max — the same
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
            edges.clear();
            // Pixel bbox of the cross-section, so we only zero/scan the content region (the plate
            // is mostly empty). Tracked from every segment endpoint, so it conservatively covers
            // the fill.
            let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
            let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
            for tri in &group.tris {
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
                    if let Some(e) = Edge::new(a, b) {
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
                    let scan_y = row as f32 + (k as f32 + 0.5) * inv_f;
                    // Activate edges that have started (sorted by y_lo, scan_y monotonic increasing).
                    while next < edges.len() && edges[next].y_lo <= scan_y {
                        active.push(next);
                        next += 1;
                    }
                    // Retire edges fully below the scanline.
                    active.retain(|&e| edges[e].y_hi > scan_y);
                    if active.is_empty() {
                        continue;
                    }
                    xs.clear();
                    for &e in &active {
                        let ed = &edges[e];
                        xs.push(ed.x_lo + (scan_y - ed.y_lo) * ed.dxdy);
                    }
                    xs.sort_by(f32::total_cmp);
                    // Even-odd fill between crossing pairs (within this group only).
                    let mut i = 0;
                    while i + 1 < xs.len() {
                        add_span_coverage(&mut cov, xs[i], xs[i + 1], inv_f, w);
                        i += 2;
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
        let plane_z = (z_index as f32 + 0.5) * params.layer_height_mm();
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

    fn capabilities(&self) -> SlicerCaps {
        SlicerCaps {
            grayscale: true,
            gpu: false,
            max_resolution: None,
        }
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

    #[test]
    fn support_solids_union_with_the_model_instead_of_xor() {
        // A support solid deliberately overlaps the model (tips penetrate, on-model bases embed).
        // Each solid is its own even-odd fill region ORed onto the model's — a single merged pass
        // XOR-cancels the overlap and prints the junction HOLLOW (the old "slightly hollow
        // pillars" bug). The overlap pixel must stay lit.
        use oni_geo::{support::SupportStructure, Mat4};
        let mut model = PositionedModel::new(box_mesh(10.0, 10.0, 2.0));
        // A closed 2×2×2 solid straddling the slab's top at its centre: overlap region z ∈ [1, 2].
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
