// SPDX-License-Identifier: AGPL-3.0-or-later
//! The view cube: a small cube in the corner of the 3D view that turns with the camera.
//!
//! It shows which way the view is looking, and it is the way to change that: click a face to
//! look at the plate from that side, an edge or a corner to look from between two or three of
//! them, or drag the cube to turn the view. Twenty-six directions in the space four buttons
//! took.

use crate::camera::Camera;
use crate::theme;
use glam::{Vec2, Vec3};

/// The six faces: outward normal, the two in-face axes, and the name of the view from there.
/// The front of the printer is the -Y side of the plate.
const FACES: [(Vec3, Vec3, Vec3, &str); 6] = [
    (Vec3::NEG_Y, Vec3::X, Vec3::Z, "Front"),
    (Vec3::Y, Vec3::NEG_X, Vec3::Z, "Back"),
    (Vec3::X, Vec3::Y, Vec3::Z, "Right"),
    (Vec3::NEG_X, Vec3::NEG_Y, Vec3::Z, "Left"),
    (Vec3::Z, Vec3::X, Vec3::Y, "Top"),
    (Vec3::NEG_Z, Vec3::X, Vec3::NEG_Y, "Bottom"),
];
/// Where a face's middle patch ends and its edge patches begin, on a face that runs -1..1.
const INNER: f32 = 0.56;

/// One clickable patch of the cube: its outline on screen and the direction to look from.
pub struct Patch {
    pub corners: [Vec2; 4],
    /// Unit direction from the plate toward the eye for this view.
    pub from: Vec3,
    /// Index into the faces this patch lies on, for the label.
    pub face: usize,
    /// The middle of a face (the patch that carries the name).
    pub centre: bool,
}

/// The patches of the faces turned toward the viewer, as seen by `cam`, in a square of side
/// `2 * radius` centred on the origin (screen Y down). Nine per visible face: the middle looks
/// straight at that face, the rim looks from the edge or corner it borders.
pub fn patches(cam: &Camera, radius: f32) -> Vec<Patch> {
    let (right, up) = cam.basis();
    let eye = cam.eye_dir();
    // The cube's corner is sqrt(3) from its centre: scale so it always fits the square.
    let scale = radius / 3.0_f32.sqrt();
    let project = |p: Vec3| Vec2::new(p.dot(right), -p.dot(up)) * scale;
    let cuts = [-1.0, -INNER, INNER, 1.0];
    let mut out = Vec::new();
    for (face, (n, u, w, _)) in FACES.into_iter().enumerate() {
        if n.dot(eye) <= 0.02 {
            continue;
        }
        for i in 0..3 {
            for j in 0..3 {
                let at = |a: f32, b: f32| project(n + u * a + w * b);
                let (a0, a1, b0, b1) = (cuts[i], cuts[i + 1], cuts[j], cuts[j + 1]);
                // Middle patch: the face itself. Rim patches lean toward their neighbours.
                let lean = n + u * (i as f32 - 1.0) + w * (j as f32 - 1.0);
                out.push(Patch {
                    corners: [at(a0, b0), at(a1, b0), at(a1, b1), at(a0, b1)],
                    from: lean.normalize(),
                    face,
                    centre: i == 1 && j == 1,
                });
            }
        }
    }
    out
}

/// Whether `p` lies inside the convex quad `q` (either winding).
fn inside(q: &[Vec2; 4], p: Vec2) -> bool {
    let mut sign = 0.0f32;
    for k in 0..4 {
        let (a, b) = (q[k], q[(k + 1) % 4]);
        let cross = (b - a).perp_dot(p - a);
        if cross.abs() < 1e-6 {
            continue;
        }
        if sign == 0.0 {
            sign = cross.signum();
        } else if cross.signum() != sign {
            return false;
        }
    }
    true
}

/// The direction to look from for a click at `p` (relative to the cube's centre), if it lands
/// on the cube.
#[cfg(test)]
pub fn pick(cam: &Camera, radius: f32, p: Vec2) -> Option<Vec3> {
    patches(cam, radius)
        .into_iter()
        .find(|patch| inside(&patch.corners, p))
        .map(|patch| patch.from)
}

/// The camera `cam` turned to look from `from`. Straight up or down has no heading of its
/// own, so it keeps the one the view has, squared up to the nearest side of the plate.
pub fn looking_from(cam: &Camera, from: Vec3) -> Camera {
    use std::f32::consts::FRAC_PI_2;
    let mut goal = *cam;
    let limit = crate::camera::ViewPreset::Top.angles().1;
    goal.pitch = from.z.clamp(-1.0, 1.0).asin().clamp(-limit, limit);
    goal.yaw = if from.truncate().length() < 1e-3 {
        (cam.yaw / FRAC_PI_2).round() * FRAC_PI_2
    } else {
        from.y.atan2(from.x)
    };
    goal
}

/// What the pointer did on the cube this frame.
pub enum Used {
    /// Clicked a patch: look from this direction.
    LookFrom(Vec3),
    /// Dragged: turn the view by this many pixels.
    Turn(egui::Vec2),
}

/// Draw the cube in `ui` and report what the pointer did on it.
pub fn show(ui: &mut egui::Ui, cam: &Camera, side: f32) -> Option<Used> {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click_and_drag());
    let centre = rect.center();
    let radius = side * 0.5 - 2.0;
    let to_screen = |v: Vec2| egui::pos2(centre.x + v.x, centre.y + v.y);
    let hover = response
        .hover_pos()
        .map(|p| Vec2::new(p.x - centre.x, p.y - centre.y));
    let painter = ui.painter_at(rect);
    let all = patches(cam, radius);
    let hot = hover.and_then(|h| all.iter().position(|p| inside(&p.corners, h)));
    let eye = cam.eye_dir();
    for (i, patch) in all.iter().enumerate() {
        // Faces turned further from the eye are darker, which is what makes it read as a cube.
        let facing = FACES[patch.face].0.dot(eye).clamp(0.0, 1.0);
        let fill = if hot == Some(i) {
            theme::ACCENT.gamma_multiply(0.85)
        } else {
            let g = (58.0 + 46.0 * facing) as u8;
            egui::Color32::from_gray(g)
        };
        let points: Vec<egui::Pos2> = patch.corners.iter().map(|c| to_screen(*c)).collect();
        painter.add(egui::Shape::convex_polygon(
            points,
            fill,
            egui::Stroke::new(0.5, egui::Color32::from_gray(30)),
        ));
    }
    for patch in all.iter().filter(|p| p.centre) {
        let mid = patch.corners.iter().copied().sum::<Vec2>() / 4.0;
        // A face seen nearly edge-on has no room for its name.
        let facing = FACES[patch.face].0.dot(eye);
        if facing > 0.35 {
            painter.text(
                to_screen(mid),
                egui::Align2::CENTER_CENTER,
                FACES[patch.face].3,
                egui::FontId::proportional(10.5),
                egui::Color32::from_gray(235),
            );
        }
    }
    if response.dragged() {
        return Some(Used::Turn(response.drag_delta()));
    }
    if response.clicked() {
        return hot.map(|i| Used::LookFrom(all[i].from));
    }
    response.on_hover_text(
        "Click a face, an edge or a corner to look from there. Drag to turn the view.",
    );
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::ViewPreset;

    fn cam(preset: ViewPreset) -> Camera {
        let mut c = Camera::default();
        c.look_from(preset);
        c
    }

    /// Looking from the front, the middle of the cube is the front face; its right rim leads
    /// to the front-right edge and its top-right corner to the corner above that. Nothing is
    /// picked beside the cube.
    #[test]
    fn faces_edges_and_corners_lead_to_their_views() {
        let c = cam(ViewPreset::Front);
        let r = 40.0;
        let s = r / 3.0_f32.sqrt();
        assert!((pick(&c, r, Vec2::ZERO).unwrap() - Vec3::NEG_Y).length() < 1e-4);
        let edge = pick(&c, r, Vec2::new(0.8 * s, 0.0)).unwrap();
        assert!(
            (edge - Vec3::new(1.0, -1.0, 0.0).normalize()).length() < 1e-4,
            "{edge}"
        );
        // Screen Y runs down: up on the cube is a negative Y.
        let corner = pick(&c, r, Vec2::new(0.8 * s, -0.8 * s)).unwrap();
        assert!(
            (corner - Vec3::new(1.0, -1.0, 1.0).normalize()).length() < 1e-4,
            "{corner}"
        );
        assert!(pick(&c, r, Vec2::new(r * 0.95, r * 0.95)).is_none());
        // From the home view three faces show, 27 patches, and each visible face is offered.
        let home = cam(ViewPreset::Home);
        let all = patches(&home, r);
        assert_eq!(all.len(), 27);
        for want in [Vec3::NEG_Y, Vec3::X, Vec3::Z] {
            assert!(all
                .iter()
                .any(|p| p.centre && (p.from - want).length() < 1e-4));
        }
    }

    /// A picked direction becomes that view: the eye ends up on that side, the top view keeps
    /// a squared-up heading, and a face click gives exactly the named preset.
    #[test]
    fn a_direction_becomes_a_view() {
        let home = cam(ViewPreset::Home);
        for (dir, preset) in [
            (Vec3::NEG_Y, ViewPreset::Front),
            (Vec3::Y, ViewPreset::Back),
            (Vec3::X, ViewPreset::Right),
        ] {
            let got = looking_from(&home, dir);
            assert!((got.eye_dir() - cam(preset).eye_dir()).length() < 1e-4);
        }
        let corner = Vec3::new(1.0, -1.0, 1.0).normalize();
        assert!((looking_from(&home, corner).eye_dir() - corner).length() < 1e-4);
        let top = looking_from(&home, Vec3::Z);
        assert!(top.eye_dir().z > 0.99);
        assert_eq!(
            top.yaw,
            cam(ViewPreset::Front).yaw,
            "home looks from the front-right: front it is"
        );
        assert_eq!(top.target, home.target, "the view turns, it does not jump");
    }
}
