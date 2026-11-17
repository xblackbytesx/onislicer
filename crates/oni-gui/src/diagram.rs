//! The Supports panel's legends: a small side view of a support with its fields beside it,
//! each joined to its part by a leader line. The picture is a schematic drawn from the
//! object's own numbers, not to scale (a 0.2 mm tip would vanish next to a pillar), but thicker
//! is drawn thicker, so the presets look different. Hovering a part lights its field and the
//! other way around.
//!
//! Use: [`Legend::new`], one [`Legend::row`] per field, then [`Legend::finish`] with the
//! picture ([`shape`] or [`bracing`]) for the same rows.

use crate::theme;
use egui::{pos2, vec2, Color32, Pos2, Rect, Sense, Stroke};
use oni_geo::support::SupportConfig;

/// A part of a support, as the fields and the picture name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    TipDiameter,
    TipDepth,
    TipLength,
    Pillar,
    Base,
    Brace,
    BraceEvery,
    BraceSpan,
}

impl Part {
    /// What the part is and what changing it does.
    pub fn hint(self) -> &'static str {
        match self {
            Part::TipDiameter => {
                "Where the support touches the model. Smaller leaves a smaller mark but holds \
                 less."
            }
            Part::TipDepth => {
                "How far the tip reaches into the model so the two fuse. Deeper holds better \
                 and leaves a deeper mark."
            }
            Part::TipLength => {
                "The thin taper from the contact down to the pillar. It is where the support \
                 snaps off, and it keeps the pillar clear of the model."
            }
            Part::Pillar => "The column that carries the load down to the plate.",
            Part::Base => "The foot on the plate. Wider holds better on the plate.",
            Part::Brace => "Thickness of the struts that tie neighboring pillars together.",
            Part::BraceEvery => "Height between braces on a tall support.",
            Part::BraceSpan => "Farthest apart two pillars can stand and still be braced.",
        }
    }
}

/// Width of the picture: what is left beside the labels and fields, within these bounds.
const PIC_MAX: f32 = 150.0;
const PIC_MIN: f32 = 92.0;
/// Below this the picture would be cramped, so a label goes above its field instead of
/// beside it.
const PIC_COMFORT: f32 = 112.0;
/// Room between the picture and the labels, for the leaders to turn in.
const GAP: f32 = 18.0;
/// Width of a row's field: room for "10.00 mm".
const VALUE_W: f32 = 84.0;
/// Room between a label and its field, side by side.
const LABEL_PAD: f32 = 8.0;

/// How a legend's rows fit the width it has: label beside field when there is room for both
/// and a decent picture, label above field when not. Either way nothing overlaps; only a
/// label longer than the whole column is cut short.
struct Fit {
    stacked: bool,
    pic_w: f32,
    /// The first row's label middle, below the top.
    top: f32,
    row_h: f32,
    /// Room below the last row's label middle.
    bottom: f32,
}

impl Fit {
    fn new(ui: &egui::Ui, w: f32, labels: &[&str]) -> Self {
        let font = egui::TextStyle::Body.resolve(ui.style());
        let widest = labels
            .iter()
            .map(|l| {
                ui.painter()
                    .layout_no_wrap(l.to_string(), font.clone(), theme::TEXT)
                    .size()
                    .x
            })
            .fold(0.0, f32::max);
        let beside = w - GAP - widest - LABEL_PAD - VALUE_W;
        if beside >= PIC_COMFORT {
            Fit {
                stacked: false,
                pic_w: beside.min(PIC_MAX),
                top: 20.0,
                row_h: 34.0,
                bottom: 24.0,
            }
        } else {
            Fit {
                stacked: true,
                pic_w: (w - GAP - widest.max(VALUE_W)).clamp(PIC_MIN, PIC_MAX),
                top: 12.0,
                row_h: 50.0,
                bottom: 42.0,
            }
        }
    }

    fn height(&self, rows: usize) -> f32 {
        self.top + rows.saturating_sub(1) as f32 * self.row_h + self.bottom
    }
}

const SUPPORT: Color32 = Color32::from_rgb(69, 133, 173);
const MODEL: Color32 = Color32::from_rgb(68, 64, 56);
const MODEL_EDGE: Color32 = Color32::from_rgb(237, 227, 204);

/// A picture beside rows of fields, being laid out.
pub struct Legend {
    id: egui::Id,
    rect: Rect,
    pic: Rect,
    rows: Vec<(Option<Part>, String, f32, bool)>,
    field_hot: Option<Part>,
    labels: Vec<String>,
    label_x: f32,
    /// Width the labels have; a longer one is cut short with "…".
    label_room: f32,
    fit: Fit,
}

impl Legend {
    /// Room for fields with these labels beside a picture. The labels and fields get the
    /// width they need and the picture what is left (see [`Fit`]).
    pub fn new(ui: &mut egui::Ui, id: &str, labels: &[&str]) -> Self {
        let w = ui.available_width();
        let fit = Fit::new(ui, w, labels);
        let h = fit.height(labels.len());
        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let label_x = rect.left() + fit.pic_w + GAP;
        let label_room = if fit.stacked {
            rect.right() - label_x
        } else {
            rect.right() - VALUE_W - LABEL_PAD - label_x
        };
        Legend {
            id: ui.make_persistent_id(id),
            rect,
            pic: Rect::from_min_size(rect.min, vec2(fit.pic_w, h)),
            rows: Vec::new(),
            field_hot: None,
            labels: labels.iter().map(|l| l.to_string()).collect(),
            label_x,
            label_room: label_room.max(24.0),
            fit,
        }
    }

    /// The height a legend with these labels takes at the width there is.
    pub fn height(ui: &egui::Ui, labels: &[&str]) -> f32 {
        Fit::new(ui, ui.available_width(), labels).height(labels.len())
    }

    /// The picture's area, to draw it in.
    pub fn picture_rect(&self) -> Rect {
        self.pic
    }

    /// The middle of row `i`.
    pub fn row_y(&self, i: usize) -> f32 {
        self.rect.top() + self.fit.top + i as f32 * self.fit.row_h
    }

    /// The next field, under the next of the labels given to [`Legend::new`]: joined to `part`
    /// in the picture, with the widget `add` makes.
    pub fn row(
        &mut self,
        ui: &mut egui::Ui,
        part: Option<Part>,
        enabled: bool,
        add: impl FnOnce(&mut egui::Ui) -> egui::Response,
    ) {
        let i = self.rows.len();
        let y = self.row_y(i);
        let label = self.labels.get(i).cloned().unwrap_or_default();
        let label = label.as_str();
        let label_x = self.label_x;
        let label_rect = Rect::from_min_max(
            pos2(label_x, y - 10.0),
            pos2(label_x + self.label_room, y + 10.0),
        );
        // Beside: the field at the right edge, on the label's line. Above: under the label.
        let value_rect = if self.fit.stacked {
            Rect::from_min_size(pos2(label_x, y + 12.0), vec2(VALUE_W, 26.0))
        } else {
            Rect::from_min_max(
                pos2(self.rect.right() - VALUE_W, y - 13.0),
                pos2(self.rect.right(), y + 13.0),
            )
        };
        // A label cut short says its full name on hover.
        let font = egui::TextStyle::Body.resolve(ui.style());
        let cut = ui
            .painter()
            .layout_no_wrap(label.to_string(), font, theme::TEXT)
            .size()
            .x
            > self.label_room;
        let text = match (part, cut) {
            (Some(p), true) => Some(format!("{label}: {}", p.hint())),
            (Some(p), false) => Some(p.hint().to_string()),
            (None, true) => Some(label.to_string()),
            (None, false) => None,
        };
        let hint = |r: egui::Response| match &text {
            Some(t) => r.on_hover_text(t),
            None => r,
        };
        let mut hovered =
            hint(ui.interact(label_rect, self.id.with(label), Sense::hover())).hovered();
        let r = ui.put(value_rect, |ui: &mut egui::Ui| {
            ui.add_enabled_ui(enabled, add).inner
        });
        let r = hint(r);
        hovered |= r.hovered() || r.has_focus() || r.dragged();
        if hovered && part.is_some() {
            self.field_hot = part;
        }
        self.rows.push((part, label.to_string(), y, enabled));
    }

    /// Draw the picture, the labels and the leaders, with the part under the pointer (in the
    /// picture or on a field) lit.
    pub fn finish(self, ui: &mut egui::Ui, picture: Picture) {
        let area = ui.interact(self.pic, self.id.with("picture"), Sense::hover());
        let pictured = area.hover_pos().and_then(|p| {
            picture
                .pieces
                .iter()
                .rev()
                .filter(|piece| piece.part.is_some() && !piece.faded)
                .find(|piece| piece.hit().contains(p))
                .and_then(|piece| piece.part)
        });
        if let Some(part) = pictured {
            area.on_hover_text(part.hint());
        }
        let hot = pictured.or(self.field_hot);

        let painter = ui.painter().clone();
        let pic = self.pic;
        painter.rect_filled(pic, 6.0, theme::FIELD);
        let model = Rect::from_min_max(
            pic.min + vec2(1.0, 1.0),
            pos2(pic.right() - 1.0, picture.y_model),
        );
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
            [
                pos2(model.left(), picture.y_model),
                pos2(model.right(), picture.y_model),
            ],
            Stroke::new(1.5, MODEL_EDGE),
        );
        painter.rect_filled(
            Rect::from_min_max(
                pos2(pic.left() + 1.0, picture.y_plate),
                pos2(pic.right() - 1.0, picture.y_plate + 4.0),
            ),
            0.0,
            Color32::from_gray(95),
        );
        for piece in &picture.pieces {
            piece.paint(&painter, hot);
        }
        painter.rect_stroke(
            pic,
            6.0,
            Stroke::new(1.0, theme::BORDER),
            egui::StrokeKind::Inside,
        );

        let font = egui::TextStyle::Body.resolve(ui.style());
        let label_x = self.label_x;
        for (part, label, y, enabled) in &self.rows {
            let lit = part.is_some() && *part == hot;
            let color = if lit {
                theme::ACCENT
            } else if *enabled {
                theme::TEXT
            } else {
                theme::MUTED
            };
            let mut job =
                egui::text::LayoutJob::simple_singleline(label.clone(), font.clone(), color);
            job.wrap = egui::text::TextWrapping::truncate_at_width(self.label_room);
            let galley = painter.layout_job(job);
            let at = pos2(label_x, *y - galley.size().y * 0.5);
            painter.galley(at, galley, color);
            let Some(anchor) = part.and_then(|p| picture.anchor(p)) else {
                continue;
            };
            let tone = if lit {
                theme::ACCENT
            } else {
                theme::MUTED.gamma_multiply(0.45)
            };
            let elbow = pos2(pic.right() + GAP * 0.35, *y);
            painter.line(
                vec![anchor, elbow, pos2(label_x - 4.0, *y)],
                Stroke::new(1.0, tone),
            );
            painter.circle_filled(anchor, 2.0, tone);
        }
    }
}

/// What a picture is made of.
enum Mark {
    Fill(Vec<Pos2>),
    Line(Pos2, Pos2, f32),
    /// A dimension: a thin line with a tick at each end.
    Dim(Pos2, Pos2),
}

struct Piece {
    part: Option<Part>,
    mark: Mark,
    /// Drawn but switched off (bracing off).
    faded: bool,
}

impl Piece {
    fn points(&self) -> Vec<Pos2> {
        match &self.mark {
            Mark::Fill(p) => p.clone(),
            Mark::Line(a, b, _) | Mark::Dim(a, b) => vec![*a, *b],
        }
    }

    fn hit(&self) -> Rect {
        Rect::from_points(&self.points()).expand(4.0)
    }

    fn paint(&self, painter: &egui::Painter, hot: Option<Part>) {
        let lit = self.part.is_some() && self.part == hot;
        let dim = matches!(self.mark, Mark::Dim(..));
        let mut color = match (lit, self.part, dim) {
            (true, _, _) => theme::ACCENT,
            (false, _, true) => theme::MUTED,
            (false, Some(_), false) => SUPPORT,
            (false, None, false) => SUPPORT.gamma_multiply(0.55),
        };
        if self.faded {
            color = color.gamma_multiply(0.3);
        }
        match &self.mark {
            Mark::Fill(points) => {
                painter.add(egui::Shape::convex_polygon(
                    points.clone(),
                    color,
                    Stroke::NONE,
                ));
            }
            Mark::Line(a, b, w) => {
                painter.line_segment([*a, *b], Stroke::new(*w, color));
            }
            Mark::Dim(a, b) => {
                let stroke = Stroke::new(1.0, color);
                painter.line_segment([*a, *b], stroke);
                let d = (*b - *a).normalized().rot90() * 4.0;
                for p in [*a, *b] {
                    painter.line_segment([p - d, p + d], stroke);
                }
            }
        }
    }
}

/// A picture for a legend: where the model and plate are, the parts, and where each part's
/// leader starts.
pub struct Picture {
    y_model: f32,
    y_plate: f32,
    pieces: Vec<Piece>,
    anchors: Vec<(Part, Pos2)>,
}

impl Picture {
    fn anchor(&self, part: Part) -> Option<Pos2> {
        self.anchors
            .iter()
            .find(|(p, _)| *p == part)
            .map(|(_, a)| *a)
    }
}

/// Millimetres across to points: offset so the smallest still shows, capped to fit.
fn across(d: f32, cap: f32) -> f32 {
    (3.0 + d * 15.0).clamp(3.0, cap)
}

/// One support standing at `x`: its pieces, tagged with their parts when `tagged`.
#[allow(clippy::too_many_arguments)]
fn support(
    pieces: &mut Vec<Piece>,
    x: f32,
    y_model: f32,
    y_plate: f32,
    (tip_w, pillar_w, base_w): (f32, f32, f32),
    depth_h: f32,
    tip_h: f32,
    base_h: f32,
    tagged: bool,
) {
    let tag = |p: Part| tagged.then_some(p);
    let mut fill = |part: Part, pts: Vec<Pos2>| {
        pieces.push(Piece {
            part: tag(part),
            mark: Mark::Fill(pts),
            faded: false,
        })
    };
    let pillar_top = y_model + tip_h;
    let base_top = y_plate - base_h;
    fill(
        Part::TipDepth,
        vec![
            pos2(x - tip_w * 0.5, y_model),
            pos2(x, y_model - depth_h),
            pos2(x + tip_w * 0.5, y_model),
        ],
    );
    fill(
        Part::TipDiameter,
        Rect::from_center_size(pos2(x, y_model + 1.5), vec2(tip_w, 3.0)).to_points(),
    );
    fill(
        Part::TipLength,
        vec![
            pos2(x - tip_w * 0.5, y_model + 3.0),
            pos2(x + tip_w * 0.5, y_model + 3.0),
            pos2(x + pillar_w * 0.5, pillar_top),
            pos2(x - pillar_w * 0.5, pillar_top),
        ],
    );
    fill(
        Part::Pillar,
        Rect::from_min_max(
            pos2(x - pillar_w * 0.5, pillar_top),
            pos2(x + pillar_w * 0.5, base_top),
        )
        .to_points(),
    );
    fill(
        Part::Base,
        vec![
            pos2(x - pillar_w * 0.5, base_top),
            pos2(x + pillar_w * 0.5, base_top),
            pos2(x + base_w * 0.5, y_plate),
            pos2(x - base_w * 0.5, y_plate),
        ],
    );
}

trait Corners {
    fn to_points(self) -> Vec<Pos2>;
}

impl Corners for Rect {
    fn to_points(self) -> Vec<Pos2> {
        vec![
            self.left_top(),
            self.right_top(),
            self.right_bottom(),
            self.left_bottom(),
        ]
    }
}

/// One support, for the shape rows: tip depth, tip diameter, tip length, pillar, base.
pub fn shape(legend: &Legend, c: &SupportConfig) -> Picture {
    let pic = legend.picture_rect();
    let tip_w = across(c.contact_radius_mm * 2.0, 20.0);
    let w = pic.width();
    let pillar_w = across(c.pillar_radius_mm * 2.0, 34f32.min(w * 0.3)).max(tip_w);
    let base_w = across(c.base_radius_mm * 2.0, 70f32.min(w * 0.7)).max(pillar_w);
    let depth_h = (3.0 + c.contact_depth_mm * 40.0).clamp(3.0, 22.0);
    let tip_h = (8.0 + c.tip_length_mm * 7.0).clamp(8.0, 48.0);
    let base_h = 10.0;
    let y_model = pic.top() + 30.0;
    let y_plate = pic.bottom() - 12.0;
    let x = pic.left() + w * 0.42;
    let mut pieces = Vec::new();
    support(
        &mut pieces,
        x,
        y_model,
        y_plate,
        (tip_w, pillar_w, base_w),
        depth_h,
        tip_h,
        base_h,
        true,
    );
    let pillar_top = y_model + tip_h;
    let base_top = y_plate - base_h;
    let anchors = vec![
        (
            Part::TipDepth,
            pos2(x + tip_w * 0.2, y_model - depth_h * 0.4),
        ),
        (Part::TipDiameter, pos2(x + tip_w * 0.5, y_model + 1.5)),
        (
            Part::TipLength,
            pos2(x + (tip_w + pillar_w) * 0.25, y_model + 3.0 + tip_h * 0.5),
        ),
        (
            Part::Pillar,
            pos2(x + pillar_w * 0.5, (pillar_top + base_top) * 0.5),
        ),
        (
            Part::Base,
            pos2(x + (pillar_w + base_w) * 0.25, y_plate - base_h * 0.5),
        ),
    ];
    Picture {
        y_model,
        y_plate,
        pieces,
        anchors,
    }
}

/// Two supports braced together, for the bracing rows: on/off, brace diameter, every, span.
pub fn bracing(legend: &Legend, c: &SupportConfig) -> Picture {
    let pic = legend.picture_rect();
    let tip_w = across(c.contact_radius_mm * 2.0, 14.0);
    let w = pic.width();
    let pillar_w = across(c.pillar_radius_mm * 2.0, 22f32.min(w * 0.15)).max(tip_w);
    let base_w = across(c.base_radius_mm * 2.0, 40f32.min(w * 0.26)).max(pillar_w);
    let brace_t = (1.5 + c.bracing.radius_mm * 2.0 * 6.0).clamp(1.5, 8.0);
    let off = !c.bracing.enabled;
    let y_model = pic.top() + 24.0;
    let y_plate = pic.bottom() - 12.0;
    let (base_h, tip_h) = (8.0, 14.0);
    let (x0, x1) = (pic.left() + w * 0.28, pic.left() + w * 0.68);
    let mut pieces = Vec::new();
    for x in [x0, x1] {
        support(
            &mut pieces,
            x,
            y_model,
            y_plate,
            (tip_w, pillar_w, base_w),
            3.0,
            tip_h,
            base_h,
            false,
        );
    }
    let top = y_model + tip_h + 6.0;
    let bottom = y_plate - base_h - 14.0;
    let mid = (top + bottom) * 0.5;
    let (l, r) = (x0 + pillar_w * 0.5, x1 - pillar_w * 0.5);
    let mut centers = Vec::new();
    for (a, b) in [(top, mid - 3.0), (mid + 3.0, bottom)] {
        for (p, q) in [(pos2(l, a), pos2(r, b)), (pos2(l, b), pos2(r, a))] {
            pieces.push(Piece {
                part: Some(Part::Brace),
                mark: Mark::Line(p, q, brace_t),
                faded: off,
            });
        }
        centers.push(pos2((l + r) * 0.5, (a + b) * 0.5));
    }
    let xe = x1 + pillar_w * 0.5 + 10.0;
    let every = (pos2(xe, centers[0].y), pos2(xe, centers[1].y));
    pieces.push(Piece {
        part: Some(Part::BraceEvery),
        mark: Mark::Dim(every.0, every.1),
        faded: off,
    });
    let ys = y_plate - base_h - 5.0;
    let span = (pos2(x0, ys), pos2(x1, ys));
    pieces.push(Piece {
        part: Some(Part::BraceSpan),
        mark: Mark::Dim(span.0, span.1),
        faded: off,
    });
    let anchors = vec![
        (Part::Brace, centers[0] + vec2(8.0, 4.0)),
        (Part::BraceEvery, pos2(xe, (every.0.y + every.1.y) * 0.5)),
        (Part::BraceSpan, pos2((x0 + x1) * 0.5 + 12.0, ys)),
    ];
    Picture {
        y_model,
        y_plate,
        pieces,
        anchors,
    }
}
