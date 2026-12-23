// SPDX-License-Identifier: AGPL-3.0-or-later
//! Automatic support generation for OniSlicer.
//!
//! Pipeline (per object, on its final placed orientation): **detect** where support is needed
//! (overhang faces + slice-based islands) → **sample/thin** to discrete contact points → route
//! pillars to the plate/model, brace, and tessellate into `supports.solids` (one closed solid per
//! column / raft piece).
//!
//! Implements [`oni_geo::SupportGenerator`]; `wasm32`-clean (pure compute, reuses the CPU slicer
//! for island detection). Clean-room: built from the published scaffolding/tree-support papers and
//! our own slicer, not from any GPL/AGPL slicer source.

mod brace;
pub mod detect;
pub mod fine;
pub mod raft;
pub mod route;
pub mod session;
pub mod solid;
pub mod tessellate;

pub use detect::{island_points, overhang_points};
pub use fine::FineSolid;
pub use session::SupportSession;
pub use solid::SolidGrid;

use glam::Vec3;
use oni_geo::support::{
    SupportConfig, SupportError, SupportGenerator, SupportPoint, SupportStructure,
};
use oni_geo::{DrainHole, Mesh, PositionedModel};
use std::collections::{BTreeMap, HashSet};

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

/// Thin **overhang** points to one per `spacing`-sized 3D bucket (XY cell × Z band), preferring
/// the lowest tip in each bucket; buckets already holding a mandatory point contribute no extra
/// overhang point. Z-banding keeps stacked overhangs in the same column independently supported
/// (the old XY-only cells silently dropped whole tiers).
///
/// **Mandatory points (islands / minima) are never merged or dropped**: detection emits exactly
/// one anchor per island, so merging two of them guarantees one feature prints detached in the
/// vat — the worst support failure there is.
///
/// Output order is deterministic (mandatory points in input order, then overhang buckets in key
/// order): the tip order feeds the solids' index contract, bracing partner choice and the project
/// file, so a regenerate on the same input must reproduce the same structure.
pub fn thin_points(points: Vec<SupportPoint>, spacing_mm: f32) -> Vec<SupportPoint> {
    let s = spacing_mm.max(0.3);
    let bucket = |p: &SupportPoint| {
        (
            (p.pos.x / s).floor() as i32,
            (p.pos.y / s).floor() as i32,
            (p.pos.z / s).floor() as i32,
        )
    };
    let mut out: Vec<SupportPoint> = Vec::new();
    let mut covered: HashSet<(i32, i32, i32)> = HashSet::new();
    for p in &points {
        if p.kind.is_mandatory() {
            covered.insert(bucket(p));
            out.push(*p);
        }
    }
    let mut cells: BTreeMap<(i32, i32, i32), SupportPoint> = BTreeMap::new();
    for p in points {
        if p.kind.is_mandatory() {
            continue;
        }
        let key = bucket(&p);
        if covered.contains(&key) {
            continue; // a mandatory anchor already serves this bucket
        }
        match cells.get(&key) {
            Some(existing) if existing.pos.z <= p.pos.z => {}
            _ => {
                cells.insert(key, p);
            }
        }
    }
    out.extend(cells.into_values());
    out
}

/// Move support contacts off drain-hole mouths so no tip prints inside a hole. Returns the kept
/// contacts (nudged to the rim where needed) and any that couldn't be relocated onto surrounding
/// material (the caller folds those into `unsupported`). `holes` are world-space capsules `a→b`.
pub(crate) fn avoid_holes(
    points: Vec<SupportPoint>,
    holes: &[DrainHole],
    cfg: &SupportConfig,
) -> (Vec<SupportPoint>, Vec<SupportPoint>) {
    if holes.is_empty() {
        return (points, Vec::new());
    }
    let mut kept = Vec::with_capacity(points.len());
    let mut blocked = Vec::new();
    for p in points {
        match nudge_off_holes(p.pos, holes, cfg) {
            Some(pos) => kept.push(SupportPoint { pos, ..p }),
            None => blocked.push(p),
        }
    }
    (kept, blocked)
}

/// Push a contact radially (in XY, along the locally-flat surface) out of any drain-hole mouth it
/// lands in, to just past the hole radius + clearance, keeping its Z. `None` if it's still inside a
/// hole after a few passes (overlapping holes leaving no clear rim).
fn nudge_off_holes(pos: Vec3, holes: &[DrainHole], cfg: &SupportConfig) -> Option<Vec3> {
    let clearance = cfg.contact_radius_mm + cfg.hole_avoid_margin_mm.max(0.0);
    // If `cur` sits inside hole `h`'s mouth, the XY position pushed out to the rim; else `None`.
    let rim = |cur: Vec3, h: &DrainHole| -> Option<(f32, f32)> {
        let axis = closest_point_on_segment(cur, h.a, h.b);
        let (dx, dy) = (cur.x - axis.x, cur.y - axis.y);
        let dxy = (dx * dx + dy * dy).sqrt();
        let need = h.radius_mm + clearance;
        if dxy >= need {
            return None;
        }
        let (ux, uy) = if dxy > 1e-4 {
            (dx / dxy, dy / dxy)
        } else {
            (1.0, 0.0)
        };
        Some((axis.x + ux * need, axis.y + uy * need))
    };
    let mut cur = pos;
    for _ in 0..4 {
        let mut moved = false;
        for h in holes {
            if let Some((nx, ny)) = rim(cur, h) {
                cur = Vec3::new(nx, ny, cur.z);
                moved = true;
            }
        }
        if !moved {
            return Some(cur);
        }
    }
    holes.iter().all(|h| rim(cur, h).is_none()).then_some(cur)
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
    use oni_geo::support::SupportPointKind;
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
    fn floating_slab_is_detected_by_both_signals() {
        // A 10×10 slab floating at z=5 must be flagged by overhang faces *and* island slicing.
        let slab = box_mesh(Vec3::new(0.0, 0.0, 5.0), Vec3::new(10.0, 10.0, 0.4));
        let model = PositionedModel::new(slab);
        let cfg = SupportConfig::default();

        let oh = overhang_points(&model, &cfg);
        assert!(
            !oh.is_empty(),
            "overhang detection missed the floating slab"
        );

        let isl = island_points(&SolidGrid::build(&model));
        assert!(!isl.is_empty(), "island detection missed the floating slab");

        let s = AutoSupportGenerator.generate(&model, &cfg).unwrap();
        assert!(!s.points.is_empty());
        // 10×10 area at 3mm spacing → a handful of grid points, not hundreds.
        assert!(s.points.len() < 64, "got {} points", s.points.len());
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
    fn thinning_collapses_clusters() {
        let pts: Vec<SupportPoint> = (0..50)
            .map(|i| {
                SupportPoint::new(
                    Vec3::new(0.01 * i as f32, 0.0, 5.0),
                    SupportPointKind::Overhang,
                )
            })
            .collect();
        let thinned = thin_points(pts, 3.0);
        assert_eq!(thinned.len(), 1, "all within one 3mm cell");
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
    fn thinning_prefers_islands_over_overhangs() {
        let pts = vec![
            SupportPoint::new(Vec3::new(0.0, 0.0, 9.0), SupportPointKind::Overhang),
            SupportPoint::new(Vec3::new(0.1, 0.0, 9.0), SupportPointKind::Island),
        ];
        let thinned = thin_points(pts, 3.0);
        assert_eq!(thinned.len(), 1);
        assert_eq!(thinned[0].kind, SupportPointKind::Island);
    }

    #[test]
    fn thinning_never_merges_island_anchors() {
        // Two distinct islands inside one spacing cell: each is its feature's only anchor —
        // merging one away means that feature prints detached.
        let pts = vec![
            SupportPoint::new(Vec3::new(0.5, 0.5, 5.0), SupportPointKind::Island),
            SupportPoint::new(Vec3::new(2.0, 0.5, 5.0), SupportPointKind::Island),
        ];
        assert_eq!(
            thin_points(pts, 3.0).len(),
            2,
            "island anchors must never merge"
        );
    }

    #[test]
    fn thinning_keeps_stacked_overhangs() {
        // Same XY column, different Z tiers: both must survive (the old XY-only thinning kept
        // exactly one point per column across all Z).
        let pts = vec![
            SupportPoint::new(Vec3::new(1.0, 1.0, 10.0), SupportPointKind::Overhang),
            SupportPoint::new(Vec3::new(1.2, 1.0, 50.0), SupportPointKind::Overhang),
        ];
        assert_eq!(
            thin_points(pts, 3.0).len(),
            2,
            "stacked tiers are separate contacts"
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
            // underside and prove nothing. **Thinning caps how steep they get**: it keeps the
            // *lowest* point per bucket, and within one bucket the lowest point is also the
            // shallowest, so a coarse spacing systematically discards the steep outer samples. This
            // sphere tops out near 28° at 2.0 mm and steeper at 1.3 mm — worth knowing, because it
            // means the grip recovered here is real but smaller than the 45° threshold suggests.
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
