// SPDX-License-Identifier: AGPL-3.0-or-later
//! The infill lattice around drain holes.
//!
//! A drain hole goes on into the cavity past the wall, and erases what it meets there. A strut it
//! cuts through leaves its upper piece hanging in the air, and a strut that ended on the drilled
//! wall has nothing left to stand on. Both print as islands, inside the model where no support can
//! reach. So a strut that touches a hole is left out from joint to joint.
//!
//! **What remains always stands on something.** Every joint has three struts going down, one per
//! axis (a level one counts as going down to one side), and needs only one of them. A joint that
//! loses all three takes the struts above it along, and so on up. That cannot run away: a joint can
//! only lose all three inside the box around the holes, because from outside it at least one of the
//! three directions leads clear of them.

use crate::model::{DrainHole, Infill};
use glam::{IVec3, Mat4, Vec3};
use rustc_hash::FxHashSet;

/// Kept between a hole and the struts that stay (mm), so that no sliver of one is shaved off at
/// the size of a pixel.
const CLEARANCE_MM: f32 = 0.1;

const AXES: [IVec3; 3] = [IVec3::X, IVec3::Y, IVec3::Z];

/// An [`Infill`] with the struts left out that a model's drain holes would cut.
#[derive(Debug, Clone)]
pub struct InfillField {
    infill: Infill,
    /// Struts left out: the joint at their lower index, and the axis they run along.
    struts: FxHashSet<(IVec3, usize)>,
    /// Joints with nothing left to stand on.
    joints: FxHashSet<IVec3>,
    /// Every strut and joint left out lies within these joints.
    lo: IVec3,
    hi: IVec3,
}

impl InfillField {
    /// `transform` takes the model's own frame, which the lattice lives in, to the world, which the
    /// holes live in.
    pub fn new(infill: Infill, transform: &Mat4, holes: &[DrainHole]) -> Self {
        let mut field = Self {
            infill,
            struts: FxHashSet::default(),
            joints: FxHashSet::default(),
            lo: IVec3::MAX,
            hi: IVec3::MIN,
        };
        for hole in holes {
            field.cut(transform, hole);
        }
        field.drop_unsupported(transform);
        for &(n, axis) in &field.struts {
            field.lo = field.lo.min(n);
            field.hi = field.hi.max(n + AXES[axis]);
        }
        field
    }

    /// Leaves out every strut `hole` touches.
    fn cut(&mut self, transform: &Mat4, hole: &DrainHole) {
        let cell = self.infill.cell();
        let to_local = transform.inverse();
        if !to_local.is_finite() {
            return;
        }
        // The model's scale stretches the struts along with it.
        let stretch = AXES
            .map(|a| transform.transform_vector3(a.as_vec3()).length())
            .into_iter()
            .fold(0.0, f32::max);
        let reach = hole.radius_mm.max(0.0) + self.infill.radius() * stretch + CLEARANCE_MM;

        // The joints around the hole, from the corners of the box around it.
        let (a, b) = (hole.a.min(hole.b) - reach, hole.a.max(hole.b) + reach);
        let (mut lo, mut hi) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for i in 0..8 {
            let pick = |bit: i32, a: f32, b: f32| if i & bit == 0 { a } else { b };
            let corner = Vec3::new(pick(1, a.x, b.x), pick(2, a.y, b.y), pick(4, a.z, b.z));
            let p = to_local.transform_point3(corner) / cell;
            lo = lo.min(p);
            hi = hi.max(p);
        }
        let (lo, hi) = (lo.floor().as_ivec3() - 1, hi.ceil().as_ivec3());

        for x in lo.x..=hi.x {
            for y in lo.y..=hi.y {
                for z in lo.z..=hi.z {
                    let n = IVec3::new(x, y, z);
                    let from = transform.transform_point3(n.as_vec3() * cell);
                    for (axis, step) in AXES.into_iter().enumerate() {
                        let to = transform.transform_point3((n + step).as_vec3() * cell);
                        if segment_distance(from, to, hole.a, hole.b) < reach {
                            self.struts.insert((n, axis));
                        }
                    }
                }
            }
        }
    }

    /// Leaves out the joints that have lost all three struts going down, and the struts above them.
    fn drop_unsupported(&mut self, transform: &Mat4) {
        let up = AXES.map(|a| {
            if transform.transform_vector3(a.as_vec3()).z < 0.0 {
                -a
            } else {
                a
            }
        });
        // The strut from joint `n` along `axis`, to the joint `by` further on.
        let strut = |n: IVec3, axis: usize, by: IVec3| (n.min(n + by), axis);

        let mut check: Vec<IVec3> = self
            .struts
            .iter()
            .flat_map(|&(n, axis)| [n, n + AXES[axis]])
            .collect();
        while let Some(n) = check.pop() {
            let stands = (0..3).any(|i| !self.struts.contains(&strut(n, i, -up[i])));
            if stands || !self.joints.insert(n) {
                continue;
            }
            for (i, &by) in up.iter().enumerate() {
                self.struts.insert(strut(n, i, by));
                check.push(n + by);
            }
        }
    }

    /// Is `p`, in the model's own frame, inside a strut that prints?
    pub fn is_solid(&self, p: Vec3) -> bool {
        self.infill.is_solid(p) && (self.struts.is_empty() || self.is_kept(p))
    }

    /// Whether a point of the lattice belongs to a strut or joint that was not left out.
    fn is_kept(&self, p: Vec3) -> bool {
        let q = p / self.infill.cell();
        let joint = q.round().as_ivec3();
        if joint.cmplt(self.lo).any() || joint.cmpgt(self.hi).any() {
            return true;
        }
        let off = (q - joint.as_vec3()) * self.infill.cell();
        let r2 = self.infill.radius().powi(2);
        // A joint is round, so that the struts that stay meet in one without a flat end.
        if off.length_squared() < r2 && !self.joints.contains(&joint) {
            return true;
        }
        (0..3).any(|axis| {
            let across = off.length_squared() - off[axis] * off[axis];
            let mut n = joint;
            n[axis] = q[axis].floor() as i32;
            across < r2 && !self.struts.contains(&(n, axis))
        })
    }
}

/// Shortest distance between the segments `a → b` and `c → d`.
fn segment_distance(a: Vec3, b: Vec3, c: Vec3, d: Vec3) -> f32 {
    let (u, v, w) = (b - a, d - c, a - c);
    let (uu, vv, uv) = (u.length_squared(), v.length_squared(), u.dot(v));
    let (uw, vw) = (u.dot(w), v.dot(w));
    let along = |t: f32| t.clamp(0.0, 1.0);
    let or_zero = |n: f32, d: f32| if d > 1e-9 { n / d } else { 0.0 };
    // Closest on the two lines, then each end clamped to its segment in turn.
    let s = along(or_zero(uv * vw - vv * uw, uu * vv - uv * uv));
    let t = along(or_zero(uv * s + vw, vv));
    let s = along(or_zero(uv * t - uw, uu));
    (w + u * s - v * t).length()
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{EulerRot, Quat};

    const HOLE: DrainHole = DrainHole {
        a: Vec3::new(1.0, 2.0, -9.0),
        b: Vec3::new(2.0, 1.0, 9.0),
        radius_mm: 3.0,
    };

    fn turned(x: f32, y: f32, z: f32) -> Mat4 {
        let [x, y, z] = [x, y, z].map(f32::to_radians);
        Mat4::from_quat(Quat::from_euler(EulerRot::XYZ, x, y, z))
    }

    #[test]
    fn distance_between_segments() {
        let d = |a: [f32; 3], b: [f32; 3], c: [f32; 3], e: [f32; 3]| {
            segment_distance(a.into(), b.into(), c.into(), e.into())
        };
        let x = ([0.0; 3], [4.0, 0.0, 0.0]);
        // Crossing, parallel, end to end, and a point.
        assert_eq!(d(x.0, x.1, [2.0, -1.0, 3.0], [2.0, 1.0, 3.0]), 3.0);
        assert_eq!(d(x.0, x.1, [1.0, 2.0, 0.0], [9.0, 2.0, 0.0]), 2.0);
        assert_eq!(d(x.0, x.1, [7.0, 4.0, 0.0], [7.0, 9.0, 0.0]), 5.0);
        assert_eq!(d(x.0, x.1, [1.0, 1.0, 0.0], [1.0, 1.0, 0.0]), 1.0);
    }

    /// Without a hole nothing changes, and with one only what is near it does.
    #[test]
    fn only_struts_at_the_hole_are_left_out() {
        let infill = Infill::default();
        let t = turned(18.0, 27.0, 5.0);
        let whole = InfillField::new(infill, &t, &[]);
        let cut = InfillField::new(infill, &t, &[HOLE]);
        let mut left_out = 0;
        for i in 0..60 * 60 * 60 {
            let world = Vec3::new((i % 60) as f32, (i / 60 % 60) as f32, (i / 3600) as f32) - 30.0;
            let p = t.inverse().transform_point3(world);
            assert_eq!(whole.is_solid(p), infill.is_solid(p));
            let near = segment_distance(world, world, HOLE.a, HOLE.b);
            if near < HOLE.radius_mm {
                assert!(!cut.is_solid(p), "a strut is left in the hole at {world}");
            } else if near > HOLE.radius_mm + 3.0 * infill.cell_mm {
                assert_eq!(cut.is_solid(p), infill.is_solid(p), "changed at {world}");
            }
            left_out += usize::from(infill.is_solid(p) && !cut.is_solid(p));
        }
        assert!(left_out > 0);
    }

    /// Every joint that stays has a strut going down that stays too, whichever way the model lies.
    #[test]
    fn what_remains_stands_on_something() {
        for (x, y, z) in [
            (0.0, 0.0, 0.0),
            (-30.0, 0.0, 0.0),
            (18.0, 27.0, 0.0),
            (180.0, 45.0, 10.0),
        ] {
            let t = turned(x, y, z);
            let f = InfillField::new(Infill::default(), &t, &[HOLE]);
            let up = |axis: usize| t.transform_vector3(AXES[axis].as_vec3()).z >= 0.0;
            for &(n, axis) in &f.struts {
                for joint in [n, n + AXES[axis]] {
                    let stands = (0..3).any(|i| {
                        let below = if up(i) { joint - AXES[i] } else { joint };
                        !f.struts.contains(&(below, i))
                    });
                    assert_eq!(stands, !f.joints.contains(&joint), "{joint} at {x} {y} {z}");
                }
            }
        }
    }
}
