// SPDX-License-Identifier: AGPL-3.0-or-later
//! Triangle meshes and axis-aligned bounding boxes.

use glam::{Mat4, Vec3};
use std::sync::OnceLock;

/// A single triangle with its (geometric) face normal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Triangle {
    pub vertices: [Vec3; 3],
    /// Geometric normal (normalized). Recomputed from winding; the STL-provided normal is ignored.
    pub normal: Vec3,
}

impl Triangle {
    pub fn new(a: Vec3, b: Vec3, c: Vec3) -> Self {
        let normal = (b - a).cross(c - a).normalize_or_zero();
        Self {
            vertices: [a, b, c],
            normal,
        }
    }

    #[inline]
    pub fn z_min(&self) -> f32 {
        self.vertices[0]
            .z
            .min(self.vertices[1].z)
            .min(self.vertices[2].z)
    }

    #[inline]
    pub fn z_max(&self) -> f32 {
        self.vertices[0]
            .z
            .max(self.vertices[1].z)
            .max(self.vertices[2].z)
    }

    /// Apply an affine transform to the triangle, recomputing the normal.
    pub fn transformed(&self, m: &Mat4) -> Triangle {
        Triangle::new(
            m.transform_point3(self.vertices[0]),
            m.transform_point3(self.vertices[1]),
            m.transform_point3(self.vertices[2]),
        )
    }

    /// Surface area of the triangle.
    #[inline]
    pub fn area(&self) -> f32 {
        (self.vertices[1] - self.vertices[0])
            .cross(self.vertices[2] - self.vertices[0])
            .length()
            * 0.5
    }
}

/// A triangle-soup mesh (as produced by STL).
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub triangles: Vec<Triangle>,
    /// Cached answer to [`Mesh::is_consistently_wound`]. Finding it needs a weld + adjacency pass,
    /// and the slicer asks every time it is built, so it is computed once per mesh.
    ///
    /// Meshes are immutable once shared (see `PositionedModel`), which is what keeps this valid.
    /// Code that edits `triangles` in place on a mesh that may already have been asked must build a
    /// new mesh with [`Mesh::new`] instead.
    wound: OnceLock<bool>,
    /// Cached answer to [`Mesh::winding_faults`]; computed only for a mesh that is not
    /// consistently wound, under the same immutability rule as `wound`.
    faults: OnceLock<Option<crate::repair::WindingFaults>>,
    /// The ray index, once someone has built it (see [`Mesh::build_ray_index`]).
    pub(crate) rays: OnceLock<crate::bvh::Bvh>,
    /// The lowest-point index, once someone has built it (see [`Mesh::build_extent_index`]).
    pub(crate) extent: OnceLock<crate::extent::ExtentIndex>,
}

/// Two meshes are equal when their triangles are; whether the winding answer happens to be cached
/// yet says nothing about the geometry.
impl PartialEq for Mesh {
    fn eq(&self, other: &Self) -> bool {
        self.triangles == other.triangles
    }
}

impl Mesh {
    /// The mesh's distinct corner positions (equal bit for bit), and for every corner, triangle by
    /// triangle, which of them it is: `points[corners[t * 3 + k]] == triangles[t].vertices[k]`,
    /// bit for bit. Points come in order of their bits. A corner that is not finite gets a point
    /// of its own: it never equals anything, not even a copy of itself.
    pub fn indexed(&self) -> (Vec<Vec3>, Vec<u32>) {
        let n = self.triangles.len() * 3;
        assert!(n <= u32::MAX as usize, "too many corners");
        let corner = |i: usize| self.triangles[i / 3].vertices[i % 3];
        // One integer per corner, its bits then its index, so the sort compares single integers.
        let mut order: Vec<u128> = (0..n)
            .map(|i| {
                let v = corner(i);
                (v.x.to_bits() as u128) << 96
                    | (v.y.to_bits() as u128) << 64
                    | (v.z.to_bits() as u128) << 32
                    | i as u128
            })
            .collect();
        order.sort_unstable();
        let mut points = Vec::new();
        let mut corners = vec![0u32; n];
        let mut last: Option<u128> = None;
        for key in order {
            let (bits, i) = (key >> 32, key as u32 as usize);
            let v = corner(i);
            if last != Some(bits) || !v.is_finite() {
                points.push(v);
                last = Some(bits);
            }
            corners[i] = points.len() as u32 - 1;
        }
        (points, corners)
    }

    pub fn new(triangles: Vec<Triangle>) -> Self {
        Self {
            triangles,
            wound: OnceLock::new(),
            faults: OnceLock::new(),
            rays: OnceLock::new(),
            extent: OnceLock::new(),
        }
    }

    /// Where the slicer cannot trust this mesh's winding number: the shells with faces that
    /// disagree about which side is outside, and those faces (see
    /// [`WindingFaults`](crate::repair::WindingFaults)). `None` when the whole mesh is consistently
    /// wound. Computed on first use and cached.
    pub fn winding_faults(&self) -> Option<&crate::repair::WindingFaults> {
        if self.is_consistently_wound() {
            return None;
        }
        self.faults
            .get_or_init(|| crate::repair::winding_faults(self))
            .as_ref()
    }

    /// Whether every pair of neighboring faces agrees on which side is outside (no flipped
    /// faces). Computed on first use and cached.
    ///
    /// A consistently wound mesh is filled by **winding number**, so shells that overlap or sit
    /// inside one another union into solid material. Otherwise [`Mesh::winding_faults`] says where
    /// the winding number is lost and the slicer fills even-odd (see `oni_slice::CpuSlicer`).
    pub fn is_consistently_wound(&self) -> bool {
        *self
            .wound
            .get_or_init(|| crate::repair::consistently_wound(self))
    }

    /// Record the winding answer when a pass that already welded the mesh found it for free.
    pub(crate) fn seed_consistently_wound(&self, consistent: bool) {
        let _ = self.wound.set(consistent);
    }

    pub fn is_empty(&self) -> bool {
        self.triangles.is_empty()
    }

    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// Bounding box, or `None` for an empty mesh.
    pub fn aabb(&self) -> Option<Aabb> {
        let first = self.triangles.first()?;
        let mut bb = Aabb::from_point(first.vertices[0]);
        for t in &self.triangles {
            for v in t.vertices {
                bb.expand(v);
            }
        }
        Some(bb)
    }

    /// Return a copy with `m` applied to every triangle.
    pub fn transformed(&self, m: &Mat4) -> Mesh {
        Mesh {
            triangles: self.triangles.iter().map(|t| t.transformed(m)).collect(),
            // An affine map keeps neighbors agreeing (a mirror flips every face together).
            wound: self.wound.clone(),
            // Shells and their orientation relative to each other survive it too.
            faults: self.faults.clone(),
            // Positions changed: the index is for the old ones.
            rays: OnceLock::new(),
            extent: OnceLock::new(),
        }
    }

    /// The mirror image, by negating coordinate `axis` (0, 1 or 2) and turning every triangle
    /// round, so the outside stays outside. Negating rounds nothing: mirroring twice gives back
    /// the same mesh, and corners that met still meet.
    pub fn mirrored(&self, axis: usize) -> Mesh {
        let flip = |mut v: Vec3| {
            v[axis] = -v[axis];
            v
        };
        Mesh {
            triangles: self
                .triangles
                .iter()
                .map(|t| Triangle {
                    vertices: [
                        flip(t.vertices[0]),
                        flip(t.vertices[2]),
                        flip(t.vertices[1]),
                    ],
                    normal: flip(t.normal),
                })
                .collect(),
            // Every face turns round together, so what agreed still agrees.
            wound: self.wound.clone(),
            faults: self.faults.clone(),
            rays: OnceLock::new(),
            extent: OnceLock::new(),
        }
    }

    /// Signed volume enclosed by the mesh — the tetrahedron/divergence sum `Σ v0·(v1×v2) / 6`
    /// (accumulated in `f64` so a large watertight mesh doesn't lose precision). For a watertight
    /// mesh the **magnitude** is the enclosed volume; the sign follows the winding, so callers
    /// wanting a positive volume take `.abs()`. Rotation/translation-invariant, scales with det —
    /// so `mesh.signed_volume() * scale³` is the volume at a uniform scale without transforming.
    pub fn signed_volume(&self) -> f32 {
        let mut v = 0.0f64;
        for t in &self.triangles {
            let a = t.vertices[0].as_dvec3();
            let b = t.vertices[1].as_dvec3();
            let c = t.vertices[2].as_dvec3();
            v += a.dot(b.cross(c));
        }
        (v / 6.0) as f32
    }
}

/// Axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub fn from_point(p: Vec3) -> Self {
        Self { min: p, max: p }
    }

    pub fn expand(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    pub fn union(mut self, other: &Aabb) -> Aabb {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        self
    }

    pub fn size(&self) -> Vec3 {
        self.max - self.min
    }

    pub fn center(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triangle_normal_points_up_for_ccw() {
        let t = Triangle::new(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        );
        assert!(t.normal.z > 0.9);
    }

    /// A mirror image keeps the outside outside, and mirroring twice changes nothing at all.
    #[test]
    fn mirroring_is_exact_and_keeps_the_outside_out() {
        let m = crate::Primitive::Cone
            .build(17.3)
            .transformed(&Mat4::from_translation(Vec3::new(3.1, -7.7, 0.3)));
        for axis in 0..3 {
            let other = m.mirrored(axis);
            assert!((other.signed_volume() - m.signed_volume()).abs() < 1e-2);
            assert!(other.signed_volume() > 0.0);
            assert!(other.is_consistently_wound());
            let (a, b) = (m.aabb().unwrap(), other.aabb().unwrap());
            assert_eq!(b.center()[axis], -a.center()[axis]);
            for t in &other.triangles {
                let fresh = Triangle::new(t.vertices[0], t.vertices[1], t.vertices[2]);
                assert!((fresh.normal - t.normal).length() < 1e-5);
            }
            // The second turn swaps the same two corners back.
            assert_eq!(other.mirrored(axis), m);
        }
    }

    #[test]
    fn mesh_aabb() {
        let m = Mesh::new(vec![Triangle::new(
            Vec3::new(-1.0, -2.0, 0.0),
            Vec3::new(3.0, 0.0, 5.0),
            Vec3::new(0.0, 4.0, -1.0),
        )]);
        let bb = m.aabb().unwrap();
        assert_eq!(bb.min, Vec3::new(-1.0, -2.0, -1.0));
        assert_eq!(bb.max, Vec3::new(3.0, 4.0, 5.0));
    }
}
