// SPDX-License-Identifier: AGPL-3.0-or-later
//! Inspect a `.goo` from any slicer: its settings, what every layer tells the machine to do, what
//! it cures, and anything that would make the print (or the printer) unhappy.
//!
//! The point is verification without a printer. Running our own island scanner and integrity checks
//! over files from Lychee or CHITUBOX puts their output and ours on the same footing, so "are we on
//! the right track?" becomes a comparison of numbers rather than a leap of faith. Everything here
//! reads only the file; nothing is executed.

use oni_formats::goo_read::GooFile;
pub use oni_formats::goo_read::{GooHeader, GooReadError};
use oni_slice::{IslandParams, IslandScan, IslandScanner, SliceParams, SlicedLayer};
use oni_types::{AntiAlias, Mirror};

/// Per-layer findings.
#[derive(Debug, Clone)]
pub struct LayerStats {
    pub index: u32,
    pub z_mm: f32,
    pub exposure_s: f32,
    /// `[before lift, after lift, after retract]`.
    pub waits_s: [f32; 3],
    /// Grey-weighted lit area (mm²): what this layer cures.
    pub cured_area_mm2: f32,
    /// Separate lit regions on this layer (support pillars show up as many small ones).
    pub cross_sections: u32,
    /// Equivalent diameter (mm) of the median cross-section smaller than 3 mm: a pillar's thickness.
    pub median_pillar_mm: Option<f32>,
}

/// The whole report. `problems` is empty for a file with nothing to worry about.
#[derive(Debug)]
pub struct InspectReport {
    pub header: GooHeader,
    pub layers: Vec<LayerStats>,
    /// Pixel pitch derived from the header (build size / resolution), mm.
    pub pixel_mm: (f32, f32),
    /// Cured volume summed from the layers (mm³), to set against the header's claim.
    pub cured_volume_mm3: f32,
    /// Print-resolution islands, by the same scanner our exports run.
    pub islands: Option<IslandScan>,
    /// Integrity and sanity findings, worst first; each one reason to look before printing.
    pub problems: Vec<String>,
}

impl InspectReport {
    /// Some layer failed to decode: the file must not be printed.
    pub fn has_undecodable_layers(&self) -> bool {
        self.layers.len() < self.header.layer_count as usize
    }
}

pub struct InspectOptions {
    /// Run the island scan (the slowest part; on by default).
    pub islands: bool,
}

impl Default for InspectOptions {
    fn default() -> Self {
        Self { islands: true }
    }
}

/// Inspect `.goo` bytes. A file that can't be parsed at all is an error; anything found inside a
/// parseable file is reported in [`InspectReport::problems`] instead, so one bad layer doesn't hide
/// everything else.
pub fn inspect_goo(bytes: &[u8], opts: &InspectOptions) -> Result<InspectReport, GooReadError> {
    let file = GooFile::parse(bytes)?;
    let h = &file.header;
    let res = h.resolution;
    let pixel_mm = (
        h.build_mm[0] / res.x.max(1) as f32,
        h.build_mm[1] / res.y.max(1) as f32,
    );
    let px_area = pixel_mm.0 * pixel_mm.1;
    let mut problems = Vec::new();
    header_checks(h, pixel_mm, &mut problems);

    let params = SliceParams {
        resolution: res,
        pixel_size_um: (pixel_mm.0 * 1000.0, pixel_mm.1 * 1000.0),
        layer_height_um: (h.layer_height_mm * 1000.0).round().max(1.0) as u32,
        plate_origin_mm: glam::Vec2::ZERO,
        mirror: match (h.mirror_x, h.mirror_y) {
            (false, false) => Mirror::None,
            (true, false) => Mirror::X,
            (false, true) => Mirror::Y,
            (true, true) => Mirror::Both,
        },
        antialias: AntiAlias::None,
        xy_compensation_mm: [0.0, 0.0],
    };
    let mut scanner = opts
        .islands
        .then(|| IslandScanner::new(&params, IslandParams::default()).with_bases());

    let mut layers = Vec::with_capacity(file.layers.len());
    let mut volume = 0.0f64;
    let mut decode_errors = 0usize;
    let mut prev_z: Option<f32> = None;
    // Decoding and measuring layers is independent per layer, so it runs in parallel batches; the
    // island scan then consumes each batch in order. The batch is sized like the slice driver's:
    // about 1 GiB of decoded layers, but never fewer layers than worker threads.
    let per_layer = (res.x as u64 * res.y as u64).max(1);
    let batch = ((1u64 << 30) / per_layer)
        .clamp(1, 64)
        .max(worker_threads() as u64) as usize;
    let indices: Vec<usize> = (0..file.layers.len()).collect();
    for chunk in indices.chunks(batch) {
        let measured = map_layers(chunk, |i| measure_layer(&file, i, res.x as usize, px_area));
        for (i, result) in chunk.iter().copied().zip(measured) {
            let rec = &file.layers[i];
            // Z must climb by one layer height each layer; anything else is a file a printer
            // would print at the wrong heights.
            if let Some(pz) = prev_z {
                let step = rec.z_mm - pz;
                if (step - h.layer_height_mm).abs() > h.layer_height_mm * 0.05 + 1e-4 {
                    problems.push(format!(
                        "layer {i}: Z steps {step:.4} mm (layer height is {:.4} mm)",
                        h.layer_height_mm
                    ));
                }
            }
            prev_z = Some(rec.z_mm);
            if !(rec.exposure_s.is_finite() && (0.05..=600.0).contains(&rec.exposure_s)) {
                problems.push(format!(
                    "layer {i}: exposure {} s is implausible",
                    rec.exposure_s
                ));
            }
            let (stats, bitmap) = match result {
                Ok(m) => m,
                Err(e) => {
                    decode_errors += 1;
                    if decode_errors <= 5 {
                        problems.push(e.to_string());
                    }
                    continue;
                }
            };
            volume += f64::from(stats.cured_area_mm2) * f64::from(h.layer_height_mm);
            layers.push(stats);
            if let Some(s) = scanner.as_mut() {
                s.push(&SlicedLayer {
                    index: i as u32,
                    z_um: (rec.z_mm * 1000.0).round() as u32,
                    bitmap,
                });
            }
        }
    }
    if decode_errors > 5 {
        problems.push(format!(
            "… and {} more layers that don't decode",
            decode_errors - 5
        ));
    }
    if decode_errors > 0 {
        problems.insert(
            0,
            format!("{decode_errors} layer(s) failed to decode: do NOT print this file"),
        );
    }
    let cured_volume_mm3 = volume as f32;
    // The header's volume is only metadata, but a large disagreement means one of the two (or our
    // reading of the field) is wrong. 0 is the field's own "unknown".
    if h.volume_mm3 > 0.0 && cured_volume_mm3 > 0.0 {
        let ratio = h.volume_mm3 / cured_volume_mm3;
        if !(0.8..=1.25).contains(&ratio) {
            problems.push(format!(
                "header claims {:.0} mm³ of resin but the layers cure {cured_volume_mm3:.0} mm³",
                h.volume_mm3
            ));
        }
    }
    Ok(InspectReport {
        header: file.header.clone(),
        layers,
        pixel_mm,
        cured_volume_mm3,
        islands: scanner.map(IslandScanner::finish),
        problems,
    })
}

/// Decode layer `i` and measure it: cured area, cross-sections, pillar thickness.
fn measure_layer(
    file: &GooFile<'_>,
    i: usize,
    width: usize,
    px_area: f32,
) -> Result<(LayerStats, oni_slice::LayerBitmap), GooReadError> {
    let rec = &file.layers[i];
    let bitmap = file.layer_bitmap(i)?;
    let lit: u64 = bitmap.pixels.iter().map(|&v| u64::from(v)).sum();
    let sections = cross_sections(&bitmap.pixels, width, px_area);
    let pillars: Vec<f32> = sections.iter().copied().filter(|&d| d < 3.0).collect();
    let stats = LayerStats {
        index: i as u32,
        z_mm: rec.z_mm,
        exposure_s: rec.exposure_s,
        waits_s: rec.waits_s,
        cured_area_mm2: lit as f32 / 255.0 * px_area,
        cross_sections: sections.len() as u32,
        median_pillar_mm: pillars.get(pillars.len() / 2).copied(),
    };
    Ok((stats, bitmap))
}

#[cfg(feature = "parallel")]
pub(crate) fn map_layers<T: Send>(idx: &[usize], f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    use rayon::prelude::*;
    idx.par_iter().map(|&i| f(i)).collect()
}

#[cfg(not(feature = "parallel"))]
pub(crate) fn map_layers<T>(idx: &[usize], f: impl Fn(usize) -> T) -> Vec<T> {
    idx.iter().map(|&i| f(i)).collect()
}

#[cfg(feature = "parallel")]
fn worker_threads() -> usize {
    rayon::current_num_threads()
}

#[cfg(not(feature = "parallel"))]
fn worker_threads() -> usize {
    1
}

fn header_checks(h: &GooHeader, pixel_mm: (f32, f32), problems: &mut Vec<String>) {
    if h.layer_count == 0 {
        problems.push("the file has no layers".into());
    }
    if !(h.layer_height_mm.is_finite() && (0.005..=0.3).contains(&h.layer_height_mm)) {
        problems.push(format!(
            "layer height {} mm is implausible",
            h.layer_height_mm
        ));
    }
    // The same 1-1000 µm range `PrinterProfile::validate` accepts.
    if !(0.001..=1.0).contains(&pixel_mm.0) || !(0.001..=1.0).contains(&pixel_mm.1) {
        problems.push(format!(
            "build size / resolution gives {:.4} × {:.4} mm pixels: header geometry looks wrong",
            pixel_mm.0, pixel_mm.1
        ));
    }
    if h.bottom_layers > h.layer_count {
        problems.push(format!(
            "{} bottom layers but only {} layers",
            h.bottom_layers, h.layer_count
        ));
    }
    let top = h.layer_count as f32 * h.layer_height_mm;
    if top > h.build_mm[2] + 1e-3 {
        problems.push(format!(
            "print is {top:.1} mm tall but the build height is {:.1} mm",
            h.build_mm[2]
        ));
    }
}

/// Equivalent diameters (mm) of every separate lit region on a layer, from its runs.
fn cross_sections(px: &[u8], w: usize, px_area: f32) -> Vec<f32> {
    // Runs of lit pixels per row, labeled with union-find across adjacent rows.
    struct Run {
        x0: usize,
        x1: usize,
    }
    let mut runs: Vec<Run> = Vec::new();
    let mut row_start = Vec::with_capacity(px.len() / w.max(1) + 1);
    for row in px.chunks_exact(w.max(1)) {
        row_start.push(runs.len());
        let mut x = 0;
        while x < row.len() {
            // Skip background fast: whole words first.
            while x + 8 <= row.len() && u64::from_ne_bytes(row[x..x + 8].try_into().unwrap()) == 0 {
                x += 8;
            }
            while x < row.len() && row[x] == 0 {
                x += 1;
            }
            if x >= row.len() {
                break;
            }
            let x0 = x;
            while x < row.len() && row[x] != 0 {
                x += 1;
            }
            runs.push(Run { x0, x1: x });
        }
    }
    row_start.push(runs.len());
    let mut parent: Vec<usize> = (0..runs.len()).collect();
    fn find(p: &mut [usize], mut a: usize) -> usize {
        while p[a] != a {
            p[a] = p[p[a]];
            a = p[a];
        }
        a
    }
    for y in 1..row_start.len() - 1 {
        let (a0, a1) = (row_start[y - 1], row_start[y]);
        let (b0, b1) = (row_start[y], row_start[y + 1]);
        let (mut i, mut j) = (a0, b0);
        while i < a1 && j < b1 {
            if runs[i].x0 < runs[j].x1 && runs[j].x0 < runs[i].x1 {
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                parent[ri.max(rj)] = ri.min(rj);
            }
            if runs[i].x1 <= runs[j].x1 {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    let mut area = std::collections::HashMap::<usize, usize>::new();
    for (k, run) in runs.iter().enumerate() {
        let r = find(&mut parent, k);
        *area.entry(r).or_default() += run.x1 - run.x0;
    }
    let mut d: Vec<f32> = area
        .values()
        .map(|&n| 2.0 * (n as f32 * px_area / std::f32::consts::PI).sqrt())
        .collect();
    d.sort_by(f32::total_cmp);
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three separate discs-ish blobs and one bar: four cross-sections, sized correctly.
    #[test]
    fn cross_sections_are_counted_and_sized() {
        let w = 40;
        let mut px = vec![0u8; w * 20];
        let mut fill = |x0: usize, x1: usize, y0: usize, y1: usize| {
            for y in y0..y1 {
                px[y * w + x0..y * w + x1].fill(255);
            }
        };
        fill(1, 4, 1, 4);
        fill(10, 13, 1, 4);
        fill(20, 23, 10, 13);
        fill(0, 40, 18, 20);
        // A U shape joined through its bottom row is one region, not two.
        fill(30, 31, 2, 8);
        fill(34, 35, 2, 8);
        fill(30, 35, 8, 9);
        let d = cross_sections(&px, w, 1.0);
        assert_eq!(d.len(), 5, "{d:?}");
        let nine = 2.0 * (9.0f32 / std::f32::consts::PI).sqrt();
        assert!((d[0] - nine).abs() < 1e-4);
    }

    /// Our own export inspects clean: no problems, islands scanned, volume consistent.
    #[test]
    fn our_own_export_inspects_clean() {
        use oni_geo::{Mesh, PositionedModel, Triangle, Vec3};
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let mut printer = reg.printer("elegoo/saturn-4-ultra").unwrap().clone();
        // The same plate at a tenth of the resolution, so the test decodes 0.6 Mpx layers, not 59.
        printer.resolution = oni_types::Resolution::new(1152, 512);
        printer.pixel_size_um = [190.0, 240.0];
        let settings = reg
            .resin("sunlu/abs-like-black-saturn4ultra-35")
            .unwrap()
            .base;
        let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
        let p = [
            v(100.0, 60.0, 0.0),
            v(110.0, 60.0, 0.0),
            v(110.0, 70.0, 0.0),
            v(100.0, 70.0, 0.0),
            v(100.0, 60.0, 1.0),
            v(110.0, 60.0, 1.0),
            v(110.0, 70.0, 1.0),
            v(100.0, 70.0, 1.0),
        ];
        let q = |a: usize, b: usize, c: usize, d: usize| {
            [
                Triangle::new(p[a], p[b], p[c]),
                Triangle::new(p[a], p[c], p[d]),
            ]
        };
        let mut t = Vec::new();
        for f in [
            q(0, 3, 2, 1),
            q(4, 5, 6, 7),
            q(0, 1, 5, 4),
            q(2, 3, 7, 6),
            q(1, 2, 6, 5),
            q(0, 4, 7, 3),
        ] {
            t.extend(f);
        }
        let model = PositionedModel::new(Mesh::new(t));
        let cfg = crate::JobConfig::new(printer, settings);
        let mut out = Vec::new();
        crate::slice_to_writer(
            std::slice::from_ref(&model),
            &cfg,
            &mut out,
            &crate::CancelToken::new(),
            &|_, _| {},
        )
        .unwrap();
        let r = inspect_goo(&out, &InspectOptions::default()).unwrap();
        assert!(r.problems.is_empty(), "{:?}", r.problems);
        assert_eq!(r.layers.len(), r.header.layer_count as usize);
        // 10 × 10 × 1 mm cube = 100 mm³, within a pixel row's worth.
        assert!(
            (r.cured_volume_mm3 - 100.0).abs() < 4.0,
            "{}",
            r.cured_volume_mm3
        );
        assert!(r.islands.as_ref().unwrap().is_empty());
        assert!(r.layers.iter().all(|l| l.cross_sections == 1));
    }
}
