// SPDX-License-Identifier: AGPL-3.0-or-later
//! Laying objects out on the plate.

use crate::editor::{Command, CommandError, Editor};
use crate::object::{Object, ObjectId};
use glam::Vec2;

/// Clear space kept between neighboring objects and to the plate's edge, in millimeters.
pub const ARRANGE_GAP_MM: f32 = 3.0;

/// What [`Editor::arrange`] did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Arranged {
    /// Objects that were laid out (locked ones stay where they are).
    pub placed: usize,
    /// False when the objects do not all fit on the plate; they are still laid out, running past
    /// its far edge, so that none overlap.
    pub fits: bool,
}

/// The XY footprint of an object as it prints: the mesh and, when it has them, its supports and
/// raft, which is what actually has to clear its neighbors.
fn footprint(o: &Object) -> Option<(Vec2, Vec2)> {
    let (mut lo, mut hi) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
    let t = o.transform();
    for tri in &o.mesh().triangles {
        for v in tri.vertices {
            let p = t.transform_point3(v).truncate();
            lo = lo.min(p);
            hi = hi.max(p);
        }
    }
    if let Some(b) = o.supports() {
        for solid in &b.structure.solids {
            if let Some(bb) = solid.aabb() {
                lo = lo.min(bb.min.truncate());
                hi = hi.max(bb.max.truncate());
            }
        }
    }
    (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
}

/// A corner for a `size` box on the plate that keeps [`ARRANGE_GAP_MM`] from the plate's edge and
/// from every box in `taken`, as near to `from` as there is one.
///
/// Such a place can always be pushed against a neighbor or the edge, or lined up with `from`, so
/// only those corners are tried.
fn free_spot(from: Vec2, size: Vec2, taken: &[(Vec2, Vec2)], plate: Vec2) -> Option<Vec2> {
    // Boxes laid out a gap apart must count as clear of each other.
    const SLACK: f32 = 1e-3;
    let gap = Vec2::splat(ARRANGE_GAP_MM);
    let last = plate - gap - size;
    let along = |axis: usize| -> Vec<f32> {
        let mut at = vec![from[axis], ARRANGE_GAP_MM];
        for (lo, hi) in taken {
            at.push(hi[axis] + ARRANGE_GAP_MM);
            at.push(lo[axis] - ARRANGE_GAP_MM - size[axis]);
        }
        at.retain(|v| *v >= ARRANGE_GAP_MM - SLACK && *v <= last[axis] + SLACK);
        at.sort_by(f32::total_cmp);
        at.dedup();
        at
    };
    let ys = along(1);
    let mut spots: Vec<Vec2> = along(0)
        .into_iter()
        .flat_map(|x| ys.iter().map(move |y| Vec2::new(x, *y)))
        .collect();
    // Nearest first; at the same distance to the right, then to the front.
    spots.sort_by(|a, b| {
        (a.distance_squared(from))
            .total_cmp(&b.distance_squared(from))
            .then(b.x.total_cmp(&a.x))
            .then(a.y.total_cmp(&b.y))
    });
    spots.into_iter().find(|s| {
        let (lo, hi) = (*s - gap + SLACK, *s + size + gap - SLACK);
        taken
            .iter()
            .all(|(a, b)| hi.x <= a.x || lo.x >= b.x || hi.y <= a.y || lo.y >= b.y)
    })
}

impl Editor {
    /// Put up to `count` copies of an object on its plate, each in the nearest free place, and
    /// select the last one. One undo step. Returns the copies made: fewer than asked when the
    /// plate is full, and none when not even one fits.
    pub fn duplicate(
        &mut self,
        id: ObjectId,
        count: usize,
        plate_mm: (f32, f32),
    ) -> Result<Vec<ObjectId>, CommandError> {
        let o = self.scene.get(id).ok_or(CommandError::NoSuchObject(id))?;
        let placement = o.placement();
        let Some((lo, hi)) = footprint(o) else {
            return Err(CommandError::Invalid("the object is empty"));
        };
        let mut taken: Vec<_> = self
            .scene
            .on_plate(o.plate())
            .filter_map(footprint)
            .collect();
        let was_open = self.in_transaction();
        self.begin();
        let mut copies = Vec::new();
        while copies.len() < count {
            let Some(spot) = free_spot(lo, hi - lo, &taken, plate_mm.into()) else {
                break;
            };
            let mut p = placement;
            p.pos_mm[0] += spot.x - lo.x;
            p.pos_mm[1] += spot.y - lo.y;
            let copy = self.apply(Command::Duplicate(id, p))?;
            copies.push(copy.expect("Duplicate returns the copy's id"));
            taken.push((spot, spot + hi - lo));
        }
        if !was_open {
            self.commit();
        }
        if let Some(last) = copies.last() {
            self.select(Some(*last));
        }
        Ok(copies)
    }

    /// Lay the unlocked objects on the current plate out in rows on a plate of `plate_mm` (X, Y), by their real
    /// footprints, so that nothing overlaps, and center the result. One undo step. Supports move
    /// with their objects; nothing has to be regenerated.
    ///
    /// Rows are filled deepest object first, which keeps the rows even and the layout compact.
    pub fn arrange(&mut self, plate_mm: (f32, f32)) -> Arranged {
        let plate = Vec2::new(plate_mm.0.max(1.0), plate_mm.1.max(1.0));
        let mut items: Vec<(ObjectId, Vec2, Vec2)> = self
            .scene
            .on_plate(self.plate)
            .filter(|o| !o.locked())
            .filter_map(|o| footprint(o).map(|(lo, hi)| (o.id(), lo, hi)))
            .collect();
        if items.is_empty() {
            return Arranged {
                placed: 0,
                fits: true,
            };
        }
        // Deepest first; ties broken by id so the same scene always arranges the same way.
        items.sort_by(|a, b| {
            let (da, db) = (a.2.y - a.1.y, b.2.y - b.1.y);
            db.total_cmp(&da).then(a.0.cmp(&b.0))
        });
        let usable = (plate.x - 2.0 * ARRANGE_GAP_MM).max(1.0);
        // Shelf packing: fill a row left to right, start a new one when the next object would
        // run past the usable width. `slots` holds each object's new footprint corner.
        let mut slots: Vec<Vec2> = Vec::with_capacity(items.len());
        let (mut x, mut y, mut row_depth, mut width) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for (_, lo, hi) in &items {
            let size = *hi - *lo;
            if x > 0.0 && x + size.x > usable {
                x = 0.0;
                y += row_depth + ARRANGE_GAP_MM;
                row_depth = 0.0;
            }
            slots.push(Vec2::new(x, y));
            x += size.x + ARRANGE_GAP_MM;
            width = width.max(x - ARRANGE_GAP_MM);
            row_depth = row_depth.max(size.y);
        }
        let extent = Vec2::new(width, y + row_depth);
        let fits = extent.x <= usable + 1e-3 && extent.y <= plate.y - 2.0 * ARRANGE_GAP_MM + 1e-3;
        // Center the block on the plate; one that is too deep starts at the near edge instead.
        let origin = Vec2::new(
            (plate.x - extent.x) * 0.5,
            ((plate.y - extent.y) * 0.5).max(ARRANGE_GAP_MM),
        );
        let was_open = self.in_transaction();
        self.begin();
        let mut placed = 0;
        for ((id, lo, _), slot) in items.iter().zip(&slots) {
            let shift = origin + *slot - *lo;
            let Some(mut p) = self.scene.get(*id).map(Object::placement) else {
                continue;
            };
            p.pos_mm[0] += shift.x;
            p.pos_mm[1] += shift.y;
            if self.apply(Command::SetPlacement(*id, p)).is_ok() {
                placed += 1;
            }
        }
        if !was_open {
            self.commit();
        }
        Arranged { placed, fits }
    }
}
