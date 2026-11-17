//! The Supports panel's picture of a support: a side view of one, with a neighbor it is
//! braced to, drawn from the object's own numbers. It is a schematic, not to scale (a 0.2 mm
//! tip would vanish next to a 5 mm lift), but thicker is drawn thicker, so the presets look
//! different. Hovering a part lights its field and the other way around.

use crate::theme;
use egui::{pos2, vec2, Color32, FontId, Pos2, Rect, Sense, Stroke};
use oni_geo::support::SupportConfig;

/// A part of a support, as the panel's fields and the picture name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    TipDiameter,
    TipDepth,
    TipLength,
    Pillar,
    Base,
    Brace,
    Lift,
}

impl Part {
    /// What the part is and what changing it does.
    pub fn hint(self) -> &'static str {
        match self {
            Part::TipDiameter => {
                "Tip diameter: where the support touches the model. Smaller leaves a smaller \
                 mark but holds less."
            }
            Part::TipDepth => {
                "Tip depth: how far the tip reaches into the model so the two fuse. Deeper \
                 holds better and leaves a deeper mark."
            }
            Part::TipLength => {
                "Tip length: the thin taper from the contact down to the pillar. It is where \
                 the support snaps off, and it keeps the pillar clear of the model."
            }
            Part::Pillar => "Pillar: the column that carries the load down to the plate.",
            Part::Base => "Base: the foot on the plate. Wider holds better on the plate.",
            Part::Brace => {
                "Braces: struts between neighboring pillars, so tall supports do not sway."
            }
            Part::Lift => {
                "Lift: how far the model floats above the plate on its supports. Room for \
                 the supports, and for a scraper when taking the print off."
            }
        }
    }
}

fn hot_id() -> egui::Id {
    egui::Id::new("support-part-hot")
}

/// The part whose field was hovered on the last frame.
pub fn field_hot(ctx: &egui::Context) -> Option<Part> {
    ctx.data(|d| d.get_temp::<Option<Part>>(hot_id())).flatten()
}

/// Remember the part whose field is hovered, for the picture on the next frame.
pub fn set_field_hot(ctx: &egui::Context, part: Option<Part>) {
    ctx.data_mut(|d| d.insert_temp(hot_id(), part));
}

const SUPPORT: Color32 = Color32::from_rgb(69, 133, 173);
const MODEL: Color32 = Color32::from_rgb(68, 64, 56);
const MODEL_EDGE: Color32 = Color32::from_rgb(237, 227, 204);

/// Draw the picture of `c`, with `hot` lit. Returns the part under the pointer.
pub fn show(ui: &mut egui::Ui, c: &SupportConfig, hot: Option<Part>) -> Option<Part> {
    let w = ui.available_width().clamp(260.0, 440.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 196.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, theme::FIELD);
    painter.rect_stroke(
        rect,
        6.0,
        Stroke::new(1.0, theme::BORDER),
        egui::StrokeKind::Inside,
    );

    // Millimetres to points: offset so the smallest still shows, capped so the largest fits.
    let across = |d: f32, cap: f32| (3.0 + d * 15.0).clamp(3.0, cap);
    let tip_w = across(c.contact_radius_mm * 2.0, 24.0);
    let pillar_w = across(c.pillar_radius_mm * 2.0, 40.0).max(tip_w);
    let base_w = across(c.base_radius_mm * 2.0, 76.0).max(pillar_w);
    let depth_h = (3.0 + c.contact_depth_mm * 40.0).clamp(3.0, 26.0);
    let tip_h = (8.0 + c.tip_length_mm * 7.0).clamp(8.0, 56.0);
    let brace_t = (1.5 + c.bracing.radius_mm * 2.0 * 6.0).clamp(1.5, 10.0);

    let y_model = rect.top() + 46.0;
    let y_plate = rect.bottom() - 26.0;
    let base_h = 10.0;
    let x0 = rect.left() + w * 0.47;
    let x1 = rect.left() + w * 0.75;

    let color = |part: Part| {
        if hot == Some(part) {
            theme::ACCENT
        } else {
            SUPPORT
        }
    };

    // The model, its underside where the supports touch it, and the plate.
    let model = Rect::from_min_max(rect.min + vec2(1.0, 1.0), pos2(rect.right() - 1.0, y_model));
    painter.rect_filled(
        model,
        egui::CornerRadius {
            nw: 5,
            ne: 5,
            sw: 0,
            se: 0,
        },
        MODEL,
    );
    painter.line_segment(
        [pos2(model.left(), y_model), pos2(model.right(), y_model)],
        Stroke::new(1.5, MODEL_EDGE),
    );
    let small = FontId::proportional(11.5);
    painter.text(
        pos2(rect.right() - 10.0, rect.top() + 8.0),
        egui::Align2::RIGHT_TOP,
        "model",
        small.clone(),
        theme::MUTED,
    );
    painter.rect_filled(
        Rect::from_min_max(
            pos2(rect.left() + 1.0, y_plate),
            pos2(rect.right() - 1.0, y_plate + 5.0),
        ),
        0.0,
        Color32::from_gray(95),
    );
    painter.text(
        pos2(rect.left() + 10.0, y_plate + 8.0),
        egui::Align2::LEFT_TOP,
        "plate",
        small.clone(),
        theme::MUTED,
    );

    // One support at `x`, its parts' outlines returned for hit-testing.
    let pillar_top = y_model + tip_h;
    let base_top = y_plate - base_h;
    let draw = |x: f32, faded: bool| -> [(Part, Rect); 4] {
        let tone = |part: Part| {
            let c = color(part);
            if faded {
                c.gamma_multiply(0.45)
            } else {
                c
            }
        };
        let quad = |pts: Vec<Pos2>, part: Part| {
            painter.add(egui::Shape::convex_polygon(pts, tone(part), Stroke::NONE));
        };
        // The buried spike, drawn over the model.
        quad(
            vec![
                pos2(x - tip_w * 0.5, y_model),
                pos2(x, y_model - depth_h),
                pos2(x + tip_w * 0.5, y_model),
            ],
            Part::TipDepth,
        );
        // The contact disc, a short band right at the surface.
        painter.rect_filled(
            Rect::from_center_size(pos2(x, y_model + 1.5), vec2(tip_w, 3.0)),
            0.0,
            tone(Part::TipDiameter),
        );
        quad(
            vec![
                pos2(x - tip_w * 0.5, y_model + 3.0),
                pos2(x + tip_w * 0.5, y_model + 3.0),
                pos2(x + pillar_w * 0.5, pillar_top),
                pos2(x - pillar_w * 0.5, pillar_top),
            ],
            Part::TipLength,
        );
        painter.rect_filled(
            Rect::from_min_max(
                pos2(x - pillar_w * 0.5, pillar_top),
                pos2(x + pillar_w * 0.5, base_top),
            ),
            0.0,
            tone(Part::Pillar),
        );
        quad(
            vec![
                pos2(x - pillar_w * 0.5, base_top),
                pos2(x + pillar_w * 0.5, base_top),
                pos2(x + base_w * 0.5, y_plate),
                pos2(x - base_w * 0.5, y_plate),
            ],
            Part::Base,
        );
        let grab = |r: Rect| r.expand(3.0);
        [
            (
                Part::TipDepth,
                grab(Rect::from_min_max(
                    pos2(x - tip_w * 0.5, y_model - depth_h),
                    pos2(x + tip_w * 0.5, y_model),
                )),
            ),
            (
                Part::TipLength,
                grab(Rect::from_min_max(
                    pos2(x - pillar_w * 0.5, y_model + 3.0),
                    pos2(x + pillar_w * 0.5, pillar_top),
                )),
            ),
            (
                Part::Pillar,
                grab(Rect::from_min_max(
                    pos2(x - pillar_w * 0.5, pillar_top),
                    pos2(x + pillar_w * 0.5, base_top),
                )),
            ),
            (
                Part::Base,
                grab(Rect::from_min_max(
                    pos2(x - base_w * 0.5, base_top),
                    pos2(x + base_w * 0.5, y_plate),
                )),
            ),
        ]
    };
    let _ = draw(x1, true);
    let mut hits: Vec<(Part, Rect)> = Vec::new();

    // The cross brace between the two pillars.
    let brace_span = (pillar_top + 18.0, base_top - 10.0);
    if c.bracing.enabled {
        let (a, b) = brace_span;
        if b > a + 8.0 {
            let (l, r) = (x0 + pillar_w * 0.5, x1 - pillar_w * 0.5);
            let stroke = Stroke::new(brace_t, color(Part::Brace));
            painter.line_segment([pos2(l, a), pos2(r, b)], stroke);
            painter.line_segment([pos2(l, b), pos2(r, a)], stroke);
            hits.push((Part::Brace, Rect::from_min_max(pos2(l, a), pos2(r, b))));
        }
    }
    let shape = draw(x0, false);
    // The contact is the thinnest thing in the picture: give it a band of its own to point at.
    hits.push((
        Part::TipDiameter,
        Rect::from_center_size(pos2(x0, y_model + 1.5), vec2(tip_w + 6.0, 6.0)),
    ));
    hits.extend(shape);

    // The lift, as a dimension down the right edge.
    let xl = rect.right() - 16.0;
    let lift = color(Part::Lift);
    painter.line_segment(
        [pos2(xl, y_model + 2.0), pos2(xl, y_plate - 2.0)],
        Stroke::new(1.2, lift),
    );
    for y in [y_model + 2.0, y_plate - 2.0] {
        painter.line_segment(
            [pos2(xl - 4.0, y), pos2(xl + 4.0, y)],
            Stroke::new(1.2, lift),
        );
    }
    let mut labels: Vec<(Part, Rect)> = Vec::new();
    let lift_text = painter.text(
        pos2(rect.right() - 10.0, y_plate + 8.0),
        egui::Align2::RIGHT_TOP,
        format!("lift {:.1} mm", c.lift_mm),
        small.clone(),
        label_color(hot, Part::Lift),
    );
    labels.push((Part::Lift, lift_text));
    hits.push((
        Part::Lift,
        Rect::from_min_max(pos2(xl - 6.0, y_model), pos2(xl + 6.0, y_plate)),
    ));

    if c.bracing.enabled {
        let at = pos2((x0 + x1) * 0.5, brace_span.0 - 3.0);
        let r = painter.text(
            at,
            egui::Align2::CENTER_BOTTOM,
            format!("brace Ø{:.2}", c.bracing.radius_mm * 2.0),
            small.clone(),
            label_color(hot, Part::Brace),
        );
        labels.push((Part::Brace, r));
    }

    // Callouts down the left, each with a leader to its part, pushed apart to stay legible.
    let callouts = [
        (
            Part::TipDepth,
            format!("tip depth {:.2}", c.contact_depth_mm),
            y_model - depth_h * 0.5,
            x0 - tip_w * 0.25,
        ),
        (
            Part::TipDiameter,
            format!("tip Ø {:.2}", c.contact_radius_mm * 2.0),
            y_model + 1.5,
            x0 - tip_w * 0.5,
        ),
        (
            Part::TipLength,
            format!("tip length {:.1}", c.tip_length_mm),
            y_model + tip_h * 0.5,
            x0 - (tip_w + pillar_w) * 0.25,
        ),
        (
            Part::Pillar,
            format!("pillar Ø {:.2}", c.pillar_radius_mm * 2.0),
            (pillar_top + base_top) * 0.5,
            x0 - pillar_w * 0.5,
        ),
        (
            Part::Base,
            format!("base Ø {:.2}", c.base_radius_mm * 2.0),
            y_plate - base_h * 0.5,
            x0 - (pillar_w + base_w) * 0.25,
        ),
    ];
    let mut next_y = rect.top() + 8.0;
    let left = rect.left() + 10.0;
    for (part, text, y, x) in callouts {
        let ly = (y - 7.0).max(next_y);
        let r = painter.text(
            pos2(left, ly),
            egui::Align2::LEFT_TOP,
            text,
            small.clone(),
            label_color(hot, part),
        );
        next_y = r.bottom() + 3.0;
        let tone = if hot == Some(part) {
            theme::ACCENT
        } else {
            theme::MUTED.gamma_multiply(0.5)
        };
        let from = pos2(r.right() + 4.0, r.center().y);
        let to = pos2(x - 3.0, y);
        if to.x > from.x + 4.0 {
            painter.line_segment([from, to], Stroke::new(1.0, tone));
            painter.circle_filled(to, 1.8, tone);
        }
        labels.push((part, r));
    }

    let pointer = resp.hover_pos();
    let under = pointer.and_then(|p| {
        labels
            .iter()
            .chain(hits.iter().rev())
            .find(|(_, r)| r.contains(p))
            .map(|(part, _)| *part)
    });
    if let Some(part) = under {
        resp.on_hover_text(part.hint());
    }
    under
}

fn label_color(hot: Option<Part>, part: Part) -> Color32 {
    if hot == Some(part) {
        theme::ACCENT
    } else {
        theme::TEXT
    }
}
