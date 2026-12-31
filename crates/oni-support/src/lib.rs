// SPDX-License-Identifier: AGPL-3.0-or-later
//! Automatic support generation for OniSlicer.
//!
//! Pipeline (per object, on its final placed orientation): **detect** where support is needed
//! (one walk up through the sliced layers, see `place`) → route
//! pillars to the plate/model, brace, and tessellate into `supports.solids` (one closed solid per
//! column / raft piece).
//!
//! Implements [`oni_geo::SupportGenerator`]; `wasm32`-clean (pure compute, reuses the CPU slicer
//! for island detection). Clean-room: built from the published scaffolding/tree-support papers and
//! our own slicer, not from any GPL/AGPL slicer source.

mod brace;
pub mod fine;
mod flakes;
mod load;
mod place;
pub mod raft;
pub mod route;
pub mod session;
pub mod tessellate;

pub use fine::FineSolid;
pub use session::SupportSession;

use glam::Vec3;
use oni_geo::support::{
    SupportConfig, SupportError, SupportGenerator, SupportPoint, SupportPointKind, SupportStructure,
};
use oni_geo::{DrainHole, Mesh, PositionedModel};

/// The OniSlicer auto-support generator.
#[derive(Debug, Clone, Copy, Default)]
pub struct AutoSupportGenerator;

impl SupportGenerator for AutoSupportGenerator {
    fn generate(
        &self,
        model: &PositionedModel,
        config: &SupportConfig,
    ) -> Result<SupportStructure, SupportError> {
        // One-shot generation = a session with no manual edits. Interactive callers keep the
        // session around instead (detection is the expensive half) — see `SupportSession`.
        Ok(SupportSession::new(model, config)?.build(
            &oni_geo::support::SupportEdits::default(),
            &model.drain_holes,
        ))
    }
}

/// Rebuild the world-space support solids from a resolved structure plus the `SupportConfig` it was
/// generated with (the config supplies the tip/foot radii + contact depth `tessellate` needs): one
/// closed mesh per support column, plus the raft pieces. Each solid is an independent even-odd fill
/// region at slice time (see `SupportStructure::solids`), which is what lets the deliberate overlaps
/// — tip penetration, feet in the raft — union instead of XOR-carving hollow. Deterministic, so it
/// reproduces the exact geometry — `generate` calls it for fresh supports, and the app calls it on
/// load to restore `solids` from the persisted resolved set (tips/pillars/bridges/raft), which never
/// stores the meshes themselves.
pub fn realize(structure: &SupportStructure, config: &SupportConfig) -> Vec<Mesh> {
    let mut solids = tessellate::tessellate(
        &structure.tips,
        &structure.pillars,
        &structure.bridges,
        config,
    );
    if let Some(raft_cfg) = &structure.raft {
        solids.extend(raft::build(&structure.pillars, raft_cfg));
    }
    solids
}

/// Move support contacts off drain holes so no tip prints inside one. Returns the kept contacts
/// (moved to the rim where needed) and any that found no surface there (the caller folds those into
/// `unsupported`). `holes` are world-space capsules `a→b`.
pub(crate) fn avoid_holes(
    points: Vec<SupportPoint>,
    holes: &[DrainHole],
    cfg: &SupportConfig,
    solid: &FineSolid,
) -> (Vec<SupportPoint>, Vec<SupportPoint>) {
    if holes.is_empty() {
        return (points, Vec::new());
    }
    let mut kept = Vec::with_capacity(points.len());
    let mut blocked = Vec::new();
    for p in points {
        let contact_r = p.contact_radius_mm.unwrap_or(cfg.contact_radius_mm);
        // One placed by hand beside a hole is meant to be there. It only has to miss the opening.
        let clearance = match p.kind {
            SupportPointKind::Manual => contact_r,
            _ => contact_r + cfg.hole_avoid_margin_mm.max(0.0),
        };
        match off_holes(p.pos, holes, clearance, solid) {
            Some(pos) => kept.push(SupportPoint { pos, ..p }),
            None => blocked.push(p),
        }
    }
    (kept, blocked)
}

/// Move a contact that is less than `clearance` from a hole sideways to that distance, and up or
/// down to the surface there. `None` when there is none, or when it is still in a hole after a few
/// passes (overlapping holes leaving no clear rim).
fn off_holes(pos: Vec3, holes: &[DrainHole], clearance: f32, solid: &FineSolid) -> Option<Vec3> {
    // In space, not from above: a hole far over or under the contact is not in its way.
    let nearest = |p: Vec3| {
        holes.iter().find_map(|h| {
            let axis = closest_point_on_segment(p, h.a, h.b);
            let need = h.radius_mm + clearance;
            (p.distance(axis) < need - 1e-3).then_some((axis, need))
        })
    };
    let mut cur = pos;
    for _ in 0..8 {
        let Some((axis, need)) = nearest(cur) else {
            return Some(cur);
        };
        let away = (cur - axis).truncate().try_normalize();
        let to = axis.truncate() + away.unwrap_or(glam::Vec2::X) * need;
        cur = solid.underside_near(to.extend(cur.z), need)?;
    }
    nearest(cur).is_none().then_some(cur)
}

/// Closest point on segment `a..b` to `p` (the slicer's equivalent is private to `oni-slice`).
fn closest_point_on_segment(p: Vec3, a: Vec3, b: Vec3) -> Vec3 {
    let ab = b - a;
    let len2 = ab.length_squared();
    if len2 < 1e-9 {
        return a;
    }
    a + ab * ((p - a).dot(ab) / len2).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;
    use oni_geo::{Mesh, PositionedModel, Triangle};

    /// Axis-aligned box `[min, min+size]` with outward-facing normals (12 triangles).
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
        let quad = |a: usize, b: usize, c: usize, d: usize| {
            [
                Triangle::new(p[a], p[b], p[c]),
                Triangle::new(p[a], p[c], p[d]),
            ]
        };
        let mut t = Vec::new();
        t.extend(quad(0, 3, 2, 1)); // bottom (normal -Z)
        t.extend(quad(4, 5, 6, 7)); // top    (normal +Z)
        t.extend(quad(0, 1, 5, 4)); // front
        t.extend(quad(2, 3, 7, 6)); // back
        t.extend(quad(1, 2, 6, 5)); // right
        t.extend(quad(0, 4, 7, 3)); // left
        Mesh::new(t)
    }

    #[test]
    fn box_on_plate_needs_no_supports() {
        // A solid box resting on the plate has no overhangs (bottom is on z=0) and no islands.
        let model = PositionedModel::new(box_mesh(Vec3::ZERO, Vec3::new(10.0, 10.0, 4.0)));
        let cfg = SupportConfig::default();
        let s = AutoSupportGenerator.generate(&model, &cfg).unwrap();
        assert!(
            s.points.is_empty(),
            "expected no support points, got {}",
            s.points.len()
        );
    }

    #[test]
    fn a_floating_slab_gets_an_anchor_and_a_grid() {
        let slab = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::new(10.0, 10.0, 0.4));
        let model = PositionedModel::new(slab);
        let cfg = SupportConfig::default();
        let s = AutoSupportGenerator.generate(&model, &cfg).unwrap();
        let islands = s.points.iter().filter(|p| p.kind.is_mandatory()).count();
        assert_eq!(islands, 1, "one piece, one anchor");
        // 10 × 10 mm at 3 mm spacing.
        assert!((9..=20).contains(&s.points.len()), "got {}", s.points.len());
    }

    #[test]
    fn supports_appear_in_slices_below_the_overhang() {
        use oni_slice::{CpuSlicer, SliceParams, Slicer};
        use oni_types::{AntiAlias, Mirror, Resolution};

        let slab = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::new(10.0, 10.0, 0.4));
        let mut model = PositionedModel::new(slab);
        let s = AutoSupportGenerator
            .generate(&model, &SupportConfig::default())
            .unwrap();
        model.supports = Some(s.into());

        // Slice at z≈0.95 mm — far below the slab, so anything lit must be support geometry.
        let slicer = CpuSlicer::new(&model);
        let params = SliceParams {
            resolution: Resolution::new(100, 100),
            pixel_size_um: (100.0, 100.0),
            layer_height_um: 100,
            plate_origin_mm: glam::Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
        };
        let layer = slicer.slice_layer(9, &params).unwrap();
        assert!(
            layer.bitmap.lit_pixels() > 0,
            "support pillars should be lit below the overhang"
        );
    }

    #[test]
    fn bracing_appears_on_tall_supports_and_stays_manifold() {
        // A slab floating at z=25: plate pillars ~20+ mm tall, thinned ~3 mm apart — well within
        // the default bracing gates (interval 3, span 5) → X-braces must appear, live from the
        // same build that routed the pillars.
        let slab = box_mesh(Vec3::new(0.0, 0.0, 25.0), Vec3::new(10.0, 10.0, 0.4));
        let model = PositionedModel::new(slab);
        let s = AutoSupportGenerator
            .generate(&model, &SupportConfig::default())
            .unwrap();
        assert!(
            !s.bridges.is_empty(),
            "tall neighbouring pillars must brace"
        );
        // One solid per support column plus one per brace (no raft here) — and every solid is an
        // independent even-odd fill region, so each must be a clean closed manifold.
        assert_eq!(s.solids.len(), s.tips.len() + s.bridges.len());
        for (i, m) in s.solids.iter().enumerate() {
            let h = oni_geo::analyze(m);
            assert!(h.is_clean(), "solid {i} must be clean: {h:?}");
        }
        // The ordering contract the edit tool's column picking relies on: `solids[i]` IS tip
        // `i`'s column — its AABB (grown by the contact embed) must contain the tip's contact.
        let cfg = SupportConfig::default();
        for (i, tip) in s.tips.iter().enumerate() {
            let bb = s.solids[i].aabb().expect("column not empty");
            let pad = cfg.contact_depth_mm + 1e-3;
            let c = tip.contact;
            assert!(
                c.x >= bb.min.x - pad
                    && c.x <= bb.max.x + pad
                    && c.y >= bb.min.y - pad
                    && c.y <= bb.max.y + pad
                    && c.z >= bb.min.z - pad
                    && c.z <= bb.max.z + pad,
                "solids[{i}] must be tip {i}'s column: contact {c:?} vs bbox {bb:?}"
            );
        }

        let off = SupportConfig {
            bracing: oni_geo::support::Bracing {
                enabled: false,
                ..Default::default()
            },
            ..SupportConfig::default()
        };
        let s2 = AutoSupportGenerator.generate(&model, &off).unwrap();
        assert!(s2.bridges.is_empty(), "bracing off must mean no braces");
    }

    #[test]
    fn floating_slab_pillars_reach_plate() {
        let slab = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::new(10.0, 10.0, 0.4));
        let model = PositionedModel::new(slab);
        let s = AutoSupportGenerator
            .generate(&model, &SupportConfig::default())
            .unwrap();

        assert!(!s.pillars.is_empty(), "expected pillars");
        assert!(
            s.pillars
                .iter()
                .any(|p| p.on_plate && p.base.z.abs() < 0.05),
            "expected a plate-anchored pillar at z=0"
        );
        assert!(!s.solids.is_empty(), "solids realized");
        let bb = s
            .solids
            .iter()
            .filter_map(|m| m.aabb())
            .reduce(|a, b| a.union(&b))
            .unwrap();
        assert!(
            bb.min.z < 0.5,
            "supports should reach the plate, min.z={}",
            bb.min.z
        );
        assert!(
            bb.max.z > 4.5,
            "supports should reach the slab, max.z={}",
            bb.max.z
        );
        // Every realized solid is its own even-odd fill region → each must be a closed manifold.
        for (i, m) in s.solids.iter().enumerate() {
            let h = oni_geo::analyze(m);
            assert!(h.is_clean(), "support solid {i} must be clean: {h:?}");
        }
    }

    #[test]
    fn raft_adds_geometry_under_the_supports() {
        use oni_geo::{Raft, RaftStyle};
        let slab = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::new(10.0, 10.0, 0.4));
        let model = PositionedModel::new(slab);

        let no_raft = AutoSupportGenerator
            .generate(&model, &SupportConfig::default())
            .unwrap();
        let cfg = SupportConfig {
            raft: Some(Raft {
                style: RaftStyle::Solid,
                ..Raft::default()
            }),
            ..SupportConfig::default()
        };
        let with_raft = AutoSupportGenerator.generate(&model, &cfg).unwrap();

        let count =
            |s: &SupportStructure| -> usize { s.solids.iter().map(|m| m.triangles.len()).sum() };
        assert!(
            count(&with_raft) > count(&no_raft),
            "raft must add triangles ({} vs {})",
            count(&with_raft),
            count(&no_raft)
        );
        // The raft slab sits at the plate.
        let min_z = with_raft
            .solids
            .iter()
            .filter_map(|m| m.aabb())
            .map(|b| b.min.z)
            .fold(f32::INFINITY, f32::min);
        assert!(min_z < 0.05);
    }

    /// A hole only keeps supports off its own rim, not off everything above and below it, and one
    /// that is moved stays on the surface. By hand, right beside the opening is fine.
    #[test]
    fn only_contacts_at_a_hole_move_and_they_stay_on_the_surface() {
        use oni_geo::support::SupportPointKind::{Manual, Overhang};
        // A slab at 10 mm, and one at 30 mm with a step in its underside at x = 8.
        let mut mesh = box_mesh(Vec3::new(0.0, 0.0, 10.0), Vec3::new(20.0, 10.0, 2.0));
        for (x, z) in [(0.0, 30.0), (8.0, 31.0)] {
            let part = box_mesh(Vec3::new(x, 0.0, z), Vec3::new(8.0, 10.0, 5.0));
            mesh.triangles.extend(part.triangles);
        }
        let solid = FineSolid::build(&PositionedModel::new(Mesh::new(mesh.triangles)));
        let cfg = SupportConfig::default();
        let hole = DrainHole {
            a: Vec3::new(7.0, 5.0, 29.0),
            b: Vec3::new(7.0, 5.0, 33.0),
            radius_mm: 1.0,
        };
        let at = |pos: Vec3, kind| {
            let p = SupportPoint {
                pos,
                kind,
                strength: None,
                depth_mm: None,
                contact_radius_mm: None,
                normal: Vec3::ZERO,
                internal: false,
            };
            let (kept, blocked) = avoid_holes(vec![p], &[hole], &cfg, &solid);
            assert_eq!(kept.len() + blocked.len(), 1);
            kept.first().map(|p| p.pos)
        };
        // Under the hole, but 19 mm lower.
        let below = Vec3::new(7.0, 5.0, 10.0);
        assert_eq!(at(below, Overhang), Some(below));
        // On its rim: up onto the step it is moved to.
        let moved = at(Vec3::new(7.9, 5.0, 30.0), Overhang).unwrap();
        assert!((moved.z - 31.0).abs() < 0.11 && moved.x > 8.5, "{moved}");
        // Beside the opening: moved by itself, left alone by hand.
        let beside = Vec3::new(5.6, 5.0, 30.0);
        assert!(at(beside, Overhang).unwrap().x < 5.5);
        assert_eq!(at(beside, Manual), Some(beside));
        // In the opening nothing can stand, by hand or not.
        let inside = at(Vec3::new(6.5, 5.0, 30.0), Manual).unwrap();
        assert!(inside.x < 6.0 - 0.5 * cfg.contact_radius_mm, "{inside}");
    }

    #[test]
    fn supports_avoid_drain_holes() {
        // A floating slab with a drain hole punched through its center: no support tip may land inside
        // the hole mouth, but the rest of the slab is still supported (contacts nudged to the rim).
        let slab = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::new(12.0, 12.0, 0.4));
        let mut model = PositionedModel::new(slab);
        model.drain_holes = vec![oni_geo::DrainHole {
            a: Vec3::new(6.0, 6.0, 5.2),
            b: Vec3::new(6.0, 6.0, 4.0),
            radius_mm: 2.0,
        }];
        let s = AutoSupportGenerator
            .generate(&model, &SupportConfig::default())
            .unwrap();
        assert!(
            !s.tips.is_empty(),
            "the slab away from the hole should still be supported"
        );
        for t in &s.tips {
            let d = (t.contact.x - 6.0).hypot(t.contact.y - 6.0);
            assert!(
                d >= 2.0,
                "tip at {:?} sits inside the drain-hole mouth (d={d})",
                t.contact
            );
        }
    }

    #[test]
    fn support_lands_on_lower_model() {
        // A slab floating above a solid platform should land its pillars on the platform top (z=2).
        let platform = box_mesh(Vec3::ZERO, Vec3::new(10.0, 10.0, 2.0));
        let slab = box_mesh(Vec3::new(3.0, 3.0, 8.0), Vec3::new(4.0, 4.0, 0.4));
        let mut tris = platform.triangles.clone();
        tris.extend(slab.triangles.clone());
        let model = PositionedModel::new(Mesh::new(tris));

        let s = AutoSupportGenerator
            .generate(
                &model,
                &SupportConfig {
                    allow_on_model: true,
                    ..SupportConfig::default()
                },
            )
            .unwrap();
        assert!(
            s.pillars
                .iter()
                .any(|p| !p.on_plate && (p.base.z - 2.0).abs() < 0.3),
            "expected a pillar landing on the platform top (z=2)"
        );
        // Anti-poke: nothing should drive straight to the plate through the platform.
        assert!(
            !s.pillars.is_empty() && s.pillars.iter().all(|p| !p.on_plate && p.base.z > 1.5),
            "no pillar may pass through the platform to reach the plate"
        );
    }

    #[test]
    fn nearby_islands_each_get_anchored() {
        // Two 1 mm cubes floating side by side, 0.6 mm apart — well inside one 3 mm thinning
        // cell. Each is a separate island and must keep its own support.
        let mut tris = box_mesh(Vec3::new(0.2, 0.2, 5.0), Vec3::splat(1.0)).triangles;
        tris.extend(box_mesh(Vec3::new(1.8, 0.2, 5.0), Vec3::splat(1.0)).triangles);
        let model = PositionedModel::new(Mesh::new(tris));
        let s = AutoSupportGenerator
            .generate(&model, &SupportConfig::default())
            .unwrap();
        assert!(
            s.unsupported.is_empty(),
            "nothing blocks a straight drop to the plate"
        );
        for cx in [0.7f32, 2.3] {
            assert!(
                s.tips
                    .iter()
                    .any(|t| (t.contact.x - cx).hypot(t.contact.y - 0.7) < 1.0),
                "cube at x≈{cx} lost its anchor; tips: {:?}",
                s.tips.iter().map(|t| t.contact).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn stacked_overhangs_both_supported() {
        // Two slabs sharing an XY footprint at z=5 and z=15: each tier needs its own grid of
        // supports (the upper tier's land on the lower slab).
        let mut tris = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::new(8.0, 8.0, 0.4)).triangles;
        tris.extend(box_mesh(Vec3::new(0.0, 0.0, 15.0), Vec3::new(8.0, 8.0, 0.4)).triangles);
        let model = PositionedModel::new(Mesh::new(tris));
        let s = AutoSupportGenerator
            .generate(
                &model,
                &SupportConfig {
                    allow_on_model: true,
                    ..SupportConfig::default()
                },
            )
            .unwrap();
        let lower = s
            .tips
            .iter()
            .filter(|t| (t.contact.z - 5.0).abs() < 1.0)
            .count();
        let upper = s
            .tips
            .iter()
            .filter(|t| (t.contact.z - 15.0).abs() < 1.0)
            .count();
        assert!(lower >= 4, "lower slab needs its own supports, got {lower}");
        assert!(upper >= 4, "upper slab needs its own supports, got {upper}");
    }

    /// End-to-end on the shape that prompted the fix. A sphere's supported band runs from the bottom
    /// pole out to the overhang threshold, so the face angle under a tip climbs steadily toward the
    /// rim — it is the shape where axis-aligned burying loses the most, and it loses it on exactly
    /// the outer tips a sweeping peel front loads hardest.
    ///
    /// Also guards the geometry: burying along the normal shears the buried frustum, and every
    /// column still has to come out a single closed manifold or it prints hollow under even-odd fill.
    #[test]
    fn a_sphere_gets_angled_burying_that_still_tessellates_cleanly() {
        let model = oni_geo::place_on_plate(
            oni_geo::Primitive::Sphere.build(20.0),
            Vec3::ONE,
            [0.0; 3],
            Vec3::new(30.0, 30.0, 0.0),
        );
        // Both presets from the report: High and Very high.
        for spacing in [2.0f32, 1.3] {
            let cfg = SupportConfig {
                point_spacing_mm: spacing,
                ..Default::default()
            };
            let s = AutoSupportGenerator.generate(&model, &cfg).unwrap();
            assert!(
                s.tips.len() > 10,
                "expected a forest at {spacing} mm, got {}",
                s.tips.len()
            );

            // Every tip on the sphere's underside is an overhang contact, so every one should know
            // which way the surface faces. A regression that dropped the normal anywhere upstream
            // (detection, thinning, hole avoidance, routing) shows up right here as zeros.
            let known = s
                .tips
                .iter()
                .filter(|t| t.normal.length_squared() > 0.5)
                .count();
            assert_eq!(
                known,
                s.tips.len(),
                "{} tip(s) lost their normal at {spacing} mm",
                s.tips.len() - known
            );

            // The band really does present angled faces — otherwise this would pass on a flat
            // underside and prove nothing.
            let lean =
                |t: &oni_geo::support::SupportTip| t.normal.dot(Vec3::Z).clamp(-1.0, 1.0).acos();
            let steepest = s.tips.iter().map(lean).fold(0.0f32, f32::max);
            assert!(
                steepest > 0.35, // ~20°
                "sphere should present faces off horizontal at {spacing} mm, steepest was {:.0}°",
                steepest.to_degrees()
            );

            for (i, m) in s.solids.iter().enumerate() {
                if m.triangles.is_empty() {
                    continue;
                }
                let h = oni_geo::analyze(m);
                assert!(
                    h.is_clean(),
                    "sheared column {i} is not a clean solid at {spacing} mm: {h:?}"
                );
            }
        }
    }
}
