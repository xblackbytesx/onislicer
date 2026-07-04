// SPDX-License-Identifier: AGPL-3.0-or-later
//! Anchor contact points without cutting through the model, using the rasterized [`SolidGrid`] for
//! all collision queries (robust on imperfect meshes).
//!
//! The **base pillar is always vertical**. If a straight drop from the contact is clear we go to the
//! plate; if "support on model" is on we rest on the first solid below; otherwise we shift the
//! vertical pillar sideways to a nearby clear column and the **tip angles up** to the contact — and
//! that angled tip is collision-checked so it can't run through the model. No downward struts, no
//! tip ever points down.

use crate::solid::SolidGrid;
use glam::Vec3;
use oni_geo::support::{Bridge, Pillar, SupportConfig, SupportPoint, SupportTip};

pub struct Routed {
    pub tips: Vec<SupportTip>,
    pub pillars: Vec<Pillar>,
    pub bridges: Vec<Bridge>,
    pub unsupported: Vec<SupportPoint>,
}

pub fn route(grid: &SolidGrid, points: &[SupportPoint], cfg: &SupportConfig) -> Routed {
    let mut tips = Vec::with_capacity(points.len());
    let mut pillars = Vec::new();
    let mut unsupported = Vec::new();
    // The body radius the descending pillar must keep clear (covers the column; the flared foot is a
    // touch wider but only at the very base).
    let r = cfg.pillar_radius_mm.max(0.05);

    for p in points {
        let contact = p.pos;
        // Radius-aware: the highest obstruction the pillar *body* would meet on the way down, vs. the
        // centreline surface directly beneath the contact.
        let radius_below = grid.highest_solid_below_radius(contact.x, contact.y, contact.z, r);
        let center_below = grid.highest_solid_below(contact.x, contact.y, contact.z);

        // Pick the (always vertical) base column and where it lands — or give up honestly.
        let landing = match (center_below, radius_below) {
            // Body-clear straight down (nothing within the pillar radius) → anchor on the plate.
            // (`radius_below == None` implies `center_below == None`, the centreline being a subset.)
            (_, None) => Some((contact.x, contact.y, 0.0, true)),
            // A surface sits directly under the contact → rest on the model there (a pillar merging
            // into the surface it lands on is fine — that's resting, not piercing through it).
            (Some(cz), Some(_)) if cfg.allow_on_model => Some((contact.x, contact.y, cz, false)),
            // Either the centreline is clear to the plate but the *body* would clip something off to
            // the side (the classic pierce), or we're plate-only over a surface: route around to a
            // nearby body-clear column, else give up.
            _ => find_clear_column(grid, contact, cfg, r).map(|(qx, qy)| (qx, qy, 0.0, true)),
        };

        let Some((col_x, col_y, landing_z, on_plate)) = landing else {
            // Couldn't reach without piercing — report it instead of planting a bad pillar. Surfaced
            // as red markers + a "rotate or support manually" status.
            unsupported.push(*p);
            continue;
        };

        // Joint where the vertical pillar meets the (possibly angled-up) tip.
        let joint_z = (contact.z - cfg.tip_length_mm).max(landing_z);
        let tip_base = Vec3::new(col_x, col_y, joint_z);
        tips.push(SupportTip {
            contact,
            base: tip_base,
            radius_mm: cfg.contact_radius_mm,
        });
        if joint_z > landing_z + 0.05 {
            pillars.push(Pillar {
                base: Vec3::new(col_x, col_y, landing_z),
                top: tip_base,
                radius_mm: cfg.pillar_radius_mm,
                on_plate,
            });
        }
    }

    Routed {
        tips,
        pillars,
        bridges: Vec::new(),
        unsupported,
    }
}

/// Nearest `(x, y)` near the contact whose vertical column of radius `r` is body-clear to the plate
/// **and** whose angled tip up to the contact clears the model. Bounded so the bend stays "within
/// reason"; radial resolution scales with `cfg.route_around_steps`.
fn find_clear_column(grid: &SolidGrid, contact: Vec3, cfg: &SupportConfig, r: f32) -> Option<(f32, f32)> {
    let max_off = (cfg.tip_length_mm * 1.5).clamp(2.0, 8.0);
    const DIRS: usize = 12;
    let steps = cfg.route_around_steps.max(1) as usize;
    let joint_z = (contact.z - cfg.tip_length_mm).max(0.0);
    // The vertical column is checked at the full pillar radius `r`; the angled tip is thin (it tapers
    // to the contact), so it's checked at the contact radius — letting a tip reach a contact that sits
    // closer to the model than a whole pillar could.
    let tip_r = cfg.contact_radius_mm.max(0.05);
    for s in 1..=steps {
        let off = max_off * s as f32 / steps as f32;
        for d in 0..DIRS {
            let a = std::f32::consts::TAU * d as f32 / DIRS as f32;
            let (qx, qy) = (contact.x + off * a.cos(), contact.y + off * a.sin());
            if grid.highest_solid_below_radius(qx, qy, contact.z, r).is_some() {
                continue; // column not body-clear to the plate
            }
            let base = Vec3::new(qx, qy, joint_z);
            if segment_clear_radius(grid, base, contact, tip_r) {
                return Some((qx, qy));
            }
        }
    }
    None
}

/// True if the capsule of radius `r` around the open segment `a..b` stays outside the model (sampled
/// body-aware against the occupancy grid).
fn segment_clear_radius(grid: &SolidGrid, a: Vec3, b: Vec3, r: f32) -> bool {
    let steps = ((a - b).length() / grid.cell()).ceil().max(4.0) as usize;
    for i in 1..steps {
        if grid.solid_near(a.lerp(b, i as f32 / steps as f32), r) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::support::SupportPointKind;
    use oni_geo::{Mesh, PositionedModel, Triangle};

    /// Axis-aligned box `[min, min+size]` (12 triangles, outward normals).
    fn box_mesh(min: Vec3, size: Vec3) -> Mesh {
        let v = |dx: f32, dy: f32, dz: f32| Vec3::new(min.x + dx, min.y + dy, min.z + dz);
        let (sx, sy, sz) = (size.x, size.y, size.z);
        let p = [
            v(0.0, 0.0, 0.0), v(sx, 0.0, 0.0), v(sx, sy, 0.0), v(0.0, sy, 0.0),
            v(0.0, 0.0, sz), v(sx, 0.0, sz), v(sx, sy, sz), v(0.0, sy, sz),
        ];
        let quad = |a, b, c, d| [Triangle::new(p[a], p[b], p[c]), Triangle::new(p[a], p[c], p[d])];
        let mut t = Vec::new();
        for q in [quad(0,3,2,1), quad(4,5,6,7), quad(0,1,5,4), quad(2,3,7,6), quad(1,2,6,5), quad(0,4,7,3)] {
            t.extend(q);
        }
        Mesh::new(t)
    }

    fn pt(x: f32, y: f32, z: f32) -> SupportPoint {
        SupportPoint { pos: Vec3::new(x, y, z), kind: SupportPointKind::Island }
    }

    #[test]
    fn clear_column_routes_to_plate() {
        // A floating contact with nothing beneath → a plate-anchored pillar.
        let model = PositionedModel::new(box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::new(10.0, 10.0, 0.4)));
        let grid = SolidGrid::build(&model);
        let routed = route(&grid, &[pt(5.0, 5.0, 5.0)], &SupportConfig::default());
        assert!(routed.unsupported.is_empty());
        assert_eq!(routed.tips.len(), 1);
        assert!(routed.pillars.iter().any(|p| p.on_plate && p.base.z.abs() < 0.6));
    }

    #[test]
    fn buried_contact_with_no_route_is_unsupported() {
        // A wide solid slab; a contact sits directly above its centre. With on-model landing OFF and
        // no clear column anywhere within reach, the contact must be reported unsupported — never a
        // pillar driven down through the slab.
        let model = PositionedModel::new(box_mesh(Vec3::ZERO, Vec3::new(20.0, 20.0, 4.0)));
        let grid = SolidGrid::build(&model);
        let cfg = SupportConfig { allow_on_model: false, ..SupportConfig::default() };
        let routed = route(&grid, &[pt(10.0, 10.0, 6.0)], &cfg);
        assert!(routed.tips.is_empty(), "must not anchor a contact it can't reach");
        assert_eq!(routed.unsupported.len(), 1, "buried contact must be reported unsupported");
    }

    #[test]
    fn radius_aware_routes_around_adjacent_wall() {
        // A tall thin wall at x∈[5,5.5], plus a floating slab extending to +x (so the grid spans the
        // area and gives the contact a surface). A contact at x=5.8 sits 0.3 mm from the wall: a
        // straight pillar's body (r=0.6) would clip the wall, so it must route around to the +x side
        // (offset pillar to the plate), not drop down beside the wall.
        let wall = box_mesh(Vec3::new(5.0, 0.0, 0.0), Vec3::new(0.5, 10.0, 10.0));
        let slab = box_mesh(Vec3::new(5.5, 4.0, 7.8), Vec3::new(2.0, 2.0, 0.4));
        let mut tris = wall.triangles.clone();
        tris.extend(slab.triangles.clone());
        let model = PositionedModel::new(Mesh::new(tris));
        let grid = SolidGrid::build(&model);

        let routed = route(&grid, &[pt(5.8, 5.0, 7.8)], &SupportConfig::default());
        assert!(routed.unsupported.is_empty(), "a clear column exists to the +x side");
        assert_eq!(routed.tips.len(), 1);
        assert_eq!(routed.pillars.len(), 1);
        // The pillar moved off the contact XY (routed around the wall) and reaches the plate.
        let pil = &routed.pillars[0];
        assert!(pil.on_plate, "should anchor on the plate via a clear column");
        assert!(pil.base.x > 6.1, "pillar should shift to +x off the wall, base.x={}", pil.base.x);
    }
}
