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
use std::cmp::Ordering;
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

/// CPU slicer holding world-space triangles baked once from a [`PositionedModel`].
pub struct CpuSlicer {
    tris: Vec<[Vec3; 3]>,
    z_min: f32,
    z_max: f32,
    /// Phase timers (shared across a [`MultiSlicer`](crate::MultiSlicer)'s sub-slicers). A measurement
    /// aid only; defaults to a private accumulator for standalone use.
    pub(crate) timings: Arc<SliceTimings>,
}

impl CpuSlicer {
    pub fn new(model: &PositionedModel) -> Self {
        let tris = model.world_triangles();
        let mut z_min = f32::INFINITY;
        let mut z_max = f32::NEG_INFINITY;
        for t in &tris {
            for v in t {
                z_min = z_min.min(v.z);
                z_max = z_max.max(v.z);
            }
        }
        if tris.is_empty() {
            z_min = 0.0;
            z_max = 0.0;
        }
        Self {
            tris,
            z_min,
            z_max,
            timings: Arc::new(SliceTimings::default()),
        }
    }

    /// Number of world-space triangles this slicer scans per layer (incl. supports + hollow shell).
    pub fn triangle_count(&self) -> usize {
        self.tris.len()
    }

    fn rasterize(&self, plane_z: f32, params: &SliceParams) -> LayerBitmap {
        let w = params.resolution.x as usize;
        let h = params.resolution.y as usize;
        let mut bmp = LayerBitmap::new(params.resolution.x, params.resolution.y);
        if w == 0 || h == 0 {
            return bmp;
        }
        let f = params.antialias.factor().max(1) as usize;

        // --- Phase 1: triangle scan — build cross-section edges in pixel space. ---
        let t_scan = Instant::now();
        let mut edges: Vec<Edge> = Vec::new();
        // Pixel bbox of the cross-section, so we only zero/scan the content region (the plate is
        // mostly empty). Tracked from every segment endpoint, so it conservatively covers the fill.
        let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
        let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for tri in &self.tris {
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
        if edges.is_empty() {
            self.timings
                .add_tri_scan(t_scan.elapsed().as_nanos() as u64);
            return bmp;
        }
        edges.sort_by(|a, b| a.y_lo.partial_cmp(&b.y_lo).unwrap_or(Ordering::Equal));
        self.timings
            .add_tri_scan(t_scan.elapsed().as_nanos() as u64);

        // Clamp the content bbox to the grid: only rows [py0,py1) and columns [px0,px1) can be lit.
        let px0 = (min_x.floor().max(0.0) as usize).min(w);
        let px1 = ((max_x.ceil().max(0.0) as usize) + 1).min(w);
        let py0 = (min_y.floor().max(0.0) as usize).min(h);
        let py1 = ((max_y.ceil().max(0.0) as usize) + 1).min(h);

        // --- Phase 2: rasterize — active-edge-table scanline fill into the layer bitmap. ---
        let t_raster = Instant::now();
        let inv_f = 1.0 / f as f32;
        let mut active: Vec<usize> = Vec::new();
        let mut next = 0usize;
        let mut cov = vec![0f32; w];
        let mut xs: Vec<f32> = Vec::new();
        let grayscale = matches!(params.antialias, AntiAlias::Grayscale { .. });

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
                xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
                // Even-odd fill between crossing pairs.
                let mut i = 0;
                while i + 1 < xs.len() {
                    add_span_coverage(&mut cov, xs[i], xs[i + 1], inv_f, w);
                    i += 2;
                }
            }

            let base = row * w;
            let out = &mut bmp.pixels[base + px0..base + px1];
            if grayscale {
                for (dst, &c) in out.iter_mut().zip(&cov[px0..px1]) {
                    *dst = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            } else {
                for (dst, &c) in out.iter_mut().zip(&cov[px0..px1]) {
                    if c >= 0.5 {
                        *dst = 255;
                    }
                }
            }
        }

        if params.mirror.flip_x() {
            bmp.flip_x();
        }
        if params.mirror.flip_y() {
            bmp.flip_y();
        }
        self.timings
            .add_raster(t_raster.elapsed().as_nanos() as u64);
        bmp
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
        let bitmap = self.rasterize(plane_z, params);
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
            resolution: Resolution::new(res, res),
            pixel_size_um: (pitch_um, pitch_um),
            layer_height_um: 100,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
        }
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
}
