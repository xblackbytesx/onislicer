// SPDX-License-Identifier: AGPL-3.0-or-later
//! Raft geometry: a base platform beneath the supports, built from the plate-anchored pillar bases.
//!
//! The footprint (a convex polygon) is derived to **cover every plate base + margin**; the per-pillar
//! feet (in `tessellate`) sit inside it and guarantee material under each pillar even for sparse
//! (grid/voronoi) patterns. The raft is emitted as **one closed solid per piece** (the slab, each
//! wall bar): the slicer fills each solid even-odd and ORs them, so bars crossing at junctions —
//! and pillar feet standing inside the slab — union into solid material. (A single merged soup
//! would XOR-cancel exactly those overlaps into hollow gaps.) Clean-room: built from the standard
//! convex-hull / Bowyer–Watson algorithms, not from any slicer source.

use glam::{Vec2, Vec3};
use oni_geo::support::{Pillar, Raft, RaftFootprint, RaftStyle};
use oni_geo::{Mesh, Triangle};
use std::collections::HashMap;

/// Build the raft solids (world space) from the routed pillars — one closed mesh per piece. Empty
/// when no pillar rests on the plate.
pub fn build(pillars: &[Pillar], cfg: &Raft) -> Vec<Mesh> {
    let bases: Vec<Vec2> = pillars
        .iter()
        .filter(|p| p.on_plate)
        .map(|p| Vec2::new(p.base.x, p.base.y))
        .collect();
    if bases.is_empty() {
        return Vec::new();
    }
    let poly = footprint(&bases, cfg);
    if poly.len() < 3 {
        return Vec::new();
    }

    let mut out: Vec<Mesh> = Vec::new();
    let t = cfg.thickness_mm.max(0.1);
    let wall = cfg.wall_mm.max(0.1);
    match cfg.style {
        RaftStyle::Solid => extrude_convex(&poly, 0.0, t, &mut out),
        RaftStyle::Lip => {
            extrude_convex(&poly, 0.0, t, &mut out);
            perimeter_wall(&poly, wall, t, t + cfg.lip_height_mm.max(0.1), &mut out);
        }
        RaftStyle::Grid => {
            grid(&poly, cfg.cell_mm.max(0.5), wall, 0.0, t, &mut out);
            perimeter_wall(&poly, wall, 0.0, t, &mut out);
        }
        RaftStyle::Voronoi => {
            let before = out.len();
            voronoi(&poly, cfg.cell_mm.max(0.5), wall, 0.0, t, &mut out);
            // Defensive: a degenerate seed set can yield no interior walls — fall back to a grid so the
            // raft is never just a bare rim.
            if out.len() == before {
                grid(&poly, cfg.cell_mm.max(0.5), wall, 0.0, t, &mut out);
            }
            perimeter_wall(&poly, wall, 0.0, t, &mut out);
        }
    }
    out
}

// ---------------------------------------------------------------------------- footprint

/// A convex CCW footprint polygon covering all `bases` plus `margin_mm`.
fn footprint(bases: &[Vec2], cfg: &Raft) -> Vec<Vec2> {
    let m = cfg.margin_mm.max(0.0);
    match cfg.footprint {
        RaftFootprint::Rectangle => {
            let (mut mn, mut mx) = (bases[0], bases[0]);
            for b in bases {
                mn = mn.min(*b);
                mx = mx.max(*b);
            }
            mn -= Vec2::splat(m);
            mx += Vec2::splat(m);
            // CCW.
            vec![
                Vec2::new(mn.x, mn.y),
                Vec2::new(mx.x, mn.y),
                Vec2::new(mx.x, mx.y),
                Vec2::new(mn.x, mx.y),
            ]
        }
        RaftFootprint::Hull => {
            // Replace each base with an 8-point ring of radius `margin`, then hull: the result is the
            // base hull rounded-offset by ~margin (Minkowski-with-disc, no fragile polygon offset).
            let r = m.max(0.5);
            let mut pts = Vec::with_capacity(bases.len() * 8);
            for b in bases {
                for k in 0..8 {
                    let a = std::f32::consts::TAU * k as f32 / 8.0;
                    pts.push(*b + Vec2::new(a.cos() * r, a.sin() * r));
                }
            }
            let hull = convex_hull(&pts);
            if hull.len() < 3 {
                // Collinear/degenerate → rectangle.
                return footprint(
                    bases,
                    &Raft {
                        footprint: RaftFootprint::Rectangle,
                        ..*cfg
                    },
                );
            }
            hull
        }
    }
}

/// Andrew's monotone-chain convex hull, returned CCW.
fn convex_hull(pts: &[Vec2]) -> Vec<Vec2> {
    let mut p: Vec<Vec2> = pts.to_vec();
    p.sort_by(|a, b| {
        a.x.partial_cmp(&b.x)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
    });
    p.dedup_by(|a, b| (a.x - b.x).abs() < 1e-6 && (a.y - b.y).abs() < 1e-6);
    if p.len() < 3 {
        return p;
    }
    let cross = |o: Vec2, a: Vec2, b: Vec2| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut lower: Vec<Vec2> = Vec::new();
    for &pt in &p {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], pt) <= 0.0 {
            lower.pop();
        }
        lower.push(pt);
    }
    let mut upper: Vec<Vec2> = Vec::new();
    for &pt in p.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], pt) <= 0.0 {
            upper.pop();
        }
        upper.push(pt);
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

/// A Voronoi "web" of cell walls: jittered-grid seeds → Delaunay → walls between adjacent
/// circumcenters, clipped to the footprint (one solid per wall).
fn voronoi(poly: &[Vec2], cell: f32, wall: f32, z0: f32, z1: f32, out: &mut Vec<Mesh>) {
    let seeds = jittered_seeds(poly, cell);
    if seeds.len() < 3 {
        return;
    }
    let tris = delaunay(&seeds);
    // Map each Delaunay edge to the circumcenters of the triangles sharing it. Interior edges have two
    // → a Voronoi wall segment between them.
    let mut edges: HashMap<(usize, usize), Vec<Vec2>> = HashMap::new();
    for t in &tris {
        let cc = circumcenter(seeds[t[0]], seeds[t[1]], seeds[t[2]]);
        let Some(cc) = cc else { continue };
        for &(a, b) in &[(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
            let key = if a < b { (a, b) } else { (b, a) };
            edges.entry(key).or_default().push(cc);
        }
    }
    for ccs in edges.values() {
        if ccs.len() == 2 {
            if let Some((a, b)) = clip_segment_to_convex(poly, ccs[0], ccs[1]) {
                wall_bar(a, b, wall, z0, z1, out);
            }
        }
    }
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

/// Circumcenter of a triangle, or `None` if (near-)degenerate.
fn circumcenter(a: Vec2, b: Vec2, c: Vec2) -> Option<Vec2> {
    let d = 2.0 * (a.x * (b.y - c.y) + b.x * (c.y - a.y) + c.x * (a.y - b.y));
    if d.abs() < 1e-9 {
        return None;
    }
    let a2 = a.length_squared();
    let b2 = b.length_squared();
    let c2 = c.length_squared();
    let ux = (a2 * (b.y - c.y) + b2 * (c.y - a.y) + c2 * (a.y - b.y)) / d;
    let uy = (a2 * (c.x - b.x) + b2 * (a.x - c.x) + c2 * (b.x - a.x)) / d;
    Some(Vec2::new(ux, uy))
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
            let poly = footprint(&bases, &c);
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
            assert!(
                mx.z >= 1.4,
                "{style:?} raft must reach ~thickness, got {}",
                mx.z
            );
        }
    }

    #[test]
    fn no_plate_pillars_means_no_raft() {
        let mut p = plate_pillar(0.0, 0.0);
        p.on_plate = false;
        assert!(build(&[p], &cfg(RaftStyle::Solid)).is_empty());
    }
}
