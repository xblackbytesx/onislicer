// SPDX-License-Identifier: AGPL-3.0-or-later
//! The click tools of the Prepare stage: what a click on the model means for each.
//!
//! Each function turns a click into a [`Command`], so the tools are tested without a window.

use glam::{DQuat, DVec3, EulerRot, Vec3};
use oni_geo::support::{ManualSupport, SupportEdits, SupportStrength, SupportTip};
use oni_geo::BlockedArea;
use oni_scene::{Command, DrainDepth, DrainHoleLocal, Object, Placement};

/// A click within this distance (mm) of an existing hole or support acts on it instead of
/// adding a new one beside it.
const NEAR_MM: f32 = 1.0;

/// The tools of the Layout stage, one per icon on the rail.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LayoutTool {
    /// Add models and shapes, arrange the plate.
    #[default]
    Plate,
    Move,
    Rotate,
    Scale,
    /// Auto-orient, place on a face, and the side to keep clean.
    Orient,
}

impl LayoutTool {
    pub const ALL: [LayoutTool; 5] = [
        LayoutTool::Plate,
        LayoutTool::Move,
        LayoutTool::Rotate,
        LayoutTool::Scale,
        LayoutTool::Orient,
    ];
    pub fn label(self) -> &'static str {
        match self {
            LayoutTool::Plate => "Plate",
            LayoutTool::Move => "Move",
            LayoutTool::Rotate => "Rotate",
            LayoutTool::Scale => "Scale",
            LayoutTool::Orient => "Orient",
        }
    }
    /// The gizmo that goes with the tool, for those that have one.
    pub fn mode(self) -> Option<crate::gizmo::Mode> {
        use crate::gizmo::Mode;
        match self {
            LayoutTool::Move => Some(Mode::Move),
            LayoutTool::Rotate => Some(Mode::Rotate),
            LayoutTool::Scale => Some(Mode::Scale),
            LayoutTool::Plate | LayoutTool::Orient => None,
        }
    }
    pub fn of(mode: crate::gizmo::Mode) -> Self {
        use crate::gizmo::Mode;
        match mode {
            Mode::Move => LayoutTool::Move,
            Mode::Rotate => LayoutTool::Rotate,
            Mode::Scale => LayoutTool::Scale,
        }
    }
}

/// The tools of the Prepare stage, one per icon on the rail.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PrepareTool {
    #[default]
    Hollow,
    /// Clicks on the model drill and remove drain holes.
    Drain,
    /// Automatic supports: settings and generate.
    Supports,
    Raft,
    /// Clicks on the model add, select and remove supports by hand.
    Edit,
}

impl PrepareTool {
    pub const ALL: [PrepareTool; 5] = [
        PrepareTool::Hollow,
        PrepareTool::Drain,
        PrepareTool::Supports,
        PrepareTool::Raft,
        PrepareTool::Edit,
    ];
    pub fn label(self) -> &'static str {
        match self {
            PrepareTool::Hollow => "Hollow",
            PrepareTool::Drain => "Drain holes",
            PrepareTool::Supports => "Supports",
            PrepareTool::Raft => "Raft",
            PrepareTool::Edit => "Edit supports",
        }
    }
    /// What a click on the model means while this tool is open.
    pub fn tool(self) -> Tool {
        match self {
            PrepareTool::Drain => Tool::Drain,
            PrepareTool::Edit => Tool::Supports,
            _ => Tool::Select,
        }
    }
}

/// What the next click on a model in the Layout stage chooses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SidePick {
    /// The side auto-orient keeps away from the supports.
    KeepClean,
    /// The face to put on the plate.
    Down,
}

/// `o` turned so that the face at world `point` (outward unit `normal`) looks straight down. It
/// turns the shortest way, so the model keeps facing where it did as far as it can.
///
/// A scan or a sculpted base is never quite flat, and one small triangle can be far off. So the
/// direction is that of everything that lies in the plane of the clicked triangle, by area.
pub fn face_down(o: &Object, point: Vec3, normal: Vec3) -> Placement {
    const FLAT_MM: f32 = 0.1;
    const FLAT_DEG: f32 = 3.0;
    let t = o.transform();
    let level = FLAT_DEG.to_radians().cos();
    let mut sum = DVec3::ZERO;
    for tri in &o.mesh().triangles {
        let w = tri.vertices.map(|v| t.transform_point3(v));
        if w.iter().any(|p| (*p - point).dot(normal).abs() > FLAT_MM) {
            continue;
        }
        // As long as the triangle is large.
        let n = (w[1] - w[0]).cross(w[2] - w[0]);
        if n.normalize_or_zero().dot(normal) >= level {
            sum += n.as_dvec3();
        }
    }
    let out = if sum.length_squared() > 0.0 {
        sum.normalize()
    } else {
        normal.as_dvec3().normalize()
    };
    let mut p = o.placement();
    let [x, y, z] = p.rot_deg.map(|d| f64::from(d).to_radians());
    let turn = if out.z > 1.0 - 1e-9 {
        // Straight up: every way round is as short. Tip it over sideways.
        DQuat::from_rotation_x(std::f64::consts::PI)
    } else {
        DQuat::from_rotation_arc(out, DVec3::NEG_Z)
    };
    let (x, y, z) = (turn * DQuat::from_euler(EulerRot::XYZ, x, y, z)).to_euler(EulerRot::XYZ);
    // To a ten-thousandth of a degree, so the fields show 90 and not 89.99999. Adding zero
    // turns -0 into 0.
    p.rot_deg = [x, y, z].map(|r| ((r.to_degrees() * 1e4).round() / 1e4) as f32 + 0.0);
    p
}

/// The tool that owns clicks on the model in the Prepare stage.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    /// No tool: clicks select.
    Select,
    /// Click the surface to drill a drain hole; click a hole to remove it.
    Drain,
    /// Click the surface to add a support; click a support to select it.
    Supports,
    /// Click the surface to keep supports off a round area; click the middle of one to remove it.
    Block,
}

/// A click at world `point` on `o`'s surface (outward unit `normal`) with the drain tool.
pub fn drain_click(o: &Object, point: Vec3, normal: Vec3, diameter_mm: f32) -> Command {
    let t = o.transform();
    let near = (diameter_mm * 0.75).max(NEAR_MM);
    // On an existing hole's mouth: remove that hole.
    let existing = o
        .drain_holes()
        .iter()
        .position(|h| (t.transform_point3(h.point) - point).length() <= near.max(h.radius_mm));
    if let Some(i) = existing {
        return Command::RemoveDrainHole(o.id(), i);
    }
    // Stored in the object's own frame, so the hole follows every later move, turn and scale.
    let inv = t.inverse();
    Command::AddDrainHole(
        o.id(),
        DrainHoleLocal {
            point: inv.transform_point3(point),
            dir: inv.transform_vector3(-normal).normalize_or_zero(),
            radius_mm: diameter_mm * 0.5,
            // Through the wall whatever it is: the depth follows the hollow wall and the scale.
            depth: DrainDepth::ThroughWall,
        },
    )
}

/// A click at world `point` on `o`'s surface (outward unit `normal`) with the blocking tool: a new
/// area `diameter_mm` wide, or one less when it is on the middle of one that is there.
pub fn block_click(o: &Object, point: Vec3, normal: Vec3, diameter_mm: f32) -> Command {
    let t = o.transform();
    let size = t.determinant().abs().cbrt().max(1e-6);
    let mut areas = o.blocked_areas().to_vec();
    // Only the middle: areas overlap to cover a shape that is not round.
    let there = areas.iter().position(|a| {
        let near = (0.25 * a.radius_mm * size).max(0.6 * NEAR_MM);
        t.transform_point3(a.pos).distance(point) <= near
    });
    match there {
        Some(i) => {
            areas.remove(i);
        }
        None => areas.push(BlockedArea {
            pos: t.inverse().transform_point3(point),
            out: t.transpose().transform_vector3(normal).normalize_or_zero(),
            radius_mm: 0.5 * diameter_mm / size,
        }),
    }
    Command::SetBlockedAreas(o.id(), areas)
}

/// A hole from the open air into the void around world `target`: a drain for a resin trap, or,
/// with `vent`, a hole out the side of a suction cup. `None` when no way out was found.
pub fn open_void(o: &Object, target: Vec3, vent: bool, diameter_mm: f32) -> Option<Command> {
    let (exit, dir) = crate::pick::way_out(o, target, vent)?;
    let inv = o.transform().inverse();
    Some(Command::AddDrainHole(
        o.id(),
        DrainHoleLocal {
            point: inv.transform_point3(exit),
            dir: inv.transform_vector3(-dir).normalize_or_zero(),
            radius_mm: diameter_mm * 0.5,
            // All the way to the middle of the void, through every wall in between.
            depth: DrainDepth::Fixed((exit - target).length()),
        },
    ))
}

/// What a click with the support tool did.
pub enum SupportClick {
    /// It landed on an existing support: select it (its contact, world space).
    Select(Vec3),
    /// It landed on bare surface: add a support there.
    Add(Command),
}

/// One support as the user sees it: a tip of the built structure and the edits that shape it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SupportInfo {
    pub tip: SupportTip,
    /// Index into `SupportEdits::added` when the user placed it.
    pub manual: Option<usize>,
    /// The strength set on this support; `None` follows the object's settings.
    pub strength: Option<SupportStrength>,
    /// The tip depth set on this support; `None` follows its strength, then the settings.
    pub depth_mm: Option<f32>,
    /// It came with a contact size of its own, from the slicer it was made in.
    pub own_size: bool,
}

/// The built support whose contact is at world `at`, with what has been set on it.
pub fn support_info(o: &Object, at: Vec3) -> Option<SupportInfo> {
    let tip = *o
        .supports()?
        .structure
        .tips
        .iter()
        .filter(|t| (t.contact - at).length() <= NEAR_MM)
        .min_by(|a, b| {
            (a.contact - at)
                .length()
                .total_cmp(&(b.contact - at).length())
        })?;
    let edits = o.world_support_edits();
    let near = |p: Vec3| (p - tip.contact).length() <= NEAR_MM;
    let manual = edits.added.iter().position(|m| near(m.pos));
    Some(match manual {
        Some(i) => SupportInfo {
            tip,
            manual,
            strength: edits.added[i].strength,
            depth_mm: edits.added[i].depth_mm,
            own_size: edits.added[i].contact_radius_mm.is_some(),
        },
        None => SupportInfo {
            tip,
            manual,
            strength: edits.overrides.iter().find(|(p, _)| near(*p)).map(|x| x.1),
            depth_mm: edits
                .depth_overrides
                .iter()
                .find(|(p, _)| near(*p))
                .map(|x| x.1),
            own_size: false,
        },
    })
}

/// Shortest distance between the ray `o + t·d` (unit `d`, `t >= 0`) and the segment `a..b`,
/// with the `t` where the ray comes closest.
fn ray_to_segment(o: Vec3, d: Vec3, a: Vec3, b: Vec3) -> (f32, f32) {
    let (u, w) = (b - a, o - a);
    let (uu, ud, uw, dw) = (u.dot(u), u.dot(d), u.dot(w), d.dot(w));
    let denom = uu - ud * ud;
    // `s` along the segment, clamped to it; then the ray's closest approach to that point.
    let s = if uu < 1e-12 {
        0.0
    } else if denom.abs() < 1e-9 {
        (uw / uu).clamp(0.0, 1.0)
    } else {
        ((uw - ud * dw) / denom).clamp(0.0, 1.0)
    };
    let q = a + u * s;
    let t = (q - o).dot(d).max(0.0);
    ((o + d * t - q).length(), t)
}

/// The support whose column (tip or pillar) the ray passes through first: its contact in world
/// space and the distance along the ray. Columns are thin, so a little slack is added.
pub fn pick_support(o: &Object, ray_o: Vec3, ray_d: Vec3) -> Option<(Vec3, f32)> {
    const SLACK_MM: f32 = 0.35;
    let s = &o.supports()?.structure;
    let mut best: Option<(Vec3, f32)> = None;
    for tip in &s.tips {
        let tip_r = tip.pillar_radius_mm.max(tip.radius_mm);
        // A column several arms share picks one of them.
        let pillar = s.pillar_under(tip);
        let segments = [
            Some((tip.contact, tip.base, tip_r)),
            pillar.map(|p| (p.top, p.base, p.radius_mm)),
        ];
        for (a, b, r) in segments.into_iter().flatten() {
            let (dist, t) = ray_to_segment(ray_o, ray_d, a, b);
            if dist <= r + SLACK_MM && best.is_none_or(|(_, bt)| t < bt) {
                best = Some((tip.contact, t));
            }
        }
    }
    best
}

/// A click at world `point` on `o`'s surface with the support tool.
pub fn support_click(o: &Object, point: Vec3) -> SupportClick {
    if let Some(info) = support_info(o, point) {
        return SupportClick::Select(info.tip.contact);
    }
    let inv = o.transform().inverse();
    let mut edits: SupportEdits = o.support_edits().clone();
    // Hand-supporting an object that has no generated supports means "only mine"; Generate
    // turns the automatic ones back on.
    if !o.supports_on() {
        edits.manual_only = true;
    }
    edits.added.push(ManualSupport {
        pos: inv.transform_point3(point),
        ..Default::default()
    });
    SupportClick::Add(Command::SetSupportEdits(o.id(), edits))
}

/// Drop the per-support settings recorded for the generated support at world `contact`.
fn forget_overrides(o: &Object, edits: &mut SupportEdits, contact: Vec3) {
    let t = o.transform();
    let far = |local: Vec3| (t.transform_point3(local) - contact).length() > NEAR_MM;
    edits.overrides.retain(|(p, _)| far(*p));
    edits.depth_overrides.retain(|(p, _)| far(*p));
}

/// Remove the support whose contact is at world `at`. One the user placed is deleted; a
/// generated one is marked removed, by its contact in the object's frame: the one identity that
/// survives a regeneration.
pub fn remove_support(o: &Object, at: Vec3) -> Option<Command> {
    let info = support_info(o, at)?;
    let mut edits = o.support_edits().clone();
    match info.manual {
        Some(i) => {
            edits.added.remove(i);
        }
        None => {
            forget_overrides(o, &mut edits, info.tip.contact);
            edits
                .removed
                .push(o.transform().inverse().transform_point3(info.tip.contact));
        }
    }
    Some(Command::SetSupportEdits(o.id(), edits))
}

/// A change to one support's own settings. The outer `None` leaves a setting as it is; the inner
/// `None` puts it back to following the object's settings.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Tune {
    pub strength: Option<Option<SupportStrength>>,
    pub depth_mm: Option<Option<f32>>,
}

/// Apply `tune` to the support whose contact is at world `at`.
pub fn tune_support(o: &Object, at: Vec3, tune: Tune) -> Option<Command> {
    let info = support_info(o, at)?;
    let strength = tune.strength.unwrap_or(info.strength);
    let depth = tune
        .depth_mm
        .unwrap_or(info.depth_mm)
        .map(|d| d.clamp(0.05, 1.0));
    let mut edits = o.support_edits().clone();
    match info.manual {
        Some(i) => {
            edits.added[i].strength = strength;
            if tune.strength.is_some() {
                edits.added[i].contact_radius_mm = None;
            }
            edits.added[i].depth_mm = depth;
        }
        None => {
            forget_overrides(o, &mut edits, info.tip.contact);
            let anchor = o.transform().inverse().transform_point3(info.tip.contact);
            edits.overrides.extend(strength.map(|s| (anchor, s)));
            edits.depth_overrides.extend(depth.map(|d| (anchor, d)));
        }
    }
    Some(Command::SetSupportEdits(o.id(), edits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::Primitive;
    use oni_scene::{Editor, ObjectId, Placement};

    fn ball() -> (Editor, ObjectId) {
        let mut e = Editor::new();
        e.set_auto_check(false);
        let p = Placement {
            pos_mm: [40.0, 40.0, 0.0],
            rot_deg: [0.0, 0.0, 30.0],
            ..Placement::default()
        };
        let id = e
            .add_mesh("ball", Primitive::Sphere.build(20.0), p)
            .unwrap();
        (e, id)
    }

    /// The world point on the ball's surface in direction `dir` from its center, and the normal.
    fn on_surface(e: &Editor, id: ObjectId, dir: Vec3) -> (Vec3, Vec3) {
        let bb = e
            .scene()
            .get(id)
            .unwrap()
            .positioned()
            .world_aabb()
            .unwrap();
        let n = dir.normalize();
        (bb.center() + n * 10.0, n)
    }

    #[test]
    fn the_drain_tool_drills_inward_and_removes_on_a_second_click() {
        let (mut e, id) = ball();
        let (p, n) = on_surface(&e, id, Vec3::new(1.0, 0.0, 0.2));
        e.apply(drain_click(e.scene().get(id).unwrap(), p, n, 2.0))
            .unwrap();
        let o = e.scene().get(id).unwrap();
        let hole = o.world_drain_holes()[0];
        assert!((hole.radius_mm - 1.0).abs() < 1e-6);
        // The channel starts at the click and runs into the model, against the normal.
        assert!(((hole.b - hole.a).normalize() + n).length() < 1e-3);
        assert!((hole.a - (p + n * 0.5)).length() < 1e-3);

        // A click on the same spot removes it; one elsewhere would add a second.
        e.apply(drain_click(
            e.scene().get(id).unwrap(),
            p + Vec3::Z * 0.3,
            n,
            2.0,
        ))
        .unwrap();
        assert!(e.scene().get(id).unwrap().drain_holes().is_empty());
    }

    #[test]
    fn the_blocking_tool_adds_overlapping_areas_and_removes_by_the_middle() {
        let (mut e, id) = ball();
        let mut p = e.scene().get(id).unwrap().placement();
        p.scale_pct = [200.0; 3];
        e.apply(Command::SetPlacement(id, p)).unwrap();
        let bb = |e: &Editor| {
            let o = e.scene().get(id).unwrap();
            o.positioned().world_aabb().unwrap()
        };
        let at = |e: &Editor, x: f32| {
            let n = Vec3::new(x, 0.0, -1.0).normalize();
            (bb(e).center() + n * 20.0, n)
        };
        let mut click = |x: f32| {
            let (p, n) = at(&e, x);
            let cmd = block_click(e.scene().get(id).unwrap(), p, n, 6.0);
            e.apply(cmd).unwrap();
            e.scene().get(id).unwrap().blocked_areas().to_vec()
        };
        let one = click(0.0);
        assert_eq!(one.len(), 1);
        // Six millimeters as it prints, whatever the scale.
        assert!((one[0].radius_mm - 1.5).abs() < 1e-3);
        assert!(one[0].out.distance(Vec3::NEG_Z) < 1e-3);
        assert_eq!(click(0.1).len(), 2, "2 mm on is still in the first");
        let left = click(0.0);
        assert_eq!(left.len(), 1);
        assert_ne!(left[0], one[0]);
    }

    fn add(e: &mut Editor, id: ObjectId, p: Vec3) {
        match support_click(e.scene().get(id).unwrap(), p) {
            SupportClick::Add(cmd) => e.apply(cmd).unwrap(),
            SupportClick::Select(_) => panic!("expected an add"),
        };
        e.run_to_completion();
    }

    fn tips(e: &Editor, id: ObjectId) -> Vec<SupportTip> {
        let o = e.scene().get(id).unwrap();
        o.supports().unwrap().structure.tips.clone()
    }

    #[test]
    fn the_support_tool_adds_selects_removes_and_suppresses() {
        let (mut e, id) = ball();
        // Bare object: the first manual support means "only mine".
        let (p, _) = on_surface(&e, id, Vec3::new(0.3, 0.0, -1.0));
        add(&mut e, id, p);
        let o = e.scene().get(id).unwrap();
        assert!(o.support_edits().manual_only);
        assert_eq!(tips(&e, id).len(), 1, "just the one placed by hand");

        // Clicking it again selects it, and removing it deletes the hand-placed point.
        let tip = tips(&e, id)[0].contact;
        assert!(matches!(support_click(o, tip), SupportClick::Select(at) if at == tip));
        assert_eq!(support_info(o, tip).unwrap().manual, Some(0));
        e.apply(remove_support(o, tip).unwrap()).unwrap();
        assert!(e.scene().get(id).unwrap().support_edits().added.is_empty());

        // With generated supports, removing one suppresses it across regenerations.
        let mut edits = e.scene().get(id).unwrap().support_edits().clone();
        edits.manual_only = false;
        e.apply(Command::SetSupportEdits(id, edits)).unwrap();
        e.run_to_completion();
        let before = tips(&e, id);
        assert!(before.len() > 3);
        let o = e.scene().get(id).unwrap();
        e.apply(remove_support(o, before[0].contact).unwrap())
            .unwrap();
        e.run_to_completion();
        let after = tips(&e, id);
        assert_eq!(after.len(), before.len() - 1);
        assert!(after
            .iter()
            .all(|t| (t.contact - before[0].contact).length() > 0.3));
    }

    /// Strength and tip depth set on one support change that support and no other, survive a
    /// regeneration, and go back to the object's settings when reset.
    #[test]
    fn one_support_can_be_made_heavier_and_deeper() {
        let (mut e, id) = ball();
        e.apply(Command::GenerateSupports(id)).unwrap();
        e.run_to_completion();
        let before = tips(&e, id);
        let at = before[1].contact;
        let o = e.scene().get(id).unwrap();
        assert_eq!(support_info(o, at).unwrap().strength, None);

        let heavy = Tune {
            strength: Some(Some(SupportStrength::Heavy)),
            depth_mm: Some(Some(0.42)),
        };
        e.apply(tune_support(o, at, heavy).unwrap()).unwrap();
        e.run_to_completion();
        let o = e.scene().get(id).unwrap();
        let info = support_info(o, at).unwrap();
        assert_eq!(info.manual, None);
        assert_eq!(info.strength, Some(SupportStrength::Heavy));
        assert_eq!(info.depth_mm, Some(0.42));
        assert!((info.tip.depth_mm - 0.42).abs() < 1e-6);
        assert!((info.tip.radius_mm - SupportStrength::Heavy.radii().1).abs() < 1e-6);
        // Every other support is as it was.
        let after = tips(&e, id);
        assert_eq!(after.len(), before.len());
        let same = after
            .iter()
            .filter(|t| {
                before
                    .iter()
                    .any(|b| b.contact == t.contact && b.radius_mm == t.radius_mm)
            })
            .count();
        assert_eq!(same, before.len() - 1);

        // Setting it twice does not pile up markers; resetting removes them.
        let again = tune_support(o, at, heavy).unwrap();
        let _ = e.apply(again);
        let o = e.scene().get(id).unwrap();
        assert_eq!(o.support_edits().overrides.len(), 1);
        let reset = Tune {
            strength: Some(None),
            depth_mm: Some(None),
        };
        e.apply(tune_support(o, at, reset).unwrap()).unwrap();
        e.run_to_completion();
        let o = e.scene().get(id).unwrap();
        assert!(o.support_edits().overrides.is_empty());
        assert!(o.support_edits().depth_overrides.is_empty());
        assert_eq!(
            support_info(o, at).unwrap().tip.radius_mm,
            before[1].radius_mm
        );
    }

    /// A ray through a pillar picks that support, nearest first; a ray past them picks none.
    #[test]
    fn a_ray_through_a_column_picks_its_support() {
        let (mut e, id) = ball();
        e.apply(Command::GenerateSupports(id)).unwrap();
        e.run_to_completion();
        let o = e.scene().get(id).unwrap();
        let s = &o.supports().unwrap().structure;
        let pillar = s.pillars.iter().find(|p| p.on_plate).unwrap();
        let tip = s.tips.iter().find(|t| t.base == pillar.top).unwrap();
        // Look up the pillar's own axis from under the plate, a little off center: no other
        // column is on that line.
        let from = pillar.base + Vec3::new(0.2, 0.0, -10.0);
        let (contact, t) = pick_support(o, from, Vec3::Z).unwrap();
        assert_eq!(contact, tip.contact);
        assert!((t - 10.0).abs() < 1.0, "met at its foot, t = {t}");
        // From the side, whatever is picked is a column the ray really passes.
        let side = (pillar.base + pillar.top) * 0.5 + Vec3::new(-60.0, 0.2, 0.0);
        let (contact, t) = pick_support(o, side, Vec3::X).unwrap();
        assert!(t > 0.0 && t <= 60.5);
        assert!(s.tips.iter().any(|t| t.contact == contact));
        let from = side;
        // High above everything: nothing.
        assert!(pick_support(o, from + Vec3::Z * 500.0, Vec3::X).is_none());
    }
}
