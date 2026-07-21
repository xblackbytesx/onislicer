// SPDX-License-Identifier: AGPL-3.0-or-later
//! Triangle meshes and axis-aligned bounding boxes.

use glam::{Mat4, Vec3};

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
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mesh {
    pub triangles: Vec<Triangle>,
}

impl Mesh {
    pub fn new(triangles: Vec<Triangle>) -> Self {
        Self { triangles }
    }

    pub fn is_empty(&self) -> bool {
        self.triangles.is_empty()
    }

    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// Bounding box, or `None` for an empty mesh.
    pub fn aabb(&self) -> Option<Aabb> {
        let mut iter = self.triangles.iter();
        let first = iter.next()?;
        let mut bb = Aabb::from_point(first.vertices[0]);
        for t in self.triangles.iter() {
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
