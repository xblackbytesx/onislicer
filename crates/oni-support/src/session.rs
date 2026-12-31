// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reusable support-generation session: voxelize + detect once, rebuild cheaply per edit.
//!
//! [`SupportSession::new`] does the expensive, edit-independent work for one placed model +
//! config: slicing it into a `FineSolid` and choosing the contacts. [`SupportSession::build`]
//! layers a set of [`SupportEdits`] over those detected points — removals, per-support strength
//! overrides, manual additions — then hole-avoids, routes and tessellates the result. The app
//! caches the session per object (keyed to placement + config), so each click in the manual-edit
//! tool re-routes in milliseconds instead of re-slicing the whole grid. `AutoSupportGenerator`
//! is `new` + a `build` with empty edits.
//!
//! Everything here works in the session's **world (positioned) frame** — the app stores edits in
//! the object's local frame and transforms them before calling `build`.

use crate::brace;
use crate::fine::FineSolid;
use crate::route;
use crate::{avoid_holes, flakes, load, place, realize};
use glam::Vec3;
use oni_geo::support::{
    SupportConfig, SupportEdits, SupportError, SupportPoint, SupportPointKind, SupportStructure,
    SupportTip,
};
use oni_geo::{BlockedAreas, DrainHole, PositionedModel, ProtectedSide};
use oni_slice::CpuSlicer;
use std::sync::Arc;

/// How close to a generated point a removal or override marker must be to mean it: enough for a
/// contact that shifted a little on regenerating, too little to reach another support.
const MATCH_RADIUS_MM: f32 = 0.6;

/// Within this share of the spacing, a hand-placed support holds a spot that was left without one.
const HELD_BY_HAND: f32 = 0.6;

/// Cached detection state for one placed model + config; see the module docs.
pub struct SupportSession {
    solid: Arc<FineSolid>,
    /// Pieces only loose at the print's own layer height.
    loose: Arc<Vec<flakes::Flake>>,
    reached: Arc<place::Reached>,
    cfg: SupportConfig,
    /// Where no automatic support may touch the model.
    blocked: BlockedAreas,
    /// The generated contact points, **before** drain-hole avoidance (which depends on
    /// the model's editable drain holes and therefore runs per `build`).
    auto_points: Vec<SupportPoint>,
}

impl SupportSession {
    pub fn new(model: &PositionedModel, cfg: &SupportConfig) -> Result<Self, SupportError> {
        Self::for_print(model, cfg, None)
    }

    /// [`Self::new`] for a print in layers of `layer_um`: also anchors the pieces that only print
    /// loose at that layer height.
    pub fn for_print(
        model: &PositionedModel,
        cfg: &SupportConfig,
        layer_um: Option<u32>,
    ) -> Result<Self, SupportError> {
        if model.mesh.is_empty() {
            return Err(SupportError::EmptyModel);
        }
        // Every tunable bounds some loop below; a config from a damaged file must not hang us.
        let cfg = &cfg.clamped();
        // Sliced rather than read off the triangles, so imperfect meshes hold up.
        let slicer = CpuSlicer::new(model);
        let solid = FineSolid::from_slicer(model, &slicer);
        let loose = layer_um.map_or_else(Vec::new, |um| flakes::find(&slicer, &solid, um));
        drop(slicer);
        let blocked = BlockedAreas::default();
        let reached = place::Reached::default();
        let auto_points = place::contacts(model, &solid, &loose, cfg, &blocked, &reached);
        Ok(Self {
            solid: Arc::new(solid),
            loose: Arc::new(loose),
            reached: Arc::new(reached),
            cfg: *cfg,
            blocked,
            auto_points,
        })
    }

    /// The same session with these areas blocked instead: contacts are chosen again, on the slices
    /// it already has. `model` is the one it was made for.
    pub fn blocking(&self, model: &PositionedModel, blocked: BlockedAreas) -> Self {
        Self {
            auto_points: place::contacts(
                model,
                &self.solid,
                &self.loose,
                &self.cfg,
                &blocked,
                &self.reached,
            ),
            solid: self.solid.clone(),
            loose: self.loose.clone(),
            reached: self.reached.clone(),
            cfg: self.cfg,
            blocked,
        }
    }

    pub fn blocked(&self) -> &BlockedAreas {
        &self.blocked
    }

    /// The peak pull on each tip of a structure built here (N). `None` for one the pull does not go
    /// through: it stands on the model, or the piece it touches stands on the plate.
    pub fn loads(&self, s: &SupportStructure) -> Vec<Option<f32>> {
        let from_plate: Vec<usize> = (0..s.tips.len())
            .filter(|&i| {
                let t = &s.tips[i];
                t.base.z <= 0.0 || s.pillar_under(t).is_some_and(|p| p.on_plate)
            })
            .collect();
        let contacts: Vec<Vec3> = from_plate.iter().map(|&i| s.tips[i].contact).collect();
        let mut out = vec![None; s.tips.len()];
        for (i, l) in from_plate
            .into_iter()
            .zip(load::peaks(&self.solid, &contacts))
        {
            out[i] = l;
        }
        out
    }

    /// The config this session detected with; a differing config means the session is stale.
    pub fn cfg(&self) -> &SupportConfig {
        &self.cfg
    }

    /// Build the routed structure with `edits` applied (world frame — pass
    /// `&SupportEdits::default()` for pure auto). `drain_holes` are the model's world capsules:
    /// contacts are nudged off hole mouths, and any that can't be relocated go `unsupported`.
    ///
    /// Order matters: merge (auto + manual) → hole-avoid → removals → overrides → route. Markers
    /// are matched **after** hole avoidance so they anchor to the positions the user actually
    /// clicked in the viewport (the nudged ones), and removals skip `Manual` points — the app
    /// deletes manual placements from `edits.added` directly, so a leftover removal marker near a
    /// later manual placement must not eat it.
    pub fn build(&self, edits: &SupportEdits, drain_holes: &[DrainHole]) -> SupportStructure {
        self.build_beside(edits, drain_holes, None)
    }

    /// [`Self::build`], leaving `by_hand` (world frame) to the user: contacts chosen on that side
    /// are reported instead of supported, like those in a blocked area. Hand-placed ones touch the
    /// model anywhere.
    pub fn build_beside(
        &self,
        edits: &SupportEdits,
        drain_holes: &[DrainHole],
        by_hand: Option<ProtectedSide>,
    ) -> SupportStructure {
        // `manual_only` drops the auto layer: the user is supporting this object by hand from
        // scratch, so an added point must not surprise-spawn the whole auto set alongside it.
        let mut pts = if edits.manual_only {
            Vec::new()
        } else {
            self.auto_points.clone()
        };
        for a in &edits.added {
            pts.push(SupportPoint {
                pos: a.pos,
                kind: SupportPointKind::Manual,
                strength: a.strength,
                depth_mm: a.depth_mm,
                contact_radius_mm: a.contact_radius_mm,
                // A hand-placed point carries no surface normal yet (the click knows it, but it
                // would have to persist through `ManualSupport` in the object frame) — so these
                // keep the axis-aligned bury. Same behavior as before this change, never worse.
                normal: oni_geo::Vec3::ZERO,
                internal: false,
            });
        }
        let (mut pts, hole_blocked) = avoid_holes(pts, drain_holes, &self.cfg, &self.solid);

        let r_match = MATCH_RADIUS_MM;
        for m in &edits.removed {
            if let Some(i) = nearest_within(&pts, *m, r_match, true) {
                pts.remove(i);
            }
        }
        for (anchor, class) in &edits.overrides {
            if let Some(i) = nearest_within(&pts, *anchor, r_match, false) {
                pts[i].strength = Some(*class);
            }
        }
        for (anchor, depth) in &edits.depth_overrides {
            if let Some(i) = nearest_within(&pts, *anchor, r_match, false) {
                pts[i].depth_mm = Some(*depth);
            }
        }

        // After the edits, so one removed there by the user is not reported as missing.
        let side = by_hand.and_then(ProtectedSide::sanitized);
        let theirs = |p: &SupportPoint| {
            let on_side = |s: ProtectedSide| {
                !p.internal && p.normal.length_squared() > 0.5 && s.includes(-p.normal)
            };
            p.kind != SupportPointKind::Manual
                && (side.is_some_and(on_side) || self.blocked.touched_by(p))
        };
        let (left, pts): (Vec<_>, Vec<_>) = pts.into_iter().partition(theirs);

        let mut routed = route::route(&self.solid, &pts, &self.cfg, &self.blocked);
        // Bracing is always-live: this seam is the one funnel for Generate, transform regen,
        // project load AND every manual-edit click, so braces re-knit with each change and are
        // never stale (deliberately no separate "create bracings" action).
        routed.bridges = brace::brace(&self.solid, &routed.pillars, &self.cfg);
        routed.unsupported.extend(hole_blocked);
        routed.unsupported.extend(left);
        // Held by hand is held. One the user placed that can't be built is always reported.
        let by_hand: Vec<Vec3> = edits.added.iter().map(|a| a.pos).collect();
        let near = HELD_BY_HAND * self.cfg.point_spacing_mm;
        let holds = |t: &SupportTip, p: &SupportPoint| {
            t.contact.distance(p.pos) < near && by_hand.contains(&t.contact)
        };
        routed.unsupported.retain(|p| {
            p.kind == SupportPointKind::Manual || !routed.tips.iter().any(|t| holds(t, p))
        });
        let mut structure = SupportStructure {
            points: pts,
            tips: routed.tips,
            pillars: routed.pillars,
            bridges: routed.bridges,
            unsupported: routed.unsupported,
            raft: self.cfg.raft,
            solids: Vec::new(),
        };
        structure.solids = realize(&structure, &self.cfg);
        structure
    }
}

/// Index of the point nearest `target` within `radius`; `skip_manual` exempts user placements.
fn nearest_within(
    pts: &[SupportPoint],
    target: Vec3,
    radius: f32,
    skip_manual: bool,
) -> Option<usize> {
    let r2 = radius * radius;
    let mut best: Option<(f32, usize)> = None;
    for (i, p) in pts.iter().enumerate() {
        if skip_manual && p.kind == SupportPointKind::Manual {
            continue;
        }
        let d2 = (p.pos - target).length_squared();
        if d2 <= r2 && best.is_none_or(|(bd, _)| d2 < bd) {
            best = Some((d2, i));
        }
    }
    best.map(|(_, i)| i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;
    use oni_geo::support::{ManualSupport, SupportGenerator, SupportStrength};
    use oni_geo::{Mesh, PositionedModel, Triangle};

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

    /// A floating slab (needs supports) as the shared fixture.
    fn slab_session() -> (SupportSession, SupportStructure) {
        let model = PositionedModel::new(box_mesh(
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(10.0, 10.0, 0.4),
        ));
        let s = SupportSession::new(&model, &SupportConfig::default()).unwrap();
        let auto = s.build(&SupportEdits::default(), &[]);
        (s, auto)
    }

    #[test]
    fn empty_edits_match_the_auto_generator() {
        let model = PositionedModel::new(box_mesh(
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::new(10.0, 10.0, 0.4),
        ));
        let via_session = SupportSession::new(&model, &SupportConfig::default())
            .unwrap()
            .build(&SupportEdits::default(), &[]);
        let via_generator = crate::AutoSupportGenerator
            .generate(&model, &SupportConfig::default())
            .unwrap();
        assert_eq!(via_session.tips.len(), via_generator.tips.len());
        assert_eq!(via_session.pillars.len(), via_generator.pillars.len());
    }

    #[test]
    fn manual_addition_is_routed_as_mandatory() {
        let (s, auto) = slab_session();
        let edits = SupportEdits {
            added: vec![ManualSupport {
                pos: Vec3::new(1.7, 1.7, 5.0),
                strength: Some(SupportStrength::Heavy),
                depth_mm: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let built = s.build(&edits, &[]);
        assert_eq!(built.tips.len(), auto.tips.len() + 1, "one more support");
        // The manual tip exists at the placement, with Heavy radii on tip + pillar.
        let (hp, hc, _) = SupportStrength::Heavy.radii();
        let tip = built
            .tips
            .iter()
            .find(|t| (t.contact.x - 1.7).hypot(t.contact.y - 1.7) < 0.3)
            .expect("manual tip placed");
        assert!((tip.radius_mm - hc).abs() < 1e-6);
        assert!((tip.pillar_radius_mm - hp).abs() < 1e-6);
        assert!(
            built
                .pillars
                .iter()
                .any(|p| (p.radius_mm - hp).abs() < 1e-6),
            "a Heavy pillar exists"
        );
        assert!(
            built
                .points
                .iter()
                .any(|p| p.kind == SupportPointKind::Manual),
            "manual point persisted in the resolved set"
        );
    }

    #[test]
    fn a_support_placed_on_a_vertical_wall_leans_in_from_beside_it() {
        // Straight down from a wall is the wall itself, so the column has to stand clear of it.
        let model = PositionedModel::new(box_mesh(Vec3::ZERO, Vec3::new(10.0, 10.0, 20.0)));
        let s = SupportSession::new(&model, &SupportConfig::default()).unwrap();
        let edits = SupportEdits {
            added: vec![ManualSupport {
                pos: Vec3::new(10.0, 5.0, 12.0),
                strength: None,
                depth_mm: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let built = s.build(&edits, &[]);
        assert!(built.unsupported.is_empty());
        assert_eq!(built.pillars.len(), 1);
        let p = &built.pillars[0];
        assert!(p.on_plate && p.base.x - p.radius_mm > 10.0, "{p:?}");
    }

    /// Right beside one that stands, a spot that found no support is held. A support asked for there
    /// that can't be built is still missing, and the user hears about it.
    #[test]
    fn a_support_by_hand_that_fails_is_reported_even_beside_another() {
        // Under the right half of the slab, a block leaves a gap too narrow for a support.
        let mut mesh = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::new(10.0, 10.0, 0.4));
        let block = box_mesh(Vec3::new(5.0, 0.0, 0.0), Vec3::new(20.0, 10.0, 4.8));
        mesh.triangles.extend(block.triangles);
        let model = PositionedModel::new(Mesh::new(mesh.triangles));
        let cfg = SupportConfig::default();
        let s = SupportSession::new(&model, &cfg).unwrap();
        let hand = |x: f32| ManualSupport {
            pos: Vec3::new(x, 5.0, 5.0),
            ..Default::default()
        };
        let edits = SupportEdits {
            manual_only: true,
            added: vec![hand(4.0), hand(5.5)],
            ..Default::default()
        };
        let built = s.build(&edits, &[]);
        let left: Vec<f32> = built.unsupported.iter().map(|p| p.pos.x).collect();
        assert_eq!((built.tips.len(), left), (1, vec![5.5]));
    }

    #[test]
    fn removal_suppresses_only_the_nearest_point() {
        let (s, auto) = slab_session();
        let victim = auto.tips[0].contact;
        let edits = SupportEdits {
            removed: vec![victim],
            ..Default::default()
        };
        let built = s.build(&edits, &[]);
        assert_eq!(built.tips.len(), auto.tips.len() - 1, "exactly one removed");
        assert!(
            !built
                .tips
                .iter()
                .any(|t| (t.contact - victim).length() < 0.05),
            "the clicked support is gone"
        );
    }

    #[test]
    fn override_changes_one_pillar_only() {
        let (s, auto) = slab_session();
        let target = auto.tips[0].contact;
        let edits = SupportEdits {
            overrides: vec![(target, SupportStrength::Heavy)],
            ..Default::default()
        };
        let built = s.build(&edits, &[]);
        assert_eq!(built.tips.len(), auto.tips.len(), "same support count");
        let (hp, hc, _) = SupportStrength::Heavy.radii();
        let heavy_tips: Vec<_> = built
            .tips
            .iter()
            .filter(|t| (t.radius_mm - hc).abs() < 1e-6 && (t.pillar_radius_mm - hp).abs() < 1e-6)
            .collect();
        assert_eq!(heavy_tips.len(), 1, "exactly one support went Heavy");
        assert!(
            (heavy_tips[0].contact - target).length() < 0.05,
            "and it's the one that was clicked"
        );
    }

    #[test]
    fn removal_marker_never_eats_a_manual_point() {
        let (s, auto) = slab_session();
        let spot = auto.tips[0].contact;
        // Remove the auto point, then place a manual support at the same spot: the leftover
        // removal marker must not kill the manual placement.
        let edits = SupportEdits {
            added: vec![ManualSupport {
                pos: spot,
                strength: None,
                depth_mm: None,
                ..Default::default()
            }],
            removed: vec![spot],
            ..Default::default()
        };
        let built = s.build(&edits, &[]);
        assert_eq!(
            built.tips.len(),
            auto.tips.len(),
            "auto gone, manual in its place"
        );
        assert!(
            built
                .points
                .iter()
                .any(|p| p.kind == SupportPointKind::Manual && (p.pos - spot).length() < 0.05),
            "the manual point survives its co-located removal marker"
        );
    }

    #[test]
    fn depth_override_changes_one_tip_only() {
        let (s, auto) = slab_session();
        let target = auto.tips[0].contact;
        let edits = SupportEdits {
            depth_overrides: vec![(target, 0.5)],
            ..Default::default()
        };
        let built = s.build(&edits, &[]);
        assert_eq!(built.tips.len(), auto.tips.len(), "same support count");
        let deep: Vec<_> = built
            .tips
            .iter()
            .filter(|t| (t.depth_mm - 0.5).abs() < 1e-6)
            .collect();
        assert_eq!(deep.len(), 1, "exactly one tip got the depth override");
        assert!(
            (deep[0].contact - target).length() < 0.05,
            "and it's the one that was clicked"
        );
        let cfg_depth = s.cfg().contact_depth_mm;
        assert!(
            built
                .tips
                .iter()
                .filter(|t| (t.contact - target).length() >= 0.05)
                .all(|t| (t.depth_mm - cfg_depth).abs() < 1e-6),
            "every other tip keeps the config default depth"
        );
    }

    #[test]
    fn legacy_zero_radius_structures_realize_with_config_radii() {
        // Structures saved before per-support strength/depth have tip.pillar_radius_mm == 0,
        // tip.depth_mm == 0 and pillar.foot_radius_mm == 0 (serde defaults) — realize must fall
        // back to the config for all of them.
        let (s, auto) = slab_session();
        let cfg = *s.cfg();
        let mut legacy = auto.clone();
        for t in &mut legacy.tips {
            t.pillar_radius_mm = 0.0;
            t.depth_mm = 0.0;
        }
        for p in &mut legacy.pillars {
            p.foot_radius_mm = 0.0;
        }
        let modern = realize(&auto, &cfg);
        let old = realize(&legacy, &cfg);
        let count =
            |solids: &[oni_geo::Mesh]| -> usize { solids.iter().map(|m| m.triangles.len()).sum() };
        assert_eq!(
            count(&modern),
            count(&old),
            "legacy fallback must reproduce the same geometry"
        );
        let bbox = |solids: &[oni_geo::Mesh]| {
            solids
                .iter()
                .filter_map(|m| m.aabb())
                .reduce(|a, b| a.union(&b))
                .unwrap()
        };
        let (ba, bb) = (bbox(&modern), bbox(&old));
        assert!((ba.min - bb.min).length() < 1e-4 && (ba.max - bb.max).length() < 1e-4);
    }

    fn blocked(pos: Vec3, out: Vec3, radius_mm: f32) -> BlockedAreas {
        let area = oni_geo::BlockedArea {
            pos,
            out,
            radius_mm,
        };
        BlockedAreas::new(vec![area], oni_geo::Mat4::IDENTITY)
    }

    /// Around a small area the supports stand right beside it; in the middle of a large one
    /// nothing does, and that is reported until the user puts one there.
    #[test]
    fn supports_keep_out_of_a_blocked_area() {
        let slab = box_mesh(Vec3::new(0.0, 0.0, 10.0), Vec3::new(20.0, 20.0, 2.0));
        let model = PositionedModel::new(slab);
        let open = SupportSession::new(&model, &SupportConfig::default()).unwrap();
        let none = SupportEdits::default();
        let all = open.build(&none, &[]);
        let spot = all.tips[all.tips.len() / 2].contact;

        let small = open.blocking(&model, blocked(spot, -Vec3::Z, 1.0));
        let built = small.build(&none, &[]);
        assert!(built.unsupported.is_empty(), "{:?}", built.unsupported);
        assert!(built.tips.iter().all(|t| t.contact.distance(spot) >= 1.0));
        assert!(built.tips.iter().any(|t| t.contact.distance(spot) < 2.5));

        let large = open.blocking(&model, blocked(spot, -Vec3::Z, 5.0));
        let built = large.build(&none, &[]);
        assert!(built.tips.iter().all(|t| t.contact.distance(spot) >= 5.0));
        assert!(!built.unsupported.is_empty());
        assert!(built.unsupported.iter().all(|p| p.pos.distance(spot) < 5.0));
        let by_hand = SupportEdits {
            added: vec![ManualSupport {
                pos: built.unsupported[0].pos,
                strength: None,
                depth_mm: None,
                ..Default::default()
            }],
            ..none.clone()
        };
        let held = large.build(&by_hand, &[]);
        assert_eq!(held.tips.len(), built.tips.len() + 1);
        assert!(held.unsupported.len() < built.unsupported.len());

        // On the top of the slab it changes nothing, and neither does taking it away again.
        let above = blocked(Vec3::new(spot.x, spot.y, 12.0), Vec3::Z, 5.0);
        for s in [
            open.blocking(&model, above),
            large.blocking(&model, BlockedAreas::default()),
        ] {
            assert_eq!(s.build(&none, &[]).tips, all.tips);
        }
    }

    /// With supports allowed on the model, none stands in a blocked area either.
    #[test]
    fn no_support_stands_in_a_blocked_area() {
        // A roof over a wide table: straight down is the table.
        let mut mesh = box_mesh(Vec3::ZERO, Vec3::new(40.0, 40.0, 5.0));
        mesh.triangles
            .extend(box_mesh(Vec3::new(15.0, 15.0, 20.0), Vec3::new(8.0, 8.0, 2.0)).triangles);
        let model = PositionedModel::new(mesh);
        let cfg = SupportConfig {
            allow_on_model: true,
            ..SupportConfig::default()
        };
        let open = SupportSession::new(&model, &cfg).unwrap();
        let none = SupportEdits::default();
        let on_model = |s: &SupportStructure| s.pillars.iter().filter(|p| !p.on_plate).count();
        assert!(on_model(&open.build(&none, &[])) > 0);
        let table = blocked(Vec3::new(19.0, 19.0, 5.0), Vec3::Z, 12.0);
        let built = open.blocking(&model, table).build(&none, &[]);
        assert_eq!(on_model(&built), 0);
    }

    /// With a side left to the user nothing automatic touches it, what hangs there is reported,
    /// and a support placed there by hand takes its spot off the list.
    #[test]
    fn a_side_left_to_the_user_is_reported_until_held() {
        let slab = box_mesh(Vec3::new(0.0, 0.0, 10.0), Vec3::new(8.0, 8.0, 2.0));
        let model = PositionedModel::new(slab);
        let cfg = SupportConfig::default();
        let session = SupportSession::new(&model, &cfg).unwrap();
        let none = SupportEdits::default();
        let all = session.build(&none, &[]);
        let side = |dir: Vec3| {
            Some(ProtectedSide {
                dir,
                reach_deg: 60.0,
            })
        };
        let top = session.build_beside(&none, &[], side(Vec3::Z));
        assert_eq!(
            top.tips.len(),
            all.tips.len(),
            "the other side is not theirs"
        );
        let below = session.build_beside(&none, &[], side(-Vec3::Z));
        assert!(below.tips.is_empty());
        assert_eq!(below.unsupported.len(), all.tips.len());
        let by_hand = SupportEdits {
            added: vec![ManualSupport {
                pos: below.unsupported[0].pos,
                strength: None,
                depth_mm: None,
                ..Default::default()
            }],
            ..none
        };
        let held = session.build_beside(&by_hand, &[], side(-Vec3::Z));
        assert_eq!(held.tips.len(), 1);
        assert!(held.unsupported.len() < below.unsupported.len());
    }
}
