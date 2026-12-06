// SPDX-License-Identifier: AGPL-3.0-or-later
//! An index for finding a mesh's lowest point under any scale and rotation, fast and exactly.
//!
//! Seating a model on the plate needs the lowest transformed vertex ([`crate::seat_drop`]). Walking
//! every vertex costs ~25 ms on a 3-million-triangle sculpt, and a rotate drag asks every frame.
//!
//! The index groups the mesh's distinct vertices into small spatial clusters, each with a bounding
//! sphere, and the clusters into groups. A query skips a cluster only when its sphere proves that
//! none of its vertices can be lower than one already found, with a margin far wider than f32
//! rounding. Every vertex that could matter is still put through the very same
//! `transform_point3(v).z` as the brute-force walk, so the answer is **the same f32, bit for bit**:
//! the minimum of a set does not depend on the order it is taken in, and dropping duplicate
//! vertices (equal bits) drops only equal values.
//!
//! Why not a convex hull: the minimum is on the hull in exact arithmetic, but a floating-point hull
//! can drop a near-coplanar vertex whose rounded transform is the lowest, which would move the seat
//! by a rounding step. Pruning with a proven bound cannot.

use std::collections::HashSet;

use crate::{Mat4, Mesh, Vec3};

/// Vertices per cluster.
const CLUSTER: usize = 64;
/// Clusters per group.
const GROUP: usize = 64;

#[derive(Debug, Clone, Copy)]
struct Sphere {
    center: [f32; 3],
    /// Rounded up, so every member is inside.
    radius: f32,
}

/// See the module docs. Valid for the mesh it was built from, in that mesh's own frame.
#[derive(Debug, Clone, Default)]
pub struct ExtentIndex {
    /// Distinct vertices, in spatial (Morton) order; cluster `i` is
    /// `points[i * CLUSTER .. min((i + 1) * CLUSTER, len)]`.
    points: Vec<Vec3>,
    clusters: Vec<Sphere>,
    /// Group `g` covers clusters `g * GROUP ..`.
    groups: Vec<Sphere>,
}

fn sphere_of(points: impl Iterator<Item = Vec3> + Clone) -> Sphere {
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for p in points.clone() {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k] as f64);
            hi[k] = hi[k].max(p[k] as f64);
        }
    }
    let c = [0, 1, 2].map(|k| ((lo[k] + hi[k]) * 0.5) as f32);
    let r = points
        .map(|p| {
            (0..3)
                .map(|k| (p[k] as f64 - c[k] as f64).powi(2))
                .sum::<f64>()
                .sqrt()
        })
        .fold(0.0f64, f64::max);
    // Up a little past f64 → f32 rounding.
    Sphere {
        center: c,
        radius: (r * (1.0 + 1e-6) + 1e-9) as f32,
    }
}

/// Spread the low 21 bits of `v` to every third bit.
fn spread(v: u64) -> u64 {
    let mut x = v & 0x1f_ffff;
    x = (x | x << 32) & 0x1f00000000ffff;
    x = (x | x << 16) & 0x1f0000ff0000ff;
    x = (x | x << 8) & 0x100f00f00f00f00f;
    x = (x | x << 4) & 0x10c30c30c30c30c3;
    (x | x << 2) & 0x1249249249249249
}

impl ExtentIndex {
    pub fn build(mesh: &Mesh) -> Self {
        let mut seen = HashSet::with_capacity(mesh.triangles.len());
        let mut points: Vec<Vec3> = Vec::with_capacity(mesh.triangles.len() / 2 + 3);
        for v in mesh.triangles.iter().flat_map(|t| t.vertices) {
            if seen.insert([v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]) {
                points.push(v);
            }
        }
        drop(seen);
        let finite = |p: &Vec3| p.is_finite();
        let Some(first) = points.iter().copied().find(finite) else {
            return Self {
                points,
                ..Self::default()
            };
        };
        let (mut lo, mut hi) = (first, first);
        for p in points.iter().filter(|p| finite(p)) {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        let span = (hi - lo).max(Vec3::splat(1e-12));
        let code = |p: &Vec3| -> u64 {
            if !p.is_finite() {
                return u64::MAX;
            }
            let q = ((*p - lo) / span * 2_097_151.0).clamp(Vec3::ZERO, Vec3::splat(2_097_151.0));
            spread(q.x as u64) | spread(q.y as u64) << 1 | spread(q.z as u64) << 2
        };
        points.sort_by_cached_key(code);
        let clusters: Vec<Sphere> = points
            .chunks(CLUSTER)
            .map(|c| sphere_of(c.iter().copied()))
            .collect();
        let groups = points
            .chunks(CLUSTER * GROUP)
            .map(|c| sphere_of(c.iter().copied()))
            .collect();
        Self {
            points,
            clusters,
            groups,
        }
    }

    /// The lowest `frame.transform_point3(v).z` over the mesh's vertices: exactly what
    /// [`crate::seat_drop`]'s walk finds (`INFINITY` for an empty mesh; NaNs are ignored as
    /// `f32::min` ignores them).
    pub fn min_z(&self, frame: &Mat4) -> f32 {
        // z = row · p + t; for p in a sphere, z ≥ row · c + t − |row|·r.
        let row = [frame.x_axis.z, frame.y_axis.z, frame.z_axis.z].map(f64::from);
        let t = frame.w_axis.z as f64;
        let norm = row.iter().map(|a| a * a).sum::<f64>().sqrt();
        let lower = |s: &Sphere| -> f64 {
            let c = s.center.map(f64::from);
            let zc = row[0] * c[0] + row[1] * c[1] + row[2] * c[2] + t;
            // Everything the f32 evaluation adds up has at most this magnitude; its rounding is a
            // few ulp of it. 1e-5 of it is ~40 times wider than that.
            let mag = row
                .iter()
                .zip(c)
                .map(|(a, ck)| a.abs() * (ck.abs() + s.radius as f64))
                .sum::<f64>()
                + t.abs();
            zc - norm * s.radius as f64 - 1e-5 * mag - 1e-30
        };
        let eval = |p: &[Vec3], best: f32| {
            p.iter()
                .map(|v| frame.transform_point3(*v).z)
                .fold(best, f32::min)
        };
        if self.clusters.is_empty() {
            return eval(&self.points, f32::INFINITY);
        }
        let mut order: Vec<(f64, usize)> = self
            .groups
            .iter()
            .enumerate()
            .map(|(g, s)| (lower(s), g))
            .collect();
        // A NaN bound (non-finite input) sorts last and is never skipped.
        order.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut best = f32::INFINITY;
        for (lb, g) in order {
            if lb.is_finite() && lb > best as f64 {
                // Bounds are ascending: no later group can do better either.
                break;
            }
            let first = g * GROUP;
            let last = (first + GROUP).min(self.clusters.len());
            for c in first..last {
                let lb = lower(&self.clusters[c]);
                if lb.is_finite() && lb > best as f64 {
                    continue;
                }
                let end = ((c + 1) * CLUSTER).min(self.points.len());
                best = eval(&self.points[c * CLUSTER..end], best);
            }
        }
        best
    }
}

impl ExtentIndex {
    /// The highest `frame.transform_point3(v).z`, exactly (`NEG_INFINITY` for an empty mesh).
    /// The lowest point of the frame with its z row negated: negating a product or a sum only
    /// flips the sign of its rounding, so this is the same f32 the walk would find.
    pub fn max_z(&self, frame: &Mat4) -> f32 {
        -self.min_z(&negate_z(frame))
    }
}

fn negate_z(m: &Mat4) -> Mat4 {
    let mut n = *m;
    n.x_axis.z = -n.x_axis.z;
    n.y_axis.z = -n.y_axis.z;
    n.z_axis.z = -n.z_axis.z;
    n.w_axis.z = -n.w_axis.z;
    n
}

/// The highest z of `mesh` under `frame`: through its extent index when built, else a walk over
/// every vertex. The same f32 either way. `NEG_INFINITY` for an empty mesh.
pub fn top_z(mesh: &Mesh, frame: &Mat4) -> f32 {
    match mesh.extent_index() {
        Some(index) => index.max_z(frame),
        None => mesh
            .triangles
            .iter()
            .flat_map(|t| t.vertices)
            .map(|v| frame.transform_point3(v).z)
            .fold(f32::NEG_INFINITY, f32::max),
    }
}

impl Mesh {
    /// The extent index if it has been built (see [`Mesh::build_extent_index`]).
    pub fn extent_index(&self) -> Option<&ExtentIndex> {
        self.extent.get()
    }

    /// Build the extent index (once; later calls return it). Costs about as much as a few
    /// brute-force walks, so build it off the UI thread for large meshes.
    pub fn build_extent_index(&self) -> &ExtentIndex {
        self.extent.get_or_init(|| ExtentIndex::build(self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{placement_frame, Triangle};

    /// A bumpy blob: many vertices close to the lowest, near-coplanar ones included.
    fn blob(n: usize, seed: u64) -> Mesh {
        let mut s = seed;
        let mut rnd = || {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((s >> 33) as f32) / (1u64 << 31) as f32
        };
        let mut tris = Vec::new();
        for _ in 0..n {
            let base = Vec3::new(rnd() * 80.0 - 40.0, rnd() * 60.0 - 30.0, rnd() * 50.0 + 3.0);
            let flat = rnd() < 0.3;
            let v = |r: &mut dyn FnMut() -> f32| {
                let z = if flat { 3.0 } else { base.z + r() * 2.0 };
                Vec3::new(base.x + r() * 2.0, base.y + r() * 2.0, z)
            };
            tris.push(Triangle::new(v(&mut rnd), v(&mut rnd), v(&mut rnd)));
        }
        Mesh::new(tris)
    }

    fn brute_max(mesh: &Mesh, m: &Mat4) -> f32 {
        mesh.triangles
            .iter()
            .flat_map(|t| t.vertices)
            .map(|v| m.transform_point3(v).z)
            .fold(f32::NEG_INFINITY, f32::max)
    }

    fn brute(mesh: &Mesh, m: &Mat4) -> f32 {
        mesh.triangles
            .iter()
            .flat_map(|t| t.vertices)
            .map(|v| m.transform_point3(v).z)
            .fold(f32::INFINITY, f32::min)
    }

    #[test]
    fn the_index_finds_exactly_the_brute_force_minimum() {
        for (n, seed) in [(1usize, 1u64), (50, 2), (20_000, 3), (90_000, 4)] {
            let mesh = blob(n, seed);
            let index = ExtentIndex::build(&mesh);
            let center = mesh.aabb().unwrap().center();
            let mut checked = 0;
            for i in 0..400 {
                let a = i as f32 * 0.731;
                let rot = [a.sin() * 3.1, (a * 1.7).cos() * 3.1, a * 0.37];
                let scale = if i % 3 == 0 {
                    Vec3::new(1.0 + (i % 7) as f32 * 0.37, 0.4 + (i % 5) as f32 * 0.5, 2.3)
                } else {
                    Vec3::splat(1.0)
                };
                let frame = placement_frame(center, scale, rot);
                assert_eq!(
                    index.min_z(&frame).to_bits(),
                    brute(&mesh, &frame).to_bits(),
                    "n {n}, case {i}"
                );
                assert_eq!(
                    index.max_z(&frame).to_bits(),
                    brute_max(&mesh, &frame).to_bits(),
                    "n {n}, case {i}, top"
                );
                checked += 1;
            }
            assert_eq!(checked, 400);
        }
    }

    #[test]
    fn axis_aligned_flats_with_ties_agree() {
        // Many vertices on exactly the lowest plane, the case where rounding ties are most likely.
        let mut tris = Vec::new();
        for i in 0..200 {
            for j in 0..200 {
                let (x, y) = (i as f32 * 0.1, j as f32 * 0.1);
                tris.push(Triangle::new(
                    Vec3::new(x, y, 0.0),
                    Vec3::new(x + 0.1, y, 0.0),
                    Vec3::new(x, y + 0.1, 5.0),
                ));
            }
        }
        let mesh = Mesh::new(tris);
        let index = ExtentIndex::build(&mesh);
        let center = mesh.aabb().unwrap().center();
        for deg in [0.0f32, 1e-4, 0.5, 30.0, 90.0, 180.0, 270.0, 359.99] {
            let frame = placement_frame(center, Vec3::splat(1.0), [deg.to_radians(), 0.0, 0.3]);
            assert_eq!(
                index.min_z(&frame).to_bits(),
                brute(&mesh, &frame).to_bits()
            );
            assert_eq!(
                index.max_z(&frame).to_bits(),
                brute_max(&mesh, &frame).to_bits()
            );
        }
    }

    /// On a real sculpt: `ONI_EXTENT_STL=path cargo test --release -p oni-geo
    /// real_mesh -- --ignored --nocapture`. Prints the timings.
    #[test]
    #[ignore]
    fn real_mesh_agrees_and_is_fast() {
        let path = std::env::var("ONI_EXTENT_STL").expect("ONI_EXTENT_STL");
        let mesh = crate::load_stl_bytes(&std::fs::read(path).unwrap()).unwrap();
        let started = std::time::Instant::now();
        let index = ExtentIndex::build(&mesh);
        println!(
            "{} triangles, {} distinct vertices, index built in {:.0} ms",
            mesh.triangles.len(),
            index.points.len(),
            started.elapsed().as_secs_f64() * 1e3
        );
        let center = mesh.aabb().unwrap().center();
        let (mut slow, mut fast) = (0.0f64, 0.0f64);
        for i in 0..200 {
            let a = i as f32 * 0.913;
            let rot = [a.sin() * 3.1, (a * 1.3).cos() * 3.1, a * 0.21];
            let scale = Vec3::new(1.0 + (i % 4) as f32 * 0.25, 1.0, 1.0 + (i % 3) as f32 * 0.5);
            let frame = placement_frame(center, scale, rot);
            let t = std::time::Instant::now();
            let b = brute(&mesh, &frame);
            slow += t.elapsed().as_secs_f64();
            let t = std::time::Instant::now();
            let q = index.min_z(&frame);
            fast += t.elapsed().as_secs_f64();
            assert_eq!(q.to_bits(), b.to_bits(), "case {i}");
            assert_eq!(
                index.max_z(&frame).to_bits(),
                brute_max(&mesh, &frame).to_bits(),
                "case {i}, top"
            );
        }
        println!(
            "per query: walk {:.2} ms, index {:.3} ms",
            slow * 1e3 / 200.0,
            fast * 1e3 / 200.0
        );
    }

    #[test]
    fn an_empty_mesh_has_no_minimum() {
        assert_eq!(
            ExtentIndex::build(&Mesh::default()).min_z(&Mat4::IDENTITY),
            f32::INFINITY
        );
    }
}
