// SPDX-License-Identifier: AGPL-3.0-or-later
//! Areas of a model the user keeps free of automatic supports.
//!
//! An area is a ball around a spot on the surface, in the mesh's own frame. So it follows every
//! move, turn and scale, and stretches with the model when that is scaled unevenly.

use crate::support::{sane_point, SupportPoint, MAX_COORD_MM};
use crate::Mesh;
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};

/// Most areas kept from a file: far more than anyone clicks.
const MAX_AREAS: usize = 1000;

/// One area, in the mesh's own frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BlockedArea {
    /// The spot on the surface in the middle of it.
    pub pos: Vec3,
    /// Unit normal of the surface there, out of the model.
    pub out: Vec3,
    pub radius_mm: f32,
}

impl BlockedArea {
    /// How far a face may turn away from the middle of the area and still be in it (cosine of
    /// 120 degrees). It leaves out the far side of a thin wall, a cape or a blade.
    const FACING: f32 = -0.5;

    fn holds(&self, p: Vec3) -> bool {
        p.distance_squared(self.pos) < self.radius_mm * self.radius_mm
    }

    fn faces(&self, out: Vec3) -> bool {
        out.dot(self.out) > Self::FACING
    }

    /// The areas that are usable, at most [`MAX_AREAS`].
    pub fn sanitized(areas: Vec<Self>) -> Vec<Self> {
        let usable = |a: Self| {
            let out = a.out.normalize_or_zero();
            let size = a.radius_mm.is_finite() && a.radius_mm > 0.0 && a.radius_mm <= MAX_COORD_MM;
            (sane_point(a.pos) && out != Vec3::ZERO && size).then_some(Self { out, ..a })
        };
        areas
            .into_iter()
            .filter_map(usable)
            .take(MAX_AREAS)
            .collect()
    }

    /// The edge of this area on the surface of `mesh`, as line segments in the mesh's frame.
    pub fn outline(&self, mesh: &Mesh) -> Vec<[Vec3; 2]> {
        let mut out = Vec::new();
        let (lo, hi) = (self.pos - self.radius_mm, self.pos + self.radius_mm);
        for t in &mesh.triangles {
            let v = t.vertices;
            let apart = v[0].min(v[1]).min(v[2]).cmpgt(hi) | v[0].max(v[1]).max(v[2]).cmplt(lo);
            // One that is wholly inside has no part of the edge.
            if !apart.any() && !v.iter().all(|p| self.holds(*p)) {
                self.edge_on(v, &mut out);
            }
        }
        out
    }

    /// The part of the edge on one triangle: the arcs of a circle in its plane that are inside.
    fn edge_on(&self, v: [Vec3; 3], out: &mut Vec<[Vec3; 2]>) {
        use std::f32::consts::TAU;
        const STEP: f32 = TAU / 48.0;
        let n = (v[1] - v[0]).cross(v[2] - v[0]).normalize_or_zero();
        if n == Vec3::ZERO || !self.faces(n) {
            return;
        }
        let off = (self.pos - v[0]).dot(n);
        let r2 = self.radius_mm * self.radius_mm - off * off;
        if r2 <= 0.0 {
            return;
        }
        let (center, r) = (self.pos - n * off, r2.sqrt());
        let x = n.any_orthonormal_vector();
        let y = n.cross(x);
        let at = |a: f32| center + (x * a.cos() + y * a.sin()) * r;
        let inside = |p: Vec3| {
            (0..3).all(|i| {
                let (a, b) = (v[i], v[(i + 1) % 3]);
                (b - a).cross(p - a).dot(n) >= 0.0
            })
        };
        // Where the circle crosses the sides of the triangle.
        let mut cuts: Vec<f32> = Vec::new();
        for i in 0..3 {
            let (a, d) = (v[i] - center, v[(i + 1) % 3] - v[i]);
            let (dd, ad, aa) = (d.dot(d), a.dot(d), a.dot(a));
            let root = ad * ad - dd * (aa - r2);
            if dd <= 0.0 || root <= 0.0 {
                continue;
            }
            for t in [-root.sqrt(), root.sqrt()].map(|s| (s - ad) / dd) {
                if (0.0..=1.0).contains(&t) {
                    let p = a + d * t;
                    cuts.push(p.dot(y).atan2(p.dot(x)));
                }
            }
        }
        cuts.sort_by(f32::total_cmp);
        let first = cuts.first().copied().unwrap_or(0.0);
        if cuts.is_empty() {
            cuts.push(first);
        }
        cuts.push(first + TAU);
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if b - a < 1e-6 || !inside(at((a + b) * 0.5)) {
                continue;
            }
            let steps = ((b - a) / STEP).ceil() as usize;
            let on = |i: usize| at(a + (b - a) * i as f32 / steps as f32);
            out.extend((0..steps).map(|i| [on(i), on(i + 1)]));
        }
    }
}

/// The areas blocked on a model where it stands.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BlockedAreas {
    areas: Vec<BlockedArea>,
    transform: Mat4,
    to_mesh: Mat4,
}

impl BlockedAreas {
    /// `transform` places the mesh the areas are on in the world.
    pub fn new(areas: Vec<BlockedArea>, transform: Mat4) -> Self {
        Self {
            areas,
            transform,
            to_mesh: transform.inverse(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }

    /// Would a support holding this point (world) leave its mark in a blocked area? Never for
    /// the wall of a cavity, which nobody sees.
    pub fn touched_by(&self, p: &SupportPoint) -> bool {
        if self.is_empty() || p.internal {
            return false;
        }
        let at = self.to_mesh.transform_point3(p.pos);
        // A normal goes from the world to the mesh by the transpose of the way back.
        let out = self.transform.transpose().transform_vector3(-p.normal);
        let out = out.normalize_or_zero();
        self.areas.iter().any(|a| a.holds(at) && a.faces(out))
    }

    /// Is this place (world), where a support would stand on the model, in a blocked area?
    pub fn stood_on_at(&self, p: Vec3) -> bool {
        let at = self.to_mesh.transform_point3(p);
        self.areas.iter().any(|a| a.holds(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::SupportPointKind;
    use crate::Primitive;

    fn point(pos: Vec3, out: Vec3) -> SupportPoint {
        SupportPoint::with_normal(pos, SupportPointKind::Overhang, -out)
    }

    #[test]
    fn an_area_follows_the_model_and_leaves_the_far_side_of_a_wall_alone() {
        let area = BlockedArea {
            pos: Vec3::ZERO,
            out: Vec3::NEG_Z,
            radius_mm: 2.0,
        };
        // Stretched along X, turned on its side, moved.
        let t = Mat4::from_translation(Vec3::new(50.0, 0.0, 9.0))
            * Mat4::from_rotation_y(std::f32::consts::FRAC_PI_2)
            * Mat4::from_scale(Vec3::new(3.0, 1.0, 1.0));
        let blocked = BlockedAreas::new(vec![area], t);
        let touches = |p: Vec3, out: Vec3| {
            let out = (t.inverse().transpose().transform_vector3(out)).normalize();
            blocked.touched_by(&point(t.transform_point3(p), out))
        };
        assert!(touches(Vec3::new(1.9, 0.0, 0.0), Vec3::NEG_Z));
        assert!(!touches(Vec3::new(2.1, 0.0, 0.0), Vec3::NEG_Z));
        assert!(touches(Vec3::new(1.0, 0.0, 0.5), Vec3::X), "round an edge");
        assert!(!touches(Vec3::new(0.0, 0.0, 0.5), Vec3::Z), "the back");

        let mut inside = point(t.transform_point3(Vec3::ZERO), Vec3::NEG_X);
        inside.internal = true;
        assert!(!blocked.touched_by(&inside));
        // A sharp tip has no normal, and is marked all the same.
        inside.internal = false;
        inside.normal = Vec3::ZERO;
        assert!(blocked.touched_by(&inside));
    }

    /// The outline is one closed line on the surface, on two large triangles as on many small.
    #[test]
    fn the_outline_lies_on_the_surface_at_the_radius() {
        let (cube, ball) = (Primitive::Cube.build(20.0), Primitive::Sphere.build(20.0));
        let on_ball = ball.triangles[ball.triangles.len() / 3].vertices[0];
        let c = cube.aabb().unwrap().center();
        // Over an edge 2 mm away: most of a circle on top, half of a smaller one on the side.
        let (tau, over): (f32, f32) = (std::f32::consts::TAU, 0.4);
        let folded = 5.0 * (tau - 2.0 * over.acos()) + 0.5 * tau * 21.0_f32.sqrt();
        let cases = [
            (
                &cube,
                c + Vec3::new(3.0, 1.0, 10.0),
                Vec3::Z,
                5.0,
                5.0 * tau,
            ),
            (&cube, c + Vec3::new(8.0, 0.0, 10.0), Vec3::Z, 5.0, folded),
            (&ball, on_ball, on_ball.normalize(), 4.0, 4.0 * tau),
        ];
        for (mesh, pos, out, radius_mm, around) in cases {
            let area = BlockedArea {
                pos,
                out,
                radius_mm,
            };
            let line = area.outline(mesh);
            let length: f32 = line.iter().map(|[a, b]| a.distance(*b)).sum();
            assert!(
                length > 0.96 * around && length < 1.001 * around,
                "{length} of {around}"
            );
            for p in line.iter().flatten() {
                assert!((p.distance(pos) - radius_mm).abs() < 1e-3, "{p}");
                let ends = line.iter().flatten().filter(|q| q.distance(*p) < 2e-3);
                assert!(ends.count() >= 2, "a gap at {p}");
            }
        }
    }

    #[test]
    fn unusable_areas_are_dropped() {
        let good = BlockedArea {
            pos: Vec3::ONE,
            out: Vec3::X * 3.0,
            radius_mm: 1.0,
        };
        let bad = [
            BlockedArea {
                pos: Vec3::splat(1e30),
                ..good
            },
            BlockedArea {
                out: Vec3::ZERO,
                ..good
            },
            BlockedArea {
                radius_mm: -1.0,
                ..good
            },
            good,
        ];
        let kept = BlockedArea::sanitized(bad.to_vec());
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].out, Vec3::X);
    }
}
