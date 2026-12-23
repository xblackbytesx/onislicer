// SPDX-License-Identifier: AGPL-3.0-or-later
//! Anchor contact points without cutting through the model. Every collision question goes to
//! [`FineSolid`], the model at close to print resolution, and **every part of a support is
//! checked before it is accepted**: the tip, the pillar body and the plate foot.
//!
//! The **base pillar is always vertical**. A landing, straight below the contact or a nearby
//! routed-around column, is accepted only when the pillar *body* (not just its centerline) is
//! clear all the way down to the surface it rests on: the plate, or the model when "support on
//! model" is on. On-model bases are sunk slightly into the surface so they always overlap real
//! material. Routed columns angle the tip up to the contact, capped at 45° from vertical so the
//! strut can't become an unprintable overhang itself. No downward struts, no tip points down.
//!
//! A contact close above other model surface gets a **stub**: the top part of a normal tip,
//! standing on that surface. It is only ever used across a real gap of at least [`MIN_GAP_MM`].
//!
//! Contacts with no clean route are reported `unsupported`, except mandatory anchors (islands,
//! minima, hand-placed points). Those retry with a slimmer body, and as a last resort stand
//! straight down on the model with a body that grazes what is beside it: a graze mark beats a
//! feature printing detached in the vat. Even then the axis is clear, so nothing goes *through*
//! the model.

use crate::fine::FineSolid;
use crate::tessellate::{bury_dir, FOOT_HEIGHT_MM};
use glam::Vec3;
use oni_geo::support::{Bridge, Pillar, SupportConfig, SupportPoint, SupportStrength, SupportTip};

/// Max lateral run per unit of drop for an angled tip (tan of the tilt from vertical; 1.0 = 45°).
const TIP_MAX_RUN_PER_DROP: f32 = 1.0;
/// The narrowest gap worth a support. Closer surfaces all but touch, and a stub that short is a
/// blob fusing them.
pub(crate) const MIN_GAP_MM: f32 = 0.3;
/// How far an on-model base sinks into the surface it stands on.
const EMBED_MM: f32 = 0.2;
/// The most of a wall's thickness a tip or an embedded base may use up, so neither comes out the
/// far side.
const MAX_WALL_SHARE: f32 = 0.6;

pub struct Routed {
    pub tips: Vec<SupportTip>,
    pub pillars: Vec<Pillar>,
    pub bridges: Vec<Bridge>,
    pub unsupported: Vec<SupportPoint>,
}

/// The radii one support is built with.
#[derive(Clone, Copy)]
struct Radii {
    pillar: f32,
    contact: f32,
    foot: f32,
}

/// Where a support column comes to rest.
#[derive(Clone, Copy)]
struct Landing {
    x: f32,
    y: f32,
    /// Z of the pillar base (embedded slightly below the surface for on-model landings).
    z: f32,
    on_plate: bool,
    /// Where the vertical pillar hands over to the tip cone. At `z` for a stub.
    joint_z: f32,
    /// Radius at the joint: the pillar's, or less for a stub.
    joint_r: f32,
}

pub fn route(solid: &FineSolid, points: &[SupportPoint], cfg: &SupportConfig) -> Routed {
    let mut tips = Vec::with_capacity(points.len());
    let mut pillars = Vec::new();
    let mut unsupported = Vec::new();

    for p in points {
        let Some((l, radii)) = landing_for(solid, p, cfg) else {
            // Couldn't reach without piercing: report it instead of planting a bad support.
            unsupported.push(*p);
            continue;
        };

        let tip_base = Vec3::new(l.x, l.y, l.joint_z);
        let mut tip = SupportTip {
            contact: p.pos,
            base: tip_base,
            radius_mm: radii.contact,
            pillar_radius_mm: l.joint_r,
            depth_mm: depth_for(p, cfg),
            normal: p.normal,
        };
        if p.depth_mm.is_none() {
            tip.depth_mm = depth_within_wall(solid, &tip);
        }
        tips.push(tip);
        if l.joint_z > l.z + 0.05 {
            let base = Vec3::new(l.x, l.y, l.z);
            pillars.push(Pillar {
                base,
                top: tip_base,
                radius_mm: radii.pillar,
                foot_radius_mm: if l.on_plate {
                    clear_foot(solid, base, radii)
                } else {
                    radii.foot
                },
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

/// Would [`route`] find a way to hold this point up?
pub(crate) fn reachable(solid: &FineSolid, p: &SupportPoint, cfg: &SupportConfig) -> bool {
    landing_for(solid, p, cfg).is_some()
}

/// Where the support for `p` stands, and the radii it is built with.
fn landing_for(
    solid: &FineSolid,
    p: &SupportPoint,
    cfg: &SupportConfig,
) -> Option<(Landing, Radii)> {
    // A support in a hollow has only the cavity floor to stand on, whatever the setting says.
    let cfg = &SupportConfig {
        allow_on_model: cfg.allow_on_model || p.internal,
        ..*cfg
    };
    // Per-support radii: the point's own strength class if overridden/manually set, else the
    // config (the global preset). Everything downstream follows the point's own radii, so one
    // Heavy pillar among Lights is really heavier.
    let radii = radii_for(p, cfg);
    if let Some(l) = clean_landing(solid, p.pos, cfg, radii) {
        return Some((l, radii));
    }
    if !p.kind.is_mandatory() {
        return None;
    }
    let slimmer = Radii {
        pillar: radii.pillar.min(SupportStrength::Light.radii().0),
        ..radii
    };
    if slimmer.pillar < radii.pillar {
        if let Some(l) = clean_landing(solid, p.pos, cfg, slimmer) {
            return Some((l, slimmer));
        }
    }
    grazing_landing(solid, p.pos, cfg, radii).map(|l| (l, radii))
}

/// The radii for a point: its own strength class, else the config's global values.
fn radii_for(p: &SupportPoint, cfg: &SupportConfig) -> Radii {
    let (pillar, contact, foot) = match p.strength {
        Some(s) => s.radii(),
        None => (
            cfg.pillar_radius_mm,
            cfg.contact_radius_mm,
            cfg.base_radius_mm,
        ),
    };
    Radii {
        pillar: pillar.max(0.05),
        contact,
        foot,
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

/// The tip's depth, held back where the wall is too thin for it so the point stays inside. A
/// depth the user set on this very support is theirs and never comes through here.
fn depth_within_wall(solid: &FineSolid, tip: &SupportTip) -> f32 {
    let axis = (tip.contact - tip.base).normalize_or_zero();
    let wall = solid.thickness(
        tip.contact,
        bury_dir(tip, axis),
        tip.depth_mm / MAX_WALL_SHARE + solid.layer_height(),
    );
    if wall > 0.0 {
        tip.depth_mm.min(wall * MAX_WALL_SHARE)
    } else {
        tip.depth_mm
    }
}

/// Base Z for standing on the surface at height `top`: sunk in so the two always fuse, but never
/// through a thin floor.
fn embed(solid: &FineSolid, x: f32, y: f32, top: f32) -> f32 {
    let floor = solid.thickness(
        Vec3::new(x, y, top),
        -Vec3::Z,
        EMBED_MM / MAX_WALL_SHARE + 0.1,
    );
    let sink = if floor > 0.0 {
        EMBED_MM.min(floor * MAX_WALL_SHARE)
    } else {
        EMBED_MM
    };
    (top - sink).max(0.0)
}

/// The nearest landing that touches the model nowhere but at its two ends.
fn clean_landing(
    solid: &FineSolid,
    contact: Vec3,
    cfg: &SupportConfig,
    radii: Radii,
) -> Option<Landing> {
    straight_landing(solid, contact, cfg, radii)
        .or_else(|| find_clear_column(solid, contact, cfg, radii))
}

/// How high beside the axis the landing surface may rise under the body and still be the surface
/// it merges into (locally sloped ground) rather than a wall to avoid.
fn landing_tolerance(r: f32) -> f32 {
    r.max(0.5)
}

/// Height of the first surface straight under the contact. Starts a layer below it, so the
/// supported surface itself is never what it finds.
pub(crate) fn surface_below(solid: &FineSolid, contact: Vec3) -> Option<f32> {
    solid.highest_below(contact.x, contact.y, contact.z - solid.layer_height(), 0.0)
}

/// The no-bend fast path: straight down from the contact.
fn straight_landing(
    solid: &FineSolid,
    contact: Vec3,
    cfg: &SupportConfig,
    radii: Radii,
) -> Option<Landing> {
    let (x, y) = (contact.x, contact.y);
    let joint_z = contact.z - cfg.tip_length_mm;
    let top = surface_below(solid, contact);
    let landing = match top {
        // Too close below for a pillar: only the tip fits.
        Some(top) if top > joint_z - 0.05 => stub(solid, contact, top, cfg, radii)?,
        None if joint_z <= 0.0 => Landing {
            x,
            y,
            z: 0.0,
            on_plate: true,
            joint_z: 0.0,
            joint_r: radii.pillar,
        },
        _ => {
            let (z, on_plate) = landing_at(solid, x, y, joint_z, cfg, radii.pillar)?;
            Landing {
                x,
                y,
                z,
                on_plate,
                joint_z,
                joint_r: radii.pillar,
            }
        }
    };
    tip_clear(solid, contact, &landing, radii.contact).then_some(landing)
}

/// A tip standing directly on the model at height `top`. It keeps the taper of a full tip, so a
/// short one is slim instead of a pillar-wide plug.
fn stub(
    solid: &FineSolid,
    contact: Vec3,
    top: f32,
    cfg: &SupportConfig,
    radii: Radii,
) -> Option<Landing> {
    let gap = contact.z - top;
    if !cfg.allow_on_model || gap < MIN_GAP_MM {
        return None;
    }
    let share = (gap / cfg.tip_length_mm.max(0.1)).min(1.0);
    let z = embed(solid, contact.x, contact.y, top);
    Some(Landing {
        x: contact.x,
        y: contact.y,
        z,
        on_plate: false,
        joint_z: z,
        joint_r: radii.contact + (radii.pillar - radii.contact).max(0.0) * share,
    })
}

/// Where a body of radius `r` descending from `z` at `(x, y)` can stand: `(base_z, on_plate)`, or
/// `None` when it would clip something above where it comes to rest.
fn landing_at(
    solid: &FineSolid,
    x: f32,
    y: f32,
    z: f32,
    cfg: &SupportConfig,
    r: f32,
) -> Option<(f32, bool)> {
    let Some(body) = solid.highest_below(x, y, z, r) else {
        return Some((0.0, true));
    };
    if !cfg.allow_on_model {
        return None;
    }
    // The first thing the body meets must be the surface under its axis (within the local slope),
    // not a wall beside the descent.
    let top = solid.highest_below(x, y, z, 0.0)?;
    (body <= top + landing_tolerance(r)).then(|| (embed(solid, x, y, top), false))
}

/// Is the tip cone clear of the model, apart from where it is meant to touch?
///
/// Next to the contact only the axis is checked: the cone leaves a face of up to 45° faster than
/// the face falls away, but not within the first fraction of a millimeter. A stub gets the same
/// allowance where it stands.
fn tip_clear(solid: &FineSolid, contact: Vec3, l: &Landing, contact_r: f32) -> bool {
    let base = Vec3::new(l.x, l.y, l.joint_z);
    let along = contact - base;
    let len = along.length();
    if len < 1e-3 {
        return false;
    }
    let at_surface = 1.5 * solid.layer_height();
    let near_contact = at_surface + 1.5 * contact_r;
    let is_stub = !l.on_plate && l.joint_z <= l.z + 0.05;
    // What a stub stands on: the embedded part, then ground sloping up under its rim.
    let (in_ground, near_ground) = if is_stub {
        (EMBED_MM + at_surface, EMBED_MM + at_surface + l.joint_r)
    } else {
        (0.0, 0.0)
    };
    let steps = (len / (0.5 * solid.layer_height())).ceil() as usize;
    (0..=steps).all(|i| {
        let t = i as f32 / steps as f32;
        let (from_base, to_contact) = (t * len, (1.0 - t) * len);
        if to_contact < at_surface || from_base < in_ground {
            return true;
        }
        let r = if to_contact < near_contact || from_base < near_ground {
            0.0
        } else {
            l.joint_r + (contact_r - l.joint_r) * t
        };
        !solid.disc_touches(base + along * t, r)
    })
}

/// Nearest column near the contact with a clean landing (plate or model) whose angled tip up to
/// the contact clears the model, tilt capped at 45° from vertical. Bounded so the bend stays
/// "within reason"; radial resolution scales with `cfg.route_around_steps`.
fn find_clear_column(
    solid: &FineSolid,
    contact: Vec3,
    cfg: &SupportConfig,
    radii: Radii,
) -> Option<Landing> {
    let max_off = (cfg.tip_length_mm * 1.5).clamp(2.0, 8.0);
    const DIRS: usize = 12;
    let steps = cfg.route_around_steps.max(1) as usize;
    for s in 1..=steps {
        let off = max_off * s as f32 / steps as f32;
        // The tip must drop at least as far as it runs sideways, or the strut itself becomes an
        // unprintable overhang.
        let joint_z = contact.z - cfg.tip_length_mm.max(off / TIP_MAX_RUN_PER_DROP);
        if joint_z <= 0.0 {
            break;
        }
        for d in 0..DIRS {
            let a = std::f32::consts::TAU * d as f32 / DIRS as f32;
            let (x, y) = (contact.x + off * a.cos(), contact.y + off * a.sin());
            // The joint itself must be in the open: the descent only looks below it.
            if solid.disc_touches(Vec3::new(x, y, joint_z), radii.pillar) {
                continue;
            }
            let Some((z, on_plate)) = landing_at(solid, x, y, joint_z, cfg, radii.pillar) else {
                continue;
            };
            let landing = Landing {
                x,
                y,
                z,
                on_plate,
                joint_z,
                joint_r: radii.pillar,
            };
            if tip_clear(solid, contact, &landing, radii.contact) {
                return Some(landing);
            }
        }
    }
    None
}

/// The last resort for a mandatory anchor: straight down onto the model, whatever the body grazes
/// on the way. The axis is clear by construction, since it stops at the first surface below.
fn grazing_landing(
    solid: &FineSolid,
    contact: Vec3,
    cfg: &SupportConfig,
    radii: Radii,
) -> Option<Landing> {
    if !cfg.allow_on_model {
        return None;
    }
    let top = surface_below(solid, contact)?;
    let joint_z = contact.z - cfg.tip_length_mm;
    if top > joint_z - 0.05 {
        return stub(solid, contact, top, cfg, radii);
    }
    Some(Landing {
        x: contact.x,
        y: contact.y,
        z: embed(solid, contact.x, contact.y, top),
        on_plate: false,
        joint_z,
        joint_r: radii.pillar,
    })
}

/// The widest plate foot, up to the wanted one, that does not reach into the model beside it.
fn clear_foot(solid: &FineSolid, base: Vec3, radii: Radii) -> f32 {
    let extra = (radii.foot - radii.pillar).max(0.0);
    [1.0, 0.75, 0.5, 0.25]
        .into_iter()
        .map(|share| radii.pillar + extra * share)
        .find(|&r| solid.strut_clear(base, r, base + Vec3::Z * FOOT_HEIGHT_MM, radii.pillar))
        .unwrap_or(radii.pillar)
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

    fn on_model() -> SupportConfig {
        SupportConfig {
            allow_on_model: true,
            ..SupportConfig::default()
        }
    }

    #[test]
    fn clear_column_routes_to_plate() {
        // A floating contact with nothing beneath → a plate-anchored pillar.
        let model = PositionedModel::new(box_mesh(
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(10.0, 10.0, 0.4),
        ));
        let solid = FineSolid::build(&model);
        let routed = route(&solid, &[pt(5.0, 5.0, 5.0)], &SupportConfig::default());
        assert!(routed.unsupported.is_empty());
        assert_eq!(routed.tips.len(), 1);
        assert!(routed
            .pillars
            .iter()
            .any(|p| p.on_plate && p.base.z.abs() < 0.6));
    }

    #[test]
    fn buried_contact_with_no_route_is_unsupported() {
        // A wide solid slab; a contact sits directly above its center. With on-model landing OFF and
        // no clear column anywhere within reach, the contact must be reported unsupported — never a
        // pillar driven down through the slab (and the mandatory-graze fallback must respect the
        // user's "no supports on model" choice).
        let model = PositionedModel::new(box_mesh(Vec3::ZERO, Vec3::new(20.0, 20.0, 4.0)));
        let solid = FineSolid::build(&model);
        let cfg = SupportConfig {
            allow_on_model: false,
            ..SupportConfig::default()
        };
        let routed = route(&solid, &[pt(10.0, 10.0, 6.0)], &cfg);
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
        let solid = FineSolid::build(&model);

        let routed = route(&solid, &[pt(5.8, 5.0, 7.8)], &SupportConfig::default());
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
        let solid = FineSolid::build(&model);

        let routed = route(&solid, &[pt(5.8, 5.0, 15.0)], &on_model());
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
        let solid = FineSolid::build(&model);
        let cfg = on_model();

        let island = pt(10.0, 10.0, 14.0); // pt() emits Island kind
        let routed = route(&solid, &[island], &cfg);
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
        let routed = route(&solid, &[overhang], &cfg);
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
            Vec3::new(10.0, 10.0, 1.0),
        ));
        let solid = FineSolid::build(&model);
        let cfg = SupportConfig::default();

        let mut class_pt = pt(3.0, 3.0, 5.0);
        class_pt.strength = Some(SupportStrength::Heavy);
        let mut explicit = pt(7.0, 7.0, 5.0);
        explicit.strength = Some(SupportStrength::Heavy);
        explicit.depth_mm = Some(0.42);
        let plain = pt(5.0, 5.0, 5.0);

        let routed = route(&solid, &[class_pt, explicit, plain], &cfg);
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
    fn a_tip_stays_inside_a_thin_wall() {
        let model = PositionedModel::new(box_mesh(
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(10.0, 10.0, 0.2),
        ));
        let solid = FineSolid::build(&model);
        let routed = route(&solid, &[pt(5.0, 5.0, 5.0)], &SupportConfig::default());
        let depth = routed.tips[0].depth_mm;
        assert!(depth > 0.05 && depth < 0.18, "{depth}");
    }

    #[test]
    fn a_slope_is_not_a_landing_for_its_own_support() {
        // The underside of a 40° ramp hanging in the air: every contact has open space below it,
        // so every one must get a pillar down to the plate, not a stub on the ramp itself.
        let ramp = box_mesh(Vec3::new(-6.0, -4.0, 0.0), Vec3::new(12.0, 8.0, 1.5)).transformed(
            &(glam::Mat4::from_translation(Vec3::new(0.0, 0.0, 12.0))
                * glam::Mat4::from_rotation_y(40f32.to_radians())),
        );
        let solid = FineSolid::build(&PositionedModel::new(ramp));
        let (sin, cos) = 40f32.to_radians().sin_cos();
        let points: Vec<_> = (-4..=4)
            .map(|i| {
                let u = i as f32 * 1.2;
                SupportPoint::with_normal(
                    Vec3::new(u * cos, 0.0, 12.0 - u * sin),
                    SupportPointKind::Overhang,
                    Vec3::new(sin, 0.0, cos),
                )
            })
            .collect();
        let routed = route(&solid, &points, &SupportConfig::default());
        assert!(routed.unsupported.is_empty(), "{:?}", routed.unsupported);
        assert_eq!(routed.pillars.len(), points.len());
        assert!(routed.pillars.iter().all(|p| p.on_plate));
    }

    #[test]
    fn routed_tip_never_shallower_than_45_degrees() {
        // Whatever column the router picks, the angled tip's lateral run must not exceed its
        // drop (≤45° from vertical), or the strut itself is an unprintable overhang.
        let wall = box_mesh(Vec3::new(5.0, 0.0, 0.0), Vec3::new(0.5, 10.0, 10.0));
        let slab = box_mesh(Vec3::new(5.5, 4.0, 7.8), Vec3::new(2.0, 2.0, 0.4));
        let model = model_of(&[wall, slab]);
        let solid = FineSolid::build(&model);
        let contact = Vec3::new(5.8, 5.0, 7.8);
        let routed = route(
            &solid,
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
