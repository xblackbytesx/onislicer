// SPDX-License-Identifier: AGPL-3.0-or-later
//! The 3D view: draws the scene and turns pointer input into camera moves and selection.
//!
//! Mouse, as in the slicers people come from: **left-drag orbits**, **right- or middle-drag
//! pans**, **scroll zooms**, **click selects**, **double-click centres the view on a point**.
//! Orbit turns about the point of the model under the cursor when the drag starts (falling back
//! to the selection, then to the look-at point), and zoom closes in on the point under the cursor.

use crate::app::{Act, App};
use crate::camera::{Projection, ViewPreset};
use crate::pick::pick;
use crate::theme;
use glam::{Vec2, Vec3};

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
        let hit = pick(app.editor.scene(), o, d);
        let point = hit
            .map(|h| h.point)
            .unwrap_or_else(|| app.cam.point_at_target_depth(aspect, n));
        (hit, point)
    };

    // --- Orbit ---
    let pivot_id = response.id.with("orbit-pivot");
    if response.drag_started_by(egui::PointerButton::Primary) {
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
    if response.dragged_by(egui::PointerButton::Primary) {
        let pivot = ui
            .data(|d| d.get_temp::<[f32; 3]>(pivot_id))
            .map(Vec3::from)
            .unwrap_or(app.cam.target);
        let d = response.drag_delta();
        // Dragging right turns the scene right (the eye goes left); dragging up looks from below
        // less, i.e. raises the eye.
        app.cam.orbit(pivot, -d.x * ORBIT_SPEED, d.y * ORBIT_SPEED);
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
            app.cam.zoom(anchor, (-scroll * ZOOM_SPEED).exp());
        }
    }

    // --- Select / centre ---
    if response.double_clicked() {
        if let Some((Some(hit), _)) = pointer.map(|p| under(app, p)) {
            let mut goal = app.cam;
            goal.target = hit.point;
            app.acts.push(Act::Select(Some(hit.object)));
            app.cam = goal; // centring is small; no need to animate it
        }
    } else if response.clicked() {
        let hit = pointer.and_then(|p| under(app, p).0);
        app.acts.push(Act::Select(hit.map(|h| h.object)));
    }

    // --- Draw ---
    let ppp = ui.ctx().pixels_per_point();
    let (w, h) = (
        (rect.width() * ppp).round() as u32,
        (rect.height() * ppp).round() as u32,
    );
    let draw = crate::draw::frame(app, aspect);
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
    } else {
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "The 3D view needs a GPU (wgpu) and none was found.",
            egui::FontId::proportional(14.0),
            theme::MUTED,
        );
    }
    overlay(app, ui, rect);
}

/// View controls, floating in the top-right corner of the 3D view.
fn overlay(app: &mut App, ui: &mut egui::Ui, rect: egui::Rect) {
    egui::Area::new(egui::Id::new("view-overlay"))
        .fixed_pos(rect.right_top() + egui::vec2(-12.0, 12.0))
        .pivot(egui::Align2::RIGHT_TOP)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (label, preset) in [
                        ("Home", ViewPreset::Home),
                        ("Front", ViewPreset::Front),
                        ("Right", ViewPreset::Right),
                        ("Top", ViewPreset::Top),
                    ] {
                        if ui.small_button(label).clicked() {
                            app.acts.push(Act::View(preset));
                        }
                    }
                    ui.separator();
                    if ui
                        .small_button(theme::icon::FRAME)
                        .on_hover_text("Fit the selection, or everything, in view (F)")
                        .clicked()
                    {
                        app.acts.push(if app.editor.selection().is_some() {
                            Act::FrameSelection
                        } else {
                            Act::FrameAll
                        });
                    }
                    let ortho = app.cam.projection == Projection::Orthographic;
                    if ui
                        .selectable_label(ortho, "Ortho")
                        .on_hover_text("Orthographic projection: no perspective, true proportions")
                        .clicked()
                    {
                        app.cam.projection = if ortho {
                            Projection::Perspective
                        } else {
                            Projection::Orthographic
                        };
                    }
                    let has_supports = app
                        .editor
                        .scene()
                        .objects()
                        .iter()
                        .any(|o| o.supports().is_some());
                    if has_supports {
                        let icon = if app.show_supports {
                            theme::icon::EYE
                        } else {
                            theme::icon::EYE_SLASH
                        };
                        if ui
                            .small_button(format!("{icon} Supports"))
                            .on_hover_text(
                                "Show or hide supports in the view. They are always exported.",
                            )
                            .clicked()
                        {
                            app.show_supports = !app.show_supports;
                        }
                    }
                });
            });
        });
}
