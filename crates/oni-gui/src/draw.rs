// SPDX-License-Identifier: AGPL-3.0-or-later
//! Turns the scene into a draw list for the renderer.

use crate::app::{App, IssueKind};
use crate::render::{Draw, Frame, Geometry, LineVertex, Shading};
use crate::theme::view;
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
fn plate(out: &mut Vec<LineVertex>, size: Vec3, over_height: bool) {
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
    // Front of the printer: a chevron just outside the near edge, pointing at the plate.
    let (mid, w) = (size.x * 0.5, (size.x * 0.06).clamp(4.0, 14.0));
    let tip = Vec3::new(mid, -3.0, 0.0);
    line(
        out,
        Vec3::new(mid - w, -3.0 - w * 0.6, 0.0),
        tip,
        view::FRONT,
    );
    line(
        out,
        tip,
        Vec3::new(mid + w, -3.0 - w * 0.6, 0.0),
        view::FRONT,
    );
}

/// Build this frame's draw list.
pub fn frame(app: &App, aspect: f32) -> Frame {
    let scene = app.editor.scene();
    let selection = app.editor.selection();
    let size = app.plate();
    let mut f = Frame {
        view_proj: app.cam.view_proj(aspect),
        light_dir: app.cam.eye_dir(),
        clip_z: (-1.0e6, 1.0e6),
        background: view::BACKGROUND,
        ..Frame::default()
    };
    plate(&mut f.lines, size, app.plate_height_mm > size.z + 1e-3);

    for o in scene.objects() {
        if o.mesh().is_empty() {
            continue;
        }
        let selected = selection == Some(o.id());
        let clean = o.asset().health.is_clean();
        f.draws.push(Draw {
            geometry: Geometry::Mesh(o.mesh().clone()),
            transform: o.transform(),
            color: match (clean, selected) {
                (true, false) => view::MODEL,
                (true, true) => view::MODEL_SELECTED,
                (false, false) => view::MODEL_BROKEN,
                (false, true) => view::MODEL_BROKEN_SELECTED,
            },
            shading: Shading::Lit,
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
        if app.show_supports {
            if let Some((structure, at)) = o.supports_drawn() {
                f.draws.push(Draw {
                    geometry: Geometry::Supports(structure.clone()),
                    transform: at,
                    color: view::SUPPORT,
                    shading: Shading::Lit,
                });
            }
        }
    }

    for (i, issue) in app.issues().iter().enumerate().take(MAX_MARKERS) {
        let focused = app.focused_issue == Some(i);
        match issue.kind {
            IssueKind::Island { .. } => f.draws.push(Draw {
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
            IssueKind::Trap { .. } | IssueKind::Cup { .. } => {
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
