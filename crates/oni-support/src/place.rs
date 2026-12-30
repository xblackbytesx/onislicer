// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where supports go: one walk up through the sliced layers, tracking how far fresh material
//! hangs from anything that holds it.
//!
//! Every pixel of a layer with nothing under it is fresh. Its **reach** is the way through the
//! layer to material that is held: the part of the model already printed, or a support. A support
//! goes in where the reach passes a limit, and nowhere else, which settles the usual questions
//! with one rule:
//!
//! - a fold or wrinkle sticking out less than [`Limits::ledge`] holds itself and gets no scar;
//! - a flat underside gets supports a spacing apart and a slope fewer the steeper it is, since
//!   each layer earns some of its reach back; past the overhang angle it gets none;
//! - the lowest point of a shape is an **island**, a piece with nothing below it at all, and is
//!   anchored first, at 0.05 mm rather than on a coarse grid. Pieces thinner than a layer here
//!   come from [`flakes`](crate::flakes).
//!
//! The spot is chosen together with its support. Around the place that needs one, the first
//! contact a support can really reach is taken; only when there is none is the point kept as it
//! is, for routing to report.

use crate::fine::FineSolid;
use crate::flakes::Flake;
use crate::route::{reachable, surface_below, MIN_GAP_MM};
use glam::{Vec2, Vec3};
use oni_geo::support::{SupportConfig, SupportPoint, SupportPointKind};
use oni_geo::{BlockedAreas, PositionedModel};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Mutex;

/// Anything starting at or below this Z rests on the plate.
const PLATE_EPS_MM: f32 = 0.2;
/// How far a contact may be from the triangle it is on: beyond the raster's own error it is on
/// something with no triangles here, which is infill.
const ON_FACE_MM: f32 = 0.3;

/// The share of an overhang-angle slope a layer earns back. Under 1, so a long slope just inside the
/// angle still gets supports, about half as many as a flat underside: it holds itself up, but
/// the peel pulls on all of it.
const SETTLE: f32 = 0.7;

/// How far material may hang, in mm (see the module docs).
#[derive(Clone, Copy)]
struct Limits {
    /// From a support.
    span: f32,
    /// From the printed part.
    ledge: f32,
    /// Earned back per layer.
    per_layer: f32,
    /// Least upward part of an inward normal that still makes an overhang.
    steepest: f32,
}

impl Limits {
    fn new(cfg: &SupportConfig, dz: f32) -> Self {
        let spacing = cfg.point_spacing_mm.max(0.3);
        Self {
            span: spacing,
            ledge: 0.35 * spacing,
            per_layer: SETTLE * dz / cfg.overhang_angle_deg.clamp(1.0, 89.0).to_radians().tan(),
            steepest: cfg.overhang_angle_deg.to_radians().cos(),
        }
    }

    /// The reach of the printed part itself. Not zero: a ledge on it may hang less far than the
    /// material between supports.
    fn printed(&self) -> f32 {
        self.span - self.ledge
    }
}

/// Everything `reachable` looks at in a point no one has changed: where it is (as bits), whether it
/// is mandatory and internal, and whether arms may be used.
type Asked = ([u32; 3], [bool; 3]);

/// Which contacts a support can reach, as far as it was asked: most of the work of choosing them.
/// Good for as long as the slices and the settings are the same.
#[derive(Default)]
pub(crate) struct Reached(Mutex<HashMap<Asked, bool>>);

impl Reached {
    fn get(&self, p: &SupportPoint, arms: bool, find: impl FnOnce() -> bool) -> bool {
        let key: Asked = (
            p.pos.to_array().map(f32::to_bits),
            [p.kind.is_mandatory(), p.internal, arms],
        );
        let known = |m: &Self| m.0.lock().ok().and_then(|m| m.get(&key).copied());
        known(self).unwrap_or_else(|| {
            let found = find();
            if let Ok(mut m) = self.0.lock() {
                m.insert(key, found);
            }
            found
        })
    }
}

/// The contacts `model` needs. In order from the plate up, and the same on every run and machine.
/// One that belongs in a `blocked` area is right beside it where that holds the spot too, and in it
/// where not: those are for the caller to report.
pub(crate) fn contacts(
    model: &PositionedModel,
    solid: &FineSolid,
    flakes: &[Flake],
    cfg: &SupportConfig,
    blocked: &BlockedAreas,
    reached: &Reached,
) -> Vec<SupportPoint> {
    let (nx, ny, nz) = solid.dims();
    if nx == 0 || ny == 0 {
        return Vec::new();
    }
    let mut walk = Walk {
        solid,
        cfg,
        blocked,
        reached,
        faces: Faces::new(model),
        limits: Limits::new(cfg, solid.layer_height()),
        nx,
        ny,
        filled: vec![false; nx * ny],
        first: vec![0; nx * ny],
        reach: vec![0.0; nx * ny],
        since: vec![0; nx * ny],
        queue: BinaryHeap::new(),
        points: Vec::new(),
    };
    // From the plate up, like the layers.
    let mut flakes = flakes.iter().peekable();
    for k in 0..nz {
        let mut here = Vec::new();
        while let Some(f) = flakes.next_if(|f| f.layer <= k) {
            here.push(f);
        }
        walk.layer(k, &here);
    }
    walk.points
}

/// A pixel and its reach. Orders by reach, then by index so ties fall the same way every time.
#[derive(Clone, Copy, PartialEq)]
struct Reach(f32, usize);

impl Eq for Reach {}

impl Ord for Reach {
    fn cmp(&self, o: &Self) -> Ordering {
        self.0.total_cmp(&o.0).then(self.1.cmp(&o.1))
    }
}

impl PartialOrd for Reach {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

struct Walk<'a> {
    solid: &'a FineSolid,
    cfg: &'a SupportConfig,
    blocked: &'a BlockedAreas,
    reached: &'a Reached,
    faces: Faces,
    limits: Limits,
    nx: usize,
    ny: usize,
    /// Solid on the layer being looked at. This and the rest are only touched where a layer
    /// differs from the one below, so the walk costs the model's undersides, not its volume.
    filled: Vec<bool>,
    /// First layer of the solid stretch each pixel is in: where its underside is.
    first: Vec<u16>,
    /// Reach on layer `since`; [`Self::reach_at`] brings it up to date.
    reach: Vec<f32>,
    since: Vec<u16>,
    queue: BinaryHeap<std::cmp::Reverse<Reach>>,
    points: Vec<SupportPoint>,
}

impl Walk<'_> {
    /// Material settles as it thickens: hanging parts stiffen, and the good of a support wears
    /// off once it is far below.
    fn reach_at(&self, i: usize, k: usize) -> f32 {
        let settled = (k - self.since[i] as usize) as f32 * self.limits.per_layer;
        let printed = self.limits.printed();
        if self.reach[i] > printed {
            (self.reach[i] - settled).max(printed)
        } else {
            (self.reach[i] + settled).min(printed)
        }
    }

    fn set_reach(&mut self, i: usize, k: usize, reach: f32) {
        self.reach[i] = reach;
        self.since[i] = k as u16;
    }

    fn layer(&mut self, k: usize, flakes: &[&Flake]) {
        let (nx, dz) = (self.nx, self.solid.layer_height());
        let on_plate = k as f32 * dz <= PLATE_EPS_MM;
        let mut fresh: Vec<usize> = Vec::new();
        for j in 0..self.ny {
            let now = self.solid.row(k, j);
            let below = if k > 0 { self.solid.row(k - 1, j) } else { &[] };
            if now == below {
                continue;
            }
            minus(below, now, |i| self.filled[j * nx + i] = false);
            minus(now, below, |i| fresh.push(j * nx + i));
        }
        for &i in &fresh {
            self.filled[i] = true;
            self.first[i] = k as u16;
            self.set_reach(
                i,
                k,
                if on_plate {
                    self.limits.printed()
                } else {
                    f32::INFINITY
                },
            );
        }
        if on_plate || fresh.is_empty() {
            return;
        }

        for &i in &fresh {
            let near = self
                .neighbors(i)
                .filter(|&(n, _)| self.filled[n])
                .map(|(n, d)| self.reach_at(n, k) + d)
                .fold(f32::INFINITY, f32::min);
            if near.is_finite() {
                self.offer(i, k, near);
            }
        }
        self.spread(k);
        self.anchor_islands(k, &fresh);
        for f in flakes {
            self.anchor_flake(f, k);
        }

        // Farthest first, looking again at what the last support has already seen to.
        let over = |r: f32| r > self.limits.span;
        let mut hanging: BinaryHeap<Reach> = fresh
            .iter()
            .map(|&i| Reach(self.reach[i], i))
            .filter(|r| over(r.0))
            .collect();
        while let Some(Reach(was, i)) = hanging.pop() {
            let now = self.reach_at(i, k);
            if now < was {
                if now > self.limits.span {
                    hanging.push(Reach(now, i));
                }
                continue;
            }
            let at = self.hold(i, k);
            self.offer(at, k, 0.0);
            self.spread(k);
            // The way there can be longer than it looked, around a notch.
            if self.reach_at(i, k) > self.limits.span {
                self.offer(i, k, 0.0);
                self.spread(k);
            }
        }
    }

    /// The eight pixels around `i` that are on the raster, with their distance in mm.
    fn neighbors(&self, i: usize) -> impl Iterator<Item = (usize, f32)> {
        let (nx, ny, px) = (self.nx as i64, self.ny as i64, self.solid.pixel());
        let (x, y) = (i as i64 % nx, i as i64 / nx);
        #[rustfmt::skip]
        const AROUND: [(i64, i64); 8] =
            [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];
        AROUND.into_iter().filter_map(move |(dx, dy)| {
            let (a, b) = (x + dx, y + dy);
            let step = if dx != 0 && dy != 0 {
                std::f32::consts::SQRT_2
            } else {
                1.0
            };
            (a >= 0 && b >= 0 && a < nx && b < ny).then(|| ((b * nx + a) as usize, step * px))
        })
    }

    /// Lowers pixel `i`'s reach and queues it to pass on.
    fn offer(&mut self, i: usize, k: usize, reach: f32) {
        if reach < self.reach_at(i, k) {
            self.set_reach(i, k, reach);
            self.queue.push(std::cmp::Reverse(Reach(reach, i)));
        }
    }

    /// Passes queued reaches on through the layer, nearest first.
    fn spread(&mut self, k: usize) {
        while let Some(std::cmp::Reverse(Reach(r, i))) = self.queue.pop() {
            if r > self.reach_at(i, k) {
                continue;
            }
            for (n, d) in self.neighbors(i) {
                if self.filled[n] {
                    self.offer(n, k, r + d);
                }
            }
        }
    }

    /// Fresh pixels nothing has reached are pieces that would print loose. One anchor each; a
    /// large one gets the rest of its supports from its reach, like any underside.
    fn anchor_islands(&mut self, k: usize, fresh: &[usize]) {
        for &start in fresh {
            if self.reach[start].is_finite() {
                continue;
            }
            let mut piece = vec![start];
            self.reach[start] = f32::MAX; // seen
            let mut at = 0;
            while at < piece.len() {
                for (n, _) in self.neighbors(piece[at]) {
                    if self.filled[n] && self.reach[n].is_infinite() {
                        self.reach[n] = f32::MAX;
                        piece.push(n);
                    }
                }
                at += 1;
            }
            let anchor = self.beside(&piece, k).unwrap_or_else(|| {
                let z = k as f32 * self.solid.layer_height();
                (self.anchor(&piece, z), 0.0)
            });
            self.offer(anchor.0, k, anchor.1);
            self.spread(k);
        }
    }

    /// A shape leaning over further than its own width per layer touches the layer below only
    /// side by side. That is an overhang, not an island: the pixel closest to what it leans out
    /// from, and the reach it has there.
    fn beside(&self, piece: &[usize], k: usize) -> Option<(usize, f32)> {
        // A piece with a wide footprint is a real first layer whatever is next to it.
        let wide = (4 * self.lean_px()).pow(2) as usize;
        if piece.len() > wide {
            return None;
        }
        piece
            .iter()
            .filter_map(|&i| self.gap_below(i, k).map(|d| (i, self.limits.printed() + d)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// How far a shape at the overhang angle moves sideways per layer, in whole pixels.
    fn lean_px(&self) -> i64 {
        let lean = self.limits.per_layer / SETTLE / self.solid.pixel();
        lean.ceil().clamp(1.0, 8.0) as i64
    }

    /// How far sideways (mm) from pixel `i` the layer below is, when it is right beside it.
    fn gap_below(&self, i: usize, k: usize) -> Option<f32> {
        let w = self.lean_px();
        let (x, y) = ((i % self.nx) as i64, (i / self.nx) as i64);
        let below = |x: i64, y: i64| {
            (x >= 0 && y >= 0 && x < self.nx as i64 && y < self.ny as i64)
                && self.solid.filled(k - 1, x as usize, y as usize)
        };
        (-w..=w)
            .flat_map(|dy| (-w..=w).map(move |dx| (dx, dy)))
            .filter(|&(dx, dy)| below(x + dx, y + dy))
            .map(|(dx, dy)| ((dx * dx + dy * dy) as f32).sqrt() * self.solid.pixel())
            .min_by(f32::total_cmp)
    }

    /// Anchors a piece that is loose for less than a layer here, unless a support is under it.
    fn anchor_flake(&mut self, flake: &Flake, k: usize) {
        let near = self.cfg.contact_radius_mm + self.solid.pixel();
        let held = self.points.iter().rev().any(|p| {
            (p.pos.z - flake.z).abs() < 1.5 * self.solid.layer_height()
                && flake
                    .pixels
                    .iter()
                    .any(|&i| self.xy(i).distance(p.pos.truncate()) < near)
        });
        if held {
            return;
        }
        let at = self.anchor(&flake.pixels, flake.z);
        if self.filled[at] {
            self.offer(at, k, 0.0);
            self.spread(k);
        }
    }

    /// Anchors an island whose underside is at `z`: at its middle, or the nearest spot to it a
    /// support can reach.
    fn anchor(&mut self, piece: &[usize], z: f32) -> usize {
        let n = piece.len() as f32;
        let mid = piece.iter().map(|&i| self.xy(i)).sum::<Vec2>() / n;
        let mut order: Vec<Reach> = piece
            .iter()
            .map(|&i| Reach(self.xy(i).distance_squared(mid), i))
            .collect();
        order.sort_unstable();
        let point = |i: usize| self.contact_at(i, z, SupportPointKind::Island).0;
        // A few dozen tries spread from the middle out is plenty on any size of piece.
        let every = order.len().div_ceil(32);
        let tries: Vec<_> = order
            .iter()
            .step_by(every)
            .map(|r| (r.1, point(r.1)))
            .collect();
        let (i, p) = self.pick(&tries).unwrap_or(tries[0]);
        self.points.push(p);
        i
    }

    /// The first of these a support can reach and may touch. A plain one anywhere here beats an
    /// arm.
    fn pick(&self, tries: &[(usize, SupportPoint)]) -> Option<(usize, SupportPoint)> {
        [false, true].into_iter().find_map(|arms| {
            let reach = |t: &&(usize, SupportPoint)| {
                let p = &t.1;
                let find = || reachable(self.solid, p, self.cfg, self.blocked, arms);
                // What is blocked only matters to one that may stand on the model.
                let by_area = self.cfg.allow_on_model && !p.internal;
                !self.blocked.touched_by(p)
                    && if by_area {
                        find()
                    } else {
                        self.reached.get(p, arms, find)
                    }
            };
            tries.iter().find(reach).copied()
        })
    }

    /// Puts a support where pixel `i` needs one and returns the pixel it is at.
    fn hold(&mut self, i: usize, k: usize) -> usize {
        let (wanted, face) = self.contact(i, SupportPointKind::Overhang);
        // Infill holds itself, and a crease has nowhere to sag to.
        let skip = match face {
            None => true,
            Some(internal) => internal && !self.cfg.support_internal,
        };
        if skip
            || surface_below(self.solid, wanted.pos).is_some_and(|z| wanted.pos.z - z < MIN_GAP_MM)
        {
            return i;
        }
        // Past the overhang angle a face is a wall and holds itself, if it stands on something:
        // the bottom edge between two such faces does not.
        let near: Vec<_> = self
            .around(i, k)
            .into_iter()
            .map(|j| (j, self.contact(j, SupportPointKind::Overhang)))
            .filter(|(j, (p, f))| {
                *f == face && p.normal.z >= self.limits.steepest || self.gap_below(*j, k).is_none()
            })
            .collect();
        let Some(&(first, (fallback, _))) = near.first() else {
            return i;
        };
        // Preferably with the whole tip on the model, not half over its edge.
        let inset = |c: &&(usize, _)| self.covered(c.0);
        let tries: Vec<_> = near
            .iter()
            .filter(inset)
            .chain(near.iter().filter(|c| !inset(c)))
            .map(|&(j, (p, _))| (j, p))
            .collect();
        let (at, p) = self.pick(&tries).unwrap_or((first, fallback));
        self.points.push(p);
        at
    }

    /// Pixels a support for `i` could stand under instead, nearest first and `i` itself leading:
    /// close enough to hold it, not close to another support.
    fn around(&self, i: usize, k: usize) -> Vec<usize> {
        let (px, span) = (self.solid.pixel(), self.limits.span);
        let (x, y) = ((i % self.nx) as f32, (i / self.nx) as f32);
        let deepest = k.saturating_sub((0.5 * span / self.solid.layer_height()) as usize);
        let mut out = vec![i];
        for ring in 1..=6 {
            let r = 0.1 * ring as f32 * span / px;
            for d in 0..12 {
                let (sin, cos) = (std::f32::consts::TAU * d as f32 / 12.0).sin_cos();
                let (a, b) = ((x + r * cos).round(), (y + r * sin).round());
                if a < 0.0 || b < 0.0 || a >= self.nx as f32 || b >= self.ny as f32 {
                    continue;
                }
                let j = b as usize * self.nx + a as usize;
                if self.filled[j]
                    && self.first[j] as usize >= deepest
                    && self.first[j] as f32 * self.solid.layer_height() > PLATE_EPS_MM
                    && self.reach_at(j, k) >= 0.5 * span
                    && !out.contains(&j)
                {
                    out.push(j);
                }
            }
        }
        out
    }

    /// Is there model above all of a tip at pixel `i`?
    fn covered(&self, i: usize) -> bool {
        let r = (self.cfg.contact_radius_mm / self.solid.pixel()).ceil() as i64;
        let (x, y) = ((i % self.nx) as i64, (i / self.nx) as i64);
        [(r, 0), (-r, 0), (0, r), (0, -r)].iter().all(|(dx, dy)| {
            let (a, b) = (x + dx, y + dy);
            (a >= 0 && b >= 0 && a < self.nx as i64 && b < self.ny as i64)
                && self.filled[(b * self.nx as i64 + a) as usize]
        })
    }

    fn xy(&self, i: usize) -> Vec2 {
        self.solid.pixel_center(i % self.nx, i / self.nx)
    }

    /// The contact on the underside at pixel `i`, moved onto the exact face there. Also which
    /// surface that is: `Some(true)` for a hollow's wall, `None` when no face is near.
    fn contact(&self, i: usize, kind: SupportPointKind) -> (SupportPoint, Option<bool>) {
        self.contact_at(i, self.first[i] as f32 * self.solid.layer_height(), kind)
    }

    /// [`Self::contact`] for an underside at a height known better than that.
    fn contact_at(&self, i: usize, z: f32, kind: SupportPointKind) -> (SupportPoint, Option<bool>) {
        let at = self.xy(i).extend(z);
        let Some(hit) = self.faces.nearest(at) else {
            return (SupportPoint::new(at, kind), None);
        };
        // At a sharp tip or an edge no one face says which way is in.
        let sharp = hit.inward.z < std::f32::consts::FRAC_1_SQRT_2;
        let point = if kind == SupportPointKind::Island && sharp {
            SupportPoint::new(hit.pos, kind)
        } else {
            SupportPoint::with_normal(hit.pos, kind, hit.inward)
        };
        let internal = hit.internal;
        (SupportPoint { internal, ..point }, Some(internal))
    }
}

/// Calls `f` for every pixel in the runs of `a` that is in none of `b`'s.
fn minus(a: &[(u16, u16)], b: &[(u16, u16)], mut f: impl FnMut(usize)) {
    let mut j = 0;
    for &(start, end) in a {
        let mut at = start;
        while at < end {
            while j < b.len() && b[j].1 <= at {
                j += 1;
            }
            let (gap_end, next) = match b.get(j) {
                Some(r) => (r.0.clamp(at, end), r.1.min(end)),
                None => (end, end),
            };
            (at..gap_end).for_each(|i| f(i as usize));
            at = if gap_end == end { end } else { next };
        }
    }
}

struct Hit {
    pos: Vec3,
    inward: Vec3,
    internal: bool,
}

/// The model's undersides, by position in the plane.
struct Faces {
    tris: Vec<([Vec3; 3], bool)>,
    min: Vec2,
    nx: usize,
    ny: usize,
    /// `of[cells[c]..cells[c + 1]]` are the triangles over cell `c`.
    cells: Vec<u32>,
    of: Vec<u32>,
}

const FACE_CELL_MM: f32 = 1.0;

impl Faces {
    fn new(model: &PositionedModel) -> Self {
        let down = |t: &[Vec3; 3]| (t[1] - t[0]).cross(t[2] - t[0]).z < 0.0;
        let outer = model.outer_world_triangles().into_iter();
        let shell = model.shell_world_triangles().into_iter();
        let tris: Vec<_> = outer
            .map(|t| (t, false))
            .chain(shell.map(|t| (t, true)))
            .filter(|(t, _)| down(t))
            .collect();
        let (mut min, mut max) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        for p in tris.iter().flat_map(|t| t.0) {
            min = min.min(p.truncate());
            max = max.max(p.truncate());
        }
        let size = ((max - min) / FACE_CELL_MM).max(Vec2::ZERO);
        let (nx, ny) = (size.x as usize + 1, size.y as usize + 1);
        let mut out = Self {
            tris,
            min,
            nx,
            ny,
            cells: vec![0; nx * ny + 1],
            of: Vec::new(),
        };
        if out.tris.is_empty() {
            return out;
        }
        let covers: Vec<_> = out
            .tris
            .iter()
            .map(|(t, _)| {
                let lo = t[0].min(t[1]).min(t[2]).truncate();
                out.span(lo, t[0].max(t[1]).max(t[2]).truncate())
            })
            .collect();
        let over = |c: &[usize; 4]| {
            let [x0, x1, y0, y1] = *c;
            (y0..=y1).flat_map(move |y| (x0..=x1).map(move |x| y * nx + x))
        };
        for c in covers.iter().flat_map(over) {
            out.cells[c + 1] += 1;
        }
        for c in 0..nx * ny {
            out.cells[c + 1] += out.cells[c];
        }
        let mut next = out.cells.clone();
        out.of = vec![0; out.cells[nx * ny] as usize];
        for (t, cover) in covers.iter().enumerate() {
            for c in over(cover) {
                out.of[next[c] as usize] = t as u32;
                next[c] += 1;
            }
        }
        out
    }

    /// The cells between two corners: `[x0, x1, y0, y1]`.
    fn span(&self, lo: Vec2, hi: Vec2) -> [usize; 4] {
        let cell = |v: f32, n: usize| ((v / FACE_CELL_MM).max(0.0) as usize).min(n - 1);
        let (lo, hi) = (lo - self.min, hi - self.min);
        [
            cell(lo.x, self.nx),
            cell(hi.x, self.nx),
            cell(lo.y, self.ny),
            cell(hi.y, self.ny),
        ]
    }

    /// The closest underside within [`ON_FACE_MM`].
    fn nearest(&self, p: Vec3) -> Option<Hit> {
        let around = Vec2::splat(ON_FACE_MM);
        let [x0, x1, y0, y1] = self.span(p.truncate() - around, p.truncate() + around);
        let mut best = (ON_FACE_MM * ON_FACE_MM, None);
        for c in (y0..=y1).flat_map(|y| (x0..=x1).map(move |x| y * self.nx + x)) {
            for &t in &self.of[self.cells[c] as usize..self.cells[c + 1] as usize] {
                let tri = &self.tris[t as usize].0;
                let q = closest_on_triangle(p, tri);
                let d = q.distance_squared(p);
                if d < best.0 {
                    best = (d, Some((q, t as usize)));
                }
            }
        }
        best.1.map(|(pos, t)| {
            let (tri, internal) = &self.tris[t];
            let out = (tri[1] - tri[0]).cross(tri[2] - tri[0]);
            Hit {
                pos,
                inward: -out.normalize_or_zero(),
                internal: *internal,
            }
        })
    }
}

/// The point of a triangle closest to `p`: inside it, else on the closest edge.
fn closest_on_triangle(p: Vec3, t: &[Vec3; 3]) -> Vec3 {
    let n = (t[1] - t[0]).cross(t[2] - t[0]);
    let inside = (0..3).all(|i| {
        let (a, b) = (t[i], t[(i + 1) % 3]);
        (b - a).cross(p - a).dot(n) >= 0.0
    });
    if inside && n.length_squared() > 0.0 {
        return p - n * ((p - t[0]).dot(n) / n.length_squared());
    }
    (0..3)
        .map(|i| {
            let (a, ab) = (t[i], t[(i + 1) % 3] - t[i]);
            let len2 = ab.length_squared();
            if len2 > 0.0 {
                a + ab * ((p - a).dot(ab) / len2).clamp(0.0, 1.0)
            } else {
                a
            }
        })
        .min_by(|a, b| a.distance_squared(p).total_cmp(&b.distance_squared(p)))
        .unwrap_or(t[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SupportSession;
    use oni_geo::{place_on_plate, Infill, Mesh, Triangle};

    /// A box; `inward` turns its faces to the inside, as a hollow's wall is.
    fn cuboid(min: Vec3, size: Vec3, inward: bool) -> Mesh {
        let v = |i: usize| {
            min + size * Vec3::new((i & 1) as f32, (i >> 1 & 1) as f32, (i >> 2 & 1) as f32)
        };
        #[rustfmt::skip]
        let faces = [
            [0, 2, 1], [1, 2, 3], [4, 5, 6], [5, 7, 6], [0, 1, 4], [1, 5, 4],
            [2, 6, 3], [3, 6, 7], [0, 4, 2], [2, 4, 6], [1, 3, 5], [3, 7, 5],
        ];
        let tri = |[a, b, c]: [usize; 3]| {
            if inward {
                Triangle::new(v(a), v(c), v(b))
            } else {
                Triangle::new(v(a), v(b), v(c))
            }
        };
        Mesh::new(faces.into_iter().map(tri).collect())
    }

    /// Boxes as `(min, size)`, in world coordinates.
    fn scene(boxes: &[([f32; 3], [f32; 3])]) -> PositionedModel {
        let tris = boxes
            .iter()
            .flat_map(|&(min, size)| cuboid(min.into(), size.into(), false).triangles);
        PositionedModel::new(Mesh::new(tris.collect()))
    }

    fn found(model: &PositionedModel, cfg: &SupportConfig) -> Vec<SupportPoint> {
        contacts(
            model,
            &FineSolid::build(model),
            &[],
            cfg,
            &BlockedAreas::default(),
            &Reached::default(),
        )
    }

    fn auto(model: &PositionedModel) -> Vec<SupportPoint> {
        found(model, &SupportConfig::default())
    }

    /// A 30 mm slab leaning `slope` degrees, turned a little so nothing lines up with the raster.
    fn leaning_slab(slope: f32) -> PositionedModel {
        place_on_plate(
            cuboid(Vec3::ZERO, Vec3::new(30.0, 30.0, 4.0), false),
            Vec3::ONE,
            [slope.to_radians(), 0.0, 0.4],
            Vec3::new(60.0, 60.0, 5.0),
        )
    }

    #[test]
    fn a_small_ledge_holds_itself_and_a_long_one_does_not() {
        let ledge = |out: f32| {
            scene(&[
                ([0.0, 0.0, 0.0], [10.0, 10.0, 12.0]),
                ([9.0, 0.0, 6.0], [1.0 + out, 10.0, 2.0]),
            ])
        };
        assert!(auto(&ledge(0.8)).is_empty(), "a fold needs no scar");
        let points = auto(&ledge(4.0));
        assert!(points.len() >= 3, "got {}", points.len());
        assert!(points
            .iter()
            .all(|p| p.pos.x > 10.0 && (p.pos.z - 6.0).abs() < 1e-3));
    }

    #[test]
    fn every_loose_piece_is_anchored_however_close_or_small() {
        // The last is 0.2 mm wide: under a cell of the grid this used to be done on.
        let model = scene(&[
            ([0.0, 0.0, 5.0], [0.8, 0.8, 5.0]),
            ([1.5, 0.0, 5.0], [0.8, 0.8, 5.0]),
            ([4.0, 0.0, 7.0], [0.2, 0.2, 3.0]),
            ([0.0, 0.0, 10.0], [5.0, 0.8, 1.0]),
        ]);
        let points = auto(&model);
        for (x, z) in [(0.4, 5.0), (1.9, 5.0), (4.1, 7.0)] {
            assert!(
                points.iter().any(|p| p.kind == SupportPointKind::Island
                    && (p.pos.x - x).abs() < 0.45
                    && (p.pos.z - z).abs() < 0.05),
                "nothing under the piece at x = {x}: {points:?}"
            );
        }
    }

    /// A nub under a ledge short enough to hold itself. It starts 0.04 mm below the ledge, between
    /// two layers of the raster here, but prints loose for two layers of 20 um.
    #[test]
    fn a_piece_loose_for_a_layer_or_two_of_the_print_is_anchored() {
        let model = scene(&[
            ([0.0, 0.0, 0.0], [10.0, 10.0, 20.0]),
            ([9.0, 0.0, 12.1], [1.9, 10.0, 2.0]),
            ([10.3, 5.0, 12.06], [0.4, 0.4, 0.5]),
        ]);
        let cfg = SupportConfig::default();
        let tips = |layer_um| {
            SupportSession::for_print(&model, &cfg, layer_um)
                .unwrap()
                .build(&Default::default(), &[])
                .tips
        };
        assert!(tips(None).is_empty());
        let found = tips(Some(20));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contact.distance(Vec3::new(10.5, 5.2, 12.06)) < 0.05);
        // In 100 um layers it prints joined to the ledge.
        assert!(tips(Some(100)).is_empty());
    }

    #[test]
    fn a_flat_underside_is_covered_at_the_spacing() {
        for spacing in [2.0, 3.0, 4.5] {
            let cfg = SupportConfig {
                point_spacing_mm: spacing,
                ..SupportConfig::default()
            };
            let points = found(&scene(&[([0.0, 0.0, 6.0], [24.0, 16.0, 2.0])]), &cfg);
            let nearest = |p: Vec3, skip: usize| {
                let others = points.iter().enumerate().filter(|(i, _)| *i != skip);
                others
                    .map(|(_, q)| q.pos.distance(p))
                    .fold(f32::MAX, f32::min)
            };
            for (i, p) in points.iter().enumerate() {
                assert!(nearest(p.pos, i) > 0.45 * spacing, "crowded at {}", p.pos);
            }
            for (x, y) in (0..=24).flat_map(|x| (0..=16).map(move |y| (x, y))) {
                let gap = nearest(Vec3::new(x as f32, y as f32, 6.0), usize::MAX);
                assert!(gap < 1.1 * spacing, "bare at {x}, {y}: {gap} mm");
            }
        }
    }

    #[test]
    fn steeper_faces_get_fewer_and_walls_none() {
        let count = |slope| auto(&leaning_slab(slope)).len();
        let (shallow, steep, limit, wall) = (count(20.0), count(40.0), count(44.0), count(50.0));
        assert!(
            shallow > steep && steep > limit,
            "{shallow} {steep} {limit}"
        );
        // Inside the overhang angle a slope still has to be held.
        assert!(
            3 * limit > shallow,
            "{shallow} at 20 degrees, {limit} at 44"
        );
        assert!(wall < shallow / 4, "{wall} on a wall");
    }

    /// Between two faces past the overhang angle there can still be a long bottom edge, and that
    /// starts in mid-air.
    #[test]
    fn the_edge_between_two_walls_is_held_along_its_length() {
        let points = auto(&leaning_slab(46.0));
        assert!(points.len() >= 8, "{} under a 30 mm edge", points.len());
    }

    #[test]
    fn a_blocked_spot_gives_way_to_one_a_support_can_reach() {
        // The ledge's far end, where it droops most, is right above a block.
        let model = scene(&[
            ([0.0, 0.0, 0.0], [10.0, 6.0, 20.0]),
            ([9.0, 0.0, 12.0], [4.0, 6.0, 2.0]),
            ([12.4, -4.0, 0.0], [12.0, 14.0, 10.0]),
        ]);
        let cfg = SupportConfig::default();
        let s = SupportSession::new(&model, &cfg)
            .unwrap()
            .build(&Default::default(), &[]);
        let ledge = |p: Vec3| (p.z - 12.0).abs() < 0.05;
        assert!(s.tips.iter().filter(|t| ledge(t.contact)).count() >= 2);
        assert!(s.unsupported.is_empty(), "{:?}", s.unsupported);
    }

    /// A hollow box has one overhang, the roof of its cavity, so it isolates the toggle.
    #[test]
    fn internal_support_toggle_governs_the_cavity_roof() {
        let hollow = |turn: f32| {
            let mut m = place_on_plate(
                cuboid(Vec3::ZERO, Vec3::splat(30.0), false),
                Vec3::ONE,
                [turn, 0.0, 0.0],
                Vec3::new(30.0, 30.0, 0.0),
            );
            m.hollow_shell = Some(cuboid(Vec3::splat(2.0), Vec3::splat(26.0), true).into());
            m
        };
        let on = SupportConfig::default();
        let off = SupportConfig {
            support_internal: false,
            ..on
        };
        assert!(on.support_internal, "a bare roof is a real span");

        let mut model = hollow(0.0);
        let roof = found(&model, &on);
        assert!(roof.len() > 40 && roof.iter().all(|p| p.internal));
        assert!(found(&model, &off).is_empty());

        // Supports on the model are off by default, but a cavity has no plate to reach.
        let built = SupportSession::new(&model, &on)
            .unwrap()
            .build(&Default::default(), &[]);
        assert!(!on.allow_on_model && built.unsupported.is_empty());
        assert!(!built.pillars.is_empty() && built.pillars.iter().all(|p| !p.on_plate));

        // Infill holds itself, and holds up the roof where it meets it.
        model.infill = Some(Infill::default());
        let with_infill = found(&model, &on);
        assert!(with_infill.iter().all(|p| p.internal && p.pos.z > 27.0));
        assert!(with_infill.len() <= roof.len());

        // The outer surface is supported either way.
        let tipped = found(&hollow(0.6), &off);
        assert!(!tipped.is_empty() && tipped.iter().all(|p| !p.internal));
    }

    #[test]
    fn row_differences() {
        let diff = |a: &[(u16, u16)], b: &[(u16, u16)]| {
            let mut out = Vec::new();
            minus(a, b, |i| out.push(i));
            out
        };
        assert_eq!(diff(&[(2, 6)], &[]), [2, 3, 4, 5]);
        assert_eq!(diff(&[(2, 6)], &[(0, 9)]), [0; 0]);
        assert_eq!(diff(&[(0, 9)], &[(1, 3), (5, 6)]), [0, 3, 4, 6, 7, 8]);
        assert_eq!(diff(&[(0, 2), (4, 8)], &[(1, 5), (7, 12)]), [0, 5, 6]);
    }
}
