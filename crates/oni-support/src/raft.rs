// SPDX-License-Identifier: AGPL-3.0-or-later
//! Raft geometry: a base platform beneath the supports, built from the plate-anchored pillar bases.
//!
//! The footprint (a convex polygon) is derived to **cover every plate base + margin**; the per-pillar
//! feet (in `tessellate`) sit inside it and guarantee material under each pillar even for sparse
//! (grid/voronoi) patterns. The raft is emitted as **one closed solid per piece** (the slab, each
//! wall bar): the slicer fills each solid even-odd and ORs them, so bars crossing at junctions —
//! and pillar feet standing inside the slab — union into solid material. (A single merged soup
//! would XOR-cancel exactly those overlaps into hollow gaps.)
//!
//! **Beveled rim (the scoop-under edge).** Like the commercial slicers, the raft thins toward its
//! outline: a thin vertical edge (`Raft::edge_height_mm`) rises to full thickness over
//! `Raft::bevel_width_mm` (a ~30° ramp at defaults), so a scraper wedges under the edge and the
//! slope guides the blade. Solid/Lip bake the bevel into **one lofted genus-0 slab**
//! (`extrude_beveled` — a separate rim band would share a knife-edge coincident wall with the
//! slab, and merely-touching even-odd regions risk hairline seams; a single mesh has neither).
//! Grid/Voronoi get a **genus-1 annular band** (`bevel_band`, no caps — a top cap would fill the
//! interior and defeat the resin savings; an even-odd slice of it is two nested contours, exactly
//! how hollow shells already slice), and their interior bars are clipped to the band's **plateau
//! midline** so full-height bar ends terminate *inside* full-height band material (volume overlap,
//! never above the slope, never face-to-face). When the footprint is too small for the bevel the
//! inset is halved, and below `MIN_BEVEL_MM` the legacy square 90° edge is emitted — also the
//! exact geometry of pre-bevel projects (their loaded config carries `0.0` for both fields).
//! Clean-room: built from the standard convex-hull / Bowyer–Watson algorithms, not from any
//! slicer source.

use glam::{Vec2, Vec3};
use oni_geo::support::{Pillar, Raft, RaftFootprint, RaftStyle};
use oni_geo::{Mesh, Triangle};
use std::collections::HashSet;

/// Points per pillar-base ring in the Hull footprint. 32 keeps the outline's chord error under
/// ~0.015 mm at the default 3 mm margin (the old 8 printed visibly faceted 45° arcs) — the same
/// sub-pixel bar the SEG=24 support columns clear.
const HULL_RING_PTS: usize = 32;
/// Below this bevel width the sloped rim is dropped in favour of the legacy square edge.
const MIN_BEVEL_MM: f32 = 0.2;
/// Width of the full-thickness flat ring between the slope's end and the band's inner wall.
/// Interior bars are clipped to its midline, so their ends always sit inside full-height material.
const BAND_PLATEAU_MM: f32 = 0.5;
/// How far the Lip rim sinks into the slab top, keeping its outer half fused where the slope dips
/// below full thickness. A no-op for the legacy square-edge union (slab already spans `[0, t]`).
const RIM_EMBED_MM: f32 = 0.3;

/// Build the raft solids (world space) from the routed pillars — one closed mesh per piece. Empty
/// when no pillar rests on the plate.
pub fn build(pillars: &[Pillar], cfg: &Raft) -> Vec<Mesh> {
    // The raft config is persisted with projects; out-of-range values would stall the grid walks.
    let cfg = &cfg.clamped();
    let bases: Vec<Vec2> = pillars
        .iter()
        .filter(|p| p.on_plate)
        .map(|p| Vec2::new(p.base.x, p.base.y))
        .collect();
    if bases.is_empty() {
        return Vec::new();
    }
    let fam = footprint_family(&bases, cfg);
    let poly = fam.outline();
    if poly.len() < 3 {
        return Vec::new();
    }

    let mut out: Vec<Mesh> = Vec::new();
    let t = cfg.thickness_mm.max(0.1);
    let wall = cfg.wall_mm.max(0.1);
    let bevel = resolve_bevel(&fam, cfg, t, wall);
    // The Lip rim rises from the full-thickness plateau (the outer edge is thin now), slightly
    // embedded so its outer half stays fused where the slope dips below `t`. The embed is a no-op
    // for the square-edge union (the slab already spans `[0, t]`), so it applies unconditionally.
    let rim_z0 = (t - RIM_EMBED_MM).max(0.0);
    match cfg.style {
        RaftStyle::Solid => match &bevel {
            Some(b) => extrude_beveled(&poly, &b.slope_end, b.edge_h, t, &mut out),
            None => extrude_convex(&poly, 0.0, t, &mut out),
        },
        RaftStyle::Lip => {
            let rim_poly: &[Vec2] = match &bevel {
                Some(b) => {
                    extrude_beveled(&poly, &b.slope_end, b.edge_h, t, &mut out);
                    &b.rim
                }
                None => {
                    extrude_convex(&poly, 0.0, t, &mut out);
                    &poly
                }
            };
            perimeter_wall(
                rim_poly,
                wall,
                rim_z0,
                t + cfg.lip_height_mm.max(0.1),
                &mut out,
            );
        }
        RaftStyle::Grid => {
            let clip = bevel
                .as_ref()
                .map(|b| b.bar_clip.as_slice())
                .unwrap_or(&poly);
            grid(clip, cfg.cell_mm.max(0.5), wall, 0.0, t, &mut out);
            rim_or_band(&poly, &bevel, wall, t, &mut out);
        }
        RaftStyle::Voronoi => {
            let clip = bevel
                .as_ref()
                .map(|b| b.bar_clip.as_slice())
                .unwrap_or(&poly);
            let before = out.len();
            web(clip, &bases, cfg.cell_mm.max(0.5), wall, 0.0, t, &mut out);
            // Defensive: a degenerate node set can yield no interior bars — fall back to a grid so the
            // raft is never just a bare rim.
            if out.len() == before {
                grid(clip, cfg.cell_mm.max(0.5), wall, 0.0, t, &mut out);
            }
            rim_or_band(&poly, &bevel, wall, t, &mut out);
        }
    }
    out
}

/// The sparse styles' boundary: the beveled annular band when the bevel fits, else the legacy
/// vertical perimeter wall.
fn rim_or_band(poly: &[Vec2], bevel: &Option<Bevel>, wall: f32, t: f32, out: &mut Vec<Mesh>) {
    match bevel {
        Some(b) => bevel_band(poly, &b.slope_end, &b.inner, b.edge_h, t, out),
        None => perimeter_wall(poly, wall, 0.0, t, out),
    }
}

// ---------------------------------------------------------------------------- footprint

/// The footprint as a **parametric family of nested outlines**. The outline and every inward
/// inset are produced from one shared generator list, so rings at different insets keep **exact
/// 1:1 vertex correspondence** (the bevel loft strips quad between them) — and insetting never
/// degenerates the way a miter/offset inset of a densely-rounded polygon does: insetting past
/// the corner-arc radius reverses and collapses the arcs' tiny edges, whereas here the corner
/// arcs simply shrink their radius.
enum FootprintFamily {
    /// Rounded hull (Minkowski-with-disc): `vertex_i(w) = base_i + dir_i · (radius − w)`.
    Hull {
        /// Per outline vertex: the generating pillar base and its unit ring direction.
        gens: Vec<(Vec2, Vec2)>,
        radius: f32,
    },
    /// Rectangle around the base bbox: `vertex(w)` expands the bbox by `margin − w`.
    Rect { mn: Vec2, mx: Vec2, margin: f32 },
}

impl FootprintFamily {
    /// The outer footprint outline (empty when even that is degenerate).
    fn outline(&self) -> Vec<Vec2> {
        self.at(0.0).unwrap_or_default()
    }

    /// The outline inset inward by `w` mm — convex CCW, same vertex count and order as every
    /// other inset of this family — or `None` when the footprint can't absorb the width.
    fn at(&self, w: f32) -> Option<Vec<Vec2>> {
        match self {
            FootprintFamily::Hull { gens, radius } => {
                let r = radius - w;
                if r < 0.05 || gens.len() < 3 {
                    return None;
                }
                Some(gens.iter().map(|(b, d)| *b + *d * r).collect())
            }
            FootprintFamily::Rect { mn, mx, margin } => {
                let e = margin - w;
                let (a, b) = (*mn - Vec2::splat(e), *mx + Vec2::splat(e));
                (b.x - a.x > 0.2 && b.y - a.y > 0.2).then(|| {
                    vec![a, Vec2::new(b.x, a.y), b, Vec2::new(a.x, b.y)] // CCW
                })
            }
        }
    }
}

/// Build the footprint family covering all `bases` plus `margin_mm`.
fn footprint_family(bases: &[Vec2], cfg: &Raft) -> FootprintFamily {
    let m = cfg.margin_mm.max(0.0);
    match cfg.footprint {
        RaftFootprint::Rectangle => rect_family(bases, m),
        RaftFootprint::Hull => {
            // Replace each base with a ring of radius `margin`, then hull: the result is the base
            // hull rounded-offset by ~margin (Minkowski-with-disc, no fragile polygon offset).
            // Which ring points are extreme depends only on the bases' normal cones, not on the
            // radius — that is what makes the family's insets exact lockstep copies.
            let r = m.max(0.5);
            let mut pts = Vec::with_capacity(bases.len() * HULL_RING_PTS);
            let mut gens = Vec::with_capacity(bases.len() * HULL_RING_PTS);
            for b in bases {
                for k in 0..HULL_RING_PTS {
                    let a = std::f32::consts::TAU * k as f32 / HULL_RING_PTS as f32;
                    let dir = Vec2::new(a.cos(), a.sin());
                    pts.push(*b + dir * r);
                    gens.push((*b, dir));
                }
            }
            let hull = convex_hull_indexed(&pts);
            if hull.len() < 3 {
                return rect_family(bases, m); // collinear/degenerate → rectangle
            }
            // Decimate sub-0.05 mm outline edges (near-tangent rings of close bases make them):
            // invisible at print resolution, and they'd collapse under `analyze`'s vertex weld
            // into phantom boundary edges. Dropping whole generators keeps every inset ring in
            // lockstep with the outline.
            let mut kept: Vec<(Vec2, Vec2)> = Vec::with_capacity(hull.len());
            for &i in &hull {
                if kept
                    .last()
                    .is_none_or(|(b, d)| (*b + *d * r - pts[i]).length() >= 0.05)
                {
                    kept.push(gens[i]);
                }
            }
            if kept.len() >= 2 {
                let (fb, fd) = kept[0];
                let (lb, ld) = *kept.last().unwrap();
                if (fb + fd * r - (lb + ld * r)).length() < 0.05 {
                    kept.pop();
                }
            }
            FootprintFamily::Hull {
                gens: kept,
                radius: r,
            }
        }
    }
}

fn rect_family(bases: &[Vec2], margin: f32) -> FootprintFamily {
    let (mut mn, mut mx) = (bases[0], bases[0]);
    for b in bases {
        mn = mn.min(*b);
        mx = mx.max(*b);
    }
    FootprintFamily::Rect { mn, mx, margin }
}

/// Andrew's monotone-chain convex hull over point indices, returned CCW.
fn convex_hull_indexed(pts: &[Vec2]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..pts.len()).collect();
    idx.sort_by(|&a, &b| {
        pts[a]
            .x
            .partial_cmp(&pts[b].x)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                pts[a]
                    .y
                    .partial_cmp(&pts[b].y)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    idx.dedup_by(|a, b| {
        (pts[*a].x - pts[*b].x).abs() < 1e-6 && (pts[*a].y - pts[*b].y).abs() < 1e-6
    });
    if idx.len() < 3 {
        return idx;
    }
    let cross = |o: Vec2, a: Vec2, b: Vec2| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut lower: Vec<usize> = Vec::new();
    for &i in &idx {
        while lower.len() >= 2
            && cross(
                pts[lower[lower.len() - 2]],
                pts[lower[lower.len() - 1]],
                pts[i],
            ) <= 0.0
        {
            lower.pop();
        }
        lower.push(i);
    }
    let mut upper: Vec<usize> = Vec::new();
    for &i in idx.iter().rev() {
        while upper.len() >= 2
            && cross(
                pts[upper[upper.len() - 2]],
                pts[upper[upper.len() - 1]],
                pts[i],
            ) <= 0.0
        {
            upper.pop();
        }
        upper.push(i);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

// ---------------------------------------------------------------------------- extrusion

/// Extrude a convex CCW polygon into a slab `z ∈ [z0, z1]` (top + bottom caps + side walls) —
/// pushed as **one closed solid**.
fn extrude_convex(poly: &[Vec2], z0: f32, z1: f32, out: &mut Vec<Mesh>) {
    let n = poly.len();
    if n < 3 {
        return;
    }
    let top = |i: usize| Vec3::new(poly[i].x, poly[i].y, z1);
    let bot = |i: usize| Vec3::new(poly[i].x, poly[i].y, z0);
    let mut tris = Vec::with_capacity(4 * n - 4);
    for i in 1..n - 1 {
        tris.push(Triangle::new(top(0), top(i), top(i + 1)));
        tris.push(Triangle::new(bot(0), bot(i + 1), bot(i)));
    }
    for i in 0..n {
        let j = (i + 1) % n;
        tris.push(Triangle::new(bot(i), bot(j), top(j)));
        tris.push(Triangle::new(bot(i), top(j), top(i)));
    }
    out.push(Mesh::new(tris));
}

// ---------------------------------------------------------------------------- beveled rim

/// The resolved bevel for one footprint: lockstep insets + the effective edge height.
struct Bevel {
    /// `at(bevel_w)` — the slope reaches full thickness here (slab top cap / band slope end /
    /// Lip rim line).
    slope_end: Vec<Vec2>,
    /// `at(bevel_w + BAND_PLATEAU_MM)` — the band's inner wall.
    inner: Vec<Vec2>,
    /// `at(bevel_w + BAND_PLATEAU_MM/2)` — interior bars clip here, so their full-height ends
    /// terminate inside the band's full-height plateau (volume overlap, never above the slope).
    bar_clip: Vec<Vec2>,
    /// `at(bevel_w + wall/2)` — the Lip rim's centerline, placed so the wall's **outer face** lands
    /// on the slope end rather than straddling it.
    ///
    /// Centering the rim on `slope_end` was fine only while the bevel was wider than half the wall.
    /// Narrow the bevel below that (0.3 against a 0.8 wall) and the rim overhangs the footprint
    /// outline, planting a full-height wall on the thin scoop-under edge — the one place the rim
    /// must never be.
    rim: Vec<Vec2>,
    edge_h: f32,
}

/// Resolve the config's bevel against a concrete footprint. The family's insets shrink
/// monotonically, so checking the deepest one covers the shallower two; when the footprint is
/// too small for the requested width it is halved a couple of times before giving up. `None` =
/// emit the legacy square 90° edge (also the path for pre-bevel projects, whose fields are `0.0`).
fn resolve_bevel(fam: &FootprintFamily, cfg: &Raft, t: f32, wall: f32) -> Option<Bevel> {
    let mut bw = cfg.bevel_width_mm;
    if bw < MIN_BEVEL_MM || cfg.edge_height_mm <= 0.0 {
        return None;
    }
    let edge_h = cfg.edge_height_mm.clamp(0.05, (t - 0.05).max(0.05));
    if edge_h >= t - 1e-3 {
        return None; // edge as tall as the slab — nothing to slope through
    }
    for _ in 0..3 {
        if let Some(inner) = fam.at(bw + BAND_PLATEAU_MM) {
            let slope_end = fam.at(bw)?;
            let bar_clip = fam.at(bw + BAND_PLATEAU_MM * 0.5)?;
            // A footprint too small to take the rim inset keeps the old centered line — a cosmetic
            // overhang on a tiny raft beats failing to build one.
            let rim = fam.at(bw + wall * 0.5).unwrap_or_else(|| slope_end.clone());
            return Some(Bevel {
                slope_end,
                inner,
                bar_clip,
                rim,
                edge_h,
            });
        }
        bw *= 0.5;
        if bw < MIN_BEVEL_MM {
            break;
        }
    }
    None
}

/// Quad strip between two same-length rings, in `extrude_convex`'s side-wall winding pattern.
/// Traversing a closed profile loop CCW in the (outward-radial, z) plane and emitting each
/// consecutive ring pair through this yields consistent outward normals everywhere.
fn ring_strip(a: &[Vec3], b: &[Vec3], tris: &mut Vec<Triangle>) {
    let n = a.len();
    for i in 0..n {
        let j = (i + 1) % n;
        tris.push(Triangle::new(a[i], a[j], b[j]));
        tris.push(Triangle::new(a[i], b[j], b[i]));
    }
}

fn poly_ring(poly: &[Vec2], z: f32) -> Vec<Vec3> {
    poly.iter().map(|p| Vec3::new(p.x, p.y, z)).collect()
}

/// The beveled slab (Solid/Lip): **one** closed genus-0 solid — bottom cap over `outer` at z=0, a
/// thin vertical edge up to `edge_h`, the slope in to `inner` at full `t`, top cap over `inner`.
/// Baked into a single mesh so the slope shares vertices with the slab (a separate rim band would
/// only *touch* the slab face-to-face — a hairline-seam risk between even-odd fill regions).
fn extrude_beveled(outer: &[Vec2], inner: &[Vec2], edge_h: f32, t: f32, out: &mut Vec<Mesh>) {
    let n = outer.len();
    if n < 3 || inner.len() != n {
        return;
    }
    let bot = poly_ring(outer, 0.0);
    let edge = poly_ring(outer, edge_h);
    let top = poly_ring(inner, t);
    let mut tris = Vec::with_capacity(6 * n - 4);
    // Cap fans in extrude_convex's proven patterns (convex polygons: the hull, and its inset).
    for i in 1..n - 1 {
        tris.push(Triangle::new(bot[0], bot[i + 1], bot[i]));
        tris.push(Triangle::new(top[0], top[i], top[i + 1]));
    }
    ring_strip(&bot, &edge, &mut tris); // thin outer edge
    ring_strip(&edge, &top, &mut tris); // slope to the plateau
    out.push(Mesh::new(tris));
}

/// The beveled boundary for the sparse styles (Grid/Voronoi): **one** closed genus-1 annular band
/// — no caps (a top cap would fill the interior). Profile loop, CCW in the (outward-radial, z)
/// plane: outer wall `0→edge_h` → slope to `slope_end`@`t` → flat plateau to `inner`@`t` → inner
/// wall down to 0 → bottom annulus back out. An even-odd slice of it is two nested contours (a
/// ring), exactly how hollow shells already slice.
fn bevel_band(
    outer: &[Vec2],
    slope_end: &[Vec2],
    inner: &[Vec2],
    edge_h: f32,
    t: f32,
    out: &mut Vec<Mesh>,
) {
    let n = outer.len();
    if n < 3 || slope_end.len() != n || inner.len() != n {
        return;
    }
    let r0 = poly_ring(outer, 0.0);
    let r1 = poly_ring(outer, edge_h);
    let r2 = poly_ring(slope_end, t);
    let r3 = poly_ring(inner, t);
    let r4 = poly_ring(inner, 0.0);
    let mut tris = Vec::with_capacity(10 * n);
    ring_strip(&r0, &r1, &mut tris); // outer wall ↑
    ring_strip(&r1, &r2, &mut tris); // slope ↗ inward
    ring_strip(&r2, &r3, &mut tris); // plateau → inward (top)
    ring_strip(&r3, &r4, &mut tris); // inner wall ↓
    ring_strip(&r4, &r0, &mut tris); // bottom annulus → outward
    out.push(Mesh::new(tris));
}

/// A rectangular wall bar of cross-section `width × (z1-z0)` following segment `a→b` in XY: one
/// closed solid.
fn wall_bar(a: Vec2, b: Vec2, width: f32, z0: f32, z1: f32, out: &mut Vec<Mesh>) {
    let dir = b - a;
    let len = dir.length();
    if len < 1e-5 {
        return;
    }
    let d = dir / len;
    let nrm = Vec2::new(-d.y, d.x) * (width.max(0.05) * 0.5);
    // CCW so the extrusion winds outward.
    let rect = [a - nrm, b - nrm, b + nrm, a + nrm];
    extrude_convex(&rect, z0, z1, out);
}

/// A ring wall along the polygon boundary. Bars overlap at every corner — fine, each bar is its
/// own solid and the slicer ORs them (a merged mesh would XOR the corners hollow).
fn perimeter_wall(poly: &[Vec2], width: f32, z0: f32, z1: f32, out: &mut Vec<Mesh>) {
    let n = poly.len();
    for i in 0..n {
        wall_bar(poly[i], poly[(i + 1) % n], width, z0, z1, out);
    }
}

// ---------------------------------------------------------------------------- grid

fn bbox(poly: &[Vec2]) -> (Vec2, Vec2) {
    let (mut mn, mut mx) = (poly[0], poly[0]);
    for p in poly {
        mn = mn.min(*p);
        mx = mx.max(*p);
    }
    (mn, mx)
}

/// Where an axis-aligned line crosses a convex polygon: the single `[lo, hi]` interval, if any.
/// `vertical = true` clips the line `x = c` (returns a y-interval); else `y = c` (an x-interval).
fn axis_span(poly: &[Vec2], c: f32, vertical: bool) -> Option<(f32, f32)> {
    let n = poly.len();
    let mut hits = Vec::new();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let (ac, bc, ao, bo) = if vertical {
            (a.x, b.x, a.y, b.y)
        } else {
            (a.y, b.y, a.x, b.x)
        };
        if (ac - c) * (bc - c) <= 0.0 && (ac - bc).abs() > 1e-9 {
            let t = (c - ac) / (bc - ac);
            hits.push(ao + t * (bo - ao));
        }
    }
    if hits.len() < 2 {
        return None;
    }
    let lo = hits.iter().cloned().fold(f32::INFINITY, f32::min);
    let hi = hits.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
    (hi - lo > 1e-4).then_some((lo, hi))
}

/// A lattice of axis bars clipped to the convex footprint (one solid per bar).
fn grid(poly: &[Vec2], cell: f32, wall: f32, z0: f32, z1: f32, out: &mut Vec<Mesh>) {
    let (mn, mx) = bbox(poly);
    let mut x = (mn.x / cell).ceil() * cell;
    while x <= mx.x {
        if let Some((y0, y1)) = axis_span(poly, x, true) {
            wall_bar(Vec2::new(x, y0), Vec2::new(x, y1), wall, z0, z1, out);
        }
        x += cell;
    }
    let mut y = (mn.y / cell).ceil() * cell;
    while y <= mx.y {
        if let Some((x0, x1)) = axis_span(poly, y, false) {
            wall_bar(Vec2::new(x0, y), Vec2::new(x1, y), wall, z0, z1, out);
        }
        y += cell;
    }
}

// ---------------------------------------------------------------------------- voronoi

/// The web: a Delaunay truss whose **nodes are the pillar feet themselves**, so every support lands
/// on an intersection where several bars meet rather than somewhere along a wall.
///
/// This is the *dual* of what it used to build. The old version scattered jittered seeds, took the
/// Delaunay of those, and drew the **Voronoi cell walls** between circumcenters — an organic web,
/// but one with no relationship to where the pillars actually stood, so a foot landed wherever it
/// happened to fall. Drawing the **Delaunay edges of the bases** instead makes each bar a direct
/// strut between two feet: shortest load path, and the neat intersections that motivated the change.
///
/// Three node sources, in priority order:
/// 1. **Pillar bases** — never moved or filtered, they are the point of the exercise.
/// 2. **Boundary samples** along `poly` at `cell` spacing. Without these the triangulation spans
///    only the hull of the feet, leaving the margin ring bare between the outermost bars and the rim.
/// 3. **Gap fill** — jittered seeds kept only where nothing is already near, so a sparsely supported
///    plate still gets a braced web while dense clusters are left alone.
fn web(poly: &[Vec2], bases: &[Vec2], cell: f32, wall: f32, z0: f32, z1: f32, out: &mut Vec<Mesh>) {
    for (a, b) in web_segments(poly, bases, cell) {
        wall_bar(a, b, wall, z0, z1, out);
    }
}

/// The web's bar centerlines. Split out from [`web`] so the property that actually matters — a bar
/// end lands on every pillar foot — can be asserted on segments instead of reverse-engineered from
/// tessellated meshes.
fn web_segments(poly: &[Vec2], bases: &[Vec2], cell: f32) -> Vec<(Vec2, Vec2)> {
    let mut segs = Vec::new();
    let mut nodes: Vec<Vec2> = bases
        .iter()
        .copied()
        .filter(|&p| point_in_convex(poly, p))
        .collect();

    // Coincident nodes give the triangulation degenerate circumcircles, so everything after the
    // bases is admitted only if it is clear of what's already there.
    let ring_start = nodes.len();
    for p in resample_ring(poly, cell) {
        if nodes.iter().all(|&n| n.distance_squared(p) > 0.01) {
            nodes.push(p);
        }
    }
    let ring_end = nodes.len();

    let min_d2 = (cell * 0.75) * (cell * 0.75);
    for s in jittered_seeds(poly, cell) {
        if nodes.iter().all(|&n| n.distance_squared(s) > min_d2) {
            nodes.push(s);
        }
    }
    if nodes.len() < 3 {
        return segs;
    }

    let tris = delaunay(&nodes);
    let on_ring = |i: usize| i >= ring_start && i < ring_end;
    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    for t in &tris {
        for &(a, b) in &[(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            let key = if a < b { (a, b) } else { (b, a) };
            if !seen.insert(key) {
                continue;
            }
            // An edge joining two boundary samples runs along the outline, which is exactly where
            // the rim band already stands — drawing it again is pure duplicate geometry.
            if on_ring(a) && on_ring(b) {
                continue;
            }
            let (p, q) = (nodes[a], nodes[b]);
            if p.distance_squared(q) < 1e-6 {
                continue;
            }
            if let Some((p, q)) = clip_segment_to_convex(poly, p, q) {
                segs.push((p, q));
            }
        }
    }
    segs
}

/// Points spaced `step` apart along a closed polygon's perimeter, carrying the leftover distance
/// across vertices so spacing stays even through corners.
fn resample_ring(poly: &[Vec2], step: f32) -> Vec<Vec2> {
    let step = step.max(0.5);
    let mut out = Vec::new();
    let mut acc = 0.0f32; // distance walked since the last emitted point
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        let seg = a.distance(b);
        if seg <= 1e-9 {
            continue;
        }
        let dir = (b - a) / seg;
        let mut t = step - acc;
        while t < seg {
            out.push(a + dir * t);
            t += step;
        }
        // `t` now overshoots the segment end; back off one step to find the last point emitted.
        acc = seg - (t - step);
    }
    out
}

/// Deterministically jittered grid seeds that fall inside the footprint (organic, reproducible).
fn jittered_seeds(poly: &[Vec2], cell: f32) -> Vec<Vec2> {
    let (mn, mx) = bbox(poly);
    let mut seeds = Vec::new();
    let mut j = 0i32;
    let mut y = mn.y + cell * 0.5;
    while y <= mx.y {
        let mut i = 0i32;
        let mut x = mn.x + cell * 0.5;
        while x <= mx.x {
            let jit = jitter(i, j) * (cell * 0.4);
            let p = Vec2::new(x + jit.x, y + jit.y);
            if point_in_convex(poly, p) {
                seeds.push(p);
            }
            x += cell;
            i += 1;
        }
        y += cell;
        j += 1;
    }
    seeds
}

/// Cheap deterministic hash → jitter offset in `[-0.5, 0.5]²`.
fn jitter(i: i32, j: i32) -> Vec2 {
    let h = |salt: u32| {
        let mut x = (i as u32).wrapping_mul(73856093)
            ^ (j as u32).wrapping_mul(19349663)
            ^ salt.wrapping_mul(83492791);
        x ^= x >> 13;
        x = x.wrapping_mul(0x9E3779B1);
        x ^= x >> 16;
        x as f32 / u32::MAX as f32 - 0.5
    };
    Vec2::new(h(1), h(2))
}

/// True if `p` is inside (or on) the convex CCW polygon.
fn point_in_convex(poly: &[Vec2], p: Vec2) -> bool {
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        // Left-of test for CCW winding (negative = right of edge = outside).
        if (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x) < -1e-4 {
            return false;
        }
    }
    true
}

/// Clip segment `a→b` to the convex CCW polygon (Liang–Barsky against each edge half-plane).
fn clip_segment_to_convex(poly: &[Vec2], a: Vec2, b: Vec2) -> Option<(Vec2, Vec2)> {
    let d = b - a;
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    let n = poly.len();
    for i in 0..n {
        let e0 = poly[i];
        let e1 = poly[(i + 1) % n];
        // Inward normal for CCW edge e0→e1 is (-(e1-e0).y, (e1-e0).x).
        let edge = e1 - e0;
        let normal = Vec2::new(-edge.y, edge.x);
        // Half-plane: dot(normal, P - e0) >= 0 is inside.
        let num = normal.dot(a - e0);
        let den = normal.dot(d);
        if den.abs() < 1e-9 {
            if num < 0.0 {
                return None; // parallel and outside this edge
            }
        } else {
            let t = -num / den;
            if den > 0.0 {
                // entering
                if t > t0 {
                    t0 = t;
                }
            } else if t < t1 {
                t1 = t;
            }
            if t0 > t1 {
                return None;
            }
        }
    }
    let p0 = a + d * t0;
    let p1 = a + d * t1;
    ((p1 - p0).length() > 1e-4).then_some((p0, p1))
}

/// Bowyer–Watson Delaunay triangulation, returning triangles as index triples into `pts`.
fn delaunay(pts: &[Vec2]) -> Vec<[usize; 3]> {
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    let (mn, mx) = bbox(pts);
    let c = (mn + mx) * 0.5;
    let r = (mx - mn).length().max(1.0) * 10.0;
    let mut verts = pts.to_vec();
    let (s0, s1, s2) = (n, n + 1, n + 2);
    verts.push(c + Vec2::new(-r * 2.0, -r));
    verts.push(c + Vec2::new(r * 2.0, -r));
    verts.push(c + Vec2::new(0.0, r * 2.0));
    let mut tris: Vec<[usize; 3]> = vec![[s0, s1, s2]];

    for i in 0..n {
        let p = verts[i];
        let mut bad: Vec<usize> = Vec::new();
        for (ti, t) in tris.iter().enumerate() {
            if in_circumcircle(verts[t[0]], verts[t[1]], verts[t[2]], p) {
                bad.push(ti);
            }
        }
        // Boundary edges of the bad-triangle hole = edges not shared by two bad triangles.
        let mut boundary: Vec<(usize, usize)> = Vec::new();
        for &ti in &bad {
            let t = tris[ti];
            for &(a, b) in &[(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                let shared = bad
                    .iter()
                    .any(|&tj| tj != ti && tri_has_edge(tris[tj], b, a));
                if !shared {
                    boundary.push((a, b));
                }
            }
        }
        bad.sort_unstable();
        for &ti in bad.iter().rev() {
            tris.swap_remove(ti);
        }
        for (a, b) in boundary {
            tris.push([a, b, i]);
        }
    }
    // Drop triangles touching the super-triangle.
    tris.into_iter()
        .filter(|t| t.iter().all(|&v| v < n))
        .collect()
}

fn tri_has_edge(t: [usize; 3], a: usize, b: usize) -> bool {
    [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])]
        .iter()
        .any(|&(x, y)| x == a && y == b)
}

/// True if `d` lies strictly inside the circumcircle of triangle `a,b,c` (the in-circle determinant,
/// sign-corrected for orientation).
fn in_circumcircle(a: Vec2, b: Vec2, c: Vec2, d: Vec2) -> bool {
    let orient = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    let (a, b, c) = if orient < 0.0 { (a, c, b) } else { (a, b, c) };
    let ax = a.x - d.x;
    let ay = a.y - d.y;
    let bx = b.x - d.x;
    let by = b.y - d.y;
    let cx = c.x - d.x;
    let cy = c.y - d.y;
    let det = (ax * ax + ay * ay) * (bx * cy - cx * by) - (bx * bx + by * by) * (ax * cy - cx * ay)
        + (cx * cx + cy * cy) * (ax * by - bx * ay);
    det > 1e-9
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plate_pillar(x: f32, y: f32) -> Pillar {
        Pillar {
            base: Vec3::new(x, y, 0.0),
            top: Vec3::new(x, y, 5.0),
            radius_mm: 0.6,
            foot_radius_mm: 1.5,
            on_plate: true,
        }
    }

    fn aabb(pieces: &[Mesh]) -> (Vec3, Vec3) {
        let mut mn = Vec3::splat(f32::INFINITY);
        let mut mx = Vec3::splat(f32::NEG_INFINITY);
        for m in pieces {
            for t in &m.triangles {
                for v in t.vertices {
                    mn = mn.min(v);
                    mx = mx.max(v);
                }
            }
        }
        (mn, mx)
    }

    fn cfg(style: RaftStyle) -> Raft {
        Raft {
            style,
            ..Raft::default()
        }
    }

    /// How far inside the convex CCW polygon `p` sits (negative = outside).
    fn depth_inside(poly: &[Vec2], p: Vec2) -> f32 {
        let n = poly.len();
        let mut d = f32::INFINITY;
        for i in 0..n {
            let a = poly[i];
            let b = poly[(i + 1) % n];
            let e = b - a;
            let nrm = Vec2::new(-e.y, e.x) / e.length();
            d = d.min(nrm.dot(p - a));
        }
        d
    }

    /// The footprint outline exactly as `build` derives it.
    fn outline(pillars: &[Pillar], c: &Raft) -> Vec<Vec2> {
        let bases: Vec<Vec2> = pillars
            .iter()
            .map(|p| Vec2::new(p.base.x, p.base.y))
            .collect();
        footprint_family(&bases, c).outline()
    }

    #[test]
    fn footprint_covers_all_bases() {
        let pillars: Vec<Pillar> = [(0.0, 0.0), (10.0, 0.0), (10.0, 8.0), (3.0, 5.0)]
            .iter()
            .map(|&(x, y)| plate_pillar(x, y))
            .collect();
        for &fp in &[RaftFootprint::Hull, RaftFootprint::Rectangle] {
            let c = Raft {
                footprint: fp,
                ..cfg(RaftStyle::Solid)
            };
            let bases: Vec<Vec2> = pillars
                .iter()
                .map(|p| Vec2::new(p.base.x, p.base.y))
                .collect();
            let poly = footprint_family(&bases, &c).outline();
            for b in &bases {
                assert!(
                    point_in_convex(&poly, *b),
                    "footprint must cover base {b:?} ({fp:?})"
                );
            }
        }
    }

    #[test]
    fn every_style_builds_a_slab() {
        let pillars: Vec<Pillar> = [(0.0, 0.0), (12.0, 0.0), (12.0, 9.0), (0.0, 9.0), (6.0, 4.0)]
            .iter()
            .map(|&(x, y)| plate_pillar(x, y))
            .collect();
        for style in [
            RaftStyle::Solid,
            RaftStyle::Grid,
            RaftStyle::Lip,
            RaftStyle::Voronoi,
        ] {
            let pieces = build(&pillars, &cfg(style));
            assert!(!pieces.is_empty(), "{style:?} raft produced no geometry");
            // Every piece must be a closed solid on its own: each is an independent even-odd fill
            // region at slice time, so an open or self-overlapping piece would print wrong.
            for (i, m) in pieces.iter().enumerate() {
                let h = oni_geo::analyze(m);
                assert!(
                    h.is_clean(),
                    "{style:?} raft piece {i} must be a watertight manifold solid: {h:?}"
                );
            }
            let (mn, mx) = aabb(&pieces);
            assert!(
                mn.z >= -1e-3 && mn.z < 0.1,
                "{style:?} raft must start at z=0, got {}",
                mn.z
            );
            // Derived from the config, not a literal: a hard-coded height silently pins the test to
            // whatever the default happened to be when it was written, and fails as a "regression"
            // the moment the default is deliberately retuned.
            let t = cfg(style).thickness_mm;
            assert!(
                mx.z >= t - 1e-3,
                "{style:?} raft must reach its {t} mm thickness, got {}",
                mx.z
            );
            // With the default bevel on, everything at the outline is the thin scoop-under edge.
            let poly = outline(&pillars, &cfg(style));
            let edge_h = cfg(style).edge_height_mm;
            for m in &pieces {
                for tri in &m.triangles {
                    for v in tri.vertices {
                        if depth_inside(&poly, Vec2::new(v.x, v.y)) < 1e-3 {
                            assert!(
                                v.z <= edge_h + 1e-3,
                                "{style:?}: outline vertex at z={} — the rim must stay thin",
                                v.z
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn no_plate_pillars_means_no_raft() {
        let mut p = plate_pillar(0.0, 0.0);
        p.on_plate = false;
        assert!(build(&[p], &cfg(RaftStyle::Solid)).is_empty());
    }

    #[test]
    fn beveled_slab_is_one_clean_solid() {
        let pillars: Vec<Pillar> = [(0.0, 0.0), (12.0, 0.0), (12.0, 9.0), (0.0, 9.0)]
            .iter()
            .map(|&(x, y)| plate_pillar(x, y))
            .collect();
        let c = cfg(RaftStyle::Solid);
        let pieces = build(&pillars, &c);
        assert_eq!(pieces.len(), 1, "the beveled slab is one baked solid");
        let h = oni_geo::analyze(&pieces[0]);
        assert!(h.is_clean(), "beveled slab must be clean: {h:?}");
        assert_eq!(h.shells, 1);
        let (mn, mx) = aabb(&pieces);
        assert!(mn.z.abs() < 1e-3 && (mx.z - c.thickness_mm).abs() < 1e-3);
        // The full-thickness plateau exists (some vertex at z == t well inside the outline).
        let poly = outline(&pillars, &c);
        assert!(
            pieces[0]
                .triangles
                .iter()
                .flat_map(|t| t.vertices)
                .any(|v| {
                    (v.z - c.thickness_mm).abs() < 1e-3
                        && depth_inside(&poly, Vec2::new(v.x, v.y)) > c.bevel_width_mm - 0.1
                }),
            "plateau at full thickness must exist inside the bevel"
        );
    }

    #[test]
    fn bevel_band_alone_is_clean() {
        let fam = FootprintFamily::Rect {
            mn: Vec2::new(3.0, 3.0),
            mx: Vec2::new(17.0, 17.0),
            margin: 3.0,
        };
        let outer = fam.outline();
        let slope_end = fam.at(2.0).unwrap();
        let inner = fam.at(2.5).unwrap();
        let mut out = Vec::new();
        bevel_band(&outer, &slope_end, &inner, 0.4, 1.5, &mut out);
        assert_eq!(out.len(), 1);
        let h = oni_geo::analyze(&out[0]);
        assert!(h.is_clean(), "band must be a clean genus-1 solid: {h:?}");
        assert_eq!(h.shells, 1);
        // Winding spot check: every all-bottom triangle faces down.
        for tri in &out[0].triangles {
            if tri.vertices.iter().all(|v| v.z.abs() < 1e-4) {
                let n =
                    (tri.vertices[1] - tri.vertices[0]).cross(tri.vertices[2] - tri.vertices[0]);
                assert!(n.z < 0.0, "bottom annulus must wind downward");
            }
        }
    }

    #[test]
    fn bars_stay_under_the_slope() {
        // Full-height interior bars must never poke above the band's sloped roof: at depth d
        // inside the outline the roof is edge_h + (d/bevel_w)·(t−edge_h), so any vertex above
        // edge_h must sit deep enough for its height (0.6 = plateau + tolerance slack).
        let pillars: Vec<Pillar> = [(0.0, 0.0), (14.0, 0.0), (14.0, 11.0), (0.0, 11.0)]
            .iter()
            .map(|&(x, y)| plate_pillar(x, y))
            .collect();
        for style in [RaftStyle::Grid, RaftStyle::Voronoi] {
            let c = cfg(style);
            let (t, eh, bw) = (c.thickness_mm, c.edge_height_mm, c.bevel_width_mm);
            let poly = outline(&pillars, &c);
            for (i, m) in build(&pillars, &c).iter().enumerate() {
                for tri in &m.triangles {
                    for v in tri.vertices {
                        if v.z > eh + 1e-3 && v.z <= t + 1e-3 {
                            let need = (v.z - eh) / (t - eh) * bw - 0.6;
                            let d = depth_inside(&poly, Vec2::new(v.x, v.y));
                            assert!(
                                d >= need,
                                "{style:?} piece {i}: vertex z={} only {d} mm inside (needs {need})",
                                v.z
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn lip_rim_sits_on_full_thickness() {
        let pillars: Vec<Pillar> = [(0.0, 0.0), (12.0, 0.0), (12.0, 9.0), (0.0, 9.0)]
            .iter()
            .map(|&(x, y)| plate_pillar(x, y))
            .collect();
        let c = cfg(RaftStyle::Lip);
        let poly = outline(&pillars, &c);
        let pieces = build(&pillars, &c);
        let (_, mx) = aabb(&pieces);
        assert!((mx.z - (c.thickness_mm + c.lip_height_mm)).abs() < 1e-3);
        // Rim bars ride the slope-end line (bevel_w inside), centered, so nothing above the slab
        // top hangs nearer the outline than bevel_w − wall/2 (less the ~0.02 mm chord sagitta —
        // depth is measured against the polygonal outline, which sits inside the true arcs).
        let min_depth = c.bevel_width_mm - c.wall_mm * 0.5 - 0.03;
        for m in &pieces {
            for tri in &m.triangles {
                for v in tri.vertices {
                    if v.z > c.thickness_mm + 1e-3 {
                        assert!(
                            depth_inside(&poly, Vec2::new(v.x, v.y)) >= min_depth,
                            "rim vertex too close to the thin edge"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn degenerate_inset_falls_back() {
        // A footprint far too small for the requested bevel: the width halves, and when even that
        // can't fit, the legacy square edge is emitted — never a panic, never a dirty mesh.
        let pillars = vec![plate_pillar(0.0, 0.0), plate_pillar(1.0, 0.0)];
        let c = Raft {
            margin_mm: 0.5,
            bevel_width_mm: 4.0,
            ..cfg(RaftStyle::Solid)
        };
        let pieces = build(&pillars, &c);
        assert!(!pieces.is_empty());
        for m in &pieces {
            let h = oni_geo::analyze(m);
            assert!(h.is_clean(), "fallback raft must stay clean: {h:?}");
        }
        let (mn, mx) = aabb(&pieces);
        assert!(mn.z.abs() < 1e-3 && (mx.z - c.thickness_mm).abs() < 1e-3);
    }

    #[test]
    fn bevel_halves_to_fit_small_footprints() {
        // One pillar, margin 2 → a ~2 mm-inradius disc. A 4 mm bevel can't fit but half of it
        // can — the rim must still come out thin instead of dropping to the square edge.
        let pillars = vec![plate_pillar(5.0, 5.0)];
        let c = Raft {
            bevel_width_mm: 4.0,
            ..cfg(RaftStyle::Solid)
        };
        let poly = outline(&pillars, &c);
        let pieces = build(&pillars, &c);
        for m in &pieces {
            assert!(oni_geo::analyze(m).is_clean());
            for tri in &m.triangles {
                for v in tri.vertices {
                    if depth_inside(&poly, Vec2::new(v.x, v.y)) < 1e-3 {
                        assert!(
                            v.z <= c.edge_height_mm + 1e-3,
                            "halved bevel must still thin the outline, got z={}",
                            v.z
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn hull_is_smooth() {
        // A single base's Hull outline is a margin-radius ring: with 32-point rings the chord
        // sagitta must be sub-pixel (the old 8-point rings were off by ~0.15 mm).
        let pillars = vec![plate_pillar(3.0, 4.0)];
        let c = cfg(RaftStyle::Solid);
        let poly = outline(&pillars, &c);
        assert!(
            poly.len() >= 24,
            "expected a dense outline, got {} vertices",
            poly.len()
        );
        let center = Vec2::new(3.0, 4.0);
        for i in 0..poly.len() {
            let mid = (poly[i] + poly[(i + 1) % poly.len()]) * 0.5;
            assert!(
                (mid - center).length() >= c.margin_mm - 0.02,
                "chord sagitta exceeds 0.02 mm"
            );
        }
    }

    #[test]
    fn footprint_family_insets_in_lockstep() {
        // Every inset of a family keeps the outline's vertex count and order, each vertex moving
        // exactly `w` inward along its own generator direction — the property the bevel's quad
        // strips rely on, and what a miter inset of dense corner arcs cannot provide.
        let bases = vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(10.0, 4.0),
            Vec2::new(3.0, 9.0),
        ];
        let c = cfg(RaftStyle::Solid);
        let fam = footprint_family(&bases, &c);
        let outer = fam.outline();
        let inner = fam.at(1.0).unwrap();
        assert_eq!(outer.len(), inner.len(), "lockstep vertex correspondence");
        for (o, i) in outer.iter().zip(&inner) {
            assert!(
                ((*o - *i).length() - 1.0).abs() < 1e-4,
                "each vertex moves exactly the inset width: {o:?} → {i:?}"
            );
            assert!(
                depth_inside(&outer, *i) > 0.9,
                "inset vertices sit ~w inside the outline"
            );
        }
        // Deeper than the margin ring can absorb → None (the caller halves or goes square-edge).
        assert!(fam.at(c.margin_mm + 1.0).is_none());
        // The rectangle family insets in lockstep too.
        let rect = FootprintFamily::Rect {
            mn: Vec2::new(0.0, 0.0),
            mx: Vec2::new(10.0, 10.0),
            margin: 2.0,
        };
        let ro = rect.outline();
        let ri = rect.at(1.5).unwrap();
        assert_eq!(ro.len(), 4);
        for (o, i) in ro.iter().zip(&ri) {
            assert!(((*o - *i).length() - 1.5 * std::f32::consts::SQRT_2).abs() < 1e-4);
        }
        assert!(
            rect.at(8.0).is_none(),
            "shrinking past the bbox is rejected"
        );
    }

    /// The whole point of the web style: **a bar end lands on every pillar foot**, so each support
    /// stands on an intersection rather than partway along a wall. The old Voronoi cell-wall build
    /// could not satisfy this even in principle — its walls ran between circumcenters, which are
    /// equidistant from the seeds and so never coincide with them.
    #[test]
    fn web_bars_meet_at_every_pillar_foot() {
        let coords = [
            (0.0, 0.0),
            (12.0, 0.0),
            (12.0, 9.0),
            (0.0, 9.0),
            (6.0, 4.5),
            (3.0, 2.0),
            (9.0, 7.0),
        ];
        let pillars: Vec<Pillar> = coords.iter().map(|&(x, y)| plate_pillar(x, y)).collect();
        let bases: Vec<Vec2> = coords.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
        let c = cfg(RaftStyle::Voronoi);

        let fam = footprint_family(&bases, &c);
        let poly = fam.outline();
        let bevel = resolve_bevel(&fam, &c, c.thickness_mm, c.wall_mm);
        let clip = bevel
            .as_ref()
            .map(|b| b.bar_clip.as_slice())
            .unwrap_or(&poly);
        let segs = web_segments(clip, &bases, c.cell_mm);
        assert!(!segs.is_empty(), "the web produced no bars at all");

        for b in &bases {
            let touching = segs
                .iter()
                .filter(|(p, q)| p.distance(*b) < 1e-3 || q.distance(*b) < 1e-3)
                .count();
            assert!(
                touching >= 3,
                "pillar foot at {b:?} sits on only {touching} bar(s) — feet must land on \
                 intersections, which is what a Delaunay node of the bases guarantees"
            );
        }

        // And the raft still builds as clean solids with the feet as nodes.
        for (i, m) in build(&pillars, &c).iter().enumerate() {
            let h = oni_geo::analyze(m);
            assert!(
                h.is_clean(),
                "web raft piece {i} is not a clean solid: {h:?}"
            );
        }
    }

    /// A raft is scraped off and thrown away, so its default height is a real cost, not a detail.
    /// Pinned against the commercial reference the default was matched to (~15 layers at 35 µm), and
    /// pinned as a *layer count* because that is the unit the comparison was made in.
    #[test]
    fn default_raft_is_about_fifteen_layers_at_35um() {
        let layers = (Raft::default().thickness_mm / 0.035).round() as i32;
        assert!(
            (13..=18).contains(&layers),
            "default raft is {layers} layers at 35 µm — the reference prints about 15"
        );
        // The scoop-under edge has to survive the thinner slab, but only a *lower* bound on the ramp
        // is a real invariant. The failure mode is the rim staying absolute while the slab shrinks,
        // flattening into a wide shelf (0.4/2.0 on this slab is ~4°). A steeper rim is a legitimate
        // choice — a short chamfer still leaves the thin outer lip a scraper wedges under, with less
        // flat apron — so bounding it above would pin one taste in defaults as a rule.
        let d = Raft::default();
        let angle = ((d.thickness_mm - d.edge_height_mm) / d.bevel_width_mm)
            .atan()
            .to_degrees();
        assert!(
            angle >= 20.0,
            "rim ramp is {angle:.0}° — that flat a rim is a shelf, not a scoop-under edge"
        );
        assert!(
            d.bevel_width_mm > MIN_BEVEL_MM,
            "the default bevel must be a real bevel, not fall through to the square edge"
        );
        assert!(
            d.edge_height_mm < d.thickness_mm,
            "the edge must be thinner than the slab"
        );
    }
}
