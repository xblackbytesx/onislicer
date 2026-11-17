// SPDX-License-Identifier: AGPL-3.0-or-later
//! Finding what a ray hits.

use glam::Vec3;
use oni_scene::{Object, ObjectId};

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
pub fn pick<'a>(objects: impl IntoIterator<Item = &'a Object>, o: Vec3, d: Vec3) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    for obj in objects {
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

/// The point of triangle `a b c` nearest to `p` (Ericson, Real-Time Collision Detection 5.1.5).
fn closest_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let (ab, ac, ap) = (b - a, c - a, p - a);
    let (d1, d2) = (ab.dot(ap), ac.dot(ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = p - b;
    let (d3, d4) = (ab.dot(bp), ac.dot(bp));
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return a + ab * (d1 / (d1 - d3));
    }
    let cp = p - c;
    let (d5, d6) = (ab.dot(cp), ac.dot(cp));
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return a + ac * (d2 / (d2 - d6));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        return b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)));
    }
    let denom = 1.0 / (va + vb + vc);
    a + ab * (vb * denom) + ac * (vc * denom)
}

/// The point on `obj`'s surface nearest to world `p`.
pub fn closest_on_surface(obj: &Object, p: Vec3) -> Option<Vec3> {
    let t = obj.transform();
    let mut best: Option<(f32, Vec3)> = None;
    for tri in &obj.mesh().triangles {
        let [a, b, c] = tri.vertices.map(|v| t.transform_point3(v));
        let q = closest_on_triangle(p, a, b, c);
        let d2 = (q - p).length_squared();
        if best.is_none_or(|(bd, _)| d2 < bd) {
            best = Some((d2, q));
        }
    }
    best.map(|(_, q)| q)
}

/// The shortest straight way from world `from`, a point inside `obj`, to the open air: where it
/// leaves the model and the unit direction it travels. Every wall on the way counts, so a point
/// in a cavity that is part of the mesh is led out through the outer surface, not to the
/// cavity's own wall. `upward` keeps to directions that rise (a vent belongs at the top of a
/// pocket). Ways out through the face resting on the plate are not offered.
pub fn way_out(obj: &Object, from: Vec3, upward: bool) -> Option<(Vec3, Vec3)> {
    const DIRECTIONS: usize = 128;
    let t = obj.transform();
    let inv = t.inverse();
    let lo = inv.transform_point3(from);
    let golden = std::f32::consts::PI * (3.0 - 5.0_f32.sqrt());
    let mut best: Option<(f32, Vec3)> = None;
    for i in 0..DIRECTIONS {
        // A Fibonacci sphere: evenly spread, no randomness.
        let z = 1.0 - 2.0 * (i as f32 + 0.5) / DIRECTIONS as f32;
        let (r, a) = ((1.0 - z * z).sqrt(), golden * i as f32);
        let d = Vec3::new(r * a.cos(), r * a.sin(), z);
        if upward && d.z < 0.35 {
            continue;
        }
        let ld = inv.transform_vector3(d);
        // The last surface crossed is the one that opens to the outside.
        let far = obj
            .mesh()
            .triangles
            .iter()
            .filter_map(|tri| ray_triangle(lo, ld, &tri.vertices))
            .fold(None, |m: Option<f32>, x| Some(m.map_or(x, |m| m.max(x))));
        let Some(far) = far else { continue };
        if (from + d * far).z < 1.0 {
            continue;
        }
        if best.is_none_or(|(b, _)| far < b) {
            best = Some((far, d));
        }
    }
    best.map(|(far, d)| (from + d * far, d))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::Primitive;
    use oni_scene::{Editor, Placement};

    /// From off-centre inside a cube standing on the plate, the way out is through the nearest
    /// side wall, and never through the face on the plate.
    #[test]
    fn the_way_out_is_through_the_nearest_wall_but_not_the_plate() {
        let mut e = Editor::new();
        e.set_auto_check(false);
        let id = e
            .add_mesh("cube", Primitive::Cube.build(20.0), Placement::default())
            .unwrap();
        let o = e.scene().get(id).unwrap();
        let c = o.pivot();
        let (min_z, max_z) = (0.0, 20.0);
        // Near the +X wall.
        let from = Vec3::new(c.x + 7.0, c.y, (min_z + max_z) * 0.5);
        let (exit, dir) = way_out(o, from, false).unwrap();
        assert!(dir.x > 0.9, "{dir}");
        assert!((exit.x - (c.x + 10.0)).abs() < 0.05, "{exit}");
        // Near the bottom: the plate face is nearest, but the hole goes out a side.
        let from = Vec3::new(c.x, c.y + 4.0, 2.0);
        let (exit, _) = way_out(o, from, false).unwrap();
        assert!(exit.z >= 1.0, "{exit}");
        // A vent rises.
        let (exit, dir) = way_out(o, from, true).unwrap();
        assert!(dir.z >= 0.35 && exit.z > from.z);
        // And the nearest surface point to something outside is on the face it is beside.
        let q = closest_on_surface(o, Vec3::new(c.x + 30.0, c.y + 1.0, 5.0)).unwrap();
        assert!((q - Vec3::new(c.x + 10.0, c.y + 1.0, 5.0)).length() < 1e-3);
    }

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
        let hit = pick(e.scene().objects(), Vec3::new(-50.0, 0.0, 10.0), Vec3::X).unwrap();
        assert_eq!(hit.object, near);
        assert!(hit.point.x > 12.0 && hit.point.x < 16.0, "{}", hit.point);
        assert!(
            (hit.t - (hit.point.x + 50.0)).abs() < 1e-3,
            "t is a world distance"
        );
        // From the other side the far cube comes first.
        let hit = pick(e.scene().objects(), Vec3::new(150.0, 0.0, 10.0), -Vec3::X).unwrap();
        assert_eq!(hit.object, far);
        // Over the top of both: nothing.
        assert!(pick(e.scene().objects(), Vec3::new(-50.0, 0.0, 25.0), Vec3::X).is_none());
    }
}
