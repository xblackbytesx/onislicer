// SPDX-License-Identifier: AGPL-3.0-or-later
//! Automatic support generation for OniSlicer.
//!
//! Pipeline (per object, on its final placed orientation): **detect** where support is needed
//! (overhang faces + slice-based islands) → **sample/thin** to discrete contact points → (next
//! phases) route pillars to the plate/model, brace, and tessellate into `supports.geometry`.
//!
//! Implements [`oni_geo::SupportGenerator`]; `wasm32`-clean (pure compute, reuses the CPU slicer
//! for island detection). Clean-room: built from the published scaffolding/tree-support papers and
//! our own slicer, not from any GPL/AGPL slicer source.

pub mod detect;
pub mod raft;
pub mod route;
pub mod solid;
pub mod tessellate;

pub use detect::{island_points, overhang_points};
pub use solid::SolidGrid;

use oni_geo::support::{
    SupportConfig, SupportError, SupportGenerator, SupportPoint, SupportPointKind, SupportStructure,
};
use oni_geo::{Mesh, PositionedModel};
use std::collections::HashMap;

/// The OniSlicer auto-support generator.
#[derive(Debug, Clone, Copy, Default)]
pub struct AutoSupportGenerator;

impl SupportGenerator for AutoSupportGenerator {
    fn generate(
        &self,
        model: &PositionedModel,
        config: &SupportConfig,
    ) -> Result<SupportStructure, SupportError> {
        if model.mesh.is_empty() {
            return Err(SupportError::EmptyModel);
        }
        // Voxelize once: islands + all routing collision queries run against this (robust on
        // imperfect meshes), so nothing slips through the model.
        let grid = SolidGrid::build(model);
        let mut points = overhang_points(model, config);
        points.extend(island_points(&grid));
        let points = thin_points(points, config.point_spacing_mm);

        let routed = route::route(&grid, &points, config);
        let mut structure = SupportStructure {
            points,
            tips: routed.tips,
            pillars: routed.pillars,
            bridges: routed.bridges,
            unsupported: routed.unsupported,
            raft: config.raft,
            geometry: None,
        };
        // Realize the world-space mesh from the routed primitives (+ raft). Shared with project load,
        // which rebuilds `geometry` the same way from the persisted resolved set — see `realize`.
        structure.geometry = Some(realize(&structure, config));
        Ok(structure)
    }
}

/// Rebuild the world-space support mesh from a resolved structure plus the `SupportConfig` it was
/// generated with (the config supplies the tip/foot radii + contact depth `tessellate` needs). The raft
/// (if any) bakes into the same mesh, so it slices and draws with the supports. Deterministic, so it
/// reproduces the exact geometry — `generate` calls it for fresh supports, and the app calls it on load
/// to restore `geometry` from the persisted resolved set (tips/pillars/bridges/raft), which never stores
/// the mesh itself.
pub fn realize(structure: &SupportStructure, config: &SupportConfig) -> Mesh {
    let mut mesh =
        tessellate::tessellate(&structure.tips, &structure.pillars, &structure.bridges, config);
    if let Some(raft_cfg) = &structure.raft {
        mesh.triangles.extend(raft::build(&structure.pillars, raft_cfg));
    }
    mesh
}

fn kind_priority(k: SupportPointKind) -> u8 {
    match k {
        // Islands / minima are mandatory; overhang grid points are discretionary.
        SupportPointKind::Island | SupportPointKind::Minimum => 2,
        SupportPointKind::Overhang => 1,
    }
}

/// Keep at most one point per `spacing`-sized XY cell, preferring mandatory points and lower tips.
/// (One support per XY column is a deliberate v1 simplification.)
pub fn thin_points(points: Vec<SupportPoint>, spacing_mm: f32) -> Vec<SupportPoint> {
    let s = spacing_mm.max(0.3);
    let mut cells: HashMap<(i32, i32), SupportPoint> = HashMap::new();
    for p in points {
        let key = ((p.pos.x / s).floor() as i32, (p.pos.y / s).floor() as i32);
        match cells.get(&key) {
            Some(existing) => {
                let better = kind_priority(p.kind) > kind_priority(existing.kind)
                    || (kind_priority(p.kind) == kind_priority(existing.kind)
                        && p.pos.z < existing.pos.z);
                if better {
                    cells.insert(key, p);
                }
            }
            None => {
                cells.insert(key, p);
            }
        }
    }
    cells.into_values().collect()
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
            [Triangle::new(p[a], p[b], p[c]), Triangle::new(p[a], p[c], p[d])]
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
        assert!(!oh.is_empty(), "overhang detection missed the floating slab");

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
        model.supports = Some(s);

        // Slice at z≈0.95 mm — far below the slab, so anything lit must be support geometry.
        let slicer = CpuSlicer::new(&model);
        let params = SliceParams {
            resolution: Resolution::new(100, 100),
            pixel_size_um: (100.0, 100.0),
            layer_height_um: 100,
            plate_origin_mm: glam::Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
        };
        let layer = slicer.slice_layer(9, &params).unwrap();
        assert!(
            layer.bitmap.lit_pixels() > 0,
            "support pillars should be lit below the overhang"
        );
    }

    #[test]
    fn thinning_collapses_clusters() {
        let pts: Vec<SupportPoint> = (0..50)
            .map(|i| SupportPoint {
                pos: Vec3::new(0.01 * i as f32, 0.0, 5.0),
                kind: SupportPointKind::Overhang,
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
            s.pillars.iter().any(|p| p.on_plate && p.base.z.abs() < 0.05),
            "expected a plate-anchored pillar at z=0"
        );
        let geom = s.geometry.expect("geometry realized");
        assert!(!geom.is_empty());
        let bb = geom.aabb().unwrap();
        assert!(bb.min.z < 0.5, "supports should reach the plate, min.z={}", bb.min.z);
        assert!(bb.max.z > 4.5, "supports should reach the slab, max.z={}", bb.max.z);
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

        let g0 = no_raft.geometry.unwrap();
        let g1 = with_raft.geometry.unwrap();
        assert!(
            g1.triangles.len() > g0.triangles.len(),
            "raft must add triangles ({} vs {})",
            g1.triangles.len(),
            g0.triangles.len()
        );
        // The raft slab sits at the plate.
        assert!(g1.aabb().unwrap().min.z < 0.05);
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
            .generate(&model, &SupportConfig::default())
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
            SupportPoint {
                pos: Vec3::new(0.0, 0.0, 9.0),
                kind: SupportPointKind::Overhang,
            },
            SupportPoint {
                pos: Vec3::new(0.1, 0.0, 9.0),
                kind: SupportPointKind::Island,
            },
        ];
        let thinned = thin_points(pts, 3.0);
        assert_eq!(thinned.len(), 1);
        assert_eq!(thinned[0].kind, SupportPointKind::Island);
    }
}
