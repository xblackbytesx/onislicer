// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where to drill so that every hollow in a model runs empty.
//!
//! A hollow gets one hole as close to the plate as possible, which also vents it while it prints,
//! and one at the far end to let air in. Holes that are already there count. Then the model is
//! checked with the new holes in it, by the check the user sees: whatever still seals (a second
//! hollow leg, say) gets a hole of its own.

use crate::object::{through_one_wall, DrainDepth, DRAIN_PENETRATION_MM};
use glam::{Mat4, Vec3};
use oni_geo::{DrainHole, PositionedModel, ProtectedSide};
use oni_slice::{detect_preflight_unless, SuctionCup, TrapParams, VoxelBlob};
use std::sync::atomic::{AtomicBool, Ordering};

/// Spots tried in a hollow, and ways out of each.
const SPOTS: usize = 300;
const WAYS: usize = 64;
/// The best of those are looked at closely.
const CLOSE_LOOKS: usize = 200;
/// Checking and adding stops after this many times.
const ROUNDS: usize = 3;
/// A hole meets the surface at no more than 45 degrees.
const MIN_FACING: f32 = 0.7;
/// Space kept between a hole and the plate, which would close it.
const OFF_PLATE_MM: f32 = 0.5;
/// What a hole on the side the user wants clean costs, in millimeters of drilling. It is used when
/// there is nowhere else.
const MARKED_SIDE_MM: f32 = 25.0;
/// What drilling through another part of the model first costs, likewise.
const OTHER_PART_MM: f32 = 25.0;

/// The model to drill, and with what.
pub(crate) struct Drill {
    /// As it prints, with the drain holes it has.
    pub model: PositionedModel,
    pub radius_mm: f32,
    /// Depth of a hole that follows the wall, when the object is hollowed here.
    pub through_wall_mm: Option<f32>,
    /// The side to keep clean, in world space.
    pub marked: Option<ProtectedSide>,
}

/// One suggested hole, in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hole {
    /// On the outer surface.
    pub point: Vec3,
    /// Unit direction into the model.
    pub dir: Vec3,
    pub depth: DrainDepth,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Suggestion {
    pub holes: Vec<Hole>,
    /// Hollows the model has, open or not.
    pub hollows: usize,
    /// Of those, the ones that would still trap resin or pull a serious vacuum.
    pub unsolved: usize,
}

/// A way to drill, with where it comes into the hollow.
#[derive(Clone, Copy)]
struct Way {
    hole: Hole,
    entry: Vec3,
    cost: f32,
}

#[derive(Clone, Copy)]
enum End {
    /// Close to the plate.
    Low,
    /// Far from it, and from the hole at this spot.
    High(Vec3),
}

/// `None` when `cancelled` was set before it finished.
pub(crate) fn suggest(d: &Drill, cancelled: &AtomicBool) -> Option<Suggestion> {
    let check = |model: &PositionedModel| {
        let r = detect_preflight_unless(
            std::slice::from_ref(model),
            &TrapParams::default(),
            cancelled,
        );
        (!cancelled.load(Ordering::Relaxed)).then_some(r)
    };
    // The hollows themselves: nothing drilled and no lattice in the way.
    let mut bare = d.model.clone();
    bare.supports = None;
    bare.infill = None;
    bare.drain_holes.clear();
    let hollows: Vec<VoxelBlob> = check(&bare)?.traps.into_iter().map(|t| t.shape).collect();
    if hollows.is_empty() {
        return Some(Suggestion::default());
    }
    d.model.mesh.build_ray_index();

    let mut holes: Vec<Hole> = Vec::new();
    for h in &hollows {
        let there: Vec<Vec3> = d
            .model
            .drain_holes
            .iter()
            .filter_map(|x| enters(x, h))
            .collect();
        let (bottom, top) = heights(h);
        let first = match there[..] {
            [] => best(d, h, End::Low, &[]).map(|w| {
                holes.push(w.hole);
                w.entry
            }),
            [at] => Some(at),
            _ => None,
        };
        let Some(first) = first else { continue };
        let end = if first.z < 0.5 * (bottom + top) {
            End::High(first)
        } else {
            End::Low
        };
        // A small hollow has no room for two.
        let far = |w: &Way| w.entry.distance(first) >= 6.0 * d.radius_mm;
        if let Some(w) = best(d, h, end, &[]).filter(far) {
            holes.push(w.hole);
        }
    }

    let mut drilled = d.model.clone();
    drilled.supports = None;
    for round in 0..=ROUNDS {
        drilled.drain_holes = d.model.drain_holes.clone();
        drilled
            .drain_holes
            .extend(holes.iter().map(|h| h.capsule(d)));
        let left = check(&drilled)?;
        let sealed = |h: &VoxelBlob| {
            left.traps
                .iter()
                .any(|t| 2 * shared(&t.shape, h) > cells(h))
        };
        let cups = |h: &VoxelBlob| -> Vec<&SuctionCup> {
            let within = |c: &&SuctionCup| 2 * shared(&c.shape, h) > cells(&c.shape);
            left.cups
                .iter()
                .filter(|c| c.is_serious())
                .filter(within)
                .collect()
        };
        let unsolved = hollows
            .iter()
            .filter(|h| sealed(h) || !cups(h).is_empty())
            .count();
        let mut more: Vec<Hole> = Vec::new();
        if round < ROUNDS {
            let tried: Vec<Vec3> = holes.iter().map(|h| h.point).collect();
            for h in &hollows {
                if sealed(h) {
                    more.extend(best(d, h, End::Low, &tried).map(|w| w.hole));
                }
                for c in cups(h) {
                    more.extend(best(d, &c.shape, End::Low, &tried).map(|w| w.hole));
                }
            }
        }
        if more.is_empty() {
            return Some(Suggestion {
                holes,
                hollows: hollows.len(),
                unsolved,
            });
        }
        holes.extend(more);
    }
    unreachable!("the last round adds nothing")
}

impl Hole {
    fn capsule(&self, d: &Drill) -> DrainHole {
        let length = match self.depth {
            DrainDepth::ThroughWall => through_one_wall(
                &d.model.mesh,
                d.model.hollow_shell.as_deref(),
                &d.model.transform.inverse(),
                (self.point, self.dir),
                d.radius_mm,
                d.through_wall_mm.unwrap_or(0.0),
            ),
            DrainDepth::Fixed(mm) => mm,
        };
        DrainHole {
            a: self.point - self.dir * 0.5,
            b: self.point + self.dir * length,
            radius_mm: d.radius_mm,
        }
    }
}

/// The best way to drill into `hollow` at that end, not beside any of `tried`.
fn best(d: &Drill, hollow: &VoxelBlob, end: End, tried: &[Vec3]) -> Option<Way> {
    let (bottom, top) = heights(hollow);
    let band = (0.25 * (top - bottom)).max(4.0 * d.radius_mm);
    let spots: Vec<Vec3> = wall_cells(hollow)
        .filter(|p| match end {
            End::Low => p.z <= bottom + band,
            End::High(_) => p.z >= top - band,
        })
        .collect();
    let rays = Rays::new(&d.model)?;
    let mut ways: Vec<Way> = Vec::new();
    for &spot in spots.iter().step_by(spots.len().div_ceil(SPOTS).max(1)) {
        for way in 0..WAYS {
            let out = direction(way);
            let Some((point, normal)) = rays.way_out(spot, out) else {
                continue;
            };
            let on_plate = point.z < d.radius_mm + OFF_PLATE_MM;
            let beside = |t: &Vec3| t.distance(point) < 2.0 * d.radius_mm;
            if on_plate || normal.dot(out) < MIN_FACING || tried.iter().any(beside) {
                continue;
            }
            let Some((wall, room)) = through(hollow, point, -out) else {
                continue;
            };
            let entry = point - out * wall;
            let place = match end {
                End::Low => (entry.z - bottom) + 0.5 * (point.z - bottom).max(0.0),
                End::High(first) => (top - entry.z) - 0.5 * entry.distance(first),
            };
            let marked = d.marked.is_some_and(|m| m.includes(normal));
            let Some(depth) = depth(d, wall, room) else {
                continue;
            };
            ways.push(Way {
                hole: Hole {
                    point,
                    dir: -out,
                    depth,
                },
                entry,
                cost: wall + place + if marked { MARKED_SIDE_MM } else { 0.0 },
            });
        }
    }
    ways.sort_by(|a, b| a.cost.total_cmp(&b.cost));
    ways.truncate(CLOSE_LOOKS);
    ways.into_iter()
        .filter_map(|w| {
            let cost = w.cost + rays.close_look(d, hollow, &w)?;
            Some(Way { cost, ..w })
        })
        .min_by(|a, b| a.cost.total_cmp(&b.cost))
}

/// How deep to drill through `wall` into a hollow that goes on for `room` behind it. `None` when
/// the round end of the hole would eat too far into the wall across.
fn depth(d: &Drill, wall: f32, room: f32) -> Option<DrainDepth> {
    let r = d.radius_mm;
    let past = (room - r).clamp(0.3, 0.3 * DRAIN_PENETRATION_MM);
    let fits = past + r - room <= 0.4 * wall;
    // Better one that follows the wall when the user changes it.
    let follows = d.through_wall_mm.is_some_and(|deep| deep >= wall + 0.5);
    fits.then_some(if follows {
        DrainDepth::ThroughWall
    } else {
        DrainDepth::Fixed(wall + past)
    })
}

/// Rays against the mesh, asked in world space.
struct Rays<'a> {
    model: &'a PositionedModel,
    inverse: Mat4,
    /// From anywhere in the model, this far is outside it.
    reach: f32,
}

impl<'a> Rays<'a> {
    fn new(model: &'a PositionedModel) -> Option<Self> {
        Some(Self {
            model,
            inverse: model.transform.inverse(),
            reach: model.world_aabb()?.size().length() + 1.0,
        })
    }

    fn nearest(&self, from: Vec3, dir: Vec3) -> Option<(f32, usize)> {
        self.model.mesh.ray_nearest(
            self.inverse.transform_point3(from),
            self.inverse.transform_vector3(dir),
        )
    }

    /// Where the straight way from `spot` along `out` leaves the model for good, and the outward
    /// normal there. Looked for from outside, so walls in between don't stop it.
    fn way_out(&self, spot: Vec3, out: Vec3) -> Option<(Vec3, Vec3)> {
        let (t, i) = self.nearest(spot + out * self.reach, -out)?;
        if t >= self.reach {
            return None;
        }
        let v = self.model.mesh.triangles[i]
            .vertices
            .map(|v| self.model.transform.transform_point3(v));
        let n = (v[1] - v[0]).cross(v[2] - v[0]).normalize_or_zero();
        let outward = if n.dot(out) < 0.0 { -n } else { n };
        Some((spot + out * (self.reach - t), outward))
    }

    /// Surfaces crossed from `from` along `dir` within `length`.
    fn crossings(&self, from: Vec3, dir: Vec3, length: f32) -> usize {
        let (mut at, mut n) = (0.0, 0);
        while n < 16 {
            match self.nearest(from + dir * at, dir) {
                Some((t, _)) if at + t < length => {
                    n += 1;
                    at += t + 1e-3;
                }
                _ => break,
            }
        }
        n
    }

    /// What else there is against `w`, once its full width is looked at. `None` when it would come
    /// out of the side of the model on its way in.
    fn close_look(&self, d: &Drill, hollow: &VoxelBlob, w: &Way) -> Option<f32> {
        const AROUND: usize = 8;
        let (point, dir) = (w.hole.point, w.hole.dir);
        let wall = point.distance(w.entry);
        let (u, v) = dir.any_orthonormal_pair();
        // One wall is the outer surface and, for a hollow that is part of the mesh, its own.
        let parts =
            |from: Vec3, length: f32| self.crossings(from, dir, length).saturating_sub(1) / 2;
        let before = 1.0;
        let mut misses = 0;
        for i in 0..AROUND {
            let a = std::f32::consts::TAU * i as f32 / AROUND as f32;
            // Just outside the hole: that has to stay.
            let side = (u * a.cos() + v * a.sin()) * (d.radius_mm + 0.3);
            let start = point + side - dir * self.reach;
            let (t, _) = self.nearest(start, dir)?;
            let deeper = t - self.reach;
            if deeper > (1.2 * d.radius_mm).min(0.8 * wall) {
                return None;
            }
            let inner = (u * a.cos() + v * a.sin()) * (0.8 * d.radius_mm);
            let reached = (0..=4).any(|s| {
                let past = 0.25 * s as f32 * (d.radius_mm + 1.0);
                hollow.holds(w.entry + inner + dir * past)
            });
            misses += usize::from(!reached);
        }
        let others = parts(point - dir * before, before + wall);
        Some(4.0 * misses as f32 / AROUND as f32 + others as f32 * OTHER_PART_MM)
    }
}

/// From the surface at `point` along `dir`: how far to the hollow, and how far it then goes on.
fn through(hollow: &VoxelBlob, point: Vec3, dir: Vec3) -> Option<(f32, f32)> {
    let step = 0.5 * hollow.cell;
    let reach = Vec3::new(hollow.nx as f32, hollow.ny as f32, hollow.nz as f32).length()
        * hollow.cell
        + point.distance(hollow.origin);
    let n = (reach / step) as usize;
    let at = |i: usize| i as f32 * step;
    let from = (0..n).find(|&i| hollow.holds(point + dir * at(i)))?;
    let to = (from..n)
        .find(|&i| !hollow.holds(point + dir * at(i)))
        .unwrap_or(n);
    Some((at(from), at(to) - at(from)))
}

/// Where a hole comes into `hollow`, if it does.
fn enters(hole: &DrainHole, hollow: &VoxelBlob) -> Option<Vec3> {
    let along = hole.b - hole.a;
    let n = (2.0 * along.length() / hollow.cell).ceil().max(1.0) as usize;
    (0..=n)
        .map(|i| hole.a + along * (i as f32 / n as f32))
        .find(|&p| hollow.holds(p))
}

/// The middles of the cells of `b` that lie against its wall.
fn wall_cells(b: &VoxelBlob) -> impl Iterator<Item = Vec3> + '_ {
    // The blob has an empty border, so every cell of it has neighbors.
    let steps = [1, b.nx, b.nx * b.ny];
    (0..b.occ.len())
        .filter(move |&c| b.occ[c] && steps.iter().any(|&s| !b.occ[c - s] || !b.occ[c + s]))
        .map(|c| middle(b, c))
}

fn middle(b: &VoxelBlob, c: usize) -> Vec3 {
    let (i, j, k) = (c % b.nx, c / b.nx % b.ny, c / (b.nx * b.ny));
    b.origin + (Vec3::new(i as f32, j as f32, k as f32) + 0.5) * b.cell
}

/// Lowest and highest point. The blob is cropped to one empty cell around it.
fn heights(b: &VoxelBlob) -> (f32, f32) {
    (b.origin.z + b.cell, b.origin.z + (b.nz - 1) as f32 * b.cell)
}

fn cells(b: &VoxelBlob) -> usize {
    b.occ.iter().filter(|o| **o).count()
}

/// Cells of `a` that lie in `b`.
fn shared(a: &VoxelBlob, b: &VoxelBlob) -> usize {
    (0..a.occ.len())
        .filter(|&c| a.occ[c] && b.holds(middle(a, c)))
        .count()
}

/// One of [`WAYS`] directions spread evenly over the sphere, the same ones every time.
fn direction(i: usize) -> Vec3 {
    let golden = std::f32::consts::PI * (3.0 - 5.0_f32.sqrt());
    let z = 1.0 - 2.0 * (i as f32 + 0.5) / WAYS as f32;
    let (r, a) = ((1.0 - z * z).sqrt(), golden * i as f32);
    Vec3::new(r * a.cos(), r * a.sin(), z)
}
