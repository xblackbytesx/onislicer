// SPDX-License-Identifier: AGPL-3.0-or-later
//! Plane-mesh intersection primitive.
//!
//! For MSLA slicing we intersect the mesh with a horizontal plane `z = plane_z` and collect
//! the 2D segments where each triangle crosses. The slicer then scanline-fills those segments.

use glam::{Vec2, Vec3};

/// A 2D line segment (the cross-section of one triangle with a slicing plane), in the same
/// XY units as the mesh (millimetres).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment2 {
    pub a: Vec2,
    pub b: Vec2,
}

/// Intersect triangle `v` with the horizontal plane `z = plane_z`.
///
/// Returns the `(x, y)` segment where the triangle surface crosses the plane, or `None` when
/// the triangle does not cross it (or only touches it).
///
/// Convention: a vertex with `d == 0` is treated as *below* the plane, which keeps the
/// even-odd fill consistent in general position. Callers sample at mid-layer `z` to make exact
/// vertex hits rare. (Robust handling of coplanar faces / shared-vertex touches is a documented
/// refinement — see AGENTS.md.)
pub fn intersect_triangle_z(v: &[Vec3; 3], plane_z: f32) -> Option<Segment2> {
    let d = [v[0].z - plane_z, v[1].z - plane_z, v[2].z - plane_z];

    // Quick reject: entirely above or entirely below.
    if (d[0] > 0.0 && d[1] > 0.0 && d[2] > 0.0) || (d[0] <= 0.0 && d[1] <= 0.0 && d[2] <= 0.0) {
        return None;
    }

    let mut pts: [Vec2; 2] = [Vec2::ZERO; 2];
    let mut n = 0;

    for (i, j) in [(0usize, 1usize), (1, 2), (2, 0)] {
        let above_i = d[i] > 0.0;
        let above_j = d[j] > 0.0;
        if above_i != above_j {
            // Edge crosses the plane.
            let t = d[i] / (d[i] - d[j]);
            let p = v[i].lerp(v[j], t);
            if n < 2 {
                pts[n] = Vec2::new(p.x, p.y);
            }
            n += 1;
        }
    }

    if n == 2 {
        Some(Segment2 {
            a: pts[0],
            b: pts[1],
        })
    } else {
        // Degenerate (touch / coplanar) — ignore for now.
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crosses_at_midheight() {
        // Triangle standing up, crossing z = 0.5.
        let v = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::new(0.0, 1.0, 1.0),
        ];
        let seg = intersect_triangle_z(&v, 0.5).expect("should cross");
        // Both crossing points sit at z=0.5 plane; check they are within the triangle's XY span.
        for p in [seg.a, seg.b] {
            assert!(p.x >= -0.01 && p.x <= 1.01);
            assert!(p.y >= -0.01 && p.y <= 1.01);
        }
    }

    #[test]
    fn no_cross_when_above() {
        let v = [
            Vec3::new(0.0, 0.0, 2.0),
            Vec3::new(1.0, 0.0, 2.0),
            Vec3::new(0.0, 1.0, 3.0),
        ];
        assert!(intersect_triangle_z(&v, 0.5).is_none());
    }
}
