// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer desktop app (Phase 1 shell).
//!
//! Left: device/profile, print settings, an **object list** + per-object placement. Center: a wgpu
//! **3D viewport** (depth-buffered) of the plate + all objects, selected one highlighted. Bottom:
//! a **live per-layer preview** of the combined slice. Slice-to-file via `oni-core`.

mod viewport;

use eframe::egui;
use oni_core::{build_params, default_settings, slice_to_path, CancelToken, JobConfig};
use oni_geo::{stl::load_stl_path, Mesh, PositionedModel, Vec3};
use oni_profiles::{PrinterProfile, PrintSettings, ProfileRegistry};
use oni_slice::{MultiSlicer, SliceParams, Slicer};
use oni_types::{AntiAlias, FormatId, Resolution};
use viewport::{plate_grid, Camera, Scene, Vertex, Viewport};

const PREVIEW_MAX_PX: u32 = 640;
const COLOR_SELECTED: [f32; 3] = [0.95, 0.62, 0.25];
const COLOR_NORMAL: [f32; 3] = [0.55, 0.60, 0.72];

/// One mesh placed on the build plate with its own transform.
struct SceneObject {
    name: String,
    mesh: Mesh,
    rot: [f32; 3],  // degrees
    scale_pct: f32, // percent
    pos: [f32; 3],  // plate mm: (x, y) center, z lift
}

impl SceneObject {
    /// Positioned model: scale + rotate about the mesh centroid, drop onto the plate, then place.
    fn positioned(&self) -> PositionedModel {
        let mut m = PositionedModel::new(self.mesh.clone());
        if let Some(bb) = m.world_aabb() {
            let c = bb.center();
            m.translate(Vec3::new(-c.x, -c.y, -bb.min.z)); // centroid XY at origin, bottom at z=0
        }
        m.scale((self.scale_pct / 100.0).max(0.01));
        m.rotate_euler(
            self.rot[0].to_radians(),
            self.rot[1].to_radians(),
            self.rot[2].to_radians(),
        );
        m.drop_to_plate();
        m.translate(Vec3::new(self.pos[0], self.pos[1], self.pos[2]));
        m
    }
}

fn main() -> eframe::Result<()> {
    env_logger::init();
    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "OniSlicer",
        native_options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

struct App {
    reg: ProfileRegistry,
    printer_ids: Vec<String>,
    printer_idx: usize,
    print_choices: Vec<String>,
    print_idx: usize,
    layer_height_um: u32,
    normal_exposure: f32,
    bottom_exposure: f32,
    aa: u8,
    export_svg: bool,
    objects: Vec<SceneObject>,
    selected: usize,
    status: String,

    // Layer preview.
    slicer: Option<MultiSlicer>,
    preview_params: Option<SliceParams>,
    layer_count: u32,
    layer_idx: u32,
    texture: Option<egui::TextureHandle>,
    preview_dirty: bool,
    needs_rebuild: bool,

    // 3D viewport.
    viewport: Option<Viewport>,
    cam: Camera,
    scene_upload: Option<Scene>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let reg = ProfileRegistry::with_bundled();
        let mut printer_ids: Vec<String> = reg.printers().map(|p| p.meta.id.0.clone()).collect();
        printer_ids.sort();
        let mut print_choices = vec!["(custom)".to_string()];
        let mut prints: Vec<String> = reg.prints().map(|p| p.meta.id.0.clone()).collect();
        prints.sort();
        print_choices.extend(prints);

        let s = default_settings();
        let viewport = cc.wgpu_render_state.as_ref().map(Viewport::new);
        let mut app = Self {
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
            objects: Vec::new(),
            selected: 0,
            status: "Add a model to begin.".to_string(),
            slicer: None,
            preview_params: None,
            layer_count: 0,
            layer_idx: 0,
            texture: None,
            preview_dirty: false,
            needs_rebuild: false,
            viewport,
            cam: Camera::default(),
            scene_upload: None,
        };
        app.rebuild();
        app.frame_camera();
        app
    }

    fn current_printer(&self) -> Option<PrinterProfile> {
        self.printer_ids
            .get(self.printer_idx)
            .and_then(|id| self.reg.printer(id))
            .cloned()
    }

    fn settings_from_ui(&self) -> PrintSettings {
        let mut s = default_settings();
        s.layer_height_um = self.layer_height_um.max(1);
        s.exposure.normal_s = self.normal_exposure;
        s.exposure.bottom_s = self.bottom_exposure;
        s.anti_alias = if self.aa <= 1 {
            AntiAlias::None
        } else {
            AntiAlias::Grayscale { samples: self.aa }
        };
        s
    }

    fn frame_camera(&mut self) {
        if let Some(p) = self.current_printer() {
            let b = p.build_size();
            let zext = self.slicer.as_ref().map(|s| s.z_extent_mm()).unwrap_or((0.0, b.2 * 0.4));
            self.cam.frame(b, zext);
        }
    }

    /// One positioned model per object (sliced together as a union by MultiSlicer).
    fn positioned_models(&self) -> Vec<PositionedModel> {
        self.objects.iter().map(|o| o.positioned()).collect()
    }

    /// Lay all objects out in a grid on the plate so they don't stack.
    fn arrange(&mut self) {
        let n = self.objects.len();
        if n == 0 {
            return;
        }
        let (bx, by) = self
            .current_printer()
            .map(|p| {
                let b = p.build_size();
                (b.0, b.1)
            })
            .unwrap_or((100.0, 100.0));
        let cols = (n as f32).sqrt().ceil().max(1.0) as usize;
        let rows = n.div_ceil(cols);
        let cw = bx / cols as f32;
        let ch = by / rows as f32;
        for (i, o) in self.objects.iter_mut().enumerate() {
            o.pos[0] = cw * ((i % cols) as f32 + 0.5);
            o.pos[1] = ch * ((i / cols) as f32 + 0.5);
        }
        self.needs_rebuild = true;
    }

    /// Viewport geometry for all objects (selected highlighted) + the plate grid.
    fn build_scene(&self, printer: &PrinterProfile) -> Scene {
        let b = printer.build_size();
        let mut model = Vec::new();
        for (i, o) in self.objects.iter().enumerate() {
            let color = if i == self.selected {
                COLOR_SELECTED
            } else {
                COLOR_NORMAL
            };
            for t in o.positioned().world_triangles() {
                let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
                let normal = [n.x, n.y, n.z];
                for v in t {
                    model.push(Vertex {
                        pos: [v.x, v.y, v.z],
                        normal,
                        color,
                    });
                }
            }
        }
        Scene {
            model,
            grid: plate_grid(b.0, b.1),
        }
    }

    /// Recompute the slicer/preview params and the viewport scene from the current objects.
    fn rebuild(&mut self) {
        self.needs_rebuild = false;
        let Some(printer) = self.current_printer() else {
            return;
        };
        self.scene_upload = Some(self.build_scene(&printer));

        let models = self.positioned_models();
        if models.is_empty() {
            self.slicer = None;
            self.preview_params = None;
            self.layer_count = 0;
            self.texture = None;
        } else {
            let slicer = MultiSlicer::new(&models);
            let settings = self.settings_from_ui();
            let full = build_params(&printer, &settings);
            let (_zmin, zmax) = slicer.z_extent_mm();
            let count = if zmax <= 0.0 {
                0
            } else {
                (zmax / full.layer_height_mm()).ceil() as u32
            };
            self.layer_count = count;
            self.layer_idx = self.layer_idx.min(count.saturating_sub(1));
            self.preview_params = Some(downscale_params(full, PREVIEW_MAX_PX));
            self.slicer = Some(slicer);
            self.preview_dirty = true;
        }
    }

    fn add_object(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("STL mesh", &["stl"])
            .pick_file()
        {
            match load_stl_path(&path) {
                Ok(mesh) => {
                    let (cx, cy) = self
                        .current_printer()
                        .map(|p| {
                            let b = p.build_size();
                            (b.0 * 0.5, b.1 * 0.5)
                        })
                        .unwrap_or((50.0, 50.0));
                    self.objects.push(SceneObject {
                        name: file_name(&path),
                        mesh,
                        rot: [0.0; 3],
                        scale_pct: 100.0,
                        pos: [cx, cy, 0.0],
                    });
                    self.selected = self.objects.len() - 1;
                    self.status =
                        format!("Added {} ({} object(s)).", file_name(&path), self.objects.len());
                    self.arrange();
                }
                Err(e) => self.status = format!("Failed to load STL: {e}"),
            }
        }
    }

    fn update_texture(&mut self, ctx: &egui::Context) {
        if !self.preview_dirty || self.layer_count == 0 {
            return;
        }
        let (Some(slicer), Some(params)) = (&self.slicer, &self.preview_params) else {
            return;
        };
        let idx = self.layer_idx.min(self.layer_count - 1);
        if let Ok(layer) = slicer.slice_layer(idx, params) {
            let pixels: Vec<egui::Color32> = layer
                .bitmap
                .pixels
                .iter()
                .map(|&v| egui::Color32::from_gray(v))
                .collect();
            let img = egui::ColorImage {
                size: [layer.bitmap.width as usize, layer.bitmap.height as usize],
                pixels,
            };
            self.texture =
                Some(ctx.load_texture("layer-preview", img, egui::TextureOptions::NEAREST));
        }
        self.preview_dirty = false;
    }

    fn slice(&mut self) {
        let Some(printer) = self.current_printer() else {
            self.status = "No printer selected.".to_string();
            return;
        };
        let models = self.positioned_models();
        if models.is_empty() {
            self.status = "No objects to slice.".to_string();
            return;
        }
        let format = if self.export_svg {
            FormatId::Svg
        } else {
            printer.default_format
        };
        let default_name = format!("plate.{}", format.extension());
        let Some(out) = rfd::FileDialog::new().set_file_name(&default_name).save_file() else {
            return;
        };

        let cfg = JobConfig {
            printer,
            settings: self.settings_from_ui(),
            format,
        };
        let cancel = CancelToken::new();
        self.status = "Slicing...".to_string();
        match slice_to_path(&models, &cfg, &out, &cancel, &|_, _| {}) {
            Ok(summary) => {
                self.status = format!("Done: {} layers -> {}", summary.layer_count, out.display())
            }
            Err(e) => self.status = format!("Slice failed: {e}"),
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        ui.heading("OniSlicer");
        ui.separator();

        let printer_ids = self.printer_ids.clone();
        let prev_printer = self.printer_idx;
        egui::ComboBox::from_label("Printer")
            .selected_text(printer_ids.get(self.printer_idx).cloned().unwrap_or_default())
            .show_ui(ui, |ui| {
                for (i, id) in printer_ids.iter().enumerate() {
                    ui.selectable_value(&mut self.printer_idx, i, id.clone());
                }
            });
        if self.printer_idx != prev_printer {
            changed = true;
        }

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
            changed = true;
        }

        ui.separator();
        ui.label("Print settings");
        ui.horizontal(|ui| {
            ui.label("Layer height (µm)");
            changed |= ui.add(egui::DragValue::new(&mut self.layer_height_um).speed(1.0)).changed();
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
            changed |= ui.add(egui::DragValue::new(&mut self.aa).speed(1.0)).changed();
        });
        self.aa = self.aa.clamp(1, 8);
        ui.checkbox(&mut self.export_svg, "Export .svg (debug) instead of printer format");

        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Objects");
            if ui.button("➕ Add STL…").clicked() {
                self.add_object();
            }
            if !self.objects.is_empty() && ui.button("Arrange").clicked() {
                self.arrange();
            }
        });
        let names: Vec<String> = self.objects.iter().map(|o| o.name.clone()).collect();
        let sel = self.selected;
        let mut new_selected = None;
        let mut to_remove = None;
        for (i, name) in names.iter().enumerate() {
            ui.horizontal(|ui| {
                if ui.selectable_label(i == sel, name.clone()).clicked() {
                    new_selected = Some(i);
                }
                if ui.small_button("✕").clicked() {
                    to_remove = Some(i);
                }
            });
        }
        if let Some(i) = new_selected {
            self.selected = i;
            changed = true;
        }
        if let Some(i) = to_remove {
            self.objects.remove(i);
            if self.selected >= self.objects.len() {
                self.selected = self.objects.len().saturating_sub(1);
            }
            changed = true;
        }

        if let Some(o) = self.objects.get_mut(self.selected) {
            ui.separator();
            ui.label("Placement (selected)");
            ui.horizontal(|ui| {
                ui.label("Rotate °");
                changed |= ui.add(egui::DragValue::new(&mut o.rot[0]).speed(1.0).prefix("X ")).changed();
                changed |= ui.add(egui::DragValue::new(&mut o.rot[1]).speed(1.0).prefix("Y ")).changed();
                changed |= ui.add(egui::DragValue::new(&mut o.rot[2]).speed(1.0).prefix("Z ")).changed();
            });
            ui.horizontal(|ui| {
                ui.label("Scale %");
                changed |= ui.add(egui::DragValue::new(&mut o.scale_pct).speed(0.5)).changed();
            });
            o.scale_pct = o.scale_pct.clamp(1.0, 2000.0);
            ui.horizontal(|ui| {
                ui.label("Position mm");
                changed |= ui.add(egui::DragValue::new(&mut o.pos[0]).speed(0.5).prefix("X ")).changed();
                changed |= ui.add(egui::DragValue::new(&mut o.pos[1]).speed(0.5).prefix("Y ")).changed();
                changed |= ui.add(egui::DragValue::new(&mut o.pos[2]).speed(0.5).prefix("Z ")).changed();
            });
        }

        ui.separator();
        ui.add_enabled_ui(!self.objects.is_empty(), |ui| {
            if ui.button("Slice…").clicked() {
                self.slice();
            }
        });

        if let Some(p) = self.current_printer() {
            let (x, y, z) = p.build_size();
            ui.separator();
            ui.label(format!(
                "{}\n{}×{} px · {:.0}×{:.0}×{:.0} mm",
                p.meta.name, p.resolution.x, p.resolution.y, x, y, z
            ));
        }
        ui.separator();
        ui.label(self.status.clone());

        if changed {
            self.needs_rebuild = true;
        }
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
                if let Some(pos) = self.printer_ids.iter().position(|p| p == &pp.printer.0) {
                    self.printer_idx = pos;
                }
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        egui::SidePanel::left("controls")
            .min_width(300.0)
            .show(ctx, |ui| self.controls(ui));

        if self.needs_rebuild {
            self.rebuild();
        }

        egui::TopBottomPanel::bottom("layer-preview")
            .resizable(true)
            .default_height(230.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.strong("Layer preview");
                    ui.label(format!("· {} object(s)", self.objects.len()));
                });
                if self.layer_count > 0 {
                    let max_idx = self.layer_count - 1;
                    let resp =
                        ui.add(egui::Slider::new(&mut self.layer_idx, 0..=max_idx).text("layer"));
                    if resp.changed() {
                        self.preview_dirty = true;
                    }
                    ui.label(format!("layer {} / {}", self.layer_idx + 1, self.layer_count));
                    self.update_texture(ctx);
                    if let Some(tex) = &self.texture {
                        ui.add(egui::Image::new(tex).max_height(150.0));
                    }
                } else {
                    ui.weak("Add a model to preview sliced layers.");
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            let Some(vp) = self.viewport.as_mut() else {
                ui.centered_and_justified(|ui| {
                    ui.weak("3D viewport unavailable (wgpu backend not active).");
                });
                return;
            };
            let size = ui.available_size();
            let (rect, response) = ui.allocate_exact_size(size, egui::Sense::drag());

            if response.dragged() {
                let d = response.drag_delta();
                self.cam.yaw -= d.x * 0.01;
                self.cam.pitch = (self.cam.pitch - d.y * 0.01).clamp(-1.4, 1.4);
            }
            if response.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    self.cam.distance = (self.cam.distance * (1.0 - scroll * 0.002)).clamp(5.0, 8000.0);
                }
            }

            if let Some(scene) = self.scene_upload.take() {
                vp.set_scene(&scene);
            }

            let ppp = ctx.pixels_per_point();
            let w = ((rect.width() * ppp) as u32).max(1);
            let h = ((rect.height() * ppp) as u32).max(1);
            let uniforms = self.cam.uniforms(w as f32 / h as f32);

            if let Some(rs) = frame.wgpu_render_state() {
                let mut renderer = rs.renderer.write();
                if let Some(id) = vp.render(&mut renderer, w, h, uniforms) {
                    drop(renderer);
                    ui.painter().image(
                        id,
                        rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                }
            }
        });
    }
}

/// Downscale slice params so the longest side is at most `max_px`, preserving physical scale.
fn downscale_params(mut p: SliceParams, max_px: u32) -> SliceParams {
    let maxdim = p.resolution.x.max(p.resolution.y);
    if maxdim > max_px {
        let scale = max_px as f32 / maxdim as f32;
        let nx = ((p.resolution.x as f32 * scale).round() as u32).max(1);
        let ny = ((p.resolution.y as f32 * scale).round() as u32).max(1);
        p.pixel_size_um.0 *= p.resolution.x as f32 / nx as f32;
        p.pixel_size_um.1 *= p.resolution.y as f32 / ny as f32;
        p.resolution = Resolution::new(nx, ny);
    }
    p
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}
