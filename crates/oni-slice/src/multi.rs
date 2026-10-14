// SPDX-License-Identifier: AGPL-3.0-or-later
//! Slices several positioned models as a **union**: each is sliced independently and the layers
//! are OR-composited (a pixel is cured if any object cures it). Unlike merging triangles and
//! even-odd filling, this stays correct when objects touch or overlap. Objects whose Z range
//! doesn't include a layer are skipped (culled).

use crate::bitmap::LayerBitmap;
use crate::cpu::CpuSlicer;
use crate::slicer::{SliceError, SliceParams, SlicedLayer, Slicer, SlicerCaps};
use crate::timings::SliceTimings;
use glam::Vec3;
use oni_geo::{DrainHole, PositionedModel};
use std::sync::Arc;

pub struct MultiSlicer {
    slicers: Vec<CpuSlicer>,
    /// Drain holes from every model (world space), subtracted from each composited layer.
    drain_holes: Vec<DrainHole>,
    z_min: f32,
    z_max: f32,
    /// One timing accumulator shared by every sub-slicer, so the totals cover the whole run.
    timings: Arc<SliceTimings>,
}

impl MultiSlicer {
    pub fn new(models: &[PositionedModel]) -> Self {
        let timings = Arc::new(SliceTimings::default());
        let slicers: Vec<CpuSlicer> = models
            .iter()
            .map(|m| {
                let mut s = CpuSlicer::new(m);
                s.timings = timings.clone();
                s
            })
            .collect();
        let drain_holes: Vec<DrainHole> = models
            .iter()
            .flat_map(|m| m.drain_holes.iter().copied())
            .collect();
        let mut z_min = f32::INFINITY;
        let mut z_max = f32::NEG_INFINITY;
        for s in &slicers {
            let (a, b) = s.z_extent_mm();
            z_min = z_min.min(a);
            z_max = z_max.max(b);
        }
        if slicers.is_empty() {
            z_min = 0.0;
            z_max = 0.0;
        }
        Self {
            slicers,
            drain_holes,
            z_min,
            z_max,
            timings,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.slicers.is_empty()
    }

    /// Per-phase timers shared by all sub-slicers (a measurement aid; CPU-time summed over threads).
    pub fn timings(&self) -> &Arc<SliceTimings> {
        &self.timings
    }

    /// Total world-space triangles scanned per layer across all objects (incl. supports + hollow).
    pub fn triangle_count(&self) -> usize {
        self.slicers.iter().map(|s| s.triangle_count()).sum()
    }
}

impl Slicer for MultiSlicer {
    fn z_extent_mm(&self) -> (f32, f32) {
        (self.z_min, self.z_max)
    }

    fn slice_layer(&self, z_index: u32, params: &SliceParams) -> Result<SlicedLayer, SliceError> {
        if params.layer_height_um == 0 {
            return Err(SliceError::InvalidParams("layer height is zero".into()));
        }
        let plane_z = (z_index as f32 + 0.5) * params.layer_height_mm();
        // Every object ORs straight into one frame: one panel-sized buffer per layer however many
        // objects share the plate.
        let mut bitmap = LayerBitmap::new(params.resolution.x, params.resolution.y);
        for s in &self.slicers {
            let (zmin, zmax) = s.z_extent_mm();
            if plane_z < zmin || plane_z > zmax {
                continue; // object not present on this layer
            }
            s.rasterize_into(plane_z, params, &mut bitmap);
        }
        // Drain holes carve through the composited bitmap (so a hole can't be re-filled by another
        // object's union). This has to happen **before** the mirror: the holes are world-space
        // capsules mapped with `world_to_pixel`, so on a mirrored panel (every Elegoo printer is
        // MirrorX) carving after the flip punched them through the opposite side of the plate and
        // left the cavity sealed.
        if !self.drain_holes.is_empty() {
            erase_drain_holes(&mut bitmap, plane_z, params, &self.drain_holes);
        }
        // X/Y size compensation, last and on the **composited** layer — same reasoning as the drain
        // holes above. Compensating each object separately and then unioning would pull both back
        // from a shared boundary and carve a false seam where two parts touch
        // (`erode(A) ∪ erode(B) ⊊ erode(A ∪ B)`). Running it after the holes is deliberate too: a
        // shrink of the solid correctly *enlarges* every hole, which is the fix users are after.
        let (rx, ry) = compensation_radii(params);
        bitmap.compensate(rx, ry);
        // The optical mirror, once, on the finished frame.
        bitmap.mirror(params.mirror);
        Ok(SlicedLayer {
            index: z_index,
            z_um: z_index
                .saturating_add(1)
                .saturating_mul(params.layer_height_um),
            bitmap,
        })
    }

    fn capabilities(&self) -> SlicerCaps {
        SlicerCaps {
            grayscale: true,
            gpu: false,
            max_resolution: None,
        }
    }
}

/// Convert `SliceParams::xy_compensation_mm` into signed **pixel** radii, one per axis, using that
/// axis's real pixel pitch — so a non-square panel (e.g. the Saturn 4 Ultra's 19 × 24 µm) gets the
/// correct count on each axis for the same physical offset. Rounds to the nearest whole pixel, which
/// is the finest the hardware can express; a value under half a pixel rounds to 0 (no-op).
pub(crate) fn compensation_radii(params: &SliceParams) -> (i32, i32) {
    let px = |mm: f32, pitch_um: f32| -> i32 {
        if pitch_um <= 0.0 || mm == 0.0 {
            return 0;
        }
        let pixels = mm * 1000.0 / pitch_um;
        pixels.round() as i32
    };
    (
        px(params.xy_compensation_mm[0], params.pixel_size_um.0),
        px(params.xy_compensation_mm[1], params.pixel_size_um.1),
    )
}

/// Erase (set to 0) every pixel of `bm` whose world point at height `plane_z` lies within a drain
/// hole's capsule. Bounded to each hole's XY bounding box → cheap.
fn erase_drain_holes(
    bm: &mut LayerBitmap,
    plane_z: f32,
    params: &SliceParams,
    holes: &[DrainHole],
) {
    let (mx, my) = params.pixel_mm();
    if mx <= 0.0 || my <= 0.0 || bm.width == 0 || bm.height == 0 {
        return;
    }
    let (ox, oy) = (params.plate_origin_mm.x, params.plate_origin_mm.y);
    for h in holes {
        let r = h.radius_mm.max(0.0);
        if plane_z < h.a.z.min(h.b.z) - r || plane_z > h.a.z.max(h.b.z) + r {
            continue; // hole doesn't reach this layer
        }
        // World XY bbox of the capsule → pixel range.
        let to_px = |w: f32, o: f32, m: f32| (w - o) / m;
        let px0 = to_px(h.a.x.min(h.b.x) - r, ox, mx).floor();
        let px1 = to_px(h.a.x.max(h.b.x) + r, ox, mx).ceil();
        let py0 = to_px(h.a.y.min(h.b.y) - r, oy, my).floor();
        let py1 = to_px(h.a.y.max(h.b.y) + r, oy, my).ceil();
        let px0 = px0.max(0.0) as u32;
        let py0 = py0.max(0.0) as u32;
        let px1 = (px1.max(0.0) as u32).min(bm.width - 1);
        let py1 = (py1.max(0.0) as u32).min(bm.height - 1);
        let r2 = r * r;
        for py in py0..=py1 {
            for px in px0..=px1 {
                let p = Vec3::new(
                    ox + (px as f32 + 0.5) * mx,
                    oy + (py as f32 + 0.5) * my,
                    plane_z,
                );
                if (p - closest_point_on_segment(p, h.a, h.b)).length_squared() <= r2 {
                    bm.set(px, py, 0);
                }
            }
        }
    }
}

/// Closest point on segment `a→b` to `p`.
fn closest_point_on_segment(p: Vec3, a: Vec3, b: Vec3) -> Vec3 {
    let ab = b - a;
    let len2 = ab.length_squared();
    if len2 < 1e-12 {
        return a;
    }
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    a + ab * t
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Vec2, Vec3};
    use oni_geo::{Mesh, Triangle};
    use oni_types::{AntiAlias, Mirror, Resolution};

    fn unit_box() -> Mesh {
        let p = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
        let v = [
            p(0.0, 0.0, 0.0),
            p(2.0, 0.0, 0.0),
            p(2.0, 2.0, 0.0),
            p(0.0, 2.0, 0.0),
            p(0.0, 0.0, 2.0),
            p(2.0, 0.0, 2.0),
            p(2.0, 2.0, 2.0),
            p(0.0, 2.0, 2.0),
        ];
        let q = |a: usize, b: usize, c: usize, d: usize| {
            [
                Triangle::new(v[a], v[b], v[c]),
                Triangle::new(v[a], v[c], v[d]),
            ]
        };
        let mut t = Vec::new();
        t.extend(q(0, 3, 2, 1));
        t.extend(q(4, 5, 6, 7));
        t.extend(q(0, 1, 5, 4));
        t.extend(q(2, 3, 7, 6));
        t.extend(q(1, 2, 6, 5));
        t.extend(q(0, 4, 7, 3));
        Mesh::new(t)
    }

    #[test]
    fn union_of_two_boxes_lights_both() {
        let a = PositionedModel::new(unit_box());
        let mut b = PositionedModel::new(unit_box());
        b.translate(Vec3::new(5.0, 0.0, 0.0)); // 5mm to the right, no overlap

        let one = MultiSlicer::new(std::slice::from_ref(&a));
        let two = MultiSlicer::new(&[a.clone(), b]);

        let params = SliceParams {
            resolution: Resolution::new(100, 40),
            pixel_size_um: (100.0, 100.0),
            layer_height_um: 100,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
        };
        let lit_one = one.slice_layer(5, &params).unwrap().bitmap.lit_pixels();
        let lit_two = two.slice_layer(5, &params).unwrap().bitmap.lit_pixels();
        assert!(lit_one > 0);
        assert!(
            lit_two > lit_one + 100,
            "two boxes should light far more than one ({lit_two} vs {lit_one})"
        );
    }

    #[test]
    fn compensation_radii_respect_non_square_pixels() {
        // A Saturn 4 Ultra panel: 19 µm in X, 24 µm in Y. The SAME physical shrink must become a
        // different pixel count per axis — the reason we take mm and convert, unlike Chitubox's
        // raw-pixel input.
        let p = |mm: [f32; 2]| SliceParams {
            resolution: Resolution::new(64, 64),
            pixel_size_um: (19.0, 24.0),
            layer_height_um: 50,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: mm,
        };
        assert_eq!(compensation_radii(&p([-0.05, -0.05])), (-3, -2));
        assert_eq!(compensation_radii(&p([0.05, 0.05])), (3, 2));
        assert_eq!(compensation_radii(&p([0.0, 0.0])), (0, 0));
        // Under half a pixel rounds away to a no-op rather than silently doing a whole pixel.
        assert_eq!(compensation_radii(&p([0.008, 0.008])), (0, 0));
    }

    #[test]
    fn compensation_does_not_carve_a_seam_between_touching_objects() {
        // THE regression this feature's placement exists to prevent. Two boxes sharing a face must
        // compensate as one union; per-object erosion would pull each back from the shared boundary
        // and split them with a false gap.
        let a = PositionedModel::new(unit_box());
        let mut b = PositionedModel::new(unit_box());
        b.translate(Vec3::new(2.0, 0.0, 0.0)); // unit_box is 2mm wide -> flush against `a`

        let params = SliceParams {
            resolution: Resolution::new(100, 40),
            pixel_size_um: (100.0, 100.0), // 0.1 mm pixels
            layer_height_um: 100,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: [-0.1, 0.0], // shrink 1 px in X
        };
        let bmp = MultiSlicer::new(&[a, b])
            .slice_layer(5, &params)
            .unwrap()
            .bitmap;

        // Walk the row through both boxes: the lit region must be one unbroken run.
        let (x0, y0, x1, _) = bmp.lit_bounds().expect("something must be lit");
        let gaps = (x0..=x1).filter(|&x| bmp.get(x, y0) == 0).count();
        assert_eq!(
            gaps, 0,
            "compensating the composited layer must leave no seam where the boxes touch"
        );
    }

    /// Drain holes are world-space and must land where the model is, whatever the panel's mirror.
    /// The regression: holes were carved *after* the mirror, so on a MirrorX printer (all of Elegoo's)
    /// a hole off the plate's centre line went through empty space on the far side and the cavity it
    /// was meant to drain stayed sealed.
    #[test]
    fn drain_holes_follow_the_model_on_a_mirrored_panel() {
        let mut holed = PositionedModel::new(unit_box()); // occupies x, y ∈ [0, 2] mm
        holed.drain_holes.push(DrainHole {
            a: Vec3::new(1.0, 1.0, 2.5),
            b: Vec3::new(1.0, 1.0, -0.5),
            radius_mm: 0.4,
        });
        let slicer = MultiSlicer::new(&[holed]);
        for mirror in [Mirror::None, Mirror::X, Mirror::Y, Mirror::Both] {
            let params = SliceParams {
                resolution: Resolution::new(40, 40),
                pixel_size_um: (100.0, 100.0),
                layer_height_um: 100,
                plate_origin_mm: Vec2::ZERO,
                mirror,
                antialias: AntiAlias::None,
                xy_compensation_mm: [0.0, 0.0],
            };
            let bmp = slicer.slice_layer(9, &params).unwrap().bitmap;
            // World (1.05, 1.05) mm is pixel (10, 10) before the mirror; find it after.
            let px = if mirror.flip_x() { 40 - 1 - 10 } else { 10 };
            let py = if mirror.flip_y() { 40 - 1 - 10 } else { 10 };
            assert_eq!(
                bmp.get(px, py),
                0,
                "{mirror:?}: the hole must be open in the box"
            );
            // And it must not have punched anything at the mirror image of that spot.
            let (mx, my) = (if mirror.flip_x() { 10 } else { 29 }, py);
            assert_eq!(
                bmp.get(mx, my),
                0,
                "{mirror:?}: nothing is printed over there anyway"
            );
            let lit = bmp.lit_pixels();
            assert!(
                lit > 300 && lit < 400,
                "{mirror:?}: box minus hole, got {lit} px"
            );
        }
    }

    #[test]
    fn drain_hole_erases_a_circle() {
        let params = SliceParams {
            resolution: Resolution::new(40, 40),
            pixel_size_um: (100.0, 100.0), // 0.1 mm pixels
            layer_height_um: 100,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
        };
        // A 2mm box at the origin; layer 9 (plane_z = 0.95) cuts through it.
        let solid = MultiSlicer::new(&[PositionedModel::new(unit_box())]);
        let solid_layer = solid.slice_layer(9, &params).unwrap().bitmap;
        let center = (10, 10); // world ≈ (1.05, 1.05) mm — inside the box
        assert_eq!(
            solid_layer.get(center.0, center.1),
            255,
            "box should fill the centre"
        );

        // A vertical drain hole through the box centre (radius 0.4 mm).
        let mut holed = PositionedModel::new(unit_box());
        holed.drain_holes.push(DrainHole {
            a: Vec3::new(1.0, 1.0, 2.5),
            b: Vec3::new(1.0, 1.0, -0.5),
            radius_mm: 0.4,
        });
        let holed = MultiSlicer::new(&[holed]);
        let holed_layer = holed.slice_layer(9, &params).unwrap().bitmap;
        assert_eq!(
            holed_layer.get(center.0, center.1),
            0,
            "drain hole should erase the centre"
        );
        assert!(
            holed_layer.lit_pixels() < solid_layer.lit_pixels(),
            "hole removes pixels"
        );
        // A layer far above the box (plane_z ≈ 9.95) is unaffected — both blank there.
        assert_eq!(
            holed.slice_layer(99, &params).unwrap().bitmap.lit_pixels(),
            0
        );
    }
}
