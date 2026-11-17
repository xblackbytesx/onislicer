// SPDX-License-Identifier: AGPL-3.0-or-later
//! Colours, sizes and the egui style: one place, so the app looks like one thing.

use egui::Color32;

pub const ACCENT: Color32 = Color32::from_rgb(240, 160, 40);
pub const WARN: Color32 = Color32::from_rgb(235, 180, 70);
pub const DANGER: Color32 = Color32::from_rgb(235, 90, 80);
pub const OK: Color32 = Color32::from_rgb(110, 200, 130);
pub const MUTED: Color32 = Color32::from_gray(150);

// The layer view: cured resin on an unlit panel.
pub const LAYER_BACKGROUND: Color32 = Color32::from_rgb(10, 12, 16);
pub const LAYER_CURED: Color32 = Color32::from_rgb(170, 215, 255);
pub const LAYER_PLATE: Color32 = Color32::from_gray(95);
pub const LAYER_GRID: Color32 = Color32::from_rgba_premultiplied(40, 44, 52, 120);

pub const BAR_FILL: Color32 = Color32::from_gray(27);
pub const STAGE_FILL: Color32 = Color32::from_gray(20);

/// Viewport colours, linear RGB as the renderer wants them.
pub mod view {
    pub const BACKGROUND: [f64; 3] = [0.055, 0.065, 0.085];
    pub const GRID: [f32; 3] = [0.26, 0.29, 0.36];
    pub const GRID_EDGE: [f32; 3] = [0.42, 0.46, 0.56];
    pub const VOLUME: [f32; 3] = [0.30, 0.34, 0.44];
    pub const VOLUME_OVER: [f32; 3] = [0.90, 0.25, 0.20];
    pub const FRONT: [f32; 3] = [0.94, 0.63, 0.16];
    /// The surface of the resin in the simulator.
    pub const VAT: [f32; 3] = [0.35, 0.60, 0.95];
    pub const MODEL: [f32; 3] = [0.74, 0.76, 0.80];
    pub const MODEL_SELECTED: [f32; 3] = [0.96, 0.66, 0.20];
    pub const MODEL_BROKEN: [f32; 3] = [0.62, 0.26, 0.24];
    pub const MODEL_BROKEN_SELECTED: [f32; 3] = [0.90, 0.40, 0.30];
    pub const SUPPORT: [f32; 3] = [0.22, 0.62, 0.60];
    pub const ISLAND: [f32; 3] = [1.0, 0.22, 0.18];
    pub const ISLAND_FOCUS: [f32; 3] = [1.0, 0.85, 0.30];
    pub const TRAP: [f32; 3] = [0.95, 0.25, 0.85];
    pub const CUP: [f32; 3] = [0.62, 0.42, 0.98];
    pub const UNREACHED: [f32; 3] = [1.0, 0.72, 0.15];
    pub const SHELL: [f32; 3] = [0.50, 0.52, 0.58];
    /// The cross-section at the cut: what is cured on that layer.
    pub const CUT: [f32; 3] = [1.0, 1.0, 1.0];
    pub const DRAIN: [f32; 3] = [1.0, 0.60, 0.15];
    /// The arrow on the side auto-orient protects.
    pub const PROTECTED: [f32; 3] = [0.45, 0.95, 0.55];
    pub const TIP: [f32; 3] = [0.30, 0.90, 0.85];
    pub const TIP_SELECTED: [f32; 3] = [1.0, 0.75, 0.25];
}

pub mod icon {
    pub use egui_phosphor::regular::{
        ARROWS_OUT as FRAME, CARET_DOUBLE_LEFT, CARET_DOUBLE_RIGHT, CHECK_CIRCLE as OK,
        COMPASS as ORIENT, CORNERS_IN, CORNERS_OUT, CUBE as BRAND, CUBE as SHAPE, DROP as RESIN,
        EYE, EYE_SLASH, GRID_FOUR as ARRANGE, HOUSE as HOME, LINK, LINK_BREAK, LOCK, LOCK_OPEN,
        PERSPECTIVE, PLUS as ADD, PRINTER, STACK as LAYERS, TRASH, WARNING as WARN,
        WRENCH as REPAIR,
    };
}

pub fn apply(ctx: &egui::Context) {
    // The icon font, as a fallback behind the text fonts.
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|style| {
        let mut v = egui::Visuals::dark();
        v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
        v.selection.stroke = egui::Stroke::new(1.0, ACCENT);
        v.hyperlink_color = ACCENT;
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.6));
        v.window_corner_radius = egui::CornerRadius::same(6);
        v.menu_corner_radius = egui::CornerRadius::same(6);
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = egui::CornerRadius::same(4);
        }
        style.visuals = v;
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
    });
}

/// A section heading inside a panel.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(title).strong().size(13.0));
    ui.separator();
}

/// A label/control grid: labels line up in one column, controls in the next.
pub fn form(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, add);
}
