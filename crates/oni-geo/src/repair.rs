// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mesh health analysis and repair for printability.
//!
//! STL meshes are triangle soup with no shared vertices ([`Mesh`] is a bare `Vec<Triangle>`), so we
//! can't read topology directly. Both [`analyze`] and [`repair`] first **weld** coincident vertices
//! onto an epsilon grid to recover shared vertices, then build an **edge → face adjacency** map. From
//! that we detect holes (boundary edges), non-manifold edges, degenerate/duplicate faces, connected
//! shells, and winding inconsistency ([`analyze_with_defects`] additionally returns the defect edges
//! as renderable segments). [`repair`] welds, drops degenerate/duplicate faces, peels non-manifold
//! fins/membranes, drops debris shells, unifies winding so normals are consistent and outward, and
//! ear-clip-triangulates holes closed.
//!
//! Caveat: hole patches are flat-ish (ear-clipped in the rim's best-fit plane, centroid-fanned when
//! that fails) — watertight, but a large curved hole gets a geometrically crude lid; complex cases
//! may want manual cleanup. Self-intersecting-but-manifold geometry is out of scope entirely.

use crate::mesh::{Aabb, Mesh, Triangle};
use glam::{Vec2, Vec3};
use rustc_hash::FxHashMap;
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
    /// Two neighbors disagree on the direction of a shared edge (a flipped face).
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
            parts.push(format!(
                "{} boundary edge{}",
                self.boundary_edges,
                plural(self.boundary_edges)
            ));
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

/// Defect locations from [`analyze_with_defects`], as line segments in the mesh's own (local)
/// coordinates — the app draws them over the model so the user can see *where* it is broken, not
/// just that it is. Segments are lifted a hair along the average incident-face normal so overlay
/// lines don't z-fight the surface they lie on.
#[derive(Debug, Clone, Default)]
pub struct DefectEdges {
    /// Open boundary (hole rim) edges.
    pub boundary: Vec<[Vec3; 2]>,
    /// Edges shared by more than two faces.
    pub non_manifold: Vec<[Vec3; 2]>,
}

impl DefectEdges {
    pub fn is_empty(&self) -> bool {
        self.boundary.is_empty() && self.non_manifold.is_empty()
    }
}

/// What [`repair`] changed, plus the before/after [`MeshHealth`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepairReport {
    pub before: MeshHealth,
    pub after: MeshHealth,
    pub welded_vertices: usize,
    pub removed_degenerate: usize,
    pub removed_duplicate: usize,
    /// Faces peeled because they formed non-manifold fins / internal membranes.
    pub removed_nonmanifold: usize,
    /// Disconnected debris shells dropped (tiny relative to the dominant shell).
    pub removed_shells: usize,
    pub flipped_faces: usize,
    pub filled_holes: usize,
}

impl RepairReport {
    /// One-line human summary for the status bar. Welding is internal bookkeeping and intentionally
    /// not reported as a "fix".
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.filled_holes > 0 {
            parts.push(format!(
                "filled {} hole{}",
                self.filled_holes,
                plural(self.filled_holes)
            ));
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
        if self.removed_nonmanifold > 0 {
            parts.push(format!(
                "removed {} non-manifold face{}",
                self.removed_nonmanifold,
                plural(self.removed_nonmanifold)
            ));
        }
        if self.removed_shells > 0 {
            parts.push(format!(
                "removed {} debris shell{}",
                self.removed_shells,
                plural(self.removed_shells)
            ));
        }
        if self.flipped_faces > 0 {
            parts.push(format!(
                "fixed {} flipped face{}",
                self.flipped_faces,
                plural(self.flipped_faces)
            ));
        }
        if parts.is_empty() {
            return if self.after.is_clean() {
                "Mesh already clean — nothing to repair.".to_string()
            } else {
                format!(
                    "No automatic fix available — {} remaining.",
                    self.after.summary()
                )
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
    analyze_with_defects(mesh).0
}

/// [`analyze`], plus the location of every defect (hole-rim and non-manifold edges) as line
/// segments for the viewport overlay. One weld/adjacency pass serves both outputs.
pub fn analyze_with_defects(mesh: &Mesh) -> (MeshHealth, DefectEdges) {
    let mut h = MeshHealth {
        triangles: mesh.triangles.len(),
        ..Default::default()
    };
    let mut d = DefectEdges::default();
    if mesh.triangles.is_empty() {
        return (h, d);
    }
    let (positions, faces, _) = weld(mesh, weld_tol(mesh));
    let c = classify_faces(&faces, &positions);
    h.degenerate_tris = c.collapsed + c.slivers;
    h.duplicate_tris = c.duplicate;
    let good = c.kept;
    if good.is_empty() {
        return (h, d);
    }
    // Overlay lift: enough that the segment wins the depth test over the faces it lies on, small
    // enough to still read as "on" the edge (max_dim · 1e-3, i.e. 0.1 mm on a 100 mm model).
    let lift = weld_tol(mesh) * 100.0;
    // One pass over the edges for every count. Defects come out in edge order (lowest vertex
    // first), the same every run.
    let mut rim = vec![false; good.len() * 3];
    let mut shells = UnionFind::new(good.len());
    EdgeTable::new(&good, positions.len()).for_each(|p, q, sides| {
        let fs = || sides.iter().map(|&s| s as usize / 3).collect::<Vec<_>>();
        match sides.len() {
            1 => {
                h.boundary_edges += 1;
                rim[sides[0] as usize] = true;
                d.boundary
                    .push(defect_segment(p, q, &fs(), &good, &positions, lift));
            }
            2 => h.inconsistent_winding |= winding_clash(&good, p, q, sides),
            _ => {
                h.non_manifold_edges += 1;
                d.non_manifold
                    .push(defect_segment(p, q, &fs(), &good, &positions, lift));
            }
        }
        for w in sides.windows(2) {
            shells.union(w[0] as usize / 3, w[1] as usize / 3);
        }
    });
    h.holes = walk_rims(rim_successors(&good, |fi, k| rim[fi * 3 + k])).len();
    h.shells = (0..good.len()).filter(|&i| shells.find(i) == i).count();
    // The slicer picks its fill rule from this same answer; hand it over while it is free.
    mesh.seed_consistently_wound(!h.inconsistent_winding);
    (h, d)
}

/// Whether no two neighboring faces of `mesh` disagree about which side is outside. The same
/// test as [`MeshHealth::inconsistent_winding`], without the rest of the analysis; reached through
/// the cached [`Mesh::is_consistently_wound`].
pub(crate) fn consistently_wound(mesh: &Mesh) -> bool {
    if mesh.triangles.is_empty() {
        return true;
    }
    let (positions, faces, _) = weld(mesh, weld_tol(mesh));
    let good = classify_faces(&faces, &positions).kept;
    let mut clash = false;
    EdgeTable::new(&good, positions.len()).for_each(|p, q, sides| {
        clash = clash || (sides.len() == 2 && winding_clash(&good, p, q, sides));
    });
    !clash
}

/// A mesh's undirected edges with the faces on them, for the analysis: built by counting and
/// sorting rather than in a hash map with a list per edge, which on millions of edges spent its
/// time on cache misses and small allocations.
struct EdgeTable {
    /// Per vertex `a`, where its edges `(a, b)` with `a < b` start in `sides`.
    start: Vec<u32>,
    /// `(b, side)` sorted by `b`, then by face; `side` is `face * 3 + k` for the face's edge from
    /// corner `k` to corner `k + 1`.
    sides: Vec<(u32, u32)>,
}

impl EdgeTable {
    /// `faces` must have three distinct corners each, all below `vertices`.
    fn new(faces: &[[u32; 3]], vertices: usize) -> Self {
        assert!(faces.len() < (u32::MAX / 3) as usize, "too many faces");
        let mut start = vec![0u32; vertices + 1];
        for f in faces {
            for k in 0..3 {
                start[f[k].min(f[(k + 1) % 3]) as usize + 1] += 1;
            }
        }
        for i in 0..vertices {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut sides = vec![(0u32, 0u32); faces.len() * 3];
        for (fi, f) in faces.iter().enumerate() {
            for k in 0..3 {
                let (a, b) = undirected(f[k], f[(k + 1) % 3]);
                sides[fill[a as usize] as usize] = (b, (fi * 3 + k) as u32);
                fill[a as usize] += 1;
            }
        }
        // Filled in face order; a stable sort by `b` keeps each edge's faces in that order.
        for a in 0..vertices {
            sides[start[a] as usize..start[a + 1] as usize].sort_by_key(|s| s.0);
        }
        Self { start, sides }
    }

    /// Every edge `(p, q)`, `p < q`, in that order, with its sides (in face order).
    fn for_each(&self, mut f: impl FnMut(u32, u32, &[u32])) {
        let mut sides: Vec<u32> = Vec::new();
        for p in 0..self.start.len() - 1 {
            let run = &self.sides[self.start[p] as usize..self.start[p + 1] as usize];
            let mut i = 0;
            while i < run.len() {
                let q = run[i].0;
                sides.clear();
                while i < run.len() && run[i].0 == q {
                    sides.push(run[i].1);
                    i += 1;
                }
                f(p as u32, q, &sides);
            }
        }
    }
}

/// Whether the two faces on a manifold edge traverse it the same way (one of them is flipped).
fn winding_clash(faces: &[[u32; 3]], p: u32, q: u32, sides: &[u32]) -> bool {
    let (a, b) = (sides[0] as usize / 3, sides[1] as usize / 3);
    matches!(
        (dir_of(&faces[a], p, q), dir_of(&faces[b], p, q)),
        (Some(x), Some(y)) if x == y
    )
}

/// Where a mesh's winding number cannot be trusted, for the slicer: see [`Mesh::winding_faults`].
///
/// A flipped face only breaks the winding count on a cross-section that passes through it, so the
/// answer is **per shell and per height**, not per mesh: the slicer fills a shell by parity only on
/// the layers that cross one of its `suspect` faces, and by winding number everywhere else. Deciding
/// for the whole mesh let a fold a few faces wide on a cone, 6 mm up, turn raised lettering on
/// the base below into sealed hollow pockets (overlapping shells cancel under parity).
///
/// Indices are into `Mesh::triangles`, so the answer holds in any placement; heights are the
/// slicer's to work out, in world space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindingFaults {
    /// Shell (faces connected through welded vertices) of every triangle, numbered from 0.
    pub shell: Vec<u32>,
    /// Triangles whose orientation disagrees with their shell: every face outside the largest
    /// consistent patch of its shell (patches meet where neighbors traverse their shared edge the
    /// same way), and both faces of such an edge inside one patch, where it loops back onto
    /// itself flipped. A layer crossing none of these sees one consistent orientation per
    /// shell, so its winding number is sound even if that orientation is inside out.
    pub suspect: Vec<u32>,
    /// Fill the whole mesh by parity at every height. Set when a cleanly wound shell faces the
    /// other way from the largest shell: a modeled cavity, whose body is unknown once some
    /// shell's winding is not trusted. Filled by winding number on its own it would print solid.
    pub everywhere: bool,
}

pub(crate) fn winding_faults(mesh: &Mesh) -> Option<WindingFaults> {
    if mesh.triangles.is_empty() {
        return None;
    }
    let (positions, faces, _) = weld(mesh, weld_tol(mesh));
    fn find(p: &mut [u32], mut a: u32) -> u32 {
        while p[a as usize] != a {
            p[a as usize] = p[p[a as usize] as usize];
            a = p[a as usize];
        }
        a
    }
    // The faces `consistently_wound` judges (no collapsed or repeated ones), keeping their index.
    let mut seen: HashSet<[u32; 3]> = HashSet::new();
    let mut kept: Vec<usize> = Vec::with_capacity(faces.len());
    for (i, f) in faces.iter().enumerate() {
        if f[0] == f[1] || f[1] == f[2] || f[0] == f[2] {
            continue;
        }
        let mut sorted = *f;
        sorted.sort_unstable();
        if seen.insert(sorted) {
            kept.push(i);
        }
    }
    let good: Vec<[u32; 3]> = kept.iter().map(|&i| faces[i]).collect();
    // Orientation patches: faces joined across manifold edges they traverse in opposite directions.
    let mut patch: Vec<u32> = (0..faces.len() as u32).collect();
    let mut clashes: Vec<(usize, usize)> = Vec::new();
    for ((p, q), fs) in edge_faces(&good) {
        if fs.len() != 2 {
            continue;
        }
        let (a, b) = (kept[fs[0]], kept[fs[1]]);
        if let (Some(x), Some(y)) = (dir_of(&faces[a], p, q), dir_of(&faces[b], p, q)) {
            if x == y {
                clashes.push((a, b));
            } else {
                let (ra, rb) = (find(&mut patch, a as u32), find(&mut patch, b as u32));
                patch[rb as usize] = ra;
            }
        }
    }
    if clashes.is_empty() {
        return None;
    }
    // A clash inside one patch (it loops back onto itself flipped) cannot say which face is wrong.
    let mut suspect: HashSet<usize> = HashSet::new();
    for (a, b) in clashes {
        if find(&mut patch, a as u32) == find(&mut patch, b as u32) {
            suspect.extend([a, b]);
        }
    }
    // Shells: union-find over welded vertex ids.
    let mut parent: Vec<u32> = (0..positions.len() as u32).collect();
    for f in &faces {
        for k in 1..3 {
            let (a, b) = (find(&mut parent, f[0]), find(&mut parent, f[k]));
            parent[b as usize] = a;
        }
    }
    let mut number: HashMap<u32, u32> = HashMap::new();
    let shell: Vec<u32> = faces
        .iter()
        .map(|f| {
            let r = find(&mut parent, f[0]);
            let n = number.len() as u32;
            *number.entry(r).or_insert(n)
        })
        .collect();
    let shells = number.len();
    // The largest patch of each shell sets its orientation; faces of every other patch are suspect.
    // Of two equally large ones it is the one with the first face in the mesh: which root stands
    // for a patch depends on hash order, and the slice must not.
    let mut patch_size: HashMap<u32, usize> = HashMap::new();
    for &i in &kept {
        *patch_size.entry(find(&mut patch, i as u32)).or_default() += 1;
    }
    let mut largest: Vec<(usize, u32)> = vec![(0, u32::MAX); shells];
    for &i in &kept {
        let root = find(&mut patch, i as u32);
        let (s, size) = (shell[i] as usize, patch_size[&root]);
        if size > largest[s].0 {
            largest[s] = (size, root);
        }
    }
    for &i in &kept {
        if find(&mut patch, i as u32) != largest[shell[i] as usize].1 {
            suspect.insert(i);
        }
    }
    let mut broken = vec![false; shells];
    for &i in &suspect {
        broken[shell[i] as usize] = true;
    }
    let mut volume = vec![0f64; shells];
    for (t, &s) in mesh.triangles.iter().zip(&shell) {
        let [a, b, c] = t.vertices.map(|v| v.as_dvec3());
        volume[s as usize] += a.dot(b.cross(c)) / 6.0;
    }
    // "Facing the other way" is relative to the largest shell, so a mirrored placement (every
    // sign flipped) or a mesh exported inside out reads the same. A tolerance, so flat debris
    // (volume ~0 either sign) does not count as a cavity.
    let outward = volume
        .iter()
        .copied()
        .max_by(|a, b| a.abs().total_cmp(&b.abs()))
        .unwrap_or(1.0)
        .signum();
    let everywhere = (0..shells).any(|s| !broken[s] && volume[s] * outward < -1e-6);
    let mut suspect: Vec<u32> = suspect.into_iter().map(|i| i as u32).collect();
    suspect.sort_unstable();
    Some(WindingFaults {
        shell,
        suspect,
        everywhere,
    })
}

/// The edge `p→q` as an overlay segment, lifted off the surface along the (normalized) average of
/// its incident faces' normals. On flat spots the average is a true surface normal; where incident
/// normals cancel (e.g. a fin meeting a wall) the offset shrinks toward zero, which is harmless.
fn defect_segment(
    p: u32,
    q: u32,
    fs: &[usize],
    faces: &[[u32; 3]],
    positions: &[Vec3],
    lift: f32,
) -> [Vec3; 2] {
    let mut nrm = Vec3::ZERO;
    for &fi in fs {
        let f = faces[fi];
        let (a, b, c) = (
            positions[f[0] as usize],
            positions[f[1] as usize],
            positions[f[2] as usize],
        );
        nrm += (b - a).cross(c - a).normalize_or_zero();
    }
    let off = nrm.normalize_or_zero() * lift;
    [positions[p as usize] + off, positions[q as usize] + off]
}

/// Produce a repaired copy of `mesh` (weld → drop degenerate/duplicate → peel non-manifold
/// fins/membranes → drop debris shells → unify winding outward → fill holes), plus a report of
/// what changed.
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
    let (mut positions, faces, welded_vertices) = weld(mesh, weld_tol(mesh));
    let c = classify_faces(&faces, &positions);
    // Slivers stay (they're connective tissue, never holes); only collapsed + duplicate faces go.
    let (mut good, removed_degenerate, removed_duplicate) = (c.kept, c.collapsed, c.duplicate);

    let mut removed_nonmanifold = 0;
    let mut removed_shells = 0;
    let mut flipped_faces = 0;
    let mut filled_holes = 0;
    if !good.is_empty() {
        removed_nonmanifold = peel_nonmanifold(&mut good, &positions);
        // Debris goes before hole filling so a junk shell's holes never get lids.
        removed_shells = remove_noise_shells(&mut good, &positions);
    }
    if !good.is_empty() {
        flipped_faces += unify_consistency(&mut good); // orient existing faces consistently
        filled_holes = fill_holes(&mut good, &mut positions); // triangulate boundary loops closed
        flipped_faces += unify_consistency(&mut good); // re-orient so patches match their neighbors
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
            removed_nonmanifold,
            removed_shells,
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
/// A disconnected shell counts as removable **debris** when its bounding-box diagonal is below this
/// fraction of the largest shell's diagonal. Deliberately conservative: legitimate multi-part meshes
/// have shells of comparable size, while sculpt/boolean debris is orders of magnitude smaller (≤1 mm
/// on a 100 mm model). Never fires on a single-shell mesh.
const NOISE_SHELL_REL: f32 = 0.01;
/// Largest hole rim (vertices) ear clipping is attempted on. Ear clipping as written is O(n³) per
/// rim, which is instant for the holes a modeling slip leaves but would hang on the open bottom of
/// a raw scan (tens of thousands of rim vertices). Past this, the centroid fan closes it in O(n).
const EAR_CLIP_MAX_RIM: usize = 2048;

/// Weld tolerance for this mesh (absolute mm), from [`WELD_REL`].
fn weld_tol(mesh: &Mesh) -> f32 {
    let max_dim = mesh
        .aabb()
        .map(|b| b.size().max_element())
        .unwrap_or(1.0)
        .max(1e-6);
    (max_dim * WELD_REL).max(1e-7)
}

/// Weld coincident vertices using a spatial hash with a **3×3×3 neighbor search**, so two copies of
/// the same point that fall either side of a cell boundary still merge (plain grid-snapping misses
/// those, which is the classic source of phantom boundary edges). Returns deduplicated positions,
/// faces as canonical id triples (vertex order preserved), and how many duplicate corners merged away.
///
/// The rule: corner by corner, in order, each corner takes the **first** earlier vertex within
/// tolerance, cells scanned home cell first and then the 26 neighbors in a fixed order, each cell
/// in insertion order; if there is none it becomes a new vertex.
///
/// Followed literally, that is a hash lookup per corner and 27 for each new vertex, and on a
/// sculpt whose triangles are not stored near their neighbors nearly every lookup is a cache
/// miss (7 s for 3 million triangles). Most points, though, have no other point within tolerance at
/// all: the rule makes such a point's first copy a new vertex and joins every later copy to it, and
/// no other corner can ever join it. Those points are found up front by a sorted sweep with no
/// hashing ([`lonely_points`]) and take that answer directly; only the others go through the grid,
/// in the same order as before. The result is the same, vertex for vertex.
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
    let (points, point_of) = mesh.indexed();
    let lonely = lonely_points(&points, &cell, tol2);
    // Per distinct point that is lonely: its vertex id once its first copy has been seen.
    let mut id_of = vec![u32::MAX; points.len()];
    let mut grid = Grid {
        cells: FxHashMap::default(),
        next: Vec::new(),
    };
    let mut positions: Vec<Vec3> = Vec::with_capacity(points.len());
    let mut faces: Vec<[u32; 3]> = Vec::with_capacity(mesh.triangles.len());
    for (ti, t) in mesh.triangles.iter().enumerate() {
        let mut ids = [0u32; 3];
        for (i, &v) in t.vertices.iter().enumerate() {
            let p = point_of[ti * 3 + i] as usize;
            if lonely[p] {
                if id_of[p] == u32::MAX {
                    id_of[p] = positions.len() as u32;
                    positions.push(v);
                    // Not in the grid: no other corner could ever join it there.
                    grid.next.push(Grid::NONE);
                }
                ids[i] = id_of[p];
                continue;
            }
            let c = cell(v);
            // Fast path: the home cell (where bit-identical copies land); then the 26 neighbors.
            let mut id = grid.nearest(&positions, v, &[c], tol2);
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
                id = grid.nearest(&positions, v, &neigh, tol2);
            }
            let id = id.unwrap_or_else(|| {
                let new = positions.len() as u32;
                positions.push(v);
                grid.push(c, new);
                new
            });
            ids[i] = id;
        }
        faces.push(ids);
    }
    let merged = mesh.triangles.len() * 3 - positions.len();
    (positions, faces, merged)
}

/// Per point, whether no other point passes the weld's test against it (within `√tol2`, looked for
/// in the 27 cells around it, exactly as [`Grid::nearest`] would). Points are swept in cell order;
/// for each of the nine rows of cells around a point a cursor only ever moves forward, so the whole
/// sweep reads memory in order. A point that is not finite, or so far out that its cell cannot be
/// stepped from, is never lonely: the grid handles it as it always did.
fn lonely_points(points: &[Vec3], cell: &impl Fn(Vec3) -> [i64; 3], tol2: f32) -> Vec<bool> {
    const FAR: i64 = 1 << 62;
    // Keyed (z, y, x) so a row of cells along x is contiguous.
    let mut order: Vec<([i64; 3], u32)> = points
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let [x, y, z] = cell(v);
            ([z, y, x], i as u32)
        })
        .collect();
    order.sort_unstable();
    let mut lonely = vec![false; points.len()];
    let mut cursors = [0usize; 9];
    for &([z, y, x], i) in &order {
        let v = points[i as usize];
        if !v.is_finite() || [x, y, z].iter().any(|c| c.abs() >= FAR) {
            continue;
        }
        let mut alone = true;
        'rows: for (r, cursor) in cursors.iter_mut().enumerate() {
            let (dz, dy) = (r as i64 / 3 - 1, r as i64 % 3 - 1);
            let (from, to) = ([z + dz, y + dy, x - 1], [z + dz, y + dy, x + 1]);
            while *cursor < order.len() && order[*cursor].0 < from {
                *cursor += 1;
            }
            for &(key, j) in &order[*cursor..] {
                if key > to {
                    break;
                }
                if j != i && (points[j as usize] - v).length_squared() <= tol2 {
                    alone = false;
                    break 'rows;
                }
            }
        }
        lonely[i as usize] = alone;
    }
    lonely
}

/// The weld's spatial hash: per cell the first and last vertex id, and per vertex the next id in
/// its cell (`NONE` at the end). A chain per cell rather than a `Vec`: the same order without a
/// small allocation per cell.
struct Grid {
    cells: FxHashMap<[i64; 3], (u32, u32)>,
    next: Vec<u32>,
}

impl Grid {
    const NONE: u32 = u32::MAX;

    /// Append vertex `id` (the newest) to `cell`'s chain.
    fn push(&mut self, cell: [i64; 3], id: u32) {
        debug_assert_eq!(id as usize, self.next.len());
        self.next.push(Self::NONE);
        match self.cells.entry(cell) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                let (first, last) = *e.get();
                self.next[last as usize] = id;
                e.insert((first, id));
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert((id, id));
            }
        }
    }

    /// Find an existing welded vertex within `√tol2` of `v`, scanning `cells` in order.
    fn nearest(&self, positions: &[Vec3], v: Vec3, cells: &[[i64; 3]], tol2: f32) -> Option<u32> {
        for key in cells {
            if let Some(&(first, _)) = self.cells.get(key) {
                let mut id = first;
                while id != Self::NONE {
                    if (positions[id as usize] - v).length_squared() <= tol2 {
                        return Some(id);
                    }
                    id = self.next[id as usize];
                }
            }
        }
        None
    }
}

/// Outcome of classifying a mesh's welded faces.
struct Classified {
    /// Faces that participate in topology (adjacency / output): every real triangle **including
    /// slivers**. Slivers are thin but still connect their neighbors, so dropping them would punch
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
    let repeat = repeated_faces(faces);
    let mut kept = Vec::with_capacity(faces.len());
    let (mut collapsed, mut slivers, mut duplicate) = (0, 0, 0);
    for (i, f) in faces.iter().enumerate() {
        if f[0] == f[1] || f[1] == f[2] || f[0] == f[2] {
            collapsed += 1; // welding fused two corners → no triangle here
            continue;
        }
        if repeat[i] {
            duplicate += 1;
            continue;
        }
        if is_sliver(f, positions) {
            slivers += 1; // counted, but kept so it keeps the surface connected
        }
        kept.push(*f);
    }
    Classified {
        kept,
        collapsed,
        slivers,
        duplicate,
    }
}

/// Per face, whether an earlier face that is not collapsed has the same corners (in any order).
/// Found by sorting rather than with a set of seen faces: on millions of faces each set lookup
/// was a cache miss.
fn repeated_faces(faces: &[[u32; 3]]) -> Vec<bool> {
    let mut order: Vec<([u32; 3], u32)> = faces
        .iter()
        .enumerate()
        .filter(|(_, f)| f[0] != f[1] && f[1] != f[2] && f[0] != f[2])
        .map(|(i, f)| {
            let mut sorted = *f;
            sorted.sort_unstable();
            (sorted, i as u32)
        })
        .collect();
    // Equal corners sort together, earliest face first; every later one repeats it.
    order.sort_unstable();
    let mut repeat = vec![false; faces.len()];
    for w in order.windows(2) {
        if w[0].0 == w[1].0 {
            repeat[w[1].1 as usize] = true;
        }
    }
    repeat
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

/// Ordered vertex loops around each hole (directed as the single incident face traverses the edge).
fn boundary_loops(faces: &[[u32; 3]], edges: &HashMap<(u32, u32), Vec<usize>>) -> Vec<Vec<u32>> {
    walk_rims(rim_successors(faces, |fi, k| {
        let (a, b) = (faces[fi][k], faces[fi][(k + 1) % 3]);
        edges.get(&undirected(a, b)).map(|v| v.len()) == Some(1)
    }))
}

/// Per rim vertex, the vertices its rim edges lead to: the edge from corner `k` to `k + 1` of
/// face `fi` counts when `on_rim(fi, k)`, faces and corners taken in order.
fn rim_successors(
    faces: &[[u32; 3]],
    on_rim: impl Fn(usize, usize) -> bool,
) -> HashMap<u32, Vec<u32>> {
    let mut next: HashMap<u32, Vec<u32>> = HashMap::new();
    for (fi, f) in faces.iter().enumerate() {
        for k in 0..3 {
            let (a, b) = (f[k], f[(k + 1) % 3]);
            if a == b {
                continue;
            }
            if on_rim(fi, k) {
                next.entry(a).or_default().push(b);
            }
        }
    }
    next
}

/// The loops around the holes, from [`rim_successors`].
fn walk_rims(mut next: HashMap<u32, Vec<u32>>) -> Vec<Vec<u32>> {
    // Walk from each rim vertex in id order: deterministic (a HashMap's iteration order is random
    // per process, which made repair output differ run to run) and a single pass over the starts,
    // where re-scanning the whole map for the next unvisited edge cost O(loops × rim vertices).
    let mut starts: Vec<u32> = next.keys().copied().collect();
    starts.sort_unstable();
    let mut loops: Vec<Vec<u32>> = Vec::new();
    for start in starts {
        while next.get(&start).is_some_and(|v| !v.is_empty()) {
            let mut lp: Vec<u32> = Vec::new();
            let mut cur = start;
            let mut guard = 0usize;
            while let Some(v) = next.get_mut(&cur) {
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
    }
    loops
}

/// Flood-fill winding across manifold (exactly-two-face) edges so neighbors agree; flip a neighbor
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
                    if let (Some(x), Some(y)) = (
                        dir_of(&faces[fi], key.0, key.1),
                        dir_of(&faces[nb], key.0, key.1),
                    ) {
                        if x == y {
                            faces[nb].swap(1, 2); // reverse the neighbor's winding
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

/// Remove non-manifold junk surfaces — fins (open flaps hanging off an edge) and internal
/// membranes (the doubled interior wall a CSG union leaves behind) — so [`repair`] can actually
/// *fix* non-manifold meshes instead of only reporting them.
///
/// Faces are grouped into patches by flood-fill across manifold (exactly-two-face) edges. At each
/// non-manifold edge, only patches that **terminate** there (contribute exactly one face) are
/// removal candidates — a surface passing through with two faces (the hull under a fin) is never
/// touched. Enough of the smallest-area candidates are dropped to bring the edge down to two
/// incident faces, so the dominant surfaces always survive. Two closed shells kissing at an edge
/// have no terminating patches → honestly left unfixed (deleting either would eat real geometry).
/// Iterates to a fixed point (a removal can expose the next layer of junk). Returns the number of
/// faces removed.
fn peel_nonmanifold(faces: &mut Vec<[u32; 3]>, positions: &[Vec3]) -> usize {
    let mut removed_total = 0;
    for _ in 0..8 {
        let edges = edge_faces(faces);
        if !edges.values().any(|fs| fs.len() > 2) {
            break;
        }
        let mut uf = UnionFind::new(faces.len());
        for fs in edges.values() {
            if fs.len() == 2 {
                uf.union(fs[0], fs[1]);
            }
        }
        // Each patch goes by its first face, not by the root the hash order happened to leave.
        let mut first: HashMap<usize, usize> = HashMap::new();
        let roots: Vec<usize> = (0..faces.len())
            .map(|i| *first.entry(uf.find(i)).or_insert(i))
            .collect();
        let mut area: HashMap<usize, f64> = HashMap::new();
        for (fi, f) in faces.iter().enumerate() {
            let a = positions[f[0] as usize].as_dvec3();
            let b = positions[f[1] as usize].as_dvec3();
            let c = positions[f[2] as usize].as_dvec3();
            *area.entry(roots[fi]).or_default() += (b - a).cross(c - a).length();
        }
        let mut kill: HashSet<usize> = HashSet::new();
        for fs in edges.values().filter(|fs| fs.len() > 2) {
            let mut per: HashMap<usize, usize> = HashMap::new();
            for &fi in fs {
                *per.entry(roots[fi]).or_default() += 1;
            }
            // Patches passing through (≥2 faces here) are load-bearing surface; terminating
            // patches (exactly 1 face) are flap/membrane candidates.
            let passing: usize = per.values().filter(|&&n| n != 1).sum();
            let mut term: Vec<usize> = per
                .iter()
                .filter_map(|(&r, &n)| (n == 1).then_some(r))
                .collect();
            if term.is_empty() {
                continue; // e.g. two closed shells kissing — nothing safely removable
            }
            // Of equally large patches the earlier one in the mesh stays.
            term.sort_by(|a, b| area[b].total_cmp(&area[a]).then(a.cmp(b)));
            for &r in term.iter().skip(2usize.saturating_sub(passing)) {
                kill.insert(r);
            }
        }
        if kill.is_empty() {
            break;
        }
        let before = faces.len();
        let mut idx = 0;
        faces.retain(|_| {
            let keep = !kill.contains(&roots[idx]);
            idx += 1;
            keep
        });
        removed_total += before - faces.len();
    }
    removed_total
}

/// Drop disconnected debris shells (see [`NOISE_SHELL_REL`]). Returns the number of shells removed.
fn remove_noise_shells(faces: &mut Vec<[u32; 3]>, positions: &[Vec3]) -> usize {
    let edges = edge_faces(faces);
    let mut uf = UnionFind::new(faces.len());
    for fs in edges.values() {
        for w in fs.windows(2) {
            uf.union(w[0], w[1]);
        }
    }
    let roots: Vec<usize> = (0..faces.len()).map(|i| uf.find(i)).collect();
    let mut boxes: HashMap<usize, Aabb> = HashMap::new();
    for (fi, f) in faces.iter().enumerate() {
        let bb = boxes
            .entry(roots[fi])
            .or_insert_with(|| Aabb::from_point(positions[f[0] as usize]));
        for &vi in f {
            bb.expand(positions[vi as usize]);
        }
    }
    if boxes.len() < 2 {
        return 0;
    }
    let max_diag = boxes
        .values()
        .map(|b| b.size().length())
        .fold(0.0, f32::max);
    let noise: HashSet<usize> = boxes
        .iter()
        .filter_map(|(&r, b)| (b.size().length() < NOISE_SHELL_REL * max_diag).then_some(r))
        .collect();
    if noise.is_empty() {
        return 0;
    }
    let mut idx = 0;
    faces.retain(|_| {
        let keep = !noise.contains(&roots[idx]);
        idx += 1;
        keep
    });
    noise.len()
}

/// Triangulate each boundary loop closed, winding the patch opposite to the boundary so it closes
/// the surface. Loops are ear-clipped in their best-fit (Newell) plane — correct for concave rims,
/// which a naive corner fan folds over; rims too degenerate to clip (self-intersecting projection)
/// fall back to a centroid fan, which stays sane on saddle-shaped rims. Returns the number of
/// holes filled.
fn fill_holes(faces: &mut Vec<[u32; 3]>, positions: &mut Vec<Vec3>) -> usize {
    let edges = edge_faces(faces);
    let loops = boundary_loops(faces, &edges);
    let mut filled = 0;
    for lp in &loops {
        if lp.len() < 3 {
            continue;
        }
        let clipped = (lp.len() <= EAR_CLIP_MAX_RIM)
            .then(|| ear_clip(lp, positions))
            .flatten();
        match clipped {
            Some(tris) => faces.extend(tris),
            None => {
                let c = lp.iter().map(|&i| positions[i as usize]).sum::<Vec3>() / lp.len() as f32;
                let ci = positions.len() as u32;
                positions.push(c);
                for k in 0..lp.len() {
                    let (a, b) = (lp[k], lp[(k + 1) % lp.len()]);
                    faces.push([b, a, ci]);
                }
            }
        }
        filled += 1;
    }
    filled
}

/// Ear-clip triangulate boundary loop `lp` (directed rim vertex ids). Emitted triangles traverse
/// the rim edges in reverse (patch wound opposite the boundary, like the centroid fallback).
/// Returns `None` when no ear can be clipped — a self-intersecting or degenerate projection — and
/// the caller falls back to the centroid fan.
fn ear_clip(lp: &[u32], positions: &[Vec3]) -> Option<Vec<[u32; 3]>> {
    let n = lp.len();
    if n == 3 {
        return Some(vec![[lp[2], lp[1], lp[0]]]);
    }
    let pts: Vec<Vec3> = lp.iter().map(|&i| positions[i as usize]).collect();
    // Newell normal of the (possibly non-planar) rim polygon.
    let mut nrm = Vec3::ZERO;
    for k in 0..n {
        let (p, q) = (pts[k], pts[(k + 1) % n]);
        nrm += Vec3::new(
            (p.y - q.y) * (p.z + q.z),
            (p.z - q.z) * (p.x + q.x),
            (p.x - q.x) * (p.y + q.y),
        );
    }
    if nrm.length_squared() < 1e-20 {
        return None;
    }
    let nrm = nrm.normalize();
    // Project onto the best-fit plane.
    let u = if nrm.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
    let u = (u - nrm * u.dot(nrm)).normalize();
    let v = nrm.cross(u);
    let p2: Vec<Vec2> = pts.iter().map(|&p| Vec2::new(p.dot(u), p.dot(v))).collect();
    let cross2 = |o: Vec2, a: Vec2, b: Vec2| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    // Polygon orientation in the projection decides which turns are convex.
    let mut twice_signed_area = 0.0f32;
    for k in 0..n {
        let (p, q) = (p2[k], p2[(k + 1) % n]);
        twice_signed_area += p.x * q.y - p.y * q.x;
    }
    let ccw = twice_signed_area > 0.0;
    // Reject near-degenerate ears relative to the rim's scale, not absolutely.
    let bb = p2
        .iter()
        .fold((p2[0], p2[0]), |(lo, hi), &p| (lo.min(p), hi.max(p)));
    let eps = (bb.1 - bb.0).length_squared() * 1e-9;
    let mut idxs: Vec<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n - 2);
    while idxs.len() > 3 {
        let m = idxs.len();
        let mut clipped = false;
        for k in 0..m {
            let (ip, ic, inx) = (idxs[(k + m - 1) % m], idxs[k], idxs[(k + 1) % m]);
            let (a, b, c) = (p2[ip], p2[ic], p2[inx]);
            let cr = cross2(a, b, c);
            if (ccw && cr <= eps) || (!ccw && cr >= -eps) {
                continue; // reflex or degenerate corner — not an ear
            }
            if idxs
                .iter()
                .any(|&j| j != ip && j != ic && j != inx && point_in_tri(p2[j], a, b, c))
            {
                continue; // another rim vertex inside the candidate ear
            }
            out.push([lp[inx], lp[ic], lp[ip]]);
            idxs.remove(k);
            clipped = true;
            break;
        }
        if !clipped {
            return None;
        }
    }
    out.push([lp[idxs[2]], lp[idxs[1]], lp[idxs[0]]]);
    Some(out)
}

/// Point-in-triangle (2D, inclusive of edges — an on-edge vertex blocks the ear, which is the safe
/// side).
fn point_in_tri(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> bool {
    let s = |o: Vec2, x: Vec2, y: Vec2| (x.x - o.x) * (y.y - o.y) - (x.y - o.y) * (y.x - o.x);
    let (d1, d2, d3) = (s(a, b, p), s(b, c, p), s(c, a, p));
    let neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(neg && pos)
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

    // ---- the analysis as it was, to pin the fast one against ----------------------------------

    /// The weld as it was: a `Vec` of vertex ids per cell, every corner looked up.
    fn weld_reference(mesh: &Mesh, tol: f32) -> (Vec<Vec3>, Vec<[u32; 3]>, usize) {
        let inv = 1.0_f64 / tol as f64;
        let cell = |v: Vec3| -> [i64; 3] {
            [
                (v.x as f64 * inv).floor() as i64,
                (v.y as f64 * inv).floor() as i64,
                (v.z as f64 * inv).floor() as i64,
            ]
        };
        let tol2 = tol * tol;
        let nearest = |grid: &HashMap<[i64; 3], Vec<u32>>,
                       positions: &[Vec3],
                       v: Vec3,
                       cells: &[[i64; 3]]| {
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
        };
        let mut grid: HashMap<[i64; 3], Vec<u32>> = HashMap::new();
        let mut positions: Vec<Vec3> = Vec::new();
        let mut faces: Vec<[u32; 3]> = Vec::new();
        for t in &mesh.triangles {
            let mut ids = [0u32; 3];
            for (i, &v) in t.vertices.iter().enumerate() {
                let c = cell(v);
                let mut id = nearest(&grid, &positions, v, &[c]);
                if id.is_none() {
                    let mut neigh = Vec::new();
                    for dz in -1..=1 {
                        for dy in -1..=1 {
                            for dx in -1..=1 {
                                if dx == 0 && dy == 0 && dz == 0 {
                                    continue;
                                }
                                neigh.push([c[0] + dx, c[1] + dy, c[2] + dz]);
                            }
                        }
                    }
                    id = nearest(&grid, &positions, v, &neigh);
                }
                ids[i] = id.unwrap_or_else(|| {
                    let new = positions.len() as u32;
                    positions.push(v);
                    grid.entry(c).or_default().push(new);
                    new
                });
            }
            faces.push(ids);
        }
        let merged = mesh.triangles.len() * 3 - positions.len();
        (positions, faces, merged)
    }

    /// Face classification as it was: a set of the faces seen.
    fn classify_reference(faces: &[[u32; 3]], positions: &[Vec3]) -> (Vec<[u32; 3]>, [usize; 3]) {
        let mut kept = Vec::new();
        let mut seen: HashSet<[u32; 3]> = HashSet::new();
        let (mut collapsed, mut slivers, mut duplicate) = (0, 0, 0);
        for f in faces {
            if f[0] == f[1] || f[1] == f[2] || f[0] == f[2] {
                collapsed += 1;
                continue;
            }
            let mut sorted = *f;
            sorted.sort_unstable();
            if !seen.insert(sorted) {
                duplicate += 1;
                continue;
            }
            if is_sliver(f, positions) {
                slivers += 1;
            }
            kept.push(*f);
        }
        (kept, [collapsed, slivers, duplicate])
    }

    fn winding_inconsistent(faces: &[[u32; 3]], edges: &HashMap<(u32, u32), Vec<usize>>) -> bool {
        for ((p, q), fs) in edges {
            if fs.len() != 2 {
                continue;
            }
            if let (Some(x), Some(y)) =
                (dir_of(&faces[fs[0]], *p, *q), dir_of(&faces[fs[1]], *p, *q))
            {
                if x == y {
                    return true; // both traverse the shared edge the same way → one is flipped
                }
            }
        }
        false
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

    /// The analysis as it was: the reference weld, a hash map of edges, separate passes.
    fn analyze_reference(mesh: &Mesh) -> (MeshHealth, DefectEdges) {
        let mut h = MeshHealth {
            triangles: mesh.triangles.len(),
            ..Default::default()
        };
        let mut d = DefectEdges::default();
        if mesh.triangles.is_empty() {
            return (h, d);
        }
        let (positions, faces, _) = weld_reference(mesh, weld_tol(mesh));
        let (good, [collapsed, slivers, duplicate]) = classify_reference(&faces, &positions);
        h.degenerate_tris = collapsed + slivers;
        h.duplicate_tris = duplicate;
        if good.is_empty() {
            return (h, d);
        }
        let edges = edge_faces(&good);
        let lift = weld_tol(mesh) * 100.0;
        for ((p, q), fs) in &edges {
            match fs.len() {
                1 => {
                    h.boundary_edges += 1;
                    d.boundary
                        .push(defect_segment(*p, *q, fs, &good, &positions, lift));
                }
                n if n > 2 => {
                    h.non_manifold_edges += 1;
                    d.non_manifold
                        .push(defect_segment(*p, *q, fs, &good, &positions, lift));
                }
                _ => {}
            }
        }
        h.holes = boundary_loops(&good, &edges).len();
        h.shells = count_shells(good.len(), &edges);
        h.inconsistent_winding = winding_inconsistent(&good, &edges);
        (h, d)
    }

    /// Segments as sortable bits (the reference produced them in hash-map order).
    fn segment_bits(segs: &[[Vec3; 2]]) -> Vec<[u32; 6]> {
        let mut v: Vec<[u32; 6]> = segs
            .iter()
            .map(|[a, b]| [a.x, a.y, a.z, b.x, b.y, b.z].map(f32::to_bits))
            .collect();
        v.sort_unstable();
        v
    }

    /// The fast weld, classification and analysis give exactly what the reference gives.
    fn assert_same_as_reference(mesh: &Mesh) {
        let tol = weld_tol(mesh);
        let (pa, fa, ma) = weld(mesh, tol);
        let (pb, fb, mb) = weld_reference(mesh, tol);
        assert_eq!(
            pa.iter()
                .map(|v| v.to_array().map(f32::to_bits))
                .collect::<Vec<_>>(),
            pb.iter()
                .map(|v| v.to_array().map(f32::to_bits))
                .collect::<Vec<_>>(),
            "welded positions"
        );
        assert_eq!(fa, fb, "welded faces");
        assert_eq!(ma, mb);
        let c = classify_faces(&fa, &pa);
        let (kept, [collapsed, slivers, duplicate]) = classify_reference(&fb, &pb);
        assert_eq!(c.kept, kept);
        assert_eq!(
            [c.collapsed, c.slivers, c.duplicate],
            [collapsed, slivers, duplicate]
        );
        let (ha, da) = analyze_with_defects(mesh);
        let (hb, db) = analyze_reference(mesh);
        assert_eq!(ha, hb, "health");
        assert_eq!(segment_bits(&da.boundary), segment_bits(&db.boundary));
        assert_eq!(
            segment_bits(&da.non_manifold),
            segment_bits(&db.non_manifold)
        );
        assert_eq!(consistently_wound(mesh), !hb.inconsistent_winding);
    }

    /// A small deterministic generator for the meshes below.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
        fn unit(&mut self) -> f32 {
            (self.next() >> 40) as f32 / (1u64 << 24) as f32
        }
    }

    /// Meshes built to trip the weld: points a hair apart on either side of cell boundaries, chains
    /// of points each within tolerance of the next but not of the one after (where the weld's
    /// order decides), exact copies, signed zeros, collapsed, repeated, flipped and dangling faces.
    #[test]
    fn the_fast_analysis_matches_the_reference_exactly() {
        for seed in 1..=60u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            // A 10 mm model: the weld tolerance is 1e-4 mm.
            let tol = 1e-4f32;
            let mut base: Vec<Vec3> = (0..40)
                .map(|_| Vec3::new(rng.unit(), rng.unit(), rng.unit()) * 10.0)
                .collect();
            base.push(Vec3::ZERO);
            base.push(Vec3::new(10.0, 10.0, 10.0));
            base.push(Vec3::new(-0.0, 0.0, 0.0));
            let mut points = base.clone();
            for &b in &base {
                // Near copies: inside, at and beyond the tolerance, in every direction.
                for _ in 0..rng.below(4) {
                    let dir = Vec3::new(rng.unit() - 0.5, rng.unit() - 0.5, rng.unit() - 0.5)
                        .normalize_or_zero();
                    let r = tol * [0.3, 0.9, 1.0, 1.1, 1.7][rng.below(5) as usize];
                    points.push(b + dir * r);
                }
                // A chain along x, each link just under the tolerance.
                if rng.below(4) == 0 {
                    for k in 1..4 {
                        points.push(b + Vec3::X * tol * 0.95 * k as f32);
                    }
                }
            }
            // A point on a cell boundary and its neighbors across it.
            let edge = (1.0f64 / tol as f64).recip() as f32 * 1234.0;
            points.extend([
                Vec3::splat(edge),
                Vec3::splat(f32::from_bits(edge.to_bits() - 1)),
                Vec3::splat(f32::from_bits(edge.to_bits() + 1)),
            ]);
            let mut tris = Vec::new();
            for _ in 0..300 {
                let pick = |rng: &mut Rng| points[rng.below(points.len() as u64) as usize];
                let (a, b, c) = (pick(&mut rng), pick(&mut rng), pick(&mut rng));
                tris.push(Triangle::new(a, b, c));
                match rng.below(6) {
                    0 => tris.push(Triangle::new(c, b, a)), // flipped twin
                    1 => tris.push(Triangle::new(b, c, a)), // repeated, rotated
                    2 => tris.push(Triangle::new(a, a, b)), // collapsed
                    _ => {}
                }
            }
            // Keep the extremes so the tolerance stays put.
            tris.push(Triangle::new(Vec3::ZERO, Vec3::splat(10.0), Vec3::X));
            assert_same_as_reference(&Mesh::new(tris));
        }
    }

    /// Where two patches are equally large, the choice between them is the same every time. Every
    /// hash map hashes differently, also within one process, so repeating it is a real test.
    #[test]
    fn ties_between_equal_patches_are_not_left_to_chance() {
        // Half of the cube's faces flipped: two patches of six.
        let mut half = cube();
        for t in &mut half.triangles[6..] {
            t.vertices.swap(1, 2);
        }
        let first = winding_faults(&half).expect("it has faults");
        for _ in 0..40 {
            assert_eq!(winding_faults(&half).as_ref(), Some(&first));
        }
        // Four equal flaps on one edge: two of them go.
        let up = Vec3::Z * 5.0;
        let flaps = Mesh::new(
            [Vec3::X, Vec3::Y, -Vec3::X, -Vec3::Y]
                .map(|d| Triangle::new(Vec3::ZERO, up, d * 3.0))
                .to_vec(),
        );
        let bits = |m: &Mesh| -> Vec<[f32; 3]> {
            m.triangles
                .iter()
                .flat_map(|t| t.vertices.map(|v| v.to_array()))
                .collect()
        };
        let first = bits(&repair(&flaps).0);
        for _ in 0..40 {
            assert_eq!(bits(&repair(&flaps).0), first);
        }
    }

    /// Closed and nearly closed shapes, where the adjacency counts (holes, shells, winding) matter.
    #[test]
    fn the_fast_analysis_matches_the_reference_on_shapes() {
        let mut shapes = vec![cube(), Mesh::new(Vec::new())];
        let mut open = cube();
        open.triangles.pop();
        shapes.push(open);
        let mut flipped = cube();
        let t = flipped.triangles[3];
        flipped.triangles[3] = Triangle::new(t.vertices[0], t.vertices[2], t.vertices[1]);
        shapes.push(flipped);
        let mut two = cube();
        two.triangles.extend(cube().triangles.iter().map(|t| {
            Triangle::new(
                t.vertices[0] + Vec3::splat(3.0),
                t.vertices[1] + Vec3::splat(3.0),
                t.vertices[2] + Vec3::splat(3.0),
            )
        }));
        shapes.push(two);
        let mut fin = cube();
        fin.triangles.push(Triangle::new(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.5, -1.0, 0.5),
        ));
        shapes.push(fin);
        for shape in shapes {
            assert_same_as_reference(&shape);
        }
    }

    /// The same on a real sculpt: `ONI_EXTENT_STL=path cargo test --release -p oni-geo
    /// real_mesh_analysis -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_mesh_analysis_matches_the_reference() {
        let path = std::env::var("ONI_EXTENT_STL").expect("ONI_EXTENT_STL");
        let mesh = crate::load_stl_bytes(&std::fs::read(path).unwrap()).unwrap();
        let t = std::time::Instant::now();
        let _ = analyze_reference(&mesh);
        let slow = t.elapsed().as_secs_f64();
        let t = std::time::Instant::now();
        let _ = analyze_with_defects(&mesh);
        let fast = t.elapsed().as_secs_f64();
        println!("analysis: reference {slow:.1} s, now {fast:.1} s");
        assert_same_as_reference(&mesh);
    }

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
            [0, 3, 2],
            [0, 2, 1], // bottom (-Z)
            [4, 5, 6],
            [4, 6, 7], // top (+Z)
            [0, 1, 5],
            [0, 5, 4], // front (-Y)
            [2, 3, 7],
            [2, 7, 6], // back (+Y)
            [0, 4, 7],
            [0, 7, 3], // left (-X)
            [1, 2, 6],
            [1, 6, 5], // right (+X)
        ];
        Mesh::new(
            idx.iter()
                .map(|t| Triangle::new(c[t[0]], c[t[1]], c[t[2]]))
                .collect(),
        )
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
        assert!(
            report.after.is_clean(),
            "repaired mesh should be clean: {:?}",
            report.after
        );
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
        assert!(
            h.non_manifold_edges > 0,
            "fin should be non-manifold: {h:?}"
        );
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
        assert!(
            !analyze(&fixed).inconsistent_winding,
            "winding should be unified"
        );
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
        assert!(
            !is_sliver(&[0, 1, 2], &pos),
            "0.1mm right triangle is valid"
        );
        // A genuine sliver (1e-7 mm tall over a 1 mm base) must still be caught.
        let sliver = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.5, 1e-7, 0.0),
        ];
        assert!(
            is_sliver(&[0, 1, 2], &sliver),
            "extreme sliver is degenerate"
        );
    }

    #[test]
    fn duplicate_face_does_not_flag() {
        // A watertight cube carrying a duplicate face is still "clean" for slicing — reported, but it
        // must not raise the warning/repair flag (we don't flag every model).
        let mut tris = cube().triangles;
        tris.push(tris[0]); // duplicate
        let h = analyze(&Mesh::new(tris));
        assert!(h.watertight(), "{h:?}");
        assert_eq!(
            h.non_manifold_edges, 0,
            "a duplicate must not read as non-manifold: {h:?}"
        );
        assert!(h.is_clean(), "a duplicate alone shouldn't flag: {h:?}");
        assert_eq!(h.duplicate_tris, 1);
    }

    /// The cube fixture rigidly translated (for multi-shell / joined-shell fixtures).
    fn translated(mesh: Mesh, d: Vec3) -> Mesh {
        Mesh::new(
            mesh.triangles
                .iter()
                .map(|t| Triangle::new(t.vertices[0] + d, t.vertices[1] + d, t.vertices[2] + d))
                .collect(),
        )
    }

    #[test]
    fn fin_removed_by_repair() {
        // The fin from `non_manifold_edge_detected` — repair must actually delete it (a
        // zero-thickness flap can never print), leaving the clean cube.
        let mut tris = cube().triangles;
        tris.push(Triangle::new(
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(2.0, 0.5, 0.5),
        ));
        let (fixed, report) = repair(&Mesh::new(tris));
        assert_eq!(report.removed_nonmanifold, 1, "{report:?}");
        assert!(report.after.is_clean(), "{:?}", report.after);
        assert_eq!(
            fixed.triangle_count(),
            12,
            "only the fin goes; the cube survives"
        );
    }

    #[test]
    fn membrane_between_joined_cubes_removed() {
        // Two closed unit cubes sharing the x=1 face — the classic CSG-union artifact. Welding
        // makes the two coincident interface quads duplicates (one quad's worth is dropped), the
        // survivor is an internal membrane whose perimeter edges carry three faces. Repair must
        // peel the membrane and keep the outer 2×1×1 shell.
        let mut tris = cube().triangles;
        tris.extend(translated(cube(), Vec3::X).triangles);
        let (fixed, report) = repair(&Mesh::new(tris));
        assert_eq!(report.removed_duplicate, 2, "{report:?}");
        assert!(
            report.removed_nonmanifold >= 2,
            "membrane peeled: {report:?}"
        );
        assert!(report.after.is_clean(), "{:?}", report.after);
        assert_eq!(
            report.after.shells, 1,
            "one joined shell: {:?}",
            report.after
        );
        assert_eq!(fixed.triangle_count(), 20, "2×1×1 box surface = 10 quads");
    }

    #[test]
    fn kissing_shells_left_alone() {
        // Two closed cubes sharing only an edge (incidence 4). Both surfaces pass *through* the
        // edge with two faces each — no patch terminates there — so nothing may be deleted:
        // removing either would eat real geometry. The honest outcome is "still non-manifold".
        let mut tris = cube().triangles;
        tris.extend(translated(cube(), Vec3::new(1.0, 1.0, 0.0)).triangles);
        let (fixed, report) = repair(&Mesh::new(tris));
        assert_eq!(report.removed_nonmanifold, 0, "{report:?}");
        assert_eq!(fixed.triangle_count(), 24, "no geometry may be lost");
        assert!(
            !report.after.is_clean(),
            "honestly reported unfixed: {:?}",
            report.after
        );
        assert!(report.after.non_manifold_edges > 0, "{:?}", report.after);
    }

    #[test]
    fn concave_nonplanar_hole_filled_cleanly() {
        // Remove the right face (2 tris) plus an adjacent top triangle → one 5-vertex rim spanning
        // two planes (concave, non-planar) — the case a naive corner fan folds over. Ear clipping
        // in the rim's best-fit plane must close it with well-shaped triangles.
        let tris: Vec<Triangle> = cube()
            .triangles
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (![2usize, 10, 11].contains(&i)).then_some(*t))
            .collect();
        let holed = Mesh::new(tris);
        assert_eq!(analyze(&holed).holes, 1);

        let (fixed, report) = repair(&holed);
        assert_eq!(report.filled_holes, 1, "{report:?}");
        assert!(report.after.is_clean(), "{:?}", report.after);
        let h = analyze(&fixed);
        assert!(h.watertight(), "{h:?}");
        assert_eq!(
            h.degenerate_tris, 0,
            "the patch must not contain slivers: {h:?}"
        );
    }

    #[test]
    fn debris_shell_removed_but_comparable_shells_kept() {
        // A 100 mm cube plus a detached 0.5 mm tetrahedron of boolean debris → debris dropped.
        let big = Mesh::new(
            cube()
                .triangles
                .iter()
                .map(|t| {
                    Triangle::new(
                        t.vertices[0] * 100.0,
                        t.vertices[1] * 100.0,
                        t.vertices[2] * 100.0,
                    )
                })
                .collect(),
        );
        let v = [
            Vec3::new(50.0, 50.0, 150.0),
            Vec3::new(50.5, 50.0, 150.0),
            Vec3::new(50.0, 50.5, 150.0),
            Vec3::new(50.0, 50.0, 150.5),
        ];
        let idx: [[usize; 3]; 4] = [[0, 2, 1], [0, 1, 3], [1, 2, 3], [0, 3, 2]];
        let mut tris = big.triangles.clone();
        tris.extend(idx.iter().map(|t| Triangle::new(v[t[0]], v[t[1]], v[t[2]])));
        let (fixed, report) = repair(&Mesh::new(tris));
        assert_eq!(report.removed_shells, 1, "{report:?}");
        assert_eq!(fixed.triangle_count(), 12);
        assert_eq!(report.after.shells, 1, "{:?}", report.after);

        // Two comparable disconnected cubes are a legitimate multi-part mesh — both stay.
        let mut two = cube().triangles;
        two.extend(translated(cube(), Vec3::new(3.0, 0.0, 0.0)).triangles);
        let (both, report) = repair(&Mesh::new(two));
        assert_eq!(report.removed_shells, 0, "{report:?}");
        assert_eq!(both.triangle_count(), 24);
    }

    #[test]
    fn defect_edges_locate_the_problem() {
        // Holed cube: the four rim edges of the missing x=1 face come back as boundary segments,
        // still (up to the anti-z-fight lift) in the x=1 plane.
        let holed = Mesh::new(cube().triangles[..10].to_vec());
        let (h, d) = analyze_with_defects(&holed);
        assert_eq!(h.boundary_edges, 4);
        assert_eq!(d.boundary.len(), 4);
        assert!(d.non_manifold.is_empty());
        for seg in &d.boundary {
            for p in seg {
                assert!(
                    (p.x - 1.0).abs() < 1e-2,
                    "rim segment should hug x=1: {seg:?}"
                );
            }
        }

        // Fin cube: exactly the shared edge is reported as non-manifold.
        let mut tris = cube().triangles;
        tris.push(Triangle::new(
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(2.0, 0.5, 0.5),
        ));
        let (h, d) = analyze_with_defects(&Mesh::new(tris));
        assert!(h.non_manifold_edges > 0);
        assert_eq!(d.non_manifold.len(), 1);
        let seg = d.non_manifold[0];
        let ys: Vec<f32> = {
            let mut y: Vec<f32> = seg.iter().map(|p| p.y).collect();
            y.sort_by(f32::total_cmp);
            y
        };
        assert!(
            (seg[0].x - 1.0).abs() < 1e-2 && (seg[1].x - 1.0).abs() < 1e-2,
            "{seg:?}"
        );
        assert!(
            (ys[0] - 0.0).abs() < 1e-2 && (ys[1] - 1.0).abs() < 1e-2,
            "{seg:?}"
        );
    }

    #[test]
    fn slivers_in_a_watertight_mesh_dont_make_holes() {
        // THE key regression behind "filled 10 holes, 10 remaining": a watertight tetrahedron with one
        // genuine sliver face. Slivers must stay in the adjacency graph — dropping them would orphan
        // their neighbors' edges into phantom holes. So: still watertight, zero holes, not flagged,
        // and the sliver is merely *reported*.
        let v = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.5, 1e-7, 1e-7), // hugs the v0–v1 edge → face (v0,v1,v3) is a sliver
        ];
        let idx: [[usize; 3]; 4] = [[0, 1, 3], [0, 3, 2], [0, 2, 1], [1, 2, 3]];
        let tetra = Mesh::new(
            idx.iter()
                .map(|t| Triangle::new(v[t[0]], v[t[1]], v[t[2]]))
                .collect(),
        );
        let h = analyze(&tetra);
        assert_eq!(h.shells, 1, "{h:?}");
        assert!(h.watertight(), "{h:?}");
        assert_eq!(h.holes, 0, "a sliver must not manufacture a hole: {h:?}");
        assert_eq!(h.non_manifold_edges, 0, "{h:?}");
        assert!(
            h.is_clean(),
            "a watertight mesh with a sliver shouldn't flag: {h:?}"
        );
        assert_eq!(h.degenerate_tris, 1, "the sliver is still reported: {h:?}");
    }
}
