// SPDX-License-Identifier: AGPL-3.0-or-later
//! X-cross bracing between support pillars (Lychee/Chitubox-style "cross brackets").
//!
//! Tall thin pillars sway and buckle during peel; bracing ties neighbouring pillars into a truss.
//! The pass runs as the last step of every `SupportSession::build` — Generate, transform regen,
//! project load, and each manual-edit click all pass through that seam — so braces are **always
//! live** and never stale (a deliberate decision: no separate "create bracings" action exists).
//! Independent of routing: it reads the routed pillar set and emits [`Bridge`]s, which tessellate
//! into their own closed solids (crossing a pillar or embedding into it is fine — solids OR at
//! slice time).
//!
//! Deterministic (no RNG): same pillars + config → identical braces, so persisted projects
//! regenerate exactly.

use crate::route::segment_clear_tapered;
use crate::solid::SolidGrid;
use glam::Vec3;
use oni_geo::support::{Bridge, Pillar, SupportConfig};
use std::collections::HashSet;

/// Keep-out from pillar ends (mm): braces stay clear of the flared foot and the tip joint.
const END_MARGIN_MM: f32 = 1.0;
/// Minimum shared vertical overlap (mm) for a pair to be worth bracing at all.
const MIN_OVERLAP_MM: f32 = 2.0;
/// Each pillar braces to at most this many nearest partners — enough for a stiff truss without
/// webbing every pillar to every neighbour in a dense field.
const MAX_PARTNERS: usize = 2;

/// Generate X-cross braces over the routed pillar set. Pairs qualify when their horizontal span is
/// within `bracing.max_span_mm`, they overlap vertically, and at least one of the two exceeds
/// `bracing.max_unbraced_height_mm` (stubby pairs don't need bracing). The shared overlap is split
/// into bands no taller than that height, with two opposing diagonals (an X) per band; every strut
/// is collision-checked against the model and dropped individually if it would cut through.
pub(crate) fn brace(grid: &SolidGrid, pillars: &[Pillar], cfg: &SupportConfig) -> Vec<Bridge> {
    let b = &cfg.bracing;
    if !b.enabled || pillars.len() < 2 {
        return Vec::new();
    }
    let max_span = b.max_span_mm.max(0.1);
    let interval = b.max_unbraced_height_mm.max(1.0);
    let height = |p: &Pillar| p.top.z - p.base.z;
    // The braceable window of a pair: off both feet/joints, within both pillars.
    let window = |a: &Pillar, c: &Pillar| {
        (
            a.base.z.max(c.base.z) + END_MARGIN_MM,
            a.top.z.min(c.top.z) - END_MARGIN_MM,
        )
    };

    // Qualifying partners per pillar, nearest first.
    let mut per: Vec<Vec<(f32, usize)>> = vec![Vec::new(); pillars.len()];
    for i in 0..pillars.len() {
        for j in i + 1..pillars.len() {
            let (a, c) = (&pillars[i], &pillars[j]);
            let span = (a.base.x - c.base.x).hypot(a.base.y - c.base.y);
            if span <= 1e-3 || span > max_span {
                continue;
            }
            let (lo, hi) = window(a, c);
            if hi - lo < MIN_OVERLAP_MM {
                continue;
            }
            if height(a).max(height(c)) <= interval {
                continue; // both short enough to stand unbraced
            }
            per[i].push((span, j));
            per[j].push((span, i));
        }
    }
    // Clutter cap: keep each pillar's MAX_PARTNERS nearest; a pair survives when either endpoint
    // keeps it, so an isolated pillar still braces to a "popular" neighbour. Deterministic order.
    let mut keep: HashSet<(usize, usize)> = HashSet::new();
    for (i, list) in per.iter_mut().enumerate() {
        list.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
        for &(_, j) in list.iter().take(MAX_PARTNERS) {
            keep.insert((i.min(j), i.max(j)));
        }
    }
    let mut pairs: Vec<(usize, usize)> = keep.into_iter().collect();
    pairs.sort_unstable();

    let mut out = Vec::new();
    for (i, j) in pairs {
        let (a, c) = (&pillars[i], &pillars[j]);
        // A brace never dwarfs the thinnest pillar it ties into (Light pillars are r=0.4).
        let r = b
            .radius_mm
            .min(0.8 * a.radius_mm.min(c.radius_mm))
            .max(0.05);
        let (lo, hi) = window(a, c);
        let bands = (((hi - lo) / interval).ceil() as usize).max(1);
        let step = (hi - lo) / bands as f32;
        let at = |p: &Pillar, z: f32| Vec3::new(p.base.x, p.base.y, z);
        for k in 0..bands {
            let (z0, z1) = (lo + step * k as f32, lo + step * (k + 1) as f32);
            for (pa, pb) in [(at(a, z0), at(c, z1)), (at(a, z1), at(c, z0))] {
                if segment_clear_tapered(grid, pa, r, pb, r) {
                    out.push(Bridge {
                        a: pa,
                        b: pb,
                        radius_mm: r,
                    });
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::{Mesh, PositionedModel, Triangle};

    /// Axis-aligned box `[min, min+size]` (12 triangles).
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

    /// A grid whose solid matter sits far from the pillars under test, so struts are clear.
    fn empty_grid() -> SolidGrid {
        SolidGrid::build(&PositionedModel::new(box_mesh(
            Vec3::new(100.0, 100.0, 0.0),
            Vec3::new(2.0, 2.0, 2.0),
        )))
    }

    fn pillar(x: f32, y: f32, top_z: f32) -> Pillar {
        Pillar {
            base: Vec3::new(x, y, 0.0),
            top: Vec3::new(x, y, top_z),
            radius_mm: 0.6,
            foot_radius_mm: 1.5,
            on_plate: true,
        }
    }

    #[test]
    fn tall_adjacent_pillars_get_x_braced() {
        let grid = empty_grid();
        let pillars = [pillar(0.0, 0.0, 30.0), pillar(4.0, 0.0, 30.0)];
        let cfg = SupportConfig::default();
        let braces = brace(&grid, &pillars, &cfg);
        // 28 mm window / 3 mm interval → 10 bands × 2 opposing diagonals.
        assert_eq!(braces.len(), 20, "{braces:?}");
        for br in &braces {
            // Struts stay inside the shared window, off feet and joints.
            assert!(br.a.z >= 0.9 && br.b.z >= 0.9, "{br:?}");
            assert!(br.a.z <= 29.1 && br.b.z <= 29.1, "{br:?}");
            // Every strut is a true diagonal: its ends sit at different heights.
            assert!((br.a.z - br.b.z).abs() > 1.0, "not a diagonal: {br:?}");
            // Industry-tuned default radius: thinner than the pillars it ties.
            assert!((br.radius_mm - 0.35).abs() < 1e-6, "{br:?}");
        }
        // Determinism: an identical run reproduces the same braces bit-for-bit.
        let again = brace(&grid, &pillars, &cfg);
        assert_eq!(braces, again);
    }

    #[test]
    fn span_and_height_gates() {
        let grid = empty_grid();
        let cfg = SupportConfig::default();
        // Too far apart (default max span 5 mm).
        assert!(brace(
            &grid,
            &[pillar(0.0, 0.0, 30.0), pillar(20.0, 0.0, 30.0)],
            &cfg
        )
        .is_empty());
        // Both shorter than the interval — no bracing needed (interval 15 makes the height gate
        // observable; at the default 3 mm it is mostly subsumed by the overlap minimum).
        let mut wide = SupportConfig::default();
        wide.bracing.max_unbraced_height_mm = 15.0;
        assert!(brace(
            &grid,
            &[pillar(0.0, 0.0, 8.0), pillar(4.0, 0.0, 8.0)],
            &wide
        )
        .is_empty());
        // Disabled.
        let mut off = SupportConfig::default();
        off.bracing.enabled = false;
        assert!(brace(
            &grid,
            &[pillar(0.0, 0.0, 30.0), pillar(4.0, 0.0, 30.0)],
            &off
        )
        .is_empty());
    }

    #[test]
    fn struts_through_the_model_are_dropped() {
        // A tall thin wall standing between the two pillars: every X-strut would cut through it,
        // so the pair yields no braces — but the same pillars with the wall far away brace fully.
        let wall = SolidGrid::build(&PositionedModel::new(box_mesh(
            Vec3::new(1.8, -5.0, 0.0),
            Vec3::new(0.4, 10.0, 40.0),
        )));
        let pillars = [pillar(0.0, 0.0, 30.0), pillar(4.0, 0.0, 30.0)];
        let cfg = SupportConfig::default();
        let blocked = brace(&wall, &pillars, &cfg);
        assert!(
            blocked.is_empty(),
            "wall must block the struts: {blocked:?}"
        );
        assert_eq!(brace(&empty_grid(), &pillars, &cfg).len(), 20);
    }

    #[test]
    fn clutter_cap_limits_partners() {
        // Four tall pillars on a 3 mm square: every pair qualifies (sides 3 mm, diagonals 4.24 mm
        // — all ≤ the 5 mm span limit), but each pillar keeps only its 2 nearest partners (its two
        // sides), so the diagonals are dropped by both endpoints: 4 side pairs, not 6.
        let grid = empty_grid();
        let pillars = [
            pillar(0.0, 0.0, 30.0),
            pillar(3.0, 0.0, 30.0),
            pillar(0.0, 3.0, 30.0),
            pillar(3.0, 3.0, 30.0),
        ];
        let braces = brace(&grid, &pillars, &SupportConfig::default());
        // 4 side pairs × (10 bands × 2 opposing diagonals) = 80 struts.
        assert_eq!(braces.len(), 4 * 20, "{}", braces.len());
    }
}
