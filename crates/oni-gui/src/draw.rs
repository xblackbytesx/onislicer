// SPDX-License-Identifier: AGPL-3.0-or-later
//! Turns the scene into a draw list for the renderer.

use crate::app::{App, IssueKind, Stage};
use crate::render::{Draw, Frame, Geometry, LineVertex, Shading};
use crate::theme::view;
use crate::tools::Tool;
use glam::{Mat4, Vec3};

/// Radius of an island marker (mm).
const MARKER_MM: f32 = 0.7;
/// Most markers drawn at once; a model with more than this has a problem a list shows better.
const MAX_MARKERS: usize = 400;

fn line(out: &mut Vec<LineVertex>, a: Vec3, b: Vec3, color: [f32; 3]) {
    out.push(LineVertex {
        pos: a.to_array(),
        color,
    });
    out.push(LineVertex {
        pos: b.to_array(),
        color,
    });
}

/// The twelve edges of a box.
fn wire_box(out: &mut Vec<LineVertex>, lo: Vec3, hi: Vec3, color: [f32; 3]) {
    let c = |i: usize| {
        Vec3::new(
            if i & 1 == 0 { lo.x } else { hi.x },
            if i & 2 == 0 { lo.y } else { hi.y },
            if i & 4 == 0 { lo.z } else { hi.z },
        )
    };
    for (a, b) in [
        (0, 1),
        (2, 3),
        (4, 5),
        (6, 7),
        (0, 2),
        (1, 3),
        (4, 6),
        (5, 7),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ] {
        line(out, c(a), c(b), color);
    }
}

/// The plate: a 10 mm grid with a brighter outline, the build volume above it, and a marker on
/// the side that faces the front of the printer.
fn plate(out: &mut Vec<LineVertex>, size: Vec3, volume: Option<bool>, near_ceiling: bool) {
    let step = 10.0;
    let mut x = 0.0;
    while x < size.x {
        line(
            out,
            Vec3::new(x, 0.0, 0.0),
            Vec3::new(x, size.y, 0.0),
            view::GRID,
        );
        x += step;
    }
    let mut y = 0.0;
    while y < size.y {
        line(
            out,
            Vec3::new(0.0, y, 0.0),
            Vec3::new(size.x, y, 0.0),
            view::GRID,
        );
        y += step;
    }
    let floor = Vec3::new(size.x, size.y, 0.0);
    for (a, b) in [
        (Vec3::ZERO, Vec3::new(floor.x, 0.0, 0.0)),
        (Vec3::new(floor.x, 0.0, 0.0), floor),
        (floor, Vec3::new(0.0, floor.y, 0.0)),
        (Vec3::new(0.0, floor.y, 0.0), Vec3::ZERO),
    ] {
        line(out, a, b, view::GRID_EDGE);
    }
    // The simulator shows the plate alone: the volume above it means nothing upside-down.
    let Some(over_height) = volume else { return };
    if !near_ceiling {
        return;
    }
    let volume = if over_height {
        view::VOLUME_OVER
    } else {
        view::VOLUME
    };
    for (cx, cy) in [(0.0, 0.0), (size.x, 0.0), (size.x, size.y), (0.0, size.y)] {
        line(
            out,
            Vec3::new(cx, cy, 0.0),
            Vec3::new(cx, cy, size.z),
            volume,
        );
    }
    let top = |x: f32, y: f32| Vec3::new(x, y, size.z);
    line(out, top(0.0, 0.0), top(size.x, 0.0), volume);
    line(out, top(size.x, 0.0), top(size.x, size.y), volume);
    line(out, top(size.x, size.y), top(0.0, size.y), volume);
    line(out, top(0.0, size.y), top(0.0, 0.0), volume);
}

/// Build this frame's draw list.
pub fn frame(app: &App, aspect: f32) -> Frame {
    let selection = app.editor.selection();
    let size = app.plate();
    let mut f = Frame {
        view_proj: app.cam.view_proj(aspect),
        light_dir: app.cam.eye_dir(),
        key_dir: {
            let (right, up) = app.cam.basis();
            (app.cam.eye_dir() + up * 0.7 - right * 0.45).normalize()
        },
        soft: app.prefs.soft_shading,
        thin_mm: app.thin.limit_mm,
        clip_z: (-1.0e6, app.clip_mm.unwrap_or(1.0e6)),
        background: view::BACKGROUND,
        ..Frame::default()
    };
    let simulating = app.sim.is_some();
    plate(
        &mut f.lines,
        size,
        (!simulating).then_some(app.plate_height_mm > size.z + 1e-3),
        // The build volume is drawn only once the plate comes near its ceiling: four lines to
        // the top of the window say nothing about a 40 mm part in a 220 mm printer.
        app.plate_height_mm > size.z * 0.75,
    );
    if let Some(sim) = &app.sim {
        // As the printer holds it: hanging from the plate, the newest layer at the surface of
        // the vat. One transform on the whole frame; the light turns with it so the shading
        // still comes from the eye.
        let hang = sim.hanging(size.y);
        f.view_proj *= hang;
        f.light_dir = hang.inverse().transform_vector3(f.light_dir);
        f.key_dir = hang.inverse().transform_vector3(f.key_dir);
        let (h, m) = (sim.height_mm(), 6.0);
        let corners = [
            Vec3::new(-m, -m, h),
            Vec3::new(size.x + m, -m, h),
            Vec3::new(size.x + m, size.y + m, h),
            Vec3::new(-m, size.y + m, h),
        ];
        for i in 0..4 {
            line(&mut f.lines, corners[i], corners[(i + 1) % 4], view::VAT);
        }
    }

    for o in app.editor.plate_objects() {
        if o.mesh().is_empty() {
            continue;
        }
        let selected = selection == Some(o.id());
        let clean = o.asset().health.is_clean();
        // Until it is measured, and in the simulator, the model as always.
        let thin = app.thin.of(o).filter(|p| !simulating && !p.is_empty());
        f.draws.push(Draw {
            owner: owner(o.id(), if thin.is_some() { 3 } else { 0 }),
            geometry: match thin {
                Some(pieces) => Geometry::Thin(pieces.clone()),
                None => Geometry::Mesh(o.mesh().clone()),
            },
            transform: o.transform(),
            color: match (clean, selected) {
                // Ivory is too close to the yellow of a wall near the limit.
                _ if thin.is_some() => view::MODEL,
                (true, false) => view::MODEL,
                (true, true) => view::MODEL_SELECTED,
                (false, false) => view::MODEL_BROKEN,
                (false, true) => view::MODEL_BROKEN_SELECTED,
            },
            // The rim around the selected object would read as a thin edge.
            shading: if selected && thin.is_none() {
                Shading::Selected
            } else {
                Shading::Lit
            },
        });
        if !clean {
            // Show where the mesh is broken: hole rims and non-manifold edges, through the model.
            let t = o.transform();
            let d = &o.asset().defects;
            for (segments, color) in [(&d.boundary, view::FRONT), (&d.non_manifold, view::TRAP)] {
                for s in segments {
                    line(
                        &mut f.overlay_lines,
                        t.transform_point3(s[0]),
                        t.transform_point3(s[1]),
                        color,
                    );
                }
            }
        }
        // The side auto-orient protects: an arrow out of the model, the way that side looks.
        // Shown with the Orient tool, where it is set and used; elsewhere it is only clutter.
        let orienting =
            app.stage == Stage::Layout && app.layout_tool == crate::tools::LayoutTool::Orient;
        if let (true, false, true, Some(side)) =
            (selected, simulating, orienting, o.protected_side())
        {
            let t = o.transform();
            // A normal goes through the transform by its inverse transpose.
            let dir =
                (glam::Mat3::from_mat4(t).inverse().transpose() * side.dir).normalize_or_zero();
            let (center, reach) = (o.pivot(), o.size_mm().length() * 0.5);
            // From just outside the model, a short way further out: it points at the side
            // without running across the view.
            let len = (reach * 0.35).clamp(4.0, 10.0);
            let (from, to) = (center + dir * reach, center + dir * (reach + len));
            let side_a = dir.any_orthonormal_vector();
            let side_b = dir.cross(side_a);
            line(&mut f.overlay_lines, from, to, view::PROTECTED);
            for s in [side_a, -side_a, side_b, -side_b] {
                line(
                    &mut f.overlay_lines,
                    to,
                    to - dir * 4.0 + s * 2.0,
                    view::PROTECTED,
                );
            }
        }
        // Seen only through the cut: the inside wall of a hollowed model.
        if let (Some(shell), true) = (o.hollow_shell(), app.clip_mm.is_some()) {
            f.draws.push(Draw {
                owner: owner(o.id(), 1),
                geometry: Geometry::Mesh(shell.clone()),
                transform: o.transform(),
                color: view::SHELL,
                shading: Shading::Lit,
            });
        }
        // Drain holes: a ring at each mouth, visible through the model.
        // Editing aids have no place in the simulator.
        let holes = if simulating { &[][..] } else { o.drain_holes() };
        let cut = app.clip_mm.unwrap_or(f32::MAX);
        for h in holes {
            let t = o.transform();
            // Above the cut there is no model for the hole to be in.
            if t.transform_point3(h.point).z > cut {
                continue;
            }
            let center = t.transform_point3(h.point);
            let axis = t.transform_vector3(h.dir).normalize_or_zero();
            let side = axis.any_orthonormal_vector();
            let up = axis.cross(side);
            let n = 20;
            for i in 0..n {
                let at = |k: usize| {
                    let a = k as f32 / n as f32 * std::f32::consts::TAU;
                    center + (side * a.cos() + up * a.sin()) * h.radius_mm
                };
                line(&mut f.overlay_lines, at(i), at(i + 1), view::DRAIN);
            }
            line(
                &mut f.overlay_lines,
                center,
                center + axis * h.radius_mm * 2.0,
                view::DRAIN,
            );
        }
        // Areas kept free of supports: the spot that removes each. Their edge is in `blocked`.
        if selected && !simulating && app.tool == Tool::Block {
            for (area, _) in app.blocked_edges() {
                let center = o.transform().transform_point3(area.pos);
                if center.z <= cut {
                    f.draws.push(Draw {
                        owner: 0,
                        geometry: Geometry::Mesh(app.marker.clone()),
                        transform: Mat4::from_translation(center)
                            * Mat4::from_scale(Vec3::splat(0.8)),
                        color: view::BLOCKED,
                        shading: Shading::Marker,
                    });
                }
            }
        }
        // While editing supports, every tip is a clickable marker.
        if selected && app.tool == Tool::Supports && !simulating {
            let chosen = app.selected_support().map(|(_, info)| info.tip.contact);
            if let Some(b) = o.supports() {
                let cut = app.clip_mm.unwrap_or(f32::MAX);
                for tip in b
                    .structure
                    .tips
                    .iter()
                    .filter(|t| t.contact.z <= cut)
                    .take(MAX_MARKERS * 4)
                {
                    let is_chosen = chosen == Some(tip.contact);
                    f.draws.push(Draw {
                        owner: 0,
                        geometry: Geometry::Mesh(app.marker.clone()),
                        transform: Mat4::from_translation(tip.contact)
                            * Mat4::from_scale(Vec3::splat(if is_chosen { 1.4 } else { 0.8 })),
                        color: if is_chosen {
                            view::TIP_SELECTED
                        } else {
                            view::TIP
                        },
                        shading: Shading::Marker,
                    });
                    if is_chosen {
                        // The whole column, seen through the model, so it is clear which one.
                        line(
                            &mut f.overlay_lines,
                            tip.contact,
                            tip.base,
                            view::TIP_SELECTED,
                        );
                        if let Some(p) = b.structure.pillar_under(tip) {
                            line(&mut f.overlay_lines, tip.base, p.base, view::TIP_SELECTED);
                        }
                    }
                }
            }
        }
        if app.show_supports {
            if let Some((structure, at)) = o.supports_drawn() {
                f.draws.push(Draw {
                    owner: owner(o.id(), 2),
                    geometry: Geometry::Supports(structure.clone()),
                    transform: at,
                    color: view::SUPPORT,
                    shading: Shading::Lit,
                });
            }
        }
    }

    // The cross-section at the cut: what is cured on the layer the cut exposes.
    if let Some(cap) = app.cap.as_ref().filter(|m| !m.triangles.is_empty()) {
        f.draws.push(Draw {
            owner: CUT_OWNER,
            geometry: Geometry::Mesh(cap.clone()),
            transform: Mat4::IDENTITY,
            color: view::CUT,
            // Flat and bright, and not itself cut away: it sits exactly at the cut.
            shading: Shading::Marker,
        });
    }
    let shown = if simulating { 0 } else { MAX_MARKERS };
    let cut = app.clip_mm.unwrap_or(f32::MAX);
    for (i, issue) in app.issues().iter().enumerate().take(shown) {
        let focused = app.focused_issue == Some(i);
        // A marker above the cut would float over the cross-section.
        if issue.pos.z > cut {
            continue;
        }
        match issue.kind {
            // Points the supports could not reach matter while working on supports; anywhere
            // else dozens of them only hide the model.
            IssueKind::Unreached | IssueKind::Overloaded
                if !(focused || app.stage == Stage::Prepare) => {}
            IssueKind::Unreached | IssueKind::Overloaded => f.draws.push(Draw {
                owner: 0,
                geometry: Geometry::Mesh(app.marker.clone()),
                transform: Mat4::from_translation(issue.pos)
                    * Mat4::from_scale(Vec3::splat(1.3 * MARKER_MM)),
                color: if focused {
                    view::ISLAND_FOCUS
                } else {
                    view::UNREACHED
                },
                shading: Shading::Marker,
            }),
            IssueKind::Island { .. } => f.draws.push(Draw {
                owner: 0,
                geometry: Geometry::Mesh(app.marker.clone()),
                // The marker mesh is a sphere of diameter 1.
                transform: Mat4::from_translation(issue.pos)
                    * Mat4::from_scale(Vec3::splat(
                        2.0 * MARKER_MM * if focused { 1.6 } else { 1.0 },
                    )),
                color: if focused {
                    view::ISLAND_FOCUS
                } else {
                    view::ISLAND
                },
                shading: Shading::Marker,
            }),
            // A box per void on a model with several is a cage around it: only the one being
            // looked at is drawn, or all of them while the drain tool is open to deal with them.
            IssueKind::Trap { .. } | IssueKind::Cup { .. }
                if !(focused || app.tool == Tool::Drain) => {}
            IssueKind::Collision { .. } | IssueKind::WeakBase { .. } if !focused => {}
            IssueKind::Trap { .. }
            | IssueKind::Cup { .. }
            | IssueKind::Collision { .. }
            | IssueKind::WeakBase { .. } => {
                let color = match (issue.kind, focused) {
                    (_, true) => view::ISLAND_FOCUS,
                    (IssueKind::Trap { .. }, _) => view::TRAP,
                    _ => view::CUP,
                };
                if let Some((lo, hi)) = issue.bounds {
                    wire_box(&mut f.overlay_lines, lo, hi, color);
                }
            }
        }
    }
    f
}

/// The edges of the areas kept free of supports on the selected object, and of the one a click
/// would add. Seen through the model, like a drain hole.
pub fn blocked(app: &App, out: &mut Vec<LineVertex>) {
    let selected = app.editor.selection();
    let object = selected.and_then(|id| app.editor.scene().get(id));
    let Some(o) = object.filter(|_| app.sim.is_none()) else {
        return;
    };
    let cut = app.clip_mm.unwrap_or(f32::MAX);
    let t = o.transform();
    for s in app.blocked_edges().iter().flat_map(|(_, edge)| edge) {
        let [a, b] = s.map(|p| t.transform_point3(p));
        if a.z.max(b.z) <= cut {
            line(out, a, b, view::BLOCKED);
        }
    }
    if let Some((center, normal)) = app.block_at {
        let side = normal.any_orthonormal_vector() * app.block_diameter_mm * 0.5;
        let up = normal.cross(side);
        let n = 48;
        let at = |k: usize| {
            let a = k as f32 / n as f32 * std::f32::consts::TAU;
            center + side * a.cos() + up * a.sin()
        };
        for i in 0..n {
            line(out, at(i), at(i + 1), view::BLOCKED);
        }
    }
}

/// A [`Draw::owner`] for one of an object's parts: 0 the model, 1 its hollow shell, 2 its supports.
fn owner(id: oni_scene::ObjectId, part: u64) -> u64 {
    // Never 0 (no owner) and never `CUT_OWNER`.
    1 + id.0 * 4 + part
}

/// The cross-section at the cut, which is rebuilt as the slider moves.
const CUT_OWNER: u64 = u64::MAX;
