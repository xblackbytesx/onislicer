// SPDX-License-Identifier: AGPL-3.0-or-later
//! Turn detected contact points into anchored supports: a feathered tip at each contact and a
//! pillar routed straight down to its landing — a lower model surface (if `allow_on_model`) or the
//! build plate. Landing is found by casting a vertical ray down through the model.

use glam::Vec3;
use oni_geo::support::{Pillar, SupportConfig, SupportPoint, SupportTip};
use oni_geo::PositionedModel;

/// Tips + pillars produced from a set of contact points.
pub struct Routed {
    pub tips: Vec<SupportTip>,
    pub pillars: Vec<Pillar>,
}

pub fn route(model: &PositionedModel, points: &[SupportPoint], cfg: &SupportConfig) -> Routed {
    let tris = model.world_triangles();
    let mut tips = Vec::with_capacity(points.len());
    let mut pillars = Vec::new();
    for p in points {
        let contact = p.pos;
        let landing_z = if cfg.allow_on_model {
            land_on_model(&tris, contact).unwrap_or(0.0)
        } else {
            0.0
        };
        let on_plate = landing_z <= 1e-3;

        tips.push(SupportTip {
            contact,
            radius_mm: cfg.contact_radius_mm,
        });

        // The tip cone occupies the top `tip_length` mm; the pillar body fills the rest down to the
        // landing. Short supports have no body (the cone reaches the landing on its own).
        let pillar_top_z = (contact.z - cfg.tip_length_mm).max(landing_z);
        if pillar_top_z > landing_z + 0.05 {
            pillars.push(Pillar {
                base: Vec3::new(contact.x, contact.y, landing_z),
                top: Vec3::new(contact.x, contact.y, pillar_top_z),
                radius_mm: cfg.pillar_radius_mm,
                on_plate,
            });
        }
    }
    Routed { tips, pillars }
}

/// Highest up-facing model surface strictly below `p` along -Z (above the plate), or `None`.
fn land_on_model(tris: &[[Vec3; 3]], p: Vec3) -> Option<f32> {
    let mut best: Option<f32> = None;
    for tri in tris {
        let n = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
        if n.z <= 0.1 {
            continue; // must be an up-facing surface to rest on
        }
        if let Some(z) = height_in_triangle(tri, p.x, p.y) {
            // Strictly below the contact (skip the overhang P sits on) and above the plate.
            if z < p.z - 0.2 && z > 1e-3 {
                best = Some(best.map_or(z, |b| b.max(z)));
            }
        }
    }
    best
}

/// Z of the triangle plane at `(x, y)`, if that point is inside the triangle's XY projection.
fn height_in_triangle(tri: &[Vec3; 3], x: f32, y: f32) -> Option<f32> {
    let (a, b, c) = (tri[0], tri[1], tri[2]);
    let (v0x, v0y) = (b.x - a.x, b.y - a.y);
    let (v1x, v1y) = (c.x - a.x, c.y - a.y);
    let (v2x, v2y) = (x - a.x, y - a.y);
    let d00 = v0x * v0x + v0y * v0y;
    let d01 = v0x * v1x + v0y * v1y;
    let d11 = v1x * v1x + v1y * v1y;
    let d20 = v2x * v0x + v2y * v0y;
    let d21 = v2x * v1x + v2y * v1y;
    let denom = d00 * d11 - d01 * d01;
    if denom.abs() < 1e-9 {
        return None;
    }
    let v = (d11 * d20 - d01 * d21) / denom;
    let w = (d00 * d21 - d01 * d20) / denom;
    let u = 1.0 - v - w;
    if u >= -1e-4 && v >= -1e-4 && w >= -1e-4 {
        Some(u * a.z + v * b.z + w * c.z)
    } else {
        None
    }
}
