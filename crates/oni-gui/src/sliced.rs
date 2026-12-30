// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a finished slice found, on a card that stays until it is closed.
//!
//! A slice does not wait for the checks. The islands on the card come from the slice itself, which
//! looks at every layer it writes; resin traps come from the background checks, which carry on once
//! the slice is done.

use crate::app::{Act, App, IssueKind, Sliced};
use crate::theme::{self, icon};
use egui::RichText;
use oni_core::PrintIsland;
use oni_scene::PlateId;
use std::path::PathBuf;

/// Everything written since Slice was last chosen.
pub struct SliceReport {
    /// The project it was sliced from (`App::document`): another one has nothing to do with it.
    pub document: u64,
    pub plates: Vec<SlicedPlate>,
    /// The island last gone to: which plate of the report, and which of its islands.
    pub at: Option<(usize, usize)>,
}

pub struct SlicedPlate {
    pub plate: PlateId,
    /// The plate as it was sliced.
    pub of: Sliced,
    pub path: PathBuf,
    pub layers: u32,
    pub layer_height_um: u32,
    pub islands: Vec<PrintIsland>,
}

/// What is known about resin traps on a plate of the report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Traps {
    Found(usize),
    /// The check is still running.
    Checking,
    /// Automatic checks are off.
    NotChecked,
    /// The plate has changed since: the checks are about something else now.
    Changed,
}

impl App {
    /// The report to show: of this project, and not while the next slice is running.
    pub fn shown_report(&self) -> Option<&SliceReport> {
        self.slice_report
            .as_ref()
            .filter(|r| self.slice.is_none() && self.sim.is_none() && r.document == self.document())
    }

    pub fn traps_after(&self, p: &SlicedPlate) -> Traps {
        if self.as_sliced(p.plate) != p.of {
            return Traps::Changed;
        }
        let checked = |o: &oni_scene::Object| o.mesh().is_empty() || o.voids().is_some();
        if self.editor.scene().on_plate(p.plate).all(checked) {
            Traps::Found(self.traps_on(p.plate).count())
        } else if self.editor.wants_checks() {
            Traps::Checking
        } else {
            Traps::NotChecked
        }
    }
}

pub const CARD: &str = "slice-card";

/// Where a card goes at the top of the view: beside the plates, or under them when there is no
/// room.
pub fn card_top(ctx: &egui::Context, view: egui::Rect) -> f32 {
    let last = |id| ctx.memory(|m| m.area_rect(id));
    let half = last(egui::Id::new(CARD)).map_or(0.0, |r: egui::Rect| r.width() * 0.5);
    match last(egui::Id::new(crate::view3d::PLATE_STRIP)) {
        Some(strip) if strip.right() + 8.0 > view.center().x - half => strip.bottom() + 8.0,
        _ => view.top() + 12.0,
    }
}

/// The card itself, over either view.
pub fn card(app: &mut App, ui: &mut egui::Ui, view: egui::Rect) {
    let Some(report) = app.shown_report() else {
        return;
    };
    let mut acts = Vec::new();
    let many = report.plates.len() > 1;
    let traps: Vec<Traps> = report.plates.iter().map(|p| app.traps_after(p)).collect();
    let islands: usize = report.plates.iter().map(|p| p.islands.len()).sum();
    let width = 340.0f32.min(view.width() - 32.0).max(180.0);
    egui::Area::new(egui::Id::new(CARD))
        .fixed_pos(egui::pos2(view.center().x, card_top(ui.ctx(), view)))
        .pivot(egui::Align2::CENTER_TOP)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Slice finished").strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            acts.push(Act::CloseSliceReport);
                        }
                        if !app.view2d && ui.button("View layers").clicked() {
                            acts.push(Act::ViewSliced);
                        }
                    });
                });
                let wrote = match report.plates.as_slice() {
                    [one] => format!(
                        "{} · {} layers",
                        one.path.file_name().unwrap_or_default().to_string_lossy(),
                        one.layers
                    ),
                    all => format!("{} files written", all.len()),
                };
                ui.add(
                    egui::Label::new(RichText::new(wrote).color(theme::MUTED).small()).truncate(),
                );

                if islands == 0 {
                    ui.label(RichText::new(format!("{} No islands", icon::OK)).color(theme::OK));
                } else {
                    let noun = if islands == 1 { "island" } else { "islands" };
                    ui.label(
                        RichText::new(format!("{} {islands} {noun} found", icon::WARN))
                            .color(theme::DANGER),
                    )
                    .on_hover_text(
                        "Parts that start with nothing under them. They print detached and end \
                         up in the vat. The file has been written with them in it.",
                    );
                    list(app, ui, report, &traps, many, &mut acts);
                }
                for (p, t) in report.plates.iter().zip(&traps) {
                    trap_line(app, ui, p, *t, many, &mut acts);
                    if *t != Traps::Changed {
                        collision_line(app, ui, p, &mut acts);
                        let weak = app.weakly_held_on(p.plate);
                        if !weak.is_empty() {
                            let text = crate::app::weak_line(&weak);
                            ui.label(
                                RichText::new(format!("{} {text}", icon::WARN)).color(theme::WARN),
                            )
                            .on_hover_text("See Issues for where");
                        }
                    }
                }
                if traps.contains(&Traps::Changed) {
                    ui.label(
                        RichText::new(
                            "The plate has changed since. Slice again to see how it is now.",
                        )
                        .color(theme::MUTED)
                        .small(),
                    );
                }
            });
        });
    app.acts.extend(acts);
}

/// Every island as a row that goes to its layer.
fn list(
    app: &App,
    ui: &mut egui::Ui,
    report: &SliceReport,
    traps: &[Traps],
    many: bool,
    acts: &mut Vec<Act>,
) {
    let rows: Vec<(usize, usize)> = (0..report.plates.len())
        .flat_map(|p| (0..report.plates[p].islands.len()).map(move |i| (p, i)))
        .collect();
    let height = ui.spacing().interact_size.y;
    // The half row says there are more. Fewer in a low window, which has the layer to show too.
    let rows_shown = if ui.ctx().content_rect().height() < 800.0 {
        2.5
    } else {
        4.5
    };
    egui::ScrollArea::vertical()
        .id_salt("sliced-islands")
        .max_height(rows_shown * (height + ui.spacing().item_spacing.y))
        .auto_shrink([false, true])
        .show_rows(ui, height, rows.len(), |ui, seen| {
            for &(p, i) in &rows[seen] {
                let plate = &report.plates[p];
                let island = &plate.islands[i];
                let mut name = format!("Layer {}", island.layer + 1);
                if many {
                    name = format!("{}, {}", app.plate_name(plate.plate), name.to_lowercase());
                }
                let changed = traps[p] == Traps::Changed;
                ui.horizontal(|ui| {
                    let row = egui::Button::selectable(report.at == Some((p, i)), name);
                    if ui
                        .add_enabled(!changed, row)
                        .on_hover_text("Go to this island in the layer view")
                        .on_disabled_hover_text("The plate has changed since this slice")
                        .clicked()
                    {
                        acts.push(Act::ShowSlicedIsland(p, i));
                    }
                    ui.label(
                        RichText::new(format!("{:.2} mm²", island.area_mm2))
                            .color(theme::MUTED)
                            .small(),
                    );
                });
            }
        });
}

fn trap_line(
    app: &App,
    ui: &mut egui::Ui,
    p: &SlicedPlate,
    traps: Traps,
    many: bool,
    acts: &mut Vec<Act>,
) {
    let on = if many {
        format!("{}: ", app.plate_name(p.plate))
    } else {
        String::new()
    };
    match traps {
        Traps::Changed => {}
        Traps::Found(0) => {
            ui.label(RichText::new(format!("{} {on}No resin traps", icon::OK)).color(theme::OK));
        }
        Traps::Found(n) => {
            ui.horizontal(|ui| {
                let noun = if n == 1 { "resin trap" } else { "resin traps" };
                ui.label(
                    RichText::new(format!("{} {on}{n} {noun} found", icon::WARN))
                        .color(theme::DANGER),
                )
                .on_hover_text("Sealed voids that keep liquid resin inside.");
                if ui.button("Show").clicked() {
                    acts.push(Act::ShowTrap(p.plate));
                }
            });
        }
        Traps::Checking => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0));
                ui.label(format!("{on}Checking for resin traps…"));
            });
        }
        Traps::NotChecked => {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{on}Not checked for resin traps")).color(theme::MUTED),
                );
                if ui.button("Check now").clicked() {
                    acts.push(Act::CheckNow);
                }
            });
        }
    }
}

/// Models that run into each other, if any are known to. The check is often still running when a
/// slice is asked for, so this can be the first time it is said.
fn collision_line(app: &App, ui: &mut egui::Ui, p: &SlicedPlate, acts: &mut Vec<Act>) {
    let hits = app.collisions_on(p.plate);
    let text = match hits.as_slice() {
        [] => return,
        [one] => one.clone(),
        all => format!("{} pairs of models collide", all.len()),
    };
    // The button first: long names give way to it.
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Show").clicked() {
                acts.push(Act::ShowCollision(p.plate));
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let text = RichText::new(format!("{} {text}", icon::WARN)).color(theme::WARN);
                ui.add(egui::Label::new(text).truncate())
                    .on_hover_text(hits.join("\n"));
            });
        });
    });
}

impl App {
    /// The traps found on a plate, as places in its list of issues.
    pub fn traps_on(&self, plate: PlateId) -> impl Iterator<Item = usize> {
        self.issues_on(plate)
            .into_iter()
            .enumerate()
            .filter(|(_, i)| matches!(i.kind, IssueKind::Trap { .. }))
            .map(|(n, _)| n)
    }
}
