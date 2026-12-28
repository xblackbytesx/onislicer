// SPDX-License-Identifier: AGPL-3.0-or-later
//! A mesh positioned on the build plate, plus the reserved support slot.
//!
//! Plate coordinate convention: X/Y are millimeters from the plate's front-left corner,
//! Z is millimeters up from the plate (build) surface. The slicer bakes world-space triangles
//! from this once and reuses them for every layer.

use crate::mesh::{Aabb, Mesh};
use crate::support::SupportStructure;
use glam::{Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// A cylindrical drain hole, as a **world-space** capsule segment `a → b` of radius `radius_mm`. The
/// slicer erases this volume from each layer's bitmap (raster subtraction), connecting a hollow cavity
/// to the outside. `a` sits just outside the surface, `b` inside the cavity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrainHole {
    pub a: Vec3,
    pub b: Vec3,
    pub radius_mm: f32,
}

/// A lattice filling a hollowed model's cavity, to stiffen a thin shell without refilling it.
///
/// **Implicit, never a mesh.** MSLA rasterizes every layer anyway, so the lattice is evaluated as a
/// scalar field per pixel at print resolution — a gyroid *mesh* over an organic model would be
/// millions of triangles, while the field is a few lines of arithmetic and is exact at 19 µm rather
/// than limited by any voxel grid. This is the one place resin has it easier than FDM: with no
/// toolpath to plan, an arbitrary shape costs exactly what a simple one costs.
///
/// **Drainage is the constraint that picks the pattern.** Uncured resin has to get out, so the
/// default is a sparse strut lattice that leaves the cavity essentially open. Because the field is
/// applied inside the slicer's compositor, the trap/cup/island detectors voxelize through it for
/// free — an infill that traps resin is caught by the existing pre-flight rather than by the printer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Infill {
    pub pattern: InfillPattern,
    /// Lattice period (mm): the spacing between neighboring struts.
    pub cell_mm: f32,
    /// Strut diameter (mm).
    pub strut_mm: f32,
}

impl Default for Infill {
    fn default() -> Self {
        // Sparse by default: infill raises the per-layer cross-section and therefore peel force,
        // which is the opposite of why the model was hollowed. ~2 % solid at these numbers.
        Self {
            pattern: InfillPattern::Cubic,
            cell_mm: 5.0,
            strut_mm: 1.0,
        }
    }
}

/// Which lattice fills the cavity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfillPattern {
    /// Rods along all three axes meeting at the lattice points. Open in every direction, so resin
    /// drains past it from anywhere — the reason commercial resin slicers ship strut lattices and
    /// not the surface patterns FDM favours.
    #[default]
    Cubic,
}

impl Infill {
    /// Distance between neighboring struts (mm), never zero.
    pub(crate) fn cell(&self) -> f32 {
        self.cell_mm.max(0.1)
    }

    /// Strut radius (mm), always less than half a cell.
    pub(crate) fn radius(&self) -> f32 {
        (self.strut_mm.max(0.01) * 0.5).min(self.cell() * 0.49)
    }

    /// Is local-space point `p` inside a strut?
    ///
    /// Evaluated in the model's **own** frame so rotating or moving the object doesn't reshuffle its
    /// infill. For the cubic lattice: the axis-aligned rods run through every lattice point, so a
    /// point is solid when its distance to the nearest rod centerline — measured in the two axes
    /// perpendicular to that rod — is under the strut radius.
    pub fn is_solid(&self, p: Vec3) -> bool {
        let (a, r) = (self.cell(), self.radius());
        // Distance from each coordinate to the nearest lattice plane.
        let d = |t: f32| (t - a * (t / a).round()).abs();
        let (dx, dy, dz) = (d(p.x), d(p.y), d(p.z));
        let r2 = r * r;
        match self.pattern {
            InfillPattern::Cubic => {
                dy * dy + dz * dz < r2 || dx * dx + dz * dz < r2 || dx * dx + dy * dy < r2
            }
        }
    }

    /// Fraction of the cavity the lattice fills (0–1), for showing the cost of a setting.
    ///
    /// Three mutually-perpendicular rods per cell, minus the double-counted overlaps where they
    /// cross. Approximate — good enough to tell 2 % from 30 % while dragging a slider.
    pub fn solid_fraction(&self) -> f32 {
        let (a, r) = (self.cell(), self.radius());
        let rods = 3.0 * std::f32::consts::PI * r * r * a;
        let overlap = 2.0 * (2.0 * r).powi(3);
        ((rods - overlap) / (a * a * a)).clamp(0.0, 1.0)
    }
}

/// A mesh with a placement transform plus everything attached to it for slicing.
///
/// The heavy parts (`mesh`, `hollow_shell`, `supports`) are **shared, immutable** `Arc`s. A model is
/// rebuilt from the app's scene objects on every edit and handed to background jobs, and undo keeps
/// whole-scene snapshots; owning the triangle data would deep-copy every mesh each time (hundreds
/// of MB per copy on a detailed sculpt). Anything that does need to change geometry builds a new
/// mesh, or goes through `Arc::make_mut`, which copies only when the data is actually shared.
#[derive(Debug, Clone)]
pub struct PositionedModel {
    pub mesh: Arc<Mesh>,
    pub transform: Mat4,
    /// Generated supports + raft (world space). `None` = unsupported; pre-supported imported meshes
    /// need nothing here (their supports are part of `mesh`).
    pub supports: Option<Arc<SupportStructure>>,
    /// Inner shell from hollowing, in the **same (local) frame as `mesh`** — so it's transformed by
    /// `transform` alongside the base mesh (unlike `supports.solids`, which are already world-space).
    pub hollow_shell: Option<Arc<Mesh>>,
    /// Drain holes (world space) to subtract from the sliced layers. Not geometry — `world_triangles`
    /// ignores them; the slicer reads them directly.
    pub drain_holes: Vec<DrainHole>,
    /// Lattice filling the hollow cavity. Like the drain holes this is *not* geometry — the slicer
    /// evaluates it per pixel (see [`Infill`]), so it needs a `hollow_shell` to have a cavity to
    /// fill and is ignored on a solid model.
    pub infill: Option<Infill>,
}

impl PositionedModel {
    pub fn new(mesh: impl Into<Arc<Mesh>>) -> Self {
        Self {
            mesh: mesh.into(),
            transform: Mat4::IDENTITY,
            supports: None,
            hollow_shell: None,
            drain_holes: Vec::new(),
            infill: None,
        }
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

    /// World-space bounding box of the **base mesh** (accounts for rotation/scale), or `None` if the
    /// mesh is empty. Supports/raft are excluded — [`full_world_aabb`](crate::full_world_aabb)-style
    /// callers that need them go through `world_triangles`.
    ///
    /// Measured over the transformed **vertices**, not the eight corners of the local box. Those
    /// agree only for a mesh that fills its own corners; rotate anything else and the corner box is
    /// strictly larger — a 45°-rotated octahedron reported **twice** its real height. That error was
    /// not cosmetic: it inflated the print height (so the layer count and time estimate with it) and,
    /// because [`drop_to_plate`](Self::drop_to_plate) zeroes the reported minimum, left rotated models
    /// hovering millimeters above the plate. Both are regression-tested below.
    ///
    /// The cost is one pass over the triangles. `place_on_plate` calls this once, after the rotation;
    /// its earlier centering step reads the local `Mesh::aabb` directly, since the transform is still
    /// identity there and the two are identical.
    pub fn world_aabb(&self) -> Option<Aabb> {
        let mut verts = self
            .mesh
            .triangles
            .iter()
            .flat_map(|t| t.vertices)
            .map(|v| self.transform.transform_point3(v));
        let mut out = Aabb::from_point(verts.next()?);
        for v in verts {
            out.expand(v);
        }
        Some(out)
    }

    /// Bake world-space triangles (transform applied once): the base mesh + hollow shell
    /// (transformed) + every realized support solid (already world-space). One flat soup — right
    /// for the viewport/AABB/picking; the slicer takes the body, shell and support solids
    /// separately instead, so overlapping solids union rather than cancel.
    pub fn world_triangles(&self) -> Vec<[Vec3; 3]> {
        let mut tris = self.base_world_triangles();
        if let Some(sup) = self.supports.as_ref() {
            for m in &sup.solids {
                tris.extend(m.triangles.iter().map(|t| t.vertices));
            }
        }
        tris
    }

    /// The **outer** mesh alone in world space — no hollow shell, no supports.
    ///
    /// This is the surface a tool can physically reach. The hollow shell is geometry sealed inside
    /// the part, so anything that acts on a surface the user has to touch (removing a support, say)
    /// wants this rather than [`world_triangles`](Self::world_triangles).
    pub fn outer_world_triangles(&self) -> Vec<[Vec3; 3]> {
        self.mesh
            .triangles
            .iter()
            .map(|t| {
                [
                    self.transform.transform_point3(t.vertices[0]),
                    self.transform.transform_point3(t.vertices[1]),
                    self.transform.transform_point3(t.vertices[2]),
                ]
            })
            .collect()
    }

    /// The base mesh + hollow inner shell in world space (no supports).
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

    /// The hollow inner shell alone in world space; empty when the model is not hollowed.
    pub fn shell_world_triangles(&self) -> Vec<[Vec3; 3]> {
        let Some(shell) = self.hollow_shell.as_ref() else {
            return Vec::new();
        };
        shell
            .triangles
            .iter()
            .map(|t| {
                [
                    self.transform.transform_point3(t.vertices[0]),
                    self.transform.transform_point3(t.vertices[1]),
                    self.transform.transform_point3(t.vertices[2]),
                ]
            })
            .collect()
    }

    /// How the slicer must fill the model's own mesh ([`outer_world_triangles`](Self::outer_world_triangles)):
    /// `None` = everywhere by winding number.
    ///
    /// A consistently wound surface is filled by **winding number**: a point is solid when the
    /// surfaces around it do not cancel out, so shells that overlap or nest (kitbashed parts, an
    /// eye inside a head, raised lettering on a base, supports baked into a pre-supported file)
    /// union into solid material, while a cavity modeled with inward-facing walls still comes out
    /// empty. Where a shell's faces disagree about which side is outside, there is no meaningful
    /// winding number, so on the layers crossing such faces that shell is filled **even-odd**,
    /// which ignores orientation (overlaps within it cancel there; repairing the mesh unifies the
    /// winding). The two rules are combined by union. See
    /// [`WindingFaults`](crate::repair::WindingFaults).
    pub fn body_winding_faults(&self) -> Option<&crate::repair::WindingFaults> {
        self.mesh.winding_faults()
    }

    /// Every realized support solid in world space, one triangle list per solid. The slicer fills
    /// each as its own region and **ORs** the results with the model, so the supports' deliberate
    /// overlaps (tip penetration into the model, embedded on-model bases, feet standing in the
    /// raft) union into solid material instead of canceling into voids.
    pub fn support_solid_triangles(&self) -> Vec<Vec<[Vec3; 3]>> {
        let Some(sup) = self.supports.as_ref() else {
            return Vec::new();
        };
        sup.solids
            .iter()
            .filter(|m| !m.is_empty())
            .map(|m| m.triangles.iter().map(|t| t.vertices).collect())
            .collect()
    }

    /// Cured-resin volume in mm³: the model's solid volume **minus** any hollow cavity, **plus**
    /// every realized support solid. What actually gets exposed, so it's what the resin estimate and
    /// the figure written into the output file both need.
    ///
    /// The local mesh's signed volume is scaled by `|det(transform)|` — the exact volume factor of
    /// any affine transform, which handles per-axis scale without needing to know the factors. The
    /// support solids are already world-space, so they're summed as-is.
    ///
    /// Absolute values throughout: an imported STL may be wound inside out as a whole, which the
    /// slicer fills all the same. Shells that overlap inside one mesh are counted twice here,
    /// while the slicer prints their union once, so the figure runs high for such a mesh.
    pub fn cured_volume_mm3(&self) -> f32 {
        let scale = self.transform.determinant().abs();
        let solid = self.mesh.signed_volume().abs() * scale;
        let cavity = self
            .hollow_shell
            .as_ref()
            .map(|m| m.signed_volume().abs() * scale)
            .unwrap_or(0.0);
        let supports = self
            .supports
            .as_ref()
            .map(|s| s.solids.iter().map(|m| m.signed_volume().abs()).sum())
            .unwrap_or(0.0);
        // A lattice cures a fraction of the cavity back in. `solid_fraction` is the periodic cell's
        // average, which is what the cavity's many cells average out to — good to a boundary cell.
        let infill = match (self.infill, self.hollow_shell.as_ref()) {
            (Some(f), Some(_)) => cavity * f.solid_fraction(),
            _ => 0.0,
        };
        (solid - cavity).max(0.0) + infill + supports
    }

    /// Translate so the model's lowest point rests on the plate (world z = 0).
    pub fn drop_to_plate(&mut self) {
        if let Some(bb) = self.world_aabb() {
            self.translate(Vec3::new(0.0, 0.0, -bb.min.z));
        }
    }

    /// Center the model in XY over a build area of `build_x` x `build_y` millimeters.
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
/// `scale` is **per axis** (`Vec3::splat(s)` = the old uniform behavior) and is applied **before**
/// the rotation, so its components always stretch the model's own axes — rotating a non-uniformly
/// scaled model turns the stretched shape rather than re-mapping which axis is stretched.
pub fn place_on_plate(
    mesh: impl Into<Arc<Mesh>>,
    scale: Vec3,
    rot_rad: [f32; 3],
    offset: Vec3,
) -> PositionedModel {
    let mesh = mesh.into();
    let transform = placement_transform(&mesh, scale, rot_rad, offset);
    PositionedModel {
        transform,
        ..PositionedModel::new(mesh)
    }
}

/// The transform [`place_on_plate`] would give `mesh`, without building a [`PositionedModel`].
///
/// For callers that only need the matrix (mapping a click into the object's frame, placing a
/// marker): it still costs one pass over the vertices, since seating the model on the plate depends
/// on its rotated extent, but it never touches anything else.
pub fn placement_transform(mesh: &Mesh, scale: Vec3, rot_rad: [f32; 3], offset: Vec3) -> Mat4 {
    // Center the bounding-box center at the origin so scale/rotate pivot about the object's center.
    // The local box is the right one to read: nothing has been applied yet.
    let center = mesh.aabb().map(|bb| bb.center()).unwrap_or(Vec3::ZERO);
    let m = placement_frame(center, scale, rot_rad);
    seated(m, seat_drop(mesh, &m), offset)
}

/// [`placement_transform`] before it is dropped onto the plate and moved: scale and rotate about
/// `center` (the mesh's bounding-box center, in its own frame).
pub fn placement_frame(center: Vec3, scale: Vec3, rot_rad: [f32; 3]) -> Mat4 {
    let rot = Quat::from_euler(glam::EulerRot::XYZ, rot_rad[0], rot_rad[1], rot_rad[2]);
    Mat4::from_quat(rot)
        * Mat4::from_scale(scale.max(Vec3::splat(0.0001)))
        * Mat4::from_translation(-center)
}

/// How far `frame` (from [`placement_frame`]) must be raised to put the mesh's lowest
/// **transformed vertex** at z = 0 (see `world_aabb` for why the corners of the local box would
/// seat a rotated model too high). Walks every vertex, so callers that move a model often cache
/// it: it depends only on the mesh, scale and rotation, never on where the model is moved to.
///
/// With the mesh's extent index built ([`Mesh::build_extent_index`]) the answer is the same f32,
/// found in microseconds instead of a walk over every vertex.
pub fn seat_drop(mesh: &Mesh, frame: &Mat4) -> f32 {
    let min_z = match mesh.extent_index() {
        Some(index) => index.min_z(frame),
        None => mesh
            .triangles
            .iter()
            .flat_map(|t| t.vertices)
            .map(|v| frame.transform_point3(v).z)
            .fold(f32::INFINITY, f32::min),
    };
    if min_z.is_finite() {
        -min_z
    } else {
        0.0
    }
}

/// The full placement from its parts: `frame`, raised by `drop` (see [`seat_drop`]), moved by
/// `offset`.
pub fn seated(frame: Mat4, drop: f32, offset: Vec3) -> Mat4 {
    Mat4::from_translation(offset + Vec3::new(0.0, 0.0, drop)) * frame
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

    /// Volume must follow the transform's determinant, so a non-uniformly scaled model reports the
    /// volume it will actually cure — and a hollow cavity comes back off it.
    #[test]
    fn cured_volume_tracks_scale_and_hollowing() {
        let outer = box_mesh(Vec3::splat(10.0)); // 1000 mm³
        let mut m = place_on_plate(outer, Vec3::ONE, [0.0; 3], Vec3::ZERO);
        assert!((m.cured_volume_mm3() - 1000.0).abs() < 1e-2);

        // 2 × 1 × 3 per-axis scale ⇒ 6× the volume.
        let scaled = place_on_plate(
            box_mesh(Vec3::splat(10.0)),
            Vec3::new(2.0, 1.0, 3.0),
            [0.0; 3],
            Vec3::ZERO,
        );
        assert!(
            (scaled.cured_volume_mm3() - 6000.0).abs() < 1.0,
            "got {}",
            scaled.cured_volume_mm3()
        );

        // A nested shell is a cavity, not more material: 1000 − 216 = 784 mm³ of wall.
        m.hollow_shell = Some(box_mesh(Vec3::splat(6.0)).into());
        assert!(
            (m.cured_volume_mm3() - 784.0).abs() < 1e-2,
            "got {}",
            m.cured_volume_mm3()
        );

        // Infill cures part of that cavity back in, so it must not read as free volume.
        m.infill = Some(Infill::default());
        let f = Infill::default().solid_fraction();
        assert!(f > 0.0 && f < 1.0, "fraction out of range: {f}");
        assert!(
            (m.cured_volume_mm3() - (784.0 + 216.0 * f)).abs() < 1e-2,
            "got {}",
            m.cured_volume_mm3()
        );
        m.infill = None;

        // Supports are world-space and add on top.
        m.supports = Some(
            crate::support::SupportStructure {
                solids: vec![box_mesh(Vec3::splat(2.0))], // 8 mm³
                ..Default::default()
            }
            .into(),
        );
        assert!((m.cured_volume_mm3() - 792.0).abs() < 1e-2);
    }

    /// An octahedron inscribed in a `size` box: its geometry touches only the six face centers, so
    /// the box's **corners** are far outside the solid. Rotating it is what separates a true
    /// world-space AABB from the AABB of the transformed local box.
    fn octahedron(size: Vec3) -> Mesh {
        let h = size * 0.5;
        let (px, nx) = (Vec3::new(h.x, 0.0, 0.0), Vec3::new(-h.x, 0.0, 0.0));
        let (py, ny) = (Vec3::new(0.0, h.y, 0.0), Vec3::new(0.0, -h.y, 0.0));
        let (pz, nz) = (Vec3::new(0.0, 0.0, h.z), Vec3::new(0.0, 0.0, -h.z));
        Mesh::new(vec![
            Triangle::new(px, py, pz),
            Triangle::new(py, nx, pz),
            Triangle::new(nx, ny, pz),
            Triangle::new(ny, px, pz),
            Triangle::new(py, px, nz),
            Triangle::new(nx, py, nz),
            Triangle::new(ny, nx, nz),
            Triangle::new(px, ny, nz),
        ])
    }

    /// `world_aabb` must bound the **geometry**, not the transformed local box.
    ///
    /// Transforming the eight corners of the local AABB is only exact for a mesh that fills those
    /// corners. Rotate anything else — an organic model, or this octahedron — and the corner box is
    /// strictly larger, which inflates the print height (and so the layer count and the time
    /// estimate) and drops the model onto the plate too high.
    #[test]
    fn world_aabb_bounds_the_geometry_not_the_transformed_box() {
        let mut m = PositionedModel::new(octahedron(Vec3::splat(10.0)));
        m.rotate_euler(std::f32::consts::FRAC_PI_4, 0.0, 0.0);
        let bb = m.world_aabb().unwrap();

        // Rotating an octahedron 45° about X: its ±Y and ±Z tips swing to z = ±5·cos45 ≈ ±3.536,
        // so the true height is ~7.07 mm, not the 14.14 mm the rotated corner box spans.
        let height = bb.max.z - bb.min.z;
        assert!(
            (height - 7.071).abs() < 0.01,
            "expected the geometry's ~7.07 mm height, got {height}"
        );

        // Every vertex must actually be inside the reported box.
        for t in &m.mesh.triangles {
            for v in t.vertices {
                let w = m.transform.transform_point3(v);
                assert!(
                    w.z >= bb.min.z - 1e-4 && w.z <= bb.max.z + 1e-4,
                    "vertex {w:?} outside reported z range {}..{}",
                    bb.min.z,
                    bb.max.z
                );
            }
        }
    }

    /// The same error seats a rotated model too high: `drop_to_plate` zeroes the *reported* minimum,
    /// so an inflated box leaves the real geometry hovering above z = 0.
    #[test]
    fn drop_to_plate_seats_rotated_geometry_on_the_plate() {
        let m = place_on_plate(
            octahedron(Vec3::splat(10.0)),
            Vec3::ONE,
            [std::f32::consts::FRAC_PI_4, 0.0, 0.0],
            Vec3::ZERO,
        );
        let lowest = m
            .mesh
            .triangles
            .iter()
            .flat_map(|t| t.vertices)
            .map(|v| m.transform.transform_point3(v).z)
            .fold(f32::INFINITY, f32::min);
        assert!(
            lowest.abs() < 1e-3,
            "rotated model floats {lowest} mm above the plate"
        );
    }

    /// Axis-aligned box of the given size, centered on the origin (12 triangles).
    ///
    /// Wound **consistently outward**, so `signed_volume` on it is meaningful — the volume tests
    /// depend on that, and a mesh with arbitrary winding would silently give a wrong magnitude
    /// rather than fail loudly.
    fn box_mesh(size: Vec3) -> Mesh {
        let h = size * 0.5;
        let c = |x: f32, y: f32, z: f32| Vec3::new(x * h.x, y * h.y, z * h.z);
        // Each face listed counter-clockwise as seen from **outside** the box.
        let faces = [
            // -Z (seen from below) and +Z
            [
                c(-1.0, -1.0, -1.0),
                c(-1.0, 1.0, -1.0),
                c(1.0, 1.0, -1.0),
                c(1.0, -1.0, -1.0),
            ],
            [
                c(-1.0, -1.0, 1.0),
                c(1.0, -1.0, 1.0),
                c(1.0, 1.0, 1.0),
                c(-1.0, 1.0, 1.0),
            ],
            // -Y and +Y
            [
                c(-1.0, -1.0, -1.0),
                c(1.0, -1.0, -1.0),
                c(1.0, -1.0, 1.0),
                c(-1.0, -1.0, 1.0),
            ],
            [
                c(-1.0, 1.0, -1.0),
                c(-1.0, 1.0, 1.0),
                c(1.0, 1.0, 1.0),
                c(1.0, 1.0, -1.0),
            ],
            // -X and +X
            [
                c(-1.0, -1.0, -1.0),
                c(-1.0, -1.0, 1.0),
                c(-1.0, 1.0, 1.0),
                c(-1.0, 1.0, -1.0),
            ],
            [
                c(1.0, -1.0, -1.0),
                c(1.0, 1.0, -1.0),
                c(1.0, 1.0, 1.0),
                c(1.0, -1.0, 1.0),
            ],
        ];
        let mut tris = Vec::new();
        for [a, b, c2, d] in faces {
            tris.push(Triangle::new(a, b, c2));
            tris.push(Triangle::new(a, c2, d));
        }
        Mesh::new(tris)
    }
}
