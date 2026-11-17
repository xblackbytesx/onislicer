// SPDX-License-Identifier: AGPL-3.0-or-later
//! The print settings in use, and the editor for them.
//!
//! The settings are found from printer, resin and layer height. Changing a number here does not
//! touch the row it came from: it saves **the user's own row** for this bottle on this printer
//! at this layer height, which is then the one found. "Back to the original" removes it again.

use crate::app::{Act, App};
use crate::theme::{self, icon, section};
use egui::RichText;

use oni_profiles::{PeelMode, PrintSettings, ProfileSource, Provenance};
use oni_types::AntiAlias;

/// Label column of every form in the dialog: wide enough for its longest label, the same
/// for all, so the fields form one column.
const LABELS: f32 = 190.0;

fn seconds(ui: &mut egui::Ui, label: &str, hint: &str, v: &mut f32, max: f32) {
    ui.label(label).on_hover_text(hint);
    ui.add(
        egui::DragValue::new(v)
            .speed(0.02)
            .range(0.0..=max)
            .suffix(" s")
            .max_decimals(2),
    );
    ui.end_row();
}

fn count(ui: &mut egui::Ui, label: &str, hint: &str, v: &mut u32, max: u32) {
    ui.label(label).on_hover_text(hint);
    ui.add(egui::DragValue::new(v).speed(0.1).range(0..=max));
    ui.end_row();
}

/// The three waits of a layer, named by when they happen and in that order, so the names hold
/// whether the printer peels by lifting the plate or by tilting the vat.
fn waits(ui: &mut egui::Ui, tilt: bool, before: &mut f32, after: &mut f32, light_off: &mut f32) {
    seconds(
        ui,
        "Wait before exposure",
        "Pause before the light comes on, while the resin settles under the part. \
         Other slicers call this light-off delay or rest after retract.",
        light_off,
        60.0,
    );
    seconds(
        ui,
        "Wait after exposure",
        "Pause after the light goes off, before the layer is peeled, while it finishes curing. \
         Other slicers call this rest before lift.",
        before,
        60.0,
    );
    if tilt {
        seconds(
            ui,
            "Wait after tilt",
            "Pause once the vat has tilted and the layer has come free, before it levels again. \
             Other slicers call this rest after lift.",
            after,
            60.0,
        );
    } else {
        seconds(
            ui,
            "Wait after lift",
            "Pause at the top of the lift, while resin flows back under the part.",
            after,
            60.0,
        );
    }
}

/// The window. Shown while `App::show_settings` is set.
pub fn window(app: &mut App, ctx: &egui::Context) {
    if !app.show_settings {
        return;
    }
    let close = theme::dialog(
        ctx,
        app,
        theme::Dialog {
            id: "print-settings",
            title: "Print settings",
            width: 440.0,
            body: theme::DialogBody::Scroll,
        },
        body,
        footer,
    );
    if close {
        app.show_settings = false;
    }
}

/// Back to the original (when there is one to go back to), and Done.
fn footer(app: &mut App, ui: &mut egui::Ui) {
    if let Ok(job) = app.job() {
        let mine = job.row.source == ProfileSource::User;
        // Under a row of the user's on a shipped resin lies the original; a resin of the
        // user's own has nothing underneath, so there a row can only be removed while
        // another remains.
        let has_original = job
            .resin
            .rows
            .iter()
            .any(|r| r.source != ProfileSource::User);
        let (label, hint) = if has_original {
            (
                "Back to the original",
                "Remove your settings for this resin, printer and layer height",
            )
        } else {
            (
                "Remove this layer height",
                "Remove these settings; the resin keeps its other layer heights",
            )
        };
        if mine
            && (has_original || job.resin.rows.len() > 1)
            && ui.button(label).on_hover_text(hint).clicked()
        {
            app.acts.push(Act::ResetSettings);
        }
    }
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if theme::accent_button(ui, "Done")
            .on_hover_text("Every change is saved as you make it")
            .clicked()
        {
            app.show_settings = false;
        }
    });
}

fn body(app: &mut App, ui: &mut egui::Ui) {
    let job = match app.job() {
        Ok(job) => job,
        Err(e) => {
            ui.label(RichText::new(format!("Nothing to edit yet: {e}.")).color(theme::WARN));
            return;
        }
    };
    let mine = job.row.source == ProfileSource::User;
    ui.label(RichText::new(format!("{} on {}", job.resin.name, job.printer.meta.name)).strong());
    ui.label(format!(
        "{} µm · {}",
        job.row.layer_height_um(),
        if mine {
            format!("your settings · {}", job.row.provenance.label())
        } else {
            job.origin.clone()
        }
    ))
    .on_hover_text(job.row.provenance.hint());
    if !mine {
        ui.label(
            RichText::new(
                "Change a value and it is saved as your own settings for this resin on this \
                 printer. The original stays as it is.",
            )
            .weak()
            .small(),
        );
    }

    // The row as stored, not as this printer applies it (see the anti-aliasing note below).
    let before: PrintSettings = job.row.settings;
    let mut s = before;
    let mut tested = mine && job.row.provenance == Provenance::Measured;
    let was_tested = tested;

    section(ui, "Exposure");
    theme::form_with(ui, "set-exposure", LABELS, |ui| {
        seconds(
            ui,
            "Normal exposure",
            "How long each layer is lit. The number an exposure test is for.",
            &mut s.exposure.normal_s,
            120.0,
        );
        seconds(
            ui,
            "Bottom exposure",
            "How long the first layers are lit, to make them hold on to the plate.",
            &mut s.exposure.bottom_s,
            300.0,
        );
        count(
            ui,
            "Bottom layers",
            "How many layers get the bottom exposure.",
            &mut s.bottom_layers,
            50,
        );
        count(
            ui,
            "Transition layers",
            "Layers after the bottom ones over which the exposure eases down to normal.",
            &mut s.exposure.transition_layers,
            50,
        );
    });

    let tilt = job.printer.peel == PeelMode::Tilt;
    section(ui, "Waits");
    theme::form_with(ui, "set-waits", LABELS, |ui| {
        waits(
            ui,
            tilt,
            &mut s.lift.rest_before_lift_s,
            &mut s.lift.rest_after_lift_s,
            &mut s.exposure.light_off_delay_s,
        );
        ui.label("Bottom layers differ")
            .on_hover_text("Give the bottom layers their own waits. Off: they wait like the rest.");
        let mut own = s.bottom_waits.is_some();
        ui.checkbox(&mut own, "");
        ui.end_row();
        match (own, s.bottom_waits.as_mut()) {
            (true, Some(w)) => {
                // The second set is the bottom layers': say so where it starts.
                ui.label(
                    egui::RichText::new("Bottom layers")
                        .color(theme::MUTED)
                        .small()
                        .strong(),
                );
                ui.end_row();
                waits(
                    ui,
                    tilt,
                    &mut w.rest_before_lift_s,
                    &mut w.rest_after_lift_s,
                    &mut w.light_off_delay_s,
                )
            }
            (true, None) => s.bottom_waits = Some(s.normal_waits()),
            (false, _) => s.bottom_waits = None,
        }
    });

    section(ui, "Lift");
    if tilt {
        ui.label(
            RichText::new(
                "This printer releases the layer by tilting the vat; it has no lift to set.",
            )
            .weak(),
        );
    } else {
        theme::form_with(ui, "set-lift", LABELS, |ui| {
            let mm = |ui: &mut egui::Ui, label: &str, hint: &str, v: &mut f32, max, suffix| {
                ui.label(label).on_hover_text(hint);
                ui.add(
                    egui::DragValue::new(v)
                        .speed(0.1)
                        .range(0.0..=max)
                        .suffix(suffix)
                        .max_decimals(1),
                );
                ui.end_row();
            };
            mm(
                ui,
                "Lift height",
                "How far the plate rises to peel the layer off the film.",
                &mut s.lift.lift_height_mm,
                30.0,
                " mm",
            );
            mm(
                ui,
                "Lift speed",
                "Slower peels more gently and takes longer.",
                &mut s.lift.lift_speed_mm_min,
                600.0,
                " mm/min",
            );
            mm(
                ui,
                "Retract speed",
                "How fast the plate comes back down.",
                &mut s.lift.retract_speed_mm_min,
                600.0,
                " mm/min",
            );
        });
    }

    section(ui, "Pixels");
    theme::form_with(ui, "set-pixels", LABELS, |ui| {
        ui.label("Anti-aliasing")
            .on_hover_text("Grey pixels along edges, to soften the steps between pixels.");
        let name = |a: AntiAlias| match a {
            AntiAlias::None => "Off".to_owned(),
            AntiAlias::Grayscale { samples } => format!("×{samples}"),
        };
        ui.add_enabled_ui(job.printer.supports_anti_aliasing, |ui| {
            egui::ComboBox::from_id_salt("set-aa")
                .selected_text(name(s.anti_alias))
                .show_ui(ui, |ui| {
                    let choices = [
                        AntiAlias::None,
                        AntiAlias::Grayscale { samples: 2 },
                        AntiAlias::Grayscale { samples: 4 },
                        AntiAlias::Grayscale { samples: 8 },
                    ];
                    for a in choices {
                        ui.selectable_value(&mut s.anti_alias, a, name(a));
                    }
                });
        })
        .response
        .on_disabled_hover_text(
            "This printer's panel cannot show grey; anti-aliasing is off on it.",
        );
        ui.end_row();
        for (axis, label) in ["Size correction X", "Size correction Y"]
            .into_iter()
            .enumerate()
        {
            ui.label(label).on_hover_text(
                "Grows (positive) or shrinks (negative) everything that is lit, to cancel light \
                 bleed. Holes that print too small want a negative value.",
            );
            ui.add(
                egui::DragValue::new(&mut s.xy_compensation_mm[axis])
                    .speed(0.002)
                    .range(-0.3..=0.3)
                    .suffix(" mm")
                    .max_decimals(3),
            );
            ui.end_row();
        }
    });

    ui.add_space(6.0);
    ui.checkbox(&mut tested, "Tested on my printer").on_hover_text(
        "Tick once an exposure test confirms these values. Until then they are shown as unverified.",
    );
    if s != before || tested != was_tested {
        let provenance = if tested {
            Provenance::Measured
        } else {
            Provenance::Unknown
        };
        app.acts.push(Act::SaveSettings(s, provenance));
    }

    ui.separator();
    ui.horizontal(|ui| {
        ui.label("Another layer height").on_hover_text(
            "Start settings for a layer height this resin has none for, from these.",
        );
        ui.add(
            egui::DragValue::new(&mut app.new_layer_um)
                .range(10..=200)
                .suffix(" µm"),
        );
        let exists = job.resin.layer_heights().contains(&app.new_layer_um);
        if ui
            .add_enabled(!exists, egui::Button::new(format!("{} Add", icon::ADD)))
            .on_hover_text(
                "Copies these settings to the new layer height. Exposure does not scale with \
                 thickness in a simple way: adjust it and run a test.",
            )
            .clicked()
        {
            let mut copy = before;
            copy.layer_height_um = app.new_layer_um;
            app.acts.push(Act::SaveSettings(copy, Provenance::Unknown));
        }
    });
}
