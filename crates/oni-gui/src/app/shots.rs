// SPDX-License-Identifier: AGPL-3.0-or-later
//! The README screenshots, rendered from the real app without a window (`make screenshots`).
//!
//! Every picture is a scripted state of the app: the same model, job, camera, window size and
//! renderer each run, so a picture changes only when the app does. The app is driven through
//! `egui_kittest` with a wgpu renderer; the harness prefers a CPU adapter, and the Makefile runs
//! it on Mesa's lavapipe, so the pixels do not depend on the GPU of whoever runs it.
//!
//! Two scripts, one per model, so they run side by side and either can be run alone:
//!
//! - `readme_screenshots_sukuna`: a big sculpt (3 M triangles) at 20 um. Orienting, hollowing,
//!   layers, print settings.
//! - `readme_screenshots_oni`: our own mascot, which comes with the app, at 50 um. Supports, rafts,
//!   several models and plates, the simulator, export.
//!
//! The sculpt is not ours to ship: it is read from the ignored `screenshots/` folder. Without it
//! its pictures use the oni too, so anyone can still run this.
//!
//! Ignored by `cargo test`; run with
//! `cargo test --release -p oni-gui readme_screenshots -- --ignored --nocapture`.

use super::*;
use crate::sculpts::Sculpt;
use crate::tools::{LayoutTool, PrepareTool};
use egui_kittest::Harness;
use oni_geo::support::{Raft, RaftStyle, SupportConfig};
use std::time::{Duration, Instant};

/// Logical window size and scale: 1600 x 1000 points at 1.25, so 2000 x 1250 pixels.
const SIZE: [f32; 2] = [1600.0, 1000.0];
const PPP: f32 = 1.25;

const PRINTER: &str = "elegoo/saturn-4-ultra";

const ONI_LEAN: [f32; 3] = [-30.0, 0.0, 0.0];
const ONI_WALL_MM: f32 = 2.5;
/// Near where, on the model as it stands, and which way out.
const ONI_HOLES: [(Vec3, Vec3); 2] = [
    (Vec3::new(0.0, -1.0, 6.5), Vec3::NEG_Z),
    (Vec3::new(0.0, 14.0, 37.0), Vec3::Y),
];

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
                && !app.thin.busy()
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

    /// Loads the job a script prints with.
    fn job(&mut self, resin: &str, layer_um: u32) {
        self.app().acts.extend([
            Act::SetPrinter(Some(ProfileId(PRINTER.into()))),
            Act::SetResin(Some(ProfileId(resin.into()))),
            Act::SetLayerHeight(layer_um),
        ]);
        self.settle();
    }

    /// Adds a model and returns its id. The oni stands in for a mesh that is not there.
    fn add(&mut self, name: &str, mesh: Option<Mesh>) -> ObjectId {
        match mesh {
            Some(mesh) => self.app().add_mesh(name, mesh),
            None => self.app().acts.push(Act::AddSculpt(Sculpt::Oni)),
        }
        self.settle();
        self.app()
            .editor
            .selection()
            .expect("the new model is selected")
    }

    fn turn(&mut self, id: ObjectId, rot_deg: [f32; 3]) {
        let placement = self.object(id).placement();
        self.act(Act::Cmd(Command::SetPlacement(
            id,
            Placement {
                rot_deg,
                ..placement
            },
        )));
    }

    fn object(&mut self, id: ObjectId) -> &oni_scene::Object {
        self.app().editor.scene().get(id).expect("object")
    }

    /// Generates supports on the given raft, with the settings an untouched app has otherwise.
    fn support(&mut self, id: ObjectId, raft: Option<RaftStyle>) {
        let cfg = SupportConfig {
            raft: raft.map(|style| Raft {
                style,
                ..Raft::default()
            }),
            ..*self.object(id).support_cfg()
        };
        self.act(Act::Cmd(Command::SetSupportConfig(id, cfg)));
        self.act(Act::Generate(id));
    }

    /// The oni as we would print it, which is also what the documentation teaches: leaning back,
    /// hollow, with a drain hole at the lowest point under the skirt and a vent between the curls
    /// at the back of its head. Nothing is left under Issues once it stands on its supports.
    fn oni(&mut self) -> ObjectId {
        let id = self.add(Sculpt::Oni.name(), None);
        self.turn(id, ONI_LEAN);
        self.act(Act::Cmd(Command::SetHollow(id, Some(ONI_WALL_MM))));
        for (at, out) in ONI_HOLES {
            let o = self.object(id);
            let t = o.transform();
            let on = crate::pick::closest_on_surface(o, t.transform_point3(at)).expect("surface");
            let hole = crate::tools::drain_click(o, on, t.transform_vector3(out), 3.0);
            self.act(Act::Cmd(hole));
        }
        id
    }

    /// Stops on a finding, because these pictures are our example of how it is done.
    fn nothing_found(&mut self) {
        let n = self.app().issues().len();
        assert_eq!(n, 0, "the example print has issues");
    }

    /// Looks at one layer from above, at `up` of the height, centered on the plate.
    fn layer(&mut self, up: f32, mm_per_pt: f32) {
        let app = self.app();
        let plate = app.plate();
        app.view2d = true;
        app.clip_mm = Some(app.plate_height_mm * up);
        app.layers.fit = false;
        app.layers.center_mm = glam::Vec2::new(plate.x * 0.5, plate.y * 0.5);
        app.layers.mm_per_pt = mm_per_pt;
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

fn start() -> Shots<'static> {
    let out = std::env::var_os("ONI_SHOTS_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("docs/screenshots"));
    std::fs::create_dir_all(&out).expect("output folder");
    let h = Harness::builder()
        .with_size(SIZE)
        .with_pixels_per_point(PPP)
        .with_max_steps(u64::MAX)
        .wgpu()
        .build_eframe(|cc| App::new(cc, Vec::new()));
    h.remove_cursor();
    Shots { h, out }
}

/// A model from the ignored `screenshots/` folder, if it is there.
fn model(file: &str) -> Option<Mesh> {
    let path = root().join("screenshots").join(file);
    if !path.exists() {
        println!("{} not found: using the oni", path.display());
        return None;
    }
    Some(if file.ends_with(".3mf") {
        let parts = oni_project::import_3mf_path(&path).expect("parse model");
        parts.into_iter().next().expect("a mesh in the file").mesh
    } else {
        let bytes = std::fs::read(&path).expect("read model");
        oni_geo::load_stl_bytes(&bytes).expect("parse model")
    })
}

#[test]
#[ignore = "renders the README screenshots; run through `make screenshots`"]
fn readme_screenshots_sukuna() {
    let mut s = start();
    // The print-verified 20 um profile.
    s.job("anycubic/abs-like-pro-2-black", 20);
    // The torso is exported Y-up, as sculpting tools do: stood up, it faces -Y, the front of
    // the plate. The daruma is already upright and faces -Y.
    let torso = model("option_1_torso_grin.stl");
    let (face, stand) = if torso.is_some() {
        (Vec3::Z, 90.0)
    } else {
        (-Vec3::Y, 0.0)
    };
    let id = s.add("Sukuna torso", torso);
    s.turn(id, [stand, 0.0, 0.0]);

    // Orient: the face marked as the side to keep clean, then auto-orient, which tilts the model
    // for the fewest supports while keeping them off the face.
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

    // Hollow with infill, and the drain the Issues row's Fix drills into the resin trap, cut open
    // to show the layer as it will print.
    s.app().stage = Stage::Prepare;
    s.act(Act::PrepareTool(PrepareTool::Hollow));
    s.app().acts.extend([
        Act::Cmd(Command::SetHollow(id, Some(2.0))),
        Act::Cmd(Command::SetInfill(id, Some(oni_geo::Infill::default()))),
    ]);
    s.settle();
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
    s.app().clip_mm = None;

    // The layer view: one layer through hollow wall, infill and supports, at printer pixels.
    s.act(Act::PrepareTool(PrepareTool::Supports));
    s.support(id, None);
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

    // The print settings: the bundled, print-verified row for this printer and resin.
    s.app().show_settings = true;
    s.view(-60.0, 15.0, 1.0);
    s.shoot("settings");
}

#[test]
#[ignore = "renders the README screenshots; run through `make screenshots`"]
fn readme_screenshots_oni() {
    let mut s = start();
    s.job("elegoo/standard-grey", 50);
    let id = s.oni();

    // Supports: the default preset on a solid raft.
    s.app().stage = Stage::Prepare;
    s.act(Act::PrepareTool(PrepareTool::Supports));
    s.support(id, Some(RaftStyle::Solid));
    s.nothing_found();
    s.view(-112.0, 8.0, 0.98);
    if s.shoot("supports") {
        return;
    }

    // One support, selected to be tuned by hand.
    s.act(Act::PrepareTool(PrepareTool::Edit));
    let tip = {
        let built = s.object(id).supports().expect("supports");
        let tips = &built.structure.tips;
        tips.iter()
            .map(|t| t.contact)
            .min_by(|a, b| (a.y - a.z * 0.2).total_cmp(&(b.y - b.z * 0.2)))
            .expect("a support")
    };
    s.act(Act::SelectSupport(Some(tip)));
    s.camera(tip, -110.0, 4.0, 45.0);
    if s.shoot("edit") {
        return;
    }
    s.act(Act::SelectSupport(None));

    // Export: estimate, format, checks.
    s.app().stage = Stage::Export;
    s.view(-112.0, 10.0, 0.95);
    if s.shoot("export") {
        return;
    }

    // The simulator, part way up, the model hanging from the plate.
    s.app().stage = Stage::Prepare;
    s.act(Act::Simulate);
    if let Some(sim) = s.app().sim.as_mut() {
        sim.playing = false;
        sim.t = sim.total() * 0.8;
    }
    // Hanging turns it around as well as over, so its face is on the far side of the plate.
    let (plate, height) = (s.app().plate(), s.app().plate_height_mm);
    let middle = Vec3::new(plate.x * 0.5, plate.y * 0.5, height * 0.38);
    s.camera(middle, 112.0, -6.0, height * 2.2);
    if s.shoot("simulator") {
        return;
    }
    s.act(Act::StopSimulation);

    // Raft: the web style, from above.
    s.act(Act::PrepareTool(PrepareTool::Raft));
    s.support(id, Some(RaftStyle::Voronoi));
    s.view(-112.0, 35.0, 0.95);
    if s.shoot("raft") {
        return;
    }

    s.act(Act::Cmd(Command::Rename(id, "Oni, web raft".into())));
    // Layout: more of them, each on its own kind of raft, arranged, and a second plate.
    for (name, style) in [
        ("Oni, grid raft", Some(RaftStyle::Grid)),
        ("Oni, lip raft", Some(RaftStyle::Lip)),
        ("Oni, no raft", None),
    ] {
        let copy = s.oni();
        s.act(Act::Cmd(Command::Rename(copy, name.into())));
        s.support(copy, style);
    }
    s.act(Act::Arrange);
    s.nothing_found();
    let first = s.app().editor.plate();
    s.act(Act::AddPlate);
    s.act(Act::AddSculpt(Sculpt::Daruma));
    s.act(Act::SetPlate(first));
    s.app().stage = Stage::Layout;
    s.act(Act::LayoutTool(LayoutTool::Plate));
    s.view(-100.0, 35.0, 3.0);
    if s.shoot("layout") {
        return;
    }

    // The library: bottles and printers, bundled and the user's own.
    s.app().library.open = true;
    s.shoot("library");
}

/// The pictures of the website (`make site-pictures`): our own mascot, so nothing on the site
/// depends on someone else's model. Written raw to `site/build/shots`; `site/tools/pictures.py`
/// crops and compresses them.
#[test]
#[ignore = "renders the website's pictures; run through `make site-pictures`"]
fn site_pictures() {
    /// Steps of the climb through the layers. `pictures.py` and the site's CSS count them too.
    const STEPS: usize = 24;
    let mut s = start();
    s.job("elegoo/standard-grey", 50);
    let id = s.add(Sculpt::Oni.name(), None);

    // Orient, with the face marked as the side to keep clean.
    s.act(Act::LayoutTool(LayoutTool::Orient));
    s.act(Act::Cmd(Command::SetProtectedSide(
        id,
        Some(oni_geo::ProtectedSide {
            dir: -Vec3::Y,
            reach_deg: oni_geo::ProtectedSide::DEFAULT_REACH_DEG,
        }),
    )));
    s.act(Act::Orient(id));
    s.view(-60.0, 14.0, 1.1);
    if s.shoot("site-orient") {
        return;
    }

    // Leaning back, so the supports stay off its face.
    s.act(Act::Cmd(Command::Remove(id)));
    s.app().stage = Stage::Prepare;
    let id = s.oni();
    s.act(Act::PrepareTool(PrepareTool::Supports));
    s.support(id, Some(RaftStyle::Solid));
    s.nothing_found();
    s.view(-112.0, 8.0, 0.98);
    if s.shoot("site-supports") {
        return;
    }

    // The tips, up close.
    let plate = s.app().plate();
    let feet = Vec3::new(plate.x * 0.5, plate.y * 0.5 - 6.0, 12.0);
    s.camera(feet, -125.0, -2.0, 62.0);
    if s.shoot("site-tips") {
        return;
    }

    // The climb: the same moment in 3D and as the picture the printer shows.
    let height = s.app().plate_height_mm;
    let cut = |i: usize| height * (i as f32 + 1.0) / STEPS as f32 - 0.03;
    s.view(-112.0, 18.0, 0.92);
    for i in 0..STEPS {
        s.app().clip_mm = Some(cut(i));
        s.shoot(&format!("climb-model-{i:02}"));
    }
    s.layer(0.0, 0.07);
    for i in 0..STEPS {
        s.app().clip_mm = Some(cut(i));
        s.shoot(&format!("climb-layer-{i:02}"));
    }
    s.app().view2d = false;
    s.app().clip_mm = None;

    // The simulator: hanging from the plate, nearly done.
    s.act(Act::Simulate);
    if let Some(sim) = s.app().sim.as_mut() {
        sim.playing = false;
        sim.t = sim.total() * 0.97;
    }
    let plate = s.app().plate();
    let middle = Vec3::new(plate.x * 0.5, plate.y * 0.5, height * 0.42);
    s.camera(middle, 112.0, -6.0, height * 2.2);
    if s.shoot("site-simulator") {
        return;
    }
    s.act(Act::StopSimulation);

    // Hollow, cut open through the head.
    s.act(Act::PrepareTool(PrepareTool::Hollow));
    s.nothing_found();
    s.app().clip_mm = Some(height * 0.66);
    s.view(-112.0, 38.0, 0.8);
    if s.shoot("site-hollow") {
        return;
    }
    s.app().clip_mm = None;

    // Export: estimate, format, checks.
    s.app().stage = Stage::Export;
    s.view(-112.0, 10.0, 0.95);
    s.shoot("site-export");
}

/// The pictures of the documentation (`make docs-pictures`): the first slice of the guide, step by
/// step, so a reader who follows along sees the same. Written raw to `site/build/docs-shots`;
/// `site/tools/pictures.py` crops and compresses them.
#[test]
#[ignore = "renders the documentation's pictures; run through `make docs-pictures`"]
fn docs_pictures() {
    let mut s = start();
    s.job("elegoo/standard-grey", 50);

    // As it lands on the plate.
    let id = s.add(Sculpt::Oni.name(), None);
    s.view(-68.0, 14.0, 1.05);
    if s.shoot("docs-window") {
        return;
    }

    s.app().show_settings = true;
    if s.shoot("docs-settings") {
        return;
    }
    s.app().show_settings = false;

    s.act(Act::LayoutTool(LayoutTool::Rotate));
    s.turn(id, ONI_LEAN);
    s.view(-28.0, 8.0, 1.05);
    if s.shoot("docs-rotate") {
        return;
    }

    // Hollow, cut open to show the wall.
    s.act(Act::Cmd(Command::Remove(id)));
    let id = s.oni();
    s.app().stage = Stage::Prepare;
    s.app().wall_mm = ONI_WALL_MM;
    s.act(Act::PrepareTool(PrepareTool::Hollow));
    s.app().clip_mm = Some(s.app().plate_height_mm * 0.62);
    s.view(-112.0, 40.0, 0.95);
    if s.shoot("docs-hollow") {
        return;
    }
    s.app().clip_mm = None;

    // The drain hole, from below.
    s.act(Act::PrepareTool(PrepareTool::Drain));
    let plate = s.app().plate();
    let under = Vec3::new(plate.x * 0.5, plate.y * 0.5 - 8.0, 11.0);
    s.camera(under, -90.0, -32.0, 62.0);
    if s.shoot("docs-drain") {
        return;
    }

    s.act(Act::PrepareTool(PrepareTool::Supports));
    s.support(id, Some(RaftStyle::Solid));
    s.nothing_found();
    s.view(-112.0, 8.0, 0.98);
    if s.shoot("docs-supports") {
        return;
    }
    s.app().support_tab = 2;
    if s.shoot("docs-placement") {
        return;
    }

    // Export, with the estimate and the checks.
    s.app().stage = Stage::Export;
    if s.shoot("docs-export") {
        return;
    }

    // Sliced for real: the layer view opens by itself and the card says what was found.
    let file = std::env::temp_dir().join("oni.goo");
    s.app().fake_pick = vec![file.clone()];
    s.act(Act::Slice);
    // The file dialog answers from a thread of its own, so the slice may not have started yet.
    let start = Instant::now();
    while s.app().slice_report.is_none() {
        assert!(start.elapsed() < Duration::from_secs(600), "no slice");
        s.settle();
    }
    // Part way up, because the last layer is all but empty.
    s.layer(0.62, 0.075);
    s.shoot("docs-sliced");
    let _ = std::fs::remove_file(file);
}

/// The pictures of the "In depth" guides (`make docs-pictures`), written next to those above.
#[test]
#[ignore = "renders the documentation's pictures; run through `make docs-pictures`"]
fn docs_pictures_in_depth() {
    let mut s = start();
    s.job("elegoo/standard-grey", 50);

    // Orienting: the face marked, and what Auto-orient makes of it.
    let id = s.add(Sculpt::Oni.name(), None);
    s.act(Act::LayoutTool(LayoutTool::Orient));
    let side = oni_scene::ProtectedSide {
        dir: Vec3::NEG_Y,
        reach_deg: oni_scene::ProtectedSide::DEFAULT_REACH_DEG,
    };
    s.act(Act::Cmd(Command::SetProtectedSide(id, Some(side))));
    s.act(Act::Orient(id));
    println!("auto-orient: {:?}", s.object(id).placement().rot_deg);
    s.view(-40.0, 12.0, 1.05);
    if s.shoot("docs-orient") {
        return;
    }
    s.act(Act::Cmd(Command::Remove(id)));

    // Thin walls: the curls, horn tips and fingers, and the club.
    let id = s.add(Sculpt::Oni.name(), None);
    s.app().thin.on = true;
    s.app().thin.limit_mm = 2.0;
    s.view(-68.0, 14.0, 1.05);
    if s.shoot("docs-thickness") {
        return;
    }
    s.app().thin.on = false;
    s.act(Act::Cmd(Command::Remove(id)));

    // Checking: hollow, but its holes were forgotten. The one picture that shows a mistake.
    let id = s.add(Sculpt::Oni.name(), None);
    s.turn(id, ONI_LEAN);
    s.act(Act::Cmd(Command::SetHollow(id, Some(ONI_WALL_MM))));
    s.app().stage = Stage::Prepare;
    s.act(Act::PrepareTool(PrepareTool::Drain));
    s.support(id, Some(RaftStyle::Solid));
    let trap = s
        .app()
        .issues()
        .iter()
        .position(|i| matches!(i.kind, IssueKind::Trap { .. }))
        .expect("a sealed hollow is a resin trap");
    s.act(Act::FocusIssue(trap));
    s.view(-112.0, 8.0, 0.98);
    if s.shoot("docs-issues") {
        return;
    }
    s.act(Act::Cmd(Command::Remove(id)));

    // Infill, cut open.
    let id = s.oni();
    s.act(Act::Cmd(Command::SetInfill(id, Some(Default::default()))));
    s.app().wall_mm = ONI_WALL_MM;
    s.act(Act::PrepareTool(PrepareTool::Hollow));
    s.app().clip_mm = Some(s.app().plate_height_mm * 0.62);
    s.view(-112.0, 40.0, 0.95);
    if s.shoot("docs-infill") {
        return;
    }
    s.app().clip_mm = None;
    s.act(Act::Cmd(Command::SetInfill(id, None)));

    // The simulator, most of the way, the model hanging from the plate.
    s.support(id, Some(RaftStyle::Solid));
    s.nothing_found();
    s.app().stage = Stage::Export;
    s.act(Act::Simulate);
    if let Some(sim) = s.app().sim.as_mut() {
        sim.playing = false;
        sim.t = sim.total() * 0.8;
    }
    let (plate, height) = (s.app().plate(), s.app().plate_height_mm);
    let middle = Vec3::new(plate.x * 0.5, plate.y * 0.5, height * 0.38);
    s.camera(middle, 112.0, -6.0, height * 2.2);
    if s.shoot("docs-simulator") {
        return;
    }
    s.act(Act::StopSimulation);

    // Plates: copies with everything on them, and a second plate.
    s.app().stage = Stage::Layout;
    s.act(Act::LayoutTool(LayoutTool::Plate));
    s.act(Act::Duplicate(id, 2));
    s.act(Act::Arrange);
    let first = s.app().editor.plate();
    s.act(Act::DuplicateToNewPlate(id));
    s.nothing_found();
    s.act(Act::SetPlate(first));
    s.act(Act::Select(Some(id)));
    s.nothing_found();
    s.view(-100.0, 35.0, 2.6);
    if s.shoot("docs-plates") {
        return;
    }

    s.app().library.open = true;
    s.shoot("docs-library");
}
