// SPDX-License-Identifier: AGPL-3.0-or-later
//! Realize tips / pillars / bridges as world-space solids for slicing and display.
//!
//! **Every emitted mesh is one closed, self-overlap-free 2-manifold** (verified by
//! `oni_geo::analyze` in the tests): a support column is a single lathed surface — base cap,
//! flared foot, body, an oblique cone up to the contact, apex cap — with each junction sharing one
//! vertex ring, not a pile of interpenetrating primitives. This matters because the slicer fills
//! each solid by even-odd crossings: a self-overlapping soup (the old blend spheres inside the
//! pillar tube, an angled tip cone dipping into the column) XOR-cancels where pieces overlap and
//! prints *hollow*. Overlaps **between** solids (a brace crossing a pillar, feet standing in the
//! raft, the tip penetrating the model) are fine — each solid is its own fill region and the layer
//! compositor ORs them (see `PositionedModel::slice_groups`).

use glam::{Quat, Vec3};
use oni_geo::support::{Bridge, Pillar, SupportConfig, SupportTip};
use oni_geo::{Mesh, Triangle};
use std::collections::HashMap;

/// Radial segments per column. 24 keeps the chord error of even a fat 1.5 mm foot under ~0.01 mm
/// (sub-pixel) and reads as round in the viewport; the old 8 printed visibly octagonal pillars.
const SEG: usize = 24;
/// Height of the flared foot at a plate-anchored pillar's base (mm).
const FOOT_HEIGHT_MM: f32 = 1.0;

/// Build the support solids from realized tips, pillars and bridges: one mesh per support column
/// (a tip fused with the pillar it stands on — they share the `tip.base == pillar.top` point the
/// router constructed) and one per bridge strut.
///
/// **Ordering contract (the viewport indexes by it):** the first `tips.len()` solids are the
/// per-tip columns **in tip order** — a degenerate column stays as an *empty* mesh at its index
/// rather than being dropped, so `solids[i] ↔ tips[i]` holds exactly — followed by any unpaired
/// pillars, then one solid per bridge (`realize` appends raft pieces after). Downstream consumers
/// skip empty meshes on their own (`slice_groups`/`CpuSlicer` filter; the scene draws nothing).
pub fn tessellate(
    tips: &[SupportTip],
    pillars: &[Pillar],
    bridges: &[Bridge],
    cfg: &SupportConfig,
) -> Vec<Mesh> {
    // Pair each tip with the pillar whose top it sits on. The key is exact bit equality: router
    // and (de)serialization produce the two points through the same path, so a real pair always
    // matches; an unpaired leftover still emits a standalone closed solid.
    let key = |v: Vec3| (v.x.to_bits(), v.y.to_bits(), v.z.to_bits());
    let mut by_top: HashMap<(u32, u32, u32), usize> = HashMap::new();
    for (i, p) in pillars.iter().enumerate() {
        by_top.insert(key(p.top), i);
    }

    let mut solids = Vec::new();
    let mut used = vec![false; pillars.len()];
    for tip in tips {
        let pil = by_top.get(&key(tip.base)).copied().map(|i| {
            used[i] = true;
            &pillars[i]
        });
        solids.push(column(pil, Some(tip), cfg));
    }
    for (i, pil) in pillars.iter().enumerate() {
        if !used[i] {
            solids.push(column(Some(pil), None, cfg));
        }
    }
    for br in bridges {
        solids.push(bridge_solid(br));
    }
    solids
}

/// A ring's placement: a circle of `radius` around `center` in the plane normal to `axis`.
struct Station {
    center: Vec3,
    radius: f32,
    axis: Vec3,
}

/// One closed support column: `[base cap] foot → body → oblique tip cone [apex cap]`, all sharing
/// rings at the junctions. Handles every combination the router emits: pillar+tip (the normal
/// case), a tip alone (short support, `joint_z` at the landing), a pillar alone (defensive).
fn column(pillar: Option<&Pillar>, tip: Option<&SupportTip>, cfg: &SupportConfig) -> Mesh {
    let mut stations: Vec<Station> = Vec::new();
    let up = Vec3::Z;

    if let Some(pil) = pillar {
        // Flared foot: plate feet get the full adhesion flare; on-model feet a slimmer, shorter
        // skirt (routing already sinks the base below the landing surface for fusion, and the
        // skirt spreads the joint sideways — deliberately no geometry below the base, so nothing
        // pokes out the far side of a thin wall).
        let foot_r_cfg = if pil.foot_radius_mm > 0.0 {
            pil.foot_radius_mm
        } else {
            cfg.base_radius_mm
        };
        let (r_foot, foot_h) = if pil.on_plate {
            (foot_r_cfg.max(pil.radius_mm), FOOT_HEIGHT_MM)
        } else {
            (pil.radius_mm * 1.5, FOOT_HEIGHT_MM * 0.6)
        };
        if r_foot > pil.radius_mm + 1e-3 && pil.top.z > pil.base.z + 1e-3 {
            let foot_top = Vec3::new(pil.base.x, pil.base.y, (pil.base.z + foot_h).min(pil.top.z));
            stations.push(Station {
                center: pil.base,
                radius: r_foot,
                axis: up,
            });
            stations.push(Station {
                center: foot_top,
                radius: pil.radius_mm,
                axis: up,
            });
        } else {
            stations.push(Station {
                center: pil.base,
                radius: pil.radius_mm,
                axis: up,
            });
        }
        if pil.top.z > stations.last().map(|s| s.center.z).unwrap_or(0.0) + 1e-4 {
            stations.push(Station {
                center: pil.top,
                radius: pil.radius_mm,
                axis: up,
            });
        }
    }

    if let Some(tip) = tip {
        let body_r = if tip.pillar_radius_mm > 0.0 {
            tip.pillar_radius_mm
        } else {
            cfg.pillar_radius_mm
        };
        if stations.is_empty() {
            // Tip without a pillar (the landing is just below the contact): the column starts at
            // the tip base, at body radius.
            stations.push(Station {
                center: tip.base,
                radius: body_r,
                axis: up,
            });
        }
        // The tip is an oblique cone from the (horizontal) top ring straight to the contact,
        // extended by `contact_depth` so it embeds in the model. One surface — no elbow ring, no
        // blend sphere — so it cannot overlap the column it grows from.
        let dir = (tip.contact - tip.base).normalize_or_zero();
        let apex = tip.contact + dir * cfg.contact_depth_mm;
        let reach = apex - stations.last().map(|s| s.center).unwrap_or(tip.base);
        if dir.z > 0.01 && reach.length() > 1e-3 {
            stations.push(Station {
                center: apex,
                radius: tip.radius_mm.max(0.02),
                axis: dir,
            });
        }
    }

    lathe(&stations)
}

/// A bridge strut as its own closed capped cylinder. It may cross the pillars it braces — that's
/// fine, separate solids OR at slicing time.
fn bridge_solid(br: &Bridge) -> Mesh {
    let axis = (br.b - br.a).normalize_or_zero();
    if axis == Vec3::ZERO {
        return Mesh::default();
    }
    lathe(&[
        Station {
            center: br.a,
            radius: br.radius_mm,
            axis,
        },
        Station {
            center: br.b,
            radius: br.radius_mm,
            axis,
        },
    ])
}

/// Skin a sequence of ring stations into one closed solid: side bands between consecutive rings
/// plus cap fans at both ends. Rings share exact vertices with their neighbouring band and cap, so
/// the result welds into a watertight, consistently-wound 2-manifold. Ring bases derive from one
/// reference orientation (rotated to each station's axis), so bands never twist.
fn lathe(stations: &[Station]) -> Mesh {
    if stations.len() < 2 {
        return Mesh::default();
    }
    let rings: Vec<Vec<Vec3>> = stations.iter().map(ring).collect();
    let mut tris = Vec::new();

    // Bottom cap: outward is against the first station's axis.
    let c0 = stations[0].center;
    for k in 0..SEG {
        let k1 = (k + 1) % SEG;
        tris.push(Triangle::new(c0, rings[0][k1], rings[0][k]));
    }
    // Side bands.
    for i in 0..rings.len() - 1 {
        let (r0, r1) = (&rings[i], &rings[i + 1]);
        for k in 0..SEG {
            let k1 = (k + 1) % SEG;
            tris.push(Triangle::new(r0[k], r0[k1], r1[k1]));
            tris.push(Triangle::new(r0[k], r1[k1], r1[k]));
        }
    }
    // Top cap: outward is along the last station's axis.
    let last = rings.len() - 1;
    let cn = stations[last].center;
    for k in 0..SEG {
        let k1 = (k + 1) % SEG;
        tris.push(Triangle::new(cn, rings[last][k], rings[last][k1]));
    }
    Mesh::new(tris)
}

/// The SEG ring points of a station, counter-clockwise viewed from `+axis`. All rings share one
/// reference basis (the world X/Y disc rotated onto the axis), keeping vertex correspondence
/// twist-free between differently-tilted rings.
fn ring(s: &Station) -> Vec<Vec3> {
    let q = Quat::from_rotation_arc(Vec3::Z, s.axis.normalize_or_zero());
    let (u, v) = (q * Vec3::X, q * Vec3::Y);
    let r = s.radius.max(0.01);
    (0..SEG)
        .map(|k| {
            let t = std::f32::consts::TAU * k as f32 / SEG as f32;
            s.center + u * (t.cos() * r) + v * (t.sin() * r)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::analyze;

    fn cfg() -> SupportConfig {
        SupportConfig::default()
    }

    fn assert_solid(m: &Mesh, what: &str) {
        let h = analyze(m);
        assert!(
            h.is_clean(),
            "{what} must be a watertight manifold solid: {h:?}"
        );
        assert_eq!(h.shells, 1, "{what} must be one connected solid: {h:?}");
    }

    #[test]
    fn straight_plate_column_is_one_manifold_solid() {
        // Plate pillar with a flared foot + vertical tip: the everyday support.
        let base = Vec3::new(5.0, 5.0, 0.0);
        let top = Vec3::new(5.0, 5.0, 8.0);
        let pil = Pillar {
            base,
            top,
            radius_mm: 0.6,
            foot_radius_mm: 1.5,
            on_plate: true,
        };
        let tip = SupportTip {
            contact: Vec3::new(5.0, 5.0, 11.0),
            base: top,
            radius_mm: 0.3,
            pillar_radius_mm: 0.6,
        };
        let solids = tessellate(&[tip], &[pil], &[], &cfg());
        assert_eq!(solids.len(), 1, "tip + its pillar fuse into one column");
        assert_solid(&solids[0], "straight plate column");
    }

    #[test]
    fn angled_tip_column_is_one_manifold_solid() {
        // Routed-around column: the tip leans over to the contact. The old build blended the kink
        // with a sphere overlapping the pillar tube — even-odd XOR carved the overlap hollow.
        let base = Vec3::new(7.0, 5.0, 0.0);
        let top = Vec3::new(7.0, 5.0, 6.0);
        let pil = Pillar {
            base,
            top,
            radius_mm: 0.6,
            foot_radius_mm: 1.5,
            on_plate: true,
        };
        let tip = SupportTip {
            contact: Vec3::new(5.0, 5.0, 9.0), // 2 mm lateral run over 3 mm drop (≤45°)
            base: top,
            radius_mm: 0.3,
            pillar_radius_mm: 0.6,
        };
        let solids = tessellate(&[tip], &[pil], &[], &cfg());
        assert_eq!(solids.len(), 1);
        assert_solid(&solids[0], "angled column");
    }

    #[test]
    fn tip_without_pillar_and_leftover_pillar_are_solids() {
        // A short on-model support has no pillar at all; a legacy structure may carry a pillar with
        // no matching tip. Both must still emit closed solids.
        let lone_tip = SupportTip {
            contact: Vec3::new(2.0, 2.0, 5.0),
            base: Vec3::new(2.0, 2.0, 3.5),
            radius_mm: 0.3,
            pillar_radius_mm: 0.6,
        };
        let lone_pillar = Pillar {
            base: Vec3::new(9.0, 9.0, 0.0),
            top: Vec3::new(9.0, 9.0, 4.0),
            radius_mm: 0.6,
            foot_radius_mm: 1.5,
            on_plate: true,
        };
        let solids = tessellate(&[lone_tip], &[lone_pillar], &[], &cfg());
        assert_eq!(solids.len(), 2);
        for (i, s) in solids.iter().enumerate() {
            assert_solid(s, &format!("solid {i}"));
        }
    }

    #[test]
    fn bridge_is_its_own_solid() {
        let br = Bridge {
            a: Vec3::new(0.0, 0.0, 2.0),
            b: Vec3::new(4.0, 0.0, 3.0),
            radius_mm: 0.4,
        };
        let solids = tessellate(&[], &[], &[br], &cfg());
        assert_eq!(solids.len(), 1);
        assert_solid(&solids[0], "bridge strut");
    }

    #[test]
    fn columns_are_round_not_octagonal() {
        // 24 radial segments: the widest ring of the plate foot must deviate from a true circle by
        // well under a pixel (~0.05 mm), where the old 8-segment build was off by ~0.11 mm on a
        // 1.5 mm foot.
        let pil = Pillar {
            base: Vec3::ZERO,
            top: Vec3::new(0.0, 0.0, 5.0),
            radius_mm: 0.6,
            foot_radius_mm: 1.5,
            on_plate: true,
        };
        let solids = tessellate(&[], &[pil], &[], &cfg());
        let max_sagitta = 1.5 * (1.0 - (std::f32::consts::PI / SEG as f32).cos());
        assert!(
            max_sagitta < 0.02,
            "chord error must be sub-pixel: {max_sagitta}"
        );
        // And the mesh really carries that segment count on its base ring (z = 0 vertices).
        let base_ring: usize = solids[0]
            .triangles
            .iter()
            .flat_map(|t| t.vertices)
            .filter(|v| v.z.abs() < 1e-6 && v.length() > 0.1)
            .count();
        assert!(
            base_ring >= SEG,
            "expected a {SEG}-segment base ring, saw {base_ring} rim vertices"
        );
    }
}
