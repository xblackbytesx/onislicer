// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where supports are needed. Two complementary signals, combined by the generator:
//!
//! 1. **Overhang faces** — downward-facing triangles shallower than the overhang angle, sampled on
//!    a grid so large flats get even coverage (geometry-based, fast).
//! 2. **Islands** — connected components in the occupancy grid with nothing supporting them from
//!    below (the robust catch-all for mid-air features and spike tips).

use crate::solid::SolidGrid;
use glam::{Vec2, Vec3};
use oni_geo::support::{SupportConfig, SupportPoint, SupportPointKind};
use oni_geo::PositionedModel;

/// Points at or below this world Z are treated as resting on the plate (no support needed).
const PLATE_EPS_MM: f32 = 0.2;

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

/// Islands from the occupancy grid: per-layer connected components with nothing supporting them
/// from below. One anchor per island, snapped to a solid cell near the centroid (so ring/hollow
/// cross-sections anchor on the wall, not in the cavity).
pub fn island_points(grid: &SolidGrid) -> Vec<SupportPoint> {
    let (nx, ny, nz) = grid.dims();
    if nx == 0 || ny == 0 || nz == 0 {
        return Vec::new();
    }
    let cell = grid.cell();
    let (ox, oy) = grid.origin_xy();
    let n = nx * ny;

    let mut grounded = vec![false; n]; // grounded mask carried up from the layer below
    let mut visited = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut comp: Vec<usize> = Vec::new();
    let mut pts = Vec::new();

    for k in 0..nz {
        let solid = grid.layer(k);
        let plane_z = grid.layer_z(k);
        let on_plate_layer = plane_z <= cell * 1.5;
        let mut new_grounded = vec![false; n];
        visited.iter_mut().for_each(|v| *v = false);

        for start in 0..n {
            if !solid[start] || visited[start] {
                continue;
            }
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
                let (x, y) = (i % nx, i / nx);
                if x > 0 && solid[i - 1] && !visited[i - 1] {
                    visited[i - 1] = true;
                    stack.push(i - 1);
                }
                if x + 1 < nx && solid[i + 1] && !visited[i + 1] {
                    visited[i + 1] = true;
                    stack.push(i + 1);
                }
                if y > 0 && solid[i - nx] && !visited[i - nx] {
                    visited[i - nx] = true;
                    stack.push(i - nx);
                }
                if y + 1 < ny && solid[i + nx] && !visited[i + nx] {
                    visited[i + nx] = true;
                    stack.push(i + nx);
                }
            }

            if !comp_grounded {
                let (mut sx, mut sy) = (0.0f64, 0.0f64);
                for &i in &comp {
                    sx += (i % nx) as f64;
                    sy += (i / nx) as f64;
                }
                let m = comp.len() as f64;
                let (ccx, ccy) = (sx / m, sy / m);
                let mut best = comp[0];
                let mut best_d = f64::MAX;
                for &i in &comp {
                    let d = ((i % nx) as f64 - ccx).powi(2) + ((i / nx) as f64 - ccy).powi(2);
                    if d < best_d {
                        best_d = d;
                        best = i;
                    }
                }
                let px = (best % nx) as f32 + 0.5;
                let py = (best / nx) as f32 + 0.5;
                pts.push(SupportPoint {
                    pos: Vec3::new(ox + px * cell, oy + py * cell, plane_z),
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
