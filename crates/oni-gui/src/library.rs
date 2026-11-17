// SPDX-License-Identifier: AGPL-3.0-or-later
//! The library window: the printers and resin bottles the app knows, and the user's own.
//!
//! Nothing shipped with the app is ever changed. A price or a new name on a bundled bottle is
//! kept as the user's details for it; a changed bundled printer is the user's copy standing in
//! for it, with a way back. Settings rows are edited in the print settings window, not here.

use crate::app::{Act, App};
use crate::theme::{self, form, icon, section};
use egui::RichText;
use oni_profiles::{BottleDetails, PeelMode, PrinterProfile, ProfileId, ProfileSource, Resin};
use oni_types::{FormatId, Mirror};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Resins,
    Printers,
}

/// What the window shows.
#[derive(Default)]
pub struct Library {
    pub open: bool,
    pub tab: Tab,
    pub resin: Option<ProfileId>,
    pub printer: Option<ProfileId>,
    /// Name typed for a new resin or printer.
    pub new_name: String,
}

/// A text field that reports its content once, when editing ends with a change.
fn text_field(ui: &mut egui::Ui, key: (&str, &str), current: &str) -> Option<String> {
    let id = egui::Id::new(("library-text", key));
    let mut buf = ui
        .data_mut(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| current.to_owned());
    let r = ui.add(egui::TextEdit::singleline(&mut buf).desired_width(220.0));
    if r.lost_focus() {
        ui.data_mut(|d| d.remove::<String>(id));
        let typed = buf.trim().to_owned();
        return (typed != current && !typed.is_empty()).then_some(typed);
    }
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, buf));
    }
    None
}

pub fn window(app: &mut App, ctx: &egui::Context) {
    if !app.library.open {
        return;
    }
    let close = theme::dialog(
        ctx,
        app,
        theme::Dialog {
            id: "library",
            title: "Printers and resins",
            width: 960.0,
            body: theme::DialogBody::Fill,
        },
        |app, ui| {
            ui.horizontal(|ui| {
                for (tab, label) in [(Tab::Resins, "Resins"), (Tab::Printers, "Printers")] {
                    if ui.selectable_label(app.library.tab == tab, label).clicked() {
                        app.library.tab = tab;
                        app.library.new_name.clear();
                    }
                }
            });
            ui.add_space(8.0);
            match app.library.tab {
                Tab::Resins => resins(app, ui),
                Tab::Printers => printers(app, ui),
            }
        },
        |app, ui| {
            if ui
                .button(format!("{} Import…", icon::ADD))
                .on_hover_text("Add printers and resins from a profile file")
                .clicked()
            {
                app.acts.push(Act::ImportProfiles);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::accent_button(ui, "Done")
                    .on_hover_text("Every change is saved as you make it")
                    .clicked()
                {
                    app.library.open = false;
                }
            });
        },
    );
    if close {
        app.library.open = false;
    }
}

/// Two columns: a list to pick from and the details of the pick.
fn columns(
    ui: &mut egui::Ui,
    list: impl FnOnce(&mut egui::Ui),
    details: impl FnOnce(&mut egui::Ui),
) {
    // The details get what the list leaves, as a fixed width: inside a horizontal layout a
    // column has no width of its own, and text in it would run off the window unwrapped.
    let details_width = (ui.available_width() - 230.0 - 24.0).max(260.0);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(230.0);
            egui::ScrollArea::vertical()
                .id_salt("library-list")
                .max_height(ui.available_height().max(300.0))
                .auto_shrink([false, false])
                .show(ui, list);
        });
        ui.separator();
        ui.vertical(|ui| {
            ui.set_width(details_width);
            egui::ScrollArea::vertical()
                .id_salt("library-details")
                .max_height(ui.available_height().max(300.0))
                .auto_shrink([false, false])
                .show(ui, details);
        });
    });
}

fn resins(app: &mut App, ui: &mut egui::Ui) {
    let bottles = app.bottles.clone();
    let job = app.editor.job().clone();
    // Start on the resin in use.
    if app.library.resin.is_none() {
        app.library.resin = job.resin.clone().or(bottles.first().map(|r| r.id.clone()));
    }
    let chosen = app.library.resin.clone();
    let mut pick = None;
    columns(
        ui,
        |ui| {
            let mut vendor = "";
            for r in &bottles {
                if r.vendor != vendor {
                    vendor = &r.vendor;
                    ui.label(RichText::new(vendor).weak().small());
                }
                let mut name = r.name.clone();
                if r.is_users() {
                    name += " (yours)";
                }
                if ui
                    .selectable_label(chosen.as_ref() == Some(&r.id), name)
                    .clicked()
                {
                    pick = Some(r.id.clone());
                }
            }
        },
        |ui| match bottles.iter().find(|r| Some(&r.id) == chosen.as_ref()) {
            Some(r) => resin_details(app, ui, r, job.resin.as_ref() == Some(&r.id)),
            None => {
                ui.label(RichText::new("Choose a resin on the left.").weak());
            }
        },
    );
    if pick.is_some() {
        app.library.resin = pick;
        app.library.new_name.clear();
    }
}

fn resin_details(app: &mut App, ui: &mut egui::Ui, r: &Resin, in_use: bool) {
    // What the user has set so far, to change one field of.
    let details = app
        .reg
        .bottle_details(&r.short_name)
        .cloned()
        .unwrap_or_else(|| BottleDetails {
            short_name: r.short_name.clone(),
            ..Default::default()
        });
    let mut changed = details.clone();
    let (mut density, mut price) = (r.density_g_ml, r.price_per_liter);
    form(ui, "bottle", |ui| {
        ui.label("Name");
        if let Some(name) = text_field(ui, ("name", &r.id.0), &r.name) {
            changed.name = Some(name);
        }
        ui.end_row();
        ui.label("Vendor");
        if let Some(vendor) = text_field(ui, ("vendor", &r.id.0), &r.vendor) {
            changed.vendor = Some(vendor);
        }
        ui.end_row();
        ui.label("Density").on_hover_text(
            "Grams per millilitre, for the weight of a print. Most resins are 1.1 to 1.2.",
        );
        if ui
            .add(
                egui::DragValue::new(&mut density)
                    .speed(0.005)
                    .range(0.0..=5.0)
                    .suffix(" g/ml")
                    .max_decimals(2),
            )
            .changed()
        {
            changed.density_g_ml = density;
        }
        ui.end_row();
        ui.label("Price").on_hover_text(
            "What a litre costs you, in your own currency, for the cost of a print. 0 hides the cost.",
        );
        if ui
            .add(
                egui::DragValue::new(&mut price)
                    .speed(0.1)
                    .range(0.0..=10_000.0)
                    .suffix(" per litre")
                    .max_decimals(2),
            )
            .changed()
        {
            changed.price_per_liter = price;
        }
        ui.end_row();
    });
    if changed != details {
        app.acts.push(Act::SetBottleDetails(changed));
    }

    section(ui, "Settings");
    egui::Grid::new("bottle-rows")
        .num_columns(4)
        .striped(true)
        .spacing([14.0, 4.0])
        .show(ui, |ui| {
            for h in ["Layer", "For", "From", "Exposure"] {
                ui.label(RichText::new(h).weak());
            }
            ui.end_row();
            for row in &r.rows {
                ui.label(format!("{} µm", row.layer_height_um()));
                ui.label(match &row.printer {
                    None => "any printer".to_owned(),
                    Some(id) => app
                        .reg
                        .printer(&id.0)
                        .map_or_else(|| id.0.clone(), |p| p.meta.name.clone()),
                });
                let from = match row.source {
                    ProfileSource::User => "yours",
                    ProfileSource::Community => "community",
                    ProfileSource::Bundled => "bundled",
                };
                ui.label(format!("{from} · {}", row.provenance.label()))
                    .on_hover_text(row.provenance.hint());
                ui.label(format!(
                    "{:.2} s / {:.0} s",
                    row.settings.exposure.normal_s, row.settings.exposure.bottom_s
                ))
                .on_hover_text("Normal exposure / bottom exposure");
                ui.end_row();
            }
        });
    ui.label(
        RichText::new(
            "The row used is found from the printer and layer height of the job. \
             Change its values under Settings… in the bar at the top.",
        )
        .weak()
        .small(),
    );

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui
            .add_enabled(!in_use, egui::Button::new("Use for this job"))
            .clicked()
        {
            app.acts.push(Act::SetResin(Some(r.id.clone())));
        }
        if ui
            .button("Export…")
            .on_hover_text("Write this resin and its settings to a file someone else can import")
            .clicked()
        {
            app.acts.push(Act::ExportBottle(r.id.clone()));
        }
        if r.is_users()
            && ui
                .button(format!("{} Delete", icon::TRASH))
                .on_hover_text("Remove this resin of yours and its settings")
                .clicked()
        {
            app.acts.push(Act::RemoveBottle(r.id.clone()));
            app.library.resin = None;
        }
    });

    section(ui, "A new resin");
    ui.label(
        RichText::new(
            "For a bottle that is not in the list. It starts with a copy of this resin's settings \
             for the printer of the job, marked unverified: pick the listed resin closest to yours.",
        )
        .weak()
        .small(),
    );
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.library.new_name)
                .hint_text("Vendor and name, as on the bottle")
                .desired_width(240.0),
        );
        let ready = !app.library.new_name.trim().is_empty();
        if ui
            .add_enabled(ready, egui::Button::new(format!("{} Add", icon::ADD)))
            .clicked()
        {
            app.acts.push(Act::AddBottle {
                name: app.library.new_name.trim().to_owned(),
                template: r.id.clone(),
            });
            app.library.new_name.clear();
        }
    });
}

fn printers(app: &mut App, ui: &mut egui::Ui) {
    let mut all: Vec<PrinterProfile> = app.reg.printers().cloned().collect();
    all.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
    let job = app.editor.job().clone();
    if app.library.printer.is_none() {
        app.library.printer = job
            .printer
            .clone()
            .or(all.first().map(|p| p.meta.id.clone()));
    }
    let chosen = app.library.printer.clone();
    let changed: Vec<bool> = all
        .iter()
        .map(|p| app.reg.original_printer(&p.meta.id.0).is_some())
        .collect();
    let mut pick = None;
    columns(
        ui,
        |ui| {
            for (p, changed) in all.iter().zip(&changed) {
                let mut name = p.meta.name.clone();
                if p.meta.source == ProfileSource::User {
                    name += if *changed { " (changed)" } else { " (yours)" };
                }
                if ui
                    .selectable_label(chosen.as_ref() == Some(&p.meta.id), name)
                    .clicked()
                {
                    pick = Some(p.meta.id.clone());
                }
            }
        },
        |ui| match all.iter().find(|p| Some(&p.meta.id) == chosen.as_ref()) {
            Some(p) => printer_details(app, ui, p, job.printer.as_ref() == Some(&p.meta.id)),
            None => {
                ui.label(RichText::new("Choose a printer on the left.").weak());
            }
        },
    );
    if pick.is_some() {
        app.library.printer = pick;
        app.library.new_name.clear();
    }
}

fn printer_details(app: &mut App, ui: &mut egui::Ui, before: &PrinterProfile, in_use: bool) {
    let id = before.meta.id.clone();
    let has_original = app.reg.original_printer(&id.0).is_some();
    let mine = before.meta.source == ProfileSource::User;
    if !mine {
        ui.label(
            RichText::new(
                "Shipped with the app. Change a value and your version is used in its place; \
                 you can always go back.",
            )
            .weak()
            .small(),
        );
    }
    let mut p = before.clone();
    form(ui, "printer", |ui| {
        ui.label("Name");
        if let Some(name) = text_field(ui, ("printer", &id.0), &p.meta.name) {
            p.meta.name = name;
        }
        ui.end_row();

        ui.label("Resolution")
            .on_hover_text("Pixels of the screen, across and deep.");
        ui.horizontal(|ui| {
            for v in [&mut p.resolution.x, &mut p.resolution.y] {
                ui.add(
                    egui::DragValue::new(v)
                        .speed(1.0)
                        .range(1..=PrinterProfile::MAX_RESOLUTION)
                        .update_while_editing(false),
                );
            }
            ui.label("px");
        });
        ui.end_row();

        ui.label("Pixel size").on_hover_text(
            "Size of one pixel, across and deep. Not every screen has square pixels.",
        );
        ui.horizontal(|ui| {
            for v in &mut p.pixel_size_um {
                ui.add(
                    egui::DragValue::new(v)
                        .speed(0.1)
                        .range(1.0..=1000.0)
                        .max_decimals(2)
                        .update_while_editing(false),
                );
            }
            ui.label("µm");
        });
        ui.end_row();

        // The plate is the screen: its size follows from the two rows above.
        p.build_volume_mm[0] = p.resolution.x as f32 * p.pixel_size_um[0] / 1000.0;
        p.build_volume_mm[1] = p.resolution.y as f32 * p.pixel_size_um[1] / 1000.0;
        ui.label("Build area");
        ui.label(format!(
            "{:.2} × {:.2} mm",
            p.build_volume_mm[0], p.build_volume_mm[1]
        ));
        ui.end_row();

        ui.label("Build height");
        ui.add(
            egui::DragValue::new(&mut p.build_volume_mm[2])
                .speed(0.5)
                .range(1.0..=2000.0)
                .suffix(" mm")
                .max_decimals(1)
                .update_while_editing(false),
        );
        ui.end_row();

        ui.label("Mirror").on_hover_text(
            "How the printer shows the image flipped. Wrong here and prints come out mirrored: \
             check with something that has text on it.",
        );
        let mirror = |m: Mirror| match m {
            Mirror::None => "None",
            Mirror::X => "Left to right",
            Mirror::Y => "Front to back",
            Mirror::Both => "Both",
        };
        egui::ComboBox::from_id_salt("printer-mirror")
            .selected_text(mirror(p.mirror))
            .show_ui(ui, |ui| {
                for m in [Mirror::None, Mirror::X, Mirror::Y, Mirror::Both] {
                    ui.selectable_value(&mut p.mirror, m, mirror(m));
                }
            });
        ui.end_row();

        ui.label("Layer release").on_hover_text(
            "How a layer is peeled off the film: the plate lifts, or the vat tilts. \
             On a tilting printer the resin's lift settings are not used.",
        );
        let peel = |m: PeelMode| match m {
            PeelMode::Lift => "The plate lifts",
            PeelMode::Tilt => "The vat tilts",
        };
        egui::ComboBox::from_id_salt("printer-peel")
            .selected_text(peel(p.peel))
            .show_ui(ui, |ui| {
                for m in [PeelMode::Lift, PeelMode::Tilt] {
                    ui.selectable_value(&mut p.peel, m, peel(m));
                }
            });
        ui.end_row();

        if p.peel == PeelMode::Tilt {
            ui.label("Tilt time").on_hover_text(
                "Seconds one tilt and return takes, for the print time. 0 leaves it out, and the \
                 estimate comes out short.",
            );
            ui.add(
                egui::DragValue::new(&mut p.peel_cycle_s)
                    .speed(0.02)
                    .range(0.0..=60.0)
                    .suffix(" s")
                    .max_decimals(2),
            );
            ui.end_row();
        }

        ui.label("Grey pixels").on_hover_text(
            "Whether the screen can show grey. Off: anti-aliasing is never used on this printer.",
        );
        ui.checkbox(&mut p.supports_anti_aliasing, "");
        ui.end_row();

        ui.label("File format");
        egui::ComboBox::from_id_salt("printer-format")
            .selected_text(p.default_format.display_name())
            .show_ui(ui, |ui| {
                use FormatId as F;
                for f in [F::Goo, F::Ctb, F::CtbEncrypted, F::NanoDlp] {
                    ui.selectable_value(&mut p.default_format, f, f.display_name());
                }
            });
        ui.end_row();
    });
    if p != *before {
        app.acts.push(Act::SavePrinter(Box::new(p)));
    }

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui
            .add_enabled(!in_use, egui::Button::new("Use for this job"))
            .clicked()
        {
            app.acts.push(Act::SetPrinter(Some(id.clone())));
        }
        if ui.button("Export…").clicked() {
            app.acts.push(Act::ExportPrinter(id.clone()));
        }
        if has_original
            && ui
                .button("Back to the original")
                .on_hover_text("Drop your changes to this printer")
                .clicked()
        {
            app.acts.push(Act::ResetPrinter(id.clone()));
        }
        if mine
            && !has_original
            && ui
                .button(format!("{} Delete", icon::TRASH))
                .on_hover_text("Remove this printer of yours")
                .clicked()
        {
            app.acts.push(Act::RemovePrinter(id.clone()));
            app.library.printer = None;
        }
    });

    section(ui, "A new printer");
    ui.label(
        RichText::new("Starts as a copy of this one; then change what differs.")
            .weak()
            .small(),
    );
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut app.library.new_name)
                .hint_text("Name")
                .desired_width(240.0),
        );
        let ready = !app.library.new_name.trim().is_empty();
        if ui
            .add_enabled(ready, egui::Button::new(format!("{} Add", icon::ADD)))
            .clicked()
        {
            app.acts.push(Act::AddPrinter {
                name: app.library.new_name.trim().to_owned(),
                template: id.clone(),
            });
            app.library.new_name.clear();
        }
    });
}
