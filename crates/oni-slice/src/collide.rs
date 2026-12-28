// SPDX-License-Identifier: AGPL-3.0-or-later
//! Do two models on the plate run into each other?
//!
//! Overlapping rafts and crossing supports are normal: that is how a plate gets full. A knee that
//! vanishes into a bust is not. In a presupported file supports, raft and figure are one mesh, so
//! the difference has to come from the shape: **supports and rafts are thin, bodies are not**.
//!
//! Both models are put on one voxel grid, their closed hollows are filled in per layer (a hollow
//! body is a thin shell), and whatever is nowhere [`THIN_MM`] thick is dropped. Where something of
//! both is left in the same place, they collide.
//!
//! Tried out on four presupported parts pushed into each other in 3179 positions (2026-12-28): no
//! warning in the 930 where only supports or rafts ran through anything, one in all 1893 where the
//! bodies shared over 200 mm³, and 23 of the smallest overlaps (25 mm³ at most) missed. At 1.5 mm
//! it warned about supports (theirs are 1.4 mm thick); at 2.5 mm it missed more.
//!
//! What it cannot know: supports or a raft thicker than that look like a body, and a blade or a
//! strand of hair thinner than that looks like a support.

use crate::multi::MultiSlicer;
use crate::slicer::{SliceParams, Slicer};
use glam::{IVec3, Vec2, Vec3};
use oni_geo::{Aabb, PositionedModel};
use oni_types::{AntiAlias, Mirror, Resolution};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const CELL_MM: f32 = 0.5;
/// What fits in here is a support or a raft.
pub const THIN_MM: f32 = 2.0;
/// Rafts live below this. Bodies that overlap only here are not reported.
pub const RAFT_ZONE_MM: f32 = 3.0;
/// Less than this in common is a touch, not a collision.
const MIN_VOLUME_MM3: f32 = 1.0;
/// Radius of the ball that has to fit, in cells.
const BALL: i32 = (THIN_MM * 0.5 / CELL_MM) as i32;

/// Two models sharing the same space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Collision {
    /// Where it starts: in the middle of the lowest part they share, at its underside.
    pub start: Vec3,
    /// Box around everything they share.
    pub aabb: Aabb,
    pub volume_mm3: f32,
}

const SOLID: u8 = 1;
const FILLED: u8 = 2;

/// A block of cells, `lo` being the first one in the grid all models share (cell 0 starts at the
/// world origin).
struct Block {
    lo: IVec3,
    size: IVec3,
    cells: Vec<u8>,
}

impl Block {
    fn index(&self, c: IVec3) -> Option<usize> {
        let c = c - self.lo;
        (c.min_element() >= 0 && c.cmplt(self.size).all())
            .then(|| ((c.z * self.size.y + c.y) * self.size.x + c.x) as usize)
    }

    /// What is at a cell; nothing, outside the block.
    fn at(&self, c: IVec3) -> u8 {
        self.index(c).map_or(0, |i| self.cells[i])
    }

    /// Whether a ball of the least thickness fits somewhere around this cell.
    fn thick(&self, c: IVec3, ball: &[IVec3]) -> bool {
        ball.iter()
            .any(|&d| ball.iter().all(|&e| self.at(c + d + e) & FILLED != 0))
    }
}

/// A model to hold against others, without its supports. Slicing it is nearly all of the work, so it
/// is done once, by whoever needs it first, however many neighbors it has.
pub struct Body {
    model: PositionedModel,
    ready: Mutex<Option<Arc<Block>>>,
}

impl Body {
    /// Costs nothing yet. Supports made by us are left out here, exactly.
    pub fn new(model: PositionedModel) -> Self {
        Self {
            model: PositionedModel {
                supports: None,
                ..model
            },
            ready: Mutex::new(None),
        }
    }

    /// `None` when there is nothing to it, or `cancelled` was set; then the next one tries again.
    fn voxels(&self, cancelled: &AtomicBool) -> Option<Arc<Block>> {
        // Another pair may be at it: waiting for that is quicker than doing it again.
        let mut ready = self.ready.lock().unwrap_or_else(|e| e.into_inner());
        if ready.is_none() {
            let bounds = self.model.world_aabb()?;
            if !bounds.min.is_finite() || !bounds.max.is_finite() {
                return None;
            }
            *ready = Some(Arc::new(voxelize(&self.model, &bounds, cancelled)?));
        }
        ready.clone()
    }
}

/// Voxelize the whole of `model`, whose bounds are `bb`.
fn voxelize(model: &PositionedModel, bb: &Aabb, cancelled: &AtomicBool) -> Option<Block> {
    // One empty cell around it, so the outside is one piece.
    let first = (bb.min.truncate() / CELL_MM).floor().as_ivec2() - 1;
    let last = (bb.max.truncate() / CELL_MM).ceil().as_ivec2() + 1;
    let (nx, ny) = ((last - first).x as usize, (last - first).y as usize);
    // Nothing below the plate prints.
    let bottom = ((bb.min.z / CELL_MM).floor() as i32).max(0);
    let top = ((bb.max.z / CELL_MM).ceil() as i32).max(bottom);
    let (lo, size) = (first.extend(bottom), (last - first).extend(top - bottom));
    let params = SliceParams {
        resolution: Resolution::new(nx as u32, ny as u32),
        pixel_size_um: (CELL_MM * 1000.0, CELL_MM * 1000.0),
        layer_height_um: (CELL_MM * 1000.0) as u32,
        plate_origin_mm: first.as_vec2() * CELL_MM,
        mirror: Mirror::None,
        antialias: AntiAlias::Grayscale { samples: 4 },
        xy_compensation_mm: [0.0, 0.0],
    };
    let slicer = MultiSlicer::new(std::slice::from_ref(model));
    let mut block = Block {
        lo,
        size,
        cells: vec![0; size.x as usize * size.y as usize * size.z as usize],
    };
    let mut outside = vec![false; nx * ny];
    let mut stack: Vec<usize> = Vec::new();
    for z in bottom..top {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let Ok(layer) = slicer.slice_layer(z as u32, &params) else {
            continue;
        };
        // Half covered or more is solid.
        let solid = |i: usize| layer.bitmap.pixels[i] >= 128;
        outside.fill(false);
        outside[0] = true;
        stack.push(0);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % nx, i / nx);
            let mut visit = |n: usize| {
                if !outside[n] && !solid(n) {
                    outside[n] = true;
                    stack.push(n);
                }
            };
            if x > 0 {
                visit(i - 1);
            }
            if x + 1 < nx {
                visit(i + 1);
            }
            if y > 0 {
                visit(i - nx);
            }
            if y + 1 < ny {
                visit(i + nx);
            }
        }
        for i in (0..nx * ny).filter(|&i| !outside[i]) {
            let c = IVec3::new((i % nx) as i32 + first.x, (i / nx) as i32 + first.y, z);
            if let Some(at) = block.index(c) {
                block.cells[at] = FILLED | if solid(i) { SOLID } else { 0 };
            }
        }
    }
    Some(block)
}

/// Whether two models run into each other, supports and rafts aside: ours are known, the ones
/// inside a presupported mesh are told by being thin.
///
/// `None` as well when `cancelled` was set: the caller has to look at the flag.
pub fn find_collision(a: &Body, b: &Body, cancelled: &AtomicBool) -> Option<Collision> {
    // Boxes first: most pairs that come here do not even share those.
    let (box_a, box_b) = (a.model.world_aabb()?, b.model.world_aabb()?);
    let shared = Aabb {
        min: box_a.min.max(box_b.min),
        max: box_a.max.min(box_b.max),
    };
    if !shared.min.is_finite()
        || !shared.max.is_finite()
        || shared.size().min_element() <= 0.0
        || shared.max.z <= RAFT_ZONE_MM
    {
        return None;
    }
    // One after the other, never holding on to both: two pairs can not wait for each other.
    let (va, vb) = (a.voxels(cancelled)?, b.voxels(cancelled)?);
    let first = (shared.min.max(Vec3::new(f32::MIN, f32::MIN, 0.0)) / CELL_MM)
        .floor()
        .as_ivec3();
    let last = (shared.max / CELL_MM).ceil().as_ivec3();
    let (lo, size) = (first, last - first);
    let place = |c: IVec3| {
        let c = c - lo;
        (c.min_element() >= 0 && c.cmplt(size).all())
            .then(|| ((c.z * size.y + c.y) * size.x + c.x) as usize)
    };

    let reach = -BALL..=BALL;
    let ball: Vec<IVec3> = reach
        .clone()
        .flat_map(|x| reach.clone().map(move |y| (x, y)))
        .flat_map(|(x, y)| reach.clone().map(move |z| IVec3::new(x, y, z)))
        .filter(|d| d.length_squared() <= BALL * BALL)
        .collect();

    let mut both = vec![false; size.x as usize * size.y as usize * size.z as usize];
    for z in first.z..last.z {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        for y in first.y..last.y {
            for x in first.x..last.x {
                let c = IVec3::new(x, y, z);
                both[place(c)?] =
                    va.at(c) & vb.at(c) & FILLED != 0 && va.thick(c, &ball) && vb.thick(c, &ball);
            }
        }
    }

    // Piece by piece: a piece in the raft zone alone is not one, and neither is something standing
    // free inside a hollow, which shares the filled-in space and touches nothing.
    let raft_top = (RAFT_ZONE_MM / CELL_MM).round() as i32;
    let mut above = 0usize;
    let mut found: Vec<IVec3> = Vec::new();
    let mut lowest: Option<(i32, Vec2)> = None;
    let mut stack: Vec<IVec3> = Vec::new();
    for seed in 0..both.len() {
        if !both[seed] {
            continue;
        }
        let s = seed as i32;
        both[seed] = false;
        stack.push(lo + IVec3::new(s % size.x, s / size.x % size.y, s / size.x / size.y));
        let (mut piece, mut touches) = (Vec::new(), false);
        while let Some(c) = stack.pop() {
            piece.push(c);
            touches |= va.at(c) & vb.at(c) & SOLID != 0;
            for d in [IVec3::X, IVec3::Y, IVec3::Z] {
                for n in [c + d, c - d] {
                    if let Some(i) = place(n).filter(|&i| both[i]) {
                        both[i] = false;
                        stack.push(n);
                    }
                }
            }
        }
        let high = piece.iter().filter(|c| c.z >= raft_top).count();
        if high == 0 || !touches {
            continue;
        }
        above += high;
        let z = piece.iter().map(|c| c.z).min()?;
        if lowest.is_none_or(|(l, _)| z < l) {
            let floor: Vec<Vec2> = piece
                .iter()
                .filter(|c| c.z == z)
                .map(|c| c.truncate().as_vec2() + 0.5)
                .collect();
            lowest = Some((z, floor.iter().sum::<Vec2>() / floor.len() as f32));
        }
        found.append(&mut piece);
    }
    let cell3 = CELL_MM * CELL_MM * CELL_MM;
    if above as f32 * cell3 <= MIN_VOLUME_MM3 {
        return None;
    }
    let (z, middle) = lowest?;
    let min = found.iter().copied().reduce(IVec3::min)?;
    let max = found.iter().copied().reduce(IVec3::max)? + 1;
    Some(Collision {
        start: (middle * CELL_MM).extend(z as f32 * CELL_MM),
        aabb: Aabb {
            min: min.as_vec3() * CELL_MM,
            max: max.as_vec3() * CELL_MM,
        },
        volume_mm3: found.len() as f32 * cell3,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::{Mesh, Primitive};

    fn block(min: [f32; 3], size: [f32; 3]) -> Mesh {
        // The primitive cube stands centered on the origin, 1 mm wide.
        let cube = Primitive::Cube.build(1.0);
        let bb = cube.aabb().unwrap();
        cube.transformed(
            &(glam::Mat4::from_translation(Vec3::from(min))
                * glam::Mat4::from_scale(Vec3::from(size) / bb.size())
                * glam::Mat4::from_translation(-bb.min)),
        )
    }

    /// One mesh out of several blocks, like a presupported file.
    fn part(blocks: &[([f32; 3], [f32; 3])]) -> PositionedModel {
        let all = blocks.iter().flat_map(|(m, s)| block(*m, *s).triangles);
        PositionedModel::new(Mesh::new(all.collect()))
    }

    fn check(a: &PositionedModel, b: &PositionedModel) -> Option<Collision> {
        let go = AtomicBool::new(false);
        let (a, b) = (Body::new(a.clone()), Body::new(b.clone()));
        let found = find_collision(&a, &b, &go);
        assert_eq!(found, find_collision(&b, &a, &go), "whichever comes first");
        found
    }

    #[test]
    fn bodies_in_the_same_place_collide_from_where_they_meet() {
        let a = part(&[([0.0, 0.0, 0.0], [20.0, 20.0, 30.0])]);
        let b = part(&[([15.0, 5.0, 12.0], [20.0, 10.0, 30.0])]);
        let c = check(&a, &b).unwrap();
        assert!(
            (c.start - Vec3::new(17.5, 10.0, 12.0)).length() < 0.6,
            "{c:?}"
        );
        // 5 x 10 x 18, with its edges a little rounded off.
        assert!((750.0..=900.0).contains(&c.volume_mm3), "{c:?}");
        assert!((c.aabb.max.z - 30.0).abs() < 0.6);
        let apart = part(&[([20.5, 5.0, 12.0], [20.0, 10.0, 30.0])]);
        assert_eq!(check(&a, &apart), None);
        // Resting against each other is not a collision.
        let against = part(&[([20.0, 5.0, 12.0], [20.0, 10.0, 30.0])]);
        assert_eq!(check(&a, &against), None);
    }

    /// Everything a full plate of presupported files does on purpose.
    #[test]
    fn rafts_and_supports_may_overlap() {
        let presupported = |x: f32| {
            part(&[
                ([x, 0.0, 0.0], [30.0, 30.0, 1.5]),
                ([x + 1.0, 14.0, 1.0], [1.4, 1.4, 40.0]),
                ([x + 28.0, 14.0, 1.0], [1.4, 1.4, 40.0]),
                ([x + 10.0, 10.0, 20.0], [10.0, 10.0, 20.0]),
            ])
        };
        let a = presupported(0.0);
        assert_eq!(check(&a, &presupported(27.0)), None, "raft and supports");
        // A support right through the other one's body.
        assert_eq!(check(&a, &presupported(14.0)), None);
        assert_eq!(check(&a, &presupported(-14.0)), None);
        // And the bodies themselves.
        let c = check(&a, &presupported(6.0)).unwrap();
        assert!((c.start.z - 20.0).abs() < 0.6, "{c:?}");
        // A thick raft stays under the line.
        let slab = |x: f32| part(&[([x, 0.0, 0.0], [30.0, 30.0, 3.0])]);
        assert_eq!(check(&slab(0.0), &slab(10.0)), None);
    }

    /// Supports made here are known, so they are left out however thick they are.
    #[test]
    fn our_own_supports_are_left_out() {
        let a = part(&[([0.0, 0.0, 0.0], [20.0, 20.0, 30.0])]);
        let mut b = part(&[([30.0, 0.0, 10.0], [20.0, 20.0, 30.0])]);
        b.supports = Some(
            oni_geo::support::SupportStructure {
                solids: vec![block([10.0, 5.0, 0.0], [40.0, 8.0, 12.0])],
                ..Default::default()
            }
            .into(),
        );
        assert_eq!(check(&a, &b), None);
    }

    /// A hollow body is a shell, and still a body; what stands free inside it is not in its way.
    #[test]
    fn a_hollow_body_counts_and_its_inside_is_free() {
        let wall = 1.0;
        let tube = part(&[
            ([0.0, 0.0, 0.0], [30.0, wall, 40.0]),
            ([0.0, 30.0 - wall, 0.0], [30.0, wall, 40.0]),
            ([0.0, 0.0, 0.0], [wall, 30.0, 40.0]),
            ([30.0 - wall, 0.0, 0.0], [wall, 30.0, 40.0]),
        ]);
        let through = part(&[([20.0, 10.0, 10.0], [20.0, 10.0, 10.0])]);
        assert!(check(&tube, &through).is_some());
        let inside = part(&[([10.0, 10.0, 10.0], [10.0, 10.0, 10.0])]);
        assert_eq!(check(&tube, &inside), None);
    }

    #[test]
    fn a_cancelled_search_stops() {
        let body = || Body::new(part(&[([0.0, 0.0, 0.0], [20.0, 20.0, 30.0])]));
        let (a, b) = (body(), body());
        assert_eq!(find_collision(&a, &b, &AtomicBool::new(true)), None);
        // And leaves nothing half done behind.
        assert!(find_collision(&a, &b, &AtomicBool::new(false)).is_some());
    }
}
