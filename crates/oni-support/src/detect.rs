// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where supports are needed. Two complementary signals, combined by the generator:
//!
//! 1. **Overhang faces** — downward-facing triangles shallower than the overhang angle, sampled on
//!    a grid so large flats get even coverage (geometry-based, fast).
//! 2. **Islands** — connected components in the occupancy grid with nothing supporting them from
//!    below (the robust catch-all for mid-air features and spike tips).

use crate::fine::{for_each_index, FineSolid};
use crate::route::{surface_below, MIN_GAP_MM};
use crate::solid::SolidGrid;
use glam::{Vec2, Vec3};
use oni_geo::support::{SupportConfig, SupportPoint, SupportPointKind};
use oni_geo::PositionedModel;
use oni_slice::dilate3x3;

/// Points at or below this world Z are treated as resting on the plate (no support needed).
const PLATE_EPS_MM: f32 = 0.2;

/// Grid-sampled contact points on downward overhang faces (world space).
pub fn overhang_points(model: &PositionedModel, cfg: &SupportConfig) -> Vec<SupportPoint> {
    // A downward face needs support when it is inclined within `overhang_angle_deg` of horizontal,
    // i.e. its normal points down steeply enough: n.z < -cos(angle).
    let cos_t = cfg.overhang_angle_deg.to_radians().cos();
    let spacing = cfg.point_spacing_mm.max(0.3);
    let mut pts = Vec::new();
    // With internal support off, the hollow shell stops contributing faces — the cavity roof is a
    // real overhang, but a pillar answering it is sealed in the part forever. Note the shell is wound
    // *inward* (its normals face into the cavity), so its roof reads as a downward face and a hollow
    // model would otherwise grow a full forest of unreachable pillars.
    let outer = model.outer_world_triangles();
    let shell = if cfg.support_internal {
        model.shell_world_triangles()
    } else {
        Vec::new()
    };
    let tris = outer.iter().map(|t| (t, false));
    for (tri, internal) in tris.chain(shell.iter().map(|t| (t, true))) {
        let n = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
        if n.z >= -cos_t {
            continue; // upward / vertical / too steep to need support
        }
        for p in sample_triangle(tri, spacing) {
            if p.z > PLATE_EPS_MM {
                // `n` faces out of the material and downward (that is what made this an overhang),
                // so `-n` is the direction a tip should bury along. Free here — the face normal is
                // already computed to classify the triangle — and exact, which the occupancy grid
                // could never be at its 0.25 mm cells.
                pts.push(SupportPoint {
                    internal,
                    ..SupportPoint::with_normal(p, SupportPointKind::Overhang, -n)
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
///
/// "Supported from below" is **8-connected** (the carried-up grounded mask is dilated 3×3): at
/// this grid's coarse cells a steep-but-attached feature shifts a whole cell sideways per layer,
/// and requiring exact vertical overlap re-flagged it as a fresh "island" on every layer. Sloped
/// faces are the overhang detector's job; islands are only for genuinely detached first layers.
/// Every anchor emitted here is kept unconditionally downstream (see `thin_points`), so false
/// chains would turn straight into picket fences of pillars.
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
                pts.push(SupportPoint::new(
                    Vec3::new(ox + px * cell, oy + py * cell, plane_z),
                    SupportPointKind::Island,
                ));
            }
            for &i in &comp {
                new_grounded[i] = true;
            }
        }
        grounded = dilate3x3(&new_grounded, nx, ny);
    }
    pts
}

/// Keep the contacts that are on the printed surface, with island anchors moved onto it.
///
/// An overhang sample knows its exact face, so it is kept or dropped as it stands (see
/// [`FineSolid::is_surface`]). One a hair above other model surface goes too: no support fits in
/// a crease, there is nowhere for the face to sag to, and left in it could take the bucket of a
/// neighbor that does need holding up. An island anchor is the middle of a grid cell, up to a cell away
/// from the feature it is for; it moves to the underside of that feature, or stays put when none
/// is found, because an island must never lose its only anchor.
pub(crate) fn on_surface(
    points: Vec<SupportPoint>,
    solid: &FineSolid,
    cell: f32,
) -> Vec<SupportPoint> {
    for_each_index(points.len(), |i| {
        let p = points[i];
        if p.kind.is_mandatory() {
            return Some(SupportPoint {
                pos: nearest_underside(solid, p.pos, cell).unwrap_or(p.pos),
                ..p
            });
        }
        let crease = || surface_below(solid, p.pos).is_some_and(|z| p.pos.z - z < MIN_GAP_MM);
        (solid.is_surface(p.pos, p.normal) && !crease()).then_some(p)
    })
    .into_iter()
    .flatten()
    .collect()
}

/// The underside closest to an island anchor: straight up or down first, then around it within a
/// cell.
fn nearest_underside(solid: &FineSolid, p: Vec3, cell: f32) -> Option<Vec3> {
    let reach = 1.5 * cell;
    let around = [0.25, 0.5, 0.75, 1.0].into_iter().flat_map(|share| {
        (0..8).map(move |d| {
            let (sin, cos) = (std::f32::consts::TAU * d as f32 / 8.0).sin_cos();
            Vec3::new(cos, sin, 0.0) * share * cell
        })
    });
    std::iter::once(Vec3::ZERO)
        .chain(around)
        .find_map(|d| solid.underside_near(p + d, reach))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(nx: usize, ny: usize, nz: usize, cells: &[(usize, usize, usize)]) -> SolidGrid {
        let mut occ = vec![false; nx * ny * nz];
        for &(i, j, k) in cells {
            occ[(k * ny + j) * nx + i] = true;
        }
        SolidGrid::from_raw(nx, ny, nz, 0.25, occ)
    }

    #[test]
    fn steep_staircase_grounds_through_diagonal_contact() {
        // A 1-cell-wide 45° staircase rising from the plate: each layer's cell touches the one
        // below only diagonally. It's attached geometry (the overhang detector owns its sloped
        // face) — exact-overlap grounding used to re-flag it as a fresh island on every layer.
        let cells: Vec<_> = (0..8).map(|k| (2 + k, 2, k)).collect();
        let g = grid(16, 8, 8, &cells);
        assert!(
            island_points(&g).is_empty(),
            "staircase must ground through diagonal contact"
        );
    }

    #[test]
    fn detached_cell_is_still_an_island() {
        // The same staircase plus a genuinely floating cell far away: exactly one island.
        let mut cells: Vec<_> = (0..8).map(|k| (2 + k, 2, k)).collect();
        cells.push((13, 6, 5));
        let g = grid(16, 8, 8, &cells);
        let pts = island_points(&g);
        assert_eq!(pts.len(), 1, "only the floating cell is an island");
        let p = pts[0].pos;
        assert!(
            (p.x - 13.5 * 0.25).abs() < 0.26 && (p.y - 6.5 * 0.25).abs() < 0.26,
            "anchor should sit on the floating cell, got {p:?}"
        );
    }

    /// A box wound outward, or inward when `inward` (which is how a real hollow shell comes out —
    /// its normals face into the cavity, verified as a negative signed volume against the outer
    /// mesh's positive one).
    fn cuboid(lo: Vec3, hi: Vec3, inward: bool) -> oni_geo::Mesh {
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
            [0, 2, 1], [0, 3, 2], [4, 5, 6], [4, 6, 7], [0, 1, 5], [0, 5, 4],
            [2, 3, 7], [2, 7, 6], [1, 2, 6], [1, 6, 5], [0, 4, 7], [0, 7, 3],
        ];
        oni_geo::Mesh::new(
            faces
                .iter()
                .map(|f| {
                    if inward {
                        oni_geo::Triangle::new(v[f[0]], v[f[2]], v[f[1]])
                    } else {
                        oni_geo::Triangle::new(v[f[0]], v[f[1]], v[f[2]])
                    }
                })
                .collect(),
        )
    }

    /// A hollow box has no external overhang at all — every downward face it owns is the cavity
    /// roof. So it isolates the toggle exactly: on, the roof is supported; off, nothing is detected.
    ///
    /// The default must stay **on**, because that roof is a genuine unsupported span. What the
    /// toggle buys is the choice to leave it bare rather than seal pillars inside the part.
    #[test]
    fn internal_support_toggle_governs_the_cavity_roof() {
        let mut pm = oni_geo::place_on_plate(
            cuboid(Vec3::ZERO, Vec3::splat(30.0), false),
            Vec3::ONE,
            [0.0; 3],
            Vec3::new(30.0, 30.0, 0.0),
        );
        pm.hollow_shell = Some(cuboid(Vec3::splat(2.0), Vec3::splat(28.0), true).into());

        let cfg = SupportConfig::default();
        assert!(cfg.support_internal, "internal support must default to on");
        let on = overhang_points(&pm, &cfg).len();
        assert!(
            on > 0,
            "the cavity roof is a downward face — it must be detected when internal support is on"
        );

        let off = SupportConfig {
            support_internal: false,
            ..cfg
        };
        assert_eq!(
            overhang_points(&pm, &off).len(),
            0,
            "internal support is off, and this box's only overhang is inside the cavity"
        );

        // Supports on the model are off by default, but a cavity has no plate to reach: its
        // supports stand on the cavity floor regardless.
        let built = crate::SupportSession::new(&pm, &cfg)
            .unwrap()
            .build(&Default::default(), &[]);
        assert!(!cfg.allow_on_model && built.unsupported.is_empty());
        assert!(!built.pillars.is_empty() && built.pillars.iter().all(|p| !p.on_plate));

        // The outer surface is untouched by the toggle: tip the same box so it has a real external
        // overhang, and that one is found either way.
        let mut tilted = oni_geo::place_on_plate(
            cuboid(Vec3::ZERO, Vec3::splat(30.0), false),
            Vec3::ONE,
            [0.6, 0.0, 0.0],
            Vec3::new(30.0, 30.0, 0.0),
        );
        tilted.hollow_shell = Some(cuboid(Vec3::splat(2.0), Vec3::splat(28.0), true).into());
        assert!(
            !overhang_points(&tilted, &off).is_empty(),
            "disabling internal support must not suppress the model's own outer overhangs"
        );
    }
}
