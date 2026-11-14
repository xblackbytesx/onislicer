// SPDX-License-Identifier: AGPL-3.0-or-later
//! Everything around the 3D view: menu, job bar, stage tabs, tool panel, plate panel, status bar.
//!
//! Panels read the app and push [`Act`]s. None of them changes the document directly.

use crate::app::{Act, App, IssueKind, Stage};
use crate::theme::{self, form, icon, section};
use egui::RichText;
use oni_geo::Primitive;
use oni_scene::{Command, HollowState, ObjectId, Placement};

pub fn menu_bar(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::top("menubar").show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("OniSlicer").strong());
            ui.add_space(6.0);
            ui.menu_button("File", |ui| {
                let mut item = |ui: &mut egui::Ui, label: &str, keys: &str, act: Act| {
                    if ui
                        .add(egui::Button::new(label).shortcut_text(keys))
                        .clicked()
                    {
                        app.acts.push(act);
                        ui.close();
                    }
                };
                item(ui, "New project", "Ctrl+N", Act::New);
                item(ui, "Open project…", "Ctrl+O", Act::Open);
                item(ui, "Save project", "Ctrl+S", Act::Save);
                item(ui, "Save project as…", "Ctrl+Shift+S", Act::SaveAs);
                ui.separator();
                item(ui, "Add model…", "", Act::AddModelDialog);
            });
            ui.menu_button("Edit", |ui| {
                if ui
                    .add_enabled(
                        app.editor.can_undo(),
                        egui::Button::new("Undo").shortcut_text("Ctrl+Z"),
                    )
                    .clicked()
                {
                    app.acts.push(Act::Undo);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        app.editor.can_redo(),
                        egui::Button::new("Redo").shortcut_text("Ctrl+Y"),
                    )
                    .clicked()
                {
                    app.acts.push(Act::Redo);
                    ui.close();
                }
            });
            ui.menu_button("View", |ui| {
                use crate::camera::ViewPreset as V;
                for (label, v) in [
                    ("Home", V::Home),
                    ("Front", V::Front),
                    ("Back", V::Back),
                    ("Left", V::Left),
                    ("Right", V::Right),
                    ("Top", V::Top),
                    ("Bottom", V::Bottom),
                ] {
                    if ui.button(label).clicked() {
                        app.acts.push(Act::View(v));
                        ui.close();
                    }
                }
                ui.separator();
                if ui
                    .add(egui::Button::new("Fit everything").shortcut_text("F"))
                    .clicked()
                {
                    app.acts.push(Act::FrameAll);
                    ui.close();
                }
            });
        });
    });
}

/// Printer, resin and layer height: the three choices of the print job, and what they resolve to.
pub fn job_bar(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::top("jobbar")
        .frame(egui::Frame::NONE.fill(theme::BAR_FILL).inner_margin(6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let job = app.editor.job().clone();

                ui.label(format!("{} Printer", icon::PRINTER));
                let printer_name = job
                    .printer
                    .as_ref()
                    .map(|id| {
                        app.reg
                            .printer(&id.0)
                            .map_or_else(|| format!("{id} (missing)"), |p| p.meta.name.clone())
                    })
                    .unwrap_or_else(|| "Choose…".into());
                egui::ComboBox::from_id_salt("job-printer")
                    .selected_text(printer_name)
                    .width(210.0)
                    .height(420.0)
                    .show_ui(ui, |ui| {
                        let mut printers: Vec<_> = app.reg.printers().collect();
                        printers.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
                        for p in printers {
                            let on = job.printer.as_ref() == Some(&p.meta.id);
                            if ui.selectable_label(on, &p.meta.name).clicked() && !on {
                                app.acts.push(Act::SetPrinter(Some(p.meta.id.clone())));
                            }
                        }
                    });

                ui.add_space(8.0);
                ui.label(format!("{} Resin", icon::RESIN));
                let resin = job
                    .resin
                    .as_ref()
                    .and_then(|id| app.bottles.iter().find(|r| r.id == *id));
                let resin_name = match (&job.resin, resin) {
                    (_, Some(r)) => r.name.clone(),
                    (Some(id), None) => format!("{id} (missing)"),
                    (None, None) => "Choose…".into(),
                };
                egui::ComboBox::from_id_salt("job-resin")
                    .selected_text(resin_name)
                    .width(230.0)
                    .height(420.0)
                    .show_ui(ui, |ui| {
                        let mut vendor = "";
                        for r in &app.bottles {
                            if r.vendor != vendor {
                                vendor = &r.vendor;
                                ui.label(RichText::new(vendor).weak().small());
                            }
                            let on = job.resin.as_ref() == Some(&r.id);
                            if ui.selectable_label(on, &r.name).clicked() && !on {
                                app.acts.push(Act::SetResin(Some(r.id.clone())));
                            }
                        }
                    });

                ui.add_space(8.0);
                ui.label(format!("{} Layer", icon::LAYERS));
                egui::ComboBox::from_id_salt("job-layer")
                    .selected_text(format!("{} µm", job.layer_height_um))
                    .width(80.0)
                    .show_ui(ui, |ui| {
                        for um in resin.map(|r| r.layer_heights()).unwrap_or_default() {
                            let on = um == job.layer_height_um;
                            if ui.selectable_label(on, format!("{um} µm")).clicked() && !on {
                                app.acts.push(Act::SetLayerHeight(um));
                            }
                        }
                    });

                // What those three resolve to, always in view.
                ui.add_space(10.0);
                match app.job() {
                    Ok(j) => {
                        let text = format!("{} · {:.1} s", j.origin, j.settings.exposure.normal_s);
                        let label = if j.needs_test {
                            ui.label(
                                RichText::new(format!("{} {text}", icon::WARN)).color(theme::WARN),
                            )
                        } else {
                            ui.label(RichText::new(text).color(theme::MUTED))
                        };
                        label.on_hover_text(format!(
                            "{}\n\nNormal exposure {:.2} s · bottom {:.1} s × {} layers",
                            j.row.provenance.hint(),
                            j.settings.exposure.normal_s,
                            j.settings.exposure.bottom_s,
                            j.settings.bottom_layers
                        ));
                    }
                    Err(e) => {
                        ui.label(RichText::new(e.to_string()).color(theme::WARN));
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let p = app.plate();
                    ui.label(
                        RichText::new(format!("{:.0} × {:.0} × {:.0} mm", p.x, p.y, p.z))
                            .color(theme::MUTED),
                    );
                    if app.plate_height_mm > p.z + 1e-3 {
                        ui.label(
                            RichText::new(format!("{} Too tall for this printer", icon::WARN))
                                .color(theme::DANGER),
                        );
                    }
                });
            });
        });
}

pub fn stage_bar(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::top("stagebar")
        .frame(egui::Frame::NONE.fill(theme::STAGE_FILL).inner_margin(4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                // Centre the tabs: measure them once, then pad.
                let tab_w = 110.0;
                let total = tab_w * Stage::ALL.len() as f32 + 8.0 * 2.0;
                ui.add_space(((ui.available_width() - total) * 0.5).max(0.0));
                for stage in Stage::ALL {
                    let on = app.stage == stage;
                    let text = RichText::new(stage.label()).size(14.5);
                    let button = egui::Button::new(if on {
                        text.color(egui::Color32::WHITE)
                    } else {
                        text
                    })
                    .fill(if on {
                        theme::ACCENT.gamma_multiply(0.85)
                    } else {
                        egui::Color32::TRANSPARENT
                    })
                    .min_size(egui::vec2(tab_w, 28.0));
                    if ui.add(button).clicked() {
                        app.stage = stage;
                    }
                }
            });
        });
}

pub fn status_bar(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::bottom("statusbar").show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(&app.status);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(run) = &app.slice {
                    use std::sync::atomic::Ordering::Relaxed;
                    let (done, total) = (run.done.load(Relaxed), run.total.load(Relaxed));
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(format!("Slicing layer {done} of {total}"));
                } else if let Some(activity) = app.workers.activity() {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(RichText::new(activity).color(theme::MUTED));
                } else if app.editor.has_unsaved_changes() {
                    ui.label(RichText::new("Unsaved changes").color(theme::MUTED));
                }
            });
        });
    });
}

/// The left panel: the tools of the current stage.
pub fn tools(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::left("tools")
        .min_size(300.0)
        .default_size(320.0)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| match app.stage {
                    Stage::Layout => layout_tools(app, ui),
                    Stage::Prepare => prepare_tools(app, ui),
                    Stage::Export => export_tools(app, ui),
                });
        });
}

/// What one numeric field did this frame.
#[derive(Default, Clone, Copy)]
struct Edit {
    changed: bool,
    drag_started: bool,
    drag_stopped: bool,
}

impl Edit {
    fn note(&mut self, r: &egui::Response) {
        self.changed |= r.changed();
        self.drag_started |= r.drag_started();
        self.drag_stopped |= r.drag_stopped();
    }
}

/// Three numeric fields in a row.
fn xyz(
    ui: &mut egui::Ui,
    v: &mut [f32; 3],
    speed: f32,
    suffix: &str,
    edit: &mut Edit,
) -> [bool; 3] {
    let mut which = [false; 3];
    ui.horizontal(|ui| {
        for (i, axis) in ["X", "Y", "Z"].iter().enumerate() {
            let r = ui.add(
                egui::DragValue::new(&mut v[i])
                    .speed(speed)
                    .prefix(format!("{axis} "))
                    .suffix(suffix)
                    .max_decimals(2),
            );
            which[i] = r.changed();
            edit.note(&r);
        }
    });
    which
}

fn selected(app: &App) -> Option<&oni_scene::Object> {
    app.editor
        .selection()
        .and_then(|id| app.editor.scene().get(id))
}

fn layout_tools(app: &mut App, ui: &mut egui::Ui) {
    section(ui, "Plate");
    ui.horizontal(|ui| {
        if ui.button(format!("{} Add model…", icon::ADD)).clicked() {
            app.acts.push(Act::AddModelDialog);
        }
        ui.menu_button(format!("{} Add shape", icon::SHAPE), |ui| {
            for p in Primitive::ALL {
                if ui.button(p.label()).clicked() {
                    app.acts.push(Act::AddPrimitive(p));
                    ui.close();
                }
            }
        });
    });
    if ui
        .button(format!("{} Arrange", icon::ARRANGE))
        .on_hover_text("Lay the unlocked objects out on the plate so nothing overlaps")
        .clicked()
    {
        app.acts.push(Act::Arrange);
    }

    section(ui, "Transform");
    let Some(o) = selected(app) else {
        ui.label(RichText::new("Select an object to move, rotate or scale it.").weak());
        return;
    };
    let (id, locked, scale_locked) = (o.id(), o.locked(), o.scale_locked());
    let (clean, base) = (o.asset().health.is_clean(), o.asset().size_mm);
    let before = o.placement();
    let mut p = before;
    let mut edit = Edit::default();
    let mut size = (base * p.scale()).to_array();

    if locked {
        ui.label(RichText::new(format!("{} Locked", icon::LOCK)).color(theme::WARN));
    }
    ui.add_enabled_ui(!locked, |ui| {
        form(ui, "transform", |ui| {
            ui.label("Position")
                .on_hover_text("Where the object sits on the plate (mm)");
            xyz(ui, &mut p.pos_mm, 0.2, " mm", &mut edit);
            ui.end_row();

            ui.label("Rotation")
                .on_hover_text("Rotation about the object's centre (degrees)");
            xyz(ui, &mut p.rot_deg, 0.5, "°", &mut edit);
            ui.end_row();

            ui.label("Size")
                .on_hover_text("Size along the object's own axes (mm)");
            let sized = xyz(ui, &mut size, 0.1, " mm", &mut edit);
            ui.end_row();

            ui.label("Scale")
                .on_hover_text("Percent of the imported size");
            let old = p.scale_pct;
            let mut scaled = [false; 3];
            ui.horizontal(|ui| {
                scaled = xyz(ui, &mut p.scale_pct, 0.5, " %", &mut edit);
                let link = if scale_locked {
                    icon::LINK
                } else {
                    icon::LINK_BREAK
                };
                if ui
                    .small_button(link)
                    .on_hover_text("Keep the proportions: scale all three axes together")
                    .clicked()
                {
                    app.acts
                        .push(Act::Cmd(Command::SetScaleLocked(id, !scale_locked)));
                }
            });
            ui.end_row();

            // A size edit is a scale edit expressed in millimetres.
            for i in 0..3 {
                if sized[i] && base[i] > 1e-6 {
                    p.scale_pct[i] = size[i] / base[i] * 100.0;
                    scaled[i] = true;
                }
            }
            // Linked: the edited axis sets a ratio that all three follow.
            if scale_locked {
                if let Some(i) = scaled.iter().position(|c| *c) {
                    if old[i] > 1e-6 {
                        let ratio = p.scale_pct[i] / old[i];
                        for (k, s) in p.scale_pct.iter_mut().enumerate() {
                            *s = if k == i { *s } else { old[k] * ratio };
                        }
                    }
                }
            }
        });
    });
    // A drag is one undo step: open a transaction when it starts, close it when it ends.
    if edit.drag_started {
        app.acts.push(Act::Begin);
    }
    if edit.changed && p != before {
        app.acts.push(Act::Cmd(Command::SetPlacement(id, p)));
    }
    if edit.drag_stopped {
        app.acts.push(Act::Commit);
    }

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui
            .add_enabled(
                !locked,
                egui::Button::new(format!("{} Auto-orient", icon::ORIENT)),
            )
            .on_hover_text("Rotate to the orientation that needs the least support")
            .clicked()
        {
            app.acts.push(Act::Orient(id));
        }
        if ui
            .add_enabled(!locked, egui::Button::new("Reset"))
            .on_hover_text("Back to the imported size and rotation, where it stands")
            .clicked()
        {
            let reset = Placement {
                pos_mm: before.pos_mm,
                ..Placement::default()
            };
            app.acts.push(Act::Cmd(Command::SetPlacement(id, reset)));
        }
    });
    if !clean {
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!("{} This mesh has holes or bad edges.", icon::WARN))
                .color(theme::WARN),
        );
        if ui.button(format!("{} Repair", icon::REPAIR)).clicked() {
            app.acts.push(Act::Repair(id));
        }
    }
}

fn prepare_tools(app: &mut App, ui: &mut egui::Ui) {
    let Some(o) = selected(app) else {
        section(ui, "Prepare");
        ui.label(RichText::new("Select an object to hollow or support it.").weak());
        return;
    };
    let id = o.id();
    let hollow = o.hollow_state();
    let wall = o.hollow_wall_mm();
    let cfg = *o.support_cfg();
    let (on, pending, built) = (
        o.supports_on(),
        o.supports_pending(),
        o.supports().map(|b| {
            (
                b.structure.tips.len(),
                b.structure.unsupported.len(),
                b.cfg != cfg,
            )
        }),
    );

    section(ui, "Hollow");
    form(ui, "hollow", |ui| {
        ui.label("Wall").on_hover_text(
            "Wall thickness. Thinner saves resin and peel force; too thin cracks or bows.",
        );
        let r = ui.add(
            egui::DragValue::new(&mut app.wall_mm)
                .speed(0.05)
                .range(0.4..=10.0)
                .suffix(" mm"),
        );
        // Changing the wall of an already hollow object re-hollows it once the edit ends.
        if wall.is_some() && (r.drag_stopped() || (r.changed() && !r.dragged())) {
            app.acts
                .push(Act::Cmd(Command::SetHollow(id, Some(app.wall_mm))));
        }
        ui.end_row();
    });
    ui.horizontal(|ui| {
        if wall.is_none() {
            if ui.button("Hollow").clicked() {
                app.acts
                    .push(Act::Cmd(Command::SetHollow(id, Some(app.wall_mm))));
            }
        } else if ui.button("Make solid").clicked() {
            app.acts.push(Act::Cmd(Command::SetHollow(id, None)));
        }
        match hollow {
            HollowState::Solid => {}
            HollowState::Pending => {
                ui.add(egui::Spinner::new().size(12.0));
                ui.label("Hollowing…");
            }
            HollowState::TooThin => {
                ui.label(RichText::new("Too thin to hollow at this wall").color(theme::WARN));
            }
            HollowState::Hollow { under_resolved } => {
                ui.label(RichText::new(format!("{} Hollow", icon::OK)).color(theme::OK));
                if under_resolved {
                    ui.label(RichText::new("(coarse inner surface)").weak());
                }
            }
        }
    });

    section(ui, "Supports");
    let mut c = cfg;
    form(ui, "supports", |ui| {
        ui.label("Overhang").on_hover_text(
            "Faces shallower than this from horizontal get supports. Higher supports more.",
        );
        ui.add(
            egui::DragValue::new(&mut c.overhang_angle_deg)
                .speed(0.5)
                .range(10.0..=80.0)
                .suffix("°"),
        );
        ui.end_row();
        ui.label("Spacing")
            .on_hover_text("Distance between supports on an overhang. Smaller is denser.");
        ui.add(
            egui::DragValue::new(&mut c.point_spacing_mm)
                .speed(0.05)
                .range(0.5..=10.0)
                .suffix(" mm"),
        );
        ui.end_row();
        ui.label("Lift")
            .on_hover_text("How far the object floats above the plate on its supports.");
        ui.add(
            egui::DragValue::new(&mut c.lift_mm)
                .speed(0.1)
                .range(0.0..=30.0)
                .suffix(" mm"),
        );
        ui.end_row();
    });
    if c != cfg {
        app.acts.push(Act::Cmd(Command::SetSupportConfig(id, c)));
    }
    ui.horizontal(|ui| {
        let label = if on { "Regenerate" } else { "Generate" };
        if ui.button(label).clicked() {
            app.acts.push(Act::Cmd(Command::GenerateSupports(id)));
        }
        if on && ui.button("Clear").clicked() {
            app.acts.push(Act::Cmd(Command::ClearSupports(id)));
        }
        if pending {
            ui.add(egui::Spinner::new().size(12.0));
            ui.label("Generating…");
        }
    });
    if let Some((tips, unplaced, outdated)) = built {
        ui.label(format!("{tips} supports"));
        if unplaced > 0 {
            ui.label(
                RichText::new(format!(
                    "{} {unplaced} point(s) could not be reached",
                    icon::WARN
                ))
                .color(theme::WARN),
            );
        }
        if outdated && !pending {
            ui.label(
                RichText::new("Settings changed since these were generated. Regenerate to apply.")
                    .weak(),
            );
        }
    }
}

fn duration(seconds: f32) -> String {
    let m = (seconds / 60.0).round() as u32;
    if m >= 60 {
        format!("{} h {:02} min", m / 60, m % 60)
    } else {
        format!("{m} min")
    }
}

fn export_tools(app: &mut App, ui: &mut egui::Ui) {
    section(ui, "Print job");
    let job = app.job();
    match &job {
        Ok(j) => {
            let layers =
                (app.plate_height_mm / (j.settings.layer_height_um as f32 / 1000.0)).ceil() as u32;
            form(ui, "job-summary", |ui| {
                let row = |ui: &mut egui::Ui, k: &str, v: String| {
                    ui.label(RichText::new(k).color(theme::MUTED));
                    ui.label(v);
                    ui.end_row();
                };
                row(ui, "Printer", j.printer.meta.name.clone());
                row(ui, "Resin", j.resin.name.clone());
                row(
                    ui,
                    "Layer height",
                    format!("{} µm", j.settings.layer_height_um),
                );
                row(ui, "Settings", j.origin.clone());
                row(
                    ui,
                    "Exposure",
                    format!("{:.2} s", j.settings.exposure.normal_s),
                );
                row(ui, "Format", j.format.display_name().to_string());
                row(ui, "Layers", layers.to_string());
                row(
                    ui,
                    "Print time",
                    duration(j.printer.estimated_print_seconds(&j.settings, layers)),
                );
            });
            if j.needs_test {
                ui.label(
                    RichText::new(format!(
                        "{} These settings are a starting point. Run an exposure test before a long print.",
                        icon::WARN
                    ))
                    .color(theme::WARN),
                );
            }
        }
        Err(e) => {
            ui.label(RichText::new(format!("{e}.")).color(theme::WARN));
        }
    }

    section(ui, "Checks");
    let issues = app.issues();
    let count = |f: fn(&IssueKind) -> bool| issues.iter().filter(|i| f(&i.kind)).count();
    let (islands, traps, cups) = (
        count(|k| matches!(k, IssueKind::Island { .. })),
        count(|k| matches!(k, IssueKind::Trap { .. })),
        count(|k| matches!(k, IssueKind::Cup { .. })),
    );
    if !app.editor.is_checked() {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(12.0));
            ui.label("Checking the plate…");
        });
    } else if issues.is_empty() {
        ui.label(
            RichText::new(format!("{} No islands, traps or suction cups", icon::OK))
                .color(theme::OK),
        );
    }
    for (n, what, bad) in [
        (islands, "island(s): parts that would print detached", true),
        (traps, "resin trap(s): sealed voids that cannot drain", true),
        (cups, "suction cup(s): pockets that fight every peel", false),
    ] {
        if n > 0 {
            let color = if bad { theme::DANGER } else { theme::WARN };
            ui.label(RichText::new(format!("{} {n} {what}", icon::WARN)).color(color));
        }
    }

    section(ui, "Slice");
    if app.slice.is_some() {
        if ui.button("Cancel").clicked() {
            app.acts.push(Act::CancelSlice);
        }
    } else {
        let ready = job.is_ok() && !app.editor.scene().is_empty() && app.editor.is_settled();
        let slice = egui::Button::new(RichText::new("Slice…").size(15.0).strong())
            .fill(theme::ACCENT.gamma_multiply(0.85))
            .min_size(egui::vec2(ui.available_width(), 34.0));
        if ui.add_enabled(ready, slice).clicked() {
            app.acts.push(Act::Slice);
        }
        if islands + traps > 0 {
            ui.label(
                RichText::new("The plate has issues (see Issues). You can still slice.").weak(),
            );
        }
    }
    if let Some(last) = &app.last_slice {
        ui.add_space(4.0);
        ui.label(RichText::new(last).weak());
    }
}

/// The right panel: what is on the plate, and what is wrong with it.
pub fn plate(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::right("plate")
        .min_size(240.0)
        .default_size(270.0)
        .show(ui, |ui| {
            section(ui, "Objects");
            objects(app, ui);
            section(ui, "Issues");
            issues(app, ui);
        });
}

fn objects(app: &mut App, ui: &mut egui::Ui) {
    if app.editor.scene().is_empty() {
        ui.label(RichText::new("Nothing on the plate yet.").weak());
        return;
    }
    let selection = app.editor.selection();
    // Collected first: the rows below push acts and edit the rename buffer.
    let rows: Vec<(ObjectId, String, bool, bool, bool)> = app
        .editor
        .scene()
        .objects()
        .iter()
        .map(|o| {
            (
                o.id(),
                o.name().to_string(),
                o.locked(),
                o.asset().health.is_clean(),
                app.workers.busy_with(o.id()),
            )
        })
        .collect();
    egui::ScrollArea::vertical()
        .id_salt("objects")
        .max_height(260.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for (id, name, locked, clean, busy) in rows {
                ui.horizontal(|ui| {
                    if let Some((_, text)) = app.rename.as_mut().filter(|(r, _)| *r == id) {
                        let r = ui.add(egui::TextEdit::singleline(text).desired_width(150.0));
                        r.request_focus();
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            app.rename = None;
                        } else if enter || r.lost_focus() {
                            let (_, text) = app.rename.take().unwrap();
                            if !text.trim().is_empty() && text != name {
                                app.acts.push(Act::Cmd(Command::Rename(id, text)));
                            }
                        }
                        return;
                    }
                    let row = ui.selectable_label(selection == Some(id), &name);
                    if row.clicked() {
                        app.acts.push(Act::Select(Some(id)));
                    }
                    if row.double_clicked() {
                        app.rename = Some((id, name.clone()));
                    }
                    row.context_menu(|ui| {
                        if ui.button("Rename").clicked() {
                            app.rename = Some((id, name.clone()));
                            ui.close();
                        }
                        if ui.button("Remove").clicked() {
                            app.acts.push(Act::Cmd(Command::Remove(id)));
                            ui.close();
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button(icon::TRASH)
                            .on_hover_text("Remove from the plate")
                            .clicked()
                        {
                            app.acts.push(Act::Cmd(Command::Remove(id)));
                        }
                        let lock = if locked { icon::LOCK } else { icon::LOCK_OPEN };
                        if ui
                            .small_button(lock)
                            .on_hover_text("Lock against moving, rotating and scaling")
                            .clicked()
                        {
                            app.acts.push(Act::Cmd(Command::SetLocked(id, !locked)));
                        }
                        if !clean {
                            ui.label(RichText::new(icon::WARN).color(theme::WARN))
                                .on_hover_text("The mesh has defects. Repair is in Layout.");
                        }
                        if busy {
                            ui.add(egui::Spinner::new().size(11.0));
                        }
                    });
                });
            }
        });
}

/// Every finding as a row: what, where, how big. Clicking one flies the camera to it.
fn issues(app: &mut App, ui: &mut egui::Ui) {
    let issues = app.issues();
    if issues.is_empty() {
        let text = if app.editor.scene().is_empty() {
            "Checks run on their own once there is something to check."
        } else if app.editor.is_checked() {
            "Nothing found."
        } else {
            "Checking…"
        };
        ui.label(RichText::new(text).weak());
        return;
    }
    if app.editor.print_grid().is_none() {
        ui.label(
            RichText::new("Choose a printer and resin to measure islands at print resolution.")
                .color(theme::WARN)
                .small(),
        );
    }
    egui::ScrollArea::vertical()
        .id_salt("issues")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Grid::new("issue-grid")
                .num_columns(3)
                .striped(true)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Type").weak());
                    ui.label(RichText::new("Layer").weak());
                    ui.label(RichText::new("Size").weak());
                    ui.end_row();
                    for (i, issue) in issues.iter().enumerate() {
                        let (name, color, layer, size) = match issue.kind {
                            IssueKind::Island { layer, area_mm2 } => (
                                "Island",
                                theme::DANGER,
                                layer.map_or("–".into(), |l| l.to_string()),
                                area_mm2.map_or("–".into(), |a| format!("{a:.2} mm²")),
                            ),
                            IssueKind::Trap { volume_mm3 } => (
                                "Resin trap",
                                theme::DANGER,
                                "–".to_string(),
                                format!("{:.1} ml", volume_mm3 / 1000.0),
                            ),
                            IssueKind::Cup { area_mm2 } => (
                                "Suction cup",
                                theme::WARN,
                                "–".to_string(),
                                format!("{area_mm2:.0} mm²"),
                            ),
                        };
                        let on = app.focused_issue == Some(i);
                        if ui
                            .selectable_label(on, RichText::new(name).color(color))
                            .on_hover_text("Show in the 3D view")
                            .clicked()
                        {
                            app.acts.push(Act::FocusIssue(i));
                        }
                        ui.label(layer);
                        ui.label(size);
                        ui.end_row();
                    }
                });
        });
}
