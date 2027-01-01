// SPDX-License-Identifier: AGPL-3.0-or-later
//! Colors, sizes and the egui style: one place, so the app looks like one thing.

use egui::Color32;

// The palette. Three surface tones do the separating that lines used to do; one accent marks
// what is active or primary. Status colors are chosen to stay apart for color-blind eyes
// (vermilion, yellow and bluish green rather than red, amber and green) and are never the only
// signal: each comes with its own icon.
pub const ACCENT: Color32 = Color32::from_rgb(242, 166, 46);
/// Text and icons on an accent fill: near-black, about 9:1 against the accent.
pub const ON_ACCENT: Color32 = Color32::from_rgb(28, 20, 6);
pub const WARN: Color32 = Color32::from_rgb(240, 208, 92);
pub const DANGER: Color32 = Color32::from_rgb(244, 118, 86);
pub const OK: Color32 = Color32::from_rgb(72, 204, 164);
pub const TEXT: Color32 = Color32::from_rgb(226, 230, 236);
pub const MUTED: Color32 = Color32::from_rgb(150, 158, 170);

/// Bars and side panels.
pub const PANEL: Color32 = Color32::from_rgb(22, 25, 30);
/// Things raised off a panel: cards, windows, menus.
pub const CARD: Color32 = Color32::from_rgb(30, 34, 41);
/// Buttons at rest, and under the pointer.
pub const BUTTON: Color32 = Color32::from_rgb(44, 49, 59);
pub const BUTTON_HOVER: Color32 = Color32::from_rgb(58, 64, 77);
/// Fields you type or drag a value in: set into the surface, darker than it.
pub const FIELD: Color32 = Color32::from_rgb(13, 15, 19);
pub const BORDER: Color32 = Color32::from_rgb(46, 52, 62);

// The layer view: cured resin on an unlit panel.
pub const LAYER_BACKGROUND: Color32 = Color32::from_rgb(10, 12, 16);
pub const LAYER_CURED: Color32 = Color32::from_rgb(170, 215, 255);
pub const LAYER_PLATE: Color32 = Color32::from_gray(95);
pub const LAYER_GRID: Color32 = Color32::from_rgba_premultiplied(40, 44, 52, 120);

pub const BAR_FILL: Color32 = PANEL;

/// Viewport colors, linear RGB as the renderer wants them.
pub mod view {
    pub const BACKGROUND: [f64; 3] = [0.050, 0.058, 0.072];
    pub const GRID: [f32; 3] = [0.17, 0.19, 0.24];
    pub const GRID_EDGE: [f32; 3] = [0.38, 0.42, 0.50];
    pub const VOLUME: [f32; 3] = [0.30, 0.34, 0.44];
    pub const VOLUME_OVER: [f32; 3] = [0.90, 0.25, 0.20];
    pub const FRONT: [f32; 3] = [0.52, 0.56, 0.64];
    /// The surface of the resin in the simulator.
    pub const VAT: [f32; 3] = [0.35, 0.60, 0.95];
    // The selected model is told from the others by lightness and warmth, not by hue: pale
    // ivory against cool gray holds for every kind of color vision, and leaves the amber
    // accent to the interface. Supports are a steel blue, far from both.
    pub const MODEL: [f32; 3] = [0.56, 0.59, 0.65];
    pub const MODEL_SELECTED: [f32; 3] = [0.93, 0.89, 0.80];
    pub const MODEL_BROKEN: [f32; 3] = [0.62, 0.26, 0.24];
    pub const MODEL_BROKEN_SELECTED: [f32; 3] = [0.90, 0.40, 0.30];
    pub const SUPPORT: [f32; 3] = [0.27, 0.52, 0.68];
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
    /// The edge of an area kept free of supports: clean, like the side above.
    /// Darker, to stand out on the pale selected model.
    pub const BLOCKED: [f32; 3] = [0.05, 0.68, 0.32];
    pub const TIP: [f32; 3] = [0.30, 0.90, 0.85];
    pub const TIP_SELECTED: [f32; 3] = [1.0, 0.75, 0.25];
    /// The thinnest wall, and one at the limit, as they look on the model (see the shader).
    pub const THIN: [egui::Color32; 2] = [
        egui::Color32::from_rgb(214, 48, 58),
        egui::Color32::from_rgb(250, 212, 72),
    ];
}

pub mod icon {
    pub use egui_phosphor::regular::{
        ARROWS_CLOCKWISE as TOOL_ROTATE, ARROWS_OUT as FRAME, ARROWS_OUT_CARDINAL as TOOL_MOVE,
        CARET_DOUBLE_LEFT, CARET_DOUBLE_RIGHT, CHECK_CIRCLE as OK, CIRCLE_HALF as TOOL_HOLLOW,
        COLUMNS as TOOL_SUPPORTS, COMPASS as ORIENT, COPY as DUPLICATE, CORNERS_IN, CORNERS_OUT,
        CUBE as BRAND, CUBE as SHAPE, DOTS_THREE as MORE, DROP as RESIN,
        DROP_HALF_BOTTOM as TOOL_DRAIN, EYE, EYE_SLASH, GEAR_SIX as GEAR, GRID_FOUR as ARRANGE,
        HOUSE as HOME, LINK, LOCK, LOCK_OPEN, PENCIL_SIMPLE as TOOL_EDIT, PERSPECTIVE, PLUS as ADD,
        PRINTER, RESIZE as TOOL_SCALE, RULER as THICKNESS, SQUARES_FOUR as TOOL_PLATE,
        STACK as LAYERS, STACK_SIMPLE as TOOL_RAFT, TRASH, WARNING as WARN, WRENCH as REPAIR,
        X as CLOSE,
    };
}

pub fn apply(ctx: &egui::Context) {
    // The icon font, as a fallback behind the text fonts.
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
    ctx.all_styles_mut(|style| {
        let mut v = egui::Visuals::dark();
        v.override_text_color = None;
        v.panel_fill = PANEL;
        v.window_fill = CARD;
        v.window_stroke = egui::Stroke::new(1.0, BORDER);
        v.extreme_bg_color = FIELD;
        v.faint_bg_color = Color32::from_rgb(26, 29, 35);
        v.selection.bg_fill = ACCENT.gamma_multiply(0.30);
        v.selection.stroke = egui::Stroke::new(1.0, ACCENT);
        v.hyperlink_color = ACCENT;
        v.window_corner_radius = egui::CornerRadius::same(8);
        v.menu_corner_radius = egui::CornerRadius::same(8);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = PANEL;
        w.noninteractive.bg_stroke = egui::Stroke::new(1.0, BORDER);
        w.noninteractive.fg_stroke = egui::Stroke::new(1.0, TEXT);
        w.inactive.weak_bg_fill = BUTTON;
        w.inactive.bg_fill = BUTTON;
        w.inactive.bg_stroke = egui::Stroke::NONE;
        w.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT);
        w.hovered.weak_bg_fill = BUTTON_HOVER;
        w.hovered.bg_fill = BUTTON_HOVER;
        w.hovered.bg_stroke = egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.7));
        w.hovered.fg_stroke = egui::Stroke::new(1.0, Color32::WHITE);
        w.active.weak_bg_fill = BUTTON_HOVER;
        w.active.bg_fill = BUTTON_HOVER;
        w.active.bg_stroke = egui::Stroke::new(1.0, ACCENT);
        w.active.fg_stroke = egui::Stroke::new(1.0, Color32::WHITE);
        w.open.weak_bg_fill = BUTTON_HOVER;
        w.open.bg_fill = BUTTON_HOVER;
        for w in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            w.corner_radius = egui::CornerRadius::same(5);
            w.expansion = 0.0;
        }
        style.visuals = v;
        // One type scale: body and buttons at 14, small print at 11.5, headings at 18.
        use egui::{FontFamily::Proportional, FontId, TextStyle};
        style.text_styles = [
            (TextStyle::Heading, FontId::new(18.0, Proportional)),
            (TextStyle::Body, FontId::new(14.0, Proportional)),
            (TextStyle::Button, FontId::new(14.0, Proportional)),
            (TextStyle::Small, FontId::new(11.5, Proportional)),
            (
                TextStyle::Monospace,
                FontId::new(13.0, egui::FontFamily::Monospace),
            ),
        ]
        .into();
        // One spacing scale: 8 between things, 10 by 5 inside a button, rows 26 tall.
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        style.spacing.window_margin = egui::Margin::same(14);
        style.spacing.menu_margin = egui::Margin::same(8);
    });
}

/// A section title in a panel: small capitals in the muted tone, with air above it. The air
/// and the weight do the separating; there is no rule.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(12.0);
    ui.label(
        egui::RichText::new(title.to_uppercase())
            .size(11.5)
            .strong()
            .color(MUTED),
    );
    ui.add_space(2.0);
}

/// Width of the label column of every form, so labels and fields line up down a whole panel
/// and not just within one section.
pub const LABEL_WIDTH: f32 = 104.0;

/// A two-column form: labels left, fields right. Inside it, fields look set into the surface
/// (dark, with a hairline), which is what tells a value you can change from a button you press.
pub fn form(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    form_with(ui, id, LABEL_WIDTH, add);
}

/// A form with its own label column width, for a dialog whose labels are longer than a
/// panel's: every form in it uses the same width, so its fields still line up.
pub fn form_with(ui: &mut egui::Ui, id: &str, label_width: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.weak_bg_fill = FIELD;
        w.inactive.bg_fill = FIELD;
        w.inactive.bg_stroke = egui::Stroke::new(1.0, BORDER);
        w.hovered.weak_bg_fill = FIELD;
        w.hovered.bg_fill = FIELD;
        w.active.weak_bg_fill = FIELD;
        w.active.bg_fill = FIELD;
        egui::Grid::new(id)
            .num_columns(2)
            .min_col_width(label_width)
            .spacing([10.0, 8.0])
            .show(ui, add);
    });
}

/// The one button on a panel that is the point of the panel: accent fill, full width.
pub fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let button = egui::Button::new(
        egui::RichText::new(text)
            .size(15.0)
            .strong()
            .color(ON_ACCENT),
    )
    .fill(ACCENT);
    ui.add_enabled_ui(enabled, |ui| {
        ui.add_sized([ui.available_width(), 36.0], button)
    })
    .inner
}

/// How a dialog's body uses its height.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DialogBody {
    /// The body scrolls as a whole when it is taller than the dialog allows.
    Scroll,
    /// The body gets the full height and manages it itself (columns that scroll on their own).
    Fill,
}

/// What a dialog is: its identity, title, widest width and how its body uses the height.
pub struct Dialog<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub width: f32,
    pub body: DialogBody,
}

/// A dialog: a card over a dimmed window, with a title and close button, a body, and a footer
/// that stays put whatever the body does, for the dialog's actions. Never taller than the
/// window. Esc, the close button and a click outside all close it. `width` is the most it is
/// given; a narrow window gets less. Returns true when it should close.
pub fn dialog<S>(
    ctx: &egui::Context,
    state: &mut S,
    spec: Dialog,
    body: impl FnOnce(&mut S, &mut egui::Ui),
    footer: impl FnOnce(&mut S, &mut egui::Ui),
) -> bool {
    let Dialog {
        id,
        title,
        width,
        body: fill,
    } = spec;
    const HEADER: f32 = 52.0;
    const FOOTER: f32 = 58.0;
    let screen = ctx.content_rect();
    let width = width.min(screen.width() - 48.0).max(280.0);
    let body_max = ((screen.height() - 96.0).max(300.0) - HEADER - FOOTER).max(160.0);
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::new(id))
        .frame(
            egui::Frame::NONE
                .fill(CARD)
                .stroke(egui::Stroke::new(1.0, BORDER))
                .corner_radius(egui::CornerRadius::same(10)),
        )
        .backdrop_color(Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 0.0;
            // Header: the title, and a way out.
            egui::Frame::NONE
                .inner_margin(egui::Margin {
                    left: 20,
                    right: 12,
                    top: 12,
                    bottom: 12,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(title).size(17.0).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new(icon::CLOSE).size(16.0))
                                        .fill(Color32::TRANSPARENT),
                                )
                                .on_hover_text("Close (Esc)")
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    });
                });
            let line = |ui: &mut egui::Ui| {
                let y = ui.cursor().top();
                ui.painter()
                    .hline(ui.max_rect().x_range(), y, egui::Stroke::new(1.0, BORDER));
            };
            line(ui);
            // Body.
            let pad = egui::Margin::symmetric(20, 14);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                match fill {
                    DialogBody::Scroll => {
                        egui::ScrollArea::vertical()
                            .id_salt((id, "body"))
                            .max_height(body_max)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                egui::Frame::NONE.inner_margin(pad).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    body(state, ui);
                                });
                            });
                    }
                    DialogBody::Fill => {
                        ui.allocate_ui(egui::vec2(ui.available_width(), body_max), |ui| {
                            egui::Frame::NONE.inner_margin(pad).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.set_height(body_max - 28.0);
                                body(state, ui);
                            });
                        });
                    }
                }
            });
            line(ui);
            // Footer: the dialog's actions, on the panel tone.
            egui::Frame::NONE
                .fill(PANEL)
                .corner_radius(egui::CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: 10,
                    se: 10,
                })
                .inner_margin(egui::Margin::symmetric(20, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.horizontal(|ui| footer(state, ui));
                });
        });
    close || modal.should_close()
}

/// The main action of a dialog's footer: accent fill, dark text.
pub fn accent_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).color(ON_ACCENT).strong())
            .fill(ACCENT)
            .min_size(egui::vec2(88.0, 0.0)),
    )
}

/// One choice of several, as a single framed bar. Every segment keeps its size and the frame
/// never changes; only the fill says which is chosen, so nothing moves on hover or click.
/// `hints` gives each segment its hover text. Returns the segment clicked this frame.
pub fn segmented(
    ui: &mut egui::Ui,
    id: &str,
    labels: &[&str],
    hints: &[String],
    selected: Option<usize>,
) -> Option<usize> {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galleys: Vec<_> = labels
        .iter()
        .map(|l| {
            ui.painter()
                .layout_no_wrap(l.to_string(), font.clone(), egui::Color32::PLACEHOLDER)
        })
        .collect();
    let pad = 12.0;
    let seg_w = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max) + 2.0 * pad;
    let h = ui.spacing().interact_size.y;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(seg_w * labels.len() as f32, h),
        egui::Sense::hover(),
    );
    let radius = 5.0;
    let painter = ui.painter_at(rect.expand(1.0));
    painter.rect_filled(rect, radius, FIELD);
    let id = ui.make_persistent_id(id);
    let mut clicked = None;
    for (i, galley) in galleys.into_iter().enumerate() {
        let seg = egui::Rect::from_min_size(
            rect.min + egui::vec2(seg_w * i as f32, 0.0),
            egui::vec2(seg_w, h),
        );
        let mut resp = ui.interact(seg, id.with(i), egui::Sense::click());
        if let Some(hint) = hints.get(i) {
            resp = resp.on_hover_text(hint);
        }
        if resp.clicked() {
            clicked = Some(i);
        }
        let on = selected == Some(i);
        let fill = if on {
            ACCENT
        } else if resp.hovered() {
            BUTTON_HOVER
        } else {
            egui::Color32::TRANSPARENT
        };
        painter.rect_filled(seg.shrink(2.0), radius - 1.5, fill);
        let color = if on { ON_ACCENT } else { TEXT };
        let at = seg.center() - galley.size() * 0.5;
        painter.galley(at, galley, color);
        if i > 0 && !on && selected != Some(i - 1) {
            let x = seg.left();
            painter.line_segment(
                [
                    egui::pos2(x, seg.top() + 6.0),
                    egui::pos2(x, seg.bottom() - 6.0),
                ],
                egui::Stroke::new(1.0, BORDER),
            );
        }
    }
    painter.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    clicked
}

/// Tabs across the full width: equal widths, the chosen one in full text with an accent rule
/// under it, the rest muted, one hairline under them all. Nothing moves when the choice does.
pub fn tabs(ui: &mut egui::Ui, id: &str, labels: &[&str], selected: &mut usize) {
    let n = labels.len().max(1) as f32;
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let id = ui.make_persistent_id(id);
    let w = rect.width() / n;
    painter.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        egui::Stroke::new(1.0, BORDER),
    );
    for (i, label) in labels.iter().enumerate() {
        let tab = egui::Rect::from_min_size(
            rect.min + egui::vec2(w * i as f32, 0.0),
            egui::vec2(w, rect.height()),
        );
        let resp = ui.interact(tab, id.with(i), egui::Sense::click());
        if resp.clicked() {
            *selected = i;
        }
        let on = *selected == i;
        let color = if on || resp.hovered() { TEXT } else { MUTED };
        painter.text(
            tab.center() - egui::vec2(0.0, 1.0),
            egui::Align2::CENTER_CENTER,
            *label,
            egui::TextStyle::Button.resolve(ui.style()),
            color,
        );
        if on {
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(tab.left() + 8.0, tab.bottom() - 2.0),
                    egui::pos2(tab.right() - 8.0, tab.bottom()),
                ),
                1.0,
                ACCENT,
            );
        }
    }
}

/// A small accent button for the one action a row calls for (a preset's Save).
pub fn accent_small(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(egui::RichText::new(text).color(ON_ACCENT).strong()).fill(ACCENT))
}
