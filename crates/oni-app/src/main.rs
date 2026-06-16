// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer desktop app (minimal Phase 1 shell).
//!
//! This is intentionally small: device/profile selection, print settings, load an STL, and slice
//! to a file via `oni-core`. The interactive 3D wgpu viewport is the immediate next step
//! (there's a placeholder panel reserved for it), as is a disabled "Supports" tab.

use eframe::egui;
use oni_core::{default_settings, prepare_model, slice_to_path, CancelToken, JobConfig};
use oni_geo::{stl::load_stl_path, PositionedModel};
use oni_profiles::ProfileRegistry;
use oni_types::{AntiAlias, FormatId};
use std::path::PathBuf;

fn main() -> eframe::Result<()> {
    env_logger::init();
    let native_options = eframe::NativeOptions::default();
    eframe::run_native(
        "OniSlicer",
        native_options,
        Box::new(|_cc| Ok(Box::new(App::new()))),
    )
}

struct App {
    reg: ProfileRegistry,
    printer_ids: Vec<String>,
    printer_idx: usize,
    /// "(custom)" plus each matched print profile id.
    print_choices: Vec<String>,
    print_idx: usize,
    layer_height_um: u32,
    normal_exposure: f32,
    bottom_exposure: f32,
    aa: u8,
    export_svg: bool,
    model_path: Option<PathBuf>,
    tri_count: usize,
    status: String,
}

impl App {
    fn new() -> Self {
        let reg = ProfileRegistry::with_bundled();
        let mut printer_ids: Vec<String> = reg.printers().map(|p| p.meta.id.0.clone()).collect();
        printer_ids.sort();
        let mut print_choices = vec!["(custom)".to_string()];
        let mut prints: Vec<String> = reg.prints().map(|p| p.meta.id.0.clone()).collect();
        prints.sort();
        print_choices.extend(prints);

        let s = default_settings();
        Self {
            reg,
            printer_ids,
            printer_idx: 0,
            print_choices,
            print_idx: 0,
            layer_height_um: s.layer_height_um,
            normal_exposure: s.exposure.normal_s,
            bottom_exposure: s.exposure.bottom_s,
            aa: 1,
            export_svg: false,
            model_path: None,
            tri_count: 0,
            status: "Load an STL to begin.".to_string(),
        }
    }

    fn selected_printer_id(&self) -> Option<&str> {
        self.printer_ids.get(self.printer_idx).map(|s| s.as_str())
    }

    fn apply_matched_profile(&mut self) {
        if self.print_idx == 0 {
            return;
        }
        if let Some(id) = self.print_choices.get(self.print_idx).cloned() {
            if let Some(pp) = self.reg.print_profile(&id) {
                self.layer_height_um = pp.settings.layer_height_um;
                self.normal_exposure = pp.settings.exposure.normal_s;
                self.bottom_exposure = pp.settings.exposure.bottom_s;
                // Snap the printer selection to the one the profile targets.
                if let Some(pos) = self.printer_ids.iter().position(|p| p == &pp.printer.0) {
                    self.printer_idx = pos;
                }
            }
        }
    }

    fn load_model(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("STL mesh", &["stl"])
            .pick_file()
        {
            match load_stl_path(&path) {
                Ok(mesh) => {
                    self.tri_count = mesh.triangle_count();
                    self.status = format!(
                        "Loaded {} ({} triangles).",
                        path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                        self.tri_count
                    );
                    self.model_path = Some(path);
                }
                Err(e) => {
                    self.status = format!("Failed to load STL: {e}");
                    self.model_path = None;
                }
            }
        }
    }

    fn slice(&mut self) {
        let Some(model_path) = self.model_path.clone() else {
            self.status = "No model loaded.".to_string();
            return;
        };
        let Some(printer_id) = self.selected_printer_id().map(|s| s.to_string()) else {
            self.status = "No printer selected.".to_string();
            return;
        };
        let Some(printer) = self.reg.printer(&printer_id).cloned() else {
            self.status = "Printer not found.".to_string();
            return;
        };

        let format = if self.export_svg {
            FormatId::Svg
        } else {
            printer.default_format
        };
        let default_name = format!("model.{}", format.extension());
        let Some(out) = rfd::FileDialog::new().set_file_name(&default_name).save_file() else {
            return; // user cancelled
        };

        let mut settings = default_settings();
        settings.layer_height_um = self.layer_height_um.max(1);
        settings.exposure.normal_s = self.normal_exposure;
        settings.exposure.bottom_s = self.bottom_exposure;
        settings.anti_alias = if self.aa <= 1 {
            AntiAlias::None
        } else {
            AntiAlias::Grayscale { samples: self.aa }
        };

        let mesh = match load_stl_path(&model_path) {
            Ok(m) => m,
            Err(e) => {
                self.status = format!("Failed to reload STL: {e}");
                return;
            }
        };
        let mut model = PositionedModel::new(mesh);
        prepare_model(&mut model, &printer);

        let cfg = JobConfig {
            printer,
            settings,
            format,
        };
        let cancel = CancelToken::new();
        self.status = "Slicing...".to_string();
        // NOTE: synchronous for now (UI blocks briefly). Async + progress lands with the viewport.
        match slice_to_path(&model, &cfg, &out, &cancel, &|_, _| {}) {
            Ok(summary) => {
                self.status = format!(
                    "Done: {} layers -> {}",
                    summary.layer_count,
                    out.display()
                );
            }
            Err(e) => self.status = format!("Slice failed: {e}"),
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        egui::SidePanel::left("controls")
            .min_width(300.0)
            .show(ctx, |ui| {
                ui.heading("OniSlicer");
                ui.separator();

                let printer_ids = self.printer_ids.clone();
                egui::ComboBox::from_label("Printer")
                    .selected_text(
                        printer_ids
                            .get(self.printer_idx)
                            .cloned()
                            .unwrap_or_default(),
                    )
                    .show_ui(ui, |ui| {
                        for (i, id) in printer_ids.iter().enumerate() {
                            ui.selectable_value(&mut self.printer_idx, i, id.clone());
                        }
                    });

                let choices = self.print_choices.clone();
                let prev = self.print_idx;
                egui::ComboBox::from_label("Matched profile")
                    .selected_text(choices.get(self.print_idx).cloned().unwrap_or_default())
                    .show_ui(ui, |ui| {
                        for (i, id) in choices.iter().enumerate() {
                            ui.selectable_value(&mut self.print_idx, i, id.clone());
                        }
                    });
                if self.print_idx != prev {
                    self.apply_matched_profile();
                }

                ui.separator();
                ui.label("Print settings");
                ui.horizontal(|ui| {
                    ui.label("Layer height (µm)");
                    ui.add(egui::DragValue::new(&mut self.layer_height_um).speed(1.0));
                });
                ui.horizontal(|ui| {
                    ui.label("Normal exposure (s)");
                    ui.add(egui::DragValue::new(&mut self.normal_exposure).speed(0.1));
                });
                ui.horizontal(|ui| {
                    ui.label("Bottom exposure (s)");
                    ui.add(egui::DragValue::new(&mut self.bottom_exposure).speed(0.5));
                });
                ui.horizontal(|ui| {
                    ui.label("Anti-alias (×)");
                    ui.add(egui::DragValue::new(&mut self.aa).speed(1.0));
                });
                self.aa = self.aa.clamp(1, 8);
                ui.checkbox(&mut self.export_svg, "Export .svg (debug) instead of printer format");

                ui.separator();
                if ui.button("Load model (STL)…").clicked() {
                    self.load_model();
                }
                let can_slice = self.model_path.is_some();
                ui.add_enabled_ui(can_slice, |ui| {
                    if ui.button("Slice…").clicked() {
                        self.slice();
                    }
                });

                ui.separator();
                ui.label(self.status.clone());
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Build plate");
            if let Some(id) = self.selected_printer_id() {
                if let Some(p) = self.reg.printer(id) {
                    let (x, y, z) = p.build_size();
                    ui.label(format!(
                        "{} — {}×{} px, {:.0}×{:.0}×{:.0} mm",
                        p.meta.name, p.resolution.x, p.resolution.y, x, y, z
                    ));
                }
            }
            if self.tri_count > 0 {
                ui.label(format!("Model: {} triangles", self.tri_count));
            }
            ui.separator();
            ui.weak("3D viewport coming next — this panel will render the plate, the model, and a per-layer preview.");
        });
    }
}
