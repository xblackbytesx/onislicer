// SPDX-License-Identifier: AGPL-3.0-or-later
//! The README screenshots, rendered from the real app without a window (`make screenshots`).
//!
//! Every picture is a scripted state of the app: the same model, job, camera, window size and
//! renderer each run, so a picture changes only when the app does. The app is driven through
//! `egui_kittest` with a wgpu renderer; the harness prefers a CPU adapter, and the Makefile runs
//! it on Mesa's lavapipe, so the pixels do not depend on the GPU of whoever runs it.
//!
//! The model is Sukuna by Bulkamancer (a torso), which is not ours to ship: it is read from the
//! ignored `screenshots/` folder (`ONI_SHOTS_MODEL` to point elsewhere). Without it the
//! pictures use the built-in daruma, so anyone can still run this.
//!
//! Ignored by `cargo test`; run with
//! `cargo test --release -p oni-gui readme_screenshots -- --ignored --nocapture`.

use super::*;
use crate::tools::{LayoutTool, PrepareTool};
use egui_kittest::Harness;
use std::time::{Duration, Instant};

/// Logical window size and scale: 1600 x 1000 points at 1.25, so 2000 x 1250 pixels.
const SIZE: [f32; 2] = [1600.0, 1000.0];
const PPP: f32 = 1.25;

const PRINTER: &str = "elegoo/saturn-4-ultra";
const RESIN: &str = "anycubic/abs-like-pro-2-black";
const LAYER_UM: u32 = 20;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Shots<'a> {
    h: Harness<'a, App>,
    out: PathBuf,
}

impl Shots<'_> {
    fn app(&mut self) -> &mut App {
        self.h.state_mut()
    }

    /// Frames until the background work is done and the UI has stopped changing.
    fn settle(&mut self) {
        let start = Instant::now();
        loop {
            self.h.step();
            let app = self.h.state_mut();
            if app.acts.is_empty()
                && app.editor.is_settled()
                && app.editor.is_checked()
                && app.workers.activity().is_none()
                && app.slice.is_none()
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(3600),
                "background work did not settle"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // Camera flights, layouts that size themselves from the last frame, textures.
        for _ in 0..30 {
            self.h.step();
        }
    }

    fn act(&mut self, act: Act) {
        self.app().acts.push(act);
        self.settle();
    }

    /// The camera, placed directly: no flight, the same framing every run.
    fn camera(&mut self, target: Vec3, yaw_deg: f32, pitch_deg: f32, distance: f32) {
        let app = self.app();
        app.fly = None;
        app.cam.target = target;
        app.cam.yaw = yaw_deg.to_radians();
        app.cam.pitch = pitch_deg.to_radians();
        app.cam.distance = distance;
    }

    /// Looks at the middle of what is on the plate from a heading and elevation (degrees), at
    /// `zoom` times a distance that fits its height.
    fn view(&mut self, yaw_deg: f32, pitch_deg: f32, zoom: f32) {
        let plate = self.app().plate();
        let height = self.app().plate_height_mm.max(20.0);
        let target = Vec3::new(plate.x * 0.5, plate.y * 0.5, height * 0.5);
        self.camera(target, yaw_deg, pitch_deg, height * 2.4 * zoom);
    }

    /// Writes `<name>.png`. Returns true when this is the last picture asked for
    /// (`ONI_SHOTS_STOP_AFTER=<name>`, for working on one picture without the rest).
    fn shoot(&mut self, name: &str) -> bool {
        self.settle();
        let image = self.h.render().expect("render");
        let path = self.out.join(format!("{name}.png"));
        image.save(&path).expect("write png");
        println!("wrote {}", path.display());
        std::env::var("ONI_SHOTS_STOP_AFTER").is_ok_and(|v| v == name)
    }
}

#[test]
#[ignore = "renders the README screenshots; run through `make screenshots`"]
fn readme_screenshots() {
    let out = std::env::var_os("ONI_SHOTS_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("docs/screenshots"));
    std::fs::create_dir_all(&out).expect("output folder");
    let model = std::env::var_os("ONI_SHOTS_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("screenshots/option_1_torso_grin.stl"));

    let h = Harness::builder()
        .with_size(SIZE)
        .with_pixels_per_point(PPP)
        .with_max_steps(u64::MAX)
        .wgpu()
        .build_eframe(|cc| App::new(cc, Vec::new()));
    let mut s = Shots { h, out };
    s.h.remove_cursor();

    // The job: the print-verified 20 um profile.
    s.app().acts.extend([
        Act::SetPrinter(Some(ProfileId(PRINTER.into()))),
        Act::SetResin(Some(ProfileId(RESIN.into()))),
        Act::SetLayerHeight(LAYER_UM),
    ]);
    s.settle();

    // The torso is exported Y-up, as sculpting tools do: stood up, it faces -Y, the front of
    // the plate. The daruma is already upright and faces -Y.
    let torso = model.exists();
    if torso {
        let bytes = std::fs::read(&model).expect("read model");
        let mesh = oni_geo::load_stl_bytes(&bytes).expect("parse model");
        s.app().add_mesh("Sukuna torso", mesh);
    } else {
        println!(
            "{} not found: using the built-in daruma instead",
            model.display()
        );
        s.app().acts.push(Act::AddPrimitive(Primitive::Daruma));
    }
    s.settle();
    let id = s.app().editor.selection().expect("the model is selected");
    let (face, stand) = if torso {
        (Vec3::Z, 90.0)
    } else {
        (-Vec3::Y, 0.0)
    };
    let placement = s.app().editor.scene().get(id).expect("model").placement();
    s.act(Act::Cmd(Command::SetPlacement(
        id,
        Placement {
            rot_deg: [stand, 0.0, 0.0],
            ..placement
        },
    )));

    // 1. Layout: the model standing on the plate, the job in the top bar.
    s.view(-60.0, 15.0, 1.0);
    if s.shoot("layout") {
        return;
    }

    // 2. Orient: the face marked as the side to keep clean, then auto-orient, which tilts the
    //    model for the fewest supports while keeping them off the face.
    s.act(Act::LayoutTool(LayoutTool::Orient));
    s.act(Act::Cmd(Command::SetProtectedSide(
        id,
        Some(oni_geo::ProtectedSide {
            dir: face,
            reach_deg: oni_geo::ProtectedSide::DEFAULT_REACH_DEG,
        }),
    )));
    s.act(Act::Orient(id));
    s.view(-70.0, 15.0, 1.0);
    if s.shoot("orient") {
        return;
    }

    // 3. Hollow, with the drain the Issues row's Fix drills into the resin trap, cut open to
    //    show the layer as it will print.
    s.app().stage = Stage::Prepare;
    s.act(Act::PrepareTool(PrepareTool::Hollow));
    s.act(Act::Cmd(Command::SetHollow(id, Some(2.0))));
    let trap = s
        .app()
        .issues()
        .iter()
        .position(|i| matches!(i.kind, IssueKind::Trap { .. }));
    if let Some(i) = trap {
        s.act(Act::FixIssue(i));
    }
    let height = s.app().plate_height_mm;
    s.app().clip_mm = Some(height * 0.55);
    s.view(-60.0, 40.0, 0.9);
    if s.shoot("hollow") {
        return;
    }

    // 4. Supports: the default preset, generated.
    s.app().clip_mm = None;
    s.act(Act::PrepareTool(PrepareTool::Supports));
    s.act(Act::Generate(id));
    s.view(-120.0, 5.0, 1.0);
    if s.shoot("supports") {
        return;
    }

    // 5. The layer view: one layer through hollow wall and supports, at printer pixels.
    let height = s.app().plate_height_mm;
    s.app().view2d = true;
    s.app().clip_mm = Some(height * 0.4);
    {
        let app = s.app();
        let plate = app.plate();
        app.layers.fit = false;
        app.layers.center_mm = glam::Vec2::new(plate.x * 0.5, plate.y * 0.5);
        app.layers.mm_per_pt = 0.09;
    }
    if s.shoot("layers") {
        return;
    }
    s.app().view2d = false;
    s.app().clip_mm = None;

    // 6. The print settings: the bundled, print-verified row for this printer and resin.
    s.app().show_settings = true;
    s.view(-60.0, 15.0, 1.0);
    if s.shoot("settings") {
        return;
    }
    s.app().show_settings = false;

    // 7. Export: estimate, format, checks.
    s.app().stage = Stage::Export;
    if s.shoot("export") {
        return;
    }

    // 8. The simulator, part way up, the model hanging from the plate.
    s.act(Act::Simulate);
    if let Some(sim) = s.app().sim.as_mut() {
        sim.playing = false;
        sim.t = sim.total() * 0.6;
    }
    s.view(-60.0, 8.0, 0.75);
    s.shoot("simulator");
}
