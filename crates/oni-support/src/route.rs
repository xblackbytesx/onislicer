// SPDX-License-Identifier: AGPL-3.0-or-later
//! Anchor contact points without cutting through the model, using the rasterized [`SolidGrid`] for
//! all collision queries (robust on imperfect meshes).
//!
//! The **base pillar is always vertical**. A landing — straight below the contact, or a nearby
//! routed-around column — is accepted only when the pillar *body* (not just its centreline) is
//! clear all the way down to the surface it rests on: the plate, or the model when "support on
//! model" is on. On-model bases are sunk slightly below the grid-quantized surface so they always
//! overlap real material. Routed columns angle the tip up to the contact, capped at 45° from
//! vertical so the strut can't become an unprintable overhang itself, and that tip is
//! collision-checked at its real (tapered) radius. No downward struts, no tip ever points down.
//!
//! Contacts with no clean route are reported `unsupported` — except island/minimum anchors, which
//! as a last resort accept a straight-down on-model landing whose body grazes adjacent geometry:
//! a graze mark beats a feature printing detached in the vat. Discretionary overhang points stay
//! honest (red markers) instead.

use crate::solid::SolidGrid;
use glam::Vec3;
use oni_geo::support::{Bridge, Pillar, SupportConfig, SupportPoint, SupportTip};

/// Max lateral run per unit of drop for an angled tip (tan of the tilt from vertical; 1.0 = 45°).
const TIP_MAX_RUN_PER_DROP: f32 = 1.0;

pub struct Routed {
    pub tips: Vec<SupportTip>,
    pub pillars: Vec<Pillar>,
    pub bridges: Vec<Bridge>,
    pub unsupported: Vec<SupportPoint>,
}

/// Where a support column comes to rest.
#[derive(Clone, Copy)]
struct Landing {
    x: f32,
    y: f32,
    /// Z of the pillar base (embedded slightly below the surface for on-model landings).
    z: f32,
    on_plate: bool,
    /// Where the vertical pillar hands over to the tip cone.
    joint_z: f32,
}

pub fn route(grid: &SolidGrid, points: &[SupportPoint], cfg: &SupportConfig) -> Routed {
    let mut tips = Vec::with_capacity(points.len());
    let mut pillars = Vec::new();
    let mut unsupported = Vec::new();

    for p in points {
        let contact = p.pos;
        // Per-support radii: the point's own strength class if overridden/manually set, else the
        // config (the global preset). Everything downstream — body clearance, tip taper, foot —
        // follows the point's own radii, so one Heavy pillar among Lights is really heavier.
        let (pillar_r, contact_r, base_r) = radii_for(p, cfg);
        // The body radius the descending pillar must keep clear (covers the column; the flared
        // foot is a touch wider but only at the very base).
        let r = pillar_r.max(0.05);
        // A body obstruction within this of the centreline's landing height is the landing
        // surface itself (locally sloped ground under the disc), not a wall to avoid: the pillar
        // merges into it.
        let tol = r.max(2.0 * grid.cell());
        let landing = straight_landing(grid, contact, cfg, r, tol)
            .or_else(|| find_clear_column(grid, contact, cfg, r, contact_r, tol))
            .or_else(|| {
                // Last resort for mandatory anchors: an island with no anchor *will* print
                // detached, strictly worse than a support grazing a neighbouring wall. Rest
                // straight down on the model and accept the graze.
                if !(p.kind.is_mandatory() && cfg.allow_on_model) {
                    return None;
                }
                let cz = grid.highest_solid_below(contact.x, contact.y, contact.z)?;
                let z = embed(grid, cz);
                Some(Landing {
                    x: contact.x,
                    y: contact.y,
                    z,
                    on_plate: false,
                    joint_z: (contact.z - cfg.tip_length_mm).max(z),
                })
            });

        let Some(l) = landing else {
            // Couldn't reach without piercing — report it instead of planting a bad pillar.
            // Surfaced as red markers + a "rotate or support manually" status.
            unsupported.push(*p);
            continue;
        };

        let tip_base = Vec3::new(l.x, l.y, l.joint_z);
        tips.push(SupportTip {
            contact,
            base: tip_base,
            radius_mm: contact_r,
            pillar_radius_mm: pillar_r,
            depth_mm: depth_for(p, cfg),
            normal: p.normal,
        });
        if l.joint_z > l.z + 0.05 {
            pillars.push(Pillar {
                base: Vec3::new(l.x, l.y, l.z),
                top: tip_base,
                radius_mm: pillar_r,
                foot_radius_mm: base_r,
                on_plate: l.on_plate,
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

/// `(pillar_radius, contact_radius, base_radius)` for a point: its own strength class, else the
/// config's global values.
fn radii_for(p: &SupportPoint, cfg: &SupportConfig) -> (f32, f32, f32) {
    match p.strength {
        Some(s) => s.radii(),
        None => (
            cfg.pillar_radius_mm,
            cfg.contact_radius_mm,
            cfg.base_radius_mm,
        ),
    }
}

/// Tip penetration depth for a point: explicit per-point override, else the strength class's
/// depth, else the config's global value — the same precedence radii follow.
fn depth_for(p: &SupportPoint, cfg: &SupportConfig) -> f32 {
    p.depth_mm
        .unwrap_or_else(|| match p.strength {
            Some(s) => s.depth_mm(),
            None => cfg.contact_depth_mm,
        })
        .max(0.0)
}

/// Pillar-base Z for a landing on a surface whose true top lies somewhere in `(cz, cz + cell]`
/// (grid quantization): sink the base below `cz` so it always overlaps real material instead of
/// butt-jointing on — or hovering a hair above — the surface.
fn embed(grid: &SolidGrid, cz: f32) -> f32 {
    (cz - (0.5 * grid.cell()).clamp(0.15, 0.4)).max(0.0)
}

/// The landing for a body-clear vertical drop from `contact`, if any (the no-bend fast path; the
/// tip stays vertical, so no tilt limit applies).
fn straight_landing(
    grid: &SolidGrid,
    contact: Vec3,
    cfg: &SupportConfig,
    r: f32,
    tol: f32,
) -> Option<Landing> {
    let (z, on_plate) = landing_at(grid, contact.x, contact.y, contact.z, cfg, r, tol)?;
    Some(Landing {
        x: contact.x,
        y: contact.y,
        z,
        on_plate,
        joint_z: (contact.z - cfg.tip_length_mm).max(z),
    })
}

/// Body-clear landing for the vertical column at `(x, y)` descending from `z`: `(base_z,
/// on_plate)`, or `None` when the column's body would clip something above where it comes to rest.
fn landing_at(
    grid: &SolidGrid,
    x: f32,
    y: f32,
    z: f32,
    cfg: &SupportConfig,
    r: f32,
    tol: f32,
) -> Option<(f32, bool)> {
    let center = grid.highest_solid_below(x, y, z);
    let body = grid.highest_solid_below_radius(x, y, z, r);
    match (center, body) {
        // Nothing within the body radius all the way down → anchor on the plate.
        (_, None) => Some((0.0, true)),
        // The body's highest obstruction *is* the surface under the centreline (within the local
        // slope tolerance) → rest on the model there, sunk in slightly. A higher obstruction is a
        // wall beside the descent — the old code rested here anyway and let the body graze it.
        (Some(cz), Some(bz)) if cfg.allow_on_model && bz <= cz + tol => {
            Some((embed(grid, cz), false))
        }
        // Every other case: piercing or grazing — no landing here.
        _ => None,
    }
}

/// Nearest column near the contact with a clean body-clear landing (plate or model) whose angled
/// tip up to the contact clears the model at its real tapered radius, tilt capped at 45° from
/// vertical. Bounded so the bend stays "within reason"; radial resolution scales with
/// `cfg.route_around_steps`.
fn find_clear_column(
    grid: &SolidGrid,
    contact: Vec3,
    cfg: &SupportConfig,
    r: f32,
    contact_r: f32,
    tol: f32,
) -> Option<Landing> {
    let max_off = (cfg.tip_length_mm * 1.5).clamp(2.0, 8.0);
    const DIRS: usize = 12;
    let steps = cfg.route_around_steps.max(1) as usize;
    for s in 1..=steps {
        let off = max_off * s as f32 / steps as f32;
        for d in 0..DIRS {
            let a = std::f32::consts::TAU * d as f32 / DIRS as f32;
            let (qx, qy) = (contact.x + off * a.cos(), contact.y + off * a.sin());
            let Some((lz, on_plate)) = landing_at(grid, qx, qy, contact.z, cfg, r, tol) else {
                continue;
            };
            // The tip must drop at least as far as it runs sideways (45° from vertical), or the
            // strut itself becomes an unprintable overhang. A landing too close beneath the
            // contact to allow that drop disqualifies this column.
            let joint_z = contact.z - cfg.tip_length_mm.max(off / TIP_MAX_RUN_PER_DROP);
            if joint_z < lz {
                continue;
            }
            let base = Vec3::new(qx, qy, joint_z);
            if segment_clear_tapered(grid, base, r, contact, contact_r.max(0.05)) {
                return Some(Landing {
                    x: qx,
                    y: qy,
                    z: lz,
                    on_plate,
                    joint_z,
                });
            }
        }
    }
    None
}

/// True if the tapered cone around the open segment `a..b` — radius `ra` at `a` lerping to `rb`
/// at `b` — stays outside the model, sampled against the occupancy grid at each point's actual
/// local radius. (The old check used the thin contact radius for the whole strut, letting the fat
/// pillar-side end of an angled tip clip geometry the thin end cleared.) `pub(crate)` because the
/// bracing pass reuses it to collision-check brace struts; interior-only sampling means endpoints
/// on pillar axes are fine.
pub(crate) fn segment_clear_tapered(grid: &SolidGrid, a: Vec3, ra: f32, b: Vec3, rb: f32) -> bool {
    let steps = ((a - b).length() / grid.cell()).ceil().max(4.0) as usize;
    for i in 1..steps {
        let t = i as f32 / steps as f32;
        if grid.solid_near(a.lerp(b, t), ra + (rb - ra) * t) {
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
            v(0.0, 0.0, 0.0),
            v(sx, 0.0, 0.0),
            v(sx, sy, 0.0),
            v(0.0, sy, 0.0),
            v(0.0, 0.0, sz),
            v(sx, 0.0, sz),
            v(sx, sy, sz),
            v(0.0, sy, sz),
        ];
        let quad = |a, b, c, d| {
            [
                Triangle::new(p[a], p[b], p[c]),
                Triangle::new(p[a], p[c], p[d]),
            ]
        };
        let mut t = Vec::new();
        for q in [
            quad(0, 3, 2, 1),
            quad(4, 5, 6, 7),
            quad(0, 1, 5, 4),
            quad(2, 3, 7, 6),
            quad(1, 2, 6, 5),
            quad(0, 4, 7, 3),
        ] {
            t.extend(q);
        }
        Mesh::new(t)
    }

    fn model_of(parts: &[Mesh]) -> PositionedModel {
        let mut tris = Vec::new();
        for m in parts {
            tris.extend(m.triangles.iter().copied());
        }
        PositionedModel::new(Mesh::new(tris))
    }

    fn pt(x: f32, y: f32, z: f32) -> SupportPoint {
        SupportPoint::new(Vec3::new(x, y, z), SupportPointKind::Island)
    }

    #[test]
    fn clear_column_routes_to_plate() {
        // A floating contact with nothing beneath → a plate-anchored pillar.
        let model = PositionedModel::new(box_mesh(
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(10.0, 10.0, 0.4),
        ));
        let grid = SolidGrid::build(&model);
        let routed = route(&grid, &[pt(5.0, 5.0, 5.0)], &SupportConfig::default());
        assert!(routed.unsupported.is_empty());
        assert_eq!(routed.tips.len(), 1);
        assert!(routed
            .pillars
            .iter()
            .any(|p| p.on_plate && p.base.z.abs() < 0.6));
    }

    #[test]
    fn buried_contact_with_no_route_is_unsupported() {
        // A wide solid slab; a contact sits directly above its centre. With on-model landing OFF and
        // no clear column anywhere within reach, the contact must be reported unsupported — never a
        // pillar driven down through the slab (and the mandatory-graze fallback must respect the
        // user's "no supports on model" choice).
        let model = PositionedModel::new(box_mesh(Vec3::ZERO, Vec3::new(20.0, 20.0, 4.0)));
        let grid = SolidGrid::build(&model);
        let cfg = SupportConfig {
            allow_on_model: false,
            ..SupportConfig::default()
        };
        let routed = route(&grid, &[pt(10.0, 10.0, 6.0)], &cfg);
        assert!(
            routed.tips.is_empty(),
            "must not anchor a contact it can't reach"
        );
        assert_eq!(
            routed.unsupported.len(),
            1,
            "buried contact must be reported unsupported"
        );
    }

    #[test]
    fn radius_aware_routes_around_adjacent_wall() {
        // A tall thin wall at x∈[5,5.5], plus a floating slab extending to +x (so the grid spans the
        // area and gives the contact a surface). A contact at x=5.8 sits 0.3 mm from the wall: a
        // straight pillar's body (r=0.6) would clip the wall, so it must route around to the +x side
        // (offset pillar to the plate), not drop down beside the wall.
        let wall = box_mesh(Vec3::new(5.0, 0.0, 0.0), Vec3::new(0.5, 10.0, 10.0));
        let slab = box_mesh(Vec3::new(5.5, 4.0, 7.8), Vec3::new(2.0, 2.0, 0.4));
        let model = model_of(&[wall, slab]);
        let grid = SolidGrid::build(&model);

        let routed = route(&grid, &[pt(5.8, 5.0, 7.8)], &SupportConfig::default());
        assert!(
            routed.unsupported.is_empty(),
            "a clear column exists to the +x side"
        );
        assert_eq!(routed.tips.len(), 1);
        assert_eq!(routed.pillars.len(), 1);
        // The pillar moved off the contact XY (routed around the wall) and reaches the plate.
        let pil = &routed.pillars[0];
        assert!(
            pil.on_plate,
            "should anchor on the plate via a clear column"
        );
        assert!(
            pil.base.x > 6.1,
            "pillar should shift to +x off the wall, base.x={}",
            pil.base.x
        );
    }

    #[test]
    fn on_model_landing_rejects_grazing_wall() {
        // Platform (top z=10) with a tall thin wall rising beside it; the contact hangs over the
        // platform 0.3 mm from the wall face. A straight drop *lands* on the platform, but the
        // pillar body (r=0.6) would graze the wall the whole way down — the router must shift the
        // column sideways onto the platform instead of resting in contact with the wall.
        let wall = box_mesh(Vec3::new(5.0, 0.0, 0.0), Vec3::new(0.5, 10.0, 18.0));
        let platform = box_mesh(Vec3::new(5.5, 0.0, 0.0), Vec3::new(4.0, 10.0, 10.0));
        let slab = box_mesh(Vec3::new(5.5, 4.0, 15.0), Vec3::new(3.0, 2.0, 0.4));
        let model = model_of(&[wall, platform, slab]);
        let grid = SolidGrid::build(&model);

        let routed = route(&grid, &[pt(5.8, 5.0, 15.0)], &SupportConfig::default());
        assert!(
            routed.unsupported.is_empty(),
            "the open platform to +x is reachable"
        );
        assert_eq!(routed.pillars.len(), 1);
        let pil = &routed.pillars[0];
        assert!(!pil.on_plate, "should land on the platform");
        assert!(
            (pil.base.z - 10.0).abs() < 0.6,
            "base at the platform top, got {}",
            pil.base.z
        );
        assert!(
            pil.base.x - pil.radius_mm > 5.5,
            "pillar body must clear the wall, base.x={}",
            pil.base.x
        );
    }

    #[test]
    fn mandatory_anchor_grazes_rather_than_fails() {
        // A 1 mm channel between two tall walls over a platform: no column fits the channel at
        // pillar radius, every routed alternative is blocked by the walls. An island anchor must
        // still be planted (straight down, accepting the graze — a detached island is worse); a
        // discretionary overhang point at the same spot stays honest and goes unsupported.
        let platform = box_mesh(Vec3::ZERO, Vec3::new(20.0, 20.0, 10.0));
        let wall_a = box_mesh(Vec3::new(8.0, 0.0, 10.0), Vec3::new(1.5, 20.0, 8.0));
        let wall_b = box_mesh(Vec3::new(10.5, 0.0, 10.0), Vec3::new(1.5, 20.0, 8.0));
        let model = model_of(&[platform, wall_a, wall_b]);
        let grid = SolidGrid::build(&model);
        let cfg = SupportConfig::default();

        let island = pt(10.0, 10.0, 14.0); // pt() emits Island kind
        let routed = route(&grid, &[island], &cfg);
        assert!(
            routed.unsupported.is_empty(),
            "island anchor must not be abandoned"
        );
        assert_eq!(routed.tips.len(), 1);
        assert!(
            routed
                .pillars
                .iter()
                .all(|p| !p.on_plate && (p.base.z - 10.0).abs() < 0.6),
            "graze fallback rests straight down on the platform: {:?}",
            routed.pillars.iter().map(|p| p.base).collect::<Vec<_>>()
        );

        let overhang = SupportPoint::new(Vec3::new(10.0, 10.0, 14.0), SupportPointKind::Overhang);
        let routed = route(&grid, &[overhang], &cfg);
        assert!(
            routed.tips.is_empty(),
            "no clean route exists for a discretionary point"
        );
        assert_eq!(routed.unsupported.len(), 1);
    }

    #[test]
    fn tip_depth_resolves_override_then_class_then_config() {
        // Depth precedence mirrors the radii: explicit per-point override > strength class's
        // depth > the config's global value.
        use oni_geo::support::SupportStrength;
        let model = PositionedModel::new(box_mesh(
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(10.0, 10.0, 0.4),
        ));
        let grid = SolidGrid::build(&model);
        let cfg = SupportConfig::default();

        let mut class_pt = pt(3.0, 3.0, 5.0);
        class_pt.strength = Some(SupportStrength::Heavy);
        let mut explicit = pt(7.0, 7.0, 5.0);
        explicit.strength = Some(SupportStrength::Heavy);
        explicit.depth_mm = Some(0.42);
        let plain = pt(5.0, 5.0, 5.0);

        let routed = route(&grid, &[class_pt, explicit, plain], &cfg);
        assert_eq!(routed.tips.len(), 3);
        let depth_at = |x: f32| {
            routed
                .tips
                .iter()
                .find(|t| (t.contact.x - x).abs() < 0.1)
                .expect("tip routed")
                .depth_mm
        };
        assert!((depth_at(3.0) - SupportStrength::Heavy.depth_mm()).abs() < 1e-6);
        assert!((depth_at(7.0) - 0.42).abs() < 1e-6, "explicit depth wins");
        assert!((depth_at(5.0) - cfg.contact_depth_mm).abs() < 1e-6);
    }

    #[test]
    fn routed_tip_never_shallower_than_45_degrees() {
        // Whatever column the router picks, the angled tip's lateral run must not exceed its
        // drop (≤45° from vertical), or the strut itself is an unprintable overhang.
        let wall = box_mesh(Vec3::new(5.0, 0.0, 0.0), Vec3::new(0.5, 10.0, 10.0));
        let slab = box_mesh(Vec3::new(5.5, 4.0, 7.8), Vec3::new(2.0, 2.0, 0.4));
        let model = model_of(&[wall, slab]);
        let grid = SolidGrid::build(&model);
        let contact = Vec3::new(5.8, 5.0, 7.8);
        let routed = route(
            &grid,
            &[pt(contact.x, contact.y, contact.z)],
            &SupportConfig::default(),
        );
        for tip in &routed.tips {
            let run = (tip.contact.x - tip.base.x).hypot(tip.contact.y - tip.base.y);
            let drop = tip.contact.z - tip.base.z;
            assert!(
                run <= drop + 1e-3,
                "tip tilt exceeds 45°: run={run}, drop={drop}"
            );
        }
    }
}
