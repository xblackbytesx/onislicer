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
    /// The project mascot. Not a geometric primitive, but it lives here because it is built the
    /// same way — a lathe with relief — and it belongs in the same "add something to the plate" menu.
    Daruma,
}

impl Primitive {
    pub const ALL: [Primitive; 7] = [
        Primitive::Cube,
        Primitive::Sphere,
        Primitive::Cylinder,
        Primitive::Cone,
        Primitive::Tube,
        Primitive::Dome,
        Primitive::Daruma,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Primitive::Cube => "Cube",
            Primitive::Sphere => "Sphere",
            Primitive::Cylinder => "Cylinder",
            Primitive::Cone => "Cone",
            Primitive::Tube => "Tube",
            Primitive::Dome => "Dome",
            Primitive::Daruma => "Daruma",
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
            Primitive::Daruma => "The mascot. Stands without supports at 45°, and its real form is a hollow shell — a good end-to-end test print.",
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
            // Sized by height, like the cone and cylinder.
            Primitive::Daruma => daruma(s),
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

// ------------------------------------------------------------------------------------- mascot

/// Radial and vertical subdivisions for the mascot. Far finer than the geometric primitives because
/// the face relief is ~0.04 × height wide: at RADIAL = 64 a brow would be a single quad.
const DARUMA_RADIAL: usize = 192;
const DARUMA_RINGS: usize = 128;

/// The project mascot: a daruma, `height_mm` tall, sitting flat on `z = 0` and facing **+Y** — the
/// same direction as the viewport's front-of-plate marker, so it looks at you.
///
/// **It is a lathe with relief, not a sculpt.** A daruma is a body of revolution with a face on the
/// front, so displacing the lathe radius by a function of (angle, height) gets the whole thing: one
/// closed surface, grid topology, no booleans, no voxel grid, and none of the self-overlap that
/// merging a body with stuck-on eyes would produce. The features are *molded into* the surface,
/// which is also how the real papier-mâché article is made.
///
/// **It doubles as the honest test model.** The silhouette tucks in to a flat base, so it stands
/// without supports at the default 45° overhang angle (pinned by
/// `the_daruma_stands_on_its_own_without_supports`) — and its real-world form is a hollow shell, so
/// it is a natural subject for Hollow, a drain hole and the resin-trap check.
///
/// The traditional daruma form is centuries-old folk art and free to model. The specific character
/// design from *As the Gods Will* is not, and is deliberately not what this is.
pub fn daruma(height_mm: f32) -> Mesh {
    let h = height_mm.max(1.0);
    // Roughly as wide as it is tall, like the real thing.
    let r_max = 0.46 * h;
    let profile = daruma_profile(h, r_max);
    revolve_with(&profile, DARUMA_RADIAL, false, &|theta, p| {
        // Face-local millimeters: horizontal arc offset from dead ahead, and height above the base.
        // The horizontal scale is fixed to `r_max` rather than the local radius, so the face keeps
        // its proportions instead of pinching as the body narrows toward the crown.
        let x = wrap_pi(theta - std::f32::consts::FRAC_PI_2) * r_max;
        let t = (p.x / (0.25 * r_max)).clamp(0.0, 1.0);
        let taper = t * t * (3.0 - 2.0 * t); // → 0 at the poles, where a ring would split
        taper * daruma_face(x, p.y, h)
    })
}

/// The silhouette: control points, resampled, then relaxed with the ends pinned.
///
/// Linear interpolation plus smoothing rather than a spline, deliberately — a Catmull-Rom through
/// hand-placed points overshoots into bulges that have to be tuned back out, whereas relaxation can
/// only ever round what is already there. The base rim and the crown are held fixed so the flat
/// bottom stays flat and the pole stays on the axis.
fn daruma_profile(h: f32, r_max: f32) -> Vec<Vec2> {
    // Fraction of height → fraction of max radius. Widest around 0.54, tucking back in below it to
    // a base 46% of the widest point: the roly-poly stance, not a truncated sphere.
    //
    // **The flare rate is a hard constraint, not taste**, and it took two attempts to get right.
    // A downward-facing surface becomes an overhang once `dr/dz > 1` — that is where the normal
    // passes 45° below horizontal — so with `r_max = 0.46 h` the control slope must stay under
    // `Δr_frac/Δt = 2.17`. The first draft tucked to a prettier 0.42 base over 0.06 of the height:
    // slope 4.0, a **61°** skirt right around the foot. The second obeyed the bound at 1.75 and
    // *still* failed at 49°, because **the profile does not get the whole budget** — the face relief
    // adds its own gradient on top, and a Gaussian ridge is steeper than it looks (peak slope
    // `0.86 · height/width`, not the `0.43 · height/width` a first guess suggests). These points peak
    // at 1.0 (`dr/dz ≈ 0.46`), leaving roughly half the budget for relief.
    // `the_daruma_stands_on_its_own_without_supports` is what caught both.
    const CTRL: [(f32, f32); 12] = [
        (0.00, 0.58),
        (0.10, 0.68),
        (0.22, 0.80),
        (0.34, 0.90),
        (0.46, 0.97),
        (0.56, 1.00),
        (0.66, 0.97),
        (0.76, 0.90),
        (0.85, 0.78),
        (0.92, 0.60),
        (0.965, 0.42),
        (1.00, 0.00),
    ];
    let n = DARUMA_RINGS;
    let mut r: Vec<f32> = (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let k = CTRL
                .iter()
                .rposition(|c| c.0 <= t)
                .unwrap_or(0)
                .min(CTRL.len() - 2);
            let (t0, r0) = CTRL[k];
            let (t1, r1) = CTRL[k + 1];
            let f = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
            r0 + (r1 - r0) * f
        })
        .collect();
    for _ in 0..24 {
        let prev = r.clone();
        for i in 1..n {
            r[i] = 0.25 * prev[i - 1] + 0.5 * prev[i] + 0.25 * prev[i + 1];
        }
    }
    // Lead with the axis point so the flat base closes as a fan.
    let mut profile = vec![Vec2::new(0.0, 0.0)];
    profile.extend((0..=n).map(|i| Vec2::new(r[i] * r_max, i as f32 / n as f32 * h)));
    profile
}

/// Radial relief (mm) for the face, in face-local millimeters: `x` across, `y` up from the base.
fn daruma_face(x: f32, y: f32, h: f32) -> f32 {
    let mut d = 0.0;
    // Eye centers. The brows share them, so a brow is simply an arc at a larger radius about the
    // same point and can never drift off its eye.
    let eye = |sx: f32| Vec2::new(sx * 0.20 * h, 0.62 * h);
    let p = Vec2::new(x, y);

    // The eyes: a raised rim around a dished center. Left blank on purpose — you ink one in when
    // you set a goal and the other when you reach it, which is the whole point of a daruma.
    //
    // **The widths are what keep the face readable.** Every feature here is a Gaussian, so its
    // real footprint is roughly ±2σ, not σ — the first draft used rims and ridges twice this wide
    // and they merged into a single raised blob covering the whole face, brows fused to eyes fused
    // to moustache. The spacings below leave a visible groove between each pair.
    for sx in [-1.0f32, 1.0] {
        let v = p - eye(sx);
        // Very slightly taller than wide, the way they are painted.
        let r = Vec2::new(v.x, v.y * 0.90).length();
        let rim = 0.100 * h;
        let w = 0.026 * h;
        d += 0.018 * h * (-((r - rim) / w).powi(2)).exp();
        // A super-Gaussian dishes the center with a flat floor rather than a dimple.
        d -= 0.008 * h * (-(r / (rim * 0.85)).powi(6)).exp();
    }
    // Brows arcing over each eye (the stylised cranes). The span stops short of the vertical on the
    // inside so the pair reads as two brows and not one bar across the face.
    for sx in [-1.0f32, 1.0] {
        d += arc_ridge(p, eye(sx), 0.21 * h, (0.70, 2.30), 0.026 * h, 0.022 * h);
    }
    // One wide moustache below (the stylised turtle), arcing upward toward the nose.
    d += arc_ridge(
        p,
        Vec2::new(0.0, 0.24 * h),
        0.14 * h,
        (0.55, 2.59),
        0.034 * h,
        0.018 * h,
    );
    d
}

/// A rounded ridge following an arc of `radius` about `center` over `[a0, a1]` radians, `w` wide and
/// `h` tall, falling off as a Gaussian so the surface stays smooth. Outside the sweep the distance
/// is measured to the nearer endpoint, which caps the ends off round instead of square.
fn arc_ridge(p: Vec2, center: Vec2, radius: f32, span: (f32, f32), w: f32, h: f32) -> f32 {
    let v = p - center;
    let ang = v.y.atan2(v.x);
    let dist = if ang >= span.0 && ang <= span.1 {
        (v.length() - radius).abs()
    } else {
        let e0 = Vec2::new(radius * span.0.cos(), radius * span.0.sin());
        let e1 = Vec2::new(radius * span.1.cos(), radius * span.1.sin());
        v.distance(e0).min(v.distance(e1))
    };
    h * (-(dist / w).powi(2)).exp()
}

/// Wrap to `(-π, π]` so "distance from dead ahead" behaves across the seam.
fn wrap_pi(a: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let mut a = a % tau;
    if a > std::f32::consts::PI {
        a -= tau;
    }
    if a < -std::f32::consts::PI {
        a += tau;
    }
    a
}

/// Revolve a `(r, z)` profile about the Z axis.
///
/// `loop_closed` treats the profile as a cycle (genus 1, must stay clear of the axis); otherwise it
/// is an open polyline whose two ends must lie on the axis, where the ring degenerates to a single
/// vertex and the quad becomes one triangle.
fn revolve(profile: &[Vec2], seg: usize, loop_closed: bool) -> Mesh {
    revolve_with(profile, seg, loop_closed, &|_, _| 0.0)
}

/// [`revolve`], with a radial displacement `disp(theta, profile_point)` in millimeters.
///
/// Displacing the radius keeps the result a **single** surface with the grid topology it started
/// with, so relief can be added without any of the machinery a boolean would need — and without the
/// self-overlap that merging separate solids into one mesh would create.
///
/// The caller is responsible for two things the topology can't defend itself against: keeping the
/// amplitude small enough not to fold the surface back through itself, and tapering to zero as the
/// profile approaches the axis (a displaced pole would split one vertex into a ring).
fn revolve_with(
    profile: &[Vec2],
    seg: usize,
    loop_closed: bool,
    disp: &dyn Fn(f32, Vec2) -> f32,
) -> Mesh {
    let n = profile.len();
    if n < 2 || seg < 3 {
        return Mesh::new(Vec::new());
    }
    let at = |p: Vec2, j: usize| {
        let a = std::f32::consts::TAU * ((j % seg) as f32) / seg as f32;
        let r = (p.x + disp(a, p)).max(0.0);
        Vec3::new(r * a.cos(), r * a.sin(), p.y)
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

    /// Radii on the mascot's front and back at eye height, as (max, min) distance from the axis.
    fn face_vs_back(h: f32) -> ((f32, f32), (f32, f32)) {
        let m = daruma(h);
        let (mut fmax, mut fmin) = (0.0f32, f32::MAX);
        let (mut bmax, mut bmin) = (0.0f32, f32::MAX);
        for t in &m.triangles {
            for v in t.vertices {
                if (v.z - 0.63 * h).abs() > 0.01 * h {
                    continue;
                }
                let r = (v.x * v.x + v.y * v.y).sqrt();
                // The face looks along +Y.
                if v.y >= 0.0 {
                    fmax = fmax.max(r);
                    fmin = fmin.min(r);
                } else {
                    bmax = bmax.max(r);
                    bmin = bmin.min(r);
                }
            }
        }
        ((fmax, fmin), (bmax, bmin))
    }

    /// The mascot has to actually have a face. Every other assertion here — watertight, outward,
    /// right size — passes just as happily on a plain lathed egg, so without this a displacement
    /// function that silently returned zero would look entirely healthy.
    #[test]
    fn the_daruma_has_a_face() {
        let h = 40.0;
        let ((fmax, fmin), (bmax, bmin)) = face_vs_back(h);
        // The back is a plain surface of revolution: one radius all the way round.
        assert!(
            (bmax - bmin) < 0.01 * h,
            "the back of the head should be smooth, but varies by {:.2} mm",
            bmax - bmin
        );
        // The front carries relief in both directions — raised eye rims and dished centers.
        assert!(
            fmax > bmax + 0.008 * h,
            "no raised relief on the face: front peaks at {fmax:.2} mm against a {bmax:.2} mm back"
        );
        assert!(
            fmin < bmin - 0.002 * h,
            "the eyes are not dished: front dips to {fmin:.2} mm against a {bmin:.2} mm back"
        );
    }

    /// The mascot is also the end-to-end test print, so it has to stand on the plate unaided: the
    /// silhouette tucks back in to a flat base rather than flaring like a truncated sphere, and
    /// nothing on it exceeds the generator's default 45° overhang threshold.
    #[test]
    fn the_daruma_stands_on_its_own_without_supports() {
        let m = daruma(40.0);
        let cos_t = 45.0f32.to_radians().cos();
        let mut worst = 0.0f32;
        for t in &m.triangles {
            let n = (t.vertices[1] - t.vertices[0])
                .cross(t.vertices[2] - t.vertices[0])
                .normalize_or_zero();
            // The flat base points straight down and rests on the plate — it is not an overhang.
            if t.vertices.iter().all(|v| v.z < 1e-4) {
                continue;
            }
            worst = worst.max(-n.z);
        }
        assert!(
            worst < cos_t,
            "steepest downward face is {:.0}° past horizontal — the mascot would need supports",
            worst.acos().to_degrees().mul_add(-1.0, 90.0)
        );
    }
}
