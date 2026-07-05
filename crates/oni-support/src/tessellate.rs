// SPDX-License-Identifier: AGPL-3.0-or-later
//! Realize tips / pillars / bridges as a world-space triangle mesh that the slicer unions with the
//! model. Winding is irrelevant (the slicer fills by even-odd crossings), so we keep it simple.

use glam::Vec3;
use oni_geo::support::{Bridge, Pillar, SupportConfig, SupportTip};
use oni_geo::{Mesh, Triangle};

/// Radial segments per column. Low-poly is plenty: a 0.6 mm pillar is a few pixels wide.
const SEG: usize = 8;
/// Height of the flared foot at a plate-anchored pillar's base (mm).
const FOOT_HEIGHT_MM: f32 = 1.0;

/// Build the support mesh from realized tips, pillars and bridges.
pub fn tessellate(
    tips: &[SupportTip],
    pillars: &[Pillar],
    bridges: &[Bridge],
    cfg: &SupportConfig,
) -> Mesh {
    let mut tris = Vec::new();

    for pil in pillars {
        // The body is a straight constant-radius column. Plate-anchored pillars get a short
        // flared foot (a flat cone from `base_radius` up to the body radius) for adhesion/
        // stability. On-model pillars get a slimmer, shorter skirt: routing already sinks the
        // base below the (grid-quantized) landing surface for guaranteed fusion, and the skirt
        // spreads the joint sideways on the surface around the column — deliberately with no
        // geometry *below* the base, so nothing can poke out the far side of a thin wall.
        let mut body_base = pil.base;
        // Per-pillar foot radius; `0` = legacy structure (pre per-support strength) → config.
        let foot_r = if pil.foot_radius_mm > 0.0 {
            pil.foot_radius_mm
        } else {
            cfg.base_radius_mm
        };
        let (r_foot, foot_h) = if pil.on_plate {
            (foot_r.max(pil.radius_mm), FOOT_HEIGHT_MM)
        } else {
            (pil.radius_mm * 1.5, FOOT_HEIGHT_MM * 0.6)
        };
        if r_foot > pil.radius_mm + 1e-3 {
            let foot_top = Vec3::new(pil.base.x, pil.base.y, (pil.base.z + foot_h).min(pil.top.z));
            frustum(pil.base, r_foot, foot_top, pil.radius_mm, &mut tris);
            body_base = foot_top;
        }
        if (pil.top - body_base).length() > 1e-3 {
            frustum(body_base, pil.radius_mm, pil.top, pil.radius_mm, &mut tris);
        }
    }

    for tip in tips {
        // Feathered cone from the routed base (top of the vertical pillar) up to the contact. The
        // base may be offset from the contact, so the tip can angle across; it penetrates the model
        // by `contact_depth` along its own approach direction.
        // Per-tip body radius; `0` = legacy structure (pre per-support strength) → config.
        let body_r = if tip.pillar_radius_mm > 0.0 {
            tip.pillar_radius_mm
        } else {
            cfg.pillar_radius_mm
        };
        let dir = (tip.contact - tip.base).normalize_or_zero();
        let apex = tip.contact + dir * cfg.contact_depth_mm;
        if (apex - tip.base).length() > 1e-3 {
            frustum(apex, tip.radius_mm.max(0.02), tip.base, body_r, &mut tris);
        }
        // Smooth the pillar→tip junction when the tip is angled (a kink) with a small blend sphere.
        let off = (tip.contact.x - tip.base.x).hypot(tip.contact.y - tip.base.y);
        if off > 0.05 {
            sphere(tip.base, body_r, &mut tris);
        }
    }

    for br in bridges {
        frustum(br.a, br.radius_mm, br.b, br.radius_mm, &mut tris);
        // Blend the strut into the tip/pillar at both ends so the joints are seamless.
        sphere(br.a, br.radius_mm, &mut tris);
        sphere(br.b, br.radius_mm, &mut tris);
    }

    Mesh::new(tris)
}

/// A capped frustum (cone/cylinder) from `a` (radius `ra`) to `b` (radius `rb`).
fn frustum(a: Vec3, ra: f32, b: Vec3, rb: f32, out: &mut Vec<Triangle>) {
    let axis = b - a;
    let len = axis.length();
    if len < 1e-5 {
        return;
    }
    let d = axis / len;
    // An arbitrary basis perpendicular to the axis.
    let mut u = d.cross(Vec3::Z);
    if u.length_squared() < 1e-6 {
        u = d.cross(Vec3::X);
    }
    let u = u.normalize_or_zero();
    let v = d.cross(u).normalize_or_zero();

    let ring = |c: Vec3, r: f32| -> Vec<Vec3> {
        (0..SEG)
            .map(|k| {
                let t = std::f32::consts::TAU * k as f32 / SEG as f32;
                c + u * (t.cos() * r) + v * (t.sin() * r)
            })
            .collect::<Vec<_>>()
    };
    let ra = ra.max(0.01);
    let rb = rb.max(0.01);
    let ring_a = ring(a, ra);
    let ring_b = ring(b, rb);

    for k in 0..SEG {
        let k1 = (k + 1) % SEG;
        // Side wall.
        out.push(Triangle::new(ring_a[k], ring_a[k1], ring_b[k1]));
        out.push(Triangle::new(ring_a[k], ring_b[k1], ring_b[k]));
        // End caps (fans).
        out.push(Triangle::new(a, ring_a[k1], ring_a[k]));
        out.push(Triangle::new(b, ring_b[k], ring_b[k1]));
    }
}

/// A small UV sphere, used to blend an angled tip into its vertical pillar.
fn sphere(center: Vec3, radius: f32, out: &mut Vec<Triangle>) {
    const RINGS: usize = 4; // latitude bands
    const SEGS: usize = 8; // longitude
    let r = radius.max(0.01);
    let mut grid: Vec<Vec<Vec3>> = Vec::with_capacity(RINGS + 1);
    for i in 0..=RINGS {
        let lat = std::f32::consts::PI * i as f32 / RINGS as f32;
        let (slat, clat) = lat.sin_cos();
        let mut row = Vec::with_capacity(SEGS);
        for j in 0..SEGS {
            let lon = std::f32::consts::TAU * j as f32 / SEGS as f32;
            let (slon, clon) = lon.sin_cos();
            row.push(center + Vec3::new(r * slat * clon, r * slat * slon, r * clat));
        }
        grid.push(row);
    }
    for i in 0..RINGS {
        for j in 0..SEGS {
            let j1 = (j + 1) % SEGS;
            let (a, b) = (grid[i][j], grid[i][j1]);
            let (c, d) = (grid[i + 1][j1], grid[i + 1][j]);
            out.push(Triangle::new(a, b, c));
            out.push(Triangle::new(a, c, d));
        }
    }
}
