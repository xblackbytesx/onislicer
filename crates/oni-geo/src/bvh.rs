// SPDX-License-Identifier: AGPL-3.0-or-later
//! A bounding-volume tree over a mesh's triangles, for finding what a ray hits.
//!
//! Testing a ray against every triangle costs ~12 ms on a million-triangle model, and the 3D view
//! asks on every scroll tick of a zoom and at the start of every orbit. The tree answers in
//! microseconds. It is built once per mesh, off the UI thread (see [`Mesh::build_ray_index`]),
//! and the brute-force test is the fallback until it is there.
//!
//! Plain median split on the longest axis of the centroids: quick to build (a few hundred ms for
//! millions of triangles) and good enough for picking, which is one ray at a time.

use crate::{Mesh, Triangle, Vec3};

/// Triangles per leaf, at most.
const LEAF: usize = 8;

#[derive(Debug, Clone, Copy)]
struct Node {
    min: [f32; 3],
    max: [f32; 3],
    /// Leaf: first entry of `order`. Interior: index of the second child (the first is the next
    /// node).
    start: u32,
    /// Triangles in the leaf; 0 for an interior node.
    count: u32,
}

/// See the module docs. Indices are into the mesh's `triangles`, so it is only valid for the
/// mesh it was built from, in that mesh's own frame.
#[derive(Debug, Clone, Default)]
pub struct Bvh {
    nodes: Vec<Node>,
    order: Vec<u32>,
}

/// Möller–Trumbore: distance along the ray to the triangle, if it is hit from either side and in
/// front of the origin. `d` need not be unit length; `t` is in units of `d`.
pub fn ray_triangle(o: Vec3, d: Vec3, tri: &[Vec3; 3]) -> Option<f32> {
    let (e1, e2) = (tri[1] - tri[0], tri[2] - tri[0]);
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let s = o - tri[0];
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = d.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv;
    (t > 1e-6).then_some(t)
}

impl Bvh {
    pub fn build(triangles: &[Triangle]) -> Self {
        let mut order: Vec<u32> = (0..triangles.len() as u32).collect();
        let centroids: Vec<Vec3> = triangles
            .iter()
            .map(|t| (t.vertices[0] + t.vertices[1] + t.vertices[2]) / 3.0)
            .collect();
        let mut nodes = Vec::with_capacity(2 * triangles.len() / LEAF + 1);
        if !triangles.is_empty() {
            split(triangles, &centroids, &mut order, 0, &mut nodes);
        }
        Self { nodes, order }
    }

    /// The nearest triangle `o + t·d` hits: `(t, triangle index)`. `triangles` must be the ones
    /// the tree was built from.
    pub fn nearest(&self, triangles: &[Triangle], o: Vec3, d: Vec3) -> Option<(f32, usize)> {
        if self.nodes.is_empty() {
            return None;
        }
        let inv = d.recip();
        let mut best: Option<(f32, usize)> = None;
        let mut stack: Vec<u32> = Vec::with_capacity(64);
        stack.push(0);
        while let Some(i) = stack.pop() {
            let n = &self.nodes[i as usize];
            let limit = best.map_or(f32::INFINITY, |b| b.0);
            if slab(o, inv, n).is_none_or(|near| near > limit) {
                continue;
            }
            if n.count > 0 {
                for &ti in &self.order[n.start as usize..(n.start + n.count) as usize] {
                    if let Some(t) = ray_triangle(o, d, &triangles[ti as usize].vertices) {
                        if best.is_none_or(|b| t < b.0) {
                            best = Some((t, ti as usize));
                        }
                    }
                }
                continue;
            }
            // Visit the nearer child first (pushed last), so the far one is often pruned.
            let (a, b) = (i + 1, n.start);
            let near_a = slab(o, inv, &self.nodes[a as usize]).unwrap_or(f32::INFINITY);
            let near_b = slab(o, inv, &self.nodes[b as usize]).unwrap_or(f32::INFINITY);
            if near_a <= near_b {
                stack.extend([b, a]);
            } else {
                stack.extend([a, b]);
            }
        }
        best
    }
}

/// Entry distance of the ray into the node's box (0 when it starts inside), if it hits it at all.
fn slab(o: Vec3, inv: Vec3, n: &Node) -> Option<f32> {
    let lo = (Vec3::from(n.min) - o) * inv;
    let hi = (Vec3::from(n.max) - o) * inv;
    // A zero direction component gives ±inf or NaN (0 · inf); min/max on floats drop the NaN,
    // which treats that axis as no constraint unless the origin lies outside the slab.
    let near = lo.min(hi).max_element().max(0.0);
    let far = lo.max(hi).min_element();
    (near <= far).then_some(near)
}

/// Build the subtree for `order[..]` (positions `base..`), appending nodes depth-first.
fn split(
    tris: &[Triangle],
    centroids: &[Vec3],
    order: &mut [u32],
    base: usize,
    nodes: &mut Vec<Node>,
) {
    let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    let (mut clo, mut chi) = (lo, hi);
    for &ti in order.iter() {
        for v in tris[ti as usize].vertices {
            lo = lo.min(v);
            hi = hi.max(v);
        }
        let c = centroids[ti as usize];
        clo = clo.min(c);
        chi = chi.max(c);
    }
    let me = nodes.len();
    nodes.push(Node {
        min: lo.to_array(),
        max: hi.to_array(),
        start: base as u32,
        count: order.len() as u32,
    });
    let extent = chi - clo;
    if order.len() <= LEAF || extent.max_element() <= 0.0 {
        return;
    }
    let axis = if extent.x >= extent.y && extent.x >= extent.z {
        0
    } else if extent.y >= extent.z {
        1
    } else {
        2
    };
    let mid = order.len() / 2;
    order.select_nth_unstable_by(mid, |a, b| {
        centroids[*a as usize][axis].total_cmp(&centroids[*b as usize][axis])
    });
    let (left, right) = order.split_at_mut(mid);
    split(tris, centroids, left, base, nodes);
    let second = nodes.len() as u32;
    split(tris, centroids, right, base + mid, nodes);
    nodes[me].start = second;
    nodes[me].count = 0;
}

impl Mesh {
    /// The ray index if it has been built (see [`Mesh::build_ray_index`]); `None` until then, and
    /// callers fall back to testing every triangle.
    pub fn ray_index(&self) -> Option<&Bvh> {
        self.rays.get()
    }

    /// Build the ray index, or return it if it is already there. Takes a few hundred ms on
    /// millions of triangles: call it off the UI thread.
    pub fn build_ray_index(&self) -> &Bvh {
        self.rays.get_or_init(|| Bvh::build(&self.triangles))
    }

    /// The nearest triangle the ray `o + t·d` hits, `(t, index)`, through the index when built and
    /// by testing every triangle otherwise. Frame of the mesh.
    pub fn ray_nearest(&self, o: Vec3, d: Vec3) -> Option<(f32, usize)> {
        if let Some(bvh) = self.ray_index() {
            return bvh.nearest(&self.triangles, o, d);
        }
        let mut best: Option<(f32, usize)> = None;
        for (i, t) in self.triangles.iter().enumerate() {
            if let Some(hit) = ray_triangle(o, d, &t.vertices) {
                if best.is_none_or(|b| hit < b.0) {
                    best = Some((hit, i));
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lumpy mesh: a grid of small boxes at different heights, so rays hit near and far faces.
    fn lumpy() -> Mesh {
        let mut tris = Vec::new();
        for i in 0..20 {
            for j in 0..20 {
                let (x, y) = (i as f32 * 1.3, j as f32 * 1.1);
                let h = 1.0 + ((i * 7 + j * 3) % 5) as f32;
                let p = |dx: f32, dy: f32, z: f32| Vec3::new(x + dx, y + dy, z);
                let c = [
                    p(0.0, 0.0, 0.0),
                    p(1.0, 0.0, 0.0),
                    p(1.0, 1.0, 0.0),
                    p(0.0, 1.0, 0.0),
                    p(0.0, 0.0, h),
                    p(1.0, 0.0, h),
                    p(1.0, 1.0, h),
                    p(0.0, 1.0, h),
                ];
                for [a, b, cc, d] in [
                    [0, 3, 2, 1],
                    [4, 5, 6, 7],
                    [0, 1, 5, 4],
                    [2, 3, 7, 6],
                    [1, 2, 6, 5],
                    [0, 4, 7, 3],
                ] {
                    tris.push(Triangle::new(c[a], c[b], c[cc]));
                    tris.push(Triangle::new(c[a], c[cc], c[d]));
                }
            }
        }
        Mesh::new(tris)
    }

    /// The index must give exactly the brute-force answer: same triangle, same distance.
    #[test]
    fn the_index_agrees_with_testing_every_triangle() {
        let mesh = lumpy();
        let mut seed = 12345u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32
        };
        let mut hits = 0;
        for k in 0..2000 {
            let o = Vec3::new(rnd() * 40.0 - 6.0, rnd() * 36.0 - 6.0, rnd() * 20.0 - 4.0);
            // Axis-aligned rays put zeros (and infinities) into the slab test; aimed rays make
            // sure most of them hit something.
            let d = match k % 4 {
                0 => Vec3::new(0.0, 0.0, -1.0),
                1 => Vec3::new(1.0, 0.0, 0.0),
                2 => Vec3::new(rnd() * 26.0, rnd() * 22.0, rnd() * 6.0) - o,
                _ => Vec3::new(rnd() - 0.5, rnd() - 0.5, rnd() - 0.5),
            };
            let brute = mesh
                .triangles
                .iter()
                .filter_map(|t| ray_triangle(o, d, &t.vertices))
                .min_by(f32::total_cmp);
            let fast = mesh.build_ray_index().nearest(&mesh.triangles, o, d);
            assert_eq!(brute, fast.map(|f| f.0), "ray {k}");
            hits += usize::from(fast.is_some());
        }
        assert!(hits > 500, "the test must actually hit things ({hits})");
    }

    #[test]
    fn an_empty_mesh_has_nothing_to_hit() {
        let m = Mesh::new(Vec::new());
        assert_eq!(m.build_ray_index().nearest(&[], Vec3::ZERO, Vec3::Z), None);
    }
}
