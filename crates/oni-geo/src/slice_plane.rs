// SPDX-License-Identifier: AGPL-3.0-or-later
//! Plane-mesh intersection primitive.
//!
//! For MSLA slicing we intersect the mesh with a horizontal plane `z = plane_z` and collect
//! the 2D segments where each triangle crosses. The slicer then scanline-fills those segments.

use glam::{Vec2, Vec3};

/// A 2D line segment (the cross-section of one triangle with a slicing plane), in the same
/// XY units as the mesh (millimeters).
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
/// **The segment is oriented by the triangle's winding**: `a` lies on the edge that leaves the
/// upper side of the plane (above → below, walking the vertices in order) and `b` on the edge that
/// comes back up. That direction is a fixed rotation of the face normal's XY projection, so every
/// triangle of a consistently wound surface yields segments running the same way around the
/// cross-section contour. A winding-number fill depends on this; an even-odd fill ignores it.
/// Decided from the vertex order alone, never from a computed normal, so a sliver whose normal is
/// numerically noise still gets the right direction.
///
/// Convention: a vertex with `d == 0` counts as *above* the plane. Every caller uses the same
/// rule, so a fill stays consistent; what it decides is a flat face lying exactly on the cut
/// (common in CAD: at 20 µm layers 5.65 mm is a layer's middle). Material that **ends** on the cut
/// is cured on that layer, material that **starts** on it waits for the next: the way Lychee
/// breaks the tie, measured on its own file (4 of 4 faces, 2026-12-04). It is the limit of cutting
/// an infinitesimal distance lower, without moving the cut itself: a real offset, even half a
/// micron, shifts every sloped outline and cost more agreement than the ties gained.
pub fn intersect_triangle_z(v: &[Vec3; 3], plane_z: f32) -> Option<Segment2> {
    let d = [v[0].z - plane_z, v[1].z - plane_z, v[2].z - plane_z];

    // Quick reject: entirely above or entirely below.
    if (d[0] >= 0.0 && d[1] >= 0.0 && d[2] >= 0.0) || (d[0] < 0.0 && d[1] < 0.0 && d[2] < 0.0) {
        return None;
    }

    // A triangle that straddles the plane has exactly one edge going down through it and one
    // coming back up (the third stays on one side).
    let mut down: Option<Vec2> = None;
    let mut up: Option<Vec2> = None;

    for (i, j) in [(0usize, 1usize), (1, 2), (2, 0)] {
        let above_i = d[i] >= 0.0;
        let above_j = d[j] >= 0.0;
        if above_i != above_j {
            // Edge crosses the plane.
            let t = d[i] / (d[i] - d[j]);
            let p = v[i].lerp(v[j], t);
            let p = Vec2::new(p.x, p.y);
            if above_i {
                down = Some(p);
            } else {
                up = Some(p);
            }
        }
    }

    match (down, up) {
        (Some(a), Some(b)) => Some(Segment2 { a, b }),
        // Unreachable after the quick reject above; kept so a NaN vertex yields no segment.
        _ => None,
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

    /// The segment direction must follow the winding: reversing a triangle reverses its segment,
    /// and rotating which vertex comes first does not change it. The winding-number fill in
    /// `oni-slice` reads the crossing direction straight off this.
    #[test]
    fn segment_direction_follows_the_winding() {
        let v = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::new(0.0, 1.0, 1.0),
        ];
        let seg = intersect_triangle_z(&v, 0.5).unwrap();
        for rot in 1..3 {
            let r = [v[rot], v[(rot + 1) % 3], v[(rot + 2) % 3]];
            let s = intersect_triangle_z(&r, 0.5).unwrap();
            assert!((s.a - seg.a).length() < 1e-6 && (s.b - seg.b).length() < 1e-6);
        }
        let flipped = [v[0], v[2], v[1]];
        let s = intersect_triangle_z(&flipped, 0.5).unwrap();
        assert!((s.a - seg.b).length() < 1e-6 && (s.b - seg.a).length() < 1e-6);
    }

    /// Walls that end exactly on the cut are cut (their top vertex counts as above); walls that
    /// start on it are not (all three vertices count as above).
    #[test]
    fn a_vertex_on_the_plane_counts_as_above() {
        let ends = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 0.5),
        ];
        let seg = intersect_triangle_z(&ends, 0.5).expect("a wall ending on the cut is cut");
        assert!(
            (seg.a - seg.b).length() < 1e-6,
            "it touches in one point: {seg:?}"
        );
        let starts = [
            Vec3::new(0.0, 0.0, 0.5),
            Vec3::new(1.0, 0.0, 0.5),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        assert!(intersect_triangle_z(&starts, 0.5).is_none());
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
