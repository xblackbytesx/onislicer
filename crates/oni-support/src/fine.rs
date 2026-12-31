// SPDX-License-Identifier: AGPL-3.0-or-later
//! The model at close to print resolution, for every question about whether a support touches it.
//!
//! It keeps the sliced layers as runs instead of cells, so 0.05 mm pixels cost megabytes rather
//! than gigabytes.
//!
//! Built by slicing, because the fill is right on meshes whose triangles are not.

use glam::{Vec2, Vec3};
use oni_geo::PositionedModel;
use oni_slice::{runs, whole_um_cell, CpuSlicer, SliceParams, Slicer};
use oni_types::{AntiAlias, Mirror, Resolution};

const MIN_PIXEL_MM: f32 = 0.05;
const MIN_LAYER_MM: f32 = 0.1;
/// Bounds on the raster, so a plate-filling model gets a coarser one instead of an endless build.
const MAX_PIXELS_PER_AXIS: f32 = 3000.0;
const MAX_LAYERS: f32 = 1000.0;
/// Pixels and layers per block of the occupancy summary that lets a query skip empty space.
const BLOCK_PX: usize = 16;
const BLOCK_LAYERS: usize = 8;

/// The solid stretches of one layer: `runs[rows[j]..rows[j + 1]]` are row `j`'s, left to right.
#[derive(Default)]
struct Layer {
    rows: Vec<u32>,
    /// First pixel and one past the last.
    runs: Vec<(u16, u16)>,
}

impl Layer {
    fn row(&self, j: usize) -> &[(u16, u16)] {
        &self.runs[self.rows[j] as usize..self.rows[j + 1] as usize]
    }

    /// Does row `j` hold any solid pixel in `from..=to`?
    fn any(&self, j: usize, from: usize, to: usize) -> bool {
        let row = self.row(j);
        let i = row.partition_point(|r| r.1 as usize <= from);
        row.get(i).is_some_and(|r| r.0 as usize <= to)
    }
}

/// The sliced model. The Z origin is the plate.
pub struct FineSolid {
    origin: Vec2,
    px: f32,
    dz: f32,
    nx: usize,
    ny: usize,
    layers: Vec<Layer>,
    bx: usize,
    by: usize,
    /// Per block: is anything in it solid?
    blocks: Vec<bool>,
}

impl FineSolid {
    pub fn build(model: &PositionedModel) -> FineSolid {
        Self::from_slicer(model, &CpuSlicer::new(model))
    }

    /// [`Self::build`] with `model`'s slicer already made: preparing one is a good part of the
    /// work on a dense mesh.
    pub(crate) fn from_slicer(model: &PositionedModel, slicer: &CpuSlicer) -> FineSolid {
        let Some(bb) = model.world_aabb() else {
            return FineSolid {
                origin: Vec2::ZERO,
                px: 1.0,
                dz: 1.0,
                nx: 0,
                ny: 0,
                layers: Vec::new(),
                bx: 0,
                by: 0,
                blocks: Vec::new(),
            };
        };
        let size = bb.size();
        let px = whole_um_cell((size.x.max(size.y) / MAX_PIXELS_PER_AXIS).max(MIN_PIXEL_MM));
        let dz = whole_um_cell((bb.max.z / MAX_LAYERS).max(MIN_LAYER_MM));
        let origin = Vec2::new(bb.min.x - px, bb.min.y - px);
        let nx = (size.x / px).ceil() as usize + 3;
        let ny = (size.y / px).ceil() as usize + 3;
        let nz = (bb.max.z / dz).ceil().max(0.0) as usize + 1;
        let params = slice_params((nx, ny), px, origin, (dz * 1000.0).round() as u32);
        let layers = for_each_index(nz, |k| {
            let mut out = Layer {
                rows: Vec::with_capacity(ny + 1),
                runs: Vec::new(),
            };
            out.rows.push(0);
            let sliced = slicer.slice_layer(k as u32, &params).ok();
            for j in 0..ny {
                if let Some(l) = &sliced {
                    let mut at = 0usize;
                    for run in runs(&l.bitmap.pixels[j * nx..(j + 1) * nx]) {
                        let end = at + run.len as usize;
                        if run.value != 0 {
                            out.runs.push((at as u16, end as u16));
                        }
                        at = end;
                    }
                }
                out.rows.push(out.runs.len() as u32);
            }
            out
        });

        let (bx, by) = (nx.div_ceil(BLOCK_PX), ny.div_ceil(BLOCK_PX));
        let mut blocks = vec![false; bx * by * nz.div_ceil(BLOCK_LAYERS)];
        for (k, l) in layers.iter().enumerate() {
            for j in 0..ny {
                let base = ((k / BLOCK_LAYERS) * by + j / BLOCK_PX) * bx;
                for &(a, b) in l.row(j) {
                    blocks[base + a as usize / BLOCK_PX..=base + (b as usize - 1) / BLOCK_PX]
                        .fill(true);
                }
            }
        }
        FineSolid {
            origin,
            px,
            dz,
            nx,
            ny,
            layers,
            bx,
            by,
            blocks,
        }
    }

    /// Pixels across, pixels deep, layers.
    pub(crate) fn dims(&self) -> (usize, usize, usize) {
        (self.nx, self.ny, self.layers.len())
    }

    /// Side of one pixel (mm).
    pub(crate) fn pixel(&self) -> f32 {
        self.px
    }

    /// This raster, for slicing the same model in layers of another height.
    pub(crate) fn slice_params(&self, layer_um: u32) -> SliceParams {
        slice_params((self.nx, self.ny), self.px, self.origin, layer_um)
    }

    /// The pixel closest to `p` that `is` accepts.
    pub(crate) fn nearest_pixel(&self, p: Vec2, is: impl Fn(usize) -> bool) -> Option<usize> {
        let away = |i: usize| {
            self.pixel_center(i % self.nx, i / self.nx)
                .distance_squared(p)
        };
        let at = ((p - self.origin) / self.px).floor().max(Vec2::ZERO);
        let here = at.y as usize * self.nx + at.x as usize;
        if here < self.nx * self.ny && is(here) {
            return Some(here);
        }
        (0..self.nx * self.ny)
            .filter(|&i| is(i))
            .min_by(|&a, &b| away(a).total_cmp(&away(b)))
    }

    /// The pixel `p` falls in, within the raster.
    pub(crate) fn pixel_at(&self, p: Vec2) -> (usize, usize) {
        let at = ((p - self.origin) / self.px).floor().max(Vec2::ZERO);
        let last = |n: usize| n.saturating_sub(1);
        (
            (at.x as usize).min(last(self.nx)),
            (at.y as usize).min(last(self.ny)),
        )
    }

    /// Where a position on the raster, in pixels, is on the plate.
    pub(crate) fn world(&self, at: Vec2) -> Vec2 {
        self.origin + at * self.px
    }

    pub(crate) fn pixel_center(&self, i: usize, j: usize) -> Vec2 {
        self.origin + (Vec2::new(i as f32, j as f32) + 0.5) * self.px
    }

    /// The solid stretches of row `j` of layer `k`: first pixel and one past the last.
    pub(crate) fn row(&self, k: usize, j: usize) -> &[(u16, u16)] {
        self.layers[k].row(j)
    }

    pub(crate) fn filled(&self, k: usize, i: usize, j: usize) -> bool {
        self.layers[k].any(j, i, i)
    }

    /// Height of one layer (mm): how finely Z is known.
    pub fn layer_height(&self) -> f32 {
        self.dz
    }

    /// The layer holding height `z`.
    fn layer_at(&self, z: f32) -> Option<usize> {
        let k = (z / self.dz).floor();
        (k >= 0.0 && (k as usize) < self.layers.len()).then_some(k as usize)
    }

    /// The pixels a disc spans on one axis, clipped to the raster.
    fn span(c: f32, r: f32, px: f32, n: usize) -> Option<(usize, usize)> {
        let a = (((c - r) / px).floor() as i64).max(0);
        let b = (((c + r) / px).floor() as i64).min(n as i64 - 1);
        (a <= b).then_some((a as usize, b as usize))
    }

    /// Does the disc on layer `k` reach any solid pixel? Exact: a pixel counts when the disc
    /// touches any part of it. Radius 0 is the pixel under the point.
    fn disc(&self, x: f32, y: f32, k: usize, r: f32) -> bool {
        let (x, y) = (x - self.origin.x, y - self.origin.y);
        let Some((j0, j1)) = Self::span(y, r, self.px, self.ny) else {
            return false;
        };
        (j0..=j1).any(|j| {
            let near = y.clamp(j as f32 * self.px, (j + 1) as f32 * self.px) - y;
            let half = (r * r - near * near).max(0.0).sqrt();
            Self::span(x, half, self.px, self.nx)
                .is_some_and(|(i0, i1)| self.layers[k].any(j, i0, i1))
        })
    }

    /// Could a disc here touch anything in this band of layers? False is certain.
    fn block_occupied(&self, x: f32, y: f32, band: usize, r: f32) -> bool {
        let (x, y) = (x - self.origin.x, y - self.origin.y);
        let (Some((i0, i1)), Some((j0, j1))) = (
            Self::span(x, r, self.px, self.nx),
            Self::span(y, r, self.px, self.ny),
        ) else {
            return false;
        };
        (j0 / BLOCK_PX..=j1 / BLOCK_PX).any(|j| {
            let base = (band * self.by + j) * self.bx;
            self.blocks[base + i0 / BLOCK_PX..=base + i1 / BLOCK_PX]
                .iter()
                .any(|&b| b)
        })
    }

    /// Is `p` inside the model?
    pub fn solid_at(&self, p: Vec3) -> bool {
        self.disc_touches(p, 0.0)
    }

    /// Does the horizontal disc of radius `r` around `p` touch the model?
    pub fn disc_touches(&self, p: Vec3, r: f32) -> bool {
        self.layer_at(p.z).is_some_and(|k| {
            self.block_occupied(p.x, p.y, k / BLOCK_LAYERS, r) && self.disc(p.x, p.y, k, r)
        })
    }

    /// Top of the highest solid layer below `z` that a disc of radius `r` here touches: what a
    /// column of that radius meets on its way down. `None` when it reaches the plate.
    pub fn highest_below(&self, x: f32, y: f32, z: f32, r: f32) -> Option<f32> {
        // Layers whose middle, where they were sliced, lies below `z`.
        let mut k = ((z / self.dz + 0.5).floor().max(0.0) as usize).min(self.layers.len());
        while k > 0 {
            let band = (k - 1) / BLOCK_LAYERS;
            let first = band * BLOCK_LAYERS;
            if self.block_occupied(x, y, band, r) {
                for l in (first..k).rev() {
                    if self.disc(x, y, l, r) {
                        return Some((l + 1) as f32 * self.dz);
                    }
                }
            }
            k = first;
        }
        None
    }

    /// The spot straight above or below `p`, at most `reach` away, where material starts with
    /// nothing right under it. `p` itself when it is one.
    pub(crate) fn underside_near(&self, p: Vec3, reach: f32) -> Option<Vec3> {
        let solid = |z: f32| self.solid_at(Vec3::new(p.x, p.y, z));
        let steps = (reach / self.dz).ceil() as i32;
        (0..=steps)
            .flat_map(|s| [s, -s])
            .map(|s| p.z + s as f32 * self.dz)
            .find(|z| z - p.z <= reach && solid(z + 0.5 * self.dz) && !solid(z - 0.5 * self.dz))
            .map(|z| p.with_z(z))
    }

    /// How much material lies ahead of surface point `p` along `dir`, up to `max` mm. Zero when
    /// there is none within the raster's own error.
    pub fn thickness(&self, p: Vec3, dir: Vec3, max: f32) -> f32 {
        let step = self.px * 0.5;
        let slack = self.px.max(self.dz) * 1.5;
        let (mut t, mut entered) = (step, false);
        while t <= max {
            let solid = self.solid_at(p + dir * t);
            if entered && !solid {
                return t - step;
            }
            entered |= solid;
            if !entered && t > slack {
                return 0.0;
            }
            t += step;
        }
        if entered {
            max
        } else {
            0.0
        }
    }

    /// Is the round strut from `a` (radius `ra`) to `b` (radius `rb`) clear of the model, both
    /// ends included?
    pub fn strut_clear(&self, a: Vec3, ra: f32, b: Vec3, rb: f32) -> bool {
        let steps = ((b - a).length() / self.dz).ceil().max(1.0) as usize;
        (0..=steps).all(|i| {
            let t = i as f32 / steps as f32;
            !self.disc_touches(a.lerp(b, t), ra + (rb - ra) * t)
        })
    }
}

fn slice_params((nx, ny): (usize, usize), px: f32, origin: Vec2, layer_um: u32) -> SliceParams {
    SliceParams {
        resolution: Resolution::new(nx as u32, ny as u32),
        pixel_size_um: (px * 1000.0, px * 1000.0),
        layer_height_um: layer_um,
        plate_origin_mm: origin,
        mirror: Mirror::None,
        antialias: AntiAlias::None,
        // Geometry, not an exposure: the size correction is for the printed pixels.
        xy_compensation_mm: [0.0, 0.0],
    }
}

/// `make(i)` for every `i` below `n`, in order. The answer is the same however many threads there are.
#[cfg(feature = "parallel")]
pub(crate) fn for_each_index<T: Send>(n: usize, make: impl Fn(usize) -> T + Sync + Send) -> Vec<T> {
    use rayon::prelude::*;
    (0..n).into_par_iter().map(make).collect()
}

#[cfg(not(feature = "parallel"))]
pub(crate) fn for_each_index<T>(n: usize, make: impl Fn(usize) -> T) -> Vec<T> {
    (0..n).map(make).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::{Mesh, Primitive};

    fn cube(min: Vec3, size: Vec3) -> Mesh {
        let m = Primitive::Cube.build(1.0);
        let lo = m.aabb().unwrap().min;
        m.transformed(
            &(glam::Mat4::from_translation(min)
                * glam::Mat4::from_scale(size)
                * glam::Mat4::from_translation(-lo)),
        )
    }

    fn fine(parts: &[Mesh]) -> FineSolid {
        let tris = parts.iter().flat_map(|m| m.triangles.clone()).collect();
        FineSolid::build(&PositionedModel::new(Mesh::new(tris)))
    }

    #[test]
    fn inside_and_outside() {
        let f = fine(&[cube(Vec3::ZERO, Vec3::new(10.0, 10.0, 6.0))]);
        assert!(f.solid_at(Vec3::new(5.0, 5.0, 3.0)));
        assert!(!f.solid_at(Vec3::new(5.0, 5.0, 9.0)), "above");
        assert!(!f.solid_at(Vec3::new(20.0, 5.0, 3.0)), "beside");
        let top = f.highest_below(5.0, 5.0, 9.0, 0.0).expect("box is below");
        assert!((top - 6.0).abs() < 0.11, "{top}");
    }

    #[test]
    fn a_disc_centered_off_the_raster_still_reaches_in() {
        let f = fine(&[cube(Vec3::ZERO, Vec3::new(10.0, 10.0, 6.0))]);
        let top = f.highest_below(-0.3, 5.0, 9.0, 0.6).expect("the box face");
        assert!((top - 6.0).abs() < 0.11, "{top}");
        assert!(f.highest_below(-5.0, 5.0, 9.0, 0.6).is_none());
    }

    #[test]
    fn a_sheet_thinner_than_a_grid_cell_is_seen() {
        let f = fine(&[
            cube(Vec3::ZERO, Vec3::new(1.0, 1.0, 40.0)),
            cube(Vec3::new(0.0, 0.0, 9.82), Vec3::new(20.0, 20.0, 0.15)),
        ]);
        let top = f.highest_below(10.0, 10.0, 30.0, 0.6).expect("the sheet");
        assert!((top - 9.97).abs() < 0.11, "{top}");
    }

    #[test]
    fn the_descent_matches_a_layer_by_layer_search() {
        // The block summary only skips; it must never change an answer.
        let f = fine(&[
            cube(Vec3::ZERO, Vec3::new(6.0, 6.0, 3.0)),
            cube(Vec3::new(9.0, 2.0, 7.0), Vec3::new(4.0, 7.0, 5.0)),
        ]);
        for i in 0..40 {
            for j in 0..25 {
                let (x, y) = (i as f32 * 0.4 - 1.0, j as f32 * 0.43 - 1.0);
                for z in [2.0, 6.95, 9.3, 20.0] {
                    for r in [0.0, 0.17, 0.6] {
                        let slow = (0..f.layers.len())
                            .rev()
                            .filter(|&k| (k as f32 + 0.5) * f.dz <= z)
                            .find(|&k| f.disc(x, y, k, r))
                            .map(|k| (k + 1) as f32 * f.dz);
                        assert_eq!(f.highest_below(x, y, z, r), slow, "{x} {y} {z} {r}");
                    }
                }
            }
        }
    }

    #[test]
    fn thickness_is_measured_into_the_material() {
        let f = fine(&[cube(Vec3::new(0.0, 0.0, 5.0), Vec3::new(8.0, 8.0, 0.4))]);
        let p = Vec3::new(4.0, 4.0, 5.0);
        assert!((f.thickness(p, Vec3::Z, 2.0) - 0.4).abs() < 0.11);
        assert_eq!(f.thickness(p, -Vec3::Z, 2.0), 0.0);
    }
}
