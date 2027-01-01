// SPDX-License-Identifier: AGPL-3.0-or-later
//! Everything around the 3D view: menu, job bar, stage tabs, tool panel, plate panel, status bar.
//!
//! Panels read the app and push [`Act`]s. None of them changes the document directly.

use crate::app::{keys, Act, App, IssueKind, Stage};
use crate::sculpts::Sculpt;
use crate::theme::{self, form, icon, section};
use crate::tools::{SidePick, Tool};
use egui::RichText;
use oni_geo::Primitive;
use oni_scene::{Command, HollowState, ObjectId, Placement};

/// The one bar at the top: brand and menus on the left, the three stages in the middle, the
/// print job (printer, resin, layer height, exposure) as compact chips on the right.
pub fn top_bar(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::top("topbar")
        .frame(
            egui::Frame::NONE
                .fill(theme::PANEL)
                .inner_margin(egui::Margin::symmetric(10, 6)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(30.0);
                menus(app, ui);
                if !app.focus {
                    job_chips(app, ui);
                }
            });
        });
}

/// Brand and menus. Scoped so that only they get the plain-text menu-bar look.
fn menus(app: &mut App, ui: &mut egui::Ui) {
    ui.scope(|ui| {
        // For the bar only (the menus that drop down keep the normal style): its entries are
        // plain text like any menu bar's, never boxes. They answer the pointer with their text
        // color alone: brighter under it, the accent while their menu is open.
        {
            let style = ui.style_mut();
            if let Some(f) = style.text_styles.get_mut(&egui::TextStyle::Button) {
                f.size = 13.5;
            }
            style.spacing.button_padding = egui::vec2(7.0, 4.0);
            let v = &mut style.visuals.widgets;
            for w in [&mut v.inactive, &mut v.hovered, &mut v.active, &mut v.open] {
                w.weak_bg_fill = egui::Color32::TRANSPARENT;
                w.bg_fill = egui::Color32::TRANSPARENT;
                w.bg_stroke = egui::Stroke::NONE;
                w.expansion = 0.0;
            }
            v.inactive.fg_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(185));
            v.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(245));
            v.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(245));
            v.open.fg_stroke = egui::Stroke::new(1.0, theme::ACCENT);
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(icon::BRAND).size(17.0).color(theme::ACCENT));
            ui.label(RichText::new("OniSlicer").size(14.0).strong());
            ui.add_space(6.0);
            ui.menu_button("File", |ui| {
                fn item(
                    app: &mut App,
                    ui: &mut egui::Ui,
                    label: &str,
                    keys: Option<egui::KeyboardShortcut>,
                    act: Act,
                ) {
                    let keys = keys.map(|k| ui.ctx().format_shortcut(&k));
                    if ui
                        .add(egui::Button::new(label).shortcut_text(keys.unwrap_or_default()))
                        .clicked()
                    {
                        app.acts.push(act);
                        ui.close();
                    }
                }
                item(app, ui, "New project", Some(keys::NEW), Act::New);
                item(app, ui, "Open project…", Some(keys::OPEN), Act::Open);
                let recent = app.recent.clone();
                ui.add_enabled_ui(!recent.is_empty(), |ui| {
                    ui.menu_button("Open recent", |ui| {
                        for path in recent {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            if ui
                                .button(name)
                                .on_hover_text(path.display().to_string())
                                .clicked()
                            {
                                app.acts.push(Act::OpenPath(path));
                                ui.close();
                            }
                        }
                    });
                });
                item(app, ui, "Save project", Some(keys::SAVE), Act::Save);
                item(
                    app,
                    ui,
                    "Save project as…",
                    Some(keys::SAVE_AS),
                    Act::SaveAs,
                );
                ui.separator();
                item(app, ui, "Add model…", None, Act::AddModelDialog);
                item(app, ui, "Add plate", None, Act::AddPlate);
                ui.separator();
                item(app, ui, "Slice…", None, Act::Slice);
                if app.editor.scene().plates().len() > 1 {
                    item(app, ui, "Slice all plates…", None, Act::SliceAll);
                }
                ui.separator();
                item(app, ui, "Quit", None, Act::Quit);
            });
            ui.menu_button("Edit", |ui| {
                if ui
                    .add_enabled(
                        app.editor.can_undo(),
                        egui::Button::new("Undo")
                            .shortcut_text(ui.ctx().format_shortcut(&keys::UNDO)),
                    )
                    .clicked()
                {
                    app.acts.push(Act::Undo);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        app.editor.can_redo(),
                        egui::Button::new("Redo")
                            .shortcut_text(ui.ctx().format_shortcut(&keys::REDO)),
                    )
                    .clicked()
                {
                    app.acts.push(Act::Redo);
                    ui.close();
                }
                let selected = app.editor.selection();
                if ui
                    .add_enabled(
                        selected.is_some() && app.sim.is_none() && app.stage != Stage::Export,
                        egui::Button::new("Duplicate")
                            .shortcut_text(ui.ctx().format_shortcut(&keys::DUPLICATE)),
                    )
                    .clicked()
                {
                    app.acts.extend(selected.map(|id| Act::Duplicate(id, 1)));
                    ui.close();
                }
                ui.separator();
                if ui.button("Preferences…").clicked() {
                    app.show_prefs = true;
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
                let on = app.thin.on;
                if ui
                    .add(egui::Button::new("Wall thickness").selected(on))
                    .on_hover_text("Color what is thin and may break")
                    .clicked()
                {
                    app.thin.on = !on;
                    app.view2d = false;
                    ui.close();
                }
                if ui
                    .button("Simulate the print")
                    .on_hover_text("Play the print back layer by layer")
                    .clicked()
                {
                    app.acts.push(Act::Simulate);
                    ui.close();
                }
                if ui
                    .add(egui::Button::new("Fit everything").shortcut_text("F"))
                    .clicked()
                {
                    app.acts.push(Act::FrameAll);
                    ui.close();
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About OniSlicer").clicked() {
                    app.show_about = true;
                    ui.close();
                }
            });
        });
    });
}

/// The print job as chips, laid out from the right edge, and the stage steps in what is left
/// of the middle.
fn job_chips(app: &mut App, ui: &mut egui::Ui) {
    let bar = ui.max_rect();
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let job = app.editor.job().clone();
        let resolved = app.job();

        ui.menu_button(RichText::new(icon::GEAR).size(16.0), |ui| {
            if ui.button("Print settings…").clicked() {
                app.show_settings = true;
                ui.close();
            }
            if ui.button("Printers and resins…").clicked() {
                app.library.open = true;
                ui.close();
            }
            if ui.button("Preferences…").clicked() {
                app.show_prefs = true;
                ui.close();
            }
        })
        .response
        .on_hover_text("Print settings, printers and resins, preferences");

        // What the three choices resolve to: the exposure in use. Opens the settings.
        match &resolved {
            Ok(j) => {
                let text = format!("{:.1} s", j.settings.exposure.normal_s);
                let text = if j.needs_test {
                    RichText::new(format!("{} {text}", icon::WARN)).color(theme::WARN)
                } else {
                    RichText::new(text)
                };
                if ui
                    .add(egui::Button::new(text).selected(app.show_settings))
                    .on_hover_text(format!(
                        "{}\n\nNormal exposure {:.2} s · bottom {:.1} s × {} layers\n\n{}\n\nClick to see and change the print settings.",
                        j.origin,
                        j.settings.exposure.normal_s,
                        j.settings.exposure.bottom_s,
                        j.settings.bottom_layers,
                        j.row.provenance.hint(),
                    ))
                    .clicked()
                {
                    app.show_settings = !app.show_settings;
                }
            }
            Err(e) => {
                ui.label(RichText::new(format!("{} {e}", icon::WARN)).color(theme::WARN));
            }
        }

        let resin = job
            .resin
            .as_ref()
            .and_then(|id| app.bottles.iter().find(|r| r.id == *id));
        egui::ComboBox::from_id_salt("job-layer")
            .selected_text(format!("{} {} µm", icon::LAYERS, job.layer_height_um))
            .width(92.0)
            .show_ui(ui, |ui| {
                for um in resin.map(|r| r.layer_heights()).unwrap_or_default() {
                    let on = um == job.layer_height_um;
                    if ui.selectable_label(on, format!("{um} µm")).clicked() && !on {
                        app.acts.push(Act::SetLayerHeight(um));
                    }
                }
            })
            .response
            .on_hover_text("Layer height");

        let resin_name = match (&job.resin, resin) {
            (_, Some(r)) => r.name.clone(),
            (Some(id), None) => format!("{id} (missing)"),
            (None, None) => "Choose a resin".into(),
        };
        egui::ComboBox::from_id_salt("job-resin")
            .selected_text(format!("{} {resin_name}", icon::RESIN))
            .width(210.0)
            .height(420.0)
            .show_ui(ui, |ui| {
                let mut vendor = "";
                for r in &app.bottles {
                    if r.vendor != vendor {
                        vendor = &r.vendor;
                        ui.label(RichText::new(vendor).color(theme::MUTED).small());
                    }
                    let on = job.resin.as_ref() == Some(&r.id);
                    if ui.selectable_label(on, &r.name).clicked() && !on {
                        app.acts.push(Act::SetResin(Some(r.id.clone())));
                    }
                }
            })
            .response
            .on_hover_text("Resin");

        let plate = app.plate();
        let printer_name = job
            .printer
            .as_ref()
            .map(|id| {
                app.reg
                    .printer(&id.0)
                    .map_or_else(|| format!("{id} (missing)"), |p| p.meta.name.clone())
            })
            .unwrap_or_else(|| "Choose a printer".into());
        egui::ComboBox::from_id_salt("job-printer")
            .selected_text(format!("{} {printer_name}", icon::PRINTER))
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
            })
            .response
            .on_hover_text(format!(
                "Printer. Builds {:.0} × {:.0} × {:.0} mm.",
                plate.x, plate.y, plate.z
            ));

        if app.plate_height_mm > plate.z + 1e-3 {
            ui.label(RichText::new(format!("{} Too tall", icon::WARN)).color(theme::DANGER))
                .on_hover_text(format!(
                    "The plate is {:.1} mm tall; this printer builds {:.0} mm.",
                    app.plate_height_mm, plate.z
                ));
        }

        // The stages, centered on the window when there is room, else in the gap that is left.
        let gap = ui.available_rect_before_wrap();
        let (w, h, between) = (104.0, 28.0, 4.0);
        let total = w * Stage::ALL.len() as f32 + between * (Stage::ALL.len() as f32 - 1.0);
        if gap.width() >= total {
            let left = (bar.center().x - total * 0.5).clamp(gap.left(), gap.right() - total);
            for (i, stage) in Stage::ALL.into_iter().enumerate() {
                let on = app.stage == stage;
                let rect = egui::Rect::from_min_size(
                    egui::pos2(left + i as f32 * (w + between), gap.center().y - h * 0.5),
                    egui::vec2(w, h),
                );
                let text = RichText::new(stage.label()).size(14.0);
                let button = if on {
                    egui::Button::new(text.color(theme::ON_ACCENT).strong()).fill(theme::ACCENT)
                } else {
                    egui::Button::new(text).fill(egui::Color32::TRANSPARENT)
                };
                if ui.put(rect, button).clicked() {
                    app.stage = stage;
                }
            }
        }
    });
}

pub fn status_bar(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::bottom("statusbar")
        .frame(
            egui::Frame::NONE
                .fill(theme::PANEL)
                .inner_margin(egui::Margin::symmetric(10, 4)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&app.status).color(theme::MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(run) = &app.slice {
                        use std::sync::atomic::Ordering::Relaxed;
                        let (done, total) = (run.done.load(Relaxed), run.total.load(Relaxed));
                        ui.add(egui::Spinner::new().size(12.0));
                        let text = match &run.label {
                            Some(plate) => format!("Slicing {plate}: layer {done} of {total}"),
                            None => format!("Slicing layer {done} of {total}"),
                        };
                        if app.view2d || !app.can_follow() {
                            ui.label(text);
                        } else if ui
                            .link(text)
                            .on_hover_text("Follow it in the layer view")
                            .clicked()
                        {
                            app.acts.push(Act::FollowSlice);
                        }
                    } else if let Some(task) = &app.file_task {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(RichText::new(format!("{}…", task.what)).color(theme::MUTED));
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

/// The left side: a rail of tool icons for the stage, and the panel of the tool that is open.
/// One tool at a time, so a panel is short enough to take in without scrolling.
pub fn tools(app: &mut App, ui: &mut egui::Ui) {
    use crate::tools::{LayoutTool as L, PrepareTool as P};
    // (icon, name, chosen, what choosing it does)
    let entries: Vec<(&str, &str, bool, Act)> = match app.stage {
        Stage::Layout => L::ALL
            .into_iter()
            .map(|t| {
                let icon = match t {
                    L::Plate => icon::TOOL_PLATE,
                    L::Move => icon::TOOL_MOVE,
                    L::Rotate => icon::TOOL_ROTATE,
                    L::Scale => icon::TOOL_SCALE,
                    L::Orient => icon::ORIENT,
                };
                (icon, t.label(), app.layout_tool == t, Act::LayoutTool(t))
            })
            .collect(),
        Stage::Prepare => P::ALL
            .into_iter()
            .map(|t| {
                let icon = match t {
                    P::Hollow => icon::TOOL_HOLLOW,
                    P::Drain => icon::TOOL_DRAIN,
                    P::Supports => icon::TOOL_SUPPORTS,
                    P::Raft => icon::TOOL_RAFT,
                    P::Edit => icon::TOOL_EDIT,
                };
                (icon, t.label(), app.prepare_tool == t, Act::PrepareTool(t))
            })
            .collect(),
        Stage::Export => Vec::new(),
    };
    let folded = app.prefs.left_collapsed;
    let title = entries
        .iter()
        .find(|e| e.2)
        .map_or("Export", |e| e.1)
        .to_string();
    if !entries.is_empty() || folded {
        egui::Panel::left("tool-rail")
            .exact_size(52.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(6, 10)),
            )
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    for (icon, name, on, act) in entries {
                        // With the panel folded away no tool reads as open.
                        let lit = on && !folded;
                        let text = RichText::new(icon).size(20.0);
                        let button = egui::Button::new(if lit {
                            text.color(theme::ON_ACCENT)
                        } else {
                            text
                        })
                        .fill(if lit {
                            theme::ACCENT
                        } else {
                            egui::Color32::TRANSPARENT
                        })
                        .min_size(egui::vec2(40.0, 40.0));
                        if ui.add(button).on_hover_text(name).clicked() {
                            app.acts.push(act);
                        }
                    }
                    if folded {
                        ui.add_space(6.0);
                        if ui
                            .add(
                                egui::Button::new(icon::CARET_DOUBLE_RIGHT)
                                    .fill(egui::Color32::TRANSPARENT)
                                    .min_size(egui::vec2(40.0, 28.0)),
                            )
                            .on_hover_text("Open the panel")
                            .clicked()
                        {
                            let mut prefs = app.prefs;
                            prefs.left_collapsed = false;
                            app.acts.push(Act::SetPrefs(prefs));
                        }
                    }
                });
            });
    }
    if folded {
        return;
    }
    // The id carries a version: egui keeps a panel's width between runs and does not clamp a
    // stored width to `max_size`, so a panel once pushed wide by its content stays wide until
    // its id changes.
    egui::Panel::left("tool-panel-2")
        .min_size(250.0)
        .default_size(290.0)
        .max_size(380.0)
        .frame(
            egui::Frame::NONE
                .fill(theme::CARD)
                .inner_margin(egui::Margin::symmetric(14, 10)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(16.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(icon::CARET_DOUBLE_LEFT)
                                .fill(egui::Color32::TRANSPARENT),
                        )
                        .on_hover_text("Fold this panel away. Tab hides everything but the view.")
                        .clicked()
                    {
                        let mut prefs = app.prefs;
                        prefs.left_collapsed = true;
                        app.acts.push(Act::SetPrefs(prefs));
                    }
                });
            });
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

/// Edit a whole group of settings. While the mouse button is down the change is one frame of a
/// drag: a transaction is opened, so that the drag is one undo step and nothing is computed until
/// it ends. The frame loop commits it when the button is released.
fn push_edit(app: &mut App, ui: &egui::Ui, cmd: Command) {
    if ui.input(|i| i.pointer.any_down()) {
        app.acts.push(Act::Begin);
    }
    app.acts.push(Act::Cmd(cmd));
}

/// Three rows of a form, one per axis, each named in its gizmo color. Returns which changed.
fn xyz(
    ui: &mut egui::Ui,
    v: &mut [f32; 3],
    speed: f32,
    suffix: &str,
    edit: &mut Edit,
) -> [bool; 3] {
    let mut which = [false; 3];
    for (i, axis) in ["X", "Y", "Z"].iter().enumerate() {
        let [r, g, b] = crate::gizmo::AXIS_COLORS[i].map(|c| (c * 255.0) as u8);
        ui.label(
            RichText::new(*axis)
                .color(egui::Color32::from_rgb(r, g, b))
                .strong(),
        );
        let r = ui.add(
            egui::DragValue::new(&mut v[i])
                .speed(speed)
                .suffix(suffix)
                .max_decimals(2),
        );
        which[i] = r.changed();
        edit.note(&r);
        ui.end_row();
    }
    which
}

fn selected(app: &App) -> Option<&oni_scene::Object> {
    app.editor
        .selection()
        .and_then(|id| app.editor.scene().get(id))
}

fn layout_tools(app: &mut App, ui: &mut egui::Ui) {
    use crate::tools::LayoutTool as L;
    let tool = app.layout_tool;
    if tool == L::Plate {
        ui.horizontal(|ui| {
            if ui.button(format!("{} Add model…", icon::ADD)).clicked() {
                app.acts.push(Act::AddModelDialog);
            }
            ui.menu_button(format!("{} Add shape", icon::SHAPE), |ui| {
                for s in Sculpt::ALL {
                    if ui.button(s.name()).on_hover_text(s.hint()).clicked() {
                        app.acts.push(Act::AddSculpt(s));
                        ui.close();
                    }
                }
                ui.separator();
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
        if let Some(id) = app.editor.selection() {
            section(ui, "Copies");
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut app.copies)
                        .range(1..=100)
                        .speed(0.1),
                )
                .on_hover_text("How many copies to add");
                let keys = ui.ctx().format_shortcut(&keys::DUPLICATE);
                if ui
                    .button(format!("{} Duplicate", icon::DUPLICATE))
                    .on_hover_text(format!(
                        "Add copies of the selected model where there is room, with its hollow, \
                         holes and supports. {keys} adds one."
                    ))
                    .clicked()
                {
                    app.acts.push(Act::Duplicate(id, app.copies));
                }
            });
        }
        ui.add_space(6.0);
        ui.label(
            RichText::new("Drop model files on the window to add them.")
                .color(theme::MUTED)
                .small(),
        );
        return;
    }
    let Some(o) = selected(app) else {
        ui.add_space(8.0);
        ui.label(RichText::new("Select an object first.").color(theme::MUTED));
        return;
    };
    let (id, locked, scale_locked) = (o.id(), o.locked(), o.scale_locked());
    let base = o.asset().size_mm;
    let protected = o.protected_side();
    let before = o.placement();
    let mut p = before;
    let mut edit = Edit::default();
    let mut size = (base * p.scale()).to_array();

    if locked {
        ui.label(RichText::new(format!("{} Locked", icon::LOCK)).color(theme::WARN));
    }
    ui.add_enabled_ui(!locked, |ui| match tool {
        L::Move => {
            section(ui, "Position");
            form(ui, "move", |ui| {
                xyz(ui, &mut p.pos_mm, 0.2, " mm", &mut edit);
            });
        }
        L::Rotate => {
            section(ui, "Rotation");
            form(ui, "rotate", |ui| {
                xyz(ui, &mut p.rot_deg, 0.5, "°", &mut edit);
            });
        }
        L::Scale => {
            let old = p.scale_pct;
            let (mut sized, mut scaled) = ([false; 3], [false; 3]);
            section(ui, "Size");
            form(ui, "size", |ui| {
                sized = xyz(ui, &mut size, 0.1, " mm", &mut edit);
            });
            section(ui, "Scale");
            form(ui, "scale", |ui| {
                scaled = xyz(ui, &mut p.scale_pct, 0.5, " %", &mut edit);
            });
            let mut linked = scale_locked;
            if ui
                .checkbox(&mut linked, format!("{} Keep proportions", icon::LINK))
                .on_hover_text("Scale all three axes together")
                .changed()
            {
                app.acts.push(Act::Cmd(Command::SetScaleLocked(id, linked)));
            }
            // A size edit is a scale edit expressed in millimeters.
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
        }
        L::Plate | L::Orient => {}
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

    if !matches!(tool, L::Rotate | L::Scale | L::Orient) {
        return;
    }
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if tool == L::Orient
            && ui
                .add_enabled(
                    !locked,
                    egui::Button::new(format!("{} Auto-orient", icon::ORIENT)),
                )
                .on_hover_text("Rotate to the orientation that needs the least support")
                .clicked()
        {
            app.acts.push(Act::Orient(id));
        }
        if tool == L::Orient {
            let on = app.side_pick == Some(SidePick::Down);
            let label = if on {
                "Click a face…"
            } else {
                "Place on face"
            };
            if ui
                .add_enabled(!locked, egui::Button::selectable(on, label))
                .on_hover_text("Then click the face that should lie flat on the plate")
                .clicked()
            {
                app.acts
                    .push(Act::PickSide((!on).then_some(SidePick::Down)));
            }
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

    if tool == L::Rotate {
        section(ui, "Mirror");
        ui.add_enabled_ui(!locked, |ui| {
            ui.horizontal_wrapped(|ui| {
                use oni_scene::MirrorAxis as M;
                for (axis, label, hint) in [
                    (
                        M::X,
                        "Left and right",
                        "The mirror image, left to right. Supports are mirrored with it.",
                    ),
                    (
                        M::Y,
                        "Front and back",
                        "The mirror image, front to back. Supports are mirrored with it.",
                    ),
                    (
                        M::Z,
                        "Top and bottom",
                        "The mirror image, top to bottom. Supports are generated again.",
                    ),
                ] {
                    if ui.button(label).on_hover_text(hint).clicked() {
                        app.acts.push(Act::Mirror(id, axis));
                    }
                }
            });
        });
    }
    if tool != L::Orient {
        return;
    }
    section(ui, "Side to keep clean");
    match protected {
        None => {
            ui.label(
                RichText::new(
                    "Auto-orient looks for the least support, wherever that puts it. Mark the \
                     side people will look at and it keeps the supports off that side.",
                )
                .weak()
                .small(),
            );
        }
        Some(side) => {
            let mut reach = side.reach_deg;
            form(ui, "protected-side", |ui| {
                ui.label("Reach").on_hover_text(
                    "How far around the marked direction the side extends. 60° covers a face \
                     and what curves away from it; 90° covers the whole half of the model.",
                );
                let r = ui.add(
                    egui::DragValue::new(&mut reach)
                        .speed(0.5)
                        .range(5.0..=120.0)
                        .suffix("°"),
                );
                if r.drag_started() {
                    app.acts.push(Act::Begin);
                }
                if r.changed() {
                    app.acts.push(Act::Cmd(Command::SetProtectedSide(
                        id,
                        Some(oni_scene::ProtectedSide {
                            reach_deg: reach,
                            ..side
                        }),
                    )));
                }
                if r.drag_stopped() {
                    app.acts.push(Act::Commit);
                }
                ui.end_row();
            });
            ui.label(
                RichText::new("Marked with the green arrow. Auto-orient again to apply it.")
                    .weak()
                    .small(),
            );
        }
    }
    ui.horizontal(|ui| {
        let on = app.side_pick == Some(SidePick::KeepClean);
        let label = match (on, protected.is_some()) {
            (true, _) => "Click the model…",
            (false, true) => "Mark another side",
            (false, false) => "Mark the side",
        };
        if ui
            .selectable_label(on, label)
            .on_hover_text("Then click the model on the side that should come out clean")
            .clicked()
        {
            app.acts
                .push(Act::PickSide((!on).then_some(SidePick::KeepClean)));
        }
        if protected.is_some() && ui.button("Clear").clicked() {
            app.acts.push(Act::Cmd(Command::SetProtectedSide(id, None)));
        }
    });
}

fn prepare_tools(app: &mut App, ui: &mut egui::Ui) {
    let Some(o) = selected(app) else {
        ui.add_space(8.0);
        ui.label(RichText::new("Select an object first.").color(theme::MUTED));
        return;
    };
    let id = o.id();
    let hollow = o.hollow_state();
    let wall = o.hollow_wall_mm();
    let o_infill = o.infill();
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

    let holes = o.drain_holes().len();
    let ready = o.is_built();
    let manual = o.support_edits().added.len();
    let suppressed = o.support_edits().removed.len();
    let blocked = o.blocked_areas().len();

    use crate::tools::PrepareTool as P;
    let tool = app.prepare_tool;

    if tool == P::Hollow {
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

        if wall.is_some() {
            let infill = o_infill;
            let mut on = infill.is_some();
            let mut v = infill.unwrap_or_default();
            form(ui, "infill", |ui| {
                ui.label("Infill").on_hover_text(
                    "A lattice of struts inside the cavity that braces the thin shell. It also raises \
                     the area of every layer, and with it the peel force, so keep it sparse.",
                );
                ui.checkbox(&mut on, "");
                ui.end_row();
                if on {
                    number(
                        ui,
                        "Cell",
                        "Distance between neighboring struts.",
                        &mut v.cell_mm,
                        2.0..=30.0,
                        " mm",
                    );
                    number(
                        ui,
                        "Strut",
                        "Thickness of a strut.",
                        &mut v.strut_mm,
                        0.3..=5.0,
                        " mm",
                    );
                    ui.label("");
                    ui.label(
                        RichText::new(format!(
                            "about {:.0}% of the cavity solid",
                            v.solid_fraction() * 100.0
                        ))
                        .weak(),
                    );
                    ui.end_row();
                }
            });
            let wanted = on.then_some(v);
            if wanted != infill {
                push_edit(app, ui, Command::SetInfill(id, wanted));
            }
        }
    }

    if tool == P::Drain {
        ui.label(
            RichText::new("Click the model to drill a hole. Click a hole to remove it.")
                .color(theme::MUTED)
                .small(),
        );
        form(ui, "drain", |ui| {
            ui.label("Diameter")
                .on_hover_text("Diameter of newly drilled holes. 2 to 4 mm drains most resins.");
            ui.add(
                egui::DragValue::new(&mut app.drain_diameter_mm)
                    .speed(0.05)
                    .range(0.5..=15.0)
                    .suffix(" mm"),
            );
            ui.end_row();
        });
        if ui
            .add_enabled(ready, egui::Button::new("Suggest holes"))
            .on_hover_text(
                "Drills each hollow at its lowest point and at the far end, and keeps off the \
                 side marked under Orient where it can. Holes you made count.",
            )
            .on_disabled_hover_text("The model is still being built.")
            .clicked()
        {
            app.acts.push(Act::SuggestDrains(id));
        }
        ui.horizontal(|ui| {
            ui.label(format!("{holes} hole(s)"));
            if holes > 0 && ui.button("Remove all").clicked() {
                app.acts.push(Act::Begin);
                for i in (0..holes).rev() {
                    app.acts.push(Act::Cmd(Command::RemoveDrainHole(id, i)));
                }
                app.acts.push(Act::Commit);
            }
        });
    }

    let mut c = cfg;
    if tool == P::Supports {
        support_shape(app, ui, id, &mut c);
    }
    if tool == P::Raft {
        raft_settings(ui, &mut c);
    }
    if !matches!(tool, P::Supports | P::Raft | P::Edit) {
        return;
    }
    if tool == P::Edit {
        let blocking = app.tool == Tool::Block;
        let hints = [
            "Place and change supports by hand".to_string(),
            "Mark where automatic supports may not touch the model".to_string(),
        ];
        let labels = ["Supports", "Block areas"];
        let now = Some(usize::from(blocking));
        if let Some(i) = theme::segmented(ui, "edit-mode", &labels, &hints, now) {
            app.acts
                .push(Act::SetTool([Tool::Supports, Tool::Block][i]));
        }
        let what = if blocking {
            "Click the model to keep automatic supports off that spot. Click the dot in the \
             middle of an area to remove it."
        } else {
            "Click the model to add a support. Click a support to select it; Del removes it."
        };
        ui.label(RichText::new(what).color(theme::MUTED).small());
        if blocking {
            form(ui, "block", |ui| {
                ui.label("Diameter").on_hover_text(
                    "How wide the next area is. Let areas overlap to cover another shape.",
                );
                ui.add(
                    egui::DragValue::new(&mut app.block_diameter_mm)
                        .speed(0.1)
                        .range(1.0..=60.0)
                        .suffix(" mm"),
                );
                ui.end_row();
            });
        }
    }
    if matches!(tool, P::Supports | P::Edit) && blocked > 0 {
        ui.horizontal(|ui| {
            let areas = if blocked == 1 { "area" } else { "areas" };
            ui.label(RichText::new(format!("{blocked} blocked {areas}")).weak())
                .on_hover_text("No automatic support touches the model there");
            if ui.small_button("Remove all").clicked() {
                app.acts
                    .push(Act::Cmd(Command::SetBlockedAreas(id, Vec::new())));
            }
        });
    }
    if c != cfg {
        push_edit(app, ui, Command::SetSupportConfig(id, c));
    }
    ui.horizontal(|ui| {
        let label = if on { "Regenerate" } else { "Generate" };
        if ui.button(label).clicked() {
            app.acts.push(Act::Generate(id));
        }
        if on && ui.button("Clear").clicked() {
            app.acts.push(Act::Cmd(Command::ClearSupports(id)));
        }
        if pending {
            ui.add(egui::Spinner::new().size(12.0));
            ui.label("Generating…");
        }
    });
    if manual + suppressed > 0 {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{manual} placed by hand · {suppressed} removed by hand"
                ))
                .weak(),
            );
            if suppressed > 0
                && ui
                    .small_button("Restore removed")
                    .on_hover_text("Bring back every generated support that was removed by hand")
                    .clicked()
            {
                if let Some(o) = selected(app) {
                    let mut edits = o.support_edits().clone();
                    edits.removed.clear();
                    app.acts.push(Act::Cmd(Command::SetSupportEdits(id, edits)));
                }
            }
        });
    }
    if app.tool == Tool::Supports {
        selected_support(app, ui);
    }
    if let Some((tips, unplaced, outdated)) = built {
        ui.label(format!("{tips} supports"));
        if unplaced > 0 {
            ui.label(
                RichText::new(format!(
                    "{} {unplaced} point(s) left without a support",
                    icon::WARN
                ))
                .color(theme::WARN),
            );
        }
        if let Some((made_for, now)) = app.editor.supports_for_other_layers(id) {
            ui.label(
                RichText::new(format!(
                    "{} Made for {made_for} µm layers, and this plate prints at {now} µm. \
                     Regenerate to fit them.",
                    icon::WARN
                ))
                .color(theme::WARN),
            )
            .on_hover_text(OTHER_LAYERS);
        } else if outdated && !pending {
            ui.label(
                RichText::new("Settings changed since these were generated. Regenerate to apply.")
                    .weak(),
            );
        }
    }
}

/// Why supports made for one layer height may not do for another.
const OTHER_LAYERS: &str =
    "Thinner layers can have small loose pieces that thicker ones don't, so supports are made for \
     one layer height. What you placed or removed by hand stays.";

/// The support being edited with the support tool: its own strength and tip depth.
fn selected_support(app: &mut App, ui: &mut egui::Ui) {
    use crate::tools::Tune;
    use oni_geo::support::SupportStrength;
    section(ui, "Selected support");
    let Some((_, info)) = app.selected_support() else {
        ui.label(RichText::new("Click a support in the view to select it.").weak());
        return;
    };
    let mut tune = Tune::default();
    let (mut begin, mut commit) = (false, false);
    form(ui, "selected-support", |ui| {
        ui.label("Placed");
        ui.label(if info.manual.is_some() {
            "By hand"
        } else {
            "Generated"
        });
        ui.end_row();

        ui.label("Strength").on_hover_text(
            "Thickness of this one support: tip, pillar and foot. \
             Default follows the object's support settings.",
        );
        // "Default" says what the object's setting currently is.
        let default = match selected(app).map(|o| {
            app.presets
                .state(&o.support_cfg().shape(), app.support_origin.get(&o.id()))
        }) {
            Some(crate::presets::PresetState::Is(r)) => format!("Default ({})", r.name()),
            _ => "Default (custom)".to_string(),
        };
        let name =
            |s: Option<SupportStrength>| s.map_or(default.clone(), |s| s.label().to_string());
        egui::ComboBox::from_id_salt("support-strength")
            .selected_text(if info.own_size {
                "Its own size".to_string()
            } else {
                name(info.strength)
            })
            .show_ui(ui, |ui| {
                let choices = std::iter::once(None).chain(SupportStrength::ALL.map(Some));
                for choice in choices {
                    let is = info.strength == choice && !info.own_size;
                    if ui.selectable_label(is, name(choice)).clicked() && !is {
                        tune.strength = Some(choice);
                    }
                }
            });
        ui.end_row();

        ui.label("Tip depth").on_hover_text(
            "How far this tip is buried in the model. Deeper holds better and leaves a larger mark.",
        );
        ui.horizontal(|ui| {
            let mut depth = info.depth_mm.unwrap_or(info.tip.depth_mm);
            let r = ui.add(
                egui::DragValue::new(&mut depth)
                    .speed(0.005)
                    .range(0.05..=1.0)
                    .suffix(" mm")
                    .max_decimals(2),
            );
            begin = r.drag_started();
            commit = r.drag_stopped();
            if r.changed() {
                tune.depth_mm = Some(Some(depth));
            }
            if info.depth_mm.is_some()
                && ui
                    .small_button("↺")
                    .on_hover_text("Back to the depth that goes with its strength")
                    .clicked()
            {
                tune.depth_mm = Some(None);
            }
        });
        ui.end_row();

        ui.label("Tip");
        ui.label(format!(
            "{:.2} mm wide · pillar {:.2} mm",
            info.tip.radius_mm * 2.0,
            info.tip.pillar_radius_mm * 2.0
        ));
        ui.end_row();
    });
    // A drag on the depth is one undo step.
    if begin {
        app.acts.push(Act::Begin);
    }
    if tune != Tune::default() {
        app.acts.push(Act::TuneSupport(tune));
    }
    if commit {
        app.acts.push(Act::Commit);
    }
    if ui
        .button(format!("{} Remove", icon::TRASH))
        .on_hover_text("Remove this support (Del)")
        .clicked()
    {
        app.acts.push(Act::RemoveSupport);
    }
}

/// A numeric row in a settings form.
fn number(
    ui: &mut egui::Ui,
    label: &str,
    hint: &str,
    v: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
) {
    ui.label(label).on_hover_text(hint);
    ui.add(
        egui::DragValue::new(v)
            .speed(0.02)
            .range(range)
            .suffix(suffix)
            .max_decimals(2),
    );
    ui.end_row();
}

fn raft_settings(ui: &mut egui::Ui, c: &mut oni_geo::support::SupportConfig) {
    use oni_geo::support::{Raft, RaftFootprint, RaftStyle};
    let styles = [
        (None, "None"),
        (Some(RaftStyle::Solid), "Solid"),
        (Some(RaftStyle::Grid), "Grid"),
        (Some(RaftStyle::Lip), "Lip"),
        (Some(RaftStyle::Voronoi), "Web"),
    ];
    let current = c.raft.map(|r| r.style);
    form(ui, "raft-form", |ui| {
        ui.label("Type").on_hover_text(
            "A raft under the supports gives the plate something to hold and you something to pry off.",
        );
        egui::ComboBox::from_id_salt("raft-type")
            .selected_text(
                styles
                    .iter()
                    .find(|s| s.0 == current)
                    .map_or("None", |s| s.1),
            )
            .show_ui(ui, |ui| {
                for (style, label) in styles {
                    if ui.selectable_label(current == style, label).clicked() {
                        c.raft = style.map(|style| Raft {
                            style,
                            ..c.raft.unwrap_or_default()
                        });
                    }
                }
            });
        ui.end_row();
        let Some(r) = c.raft.as_mut() else { return };
        ui.label("Outline")
            .on_hover_text("Follow the supports' outline, or a plain rectangle");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut r.footprint, RaftFootprint::Hull, "Fitted");
            ui.selectable_value(&mut r.footprint, RaftFootprint::Rectangle, "Rectangle");
        });
        ui.end_row();
        number(
            ui,
            "Thickness",
            "Height of the raft. About fifteen layers is plenty.",
            &mut r.thickness_mm,
            0.1..=5.0,
            " mm",
        );
        number(
            ui,
            "Margin",
            "How far the raft reaches past the outermost supports.",
            &mut r.margin_mm,
            0.5..=20.0,
            " mm",
        );
        if matches!(r.style, RaftStyle::Grid | RaftStyle::Voronoi) {
            number(
                ui,
                "Cell",
                "Spacing of the bars.",
                &mut r.cell_mm,
                1.0..=20.0,
                " mm",
            );
            number(
                ui,
                "Bar width",
                "Width of each bar.",
                &mut r.wall_mm,
                0.3..=5.0,
                " mm",
            );
        }
        number(
            ui,
            "Edge height",
            "Height of the thin outer edge a scraper slides under. 0 for a square edge.",
            &mut r.edge_height_mm,
            0.0..=2.0,
            " mm",
        );
        number(
            ui,
            "Bevel",
            "Width of the slope from the thin edge up to full thickness.",
            &mut r.bevel_width_mm,
            0.0..=5.0,
            " mm",
        );
    });
}

/// The Shape tab's fields, top to bottom as the parts are.
const SHAPE_LABELS: [&str; 5] = [
    "Tip depth",
    "Tip diameter",
    "Tip length",
    "Pillar diameter",
    "Base diameter",
];

/// The Supports tool: the two choices made before generating (preset and density), then the
/// fine-tuning, a tab at a time: the support's shape, its bracing, and where supports go.
fn support_shape(
    app: &mut App,
    ui: &mut egui::Ui,
    id: ObjectId,
    c: &mut oni_geo::support::SupportConfig,
) {
    let marked = app
        .editor
        .scene()
        .get(id)
        .is_some_and(|o| o.protected_side().is_some());
    use crate::diagram::{self, Legend, Part};
    use oni_geo::support::SupportDensity;

    form(ui, "support-choices", |ui| {
        preset_row(app, ui, id, c);
        ui.label("Density").on_hover_text(
            "How close together the supports stand on a flat underside, whatever their shape: many light \
             supports or a few heavy ones are both sound.",
        );
        let labels = SupportDensity::ALL.map(|d| d.label());
        let hints =
            SupportDensity::ALL.map(|d| format!("Supports about {:.1} mm apart", d.spacing_mm()));
        let now = c
            .density()
            .and_then(|d| SupportDensity::ALL.iter().position(|x| *x == d));
        if let Some(i) = theme::segmented(ui, "support-density", &labels, &hints, now) {
            *c = c.with_density(SupportDensity::ALL[i]);
        }
        ui.end_row();
    });
    ui.add_space(8.0);
    theme::tabs(
        ui,
        "support-tabs",
        &["Shape", "Bracing", "Placement"],
        &mut app.support_tab,
    );
    ui.add_space(10.0);

    let before = *c;
    // Every tab takes the same height, so the buttons below stay put when switching.
    ui.vertical(|ui| {
        // The shape tab has the most rows.
        ui.set_min_height(Legend::height(ui, &SHAPE_LABELS).max(184.0));
        match app.support_tab {
            0 => {
                let mut legend = Legend::new(
                ui,
                "support-shape",
                &SHAPE_LABELS,
            );
                let mut tip_d = c.contact_radius_mm * 2.0;
                let mut pillar_d = c.pillar_radius_mm * 2.0;
                let mut base_d = c.base_radius_mm * 2.0;
                legend.row(ui, Some(Part::TipDepth), true, |ui| {
                    ui.add(mm(&mut c.contact_depth_mm, 0.05..=1.0))
                });
                legend.row(ui, Some(Part::TipDiameter), true, |ui| {
                    ui.add(mm(&mut tip_d, 0.1..=2.0))
                });
                legend.row(ui, Some(Part::TipLength), true, |ui| {
                    ui.add(mm(&mut c.tip_length_mm, 0.5..=10.0))
                });
                legend.row(ui, Some(Part::Pillar), true, |ui| {
                    ui.add(mm(&mut pillar_d, 0.3..=5.0))
                });
                legend.row(ui, Some(Part::Base), true, |ui| {
                    ui.add(mm(&mut base_d, 0.5..=10.0))
                });
                c.contact_radius_mm = tip_d * 0.5;
                c.pillar_radius_mm = pillar_d * 0.5;
                c.base_radius_mm = base_d * 0.5;
                let picture = diagram::shape(&legend, &before);
                legend.finish(ui, picture);
            }
            1 => {
                let mut legend = Legend::new(
                ui,
                "support-bracing",
                &["Bracing", "Diameter", "Brace every", "Brace span"],
            );
                let on = c.bracing.enabled;
                let mut brace_d = c.bracing.radius_mm * 2.0;
                legend.row(ui, None, true, |ui| {
                    ui.checkbox(&mut c.bracing.enabled, "")
                        .on_hover_text("Cross-brace tall neighboring supports so they do not sway")
                });
                legend.row(ui, Some(Part::Brace), on, |ui| {
                    ui.add(mm(&mut brace_d, 0.2..=3.0))
                });
                legend.row(ui, Some(Part::BraceEvery), on, |ui| {
                    ui.add(mm(&mut c.bracing.max_unbraced_height_mm, 1.0..=20.0))
                });
                legend.row(ui, Some(Part::BraceSpan), on, |ui| {
                    ui.add(mm(&mut c.bracing.max_span_mm, 1.0..=20.0))
                });
                c.bracing.radius_mm = brace_d * 0.5;
                let picture = diagram::bracing(&legend, &before);
                legend.finish(ui, picture);
            }
            _ => {
                form(ui, "support-placement", |ui| {
                    ui.label("Spacing").on_hover_text(
                        "Distance between supports on a flat underside: the density as a number, to \
                         fine-tune it. Smaller is denser. Slopes get fewer, and anything sticking \
                         out less than about a third of this holds itself.",
                    );
                    ui.add(
                        egui::DragValue::new(&mut c.point_spacing_mm)
                            .speed(0.05)
                            .range(0.5..=10.0)
                            .suffix(" mm"),
                    );
                    ui.end_row();
                    ui.label("Overhang").on_hover_text(
                        "Faces shallower than this from horizontal get supports. Higher supports \
                         more.",
                    );
                    ui.add(
                        egui::DragValue::new(&mut c.overhang_angle_deg)
                            .speed(0.5)
                            .range(10.0..=80.0)
                            .suffix("°"),
                    );
                    ui.end_row();
                    ui.label("Lift").on_hover_text(
                        "How far the model floats above the plate on its supports: room for the \
                         supports, and for a scraper when taking the print off.",
                    );
                    ui.add(
                        egui::DragValue::new(&mut c.lift_mm)
                            .speed(0.1)
                            .range(0.0..=30.0)
                            .suffix(" mm"),
                    );
                    ui.end_row();
                    ui.label("On model").on_hover_text(
                        "Let supports stand on the model where they cannot reach the plate. Each \
                         one leaves a second mark, so this is off unless you turn it on. Supports \
                         inside a hollow always stand on its floor.",
                    );
                    ui.checkbox(&mut c.allow_on_model, "");
                    ui.end_row();
                    ui.label("Inside hollows").on_hover_text(
                        "Support the roof of a hollowed cavity. Those supports can never be removed.",
                    );
                    ui.checkbox(&mut c.support_internal, "");
                    ui.end_row();
                    ui.label("Size by pull").on_hover_text(
                        "Make a support thicker where the peel is estimated to pull it harder than \
                         its size is good for, up to a Heavy tip. Off: every support has exactly \
                         the sizes set above. Supports you gave a strength keep it either way.",
                    );
                    ui.checkbox(&mut c.size_by_pull, "");
                    ui.end_row();
                    ui.label("Skip marked side").on_hover_text(
                        "Support the side marked to come out clean yourself. No automatic support \
                         touches it, and every spot there that needs one is listed under Issues. \
                         Off: it is supported like the rest, because a mark beats a failed print.",
                    );
                    ui.add_enabled(marked, egui::Checkbox::new(&mut c.skip_marked_side, ""))
                        .on_disabled_hover_text("No side is marked: see Orient in Layout.");
                    ui.end_row();
                });
            }
        }
    });
    ui.add_space(6.0);
}

/// A size in millimeters, as the support legends edit them.
fn mm(v: &mut f32, range: std::ops::RangeInclusive<f32>) -> egui::DragValue<'_> {
    egui::DragValue::new(v)
        .speed(0.01)
        .range(range)
        .suffix(" mm")
        .max_decimals(2)
}

/// The preset: which one these sizes are, one click to save a change, the rest in a menu. A
/// name being typed or a delete being confirmed takes the row below.
fn preset_row(
    app: &mut App,
    ui: &mut egui::Ui,
    id: ObjectId,
    c: &mut oni_geo::support::SupportConfig,
) {
    use crate::presets::{Naming, PresetRef, PresetState};
    use oni_geo::support::SupportStrength;
    let state = app.presets.state(&c.shape(), app.support_origin.get(&id));
    let mut pick: Option<PresetRef> = None;
    ui.label("Preset").on_hover_text(
        "The shape of the supports: tip, pillar, base and bracing. Light, Medium and Heavy are \
         built in. Tune the sizes and save them as a preset of your own to use it in every \
         project.",
    );
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let mine = state.origin_name().filter(|_| state.is_mine());
        ui.menu_button(icon::MORE, |ui| {
            if let PresetState::Modified(r) = &state {
                if r.is_mine() && ui.button(format!("Save “{}”", r.name())).clicked() {
                    app.presets.save(r.name(), c.shape());
                }
                if ui.button(format!("Revert to “{}”", r.name())).clicked() {
                    if let Some(s) = app.presets.shape(r) {
                        *c = c.with_shape(s);
                    }
                }
                ui.separator();
            }
            if ui.button("Save as new preset…").clicked() {
                app.preset_naming = Some(Naming {
                    text: String::new(),
                    renaming: None,
                });
            }
            if let Some(name) = &mine {
                if ui.button(format!("Rename “{name}”…")).clicked() {
                    app.preset_naming = Some(Naming {
                        text: name.clone(),
                        renaming: Some(name.clone()),
                    });
                }
                if ui.button(format!("Delete “{name}”…")).clicked() {
                    app.preset_deleting = Some(name.clone());
                }
            }
        })
        .response
        .on_hover_text("Save, revert, rename or delete presets");
        // The one action a change calls for, in reach.
        match &state {
            PresetState::Modified(r) if r.is_mine() => {
                if theme::accent_small(ui, "Save")
                    .on_hover_text(format!("Overwrite “{}” with these sizes", r.name()))
                    .clicked()
                {
                    app.presets.save(r.name(), c.shape());
                }
            }
            PresetState::Modified(_) | PresetState::Custom => {
                if ui
                    .button("Save as…")
                    .on_hover_text("Keep these sizes as a preset of your own, for every project")
                    .clicked()
                {
                    app.preset_naming = Some(Naming {
                        text: String::new(),
                        renaming: None,
                    });
                }
            }
            PresetState::Is(_) => {}
        }
        egui::ComboBox::from_id_salt("support-preset")
            .width(ui.available_width())
            .truncate()
            .selected_text(state.label())
            .show_ui(ui, |ui| {
                ui.label(RichText::new("Built-in").small().color(theme::MUTED));
                for s in SupportStrength::ALL {
                    let r = PresetRef::Builtin(s);
                    let (pillar, tip, _) = s.radii();
                    if ui
                        .selectable_label(state == PresetState::Is(r.clone()), s.label())
                        .on_hover_text(format!(
                            "Pillars {:.1} mm, tips {:.2} mm across",
                            pillar * 2.0,
                            tip * 2.0
                        ))
                        .clicked()
                    {
                        pick = Some(r);
                    }
                }
                ui.separator();
                ui.label(RichText::new("Yours").small().color(theme::MUTED));
                if app.presets.mine.is_empty() {
                    ui.label(
                        RichText::new("None yet. Change the sizes, then Save as.")
                            .weak()
                            .small(),
                    );
                }
                for p in &app.presets.mine {
                    let r = PresetRef::Mine(p.name.clone());
                    if ui
                        .selectable_label(state == PresetState::Is(r.clone()), &p.name)
                        .clicked()
                    {
                        pick = Some(r);
                    }
                }
            });
    });
    ui.end_row();
    if app.preset_naming.is_some() || app.preset_deleting.is_some() {
        ui.label("");
        preset_prompt(app, ui, id, c);
        ui.end_row();
    }
    if let Some(r) = pick {
        if let Some(shape) = app.presets.shape(&r) {
            *c = c.with_shape(shape);
            app.support_origin.insert(id, r);
        }
    }
}

/// A preset name being typed (Save as, Rename), or a delete being confirmed.
fn preset_prompt(
    app: &mut App,
    ui: &mut egui::Ui,
    id: ObjectId,
    c: &oni_geo::support::SupportConfig,
) {
    use crate::presets::{tidy, PresetRef};
    if let Some(naming) = app.preset_naming.as_mut() {
        let problem = app
            .presets
            .name_problem(&naming.text, naming.renaming.as_deref());
        let mut done: Option<bool> = None;
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut naming.text)
                        .hint_text("Preset name")
                        .char_limit(crate::presets::MAX_NAME)
                        .desired_width(130.0),
                );
                if ui.memory(|m| m.focused().is_none()) {
                    r.request_focus();
                }
                let (enter, escape) = ui.input(|i| {
                    (
                        i.key_pressed(egui::Key::Enter),
                        i.key_pressed(egui::Key::Escape),
                    )
                });
                let label = if naming.renaming.is_some() {
                    "Rename"
                } else {
                    "Save"
                };
                if ui
                    .add_enabled(problem.is_none(), egui::Button::new(label))
                    .clicked()
                    || (r.lost_focus() && enter && problem.is_none())
                {
                    done = Some(true);
                }
                if ui.button("Cancel").clicked() || (r.lost_focus() && escape) {
                    done = Some(false);
                }
            });
            if let Some(p) = problem.filter(|_| !naming.text.trim().is_empty()) {
                ui.label(RichText::new(p).small().color(theme::WARN));
            }
        });
        match done {
            Some(true) => {
                let Some(n) = app.preset_naming.take() else {
                    return;
                };
                match n.renaming {
                    Some(old) => {
                        let new = tidy(&n.text);
                        app.presets.rename(&old, &new);
                        let was = PresetRef::Mine(old);
                        for r in app.support_origin.values_mut() {
                            if *r == was {
                                *r = PresetRef::Mine(new.clone());
                            }
                        }
                    }
                    None => {
                        let r = app.presets.save(&n.text, c.shape());
                        app.support_origin.insert(id, r);
                    }
                }
            }
            Some(false) => app.preset_naming = None,
            None => {}
        }
        return;
    }
    if let Some(name) = app.preset_deleting.clone() {
        ui.horizontal(|ui| {
            ui.label(format!("Delete “{name}”?"));
            if ui
                .button("Delete")
                .on_hover_text("Objects using it keep their sizes")
                .clicked()
            {
                app.presets.remove(&name);
                app.preset_deleting = None;
            }
            if ui.button("Cancel").clicked() {
                app.preset_deleting = None;
            }
        });
    }
}

/// What came along from a Lychee scene and what did not. The status line is no place for it: the
/// supports that are built next write over it.
pub fn lychee_notice(app: &mut App, ctx: &egui::Context) {
    let Some(notes) = app.lychee_notes.clone() else {
        return;
    };
    let mut done = false;
    let close = theme::dialog(
        ctx,
        &mut done,
        theme::Dialog {
            id: "lychee",
            title: "Opened from Lychee",
            width: 460.0,
            body: theme::DialogBody::Scroll,
        },
        |_, ui| {
            let objects = app.editor.scene().objects().iter();
            let building: usize = objects
                .filter(|o| o.supports_pending())
                .map(|o| o.support_edits().added.len())
                .sum();
            if building > 0 {
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::Spinner::new().size(12.0));
                    ui.label(format!(
                        "Building {building} supports. They show up when they are done, which \
                         can take a minute or more for a large model."
                    ));
                });
                ui.add_space(4.0);
            }
            for note in &notes {
                ui.label(note);
                ui.add_space(4.0);
            }
        },
        |done, ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                *done = theme::accent_button(ui, "OK").clicked();
            });
        },
    );
    if close || done {
        app.lychee_notes = None;
    }
}

/// Asks before unsaved work is replaced or the window closes.
pub fn unsaved_prompt(app: &mut App, ctx: &egui::Context, now: f64) {
    if app.pending.is_none() {
        return;
    }
    let mut answer: Option<Option<bool>> = None; // Some(Some(save)) or Some(None) = cancel
    let close = theme::dialog(
        ctx,
        &mut answer,
        theme::Dialog {
            id: "unsaved",
            title: "Unsaved changes",
            width: 420.0,
            body: theme::DialogBody::Scroll,
        },
        |_, ui| {
            ui.label("This project has changes that have not been saved.");
        },
        |answer, ui| {
            if ui.button("Discard").clicked() {
                *answer = Some(Some(false));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::accent_button(ui, "Save").clicked() {
                    *answer = Some(Some(true));
                }
                if ui.button("Cancel").clicked() {
                    *answer = Some(None);
                }
            });
        },
    );
    if close {
        answer = answer.or(Some(None));
    }
    match answer {
        Some(Some(save)) => app.resolve_pending(save, now),
        Some(None) => app.pending = None,
        None => {}
    }
}

/// The simulator's bar under the view: play, scrub, pace and where the print is.
pub fn sim_bar(app: &mut App, ui: &mut egui::Ui) {
    let Some(sim) = &app.sim else { return };
    let (layer, layers, t, total, playing) =
        (sim.layer(), sim.layers(), sim.t, sim.total(), sim.playing);
    let exposure = app
        .job()
        .map(|j| j.settings.layer_exposure_seconds(layer))
        .unwrap_or(0.0);
    egui::Panel::bottom("sim-bar")
        .frame(egui::Frame::NONE.fill(theme::BAR_FILL).inner_margin(6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Simulator").strong());
                let label = if playing {
                    "Pause"
                } else if t >= total {
                    "Play again"
                } else {
                    "Play"
                };
                if ui
                    .add(egui::Button::new(label).min_size(egui::vec2(84.0, 0.0)))
                    .on_hover_text("Space")
                    .clicked()
                {
                    app.acts.push(Act::ToggleSimulation);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").on_hover_text("Esc").clicked() {
                        app.acts.push(Act::StopSimulation);
                    }
                    let mut prefs = app.prefs;
                    egui::ComboBox::from_id_salt("sim-pace")
                        .selected_text(format!("in {}", pace(prefs.sim_play_seconds)))
                        .width(80.0)
                        .show_ui(ui, |ui| {
                            for s in crate::sim::PLAY_SECONDS {
                                ui.selectable_value(&mut prefs.sim_play_seconds, s, pace(s));
                            }
                        })
                        .response
                        .on_hover_text("How long playing the whole print takes");
                    if prefs != app.prefs {
                        app.acts.push(Act::SetPrefs(prefs));
                    }
                    ui.label(format!(
                        "Layer {} of {layers} · {} of {} · lit {exposure:.1} s",
                        layer + 1,
                        duration(t),
                        duration(total)
                    ));
                    // The scrubber takes what is left in the middle.
                    let mut at = layer + 1;
                    ui.spacing_mut().slider_width = (ui.available_width() - 16.0).max(80.0);
                    if ui
                        .add(egui::Slider::new(&mut at, 1..=layers.max(1)).show_value(false))
                        .changed()
                    {
                        app.acts
                            .push(Act::StepLayer(at as i32 - (layer + 1) as i32));
                    }
                });
            });
        });
}

fn pace(seconds: f32) -> String {
    if seconds >= 60.0 {
        format!("{:.0} min", seconds / 60.0)
    } else {
        format!("{seconds:.0} s")
    }
}

/// The source of this program, as the license notices link to it.
const SOURCE_URL: &str = env!("CARGO_PKG_REPOSITORY");

/// Who made OniSlicer, its license and where its source is: the Appropriate Legal Notices
/// the AGPL (section 5d) asks an interactive program to show, with the license text itself.
pub fn about_window(app: &mut App, ctx: &egui::Context) {
    if !app.show_about {
        return;
    }
    let mut done = false;
    let close = theme::dialog(
        ctx,
        &mut done,
        theme::Dialog {
            id: "about",
            title: "About OniSlicer",
            width: 520.0,
            body: theme::DialogBody::Scroll,
        },
        |_, ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon::BRAND).size(28.0).color(theme::ACCENT));
                ui.vertical(|ui| {
                    ui.label(RichText::new("OniSlicer").size(18.0).strong());
                    ui.label(
                        RichText::new(format!(
                            "Version {} · an MSLA resin slicer",
                            env!("CARGO_PKG_VERSION")
                        ))
                        .color(theme::MUTED),
                    );
                });
            });
            ui.add_space(10.0);
            ui.label("Copyright (C) 2026 The OniSlicer contributors");
            ui.add_space(6.0);
            ui.label(
                "OniSlicer is free software: you can redistribute it and/or modify it under \
                 the terms of the GNU Affero General Public License as published by the Free \
                 Software Foundation, either version 3 of the License, or (at your option) any \
                 later version.",
            );
            ui.add_space(6.0);
            ui.label(
                "It is distributed in the hope that it will be useful, but WITHOUT ANY \
                 WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR \
                 A PARTICULAR PURPOSE. See the license for more details.",
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "A modified version must keep \"Based on OniSlicer\" and a link to this \
                     source, mark itself as modified, and use its own name and logo (additional \
                     terms in NOTICE).",
                )
                .color(theme::MUTED),
            );
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.hyperlink_to("Source code", SOURCE_URL);
                ui.label(RichText::new("·").color(theme::MUTED));
                ui.hyperlink_to(
                    "GNU AGPL, version 3",
                    "https://www.gnu.org/licenses/agpl-3.0.html",
                );
            });
            ui.add_space(6.0);
            egui::CollapsingHeader::new("License text")
                .id_salt("about-license")
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(include_str!("../../../LICENSE"))
                            .monospace()
                            .small(),
                    );
                });
        },
        |done, ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::accent_button(ui, "Close").clicked() {
                    *done = true;
                }
            });
        },
    );
    if close || done {
        app.show_about = false;
    }
}

/// How the app behaves: the user's preferences.
pub fn prefs_window(app: &mut App, ctx: &egui::Context) {
    if !app.show_prefs {
        return;
    }
    let mut prefs = app.prefs;
    let mut done = false;
    let close = theme::dialog(
        ctx,
        &mut prefs,
        theme::Dialog {
            id: "preferences",
            title: "Preferences",
            width: 480.0,
            body: theme::DialogBody::Scroll,
        },
        |prefs, ui| {
            let prefs: &mut crate::app::Prefs = prefs;
            section(ui, "View");
            ui.checkbox(
                &mut prefs.invert_orbit_y,
                "Turn the view the other way when dragging up and down",
            );
            ui.checkbox(&mut prefs.invert_zoom, "Zoom the other way when scrolling");
            ui.checkbox(&mut prefs.soft_shading, "Soft shading in the 3D view")
                .on_hover_text(
                    "Light from above and to the side, darker undersides and an amber rim around \
                     the selected object. Off: flat light from where you look.",
                );
            ui.checkbox(
                &mut prefs.show_frame_stats,
                "Show frame times in the 3D view",
            )
            .on_hover_text(
                "For measuring: how long frames take, how much of that is the app and the 3D \
                     view, and how many triangles it draws. Drag or orbit while reading it; \
                     the view only redraws when something changes.",
            );
            section(ui, "Work");
            ui.checkbox(
                &mut prefs.auto_check,
                "Check for islands, traps, suction cups and collisions after every change",
            )
            .on_hover_text(
                "Slicing never waits for this. Off: the plate is checked when you ask in the Issues \
                 panel. Slicing looks for islands either way.",
            );
            ui.checkbox(&mut prefs.follow_slice, "Show the layers while slicing")
                .on_hover_text(
                    "Opens the layer view when a slice starts and follows it. Off: click the \
                     progress at the bottom right to do the same.",
                );
            form(ui, "prefs-work", |ui| {
                ui.label("Auto-orient").on_hover_text(
                "How many orientations auto-orient tries. Thorough can take a few seconds on a large model.",
            );
                use oni_scene::OrientQuality as Q;
                let name = |q: Q| match q {
                    Q::Fast => "Fast",
                    Q::Balanced => "Balanced",
                    Q::Thorough => "Thorough",
                };
                egui::ComboBox::from_id_salt("prefs-orient")
                    .selected_text(name(prefs.orient_quality))
                    .show_ui(ui, |ui| {
                        for q in [Q::Fast, Q::Balanced, Q::Thorough] {
                            ui.selectable_value(&mut prefs.orient_quality, q, name(q));
                        }
                    });
                ui.end_row();
            });
            section(ui, "Starting up");
            ui.checkbox(&mut prefs.reopen_last, "Open the most recent project");
            ui.add_enabled(
                !prefs.reopen_last,
                egui::Checkbox::new(
                    &mut prefs.offer_last,
                    "Offer the most recent project on an empty plate",
                ),
            );
        },
        |_, ui| {
            ui.label(
                RichText::new("Changes apply at once.")
                    .color(theme::MUTED)
                    .small(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::accent_button(ui, "Done").clicked() {
                    done = true;
                }
            });
        },
    );
    if close || done {
        app.show_prefs = false;
    }
    if prefs != app.prefs {
        app.acts.push(Act::SetPrefs(prefs));
    }
}

/// What is wrong with the plate, before a slice: the user decides, but always sees it first.
pub fn slice_prompt(app: &mut App, ctx: &egui::Context) {
    let Some(concerns) = app.slice_concerns.clone() else {
        return;
    };
    let blocked = concerns.iter().any(|c| c.blocks);
    let mut answer = None;
    let close = theme::dialog(
        ctx,
        &mut answer,
        theme::Dialog {
            id: "slice-concerns",
            title: if blocked {
                "This does not fit the printer"
            } else {
                "Before you slice"
            },
            width: 480.0,
            body: theme::DialogBody::Scroll,
        },
        |_, ui| {
            for c in &concerns {
                let color = if c.blocks { theme::DANGER } else { theme::WARN };
                ui.label(RichText::new(format!("{} {}", icon::WARN, c.text)).color(color));
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(if blocked {
                    "Lower, tilt or scale what is too tall, then slice again."
                } else {
                    "What the checks found is listed under Issues, with a Fix where there is one."
                })
                .color(theme::MUTED),
            );
        },
        |answer, ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !blocked && theme::accent_button(ui, "Slice anyway").clicked() {
                    *answer = Some(Act::SliceAnyway);
                }
                if ui.button("Cancel").clicked() {
                    *answer = Some(Act::CancelSlice);
                }
            });
        },
    );
    if close {
        answer = answer.or(Some(Act::CancelSlice));
    }
    app.acts.extend(answer);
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
    let scene = app.editor.scene();
    // With more than one plate, everything here is about the current one.
    let plate_no = (scene.plates().len() > 1)
        .then(|| scene.plate_number(app.editor.plate()))
        .flatten();
    match plate_no {
        Some(n) => section(ui, &format!("Print job · plate {n}")),
        None => section(ui, "Print job"),
    }
    let job = app.job();
    match &job {
        Ok(j) => {
            let (layers, seconds) = app.print_time(j);
            let ml = app.volume_ml();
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
                // The full origin is long; the part that matters fits, the rest is on hover.
                ui.label(RichText::new("Settings").color(theme::MUTED));
                ui.label(j.row.provenance.label())
                    .on_hover_text(j.origin.clone());
                ui.end_row();
                row(
                    ui,
                    "Exposure",
                    format!("{:.2} s", j.settings.exposure.normal_s),
                );
            });
            section(ui, "Estimate");
            form(ui, "job-estimate", |ui| {
                let row = |ui: &mut egui::Ui, k: &str, hint: &str, v: String| {
                    ui.label(RichText::new(k).color(theme::MUTED))
                        .on_hover_text(hint);
                    ui.label(v);
                    ui.end_row();
                };
                row(
                    ui,
                    "Resin",
                    "Cured resin: the models less their cavities, plus infill, supports and rafts. \
                     What drips off and stays in the vat is not counted.",
                    format!("{ml:.1} ml"),
                );
                if j.resin.density_g_ml > 0.0 {
                    row(
                        ui,
                        "Weight",
                        "Volume times the resin's density.",
                        format!("{:.0} g", ml * j.resin.density_g_ml),
                    );
                }
                if j.resin.price_per_liter > 0.0 {
                    row(
                        ui,
                        "Cost",
                        "Volume times the resin's price per liter.",
                        format!("{:.2}", ml / 1000.0 * j.resin.price_per_liter),
                    );
                }
                row(ui, "Layers", "", layers.to_string());
                row(
                    ui,
                    "Print time",
                    "Exposure, waits and the printer's own motion for every layer.",
                    duration(seconds),
                );
            });
            section(ui, "Output");
            form(ui, "job-output", |ui| {
                ui.label(RichText::new("Format").color(theme::MUTED))
                    .on_hover_text(
                        "The file format written. Newer ChiTu boards need the encrypted .ctb.",
                    );
                egui::ComboBox::from_id_salt("output-format")
                    .selected_text(j.format.display_name())
                    .show_ui(ui, |ui| {
                        use oni_types::FormatId as F;
                        for f in [F::Goo, F::Ctb, F::CtbEncrypted, F::NanoDlp, F::Svg] {
                            let mut text = f.display_name().to_string();
                            if f == j.printer.default_format {
                                text += " (this printer's)";
                            }
                            if ui.selectable_label(f == j.format, text).clicked() && f != j.format {
                                app.acts.push(Act::SetFormat(Some(f)));
                            }
                        }
                    });
                ui.end_row();
                ui.label(RichText::new("Name").color(theme::MUTED))
                    .on_hover_text(
                        "Start of the suggested file name. Printer, resin, layer height and print \
                     time are added to it, and the plate when there are several. Left empty, \
                     each plate is named by its number.",
                    );
                let placeholder = app.default_name_of(app.editor.plate());
                ui.add(
                    egui::TextEdit::singleline(&mut app.name_prefix)
                        .hint_text(placeholder)
                        .desired_width(150.0),
                );
                ui.end_row();
            });
            let name = app.output_name(j);
            // A file name has no spaces to wrap at: shown shortened, in full on hover, so it
            // never widens the panel.
            ui.add(
                egui::Label::new(
                    RichText::new(format!("Saves as {name}"))
                        .color(theme::MUTED)
                        .small(),
                )
                .truncate(),
            )
            .on_hover_text(name);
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
    let hits = count(|k| matches!(k, IssueKind::Collision { .. }));
    let (islands, traps, cups) = (
        count(|k| matches!(k, IssueKind::Island { .. })),
        count(|k| matches!(k, IssueKind::Trap { .. })),
        count(|k| matches!(k, IssueKind::Cup { .. })),
    );
    if !app.editor.is_plate_checked(app.editor.plate()) {
        if app.editor.checks_held() {
            ui.label(RichText::new("Paused while slicing.").weak());
        } else if app.editor.wants_checks() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0));
                ui.label("Checking the plate…");
            });
            ui.label(RichText::new("You can slice without waiting for this.").weak());
        } else {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Not checked.").weak());
                if ui.button("Check now").clicked() {
                    app.acts.push(Act::CheckNow);
                }
            });
        }
    } else if issues.is_empty() {
        ui.label(
            RichText::new(format!(
                "{} No islands, traps, collisions or serious suction cups",
                icon::OK
            ))
            .color(theme::OK),
        );
    }
    for (n, what, bad) in [
        (islands, "island(s): parts that would print detached", true),
        (traps, "resin trap(s): sealed voids that cannot drain", true),
        (hits, "collision(s): models that run into each other", false),
        (
            cups,
            "suction cup(s): hollows that pull on every peel",
            false,
        ),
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
    } else if app.slice_wanted {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(12.0));
            ui.label("Finishing supports and hollowing, then slicing…");
            if ui.button("Cancel").clicked() {
                app.acts.push(Act::CancelSlice);
            }
        });
    } else {
        let ready = job.is_ok() && !app.editor.plate_is_empty();
        let label = match plate_no {
            Some(n) => format!("Slice plate {n}…"),
            None => "Slice…".to_string(),
        };
        if theme::primary_button(ui, &label, ready).clicked() {
            app.acts.push(Act::Slice);
        }
        if plate_no.is_some()
            && ui
                .button("Slice all plates…")
                .on_hover_text(
                    "Every plate with something on it, each with its own resin and layer \
                     height, to a file of its own in one folder",
                )
                .clicked()
        {
            app.acts.push(Act::SliceAll);
        }
        if islands + traps + hits > 0 {
            ui.label(
                RichText::new("The plate has issues (see Issues). You can still slice.").weak(),
            );
        }
        if ui
            .add_enabled(
                ready && app.sim.is_none(),
                egui::Button::new("Simulate the print"),
            )
            .on_hover_text(
                "Play the print back layer by layer, at the pace of the real print, \
                 hanging from the plate as it does in the printer",
            )
            .clicked()
        {
            app.acts.push(Act::Simulate);
        }
    }
    if let Some(last) = &app.last_slice {
        ui.add_space(4.0);
        ui.label(RichText::new(last).weak());
    }
}

/// A folded sidebar: a thin strip with a button to open it again, and whatever `more` adds.
fn folded(
    app: &mut App,
    ui: &mut egui::Ui,
    panel: egui::Panel,
    open_icon: &str,
    hint: &str,
    left: bool,
    more: impl FnOnce(&mut App, &mut egui::Ui),
) {
    panel
        .exact_size(44.0)
        .resizable(false)
        .frame(
            egui::Frame::NONE
                .fill(theme::PANEL)
                .inner_margin(egui::Margin::symmetric(4, 10)),
        )
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(4.0);
                if ui.small_button(open_icon).on_hover_text(hint).clicked() {
                    let mut prefs = app.prefs;
                    if left {
                        prefs.left_collapsed = false;
                    } else {
                        prefs.right_collapsed = false;
                    }
                    app.acts.push(Act::SetPrefs(prefs));
                }
                more(app, ui);
            });
        });
}

/// The button at the top of an open sidebar that folds it away.
fn fold_button(app: &mut App, ui: &mut egui::Ui, icon: &str, left: bool) {
    ui.with_layout(
        egui::Layout::top_down(if left {
            egui::Align::RIGHT
        } else {
            egui::Align::LEFT
        }),
        |ui| {
            if ui
                .small_button(icon)
                .on_hover_text("Fold this panel away. Tab hides everything but the view.")
                .clicked()
            {
                let mut prefs = app.prefs;
                if left {
                    prefs.left_collapsed = true;
                } else {
                    prefs.right_collapsed = true;
                }
                app.acts.push(Act::SetPrefs(prefs));
            }
        },
    );
}

/// The right panel: what is on the plate, and what is wrong with it.
pub fn plate(app: &mut App, ui: &mut egui::Ui) {
    if app.prefs.right_collapsed {
        // Folded, the panel still says when the plate has problems.
        return folded(
            app,
            ui,
            egui::Panel::right("plate-folded"),
            icon::CARET_DOUBLE_LEFT,
            "Objects and issues",
            false,
            |app, ui| {
                let issues = app.issues();
                if issues.is_empty() {
                    return;
                }
                let bad = issues
                    .iter()
                    .any(|i| matches!(i.kind, IssueKind::Island { .. } | IssueKind::Trap { .. }));
                let color = if bad { theme::DANGER } else { theme::WARN };
                ui.add_space(6.0);
                ui.label(RichText::new(icon::WARN).color(color))
                    .on_hover_text(format!("{} issue(s) on the plate", issues.len()));
                ui.label(RichText::new(issues.len().to_string()).color(color).small());
            },
        );
    }
    egui::Panel::right("plate")
        .min_size(260.0)
        .default_size(320.0)
        .frame(
            egui::Frame::NONE
                .fill(theme::CARD)
                .inner_margin(egui::Margin::symmetric(14, 10)),
        )
        .show(ui, |ui| {
            fold_button(app, ui, icon::CARET_DOUBLE_RIGHT, false);
            section(ui, "Objects");
            objects(app, ui);
            section(ui, "Issues");
            issues(app, ui);
        });
}

fn objects(app: &mut App, ui: &mut egui::Ui) {
    if app.editor.plate_is_empty() {
        ui.label(RichText::new("Nothing on the plate yet.").weak());
        return;
    }
    let selection = app.editor.selection();
    // Collected first: the rows below push acts and edit the rename buffer.
    let rows: Vec<(ObjectId, String, bool, bool, bool)> = app
        .editor
        .plate_objects()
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
    let plates = app.editor.scene().plates().to_vec();
    let current = app.editor.plate();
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
                    let shown = if name.chars().count() > 22 {
                        format!("{}…", name.chars().take(21).collect::<String>())
                    } else {
                        name.clone()
                    };
                    let row = ui
                        .selectable_label(selection == Some(id), format!("{} {shown}", icon::SHAPE))
                        .on_hover_text(format!("{name}\nDouble-click to rename"));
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
                        if ui
                            .add(
                                egui::Button::new("Duplicate")
                                    .shortcut_text(ui.ctx().format_shortcut(&keys::DUPLICATE)),
                            )
                            .clicked()
                        {
                            app.acts.push(Act::Duplicate(id, 1));
                            ui.close();
                        }
                        if ui.button("Duplicate to a new plate").clicked() {
                            app.acts.push(Act::DuplicateToNewPlate(id));
                            ui.close();
                        }
                        if ui.button("Remove").clicked() {
                            app.acts.push(Act::Cmd(Command::Remove(id)));
                            ui.close();
                        }
                        ui.menu_button("Move to plate", |ui| {
                            for (i, plate) in plates.iter().copied().enumerate() {
                                if plate == current {
                                    continue;
                                }
                                if ui.button(format!("Plate {}", i + 1)).clicked() {
                                    app.acts.push(Act::MoveToPlate(id, plate));
                                    ui.close();
                                }
                            }
                            if ui.button("A new plate").clicked() {
                                app.acts.push(Act::MoveToNewPlate(id));
                                ui.close();
                            }
                        });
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
                        if !clean
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(icon::REPAIR).color(theme::WARN),
                                    )
                                    .small(),
                                )
                                .on_hover_text(
                                    "This mesh has holes or bad edges and may slice wrong. \
                                     Click to repair it.",
                                )
                                .clicked()
                        {
                            app.acts.push(Act::Repair(id));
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
    if let [(_, (made_for, now)), rest @ ..] = &app.for_other_layers()[..] {
        // Copies and objects from other plates can each have a height of their own.
        let made_for = if rest.iter().all(|(_, (um, _))| um == made_for) {
            format!("{made_for} µm")
        } else {
            "other".to_string()
        };
        ui.label(
            RichText::new(format!(
                "{} Supports here were made for {made_for} layers, and this plate prints at \
                 {now} µm.",
                icon::WARN
            ))
            .color(theme::WARN),
        )
        .on_hover_text(OTHER_LAYERS);
        if ui.button("Regenerate them").clicked() {
            app.acts.push(Act::RegenerateForLayers);
        }
        ui.separator();
    }
    let issues = app.issues();
    if issues.is_empty() {
        let text = if app.editor.plate_is_empty() {
            "Checks run on their own once there is something to check."
        } else if app.editor.is_plate_checked(app.editor.plate()) {
            "Nothing found."
        } else if app.editor.checks_held() {
            "Paused while slicing."
        } else if app.editor.wants_checks() {
            "Checking…"
        } else {
            "Not checked. Automatic checks are off in Preferences."
        };
        ui.label(RichText::new(text).weak());
        if !app.editor.wants_checks()
            && !app.editor.is_plate_checked(app.editor.plate())
            && ui.button("Check now").clicked()
        {
            app.acts.push(Act::CheckNow);
        }
        small_cups(app, ui);
        return;
    }
    if app.editor.print_grid().is_none() {
        ui.label(
            RichText::new("Choose a printer and resin to measure islands at print resolution.")
                .color(theme::WARN)
                .small(),
        );
    }
    // One row per finding: what it is, where and how big, and what to do about it.
    let row = |app: &mut App,
               ui: &mut egui::Ui,
               i: usize,
               issue: &crate::app::Issue,
               name: String| {
        let (color, detail, fix) = match issue.kind {
            IssueKind::Unreached => (
                theme::WARN,
                format!("at {:.1} mm", issue.pos.z),
                "Add a support on the surface at this spot",
            ),
            IssueKind::Overloaded => (theme::WARN, format!("at {:.1} mm", issue.pos.z), ""),
            IssueKind::Island { layer, area_mm2 } => (
                theme::DANGER,
                match (layer, area_mm2) {
                    (Some(l), Some(a)) => format!("layer {} · {a:.2} mm²", l + 1),
                    _ => format!("at {:.1} mm", issue.pos.z),
                },
                "Add a support on the surface at this spot",
            ),
            IssueKind::Trap { volume_mm3 } => (
                theme::DANGER,
                format!("{:.1} ml", volume_mm3 / 1000.0),
                "Drill a drain hole into it by the shortest way from outside, \
                 with the diameter set under Drain holes",
            ),
            IssueKind::Collision { .. } => (
                theme::WARN,
                format!("layer {}", app.layer_at(app.editor.plate(), issue.pos.z)),
                "",
            ),
            IssueKind::WeakBase { area_mm2, .. } => (
                theme::WARN,
                format!("{area_mm2:.1} mm²"),
                // Without supports there is nothing to put a raft under.
                match app.editor.scene().get(issue.object) {
                    Some(o) if o.supports_on() && o.support_cfg().raft.is_none() => {
                        "Put a raft under its supports"
                    }
                    _ => "",
                },
            ),
            IssueKind::Cup { area_mm2 } => (
                theme::WARN,
                format!("{area_mm2:.0} mm²"),
                "Sealed while it prints, so every peel pulls a vacuum in it. Drill a vent hole \
                 on the plate side, with the diameter set under Drain holes",
            ),
        };
        ui.horizontal(|ui| {
            let on = app.focused_issue == Some(i);
            if ui
                .selectable_label(on, RichText::new(name).color(color))
                .on_hover_text("Show in the view")
                .clicked()
            {
                app.acts.push(Act::FocusIssue(i));
            }
            ui.label(RichText::new(detail).color(theme::MUTED).small());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !fix.is_empty() && ui.small_button("Fix").on_hover_text(fix).clicked() {
                    app.acts.push(Act::FixIssue(i));
                }
            });
        });
        if let IssueKind::WeakBase {
            layer,
            layer_area_mm2,
            ..
        } = issue.kind
        {
            let why = format!(
                "On the plate, for {layer_area_mm2:.0} mm² at layer {}",
                layer + 1
            );
            ui.label(RichText::new(why).color(theme::MUTED).small())
                    .on_hover_text(
                        "Every layer is pulled off the film, and what stands on the plate has to \
                         hold against that. This is little for a layer of that size, more so when \
                         the layer is off to one side. Give it supports with a raft, or turn it onto \
                         a larger flat side. It is an estimate: a well leveled, rough plate holds \
                         more.",
                    );
        }
        // Which two, on a line of its own: the names are the user's and can be long.
        if let IssueKind::Collision { with } = issue.kind {
            let name = |id| app.editor.scene().get(id).map_or("", |o| o.name());
            let both = format!("{} and {}", name(issue.object), name(with));
            ui.add(egui::Label::new(RichText::new(&both).color(theme::MUTED).small()).truncate())
                .on_hover_text(format!(
                    "{both} share the same space here. Supports and rafts are left out, as far as \
                     they can be told from the model: a very thick one may still count."
                ));
        }
    };
    egui::ScrollArea::vertical()
        .id_salt("issues")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // What will fail the print comes first, each on its own row.
            for (i, issue) in issues.iter().enumerate() {
                let name = match issue.kind {
                    IssueKind::Unreached | IssueKind::Overloaded => continue,
                    IssueKind::Island { .. } => format!("{} Island", icon::WARN),
                    IssueKind::Trap { .. } => format!("{} Resin trap", icon::WARN),
                    IssueKind::Cup { .. } => format!("{} Suction cup", icon::WARN),
                    IssueKind::Collision { .. } => format!("{} Collision", icon::WARN),
                    IssueKind::WeakBase { .. } => format!("{} Weak hold", icon::WARN),
                };
                row(app, ui, i, issue, name);
            }
            // These are many and alike: one line each kind, opened on demand, so they never bury
            // the rows above.
            let alike = [
                (
                    IssueKind::Unreached,
                    ("point", "points"),
                    "left without a support",
                    "Overhangs the generator wanted to hold but found no clear way to, or that \
                     are in an area you blocked or on the side you do yourself. They may sag; \
                     islands above are what will detach.",
                ),
                (
                    IssueKind::Overloaded,
                    ("support", "supports"),
                    "likely too weak",
                    "The peel is estimated to pull these harder than their tip is good for. Place \
                     more beside them, or use a denser spacing.",
                ),
            ];
            for (kind, (one, many), what, why) in alike {
                let count = issues.iter().filter(|i| i.kind == kind).count();
                if count == 0 {
                    continue;
                }
                let noun = if count == 1 { one } else { many };
                egui::CollapsingHeader::new(
                    RichText::new(format!("{count} {noun} {what}")).color(theme::WARN),
                )
                .id_salt(one)
                .show(ui, |ui| {
                    ui.label(RichText::new(why).color(theme::MUTED).small());
                    let of_kind = issues.iter().enumerate().filter(|(_, i)| i.kind == kind);
                    for (n, (i, issue)) in of_kind.enumerate() {
                        let name = if kind == IssueKind::Unreached {
                            "Point"
                        } else {
                            "Support"
                        };
                        row(app, ui, i, issue, format!("{name} {}", n + 1));
                    }
                });
            }
            small_cups(app, ui);
        });
}

/// The suction cups too small to matter: only mentioned, and listed when asked for.
fn small_cups(app: &mut App, ui: &mut egui::Ui) {
    let n = app.small_cup_count();
    if n == 0 {
        return;
    }
    ui.add_space(4.0);
    let text = match (app.small_cups, n) {
        (true, _) => "Hide small suction cups".to_string(),
        (false, 1) => "Show 1 small suction cup".to_string(),
        (false, n) => format!("Show {n} small suction cups"),
    };
    if ui
        .button(RichText::new(text).weak())
        .on_hover_text(
            "Hollows under 100 mm² that are sealed while they print. These rarely matter.",
        )
        .clicked()
    {
        app.acts.push(Act::ShowSmallCups(!app.small_cups));
    }
}
