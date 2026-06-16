// SPDX-License-Identifier: AGPL-3.0-or-later
//! Slices several positioned models as a **union**: each is sliced independently and the layers
//! are OR-composited (a pixel is cured if any object cures it). Unlike merging triangles and
//! even-odd filling, this stays correct when objects touch or overlap. Objects whose Z range
//! doesn't include a layer are skipped (culled).

use crate::bitmap::LayerBitmap;
use crate::cpu::CpuSlicer;
use crate::slicer::{SliceError, SliceParams, SlicedLayer, Slicer, SlicerCaps};
use oni_geo::PositionedModel;

pub struct MultiSlicer {
    slicers: Vec<CpuSlicer>,
    z_min: f32,
    z_max: f32,
}

impl MultiSlicer {
    pub fn new(models: &[PositionedModel]) -> Self {
        let slicers: Vec<CpuSlicer> = models.iter().map(CpuSlicer::new).collect();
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
            z_min,
            z_max,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.slicers.is_empty()
    }
}

impl Slicer for MultiSlicer {
    fn z_extent_mm(&self) -> (f32, f32) {
        (self.z_min, self.z_max)
    }

    fn slice_layer(&self, z_index: u32, params: &SliceParams) -> Result<SlicedLayer, SliceError> {
        let plane_z = (z_index as f32 + 0.5) * params.layer_height_mm();
        let mut acc: Option<SlicedLayer> = None;
        for s in &self.slicers {
            let (zmin, zmax) = s.z_extent_mm();
            if plane_z < zmin || plane_z > zmax {
                continue; // object not present on this layer
            }
            let layer = s.slice_layer(z_index, params)?;
            match &mut acc {
                None => acc = Some(layer),
                Some(a) => or_into(&mut a.bitmap, &layer.bitmap),
            }
        }
        Ok(acc.unwrap_or_else(|| SlicedLayer {
            index: z_index,
            z_um: z_index
                .saturating_add(1)
                .saturating_mul(params.layer_height_um),
            bitmap: LayerBitmap::new(params.resolution.x, params.resolution.y),
        }))
    }

    fn capabilities(&self) -> SlicerCaps {
        SlicerCaps {
            grayscale: true,
            gpu: false,
            max_resolution: None,
        }
    }
}

/// OR-composite `src` into `dst` (per-pixel max). Both must be the same size.
fn or_into(dst: &mut LayerBitmap, src: &LayerBitmap) {
    for (d, s) in dst.pixels.iter_mut().zip(src.pixels.iter()) {
        *d = (*d).max(*s);
    }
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
            [Triangle::new(v[a], v[b], v[c]), Triangle::new(v[a], v[c], v[d])]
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
        };
        let lit_one = one.slice_layer(5, &params).unwrap().bitmap.lit_pixels();
        let lit_two = two.slice_layer(5, &params).unwrap().bitmap.lit_pixels();
        assert!(lit_one > 0);
        assert!(
            lit_two > lit_one + 100,
            "two boxes should light far more than one ({lit_two} vs {lit_one})"
        );
    }
}
