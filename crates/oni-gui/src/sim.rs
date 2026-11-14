// SPDX-License-Identifier: AGPL-3.0-or-later
//! The print simulator: the print played back layer by layer, paced by what each layer costs.
//!
//! The clock is print time, from the same per-layer model as the estimate and the file
//! (`PrinterProfile::layer_seconds`), so the slow bottom layers look slow. The 3D view shows it
//! the way the printer does it: the part hanging from the plate, the plate rising out of the
//! vat. The layer view shows the layer being exposed.

use glam::{Mat4, Vec3};
use oni_scene::ResolvedJob;

/// How long playing the whole print takes, in seconds of the user's time.
pub const PLAY_SECONDS: [f32; 5] = [15.0, 30.0, 60.0, 120.0, 300.0];

pub struct Sim {
    /// Print seconds elapsed at the end of each layer.
    ends: Vec<f32>,
    layer_height_mm: f32,
    /// Print seconds elapsed.
    pub t: f32,
    pub playing: bool,
    /// The cut height to put back when the simulator closes.
    pub saved_clip: Option<f32>,
}

impl Sim {
    /// A simulator for `layers` layers of this job, about to play from the start.
    pub fn new(job: &ResolvedJob, layers: u32, saved_clip: Option<f32>) -> Self {
        let mut t = 0.0;
        let ends = (0..layers)
            .map(|i| {
                // A layer with no known time still takes a moment, so the clock always moves.
                t += job.printer.layer_seconds(&job.settings, i).max(0.01);
                t
            })
            .collect();
        Self {
            ends,
            layer_height_mm: job.settings.layer_height_um as f32 / 1000.0,
            t: 0.0,
            playing: true,
            saved_clip,
        }
    }

    pub fn layers(&self) -> u32 {
        self.ends.len() as u32
    }

    /// Print seconds for the whole print.
    pub fn total(&self) -> f32 {
        self.ends.last().copied().unwrap_or(0.0)
    }

    /// The layer being printed at the current time.
    pub fn layer(&self) -> u32 {
        let i = self.ends.partition_point(|end| *end <= self.t);
        (i as u32).min(self.layers().saturating_sub(1))
    }

    /// Jump to the start of a layer.
    pub fn set_layer(&mut self, layer: u32) {
        let layer = layer.min(self.layers().saturating_sub(1));
        self.t = match layer {
            0 => 0.0,
            n => self.ends[n as usize - 1],
        };
    }

    /// Height printed so far, the layer in progress included (mm).
    pub fn height_mm(&self) -> f32 {
        (self.layer() + 1) as f32 * self.layer_height_mm
    }

    /// Move the clock on by `wall_seconds` of the user's time, with the whole print taking
    /// `play_seconds` of it. Stops at the end.
    pub fn advance(&mut self, wall_seconds: f32, play_seconds: f32) {
        if !self.playing {
            return;
        }
        let total = self.total();
        self.t += wall_seconds.max(0.0) * total / play_seconds.max(0.1);
        if self.t >= total {
            self.t = total;
            self.playing = false;
        }
    }

    /// Play, pause, or start again from the beginning when at the end.
    pub fn toggle(&mut self) {
        if !self.playing && self.t >= self.total() {
            self.t = 0.0;
        }
        self.playing = !self.playing;
    }

    /// The scene as the printer holds it: turned upside-down about the plate's long axis (a
    /// turn, not a mirror image, so the part keeps its handedness) with the newest layer at
    /// z = 0, the surface of the vat. The plate ends up above, `height_mm` up.
    pub fn hanging(&self, plate_depth_mm: f32) -> Mat4 {
        Mat4::from_translation(Vec3::new(0.0, plate_depth_mm, self.height_mm()))
            * Mat4::from_rotation_x(std::f32::consts::PI)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sim(ends: &[f32]) -> Sim {
        Sim {
            ends: ends.to_vec(),
            layer_height_mm: 0.05,
            t: 0.0,
            playing: true,
            saved_clip: None,
        }
    }

    /// Two slow bottom layers and three quick ones: the clock spends its time where the
    /// printer does, stops at the end, and starts over from there.
    #[test]
    fn playback_is_paced_by_layer_time() {
        let mut s = sim(&[30.0, 60.0, 62.0, 64.0, 66.0]);
        assert_eq!((s.layers(), s.total(), s.layer()), (5, 66.0, 0));
        // Whole print in 66 s of the user's time: one print second per second.
        s.advance(29.0, 66.0);
        assert_eq!(s.layer(), 0);
        s.advance(2.0, 66.0);
        assert_eq!(s.layer(), 1);
        assert!((s.height_mm() - 0.10).abs() < 1e-6);
        s.advance(30.0, 66.0);
        assert_eq!(s.layer(), 2, "at 61 s the third layer is under way");
        s.advance(100.0, 66.0);
        assert_eq!((s.layer(), s.playing), (4, false));
        assert_eq!(s.t, 66.0);
        s.advance(5.0, 66.0);
        assert_eq!(s.t, 66.0, "paused: the clock stands still");
        s.toggle();
        assert_eq!((s.t, s.playing), (0.0, true));
        // Scrubbing goes to the start of a layer, and stays in range.
        s.set_layer(3);
        assert_eq!((s.t, s.layer()), (62.0, 3));
        s.set_layer(99);
        assert_eq!(s.layer(), 4);
    }

    /// Hanging from the plate: the newest layer sits at the vat surface, the plate is above by
    /// the height printed, and left stays left.
    #[test]
    fn the_part_hangs_from_the_plate() {
        let mut s = sim(&[10.0, 20.0, 30.0, 40.0]);
        s.set_layer(2);
        let m = s.hanging(120.0);
        let h = s.height_mm();
        assert!(
            (m.transform_point3(Vec3::new(50.0, 30.0, h)) - Vec3::new(50.0, 90.0, 0.0)).length()
                < 1e-4
        );
        assert!((m.transform_point3(Vec3::new(50.0, 30.0, 0.0)).z - h).abs() < 1e-5);
        assert!(m.determinant() > 0.0, "a turn, not a mirror image");
    }
}
