// SPDX-License-Identifier: AGPL-3.0-or-later
//! A self-contained HTML page for one [`crate::compare`] run: verdicts, score with its working,
//! where the files differ (chart + pictures), settings and islands side by side.
//!
//! One file, no external assets: pictures are embedded as data URIs, styles and the chart's hover
//! script are inline, so the page can be kept next to the `.goo` files and opened offline. Every
//! string that comes from a file (names, software fields) is escaped.

use crate::compare::{Band, BandKind, Comparison, Score, Snapshot, FAR_PX};
use crate::inspect::{GooHeader, InspectReport};
use std::fmt::Write;

/// Everything the page shows.
pub struct ReportInput<'a> {
    pub ours_name: &'a str,
    pub theirs_name: &'a str,
    pub ours: &'a InspectReport,
    pub theirs: &'a InspectReport,
    pub cmp: &'a Comparison,
    pub score: &'a Score,
}

pub fn html(r: &ReportInput<'_>) -> String {
    let mut s = String::with_capacity(1 << 20);
    let (ha, hb) = (&r.ours.header, &r.theirs.header);
    let ours_sw = esc(&format!("{} {}", ha.software, ha.software_version));
    let theirs_sw = esc(&format!("{} {}", hb.software, hb.software_version));
    let _ = write!(
        s,
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Slice comparison: {ours}</title>
<style>{CSS}</style>
</head>
<body>
<main class="report">
<header class="masthead">
  <p class="eyebrow">OniSlicer slice comparison</p>
  <h1>{ours}</h1>
  <p class="lede">Compared with <strong>{theirs}</strong>.</p>
  <dl class="pair">
    <div><dt><span class="key key-ours"></span>Ours</dt><dd>{ours_sw}</dd></div>
    <div><dt><span class="key key-theirs"></span>Reference</dt><dd>{theirs_sw}</dd></div>
  </dl>
</header>
"#,
        ours = esc(r.ours_name),
        theirs = esc(r.theirs_name),
    );
    verdicts(&mut s, r);
    differences(&mut s, r);
    score_table(&mut s, r.score);
    settings_table(&mut s, r);
    records_table(&mut s, r.cmp);
    islands_table(&mut s, r);
    layer_table(&mut s, r);
    method(&mut s, r.cmp);
    s.push_str("</main>\n");
    chart_script(&mut s, r);
    s.push_str("</body>\n</html>\n");
    s
}

// ---------------------------------------------------------------- sections

fn verdicts(s: &mut String, r: &ReportInput<'_>) {
    let c = r.cmp;
    let a = &c.alignment;
    s.push_str("<section class=\"verdicts\" aria-label=\"Verdicts\">\n");
    // Score.
    match &r.score.not_comparable {
        Some(why) => {
            let _ = writeln!(
                s,
                "<article class=\"card\"><h2>Score</h2><p class=\"hero\">n/a</p><p>{}</p></article>",
                esc(why)
            );
        }
        None => {
            let _ = writeln!(
                s,
                "<article class=\"card card-score\"><h2>Print reliability</h2>\
                 <p class=\"hero\">{:.1}<span class=\"hero-unit\"> / 10</span></p>\
                 <p>How likely ours is to print as well as the reference, judged from the files alone. \
                 <a href=\"#score\">How this is scored</a></p></article>",
                r.score.value
            );
        }
    }
    // Handedness.
    let (status, icon, title, body) = if !a.decisive() {
        (
            "warning",
            "?",
            "Handedness: can't tell",
            format!(
                "The model is too symmetric to tell a mirror image from a turn: the best flip ({}) overlaps {:.1} %, the next best {:.1} %.",
                a.flip.label(),
                a.iou * 100.0,
                a.runner_up_iou * 100.0
            ),
        )
    } else if a.flip.mirrors() {
        (
            "critical",
            "!",
            "Mirror images",
            format!(
                "The reference's pixels line up with ours only when {} ({:.2} % overlap, next best {:.1} %). \
                 Both files are read the same way by the printer, so one of them prints the model mirrored. \
                 A print with lettering shows which one.",
                a.flip.label(),
                a.iou * 100.0,
                a.runner_up_iou * 100.0
            ),
        )
    } else {
        (
            "good",
            "✓",
            "Same handedness",
            format!(
                "The files line up {} ({:.2} % overlap): neither prints a mirror image of the other.",
                if a.flip == crate::compare::Flip::None {
                    "as they are".to_string()
                } else {
                    a.flip.label().to_string()
                },
                a.iou * 100.0
            ),
        )
    };
    let _ = writeln!(
        s,
        "<article class=\"card\"><h2>Orientation</h2>\
         <p class=\"status status-{status}\"><span class=\"status-icon\" aria-hidden=\"true\">{icon}</span>{title}</p>\
         <p>{body}</p></article>"
    );
    // Shape.
    let n = c.layers.len();
    let _ = writeln!(
        s,
        "<article class=\"card\"><h2>Cured shape</h2>\
         <p class=\"hero\">{}<span class=\"hero-unit\"> of {n} layers</span></p>\
         <p>match to within {FAR_PX} px. Overall overlap {:.2} %, outlines {:.2} px apart on average.</p></article>",
        c.matching_layers(),
        c.overall_iou() * 100.0,
        c.mean_edge_px()
    );
    // Placement.
    let (ox, oy) = (
        a.dx as f32 * c.pixel_mm.0 * 1000.0,
        a.dy as f32 * c.pixel_mm.1 * 1000.0,
    );
    let _ = writeln!(
        s,
        "<article class=\"card\"><h2>Placement</h2>\
         <p class=\"hero\">{:.0}<span class=\"hero-unit\"> µm</span></p>\
         <p>apart once lined up ({} px in X = {ox:.0} µm, {} px in Y = {oy:.0} µm). \
         Resin: ours {:.2} ml, reference {:.2} ml.</p></article>",
        (ox * ox + oy * oy).sqrt(),
        a.dx,
        a.dy,
        c.volume_mm3(true) / 1000.0,
        c.volume_mm3(false) / 1000.0,
    );
    s.push_str("</section>\n");
}

fn differences(s: &mut String, r: &ReportInput<'_>) {
    let c = r.cmp;
    s.push_str("<section class=\"panel\" id=\"differences\">\n<h2>Where they differ</h2>\n");
    let peak = c
        .layers
        .iter()
        .map(|l| l.ours_far_mm2.max(l.theirs_far_mm2))
        .fold(0f32, f32::max);
    if peak == 0.0 {
        let _ = writeln!(
            s,
            "<p>No layer differs by more than {FAR_PX} px anywhere. The files cure the same shapes.</p>\n</section>"
        );
        return;
    }
    let _ = writeln!(
        s,
        "<p class=\"note\">Area per layer that one file cures and the other leaves empty, more than {FAR_PX} px \
         (about {:.0} µm) from anything the other cures. Hover or use the arrow keys for values; the same numbers \
         are in the per-layer table below.</p>",
        FAR_PX as f32 * c.pixel_mm.0.max(c.pixel_mm.1) * 1000.0
    );
    s.push_str(
        "<ul class=\"legend\"><li><span class=\"line-key line-ours\"></span>Only ours</li>\
         <li><span class=\"line-key line-theirs\"></span>Only the reference</li></ul>\n\
         <figure class=\"chart\" id=\"chart\"></figure>\n",
    );
    if c.bands.is_empty() {
        s.push_str("</section>\n");
        return;
    }
    s.push_str(
        "<ul class=\"legend legend-pictures\" aria-label=\"Picture colours\">\
         <li><span class=\"swatch sw-both\"></span>Both cure</li>\
         <li><span class=\"swatch sw-ours\"></span>Only ours</li>\
         <li><span class=\"swatch sw-theirs\"></span>Only the reference</li>\
         <li><span class=\"swatch sw-ring\"></span>Island (ringed)</li></ul>\n\
         <p class=\"note\">Pictures show the LCD as our file lights it, the reference laid over it.</p>\n",
    );
    for (bi, band) in c.bands.iter().enumerate() {
        let snap = c.snapshots.iter().find(|p| p.band == Some(bi));
        if snap.is_none() && bi >= 6 {
            continue;
        }
        band_card(s, c, band, snap);
    }
    let rest: Vec<&Band> = c
        .bands
        .iter()
        .enumerate()
        .filter(|(bi, _)| *bi >= 6 && !c.snapshots.iter().any(|p| p.band == Some(*bi)))
        .map(|(_, b)| b)
        .collect();
    if !rest.is_empty() {
        s.push_str("<details><summary>Smaller differences</summary><div class=\"scroll\"><table><thead><tr><th>Layers</th><th>Height</th><th class=\"num\">Only ours, mm³</th><th class=\"num\">Only reference, mm³</th><th>What</th></tr></thead><tbody>\n");
        for b in rest {
            let _ = writeln!(
                s,
                "<tr><td>{}</td><td>{}</td><td class=\"num\">{:.3}</td><td class=\"num\">{:.3}</td><td>{}</td></tr>",
                layer_span(b),
                z_span(c, b),
                b.ours_far_mm3,
                b.theirs_far_mm3,
                kind_short(b.kind)
            );
        }
        s.push_str("</tbody></table></div></details>\n");
    }
    s.push_str("</section>\n");
}

fn layer_span(b: &Band) -> String {
    if b.first == b.last {
        format!("Layer {}", b.first)
    } else {
        format!("Layers {}–{}", b.first, b.last)
    }
}

fn z_span(c: &Comparison, b: &Band) -> String {
    let h = c.layer_height_mm;
    if b.first == b.last {
        format!("z {:.2} mm", (b.first + 1) as f32 * h)
    } else {
        format!(
            "z {:.2}–{:.2} mm",
            (b.first + 1) as f32 * h,
            (b.last + 1) as f32 * h
        )
    }
}

fn kind_short(k: BandKind) -> &'static str {
    match k {
        BandKind::Shape => "different shape",
        BandKind::OneLayer { ours_early: true } => "same shape, one layer earlier in ours",
        BandKind::OneLayer { ours_early: false } => "same shape, one layer later in ours",
    }
}

fn band_card(s: &mut String, c: &Comparison, b: &Band, snap: Option<&Snapshot>) {
    let um = c.layer_height_mm * 1000.0;
    let what = match b.kind {
        BandKind::OneLayer { ours_early } => format!(
            "The same shape, one layer apart: a flat face that lands exactly on a layer boundary, so the shape starts \
             or ends one layer ({um:.0} µm) {} in ours than in the reference. Harmless.",
            if ours_early { "earlier" } else { "later" }
        ),
        BandKind::Shape => {
            let mut parts = Vec::new();
            if b.theirs_far_peak_mm2 > 0.0 {
                parts.push(format!(
                    "the reference cures up to <strong>{:.2} mm²</strong> per layer that ours leaves empty",
                    b.theirs_far_peak_mm2
                ));
            }
            if b.ours_far_peak_mm2 > 0.0 {
                parts.push(format!(
                    "ours cures up to <strong>{:.2} mm²</strong> per layer that the reference leaves empty",
                    b.ours_far_peak_mm2
                ));
            }
            let mut t = parts.join(", and ");
            if let Some(f) = t.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            let mut totals = Vec::new();
            if b.ours_far_mm3 > 0.0 {
                totals.push(format!("{:.2} mm³ only in ours", b.ours_far_mm3));
            }
            if b.theirs_far_mm3 > 0.0 {
                totals.push(format!("{:.2} mm³ only in the reference", b.theirs_far_mm3));
            }
            format!("{t}. In total {}.", totals.join(", "))
        }
    };
    let _ = writeln!(
        s,
        "<article class=\"band\"><h3>{} <span class=\"muted\">· {}</span></h3><p>{what}</p>",
        layer_span(b),
        z_span(c, b)
    );
    if let Some(p) = snap {
        pictures(s, p);
    }
    s.push_str("</article>\n");
}

fn pictures(s: &mut String, p: &Snapshot) {
    s.push_str("<div class=\"pictures\">\n");
    let _ = writeln!(
        s,
        "<figure><img src=\"data:image/png;base64,{}\" alt=\"Layer {} of both files laid over each other, whole plate\">\
         <figcaption>Layer {} (z {:.2} mm), whole model</figcaption></figure>",
        base64(&p.overview_png),
        p.layer,
        p.layer,
        p.z_mm
    );
    if let (Some(z), Some(mm)) = (&p.zoom_png, p.zoom_mm) {
        let _ = writeln!(
            s,
            "<figure><img src=\"data:image/png;base64,{}\" alt=\"Close-up of layer {}\">\
             <figcaption>Close-up, {:.1} × {:.1} mm</figcaption></figure>",
            base64(z),
            p.layer,
            mm[2] - mm[0],
            mm[3] - mm[1]
        );
    }
    s.push_str("</div>\n");
}

fn score_table(s: &mut String, score: &Score) {
    if score.not_comparable.is_some() {
        return;
    }
    s.push_str(
        "<section class=\"panel\" id=\"score\">\n<h2>How the score is worked out</h2>\n\
         <p class=\"note\">It starts at 10, and each check that finds ours riskier than the reference takes off a \
         fixed amount. Orientation is not scored: a mirrored print still prints.</p>\n\
         <div class=\"scroll\"><table><thead><tr><th>Check</th><th class=\"num\">Deducted</th><th>Finding</th></tr></thead><tbody>\n",
    );
    for i in &score.items {
        let _ = writeln!(
            s,
            "<tr><td>{}</td><td class=\"num\">{}</td><td>{}</td></tr>",
            i.check,
            if i.deduction == 0.0 {
                "0".to_string()
            } else {
                format!("−{:.2}", i.deduction)
            },
            esc(&i.detail)
        );
    }
    let _ = writeln!(
        s,
        "</tbody><tfoot><tr><th>Score</th><td class=\"num\"><strong>{:.1}</strong></td><td></td></tr></tfoot></table></div>\n</section>",
        score.value
    );
}

fn mirror(h: &GooHeader) -> &'static str {
    match (h.mirror_x, h.mirror_y) {
        (false, false) => "none",
        (true, false) => "X",
        (false, true) => "Y",
        (true, true) => "X and Y",
    }
}

fn num(v: f32) -> String {
    let t = format!("{v:.3}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn waits(w: [f32; 3]) -> String {
    format!("{} / {} / {} s", num(w[0]), num(w[1]), num(w[2]))
}

fn hms(secs: u32) -> String {
    format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
}

fn settings_table(s: &mut String, r: &ReportInput<'_>) {
    let (a, b) = (&r.ours.header, &r.theirs.header);
    let grey = |n: u64| if n == 0 { ", no grey pixels" } else { "" };
    let ga: u64 = r.cmp.layers.iter().map(|l| l.ours_grey_px).sum();
    let gb: u64 = r.cmp.layers.iter().map(|l| l.theirs_grey_px).sum();
    let rows: Vec<(&str, String, String)> = vec![
        ("Printer", a.printer_name.clone(), b.printer_name.clone()),
        (
            "Panel",
            format!("{} × {}", a.resolution.x, a.resolution.y),
            format!("{} × {}", b.resolution.x, b.resolution.y),
        ),
        ("Mirror flag", mirror(a).into(), mirror(b).into()),
        (
            "Layer height",
            format!("{} µm", num(a.layer_height_mm * 1000.0)),
            format!("{} µm", num(b.layer_height_mm * 1000.0)),
        ),
        (
            "Layers",
            a.layer_count.to_string(),
            b.layer_count.to_string(),
        ),
        (
            "Bottom layers",
            a.bottom_layers.to_string(),
            b.bottom_layers.to_string(),
        ),
        (
            "Transition layers",
            a.transition_layers.to_string(),
            b.transition_layers.to_string(),
        ),
        (
            "Bottom exposure",
            format!("{} s", num(a.bottom_exposure_s)),
            format!("{} s", num(b.bottom_exposure_s)),
        ),
        (
            "Normal exposure",
            format!("{} s", num(a.exposure_s)),
            format!("{} s", num(b.exposure_s)),
        ),
        (
            "Bottom waits",
            waits(a.bottom_waits_s),
            waits(b.bottom_waits_s),
        ),
        ("Normal waits", waits(a.waits_s), waits(b.waits_s)),
        (
            "Lift",
            format!("{} mm at {}", num(a.lift[0]), num(a.lift[1])),
            format!("{} mm at {}", num(b.lift[0]), num(b.lift[1])),
        ),
        (
            "Anti-aliasing",
            format!("×{}{}", a.anti_aliasing, grey(ga)),
            format!("×{}{}", b.anti_aliasing, grey(gb)),
        ),
        (
            "Print time (header)",
            hms(a.printing_time_s),
            hms(b.printing_time_s),
        ),
        (
            "Resin cured",
            format!("{:.2} ml", r.ours.cured_volume_mm3 / 1000.0),
            format!("{:.2} ml", r.theirs.cured_volume_mm3 / 1000.0),
        ),
    ];
    s.push_str(
        "<section class=\"panel\" id=\"settings\">\n<h2>Settings</h2>\n\
         <p class=\"note\">Waits are before lift / after lift / before cure. Rows that differ are marked.</p>\n\
         <div class=\"scroll\"><table><thead><tr><th>Setting</th><th>Ours</th><th>Reference</th></tr></thead><tbody>\n",
    );
    for (label, x, y) in rows {
        let differ = x != y;
        let _ = writeln!(
            s,
            "<tr{}><td>{}{label}</td><td>{}</td><td>{}</td></tr>",
            if differ { " class=\"differs\"" } else { "" },
            if differ {
                "<span class=\"mark\" title=\"differs\">≠</span> "
            } else {
                ""
            },
            esc(&x),
            esc(&y)
        );
    }
    s.push_str("</tbody></table></div>\n</section>\n");
}

fn records_table(s: &mut String, c: &Comparison) {
    s.push_str(
        "<section class=\"panel\" id=\"instructions\">\n<h2>What the printer is told, layer by layer</h2>\n\
         <div class=\"scroll\"><table><thead><tr><th>Instruction</th><th>Result</th></tr></thead><tbody>\n",
    );
    let n = c.layers.len();
    for r in &c.records {
        let result = if r.layers.is_empty() {
            format!("identical on all {n} layers")
        } else {
            let first: Vec<String> = r.layers.iter().take(8).map(|l| l.to_string()).collect();
            format!(
                "differs on {} layers (first: {}{})",
                r.layers.len(),
                first.join(", "),
                if r.layers.len() > 8 { ", …" } else { "" }
            )
        };
        let result = if r.what == "lift and retract" && !r.layers.is_empty() {
            format!("{result}; tilt printers ignore these")
        } else {
            result
        };
        let _ = writeln!(
            s,
            "<tr{}><td>{}</td><td>{result}</td></tr>",
            if r.layers.is_empty() {
                ""
            } else {
                " class=\"differs\""
            },
            capital(r.what)
        );
    }
    s.push_str("</tbody></table></div>\n</section>\n");
}

fn capital(t: &str) -> String {
    let mut c = t.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn islands_table(s: &mut String, r: &ReportInput<'_>) {
    s.push_str(
        "<section class=\"panel\" id=\"islands\">\n<h2>Islands</h2>\n\
         <p class=\"note\">Material with nothing beneath it on the layer before, found by the same scanner for both \
         files. Specks are islands under the scanner's size threshold; they are counted, not listed.</p>\n",
    );
    for (who, rep) in [("Ours", r.ours), ("Reference", r.theirs)] {
        match &rep.islands {
            None => {
                let _ = writeln!(s, "<h3>{who}</h3><p>Not scanned.</p>");
            }
            Some(scan) if scan.islands.is_empty() => {
                let _ = writeln!(
                    s,
                    "<h3>{who}</h3><p>No islands ({} specks).</p>",
                    scan.specks
                );
            }
            Some(scan) => {
                let _ = writeln!(
                    s,
                    "<h3>{who}: {} islands, {} specks</h3><div class=\"scroll\"><table><thead><tr><th class=\"num\">Layer</th>\
                     <th class=\"num\">z, mm</th><th class=\"num\">x, mm</th><th class=\"num\">y, mm</th><th class=\"num\">Area, mm²</th></tr></thead><tbody>",
                    scan.islands.len(),
                    scan.specks
                );
                for i in &scan.islands {
                    let _ = writeln!(
                        s,
                        "<tr><td class=\"num\">{}</td><td class=\"num\">{:.2}</td><td class=\"num\">{:.1}</td><td class=\"num\">{:.1}</td><td class=\"num\">{:.3}</td></tr>",
                        i.layer,
                        i.z_um as f32 / 1000.0,
                        i.pos_mm.x,
                        i.pos_mm.y,
                        i.area_mm2
                    );
                }
                s.push_str("</tbody></table></div>\n");
            }
        }
    }
    for p in r.cmp.snapshots.iter().filter(|p| p.band.is_none()) {
        let count = |file: u8| p.islands.iter().filter(|i| i.0 == file).count();
        let mut who = Vec::new();
        for (file, name) in [(0u8, "ours"), (1, "the reference")] {
            match count(file) {
                0 => {}
                1 => who.push(format!("1 island in {name}")),
                k => who.push(format!("{k} islands in {name}")),
            }
        }
        let _ = writeln!(
            s,
            "<h3>Layer {} <span class=\"muted\">· {} ringed</span></h3>",
            p.layer,
            who.join(", ")
        );
        pictures(s, p);
    }
    s.push_str("</section>\n");
}

fn layer_table(s: &mut String, r: &ReportInput<'_>) {
    let c = r.cmp;
    s.push_str(
        "<section class=\"panel\" id=\"layers\">\n<details><summary>Every layer</summary>\n\
         <div class=\"scroll scroll-tall\"><table><thead><tr><th class=\"num\">Layer</th><th class=\"num\">z, mm</th>\
         <th class=\"num\">Ours, mm²</th><th class=\"num\">Reference, mm²</th><th class=\"num\">Only ours (far), mm²</th>\
         <th class=\"num\">Only reference (far), mm²</th><th class=\"num\">Overlap</th><th class=\"num\">Edge, px</th></tr></thead><tbody>\n",
    );
    for l in &c.layers {
        if !l.decoded {
            let _ = writeln!(
                s,
                "<tr class=\"differs\"><td class=\"num\">{}</td><td colspan=\"7\">does not decode in one of the files</td></tr>",
                l.index
            );
            continue;
        }
        let _ = writeln!(
            s,
            "<tr><td class=\"num\">{}</td><td class=\"num\">{:.2}</td><td class=\"num\">{:.2}</td><td class=\"num\">{:.2}</td>\
             <td class=\"num\">{:.3}</td><td class=\"num\">{:.3}</td><td class=\"num\">{:.2} %</td><td class=\"num\">{:.2}</td></tr>",
            l.index,
            (l.index + 1) as f32 * c.layer_height_mm,
            l.ours_mm2,
            l.theirs_mm2,
            l.ours_far_mm2,
            l.theirs_far_mm2,
            l.iou * 100.0,
            l.edge_px
        );
    }
    s.push_str("</tbody></table></div></details>\n</section>\n");
}

fn method(s: &mut String, c: &Comparison) {
    let _ = writeln!(
        s,
        "<footer class=\"method\"><h2>How this was measured</h2><ul>\
         <li>Both files are read, never run. Every layer of both is decoded and compared pixel by pixel; a pixel counts as cured at grey 128 or above.</li>\
         <li>The reference is lined up first: each of the four flips is tried with the shift that best overlaps three probe layers. \
         Here: {}, shifted {} px in X and {} px in Y.</li>\
         <li>A differing pixel within {FAR_PX} px of the other file's material is edge rounding. Farther ones are shape differences, grouped by consecutive layers.</li>\
         <li>A short group that disappears when one file is read a layer later is called a one-layer offset.</li>\
         <li>Pixels are {:.1} × {:.1} µm; pictures keep that aspect.</li></ul>\
         <p class=\"muted\">Made by <code>oni inspect --compare --report</code>.</p></footer>",
        c.alignment.flip.label(),
        c.alignment.dx,
        c.alignment.dy,
        c.pixel_mm.0 * 1000.0,
        c.pixel_mm.1 * 1000.0
    );
}

fn chart_script(s: &mut String, r: &ReportInput<'_>) {
    let c = r.cmp;
    let join = |f: &dyn Fn(&crate::compare::LayerDiff) -> f32| {
        c.layers
            .iter()
            .map(|l| {
                let v = f(l);
                if v == 0.0 {
                    "0".to_string()
                } else {
                    format!("{v:.3}")
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    let _ = writeln!(
        s,
        "<script>\nconst DATA = {{h: {}, a: [{}], b: [{}]}};\n{CHART_JS}</script>",
        c.layer_height_mm,
        join(&|l| l.ours_far_mm2),
        join(&|l| l.theirs_far_mm2),
    );
}

// ---------------------------------------------------------------- helpers

/// HTML-escape text from a file.
pub fn esc(t: &str) -> String {
    let mut o = String::with_capacity(t.len());
    for ch in t.chars() {
        match ch {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

/// Standard base64 with padding.
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        o.push(T[(n >> 18) as usize & 63] as char);
        o.push(T[(n >> 12) as usize & 63] as char);
        o.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        o.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    o
}

const CSS: &str = r#"
@layer reset, tokens, base, components;
@layer reset {
  *, *::before, *::after { box-sizing: border-box; }
  * { margin: 0; }
  img, svg { display: block; max-inline-size: 100%; }
  table { border-collapse: collapse; }
}
@layer tokens {
  :root {
    color-scheme: light dark;
    --surface-0: light-dark(#f4f4f2, #111111);
    --surface-1: light-dark(#ffffff, #191919);
    --text: light-dark(#191919, #efefef);
    --text-2: light-dark(#5c5c5c, #a3a3a3);
    --rule: light-dark(#e2e2e2, #2e2e2e);
    --accent: light-dark(#a35f00, #f2a600);
    --series-ours: light-dark(#f47230, #e76624);
    --series-theirs: light-dark(#257de0, #338ced);
    --good: #0aac23; --warning: #fbb315; --critical: #dc3c3d;
    --space-1: 0.25rem; --space-2: 0.5rem; --space-3: 1rem; --space-4: 1.5rem; --space-5: 2.5rem;
    --radius: 0.5rem;
    --step-0: clamp(0.95rem, 0.9rem + 0.2vw, 1.05rem);
    --step-1: clamp(1.1rem, 1rem + 0.4vw, 1.3rem);
    --step-2: clamp(1.35rem, 1.1rem + 1vw, 1.9rem);
    --step-3: clamp(2rem, 1.5rem + 2vw, 3rem);
  }
}
@layer base {
  body { background: var(--surface-0); color: var(--text); font: var(--step-0)/1.5 system-ui, sans-serif; }
  h1 { font-size: var(--step-2); line-height: 1.2; overflow-wrap: anywhere; }
  h2 { font-size: var(--step-1); line-height: 1.3; }
  h3 { font-size: var(--step-0); }
  a { color: var(--accent); }
  code { font-family: ui-monospace, monospace; }
  table { inline-size: 100%; font-variant-numeric: tabular-nums; }
  th, td { padding: var(--space-1) var(--space-2); border-block-end: 1px solid var(--rule); text-align: start; vertical-align: top; }
  thead th { color: var(--text-2); font-weight: 600; font-size: 0.9em; }
  .num { text-align: end; }
  summary { cursor: pointer; font-weight: 600; }
}
@layer components {
  .report { inline-size: min(100% - 2 * var(--space-3), 82rem); margin-inline: auto; padding-block: var(--space-5); display: grid; gap: var(--space-4); grid-template-columns: minmax(0, 1fr); }
  .masthead { display: grid; gap: var(--space-2); }
  .eyebrow { color: var(--accent); font-weight: 600; letter-spacing: 0.04em; text-transform: uppercase; font-size: 0.8em; }
  .lede { color: var(--text-2); overflow-wrap: anywhere; }
  .pair { display: flex; flex-wrap: wrap; gap: var(--space-2) var(--space-4); }
  .pair div { display: flex; gap: var(--space-2); align-items: baseline; }
  .pair dt { color: var(--text-2); display: flex; align-items: center; gap: var(--space-1); }
  .key { inline-size: 0.8em; block-size: 0.8em; border-radius: 2px; }
  .key-ours { background: var(--series-ours); }
  .key-theirs { background: var(--series-theirs); }
  .verdicts { display: grid; gap: var(--space-3); grid-template-columns: repeat(auto-fit, minmax(min(100%, 16rem), 1fr)); }
  .card, .panel { background: var(--surface-1); border: 1px solid var(--rule); border-radius: var(--radius); padding: var(--space-3) var(--space-4); display: grid; gap: var(--space-2); align-content: start; min-inline-size: 0; }
  .card h2 { font-size: 0.85em; color: var(--text-2); font-weight: 600; text-transform: uppercase; letter-spacing: 0.04em; }
  .hero { font-size: var(--step-3); font-weight: 700; line-height: 1.1; font-variant-numeric: tabular-nums; }
  .hero-unit { font-size: var(--step-0); font-weight: 500; color: var(--text-2); }
  .status { display: flex; align-items: center; gap: var(--space-2); font-size: var(--step-1); font-weight: 700; }
  .status-icon { display: inline-grid; place-items: center; inline-size: 1.6em; block-size: 1.6em; border-radius: 50%; color: #111; font-size: 0.8em; }
  .status-good .status-icon { background: var(--good); }
  .status-warning .status-icon { background: var(--warning); }
  .status-critical .status-icon { background: var(--critical); color: #fff; }
  .note, .muted { color: var(--text-2); }
  .panel { gap: var(--space-3); }
  .legend { list-style: none; padding: 0; display: flex; flex-wrap: wrap; gap: var(--space-2) var(--space-4); color: var(--text-2); font-size: 0.9em; }
  .legend li { display: flex; align-items: center; gap: var(--space-2); }
  .line-key { inline-size: 1.25rem; block-size: 2px; }
  .line-ours { background: var(--series-ours); }
  .line-theirs { background: var(--series-theirs); }
  .swatch { inline-size: 0.9rem; block-size: 0.9rem; border-radius: 2px; border: 1px solid var(--rule); }
  .sw-both { background: #d4d4d4; } .sw-ours { background: #e76624; } .sw-theirs { background: #338ced; }
  .sw-ring { background: transparent; border: 2px solid #fbb315; border-radius: 50%; }
  .chart { position: relative; overflow-x: auto; overflow-y: visible; }
  .chart svg { inline-size: 100%; min-inline-size: 40rem; block-size: auto; overflow: visible; }
  .chart svg:focus-visible { outline: 2px solid var(--accent); outline-offset: 4px; }
  .chart .grid { stroke: var(--rule); stroke-width: 1; }
  .chart .axis { fill: var(--text-2); font-size: 12px; }
  .chart .s-ours { stroke: var(--series-ours); fill: none; stroke-width: 2; stroke-linejoin: round; }
  .chart .s-theirs { stroke: var(--series-theirs); fill: none; stroke-width: 2; stroke-linejoin: round; }
  .chart .label { fill: var(--text); font-size: 12px; }
  .chart .hair { stroke: var(--text-2); stroke-width: 1; }
  .tip { position: absolute; pointer-events: none; background: var(--surface-1); border: 1px solid var(--rule); border-radius: var(--radius); padding: var(--space-2) var(--space-3); font-size: 0.85em; box-shadow: 0 4px 16px rgb(0 0 0 / 0.25); min-inline-size: 13rem; }
  .tip p { display: flex; align-items: center; gap: var(--space-2); }
  .tip strong { font-variant-numeric: tabular-nums; }
  .tip .muted { margin-block-end: var(--space-1); }
  .band { display: grid; gap: var(--space-2); padding-block-start: var(--space-3); border-block-start: 1px solid var(--rule); }
  .pictures { display: grid; gap: var(--space-3); grid-template-columns: repeat(auto-fit, minmax(min(100%, 22rem), 1fr)); align-items: start; }
  .pictures figure { display: grid; gap: var(--space-1); }
  .pictures img { inline-size: 100%; block-size: auto; max-block-size: 30rem; object-fit: contain; border-radius: var(--radius); background: #141414; image-rendering: pixelated; }
  figcaption { color: var(--text-2); font-size: 0.85em; }
  .scroll { overflow-x: auto; }
  .scroll-tall { max-block-size: 70vh; overflow-y: auto; }
  .scroll-tall thead th { position: sticky; inset-block-start: 0; background: var(--surface-1); }
  tr.differs td { background: color-mix(in oklab, var(--accent) 10%, transparent); }
  .mark { color: var(--accent); font-weight: 700; }
  .method { color: var(--text-2); display: grid; gap: var(--space-2); font-size: 0.9em; }
  .method ul { padding-inline-start: 1.2em; display: grid; gap: var(--space-1); }
}
"#;

const CHART_JS: &str = r#"
(() => {
  const fig = document.getElementById('chart');
  if (!fig) return;
  const n = DATA.a.length, W = 1000, H = 260, L = 56, R = 16, T = 12, B = 36;
  const pw = W - L - R, ph = H - T - B;
  const max = Math.max(...DATA.a, ...DATA.b);
  const nice = v => { const p = 10 ** Math.floor(Math.log10(v)); for (const m of [1, 2, 2.5, 5, 10]) if (m * p >= v) return m * p; };
  const top = nice(max), x = i => L + (n < 2 ? 0 : i / (n - 1) * pw), y = v => T + ph - v / top * ph;
  const ns = 'http://www.w3.org/2000/svg';
  const el = (tag, attrs, parent) => { const e = document.createElementNS(ns, tag); for (const k in attrs) e.setAttribute(k, attrs[k]); parent.appendChild(e); return e; };
  const svg = el('svg', {viewBox: `0 0 ${W} ${H}`, role: 'img', tabindex: '0', 'aria-label': 'Differing area per layer, use left and right arrow keys to read values'}, fig);
  for (let k = 0; k <= 4; k++) {
    const v = top * k / 4, yy = y(v);
    el('line', {class: 'grid', x1: L, x2: W - R, y1: yy, y2: yy}, svg);
    el('text', {class: 'axis', x: L - 8, y: yy + 4, 'text-anchor': 'end'}, svg).textContent = +v.toFixed(2) + (k === 4 ? ' mm²' : '');
  }
  const step = nice(n / 8);
  for (let i = 0; i < n; i += step) {
    el('text', {class: 'axis', x: x(i), y: H - B + 18, 'text-anchor': 'middle'}, svg).textContent = `${i}`;
  }
  el('text', {class: 'axis', x: W - R, y: H - 4, 'text-anchor': 'end'}, svg).textContent = 'layer';
  const path = arr => arr.map((v, i) => `${i ? 'L' : 'M'}${x(i).toFixed(1)},${y(v).toFixed(1)}`).join('');
  el('path', {class: 's-theirs', d: path(DATA.b)}, svg);
  el('path', {class: 's-ours', d: path(DATA.a)}, svg);
  // Direct labels at each series' peak, when it has one.
  for (const [arr, name] of [[DATA.b, 'only reference'], [DATA.a, 'only ours']]) {
    const m = Math.max(...arr); if (m <= 0) continue;
    const i = arr.indexOf(m), right = x(i) < W - 160;
    el('text', {class: 'label', x: x(i) + (right ? 8 : -8), y: Math.max(y(m) + 4, T + 10), 'text-anchor': right ? 'start' : 'end'}, svg).textContent = name;
  }
  const hair = el('line', {class: 'hair', y1: T, y2: T + ph, visibility: 'hidden'}, svg);
  const tip = document.createElement('div'); tip.className = 'tip'; tip.hidden = true; fig.appendChild(tip);
  const row = (cls, v, label) => { const p = document.createElement('p'); const k = document.createElement('span'); k.className = 'line-key ' + cls; const s = document.createElement('strong'); s.textContent = v.toFixed(3) + ' mm²'; const t = document.createElement('span'); t.textContent = label; p.append(k, s, t); return p; };
  let cur = -1;
  const show = i => {
    cur = Math.max(0, Math.min(n - 1, i));
    const xx = x(cur); hair.setAttribute('x1', xx); hair.setAttribute('x2', xx); hair.setAttribute('visibility', 'visible');
    const head = document.createElement('p'); head.className = 'muted'; head.textContent = `Layer ${cur} · z ${((cur + 1) * DATA.h).toFixed(2)} mm`;
    tip.replaceChildren(head, row('line-ours', DATA.a[cur], 'only ours'), row('line-theirs', DATA.b[cur], 'only reference'));
    tip.hidden = false;
    const box = svg.getBoundingClientRect(), px = xx / W * box.width;
    tip.style.insetBlockStart = '0px';
    tip.style.insetInlineStart = (px > box.width * 0.6 ? px - tip.offsetWidth - 12 : px + 12) + 'px';
  };
  svg.addEventListener('pointermove', e => { const b = svg.getBoundingClientRect(); const vx = (e.clientX - b.left) / b.width * W; show(Math.round((vx - L) / pw * (n - 1))); });
  svg.addEventListener('pointerleave', () => { tip.hidden = true; hair.setAttribute('visibility', 'hidden'); });
  svg.addEventListener('keydown', e => {
    const d = {ArrowRight: 1, ArrowLeft: -1, PageUp: 10, PageDown: -10}[e.key];
    if (d) { e.preventDefault(); show((cur < 0 ? 0 : cur) + d); }
  });
  svg.addEventListener('blur', () => { tip.hidden = true; hair.setAttribute('visibility', 'hidden'); });
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn file_text_is_escaped() {
        assert_eq!(esc("<b a=\"x\">&'"), "&lt;b a=&quot;x&quot;&gt;&amp;&#39;");
    }
}
