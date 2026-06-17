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
        // The body is a straight constant-radius column. Plate-anchored pillars also get a short
        // flared foot (a flat cone from `base_radius` up to the body radius) for adhesion/stability;
        // on-model pillars stay slim to minimise marks.
        let mut body_base = pil.base;
        if pil.on_plate {
            let r_foot = cfg.base_radius_mm.max(cfg.pillar_radius_mm);
            let foot_top = Vec3::new(
                pil.base.x,
                pil.base.y,
                (pil.base.z + FOOT_HEIGHT_MM).min(pil.top.z),
            );
            frustum(pil.base, r_foot, foot_top, pil.radius_mm, &mut tris);
            body_base = foot_top;
        }
        if (pil.top - body_base).length() > 1e-3 {
            frustum(body_base, pil.radius_mm, pil.top, pil.radius_mm, &mut tris);
        }
    }

    for tip in tips {
        // Feathered cone: a tiny contact (penetrating the model by `contact_depth`) widening down
        // to the pillar body over `tip_length`.
        let apex = Vec3::new(
            tip.contact.x,
            tip.contact.y,
            tip.contact.z + cfg.contact_depth_mm,
        );
        let base = Vec3::new(
            tip.contact.x,
            tip.contact.y,
            tip.contact.z - cfg.tip_length_mm,
        );
        frustum(apex, tip.radius_mm.max(0.02), base, cfg.pillar_radius_mm, &mut tris);
    }

    for br in bridges {
        frustum(br.a, br.radius_mm, br.b, br.radius_mm, &mut tris);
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
