// SPDX-License-Identifier: AGPL-3.0-or-later
//! Finding what a ray hits.

use glam::Vec3;
use oni_scene::{ObjectId, Scene};

/// Where a ray met an object.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub object: ObjectId,
    /// World position of the hit (mm).
    pub point: Vec3,
    /// Unit normal of the surface there, world space, pointing out of the model.
    pub normal: Vec3,
    /// Distance along the ray.
    pub t: f32,
}

/// Möller–Trumbore: distance along the ray to the triangle, if it is hit from either side.
pub fn ray_triangle(o: Vec3, d: Vec3, tri: &[Vec3; 3]) -> Option<f32> {
    let (e1, e2) = (tri[1] - tri[0], tri[2] - tri[0]);
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let s = o - tri[0];
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = d.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv;
    (t > 1e-6).then_some(t)
}

/// Slab test against an axis-aligned box.
fn ray_hits_box(o: Vec3, d: Vec3, min: Vec3, max: Vec3) -> bool {
    let inv = d.recip();
    let (t0, t1) = ((min - o) * inv, (max - o) * inv);
    let near = t0.min(t1).max_element();
    let far = t0.max(t1).min_element();
    far >= near.max(0.0)
}

/// The nearest object surface along the ray from `o` in direction `d` (unit length).
///
/// The ray is taken into each object's own frame, so no mesh is transformed or copied; a box test
/// in that frame skips the objects the ray is nowhere near.
pub fn pick(scene: &Scene, o: Vec3, d: Vec3) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    for obj in scene.objects() {
        if obj.mesh().is_empty() {
            continue;
        }
        let (c, half) = (obj.asset().center, obj.asset().size_mm * 0.5);
        let bb = (c - half, c + half);
        let t = obj.transform();
        let inv = t.inverse();
        // An affine map keeps points on the ray in order, so `t` means the same in both frames
        // as long as the direction is left unnormalized.
        let (lo, ld) = (inv.transform_point3(o), inv.transform_vector3(d));
        if !ray_hits_box(lo, ld, bb.0, bb.1) {
            continue;
        }
        for tri in &obj.mesh().triangles {
            if let Some(hit_t) = ray_triangle(lo, ld, &tri.vertices) {
                if best.is_none_or(|b| hit_t < b.t) {
                    // The normal from the triangle as placed, so it is right under any scale.
                    let w = tri.vertices.map(|v| t.transform_point3(v));
                    let mut normal = (w[1] - w[0]).cross(w[2] - w[0]).normalize_or_zero();
                    if !obj.asset().health.inconsistent_winding && normal.dot(d) > 0.0 {
                        // Hit from behind (looking out through a wall): still report the side
                        // that faces the viewer, which is the side a tool acts on.
                        normal = -normal;
                    }
                    best = Some(Hit {
                        object: obj.id(),
                        point: o + d * hit_t,
                        normal,
                        t: hit_t,
                    });
                }
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::Primitive;
    use oni_scene::{Editor, Placement};

    #[test]
    fn the_nearest_object_along_the_ray_is_picked() {
        let mut e = Editor::new();
        e.set_auto_check(false);
        let at = |x: f32| Placement {
            pos_mm: [x, 0.0, 0.0],
            rot_deg: [0.0, 0.0, 30.0],
            scale_pct: [100.0, 100.0, 200.0],
        };
        let near = e
            .add_mesh("near", Primitive::Cube.build(10.0), at(20.0))
            .unwrap();
        let far = e
            .add_mesh("far", Primitive::Cube.build(10.0), at(60.0))
            .unwrap();
        // Along +X at mid height of the (20 mm tall) cubes.
        let hit = pick(e.scene(), Vec3::new(-50.0, 0.0, 10.0), Vec3::X).unwrap();
        assert_eq!(hit.object, near);
        assert!(hit.point.x > 12.0 && hit.point.x < 16.0, "{}", hit.point);
        assert!(
            (hit.t - (hit.point.x + 50.0)).abs() < 1e-3,
            "t is a world distance"
        );
        // From the other side the far cube comes first.
        let hit = pick(e.scene(), Vec3::new(150.0, 0.0, 10.0), -Vec3::X).unwrap();
        assert_eq!(hit.object, far);
        // Over the top of both: nothing.
        assert!(pick(e.scene(), Vec3::new(-50.0, 0.0, 25.0), Vec3::X).is_none());
    }
}
