// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer desktop app (Phase 1 shell).
//!
//! Left: device/profile, print settings, an **object list** + per-object placement. Center: a wgpu
//! **3D viewport** (depth-buffered) of the plate + all objects, selected one highlighted. Bottom:
//! a **live per-layer preview** of the combined slice. Slice-to-file via `oni-core`.

mod viewport;

use eframe::egui;
use oni_core::{build_params, default_settings, slice_to_path, CancelToken, JobConfig};
use oni_geo::{
    stl::load_stl_path, Aabb, Mesh, PositionedModel, SupportConfig, SupportGenerator,
    SupportStructure, Vec2, Vec3,
};
use oni_profiles::{PrinterProfile, PrintSettings, ProfileRegistry};
use oni_slice::{MultiSlicer, SliceParams, Slicer};
use oni_support::AutoSupportGenerator;
use oni_types::{AntiAlias, FormatId, Mirror, Resolution};
use std::path::{Path, PathBuf};
use viewport::{
    build_volume_box, plate_grid, Camera, LineVertex, Projection, Scene, Vertex, Viewport,
};

/// Max raster size for the 2D mask preview (it now fills the central workspace, so go crisp).
const PREVIEW_MAX_PX: u32 = 1024;
/// How many entries the recent-projects list / resume offer keeps.
const MAX_RECENT: usize = 8;
const COLOR_SELECTED: [f32; 3] = [0.95, 0.62, 0.25];
const COLOR_NORMAL: [f32; 3] = [0.55, 0.60, 0.72];
/// Support geometry in the viewport (distinct teal so it reads against the model).
const COLOR_SUPPORT: [f32; 3] = [0.25, 0.72, 0.66];
/// Islands the auto-supporter couldn't anchor — drawn as red markers so the user can fix them.
const COLOR_UNSUPPORTED: [f32; 3] = [0.95, 0.25, 0.22];
/// Build-volume box edges: muted by default, warning-red when a model overshoots the build height.
const BUILD_BOX_COLOR: [f32; 3] = [0.34, 0.40, 0.52];
const BUILD_BOX_OVER_COLOR: [f32; 3] = [0.90, 0.28, 0.24];
/// UI accent (amber) — active tab, selections, focus. Mirrors the viewport's selected-object colour.
const ACCENT: egui::Color32 = egui::Color32::from_rgb(238, 158, 64);
const WARN: egui::Color32 = egui::Color32::from_rgb(230, 110, 60);

/// What a viewport drag is currently doing.
#[derive(Clone, Copy)]
enum DragMode {
    None,
    Orbit,
    Move { index: usize, grab: Vec2 },
    GizmoTranslate { axis: usize, s_grab: f32, pos_grab: [f32; 3], origin: Vec3 },
    GizmoScale { axis: usize, s_grab: f32, scale_grab: f32, origin: Vec3 },
    GizmoRotate { axis: usize, origin: Vec3, last_angle: f32 },
    /// Dragging a clip-range handle (`top` = the upper handle that strips from the top down).
    ClipHandle { top: bool },
}

/// Which transform gizmo is active (mutually exclusive).
#[derive(Clone, Copy, PartialEq)]
enum GizmoMode {
    Translate,
    Rotate,
    Scale,
}

/// How many supports — maps to point spacing (smaller spacing = more, denser supports).
#[derive(Clone, Copy, PartialEq)]
enum SupportDensity {
    Low,
    Medium,
    High,
    VeryHigh,
}

impl SupportDensity {
    const ALL: [SupportDensity; 4] = [
        SupportDensity::Low,
        SupportDensity::Medium,
        SupportDensity::High,
        SupportDensity::VeryHigh,
    ];
    fn spacing_mm(self) -> f32 {
        match self {
            SupportDensity::Low => 6.0,
            SupportDensity::Medium => 3.0,
            SupportDensity::High => 2.0,
            SupportDensity::VeryHigh => 1.3,
        }
    }
    fn label(self) -> &'static str {
        match self {
            SupportDensity::Low => "Low",
            SupportDensity::Medium => "Medium",
            SupportDensity::High => "High",
            SupportDensity::VeryHigh => "Very high",
        }
    }
}

/// How beefy each support is — maps to pillar/tip/foot sizing. Combine with density: e.g. dense +
/// Light = many gentle supports (little scarring), sparse + Heavy = a few strong ones.
#[derive(Clone, Copy, PartialEq)]
enum SupportStrength {
    Light,
    Medium,
    Heavy,
}

impl SupportStrength {
    const ALL: [SupportStrength; 3] = [
        SupportStrength::Light,
        SupportStrength::Medium,
        SupportStrength::Heavy,
    ];
    /// `(pillar_radius, contact_radius, base_radius)` in mm.
    fn radii(self) -> (f32, f32, f32) {
        match self {
            SupportStrength::Light => (0.4, 0.10, 1.0),
            SupportStrength::Medium => (0.6, 0.15, 1.5),
            SupportStrength::Heavy => (0.9, 0.25, 2.2),
        }
    }
    fn label(self) -> &'static str {
        match self {
            SupportStrength::Light => "Light",
            SupportStrength::Medium => "Medium",
            SupportStrength::Heavy => "Heavy",
        }
    }
    fn apply(self, cfg: &mut SupportConfig) {
        let (p, c, b) = self.radii();
        cfg.pillar_radius_mm = p;
        cfg.contact_radius_mm = c;
        cfg.base_radius_mm = b;
    }
}

/// Which workflow tab the left tools panel is showing.
#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Prepare,
    Supports,
    Print,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Print, Tab::Prepare, Tab::Supports];
    fn label(self) -> &'static str {
        match self {
            Tab::Prepare => "Prepare",
            Tab::Supports => "Supports",
            Tab::Print => "Print",
        }
    }
}

/// What the central workspace shows: the 3D solid view or the 2D mask of the active layer.
#[derive(Clone, Copy, PartialEq)]
enum ViewMode {
    Solid3D,
    Mask2D,
}

impl ViewMode {
    fn label(self) -> &'static str {
        match self {
            ViewMode::Solid3D => "3D",
            ViewMode::Mask2D => "2D mask",
        }
    }
}

/// User preferences shown in the Settings window. Persisted across sessions via eframe storage.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Settings {
    /// Invert the vertical axis when orbiting the camera. On by default.
    invert_orbit_y: bool,
    /// On startup, offer to resume the most recent project. On by default.
    offer_resume: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            invert_orbit_y: true,
            offer_resume: true,
        }
    }
}

/// One entry in the recent-projects list (persisted, most-recent first).
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct RecentProject {
    path: String,
}

/// One mesh placed on the build plate with its own transform.
struct SceneObject {
    name: String,
    mesh: Mesh,
    rot: [f32; 3],  // degrees
    scale_pct: f32, // percent
    pos: [f32; 3],  // plate mm: (x, y) center, z lift
    /// Auto-generated supports (world space) + the transform they were built for. Cleared when the
    /// object moves so stale supports never get sliced.
    supports: Option<SupportStructure>,
    support_xform: Option<([f32; 3], f32, [f32; 3])>,
}

impl SceneObject {
    fn new(name: String, mesh: Mesh, rot: [f32; 3], scale_pct: f32, pos: [f32; 3]) -> Self {
        Self {
            name,
            mesh,
            rot,
            scale_pct,
            pos,
            supports: None,
            support_xform: None,
        }
    }

    /// Positioned model: scale + rotate about the mesh centroid, drop onto the plate, then place.
    fn positioned(&self) -> PositionedModel {
        oni_geo::place_on_plate(
            self.mesh.clone(),
            self.scale_pct / 100.0,
            [
                self.rot[0].to_radians(),
                self.rot[1].to_radians(),
                self.rot[2].to_radians(),
            ],
            Vec3::new(self.pos[0], self.pos[1], self.pos[2]),
        )
    }

    /// Positioned model with its supports attached, so the slicer/preview include them.
    fn positioned_for_slice(&self) -> PositionedModel {
        let mut pm = self.positioned();
        pm.supports = self.supports.clone();
        pm
    }

    /// Key identifying the current placement; supports generated for a different key are stale.
    fn xform_key(&self) -> ([f32; 3], f32, [f32; 3]) {
        (self.rot, self.scale_pct, self.pos)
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
    // Resin/print-profile filter — a printer → brand → type → color → layer-height cascade that
    // resolves to a matched PrintProfile. `applied_print` is the id currently resolved (None = the
    // settings are custom / nothing uniquely matched).
    resin_brand: Option<String>,
    resin_material: Option<String>,
    resin_color: Option<String>,
    resin_layer_um: Option<u32>,
    applied_print: Option<String>,
    layer_height_um: u32,
    normal_exposure: f32,
    bottom_exposure: f32,
    aa: u8,
    format: FormatId,
    objects: Vec<SceneObject>,
    selected: Option<usize>,
    status: String,
    /// Active workflow tab in the left tools panel.
    tab: Tab,
    /// Whether the central workspace shows the 3D view or the 2D mask of the active layer.
    view_mode: ViewMode,

    // Layer preview (the 2D mask of the active/cut layer = `clip_hi`).
    slicer: Option<MultiSlicer>,
    preview_params: Option<SliceParams>,
    layer_count: u32,
    texture: Option<egui::TextureHandle>,
    preview_dirty: bool,
    needs_rebuild: bool,

    // 3D-view layer-range clip: only layers in `[clip_lo, clip_hi]` are drawn (a render-only cut,
    // no re-slice), so you can strip the model from the top down / bottom up to look inside.
    clip_lo: u32,
    clip_hi: u32,
    /// Layer index currently uploaded as the 3D solid cross-section cap (so we re-slice it only when
    /// the cut moves). `None` = no cap / needs refresh.
    cap_idx: Option<u32>,
    /// True when some object exceeds the printer's build height (Z); drives the red box + warning.
    over_height: bool,

    // 3D viewport.
    viewport: Option<Viewport>,
    cam: Camera,
    scene_upload: Option<Scene>,
    object_aabbs: Vec<Aabb>,
    drag_mode: DragMode,
    panning: bool,
    gizmo_mode: GizmoMode,
    settings: Settings,
    show_settings: bool,

    /// Auto-support tunables, applied when generating supports for the selected object.
    support_cfg: SupportConfig,
    support_density: SupportDensity,
    support_strength: SupportStrength,

    // Project session / recents.
    recent: Vec<RecentProject>,
    /// Set at startup to the project the resume banner offers; cleared once opened or dismissed.
    resume_offer: Option<PathBuf>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_style(&cc.egui_ctx);
        let reg = ProfileRegistry::with_bundled();
        let mut printer_ids: Vec<String> = reg.printers().map(|p| p.meta.id.0.clone()).collect();
        printer_ids.sort();

        let s = default_settings();
        let viewport = cc.wgpu_render_state.as_ref().map(Viewport::new);
        let settings = cc
            .storage
            .and_then(|s| eframe::get_value::<Settings>(s, "settings"))
            .unwrap_or_default();
        let recent: Vec<RecentProject> = cc
            .storage
            .and_then(|s| eframe::get_value::<Vec<RecentProject>>(s, "recent"))
            .unwrap_or_default();
        // Offer to resume the most recent project that still exists on disk.
        let resume_offer = settings
            .offer_resume
            .then(|| {
                recent
                    .iter()
                    .find(|r| Path::new(&r.path).is_file())
                    .map(|r| PathBuf::from(&r.path))
            })
            .flatten();
        let mut app = Self {
            reg,
            printer_ids,
            printer_idx: 0,
            resin_brand: None,
            resin_material: None,
            resin_color: None,
            resin_layer_um: None,
            applied_print: None,
            layer_height_um: s.layer_height_um,
            normal_exposure: s.exposure.normal_s,
            bottom_exposure: s.exposure.bottom_s,
            aa: 1,
            format: FormatId::Goo,
            objects: Vec::new(),
            selected: None,
            status: "Add a model to begin.".to_string(),
            tab: Tab::Prepare,
            view_mode: ViewMode::Solid3D,
            slicer: None,
            preview_params: None,
            layer_count: 0,
            texture: None,
            preview_dirty: false,
            needs_rebuild: false,
            clip_lo: 0,
            clip_hi: 0,
            cap_idx: None,
            over_height: false,
            viewport,
            cam: Camera::default(),
            scene_upload: None,
            object_aabbs: Vec::new(),
            drag_mode: DragMode::None,
            panning: false,
            gizmo_mode: GizmoMode::Translate,
            settings,
            show_settings: false,
            support_cfg: SupportConfig::default(),
            support_density: SupportDensity::Medium,
            support_strength: SupportStrength::Medium,
            recent,
            resume_offer,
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

    /// Frame the full build volume (centered on its Z midpoint, sized to the whole envelope). Used
    /// when the printer changes so the new Z height is fully visible.
    fn frame_build_volume(&mut self) {
        if let Some(p) = self.current_printer() {
            let b = p.build_size();
            self.cam.frame(b, (0.0, b.2));
        }
    }

    /// One positioned model per object (sliced together as a union by MultiSlicer).
    fn positioned_models(&self) -> Vec<PositionedModel> {
        self.objects.iter().map(|o| o.positioned()).collect()
    }

    /// Analyze the object and auto-generate supports for its current placement (synchronous).
    fn generate_supports(&mut self, idx: usize) {
        let Some(obj) = self.objects.get(idx) else {
            return;
        };
        if obj.mesh.is_empty() {
            self.status = "Object has no geometry to support.".to_string();
            return;
        }
        let pm = obj.positioned();
        let cfg = self.support_cfg;
        match AutoSupportGenerator.generate(&pm, &cfg) {
            Ok(s) => {
                let n = s.tips.len();
                let unsupported = s.unsupported.len();
                let key = self.objects[idx].xform_key();
                self.objects[idx].supports = Some(s);
                self.objects[idx].support_xform = Some(key);
                self.needs_rebuild = true;
                self.status = if unsupported > 0 {
                    format!(
                        "Generated {n} supports · ⚠ {unsupported} island(s) couldn't attach (shown red) — support manually or enable on-model."
                    )
                } else {
                    format!("Generated {n} supports.")
                };
            }
            Err(e) => self.status = format!("Support generation failed: {e}"),
        }
    }

    fn clear_supports(&mut self, idx: usize) {
        if let Some(obj) = self.objects.get_mut(idx) {
            obj.supports = None;
            obj.support_xform = None;
            self.needs_rebuild = true;
            self.status = "Cleared supports.".to_string();
        }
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

    /// Recompute object AABBs, the viewport scene, and the slicer/preview from current objects.
    fn rebuild(&mut self) {
        self.needs_rebuild = false;
        let Some(printer) = self.current_printer() else {
            return;
        };
        // Drop supports left stale by a placement change (they're absolute world geometry).
        for o in self.objects.iter_mut() {
            if o.supports.is_some() && o.support_xform != Some(o.xform_key()) {
                o.supports = None;
                o.support_xform = None;
            }
        }
        let models = self.positioned_models();
        self.object_aabbs = models
            .iter()
            .map(|m| m.world_aabb().unwrap_or_else(|| Aabb::from_point(Vec3::ZERO)))
            .collect();
        let build = printer.build_size();
        self.over_height = self.object_aabbs.iter().any(|bb| bb.max.z > build.2 + 1e-3);
        let mut scene = scene_from_models(&models, self.selected, build, self.over_height);
        add_supports_to_scene(&mut scene, &self.objects);
        if let Some(aabb) = self.selected.and_then(|s| self.object_aabbs.get(s)) {
            scene.grid.extend(gizmo_lines(self.gizmo_mode, aabb));
        }
        self.scene_upload = Some(scene);

        if models.is_empty() {
            self.slicer = None;
            self.preview_params = None;
            self.layer_count = 0;
            self.clip_lo = 0;
            self.clip_hi = 0;
            self.texture = None;
        } else {
            let slice_models: Vec<PositionedModel> =
                self.objects.iter().map(|o| o.positioned_for_slice()).collect();
            let slicer = MultiSlicer::new(&slice_models);
            let settings = self.settings_from_ui();
            let full = build_params(&printer, &settings);
            let (_zmin, zmax) = slicer.z_extent_mm();
            let count = if zmax <= 0.0 {
                0
            } else {
                (zmax / full.layer_height_mm()).ceil() as u32
            };
            let prev_count = self.layer_count;
            self.layer_count = count;
            // Reset the clip band to "show everything" whenever the layer count changes (model or
            // settings edited); otherwise keep the user's current cut.
            if count != prev_count {
                self.clip_lo = 0;
                self.clip_hi = count;
            } else {
                self.clip_lo = self.clip_lo.min(count);
                self.clip_hi = self.clip_hi.clamp(self.clip_lo, count);
            }
            self.preview_params = Some(downscale_params(full, PREVIEW_MAX_PX));
            self.slicer = Some(slicer);
            self.preview_dirty = true;
            self.cap_idx = None; // force the 3D cross-section cap to re-slice
        }
    }

    /// Draw the right-edge two-handle layer-range slider over the viewport.
    /// Right-edge layer slider. `single` = just the top (`clip_hi`) handle for the 2D mask; otherwise
    /// the two-handle range that clips the 3D view.
    fn draw_clip_slider(&self, ui: &egui::Ui, rect: egui::Rect, single: bool) {
        if self.layer_count == 0 {
            return;
        }
        let max = self.layer_count;
        let (top, bottom, cx) = clip_track(rect);
        let p = ui.painter_at(rect);

        // Track.
        let track = egui::Rect::from_min_max(egui::pos2(cx - 3.0, top), egui::pos2(cx + 3.0, bottom));
        p.rect_filled(track, 3.0, egui::Color32::from_black_alpha(150));
        p.rect_stroke(track, 3.0, egui::Stroke::new(1.0, egui::Color32::from_gray(80)));

        let y_hi = clip_val_to_y(self.clip_hi, max, top, bottom);
        let y_lo = clip_val_to_y(self.clip_lo, max, top, bottom);
        if !single {
            // Active (visible) band between the two handles.
            let band = egui::Rect::from_min_max(egui::pos2(cx - 3.0, y_hi), egui::pos2(cx + 3.0, y_lo));
            p.rect_filled(band, 3.0, egui::Color32::from_rgb(86, 152, 235));
        }

        let dragging = matches!(self.drag_mode, DragMode::ClipHandle { .. });
        let face = if dragging {
            egui::Color32::from_rgb(120, 180, 255)
        } else {
            egui::Color32::from_gray(235)
        };
        // In single mode only the top (active-layer) handle; in range mode both.
        let handles: &[(f32, u32)] = if single {
            &[(y_hi, self.clip_hi)]
        } else {
            &[(y_hi, self.clip_hi), (y_lo, self.clip_lo)]
        };
        for &(y, label) in handles {
            p.circle(
                egui::pos2(cx, y),
                6.5,
                face,
                egui::Stroke::new(1.5, egui::Color32::from_gray(30)),
            );
            let text = if single {
                format!("{label} / {max}")
            } else {
                label.to_string()
            };
            p.text(
                egui::pos2(cx - 12.0, y),
                egui::Align2::RIGHT_CENTER,
                text,
                egui::FontId::proportional(11.0),
                egui::Color32::from_gray(220),
            );
        }
    }

    /// The 3D solid workspace: orbit/pan/gizmos, range clip slider, and the rendered viewport.
    fn workspace_3d(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        frame: &mut eframe::Frame,
        rect: egui::Rect,
        response: &egui::Response,
    ) {
        let Some(vp) = self.viewport.as_mut() else {
            ui.centered_and_justified(|ui| {
                ui.weak("3D viewport unavailable (wgpu backend not active).");
            });
            return;
        };
        let ppp = ctx.pixels_per_point();
        let w = ((rect.width() * ppp) as u32).max(1);
        let h = ((rect.height() * ppp) as u32).max(1);
        let aspect = w as f32 / h as f32;

        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.cam.distance = (self.cam.distance * (1.0 - scroll * 0.002)).clamp(5.0, 8000.0);
            }
        }

        // Right-drag pans the scene. A latch keeps panning going even if the cursor leaves mid-drag.
        let (sec_down, sec_pressed, pdelta) = ui.input(|i| {
            (
                i.pointer.secondary_down(),
                i.pointer.button_pressed(egui::PointerButton::Secondary),
                i.pointer.delta(),
            )
        });
        if sec_pressed && response.contains_pointer() {
            self.panning = true;
        }
        if !sec_down {
            self.panning = false;
        }
        if self.panning && pdelta != egui::Vec2::ZERO {
            let world_per_pt =
                2.0 * self.cam.distance * 22.5f32.to_radians().tan() / rect.height().max(1.0);
            let (right, up) = self.cam.basis();
            self.cam.target += (-pdelta.x * right + pdelta.y * up) * world_per_pt;
        }

        // Click selects the object under the cursor, or deselects on blank space.
        if response.clicked() {
            if let Some(pp) = response.interact_pointer_pos() {
                if let Some(top) =
                    clip_handle_hit(rect, pp, self.clip_lo, self.clip_hi, self.layer_count, false)
                {
                    set_clip_from_y(&mut self.clip_lo, &mut self.clip_hi, self.layer_count, top, pp.y, rect);
                } else {
                    let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                    let on_gizmo = self
                        .selected
                        .and_then(|s| self.object_aabbs.get(s))
                        .is_some_and(|aabb| {
                            let (origin, len) = gizmo_geom(aabb);
                            match self.gizmo_mode {
                                GizmoMode::Rotate => pick_gizmo_ring(origin, len, o, d).is_some(),
                                _ => pick_gizmo_axis(origin, len, o, d).is_some(),
                            }
                        });
                    if !on_gizmo {
                        self.selected = pick_object(&self.object_aabbs, o, d);
                        self.needs_rebuild = true;
                    }
                }
            }
        }

        // A LEFT drag on the selected object's gizmo manipulates it; on a body it moves on the plate;
        // on empty space it orbits. (Right-drag is panning, handled above.)
        if response.drag_started_by(egui::PointerButton::Primary) {
            self.drag_mode = DragMode::Orbit;
            if let Some(pp) = response.interact_pointer_pos() {
                if let Some(top) =
                    clip_handle_hit(rect, pp, self.clip_lo, self.clip_hi, self.layer_count, false)
                {
                    self.drag_mode = DragMode::ClipHandle { top };
                    set_clip_from_y(&mut self.clip_lo, &mut self.clip_hi, self.layer_count, top, pp.y, rect);
                } else {
                    let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                    let mut handled = false;
                    if let Some(s) = self.selected {
                        if let Some(aabb) = self.object_aabbs.get(s) {
                            let (origin, len) = gizmo_geom(aabb);
                            let gizmo = match self.gizmo_mode {
                                GizmoMode::Translate => pick_gizmo_axis(origin, len, o, d).map(
                                    |(axis, sp)| DragMode::GizmoTranslate {
                                        axis,
                                        s_grab: sp,
                                        pos_grab: self.objects[s].pos,
                                        origin,
                                    },
                                ),
                                GizmoMode::Scale => pick_gizmo_axis(origin, len, o, d).map(
                                    |(axis, sp)| DragMode::GizmoScale {
                                        axis,
                                        s_grab: sp,
                                        scale_grab: self.objects[s].scale_pct,
                                        origin,
                                    },
                                ),
                                GizmoMode::Rotate => pick_gizmo_ring(origin, len, o, d).map(
                                    |(axis, angle)| DragMode::GizmoRotate {
                                        axis,
                                        origin,
                                        last_angle: angle,
                                    },
                                ),
                            };
                            if let Some(m) = gizmo {
                                self.drag_mode = m;
                                handled = true;
                            }
                        }
                    }
                    if !handled {
                        if let Some(i) = pick_object(&self.object_aabbs, o, d) {
                            self.selected = Some(i);
                            self.needs_rebuild = true;
                            let z0 = self.object_aabbs.get(i).map(|b| b.min.z).unwrap_or(0.0);
                            let grab = ray_plane_z(o, d, z0)
                                .map(|hit| {
                                    Vec2::new(self.objects[i].pos[0] - hit.x, self.objects[i].pos[1] - hit.y)
                                })
                                .unwrap_or(Vec2::ZERO);
                            self.drag_mode = DragMode::Move { index: i, grab };
                        }
                    }
                }
            }
        }

        if response.dragged_by(egui::PointerButton::Primary) {
            match self.drag_mode {
                DragMode::Orbit => {
                    let dd = response.drag_delta();
                    self.cam.yaw -= dd.x * 0.01;
                    let s = if self.settings.invert_orbit_y { 1.0 } else { -1.0 };
                    self.cam.pitch = (self.cam.pitch + s * dd.y * 0.01).clamp(-1.4, 1.4);
                }
                DragMode::Move { index, grab } => {
                    if let Some(pp) = response.interact_pointer_pos() {
                        let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                        let z0 = self.object_aabbs.get(index).map(|b| b.min.z).unwrap_or(0.0);
                        if let Some(hit) = ray_plane_z(o, d, z0) {
                            if let Some(obj) = self.objects.get_mut(index) {
                                obj.pos[0] = hit.x + grab.x;
                                obj.pos[1] = hit.y + grab.y;
                                self.needs_rebuild = true;
                            }
                        }
                    }
                }
                DragMode::GizmoTranslate { axis, s_grab, pos_grab, origin } => {
                    if let Some(pp) = response.interact_pointer_pos() {
                        let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                        let u = [Vec3::X, Vec3::Y, Vec3::Z][axis];
                        if let Some((s, _, _)) = closest_axis_param(origin, u, o, d) {
                            if let Some(obj) = self.selected.and_then(|i| self.objects.get_mut(i)) {
                                obj.pos[axis] = pos_grab[axis] + (s - s_grab);
                                self.needs_rebuild = true;
                            }
                        }
                    }
                }
                DragMode::GizmoScale { axis, s_grab, scale_grab, origin } => {
                    if let Some(pp) = response.interact_pointer_pos() {
                        let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                        let u = [Vec3::X, Vec3::Y, Vec3::Z][axis];
                        if let Some((s, _, _)) = closest_axis_param(origin, u, o, d) {
                            if s_grab.abs() > 1e-3 {
                                if let Some(obj) = self.selected.and_then(|i| self.objects.get_mut(i)) {
                                    obj.scale_pct = (scale_grab * (s / s_grab)).clamp(1.0, 2000.0);
                                    self.needs_rebuild = true;
                                }
                            }
                        }
                    }
                }
                DragMode::GizmoRotate { axis, origin, last_angle } => {
                    if let Some(pp) = response.interact_pointer_pos() {
                        let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                        if let Some(angle) = ray_ring_angle(origin, axis, o, d) {
                            let delta = wrap_angle(angle - last_angle).to_degrees();
                            if let Some(obj) = self.selected.and_then(|i| self.objects.get_mut(i)) {
                                obj.rot[axis] += delta;
                                self.needs_rebuild = true;
                            }
                            self.drag_mode = DragMode::GizmoRotate { axis, origin, last_angle: angle };
                        }
                    }
                }
                DragMode::ClipHandle { top } => {
                    if let Some(pp) = response.interact_pointer_pos() {
                        set_clip_from_y(&mut self.clip_lo, &mut self.clip_hi, self.layer_count, top, pp.y, rect);
                    }
                }
                DragMode::None => {}
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            self.drag_mode = DragMode::None;
        }

        if let Some(scene) = self.scene_upload.take() {
            vp.set_scene(&scene);
        }
        let clip_z = if self.layer_count == 0 {
            (f32::MIN, f32::MAX)
        } else {
            let lh = self.layer_height_um as f32 / 1000.0;
            (self.clip_lo as f32 * lh, self.clip_hi as f32 * lh)
        };
        let uniforms = self.cam.uniforms(aspect, clip_z);

        // Cap the top cut with the rasterized cross-section so the cut reads as solid (matches 2D).
        // Re-slice only when the cut layer changes; otherwise the stored cap is just redrawn.
        let cut = self.layer_count > 0 && self.clip_hi < self.layer_count && !self.objects.is_empty();
        if cut {
            let idx = self.clip_hi.saturating_sub(1).min(self.layer_count - 1);
            if self.cap_idx != Some(idx) {
                if let (Some(slicer), Some(params)) = (&self.slicer, &self.preview_params) {
                    let mut p = params.clone();
                    p.mirror = Mirror::None; // 3D cap is world space, not LCD-mirrored
                    if let Ok(layer) = slicer.slice_layer(idx, &p) {
                        let (bw, bh) = p.build_size_mm();
                        let z = self.clip_hi as f32 * self.layer_height_um as f32 / 1000.0;
                        vp.set_cap(
                            layer.bitmap.width,
                            layer.bitmap.height,
                            &layer.bitmap.pixels,
                            [0.0, 0.0, bw, bh],
                            z,
                        );
                        self.cap_idx = Some(idx);
                    }
                }
            }
        } else {
            vp.clear_cap();
            self.cap_idx = None;
        }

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

        self.draw_clip_slider(ui, rect, false);
    }

    /// The 2D mask workspace: a full-size raster of the active (cut) layer + a single-handle slider.
    fn workspace_2d(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        rect: egui::Rect,
        response: &egui::Response,
    ) {
        if self.layer_count == 0 {
            ui.painter_at(rect).text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Add a model to preview layers.",
                egui::FontId::proportional(16.0),
                egui::Color32::from_gray(150),
            );
            return;
        }

        // Single-handle slider: grab/drag the active layer (latched via DragMode::ClipHandle).
        if response.clicked() {
            if let Some(pp) = response.interact_pointer_pos() {
                if clip_handle_hit(rect, pp, self.clip_lo, self.clip_hi, self.layer_count, true).is_some()
                {
                    set_clip_from_y(&mut self.clip_lo, &mut self.clip_hi, self.layer_count, true, pp.y, rect);
                    self.preview_dirty = true;
                }
            }
        }
        if response.drag_started_by(egui::PointerButton::Primary) {
            self.drag_mode = DragMode::None;
            if let Some(pp) = response.interact_pointer_pos() {
                if clip_handle_hit(rect, pp, self.clip_lo, self.clip_hi, self.layer_count, true).is_some()
                {
                    self.drag_mode = DragMode::ClipHandle { top: true };
                    set_clip_from_y(&mut self.clip_lo, &mut self.clip_hi, self.layer_count, true, pp.y, rect);
                    self.preview_dirty = true;
                }
            }
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            if let DragMode::ClipHandle { top } = self.drag_mode {
                if let Some(pp) = response.interact_pointer_pos() {
                    set_clip_from_y(&mut self.clip_lo, &mut self.clip_hi, self.layer_count, top, pp.y, rect);
                    self.preview_dirty = true;
                }
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            self.drag_mode = DragMode::None;
        }

        self.update_texture(ctx);
        if let Some(tex) = &self.texture {
            let img = tex.size_vec2();
            // Fit the mask into the area left of the slider, preserving aspect.
            let avail = egui::vec2((rect.width() - 44.0).max(1.0), (rect.height() - 16.0).max(1.0));
            let scale = (avail.x / img.x).min(avail.y / img.y);
            let draw = img * scale;
            let center = egui::pos2(rect.left() + (rect.width() - 44.0) * 0.5, rect.center().y);
            let img_rect = egui::Rect::from_center_size(center, draw);
            egui::Image::new(tex).paint_at(ui, img_rect);
        }
        self.draw_clip_slider(ui, rect, true);
    }

    fn add_object(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Model (STL / 3MF)", &["stl", "3mf", "onislicer"])
            .add_filter("STL mesh", &["stl"])
            .add_filter("3MF model", &["3mf", "onislicer"])
            .pick_file()
        else {
            return;
        };
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let is_3mf = ext == "3mf" || ext == "onislicer";

        // STL = one mesh; 3MF = any number of meshes with their build transforms baked in.
        let loaded: Result<Vec<(String, Mesh)>, String> = if is_3mf {
            oni_project::import_3mf_path(&path)
                .map(|v| v.into_iter().map(|im| (im.name, im.mesh)).collect())
                .map_err(|e| e.to_string())
        } else {
            load_stl_path(&path)
                .map(|m| vec![(file_name(&path), m)])
                .map_err(|e| e.to_string())
        };

        match loaded {
            Err(e) => self.status = format!("Failed to load: {e}"),
            Ok(meshes) if meshes.is_empty() => {
                self.status = format!("No objects found in {}.", file_name(&path))
            }
            Ok(meshes) => {
                let (cx, cy) = self
                    .current_printer()
                    .map(|p| {
                        let b = p.build_size();
                        (b.0 * 0.5, b.1 * 0.5)
                    })
                    .unwrap_or((50.0, 50.0));
                let added = meshes.len();
                for (name, mesh) in meshes {
                    // 3MF meshes carry their source placement (transform baked in): keep that XY
                    // layout and just drop to the plate. STL meshes have no placement → plate center.
                    let pos = if is_3mf {
                        let c = mesh.aabb().map(|bb| bb.center()).unwrap_or(Vec3::ZERO);
                        [c.x, c.y, 0.0]
                    } else {
                        [cx, cy, 0.0]
                    };
                    self.objects
                        .push(SceneObject::new(name, mesh, [0.0; 3], 100.0, pos));
                }
                self.selected = Some(self.objects.len() - 1);
                self.status =
                    format!("Added {} ({added} object(s)).", file_name(&path));
                // Preserve the source layout for 3MF imports; auto-arrange single STL adds.
                if is_3mf {
                    self.needs_rebuild = true;
                } else {
                    self.arrange();
                }
            }
        }
    }

    fn save_project(&mut self) {
        if self.current_printer().is_none() {
            self.status = "No printer selected.".to_string();
            return;
        }
        if self.objects.is_empty() {
            self.status = "Nothing to save.".to_string();
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("OniSlicer project", &["onislicer"])
            .set_file_name("project.onislicer")
            .save_file()
        else {
            return;
        };
        let resin_id = self
            .applied_print
            .as_deref()
            .and_then(|id| self.reg.print_profile(id))
            .map(|pp| pp.resin.0.clone());
        let project = oni_project::Project {
            printer_id: self.printer_ids.get(self.printer_idx).cloned().unwrap_or_default(),
            settings: self.settings_from_ui(),
            format: self.format,
            objects: self
                .objects
                .iter()
                .map(|o| oni_project::ProjectObject {
                    name: o.name.clone(),
                    mesh: o.mesh.clone(),
                    rotation_deg: o.rot,
                    scale_pct: o.scale_pct,
                    position_mm: o.pos,
                })
                .collect(),
            resin_id,
            print_profile_id: self.applied_print.clone(),
        };
        match oni_project::save_path(&project, &path) {
            Ok(()) => {
                self.push_recent(&path);
                self.status = format!("Saved {} ({} objects).", file_name(&path), self.objects.len())
            }
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    fn open_project(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("OniSlicer project", &["onislicer"])
            .pick_file()
        else {
            return;
        };
        self.load_project_from(path);
    }

    /// Load a `.onislicer` from a known path (used by Open, the Recent menu, and resume).
    fn load_project_from(&mut self, path: PathBuf) {
        let project = match oni_project::load_path(&path) {
            Ok(p) => p,
            Err(e) => {
                self.status = format!("Open failed: {e}");
                return;
            }
        };
        self.objects = project
            .objects
            .into_iter()
            .map(|o| SceneObject::new(o.name, o.mesh, o.rotation_deg, o.scale_pct, o.position_mm))
            .collect();
        self.selected = if self.objects.is_empty() { None } else { Some(0) };
        if let Some(i) = self.printer_ids.iter().position(|p| p == &project.printer_id) {
            self.printer_idx = i;
        }
        self.layer_height_um = project.settings.layer_height_um;
        self.normal_exposure = project.settings.exposure.normal_s;
        self.bottom_exposure = project.settings.exposure.bottom_s;
        self.aa = match project.settings.anti_alias {
            AntiAlias::None => 1,
            AntiAlias::Grayscale { samples } => samples.max(1),
        };
        self.format = project.format;
        // Restore the saved resin/print-profile selection (falls back to "custom" if it's not in
        // this install's profile registry); the loaded `settings` above remain authoritative.
        self.restore_resin_filter(project.print_profile_id.as_deref());
        self.resume_offer = None;
        self.push_recent(&path);
        self.status = format!("Opened {} ({} objects).", file_name(&path), self.objects.len());
        self.rebuild();
        self.frame_camera();
    }

    /// Reconstruct the resin-filter facets (brand/type/color/layer) from a saved print-profile id.
    fn restore_resin_filter(&mut self, print_id: Option<&str>) {
        self.resin_brand = None;
        self.resin_material = None;
        self.resin_color = None;
        self.resin_layer_um = None;
        self.applied_print = None;
        let Some(id) = print_id else {
            return;
        };
        let facets = self.reg.print_profile(id).map(|pp| {
            let resin = self.reg.resin(&pp.resin.0);
            (
                resin.map(|r| r.vendor.clone()).filter(|s| !s.is_empty()),
                resin.map(|r| r.material.clone()).filter(|s| !s.is_empty()),
                resin.and_then(|r| r.color.clone()).filter(|s| !s.is_empty()),
                pp.settings.layer_height_um,
            )
        });
        if let Some((brand, material, color, layer)) = facets {
            self.resin_brand = brand;
            self.resin_material = material;
            self.resin_color = color;
            self.resin_layer_um = Some(layer);
            self.applied_print = Some(id.to_string());
        }
    }

    /// Move `path` to the front of the recent list (dedup).
    fn push_recent(&mut self, path: &Path) {
        let p = path.to_string_lossy().to_string();
        self.recent.retain(|r| r.path != p);
        self.recent.insert(0, RecentProject { path: p });
        self.recent.truncate(MAX_RECENT);
    }

    fn update_texture(&mut self, ctx: &egui::Context) {
        if !self.preview_dirty || self.layer_count == 0 {
            return;
        }
        let (Some(slicer), Some(params)) = (&self.slicer, &self.preview_params) else {
            return;
        };
        // The active layer is the top clip handle (`clip_hi`) — the cut surface in 3D.
        let idx = self.clip_hi.saturating_sub(1).min(self.layer_count - 1);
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
        let models: Vec<PositionedModel> =
            self.objects.iter().map(|o| o.positioned_for_slice()).collect();
        if models.is_empty() {
            self.status = "No objects to slice.".to_string();
            return;
        }
        let format = self.format;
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

    /// Persistent top bar: File menu, printer selector + build info/warning, Settings.
    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let mut do_open = false;
        let mut do_save = false;
        let mut do_add = false;
        let mut open_recent: Option<PathBuf> = None;
        let mut open_settings = false;
        let recent = self.recent.clone();

        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("✦ OniSlicer").strong().color(ACCENT));
            ui.separator();
            ui.menu_button("File", |ui| {
                if ui.button("Open project…").clicked() {
                    do_open = true;
                    ui.close_menu();
                }
                if ui.button("Save project…").clicked() {
                    do_save = true;
                    ui.close_menu();
                }
                ui.add_enabled_ui(!recent.is_empty(), |ui| {
                    ui.menu_button("Open recent", |ui| {
                        for r in &recent {
                            let name = Path::new(&r.path)
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| r.path.clone());
                            if ui.button(name).clicked() {
                                open_recent = Some(PathBuf::from(&r.path));
                                ui.close_menu();
                            }
                        }
                    });
                });
                ui.separator();
                if ui.button("➕ Add model…").clicked() {
                    do_add = true;
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("⚙ Settings…").clicked() {
                    open_settings = true;
                    ui.close_menu();
                }
            });

            // View controls live where the ⚙ button used to: right-aligned, so they read
            // "… [Projection] [3D/2D]" (right_to_left adds the rightmost item first).
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let prev_view = self.view_mode;
                egui::ComboBox::from_id_salt("view-mode-combo")
                    .selected_text(self.view_mode.label())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.view_mode, ViewMode::Solid3D, "3D");
                        ui.selectable_value(&mut self.view_mode, ViewMode::Mask2D, "2D mask");
                    })
                    .response
                    .on_hover_text("Workspace view");
                if self.view_mode != prev_view && self.view_mode == ViewMode::Mask2D {
                    self.preview_dirty = true;
                }
                // Projection only applies to the 3D view; greyed (not hidden) in 2D so nothing reflows.
                ui.add_enabled_ui(self.view_mode == ViewMode::Solid3D, |ui| {
                    egui::ComboBox::from_id_salt("projection-combo")
                        .selected_text(match self.cam.projection {
                            Projection::Perspective => "Perspective",
                            Projection::Orthographic => "Orthographic",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.cam.projection,
                                Projection::Perspective,
                                "Perspective",
                            );
                            ui.selectable_value(
                                &mut self.cam.projection,
                                Projection::Orthographic,
                                "Orthographic",
                            );
                        })
                        .response
                        .on_hover_text("Projection");
                });
            });
        });

        if do_open {
            self.open_project();
        }
        if do_save {
            self.save_project();
        }
        if do_add {
            self.add_object();
        }
        if let Some(path) = open_recent {
            self.load_project_from(path);
        }
        if open_settings {
            self.show_settings = true;
        }
    }

    /// Workflow tabs at the top of the tools panel.
    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for t in Tab::ALL {
                if ui.selectable_label(self.tab == t, t.label()).clicked() {
                    self.tab = t;
                }
            }
        });
    }

    /// Prepare tab: objects on the plate + the selected object's transform.
    fn prepare_tab(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        section(ui, "Objects", |ui| {
            ui.horizontal(|ui| {
                if ui.button("➕ Add model…").clicked() {
                    self.add_object();
                }
                if !self.objects.is_empty() && ui.button("Arrange").clicked() {
                    self.arrange();
                }
            });
            let names: Vec<String> = self.objects.iter().map(|o| o.name.clone()).collect();
            if names.is_empty() {
                ui.weak("No models yet — Add a model to begin.");
            }
            let sel = self.selected;
            let mut new_selected = None;
            let mut to_remove = None;
            for (i, name) in names.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.selectable_label(Some(i) == sel, name.clone()).clicked() {
                        new_selected = Some(i);
                    }
                    if ui.small_button("✕").clicked() {
                        to_remove = Some(i);
                    }
                });
            }
            if let Some(i) = new_selected {
                self.selected = Some(i);
                changed = true;
            }
            if let Some(i) = to_remove {
                self.objects.remove(i);
                self.selected = match self.selected {
                    _ if self.objects.is_empty() => None,
                    Some(s) if s == i => None,
                    Some(s) if s > i => Some(s - 1),
                    other => other,
                };
                changed = true;
            }
        });

        if let Some(s) = self.selected {
            section(ui, "Transform", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Gizmo");
                    changed |= ui.selectable_value(&mut self.gizmo_mode, GizmoMode::Translate, "Move").changed();
                    changed |= ui.selectable_value(&mut self.gizmo_mode, GizmoMode::Rotate, "Rotate").changed();
                    changed |= ui.selectable_value(&mut self.gizmo_mode, GizmoMode::Scale, "Scale").changed();
                });
                if let Some(o) = self.objects.get_mut(s) {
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
            });
        }
        if changed {
            self.needs_rebuild = true;
        }
    }

    /// Supports tab: auto-support settings + generate/clear for the selected object.
    fn supports_tab(&mut self, ui: &mut egui::Ui) {
        let Some(s) = self.selected else {
            ui.weak("Select an object in the Prepare tab to add supports.");
            return;
        };
        let mut do_generate = false;
        let mut do_clear = false;
        section(ui, "Auto-support", |ui| {
            let prev_density = self.support_density;
            egui::ComboBox::from_label("Density")
                .selected_text(self.support_density.label())
                .show_ui(ui, |ui| {
                    for d in SupportDensity::ALL {
                        ui.selectable_value(&mut self.support_density, d, d.label());
                    }
                });
            if self.support_density != prev_density {
                self.support_cfg.point_spacing_mm = self.support_density.spacing_mm();
            }
            let prev_strength = self.support_strength;
            egui::ComboBox::from_label("Strength")
                .selected_text(self.support_strength.label())
                .show_ui(ui, |ui| {
                    for st in SupportStrength::ALL {
                        ui.selectable_value(&mut self.support_strength, st, st.label());
                    }
                });
            if self.support_strength != prev_strength {
                self.support_strength.apply(&mut self.support_cfg);
            }
            ui.horizontal(|ui| {
                ui.label("Overhang °");
                ui.add(egui::DragValue::new(&mut self.support_cfg.overhang_angle_deg).speed(1.0));
                ui.label("Spacing mm");
                ui.add(egui::DragValue::new(&mut self.support_cfg.point_spacing_mm).speed(0.1));
            });
            ui.horizontal(|ui| {
                ui.label("Pillar r");
                ui.add(egui::DragValue::new(&mut self.support_cfg.pillar_radius_mm).speed(0.05));
                ui.label("Tip r");
                ui.add(egui::DragValue::new(&mut self.support_cfg.contact_radius_mm).speed(0.01));
            });
            ui.checkbox(&mut self.support_cfg.allow_on_model, "Allow supports on model");
            self.support_cfg.overhang_angle_deg = self.support_cfg.overhang_angle_deg.clamp(5.0, 85.0);
            self.support_cfg.point_spacing_mm = self.support_cfg.point_spacing_mm.clamp(0.5, 20.0);
            self.support_cfg.pillar_radius_mm = self.support_cfg.pillar_radius_mm.clamp(0.1, 3.0);
            self.support_cfg.contact_radius_mm = self.support_cfg.contact_radius_mm.clamp(0.05, 1.0);

            let has = self.objects.get(s).map(|o| o.supports.is_some()).unwrap_or(false);
            let count = self
                .objects
                .get(s)
                .and_then(|o| o.supports.as_ref())
                .map(|x| x.tips.len())
                .unwrap_or(0);
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if ui.button("Generate supports").clicked() {
                    do_generate = true;
                }
                if has && ui.button("Clear").clicked() {
                    do_clear = true;
                }
            });
            if has {
                ui.weak(format!("{count} supports on this object."));
            } else {
                ui.weak("No supports yet — Generate to analyze overhangs + islands.");
            }
        });
        if do_generate {
            self.generate_supports(s);
        }
        if do_clear {
            self.clear_supports(s);
        }
    }

    /// Print tab: resin profile, print settings, output format, and the Slice action.
    fn print_tab(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let prev_printer = self.printer_idx;
        let printer_ids = self.printer_ids.clone();
        section(ui, "Printer", |ui| {
            egui::ComboBox::from_id_salt("printer-combo")
                .width(ui.available_width())
                .selected_text(printer_ids.get(self.printer_idx).cloned().unwrap_or_default())
                .show_ui(ui, |ui| {
                    for (i, id) in printer_ids.iter().enumerate() {
                        ui.selectable_value(&mut self.printer_idx, i, id.clone());
                    }
                });
            if let Some(p) = self.current_printer() {
                let (x, y, z) = p.build_size();
                ui.weak(format!("Build volume · {x:.0}×{y:.0}×{z:.0} mm"));
                if self.over_height {
                    let top = self.object_aabbs.iter().map(|bb| bb.max.z).fold(0.0_f32, f32::max);
                    ui.colored_label(WARN, format!("⚠ {top:.0} > {z:.0} mm Z"));
                }
            }
        });
        if self.printer_idx != prev_printer {
            // New printer = different matched profiles; reset the resin filter and re-frame.
            self.resin_brand = None;
            self.resin_material = None;
            self.resin_color = None;
            self.resin_layer_um = None;
            self.applied_print = None;
            self.frame_build_volume();
            self.needs_rebuild = true;
        }
        section(ui, "Resin profile", |ui| {
            changed |= self.resin_filter_ui(ui);
        });
        section(ui, "Print settings", |ui| {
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
            ui.horizontal(|ui| {
                ui.label("Output");
                egui::ComboBox::from_id_salt("output-format")
                    .selected_text(self.format.display_name())
                    .show_ui(ui, |ui| {
                        for f in [FormatId::Goo, FormatId::Ctb, FormatId::NanoDlp, FormatId::Svg] {
                            ui.selectable_value(&mut self.format, f, f.display_name());
                        }
                    });
            });
        });
        ui.add_space(6.0);
        let mut do_slice = false;
        ui.add_enabled_ui(!self.objects.is_empty(), |ui| {
            let btn = egui::Button::new(egui::RichText::new("Slice…").strong()).fill(ACCENT.gamma_multiply(0.85));
            if ui.add_sized([ui.available_width(), 30.0], btn).clicked() {
                do_slice = true;
            }
        });
        if do_slice {
            self.slice();
        }
        if changed {
            self.needs_rebuild = true;
        }
    }

    /// Status line pinned to the bottom of the tools panel.
    fn status_footer(&mut self, ui: &mut egui::Ui) {
        ui.label(self.status.clone());
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        egui::Window::new("Settings")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                section(ui, "Camera", |ui| {
                    ui.checkbox(&mut self.settings.invert_orbit_y, "Invert vertical orbit");
                });
                section(ui, "Projects", |ui| {
                    ui.checkbox(
                        &mut self.settings.offer_resume,
                        "Offer to resume recent project on startup",
                    );
                    ui.weak("Takes effect on next launch.");
                });
            });
        self.show_settings = open;
    }

    /// A dismissable top banner offering to resume the most recent project.
    fn resume_banner(&mut self, ctx: &egui::Context) {
        let Some(path) = self.resume_offer.clone() else {
            return;
        };
        let mut open = false;
        let mut dismiss = false;
        egui::TopBottomPanel::top("resume-banner")
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(38, 52, 70))
                    .inner_margin(egui::Margin::same(6.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("⟳ Resume “{}”?", file_name(&path)));
                    open = ui.button("Open").clicked();
                    dismiss = ui.button("Dismiss").clicked();
                });
            });
        if open {
            self.resume_offer = None;
            self.load_project_from(path);
        } else if dismiss {
            self.resume_offer = None;
        }
    }

    /// Flatten the matched print profiles for the selected printer into rows joined with their
    /// resin's facets (brand / type / color / layer height) — the data the cascade filters on.
    fn printer_print_rows(&self) -> Vec<PrintRow> {
        let Some(pid) = self.printer_ids.get(self.printer_idx).cloned() else {
            return Vec::new();
        };
        let dash = || "—".to_string();
        let mut rows: Vec<PrintRow> = self
            .reg
            .prints_for_printer(&pid)
            .map(|pp| {
                let r = self.reg.resin(&pp.resin.0);
                PrintRow {
                    id: pp.meta.id.0.clone(),
                    brand: r.map(|r| r.vendor.clone()).filter(|s| !s.is_empty()).unwrap_or_else(dash),
                    material: r.map(|r| r.material.clone()).filter(|s| !s.is_empty()).unwrap_or_else(dash),
                    color: r.and_then(|r| r.color.clone()).filter(|s| !s.is_empty()).unwrap_or_else(dash),
                    layer_um: pp.settings.layer_height_um,
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            a.brand
                .cmp(&b.brand)
                .then(a.material.cmp(&b.material))
                .then(a.color.cmp(&b.color))
                .then(b.layer_um.cmp(&a.layer_um))
        });
        rows
    }

    /// Render the resin-profile cascade (brand → type → color → layer height). Returns whether the
    /// applied settings changed.
    fn resin_filter_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let rows = self.printer_print_rows();
        if rows.is_empty() {
            ui.weak("No bundled profiles for this printer yet — set exposure manually below.");
            return false;
        }

        // Available options at each cascade stage, narrowed by the upstream selections.
        let after_brand: Vec<&PrintRow> =
            rows.iter().filter(|r| opt_eq(&self.resin_brand, &r.brand)).collect();
        let after_mat: Vec<&PrintRow> = after_brand
            .iter()
            .copied()
            .filter(|r| opt_eq(&self.resin_material, &r.material))
            .collect();
        let after_col: Vec<&PrintRow> = after_mat
            .iter()
            .copied()
            .filter(|r| opt_eq(&self.resin_color, &r.color))
            .collect();
        let brands = uniq_str(rows.iter().map(|r| r.brand.as_str()));
        let materials = uniq_str(after_brand.iter().map(|r| r.material.as_str()));
        let colors = uniq_str(after_mat.iter().map(|r| r.color.as_str()));
        let layers = uniq_u32(after_col.iter().map(|r| r.layer_um));

        let mut brand_changed = false;
        let mut mat_changed = false;
        let mut col_changed = false;
        let mut layer_changed = false;

        opt_combo(ui, "Brand", &mut self.resin_brand, &brands, &mut brand_changed);
        opt_combo(ui, "Type", &mut self.resin_material, &materials, &mut mat_changed);
        opt_combo(ui, "Color", &mut self.resin_color, &colors, &mut col_changed);
        layer_combo(ui, "Layer height", &mut self.resin_layer_um, &layers, &mut layer_changed);

        // Cascade reset: changing a facet invalidates everything below it.
        if brand_changed {
            self.resin_material = None;
            self.resin_color = None;
            self.resin_layer_um = None;
        }
        if mat_changed {
            self.resin_color = None;
            self.resin_layer_um = None;
        }
        if col_changed {
            self.resin_layer_um = None;
        }
        let touched = brand_changed || mat_changed || col_changed || layer_changed;

        // Resolve: the selection counts as "chosen" when exactly one profile remains.
        let mut changed_settings = false;
        if touched {
            let rows = self.printer_print_rows();
            let cands: Vec<&PrintRow> = rows
                .iter()
                .filter(|r| {
                    opt_eq(&self.resin_brand, &r.brand)
                        && opt_eq(&self.resin_material, &r.material)
                        && opt_eq(&self.resin_color, &r.color)
                        && self.resin_layer_um.map_or(true, |um| um == r.layer_um)
                })
                .collect();
            if cands.len() == 1 {
                let id = cands[0].id.clone();
                if self.applied_print.as_deref() != Some(id.as_str()) {
                    if let Some(s) = self.reg.print_profile(&id).map(|pp| pp.settings) {
                        self.layer_height_um = s.layer_height_um;
                        self.normal_exposure = s.exposure.normal_s;
                        self.bottom_exposure = s.exposure.bottom_s;
                        changed_settings = true;
                    }
                    self.applied_print = Some(id);
                }
            } else {
                self.applied_print = None;
            }
        }

        let label = self
            .applied_print
            .as_ref()
            .and_then(|id| self.reg.print_profile(id))
            .map(|pp| format!("✓ {}", pp.meta.name))
            .unwrap_or_else(|| "Custom — narrow the filters to load a profile".to_string());
        ui.weak(label);

        changed_settings
    }
}

/// One matched print profile flattened with its resin's filter facets.
#[derive(Clone)]
struct PrintRow {
    id: String,
    brand: String,
    material: String,
    color: String,
    layer_um: u32,
}

/// `None` (Any) matches everything; `Some(x)` matches only the value `x`.
fn opt_eq(sel: &Option<String>, val: &str) -> bool {
    sel.as_deref().map_or(true, |s| s == val)
}

/// Sorted-unique strings.
fn uniq_str<'a>(it: impl Iterator<Item = &'a str>) -> Vec<String> {
    it.collect::<std::collections::BTreeSet<&str>>()
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// Unique layer heights, coarsest first.
fn uniq_u32(it: impl Iterator<Item = u32>) -> Vec<u32> {
    it.collect::<std::collections::BTreeSet<u32>>()
        .into_iter()
        .rev()
        .collect()
}

/// A string-facet dropdown with an "Any" entry; sets `*changed` when the selection moves.
fn opt_combo(
    ui: &mut egui::Ui,
    label: &str,
    sel: &mut Option<String>,
    opts: &[String],
    changed: &mut bool,
) {
    egui::ComboBox::from_label(label)
        .selected_text(sel.clone().unwrap_or_else(|| "Any".to_string()))
        .show_ui(ui, |ui| {
            if ui.selectable_label(sel.is_none(), "Any").clicked() && sel.is_some() {
                *sel = None;
                *changed = true;
            }
            for o in opts {
                let picked = sel.as_deref() == Some(o.as_str());
                if ui.selectable_label(picked, o.as_str()).clicked() && !picked {
                    *sel = Some(o.clone());
                    *changed = true;
                }
            }
        });
}

/// A layer-height dropdown (µm) with an "Any" entry.
fn layer_combo(ui: &mut egui::Ui, label: &str, sel: &mut Option<u32>, opts: &[u32], changed: &mut bool) {
    egui::ComboBox::from_label(label)
        .selected_text(sel.map(|u| format!("{u} µm")).unwrap_or_else(|| "Any".to_string()))
        .show_ui(ui, |ui| {
            if ui.selectable_label(sel.is_none(), "Any").clicked() && sel.is_some() {
                *sel = None;
                *changed = true;
            }
            for &u in opts {
                let picked = *sel == Some(u);
                if ui.selectable_label(picked, format!("{u} µm")).clicked() && !picked {
                    *sel = Some(u);
                    *changed = true;
                }
            }
        });
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "settings", &self.settings);
        eframe::set_value(storage, "recent", &self.recent);
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.settings_window(ctx);
        egui::TopBottomPanel::top("menubar").show(ctx, |ui| self.menu_bar(ui));
        self.resume_banner(ctx);
        egui::SidePanel::left("tools")
            .min_width(300.0)
            .default_width(320.0)
            .show(ctx, |ui| {
                self.tab_bar(ui);
                ui.separator();
                // Status pinned to the bottom; the active tab fills the rest (scrollable).
                egui::TopBottomPanel::bottom("status-footer")
                    .show_inside(ui, |ui| self.status_footer(ui));
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        Tab::Prepare => self.prepare_tab(ui),
                        Tab::Supports => self.supports_tab(ui),
                        Tab::Print => self.print_tab(ui),
                    });
            });

        if self.needs_rebuild {
            self.rebuild();
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            let size = ui.available_size();
            let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
            match self.view_mode {
                ViewMode::Solid3D => self.workspace_3d(ui, ctx, frame, rect, &response),
                ViewMode::Mask2D => self.workspace_2d(ui, ctx, rect, &response),
            }
        });
    }
}

/// Apply the app's visual theme: refined dark visuals, one accent colour, gentle rounding + spacing.
fn setup_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    let mut v = egui::Visuals::dark();
    v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
    v.selection.stroke = egui::Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.6));
    v.window_rounding = egui::Rounding::same(6.0);
    v.menu_rounding = egui::Rounding::same(6.0);
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.rounding = egui::Rounding::same(4.0);
    }
    style.visuals = v;
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(8.0, 4.0);
    ctx.set_style(style);
}

/// A titled "card": an accent header label above a bordered, full-width group frame.
fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(2.0);
    ui.label(egui::RichText::new(title).strong().color(ACCENT));
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    ui.add_space(4.0);
}

/// Build viewport geometry from already-positioned models (selected highlighted) + plate grid +
/// the build-volume box (red when `over_height`, i.e. a model exceeds the printer's Z).
fn scene_from_models(
    models: &[PositionedModel],
    selected: Option<usize>,
    build: (f32, f32, f32),
    over_height: bool,
) -> Scene {
    let mut model = Vec::new();
    for (i, m) in models.iter().enumerate() {
        let color = if Some(i) == selected {
            COLOR_SELECTED
        } else {
            COLOR_NORMAL
        };
        for t in m.world_triangles() {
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
    let box_color = if over_height {
        BUILD_BOX_OVER_COLOR
    } else {
        BUILD_BOX_COLOR
    };
    let mut grid = plate_grid(build.0, build.1);
    grid.extend(build_volume_box(build.0, build.1, build.2, box_color));
    Scene { model, grid }
}

/// Overlay each object's realized support geometry into the scene, in the distinct support colour,
/// plus red cross markers for any island the auto-supporter couldn't anchor.
fn add_supports_to_scene(scene: &mut Scene, objects: &[SceneObject]) {
    for obj in objects {
        let Some(sup) = obj.supports.as_ref() else {
            continue;
        };
        if let Some(geom) = sup.geometry.as_ref() {
            for t in &geom.triangles {
                let normal = [t.normal.x, t.normal.y, t.normal.z];
                for v in t.vertices {
                    scene.model.push(Vertex {
                        pos: [v.x, v.y, v.z],
                        normal,
                        color: COLOR_SUPPORT,
                    });
                }
            }
        }
        // Red 3D cross at each unsupported island.
        for p in &sup.unsupported {
            let c = p.pos;
            let r = 1.2;
            for d in [Vec3::X, Vec3::Y, Vec3::Z] {
                scene.grid.push(LineVertex { pos: [(c - d * r).x, (c - d * r).y, (c - d * r).z], color: COLOR_UNSUPPORTED });
                scene.grid.push(LineVertex { pos: [(c + d * r).x, (c + d * r).y, (c + d * r).z], color: COLOR_UNSUPPORTED });
            }
        }
    }
}

/// Slab ray/AABB test; returns the near hit distance if the ray hits the box.
fn ray_aabb(o: Vec3, d: Vec3, min: Vec3, max: Vec3) -> Option<f32> {
    let inv = Vec3::new(
        if d.x != 0.0 { 1.0 / d.x } else { f32::INFINITY },
        if d.y != 0.0 { 1.0 / d.y } else { f32::INFINITY },
        if d.z != 0.0 { 1.0 / d.z } else { f32::INFINITY },
    );
    let t1 = (min - o) * inv;
    let t2 = (max - o) * inv;
    let near = t1.min(t2).max_element();
    let far = t1.max(t2).min_element();
    if far >= near.max(0.0) {
        Some(if near >= 0.0 { near } else { far })
    } else {
        None
    }
}

// --- Layer-range clip slider (right-edge overlay) geometry ---

/// Vertical clip-slider track within the viewport `rect`: `(track_top_y, track_bottom_y, center_x)`.
/// Value 0 maps to the bottom, `max` to the top.
fn clip_track(rect: egui::Rect) -> (f32, f32, f32) {
    let margin = 18.0;
    let cx = (rect.right() - 26.0).max(rect.left());
    (rect.top() + margin, rect.bottom() - margin, cx)
}

/// Layer value -> track Y (0 at the bottom, `max` at the top).
fn clip_val_to_y(v: u32, max: u32, top: f32, bottom: f32) -> f32 {
    let t = if max == 0 { 0.0 } else { v as f32 / max as f32 };
    bottom + (top - bottom) * t
}

/// Track Y -> layer value, clamped to `0..=max`.
fn clip_y_to_val(y: f32, max: u32, top: f32, bottom: f32) -> u32 {
    if (bottom - top).abs() < 1e-3 {
        return 0;
    }
    let t = ((bottom - y) / (bottom - top)).clamp(0.0, 1.0);
    (t * max as f32).round() as u32
}

/// Move a clip handle to the pointer Y (`top` = upper handle), keeping `lo <= hi`. Free function
/// (mutates the two fields directly) so it can run while the viewport holds `&mut self.viewport`.
fn set_clip_from_y(clip_lo: &mut u32, clip_hi: &mut u32, max: u32, top: bool, y: f32, rect: egui::Rect) {
    if max == 0 {
        return;
    }
    let (t, b, _) = clip_track(rect);
    let v = clip_y_to_val(y, max, t, b);
    if top {
        *clip_hi = v.max(*clip_lo);
    } else {
        *clip_lo = v.min(*clip_hi);
    }
}

/// If the pointer is over the clip track, which handle it grabs: `Some(true)` = upper (top-down)
/// handle, `Some(false)` = lower (bottom-up) handle, picking the nearer one. `None` otherwise. In
/// `single` mode only the upper handle exists, so any grab on the track returns `Some(true)`.
fn clip_handle_hit(
    rect: egui::Rect,
    pp: egui::Pos2,
    lo: u32,
    hi: u32,
    max: u32,
    single: bool,
) -> Option<bool> {
    if max == 0 {
        return None;
    }
    let (top, bottom, cx) = clip_track(rect);
    if (pp.x - cx).abs() > 14.0 || pp.y < top - 14.0 || pp.y > bottom + 14.0 {
        return None;
    }
    if single {
        return Some(true);
    }
    let y_lo = clip_val_to_y(lo, max, top, bottom);
    let y_hi = clip_val_to_y(hi, max, top, bottom);
    Some((pp.y - y_hi).abs() <= (pp.y - y_lo).abs())
}

/// Ray / horizontal-plane (z = z0) intersection point.
fn ray_plane_z(o: Vec3, d: Vec3, z0: f32) -> Option<Vec3> {
    if d.z.abs() < 1e-6 {
        return None;
    }
    let t = (z0 - o.z) / d.z;
    (t >= 0.0).then(|| o + d * t)
}

/// Nearest object whose AABB the ray hits.
fn pick_object(aabbs: &[Aabb], o: Vec3, d: Vec3) -> Option<usize> {
    let mut best: Option<(f32, usize)> = None;
    for (i, bb) in aabbs.iter().enumerate() {
        if let Some(t) = ray_aabb(o, d, bb.min, bb.max) {
            if best.map_or(true, |(bt, _)| t < bt) {
                best = Some((t, i));
            }
        }
    }
    best.map(|(_, i)| i)
}

/// Map a screen pointer within `rect` to a world ray via the camera.
fn pointer_ray(cam: &Camera, rect: egui::Rect, pp: egui::Pos2, aspect: f32) -> (Vec3, Vec3) {
    let local = pp - rect.min;
    let ndc = Vec2::new(
        2.0 * local.x / rect.width() - 1.0,
        1.0 - 2.0 * local.y / rect.height(),
    );
    cam.ray(aspect, ndc)
}

/// Gizmo origin (object center) and axis-arm length, sized to the object.
fn gizmo_geom(aabb: &Aabb) -> (Vec3, f32) {
    let len = (aabb.size().max_element() * 0.6).max(5.0);
    (aabb.center(), len)
}

/// Closest-point parameters between an axis line (`origin + s*axis`, `axis` unit) and a ray.
/// Returns `(s, t, distance)`.
fn closest_axis_param(origin: Vec3, axis: Vec3, ro: Vec3, rd: Vec3) -> Option<(f32, f32, f32)> {
    let w0 = origin - ro;
    let b = axis.dot(rd);
    let denom = 1.0 - b * b;
    if denom.abs() < 1e-6 {
        return None; // axis and ray nearly parallel
    }
    let d = axis.dot(w0);
    let e = rd.dot(w0);
    let s = (b * e - d) / denom;
    let t = (e - b * d) / denom;
    let p_axis = origin + axis * s;
    let p_ray = ro + rd * t;
    Some((s, t, (p_axis - p_ray).length()))
}

/// Pick the translate-gizmo axis (0=X,1=Y,2=Z) the ray is closest to, with its `s` parameter.
fn pick_gizmo_axis(origin: Vec3, len: f32, ro: Vec3, rd: Vec3) -> Option<(usize, f32)> {
    let axes = [Vec3::X, Vec3::Y, Vec3::Z];
    let thresh = len * 0.2;
    let mut best: Option<(f32, usize, f32)> = None;
    for (i, &u) in axes.iter().enumerate() {
        if let Some((s, t, dist)) = closest_axis_param(origin, u, ro, rd) {
            if t >= 0.0 && (0.0..=len * 1.25).contains(&s) && dist < thresh {
                if best.map_or(true, |(bd, _, _)| dist < bd) {
                    best = Some((dist, i, s));
                }
            }
        }
    }
    best.map(|(_, i, s)| (i, s))
}

fn ring_basis(axis: usize) -> (Vec3, Vec3) {
    match axis {
        0 => (Vec3::Y, Vec3::Z), // X ring lies in the YZ plane
        1 => (Vec3::Z, Vec3::X), // Y ring lies in the ZX plane
        _ => (Vec3::X, Vec3::Y), // Z ring lies in the XY plane
    }
}

/// Angle of the ray's hit on the rotate-gizmo ring plane (through `origin`, normal = axis).
fn ray_ring_angle(origin: Vec3, axis: usize, ro: Vec3, rd: Vec3) -> Option<f32> {
    let normal = [Vec3::X, Vec3::Y, Vec3::Z][axis];
    let denom = rd.dot(normal);
    if denom.abs() < 1e-6 {
        return None;
    }
    let t = (origin - ro).dot(normal) / denom;
    if t < 0.0 {
        return None;
    }
    let rel = (ro + rd * t) - origin;
    let (u, w) = ring_basis(axis);
    Some(rel.dot(w).atan2(rel.dot(u)))
}

/// Pick the rotate-gizmo ring (axis + grab angle) the ray crosses near its radius.
fn pick_gizmo_ring(origin: Vec3, radius: f32, ro: Vec3, rd: Vec3) -> Option<(usize, f32)> {
    let tol = radius * 0.18;
    let mut best: Option<(f32, usize, f32)> = None;
    for axis in 0..3 {
        let normal = [Vec3::X, Vec3::Y, Vec3::Z][axis];
        let denom = rd.dot(normal);
        if denom.abs() < 1e-6 {
            continue;
        }
        let t = (origin - ro).dot(normal) / denom;
        if t < 0.0 {
            continue;
        }
        let rel = (ro + rd * t) - origin;
        let err = (rel.length() - radius).abs();
        if err < tol {
            let (u, w) = ring_basis(axis);
            let angle = rel.dot(w).atan2(rel.dot(u));
            if best.map_or(true, |(be, _, _)| err < be) {
                best = Some((err, axis, angle));
            }
        }
    }
    best.map(|(_, axis, angle)| (axis, angle))
}

/// Wrap an angle to (-π, π].
fn wrap_angle(a: f32) -> f32 {
    use std::f32::consts::PI;
    (a + PI).rem_euclid(2.0 * PI) - PI
}

const GIZMO_COLORS: [[f32; 3]; 3] = [[0.90, 0.25, 0.25], [0.25, 0.80, 0.30], [0.35, 0.45, 0.95]];

fn line(v: &mut Vec<LineVertex>, a: Vec3, b: Vec3, color: [f32; 3]) {
    v.push(LineVertex { pos: [a.x, a.y, a.z], color });
    v.push(LineVertex { pos: [b.x, b.y, b.z], color });
}

/// Gizmo geometry for the selected object, depending on the active mode.
fn gizmo_lines(mode: GizmoMode, aabb: &Aabb) -> Vec<LineVertex> {
    let (origin, len) = gizmo_geom(aabb);
    let axes = [Vec3::X, Vec3::Y, Vec3::Z];
    let mut v = Vec::new();
    match mode {
        GizmoMode::Translate => {
            for axis in 0..3 {
                let tip = origin + axes[axis] * len;
                line(&mut v, origin, tip, GIZMO_COLORS[axis]);
                arrowhead(&mut v, tip, axes[axis], axis, len * 0.18, len * 0.07, GIZMO_COLORS[axis]);
            }
        }
        GizmoMode::Scale => {
            for axis in 0..3 {
                let tip = origin + axes[axis] * len;
                line(&mut v, origin, tip, GIZMO_COLORS[axis]);
                wire_cube(&mut v, tip, len * 0.06, GIZMO_COLORS[axis]);
            }
        }
        GizmoMode::Rotate => {
            let segs = 48;
            for axis in 0..3 {
                let (u, w) = ring_basis(axis);
                let mut prev = origin + u * len;
                for k in 1..=segs {
                    let th = std::f32::consts::TAU * k as f32 / segs as f32;
                    let p = origin + (u * th.cos() + w * th.sin()) * len;
                    line(&mut v, prev, p, GIZMO_COLORS[axis]);
                    prev = p;
                }
            }
        }
    }
    v
}

/// A small wireframe arrowhead (pyramid) at the tip of a translate-gizmo arm.
fn arrowhead(
    v: &mut Vec<LineVertex>,
    tip: Vec3,
    dir: Vec3,
    axis: usize,
    head_len: f32,
    head_rad: f32,
    color: [f32; 3],
) {
    let apex = tip + dir * head_len;
    let (u, w) = ring_basis(axis);
    let base = [
        tip + u * head_rad,
        tip + w * head_rad,
        tip - u * head_rad,
        tip - w * head_rad,
    ];
    for i in 0..4 {
        line(v, apex, base[i], color);
        line(v, base[i], base[(i + 1) % 4], color);
    }
}

/// A small wireframe cube centered at `center` (scale-gizmo handle).
fn wire_cube(v: &mut Vec<LineVertex>, center: Vec3, half: f32, color: [f32; 3]) {
    let mut corners = [Vec3::ZERO; 8];
    for x in 0..2 {
        for y in 0..2 {
            for z in 0..2 {
                let s = |b: usize| if b == 1 { half } else { -half };
                corners[x * 4 + y * 2 + z] = center + Vec3::new(s(x), s(y), s(z));
            }
        }
    }
    const EDGES: [(usize, usize); 12] = [
        (0, 4), (1, 5), (2, 6), (3, 7),
        (0, 2), (1, 3), (4, 6), (5, 7),
        (0, 1), (2, 3), (4, 5), (6, 7),
    ];
    for &(a, b) in &EDGES {
        line(v, corners[a], corners[b], color);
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
