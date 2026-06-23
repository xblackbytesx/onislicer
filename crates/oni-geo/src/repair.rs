// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mesh health analysis and repair for printability.
//!
//! STL meshes are triangle soup with no shared vertices ([`Mesh`] is a bare `Vec<Triangle>`), so we
//! can't read topology directly. Both [`analyze`] and [`repair`] first **weld** coincident vertices
//! onto an epsilon grid to recover shared vertices, then build an **edge → face adjacency** map. From
//! that we detect holes (boundary edges), non-manifold edges, degenerate/duplicate faces, connected
//! shells, and winding inconsistency. [`repair`] welds, drops degenerate/duplicate faces, unifies
//! winding so normals are consistent and outward, and fan-triangulates simple holes.
//!
//! Caveat: fan-triangulating a large, non-planar or non-convex hole makes the mesh watertight but the
//! patch may be geometrically crude — good enough for slicing; a complex hole may want manual cleanup.

use crate::mesh::{Mesh, Triangle};
use glam::Vec3;
use std::collections::{HashMap, HashSet, VecDeque};

/// Summary of printability problems found in a mesh. A `Default` (all-zero) value is [`is_clean`].
///
/// [`is_clean`]: MeshHealth::is_clean
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeshHealth {
    pub triangles: usize,
    /// Edges with exactly one incident face (open boundary).
    pub boundary_edges: usize,
    /// Number of boundary loops (chained boundary edges) — i.e. distinct holes.
    pub holes: usize,
    /// Edges shared by more than two faces.
    pub non_manifold_edges: usize,
    /// Zero-area / collapsed faces.
    pub degenerate_tris: usize,
    /// Faces with an identical (order-insensitive) vertex triple.
    pub duplicate_tris: usize,
    /// Connected components (separate shells).
    pub shells: usize,
    /// Two neighbours disagree on the direction of a shared edge (a flipped face).
    pub inconsistent_winding: bool,
}

impl MeshHealth {
    /// The outer surface is closed (no open holes). Drives the red build-plate tint.
    pub fn watertight(&self) -> bool {
        self.boundary_edges == 0
    }

    /// No problems that actually affect slicing. Degenerate slivers and duplicate faces are reported
    /// for information but deliberately don't count here: an even-odd raster slicer tolerates them, and
    /// folding them in made every finely-tessellated mesh look broken. The red plate tint keys off
    /// [`watertight`](Self::watertight); the list warning keys off this.
    pub fn is_clean(&self) -> bool {
        self.watertight() && self.non_manifold_edges == 0 && !self.inconsistent_winding
    }

    /// Short human-readable list of issues for tooltips / the status line (`"OK"` when clean).
    pub fn summary(&self) -> String {
        if self.is_clean() {
            return "OK".to_string();
        }
        let mut parts: Vec<String> = Vec::new();
        if self.holes > 0 {
            parts.push(format!("{} hole{}", self.holes, plural(self.holes)));
        } else if self.boundary_edges > 0 {
            parts.push(format!("{} boundary edge{}", self.boundary_edges, plural(self.boundary_edges)));
        }
        if self.non_manifold_edges > 0 {
            parts.push(format!(
                "{} non-manifold edge{}",
                self.non_manifold_edges,
                plural(self.non_manifold_edges)
            ));
        }
        if self.inconsistent_winding {
            parts.push("inconsistent normals".to_string());
        }
        // Degenerate slivers / duplicate faces are tracked but not listed here: they don't flag the
        // mesh (see `is_clean`), so naming them in the "why is this flagged" tooltip would mislead.
        parts.join(" · ")
    }
}

/// What [`repair`] changed, plus the before/after [`MeshHealth`].
#[derive(Debug, Clone, Default)]
pub struct RepairReport {
    pub before: MeshHealth,
    pub after: MeshHealth,
    pub welded_vertices: usize,
    pub removed_degenerate: usize,
    pub removed_duplicate: usize,
    pub flipped_faces: usize,
    pub filled_holes: usize,
}

impl RepairReport {
    /// One-line human summary for the status bar. Welding is internal bookkeeping and intentionally
    /// not reported as a "fix".
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.filled_holes > 0 {
            parts.push(format!("filled {} hole{}", self.filled_holes, plural(self.filled_holes)));
        }
        if self.removed_degenerate > 0 {
            parts.push(format!(
                "removed {} degenerate face{}",
                self.removed_degenerate,
                plural(self.removed_degenerate)
            ));
        }
        if self.removed_duplicate > 0 {
            parts.push(format!(
                "removed {} duplicate face{}",
                self.removed_duplicate,
                plural(self.removed_duplicate)
            ));
        }
        if self.flipped_faces > 0 {
            parts.push(format!("fixed {} flipped face{}", self.flipped_faces, plural(self.flipped_faces)));
        }
        if parts.is_empty() {
            return if self.after.is_clean() {
                "Mesh already clean — nothing to repair.".to_string()
            } else {
                format!("No automatic fix available — {} remaining.", self.after.summary())
            };
        }
        let status: String = if self.after.is_clean() {
            "now clean".to_string()
        } else if self.after.watertight() {
            "now watertight".to_string()
        } else {
            format!("{} remaining", self.after.summary())
        };
        format!("Repaired: {} ({}).", parts.join(", "), status)
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// Inspect a mesh for printability problems without modifying it.
pub fn analyze(mesh: &Mesh) -> MeshHealth {
    let mut h = MeshHealth {
        triangles: mesh.triangles.len(),
        ..Default::default()
    };
    if mesh.triangles.is_empty() {
        return h;
    }
    let (positions, faces, _) = weld(mesh, weld_tol(mesh));
    let c = classify_faces(&faces, &positions);
    h.degenerate_tris = c.collapsed + c.slivers;
    h.duplicate_tris = c.duplicate;
    let good = c.kept;
    if good.is_empty() {
        return h;
    }
    let edges = edge_faces(&good);
    for fs in edges.values() {
        match fs.len() {
            1 => h.boundary_edges += 1,
            n if n > 2 => h.non_manifold_edges += 1,
            _ => {}
        }
    }
    h.holes = boundary_loops(&good, &edges).len();
    h.shells = count_shells(good.len(), &edges);
    h.inconsistent_winding = winding_inconsistent(&good, &edges);
    h
}

/// Produce a repaired copy of `mesh` (weld → drop degenerate/duplicate → unify winding outward →
/// fill simple holes), plus a report of what changed.
pub fn repair(mesh: &Mesh) -> (Mesh, RepairReport) {
    let before = analyze(mesh);
    if mesh.triangles.is_empty() {
        return (
            mesh.clone(),
            RepairReport {
                after: before.clone(),
                before,
                ..Default::default()
            },
        );
    }
    let (positions, faces, welded_vertices) = weld(mesh, weld_tol(mesh));
    let c = classify_faces(&faces, &positions);
    // Slivers stay (they're connective tissue, never holes); only collapsed + duplicate faces go.
    let (mut good, removed_degenerate, removed_duplicate) = (c.kept, c.collapsed, c.duplicate);

    let mut flipped_faces = 0;
    let mut filled_holes = 0;
    if !good.is_empty() {
        flipped_faces += unify_consistency(&mut good); // orient existing faces consistently
        filled_holes = fill_holes(&mut good); // fan-triangulate boundary loops
        flipped_faces += unify_consistency(&mut good); // re-orient so patches match their neighbours
        flipped_faces += orient_outward(&mut good, &positions); // flip any inside-out shell
    }

    let triangles = good
        .iter()
        .map(|f| {
            Triangle::new(
                positions[f[0] as usize],
                positions[f[1] as usize],
                positions[f[2] as usize],
            )
        })
        .collect();
    let out = Mesh::new(triangles);
    let after = analyze(&out);
    (
        out,
        RepairReport {
            before,
            after,
            welded_vertices,
            removed_degenerate,
            removed_duplicate,
            flipped_faces,
            filled_holes,
        },
    )
}

// ---- internals -------------------------------------------------------------------------------

/// Weld tolerance: vertices closer than this fraction of the mesh's largest dimension are treated as
/// the same point. Small enough never to merge real features (sub-micron on a 100 mm model), large
/// enough to absorb the float/decimal noise that leaves STL's per-face vertex copies slightly unequal.
const WELD_REL: f32 = 1e-5;
/// A face counts as a degenerate **sliver** when `2·area < SLIVER_REL · longest_edge²` — i.e. its
/// aspect ratio exceeds ~1e6. This is scale-invariant and vertex-order-independent, so a small but
/// well-shaped triangle is **not** flagged (the old absolute-area test wrongly flagged every tiny
/// triangle on a detailed mesh, which then got dropped from adjacency and manufactured false holes).
const SLIVER_REL: f32 = 1e-6;

/// Weld tolerance for this mesh (absolute mm), from [`WELD_REL`].
fn weld_tol(mesh: &Mesh) -> f32 {
    let max_dim = mesh
        .aabb()
        .map(|b| b.size().max_element())
        .unwrap_or(1.0)
        .max(1e-6);
    (max_dim * WELD_REL).max(1e-7)
}

/// Weld coincident vertices using a spatial hash with a **3×3×3 neighbour search**, so two copies of
/// the same point that fall either side of a cell boundary still merge (plain grid-snapping misses
/// those, which is the classic source of phantom boundary edges). Returns deduplicated positions,
/// faces as canonical id triples (vertex order preserved), and how many duplicate corners merged away.
fn weld(mesh: &Mesh, tol: f32) -> (Vec<Vec3>, Vec<[u32; 3]>, usize) {
    let inv = 1.0_f64 / tol as f64;
    let cell = |v: Vec3| -> [i64; 3] {
        [
            (v.x as f64 * inv).floor() as i64,
            (v.y as f64 * inv).floor() as i64,
            (v.z as f64 * inv).floor() as i64,
        ]
    };
    let tol2 = tol * tol;
    let mut grid: HashMap<[i64; 3], Vec<u32>> = HashMap::new();
    let mut positions: Vec<Vec3> = Vec::new();
    let mut faces: Vec<[u32; 3]> = Vec::with_capacity(mesh.triangles.len());
    for t in &mesh.triangles {
        let mut ids = [0u32; 3];
        for (i, &v) in t.vertices.iter().enumerate() {
            let c = cell(v);
            // Fast path: the home cell (where bit-identical copies land); then the 26 neighbours.
            let mut id = nearest_vertex(&grid, &positions, v, &[c], tol2);
            if id.is_none() {
                let mut neigh = [[0i64; 3]; 26];
                let mut n = 0;
                for dz in -1..=1 {
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            if dx == 0 && dy == 0 && dz == 0 {
                                continue;
                            }
                            neigh[n] = [c[0] + dx, c[1] + dy, c[2] + dz];
                            n += 1;
                        }
                    }
                }
                id = nearest_vertex(&grid, &positions, v, &neigh, tol2);
            }
            let id = id.unwrap_or_else(|| {
                let new = positions.len() as u32;
                positions.push(v);
                grid.entry(c).or_default().push(new);
                new
            });
            ids[i] = id;
        }
        faces.push(ids);
    }
    let merged = mesh.triangles.len() * 3 - positions.len();
    (positions, faces, merged)
}

/// Find an existing welded vertex within `√tol2` of `v`, scanning `cells` in order.
fn nearest_vertex(
    grid: &HashMap<[i64; 3], Vec<u32>>,
    positions: &[Vec3],
    v: Vec3,
    cells: &[[i64; 3]],
    tol2: f32,
) -> Option<u32> {
    for key in cells {
        if let Some(list) = grid.get(key) {
            for &id in list {
                if (positions[id as usize] - v).length_squared() <= tol2 {
                    return Some(id);
                }
            }
        }
    }
    None
}

/// Outcome of classifying a mesh's welded faces.
struct Classified {
    /// Faces that participate in topology (adjacency / output): every real triangle **including
    /// slivers**. Slivers are thin but still connect their neighbours, so dropping them would punch
    /// phantom holes — they stay in, and are only *reported* via `slivers`.
    kept: Vec<[u32; 3]>,
    /// Faces welding collapsed to a line (two corners share an id) — not triangles; excluded + removed.
    collapsed: usize,
    /// Sliver (near-collinear) faces among `kept` — reported as a quality note, never removed.
    slivers: usize,
    /// Faces with an identical (order-insensitive) corner triple — excluded + removed.
    duplicate: usize,
}

fn classify_faces(faces: &[[u32; 3]], positions: &[Vec3]) -> Classified {
    let mut kept = Vec::with_capacity(faces.len());
    let mut seen: HashSet<[u32; 3]> = HashSet::new();
    let (mut collapsed, mut slivers, mut duplicate) = (0, 0, 0);
    for f in faces {
        if f[0] == f[1] || f[1] == f[2] || f[0] == f[2] {
            collapsed += 1; // welding fused two corners → no triangle here
            continue;
        }
        let mut sorted = *f;
        sorted.sort_unstable();
        if !seen.insert(sorted) {
            duplicate += 1;
            continue;
        }
        if is_sliver(f, positions) {
            slivers += 1; // counted, but kept so it keeps the surface connected
        }
        kept.push(*f);
    }
    Classified { kept, collapsed, slivers, duplicate }
}

/// A real triangle (3 distinct corners) is a sliver when it's near-collinear: area tiny relative to
/// its longest edge. Scale-invariant and vertex-order-independent — see [`SLIVER_REL`].
fn is_sliver(f: &[u32; 3], pos: &[Vec3]) -> bool {
    let a = pos[f[0] as usize];
    let b = pos[f[1] as usize];
    let c = pos[f[2] as usize];
    let max_edge2 = (b - a)
        .length_squared()
        .max((c - b).length_squared())
        .max((a - c).length_squared());
    if max_edge2 <= 0.0 {
        return true;
    }
    // `cross.length()` == 2·area; compare against SLIVER_REL · longest_edge².
    (b - a).cross(c - a).length() < SLIVER_REL * max_edge2
}

#[inline]
fn undirected(a: u32, b: u32) -> (u32, u32) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

/// Map each undirected edge to the faces incident on it.
fn edge_faces(faces: &[[u32; 3]]) -> HashMap<(u32, u32), Vec<usize>> {
    let mut m: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
    for (fi, f) in faces.iter().enumerate() {
        for k in 0..3 {
            let (a, b) = (f[k], f[(k + 1) % 3]);
            if a == b {
                continue;
            }
            m.entry(undirected(a, b)).or_default().push(fi);
        }
    }
    m
}

/// `Some(true)` if face `f` traverses the directed edge `p→q`, `Some(false)` for `q→p`.
fn dir_of(f: &[u32; 3], p: u32, q: u32) -> Option<bool> {
    for k in 0..3 {
        let (a, b) = (f[k], f[(k + 1) % 3]);
        if a == p && b == q {
            return Some(true);
        }
        if a == q && b == p {
            return Some(false);
        }
    }
    None
}

fn winding_inconsistent(faces: &[[u32; 3]], edges: &HashMap<(u32, u32), Vec<usize>>) -> bool {
    for ((p, q), fs) in edges {
        if fs.len() != 2 {
            continue;
        }
        if let (Some(x), Some(y)) = (dir_of(&faces[fs[0]], *p, *q), dir_of(&faces[fs[1]], *p, *q)) {
            if x == y {
                return true; // both traverse the shared edge the same way → one is flipped
            }
        }
    }
    false
}

/// Ordered vertex loops around each hole (directed as the single incident face traverses the edge).
fn boundary_loops(faces: &[[u32; 3]], edges: &HashMap<(u32, u32), Vec<usize>>) -> Vec<Vec<u32>> {
    let mut next: HashMap<u32, Vec<u32>> = HashMap::new();
    for f in faces {
        for k in 0..3 {
            let (a, b) = (f[k], f[(k + 1) % 3]);
            if a == b {
                continue;
            }
            if edges.get(&undirected(a, b)).map(|v| v.len()) == Some(1) {
                next.entry(a).or_default().push(b);
            }
        }
    }
    let mut loops: Vec<Vec<u32>> = Vec::new();
    loop {
        let start = next
            .iter()
            .find_map(|(&k, v)| if v.is_empty() { None } else { Some(k) });
        let Some(start) = start else { break };
        let mut lp: Vec<u32> = Vec::new();
        let mut cur = start;
        let mut guard = 0usize;
        loop {
            let Some(v) = next.get_mut(&cur) else { break };
            let Some(nxt) = v.pop() else { break };
            lp.push(cur);
            cur = nxt;
            guard += 1;
            if cur == start || guard > 10_000_000 {
                break;
            }
        }
        if lp.len() >= 3 {
            loops.push(lp);
        }
    }
    loops
}

fn count_shells(n_faces: usize, edges: &HashMap<(u32, u32), Vec<usize>>) -> usize {
    let mut uf = UnionFind::new(n_faces);
    for fs in edges.values() {
        for w in fs.windows(2) {
            uf.union(w[0], w[1]);
        }
    }
    let mut roots: HashSet<usize> = HashSet::new();
    for i in 0..n_faces {
        roots.insert(uf.find(i));
    }
    roots.len()
}

/// Flood-fill winding across manifold (exactly-two-face) edges so neighbours agree; flip a neighbour
/// when it traverses a shared edge the same way as the current face. Returns the number of flips.
fn unify_consistency(faces: &mut [[u32; 3]]) -> usize {
    let edges = edge_faces(faces);
    let n = faces.len();
    let mut visited = vec![false; n];
    let mut flips = 0;
    let mut queue: VecDeque<usize> = VecDeque::new();
    for seed in 0..n {
        if visited[seed] {
            continue;
        }
        visited[seed] = true;
        queue.push_back(seed);
        while let Some(fi) = queue.pop_front() {
            let f = faces[fi];
            for k in 0..3 {
                let (a, b) = (f[k], f[(k + 1) % 3]);
                if a == b {
                    continue;
                }
                let key = undirected(a, b);
                let Some(inc) = edges.get(&key) else { continue };
                if inc.len() != 2 {
                    continue; // only propagate across clean manifold edges
                }
                for &nb in inc {
                    if nb == fi || visited[nb] {
                        continue;
                    }
                    if let (Some(x), Some(y)) =
                        (dir_of(&faces[fi], key.0, key.1), dir_of(&faces[nb], key.0, key.1))
                    {
                        if x == y {
                            faces[nb].swap(1, 2); // reverse the neighbour's winding
                            flips += 1;
                        }
                    }
                    visited[nb] = true;
                    queue.push_back(nb);
                }
            }
        }
    }
    flips
}

/// Per connected shell, flip the whole shell if its signed volume is negative (inside-out normals).
fn orient_outward(faces: &mut [[u32; 3]], positions: &[Vec3]) -> usize {
    let edges = edge_faces(faces);
    let mut uf = UnionFind::new(faces.len());
    for fs in edges.values() {
        for w in fs.windows(2) {
            uf.union(w[0], w[1]);
        }
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..faces.len() {
        let r = uf.find(i);
        groups.entry(r).or_default().push(i);
    }
    let mut flips = 0;
    for comp in groups.values() {
        let mut vol = 0.0_f64;
        for &fi in comp {
            let f = faces[fi];
            let a = positions[f[0] as usize].as_dvec3();
            let b = positions[f[1] as usize].as_dvec3();
            let c = positions[f[2] as usize].as_dvec3();
            vol += a.dot(b.cross(c));
        }
        if vol < 0.0 {
            for &fi in comp {
                faces[fi].swap(1, 2);
                flips += 1;
            }
        }
    }
    flips
}

/// Fan-triangulate each boundary loop, winding the patch opposite to the boundary so it closes the
/// surface. Returns the number of holes filled.
fn fill_holes(faces: &mut Vec<[u32; 3]>) -> usize {
    let edges = edge_faces(faces);
    let loops = boundary_loops(faces, &edges);
    let mut filled = 0;
    for lp in &loops {
        if lp.len() < 3 {
            continue;
        }
        for i in 1..lp.len() - 1 {
            faces.push([lp[0], lp[i + 1], lp[i]]);
        }
        filled += 1;
    }
    filled
}

struct UnionFind {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }

    fn find(&mut self, x: usize) -> usize {
        let mut root = x;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        let mut cur = x;
        while self.parent[cur] != root {
            let nxt = self.parent[cur];
            self.parent[cur] = root;
            cur = nxt;
        }
        root
    }

    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return;
        }
        match self.rank[ra].cmp(&self.rank[rb]) {
            std::cmp::Ordering::Less => self.parent[ra] = rb,
            std::cmp::Ordering::Greater => self.parent[rb] = ra,
            std::cmp::Ordering::Equal => {
                self.parent[rb] = ra;
                self.rank[ra] += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unit cube with consistent, outward-facing winding (12 triangles).
    fn cube() -> Mesh {
        let c = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::new(1.0, 1.0, 1.0),
            Vec3::new(0.0, 1.0, 1.0),
        ];
        let idx: [[usize; 3]; 12] = [
            [0, 3, 2], [0, 2, 1], // bottom (-Z)
            [4, 5, 6], [4, 6, 7], // top (+Z)
            [0, 1, 5], [0, 5, 4], // front (-Y)
            [2, 3, 7], [2, 7, 6], // back (+Y)
            [0, 4, 7], [0, 7, 3], // left (-X)
            [1, 2, 6], [1, 6, 5], // right (+X)
        ];
        Mesh::new(idx.iter().map(|t| Triangle::new(c[t[0]], c[t[1]], c[t[2]])).collect())
    }

    #[test]
    fn clean_cube_is_healthy() {
        let h = analyze(&cube());
        assert!(h.is_clean(), "cube should be clean: {h:?}");
        assert!(h.watertight());
        assert_eq!(h.boundary_edges, 0);
        assert_eq!(h.non_manifold_edges, 0);
        assert_eq!(h.holes, 0);
        assert_eq!(h.shells, 1);
        assert!(!h.inconsistent_winding);
    }

    #[test]
    fn holed_cube_detected_and_repaired() {
        // Drop the two right-face triangles → a square hole.
        let holed = Mesh::new(cube().triangles[..10].to_vec());
        let h = analyze(&holed);
        assert!(!h.watertight());
        assert_eq!(h.holes, 1, "one hole expected: {h:?}");
        assert!(h.boundary_edges >= 4);

        let (fixed, report) = repair(&holed);
        assert_eq!(report.filled_holes, 1);
        assert!(report.after.is_clean(), "repaired mesh should be clean: {:?}", report.after);
        assert!(analyze(&fixed).watertight());
    }

    #[test]
    fn non_manifold_edge_detected() {
        // A fin: a third triangle sharing the cube's edge {corner1, corner2}.
        let mut tris = cube().triangles;
        tris.push(Triangle::new(
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(2.0, 0.5, 0.5),
        ));
        let h = analyze(&Mesh::new(tris));
        assert!(h.non_manifold_edges > 0, "fin should be non-manifold: {h:?}");
        assert!(!h.is_clean());
    }

    #[test]
    fn collapsed_face_detected_and_removed() {
        // A face whose two corners coincide (welds to a line) is not a triangle → excluded + removed.
        let mut tris = cube().triangles;
        tris.push(Triangle::new(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0), // coincides with the 2nd corner
        ));
        let mesh = Mesh::new(tris);
        assert_eq!(analyze(&mesh).degenerate_tris, 1);

        let (_, report) = repair(&mesh);
        assert_eq!(report.removed_degenerate, 1);
        assert!(report.after.is_clean(), "{:?}", report.after);
    }

    #[test]
    fn duplicate_face_detected_and_removed() {
        let mut tris = cube().triangles;
        tris.push(tris[0]); // exact duplicate
        let mesh = Mesh::new(tris);
        assert_eq!(analyze(&mesh).duplicate_tris, 1);

        let (_, report) = repair(&mesh);
        assert_eq!(report.removed_duplicate, 1);
        assert!(report.after.is_clean(), "{:?}", report.after);
    }

    #[test]
    fn flipped_face_detected_and_fixed() {
        let mut tris = cube().triangles;
        let t = tris[0];
        tris[0] = Triangle::new(t.vertices[0], t.vertices[2], t.vertices[1]); // reverse winding
        let mesh = Mesh::new(tris);
        assert!(analyze(&mesh).inconsistent_winding);

        let (fixed, report) = repair(&mesh);
        assert!(report.flipped_faces >= 1);
        assert!(!analyze(&fixed).inconsistent_winding, "winding should be unified");
        assert!(report.after.is_clean(), "{:?}", report.after);
    }

    #[test]
    fn small_well_shaped_triangle_is_not_a_sliver() {
        // The regression that caused the over-flagging: a small but well-proportioned triangle (the
        // kind a detailed mesh is full of). The aspect-ratio test must pass it regardless of where it
        // sits — the old absolute-area test flagged every one on a large model.
        let pos = [
            Vec3::new(50.0, 50.0, 50.0),
            Vec3::new(50.1, 50.0, 50.0),
            Vec3::new(50.0, 50.1, 50.0),
        ];
        assert!(!is_sliver(&[0, 1, 2], &pos), "0.1mm right triangle is valid");
        // A genuine sliver (1e-7 mm tall over a 1 mm base) must still be caught.
        let sliver = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.5, 1e-7, 0.0),
        ];
        assert!(is_sliver(&[0, 1, 2], &sliver), "extreme sliver is degenerate");
    }

    #[test]
    fn duplicate_face_does_not_flag() {
        // A watertight cube carrying a duplicate face is still "clean" for slicing — reported, but it
        // must not raise the warning/repair flag (we don't flag every model).
        let mut tris = cube().triangles;
        tris.push(tris[0]); // duplicate
        let h = analyze(&Mesh::new(tris));
        assert!(h.watertight(), "{h:?}");
        assert_eq!(h.non_manifold_edges, 0, "a duplicate must not read as non-manifold: {h:?}");
        assert!(h.is_clean(), "a duplicate alone shouldn't flag: {h:?}");
        assert_eq!(h.duplicate_tris, 1);
    }

    #[test]
    fn slivers_in_a_watertight_mesh_dont_make_holes() {
        // THE key regression behind "filled 10 holes, 10 remaining": a watertight tetrahedron with one
        // genuine sliver face. Slivers must stay in the adjacency graph — dropping them would orphan
        // their neighbours' edges into phantom holes. So: still watertight, zero holes, not flagged,
        // and the sliver is merely *reported*.
        let v = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.5, 1e-7, 1e-7), // hugs the v0–v1 edge → face (v0,v1,v3) is a sliver
        ];
        let idx: [[usize; 3]; 4] = [[0, 1, 3], [0, 3, 2], [0, 2, 1], [1, 2, 3]];
        let tetra = Mesh::new(idx.iter().map(|t| Triangle::new(v[t[0]], v[t[1]], v[t[2]])).collect());
        let h = analyze(&tetra);
        assert_eq!(h.shells, 1, "{h:?}");
        assert!(h.watertight(), "{h:?}");
        assert_eq!(h.holes, 0, "a sliver must not manufacture a hole: {h:?}");
        assert_eq!(h.non_manifold_edges, 0, "{h:?}");
        assert!(h.is_clean(), "a watertight mesh with a sliver shouldn't flag: {h:?}");
        assert_eq!(h.degenerate_tris, 1, "the sliver is still reported: {h:?}");
    }
}
