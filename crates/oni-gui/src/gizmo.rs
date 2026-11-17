// SPDX-License-Identifier: AGPL-3.0-or-later
//! Transform gizmos: the handles drawn on the selected object to move, rotate and scale it.
//!
//! The handles keep a constant size on screen, are drawn over everything, and are picked in
//! screen space (distance from the pointer to the drawn line, in pixels), so they are as easy
//! to grab from far away as from close up. Dragging one edits a single axis, always measured
//! from where the drag started, so the result does not drift with pointer jitter.

use crate::camera::Camera;
use crate::render::LineVertex;
use glam::{Vec2, Vec3};
use oni_scene::Placement;

/// Length of a handle on screen (pixels).
const HANDLE_PX: f32 = 96.0;
/// How close the pointer must be to a handle to grab it (pixels).
const GRAB_PX: f32 = 9.0;
const RING_SEGMENTS: usize = 64;
const AXES: [Vec3; 3] = [Vec3::X, Vec3::Y, Vec3::Z];
// X, Y, Z in vermilion, bluish green and sky blue: the usual red, green, blue order, shifted to
// hues that stay apart for red-green colour blindness.
const COLORS: [[f32; 3]; 3] = [[0.95, 0.45, 0.20], [0.20, 0.78, 0.60], [0.40, 0.70, 1.0]];
const HOT: [f32; 3] = [1.0, 0.90, 0.30];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Move,
    Rotate,
    Scale,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Move, Mode::Rotate, Mode::Scale];
    pub fn label(self) -> &'static str {
        match self {
            Mode::Move => "Move",
            Mode::Rotate => "Rotate",
            Mode::Scale => "Scale",
        }
    }
    /// The key that selects it (the letters PrusaSlicer and its relatives use).
    pub fn key(self) -> egui::Key {
        match self {
            Mode::Move => egui::Key::M,
            Mode::Rotate => egui::Key::R,
            Mode::Scale => egui::Key::S,
        }
    }
}

/// A gizmo placed in the world for this frame.
#[derive(Clone, Copy)]
pub struct Gizmo {
    pub mode: Mode,
    /// Centre of the selected object (mm).
    pub origin: Vec3,
    /// Handle length in millimetres at this zoom.
    pub length: f32,
}

/// A drag in progress on one handle.
#[derive(Clone, Copy)]
pub struct Drag {
    pub mode: Mode,
    pub axis: usize,
    /// The gizmo origin when the drag began; the drag is measured about this fixed point.
    origin: Vec3,
    /// The placement when the drag began.
    start: Placement,
    /// Where on the handle the drag began: distance along the axis (move, scale) or the angle
    /// around it in radians (rotate).
    grab: f32,
    /// All three scale axes follow (the object's proportions are locked).
    uniform: bool,
}

/// Parameter along the line `origin + t * axis` of the point closest to the ray `(o, d)`.
/// `None` when the ray runs parallel to the axis and no such point is defined.
fn axis_param(origin: Vec3, axis: Vec3, o: Vec3, d: Vec3) -> Option<f32> {
    let w = origin - o;
    let (b, e) = (axis.dot(d), axis.dot(w));
    let denom = 1.0 - b * b;
    (denom.abs() > 1e-5).then(|| (b * d.dot(w) - e) / denom)
}

/// Two unit vectors spanning the plane perpendicular to `axis`, chosen so that an angle measured
/// from the first toward the second is a positive (right-handed) rotation about the axis.
fn ring_basis(axis: usize) -> (Vec3, Vec3) {
    (AXES[(axis + 1) % 3], AXES[(axis + 2) % 3])
}

/// Angle around `axis` at which the ray meets the ring's plane.
fn ring_angle(origin: Vec3, axis: usize, o: Vec3, d: Vec3) -> Option<f32> {
    let n = AXES[axis];
    let denom = d.dot(n);
    if denom.abs() < 1e-4 {
        return None; // looking along the plane: no stable answer
    }
    let p = o + d * ((origin - o).dot(n) / denom) - origin;
    let (u, v) = ring_basis(axis);
    Some(p.dot(v).atan2(p.dot(u)))
}

fn wrap(angle: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (angle + PI).rem_euclid(TAU) - PI
}

/// Distance in pixels from `p` to the segment `a..b`.
fn segment_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let t = if ab.length_squared() > 1e-9 {
        ((p - a).dot(ab) / ab.length_squared()).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p - (a + ab * t)).length()
}

impl Gizmo {
    /// A gizmo at `origin`, sized to stay the same on screen in a view `height_px` tall.
    pub fn new(mode: Mode, origin: Vec3, cam: &Camera, height_px: f32) -> Self {
        // Scale by the distance to the gizmo itself so it also holds its size off-centre.
        let depth = (cam.eye() - origin).length().max(1.0);
        let length = HANDLE_PX * cam.mm_per_pixel(height_px) * depth / cam.distance;
        Self {
            mode,
            origin,
            length,
        }
    }

    /// The polyline of handle `axis`, world space.
    fn handle(&self, axis: usize) -> Vec<Vec3> {
        match self.mode {
            Mode::Move | Mode::Scale => {
                vec![self.origin, self.origin + AXES[axis] * self.length]
            }
            Mode::Rotate => {
                let (u, v) = ring_basis(axis);
                (0..=RING_SEGMENTS)
                    .map(|i| {
                        let a = i as f32 / RING_SEGMENTS as f32 * std::f32::consts::TAU;
                        self.origin + (u * a.cos() + v * a.sin()) * self.length
                    })
                    .collect()
            }
        }
    }

    /// The handle under the pointer, if any. `pointer` and `size` are in pixels, origin top-left.
    pub fn hit(&self, cam: &Camera, pointer: Vec2, size: Vec2) -> Option<usize> {
        let aspect = size.x / size.y;
        let to_px = |p: Vec3| {
            cam.project(aspect, p)
                .map(|n| Vec2::new((n.x + 1.0) * 0.5 * size.x, (1.0 - n.y) * 0.5 * size.y))
        };
        let mut best: Option<(f32, usize)> = None;
        for axis in 0..3 {
            let line: Vec<Option<Vec2>> = self.handle(axis).into_iter().map(to_px).collect();
            for pair in line.windows(2) {
                if let (Some(a), Some(b)) = (pair[0], pair[1]) {
                    let d = segment_distance(pointer, a, b);
                    if d <= GRAB_PX && best.is_none_or(|(bd, _)| d < bd) {
                        best = Some((d, axis));
                    }
                }
            }
        }
        best.map(|(_, axis)| axis)
    }

    /// Start dragging handle `axis` with the ray `(o, d)` under the pointer.
    pub fn grab(
        &self,
        axis: usize,
        start: Placement,
        uniform: bool,
        o: Vec3,
        d: Vec3,
    ) -> Option<Drag> {
        let grab = match self.mode {
            Mode::Move | Mode::Scale => axis_param(self.origin, AXES[axis], o, d)?,
            Mode::Rotate => ring_angle(self.origin, axis, o, d)?,
        };
        // A scale handle grabbed at its root would turn a hair of motion into a huge factor.
        if self.mode == Mode::Scale && grab.abs() < self.length * 0.05 {
            return None;
        }
        Some(Drag {
            mode: self.mode,
            axis,
            origin: self.origin,
            start,
            grab,
            uniform,
        })
    }

    /// Lines to draw: the three handles, the hot one highlighted.
    pub fn lines(&self, hot: Option<usize>, out: &mut Vec<LineVertex>) {
        let mut seg = |a: Vec3, b: Vec3, color: [f32; 3]| {
            out.push(LineVertex {
                pos: a.to_array(),
                color,
            });
            out.push(LineVertex {
                pos: b.to_array(),
                color,
            });
        };
        for axis in 0..3 {
            let color = if hot == Some(axis) { HOT } else { COLORS[axis] };
            let line = self.handle(axis);
            for pair in line.windows(2) {
                seg(pair[0], pair[1], color);
            }
            let (tip, dir) = (self.origin + AXES[axis] * self.length, AXES[axis]);
            let (u, v) = ring_basis(axis);
            let h = self.length * 0.09;
            match self.mode {
                // An arrowhead: four lines back from the tip.
                Mode::Move => {
                    for side in [u, -u, v, -v] {
                        seg(tip, tip - dir * h * 2.2 + side * h * 0.8, color);
                    }
                }
                // A box outline at the tip.
                Mode::Scale => {
                    let c = [u + v, u - v, -u - v, -u + v].map(|k| tip + k * h * 0.6);
                    for i in 0..4 {
                        seg(c[i], c[(i + 1) % 4], color);
                    }
                }
                Mode::Rotate => {}
            }
        }
    }
}

impl Drag {
    /// The placement for the ray `(o, d)` now under the pointer, or `None` when the ray gives no
    /// stable answer this frame (keep the previous placement).
    pub fn update(&self, o: Vec3, d: Vec3) -> Option<Placement> {
        let mut p = self.start;
        match self.mode {
            Mode::Move => {
                let t = axis_param(self.origin, AXES[self.axis], o, d)?;
                p.pos_mm[self.axis] += t - self.grab;
            }
            Mode::Rotate => {
                let a = ring_angle(self.origin, self.axis, o, d)?;
                p.rot_deg[self.axis] += wrap(a - self.grab).to_degrees();
            }
            Mode::Scale => {
                let t = axis_param(self.origin, AXES[self.axis], o, d)?;
                // Pulling the handle to twice its grabbed distance doubles the size. Never
                // through zero: a handle dragged past the centre stops at a sliver.
                let factor = (t / self.grab).max(0.01);
                for (k, s) in p.scale_pct.iter_mut().enumerate() {
                    if self.uniform || k == self.axis {
                        *s *= factor;
                    }
                }
            }
        }
        p.is_finite_placement().then_some(p)
    }
}

/// Finite in every component (a degenerate ray must never reach the document).
trait Finite {
    fn is_finite_placement(&self) -> bool;
}

impl Finite for Placement {
    fn is_finite_placement(&self) -> bool {
        self.pos_mm
            .iter()
            .chain(&self.rot_deg)
            .chain(&self.scale_pct)
            .all(|v| v.is_finite())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::ViewPreset;

    const SIZE: Vec2 = Vec2::new(1200.0, 800.0);

    fn cam() -> Camera {
        let mut c = Camera {
            target: Vec3::new(50.0, 50.0, 10.0),
            distance: 200.0,
            ..Camera::default()
        };
        c.look_from(ViewPreset::Home);
        c
    }

    /// The ray through a world point, as the pointer over that point would give.
    fn ray_at(c: &Camera, p: Vec3) -> (Vec3, Vec3) {
        c.ray(SIZE.x / SIZE.y, c.project(SIZE.x / SIZE.y, p).unwrap())
    }

    fn px(c: &Camera, p: Vec3) -> Vec2 {
        let n = c.project(SIZE.x / SIZE.y, p).unwrap();
        Vec2::new((n.x + 1.0) * 0.5 * SIZE.x, (1.0 - n.y) * 0.5 * SIZE.y)
    }

    #[test]
    fn handles_keep_their_size_on_screen() {
        for distance in [60.0, 200.0, 900.0] {
            let c = Camera { distance, ..cam() };
            let g = Gizmo::new(Mode::Move, c.target, &c, SIZE.y);
            // The vertical handle is seen nearly side-on from the home view.
            let len = (px(&c, g.origin + Vec3::Z * g.length) - px(&c, g.origin)).length();
            assert!(
                len > HANDLE_PX * 0.6 && len < HANDLE_PX * 1.1,
                "{distance}: {len}"
            );
        }
    }

    #[test]
    fn the_handle_under_the_pointer_is_hit_and_empty_space_is_not() {
        let c = cam();
        for mode in Mode::ALL {
            let g = Gizmo::new(mode, c.target, &c, SIZE.y);
            for axis in 0..3 {
                let line = g.handle(axis);
                // A point well along the handle, clear of the shared origin.
                let on = line[line.len() / 3].lerp(line[line.len() / 3 + 1], 0.8);
                assert_eq!(
                    g.hit(&c, px(&c, on), SIZE),
                    Some(axis),
                    "{mode:?} axis {axis}"
                );
            }
            assert_eq!(g.hit(&c, Vec2::new(30.0, 30.0), SIZE), None);
        }
    }

    /// Dragging a move handle moves the object by what the pointer travelled along that axis,
    /// and only along that axis.
    #[test]
    fn a_move_drag_follows_the_pointer_along_its_axis() {
        let c = cam();
        let g = Gizmo::new(Mode::Move, c.target, &c, SIZE.y);
        for (axis, dir) in AXES.into_iter().enumerate() {
            let grab_at = g.origin + dir * 10.0;
            let (o, d) = ray_at(&c, grab_at);
            let drag = g.grab(axis, Placement::default(), true, o, d).unwrap();
            let (o, d) = ray_at(&c, grab_at + dir * 25.0);
            let p = drag.update(o, d).unwrap();
            for k in 0..3 {
                let want = if k == axis { 25.0 } else { 0.0 };
                assert!(
                    (p.pos_mm[k] - want).abs() < 0.05,
                    "axis {axis}: {:?}",
                    p.pos_mm
                );
            }
        }
    }

    /// Turning a ring by a quarter turns the object by 90 degrees about that axis, in the
    /// right-handed sense.
    #[test]
    fn a_rotate_drag_turns_by_the_angle_swept() {
        let c = cam();
        let g = Gizmo::new(Mode::Rotate, c.target, &c, SIZE.y);
        for axis in 0..3 {
            let (u, v) = ring_basis(axis);
            let (o, d) = ray_at(&c, g.origin + u * g.length);
            let drag = g.grab(axis, Placement::default(), true, o, d).unwrap();
            let (o, d) = ray_at(&c, g.origin + v * g.length);
            let p = drag.update(o, d).unwrap();
            assert!(
                (p.rot_deg[axis] - 90.0).abs() < 0.5,
                "axis {axis}: {:?}",
                p.rot_deg
            );
        }
        assert!((AXES[0].cross(ring_basis(0).0) - ring_basis(0).1).length() < 1e-6);
    }

    /// Scaling is a ratio from where the handle was grabbed; locked proportions scale all axes.
    #[test]
    fn a_scale_drag_is_a_ratio_and_respects_the_proportion_lock() {
        let c = cam();
        let g = Gizmo::new(Mode::Scale, c.target, &c, SIZE.y);
        let grab_at = g.origin + Vec3::X * g.length;
        let (o, d) = ray_at(&c, grab_at);
        let (o2, d2) = ray_at(&c, g.origin + Vec3::X * g.length * 1.5);
        let free = g.grab(0, Placement::default(), false, o, d).unwrap();
        let p = free.update(o2, d2).unwrap();
        assert!((p.scale_pct[0] - 150.0).abs() < 0.5 && p.scale_pct[1] == 100.0);
        let locked = g.grab(0, Placement::default(), true, o, d).unwrap();
        let p = locked.update(o2, d2).unwrap();
        assert!(
            p.scale_pct.iter().all(|s| (s - 150.0).abs() < 0.5),
            "{:?}",
            p.scale_pct
        );
        // Grabbed at the root, a scale handle refuses: the ratio would be meaningless.
        let (o, d) = ray_at(&c, g.origin);
        assert!(g.grab(0, Placement::default(), true, o, d).is_none());
    }
}
