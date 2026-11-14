// SPDX-License-Identifier: AGPL-3.0-or-later
//! The viewport camera.
//!
//! A turntable: the horizon stays level and world Z stays up, which is what a build plate wants.
//! What makes it feel right is where the motion is anchored:
//!
//! * **Orbit turns the view about a pivot the caller picks**, normally the point of the model
//!   under the cursor when the drag began. That point stays put on screen and the scene revolves
//!   around it, so inspecting a detail never swings it out of view.
//! * **Zoom moves toward the point under the cursor**, which also stays put on screen.
//! * **Pan moves the scene exactly with the pointer** at the depth of the look-at point.
//!
//! All of it is plain math on a small `Copy` struct, so it is tested without a window.

use glam::{Mat4, Quat, Vec2, Vec3};

/// Vertical field of view of the perspective projection. The orthographic projection is sized to
/// show the same extent at the look-at point, so switching between them does not jump.
pub const FOV_Y: f32 = std::f32::consts::FRAC_PI_4;
/// How close the pitch may get to straight up or down (radians short of 90°).
const PITCH_LIMIT: f32 = 1.553; // 89°
const MIN_DISTANCE: f32 = 1.0;
const MAX_DISTANCE: f32 = 5000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Projection {
    #[default]
    Perspective,
    Orthographic,
}

/// A named direction to look from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewPreset {
    /// The default three-quarter view from the front right.
    Home,
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// The point the camera looks at (mm).
    pub target: Vec3,
    /// Heading of the eye around the vertical axis (radians; 0 = on the +X side).
    pub yaw: f32,
    /// Elevation of the eye above the horizon (radians).
    pub pitch: f32,
    /// Eye to target (mm).
    pub distance: f32,
    pub projection: Projection,
}

impl Default for Camera {
    fn default() -> Self {
        let (yaw, pitch) = ViewPreset::Home.angles();
        Self {
            target: Vec3::new(100.0, 60.0, 20.0),
            yaw,
            pitch,
            distance: 300.0,
            projection: Projection::Perspective,
        }
    }
}

impl ViewPreset {
    /// `(yaw, pitch)` of the eye. The front of the printer is the -Y side of the plate, so the
    /// front view looks along +Y.
    pub fn angles(self) -> (f32, f32) {
        use std::f32::consts::{FRAC_PI_2, PI};
        match self {
            ViewPreset::Home => (-1.05, 0.55),
            ViewPreset::Front => (-FRAC_PI_2, 0.0),
            ViewPreset::Back => (FRAC_PI_2, 0.0),
            ViewPreset::Right => (0.0, 0.0),
            ViewPreset::Left => (PI, 0.0),
            ViewPreset::Top => (-FRAC_PI_2, PITCH_LIMIT),
            ViewPreset::Bottom => (-FRAC_PI_2, -PITCH_LIMIT),
        }
    }
}

impl Camera {
    /// Unit vector from the target toward the eye.
    pub fn eye_dir(&self) -> Vec3 {
        Vec3::new(
            self.pitch.cos() * self.yaw.cos(),
            self.pitch.cos() * self.yaw.sin(),
            self.pitch.sin(),
        )
    }

    pub fn eye(&self) -> Vec3 {
        self.target + self.eye_dir() * self.distance
    }

    /// The rotation that carries +X onto [`eye_dir`](Self::eye_dir): the camera's attitude.
    fn attitude(yaw: f32, pitch: f32) -> Quat {
        Quat::from_rotation_z(yaw) * Quat::from_rotation_y(-pitch)
    }

    /// World-space `(right, up)` of the screen.
    pub fn basis(&self) -> (Vec3, Vec3) {
        let forward = -self.eye_dir();
        let right = forward.cross(Vec3::Z).normalize_or_zero();
        (right, right.cross(forward).normalize_or_zero())
    }

    /// World to clip space. Depth runs 0..1 with Y up, which is what wgpu expects.
    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        use glam::camera::rh::{proj::directx, view::look_at_mat4};
        let view = look_at_mat4(self.eye(), self.target, Vec3::Z);
        // Planes follow the distance so depth precision holds from a close-up to the whole plate.
        let near = (self.distance * 0.01).max(0.05);
        let far = self.distance * 4.0 + 2000.0;
        let proj = match self.projection {
            Projection::Perspective => directx::perspective(FOV_Y, aspect, near, far),
            Projection::Orthographic => {
                let half_h = self.distance * (FOV_Y * 0.5).tan();
                let half_w = half_h * aspect;
                directx::orthographic(-half_w, half_w, -half_h, half_h, near, far)
            }
        };
        proj * view
    }

    /// The ray through a point of the view. `ndc` is in `[-1, 1]` with Y up.
    pub fn ray(&self, aspect: f32, ndc: Vec2) -> (Vec3, Vec3) {
        let inv = self.view_proj(aspect).inverse();
        let near = inv.project_point3(Vec3::new(ndc.x, ndc.y, 0.0));
        let far = inv.project_point3(Vec3::new(ndc.x, ndc.y, 1.0));
        (near, (far - near).normalize_or_zero())
    }

    /// Where a world point lands in the view (`[-1, 1]`, Y up), or `None` behind the eye.
    #[cfg(test)]
    pub fn project(&self, aspect: f32, p: Vec3) -> Option<Vec2> {
        let clip = self.view_proj(aspect) * p.extend(1.0);
        (clip.w > 1e-6).then(|| Vec2::new(clip.x, clip.y) / clip.w)
    }

    /// World millimetres per pixel at the target's depth, for a view `height_px` tall.
    pub fn mm_per_pixel(&self, height_px: f32) -> f32 {
        2.0 * self.distance * (FOV_Y * 0.5).tan() / height_px.max(1.0)
    }

    /// Turn the view by `d_yaw` / `d_pitch` (radians) about `pivot`. The eye and the look-at
    /// point move together as one rigid body around the pivot, so the pivot keeps its place on
    /// screen and the pan the user had set up is not thrown away.
    pub fn orbit(&mut self, pivot: Vec3, d_yaw: f32, d_pitch: f32) {
        let before = Self::attitude(self.yaw, self.pitch);
        self.yaw += d_yaw;
        self.pitch = (self.pitch + d_pitch).clamp(-PITCH_LIMIT, PITCH_LIMIT);
        // From the angles actually applied, so a drag stopped by the pitch limit turns by what
        // happened, not by what was asked.
        let turn = Self::attitude(self.yaw, self.pitch) * before.inverse();
        self.target = pivot + turn * (self.target - pivot);
    }

    /// Slide the view by a pointer movement in pixels (screen Y down), in a view `height_px`
    /// tall: the point under the pointer at the target's depth follows it.
    pub fn pan(&mut self, delta_px: Vec2, height_px: f32) {
        let (right, up) = self.basis();
        let k = self.mm_per_pixel(height_px);
        self.target += (-right * delta_px.x + up * delta_px.y) * k;
    }

    /// Scale the distance by `factor` (below 1 zooms in) keeping `anchor` where it is on screen.
    pub fn zoom(&mut self, anchor: Vec3, factor: f32) {
        let new = (self.distance * factor).clamp(MIN_DISTANCE, MAX_DISTANCE);
        let f = new / self.distance;
        self.target = anchor + (self.target - anchor) * f;
        self.distance = new;
    }

    /// Where the ray through `ndc` meets the plane through the target facing the eye: the anchor
    /// to use for zoom and orbit when the pointer is over empty space.
    pub fn point_at_target_depth(&self, aspect: f32, ndc: Vec2) -> Vec3 {
        let (o, d) = self.ray(aspect, ndc);
        let n = self.eye_dir();
        let denom = d.dot(n);
        if denom.abs() < 1e-6 {
            return self.target;
        }
        o + d * ((self.target - o).dot(n) / denom)
    }

    /// Look from a named direction, keeping the target and distance.
    pub fn look_from(&mut self, preset: ViewPreset) {
        (self.yaw, self.pitch) = preset.angles();
    }

    /// Look at the box `min..max` from the current direction, far enough back that all of it is
    /// in view at this aspect ratio.
    pub fn frame(&mut self, min: Vec3, max: Vec3, aspect: f32) {
        self.target = (min + max) * 0.5;
        let radius = ((max - min).length() * 0.5).max(1.0);
        // The bounding sphere has to fit the narrower of the two fields of view.
        let half_v = FOV_Y * 0.5;
        let half_h = (half_v.tan() * aspect.max(0.1)).atan();
        self.distance = (radius / half_v.min(half_h).sin() * 1.1).clamp(MIN_DISTANCE, MAX_DISTANCE);
    }

    /// A camera part of the way from `self` to `to` (`t` in 0..=1), for short view transitions.
    /// The heading takes the short way round.
    pub fn toward(&self, to: &Camera, t: f32) -> Camera {
        use std::f32::consts::{PI, TAU};
        let t = t.clamp(0.0, 1.0);
        let d_yaw = (to.yaw - self.yaw + PI).rem_euclid(TAU) - PI;
        Camera {
            target: self.target.lerp(to.target, t),
            yaw: self.yaw + d_yaw * t,
            pitch: self.pitch + (to.pitch - self.pitch) * t,
            distance: self.distance + (to.distance - self.distance) * t,
            projection: to.projection,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASPECT: f32 = 1.6;

    fn cam() -> Camera {
        Camera {
            target: Vec3::new(40.0, 30.0, 10.0),
            distance: 120.0,
            ..Camera::default()
        }
    }

    /// The property that makes orbiting usable: the pivot does not move on screen, whichever way
    /// the view is turned and wherever the pivot is.
    #[test]
    fn orbiting_keeps_the_pivot_fixed_on_screen() {
        for pivot in [Vec3::new(70.0, 10.0, 25.0), Vec3::new(40.0, 30.0, 10.0)] {
            for (dy, dp) in [(0.4, 0.0), (0.0, 0.3), (-0.7, -0.5), (2.0, 0.2)] {
                let mut c = cam();
                let before = c.project(ASPECT, pivot).unwrap();
                let dist = (c.eye() - pivot).length();
                c.orbit(pivot, dy, dp);
                let after = c.project(ASPECT, pivot).unwrap();
                assert!(
                    (before - after).length() < 1e-3,
                    "{pivot} {dy} {dp}: {before} -> {after}"
                );
                assert!(((c.eye() - pivot).length() - dist).abs() < 1e-2);
            }
        }
    }

    /// Pushed against the pitch limit, the view stops there and the pivot still holds.
    #[test]
    fn orbiting_into_the_pitch_limit_stops_cleanly() {
        let mut c = cam();
        let pivot = Vec3::new(60.0, 20.0, 5.0);
        let before = c.project(ASPECT, pivot).unwrap();
        c.orbit(pivot, 0.0, 5.0);
        assert!(c.pitch <= PITCH_LIMIT + 1e-6);
        assert!((c.project(ASPECT, pivot).unwrap() - before).length() < 1e-3);
        // The horizon is still level: screen-right has no vertical component.
        assert!(c.basis().0.z.abs() < 1e-6);
    }

    #[test]
    fn zooming_keeps_the_anchor_fixed_on_screen() {
        for projection in [Projection::Perspective, Projection::Orthographic] {
            let mut c = Camera {
                projection,
                ..cam()
            };
            let anchor = c.point_at_target_depth(ASPECT, Vec2::new(0.6, -0.4));
            let before = c.project(ASPECT, anchor).unwrap();
            c.zoom(anchor, 0.5);
            assert!((c.distance - 60.0).abs() < 1e-3);
            assert!((c.project(ASPECT, anchor).unwrap() - before).length() < 1e-3);
        }
    }

    /// Panning by a pointer movement moves the scene by exactly that many pixels.
    #[test]
    fn panning_follows_the_pointer() {
        let mut c = cam();
        let (w, h) = (1280.0, 800.0);
        let p = c.target;
        c.pan(Vec2::new(64.0, -40.0), h);
        let ndc = c.project(w / h, p).unwrap();
        let px = Vec2::new(ndc.x * w * 0.5, -ndc.y * h * 0.5);
        assert!((px - Vec2::new(64.0, -40.0)).length() < 0.5, "{px}");
    }

    /// A ray through a projected point passes back through that point.
    #[test]
    fn ray_and_project_are_inverses() {
        let c = cam();
        let p = Vec3::new(55.0, 12.0, 30.0);
        let ndc = c.project(ASPECT, p).unwrap();
        let (o, d) = c.ray(ASPECT, ndc);
        let closest = o + d * (p - o).dot(d);
        assert!((closest - p).length() < 1e-2);
    }

    /// Framing shows the whole box, snugly, at wide and tall aspect ratios alike.
    #[test]
    fn framing_fits_the_box() {
        let (min, max) = (Vec3::new(0.0, 0.0, 0.0), Vec3::new(218.0, 122.0, 220.0));
        for aspect in [2.2, 1.0, 0.5] {
            let mut c = cam();
            c.frame(min, max, aspect);
            let mut extent = 0.0f32;
            for i in 0..8 {
                let corner = Vec3::new(
                    if i & 1 == 0 { min.x } else { max.x },
                    if i & 2 == 0 { min.y } else { max.y },
                    if i & 4 == 0 { min.z } else { max.z },
                );
                let ndc = c.project(aspect, corner).unwrap();
                extent = extent.max(ndc.x.abs()).max(ndc.y.abs());
            }
            assert!(
                extent <= 1.0,
                "aspect {aspect}: a corner is off screen ({extent})"
            );
            assert!(
                extent > 0.45,
                "aspect {aspect}: the box is lost in the view ({extent})"
            );
        }
    }

    /// The front view really is the front of the printer: +X to the right, +Z up, looking along +Y.
    #[test]
    fn presets_look_from_where_they_say() {
        let mut c = cam();
        c.look_from(ViewPreset::Front);
        let (right, up) = c.basis();
        assert!((right - Vec3::X).length() < 1e-5 && (up - Vec3::Z).length() < 1e-5);
        assert!((c.eye_dir() + Vec3::Y).length() < 1e-5);
        c.look_from(ViewPreset::Top);
        assert!(c.eye_dir().z > 0.999);
        assert!(
            (c.basis().0 - Vec3::X).length() < 1e-3,
            "top view keeps +X to the right"
        );
    }

    /// A view transition turns the short way, not all the way round.
    #[test]
    fn transitions_take_the_short_way_round() {
        let a = Camera { yaw: 3.0, ..cam() };
        let b = Camera { yaw: -3.0, ..cam() };
        let mid = a.toward(&b, 0.5);
        assert!((mid.yaw - std::f32::consts::PI).abs() < 0.01, "{}", mid.yaw);
        assert_eq!(a.toward(&b, 1.0).distance, b.distance);
    }
}
