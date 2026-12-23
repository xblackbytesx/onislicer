// SPDX-License-Identifier: AGPL-3.0-or-later
//! UI-thread cost on a heavy model: frames of a move drag through the real app frame (no GPU),
//! and the file handling that follows a dialog (add, save, open).
//!
//! Ignored by `cargo test`; run with
//! `cargo test --release -p oni-gui move_drag_frame_cost -- --ignored --nocapture`.
//! Uses the torso from the ignored `screenshots/` folder (`ONI_SHOTS_MODEL` to point
//! elsewhere) and skips when it is not there.

use super::*;
use egui_kittest::Harness;
use std::time::{Duration, Instant};

/// The plate's height as the app measured it before the extent index: every vertex of every
/// model, shell and support solid in world space.
fn walked_height(app: &App) -> f32 {
    let plate = app.editor.plate();
    app.editor
        .scene()
        .on_plate(plate)
        .flat_map(|o| o.positioned_for_slice().world_triangles())
        .flatten()
        .map(|v| v.z)
        .fold(0.0, f32::max)
}

#[test]
#[ignore = "measures frame times on a heavy model"]
fn move_drag_frame_cost() {
    let model = std::env::var_os("ONI_SHOTS_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../screenshots/option_1_torso_grin.stl")
        });
    if !model.exists() {
        println!("no model at {}, skipped", model.display());
        return;
    }
    let mut h = Harness::builder()
        .with_size([1600.0, 1000.0])
        .with_max_steps(u64::MAX)
        .build_eframe(|cc| App::new(cc, Vec::new()));
    {
        let app = h.state_mut();
        app.prefs.auto_check = false;
        app.editor.set_auto_check(false);
        app.acts.extend([
            Act::SetPrinter(Some(ProfileId("elegoo/saturn-4-ultra".into()))),
            Act::SetResin(Some(ProfileId("anycubic/abs-like-pro-2-black".into()))),
            Act::SetLayerHeight(20),
        ]);
    }
    h.step();
    let mesh = oni_geo::load_stl_bytes(&std::fs::read(&model).unwrap()).unwrap();
    h.state_mut().add_mesh("torso", mesh);
    h.step();
    let id = h.state_mut().editor.selection().expect("selected");
    let p = h.state_mut().editor.scene().get(id).unwrap().placement();
    h.state_mut().acts.push(Act::Cmd(Command::SetPlacement(
        id,
        Placement {
            rot_deg: [90.0, 0.0, 0.0],
            ..p
        },
    )));
    h.state_mut().acts.push(Act::Generate(id));
    let started = Instant::now();
    loop {
        h.step();
        let app = h.state_mut();
        if app.acts.is_empty() && app.editor.is_settled() && app.workers.activity().is_none() {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(1800),
            "supports did not land"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("supports in {:.1} s", started.elapsed().as_secs_f32());
    // The renderer's thread builds the extent index in the app; there is no renderer here.
    let mesh = h.state_mut().editor.scene().get(id).unwrap().mesh().clone();
    let timed = |label: &str, h: &mut Harness<'_, App>| {
        let base = h.state_mut().editor.scene().get(id).unwrap().placement();
        let mut frames = Vec::new();
        h.state_mut().acts.push(Act::Begin);
        h.step();
        for i in 1..=60 {
            let mut p = base;
            p.pos_mm[0] += i as f32 * 0.25;
            p.pos_mm[1] -= i as f32 * 0.1;
            h.state_mut()
                .acts
                .push(Act::Cmd(Command::SetPlacement(id, p)));
            let t = Instant::now();
            h.step();
            frames.push(t.elapsed().as_secs_f64() * 1e3);
            let app = h.state_mut();
            assert_eq!(
                app.plate_height_mm.to_bits(),
                walked_height(app).to_bits(),
                "the height is exactly the walked one, frame {i}"
            );
        }
        h.state_mut().acts.push(Act::Commit);
        h.step();
        frames.sort_by(f64::total_cmp);
        let mean = frames.iter().sum::<f64>() / frames.len() as f64;
        println!(
            "{label}: mean {mean:.2} ms, median {:.2} ms, worst {:.2} ms",
            frames[frames.len() / 2],
            frames[frames.len() - 1]
        );
    };
    timed("move drag, before the extent index", &mut h);
    let t = Instant::now();
    mesh.build_extent_index();
    println!(
        "extent index built in {:.0} ms",
        t.elapsed().as_secs_f64() * 1e3
    );
    timed("move drag, with the extent index", &mut h);

    // A tilt drag: the seat is found again every frame.
    let base = h.state_mut().editor.scene().get(id).unwrap().placement();
    h.state_mut().acts.push(Act::Begin);
    h.step();
    let mut frames = Vec::new();
    for i in 1..=30 {
        let mut p = base;
        p.rot_deg[0] += i as f32 * 0.5;
        h.state_mut()
            .acts
            .push(Act::Cmd(Command::SetPlacement(id, p)));
        let t = Instant::now();
        h.step();
        frames.push(t.elapsed().as_secs_f64() * 1e3);
        let app = h.state_mut();
        assert_eq!(app.plate_height_mm.to_bits(), walked_height(app).to_bits());
    }
    h.state_mut().editor.cancel();
    h.step();
    let mean = frames.iter().sum::<f64>() / frames.len() as f64;
    println!("tilt drag, with the extent index: mean {mean:.2} ms");
}

/// UI-thread time of what follows a file dialog: adding the torso, saving it as a project with
/// supports, opening that project again. Run like `move_drag_frame_cost`; `ONI_PERF_DIR`
/// is where the project is written (default: the system temp folder).
#[test]
#[ignore = "measures file handling on a heavy model"]
fn file_handling_ui_thread_cost() {
    let model = std::env::var_os("ONI_SHOTS_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../screenshots/option_1_torso_grin.stl")
        });
    if !model.exists() {
        println!("no model at {}, skipped", model.display());
        return;
    }
    let dir = std::env::var_os("ONI_PERF_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let project = dir.join("perf-torso.onislicer");
    let mut app = App::with(None, || {});
    app.prefs.auto_check = false;
    app.editor.set_auto_check(false);
    app.run(
        Act::SetPrinter(Some(ProfileId("elegoo/saturn-4-ultra".into()))),
        0.0,
    );
    app.run(
        Act::SetResin(Some(ProfileId("anycubic/abs-like-pro-2-black".into()))),
        0.0,
    );
    // The UI thread's share: handling the answer, then each frame's poll until the result is
    // installed. The longest single stretch is what decides whether the window answers.
    let timed = |app: &mut App, label: &str, act: Act| {
        let all = Instant::now();
        let t = Instant::now();
        app.run(act, 0.0);
        let mut worst = t.elapsed().as_secs_f64();
        while app.file_task.is_some() {
            let t = Instant::now();
            app.poll_files(0.0);
            worst = worst.max(t.elapsed().as_secs_f64());
            std::thread::sleep(Duration::from_millis(5));
        }
        println!(
            "{label}: longest UI-thread stretch {:.0} ms, {:.1} s in all",
            worst * 1e3,
            all.elapsed().as_secs_f64()
        );
        assert!(worst < 1.0, "{label}: the UI thread was held {worst:.1} s");
    };
    timed(
        &mut app,
        "add the torso",
        Act::Picked(Asked::Models, vec![model]),
    );
    let id = app.editor.selection().expect("selected");
    app.run(Act::Generate(id), 0.0);
    let started = Instant::now();
    while !(app.editor.is_settled() && app.workers.activity().is_none()) {
        for d in app.workers.pump(&mut app.editor) {
            app.report(d);
        }
        assert!(started.elapsed() < Duration::from_secs(600));
        std::thread::sleep(Duration::from_millis(10));
    }
    timed(
        &mut app,
        "save the project",
        Act::Picked(Asked::SaveProject, vec![project.clone()]),
    );
    println!(
        "  {:.0} MB written",
        std::fs::metadata(&project).map(|m| m.len()).unwrap_or(0) as f64 / 1e6
    );
    timed(
        &mut app,
        "open the project",
        Act::Picked(Asked::OpenProject, vec![project.clone()]),
    );
    open_phases(&project);
    let _ = std::fs::remove_file(&project);
}

/// Where opening a project spends its time, phase by phase (all on the file thread).
fn open_phases(project: &Path) {
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    let mut p = oni_project::load_path(project).unwrap();
    println!("  open: read and parse {:.0} ms", ms(t));
    let t = Instant::now();
    let records = oni_project::scene_records(std::mem::take(&mut p.objects));
    println!("  open: records {:.0} ms", ms(t));
    for r in records {
        let t = Instant::now();
        let asset = oni_scene::MeshAsset::new(r.mesh.clone());
        println!("  open: mesh analysis {:.0} ms", ms(t));
        drop(asset);
        let t = Instant::now();
        let _ = r.prepare();
        println!("  open: prepare (analysis + supports) {:.0} ms", ms(t));
    }
}
