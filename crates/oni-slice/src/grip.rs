// SPDX-License-Identifier: AGPL-3.0-or-later
//! How hard a print pulls on the spot it stands on.
//!
//! Every layer is peeled off the film, and that pull goes down through the print to whatever sticks
//! to the build plate: its first layer. The pull grows with the area just cured. When that area is not
//! right above the base, it also tilts the print, and the far edge of the base takes most of it.
//! That edge is where a print starts to come loose.
//!
//! So a base is judged by one number: how many times harder its worst edge is pulled than the film
//! pulls on a layer. A plain block is 1. No strength is assumed here, for the plate or for
//! the film: both differ per printer and resin, and their ratio is what [`Base::is_weak`] is about.
//!
//! Pieces are followed separately until they meet: a leg is on its own until the layer that joins
//! it to the other one.

use glam::{DMat2, DVec2};

/// Pulled harder than this, a base is too small for what it holds up.
///
/// There is no published figure for how well resin holds on to a build plate, so this is a choice
/// between measurements. The sliced files we have are all under 2. A 30 mm cube on its edge is 10 on
/// default supports without a raft and 18 on sparse ones. A bare ball is 212 and a figure standing on
/// its toes 357. We have not measured a print that came loose.
const WEAK: f32 = 20.0;
/// Layers of a piece smaller than this (mm²) pull with about 1 N or less, which the foot of a single
/// support holds. They are not looked at: a lone support with a small part leaning off it would
/// come out as bad as a figure on its toes.
const MIN_LAYER_MM2: f64 = 25.0;
/// Most bases kept, the hardest pulled first.
const MAX_BASES: usize = 64;

/// What one connected piece of the print stands on, at the layer that pulls on it hardest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Base {
    /// How many times harder its worst edge is pulled than the film pulls on a layer.
    pub pull: f32,
    /// The layer that does it, and how much that piece cures there (mm²).
    pub layer: u32,
    pub layer_area_mm2: f32,
    /// Area on the plate at that time (mm²), its middle and its extent.
    pub area_mm2: f32,
    pub middle_mm: glam::Vec2,
    pub min_mm: glam::Vec2,
    pub max_mm: glam::Vec2,
}

impl Base {
    /// Is it likely too small for what it holds up?
    pub fn is_weak(&self) -> bool {
        self.pull > WEAK
    }
}

/// Area, center and second moments of a flat shape, summed over strips of it.
#[derive(Clone, Copy)]
struct Shape {
    area: f64,
    at: DVec2,
    /// Of the positions, about the origin.
    spread: DMat2,
}

impl Default for Shape {
    /// Nothing yet. Written out because a matrix defaults to the identity, not to zero.
    fn default() -> Self {
        Self {
            area: 0.0,
            at: DVec2::ZERO,
            spread: DMat2::ZERO,
        }
    }
}

impl Shape {
    fn add(&mut self, o: &Self) {
        self.area += o.area;
        self.at += o.at;
        self.spread += o.spread;
    }

    /// A rectangle.
    fn strip(lo: DVec2, hi: DVec2) -> Self {
        let (size, mid) = (hi - lo, (lo + hi) * 0.5);
        let area = size.x * size.y;
        let own = size * size / 12.0;
        Self {
            area,
            at: mid * area,
            spread: DMat2::from_cols(
                DVec2::new(mid.x * mid.x + own.x, mid.x * mid.y),
                DVec2::new(mid.x * mid.y, mid.y * mid.y + own.y),
            ) * area,
        }
    }
}

#[derive(Default, Clone)]
struct Piece {
    base: Shape,
    /// The corners of the base, all that can be its worst edge.
    corners: Vec<DVec2>,
    layer: Shape,
    worst: Option<Base>,
}

/// Follows the pieces of a print up through its layers.
#[derive(Default)]
pub(crate) struct Grip {
    parent: Vec<u32>,
    pieces: Vec<Piece>,
    /// The piece of each run on the layer below.
    below: Vec<u32>,
}

/// One run of a layer: which part of the layer it belongs to, and its rectangle in world mm.
pub(crate) struct Strip {
    pub part: usize,
    pub lo: DVec2,
    pub hi: DVec2,
}

impl Grip {
    /// The next layer up. `touches` lists runs of it with a run they lie on in the layer below.
    pub fn layer(&mut self, index: u32, on_plate: bool, runs: &[Strip], touches: &[(u32, u32)]) {
        const NONE: u32 = u32::MAX;
        // By part of the layer, the piece it continues.
        let mut of = vec![NONE; runs.len()];
        for &(run, under) in touches {
            let part = runs[run as usize].part;
            let p = self.find(self.below[under as usize]);
            of[part] = match of[part] {
                NONE => p,
                q => self.join(q, p),
            };
        }
        for r in runs {
            if of[r.part] == NONE {
                of[r.part] = self.pieces.len() as u32;
                self.parent.push(of[r.part]);
                self.pieces.push(Piece::default());
            }
        }
        self.below.clear();
        let mut here = Vec::new();
        for r in runs {
            let p = self.find(of[r.part]);
            self.below.push(p);
            let piece = &mut self.pieces[p as usize];
            if piece.layer.area == 0.0 {
                here.push(p);
            }
            piece.layer.add(&Shape::strip(r.lo, r.hi));
            if on_plate {
                piece.base.add(&Shape::strip(r.lo, r.hi));
                let (a, b) = (DVec2::new(r.lo.x, r.hi.y), DVec2::new(r.hi.x, r.lo.y));
                piece.corners.extend([r.lo, a, b, r.hi]);
            }
        }
        for p in here {
            let piece = &mut self.pieces[p as usize];
            if on_plate {
                piece.corners = hull(std::mem::take(&mut piece.corners));
            }
            piece.pulled(index);
            piece.layer = Shape::default();
        }
    }

    /// The bases, the hardest pulled first.
    pub fn finish(self) -> Vec<Base> {
        let mut out: Vec<Base> = self.pieces.into_iter().filter_map(|p| p.worst).collect();
        out.sort_by(|a, b| b.pull.total_cmp(&a.pull));
        out.truncate(MAX_BASES);
        out
    }

    fn find(&mut self, mut i: u32) -> u32 {
        while self.parent[i as usize] != i {
            let up = self.parent[self.parent[i as usize] as usize];
            self.parent[i as usize] = up;
            i = up;
        }
        i
    }

    fn join(&mut self, a: u32, b: u32) -> u32 {
        let (to, from) = (a.min(b), a.max(b));
        if to != from {
            let gone = std::mem::take(&mut self.pieces[from as usize]);
            self.parent[from as usize] = to;
            let p = &mut self.pieces[to as usize];
            p.base.add(&gone.base);
            p.corners.extend(gone.corners);
            p.corners = hull(std::mem::take(&mut p.corners));
            let worst = [p.worst, gone.worst].into_iter().flatten();
            p.worst = worst.max_by(|a, b| a.pull.total_cmp(&b.pull));
        }
        to
    }
}

impl Piece {
    /// The current layer comes off the film.
    fn pulled(&mut self, index: u32) {
        let (base, layer) = (&self.base, &self.layer);
        // With nothing on the plate it is an island, which the scan reports.
        if base.area <= 0.0 || layer.area < MIN_LAYER_MM2 {
            return;
        }
        let middle = base.at / base.area;
        let off = layer.at / layer.area - middle;
        let square = DMat2::from_cols(middle * middle.x, middle * middle.y);
        // How the base resists being tilted, about its own middle.
        let tilt = (base.spread - square * base.area).inverse() * off;
        let edge = self.corners.iter().map(|c| tilt.dot(*c - middle));
        let pull = layer.area * (1.0 / base.area + edge.fold(0.0, f64::max));
        if !pull.is_finite() || self.worst.is_some_and(|w| f64::from(w.pull) >= pull) {
            return;
        }
        let first = self.corners[0];
        let (lo, hi) = self
            .corners
            .iter()
            .fold((first, first), |(lo, hi), c| (lo.min(*c), hi.max(*c)));
        self.worst = Some(Base {
            pull: pull as f32,
            layer: index,
            layer_area_mm2: layer.area as f32,
            area_mm2: base.area as f32,
            middle_mm: middle.as_vec2(),
            min_mm: lo.as_vec2(),
            max_mm: hi.as_vec2(),
        });
    }
}

/// The corners of the smallest convex shape around `points`.
fn hull(mut points: Vec<DVec2>) -> Vec<DVec2> {
    points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let mut out: Vec<DVec2> = Vec::new();
    let mut half = |points: &mut dyn Iterator<Item = DVec2>| {
        let from = out.len();
        for p in points {
            while out.len() >= from + 2 {
                let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
                if (b - a).perp_dot(p - b) > 0.0 {
                    break;
                }
                out.pop();
            }
            out.push(p);
        }
        out.pop(); // where the other half starts
    };
    half(&mut points.iter().copied());
    half(&mut points.iter().rev().copied());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Layers of rectangles `(x0, y0, x1, y1)` in mm. Two that touch are one part, and each lies on
    /// the ones it covers in the layer below.
    fn print(layers: &[(u32, &[[f64; 4]])]) -> Vec<Base> {
        let mut grip = Grip::default();
        let mut below: Vec<[f64; 4]> = Vec::new();
        let meet =
            |a: &[f64; 4], b: &[f64; 4]| a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3];
        let mut index = 0;
        for (count, shapes) in layers {
            for _ in 0..*count {
                let strip = |(part, s): (usize, &[f64; 4])| Strip {
                    part,
                    lo: DVec2::new(s[0], s[1]),
                    hi: DVec2::new(s[2], s[3]),
                };
                let runs: Vec<Strip> = shapes.iter().enumerate().map(strip).collect();
                let mut touches = Vec::new();
                for (i, s) in shapes.iter().enumerate() {
                    let on = below.iter().enumerate().filter(|(_, b)| meet(s, b));
                    touches.extend(on.map(|(j, _)| (i as u32, j as u32)));
                }
                grip.layer(index, index == 0, &runs, &touches);
                below = shapes.to_vec();
                index += 1;
            }
        }
        grip.finish()
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3 * b
    }

    #[test]
    fn a_block_pulls_on_its_base_as_hard_as_the_film_does() {
        let b = print(&[(5, &[[3.0, 4.0, 13.0, 14.0]])]);
        assert_eq!(b.len(), 1);
        assert!(near(b[0].pull, 1.0) && near(b[0].area_mm2, 100.0));
        assert!(!b[0].is_weak());
    }

    #[test]
    fn a_wide_top_on_a_thin_foot_pulls_harder_and_more_so_off_center() {
        let foot: &[[f64; 4]] = &[[9.0, 9.0, 11.0, 11.0]];
        let above = print(&[(3, foot), (2, &[[0.0, 0.0, 20.0, 20.0]])]);
        assert!(near(above[0].pull, 100.0), "{above:?}");
        assert_eq!(above[0].layer, 3);
        assert!(above[0].is_weak());
        // 2 mm to the side: the edge of a 2 mm square gets 1 + 6 · 2 / 2 times as much.
        let aside = print(&[(3, foot), (2, &[[2.0, 0.0, 22.0, 20.0]])]);
        assert!(near(aside[0].pull, 700.0), "{aside:?}");
    }

    /// Two legs are on their own until a slab joins them. Then they hold it together, and far apart
    /// they resist tilting well.
    #[test]
    fn legs_hold_together_once_they_are_joined() {
        let legs: &[[f64; 4]] = &[[0.0, 0.0, 6.0, 6.0], [24.0, 0.0, 30.0, 6.0]];
        let b = print(&[(4, legs), (2, &[[0.0, 0.0, 30.0, 6.0]])]);
        assert_eq!(b.len(), 1);
        assert!(
            near(b[0].area_mm2, 72.0) && near(b[0].pull, 180.0 / 72.0),
            "{b:?}"
        );
        assert_eq!((b[0].min_mm.x, b[0].max_mm.x), (0.0, 30.0));
        // What one leg went through before that still counts.
        let wide: &[[f64; 4]] = &[[-20.0, -20.0, 20.0, 20.0], [24.0, 0.0, 30.0, 6.0]];
        let b = print(&[(4, legs), (2, wide), (2, &[[0.0, 0.0, 30.0, 6.0]])]);
        assert!(b[0].is_weak() && near(b[0].area_mm2, 36.0), "{b:?}");
    }

    #[test]
    fn small_parts_and_loose_ones_are_left_out() {
        let small = print(&[(2, &[[0.0, 0.0, 0.5, 0.5]]), (2, &[[0.0, 0.0, 4.0, 4.0]])]);
        assert!(small.is_empty(), "{small:?}");
        let base: &[[f64; 4]] = &[[0.0, 0.0, 10.0, 10.0]];
        let loose = print(&[(2, base), (2, &[base[0], [20.0, 0.0, 40.0, 20.0]])]);
        assert_eq!(loose.len(), 1);
        assert!(!loose[0].is_weak());
    }
}
