// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where supports are needed. Two complementary signals, combined by the generator:
//!
//! 1. **Overhang faces** — downward-facing triangles shallower than the overhang angle, sampled on
//!    a grid so large flats get even coverage (geometry-based, fast).
//! 2. **Islands** — re-slice the model and flag per-layer connected components that nothing
//!    supports from below (slice-based; the robust catch-all for mid-air features and spike tips).

use glam::{Vec2, Vec3};
use oni_geo::support::{SupportConfig, SupportPoint, SupportPointKind};
use oni_geo::PositionedModel;
use oni_slice::{CpuSlicer, SliceParams, Slicer};
use oni_types::{AntiAlias, Mirror, Resolution};

/// Points at or below this world Z are treated as resting on the plate (no support needed).
const PLATE_EPS_MM: f32 = 0.2;

// Bounds so island detection on a huge model stays affordable (it's an explicit user action).
const DETECT_MAX_PX: f32 = 700.0;
const DETECT_MIN_PIXEL_UM: f32 = 150.0;
const DETECT_MAX_LAYERS: f32 = 1500.0;
const DETECT_MIN_LAYER_UM: f32 = 80.0;

/// Grid-sampled contact points on downward overhang faces (world space).
pub fn overhang_points(model: &PositionedModel, cfg: &SupportConfig) -> Vec<SupportPoint> {
    // A downward face needs support when it is inclined within `overhang_angle_deg` of horizontal,
    // i.e. its normal points down steeply enough: n.z < -cos(angle).
    let cos_t = cfg.overhang_angle_deg.to_radians().cos();
    let spacing = cfg.point_spacing_mm.max(0.3);
    let mut pts = Vec::new();
    for tri in model.world_triangles() {
        let n = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
        if n.z >= -cos_t {
            continue; // upward / vertical / too steep to need support
        }
        for p in sample_triangle(&tri, spacing) {
            if p.z > PLATE_EPS_MM {
                pts.push(SupportPoint {
                    pos: p,
                    kind: SupportPointKind::Overhang,
                });
            }
        }
    }
    pts
}

/// Sample a triangle's XY-projection on a `spacing` grid, returning world points whose Z lies on
/// the triangle plane. Always includes the centroid (so sub-spacing faces still get one point).
fn sample_triangle(tri: &[Vec3; 3], spacing: f32) -> Vec<Vec3> {
    let (a, b, c) = (tri[0], tri[1], tri[2]);
    let mut out = Vec::new();
    out.push((a + b + c) / 3.0);

    let min_x = a.x.min(b.x).min(c.x);
    let max_x = a.x.max(b.x).max(c.x);
    let min_y = a.y.min(b.y).min(c.y);
    let max_y = a.y.max(b.y).max(c.y);

    // Barycentric basis in XY.
    let v0 = Vec2::new(b.x - a.x, b.y - a.y);
    let v1 = Vec2::new(c.x - a.x, c.y - a.y);
    let d00 = v0.dot(v0);
    let d01 = v0.dot(v1);
    let d11 = v1.dot(v1);
    let denom = d00 * d11 - d01 * d01;
    if denom.abs() < 1e-9 {
        return out; // degenerate in XY (vertical sliver) — centroid only
    }

    let mut gy = (min_y / spacing).ceil() * spacing;
    while gy <= max_y {
        let mut gx = (min_x / spacing).ceil() * spacing;
        while gx <= max_x {
            let v2 = Vec2::new(gx - a.x, gy - a.y);
            let d20 = v2.dot(v0);
            let d21 = v2.dot(v1);
            let v = (d11 * d20 - d01 * d21) / denom;
            let w = (d00 * d21 - d01 * d20) / denom;
            let u = 1.0 - v - w;
            if u >= -1e-4 && v >= -1e-4 && w >= -1e-4 {
                let z = u * a.z + v * b.z + w * c.z;
                out.push(Vec3::new(gx, gy, z));
            }
            gx += spacing;
        }
        gy += spacing;
    }
    out
}

/// Islands: re-slice the model and flag per-layer components with no supported pixel beneath them.
/// One point per island (its centroid at that layer's Z), in world space.
pub fn island_points(model: &PositionedModel, _cfg: &SupportConfig) -> Vec<SupportPoint> {
    let Some(bb) = model.world_aabb() else {
        return Vec::new();
    };
    let size = bb.size();
    if size.z <= 0.0 {
        return Vec::new();
    }

    // Adaptive detection grid: fine enough to catch real islands, bounded for big models.
    let max_xy = size.x.max(size.y).max(1.0);
    let pixel_mm = (DETECT_MIN_PIXEL_UM / 1000.0).max(max_xy / DETECT_MAX_PX);
    let layer_mm = (DETECT_MIN_LAYER_UM / 1000.0).max(size.z / DETECT_MAX_LAYERS);

    let pad = pixel_mm * 2.0;
    let origin = Vec2::new(bb.min.x - pad, bb.min.y - pad);
    let res_x = (((size.x + 2.0 * pad) / pixel_mm).ceil() as u32 + 1).max(1);
    let res_y = (((size.y + 2.0 * pad) / pixel_mm).ceil() as u32 + 1).max(1);
    let params = SliceParams {
        resolution: Resolution::new(res_x, res_y),
        pixel_size_um: (pixel_mm * 1000.0, pixel_mm * 1000.0),
        layer_height_um: (layer_mm * 1000.0).round().max(1.0) as u32,
        plate_origin_mm: origin,
        mirror: Mirror::None,
        antialias: AntiAlias::None,
    };

    let slicer = CpuSlicer::new(model);
    let (w, h) = (res_x as usize, res_y as usize);
    let plate_contact = bb.min.z <= 0.05;
    let z0 = (bb.min.z / layer_mm).floor().max(0.0) as u32;
    let z1 = (bb.max.z / layer_mm).ceil() as u32;

    let mut grounded = vec![false; w * h]; // grounded mask carried up from the layer below
    let mut pts = Vec::new();
    let mut visited = vec![false; w * h];
    let mut stack: Vec<usize> = Vec::new();
    let mut comp: Vec<usize> = Vec::new();

    for zi in z0..=z1 {
        let Ok(layer) = slicer.slice_layer(zi, &params) else {
            continue;
        };
        let solid: Vec<bool> = layer.bitmap.pixels.iter().map(|&p| p != 0).collect();
        let plane_z = (zi as f32 + 0.5) * layer_mm;
        let on_plate_layer = plate_contact && plane_z <= bb.min.z + layer_mm * 1.5;

        let mut new_grounded = vec![false; w * h];
        for v in visited.iter_mut() {
            *v = false;
        }

        for start in 0..w * h {
            if !solid[start] || visited[start] {
                continue;
            }
            // Flood-fill one 4-connected component.
            comp.clear();
            stack.clear();
            stack.push(start);
            visited[start] = true;
            let mut comp_grounded = on_plate_layer;
            while let Some(i) = stack.pop() {
                comp.push(i);
                if grounded[i] {
                    comp_grounded = true;
                }
                let (x, y) = (i % w, i / w);
                if x > 0 && solid[i - 1] && !visited[i - 1] {
                    visited[i - 1] = true;
                    stack.push(i - 1);
                }
                if x + 1 < w && solid[i + 1] && !visited[i + 1] {
                    visited[i + 1] = true;
                    stack.push(i + 1);
                }
                if y > 0 && solid[i - w] && !visited[i - w] {
                    visited[i - w] = true;
                    stack.push(i - w);
                }
                if y + 1 < h && solid[i + w] && !visited[i + w] {
                    visited[i + w] = true;
                    stack.push(i + w);
                }
            }

            // Once a component is grounded (resting on supported material below or the plate) it
            // grounds everything above it. An ungrounded component is a fresh island → support it,
            // which also grounds it for the layers above.
            if !comp_grounded {
                let (mut sx, mut sy) = (0.0f64, 0.0f64);
                for &i in &comp {
                    sx += (i % w) as f64;
                    sy += (i / w) as f64;
                }
                let n = comp.len() as f64;
                let cx = (sx / n) as f32 + 0.5;
                let cy = (sy / n) as f32 + 0.5;
                pts.push(SupportPoint {
                    pos: Vec3::new(origin.x + cx * pixel_mm, origin.y + cy * pixel_mm, plane_z),
                    kind: SupportPointKind::Island,
                });
            }
            for &i in &comp {
                new_grounded[i] = true;
            }
        }
        grounded = new_grounded;
    }
    pts
}
