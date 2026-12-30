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
//! Where the model fills everything nearby, a longer **arm** reaches over to a column beyond it:
//! the usual tip cone, then a full-width strut, still at 45° or steeper. The pull on the tip bends
//! an arm at its column, so arm and column thicken with the reach. Only when nothing closer works.
//!
//! Arms **share columns**: an arm ends on a column that already stands, thickened to carry the bend
//! of everything on it, whenever that takes less resin than a column of its own.
//!
//! **Sizes follow the pull** ([`load`]) on each contact: a tip pulled harder than its size is good for
//! gets thicker, and whatever leans is as thick as its own pull and reach ask for. Sizes the user
//! chose for one support are left alone.
//!
//! A contact close above other model surface gets a **stub**: the top part of a normal tip,
//! standing on that surface. It is only ever used across a real gap of at least [`MIN_GAP_MM`].
//!
//! Contacts with no clean route are reported `unsupported`, except mandatory anchors (islands,
//! minima, hand-placed points). Those retry with a slimmer body, and as a last resort stand
//! straight down on the model with a body that grazes what is beside it: a graze mark beats a
//! feature printing detached in the vat. Even then the axis is clear, so nothing goes *through*
//! the model.

use crate::fine::{for_each_index, FineSolid};
use crate::load;
use crate::tessellate::{bury_dir, FOOT_HEIGHT_MM};
use glam::Vec3;
use oni_geo::support::{Bridge, Pillar, SupportConfig, SupportPoint, SupportStrength, SupportTip};
use oni_geo::BlockedAreas;

/// Max lateral run per unit of drop for an angled tip (tan of the tilt from vertical; 1.0 = 45°).
const TIP_MAX_RUN_PER_DROP: f32 = 1.0;
/// The narrowest gap worth a support. Closer surfaces all but touch, and a stub that short is a
/// blob fusing them.
pub(crate) const MIN_GAP_MM: f32 = 0.3;
/// Run per unit of drop of an arm: at the limit, and steeper to pass under what is in the way.
const ARM_LEANS: [f32; 2] = [TIP_MAX_RUN_PER_DROP, 0.7];
/// The farthest an arm reaches sideways.
const MAX_ARM_MM: f32 = 20.0;
/// Reach is tried in steps of this.
const ARM_STEP_MM: f32 = 1.0;
/// Space between an arm and the model it passes, so it neither fuses to it nor cannot be cut out.
const ARM_CLEARANCE_MM: f32 = 0.15;
/// A shared column gets at most this many times the thickness of a plain one.
const MAX_THICKENING: f32 = 2.0;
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
    /// The pull on it, in times what the size it starts from is good for.
    pull: f32,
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
    /// See [`SupportTip::cone_mm`].
    cone: f32,
}

/// A pillar, and what decides how thick it is.
struct Column {
    landing: Landing,
    /// Its own radii, before anything else leaned on it.
    radii: Radii,
    pillar: Pillar,
    /// The tip standing on top, by point.
    owner: usize,
    /// Sum over its arms of the cube of the radius each needs.
    bend: f32,
    /// Others may end on it: it stands on the plate and its size is not one the user chose.
    shared: bool,
}

/// Nothing stands on the model in a `blocked` area. Contacts there are the caller's to leave out.
pub fn route(
    solid: &FineSolid,
    points: &[SupportPoint],
    cfg: &SupportConfig,
    blocked: &BlockedAreas,
) -> Routed {
    // Each point's search stands alone, and the ones that end in an arm or nowhere are long.
    let mut landings = for_each_index(points.len(), |i| {
        landing_for(solid, &points[i], cfg, 1.0, blocked)
    });
    let (pulls, loads) = fit_to_pull(solid, points, cfg, blocked, &mut landings);
    let mut placed: Vec<Option<SupportTip>> = points.iter().map(|_| None).collect();
    let mut columns: Vec<Column> = Vec::new();
    let is_arm = |i: &usize| landings[*i].is_some_and(|(l, _)| l.cone > 0.0);

    for i in (0..points.len()).filter(|i| !is_arm(i)) {
        if let Some((l, radii)) = landings[i] {
            placed[i] = Some(place(solid, &points[i], i, l, radii, cfg, &mut columns));
        }
    }
    // From the top down, so a column is as tall as anything that may still join it.
    let mut arms: Vec<usize> = (0..points.len())
        .filter(|i| is_arm(i) || landings[*i].is_none())
        .collect();
    arms.sort_by(|a, b| points[*b].pos.z.total_cmp(&points[*a].pos.z));
    for i in arms {
        let p = &points[i];
        let own = landings[i].map(|(l, radii)| (resin(&l, &radii, p.pos), l, radii));
        let most = own.map_or(f32::MAX, |(cost, ..)| cost);
        if let Some(join) = best_join(solid, p, cfg, pulls[i], &columns, &placed, most) {
            let c = &mut columns[join.column];
            c.bend = join.bend;
            thicken(solid, c, join.radius);
            if let Some(host) = placed[c.owner].as_mut() {
                // A leaned or straight tip widens from its pillar; an arm keeps its own size.
                if host.cone_mm == 0.0 {
                    host.pillar_radius_mm = join.radius;
                }
            }
            placed[i] = Some(tip_for(solid, p, cfg, join.at, join.arm));
        } else if let Some((_, l, radii)) = own {
            placed[i] = Some(place(solid, p, i, l, radii, cfg, &mut columns));
        }
    }

    for (tip, load) in placed.iter_mut().zip(&loads) {
        if let (Some(tip), Some(load)) = (tip, load) {
            tip.overloaded = *load > (1.0 + NEAR_ENOUGH) * load::safe_pull(tip.radius_mm);
        }
    }
    // Couldn't reach without piercing: reported instead of planting a bad support.
    let unsupported = points
        .iter()
        .zip(&placed)
        .filter(|(_, t)| t.is_none())
        .map(|(p, _)| *p)
        .collect();
    Routed {
        tips: placed.into_iter().flatten().collect(),
        pillars: columns.into_iter().map(|c| c.pillar).collect(),
        bridges: Vec::new(),
        unsupported,
    }
}

/// How far off a size may be before a support is worth routing again (share).
const NEAR_ENOUGH: f32 = 0.1;
/// The least pull a leaning support is built for, in times what its tip is good for. The pull is an
/// estimate, so a low one is not taken at its word.
const LEAST_PULL: f32 = 0.5;

/// Finds the pull on every support that has a landing and routes those again whose size it changes.
/// Returns, by point, the pull each is built for and the pull itself (N).
fn fit_to_pull(
    solid: &FineSolid,
    points: &[SupportPoint],
    cfg: &SupportConfig,
    blocked: &BlockedAreas,
    landings: &mut [Option<(Landing, Radii)>],
) -> (Vec<f32>, Vec<Option<f32>>) {
    let mut pulls = vec![1.0_f32; points.len()];
    let mut loads = vec![None; points.len()];
    // Twice: a support that no longer fits at its new size leaves its share to the others.
    for _ in 0..2 {
        let from_plate: Vec<usize> = (0..points.len())
            .filter(|&i| landings[i].is_some_and(|(l, _)| l.on_plate))
            .collect();
        let contacts: Vec<Vec3> = from_plate.iter().map(|&i| points[i].pos).collect();
        loads.fill(None);
        for (&i, l) in from_plate.iter().zip(load::peaks(solid, &contacts)) {
            loads[i] = l;
        }
        if !cfg.size_by_pull {
            break;
        }
        let mut again: Vec<usize> = Vec::new();
        for i in from_plate {
            let (Some(load), None) = (loads[i], points[i].strength) else {
                continue;
            };
            if points[i].contact_radius_mm.is_some() {
                continue;
            }
            let good_for = load::safe_pull(radii_for(&points[i], cfg, 1.0).contact);
            let pull = (load / good_for).max(LEAST_PULL);
            // Below that a straight support stays as it is.
            let straight = landings[i].is_some_and(|(l, _)| l.cone == 0.0);
            let (was, now) = if straight {
                (pulls[i].max(1.0), pull.max(1.0))
            } else {
                (pulls[i], pull)
            };
            if (now - was).abs() > NEAR_ENOUGH * was {
                pulls[i] = now;
                again.push(i);
            }
        }
        if again.is_empty() {
            break;
        }
        let new = for_each_index(again.len(), |n| {
            landing_for(solid, &points[again[n]], cfg, pulls[again[n]], blocked)
        });
        for (&i, l) in again.iter().zip(new) {
            // No room at that size: better held by the smaller one than not at all.
            landings[i] = l.or(landings[i]);
        }
    }
    (pulls, loads)
}

/// The tip of a support for `p` starting at `base` with body radius `body_r`.
fn tip_for(
    solid: &FineSolid,
    p: &SupportPoint,
    cfg: &SupportConfig,
    base: Vec3,
    arm: Arm,
) -> SupportTip {
    let mut tip = SupportTip {
        contact: p.pos,
        base,
        radius_mm: arm.contact_r,
        pillar_radius_mm: arm.body_r,
        depth_mm: depth_for(p, cfg),
        normal: p.normal,
        cone_mm: arm.cone,
        overloaded: false,
    };
    if p.depth_mm.is_none() {
        // A thicker contact goes in deeper too, up to what a Heavy one does.
        let heavy = SupportStrength::Heavy.depth_mm().max(tip.depth_mm);
        let thicker = arm.contact_r / radii_for(p, cfg, 1.0).contact.max(0.01);
        tip.depth_mm = (tip.depth_mm * thicker).min(heavy);
        tip.depth_mm = depth_within_wall(solid, &tip);
    }
    tip
}

/// The sizes a tip is built with.
#[derive(Clone, Copy)]
struct Arm {
    contact_r: f32,
    body_r: f32,
    cone: f32,
}

/// Builds the support for point `i` on a landing of its own.
fn place(
    solid: &FineSolid,
    p: &SupportPoint,
    i: usize,
    l: Landing,
    radii: Radii,
    cfg: &SupportConfig,
    columns: &mut Vec<Column>,
) -> SupportTip {
    let top = Vec3::new(l.x, l.y, l.joint_z);
    let arm = Arm {
        contact_r: radii.contact,
        body_r: l.joint_r,
        cone: l.cone,
    };
    let tip = tip_for(solid, p, cfg, top, arm);
    if l.joint_z <= l.z + 0.05 {
        return tip;
    }
    let base = Vec3::new(l.x, l.y, l.z);
    columns.push(Column {
        landing: l,
        radii,
        pillar: Pillar {
            base,
            top,
            radius_mm: radii.pillar,
            foot_radius_mm: if l.on_plate {
                clear_foot(solid, base, radii)
            } else {
                radii.foot
            },
            on_plate: l.on_plate,
        },
        owner: i,
        bend: if l.cone > 0.0 {
            radii.pillar.powi(3)
        } else {
            0.0
        },
        shared: l.on_plate && p.strength.is_none(),
    });
    tip
}

fn disc_area(r: f32) -> f32 {
    std::f32::consts::PI * r * r
}

/// Resin (mm³) in a support on its own column, tip taper aside.
fn resin(l: &Landing, radii: &Radii, contact: Vec3) -> f32 {
    let top = Vec3::new(l.x, l.y, l.joint_z);
    disc_area(radii.pillar) * (l.joint_z - l.z + contact.distance(top))
}

/// An arm ending on a column that is already there.
struct Join {
    column: usize,
    at: Vec3,
    arm: Arm,
    /// What the column then carries, and the radius that takes.
    bend: f32,
    radius: f32,
}

/// The column that holds `p` for the least resin, below `most`.
fn best_join(
    solid: &FineSolid,
    p: &SupportPoint,
    cfg: &SupportConfig,
    pull: f32,
    columns: &[Column],
    placed: &[Option<SupportTip>],
    most: f32,
) -> Option<Join> {
    let radii = radii_for(p, cfg, pull);
    let (near, cone) = (max_lean(cfg), cone_of(cfg));
    let mut options: Vec<(f32, Join)> = Vec::new();
    for (column, c) in columns.iter().enumerate().filter(|(_, c)| c.shared) {
        let run = p.pos.truncate().distance(c.pillar.base.truncate());
        if run > MAX_ARM_MM {
            continue;
        }
        let body_r = radii.pillar * thickening(run / near, pull);
        // Every arm is taken to bend the column the same way, as they mostly do: they come from
        // the same part of the model.
        let bend = c.bend + (radii.pillar.powi(3) * pull * run / near);
        let radius = bend.cbrt().max(c.pillar.radius_mm).max(body_r);
        if radius > MAX_THICKENING * c.radii.pillar.min(cfg.pillar_radius_mm) {
            continue;
        }
        let highest = (p.pos.z - run / TIP_MAX_RUN_PER_DROP).min(c.pillar.top.z - body_r);
        for at_z in [highest, p.pos.z - run / ARM_LEANS[1]] {
            let at = Vec3::new(c.pillar.base.x, c.pillar.base.y, at_z);
            let length = p.pos.distance(at);
            // Room for the whole cone outside the column, and a joint above its foot.
            let fits = run > radius + 0.5 * cone && length > cone + radius;
            if at_z > highest || at_z < c.pillar.base.z + FOOT_HEIGHT_MM + body_r || !fits {
                continue;
            }
            let height = c.pillar.top.z - c.pillar.base.z;
            let cost = disc_area(body_r) * length
                + (disc_area(radius) - disc_area(c.pillar.radius_mm)) * height;
            if cost < most {
                let arm = Arm {
                    contact_r: radii.contact,
                    body_r,
                    cone,
                };
                options.push((
                    cost,
                    Join {
                        column,
                        at,
                        arm,
                        bend,
                        radius,
                    },
                ));
            }
        }
    }
    options.sort_by(|a, b| a.0.total_cmp(&b.0));
    options.into_iter().map(|(_, join)| join).find(|join| {
        let c = &columns[join.column];
        let arm = Landing {
            x: join.at.x,
            y: join.at.y,
            joint_z: join.at.z,
            joint_r: join.arm.body_r,
            cone,
            ..c.landing
        };
        arm_clear(solid, p.pos, join.at, cone, join.arm.body_r)
            && tip_clear(solid, p.pos, &arm, radii.contact)
            && can_thicken(solid, c, placed[c.owner].as_ref(), join.radius)
    })
}

/// Is there room for this column, and the tip on it, at radius `r`?
fn can_thicken(solid: &FineSolid, c: &Column, owner: Option<&SupportTip>, r: f32) -> bool {
    if r <= c.pillar.radius_mm {
        return true;
    }
    let (l, wide) = (&c.landing, r + ARM_CLEARANCE_MM);
    let top = shared_top(c);
    let stands =
        !solid.disc_touches(top, wide) && solid.highest_below(l.x, l.y, top.z, wide).is_none();
    stands
        && owner.is_none_or(|o| {
            let wider = Landing { joint_r: r, ..*l };
            o.cone_mm > 0.0 || tip_clear(solid, o.contact, &wider, o.radius_mm)
        })
}

/// Where a column ends once others lean on it. One that ended in an arm goes on past that joint, so
/// the arm starts inside it at its full width instead of balancing on the end.
fn shared_top(c: &Column) -> Vec3 {
    let l = &c.landing;
    let past = if l.cone > 0.0 { l.joint_r } else { 0.0 };
    Vec3::new(l.x, l.y, l.joint_z + past)
}

fn thicken(solid: &FineSolid, c: &mut Column, r: f32) {
    if r > c.pillar.radius_mm {
        c.pillar.top = shared_top(c);
        c.pillar.radius_mm = r;
        let radii = Radii {
            pillar: r,
            foot: c.radii.foot * r / c.radii.pillar,
            ..c.radii
        };
        c.pillar.foot_radius_mm = clear_foot(solid, c.pillar.base, radii);
    }
}

/// Would [`route`] find a way to hold this point up? Without `arms`, one that needs no arm.
pub(crate) fn reachable(
    solid: &FineSolid,
    p: &SupportPoint,
    cfg: &SupportConfig,
    blocked: &BlockedAreas,
    arms: bool,
) -> bool {
    if arms {
        landing_for(solid, p, cfg, 1.0, blocked).is_some()
    } else {
        let near = |cfg: &SupportConfig| near_landing(solid, p, cfg, 1.0);
        off_blocked(p, &config_for(p, cfg), blocked, near).is_some()
    }
}

/// What `find` comes up with, or, when that stands on the model in a blocked area, what it finds
/// with only the plate to stand on. The floor of a cavity is never blocked.
fn off_blocked(
    p: &SupportPoint,
    cfg: &SupportConfig,
    blocked: &BlockedAreas,
    find: impl Fn(&SupportConfig) -> Option<(Landing, Radii)>,
) -> Option<(Landing, Radii)> {
    let found = find(cfg)?;
    let l = &found.0;
    if l.on_plate || p.internal || !blocked.stood_on_at(Vec3::new(l.x, l.y, l.z)) {
        return Some(found);
    }
    find(&SupportConfig {
        allow_on_model: false,
        ..*cfg
    })
}

/// A support in a hollow has only the cavity floor to stand on, whatever the setting says.
fn config_for(p: &SupportPoint, cfg: &SupportConfig) -> SupportConfig {
    SupportConfig {
        allow_on_model: cfg.allow_on_model || p.internal,
        ..*cfg
    }
}

/// Where the support for `p` stands, and the radii it is built with.
fn landing_for(
    solid: &FineSolid,
    p: &SupportPoint,
    cfg: &SupportConfig,
    pull: f32,
    blocked: &BlockedAreas,
) -> Option<(Landing, Radii)> {
    off_blocked(p, &config_for(p, cfg), blocked, |cfg| {
        let radii = radii_for(p, cfg, pull);
        near_landing(solid, p, cfg, pull)
            .or_else(|| arm_landing(solid, p.pos, cfg, radii))
            .or_else(|| {
                let grazing = p
                    .kind
                    .is_mandatory()
                    .then(|| grazing_landing(solid, p.pos, cfg, radii));
                grazing.flatten().map(|l| (l, radii))
            })
    })
}

/// A clean landing at or right beside the contact.
fn near_landing(
    solid: &FineSolid,
    p: &SupportPoint,
    cfg: &SupportConfig,
    pull: f32,
) -> Option<(Landing, Radii)> {
    // Per-support radii: the point's own strength class if overridden/manually set, else the
    // config (the global preset). Everything downstream follows the point's own radii, so one
    // Heavy pillar among Lights is really heavier.
    let radii = radii_for(p, cfg, pull);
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
    if slimmer.pillar >= radii.pillar {
        return None;
    }
    clean_landing(solid, p.pos, cfg, slimmer).map(|l| (l, slimmer))
}

/// The radii for a point: its own contact size if it has one, its strength class, else the config's global values with a contact
/// that is good for `pull` times as much, up to that of a Heavy support.
fn radii_for(p: &SupportPoint, cfg: &SupportConfig, pull: f32) -> Radii {
    let (pillar, contact, foot) = match p.strength {
        Some(s) => s.radii(),
        None => (
            cfg.pillar_radius_mm,
            cfg.contact_radius_mm,
            cfg.base_radius_mm,
        ),
    };
    let contact = p.contact_radius_mm.unwrap_or(contact);
    let most = SupportStrength::Heavy.radii().1.max(contact);
    Radii {
        pillar: pillar.max(0.05),
        contact: (contact * pull.max(1.0).sqrt()).min(most),
        foot,
        pull,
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
            cone: 0.0,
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
                cone: 0.0,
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
        cone: 0.0,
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
            let cone = if l.cone > 0.0 { l.cone } else { len };
            contact_r + (l.joint_r - contact_r) * (to_contact / cone).min(1.0)
        };
        !solid.disc_touches(base + along * t, r)
    })
}

/// How far the tip alone may lean sideways.
fn max_lean(cfg: &SupportConfig) -> f32 {
    (cfg.tip_length_mm * 1.5).clamp(2.0, 8.0)
}

/// How much thicker than plain a support leaning `reach` times the longest lean of a tip must be,
/// pulled with `pull` times what its tip is good for. It bends in proportion to both and resists
/// with the cube of its radius.
fn thickening(reach: f32, pull: f32) -> f32 {
    (reach * pull).cbrt().max(1.0)
}

/// The length of the cone an arm ends in.
fn cone_of(cfg: &SupportConfig) -> f32 {
    cfg.tip_length_mm.max(MIN_GAP_MM)
}

/// The nearest column an arm can reach, and the radii that arm needs.
fn arm_landing(
    solid: &FineSolid,
    contact: Vec3,
    cfg: &SupportConfig,
    radii: Radii,
) -> Option<(Landing, Radii)> {
    const DIRS: usize = 24;
    let near = max_lean(cfg);
    let cone = cone_of(cfg);
    let steps = ((MAX_ARM_MM - near) / ARM_STEP_MM) as usize;
    (1..=steps).find_map(|s| {
        let run = near + s as f32 * ARM_STEP_MM;
        let thicker = thickening(run / near, radii.pull);
        let radii = Radii {
            pillar: radii.pillar * thicker,
            foot: radii.foot * thicker,
            ..radii
        };
        ARM_LEANS.iter().find_map(|lean| {
            let joint_z = contact.z - run / lean;
            if joint_z <= FOOT_HEIGHT_MM + radii.pillar {
                return None;
            }
            (0..DIRS).find_map(|d| {
                let a = std::f32::consts::TAU * d as f32 / DIRS as f32;
                let (x, y) = (contact.x + run * a.cos(), contact.y + run * a.sin());
                let wide = radii.pillar + ARM_CLEARANCE_MM;
                if solid.disc_touches(Vec3::new(x, y, joint_z), wide) {
                    return None;
                }
                let joint = Vec3::new(x, y, joint_z);
                if !arm_clear(solid, contact, joint, cone, radii.pillar) {
                    return None;
                }
                let (z, on_plate) = landing_at(solid, x, y, joint_z, cfg, wide)?;
                let landing = Landing {
                    x,
                    y,
                    z,
                    on_plate,
                    joint_z,
                    joint_r: radii.pillar,
                    cone,
                };
                (joint_z > z + radii.pillar && tip_clear(solid, contact, &landing, radii.contact))
                    .then_some((landing, radii))
            })
        })
    })
}

/// Does the full-width part of an arm of radius `r` pass the model with room to spare?
fn arm_clear(solid: &FineSolid, contact: Vec3, joint: Vec3, cone: f32, r: f32) -> bool {
    let along = (joint - contact).normalize_or_zero();
    let from = contact + along * cone;
    // Cut level, a leaning strut is an ellipse: discs at both ends of it and one in between.
    let level = Vec3::new(along.x, along.y, 0.0).normalize_or_zero();
    let stretch = r * (1.0 / along.z.abs().max(0.1) - 1.0);
    let wide = r + ARM_CLEARANCE_MM;
    [0.0, stretch, -stretch].into_iter().all(|o| {
        let shift = level * o;
        solid.strut_clear(from + shift, wide, joint + shift, wide)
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
    let max_off = max_lean(cfg);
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
        let radii = Radii {
            pillar: radii.pillar * thickening(off / max_off, radii.pull),
            ..radii
        };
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
                cone: 0.0,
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
        cone: 0.0,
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
    fn route(solid: &FineSolid, points: &[SupportPoint], cfg: &SupportConfig) -> Routed {
        super::route(solid, points, cfg, &BlockedAreas::default())
    }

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

    /// A contact 6 mm in from the edge of a table that covers the plate below it.
    fn over_a_table() -> (FineSolid, SupportPoint) {
        let table = box_mesh(Vec3::ZERO, Vec3::new(20.0, 20.0, 6.0));
        let shelf = box_mesh(Vec3::new(12.0, 8.0, 22.0), Vec3::new(4.0, 4.0, 1.0));
        let solid = FineSolid::build(&model_of(&[table, shelf]));
        let p = SupportPoint::new(Vec3::new(14.0, 10.0, 22.0), SupportPointKind::Overhang);
        (solid, p)
    }

    #[test]
    fn an_arm_reaches_past_the_model_to_the_plate() {
        let (solid, p) = over_a_table();
        let cfg = SupportConfig::default();
        assert!(!reachable(
            &solid,
            &p,
            &cfg,
            &BlockedAreas::default(),
            false
        ));
        let routed = route(&solid, &[p], &cfg);
        assert!(routed.unsupported.is_empty());
        let (tip, pillar) = (&routed.tips[0], &routed.pillars[0]);
        assert!(pillar.on_plate && pillar.top == tip.base);
        assert!(pillar.base.x > 20.0 + pillar.radius_mm, "{pillar:?}");
        let to_joint = tip.contact - tip.base;
        let (reach, drop) = (to_joint.truncate().length(), to_joint.z);
        assert!(
            reach > 6.0 && reach < 9.0,
            "no longer than it must be: {reach}"
        );
        assert!(reach <= drop + 1e-3);
        // The point keeps its fine cone; only the arm and its column are heavier.
        assert_eq!(tip.cone_mm, cfg.tip_length_mm);
        assert_eq!(tip.radius_mm, cfg.contact_radius_mm);
        assert!(pillar.radius_mm > 1.15 * cfg.pillar_radius_mm);
        assert_eq!(tip.pillar_radius_mm, pillar.radius_mm);
    }

    #[test]
    fn neighboring_arms_share_a_column() {
        let table = box_mesh(Vec3::ZERO, Vec3::new(20.0, 20.0, 6.0));
        let shelf = box_mesh(Vec3::new(12.0, 5.0, 40.0), Vec3::new(4.0, 10.0, 1.0));
        let solid = FineSolid::build(&model_of(&[table, shelf]));
        let points: Vec<_> = (0..3)
            .map(|i| {
                let at = Vec3::new(14.0, 7.0 + 3.0 * i as f32, 40.0);
                SupportPoint::new(at, SupportPointKind::Overhang)
            })
            .collect();
        let cfg = SupportConfig {
            size_by_pull: false,
            ..SupportConfig::default()
        };
        let alone = route(&solid, &points[..1], &cfg).pillars[0].radius_mm;
        let routed = route(&solid, &points, &cfg);
        assert_eq!(routed.tips.len(), 3);
        assert_eq!(routed.pillars.len(), 1, "{:?}", routed.pillars);
        let pillar = routed.pillars[0];
        assert!(pillar.radius_mm > 1.2 * alone, "thicker for three");
        assert!(pillar.radius_mm <= MAX_THICKENING * cfg.pillar_radius_mm);
        for t in &routed.tips {
            assert_eq!(t.base.truncate(), pillar.base.truncate());
            // Every arm starts inside the column, a full arm width below its end.
            assert!(t.base.z <= pillar.top.z - t.pillar_radius_mm + 1e-3);
            assert!(t.pillar_radius_mm <= pillar.radius_mm);
        }

        // A column whose size the user chose is left at that size, so nothing joins it.
        let mut points = points;
        points[0].strength = Some(SupportStrength::Heavy);
        let routed = route(&solid, &points, &cfg);
        assert!(routed.pillars.len() > 1);
        assert_eq!(routed.unsupported.len(), 0);
    }

    #[test]
    fn a_support_is_as_thick_as_the_pull_on_it_asks() {
        // One support in the middle of a plate, for more and more plate.
        let cfg = SupportConfig::default();
        let tip = |side: f32, cfg: &SupportConfig, strength| {
            let plate = box_mesh(Vec3::new(0.0, 0.0, 8.0), Vec3::new(side, side, 2.0));
            let mut p = pt(side / 2.0, side / 2.0, 8.0);
            p.strength = strength;
            let solid = FineSolid::build(&PositionedModel::new(plate));
            route(&solid, &[p], cfg).tips[0]
        };
        let small = tip(3.0, &cfg, None);
        assert_eq!(
            (small.radius_mm, small.overloaded),
            (cfg.contact_radius_mm, false)
        );
        let more = tip(6.0, &cfg, None);
        assert!(more.radius_mm > 1.2 * cfg.contact_radius_mm && !more.overloaded);
        assert!(more.depth_mm > cfg.contact_depth_mm);
        let good_for = load::safe_pull(more.radius_mm);
        assert!(good_for > 0.044 * 36.0 * 0.95, "{good_for}");
        // As thick as it gets, and said to be too weak.
        let much = tip(12.0, &cfg, None);
        assert_eq!(much.radius_mm, SupportStrength::Heavy.radii().1);
        assert!(much.overloaded);
        // A size of its own stays what it is, on any load.
        let plate = box_mesh(Vec3::new(0.0, 0.0, 8.0), Vec3::new(12.0, 12.0, 2.0));
        let mut own = pt(6.0, 6.0, 8.0);
        own.contact_radius_mm = Some(0.3);
        let solid = FineSolid::build(&PositionedModel::new(plate));
        assert_eq!(route(&solid, &[own], &cfg).tips[0].radius_mm, 0.3);
        // Sizes the user chose stay, but are looked at too.
        let light = tip(6.0, &cfg, Some(SupportStrength::Light));
        assert_eq!(light.radius_mm, SupportStrength::Light.radii().1);
        assert!(light.overloaded);
        let fixed = SupportConfig {
            size_by_pull: false,
            ..cfg
        };
        assert_eq!(tip(6.0, &fixed, None).radius_mm, cfg.contact_radius_mm);
    }

    #[test]
    fn nothing_is_reached_farther_than_an_arm_goes() {
        let table = box_mesh(Vec3::ZERO, Vec3::new(50.0, 50.0, 4.0));
        let shelf = box_mesh(Vec3::new(23.0, 23.0, 40.0), Vec3::new(4.0, 4.0, 1.0));
        let solid = FineSolid::build(&model_of(&[table, shelf]));
        let p = pt(25.0, 25.0, 40.0);
        assert_eq!(
            route(&solid, &[p], &SupportConfig::default())
                .unsupported
                .len(),
            1
        );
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
        let cfg = SupportConfig {
            size_by_pull: false,
            ..SupportConfig::default()
        };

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
