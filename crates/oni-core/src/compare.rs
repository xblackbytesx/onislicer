// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pixel-level comparison of two `.goo` files of the same plate: ours against a trusted slicer's.
//!
//! [`crate::inspect`] compares what the files *say* (settings, per-layer table, islands). This
//! compares what they *cure*: every layer of both files is decoded and laid over the other, after
//! finding how the reference's panel maps onto ours. That mapping is itself a finding: two slicers
//! can agree on every setting and still light mirror images of each other, which header flags
//! alone cannot show (an X flag versus a Y flag says nothing about the pixels underneath).
//!
//! Pixels are compared lit or not (grey ≥ 128). Differences within [`FAR_PX`] of the other file's
//! material are edge rounding; farther ones are real shape differences, grouped into [`Band`]s of
//! consecutive layers and pictured. Reads only the files; nothing is executed.

use crate::inspect::InspectReport;
use oni_formats::goo_read::{GooFile, GooReadError};
use oni_slice::LayerBitmap;

/// A differing pixel this many pixels or fewer from the other file's material is edge rounding.
pub const FAR_PX: usize = 2;
/// A layer joins a difference band when its far differences add up to at least this (mm²).
const BAND_MIN_MM2: f32 = 0.02;
/// Bands closer than this many layers merge into one.
const BAND_GAP: usize = 2;
/// Bands that get pictures, largest first.
const MAX_PICTURED_BANDS: usize = 6;
/// Short bands checked for being the same shape one layer earlier or later.
const MAX_OFFSET_TESTS: usize = 24;

/// How the reference's panel is flipped before it lines up with ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flip {
    None,
    X,
    Y,
    Both,
}

impl Flip {
    pub const ALL: [Flip; 4] = [Flip::None, Flip::X, Flip::Y, Flip::Both];
    fn fx(self) -> bool {
        matches!(self, Flip::X | Flip::Both)
    }
    fn fy(self) -> bool {
        matches!(self, Flip::Y | Flip::Both)
    }
    /// One flip alone makes a mirror image; both together are a half turn, same handedness.
    pub fn mirrors(self) -> bool {
        self.fx() != self.fy()
    }
    pub fn label(self) -> &'static str {
        match self {
            Flip::None => "unflipped",
            Flip::X => "mirrored in X",
            Flip::Y => "mirrored in Y",
            Flip::Both => "turned 180°",
        }
    }
}

/// `ours(x, y)` lines up with `theirs` flipped by `flip` and then moved by `(dx, dy)` pixels.
#[derive(Debug, Clone, Copy)]
pub struct Alignment {
    pub flip: Flip,
    pub dx: i32,
    pub dy: i32,
    /// Mean overlap (intersection over union) of the probe layers at this alignment.
    pub iou: f64,
    /// The best overlap any *other* flip reaches. Close to `iou` means the model is too
    /// symmetric for the handedness verdict to mean much.
    pub runner_up_iou: f64,
}

impl Alignment {
    /// The verdict on handedness is only trustworthy when the winning flip clearly beats the rest.
    pub fn decisive(&self) -> bool {
        self.iou - self.runner_up_iou > 0.02
    }
}

/// Per-layer measurements, areas in mm² of lit (≥ 128) pixels.
#[derive(Debug, Clone, Default)]
pub struct LayerDiff {
    pub index: usize,
    pub decoded: bool,
    pub ours_mm2: f32,
    pub theirs_mm2: f32,
    pub ours_only_mm2: f32,
    pub theirs_only_mm2: f32,
    /// Differing area farther than [`FAR_PX`] from anything the other file cures.
    pub ours_far_mm2: f32,
    pub theirs_far_mm2: f32,
    pub iou: f32,
    /// Differing pixels per boundary pixel: how far, on average, the outlines disagree (px).
    pub edge_px: f32,
    /// Grey (anti-aliased) pixel counts.
    pub ours_grey_px: u64,
    pub theirs_grey_px: u64,
    /// Bounding box of the far differences in our panel's pixels, `[x0, y0, x1, y1)`.
    far_bbox: Option<[usize; 4]>,
}

/// What a difference band turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandKind {
    /// The shapes differ.
    Shape,
    /// The same shape, one layer apart: a flat face that lands on a layer boundary, timed
    /// differently. `ours_early` = we cure it one layer before the reference does.
    OneLayer { ours_early: bool },
}

/// Consecutive layers with real shape differences.
#[derive(Debug, Clone)]
pub struct Band {
    pub first: usize,
    pub last: usize,
    /// The layer with the most far difference.
    pub peak: usize,
    /// Far differences summed over the band, as volume (mm³).
    pub ours_far_mm3: f32,
    pub theirs_far_mm3: f32,
    /// Largest per-layer area either way (mm²).
    pub ours_far_peak_mm2: f32,
    pub theirs_far_peak_mm2: f32,
    pub kind: BandKind,
}

/// A per-layer machine instruction that differs between the files.
#[derive(Debug, Clone)]
pub struct RecordDiff {
    pub what: &'static str,
    /// Layers where it differs (all of them; the report shows the first few).
    pub layers: Vec<usize>,
    /// Largest relative difference seen (0.05 = 5 %), for exposure.
    pub worst_rel: f32,
}

/// A picture of one layer: both files laid over each other.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub layer: usize,
    pub z_mm: f32,
    /// Index into [`Comparison::bands`], when the picture is of a band.
    pub band: Option<usize>,
    /// Island positions drawn as rings, `(file, x, y)` in our panel's pixels; file 0 = ours.
    pub islands: Vec<(u8, f32, f32)>,
    /// The whole plate's lit area.
    pub overview_png: Vec<u8>,
    /// Close-up of the differences or islands.
    pub zoom_png: Option<Vec<u8>>,
    /// The close-up's window in mm from the panel corner, `[x0, y0, x1, y1]`.
    pub zoom_mm: Option<[f32; 4]>,
}

#[derive(Debug, Clone)]
pub struct Comparison {
    pub alignment: Alignment,
    pub pixel_mm: (f32, f32),
    pub layer_height_mm: f32,
    pub layers: Vec<LayerDiff>,
    pub bands: Vec<Band>,
    pub records: Vec<RecordDiff>,
    pub snapshots: Vec<Snapshot>,
}

impl Comparison {
    /// Overlap of all layers together.
    pub fn overall_iou(&self) -> f64 {
        let (mut inter, mut union) = (0f64, 0f64);
        for l in &self.layers {
            let both = f64::from(l.ours_mm2 - l.ours_only_mm2);
            inter += both;
            union += both + f64::from(l.ours_only_mm2 + l.theirs_only_mm2);
        }
        if union == 0.0 {
            1.0
        } else {
            inter / union
        }
    }
    /// Mean outline disagreement (px), weighted by layer area.
    pub fn mean_edge_px(&self) -> f32 {
        let w: f32 = self.layers.iter().map(|l| l.ours_mm2).sum();
        if w == 0.0 {
            return 0.0;
        }
        self.layers
            .iter()
            .map(|l| l.edge_px * l.ours_mm2)
            .sum::<f32>()
            / w
    }
    pub fn volume_mm3(&self, ours: bool) -> f32 {
        let a: f32 = self
            .layers
            .iter()
            .map(|l| if ours { l.ours_mm2 } else { l.theirs_mm2 })
            .sum();
        a * self.layer_height_mm
    }
    /// Far differences of the whole print, as volume (mm³), `(ours only, theirs only)`.
    pub fn far_mm3(&self) -> (f32, f32) {
        let h = self.layer_height_mm;
        self.layers.iter().fold((0.0, 0.0), |(a, b), l| {
            (a + l.ours_far_mm2 * h, b + l.theirs_far_mm2 * h)
        })
    }
    /// Layers whose lit pixels agree everywhere but within [`FAR_PX`] of an edge.
    pub fn matching_layers(&self) -> usize {
        self.layers
            .iter()
            .filter(|l| l.decoded && l.ours_far_mm2 + l.theirs_far_mm2 < BAND_MIN_MM2)
            .count()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CompareError {
    #[error(transparent)]
    Read(#[from] GooReadError),
    #[error("the panels differ ({0}): these are not slices for the same printer")]
    Panel(String),
    #[error("one of the files has no lit layers to line up")]
    Empty,
}

/// Compare `ours` against the reference `theirs`, both `.goo` bytes.
pub fn compare_goo(ours: &[u8], theirs: &[u8]) -> Result<Comparison, CompareError> {
    let a = GooFile::parse(ours)?;
    let b = GooFile::parse(theirs)?;
    let (ra, rb) = (a.header.resolution, b.header.resolution);
    if (ra.x, ra.y) != (rb.x, rb.y) {
        return Err(CompareError::Panel(format!(
            "{}x{} vs {}x{}",
            ra.x, ra.y, rb.x, rb.y
        )));
    }
    let (w, h) = (ra.x as usize, ra.y as usize);
    let pixel_mm = (
        a.header.build_mm[0] / ra.x.max(1) as f32,
        a.header.build_mm[1] / ra.y.max(1) as f32,
    );
    let n = a.layers.len().min(b.layers.len());
    let alignment = align(&a, &b, n, w, h)?;
    let map = Map {
        w,
        h,
        flip: alignment.flip,
        dx: alignment.dx as i64,
        dy: alignment.dy as i64,
    };
    let px_area = pixel_mm.0 * pixel_mm.1;
    let indices: Vec<usize> = (0..n).collect();
    let layers =
        crate::inspect::map_layers(&indices, |i| match (a.layer_bitmap(i), b.layer_bitmap(i)) {
            (Ok(x), Ok(y)) => diff_layer(i, &x, &y, &map, px_area),
            _ => LayerDiff {
                index: i,
                ..Default::default()
            },
        });
    let layer_height_mm = a.header.layer_height_mm;
    let mut bands = find_bands(&layers, layer_height_mm);
    classify_offsets(&mut bands, &a, &b, &map, px_area);
    let records = record_diffs(&a, &b, n);
    let mut cmp = Comparison {
        alignment,
        pixel_mm,
        layer_height_mm,
        layers,
        bands,
        records,
        snapshots: Vec::new(),
    };
    cmp.snapshots = band_snapshots(&cmp, &a, &b, &map);
    Ok(cmp)
}

/// Add pictures of the layers where either file has islands (up to `max` layers), with the
/// islands ringed. Island positions come from [`InspectReport::islands`] (world mm), mapped back
/// onto our panel.
pub fn add_island_snapshots(
    cmp: &mut Comparison,
    ours: &[u8],
    theirs: &[u8],
    reports: [&InspectReport; 2],
    max: usize,
) -> Result<(), CompareError> {
    let a = GooFile::parse(ours)?;
    let b = GooFile::parse(theirs)?;
    let (w, h) = (
        a.header.resolution.x as usize,
        a.header.resolution.y as usize,
    );
    let map = Map {
        w,
        h,
        flip: cmp.alignment.flip,
        dx: cmp.alignment.dx as i64,
        dy: cmp.alignment.dy as i64,
    };
    // Every island of both files, on our panel, grouped by layer.
    let mut by_layer: std::collections::BTreeMap<usize, Vec<(u8, f32, f32)>> = Default::default();
    for (file, r) in reports.iter().enumerate() {
        let Some(scan) = &r.islands else { continue };
        for isl in &scan.islands {
            // Undo the island scanner's pixel → world step for that file's own mirror flags.
            let mut x = isl.pos_mm.x / r.pixel_mm.0;
            let mut y = isl.pos_mm.y / r.pixel_mm.1;
            if r.header.mirror_x {
                x = w as f32 - x;
            }
            if r.header.mirror_y {
                y = h as f32 - y;
            }
            let (x, y) = if file == 0 {
                (x, y)
            } else {
                map.onto_ours(x, y)
            };
            by_layer
                .entry(isl.layer as usize)
                .or_default()
                .push((file as u8, x, y));
        }
    }
    for (layer, rings) in by_layer.into_iter().take(max) {
        let (Ok(x), Ok(y)) = (a.layer_bitmap(layer), b.layer_bitmap(layer)) else {
            continue;
        };
        let Some(overview) = lit_window(&x, &y, &map) else {
            continue;
        };
        // Close-up: the first island and any others within 4 mm of it, with 3 mm around them.
        let (pad_x, pad_y) = (3.0 / cmp.pixel_mm.0, 3.0 / cmp.pixel_mm.1);
        let (fx, fy) = (rings[0].1, rings[0].2);
        let near = |&&(_, rx, ry): &&(u8, f32, f32)| {
            ((rx - fx) * cmp.pixel_mm.0).hypot((ry - fy) * cmp.pixel_mm.1) <= 4.0
        };
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, 0f32, 0f32);
        for &(_, rx, ry) in rings.iter().filter(near) {
            x0 = x0.min(rx - pad_x);
            y0 = y0.min(ry - pad_y);
            x1 = x1.max(rx + pad_x);
            y1 = y1.max(ry + pad_y);
        }
        let zoom = [
            x0.max(0.0) as usize,
            y0.max(0.0) as usize,
            (x1 as usize).min(w),
            (y1 as usize).min(h),
        ];
        let z_mm = a.layers[layer].z_mm;
        cmp.snapshots.push(Snapshot {
            layer,
            z_mm,
            band: None,
            overview_png: render(&x, &y, &map, overview, cmp.pixel_mm, (1100, 700), &rings),
            zoom_png: Some(render(
                &x,
                &y,
                &map,
                zoom,
                cmp.pixel_mm,
                (1100, 700),
                &rings,
            )),
            zoom_mm: Some(window_mm(zoom, cmp.pixel_mm)),
            islands: rings,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------- the score

/// One line of the score: what was checked and what it cost.
#[derive(Debug, Clone)]
pub struct ScoreItem {
    pub check: &'static str,
    pub deduction: f32,
    pub detail: String,
}

/// How likely our file is to print as well as the reference, out of 10.
///
/// A judgement with its working shown, not a measurement: it starts at 10 and every check that
/// finds our file riskier than the reference deducts a fixed, documented amount. It scores
/// *print success* only; whether the print comes out the right way round is a separate verdict
/// ([`Alignment::flip`]), because a mirrored print still prints.
#[derive(Debug, Clone)]
pub struct Score {
    pub value: f32,
    pub items: Vec<ScoreItem>,
    /// Set when the files are not like for like (layer count or height differ): no score then.
    pub not_comparable: Option<String>,
}

pub fn score(ours: &InspectReport, theirs: &InspectReport, cmp: &Comparison) -> Score {
    let mut items = Vec::new();
    let (ha, hb) = (&ours.header, &theirs.header);
    if ha.layer_count != hb.layer_count || (ha.layer_height_mm - hb.layer_height_mm).abs() > 1e-4 {
        return Score {
            value: 0.0,
            items,
            not_comparable: Some(format!(
                "{} × {} µm layers vs {} × {} µm: slice both at the same layer height",
                ha.layer_count,
                ha.layer_height_mm * 1000.0,
                hb.layer_count,
                hb.layer_height_mm * 1000.0
            )),
        };
    }
    let mut push = |check, deduction: f32, detail: String| {
        items.push(ScoreItem {
            check,
            deduction,
            detail,
        })
    };
    if ours.has_undecodable_layers() {
        push(
            "Integrity",
            10.0,
            "some layers do not decode: never print this file".into(),
        );
    } else {
        let extra = ours.problems.len();
        push(
            "Integrity",
            (extra as f32 * 0.5).min(2.0),
            if extra == 0 {
                "every layer decodes, checksums match, every layer fills the panel".into()
            } else {
                format!("{extra} problem(s) found by inspect, 0.5 each")
            },
        );
    }
    for r in &cmp.records {
        let (cost, why) = match r.what {
            "Z height" => (3.0, "the plate stops at different heights"),
            "exposure" if r.worst_rel > 0.05 => (3.0, "exposure differs by more than 5 %"),
            "exposure" => (1.0, "exposure differs by up to 5 %"),
            "waits" => (1.0, "waits differ: less settling time is a peel risk"),
            "LED power" => (2.0, "LED power differs"),
            _ => (0.0, "tilt printers ignore these; not scored"),
        };
        push(
            record_check(r.what),
            if r.layers.is_empty() { 0.0 } else { cost },
            if r.layers.is_empty() {
                "identical on every layer".into()
            } else {
                format!("{why} ({} layers)", r.layers.len())
            },
        );
    }
    let (fa, fb) = cmp.far_mm3();
    let share = (fa + fb) / cmp.volume_mm3(false).max(1e-3);
    push(
        "Cured shape",
        (share * 50.0).min(2.0),
        format!(
            "{:.2} % of the reference's volume differs by more than {FAR_PX} px; 0.5 per 1 %, at most 2",
            share * 100.0
        ),
    );
    let isl = |r: &InspectReport| r.islands.as_ref().map(|s| s.islands.len());
    match (isl(ours), isl(theirs)) {
        (Some(x), Some(y)) => {
            let extra = x.saturating_sub(y);
            push(
                "Islands",
                (extra as f32 * 0.25).min(2.0),
                format!("{x} in ours, {y} in the reference; 0.25 per extra island, at most 2"),
            );
        }
        _ => push("Islands", 0.0, "not scanned".into()),
    }
    let lost: f32 = items.iter().map(|i| i.deduction).sum();
    Score {
        value: (10.0 - lost).max(0.0),
        items,
        not_comparable: None,
    }
}

fn record_check(what: &'static str) -> &'static str {
    match what {
        "Z height" => "Z steps",
        "exposure" => "Exposure",
        "waits" => "Waits",
        "LED power" => "LED power",
        _ => "Lift and retract",
    }
}

// ---------------------------------------------------------------- mapping

/// Where a pixel of ours sits on the reference's panel, and back.
#[derive(Clone, Copy)]
struct Map {
    w: usize,
    h: usize,
    flip: Flip,
    dx: i64,
    dy: i64,
}

impl Map {
    /// The reference pixel under our pixel `(x, y)`, if it is on the panel.
    #[inline]
    fn theirs_index(&self, x: usize, y: usize) -> Option<usize> {
        let u = x as i64 - self.dx;
        let v = y as i64 - self.dy;
        if u < 0 || v < 0 || u >= self.w as i64 || v >= self.h as i64 {
            return None;
        }
        let tx = if self.flip.fx() {
            self.w as i64 - 1 - u
        } else {
            u
        };
        let ty = if self.flip.fy() {
            self.h as i64 - 1 - v
        } else {
            v
        };
        Some(ty as usize * self.w + tx as usize)
    }
    /// A reference panel position (px, continuous) on our panel.
    fn onto_ours(self, x: f32, y: f32) -> (f32, f32) {
        let x = if self.flip.fx() { self.w as f32 - x } else { x };
        let y = if self.flip.fy() { self.h as f32 - y } else { y };
        (x + self.dx as f32, y + self.dy as f32)
    }
    /// A reference panel box on our panel, `[x0, y0, x1, y1)`.
    fn box_to_ours(&self, b: [usize; 4]) -> [i64; 4] {
        let (x0, x1) = if self.flip.fx() {
            (self.w - b[2], self.w - b[0])
        } else {
            (b[0], b[2])
        };
        let (y0, y1) = if self.flip.fy() {
            (self.h - b[3], self.h - b[1])
        } else {
            (b[1], b[3])
        };
        [
            x0 as i64 + self.dx,
            y0 as i64 + self.dy,
            x1 as i64 + self.dx,
            y1 as i64 + self.dy,
        ]
    }
}

/// Bounding box of lit (≥ 128) pixels, `[x0, y0, x1, y1)`.
fn lit_bbox(b: &LayerBitmap) -> Option<[usize; 4]> {
    let w = b.width as usize;
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for (y, row) in b.pixels.chunks_exact(w.max(1)).enumerate() {
        let Some(first) = row.iter().position(|&v| v >= 128) else {
            continue;
        };
        let last = row.iter().rposition(|&v| v >= 128).unwrap_or(first);
        x0 = x0.min(first);
        x1 = x1.max(last + 1);
        y0 = y0.min(y);
        y1 = y1.max(y + 1);
    }
    (x1 > 0).then_some([x0, y0, x1, y1])
}

/// The union of both files' lit areas on our panel, padded, clamped to the panel.
fn lit_window(a: &LayerBitmap, b: &LayerBitmap, map: &Map) -> Option<[usize; 4]> {
    let ba = lit_bbox(a).map(|v| v.map(|c| c as i64));
    let bb = lit_bbox(b).map(|v| map.box_to_ours(v));
    let u = match (ba, bb) {
        (Some(x), Some(y)) => [
            x[0].min(y[0]),
            x[1].min(y[1]),
            x[2].max(y[2]),
            x[3].max(y[3]),
        ],
        (Some(x), None) | (None, Some(x)) => x,
        (None, None) => return None,
    };
    let pad = (FAR_PX + 4) as i64;
    Some([
        (u[0] - pad).max(0) as usize,
        (u[1] - pad).max(0) as usize,
        (u[2] + pad).min(map.w as i64) as usize,
        (u[3] + pad).min(map.h as i64) as usize,
    ])
}

/// Lit masks of both files over `win` (row-major, window-sized).
fn masks(a: &LayerBitmap, b: &LayerBitmap, map: &Map, win: [usize; 4]) -> (Vec<bool>, Vec<bool>) {
    let (cw, ch) = (win[2] - win[0], win[3] - win[1]);
    let mut ma = vec![false; cw * ch];
    let mut mb = vec![false; cw * ch];
    let w = map.w;
    for y in 0..ch {
        for x in 0..cw {
            let (px, py) = (x + win[0], y + win[1]);
            ma[y * cw + x] = a.pixels[py * w + px] >= 128;
            mb[y * cw + x] = map.theirs_index(px, py).is_some_and(|i| b.pixels[i] >= 128);
        }
    }
    (ma, mb)
}

fn iou_in(a: &LayerBitmap, b: &LayerBitmap, map: &Map) -> f64 {
    let Some(win) = lit_window(a, b, map) else {
        return 1.0;
    };
    let (ma, mb) = masks(a, b, map, win);
    let (mut i, mut u) = (0u64, 0u64);
    for (&x, &y) in ma.iter().zip(&mb) {
        i += u64::from(x && y);
        u += u64::from(x || y);
    }
    if u == 0 {
        1.0
    } else {
        i as f64 / u as f64
    }
}

/// Lit-pixel centroid (px).
fn centroid(b: &LayerBitmap) -> Option<(f64, f64)> {
    let w = b.width as usize;
    let (mut n, mut sx, mut sy) = (0f64, 0f64, 0f64);
    for (y, row) in b.pixels.chunks_exact(w.max(1)).enumerate() {
        let mut x = 0;
        while x < row.len() {
            while x + 8 <= row.len() && u64::from_ne_bytes(row[x..x + 8].try_into().unwrap()) == 0 {
                x += 8;
            }
            if x < row.len() && row[x] >= 128 {
                n += 1.0;
                sx += x as f64;
                sy += y as f64;
            }
            x += 1;
        }
    }
    (n > 0.0).then(|| (sx / n, sy / n))
}

/// Find the flip and shift that best lay the reference over ours, on a few probe layers.
fn align(
    a: &GooFile<'_>,
    b: &GooFile<'_>,
    n: usize,
    w: usize,
    h: usize,
) -> Result<Alignment, CompareError> {
    // Probe layers at a quarter, half and three quarters of the height, moved up to the next
    // layer that both files cure something on.
    let mut probes = Vec::new();
    for frac in [0.25, 0.5, 0.75] {
        let mut i = ((n as f64 * frac) as usize).min(n.saturating_sub(1));
        while i < n {
            if let (Ok(x), Ok(y)) = (a.layer_bitmap(i), b.layer_bitmap(i)) {
                if let (Some(cx), Some(cy)) = (centroid(&x), centroid(&y)) {
                    probes.push((x, y, cx, cy));
                    break;
                }
            }
            i += 1;
        }
    }
    if probes.is_empty() {
        return Err(CompareError::Empty);
    }
    let mid = probes.len() / 2;
    let mut results: Vec<(Flip, i64, i64, f64)> = Vec::new();
    for flip in Flip::ALL {
        // The shift that puts the centroids together, then the best within ±2 px of it.
        let (ca, cb) = (probes[mid].2, probes[mid].3);
        let fx = if flip.fx() {
            (w - 1) as f64 - cb.0
        } else {
            cb.0
        };
        let fy = if flip.fy() {
            (h - 1) as f64 - cb.1
        } else {
            cb.1
        };
        let (bx, by) = ((ca.0 - fx).round() as i64, (ca.1 - fy).round() as i64);
        let mut best = (bx, by, -1.0);
        for ddy in -2..=2 {
            for ddx in -2..=2 {
                let map = Map {
                    w,
                    h,
                    flip,
                    dx: bx + ddx,
                    dy: by + ddy,
                };
                let v = iou_in(&probes[mid].0, &probes[mid].1, &map);
                if v > best.2 {
                    best = (bx + ddx, by + ddy, v);
                }
            }
        }
        let map = Map {
            w,
            h,
            flip,
            dx: best.0,
            dy: best.1,
        };
        let mean =
            probes.iter().map(|p| iou_in(&p.0, &p.1, &map)).sum::<f64>() / probes.len() as f64;
        results.push((flip, best.0, best.1, mean));
    }
    results.sort_by(|x, y| y.3.total_cmp(&x.3));
    let (flip, dx, dy, iou) = results[0];
    Ok(Alignment {
        flip,
        dx: dx as i32,
        dy: dy as i32,
        iou,
        runner_up_iou: results[1].3,
    })
}

// ---------------------------------------------------------------- per layer

/// Summed-area table of a mask, `(w + 1) × (h + 1)`.
fn sat(m: &[bool], w: usize, h: usize) -> Vec<u32> {
    let mut s = vec![0u32; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0u32;
        for x in 0..w {
            row += u32::from(m[y * w + x]);
            s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + row;
        }
    }
    s
}

/// Whether the mask has anything within `r` pixels (a square) of `(x, y)`.
#[inline]
fn any_near(s: &[u32], w: usize, h: usize, x: usize, y: usize, r: usize) -> bool {
    let (x0, y0) = (x.saturating_sub(r), y.saturating_sub(r));
    let (x1, y1) = ((x + r + 1).min(w), (y + r + 1).min(h));
    let ww = w + 1;
    s[y1 * ww + x1] + s[y0 * ww + x0] > s[y0 * ww + x1] + s[y1 * ww + x0]
}

fn diff_layer(i: usize, a: &LayerBitmap, b: &LayerBitmap, map: &Map, px_area: f32) -> LayerDiff {
    let mut d = LayerDiff {
        index: i,
        decoded: true,
        iou: 1.0,
        ..Default::default()
    };
    d.ours_grey_px = a.pixels.iter().filter(|&&v| v > 0 && v < 255).count() as u64;
    d.theirs_grey_px = b.pixels.iter().filter(|&&v| v > 0 && v < 255).count() as u64;
    let Some(win) = lit_window(a, b, map) else {
        return d;
    };
    let (cw, ch) = (win[2] - win[0], win[3] - win[1]);
    let (ma, mb) = masks(a, b, map, win);
    let (sa, sb) = (sat(&ma, cw, ch), sat(&mb, cw, ch));
    let (mut na, mut nb, mut oa, mut ob, mut fa, mut fb, mut edge) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for y in 0..ch {
        for x in 0..cw {
            let k = y * cw + x;
            let (pa, pb) = (ma[k], mb[k]);
            na += u64::from(pa);
            nb += u64::from(pb);
            if pa {
                let boundary = x == 0
                    || !ma[k - 1]
                    || x + 1 == cw
                    || !ma[k + 1]
                    || y == 0
                    || !ma[k - cw]
                    || y + 1 == ch
                    || !ma[k + cw];
                edge += u64::from(boundary);
            }
            let far = if pa && !pb {
                oa += 1;
                let f = !any_near(&sb, cw, ch, x, y, FAR_PX);
                fa += u64::from(f);
                f
            } else if pb && !pa {
                ob += 1;
                let f = !any_near(&sa, cw, ch, x, y, FAR_PX);
                fb += u64::from(f);
                f
            } else {
                false
            };
            if far {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    let mm = |n: u64| n as f32 * px_area;
    d.ours_mm2 = mm(na);
    d.theirs_mm2 = mm(nb);
    d.ours_only_mm2 = mm(oa);
    d.theirs_only_mm2 = mm(ob);
    d.ours_far_mm2 = mm(fa);
    d.theirs_far_mm2 = mm(fb);
    let union = na + ob;
    d.iou = if union == 0 {
        1.0
    } else {
        (na - oa) as f32 / union as f32
    };
    d.edge_px = if edge == 0 {
        0.0
    } else {
        (oa + ob) as f32 / edge as f32
    };
    if x1 > 0 {
        d.far_bbox = Some([x0 + win[0], y0 + win[1], x1 + win[0], y1 + win[1]]);
    }
    d
}

fn find_bands(layers: &[LayerDiff], layer_h: f32) -> Vec<Band> {
    let hit = |l: &LayerDiff| l.ours_far_mm2 + l.theirs_far_mm2 >= BAND_MIN_MM2;
    let mut bands: Vec<Band> = Vec::new();
    for l in layers.iter().filter(|l| hit(l)) {
        let total = l.ours_far_mm2 + l.theirs_far_mm2;
        match bands.last_mut() {
            Some(b) if l.index <= b.last + BAND_GAP => {
                b.last = l.index;
                let peak = &layers[b.peak];
                if total > peak.ours_far_mm2 + peak.theirs_far_mm2 {
                    b.peak = l.index;
                }
            }
            _ => bands.push(Band {
                first: l.index,
                last: l.index,
                peak: l.index,
                ours_far_mm3: 0.0,
                theirs_far_mm3: 0.0,
                ours_far_peak_mm2: 0.0,
                theirs_far_peak_mm2: 0.0,
                kind: BandKind::Shape,
            }),
        }
    }
    for b in &mut bands {
        for l in &layers[b.first..=b.last] {
            b.ours_far_mm3 += l.ours_far_mm2 * layer_h;
            b.theirs_far_mm3 += l.theirs_far_mm2 * layer_h;
            b.ours_far_peak_mm2 = b.ours_far_peak_mm2.max(l.ours_far_mm2);
            b.theirs_far_peak_mm2 = b.theirs_far_peak_mm2.max(l.theirs_far_mm2);
        }
    }
    bands.sort_by(|x, y| {
        (y.ours_far_mm3 + y.theirs_far_mm3).total_cmp(&(x.ours_far_mm3 + x.theirs_far_mm3))
    });
    bands
}

/// Far difference (mm²) between our layer `i` and the reference's layer `j`.
fn far_between(
    a: &GooFile<'_>,
    b: &GooFile<'_>,
    i: usize,
    j: usize,
    map: &Map,
    px_area: f32,
) -> Option<f32> {
    let x = a.layer_bitmap(i).ok()?;
    let y = b.layer_bitmap(j).ok()?;
    let d = diff_layer(i, &x, &y, map, px_area);
    Some(d.ours_far_mm2 + d.theirs_far_mm2)
}

/// A short band whose difference vanishes when one file is read one layer later is a flat face
/// landing on a layer boundary, not a different shape.
fn classify_offsets(bands: &mut [Band], a: &GooFile<'_>, b: &GooFile<'_>, map: &Map, px_area: f32) {
    let n = a.layers.len().min(b.layers.len());
    for band in bands
        .iter_mut()
        .filter(|b| b.last - b.first < 2)
        .take(MAX_OFFSET_TESTS)
    {
        let l = band.peak;
        let Some(here) = far_between(a, b, l, l, map, px_area) else {
            continue;
        };
        let gone = |v: Option<f32>| v.is_some_and(|v| v < here * 0.1);
        // Ours at L matches theirs at L+1, or ours at L-1 matches theirs at L: we are early.
        let early = (l + 1 < n && gone(far_between(a, b, l, l + 1, map, px_area)))
            || (l > 0 && gone(far_between(a, b, l - 1, l, map, px_area)));
        let late = !early
            && ((l > 0 && gone(far_between(a, b, l, l - 1, map, px_area)))
                || (l + 1 < n && gone(far_between(a, b, l + 1, l, map, px_area))));
        if early || late {
            band.kind = BandKind::OneLayer { ours_early: early };
        }
    }
}

fn record_diffs(a: &GooFile<'_>, b: &GooFile<'_>, n: usize) -> Vec<RecordDiff> {
    let mut out: Vec<RecordDiff> = [
        "Z height",
        "exposure",
        "waits",
        "LED power",
        "lift and retract",
    ]
    .into_iter()
    .map(|what| RecordDiff {
        what,
        layers: Vec::new(),
        worst_rel: 0.0,
    })
    .collect();
    for i in 0..n {
        let (x, y) = (&a.layers[i], &b.layers[i]);
        if (x.z_mm - y.z_mm).abs() > 1e-4 {
            out[0].layers.push(i);
        }
        if (x.exposure_s - y.exposure_s).abs() > 1e-3 {
            out[1].layers.push(i);
            let rel = (x.exposure_s - y.exposure_s).abs() / y.exposure_s.abs().max(1e-3);
            out[1].worst_rel = out[1].worst_rel.max(rel);
        }
        if x.waits_s
            .iter()
            .zip(&y.waits_s)
            .any(|(p, q)| (p - q).abs() > 1e-3)
        {
            out[2].layers.push(i);
        }
        if x.pwm != y.pwm {
            out[3].layers.push(i);
        }
        let motion = [
            x.lift_distance_mm,
            x.lift_speed,
            x.retract_distance_mm,
            x.retract_speed,
        ];
        let other = [
            y.lift_distance_mm,
            y.lift_speed,
            y.retract_distance_mm,
            y.retract_speed,
        ];
        if motion.iter().zip(&other).any(|(p, q)| (p - q).abs() > 1e-3) {
            out[4].layers.push(i);
        }
    }
    out
}

// ---------------------------------------------------------------- pictures

fn window_mm(win: [usize; 4], pitch: (f32, f32)) -> [f32; 4] {
    [
        win[0] as f32 * pitch.0,
        win[1] as f32 * pitch.1,
        win[2] as f32 * pitch.0,
        win[3] as f32 * pitch.1,
    ]
}

fn band_snapshots(cmp: &Comparison, a: &GooFile<'_>, b: &GooFile<'_>, map: &Map) -> Vec<Snapshot> {
    let mut out = Vec::new();
    for (bi, band) in cmp.bands.iter().enumerate().take(MAX_PICTURED_BANDS) {
        let l = band.peak;
        let (Ok(x), Ok(y)) = (a.layer_bitmap(l), b.layer_bitmap(l)) else {
            continue;
        };
        let Some(overview) = lit_window(&x, &y, map) else {
            continue;
        };
        // Close-up: the far differences, with 1 mm around them.
        let zoom = cmp.layers[l].far_bbox.map(|f| {
            let (px, py) = (
                (1.0 / cmp.pixel_mm.0) as usize,
                (1.0 / cmp.pixel_mm.1) as usize,
            );
            [
                f[0].saturating_sub(px),
                f[1].saturating_sub(py),
                (f[2] + px).min(map.w),
                (f[3] + py).min(map.h),
            ]
        });
        // Not worth a close-up when it would show nearly the whole overview again.
        let zoom = zoom.filter(|z| {
            (z[2] - z[0]) * (z[3] - z[1]) * 3
                < (overview[2] - overview[0]) * (overview[3] - overview[1])
        });
        out.push(Snapshot {
            layer: l,
            z_mm: a.layers[l].z_mm,
            band: Some(bi),
            islands: Vec::new(),
            overview_png: render(&x, &y, map, overview, cmp.pixel_mm, (1100, 700), &[]),
            zoom_png: zoom.map(|z| render(&x, &y, map, z, cmp.pixel_mm, (1100, 700), &[])),
            zoom_mm: zoom.map(|z| window_mm(z, cmp.pixel_mm)),
        });
    }
    out
}

/// Picture colours, chosen for the dark picture background and validated for colour-blind
/// separation: blue = only the reference, orange = only ours, light grey = both.
const BG: [u8; 3] = [0x14, 0x14, 0x14];
const BOTH: [u8; 3] = [0xd4, 0xd4, 0xd4];
const OURS_ONLY: [u8; 3] = [0xe7, 0x66, 0x24];
const THEIRS_ONLY: [u8; 3] = [0x33, 0x8c, 0xed];
const RING: [u8; 3] = [0xfb, 0xb3, 0x15];

/// Draw window `win` (our panel's pixels) at the panel's true aspect, fitting `max` pixels, as PNG.
/// Shrinking keeps the most important class under each output pixel (a difference beats shared
/// material beats background), so a one-pixel sliver never disappears from the picture.
fn render(
    a: &LayerBitmap,
    b: &LayerBitmap,
    map: &Map,
    win: [usize; 4],
    pitch: (f32, f32),
    max: (usize, usize),
    rings: &[(u8, f32, f32)],
) -> Vec<u8> {
    let (cw, ch) = (
        win[2].saturating_sub(win[0]).max(1),
        win[3].saturating_sub(win[1]).max(1),
    );
    let (wmm, hmm) = (cw as f32 * pitch.0, ch as f32 * pitch.1);
    // mm per output pixel; never more than 4 output pixels per panel pixel.
    let s = (wmm / max.0 as f32)
        .max(hmm / max.1 as f32)
        .max(pitch.0.min(pitch.1) / 4.0);
    let ow = ((wmm / s).ceil() as usize).max(1);
    let oh = ((hmm / s).ceil() as usize).max(1);
    let mut img = vec![0u8; ow * oh * 3];
    let w = map.w;
    for oy in 0..oh {
        let sy0 = win[1] + ((oy as f32 * s) / pitch.1) as usize;
        let sy1 = (win[1] + (((oy + 1) as f32 * s) / pitch.1).ceil() as usize)
            .clamp(sy0 + 1, win[3].max(sy0 + 1));
        for ox in 0..ow {
            let sx0 = win[0] + ((ox as f32 * s) / pitch.0) as usize;
            let sx1 = (win[0] + (((ox + 1) as f32 * s) / pitch.0).ceil() as usize)
                .clamp(sx0 + 1, win[2].max(sx0 + 1));
            let mut rank = 0u8;
            let mut col = BG;
            'px: for y in sy0..sy1.min(map.h) {
                for x in sx0..sx1.min(w) {
                    let pa = a.pixels[y * w + x] >= 128;
                    let pb = map.theirs_index(x, y).is_some_and(|i| b.pixels[i] >= 128);
                    let (r, c) = match (pa, pb) {
                        (true, false) => (3, OURS_ONLY),
                        (false, true) => (3, THEIRS_ONLY),
                        (true, true) => (1, BOTH),
                        _ => (0, BG),
                    };
                    if r > rank {
                        rank = r;
                        col = c;
                        if r == 3 {
                            break 'px;
                        }
                    }
                }
            }
            img[(oy * ow + ox) * 3..][..3].copy_from_slice(&col);
        }
    }
    for &(_, rx, ry) in rings {
        let cx = (rx - win[0] as f32) * pitch.0 / s;
        let cy = (ry - win[1] as f32) * pitch.1 / s;
        let r = 14.0f32;
        for oy in (cy - r - 2.0).max(0.0) as usize..((cy + r + 2.0).max(0.0) as usize).min(oh) {
            for ox in (cx - r - 2.0).max(0.0) as usize..((cx + r + 2.0).max(0.0) as usize).min(ow) {
                let d = ((ox as f32 - cx).powi(2) + (oy as f32 - cy).powi(2)).sqrt();
                if (d - r).abs() <= 1.5 {
                    img[(oy * ow + ox) * 3..][..3].copy_from_slice(&RING);
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, ow as u32, oh as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    // Writing into a Vec cannot fail.
    let mut wr = enc.write_header().expect("png header");
    wr.write_image_data(&img).expect("png data");
    wr.finish().expect("png end");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_formats::{FormatWriter, PrintArtifactMeta};
    use oni_slice::SlicedLayer;

    /// An L shape (chiral) somewhere on a small panel, optionally mirrored in X and shifted.
    fn shape(w: u32, h: u32, mirror: bool, shift: i64, extra: bool) -> LayerBitmap {
        let mut b = LayerBitmap::new(w, h);
        let mut put = |x: i64, y: usize| {
            let x = if mirror { w as i64 - 1 - x } else { x } + shift;
            if x >= 0 && (x as u32) < w {
                b.pixels[y * w as usize + x as usize] = 255;
            }
        };
        for y in 10..40 {
            for x in 20..26 {
                put(x, y);
            }
        }
        for y in 34..40 {
            for x in 26..44 {
                put(x, y);
            }
        }
        if extra {
            // A 4 × 4 lump well away from the L.
            for y in 15..19 {
                for x in 50..54 {
                    put(x, y);
                }
            }
        }
        b
    }

    fn goo(layers: Vec<LayerBitmap>) -> Vec<u8> {
        let (w, h) = (layers[0].width, layers[0].height);
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let printer = reg.printer("elegoo/saturn-4-ultra").unwrap().clone();
        let settings = reg
            .resin("sunlu/abs-like-black-saturn4ultra-35")
            .unwrap()
            .base;
        let meta = PrintArtifactMeta {
            resolution: oni_types::Resolution::new(w, h),
            pixel_size_um: printer.pixel_size(),
            printer,
            settings,
            layer_height_um: settings.layer_height_um,
            layer_count: layers.len() as u32,
            volume_mm3: 0.0,
            weight_g: 0.0,
            cost: 0.0,
            previews: Vec::new(),
        };
        let mut out = Vec::new();
        let mut wr = oni_formats::goo::GooWriter::new();
        wr.begin(&meta, &mut out).unwrap();
        for (i, bitmap) in layers.into_iter().enumerate() {
            wr.write_layer(
                &SlicedLayer {
                    index: i as u32,
                    z_um: (i as u32 + 1) * settings_um(),
                    bitmap,
                },
                &mut out,
            )
            .unwrap();
        }
        wr.finish(&mut out).unwrap();
        out
    }

    fn settings_um() -> u32 {
        35
    }

    #[test]
    fn a_mirrored_shifted_copy_is_found_and_matches() {
        let (w, h) = (80, 60);
        let ours = goo((0..6).map(|_| shape(w, h, false, 0, false)).collect());
        let theirs = goo((0..6).map(|_| shape(w, h, true, 2, false)).collect());
        let c = compare_goo(&ours, &theirs).unwrap();
        assert_eq!(c.alignment.flip, Flip::X);
        assert!(c.alignment.flip.mirrors());
        assert!(c.alignment.iou > 0.999, "{:?}", c.alignment);
        assert!(c.alignment.decisive());
        assert!(c.bands.is_empty());
        assert_eq!(c.matching_layers(), 6);
        assert!(c.overall_iou() > 0.999);
    }

    #[test]
    fn an_extra_lump_is_a_band_on_the_right_side() {
        let (w, h) = (80, 60);
        let ours = goo((0..8).map(|_| shape(w, h, false, 0, false)).collect());
        let theirs = goo((0..8)
            .map(|i| shape(w, h, false, 0, (3..6).contains(&i)))
            .collect());
        let c = compare_goo(&ours, &theirs).unwrap();
        assert_eq!(c.alignment.flip, Flip::None);
        assert_eq!(c.bands.len(), 1, "{:?}", c.bands);
        let b = &c.bands[0];
        assert_eq!((b.first, b.last), (3, 5));
        assert_eq!(b.kind, BandKind::Shape);
        assert!(b.theirs_far_mm3 > 0.0 && b.ours_far_mm3 == 0.0);
        assert_eq!(c.snapshots.len(), 1);
        assert!(c.snapshots[0].overview_png.starts_with(b"\x89PNG"));
    }

    #[test]
    fn a_face_one_layer_early_is_called_an_offset() {
        let (w, h) = (80, 60);
        // The lump starts at layer 4 in ours and layer 5 in the reference.
        let ours = goo((0..8).map(|i| shape(w, h, false, 0, i >= 4)).collect());
        let theirs = goo((0..8).map(|i| shape(w, h, false, 0, i >= 5)).collect());
        let c = compare_goo(&ours, &theirs).unwrap();
        assert_eq!(c.bands.len(), 1, "{:?}", c.bands);
        assert_eq!(c.bands[0].kind, BandKind::OneLayer { ours_early: true });
    }
}
