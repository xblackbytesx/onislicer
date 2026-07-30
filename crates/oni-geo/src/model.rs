// SPDX-License-Identifier: AGPL-3.0-or-later
//! A mesh positioned on the build plate, plus the reserved support slot.
//!
//! Plate coordinate convention: X/Y are millimetres from the plate's front-left corner,
//! Z is millimetres up from the plate (build) surface. The slicer bakes world-space triangles
//! from this once and reuses them for every layer.

use crate::mesh::{Aabb, Mesh};
use crate::support::SupportStructure;
use glam::{Mat4, Quat, Vec3};

/// A cylindrical drain hole, as a **world-space** capsule segment `a → b` of radius `radius_mm`. The
/// slicer erases this volume from each layer's bitmap (raster subtraction), connecting a hollow cavity
/// to the outside. `a` sits just outside the surface, `b` inside the cavity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrainHole {
    pub a: Vec3,
    pub b: Vec3,
    pub radius_mm: f32,
}

/// A mesh with a placement transform and an (optional, v1-empty) support structure.
#[derive(Debug, Clone)]
pub struct PositionedModel {
    pub mesh: Mesh,
    pub transform: Mat4,
    /// Reserved for Phase 6. `None` in v1. Pre-supported imported meshes need nothing here.
    pub supports: Option<SupportStructure>,
    /// Inner shell from hollowing, in the **same (local) frame as `mesh`** — so it's transformed by
    /// `transform` alongside the base mesh (unlike `supports.solids`, which are already world-space).
    pub hollow_shell: Option<Mesh>,
    /// Drain holes (world space) to subtract from the sliced layers. Not geometry — `world_triangles`
    /// ignores them; the slicer reads them directly.
    pub drain_holes: Vec<DrainHole>,
}

impl PositionedModel {
    pub fn new(mesh: Mesh) -> Self {
        Self {
            mesh,
            transform: Mat4::IDENTITY,
            supports: None,
            hollow_shell: None,
            drain_holes: Vec::new(),
        }
    }

    pub fn set_transform(&mut self, m: Mat4) {
        self.transform = m;
    }

    /// Compose an additional world-space translation on top of the current transform.
    pub fn translate(&mut self, t: Vec3) {
        self.transform = Mat4::from_translation(t) * self.transform;
    }

    /// Compose a rotation (radians, XYZ Euler) about the model's current placement.
    pub fn rotate_euler(&mut self, x: f32, y: f32, z: f32) {
        self.transform =
            Mat4::from_quat(Quat::from_euler(glam::EulerRot::XYZ, x, y, z)) * self.transform;
    }

    /// Scale, per axis. Pass `Vec3::splat(s)` for a uniform scale; independent components stretch
    /// the model along the plate axes (applied **before** rotation by [`place_on_plate`], so the
    /// factors act on the model's own X/Y/Z, not the world's).
    pub fn scale(&mut self, s: Vec3) {
        self.transform = Mat4::from_scale(s) * self.transform;
    }

    /// World-space bounding box (accounts for rotation/scale), or `None` if the mesh is empty.
    pub fn world_aabb(&self) -> Option<Aabb> {
        let bb = self.mesh.aabb()?;
        let (mn, mx) = (bb.min, bb.max);
        let corners = [
            Vec3::new(mn.x, mn.y, mn.z),
            Vec3::new(mx.x, mn.y, mn.z),
            Vec3::new(mn.x, mx.y, mn.z),
            Vec3::new(mx.x, mx.y, mn.z),
            Vec3::new(mn.x, mn.y, mx.z),
            Vec3::new(mx.x, mn.y, mx.z),
            Vec3::new(mn.x, mx.y, mx.z),
            Vec3::new(mx.x, mx.y, mx.z),
        ];
        let mut out = Aabb::from_point(self.transform.transform_point3(corners[0]));
        for c in corners {
            out.expand(self.transform.transform_point3(c));
        }
        Some(out)
    }

    /// Bake world-space triangles (transform applied once): the base mesh + hollow shell
    /// (transformed) + every realized support solid (already world-space). One flat soup — right
    /// for the viewport/AABB/picking; the slicer uses [`slice_groups`](Self::slice_groups) instead
    /// so overlapping solids union rather than XOR under even-odd fill.
    pub fn world_triangles(&self) -> Vec<[Vec3; 3]> {
        let mut tris = self.base_world_triangles();
        if let Some(sup) = self.supports.as_ref() {
            for m in &sup.solids {
                tris.extend(m.triangles.iter().map(|t| t.vertices));
            }
        }
        tris
    }

    /// The base mesh + hollow inner shell in world space (no supports). They stay one group: the
    /// nested shell must cut the cavity out of the body via even-odd fill.
    fn base_world_triangles(&self) -> Vec<[Vec3; 3]> {
        let xf = |t: &crate::Triangle| {
            [
                self.transform.transform_point3(t.vertices[0]),
                self.transform.transform_point3(t.vertices[1]),
                self.transform.transform_point3(t.vertices[2]),
            ]
        };
        let mut tris: Vec<[Vec3; 3]> = self.mesh.triangles.iter().map(&xf).collect();
        if let Some(shell) = self.hollow_shell.as_ref() {
            tris.extend(shell.triangles.iter().map(&xf));
        }
        tris
    }

    /// Triangle groups for slicing. Group 0 = model + hollow shell (one even-odd region — imported
    /// meshes can't guarantee winding, and the nested shell relies on even-odd to carve the
    /// cavity); every realized support solid follows as its own region. The slicer fills each
    /// group even-odd and **ORs** the results, so the supports' deliberate overlaps — tip
    /// penetration into the model, embedded on-model bases, feet standing in the raft — union into
    /// solid material instead of XOR-cancelling into hollow voids.
    pub fn slice_groups(&self) -> Vec<Vec<[Vec3; 3]>> {
        let mut groups = vec![self.base_world_triangles()];
        if let Some(sup) = self.supports.as_ref() {
            for m in &sup.solids {
                if !m.is_empty() {
                    groups.push(m.triangles.iter().map(|t| t.vertices).collect());
                }
            }
        }
        groups
    }

    /// Translate so the model's lowest point rests on the plate (world z = 0).
    pub fn drop_to_plate(&mut self) {
        if let Some(bb) = self.world_aabb() {
            self.translate(Vec3::new(0.0, 0.0, -bb.min.z));
        }
    }

    /// Center the model in XY over a build area of `build_x` x `build_y` millimetres.
    pub fn center_on_plate(&mut self, build_x: f32, build_y: f32) {
        if let Some(bb) = self.world_aabb() {
            let c = bb.center();
            self.translate(Vec3::new(build_x * 0.5 - c.x, build_y * 0.5 - c.y, 0.0));
        }
    }
}

/// Place a mesh on the plate: scale + rotate about its centroid, drop onto z = 0, then offset (mm).
/// Shared by the GUI and the project format so they agree on the final transform.
///
/// `scale` is **per axis** (`Vec3::splat(s)` = the old uniform behaviour) and is applied **before**
/// the rotation, so its components always stretch the model's own axes — rotating a non-uniformly
/// scaled model turns the stretched shape rather than re-mapping which axis is stretched.
pub fn place_on_plate(mesh: Mesh, scale: Vec3, rot_rad: [f32; 3], offset: Vec3) -> PositionedModel {
    let mut m = PositionedModel::new(mesh);
    if let Some(bb) = m.world_aabb() {
        // Center the bounding-box center at the origin so scale/rotate pivot about the object's
        // center; `drop_to_plate` below re-seats it on the plate afterward.
        m.translate(-bb.center());
    }
    m.scale(scale.max(Vec3::splat(0.0001)));
    m.rotate_euler(rot_rad[0], rot_rad[1], rot_rad[2]);
    m.drop_to_plate();
    m.translate(offset);
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::Triangle;

    fn unit_tri() -> Mesh {
        Mesh::new(vec![Triangle::new(
            Vec3::new(0.0, 0.0, 2.0),
            Vec3::new(1.0, 0.0, 2.0),
            Vec3::new(0.0, 1.0, 5.0),
        )])
    }

    #[test]
    fn drop_to_plate_zeroes_min_z() {
        let mut m = PositionedModel::new(unit_tri());
        m.drop_to_plate();
        let bb = m.world_aabb().unwrap();
        assert!(bb.min.z.abs() < 1e-5);
    }

    /// A box scaled per axis takes each factor on its own dimension, and the result still lands on
    /// the plate. Guards the non-uniform-scale contract `place_on_plate` promises.
    #[test]
    fn place_on_plate_scales_each_axis_independently() {
        let m = place_on_plate(
            box_mesh(Vec3::new(2.0, 4.0, 6.0)),
            Vec3::new(2.0, 0.5, 1.0),
            [0.0; 3],
            Vec3::ZERO,
        );
        let bb = m.world_aabb().unwrap();
        let size = bb.max - bb.min;
        assert!((size.x - 4.0).abs() < 1e-4, "x: {}", size.x);
        assert!((size.y - 2.0).abs() < 1e-4, "y: {}", size.y);
        assert!((size.z - 6.0).abs() < 1e-4, "z: {}", size.z);
        assert!(bb.min.z.abs() < 1e-4, "still seated on the plate");
    }

    /// Scale is applied *before* rotation, so a 90° Z-spin of an X-stretched model turns the
    /// stretched shape (the long side ends up along Y) rather than stretching the world X again.
    #[test]
    fn scale_applies_in_the_models_own_frame() {
        let m = place_on_plate(
            box_mesh(Vec3::new(2.0, 2.0, 2.0)),
            Vec3::new(3.0, 1.0, 1.0),
            [0.0, 0.0, std::f32::consts::FRAC_PI_2],
            Vec3::ZERO,
        );
        let bb = m.world_aabb().unwrap();
        let size = bb.max - bb.min;
        assert!((size.x - 2.0).abs() < 1e-3, "x: {}", size.x);
        assert!((size.y - 6.0).abs() < 1e-3, "y: {}", size.y);
    }

    /// Axis-aligned box of the given size, centered on the origin (12 triangles).
    fn box_mesh(size: Vec3) -> Mesh {
        let h = size * 0.5;
        let c = |x: f32, y: f32, z: f32| Vec3::new(x * h.x, y * h.y, z * h.z);
        let quad =
            |a: Vec3, b: Vec3, d: Vec3, e: Vec3| [Triangle::new(a, b, d), Triangle::new(a, d, e)];
        let mut tris = Vec::new();
        // Six faces, each two triangles (winding is irrelevant to the AABB assertions here).
        tris.extend(quad(
            c(-1.0, -1.0, -1.0),
            c(1.0, -1.0, -1.0),
            c(1.0, 1.0, -1.0),
            c(-1.0, 1.0, -1.0),
        ));
        tris.extend(quad(
            c(-1.0, -1.0, 1.0),
            c(1.0, -1.0, 1.0),
            c(1.0, 1.0, 1.0),
            c(-1.0, 1.0, 1.0),
        ));
        tris.extend(quad(
            c(-1.0, -1.0, -1.0),
            c(1.0, -1.0, -1.0),
            c(1.0, -1.0, 1.0),
            c(-1.0, -1.0, 1.0),
        ));
        tris.extend(quad(
            c(-1.0, 1.0, -1.0),
            c(1.0, 1.0, -1.0),
            c(1.0, 1.0, 1.0),
            c(-1.0, 1.0, 1.0),
        ));
        tris.extend(quad(
            c(-1.0, -1.0, -1.0),
            c(-1.0, 1.0, -1.0),
            c(-1.0, 1.0, 1.0),
            c(-1.0, -1.0, 1.0),
        ));
        tris.extend(quad(
            c(1.0, -1.0, -1.0),
            c(1.0, 1.0, -1.0),
            c(1.0, 1.0, 1.0),
            c(1.0, -1.0, 1.0),
        ));
        Mesh::new(tris)
    }
}
