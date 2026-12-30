// SPDX-License-Identifier: AGPL-3.0-or-later
//! The layer view: one layer of the print, seen from above, as the printer will expose it.
//!
//! Only the part of the plate that is on screen is sliced, at the resolution of the screen, so
//! the picture is sharp at every zoom and costs the same whatever the panel. Zoomed out, a screen
//! pixel covers several printer pixels and the slice is a preview. Zoomed in far enough that a
//! printer pixel is at least a screen pixel, the slice is made **on the printer's own pixel
//! grid** with the job's anti-aliasing and X/Y compensation: what is drawn is what is exposed.
//!
//! The view is not mirrored: it shows the plate from above, like the 3D view, whatever the panel
//! does optically.

use crate::app::{Act, App, IssueKind};
use crate::sliced;
use crate::theme;
use glam::{Vec2, Vec3};
use oni_geo::{Mesh, Triangle};
use oni_scene::{ObjectId, PrintKey};
use oni_slice::{LayerBitmap, MultiSlicer, SliceParams, Slicer};
use oni_types::{AntiAlias, Mirror, Resolution};
use std::sync::Arc;

/// Printer pixels sliced beyond the visible window at native resolution, on top of the reach of
/// the X/Y compensation ([`compensation_px`]).
const NATIVE_PAD_PX: u32 = 8;
/// Screen points a printer pixel must cover before the pixel grid is drawn.
const GRID_FROM_PT: f32 = 7.0;
/// Zoom per scroll unit: the exponent's scale.
const ZOOM_SPEED: f32 = 0.0015;

/// The part of the plate to slice and how finely.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    /// World XY (mm) of the bitmap's pixel (0, 0).
    pub origin_mm: Vec2,
    /// Size of one bitmap pixel (mm), per axis.
    pub pixel_mm: Vec2,
    pub size_px: (u32, u32),
    /// True when the bitmap's pixels are the printer's pixels.
    pub native: bool,
}

impl Window {
    /// The window for a view centered on `center_mm` that shows `mm_per_px` millimeters per
    /// screen pixel on a screen area of `screen_px`. `pitch_mm` is the printer's pixel pitch and
    /// `reach_px` how far its compensation looks ([`compensation_px`]).
    pub fn new(
        center_mm: Vec2,
        mm_per_px: f32,
        screen_px: (u32, u32),
        pitch_mm: Vec2,
        reach_px: f32,
        max_side: u32,
    ) -> Self {
        let extent = Vec2::new(screen_px.0 as f32, screen_px.1 as f32) * mm_per_px;
        let lo = center_mm - extent * 0.5;
        if mm_per_px <= pitch_mm.min_element() {
            // Whole printer pixels, on the panel's grid (which starts at the plate's corner).
            let pad = NATIVE_PAD_PX as f32 + reach_px;
            let first = (lo / pitch_mm).floor() - Vec2::splat(pad);
            let count = (extent / pitch_mm).ceil() + Vec2::splat(2.0 * pad + 1.0);
            Self {
                origin_mm: first * pitch_mm,
                pixel_mm: pitch_mm,
                size_px: (
                    (count.x as u32).clamp(1, max_side),
                    (count.y as u32).clamp(1, max_side),
                ),
                native: true,
            }
        } else {
            Self {
                origin_mm: lo,
                pixel_mm: Vec2::splat(mm_per_px),
                size_px: (
                    screen_px.0.clamp(1, max_side),
                    screen_px.1.clamp(1, max_side),
                ),
                native: false,
            }
        }
    }

    /// The far corner of the bitmap in world XY (mm).
    pub fn end_mm(&self) -> Vec2 {
        self.origin_mm + self.pixel_mm * Vec2::new(self.size_px.0 as f32, self.size_px.1 as f32)
    }

    /// Slice parameters for this window. `job` is what the export would use.
    pub fn params(&self, job: &SliceParams) -> SliceParams {
        SliceParams {
            resolution: Resolution::new(self.size_px.0, self.size_px.1),
            pixel_size_um: (self.pixel_mm.x * 1000.0, self.pixel_mm.y * 1000.0),
            layer_height_um: job.layer_height_um,
            plate_origin_mm: self.origin_mm,
            mirror: Mirror::None,
            // A preview pixel is not a printer pixel: neither the job's anti-aliasing nor its
            // compensation (a whole number of printer pixels) means anything on it.
            antialias: if self.native {
                job.antialias
            } else {
                AntiAlias::Grayscale { samples: 2 }
            },
            xy_compensation_mm: if self.native {
                job.xy_compensation_mm
            } else {
                [0.0, 0.0]
            },
        }
    }
}

/// Slice layer `index` of `slicer` over `window`. Row 0 is the front of the plate.
pub fn render(
    slicer: &MultiSlicer,
    index: u32,
    window: &Window,
    job: &SliceParams,
) -> Option<LayerBitmap> {
    slicer
        .slice_layer(index, &window.params(job))
        .ok()
        .map(|l| l.bitmap)
}

/// How many layers a print of this height has.
pub fn layer_count(height_mm: f32, layer_height_um: u32) -> u32 {
    if layer_height_um == 0 || !height_mm.is_finite() || height_mm <= 0.0 {
        return 0;
    }
    let lh = layer_height_um as f32 / 1000.0;
    // A hair under, so a height that is an exact multiple does not gain a layer to rounding.
    ((height_mm / lh) - 1e-3).ceil().max(1.0) as u32
}

/// The layer the cut height shows on top: the cut at `clip_mm` keeps every layer below it.
/// `None` (nothing cut) is the last layer.
pub fn layer_at(clip_mm: Option<f32>, layer_height_um: u32, count: u32) -> u32 {
    let last = count.saturating_sub(1);
    match clip_mm {
        None => last,
        Some(z) => {
            let lh = (layer_height_um as f32 / 1000.0).max(1e-6);
            (((z / lh).round() as i64) - 1).clamp(0, last as i64) as u32
        }
    }
}

type SceneKey = Vec<(ObjectId, PrintKey)>;

/// What the texture on screen was made from.
#[derive(Clone, PartialEq)]
struct Shown {
    scene: SceneKey,
    index: u32,
    window: Window,
    job: (u32, [f32; 2], AntiAlias),
}

/// State of the layer view.
pub struct LayerView {
    pub center_mm: Vec2,
    /// Millimeters per screen point.
    pub mm_per_pt: f32,
    /// Keep the whole plate in view until the user pans or zooms.
    pub fit: bool,
    /// Fit what is on the plate rather than the plate: a small print is a dot on a big one.
    pub fit_models: bool,
    /// A spot to bring into view on the next frame, when it is known how much room there is.
    aim: Option<Vec2>,
    slicer: Option<(SceneKey, MultiSlicer)>,
    /// World XY box of everything the slicer holds, supports and rafts included.
    extent: Option<(Vec2, Vec2)>,
    texture: Option<egui::TextureHandle>,
    shown: Option<Shown>,
    /// The cross-section drawn in the 3D view, and what it was made from.
    cap: Option<(Shown, Arc<Mesh>)>,
}

impl Default for LayerView {
    fn default() -> Self {
        Self {
            center_mm: Vec2::ZERO,
            mm_per_pt: 0.1,
            fit: true,
            fit_models: false,
            aim: None,
            slicer: None,
            extent: None,
            texture: None,
            shown: None,
            cap: None,
        }
    }
}

impl LayerView {
    /// Bring a spot to the middle of what the card at the top leaves free, close enough to see something small there.
    pub fn look_at(&mut self, at: Vec2) {
        const CLOSE: f32 = 0.025; // mm per point: some 25 mm across the view
        self.aim = Some(at);
        self.mm_per_pt = self.mm_per_pt.min(CLOSE);
        self.fit = false;
        self.fit_models = false;
    }

    /// The slicer for the plate as it stands, rebuilt only when what prints has changed.
    fn slicer(&mut self, editor: &oni_scene::Editor) -> &MultiSlicer {
        let key: SceneKey = editor
            .plate_objects()
            .map(|o| (o.id(), o.print_key()))
            .collect();
        if self.slicer.as_ref().is_none_or(|(k, _)| *k != key) {
            let models: Vec<_> = editor
                .plate_objects()
                .map(|o| o.positioned_for_slice())
                .collect();
            let mut extent: Option<(Vec2, Vec2)> = None;
            for v in models.iter().flat_map(|m| m.world_triangles()).flatten() {
                let p = v.truncate();
                extent = Some(extent.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))));
            }
            self.extent = extent;
            self.slicer = Some((key, MultiSlicer::new(&models)));
        }
        &self.slicer.as_ref().expect("just set").1
    }

    /// The cross-section of the plate at the cut, for the 3D view: the layer the cut exposes,
    /// **sliced by the slicer that makes the print**, as a flat mesh at the cut height. So what
    /// is drawn solid is what is cured there: a solid model is solid, a hollowed one shows its
    /// wall at the thickness it will print with, with infill, drain holes and supports.
    /// Remade only when the plate, the layer or the job changes.
    pub fn cap(
        &mut self,
        editor: &oni_scene::Editor,
        job: &SliceParams,
        clip_mm: f32,
    ) -> Option<Arc<Mesh>> {
        let (_, top) = self.slicer(editor).z_extent_mm();
        let count = layer_count(top, job.layer_height_um);
        let (lo, hi) = self.extent?;
        if count == 0 {
            return None;
        }
        let index = layer_at(Some(clip_mm), job.layer_height_um, count);
        let window = cap_window(
            lo,
            hi,
            Vec2::new(job.pixel_size_um.0, job.pixel_size_um.1) / 1000.0,
            compensation_px(job),
        );
        let made_from = Shown {
            scene: self.slicer.as_ref().map(|(k, _)| k.clone())?,
            index,
            window,
            job: (job.layer_height_um, job.xy_compensation_mm, job.antialias),
        };
        if self.cap.as_ref().is_none_or(|(k, _)| *k != made_from) {
            let slicer = &self.slicer.as_ref()?.1;
            let bitmap = render(slicer, index, &window, job)?;
            let z = (index + 1) as f32 * job.layer_height_um as f32 / 1000.0;
            self.cap = Some((made_from, Arc::new(cap_mesh(&bitmap, &window, z))));
        }
        self.cap.as_ref().map(|(_, m)| m.clone())
    }
}

/// Longest side of the cross-section's bitmap, in pixels.
const CAP_MAX_SIDE: f32 = 3000.0;

/// How many printer pixels the job's X/Y compensation reaches, on the axis where it is most. A
/// window must be sliced this much wider than what it shows, or growth is cut off at its edge.
fn compensation_px(job: &SliceParams) -> f32 {
    let [x, y] = job.xy_compensation_mm;
    let (px, py) = job.pixel_size_um;
    (x.abs() * 1000.0 / px).max(y.abs() * 1000.0 / py).ceil()
}

/// The window the cross-section is sliced over: everything on the plate, a pixel of margin, on
/// the printer's own pixel grid when that fits in [`CAP_MAX_SIDE`] and on a coarser square
/// grid when the plate is too full for that.
fn cap_window(lo: Vec2, hi: Vec2, pitch_mm: Vec2, reach_px: f32) -> Window {
    let margin = 2.0 + reach_px;
    let fits = ((hi - lo) / pitch_mm).max_element() + 2.0 * margin <= CAP_MAX_SIDE;
    let pixel_mm = if fits {
        pitch_mm
    } else {
        Vec2::splat((hi - lo).max_element() / (CAP_MAX_SIDE - 8.0))
    };
    // A coarse pixel is not compensated, so it needs no more than the plain margin.
    let margin = Vec2::splat(if fits { margin } else { 2.0 });
    let first = (lo / pixel_mm).floor() - margin;
    let size = ((hi / pixel_mm).ceil() + margin) - first;
    Window {
        origin_mm: first * pixel_mm,
        pixel_mm,
        size_px: (size.x.max(1.0) as u32, size.y.max(1.0) as u32),
        native: fits,
    }
}

/// The lit pixels of `bitmap` as a flat mesh at height `z`, facing up: one quad per run of lit
/// pixels in a row. A few thousand triangles for a full plate, drawn like any other mesh.
pub fn cap_mesh(bitmap: &LayerBitmap, window: &Window, z: f32) -> Mesh {
    let w = bitmap.width as usize;
    let mut triangles = Vec::new();
    for (row, pixels) in bitmap.pixels.chunks_exact(w.max(1)).enumerate() {
        let (y0, y1) = (
            window.origin_mm.y + row as f32 * window.pixel_mm.y,
            window.origin_mm.y + (row + 1) as f32 * window.pixel_mm.y,
        );
        let mut x = 0;
        while x < w {
            if pixels[x] <= 127 {
                x += 1;
                continue;
            }
            let start = x;
            while x < w && pixels[x] > 127 {
                x += 1;
            }
            let (x0, x1) = (
                window.origin_mm.x + start as f32 * window.pixel_mm.x,
                window.origin_mm.x + x as f32 * window.pixel_mm.x,
            );
            let corner = |x: f32, y: f32| Vec3::new(x, y, z);
            triangles.push(Triangle::new(
                corner(x0, y0),
                corner(x1, y0),
                corner(x1, y1),
            ));
            triangles.push(Triangle::new(
                corner(x0, y0),
                corner(x1, y1),
                corner(x0, y1),
            ));
        }
    }
    Mesh::new(triangles)
}

/// Where the readout goes: 14 px in from the bottom left corner, level with the toolbar, or
/// above the toolbar when a card as wide as `widest` would not fit beside it.
fn readout_card(
    view: egui::Rect,
    size: egui::Vec2,
    widest: f32,
    toolbar: Option<egui::Rect>,
) -> egui::Rect {
    const GAP: f32 = 8.0;
    let left = view.left() + 14.0;
    let right = left + size.x.max(widest);
    let bottom = match toolbar {
        Some(bar) if right + GAP > bar.left() => bar.top() - GAP,
        _ => view.bottom() - 14.0,
    };
    egui::Rect::from_min_size(egui::pos2(left, bottom - size.y), size)
}

/// Show the layer view in the central area.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let size = ui.available_size();
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    if rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, theme::LAYER_BACKGROUND);

    let job = match app.job() {
        Ok(job) => oni_core::build_params(&job.printer, &job.row.settings),
        Err(e) => {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("No layers to show: {e}."),
                egui::FontId::proportional(14.0),
                theme::MUTED,
            );
            crate::view3d::overlay(app, ui, rect);
            return;
        }
    };
    let plate = app.plate();
    let pitch = Vec2::new(job.pixel_size_um.0, job.pixel_size_um.1) / 1000.0;

    // --- Pan, zoom, fit ---
    const TOOLBAR: f32 = 76.0;
    let mut view = std::mem::take(&mut app.layers);
    if response.double_clicked() {
        view.fit = true;
        view.fit_models = false;
    }
    if view.fit {
        view.slicer(&app.editor);
        let (lo, hi) = match view.extent.filter(|_| view.fit_models) {
            Some((lo, hi)) => (lo, hi),
            None => (Vec2::ZERO, Vec2::new(plate.x, plate.y)),
        };
        let span = hi - lo;
        // The plate fits the view less the strip the toolbar floats over at the bottom, and
        // sits centered in what is left.
        // Also clear of the layer slider on the right edge.
        const SLIDER: f32 = 92.0;
        let usable = egui::vec2(
            (rect.width() - SLIDER).max(rect.width() * 0.5),
            (rect.height() - TOOLBAR).max(rect.height() * 0.5),
        );
        view.mm_per_pt = (span.x / usable.x).max(span.y / usable.y).max(1e-4) / 0.94;
        if view.fit_models {
            view.mm_per_pt /= 0.85; // Air around it, and room for the cards.
        }
        let shift = egui::vec2(rect.width() - usable.x, rect.height() - usable.y) * 0.5;
        // Screen right is world +X and screen down is world -Y: moving the view's center right
        // and down puts the plate left of and above the middle.
        view.center_mm = (lo + hi) * 0.5 + Vec2::new(shift.x, -shift.y) * view.mm_per_pt;
    }
    if let Some(at) = view.aim.take() {
        let card = app.shown_report().and_then(|_| {
            ui.ctx()
                .memory(|m| m.area_rect(egui::Id::new(sliced::CARD)))
        });
        let top = card.map_or(rect.top(), |c| c.bottom());
        let free = (top + rect.bottom() - TOOLBAR) * 0.5;
        view.center_mm = at + Vec2::new(0.0, free - rect.center().y) * view.mm_per_pt;
    }
    if response.dragged() {
        let d = response.drag_delta();
        view.center_mm += Vec2::new(-d.x, d.y) * view.mm_per_pt;
        view.fit = false;
        app.stop_following();
    }
    let to_world = |view: &LayerView, pos: egui::Pos2| {
        view.center_mm
            + Vec2::new(pos.x - rect.center().x, rect.center().y - pos.y) * view.mm_per_pt
    };
    let hover = response.hover_pos();
    if let Some(pos) = hover {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            // The point under the cursor stays under the cursor. In: until a printer pixel is
            // a comfortable square on screen; out: a few plates wide.
            let before = to_world(&view, pos);
            let (min, max) = (
                pitch.min_element() / 48.0,
                plate.x.max(plate.y) * 4.0 / rect.width().min(rect.height()),
            );
            view.mm_per_pt = (view.mm_per_pt * (-scroll * ZOOM_SPEED).exp()).clamp(min, max);
            view.center_mm += before - to_world(&view, pos);
            view.fit = false;
            app.stop_following();
        }
    }
    let to_screen = |view: &LayerView, p: Vec2| {
        egui::pos2(
            rect.center().x + (p.x - view.center_mm.x) / view.mm_per_pt,
            rect.center().y - (p.y - view.center_mm.y) / view.mm_per_pt,
        )
    };

    // --- Slice what is on screen ---
    let ppp = ui.ctx().pixels_per_point();
    let screen_px = (
        (rect.width() * ppp).round() as u32,
        (rect.height() * ppp).round() as u32,
    );
    let max_side = ui.ctx().input(|i| i.max_texture_side) as u32;
    let window = Window::new(
        view.center_mm,
        view.mm_per_pt / ppp,
        screen_px,
        pitch,
        compensation_px(&job),
        max_side,
    );
    let (_, hi) = view.slicer(&app.editor).z_extent_mm();
    let count = layer_count(hi, job.layer_height_um);
    let index = layer_at(app.clip_mm, job.layer_height_um, count);
    if count > 0 {
        let scene = view
            .slicer
            .as_ref()
            .map(|(k, _)| k.clone())
            .unwrap_or_default();
        let shown = Shown {
            scene,
            index,
            window,
            job: (job.layer_height_um, job.xy_compensation_mm, job.antialias),
        };
        if view.shown.as_ref() != Some(&shown) {
            let slicer = &view.slicer.as_ref().expect("built above").1;
            if let Some(bitmap) = render(slicer, index, &window, &job) {
                let image = egui::ColorImage::from_gray(
                    [bitmap.width as usize, bitmap.height as usize],
                    &bitmap.pixels,
                );
                // Nearest: at native zoom every printer pixel is a crisp square.
                let options = egui::TextureOptions::NEAREST;
                match view.texture.as_mut() {
                    Some(t) => t.set(image, options),
                    None => {
                        view.texture = Some(ui.ctx().load_texture("layer", image, options));
                    }
                }
                view.shown = Some(shown);
            }
        }
        if let (Some(tex), Some(shown)) = (&view.texture, &view.shown) {
            // Row 0 is the front of the plate, which is the bottom of the screen.
            let w = shown.window;
            let (a, b) = (to_screen(&view, w.origin_mm), to_screen(&view, w.end_mm()));
            painter.image(
                tex.id(),
                egui::Rect::from_min_max(egui::pos2(a.x, b.y), egui::pos2(b.x, a.y)),
                egui::Rect::from_min_max(egui::pos2(0.0, 1.0), egui::pos2(1.0, 0.0)),
                theme::LAYER_CURED,
            );
        }
    } else {
        view.shown = None;
    }

    // --- Pixel grid, plate outline ---
    let px_pt = pitch / view.mm_per_pt;
    if px_pt.min_element() >= GRID_FROM_PT {
        let stroke = egui::Stroke::new(1.0, theme::LAYER_GRID);
        let (w_lo, w_hi) = (
            to_world(&view, rect.left_bottom()),
            to_world(&view, rect.right_top()),
        );
        let mut k = (w_lo.x / pitch.x).floor();
        while k * pitch.x <= w_hi.x {
            let x = to_screen(&view, Vec2::new(k * pitch.x, 0.0)).x;
            painter.vline(x, rect.y_range(), stroke);
            k += 1.0;
        }
        let mut k = (w_lo.y / pitch.y).floor();
        while k * pitch.y <= w_hi.y {
            let y = to_screen(&view, Vec2::new(0.0, k * pitch.y)).y;
            painter.hline(rect.x_range(), y, stroke);
            k += 1.0;
        }
    }
    let (p0, p1) = (
        to_screen(&view, Vec2::ZERO),
        to_screen(&view, Vec2::new(plate.x, plate.y)),
    );
    painter.rect_stroke(
        egui::Rect::from_min_max(egui::pos2(p0.x, p1.y), egui::pos2(p1.x, p0.y)),
        0.0,
        egui::Stroke::new(1.0, theme::LAYER_PLATE),
        egui::StrokeKind::Outside,
    );

    // --- What the checks found on this layer ---
    if count > 0 {
        let z = (index as f32 + 0.5) * job.layer_height_um as f32 / 1000.0;
        for (i, issue) in app.issues().iter().enumerate() {
            let width = if app.focused_issue == Some(i) {
                2.5
            } else {
                1.5
            };
            let near = |mm: f32| (issue.pos.z - z).abs() <= mm;
            let at = to_screen(&view, issue.pos.truncate());
            match (issue.kind, issue.bounds) {
                (IssueKind::Island { layer: Some(l), .. }, _) if l == index => {
                    painter.circle_stroke(at, 7.0, egui::Stroke::new(width, theme::DANGER));
                }
                (IssueKind::Island { layer: None, .. }, _) if near(0.3) => {
                    painter.circle_stroke(at, 7.0, egui::Stroke::new(width, theme::DANGER));
                }
                (IssueKind::Unreached | IssueKind::Overloaded, _) if near(0.3) => {
                    painter.circle_stroke(at, 7.0, egui::Stroke::new(width, theme::WARN));
                }
                (
                    IssueKind::Trap { .. }
                    | IssueKind::Cup { .. }
                    | IssueKind::Collision { .. }
                    | IssueKind::WeakBase { .. },
                    Some((lo, hi)),
                ) if z >= lo.z && z <= hi.z => {
                    let color = match issue.kind {
                        IssueKind::Trap { .. } => theme::DANGER,
                        _ => theme::WARN,
                    };
                    let (a, b) = (
                        to_screen(&view, lo.truncate()),
                        to_screen(&view, hi.truncate()),
                    );
                    painter.rect_stroke(
                        egui::Rect::from_min_max(egui::pos2(a.x, b.y), egui::pos2(b.x, a.y)),
                        2.0,
                        egui::Stroke::new(width, color),
                        egui::StrokeKind::Outside,
                    );
                }
                _ => {}
            }
        }
    }

    // --- What the slice itself found on this layer ---
    if let Some(report) = app.shown_report() {
        for (p, sliced) in report.plates.iter().enumerate() {
            if sliced.plate != app.editor.plate() || app.as_sliced(sliced.plate) != sliced.of {
                continue;
            }
            for (i, island) in sliced.islands.iter().enumerate() {
                if island.layer == index {
                    let width = if report.at == Some((p, i)) { 2.5 } else { 1.5 };
                    let at = to_screen(&view, island.pos_mm);
                    painter.circle_stroke(at, 12.0, egui::Stroke::new(width, theme::DANGER));
                }
            }
        }
    }

    // --- Readout ---
    let lh_mm = job.layer_height_um as f32 / 1000.0;
    let line = |what: &str| {
        let z = (index + 1) as f32 * lh_mm;
        format!("Layer {} of {count} · {z:.3} mm · {what}", index + 1)
    };
    let preview = "preview, zoom in for printer pixels";
    let mut text = if count == 0 {
        "The plate is empty".to_owned()
    } else {
        line(if window.native {
            "printer pixels"
        } else {
            preview
        })
    };
    if let Some(pos) = hover {
        let p = to_world(&view, pos);
        let inside = p.x >= 0.0 && p.y >= 0.0 && p.x <= plate.x && p.y <= plate.y;
        if inside {
            text += &format!(
                "\nX {:.2} mm · Y {:.2} mm · pixel {}, {}",
                p.x,
                p.y,
                (p.x / pitch.x) as u32,
                (p.y / pitch.y) as u32
            );
        }
    }
    // The readout on its own card, so the plate outline never runs through it.
    let lay = |s: String| painter.layout_no_wrap(s, egui::FontId::proportional(12.5), theme::MUTED);
    // Room is kept for the longest first line, so zooming does not move the card.
    let widest = lay(line(preview)).size().x;
    let galley = lay(text);
    let pad = egui::vec2(10.0, 6.0);
    let toolbar = ui
        .ctx()
        .memory(|m| m.area_rect(egui::Id::new(crate::view3d::TOOLBAR)));
    let card = readout_card(
        rect,
        galley.size() + 2.0 * pad,
        widest + 2.0 * pad.x,
        toolbar,
    );
    let at = card.min + pad;
    painter.rect_filled(card, 8.0, theme::CARD);
    painter.rect_stroke(
        card,
        8.0,
        egui::Stroke::new(1.0, theme::BORDER),
        egui::StrokeKind::Inside,
    );
    painter.galley(at, galley, theme::MUTED);
    if !app.editor.is_settled() {
        // Below the card of a slice, when there is one.
        let card = (app.slice.is_some() || app.shown_report().is_some())
            .then(|| {
                ui.ctx()
                    .memory(|m| m.area_rect(egui::Id::new(sliced::CARD)))
            })
            .flatten();
        painter.text(
            egui::pos2(
                rect.center().x,
                card.map_or(rect.top() + 14.0, |c| c.bottom() + 8.0),
            ),
            egui::Align2::CENTER_TOP,
            "Supports or hollowing are still being computed; this layer is not final.",
            egui::FontId::proportional(12.5),
            theme::WARN,
        );
    }

    if response.clicked() && app.tool == crate::tools::Tool::Select {
        // A click picks the object whose footprint is under the pointer.
        if let Some(pos) = hover {
            let p = to_world(&view, pos);
            let hit = app.editor.plate_objects().find(|o| {
                app.bounds(Some(o.id())).is_some_and(|(lo, hi)| {
                    p.x >= lo.x && p.x <= hi.x && p.y >= lo.y && p.y <= hi.y
                })
            });
            app.acts.push(Act::Select(hit.map(|o| o.id())));
        }
    }

    app.layers = view;
    crate::view3d::overlay(app, ui, rect);
    crate::view3d::clip_slider(app, ui, rect);
    slice_card(app, ui, rect);
    sliced::card(app, ui, rect);
}

/// The slice that is running, at the top of the layer view: how far it is, and whether the view
/// goes along with it.
fn slice_card(app: &mut App, ui: &mut egui::Ui, view: egui::Rect) {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(run) = &app.slice else { return };
    let (done, total) = (run.done.load(Relaxed), run.total.load(Relaxed));
    // In a narrow view only what is needed; the status bar has the rest.
    let short = view.width() < 560.0;
    let what = match &run.label {
        _ if short => format!("{done} of {total}"),
        Some(plate) => format!("Slicing {plate}: {done} of {total}"),
        None => format!("Slicing: {done} of {total}"),
    };
    egui::Area::new(egui::Id::new(sliced::CARD))
        .fixed_pos(egui::pos2(
            view.center().x,
            sliced::card_top(ui.ctx(), view),
        ))
        .pivot(egui::Align2::CENTER_TOP)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(what);
                    if !short {
                        ui.add(
                            egui::ProgressBar::new(done as f32 / total.max(1) as f32)
                                .fill(theme::ACCENT)
                                .desired_width(140.0)
                                .desired_height(6.0),
                        );
                    }
                    // One button that says what it does; always there, so the card keeps its size.
                    let (following, can) = (app.is_following(), app.can_follow());
                    let button = egui::Button::selectable(following, "Follow");
                    let r = ui.add_enabled(can, button).on_disabled_hover_text(
                        "The plate has changed since this slice started, so these are not the \
                         layers being written.",
                    );
                    let r = r.on_hover_text(if following {
                        "The view goes along with the slice. Move the slider, or drag or zoom the \
                         layer, to look around; slicing goes on."
                    } else {
                        "Go along with the slice again"
                    });
                    if r.clicked() {
                        if following {
                            app.stop_following();
                        } else {
                            app.acts.push(Act::FollowSlice);
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        app.acts.push(Act::CancelSlice);
                    }
                });
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_geo::{Mesh, PositionedModel, Primitive};

    const PITCH: Vec2 = Vec2::new(0.019, 0.024);

    fn job() -> SliceParams {
        SliceParams {
            resolution: Resolution::new(11520, 5120),
            pixel_size_um: (19.0, 24.0),
            layer_height_um: 50,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::X,
            antialias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
        }
    }

    /// A 20 mm cube standing on the plate with its center at (100, 60).
    fn cube() -> MultiSlicer {
        let mesh: Mesh = Primitive::Cube.build(20.0);
        let mut m = PositionedModel::new(mesh);
        m.center_on_plate(200.0, 120.0);
        m.drop_to_plate();
        MultiSlicer::new(&[m])
    }

    fn lit(b: &LayerBitmap, w: &Window, at: Vec2) -> bool {
        let p = (at - w.origin_mm) / w.pixel_mm;
        b.get(p.x as u32, p.y as u32) > 127
    }

    /// Zoomed out, the window is the screen: one bitmap pixel per screen pixel, and the cube is
    /// where it stands, not mirrored, with the plate's front on row 0.
    #[test]
    fn a_preview_window_shows_the_plate_as_it_lies() {
        let w = Window::new(Vec2::new(110.0, 60.0), 0.25, (1000, 600), PITCH, 0.0, 8192);
        assert!(!w.native);
        assert_eq!(w.size_px, (1000, 600));
        let b = render(&cube(), 10, &w, &job()).unwrap();
        assert!(lit(&b, &w, Vec2::new(100.0, 60.0)));
        assert!(lit(&b, &w, Vec2::new(91.0, 51.0)));
        assert!(!lit(&b, &w, Vec2::new(88.0, 60.0)));
        // Mirrored about the plate's middle the cube would be at X 118.9.
        assert!(!lit(&b, &w, Vec2::new(118.0, 60.0)));
        assert!(!lit(&b, &w, Vec2::new(100.0, 72.0)));
    }

    /// Zoomed in past one printer pixel per screen pixel, the bitmap's pixels are the panel's:
    /// same pitch, and a grid that passes through the plate's corner.
    #[test]
    fn zoomed_in_the_pixels_are_the_printers() {
        let w = Window::new(Vec2::new(90.0, 50.0), 0.004, (800, 500), PITCH, 0.0, 8192);
        assert!(w.native);
        assert_eq!(w.pixel_mm, PITCH);
        let steps = w.origin_mm / PITCH;
        assert!((steps - steps.round()).abs().max_element() < 1e-3);
        // The whole visible area is covered, with room to spare.
        assert!(w.origin_mm.x <= 90.0 - 1.6 && w.end_mm().x >= 90.0 + 1.6);
        assert!(w.origin_mm.y <= 50.0 - 1.0 && w.end_mm().y >= 50.0 + 1.0);
        // The cube's corner at (90, 50): cured on its inside, clear outside, to the pixel.
        let b = render(&cube(), 10, &w, &job()).unwrap();
        assert!(lit(&b, &w, Vec2::new(90.05, 50.05)));
        assert!(!lit(&b, &w, Vec2::new(89.95, 50.05)));
        assert!(!lit(&b, &w, Vec2::new(90.05, 49.95)));
    }

    fn area(mesh: &Mesh) -> f32 {
        mesh.triangles
            .iter()
            .map(|t| {
                let [a, b, c] = t.vertices;
                (b - a).cross(c - a).length() * 0.5
            })
            .sum()
    }

    /// The cross-section is the cured area of the layer, at the cut height, on the printer's
    /// pixels: a 20 mm cube is 400 mm² of it, facing up, exactly where the cube stands.
    #[test]
    fn the_cross_section_is_the_cured_layer() {
        let window = cap_window(Vec2::new(90.0, 50.0), Vec2::new(110.0, 70.0), PITCH, 0.0);
        assert!(window.native && window.pixel_mm == PITCH);
        let bitmap = render(&cube(), 100, &window, &job()).unwrap();
        let cap = cap_mesh(&bitmap, &window, 5.05);
        assert!((area(&cap) - 400.0).abs() < 2.0, "{}", area(&cap));
        for t in &cap.triangles {
            assert!(t.normal.z > 0.99);
            for v in t.vertices {
                assert_eq!(v.z, 5.05);
                assert!(v.x > 89.9 && v.x < 110.1 && v.y > 49.9 && v.y < 70.1, "{v}");
            }
        }
        // Above the cube nothing is cured: no cross-section.
        let above = render(&cube(), 500, &window, &job()).unwrap();
        assert!(cap_mesh(&above, &window, 25.0).triangles.is_empty());
        // A plate too full for printer pixels gets a coarser grid that still covers it.
        let full = cap_window(Vec2::ZERO, Vec2::new(218.0, 122.0), PITCH, 0.0);
        assert!(!full.native && full.size_px.0 <= 3000);
        assert!(full.origin_mm.x < 0.0 && full.end_mm().x > 218.0 && full.end_mm().y > 122.0);
    }

    /// Growing the exposed area must show as growth, not be cut off at the window's edge.
    #[test]
    fn the_cross_section_has_room_for_the_compensation() {
        let mut job = job();
        job.xy_compensation_mm = [0.3, 0.3];
        let reach = compensation_px(&job);
        let window = cap_window(Vec2::new(90.0, 50.0), Vec2::new(110.0, 70.0), PITCH, reach);
        let bitmap = render(&cube(), 100, &window, &job).unwrap();
        let grown = area(&cap_mesh(&bitmap, &window, 5.05));
        assert!((grown - 20.6 * 20.6).abs() < 2.5, "{grown}");
    }

    #[test]
    fn the_readout_keeps_clear_of_the_toolbar() {
        let size = egui::vec2(300.0, 28.0);
        let place = |width: f32, widest: f32| {
            let view = egui::Rect::from_min_size(egui::pos2(400.0, 40.0), egui::vec2(width, 900.0));
            let bar = egui::Rect::from_center_size(
                view.center_bottom() - egui::vec2(0.0, 34.0),
                egui::vec2(250.0, 40.0),
            );
            let card = readout_card(view, size, widest, Some(bar));
            assert!(!card.intersects(bar) && view.contains_rect(card));
            (card, bar)
        };
        // Beside it where there is room, above it where there is not.
        let (card, bar) = place(1400.0, 330.0);
        assert_eq!(card.bottom(), bar.bottom());
        let (card, bar) = place(800.0, 330.0);
        assert!(card.bottom() < bar.top());
        // Where only the longest text would touch, a shorter one is above it already.
        let (card, bar) = place(920.0, 330.0);
        assert!(card.right() < bar.left() && card.bottom() < bar.top());
    }

    #[test]
    fn layers_are_counted_and_found_from_the_cut_height() {
        assert_eq!(layer_count(20.0, 50), 400);
        assert_eq!(layer_count(20.01, 50), 401);
        assert_eq!(layer_count(0.0, 50), 0);
        assert_eq!(layer_count(5.0, 0), 0);
        assert_eq!(layer_at(None, 50, 400), 399);
        assert_eq!(layer_at(Some(0.0), 50, 400), 0);
        assert_eq!(layer_at(Some(0.05), 50, 400), 0);
        assert_eq!(layer_at(Some(1.0), 50, 400), 19);
        assert_eq!(layer_at(Some(99.0), 50, 400), 399);
    }
}
