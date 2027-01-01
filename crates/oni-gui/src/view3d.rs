// SPDX-License-Identifier: AGPL-3.0-or-later
//! The 3D view: draws the scene and turns pointer input into camera moves and selection.
//!
//! Mouse, as in the slicers people come from: **left-drag orbits**, **right- or middle-drag
//! pans**, **scroll zooms**, **click selects**, **double-click centers the view on a point**.
//! Orbit turns about the point of the model under the cursor when the drag starts (falling back
//! to the selection, then to the look-at point), and zoom closes in on the point under the cursor.

use crate::app::{Act, App, Stage};
use crate::camera::{Projection, ViewPreset};
use crate::gizmo::Gizmo;
use crate::pick::pick;
use crate::theme;
use crate::tools::{SidePick, Tool};
use glam::{Vec2, Vec3};
use oni_scene::Command;

/// Radians of orbit per pixel dragged.
const ORBIT_SPEED: f32 = 0.0075;
/// Zoom per scroll unit: the exponent's scale.
const ZOOM_SPEED: f32 = 0.0015;

/// Normalised device coordinates (Y up) of a screen position inside `rect`.
fn ndc(rect: egui::Rect, pos: egui::Pos2) -> Vec2 {
    Vec2::new(
        (pos.x - rect.left()) / rect.width() * 2.0 - 1.0,
        1.0 - (pos.y - rect.top()) / rect.height() * 2.0,
    )
}

pub fn show(app: &mut App, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
    let size = ui.available_size();
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    if rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }
    let aspect = rect.width() / rect.height();
    app.view_aspect = aspect;
    let pointer = response.hover_pos().or(response.interact_pointer_pos());
    // The surface point under the pointer, if any, and the fallback at the look-at depth.
    let under = |app: &App, pos: egui::Pos2| -> (Option<crate::pick::Hit>, Vec3) {
        let n = ndc(rect, pos);
        let (o, d) = app.cam.ray(aspect, n);
        // The simulator shows the scene turned over: nothing in it can be pointed at.
        let hit = if app.sim.is_some() {
            None
        } else {
            pick(app.editor.plate_objects(), o, d)
        };
        let point = hit
            .map(|h| h.point)
            .unwrap_or_else(|| app.cam.point_at_target_depth(aspect, n));
        (hit, point)
    };

    // --- Gizmo (Layout stage, on the selected, unlocked object) ---
    let to_px = |pos: egui::Pos2| Vec2::new(pos.x - rect.left(), pos.y - rect.top());
    let view_px = Vec2::new(rect.width(), rect.height());
    // Handles belong to the tools that use them: Move, Rotate and Scale.
    let gizmo = (app.stage == Stage::Layout
        && app.sim.is_none()
        && app.layout_tool.mode() == Some(app.gizmo_mode))
    .then(|| app.editor.selection())
    .flatten()
    .and_then(|id| app.editor.scene().get(id))
    .filter(|o| !o.locked())
    .map(|o| {
        (
            o.id(),
            o.placement(),
            o.scale_locked(),
            Gizmo::new(app.gizmo_mode, o.pivot(), &app.cam, rect.height()),
        )
    });
    let mut hot = app.gizmo_drag.map(|(_, d)| d.axis);
    if let (Some((id, placement, uniform, g)), None) = (&gizmo, app.gizmo_drag) {
        hot = pointer.and_then(|p| g.hit(&app.cam, to_px(p), view_px));
        if let (Some(axis), Some(p), true) = (
            hot,
            pointer,
            response.drag_started_by(egui::PointerButton::Primary),
        ) {
            let (o, d) = app.cam.ray(aspect, ndc(rect, p));
            if let Some(drag) = g.grab(axis, *placement, *uniform, o, d) {
                app.gizmo_drag = Some((*id, drag));
                // The whole drag is one undo step.
                app.acts.push(Act::Begin);
            }
        }
    }
    if let Some((id, drag)) = app.gizmo_drag {
        if response.dragged_by(egui::PointerButton::Primary) {
            if let Some(p) = pointer {
                let (o, d) = app.cam.ray(aspect, ndc(rect, p));
                if let Some(placement) = drag.update(o, d) {
                    app.acts
                        .push(Act::Cmd(Command::SetPlacement(id, placement)));
                }
            }
        }
        if response.drag_stopped() || !ui.input(|i| i.pointer.primary_down()) {
            app.gizmo_drag = None;
            app.acts.push(Act::Commit);
        }
    }
    if hot.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    let orbiting = app.gizmo_drag.is_none();

    // --- Orbit ---
    let pivot_id = response.id.with("orbit-pivot");
    if orbiting && response.drag_started_by(egui::PointerButton::Primary) {
        app.grab_camera();
        let pivot = match pointer.map(|p| under(app, p)) {
            Some((Some(hit), _)) => hit.point,
            _ => app
                .editor
                .selection()
                .and_then(|id| app.bounds(Some(id)))
                .map(|(lo, hi)| (lo + hi) * 0.5)
                .unwrap_or(app.cam.target),
        };
        ui.data_mut(|d| d.insert_temp(pivot_id, pivot.to_array()));
    }
    if orbiting && response.dragged_by(egui::PointerButton::Primary) {
        let pivot = ui
            .data(|d| d.get_temp::<[f32; 3]>(pivot_id))
            .map(Vec3::from)
            .unwrap_or(app.cam.target);
        let d = response.drag_delta();
        // Dragging right turns the scene right (the eye goes left); dragging up looks from below
        // less, i.e. raises the eye.
        let up = if app.prefs.invert_orbit_y { -1.0 } else { 1.0 };
        app.cam
            .orbit(pivot, -d.x * ORBIT_SPEED, d.y * up * ORBIT_SPEED);
    }

    // --- Pan ---
    if response.dragged_by(egui::PointerButton::Secondary)
        || response.dragged_by(egui::PointerButton::Middle)
    {
        app.grab_camera();
        let d = response.drag_delta();
        app.cam.pan(Vec2::new(d.x, d.y), rect.height());
    }

    // --- Zoom ---
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            app.grab_camera();
            let anchor = pointer.map_or(app.cam.target, |p| under(app, p).1);
            let dir = if app.prefs.invert_zoom { 1.0 } else { -1.0 };
            app.cam.zoom(anchor, (dir * scroll * ZOOM_SPEED).exp());
        }
    }

    // --- Select / center ---
    if response.double_clicked() {
        if let Some((Some(hit), _)) = pointer.map(|p| under(app, p)) {
            let mut goal = app.cam;
            goal.target = hit.point;
            app.acts.push(Act::Select(Some(hit.object)));
            app.cam = goal; // centering is small; no need to animate it
        }
    } else if response.clicked() && app.sim.is_none() {
        let hit = pointer.and_then(|p| under(app, p).0);
        // With the support tool, a click on a column (tip or pillar) in front of the model
        // selects that support.
        let column = pointer
            .filter(|_| app.tool == Tool::Supports)
            .and_then(|p| {
                let o = app.editor.scene().get(app.editor.selection()?)?;
                let (ro, rd) = app.cam.ray(aspect, ndc(rect, p));
                crate::tools::pick_support(o, ro, rd)
            })
            .filter(|(_, t)| hit.is_none_or(|h| *t < h.t + 0.3));
        match hit {
            _ if column.is_some() => {
                app.acts
                    .push(Act::SelectSupport(column.map(|(contact, _)| contact)));
            }
            // Choosing the side to protect: the face that was clicked says which way it looks.
            Some(h) if app.side_pick == Some(SidePick::KeepClean) => app.acts.push(Act::Protect {
                object: h.object,
                normal: h.normal,
            }),
            Some(h) if app.side_pick == Some(SidePick::Down) => app.acts.push(Act::PlaceOnFace {
                object: h.object,
                point: h.point,
                normal: h.normal,
            }),
            // A Prepare tool owns clicks on the selected object; any other click still selects.
            Some(h) if app.tool != Tool::Select && app.editor.selection() == Some(h.object) => {
                app.acts.push(Act::ToolClick {
                    object: h.object,
                    point: h.point,
                    normal: h.normal,
                });
            }
            _ => app.acts.push(Act::Select(hit.map(|h| h.object))),
        }
    }
    if (app.tool != Tool::Select || app.side_pick.is_some()) && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }

    // --- Draw ---
    let ppp = ui.ctx().pixels_per_point();
    let (w, h) = (
        (rect.width() * ppp).round() as u32,
        (rect.height() * ppp).round() as u32,
    );
    app.refresh_cap();
    app.refresh_blocked_edges();
    app.refresh_thin();
    // The area a click would block, as a ring under the pointer.
    app.block_at = pointer
        .filter(|_| app.tool == Tool::Block && response.hovered() && app.sim.is_none())
        .and_then(|p| under(app, p).0)
        .filter(|h| app.editor.selection() == Some(h.object))
        .map(|h| (h.point, h.normal));
    let mut draw = crate::draw::frame(app, aspect);
    let from = draw.overlay_lines.len();
    crate::draw::blocked(app, &mut draw.overlay_lines);
    if let Some((_, _, _, g)) = &gizmo {
        g.lines(hot, &mut draw.overlay_lines);
    }
    if draw.overlay_lines.len() > from {
        // The handles are what you grab: draw each line three pixels wide, as the line itself
        // and a copy a pixel to either side along both screen axes.
        let (right, up) = app.cam.basis();
        let px = app.cam.mm_per_pixel(rect.height() * ppp);
        let thin: Vec<_> = draw.overlay_lines[from..].to_vec();
        for offset in [right * px, -right * px, up * px, -up * px] {
            draw.overlay_lines.extend(thin.iter().map(|v| {
                let mut v = *v;
                v.pos = (Vec3::from(v.pos) + offset).to_array();
                v
            }));
        }
    }
    if let (Some(renderer), Some(rs)) = (app.renderer.as_mut(), frame.wgpu_render_state()) {
        let mut egui_renderer = rs.renderer.write();
        let tex = renderer.render(&mut egui_renderer, w, h, &draw);
        drop(egui_renderer);
        if let Some(id) = tex {
            ui.painter().image(
                id,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        if app.prefs.show_frame_stats {
            frame_readout(ui, rect, &app.frame_stats, renderer.stats());
        }
    } else {
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "The 3D view needs a GPU (wgpu) and none was found.",
            egui::FontId::proportional(14.0),
            theme::MUTED,
        );
    }
    // Which side of the plate faces the front of the printer, in words.
    if app.sim.is_none() {
        let plate = app.plate();
        let front = Vec3::new(plate.x * 0.5, -7.0, 0.0);
        if let Some(n) = app.cam.project(aspect, front) {
            let at = egui::pos2(
                rect.left() + (n.x * 0.5 + 0.5) * rect.width(),
                rect.top() + (0.5 - n.y * 0.5) * rect.height(),
            );
            if rect.contains(at) {
                ui.painter_at(rect).text(
                    at,
                    egui::Align2::CENTER_CENTER,
                    "FRONT",
                    egui::FontId::proportional(10.5),
                    theme::MUTED.gamma_multiply(0.8),
                );
            }
        }
    }
    overlay(app, ui, rect);
    clip_slider(app, ui, rect);
    crate::sliced::card(app, ui, rect);
    resume_offer(app, ui, rect);
}

/// A small card in the corner of an empty plate offering the project last worked on. It asks
/// for nothing: it goes away on its own as soon as anything is put on the plate.
fn resume_offer(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect) {
    let Some(path) = app.resume_offer.clone() else {
        return;
    };
    if !app.editor.scene().is_empty() {
        app.resume_offer = None;
        return;
    }
    let name = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    egui::Area::new(egui::Id::new("resume-offer"))
        .fixed_pos(rect.left_bottom() + egui::vec2(12.0, -12.0))
        .pivot(egui::Align2::LEFT_BOTTOM)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Last time:").color(theme::MUTED));
                    if ui
                        .link(name)
                        .on_hover_text(format!("Open {}", path.display()))
                        .clicked()
                    {
                        app.acts.push(Act::OpenPath(path.clone()));
                    }
                    if ui
                        .small_button("×")
                        .on_hover_text("Dismiss. Turn this off for good in Preferences.")
                        .clicked()
                    {
                        app.resume_offer = None;
                    }
                });
            });
        });
}

/// A vertical slider on the right edge that cuts the view away from the top down, to look
/// inside: at hollow walls, drain holes, where supports meet the model.
pub(crate) fn clip_slider(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect) {
    let top = app.plate_height_mm;
    if app.sim.is_some() {
        return; // the simulator's own bar moves through the layers
    }
    if top <= 0.0 || rect.height() < 330.0 {
        if !app.is_following() {
            app.clip_mm = None;
        }
        return;
    }
    let layer_mm = app.editor.job().layer_height_um as f32 / 1000.0;
    egui::Area::new(egui::Id::new("clip-slider"))
        .fixed_pos(rect.right_top() + egui::vec2(-14.0, 136.0))
        .pivot(egui::Align2::RIGHT_TOP)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    let mut z = app.clip_mm.unwrap_or(top).min(top);
                    ui.spacing_mut().slider_width = (rect.height() - 310.0).clamp(100.0, 560.0);
                    let r = ui
                        .add(
                            egui::Slider::new(&mut z, 0.0..=top)
                                .vertical()
                                .step_by(layer_mm as f64)
                                .show_value(false),
                        )
                        .on_hover_text("Cut the view away from the top down to look inside");
                    if r.is_pointer_button_down_on() {
                        app.stop_following();
                    }
                    if r.changed() {
                        // At the very top nothing is cut: back to showing everything.
                        app.clip_mm = (z < top - layer_mm * 0.5).then_some(z);
                    }
                    // Numbered as the layer view and the file number them: 1 is the first.
                    let um = app.editor.job().layer_height_um;
                    let count = crate::layers::layer_count(top, um);
                    let layer = crate::layers::layer_at(app.clip_mm, um, count) + 1;
                    ui.label(egui::RichText::new(format!("{layer}")).small())
                        .on_hover_text(format!("Layer {layer} of {count}"));
                    // Always there, so the card keeps its size at the top layer.
                    if ui
                        .add_enabled(
                            app.clip_mm.is_some(),
                            egui::Button::new(egui::RichText::new("All").small())
                                .wrap_mode(egui::TextWrapMode::Extend),
                        )
                        .on_hover_text("Show the whole model again")
                        .clicked()
                    {
                        app.stop_following();
                        app.clip_mm = None;
                    }
                });
            });
        });
}

/// The view's own controls, in two places so neither crowds the model: the view cube alone in
/// the top-right corner, and one even row of controls floating at the bottom center.
pub(crate) fn overlay(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect) {
    if !app.view2d {
        view_cube(app, ui, rect);
    }
    toolbar(app, ui, rect);
    if app.sim.is_none() {
        plate_strip(app, ui, rect);
        if app.thin.on && !app.view2d {
            thin_card(app, ui, rect);
        }
    }
}

/// What the colors of the wall thickness view mean, and the limit they follow.
fn thin_card(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect) {
    egui::Area::new(egui::Id::new("thin-card"))
        .fixed_pos(rect.left_top() + egui::vec2(14.0, 64.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(theme::CARD)
                .stroke(egui::Stroke::new(1.0, theme::BORDER))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Walls thinner than").on_hover_text(
                            "Measured straight in from the surface to the other side, or to the \
                             hollow. Points and sharp edges are always thin.",
                        );
                        ui.add(
                            egui::DragValue::new(&mut app.thin.limit_mm)
                                .speed(0.02)
                                .range(0.1..=10.0)
                                .fixed_decimals(1)
                                .suffix(" mm"),
                        );
                    });
                    let width = ui.available_width().min(210.0);
                    let (bar, _) =
                        ui.allocate_exact_size(egui::vec2(width, 8.0), egui::Sense::hover());
                    let mut mesh = egui::Mesh::default();
                    for (x, color) in [
                        (bar.left(), theme::view::THIN[0]),
                        (bar.right(), theme::view::THIN[1]),
                    ] {
                        mesh.colored_vertex(egui::pos2(x, bar.top()), color);
                        mesh.colored_vertex(egui::pos2(x, bar.bottom()), color);
                    }
                    mesh.add_triangle(0, 1, 2);
                    mesh.add_triangle(1, 2, 3);
                    ui.painter().add(mesh);
                    let small = |t: String| egui::RichText::new(t).small().color(theme::MUTED);
                    ui.horizontal(|ui| {
                        ui.set_width(width);
                        ui.label(small("0".into()));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(small(format!("{:.1} mm", app.thin.limit_mm)));
                        });
                    });
                    if app.thin.busy() {
                        ui.label(small("Measuring…".into()));
                    }
                });
        });
}

/// The plate strip's area, so other cards can keep clear of it.
pub(crate) const PLATE_STRIP: &str = "plate-strip";

/// The build plates, top left: one numbered chip per plate, the current one lit, and a button
/// for another. A plate's chip says what is on it on hover, and removes it from its menu.
fn plate_strip(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect) {
    egui::Area::new(egui::Id::new(PLATE_STRIP))
        .fixed_pos(rect.left_top() + egui::vec2(14.0, 12.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(theme::CARD)
                .stroke(egui::Stroke::new(1.0, theme::BORDER))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(4))
                .shadow(egui::Shadow {
                    offset: [0, 4],
                    blur: 14,
                    spread: 0,
                    color: egui::Color32::from_black_alpha(90),
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new("Plate").color(theme::MUTED).size(13.0));
                        ui.add_space(2.0);
                        let scene = app.editor.scene();
                        let plates = scene.plates().to_vec();
                        let only = plates.len() == 1;
                        for (i, plate) in plates.iter().copied().enumerate() {
                            let n = i + 1;
                            let chosen = plate == app.editor.plate();
                            let objects = scene.on_plate(plate).count();
                            let job = app.editor.job_of(plate);
                            let resin = job
                                .resin
                                .as_ref()
                                .and_then(|r| app.bottles.iter().find(|b| b.id == *r))
                                .map_or("no resin".to_string(), |r| r.name.clone());
                            let text = egui::RichText::new(n.to_string()).size(13.5);
                            let button = egui::Button::new(if chosen {
                                text.color(theme::ON_ACCENT).strong()
                            } else {
                                text
                            })
                            .fill(if chosen {
                                theme::ACCENT
                            } else {
                                egui::Color32::TRANSPARENT
                            })
                            .min_size(egui::vec2(TOOL - 4.0, TOOL - 4.0));
                            let r = ui.add(button).on_hover_text(format!(
                                "Plate {n}: {} · {resin} · {} µm{}",
                                match objects {
                                    0 => "empty".to_string(),
                                    1 => "1 object".to_string(),
                                    k => format!("{k} objects"),
                                },
                                job.layer_height_um,
                                if only {
                                    ""
                                } else {
                                    "\nRight-click to remove it"
                                }
                            ));
                            if r.clicked() {
                                app.acts.push(Act::SetPlate(plate));
                            }
                            if !only {
                                r.context_menu(|ui| {
                                    let what = match objects {
                                        0 => format!("Remove plate {n}"),
                                        k => format!(
                                            "Remove plate {n} and its {k} object{}",
                                            if k == 1 { "" } else { "s" }
                                        ),
                                    };
                                    if ui.button(what).clicked() {
                                        app.acts.push(Act::RemovePlate(plate));
                                        ui.close();
                                    }
                                });
                            }
                        }
                        let add = egui::RichText::new(theme::icon::ADD).size(15.0);
                        if ui
                            .add(
                                egui::Button::new(add)
                                    .fill(egui::Color32::TRANSPARENT)
                                    .min_size(egui::vec2(TOOL - 4.0, TOOL - 4.0)),
                            )
                            .on_hover_text(
                                "Add a plate. It starts with this plate's resin and layer \
                                 height, and is sliced to a file of its own.",
                            )
                            .clicked()
                        {
                            app.acts.push(Act::AddPlate);
                        }
                    });
                });
        });
}

/// Side of the view cube's square, points.
const CUBE: f32 = 104.0;

/// The cube, with nothing around it: it reads as an object in the corner, not a panel.
fn view_cube(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect) {
    egui::Area::new(egui::Id::new("view-cube"))
        .fixed_pos(rect.right_top() + egui::vec2(-14.0, 12.0))
        .pivot(egui::Align2::RIGHT_TOP)
        .show(ui.ctx(), |ui| {
            match crate::viewcube::show(ui, &app.cam, CUBE) {
                Some(crate::viewcube::Used::LookFrom(dir)) => {
                    app.acts.push(Act::ViewFrom(dir));
                }
                Some(crate::viewcube::Used::Turn(d)) => {
                    app.grab_camera();
                    let up = if app.prefs.invert_orbit_y { -1.0 } else { 1.0 };
                    let pivot = app.cam.target;
                    // The cube is small: a drag across it is about half a turn.
                    app.cam.orbit(
                        pivot,
                        -d.x * ORBIT_SPEED * 4.0,
                        d.y * up * ORBIT_SPEED * 4.0,
                    );
                }
                None => {}
            }
        });
}

/// Id of the toolbar's area; the layer readout looks up where it is.
pub const TOOLBAR: &str = "view-toolbar";

/// Height of everything in the toolbar, so the row is even.
const TOOL: f32 = 30.0;

/// One pill at the bottom center: which view, then what to do with it. Every button is the
/// same size; the view switch is a segmented pair; thin dividers group the rest.
fn toolbar(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect) {
    egui::Area::new(egui::Id::new(TOOLBAR))
        .fixed_pos(rect.center_bottom() + egui::vec2(0.0, -14.0))
        .pivot(egui::Align2::CENTER_BOTTOM)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(theme::CARD)
                .stroke(egui::Stroke::new(1.0, theme::BORDER))
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(egui::Margin::same(5))
                .shadow(egui::Shadow {
                    offset: [0, 4],
                    blur: 14,
                    spread: 0,
                    color: egui::Color32::from_black_alpha(90),
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        // Which view: a segmented pair.
                        for (label, on, hint) in [
                            ("3D", false, "The model in 3D"),
                            (
                                "Layers",
                                true,
                                "One layer from above, as the printer exposes it. \
                                 Arrow up and down step through the layers.",
                            ),
                        ] {
                            let chosen = app.view2d == on;
                            let text = egui::RichText::new(label).size(13.5);
                            let button = egui::Button::new(if chosen {
                                text.color(theme::ON_ACCENT).strong()
                            } else {
                                text
                            })
                            .fill(if chosen {
                                theme::ACCENT
                            } else {
                                egui::Color32::TRANSPARENT
                            })
                            .min_size(egui::vec2(62.0, TOOL));
                            if ui.add(button).on_hover_text(hint).clicked() {
                                if !on {
                                    app.end_following();
                                }
                                app.view2d = on;
                            }
                        }
                        divider(ui);
                        if app.view2d {
                            if icon_button(
                                ui,
                                theme::icon::FRAME,
                                false,
                                "Fit the plate in view (double-click)",
                            ) {
                                app.layers.fit = true;
                                app.layers.fit_models = false;
                            }
                        } else {
                            if icon_button(ui, theme::icon::HOME, false, "The home view") {
                                app.acts.push(Act::View(ViewPreset::Home));
                            }
                            if icon_button(
                                ui,
                                theme::icon::FRAME,
                                false,
                                "Fit the selection, or everything, in view (F)",
                            ) {
                                app.acts.push(if app.editor.selection().is_some() {
                                    Act::FrameSelection
                                } else {
                                    Act::FrameAll
                                });
                            }
                            let perspective = app.cam.projection == Projection::Perspective;
                            if icon_button(
                                ui,
                                theme::icon::PERSPECTIVE,
                                perspective,
                                if perspective {
                                    "Perspective. Click for none: true proportions."
                                } else {
                                    "No perspective. Click for perspective."
                                },
                            ) {
                                app.cam.projection = if perspective {
                                    Projection::Orthographic
                                } else {
                                    Projection::Perspective
                                };
                            }
                            if icon_button(
                                ui,
                                theme::icon::THICKNESS,
                                app.thin.on,
                                "Wall thickness: color what is thin and may break",
                            ) {
                                app.thin.on = !app.thin.on;
                            }
                            let has_supports =
                                app.editor.plate_objects().any(|o| o.supports().is_some());
                            if has_supports {
                                let (icon, hint) = if app.show_supports {
                                    (
                                        theme::icon::EYE,
                                        "Supports shown. Click to hide them; they are still \
                                         exported.",
                                    )
                                } else {
                                    (
                                        theme::icon::EYE_SLASH,
                                        "Supports hidden. Click to show them.",
                                    )
                                };
                                if icon_button(ui, icon, !app.show_supports, hint) {
                                    app.show_supports = !app.show_supports;
                                }
                            }
                        }
                        divider(ui);
                        focus_button(app, ui);
                    });
                });
        });
}

/// A thin vertical line between groups of the toolbar.
fn divider(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(9.0, TOOL), egui::Sense::hover());
    ui.painter().vline(
        r.center().x,
        (r.top() + 6.0)..=(r.bottom() - 6.0),
        egui::Stroke::new(1.0, theme::BORDER),
    );
}

/// Focus mode on and off: the view alone, or the view with its panels.
fn focus_button(app: &mut App, ui: &mut egui::Ui) {
    let (icon, hint) = if app.focus {
        (theme::icon::CORNERS_IN, "Bring the panels back (Tab)")
    } else {
        (
            theme::icon::CORNERS_OUT,
            "Focus: hide the panels and bars and leave only the view (Tab)",
        )
    };
    if icon_button(ui, icon, app.focus, hint) {
        app.acts.push(Act::Focus(!app.focus));
    }
}

/// A small square button that is only an icon; what it does is in its hover text.
fn icon_button(ui: &mut egui::Ui, icon: &str, on: bool, hint: &str) -> bool {
    let text = egui::RichText::new(icon).size(17.0);
    ui.add(
        egui::Button::new(if on { text.color(theme::ACCENT) } else { text })
            .fill(if on {
                theme::ACCENT.gamma_multiply(0.18)
            } else {
                egui::Color32::TRANSPARENT
            })
            .min_size(egui::vec2(TOOL, TOOL)),
    )
    .on_hover_text(hint)
    .clicked()
}

/// Frames remembered for the readout: two seconds at 60 fps.
const FRAMES_KEPT: usize = 120;

/// Frame times for the readout (see `Prefs::show_frame_stats`).
#[derive(Default)]
pub struct FrameStats {
    /// Per frame: time since the previous frame ended, and time the app spent in it (ms).
    frames: std::collections::VecDeque<(f32, f32)>,
    last_end: Option<std::time::Instant>,
}

impl FrameStats {
    /// Record a frame that began at `started` and ends now.
    pub fn end(&mut self, started: std::time::Instant) {
        let now = std::time::Instant::now();
        let ui_ms = (now - started).as_secs_f32() * 1000.0;
        let interval = self
            .last_end
            .map_or(ui_ms, |t| (now - t).as_secs_f32() * 1000.0);
        self.last_end = Some(now);
        // A pause between bursts of activity is not a slow frame: the view only redraws when
        // something changes. Leave such gaps out of the interval figures.
        if interval > 500.0 {
            self.frames.clear();
            return;
        }
        if self.frames.len() == FRAMES_KEPT {
            self.frames.pop_front();
        }
        self.frames.push_back((interval, ui_ms));
    }

    /// Mean and worst of (interval, app time) over the remembered frames.
    fn summary(&self) -> Option<((f32, f32), (f32, f32))> {
        if self.frames.is_empty() {
            return None;
        }
        let n = self.frames.len() as f32;
        let (mut sum, mut worst) = ((0.0, 0.0), (0.0f32, 0.0f32));
        for &(i, u) in &self.frames {
            sum = (sum.0 + i, sum.1 + u);
            worst = (worst.0.max(i), worst.1.max(u));
        }
        Some(((sum.0 / n, sum.1 / n), worst))
    }
}

/// The frame-time readout, in the view's bottom-left corner.
fn frame_readout(
    ui: &egui::Ui,
    rect: egui::Rect,
    stats: &FrameStats,
    r: crate::render::RenderStats,
) {
    let mut text = match stats.summary() {
        Some(((interval, app), (worst_interval, worst_app))) => format!(
            "frame {interval:5.1} ms ({:3.0} fps)  worst {worst_interval:5.1}\n\
             app   {app:5.1} ms  worst {worst_app:5.1}\n",
            1000.0 / interval.max(0.001),
        ),
        None => "frame  idle\n".to_string(),
    };
    text.push_str(&format!(
        "3D    {:5.1} ms CPU\n{:.2} M triangles  {:.0} MB on the GPU",
        r.cpu_ms,
        r.triangles as f64 / 1e6,
        r.gpu_bytes as f64 / 1e6,
    ));
    if r.preparing > 0 {
        text.push_str(&format!("\npreparing {}", r.preparing));
    }
    let painter = ui.painter_at(rect);
    let font = egui::FontId::monospace(11.0);
    let galley = painter.layout_no_wrap(text, font, theme::TEXT);
    let at = egui::pos2(rect.left() + 10.0, rect.bottom() - 10.0 - galley.size().y);
    painter.rect_filled(
        egui::Rect::from_min_size(at, galley.size()).expand(6.0),
        4.0,
        egui::Color32::from_black_alpha(150),
    );
    painter.galley(at, galley, theme::TEXT);
}
