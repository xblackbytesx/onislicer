// SPDX-License-Identifier: AGPL-3.0-or-later
//! Turn detected contact points into anchored supports without driving pillars through the model.
//!
//! For each contact we scan the vertical column **below** it. If that column is clear we drop a
//! straight pillar to the plate; if the model is in the way we stop at the first surface and land
//! on it (never passing through). Anything that still can't reach ground branches onto the nearest
//! pillar. Pillars are straight (constant radius); the foot/tip shaping happens in tessellation.

use glam::Vec3;
use oni_geo::support::{Pillar, SupportConfig, SupportPoint, SupportTip};
use oni_geo::PositionedModel;
use std::cmp::Ordering;

/// Tips + pillars produced from a set of contact points.
pub struct Routed {
    pub tips: Vec<SupportTip>,
    pub pillars: Vec<Pillar>,
}

pub fn route(model: &PositionedModel, points: &[SupportPoint], cfg: &SupportConfig) -> Routed {
    let tris = model.world_triangles();
    let mut tips = Vec::with_capacity(points.len());
    let mut pillars = Vec::new();
    // Tops of pillars that successfully reached ground — branch targets for anything stranded.
    let mut grounded_tops: Vec<Vec3> = Vec::new();
    let mut deferred: Vec<Vec3> = Vec::new();

    for p in points {
        let contact = p.pos;
        tips.push(SupportTip {
            contact,
            radius_mm: cfg.contact_radius_mm,
        });
        // The pillar body starts just under the tip cone.
        let top = Vec3::new(contact.x, contact.y, contact.z - cfg.tip_length_mm);

        let crossings = column_below(&tris, contact);
        match crossings.first() {
            // Clear column → straight pillar to the plate.
            None => {
                if top.z > 0.05 {
                    pillars.push(Pillar {
                        base: Vec3::new(contact.x, contact.y, 0.0),
                        top,
                        radius_mm: cfg.pillar_radius_mm,
                        on_plate: true,
                    });
                    grounded_tops.push(top);
                }
            }
            Some(&(z_top, nz_top)) => {
                if z_top >= top.z - 0.05 {
                    // Model sits right under the contact; the short tip cone covers it, no pillar.
                    continue;
                }
                if cfg.allow_on_model && nz_top > 0.1 {
                    // Land on the first solid surface below — the segment above it is clear air.
                    pillars.push(Pillar {
                        base: Vec3::new(contact.x, contact.y, z_top),
                        top,
                        radius_mm: cfg.pillar_radius_mm,
                        on_plate: false,
                    });
                    grounded_tops.push(top);
                } else {
                    deferred.push(top);
                }
            }
        }
    }

    // Branch pass: stranded tops (a blocked column with on-model disabled) join the nearest pillar
    // rather than ever cutting through the model. If there's no neighbour in reach, we drop it.
    for d in deferred {
        if let Some(n) = nearest_xy(&grounded_tops, d, cfg.bracing.max_span_mm.max(8.0)) {
            pillars.push(Pillar {
                base: n,
                top: d,
                radius_mm: cfg.pillar_radius_mm,
                on_plate: false,
            });
        }
    }

    Routed { tips, pillars }
}

/// Nearest grounded top to `from` within `max_dist` (measured horizontally), if any.
fn nearest_xy(tops: &[Vec3], from: Vec3, max_dist: f32) -> Option<Vec3> {
    let mut best: Option<(f32, Vec3)> = None;
    for &t in tops {
        let d = ((t.x - from.x).powi(2) + (t.y - from.y).powi(2)).sqrt();
        if d > 1e-3 && d <= max_dist && best.map_or(true, |(bd, _)| d < bd) {
            best = Some((d, t));
        }
    }
    best.map(|(_, t)| t)
}

/// All model surfaces the vertical line through `p` crosses below it: `(z, normal.z)`, highest
/// first. Skips the contact's own face (within 0.05 mm) and the plate.
fn column_below(tris: &[[Vec3; 3]], p: Vec3) -> Vec<(f32, f32)> {
    let mut hits = Vec::new();
    for tri in tris {
        if let Some(z) = height_in_triangle(tri, p.x, p.y) {
            if z < p.z - 0.05 && z > 1e-3 {
                let n = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or_zero();
                hits.push((z, n.z));
            }
        }
    }
    hits.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    hits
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
