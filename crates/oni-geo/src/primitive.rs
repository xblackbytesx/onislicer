// SPDX-License-Identifier: AGPL-3.0-or-later
//! Built-in primitive shapes, generated procedurally.
//!
//! **Why code and not shipped STLs.** A generated primitive is watertight and outward-wound *by
//! construction*, costs no repository bytes, and re-tessellates to whatever smoothness we want later.
//! A bundled binary would be none of those — and a shipped model that trips our own mesh-health check
//! would be an embarrassing first impression.
//!
//! **The set is chosen for resin, not for geometry class.** Beyond the obvious baselines, each shape
//! is the simplest thing that produces one of the failures the pre-flight looks for, so "show me what
//! a suction cup is" stops requiring you to go find a model:
//!
//! - [`Primitive::Dome`] — a shell resting rim-down. The plate seals it while it prints, so it is a
//!   suction cup; raised on supports it is not, because resin flows in from below.
//! - [`Primitive::Tube`] — a vertical bore. Open at both ends once finished, but standing on the
//!   plate it is a suction cup all the way up.
//! - [`Primitive::Sphere`] — overhanging in every direction with a single tangent point on the plate;
//!   the canonical "this needs supports". Hollow it and the enclosed void is a resin trap, which is
//!   why there is no separate hollow-sphere primitive — the app's own Hollow button makes one, and
//!   walking that path teaches more than a pre-made shape.
//!
//! Everything except the cube is a **surface of revolution**, so one `revolve` covers the lot: the
//! profile is a polyline in the `(r, z)` half-plane, either open with both ends on the axis (a
//! genus-0 solid, poles collapsing to single vertices) or a closed loop clear of the axis (a genus-1
//! tube).

use crate::mesh::{Mesh, Triangle};
use glam::{Vec2, Vec3};

/// Radial subdivisions. At a 10 mm radius the chord error is ~12 µm — under one pixel on a 12K
/// panel (19–24 µm), so the facets can't print. Matches the reasoning behind the raft hull's 32
/// points and the support columns' 24 segments.
const RADIAL: usize = 64;
/// Subdivisions along a quarter-circle profile arc.
const ARC: usize = 24;
/// Radii at or below this count as "on the axis", where a ring collapses to a single vertex.
const AXIS_EPS: f32 = 1e-6;

/// A built-in shape. `size_mm` is the nominal bounding size — an edge, a diameter, a height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Primitive {
    Cube,
    Sphere,
    Cylinder,
    Cone,
    Tube,
    Dome,
}

impl Primitive {
    pub const ALL: [Primitive; 6] = [
        Primitive::Cube,
        Primitive::Sphere,
        Primitive::Cylinder,
        Primitive::Cone,
        Primitive::Tube,
        Primitive::Dome,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Primitive::Cube => "Cube",
            Primitive::Sphere => "Sphere",
            Primitive::Cylinder => "Cylinder",
            Primitive::Cone => "Cone",
            Primitive::Tube => "Tube",
            Primitive::Dome => "Dome",
        }
    }

    /// What the shape is *for* — every one of these earns its place by exercising something.
    pub fn hint(self) -> &'static str {
        match self {
            Primitive::Cube => "Flat on the plate, no overhangs — the baseline that should need no supports.",
            Primitive::Sphere => "Overhangs in every direction on a single tangent point: the canonical support test. Hollow it to make a resin trap.",
            Primitive::Cylinder => "Vertical walls with a flat top and base — a clean exposure and dimensional-accuracy test.",
            Primitive::Cone => "A flat base rising to a point: the tip is where under-exposure and stepping show up first.",
            Primitive::Tube => "A bore straight through. Standing on the plate it is a suction cup while it prints; raise it on supports and it is not.",
            Primitive::Dome => "A shell resting rim-down. On the plate it is a suction cup; raise it on supports and resin can flow in from below.",
        }
    }

    /// Build the shape, sized so its bounding box is roughly `size_mm` across.
    pub fn build(self, size_mm: f32) -> Mesh {
        let s = size_mm.max(0.1);
        let r = s * 0.5;
        match self {
            Primitive::Cube => cube(Vec3::splat(s)),
            Primitive::Sphere => sphere(r),
            Primitive::Cylinder => cylinder(r, s),
            Primitive::Cone => cone(r, s),
            // A tenth-diameter wall keeps the bore obviously open at any size.
            Primitive::Tube => tube(r, r - s * 0.1, s),
            Primitive::Dome => dome(r, s * 0.08),
        }
    }
}

/// Axis-aligned box centered on the origin.
pub fn cube(size: Vec3) -> Mesh {
    let h = size.abs().max(Vec3::splat(1e-3)) * 0.5;
    let v = [
        Vec3::new(-h.x, -h.y, -h.z),
        Vec3::new(h.x, -h.y, -h.z),
        Vec3::new(h.x, h.y, -h.z),
        Vec3::new(-h.x, h.y, -h.z),
        Vec3::new(-h.x, -h.y, h.z),
        Vec3::new(h.x, -h.y, h.z),
        Vec3::new(h.x, h.y, h.z),
        Vec3::new(-h.x, h.y, h.z),
    ];
    #[rustfmt::skip]
    let faces = [
        [0, 2, 1], [0, 3, 2], // -Z
        [4, 5, 6], [4, 6, 7], // +Z
        [0, 1, 5], [0, 5, 4], // -Y
        [2, 3, 7], [2, 7, 6], // +Y
        [1, 2, 6], [1, 6, 5], // +X
        [0, 4, 7], [0, 7, 3], // -X
    ];
    Mesh::new(
        faces
            .iter()
            .map(|f| Triangle::new(v[f[0]], v[f[1]], v[f[2]]))
            .collect(),
    )
}

/// Sphere of radius `r`, centered on the origin.
pub fn sphere(r: f32) -> Mesh {
    let r = r.max(1e-3);
    let n = ARC * 2;
    // Pole to pole along a meridian; both ends sit on the axis and collapse to single vertices.
    let profile: Vec<Vec2> = (0..=n)
        .map(|i| {
            let a = std::f32::consts::PI * (i as f32 / n as f32) - std::f32::consts::FRAC_PI_2;
            Vec2::new(r * a.cos(), r * a.sin())
        })
        .collect();
    revolve(&profile, RADIAL, false)
}

/// Cylinder of radius `r` and height `h`, base on `z = 0`.
pub fn cylinder(r: f32, h: f32) -> Mesh {
    let (r, h) = (r.max(1e-3), h.max(1e-3));
    revolve(
        &[
            Vec2::new(0.0, 0.0),
            Vec2::new(r, 0.0),
            Vec2::new(r, h),
            Vec2::new(0.0, h),
        ],
        RADIAL,
        false,
    )
}

/// Cone of base radius `r` and height `h`, base on `z = 0`.
pub fn cone(r: f32, h: f32) -> Mesh {
    let (r, h) = (r.max(1e-3), h.max(1e-3));
    revolve(
        &[Vec2::new(0.0, 0.0), Vec2::new(r, 0.0), Vec2::new(0.0, h)],
        RADIAL,
        false,
    )
}

/// Open-ended tube: outer radius `r_out`, inner `r_in`, height `h`, base on `z = 0`.
///
/// Genus 1 — the profile is a closed rectangle clear of the axis, so the bore runs right through.
pub fn tube(r_out: f32, r_in: f32, h: f32) -> Mesh {
    let r_out = r_out.max(1e-3);
    let r_in = r_in.clamp(1e-4, r_out * 0.98);
    let h = h.max(1e-3);
    revolve(
        &[
            Vec2::new(r_in, 0.0),
            Vec2::new(r_out, 0.0),
            Vec2::new(r_out, h),
            Vec2::new(r_in, h),
        ],
        RADIAL,
        true,
    )
}

/// Hemispherical shell of outer radius `r` and wall `wall`, rim on `z = 0`, opening **downward**.
///
/// One closed surface, not a sphere with a sphere inside it: the profile runs down the outside, in
/// across the rim, and back up the inside, so a single revolve produces the whole shell. That
/// matters — a `SceneObject` holds one mesh and the slicer fills even-odd, so a self-overlapping
/// merge of separate solids would XOR-cancel into voids rather than union.
pub fn dome(r: f32, wall: f32) -> Mesh {
    let r = r.max(1e-3);
    let wall = wall.clamp(1e-3, r * 0.9);
    let ri = r - wall;
    let arc = |rad: f32, i: usize, n: usize| {
        let a = std::f32::consts::FRAC_PI_2 * (i as f32 / n as f32);
        Vec2::new(rad * a.cos(), rad * a.sin())
    };
    // Down the *inside* first, out across the rim, then back up the outside. The direction is not
    // arbitrary: `revolve`'s winding rule assumes the profile keeps the material on its left, and
    // running this one the intuitive way (outside first) traverses it the other way round, which
    // hands back a dome with every normal inverted.
    let mut profile: Vec<Vec2> = (0..=ARC).map(|i| arc(ri, ARC - i, ARC)).collect();
    profile.extend((0..=ARC).map(|i| arc(r, i, ARC)));
    revolve(&profile, RADIAL, false)
}

/// Revolve a `(r, z)` profile about the Z axis.
///
/// `loop_closed` treats the profile as a cycle (genus 1, must stay clear of the axis); otherwise it
/// is an open polyline whose two ends must lie on the axis, where the ring degenerates to a single
/// vertex and the quad becomes one triangle.
fn revolve(profile: &[Vec2], seg: usize, loop_closed: bool) -> Mesh {
    let n = profile.len();
    if n < 2 || seg < 3 {
        return Mesh::new(Vec::new());
    }
    let at = |p: Vec2, j: usize| {
        let a = std::f32::consts::TAU * ((j % seg) as f32) / seg as f32;
        Vec3::new(p.x * a.cos(), p.x * a.sin(), p.y)
    };
    let spans = if loop_closed { n } else { n - 1 };
    let mut tris = Vec::with_capacity(spans * seg * 2);
    for i in 0..spans {
        let (a, b) = (profile[i], profile[(i + 1) % n]);
        let (a_axis, b_axis) = (a.x <= AXIS_EPS, b.x <= AXIS_EPS);
        if a_axis && b_axis {
            continue; // a segment lying on the axis sweeps no surface
        }
        for j in 0..seg {
            let (v00, v01) = (at(a, j), at(a, j + 1));
            let (v10, v11) = (at(b, j), at(b, j + 1));
            if a_axis {
                tris.push(Triangle::new(v00, v11, v10));
            } else if b_axis {
                tris.push(Triangle::new(v00, v01, v10));
            } else {
                tris.push(Triangle::new(v00, v11, v10));
                tris.push(Triangle::new(v00, v01, v11));
            }
        }
    }
    Mesh::new(tris)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shipped primitive that our own health check flags would be a poor first impression — and
    /// these are also the fixtures the rest of the workspace tests against, so "clean" has to be
    /// true by construction rather than by repair.
    #[test]
    fn every_primitive_is_a_clean_outward_solid() {
        for p in Primitive::ALL {
            let m = p.build(20.0);
            let h = crate::analyze(&m);
            assert!(h.is_clean(), "{} is not a clean manifold: {h:?}", p.label());
            // Outward winding, so `signed_volume` (and every volume/weight/cost figure downstream
            // of it) comes out positive rather than silently negated.
            assert!(
                m.signed_volume() > 0.0,
                "{} is wound inward: volume {}",
                p.label(),
                m.signed_volume()
            );
        }
    }

    #[test]
    fn primitives_honour_their_nominal_size() {
        for p in Primitive::ALL {
            let bb = p.build(20.0).aabb().expect("primitive has no extent");
            let s = bb.size();
            let longest = s.x.max(s.y).max(s.z);
            assert!(
                (longest - 20.0).abs() < 0.2,
                "{} is {longest:.2} mm across, expected ~20",
                p.label()
            );
        }
    }

    /// The dome is a *shell*, which is the entire reason it can make a suction cup. A solid hemisphere
    /// would just be a lump, so pin the cavity by volume: a thin shell holds far less than the solid
    /// it encloses.
    #[test]
    fn the_dome_is_hollow_not_a_lump() {
        let m = Primitive::Dome.build(20.0);
        let solid_hemisphere = 2.0 / 3.0 * std::f32::consts::PI * 10.0f32.powi(3);
        let v = m.signed_volume();
        assert!(
            v < solid_hemisphere * 0.5,
            "dome volume {v:.0} is not shell-like against a {solid_hemisphere:.0} solid hemisphere"
        );
        assert!(v > 0.0, "dome has no material at all");
    }

    /// The tube's bore has to run right through.
    #[test]
    fn the_tube_is_open_at_both_ends() {
        let m = Primitive::Tube.build(20.0);
        let bb = m.aabb().unwrap();
        // Nothing on the axis at any height: a capped end would put material there.
        for t in &m.triangles {
            for v in t.vertices {
                let r = (v.x * v.x + v.y * v.y).sqrt();
                if v.z > bb.min.z + 0.1 && v.z < bb.max.z - 0.1 {
                    assert!(r > 1e-3, "tube has material on its axis at z={}", v.z);
                }
            }
        }
    }
}
