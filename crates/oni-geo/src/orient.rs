// SPDX-License-Identifier: AGPL-3.0-or-later
//! Auto-orientation: find the build orientation that minimizes the surface area needing support.
//!
//! **The objective is supported overhang area** — exactly the criterion the support generator uses
//! (`n·down > cos(overhang_angle)`), so minimizing it minimizes the support points that get placed
//! (and, as a bonus, shrinks the big downward-facing flats that drive peel force). A key simplifying
//! fact: **overhang area depends only on the build *direction*, not the in-plane spin around it**,
//! so the search is over the 2-sphere of down-directions, not full SO(3). And because rotating the
//! model by `R` with world-down `-Z` is the same as keeping the mesh fixed and testing down-direction
//! `d = R⁻¹(-Z)`, we never re-transform the mesh per candidate — the inner loop is just a precomputed
//! `normal·d` dot product against a threshold, which vectorizes tightly (a few hundred directions ×
//! hundreds of thousands of triangles stays sub-second).
//!
//! Search = a uniform Fibonacci-sphere sweep (direction budget from [`OrientQuality`]) → pick the
//! min-overhang direction, breaking near-ties by **lower print height** → local coordinate-descent
//! refinement on the sphere for sub-degree precision. Deterministic (no RNG).

use crate::mesh::Mesh;
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};

/// Precision of the orientation search: the candidate-direction budget + refinement passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrientQuality {
    /// ~200 directions, no refinement — instant, good for a quick pass.
    Fast,
    /// ~600 directions + refinement — the default; near-optimal for typical models.
    Balanced,
    /// ~2000 directions + deep refinement — the "spend the compute" tier for gnarly meshes.
    Thorough,
}

impl OrientQuality {
    fn budget(self) -> (usize, u32) {
        match self {
            OrientQuality::Fast => (200, 0),
            OrientQuality::Balanced => (600, 3),
            OrientQuality::Thorough => (2000, 6),
        }
    }
}

/// The chosen orientation + the metric it improved.
#[derive(Clone, Copy, Debug)]
pub struct OrientResult {
    /// Rotation to apply to the model, as Euler **XYZ degrees** (matches `PositionedModel::rotate_euler`).
    pub euler_deg: [f32; 3],
    /// Supported overhang area (mm²) at the model's current orientation…
    pub overhang_area_before: f32,
    /// …and at the chosen one (`≤ before`).
    pub overhang_area_after: f32,
}

/// Find the orientation minimizing supported overhang area. `overhang_deg` is the same angle the
/// support generator uses; `current_euler_deg` is the object's present rotation (so `before` is
/// measured against what the user sees). `None` for an empty/degenerate mesh.
pub fn best_orientation(
    mesh: &Mesh,
    overhang_deg: f32,
    current_euler_deg: [f32; 3],
    quality: OrientQuality,
) -> Option<OrientResult> {
    // Precompute (unit normal, area) per non-degenerate triangle — the hot inner loop reads this.
    let tris: Vec<(Vec3, f32)> = mesh
        .triangles
        .iter()
        .map(|t| (t.normal, t.area()))
        .filter(|(n, a)| *a > 0.0 && n.length_squared() > 0.5)
        .collect();
    if tris.is_empty() {
        return None;
    }
    // Vertices for the height tiebreak (extent of the model along the build axis = print height).
    let verts: Vec<Vec3> = mesh.triangles.iter().flat_map(|t| t.vertices).collect();
    let cos_t = overhang_deg.to_radians().cos();

    // Supported overhang area for down-direction `d`: faces whose outward normal points into the
    // downward cone need support.
    let area = |d: Vec3| -> f32 {
        let mut s = 0.0f32;
        for (n, a) in &tris {
            if n.dot(d) > cos_t {
                s += *a;
            }
        }
        s
    };
    // Print height along `d`: the model's extent projected onto the build axis (lower = shorter,
    // faster print — the tiebreak among near-equal support minima).
    let height = |d: Vec3| -> f32 {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for v in &verts {
            let p = v.dot(d);
            lo = lo.min(p);
            hi = hi.max(p);
        }
        hi - lo
    };

    let (n_dirs, passes) = quality.budget();

    // --- Coarse sweep over a Fibonacci sphere of down-directions. ---
    let mut dirs: Vec<(Vec3, f32)> = Vec::with_capacity(n_dirs);
    let mut a_min = f32::INFINITY;
    for d in fibonacci_sphere(n_dirs) {
        let a = area(d);
        a_min = a_min.min(a);
        dirs.push((d, a));
    }
    // Among directions within a small tolerance of the minimum area, prefer the shortest print.
    let tol = (a_min * 0.02).max(1e-4);
    let mut best_d = Vec3::NEG_Z;
    let mut best = (f32::INFINITY, f32::INFINITY); // (area, height), lexicographic
    for (d, a) in &dirs {
        if *a <= a_min + tol {
            let cand = (*a, height(*d));
            if lexi_less(cand, best) {
                best = cand;
                best_d = *d;
            }
        }
    }

    // --- Local coordinate-descent refinement on the sphere. ---
    let mut step = 0.12_f32; // radians (~7°)
    for _ in 0..passes {
        let (t1, t2) = tangents(best_d);
        let mut improved = false;
        const OFFSETS: [(f32, f32); 8] = [
            (1.0, 0.0),
            (-1.0, 0.0),
            (0.0, 1.0),
            (0.0, -1.0),
            (0.707, 0.707),
            (-0.707, 0.707),
            (0.707, -0.707),
            (-0.707, -0.707),
        ];
        for (du, dv) in OFFSETS {
            let cand = (best_d + (t1 * du + t2 * dv) * step).normalize_or_zero();
            if cand == Vec3::ZERO {
                continue;
            }
            let sc = (area(cand), height(cand));
            if lexi_less(sc, best) {
                best = sc;
                best_d = cand;
                improved = true;
            }
        }
        if !improved {
            step *= 0.5; // converge in on the local minimum
        }
    }

    // Rotation that brings the chosen down-direction to world-down (-Z). The shortest-arc rotation
    // leaves the in-plane spin arbitrary — fine, overhang area is invariant to it.
    let rot = Quat::from_rotation_arc(best_d, Vec3::NEG_Z);
    let (rx, ry, rz) = rot.to_euler(glam::EulerRot::XYZ);

    // `before` = overhang at the object's current rotation: world-down (-Z) mapped back into the
    // local frame is `R_current⁻¹ · (-Z)`.
    let r_cur = Quat::from_euler(
        glam::EulerRot::XYZ,
        current_euler_deg[0].to_radians(),
        current_euler_deg[1].to_radians(),
        current_euler_deg[2].to_radians(),
    );
    let cur_down = (r_cur.inverse() * Vec3::NEG_Z).normalize_or_zero();

    Some(OrientResult {
        euler_deg: [rx.to_degrees(), ry.to_degrees(), rz.to_degrees()],
        overhang_area_before: area(cur_down),
        overhang_area_after: best.0,
    })
}

/// Lexicographic `(area, height)` comparison with an area epsilon so a negligibly-larger support
/// area still yields to a meaningfully shorter print.
fn lexi_less(a: (f32, f32), b: (f32, f32)) -> bool {
    if (a.0 - b.0).abs() > 1e-4 {
        a.0 < b.0
    } else {
        a.1 < b.1
    }
}

/// `n_pts` roughly-uniform directions on the unit sphere (Fibonacci spiral). Deterministic.
fn fibonacci_sphere(n_pts: usize) -> Vec<Vec3> {
    let n = n_pts.max(1);
    let golden = std::f32::consts::PI * (3.0 - 5.0_f32.sqrt()); // ~2.399963 rad
    (0..n)
        .map(|i| {
            let z = 1.0 - 2.0 * (i as f32 + 0.5) / n as f32; // -1..1
            let r = (1.0 - z * z).max(0.0).sqrt();
            let theta = golden * i as f32;
            Vec3::new(r * theta.cos(), r * theta.sin(), z)
        })
        .collect()
}

/// Two orthonormal vectors spanning the tangent plane at unit direction `d`.
fn tangents(d: Vec3) -> (Vec3, Vec3) {
    let a = if d.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
    let t1 = d.cross(a).normalize_or_zero();
    let t2 = d.cross(t1).normalize_or_zero();
    (t1, t2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::Triangle;

    /// A thin slab with a large flat face — should end up (near-)horizontal on the plate, one big
    /// face down. We instead check the metric drops from a deliberately bad start.
    fn slab() -> Mesh {
        // 20×20×2 box.
        let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
        let p = [
            v(0.0, 0.0, 0.0),
            v(20.0, 0.0, 0.0),
            v(20.0, 20.0, 0.0),
            v(0.0, 20.0, 0.0),
            v(0.0, 0.0, 2.0),
            v(20.0, 0.0, 2.0),
            v(20.0, 20.0, 2.0),
            v(0.0, 20.0, 2.0),
        ];
        let q = |a: usize, b: usize, c: usize, d: usize| {
            [
                Triangle::new(p[a], p[b], p[c]),
                Triangle::new(p[a], p[c], p[d]),
            ]
        };
        let mut t = Vec::new();
        for f in [
            q(0, 3, 2, 1),
            q(4, 5, 6, 7),
            q(0, 1, 5, 4),
            q(2, 3, 7, 6),
            q(1, 2, 6, 5),
            q(0, 4, 7, 3),
        ] {
            t.extend(f);
        }
        Mesh::new(t)
    }

    #[test]
    fn orientation_reduces_overhang_area() {
        let m = slab();
        // Start tilted 30° so a big face is a shallow overhang.
        let r = best_orientation(&m, 45.0, [30.0, 20.0, 0.0], OrientQuality::Balanced).unwrap();
        assert!(
            r.overhang_area_after <= r.overhang_area_before + 1e-3,
            "auto-orient must not increase overhang area: {} -> {}",
            r.overhang_area_before,
            r.overhang_area_after
        );
    }

    #[test]
    fn slab_orients_flat_minimizing_overhang() {
        // The global minimum overhang for a box is one whole face flat-down (one 400 mm² face in
        // the down cone). The search should land at (or below) that.
        let m = slab();
        let r = best_orientation(&m, 45.0, [37.0, 12.0, 5.0], OrientQuality::Thorough).unwrap();
        // A 20×20 face = 400 mm². Flat-down puts exactly one such face in the cone.
        assert!(
            r.overhang_area_after <= 400.5,
            "expected the big face flat-down (~400 mm²), got {}",
            r.overhang_area_after
        );
    }

    #[test]
    fn empty_mesh_is_none() {
        assert!(best_orientation(&Mesh::default(), 45.0, [0.0; 3], OrientQuality::Fast).is_none());
    }

    #[test]
    fn signed_volume_of_a_box() {
        let m = slab();
        assert!((m.signed_volume().abs() - 20.0 * 20.0 * 2.0).abs() < 1e-2);
    }
}
