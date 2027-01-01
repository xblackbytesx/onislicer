// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::*;
use glam::Vec3;
use oni_geo::support::{ManualSupport, SupportConfig, SupportEdits};
use oni_geo::{BlockedArea, Primitive};

/// An editor with automatic checks off, for tests about edits and builds: `take_work` then
/// returns exactly the hollowing and support work.
fn builds_only() -> Editor {
    let mut e = Editor::new();
    e.set_auto_check(false);
    e
}

/// A Saturn 4 Ultra 12K panel at 50 µm layers.
fn grid() -> PrintGrid {
    PrintGrid {
        pixel_um: (19.0, 24.0),
        layer_height_um: 50,
        plate_origin_mm: glam::Vec2::ZERO,
    }
}

/// A table: a slab on one central leg, standing on the plate. Its corners hang in the air at
/// the layer the slab starts, but they are joined to the leg there, so nothing is detached.
/// With `floater`, a separate block hovers beside it: a true island.
fn table(floater: bool) -> oni_geo::Mesh {
    use glam::Mat4;
    let part = |size: Vec3, at: Vec3| {
        Primitive::Cube
            .build(1.0)
            .transformed(&(Mat4::from_translation(at) * Mat4::from_scale(size)))
            .triangles
    };
    let mut tris = part(Vec3::new(4.0, 4.0, 10.0), Vec3::new(0.0, 0.0, 5.0));
    tris.extend(part(Vec3::new(16.0, 16.0, 2.0), Vec3::new(0.0, 0.0, 11.0)));
    if floater {
        tris.extend(part(Vec3::new(3.0, 3.0, 2.0), Vec3::new(0.0, 14.0, 6.0)));
    }
    oni_geo::Mesh::new(tris)
}

fn cube(editor: &mut Editor) -> ObjectId {
    editor
        .add_mesh("cube", Primitive::Cube.build(20.0), Placement::default())
        .unwrap()
}

fn ball(editor: &mut Editor) -> ObjectId {
    let placement = Placement {
        pos_mm: [50.0, 50.0, 0.0],
        ..Placement::default()
    };
    editor
        .add_mesh("ball", Primitive::Sphere.build(20.0), placement)
        .unwrap()
}

fn moved(editor: &Editor, id: ObjectId, f: impl FnOnce(&mut Placement)) -> Command {
    let mut p = editor.scene().get(id).unwrap().placement();
    f(&mut p);
    Command::SetPlacement(id, p)
}

/// Work and its results cross threads in every real host.
#[test]
fn work_can_be_sent_to_another_thread() {
    fn is_send<T: Send>() {}
    is_send::<Work>();
    is_send::<WorkResult>();
}

#[test]
fn add_remove_undo_redo() {
    let mut e = builds_only();
    let a = cube(&mut e);
    let b = cube(&mut e);
    assert_eq!(e.scene().objects().len(), 2);
    e.apply(Command::Remove(a)).unwrap();
    assert!(e.scene().get(a).is_none());
    assert!(e.undo());
    assert_eq!(
        e.scene().index_of(a),
        Some(0),
        "back in its old list position"
    );
    assert!(e.undo());
    assert!(e.scene().get(b).is_none());
    assert!(e.redo());
    assert!(
        e.scene().get(b).is_some(),
        "redo brings back the same object, same id"
    );
    assert!(e.redo() && !e.can_redo());
    assert!(e.scene().get(a).is_none());
}

/// An id handed to a background job must never come to mean a different object, even when the
/// object it named was undone away and something else added.
#[test]
fn ids_are_not_reused_after_undo() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.undo();
    let b = cube(&mut e);
    assert_ne!(a, b);
}

#[test]
fn a_new_edit_discards_the_redo_branch() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.apply(Command::Rename(a, "one".into())).unwrap();
    e.undo();
    e.apply(Command::Rename(a, "two".into())).unwrap();
    assert!(!e.can_redo());
    assert_eq!(e.scene().get(a).unwrap().name(), "two");
}

#[test]
fn commands_that_change_nothing_leave_no_undo_step() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.mark_saved();
    let p = e.scene().get(a).unwrap().placement();
    e.apply(Command::SetPlacement(a, p)).unwrap();
    e.apply(Command::SetLocked(a, false)).unwrap();
    e.apply(Command::ClearSupports(a)).unwrap();
    assert!(!e.has_unsaved_changes());
    e.undo();
    assert!(
        e.scene().is_empty(),
        "the only step on the stack was the Add"
    );
}

#[test]
fn a_failed_command_changes_nothing() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.mark_saved();
    let gone = ObjectId(999);
    assert_eq!(
        e.apply(Command::Remove(gone)).err(),
        Some(CommandError::NoSuchObject(gone))
    );
    let nan = moved(&e, a, |p| p.pos_mm[0] = f32::NAN);
    assert!(matches!(e.apply(nan), Err(CommandError::Invalid(_))));
    assert!(matches!(
        e.apply(Command::SetHollow(a, Some(-1.0))),
        Err(CommandError::Invalid(_))
    ));
    assert!(matches!(
        e.apply(Command::Rename(a, "   ".into())),
        Err(CommandError::Invalid(_))
    ));
    assert!(!e.has_unsaved_changes());
}

#[test]
fn a_locked_object_cannot_be_moved() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.apply(Command::SetLocked(a, true)).unwrap();
    let cmd = moved(&e, a, |p| p.pos_mm[0] = 30.0);
    assert_eq!(e.apply(cmd).err(), Some(CommandError::Locked(a)));
    assert_eq!(e.scene().get(a).unwrap().placement().pos_mm[0], 0.0);
}

#[test]
fn scale_is_clamped_to_the_allowed_range() {
    let mut e = builds_only();
    let a = cube(&mut e);
    let cmd = moved(&e, a, |p| p.scale_pct = [0.0, 100.0, 1.0e9]);
    e.apply(cmd).unwrap();
    let s = e.scene().get(a).unwrap().placement().scale_pct;
    assert_eq!(s, [SCALE_MIN_PCT, 100.0, SCALE_MAX_PCT]);
}

/// A drag changes the placement every frame; the user made one move.
#[test]
fn a_transaction_is_one_undo_step() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.begin();
    for x in 1..=30 {
        let cmd = moved(&e, a, |p| p.pos_mm[0] = x as f32);
        e.apply(cmd).unwrap();
    }
    e.commit();
    assert_eq!(e.scene().get(a).unwrap().placement().pos_mm[0], 30.0);
    e.undo();
    assert_eq!(e.scene().get(a).unwrap().placement().pos_mm[0], 0.0);
    e.undo();
    assert!(e.scene().is_empty());
}

#[test]
fn a_cancelled_transaction_restores_the_scene() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.begin();
    let cmd = moved(&e, a, |p| p.rot_deg[2] = 45.0);
    e.apply(cmd).unwrap();
    e.cancel();
    assert_eq!(e.scene().get(a).unwrap().placement(), Placement::default());
    e.undo();
    assert!(
        e.scene().is_empty(),
        "the cancelled drag left no step behind"
    );
}

#[test]
fn unsaved_changes_follow_the_history() {
    let mut e = builds_only();
    let a = cube(&mut e);
    assert!(e.has_unsaved_changes());
    e.mark_saved();
    e.apply(Command::Rename(a, "renamed".into())).unwrap();
    assert!(e.has_unsaved_changes());
    e.undo();
    assert!(!e.has_unsaved_changes(), "back at the saved state");
    e.redo();
    assert!(e.has_unsaved_changes());
}

#[test]
fn selection_is_restored_by_undo_and_never_dangles() {
    let mut e = builds_only();
    let a = cube(&mut e);
    let b = cube(&mut e);
    e.select(Some(b));
    e.apply(Command::Remove(b)).unwrap();
    e.select(Some(b));
    assert_eq!(e.selection(), None, "cannot select what is not there");
    e.select(Some(a));
    e.undo();
    assert_eq!(e.selection(), Some(b), "as it was before the removal");
}

#[test]
fn hollowing_is_requested_once_and_lands() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    assert_eq!(
        e.scene().get(a).unwrap().hollow_state(),
        HollowState::Pending
    );
    assert!(!e.is_settled());
    let mut work = e.take_work();
    assert_eq!(work.len(), 1);
    assert!(e.take_work().is_empty(), "already handed out");
    let d = e.deliver(work.pop().unwrap().run());
    assert!(matches!(d, Delivery::Hollowed { wall_mm, .. } if wall_mm == 2.0));
    let o = e.scene().get(a).unwrap();
    assert!(o.hollow_shell().is_some());
    assert!(o.positioned_for_slice().hollow_shell.is_some());
    assert!(e.is_settled());
    assert!(e.take_work().is_empty());
}

/// The shell is carved in the mesh's own frame: moving and rotating keep it, scaling does not.
#[test]
fn a_shell_survives_a_move_but_not_a_scale() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    e.run_to_completion();
    let cmd = moved(&e, a, |p| {
        p.pos_mm = [40.0, 10.0, 0.0];
        p.rot_deg = [30.0, 0.0, 15.0];
    });
    e.apply(cmd).unwrap();
    assert!(e.scene().get(a).unwrap().hollow_shell().is_some());
    assert!(e.take_work().is_empty());

    let cmd = moved(&e, a, |p| p.scale_pct = [150.0; 3]);
    e.apply(cmd).unwrap();
    let o = e.scene().get(a).unwrap();
    assert_eq!(o.hollow_state(), HollowState::Pending);
    assert!(
        o.hollow_shell().is_none(),
        "the old wall is the wrong thickness now"
    );
    assert_eq!(e.run_to_completion().len(), 1);
    assert!(e.scene().get(a).unwrap().hollow_shell().is_some());
}

/// A result for inputs that changed while it was computing must not land.
#[test]
fn a_stale_hollow_result_is_dropped_and_the_work_reissued() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    let old = e.take_work().pop().unwrap();
    e.apply(Command::SetHollow(a, Some(3.0))).unwrap();
    let new = e.take_work();
    assert_eq!(new.len(), 1, "the new wall needs its own run");
    assert_eq!(e.deliver(old.run()), Delivery::Stale);
    assert_eq!(
        e.scene().get(a).unwrap().hollow_state(),
        HollowState::Pending
    );
    for w in new {
        assert!(matches!(e.deliver(w.run()), Delivery::Hollowed { wall_mm, .. } if wall_mm == 3.0));
    }
}

#[test]
fn a_result_for_a_removed_object_is_dropped() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    let work = e.take_work().pop().unwrap();
    e.apply(Command::Remove(a)).unwrap();
    assert_eq!(e.deliver(work.run()), Delivery::Stale);
}

#[test]
fn too_thin_to_hollow_is_reported_and_not_retried() {
    let mut e = builds_only();
    let a = e
        .add_mesh("chip", Primitive::Cube.build(2.0), Placement::default())
        .unwrap();
    e.apply(Command::SetHollow(a, Some(5.0))).unwrap();
    let d = e.run_to_completion();
    assert_eq!(
        d,
        vec![Delivery::TooThinToHollow {
            id: a,
            wall_mm: 5.0
        }]
    );
    assert_eq!(
        e.scene().get(a).unwrap().hollow_state(),
        HollowState::TooThin
    );
    assert!(e.is_settled());
}

#[test]
fn making_solid_again_drops_the_shell() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    e.run_to_completion();
    e.apply(Command::SetHollow(a, None)).unwrap();
    assert_eq!(e.scene().get(a).unwrap().hollow_state(), HollowState::Solid);
    assert!(e.is_settled());
    e.undo();
    assert!(
        e.scene().get(a).unwrap().hollow_shell().is_some(),
        "undo brings the built shell back with it, no recompute"
    );
}

/// A channel through the wall is sized from the wall as it is now, so stretching the model (which
/// thickens the wall along that axis) can never leave it stopping short of the cavity.
#[test]
fn a_through_wall_drain_tracks_the_wall_and_the_scale() {
    let mut e = builds_only();
    let a = cube(&mut e);
    let hole = DrainHoleLocal {
        point: Vec3::new(0.0, 0.0, -10.0),
        dir: Vec3::Z,
        radius_mm: 1.0,
        depth: DrainDepth::ThroughWall,
    };
    e.apply(Command::AddDrainHole(a, hole)).unwrap();
    let length = |e: &Editor| {
        let h = e.scene().get(a).unwrap().world_drain_holes()[0];
        (h.b - h.a).length() - 0.5
    };
    assert!((length(&e) - (DEFAULT_WALL_MM + DRAIN_PENETRATION_MM)).abs() < 1e-3);
    e.apply(Command::SetHollow(a, Some(3.0))).unwrap();
    assert!((length(&e) - (3.0 + DRAIN_PENETRATION_MM)).abs() < 1e-3);
    let cmd = moved(&e, a, |p| p.scale_pct = [100.0, 100.0, 200.0]);
    e.apply(cmd).unwrap();
    assert!((length(&e) - (6.0 + DRAIN_PENETRATION_MM)).abs() < 1e-3);
    e.apply(Command::RemoveDrainHole(a, 0)).unwrap();
    assert!(e.scene().get(a).unwrap().drain_holes().is_empty());
}

#[test]
fn generating_supports_lifts_the_object_and_lands() {
    let mut e = builds_only();
    let a = ball(&mut e);
    let lift = e.scene().get(a).unwrap().support_cfg().lift_mm;
    assert!(lift > 0.0);
    let z0 = e.scene().get(a).unwrap().transform().w_axis.z;
    e.apply(Command::GenerateSupports(a)).unwrap();
    let o = e.scene().get(a).unwrap();
    assert!(o.supports_on() && o.supports_pending() && o.supports().is_none());
    assert!(
        (o.transform().w_axis.z - z0 - lift).abs() < 1e-4,
        "already floating"
    );
    let d = e.run_to_completion();
    assert!(matches!(d[..], [Delivery::Supported { supports, .. }] if supports > 0));
    let o = e.scene().get(a).unwrap();
    assert!(!o.supports_pending());
    assert!(o.positioned_for_slice().supports.is_some());
    assert!(e.is_settled());
}

/// Sliding or spinning the object carries its supports along; nothing is recomputed.
#[test]
fn supports_follow_a_slide_and_a_spin() {
    let mut e = builds_only();
    let a = ball(&mut e);
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    let before = e
        .scene()
        .get(a)
        .unwrap()
        .supports()
        .unwrap()
        .structure
        .clone();
    let cmd = moved(&e, a, |p| {
        p.pos_mm[0] += 10.0;
        p.pos_mm[1] -= 4.0;
    });
    e.apply(cmd).unwrap();
    let after = e
        .scene()
        .get(a)
        .unwrap()
        .supports()
        .unwrap()
        .structure
        .clone();
    assert!(e.take_work().is_empty());
    assert_eq!(before.tips.len(), after.tips.len());
    for (b, a) in before.tips.iter().zip(&after.tips) {
        assert!((a.contact - b.contact - Vec3::new(10.0, -4.0, 0.0)).length() < 1e-3);
    }
    for (b, a) in before.pillars.iter().zip(&after.pillars) {
        assert!((a.base.z - b.base.z).abs() < 1e-4, "feet stay on the plate");
    }
    // A spin about the vertical axis keeps them too, turned about the object.
    let cmd = moved(&e, a, |p| p.rot_deg[2] = 90.0);
    e.apply(cmd).unwrap();
    assert!(e.scene().get(a).unwrap().supports().is_some());
    assert!(e.take_work().is_empty());
    // Undo returns the supports to where they stood, sharing the earlier structure.
    e.undo();
    e.undo();
    let back = e
        .scene()
        .get(a)
        .unwrap()
        .supports()
        .unwrap()
        .structure
        .clone();
    assert!((back.tips[0].contact - before.tips[0].contact).length() < 1e-5);
}

/// A tilt, a scale or a change in height makes the supports wrong: they go, and new ones are owed.
#[test]
fn supports_are_regenerated_after_a_tilt_scale_or_height_change() {
    let edits: [fn(&mut Placement); 3] = [
        |p| p.rot_deg[0] = 25.0,
        |p| p.scale_pct = [120.0; 3],
        |p| p.pos_mm[2] = 3.0,
    ];
    for edit in edits {
        let mut e = builds_only();
        let a = ball(&mut e);
        e.apply(Command::GenerateSupports(a)).unwrap();
        e.run_to_completion();
        let cmd = moved(&e, a, edit);
        e.apply(cmd).unwrap();
        let o = e.scene().get(a).unwrap();
        assert!(o.supports().is_none() && o.supports_pending() && o.supports_on());
        assert!(
            o.lift_mm() > 0.0,
            "it stays floating while the new supports generate"
        );
        let d = e.run_to_completion();
        assert!(matches!(d[..], [Delivery::Supported { .. }]));
        assert!(e.is_settled());
    }
}

/// During a drag the supports are left alone, and nothing is computed, until the drag ends.
#[test]
fn a_drag_computes_nothing_until_it_ends() {
    let mut e = builds_only();
    let a = ball(&mut e);
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    e.begin();
    for deg in [5.0, 10.0, 15.0] {
        let cmd = moved(&e, a, |p| p.rot_deg[0] = deg);
        e.apply(cmd).unwrap();
        assert!(e.take_work().is_empty());
        assert!(!e.is_settled());
        assert!(e.scene().get(a).unwrap().supports().is_some());
    }
    e.commit();
    assert_eq!(
        e.take_work().len(),
        1,
        "one generation for where the drag ended"
    );
}

/// The object slid while its supports were computing: the result is still right, just elsewhere.
#[test]
fn a_result_for_an_object_that_slid_meanwhile_is_carried_along() {
    let mut e = builds_only();
    let a = ball(&mut e);
    e.apply(Command::GenerateSupports(a)).unwrap();
    let work = e.take_work().pop().unwrap();
    let cmd = moved(&e, a, |p| p.pos_mm[0] += 25.0);
    e.apply(cmd).unwrap();
    assert!(e.take_work().is_empty(), "the run in flight still serves");
    assert!(matches!(e.deliver(work.run()), Delivery::Supported { .. }));
    let o = e.scene().get(a).unwrap();
    let center = o.transform().transform_point3(Vec3::ZERO);
    let tips = &o.supports().unwrap().structure.tips;
    let mean_x = tips.iter().map(|t| t.contact.x).sum::<f32>() / tips.len() as f32;
    assert!(
        (mean_x - center.x).abs() < 1.0,
        "supports sit under the moved object"
    );
}

#[test]
fn a_result_for_an_object_that_tilted_meanwhile_is_dropped() {
    let mut e = builds_only();
    let a = ball(&mut e);
    e.apply(Command::GenerateSupports(a)).unwrap();
    let work = e.take_work().pop().unwrap();
    let cmd = moved(&e, a, |p| p.rot_deg[1] = 40.0);
    e.apply(cmd).unwrap();
    assert_eq!(e.deliver(work.run()), Delivery::Stale);
    assert!(e.scene().get(a).unwrap().supports().is_none());
    assert_eq!(e.take_work().len(), 1, "owed again for the tilted pose");
}

/// Undoing Generate removes the supports and the lift; a run still in flight for the undone state
/// must not bring them back.
#[test]
fn undoing_generate_cannot_be_overtaken_by_a_late_result() {
    let mut e = builds_only();
    let a = ball(&mut e);
    let z0 = e.scene().get(a).unwrap().transform().w_axis.z;
    e.apply(Command::GenerateSupports(a)).unwrap();
    let work = e.take_work().pop().unwrap();
    e.undo();
    assert_eq!(e.deliver(work.run()), Delivery::Stale);
    let o = e.scene().get(a).unwrap();
    assert!(!o.supports_on() && o.supports().is_none());
    assert_eq!(o.transform().w_axis.z, z0);
    assert!(e.is_settled());
    // Redo asks again: the generation is owed for that state.
    e.redo();
    assert!(matches!(
        e.run_to_completion()[..],
        [Delivery::Supported { .. }]
    ));
}

/// Editing one support re-routes on the detection already done, which is what keeps a click in
/// the editor instant.
#[test]
fn a_manual_edit_reuses_the_detection_session() {
    let mut e = builds_only();
    let a = ball(&mut e);
    e.apply(Command::GenerateSupports(a)).unwrap();
    let cold = e.take_work().pop().unwrap();
    assert!(!cold.is_quick());
    e.deliver(cold.run());
    let n = e
        .scene()
        .get(a)
        .unwrap()
        .supports()
        .unwrap()
        .structure
        .tips
        .len();

    let edits = SupportEdits {
        added: vec![ManualSupport {
            // On the surface, where a click lands: low on the side of the ball.
            pos: Vec3::new(0.866, 0.0, -0.5) * 10.0,
            strength: None,
            depth_mm: None,
            ..Default::default()
        }],
        ..SupportEdits::default()
    };
    e.apply(Command::SetSupportEdits(a, edits)).unwrap();
    let warm = e.take_work().pop().unwrap();
    assert!(warm.is_quick());
    e.deliver(warm.run());
    let m = e
        .scene()
        .get(a)
        .unwrap()
        .supports()
        .unwrap()
        .structure
        .tips
        .len();
    assert_eq!(
        m,
        n + 1,
        "the manual support was added to the automatic set"
    );
}

#[test]
fn clearing_supports_seats_the_object_and_forgets_the_edits() {
    let mut e = builds_only();
    let a = ball(&mut e);
    let z0 = e.scene().get(a).unwrap().transform().w_axis.z;
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    e.apply(Command::ClearSupports(a)).unwrap();
    let o = e.scene().get(a).unwrap();
    assert!(!o.supports_on() && o.supports().is_none());
    assert_eq!(o.transform().w_axis.z, z0);
    assert_eq!(*o.support_edits(), SupportEdits::default());
    assert!(e.is_settled());
}

/// A repaired mesh is a different surface: hollowing and supports are rebuilt for it, because the
/// user's intent (hollow, supported) has not changed.
#[test]
fn replacing_the_mesh_rebuilds_what_was_built_from_it() {
    let mut e = builds_only();
    let a = ball(&mut e);
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    let asset = std::sync::Arc::new(MeshAsset::new(Primitive::Sphere.build(24.0)));
    e.apply(Command::ReplaceMesh(a, asset)).unwrap();
    let o = e.scene().get(a).unwrap();
    assert_eq!(o.hollow_state(), HollowState::Pending);
    assert!(o.supports().is_none() && o.supports_pending());
    let d = e.run_to_completion();
    assert_eq!(d.len(), 2);
    assert!(e.is_settled());
}

#[test]
fn a_new_project_starts_clean() {
    let mut e = builds_only();
    let a = cube(&mut e);
    e.select(Some(a));
    e.reset();
    assert!(e.scene().is_empty() && !e.can_undo() && !e.has_unsaved_changes());
    assert_eq!(e.selection(), None);
}

/// Checks wait for the geometry to be final, then run without being asked.
#[test]
fn checks_run_once_the_builds_have_landed() {
    let mut e = Editor::new();
    let a = cube(&mut e);
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    let work = e.take_work();
    assert!(
        matches!(work[..], [Work::Hollow(_)]),
        "no point checking a model whose shell is still coming"
    );
    let mut work = work;
    e.deliver(work.pop().unwrap().run());
    let checks = e.take_work();
    assert!(
        matches!(checks[..], [Work::Voids(_)]),
        "no print grid, so no scan"
    );
    assert!(!e.is_checked());
    for w in checks {
        assert!(w.is_check());
        e.deliver(w.run());
    }
    assert!(e.is_checked());
    assert!(e.take_work().is_empty());
}

/// A sealed hollow cube is the textbook resin trap; drilling a drain hole clears it.
#[test]
fn a_sealed_hollow_is_a_trap_until_it_is_drained() {
    let mut e = Editor::new();
    let a = cube(&mut e);
    assert!(
        e.scene().get(a).unwrap().voids().is_none(),
        "not checked yet"
    );
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    e.run_to_completion();
    assert_eq!(e.scene().get(a).unwrap().voids().unwrap().traps.len(), 1);

    let hole = DrainHoleLocal {
        point: Vec3::new(0.0, 0.0, -10.0),
        dir: Vec3::Z,
        radius_mm: 1.5,
        depth: DrainDepth::ThroughWall,
    };
    e.apply(Command::AddDrainHole(a, hole)).unwrap();
    assert!(
        e.scene().get(a).unwrap().voids().is_none(),
        "the old finding is for a model without the hole"
    );
    e.run_to_completion();
    assert!(e.scene().get(a).unwrap().voids().unwrap().traps.is_empty());
}

/// The scan runs on the printer's pixel grid and reports where a tip belongs.
#[test]
fn islands_are_measured_at_print_resolution() {
    let mut e = Editor::new();
    e.set_print_grid(Some(grid()));
    let placement = Placement {
        pos_mm: [60.0, 40.0, 0.0],
        ..Placement::default()
    };
    let clean = e.add_mesh("table", table(false), placement).unwrap();
    let d = e.run_to_completion();
    assert!(d.contains(&Delivery::IslandsScanned {
        id: clean,
        islands: 0,
        specks: 0
    }));
    assert!(e.is_checked());

    e.apply(Command::ReplaceMesh(
        clean,
        std::sync::Arc::new(MeshAsset::new(table(true))),
    ))
    .unwrap();
    assert!(
        e.islands(clean).is_none(),
        "a different mesh: not known yet"
    );
    e.run_to_completion();
    let report = e.islands(clean).unwrap();
    assert!(report.print_resolution);
    assert_eq!(report.islands.len(), 1);
    let island = report.islands[0];
    // The floater: 3 x 3 mm, starting 5 mm up, 14 mm along +Y from the leg.
    let t = e.scene().get(clean).unwrap().transform();
    let expect = t.transform_point3(Vec3::new(0.0, 14.0, 5.0));
    assert!((island.pos.truncate() - expect.truncate()).length() < 0.1);
    assert!(
        (island.pos.z - expect.z).abs() <= 0.051,
        "on its first layer"
    );
    assert_eq!(island.layer, Some(100));
    assert!((island.area_mm2.unwrap() - 9.0).abs() < 0.3);
}

/// Moving an object makes its findings stale (they are world positions); so does a new grid.
#[test]
fn findings_go_stale_with_the_object_and_the_grid() {
    let mut e = Editor::new();
    e.set_print_grid(Some(grid()));
    let a = e
        .add_mesh("table", table(true), Placement::default())
        .unwrap();
    e.run_to_completion();
    assert!(e.islands(a).is_some() && e.scene().get(a).unwrap().voids().is_some());

    let cmd = moved(&e, a, |p| p.pos_mm[0] = 30.0);
    e.apply(cmd).unwrap();
    assert!(e.islands(a).is_none() && e.scene().get(a).unwrap().voids().is_none());
    e.undo();
    assert!(e.islands(a).is_some(), "back where the findings were made");
    assert!(e.take_work().is_empty());

    let finer = PrintGrid {
        layer_height_um: 35,
        ..grid()
    };
    e.set_print_grid(Some(finer));
    assert!(e.islands(a).is_none());
    let work = e.take_work();
    assert!(
        matches!(work[..], [Work::Islands(..)]),
        "voids do not depend on the grid"
    );
}

/// A scan that was running when the object changed must not be shown for the new state.
#[test]
fn a_stale_scan_is_dropped() {
    let mut e = Editor::new();
    e.set_print_grid(Some(grid()));
    let a = e
        .add_mesh("table", table(true), Placement::default())
        .unwrap();
    let work = e.take_work();
    let cmd = moved(&e, a, |p| p.rot_deg[2] = 30.0);
    e.apply(cmd).unwrap();
    for w in work {
        assert_eq!(e.deliver(w.run()), Delivery::Stale);
    }
    assert!(e.islands(a).is_none());
    assert_eq!(e.take_work().len(), 2);
}

/// Without a printer there is no pixel grid; the coarse pass stands in and says so.
#[test]
fn without_a_grid_the_coarse_estimate_stands_in() {
    let mut e = Editor::new();
    let a = e
        .add_mesh("table", table(true), Placement::default())
        .unwrap();
    e.run_to_completion();
    let report = e.islands(a).unwrap();
    assert!(!report.print_resolution);
    assert_eq!(report.islands.len(), 1);
    assert_eq!(report.islands[0].layer, None);
}

/// With automatic checks off nothing is checked until asked, and one request covers the plate.
#[test]
fn checks_can_be_on_request_only() {
    let mut e = builds_only();
    let a = cube(&mut e);
    assert!(e.run_to_completion().is_empty());
    e.request_check();
    assert_eq!(
        e.run_to_completion(),
        vec![Delivery::VoidsChecked {
            id: a,
            traps: 0,
            cups: 0
        }]
    );
    let cmd = moved(&e, a, |p| p.pos_mm[0] = 5.0);
    e.apply(cmd).unwrap();
    assert!(
        e.take_work().is_empty(),
        "the request was served; a new change needs a new one"
    );
}

/// Two objects in the same place are found, only the pairs that change are looked at again, and
/// objects on different plates have nothing to do with each other.
#[test]
fn colliding_objects_are_found_and_only_what_moved_is_rechecked() {
    let mut e = Editor::new();
    let at = |x: f32| Placement {
        pos_mm: [x, 0.0, 0.0],
        ..Placement::default()
    };
    let mut add = |name: &str, x: f32| {
        let mesh = oni_geo::Primitive::Cube.build(10.0);
        e.add_mesh(name, mesh, at(x)).unwrap()
    };
    let (a, b, c) = (add("a", 0.0), add("b", 6.0), add("c", 40.0));
    let pairs = |work: &[Work]| -> Vec<_> {
        work.iter()
            .filter_map(|w| Some((w.object(), w.other_object()?)))
            .collect()
    };
    let work = e.take_work();
    assert_eq!(pairs(&work), [(a, b)], "c is nowhere near");
    assert!(work.iter().all(Work::is_check));
    for w in work {
        assert!(!e.is_checked());
        e.deliver(w.run());
    }
    assert!(e.is_checked());
    let plate = e.plate();
    let found = e.collisions(plate);
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].0, found[0].1), (a, b));
    assert!(found[0].2.start.z < 0.6);

    // c comes to stand in b: only that pair is new.
    let cmd = moved(&e, c, |p| p.pos_mm[0] = 12.0);
    e.apply(cmd).unwrap();
    assert_eq!(pairs(&e.take_work()), [(b, c)]);
    // While that is out, a moves off b. The answer for b and c still counts.
    let cmd = moved(&e, a, |p| p.pos_mm[0] = -30.0);
    e.apply(cmd).unwrap();
    assert!(e.collisions(plate).is_empty(), "about how a stood before");
    assert!(!e.is_plate_checked(plate));
    e.hold_checks(true);
    e.take_work();
    e.hold_checks(false);
    e.run_to_completion();
    assert_eq!(e.collisions(plate).len(), 1);
    assert!(e.is_checked());

    // On a plate of its own it is in nobody's way.
    let second = e.add_plate().unwrap();
    e.apply(Command::MoveToPlate(c, second)).unwrap();
    e.run_to_completion();
    assert!(e.collisions(plate).is_empty() && e.collisions(second).is_empty());
    assert!(e.is_checked());
}

/// Held checks are handed out again afterwards, also the ones that were out and got abandoned, and
/// a plate can be sliced without them.
#[test]
fn held_checks_come_back() {
    let mut e = Editor::new();
    let a = cube(&mut e);
    let out = e.take_work();
    assert!(!out.is_empty() && out.iter().all(Work::is_check));
    e.hold_checks(true);
    assert!(e.take_work().is_empty());
    assert!(e.is_plate_settled(e.plate()) && !e.is_plate_checked(e.plate()));
    // Abandoned: no answer.
    let stop = std::sync::atomic::AtomicBool::new(true);
    assert!(out.into_iter().all(|w| w.run_unless(&stop).is_none()));
    e.hold_checks(false);
    e.run_to_completion();
    assert!(e.is_plate_checked(e.plate()));
    assert!(e.scene().get(a).unwrap().voids().is_some());
}

/// Supports ground what they hold: an island with a support under it is no longer one.
#[test]
fn a_supported_island_is_no_longer_reported() {
    let mut e = Editor::new();
    e.set_print_grid(Some(grid()));
    let a = e
        .add_mesh("table", table(true), Placement::default())
        .unwrap();
    e.run_to_completion();
    assert_eq!(e.islands(a).unwrap().islands.len(), 1);
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    assert!(e.scene().get(a).unwrap().supports().is_some());
    let report = e.islands(a).unwrap();
    assert!(report.islands.is_empty(), "left: {:?}", report.islands);
}

/// Supports stand inside a hollow, so they wait for the shell, are placed with it, and are made
/// again when it changes.
#[test]
fn supports_are_placed_with_the_hollow_they_stand_in() {
    let mut e = builds_only();
    let a = cube(&mut e);
    let inside = |e: &Editor| {
        let built = e.scene().get(a).unwrap().supports().unwrap();
        built.structure.points.iter().filter(|p| p.internal).count()
    };
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    e.apply(Command::GenerateSupports(a)).unwrap();
    let shell = e.take_work();
    assert!(matches!(shell[..], [Work::Hollow(_)]), "the shell first");
    for w in shell {
        e.deliver(w.run());
    }
    assert!(matches!(
        e.run_to_completion()[..],
        [Delivery::Supported { .. }]
    ));
    assert!(inside(&e) > 0, "the roof of the hollow is supported");

    // Lattice struts are solid too, so infill is part of what detection looked at.
    e.apply(Command::SetInfill(a, Some(oni_geo::Infill::default())))
        .unwrap();
    let work = e.take_work().pop().unwrap();
    assert!(!work.is_quick());
    e.deliver(work.run());

    e.apply(Command::SetHollow(a, None)).unwrap();
    assert!(!e.is_settled());
    e.run_to_completion();
    assert_eq!(inside(&e), 0, "none are left buried in the solid part");
}

/// The marked side turns with the model, and is supported unless the user asked to do it.
#[test]
fn the_marked_side_is_skipped_only_when_asked() {
    let mut e = builds_only();
    let a = ball(&mut e);
    // Upside down: the side marked on top of the mesh is the one that hangs.
    let turned = moved(&e, a, |p| p.rot_deg = [180.0, 0.0, 0.0]);
    e.apply(turned).unwrap();
    let mark = |dir| {
        Some(ProtectedSide {
            dir,
            reach_deg: 90.0,
        })
    };
    e.apply(Command::SetProtectedSide(a, mark(Vec3::Z)))
        .unwrap();
    let count = |e: &Editor| {
        let s = e.scene().get(a).unwrap().supports().unwrap();
        (s.structure.tips.len(), s.structure.unsupported.len())
    };
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    let (tips, _) = count(&e);
    assert!(tips > 0, "a mark alone skips nothing");

    let cfg = SupportConfig {
        skip_marked_side: true,
        ..*e.scene().get(a).unwrap().support_cfg()
    };
    e.apply(Command::SetSupportConfig(a, cfg)).unwrap();
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    let (left, reported) = count(&e);
    assert!(left == 0 && reported >= tips, "{left} {reported}");

    // Marking another side applies on its own.
    e.apply(Command::SetProtectedSide(a, mark(-Vec3::Z)))
        .unwrap();
    e.run_to_completion();
    assert_eq!(count(&e).0, tips);
}

/// Areas are about the model: they move, scale and copy with it, stay when supports are cleared,
/// and marking one makes the supports that are there again, without slicing the model again.
#[test]
fn supports_keep_off_blocked_areas_wherever_the_model_goes() {
    let mut e = builds_only();
    let a = ball(&mut e);
    let area = BlockedArea {
        pos: e.scene().get(a).unwrap().asset().center - Vec3::Z * 10.0,
        out: Vec3::NEG_Z,
        radius_mm: 4.0,
    };
    let inside = |e: &Editor, id| {
        let o = e.scene().get(id).unwrap();
        let (t, tips) = (o.transform(), &o.supports().unwrap().structure.tips);
        let near = |p: &Vec3| t.inverse().transform_point3(*p).distance(area.pos) < 4.0;
        let n = tips.iter().filter(|t| near(&t.contact)).count();
        (n, tips.len())
    };
    // With no supports wanted, it is only remembered.
    e.apply(Command::SetBlockedAreas(a, vec![area])).unwrap();
    assert!(e.is_settled());
    assert!(e.undo());
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    assert!(inside(&e, a).0 > 0);

    e.apply(Command::SetBlockedAreas(a, vec![area])).unwrap();
    let work = e.take_work().pop().unwrap();
    assert!(!work.is_quick(), "contacts are chosen again");
    e.deliver(work.run());
    let (n, all) = inside(&e, a);
    assert!(n == 0 && all > 0, "{n} of {all}");
    // Editing supports beside it stays instant.
    e.apply(Command::GenerateSupports(a)).unwrap();
    let work = e.take_work().pop().unwrap();
    assert!(work.is_quick());
    e.deliver(work.run());

    let larger = moved(&e, a, |p| {
        p.scale_pct = [150.0; 3];
        p.rot_deg = [20.0, 0.0, 0.0];
        p.pos_mm[0] = 80.0;
    });
    e.apply(larger).unwrap();
    e.run_to_completion();
    assert_eq!(inside(&e, a).0, 0);
    let copy = e.duplicate(a, 1, (218.0, 200.0)).unwrap()[0];
    e.apply(Command::GenerateSupports(copy)).unwrap();
    e.run_to_completion();
    assert_eq!(inside(&e, copy).0, 0);

    let records = e.scene().records();
    let ids = builds_only().load(records.clone());
    assert_eq!(ids.len(), 2);
    assert_eq!(records[1].blocked_areas, [area]);

    e.apply(Command::ClearSupports(a)).unwrap();
    assert_eq!(e.scene().get(a).unwrap().blocked_areas(), [area]);
    let bad = BlockedArea {
        radius_mm: f32::NAN,
        ..area
    };
    assert!(e.apply(Command::SetBlockedAreas(a, vec![bad])).is_err());
}

/// A print in other layers has other loose pieces, so detection is not reused for it.
#[test]
fn another_layer_height_looks_for_loose_pieces_again() {
    let mut e = builds_only();
    e.set_print_grid(Some(grid()));
    let a = ball(&mut e);
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    e.apply(Command::GenerateSupports(a)).unwrap();
    let same = e.take_work().pop().unwrap();
    assert!(same.is_quick());
    e.deliver(same.run());
    e.set_print_grid(Some(PrintGrid {
        layer_height_um: 20,
        ..grid()
    }));
    e.apply(Command::GenerateSupports(a)).unwrap();
    assert!(!e.take_work().pop().unwrap().is_quick());
}

/// Supports made for another layer height than the plate's say so, also after saving and opening,
/// until they are made again. Where the height they were made for is unknown, nothing is claimed.
#[test]
fn supports_know_the_layer_height_they_were_made_for() {
    let at = |um| {
        Some(PrintGrid {
            layer_height_um: um,
            ..grid()
        })
    };
    let mut e = builds_only();
    e.set_print_grid(at(50));
    let a = ball(&mut e);
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    assert_eq!(e.supports_for_other_layers(a), None);
    e.set_print_grid(at(30));
    assert_eq!(e.supports_for_other_layers(a), Some((50, 30)));
    e.set_print_grid(at(50));
    assert_eq!(e.supports_for_other_layers(a), None, "back to what it was");
    e.set_print_grid(None);
    assert_eq!(e.supports_for_other_layers(a), None, "no height to compare");

    let mut f = builds_only();
    let mut records = e.scene().records();
    let ids = f.load(records.clone());
    f.set_print_grid(at(100));
    assert_eq!(f.supports_for_other_layers(ids[0]), Some((50, 100)));
    f.apply(Command::GenerateSupports(ids[0])).unwrap();
    assert_eq!(f.supports_for_other_layers(ids[0]), None, "on its way");
    f.run_to_completion();
    assert_eq!(f.supports_for_other_layers(ids[0]), None);
    f.undo();
    assert_eq!(f.supports_for_other_layers(ids[0]), Some((50, 100)));

    let mut by_hand = records.clone();
    by_hand[0].support_edits.manual_only = true;
    let mut h = builds_only();
    let ids = h.load(by_hand);
    h.set_print_grid(at(100));
    assert_eq!(h.supports_for_other_layers(ids[0]), None, "all by hand");

    records[0].supports.as_mut().unwrap().layer_um = None;
    let mut old = builds_only();
    let ids = old.load(records);
    old.set_print_grid(at(100));
    assert_eq!(old.supports_for_other_layers(ids[0]), None);
}

/// Saving and reopening gives back the same scene: same supports where they stood, the hollow
/// shell rebuilt from its wall, everything authored intact.
#[test]
fn records_round_trip_a_scene() {
    let mut e = builds_only();
    let a = ball(&mut e);
    e.apply(Command::Rename(a, "orb".into())).unwrap();
    e.apply(Command::SetHollow(a, Some(2.0))).unwrap();
    e.apply(Command::GenerateSupports(a)).unwrap();
    let hole = DrainHoleLocal {
        point: Vec3::new(0.0, 0.0, -10.0),
        dir: Vec3::Z,
        radius_mm: 1.0,
        depth: DrainDepth::ThroughWall,
    };
    e.apply(Command::AddDrainHole(a, hole)).unwrap();
    e.apply(Command::SetLocked(a, true)).unwrap();
    e.run_to_completion();
    let before = e.scene().get(a).unwrap().clone();
    let records = e.scene().records();
    assert!(records[0].supports.is_some());

    let mut f = builds_only();
    let ids = f.load(records);
    assert!(!f.has_unsaved_changes() && !f.can_undo());
    let o = f.scene().get(ids[0]).unwrap();
    assert_eq!(o.name(), "orb");
    assert!(o.locked());
    assert_eq!(o.placement(), before.placement());
    assert_eq!(o.drain_holes(), before.drain_holes());
    assert!((o.transform().w_axis - before.transform().w_axis).length() < 1e-5);
    // Supports are there at once, realized, exactly where they were.
    let (was, now) = (before.supports().unwrap(), o.supports().unwrap());
    assert_eq!(was.structure.tips.len(), now.structure.tips.len());
    assert_eq!(was.structure.solids.len(), now.structure.solids.len());
    assert!((was.structure.tips[0].contact - now.structure.tips[0].contact).length() < 1e-5);
    assert!(!o.supports_pending());
    // The shell is owed, and nothing else.
    assert_eq!(o.hollow_state(), HollowState::Pending);
    let d = f.run_to_completion();
    assert!(matches!(d[..], [Delivery::Hollowed { .. }]));
    assert!(f.is_settled());
}

/// Supports still generating are not stored half-done.
#[test]
fn a_record_omits_supports_that_are_not_in_place() {
    let mut e = builds_only();
    let a = ball(&mut e);
    e.apply(Command::GenerateSupports(a)).unwrap();
    assert!(e.scene().records()[0].supports.is_none());
    e.run_to_completion();
    assert!(e.scene().records()[0].supports.is_some());
}

/// A record from a damaged or hostile file is pulled into range, not trusted.
#[test]
fn loading_forces_values_into_range() {
    let mut r = ObjectRecord::new("bad", Primitive::Cube.build(10.0));
    r.placement.scale_pct = [1.0e12, 100.0, 100.0];
    r.hollow_wall_mm = Some(f32::NAN);
    r.drain_holes.push(DrainHoleLocal {
        point: Vec3::splat(f32::INFINITY),
        dir: Vec3::Z,
        radius_mm: 1.0,
        depth: DrainDepth::ThroughWall,
    });
    let mut worse = ObjectRecord::new("worse", Primitive::Cube.build(10.0));
    worse.placement.pos_mm[1] = f32::NAN;
    let mut e = builds_only();
    let ids = e.load(vec![r, worse]);
    let o = e.scene().get(ids[0]).unwrap();
    assert_eq!(o.placement().scale_pct[0], SCALE_MAX_PCT);
    assert_eq!(o.hollow_wall_mm(), None);
    assert!(o.drain_holes().is_empty());
    assert_eq!(
        e.scene().get(ids[1]).unwrap().placement(),
        Placement::default()
    );
    assert!(e.run_to_completion().is_empty());
}

/// Arrange packs by real footprints: nothing overlaps, locked objects stay, and it is one step.
#[test]
fn arrange_lays_objects_out_without_overlap() {
    let mut e = builds_only();
    let sizes = [30.0, 12.0, 20.0, 8.0, 25.0];
    let ids: Vec<ObjectId> = sizes
        .iter()
        .map(|&s| {
            e.add_mesh("box", Primitive::Cube.build(s), Placement::default())
                .unwrap()
        })
        .collect();
    let pinned = ids[1];
    e.apply(Command::SetLocked(pinned, true)).unwrap();
    let plate = (80.0, 120.0);
    let out = e.arrange(plate);
    assert_eq!(
        out,
        Arranged {
            placed: 4,
            fits: true
        }
    );
    assert_eq!(
        e.scene().get(pinned).unwrap().placement(),
        Placement::default()
    );

    let boxes: Vec<(Vec3, Vec3)> = ids
        .iter()
        .filter(|id| **id != pinned)
        .map(|id| {
            let bb = e
                .scene()
                .get(*id)
                .unwrap()
                .positioned()
                .world_aabb()
                .unwrap();
            (bb.min, bb.max)
        })
        .collect();
    for (i, a) in boxes.iter().enumerate() {
        assert!(a.0.x >= ARRANGE_GAP_MM - 1e-3 && a.1.x <= plate.0 - ARRANGE_GAP_MM + 1e-3);
        assert!(a.0.y >= ARRANGE_GAP_MM - 1e-3 && a.1.y <= plate.1 - ARRANGE_GAP_MM + 1e-3);
        for b in &boxes[i + 1..] {
            let apart_x =
                a.1.x + ARRANGE_GAP_MM <= b.0.x + 1e-3 || b.1.x + ARRANGE_GAP_MM <= a.0.x + 1e-3;
            let apart_y =
                a.1.y + ARRANGE_GAP_MM <= b.0.y + 1e-3 || b.1.y + ARRANGE_GAP_MM <= a.0.y + 1e-3;
            assert!(apart_x || apart_y, "{a:?} overlaps {b:?}");
        }
    }
    e.undo();
    for id in &ids {
        assert_eq!(
            e.scene().get(*id).unwrap().placement(),
            Placement::default()
        );
    }
}

/// Too much for the plate: still laid out without overlap, and it says so.
#[test]
fn arrange_reports_when_the_plate_is_too_small() {
    let mut e = builds_only();
    for _ in 0..6 {
        cube(&mut e);
    }
    assert!(!e.arrange((50.0, 50.0)).fits);
    assert!(e.arrange((200.0, 200.0)).fits);
}

/// Arranging an object carries its supports with it, and they count toward its footprint.
#[test]
fn arrange_moves_supports_with_their_object() {
    let mut e = builds_only();
    let a = ball(&mut e);
    e.apply(Command::GenerateSupports(a)).unwrap();
    e.run_to_completion();
    e.arrange((150.0, 150.0));
    assert!(e.take_work().is_empty());
    let o = e.scene().get(a).unwrap();
    assert!(o.supports().is_some());
    let center = o.transform().transform_point3(Vec3::ZERO);
    assert!(
        (center.x - 75.0).abs() < 2.0 && (center.y - 75.0).abs() < 2.0,
        "centered: {center}"
    );
}

/// Repair is asked for, computed anywhere, and lands as one undoable mesh swap.
#[test]
fn repair_replaces_the_mesh_as_one_undo_step() {
    let mut e = builds_only();
    // A cube with one face missing: an open mesh.
    let mut tris = Primitive::Cube.build(10.0).triangles;
    tris.truncate(10);
    let a = e
        .add_mesh("open", oni_geo::Mesh::new(tris), Placement::default())
        .unwrap();
    assert!(!e.scene().get(a).unwrap().asset().health.is_clean());
    let work = e.repair_work(a).unwrap();
    match e.deliver(work.run()) {
        Delivery::Repaired { report, .. } => assert!(report.after.is_clean()),
        other => panic!("{other:?}"),
    }
    assert!(e.scene().get(a).unwrap().asset().health.is_clean());
    e.undo();
    assert!(!e.scene().get(a).unwrap().asset().health.is_clean());
}

#[test]
fn a_repair_for_a_mesh_that_was_replaced_meanwhile_is_dropped() {
    let mut e = builds_only();
    let a = cube(&mut e);
    let work = e.repair_work(a).unwrap();
    let other = std::sync::Arc::new(MeshAsset::new(Primitive::Sphere.build(10.0)));
    e.apply(Command::ReplaceMesh(a, other)).unwrap();
    assert_eq!(e.deliver(work.run()), Delivery::Stale);
}

/// Auto-orient turns a flat plate hanging in the air face-down onto its edge or face, cutting
/// the area that needs support; it is one undo step and refused on a locked object.
#[test]
fn auto_orient_reduces_the_overhang() {
    let mut e = builds_only();
    let slab = Primitive::Cube
        .build(1.0)
        .transformed(&glam::Mat4::from_scale(Vec3::new(30.0, 30.0, 2.0)));
    let tilted = Placement {
        rot_deg: [35.0, 0.0, 0.0],
        ..Placement::default()
    };
    let a = e.add_mesh("slab", slab, tilted).unwrap();
    let work = e.orient_work(a, OrientQuality::Fast).unwrap();
    match e.deliver(work.run()) {
        Delivery::Oriented {
            overhang_before_mm2,
            overhang_after_mm2,
            ..
        } => assert!(overhang_after_mm2 < overhang_before_mm2 * 0.5),
        other => panic!("{other:?}"),
    }
    assert_ne!(
        e.scene().get(a).unwrap().placement().rot_deg,
        tilted.rot_deg
    );
    e.undo();
    assert_eq!(e.scene().get(a).unwrap().placement(), tilted);

    e.apply(Command::SetLocked(a, true)).unwrap();
    assert_eq!(
        e.orient_work(a, OrientQuality::Fast).err(),
        Some(CommandError::Locked(a))
    );
}

/// A cancelled check yields nothing; work that builds geometry ignores the flag.
#[test]
fn a_check_can_be_cancelled() {
    use std::sync::atomic::AtomicBool;
    let mut e = Editor::new();
    e.set_print_grid(Some(grid()));
    e.add_mesh("table", table(true), Placement::default())
        .unwrap();
    let solid = cube(&mut e);
    e.apply(Command::SetHollow(solid, Some(2.0))).unwrap();
    let cancelled = AtomicBool::new(true);
    let work = e.take_work();
    assert_eq!(work.iter().filter(|w| w.is_check()).count(), 2);
    assert_eq!(work.len(), 3, "both checks of the table, and the hollowing");
    for w in work {
        let is_check = w.is_check();
        assert_eq!(w.run_unless(&cancelled).is_none(), is_check);
    }
}

fn registry() -> oni_profiles::ProfileRegistry {
    oni_profiles::ProfileRegistry::with_bundled()
}

/// Three choices in, one set of settings out, with its origin.
#[test]
fn a_job_resolves_printer_resin_and_layer_height_to_settings() {
    let reg = registry();
    let mut e = Editor::new();
    assert_eq!(e.resolved_job(&reg).err(), Some(JobProblem::NoPrinter));
    e.set_printer(&reg, Some("elegoo/saturn-4-ultra".into()));
    assert_eq!(e.resolved_job(&reg).err(), Some(JobProblem::NoResin));
    e.set_resin(&reg, Some("elegoo/standard-grey".into()));
    let job = e.resolved_job(&reg).unwrap();
    assert_eq!(job.resin.name, "Elegoo Standard Grey");
    assert_eq!(job.settings.layer_height_um, 50);
    assert_eq!(job.origin, "Tuned for this printer · manufacturer setting");
    assert!(!job.needs_test);
    assert_eq!(job.format, job.printer.default_format);
    // The island scan now runs at this printer's resolution and this layer height.
    let grid = e.print_grid().unwrap();
    assert_eq!(grid.pixel_um, job.printer.pixel_size());
    assert_eq!(grid.layer_height_um, 50);
}

/// The rule the user set: a printer switch may change the settings, but never silently.
#[test]
fn a_printer_switch_that_changes_the_settings_says_so() {
    let reg = registry();
    let mut e = Editor::new();
    e.set_printer(&reg, Some("elegoo/saturn-4-ultra".into()));
    e.set_resin(&reg, Some("elegoo/standard-grey".into()));
    let tuned = e.resolved_job(&reg).unwrap();

    let change = e.set_printer(&reg, Some("phrozen/sonic-mini-8k".into()));
    let generic = e.resolved_job(&reg).unwrap();
    assert_ne!(tuned.settings.exposure, generic.settings.exposure);
    assert_eq!(
        change.notice.as_deref(),
        Some(
            "Print settings changed with the printer: now Generic · vendor range baseline \
             (was Tuned for this printer · manufacturer setting)."
        )
    );
    // Same row before and after: nothing to announce.
    let change = e.set_printer(&reg, Some("phrozen/sonic-mighty-8k".into()));
    assert_eq!(change.notice, None);
    assert_eq!(
        e.print_grid().unwrap().pixel_um,
        e.resolved_job(&reg).unwrap().printer.pixel_size()
    );
}

/// Layer height is the user's choice and is kept across switches; when a resin lacks it, the
/// nearest is used and reported.
#[test]
fn the_layer_height_is_kept_or_moved_openly() {
    let reg = registry();
    let mut e = Editor::new();
    e.set_printer(&reg, Some("elegoo/saturn-4-ultra".into()));
    e.set_resin(&reg, Some("elegoo/standard-grey".into()));
    assert_eq!(e.set_layer_height(&reg, 35).notice, None);
    assert_eq!(e.job().layer_height_um, 35);
    assert!(
        e.resolved_job(&reg).unwrap().needs_test,
        "the 35 µm tier is extrapolated"
    );
    e.set_resin(&reg, Some("sunlu/abs-like-black".into()));
    assert_eq!(
        e.job().layer_height_um,
        35,
        "kept: the new resin has it too"
    );

    // A height the resin has no row for: the nearest one, and it says so.
    let change = e.set_layer_height(&reg, 40);
    assert_eq!(e.job().layer_height_um, 35);
    assert!(change
        .notice
        .unwrap()
        .contains("no settings at 40 µm; using 35 µm"));
}

/// The job is part of what a project saves.
#[test]
fn changing_the_job_counts_as_an_unsaved_change() {
    let reg = registry();
    let mut e = Editor::new();
    e.mark_saved();
    e.set_printer(&reg, Some("elegoo/saturn-4-ultra".into()));
    assert!(e.has_unsaved_changes());
    e.set_printer(&reg, None);
    assert!(!e.has_unsaved_changes(), "back to what was saved");
    e.load_job(
        &reg,
        PrintJob {
            printer: Some("elegoo/mars-5-ultra".into()),
            resin: Some("elegoo/standard-grey".into()),
            ..PrintJob::default()
        },
    );
    assert!(!e.has_unsaved_changes());
    assert!(e.resolved_job(&reg).is_ok());
}

#[test]
fn a_job_naming_a_missing_profile_says_which() {
    let reg = registry();
    let mut e = Editor::new();
    e.set_printer(&reg, Some("acme/unknown".into()));
    e.set_resin(&reg, Some("elegoo/standard-grey".into()));
    assert_eq!(
        e.resolved_job(&reg).err(),
        Some(JobProblem::UnknownPrinter("acme/unknown".into()))
    );
    assert_eq!(e.print_grid(), None);
}

// ---- Build plates ----

/// A new plate is empty, becomes the current one, and is where new objects go. One undo takes
/// it away again, and the work goes back to the plate before.
#[test]
fn a_new_plate_is_where_new_objects_go() {
    let mut e = builds_only();
    let first = e.plate();
    let a = cube(&mut e);
    let second = e.add_plate().unwrap();
    assert_ne!(first, second);
    assert_eq!(e.plate(), second);
    assert_eq!(e.scene().plates(), &[first, second]);
    assert_eq!(e.scene().plate_number(second), Some(2));
    assert_eq!(e.plate_objects().count(), 0);
    let b = ball(&mut e);
    assert_eq!(e.scene().get(a).unwrap().plate(), first);
    assert_eq!(e.scene().get(b).unwrap().plate(), second);

    e.undo();
    e.undo();
    assert_eq!(e.scene().plates(), &[first]);
    assert_eq!(e.plate(), first);
    e.redo();
    assert_eq!(e.plate(), second, "redo goes back to the plate it made");
}

/// Moving keeps the object's place on the plate. Selecting an object on another plate goes to
/// that plate; switching plates drops a selection that is not on it.
#[test]
fn objects_move_between_plates_and_selection_follows() {
    let mut e = builds_only();
    let first = e.plate();
    let a = cube(&mut e);
    let second = e.add_plate().unwrap();
    let placement = e.scene().get(a).unwrap().placement();
    e.apply(Command::MoveToPlate(a, second)).unwrap();
    assert_eq!(e.scene().get(a).unwrap().plate(), second);
    assert_eq!(e.scene().get(a).unwrap().placement(), placement);
    assert_eq!(
        e.apply(Command::MoveToPlate(a, PlateId(999))),
        Err(CommandError::NoSuchPlate(PlateId(999)))
    );

    e.set_plate(first);
    e.select(Some(a));
    assert_eq!(e.plate(), second, "selecting went to the object's plate");
    assert_eq!(e.selection(), Some(a));
    e.set_plate(first);
    assert_eq!(e.selection(), None);

    e.undo();
    assert_eq!(e.scene().get(a).unwrap().plate(), first);
}

/// Removing a plate takes what is on it; the last plate stays.
#[test]
fn removing_a_plate_takes_its_objects() {
    let mut e = builds_only();
    let first = e.plate();
    let a = cube(&mut e);
    let second = e.add_plate().unwrap();
    let b = ball(&mut e);
    e.apply(Command::RemovePlate(second)).unwrap();
    assert_eq!(e.scene().plates(), &[first]);
    assert_eq!(e.plate(), first);
    assert!(e.scene().get(b).is_none());
    assert!(e.scene().get(a).is_some());
    assert!(matches!(
        e.apply(Command::RemovePlate(first)),
        Err(CommandError::Invalid(_))
    ));
    e.undo();
    assert!(
        e.scene().get(b).is_some(),
        "undo brings the plate and its objects back"
    );
    assert_eq!(e.scene().plates().len(), 2);
}

/// Arrange lays out the current plate and leaves the others alone.
#[test]
fn arrange_works_on_the_current_plate() {
    let mut e = builds_only();
    let a = cube(&mut e);
    let before = e.scene().get(a).unwrap().placement();
    e.add_plate().unwrap();
    ball(&mut e);
    ball(&mut e);
    let out = e.arrange((200.0, 120.0));
    assert_eq!(out.placed, 2);
    assert_eq!(e.scene().get(a).unwrap().placement(), before);
}

/// A new plate starts with the current plate's resin and layer height; after that each plate
/// has its own. The printer is the project's: choosing one changes every plate.
#[test]
fn each_plate_has_its_own_resin_and_layer_height() {
    let reg = registry();
    let mut e = Editor::new();
    e.set_printer(&reg, Some("elegoo/saturn-4-ultra".into()));
    e.set_resin(&reg, Some("elegoo/standard-grey".into()));
    e.set_layer_height(&reg, 50);
    let first = e.plate();
    let second = e.add_plate().unwrap();
    assert_eq!(e.job_of(second), e.job_of(first), "copied when made");
    assert_eq!(e.print_grid().unwrap().layer_height_um, 50);

    e.set_layer_height(&reg, 30);
    assert_eq!(e.job_of(second).layer_height_um, 30);
    assert_eq!(e.job_of(first).layer_height_um, 50);
    assert_eq!(e.print_grid().unwrap().layer_height_um, 30);
    e.set_plate(first);
    assert_eq!(e.print_grid().unwrap().layer_height_um, 50);
    assert_eq!(e.job().layer_height_um, 50);

    e.set_printer(&reg, Some("elegoo/mars-5-ultra".into()));
    assert_eq!(e.job_of(first).printer, e.job_of(second).printer);
    assert_eq!(
        e.job_of(second).printer.as_ref().map(|p| p.0.as_str()),
        Some("elegoo/mars-5-ultra")
    );
}

/// Objects on a plate are scanned at that plate's layer height.
#[test]
fn islands_are_scanned_at_their_plates_resolution() {
    let reg = registry();
    let mut e = Editor::new();
    e.set_printer(&reg, Some("elegoo/saturn-4-ultra".into()));
    e.set_resin(&reg, Some("elegoo/standard-grey".into()));
    e.set_layer_height(&reg, 50);
    e.add_mesh("t", table(true), Placement::default()).unwrap();
    e.add_plate().unwrap();
    e.set_layer_height(&reg, 30);
    let b = e.add_mesh("t", table(true), Placement::default()).unwrap();
    let mut scans: Vec<(bool, u32)> = e
        .take_work()
        .into_iter()
        .filter_map(|w| match &w {
            Work::Islands(_, g) => Some((w.object() == b, g.layer_height_um)),
            _ => None,
        })
        .collect();
    scans.sort();
    assert_eq!(scans, vec![(false, 50), (true, 30)]);
}

/// A plate's job is saved with the project, and changing it is an unsaved change.
#[test]
fn a_plates_job_counts_as_an_unsaved_change() {
    let reg = registry();
    let mut e = Editor::new();
    e.set_printer(&reg, Some("elegoo/saturn-4-ultra".into()));
    e.set_resin(&reg, Some("elegoo/standard-grey".into()));
    e.add_plate().unwrap();
    e.mark_saved();
    e.set_layer_height(&reg, 30);
    assert!(e.has_unsaved_changes());
    e.set_layer_height(&reg, 50);
    assert!(!e.has_unsaved_changes());
}

/// Records carry their plate's position, and loading them brings the plates back, empty ones
/// included.
#[test]
fn plates_survive_records_and_load() {
    let mut e = builds_only();
    cube(&mut e);
    e.add_plate().unwrap();
    e.add_plate().unwrap();
    ball(&mut e);
    let records = e.scene().records();
    assert_eq!(
        records.iter().map(|r| r.plate).collect::<Vec<_>>(),
        vec![0, 2]
    );
    let mut f = builds_only();
    f.load_plates(3, records);
    assert_eq!(f.scene().plates().len(), 3);
    assert_eq!(f.plate(), f.scene().plates()[0]);
    let third = f.scene().plates()[2];
    assert_eq!(f.scene().on_plate(third).count(), 1);
    assert!(!f.has_unsaved_changes());

    // A record asking for an absurd plate is held to the limit.
    let mut wild = ObjectRecord::new("x", Primitive::Cube.build(5.0));
    wild.plate = 1_000_000;
    let mut g = builds_only();
    g.load(vec![wild]);
    assert_eq!(g.scene().plates().len(), MAX_PLATES);
}

/// The plate seat is cached across moves, so it must always equal the uncached answer: after a
/// slide, a turn about Z, a tilt that changes the lowest point, a rescale, and back.
#[test]
fn the_cached_seat_matches_a_fresh_one_after_every_change() {
    let mut e = builds_only();
    let id = cube(&mut e);
    let changes: [fn(&mut Placement); 5] = [
        |p| p.pos_mm = [20.0, 30.0, 0.0],
        |p| p.rot_deg[2] = 37.0,
        |p| p.rot_deg[0] = 50.0,
        |p| p.scale_pct = [150.0, 80.0, 120.0],
        |p| p.rot_deg = [0.0; 3],
    ];
    for change in changes {
        let cmd = moved(&e, id, change);
        e.apply(cmd).unwrap();
        let o = e.scene().get(id).unwrap();
        let p = o.placement();
        let fresh = oni_geo::placement_transform(
            o.mesh(),
            p.scale(),
            p.rot_deg.map(f32::to_radians),
            Vec3::new(p.pos_mm[0], p.pos_mm[1], p.pos_mm[2]),
        );
        assert!(
            o.transform().abs_diff_eq(fresh, 1e-4),
            "{:?}: {:?} vs {:?}",
            p,
            o.transform(),
            fresh
        );
    }
}

/// A project file holds at most `MAX_PLATES`; one more is refused rather than folded into the last
/// plate when the project is opened again.
#[test]
fn plates_stop_at_what_a_project_can_hold() {
    let mut e = builds_only();
    for _ in 1..MAX_PLATES {
        e.add_plate().unwrap();
    }
    let last = e.plate();
    assert!(e.add_plate().is_err());
    assert_eq!(e.scene().plates().len(), MAX_PLATES);
    assert_eq!(e.plate(), last);
}

/// Work that fails (a panic in the geometry code) is reported once and settled. Before, its ticket
/// stayed out forever: the scene never settled and could not be sliced again.
#[test]
fn failed_work_is_reported_and_not_waited_for() {
    let mut e = Editor::new();
    e.set_print_grid(Some(grid()));
    let id = cube(&mut e);
    e.apply(Command::SetHollow(id, Some(2.0))).unwrap();
    e.apply(Command::GenerateSupports(id)).unwrap();
    let mut failures = 0;
    for _ in 0..10 {
        let work = e.take_work();
        if work.is_empty() {
            break;
        }
        for w in work {
            match e.deliver(w.failure()("boom".into())) {
                Delivery::HollowFailed { error, .. }
                | Delivery::SupportsFailed { error, .. }
                | Delivery::CheckFailed { error, .. } => {
                    assert_eq!(error, "boom");
                    failures += 1;
                }
                other => panic!("{other:?}"),
            }
        }
    }
    assert_eq!(failures, 4, "hollowing, supports, voids, islands");
    assert!(e.is_settled() && e.is_checked());
    assert!(e.take_work().is_empty());

    let before = e.save_point();
    let repair = e.repair_work(id).unwrap().failure()("boom".into());
    assert!(matches!(
        e.deliver(repair),
        Delivery::RequestFailed { what: "Repair", .. }
    ));
    assert!(e.save_point() == before);
}

/// An explicit check ends when the plate has been checked, also when a scan failed.
#[test]
fn a_failed_scan_ends_an_explicit_check() {
    let mut e = builds_only();
    e.set_print_grid(Some(grid()));
    let id = cube(&mut e);
    e.request_check();
    for w in e.take_work() {
        let result = if matches!(w, Work::Islands(..)) {
            w.failure()("boom".into())
        } else {
            w.run()
        };
        e.deliver(result);
    }
    assert!(e.is_checked());
    // Checks are off and the request is done: an edit asks for nothing.
    let mut p = e.scene().get(id).unwrap().placement();
    p.pos_mm[0] += 5.0;
    e.apply(Command::SetPlacement(id, p)).unwrap();
    assert!(e.take_work().is_empty());
}

/// Do all the work the editor hands out, until there is none.
fn build(e: &mut Editor) {
    loop {
        let work = e.take_work();
        if work.is_empty() {
            return;
        }
        for w in work {
            e.deliver(w.run());
        }
    }
}

/// A lopsided table, hollowed, drilled, marked, turned and supported, with an edit by hand.
fn dressed(e: &mut Editor) -> ObjectId {
    let id = e
        .add_mesh(
            "table",
            table(true),
            Placement {
                rot_deg: [12.0, -20.0, 35.0],
                scale_pct: [150.0, 200.0, 180.0],
                pos_mm: [60.0, 70.0, 0.0],
            },
        )
        .unwrap();
    e.apply(Command::SetHollow(id, Some(1.0))).unwrap();
    e.apply(Command::SetInfill(id, Some(oni_geo::Infill::default())))
        .unwrap();
    e.apply(Command::AddDrainHole(
        id,
        DrainHoleLocal {
            point: Vec3::new(2.0, 0.5, 5.0),
            dir: Vec3::NEG_X,
            radius_mm: 1.0,
            depth: DrainDepth::ThroughWall,
        },
    ))
    .unwrap();
    e.apply(Command::SetProtectedSide(
        id,
        Some(ProtectedSide {
            dir: Vec3::new(1.0, 2.0, 3.0).normalize(),
            reach_deg: 40.0,
        }),
    ))
    .unwrap();
    e.apply(Command::SetBlockedAreas(
        id,
        vec![BlockedArea {
            pos: Vec3::new(9.0, 2.0, 11.0),
            out: Vec3::new(1.0, 2.0, 2.0) / 3.0,
            radius_mm: 1.0,
        }],
    ))
    .unwrap();
    e.apply(Command::SetSupportEdits(
        id,
        SupportEdits {
            added: vec![ManualSupport {
                pos: Vec3::new(6.0, 3.0, 10.0),
                strength: None,
                depth_mm: None,
                ..Default::default()
            }],
            ..SupportEdits::default()
        },
    ))
    .unwrap();
    build(e);
    id
}

/// The mirror image stands where the model stood, with every part of it mirrored: surface,
/// shell, drain holes, marked side and supports. Sideways nothing is built again.
#[test]
fn a_mirror_image_takes_everything_along() {
    for (axis, i) in [(MirrorAxis::X, 0), (MirrorAxis::Y, 1), (MirrorAxis::Z, 2)] {
        let mut e = builds_only();
        let id = dressed(&mut e);
        let before = e.scene().get(id).unwrap().clone();
        assert!(before.is_built() && before.hollow_shell().is_some());
        let tips = before.supports().unwrap().structure.tips.len();
        assert!(tips > 0);

        e.apply(Command::Mirror(id, axis)).unwrap();
        let after = e.scene().get(id).unwrap().clone();
        // Across the vertical plane through the pivot; top and bottom, back down on the plate.
        let c = before.pivot();
        let shift = after.pivot().z - if i == 2 { 0.0 } else { c.z };
        let flip = |mut p: Vec3| {
            if i == 2 {
                p.z = shift - (p.z - c.z);
            } else {
                p[i] = 2.0 * c[i] - p[i];
                p.z += shift;
            }
            p
        };
        let near = |a: Vec3, b: Vec3| assert!((a - b).length() < 1e-3, "{axis:?}: {a} and {b}");
        let (s, t) = (before.transform(), after.transform());
        for (a, b) in before.mesh().triangles.iter().zip(&after.mesh().triangles) {
            for (k, l) in [(0, 0), (1, 2), (2, 1)] {
                near(
                    flip(s.transform_point3(a.vertices[k])),
                    t.transform_point3(b.vertices[l]),
                );
            }
        }
        let (a, b) = (before.world_drain_holes(), after.world_drain_holes());
        near(flip(a[0].a), b[0].a);
        near(flip(a[0].b), b[0].b);
        near(
            flip(before.world_support_edits().added[0].pos),
            after.world_support_edits().added[0].pos,
        );
        let mut dir = before.protected_side().unwrap().dir;
        dir[i] = -dir[i];
        assert_eq!(after.protected_side().unwrap().dir, dir);
        let (was, now) = (before.blocked_areas()[0], after.blocked_areas()[0]);
        near(
            flip(s.transform_point3(was.pos)),
            t.transform_point3(now.pos),
        );
        assert_eq!(now.out[i], -was.out[i]);
        // The shell needs no carving, and is what carving would give.
        let shell = after.hollow_shell().expect("mirrored along");
        assert!(
            (shell.signed_volume() - before.hollow_shell().unwrap().signed_volume()).abs() < 0.1
        );

        if axis == MirrorAxis::Z {
            assert!(after.supports_pending());
            build(&mut e);
            assert!(e.scene().get(id).unwrap().is_built());
        } else {
            assert!(after.is_built(), "nothing is owed");
            assert!(e.take_work().is_empty());
            let (a, b) = (before.supports().unwrap(), after.supports().unwrap());
            assert_eq!(b.structure.tips.len(), tips);
            for (a, b) in a.structure.tips.iter().zip(&b.structure.tips) {
                near(flip(a.contact), b.contact);
                near(flip(a.base), b.base);
            }
            for (a, b) in a.structure.solids.iter().zip(&b.structure.solids) {
                let (a, b) = (a.signed_volume(), b.signed_volume());
                assert!(
                    (a - b).abs() < 1e-2 + a.abs() * 1e-3,
                    "inside out: {a} and {b}"
                );
            }
        }

        // Twice is the model as it was, to the bit.
        e.apply(Command::Mirror(id, axis)).unwrap();
        let back = e.scene().get(id).unwrap();
        assert_eq!(back.mesh(), before.mesh());
        assert_eq!(back.placement(), before.placement());
        assert_eq!(back.drain_holes(), before.drain_holes());
        assert_eq!(back.support_edits(), before.support_edits());
        e.undo();
        e.undo();
        assert_eq!(e.scene().get(id).unwrap().mesh(), before.mesh());

        e.apply(Command::SetLocked(id, true)).unwrap();
        assert_eq!(
            e.apply(Command::Mirror(id, axis)),
            Err(CommandError::Locked(id))
        );
    }
}

/// The lattice inside a hollow model is its own mirror image, so mirrored supports in there
/// still stand on it.
#[test]
fn the_infill_lattice_is_its_own_mirror_image() {
    let infill = oni_geo::Infill::default();
    for i in 0..40 * 40 * 40 {
        let p = Vec3::new((i % 40) as f32, (i / 40 % 40) as f32, (i / 1600) as f32) * 0.37 + 0.11;
        let here = infill.is_solid(p);
        for m in [
            Vec3::new(-1.0, 1.0, 1.0),
            Vec3::new(1.0, -1.0, 1.0),
            Vec3::new(1.0, 1.0, -1.0),
        ] {
            assert_eq!(infill.is_solid(p * m), here);
        }
    }
}

/// A copy has everything the original has, shares what was built, and is its own object.
#[test]
fn copies_share_what_was_built_and_never_overlap() {
    let mut e = builds_only();
    let id = dressed(&mut e);
    e.apply(Command::SetLocked(id, true)).unwrap();
    let copies = e.duplicate(id, 4, (218.0, 200.0)).unwrap();
    assert_eq!(copies.len(), 4);
    assert_eq!(e.selection(), copies.last().copied());
    assert!(e.take_work().is_empty(), "nothing to build again");
    let original = e.scene().get(id).unwrap();
    for (n, c) in copies.iter().enumerate() {
        let c = e.scene().get(*c).unwrap();
        assert_eq!(c.name(), format!("table {}", n + 2));
        assert!(!c.locked() && c.is_built());
        assert!(std::sync::Arc::ptr_eq(c.mesh(), original.mesh()));
        assert!(std::sync::Arc::ptr_eq(
            c.hollow_shell().unwrap(),
            original.hollow_shell().unwrap()
        ));
        assert_eq!(c.drain_holes(), original.drain_holes());
        assert_eq!(c.support_edits(), original.support_edits());
    }
    let boxes: Vec<_> = e
        .scene()
        .objects()
        .iter()
        .map(|o| {
            let mut bb = o.positioned().world_aabb().unwrap();
            for s in &o.supports().unwrap().structure.solids {
                bb = s.aabb().map_or(bb, |b| bb.union(&b));
            }
            bb
        })
        .collect();
    for (i, a) in boxes.iter().enumerate() {
        assert!(a.min.x > 0.0 && a.min.y > 0.0 && a.max.x < 218.0 && a.max.y < 200.0);
        for b in &boxes[i + 1..] {
            let gap = (b.min - a.max).max(a.min - b.max);
            assert!(gap.x.max(gap.y) > ARRANGE_GAP_MM - 0.01, "{gap}");
        }
    }
    // One undo step for all of them.
    assert!(e.undo());
    assert_eq!(e.scene().objects().len(), 1);

    // Changing a copy leaves the original alone, and a copy of a copy counts on.
    let copy = e.duplicate(id, 1, (218.0, 123.0)).unwrap()[0];
    e.apply(Command::Mirror(copy, MirrorAxis::X)).unwrap();
    assert_ne!(
        e.scene().get(copy).unwrap().mesh(),
        e.scene().get(id).unwrap().mesh()
    );
    let next = e.duplicate(copy, 1, (218.0, 123.0)).unwrap()[0];
    assert_eq!(e.scene().get(next).unwrap().name(), "table 3");
    // Too small a plate: nothing is added, and there is nothing to undo.
    let n = e.scene().objects().len();
    assert_eq!(e.duplicate(id, 3, (20.0, 20.0)), Ok(vec![]));
    assert_eq!(e.scene().objects().len(), n);
}

/// A copy made while its original is still being worked on gets its own.
#[test]
fn a_copy_made_too_early_is_built_as_well() {
    let mut e = builds_only();
    let id = ball(&mut e);
    e.apply(Command::GenerateSupports(id)).unwrap();
    let work = e.take_work();
    let copy = e.duplicate(id, 1, (218.0, 123.0)).unwrap()[0];
    for w in work {
        e.deliver(w.run());
    }
    assert!(e.scene().get(id).unwrap().supports().is_some());
    build(&mut e);
    assert!(e.scene().get(copy).unwrap().supports().is_some());
}

/// Copies are analysed and hollowed once when a project opens, and share the result, while one
/// that differs in scale or wall gets its own.
#[test]
fn copies_share_their_mesh_and_shell_after_loading() {
    let mut e = builds_only();
    let id = ball(&mut e);
    e.apply(Command::SetHollow(id, Some(2.0))).unwrap();
    let copies = e.duplicate(id, 3, (218.0, 123.0)).unwrap();
    e.apply(moved(&e, copies[2], |p| p.scale_pct = [150.0; 3]))
        .unwrap();
    let records = e.scene().records();

    let mut f = builds_only();
    let ids = f.load(records);
    let work = f.take_work();
    assert_eq!(
        work.len(),
        2,
        "one shell for three copies, one for the larger"
    );
    assert!(f.take_work().is_empty(), "nothing is handed out twice");
    for w in work {
        f.deliver(w.run());
    }
    let shell = |f: &Editor, i: usize| f.scene().get(ids[i]).unwrap().hollow_shell().cloned();
    let first = shell(&f, 0).expect("hollow");
    for i in [1, 2] {
        assert!(std::sync::Arc::ptr_eq(&first, &shell(&f, i).unwrap()));
        assert!(std::sync::Arc::ptr_eq(
            f.scene().get(ids[0]).unwrap().asset(),
            f.scene().get(ids[i]).unwrap().asset()
        ));
    }
    assert!(!std::sync::Arc::ptr_eq(&first, &shell(&f, 3).unwrap()));
    assert!(f.take_work().is_empty());

    // The one that asked goes while its shell is being made: the others still get theirs.
    let mut f = builds_only();
    let ids = f.load(e.scene().records());
    let work = f.take_work();
    f.apply(Command::Remove(ids[0])).unwrap();
    for w in work {
        f.deliver(w.run());
    }
    build(&mut f);
    assert!(f.scene().objects().iter().all(|o| o.is_built()));
}

/// A box of `size` standing at `at`, for building shapes out of.
fn block(at: Vec3, size: Vec3) -> Vec<oni_geo::Triangle> {
    let m = glam::Mat4::from_translation(at) * glam::Mat4::from_scale(size);
    let unit = Primitive::Cube.build(1.0);
    let low = unit.aabb().unwrap().min;
    let onto = m * glam::Mat4::from_translation(-low);
    unit.transformed(&onto).triangles.clone()
}

/// Ask for drain holes and drill them; what came back.
fn drill(e: &mut Editor, id: ObjectId) -> (usize, usize, usize) {
    e.run_to_completion();
    let w = e.drain_work(id, 3.0).unwrap();
    match e.deliver(w.run()) {
        Delivery::Drained {
            added,
            hollows,
            unsolved,
            ..
        } => (added, hollows, unsolved),
        other => panic!("{other:?}"),
    }
}

/// Resin runs out at the bottom and air comes in at the top, in one undo step. The check the user
/// sees agrees. Asked again, there is nothing to add.
#[test]
fn a_hollow_gets_a_low_hole_and_a_high_one() {
    let mut e = Editor::new();
    let id = e
        .add_mesh("ball", Primitive::Sphere.build(30.0), Placement::default())
        .unwrap();
    assert_eq!(drill(&mut e, id), (0, 0, 0), "a solid ball needs none");
    e.apply(Command::SetHollow(id, Some(2.0))).unwrap();
    assert_eq!(drill(&mut e, id), (2, 1, 0));
    let mut z: Vec<f32> = e
        .scene()
        .get(id)
        .unwrap()
        .world_drain_holes()
        .iter()
        .map(|h| h.a.z)
        .collect();
    z.sort_by(f32::total_cmp);
    assert!(z[0] > 1.5 && z[0] < 8.0 && z[1] > 22.0, "{z:?}");
    e.run_to_completion();
    let v = e.scene().get(id).unwrap().voids().unwrap();
    assert!(v.traps.is_empty() && !v.cups.iter().any(|c| c.is_serious()));
    assert_eq!(drill(&mut e, id), (0, 1, 0));

    assert!(e.undo());
    assert!(e.scene().get(id).unwrap().drain_holes().is_empty());
}

/// One hole is half the work: the other end gets one, and the hole that is there stays.
#[test]
fn a_hole_that_is_there_counts() {
    let mut e = builds_only();
    let id = e
        .add_mesh("ball", Primitive::Sphere.build(30.0), Placement::default())
        .unwrap();
    e.apply(Command::SetHollow(id, Some(2.0))).unwrap();
    let top = DrainHoleLocal {
        point: e
            .scene()
            .get(id)
            .unwrap()
            .transform()
            .inverse()
            .transform_point3(e.scene().get(id).unwrap().pivot() + Vec3::Z * 15.0),
        dir: -Vec3::Z,
        radius_mm: 1.5,
        depth: DrainDepth::ThroughWall,
    };
    e.apply(Command::AddDrainHole(id, top)).unwrap();
    assert_eq!(drill(&mut e, id), (1, 1, 0));
    let o = e.scene().get(id).unwrap();
    assert_eq!(o.drain_holes()[0], top);
    assert!(o.world_drain_holes()[1].a.z < 8.0);
}

/// Two hollow legs under one body: each is sealed on its own while it prints, so each is opened.
#[test]
fn every_hollow_leg_gets_its_own_hole() {
    let mut t = block(Vec3::new(0.0, 0.0, 20.0), Vec3::new(60.0, 18.0, 18.0));
    // One closed surface: the legs go a little into the body.
    t.extend(block(Vec3::ZERO, Vec3::new(18.0, 18.0, 25.0)));
    t.extend(block(
        Vec3::new(42.0, 0.0, 0.0),
        Vec3::new(18.0, 18.0, 25.0),
    ));
    let mut e = Editor::new();
    let id = e
        .add_mesh("bridge", oni_geo::Mesh::new(t), Placement::default())
        .unwrap();
    e.apply(Command::SetHollow(id, Some(2.0))).unwrap();
    let (added, hollows, unsolved) = drill(&mut e, id);
    assert_eq!((hollows, unsolved), (1, 0));
    assert!(added >= 3, "{added}");
    let o = e.scene().get(id).unwrap();
    let middle = o.pivot().x;
    let low: Vec<bool> = o
        .world_drain_holes()
        .iter()
        .filter(|h| h.a.z < 8.0)
        .map(|h| h.a.x < middle)
        .collect();
    assert!(low.contains(&true) && low.contains(&false), "{low:?}");
}

/// The side the user marked stays whole when there is another way.
#[test]
fn suggested_holes_keep_off_the_marked_side() {
    let mut e = builds_only();
    let id = e
        .add_mesh("cube", Primitive::Cube.build(30.0), Placement::default())
        .unwrap();
    e.apply(Command::SetHollow(id, Some(2.0))).unwrap();
    for dir in [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y] {
        let side = ProtectedSide {
            dir,
            reach_deg: 60.0,
        };
        e.apply(Command::SetProtectedSide(id, Some(side))).unwrap();
        assert_eq!(drill(&mut e, id), (2, 1, 0));
        for h in e.scene().get(id).unwrap().drain_holes() {
            assert!(-h.dir.dot(dir) < 0.5, "{dir}: {h:?}");
        }
        assert!(e.undo());
    }
}

/// A hole never comes out on the other side of a narrow hollow.
#[test]
fn a_suggested_hole_goes_through_one_wall_only() {
    let mut e = builds_only();
    // 5 mm of hollow between two walls of 2 mm: a hole that reaches 5 mm in would pierce both.
    let slab = oni_geo::Mesh::new(block(Vec3::ZERO, Vec3::new(40.0, 9.0, 40.0)));
    let id = e.add_mesh("slab", slab, Placement::default()).unwrap();
    e.apply(Command::SetHollow(id, Some(2.0))).unwrap();
    assert_eq!(drill(&mut e, id), (2, 1, 0));
    let o = e.scene().get(id).unwrap();
    let c = o.pivot();
    for h in o.world_drain_holes() {
        let end = h.b + (h.b - h.a).normalize() * h.radius_mm;
        let out = (end - c).abs();
        assert!(out.x < 19.5 && out.y < 4.0 && out.z < 19.5, "{h:?}");
    }
}

/// A hole placed by hand opens the hollow and leaves the far wall whole, in a hollow made here, in
/// one that came with the model, and in a solid part.
#[test]
fn a_hole_by_hand_goes_through_one_wall_only() {
    let plate = |x: f32, y: f32| Vec3::new(40.0, y, 40.0) * Vec3::new(x, 1.0, x);
    let outer = block(Vec3::ZERO, plate(1.0, 9.0));
    let mut with_hollow = outer.clone();
    with_hollow.extend(
        block(Vec3::splat(2.0), Vec3::new(36.0, 5.0, 36.0))
            .into_iter()
            .map(|t| oni_geo::Triangle::new(t.vertices[0], t.vertices[2], t.vertices[1])),
    );
    for (mesh, wall, opens) in [
        (outer.clone(), Some(2.0), true),
        (with_hollow, None, true),
        (block(Vec3::ZERO, plate(1.0, 5.0)), None, false),
    ] {
        let mut e = Editor::new();
        let id = e
            .add_mesh("slab", oni_geo::Mesh::new(mesh), Placement::default())
            .unwrap();
        e.apply(Command::SetHollow(id, wall)).unwrap();
        e.run_to_completion();
        let o = e.scene().get(id).unwrap();
        let half = 0.5 * o.asset().size_mm.y;
        let c = o.pivot();
        // On the front, low enough to be no suction cup.
        let front = Vec3::new(c.x, c.y - half, 4.0);
        let hole = DrainHoleLocal {
            point: o.transform().inverse().transform_point3(front),
            dir: Vec3::Y,
            radius_mm: 1.5,
            depth: DrainDepth::ThroughWall,
        };
        e.apply(Command::AddDrainHole(id, hole)).unwrap();
        e.run_to_completion();
        let o = e.scene().get(id).unwrap();
        let h = o.world_drain_holes()[0];
        assert!(h.b.y + h.radius_mm < c.y + half - 0.9, "{wall:?}: {h:?}");
        assert_eq!(h.b.y > c.y - half + 2.0, opens, "{wall:?}: {h:?}");
        assert!(o.voids().unwrap().traps.is_empty(), "{wall:?}");
    }
}
