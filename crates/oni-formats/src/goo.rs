// SPDX-License-Identifier: AGPL-3.0-or-later
//! Elegoo `.goo` writer — streaming, bounded-memory.
//!
//! The byte layout here is a clean-room reimplementation mapped from the MIT-licensed
//! reference crate `connorslade/goo` (and Elegoo's published GOO spec). We reimplement it as a
//! *streaming* writer (header, then one layer at a time, then the ending sentinel) so memory
//! stays flat regardless of layer count — the reference crate builds the whole file in RAM.
//!
//! Correctness is guarded three ways:
//!   1. `header_is_exact_size` — the serialized header must be exactly `HEADER_SIZE` (195,477)
//!      bytes; any wrong field size breaks this immediately.
//!   2. `goo_layer_roundtrips` — our own decoder reproduces the pixels we encoded.
//!   3. `rle_matches_reference` (behind `--features goo-reference`): byte-for-byte diff of our
//!      RLE against the `goo` crate, anti-aliased gradients included (we emit the same
//!      diff-from-previous chunks it does).
//!
//! **Validated against Elegoo's own `ROOK.goo`** (Saturn 4 Ultra 12K, 2026-07) — reading the vendor's
//! file byte-for-byte settled every field that had been guesswork, and corrected four:
//! `MirrorX = 1` (since reversed: that was the header flag only, and the owner's prints of
//! Lychee's file proved our pixels mirrored; see `PrinterProfile::file_mirror`), the transition ramp
//! belongs in the **per-layer table** (the header only *declares* it), `total_volume` is **mm³** not
//! ml, and `exposure_delay_mode = 1` with the settle time in *after-retract*. It also showed the
//! Saturn 4 Ultra writes one layer height as lift and retract distance and speed (0.05 at 50 µm) —
//! it peels by tilting the vat — which is why motion now comes from the printer's [`PeelMode`] rather than the resin's lift
//! settings. Anti-aliasing is off in the vendor file (`aa`/`gray`/`blur` all 0).

use crate::{EncodedLayer, FormatError, FormatWriter, LayerEncoder, PrintArtifactMeta};
use oni_slice::runs;
use oni_types::FormatId;
use std::io::Write;

const VERSION: &[u8; 4] = b"V3.0";
const MAGIC_TAG: &[u8] = &[0x07, 0x00, 0x00, 0x00, 0x44, 0x4C, 0x50, 0x00];
const DELIMITER: &[u8] = &[0x0D, 0x0A];
const ENDING_STRING: &[u8] = &[
    0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x44, 0x4C, 0x50, 0x00,
];
const LAYER_START_MARKER: u8 = 0x55;
const SMALL_PREVIEW: u32 = 116;
const BIG_PREVIEW: u32 = 290;

/// The fixed GOO header size, in bytes (`0x2FB95`). Asserted by a unit test.
pub const HEADER_SIZE: usize = 0x2FB95;

pub struct GooWriter {
    meta: Option<PrintArtifactMeta>,
}

impl Default for GooWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl GooWriter {
    pub fn new() -> Self {
        Self { meta: None }
    }
}

impl FormatWriter for GooWriter {
    fn id(&self) -> FormatId {
        FormatId::Goo
    }

    fn begin(&mut self, meta: &PrintArtifactMeta, out: &mut dyn Write) -> Result<(), FormatError> {
        write_header(meta, out)?;
        self.meta = Some(meta.clone());
        Ok(())
    }

    fn encoder(&self) -> LayerEncoder {
        |layer| Ok(encode_layer(&layer.bitmap.pixels))
    }

    fn write_encoded(
        &mut self,
        layer: EncodedLayer,
        out: &mut dyn Write,
    ) -> Result<(), FormatError> {
        let meta = self
            .meta
            .as_ref()
            .expect("GooWriter::begin must be called before a layer is written");
        write_layer_content(meta, &layer, out)
    }

    fn finish(&mut self, out: &mut dyn Write) -> Result<(), FormatError> {
        out.write_all(ENDING_STRING)?;
        Ok(())
    }
}

// ---------------------------------------------------------------- little-helpers (big-endian)

fn u16be(out: &mut dyn Write, v: u16) -> Result<(), FormatError> {
    out.write_all(&v.to_be_bytes())?;
    Ok(())
}
fn u32be(out: &mut dyn Write, v: u32) -> Result<(), FormatError> {
    out.write_all(&v.to_be_bytes())?;
    Ok(())
}
fn f32be(out: &mut dyn Write, v: f32) -> Result<(), FormatError> {
    out.write_all(&v.to_be_bytes())?;
    Ok(())
}
fn boolb(out: &mut dyn Write, v: bool) -> Result<(), FormatError> {
    out.write_all(&[v as u8])?;
    Ok(())
}
/// Fixed-width, zero-padded string (truncated if longer than `n`).
fn sstr(out: &mut dyn Write, s: &str, n: usize) -> Result<(), FormatError> {
    let mut buf = vec![0u8; n];
    let b = s.as_bytes();
    let k = b.len().min(n);
    buf[..k].copy_from_slice(&b[..k]);
    out.write_all(&buf)?;
    Ok(())
}
/// A `w*h` RGB565 (big-endian) preview. Deterministic placeholder gradient.
fn preview(out: &mut dyn Write, w: u32, h: u32) -> Result<(), FormatError> {
    let mut buf = Vec::with_capacity((w * h * 2) as usize);
    for y in 0..h {
        let g = (y * 63 / h.max(1)) as u16;
        for x in 0..w {
            let r = (x * 31 / w.max(1)) as u16;
            let px = (r << 11) | (g << 5) | 0x0F; // r5 g6 b5
            buf.extend_from_slice(&px.to_be_bytes());
        }
    }
    out.write_all(&buf)?;
    Ok(())
}

// ---------------------------------------------------------------- header

fn write_header(meta: &PrintArtifactMeta, out: &mut dyn Write) -> Result<(), FormatError> {
    let p = &meta.printer;
    let s = &meta.settings;
    let (bx, by, bz) = p.build_size();
    // Elegoo's reference file writes `0` here with AA off, so 0 — not 1 — is this field's "none".
    let aa = match s.anti_alias {
        oni_types::AntiAlias::None => 0,
        other => other.factor() as u16,
    };
    // `printing_time`, whole seconds — what the machine shows on its own display. Derived from the
    // settings + layer count already in `meta` rather than passed in, so the GUI and the CLI can't
    // quote different numbers and the figure always describes the file actually being written.
    // `as u32` saturates and maps NaN to 0, so a pathological profile writes the old "unknown" 0
    // rather than wrapping to a nonsense duration.
    let print_time_s = p.estimated_print_seconds(s, meta.layer_count).round() as u32;
    // What the machine actually moves per layer. On a tilt-release printer the resin's lift settings
    // describe nothing — Elegoo's own file writes one layer height and a speed of zero — so writing
    // our conventional 7 mm cycle would be inventing motion. See `PeelMode`.
    let (lift_dist, lift_speed, retract_speed) = peel_motion(p, s, meta.layer_height_um);

    // 1. version + magic
    out.write_all(VERSION)?;
    out.write_all(MAGIC_TAG)?;
    // 2. software / printer identity (fixed-width strings)
    sstr(out, "OniSlicer", 32)?;
    sstr(out, env!("CARGO_PKG_VERSION"), 24)?;
    sstr(out, "", 24)?; // file_time — left blank for deterministic output
    sstr(out, &p.meta.name, 32)?;
    sstr(out, &p.meta.name, 32)?;
    sstr(out, "", 32)?; // profile_name
                        // 3. AA / gray / blur levels
    u16be(out, aa)?;
    u16be(out, 0)?;
    u16be(out, 0)?;
    // 4. previews + delimiters
    preview(out, SMALL_PREVIEW, SMALL_PREVIEW)?;
    out.write_all(DELIMITER)?;
    preview(out, BIG_PREVIEW, BIG_PREVIEW)?;
    out.write_all(DELIMITER)?;
    // 5. geometry & print params
    u32be(out, meta.layer_count)?;
    u16be(out, meta.resolution.x as u16)?;
    u16be(out, meta.resolution.y as u16)?;
    // What the header declares, which may differ from what was done to the pixels.
    let flags = p.file_mirror.unwrap_or(p.mirror);
    boolb(out, flags.flip_x())?;
    boolb(out, flags.flip_y())?;
    f32be(out, bx)?;
    f32be(out, by)?;
    f32be(out, bz)?;
    f32be(out, meta.layer_height_um as f32 / 1000.0)?;
    f32be(out, s.exposure.normal_s)?;
    // `exposure_delay_mode = 1` selects the individual wait times over the single light-off delay —
    // what Elegoo's own file does (its `turn_off_time` is 0 and the settle sits in *after retract*).
    // We carry both values, so each is written once into the slot that matches its meaning rather
    // than double-counted: the light-off delay *is* the pause before the next cure.
    boolb(out, true)?; // exposure_delay_mode
    f32be(out, 0.0)?; // turn_off_time — superseded by the waits below
                      // The bottom set is its own slots (both vendor slicers fill them separately); the per-layer
                      // table below then repeats whichever set each layer uses.
    for w in [s.bottom_layer_waits(), s.normal_waits()] {
        f32be(out, w.rest_before_lift_s)?; // before lift
        f32be(out, w.rest_after_lift_s)?; // after lift
        f32be(out, w.light_off_delay_s)?; // after retract = the settle before curing
    }
    f32be(out, s.exposure.bottom_s)?;
    u32be(out, s.bottom_layers)?;
    // lift/retract distance+speed (bottom, then normal); we don't model bottom-specific motion yet
    f32be(out, lift_dist)?;
    f32be(out, lift_speed)?;
    f32be(out, lift_dist)?;
    f32be(out, lift_speed)?;
    f32be(out, lift_dist)?;
    f32be(out, retract_speed)?;
    f32be(out, lift_dist)?;
    f32be(out, retract_speed)?;
    // second lift/retract distance+speed (bottom + normal) — unused, zero
    for _ in 0..8 {
        f32be(out, 0.0)?;
    }
    // light pwm (bottom, normal)
    u16be(out, 255)?;
    u16be(out, 255)?;
    boolb(out, false)?; // advance_mode
    u32be(out, print_time_s)?; // printing_time
                               // Resin usage, straight from `meta` — 0 stays 0, which is this field's own "unknown".
                               // **Volume is mm³, not ml**: Elegoo's reference file pairs `total_volume = 11708.4` with
                               // `total_weight = 12.88 g`, which is only consistent at 1.1 g/ml if the volume is mm³.
    f32be(out, meta.volume_mm3)?; // total_volume
    f32be(out, meta.weight_g)?; // total_weight
    f32be(out, meta.cost)?; // total_price
    sstr(out, "$", 8)?; // price_unit
                        // header size, grey-scale flag, transition layers
    u32be(out, HEADER_SIZE as u32)?;
    // `grey_scale_level` — **always true**. Elegoo's own file sets it with anti-aliasing off, so it
    // isn't "AA is on"; it describes the layer data, which in `.goo` is 8-bit gray by definition.
    boolb(out, true)?;
    u16be(out, s.exposure.transition_layers as u16)?;
    Ok(())
}

/// The `(lift_distance, lift_speed, retract_speed)` this machine actually performs.
///
/// A [`PeelMode::Tilt`] printer separates by tilting the vat, so the plate only steps to the next
/// layer: Elegoo's own `ROOK.goo` (50 µm) writes 0.05 in the lift and retract distance **and**
/// speed fields, header and every layer alike, and we match it with our layer height rather than
/// inventing a lift cycle the machine will not run. (One vendor file cannot tell "speed = layer
/// height" from a fixed 0.05; the printer ignores both. Lychee writes all zeros.) A conventional
/// printer gets the resin's lift settings, which are the motion it really performs.
fn peel_motion(
    printer: &oni_profiles::PrinterProfile,
    s: &oni_profiles::PrintSettings,
    layer_height_um: u32,
) -> (f32, f32, f32) {
    match printer.peel {
        oni_profiles::PeelMode::Tilt => {
            let h = layer_height_um as f32 / 1000.0;
            (h, h, h)
        }
        oni_profiles::PeelMode::Lift => (
            s.lift.lift_height_mm,
            s.lift.lift_speed_mm_min,
            s.lift.retract_speed_mm_min,
        ),
    }
}

// ---------------------------------------------------------------- per-layer

fn write_layer_content(
    meta: &PrintArtifactMeta,
    layer: &EncodedLayer,
    out: &mut dyn Write,
) -> Result<(), FormatError> {
    let s = &meta.settings;
    // **The per-layer table is authoritative** — Elegoo's own file ramps exposure across its
    // transition layers here (35 s → 32.0 → 29.1 → … → 20.2 → 2.5 s) while the header merely
    // *declares* `transition_layers`. Writing a hard bottom→normal step, as this did until 2026-07,
    // silently delivered no transition at all: a 12× exposure cliff right above the bottom layers,
    // which is exactly the discontinuity transition layers exist to prevent.
    let exposure = s.layer_exposure_seconds(layer.index);
    // Bottom layers carry the bottom waits, every other layer the normal ones (transition layers
    // included), exactly as in `ROOK.goo` and in Lychee's output for the same printer.
    let waits = s.waits_for_layer(layer.index);
    let z = layer.z_um as f32 / 1000.0;
    let (lift_dist, lift_speed, retract_speed) =
        peel_motion(&meta.printer, s, meta.layer_height_um);

    u16be(out, 0)?; // pause_flag
    f32be(out, 0.0)?; // pause_position_z
    f32be(out, z)?; // layer_position_z
    f32be(out, exposure)?;
    f32be(out, 0.0)?; // layer_off_time — the waits below carry it (see the header's delay mode)
    f32be(out, waits.rest_before_lift_s)?; // before_lift_time
    f32be(out, waits.rest_after_lift_s)?; // after_lift_time
    f32be(out, waits.light_off_delay_s)?; // after_retract_time = the settle before curing
    f32be(out, lift_dist)?; // lift_distance
    f32be(out, lift_speed)?; // lift_speed
    f32be(out, 0.0)?; // second_lift_distance
    f32be(out, 0.0)?; // second_lift_speed
    f32be(out, lift_dist)?; // retract_distance
    f32be(out, retract_speed)?; // retract_speed
    f32be(out, 0.0)?; // second_retract_distance
    f32be(out, 0.0)?; // second_retract_speed
    u16be(out, 255)?; // light_pwm
    out.write_all(DELIMITER)?;

    // Image content: [data_len u32][0x55][rle...][checksum u8][DELIMITER]
    let data = &layer.data;
    let checksum = layer_checksum(data);
    // data_len counts the 0x55 marker + rle data + checksum byte.
    let data_len = (data.len() + 2) as u32;
    u32be(out, data_len)?;
    out.write_all(&[LAYER_START_MARKER])?;
    out.write_all(data)?;
    out.write_all(&[checksum])?;
    out.write_all(DELIMITER)?;
    Ok(())
}

/// GOO layer checksum: one's-complement of the byte-sum of the RLE data.
fn layer_checksum(data: &[u8]) -> u8 {
    !data.iter().fold(0u8, |a, &b| a.wrapping_add(b))
}

// ---------------------------------------------------------------- RLE

/// Encode a full layer image (row-major 8bpp) into the GOO RLE stream.
fn encode_layer(pixels: &[u8]) -> Vec<u8> {
    // Pre-size to skip the first reallocations: most layers' RLE fits in a few KiB; noisy ones grow.
    let mut out = Vec::with_capacity(8 * 1024);
    let mut last = 0u8; // value of the previous chunk, what a diff chunk is relative to
    for run in runs(pixels) {
        let diff = i16::from(run.value) - i16::from(last);
        if run.value != 0x00 && run.value != 0xFF && !out.is_empty() && diff.abs() <= 15 {
            encode_diff_run(&mut out, diff, run.len);
        } else {
            // A token's length field is 28 bits. Today's largest panels (~94 Mpx) can't produce a
            // longer run, but splitting keeps a bigger panel valid instead of silently truncating.
            let mut left = run.len;
            while left > 0 {
                let n = left.min(MAX_RUN);
                encode_run(&mut out, run.value, n);
                left -= n;
            }
        }
        last = run.value;
    }
    out
}

/// Longest run one GOO token can carry: `low4` plus up to three extra bytes = 28 bits.
const MAX_RUN: u32 = (1 << 28) - 1;

/// Encode a gray run as **diff-from-previous** chunks (tag `0b10`), the spec's compact form for the
/// small steps an anti-aliased edge is made of: `[10][sign][len follows][|diff|:4]`, then one length
/// byte unless the chunk is a single pixel. A chunk holds at most 255 pixels, so a longer run
/// continues with chunks of diff 0 (the value no longer changes). This is exactly what the MIT
/// reference encoder emits (`rle_matches_reference` diffs us against it), and the reason
/// anti-aliased layers used to come out larger: each gray step cost 2-5 bytes as an explicit value.
fn encode_diff_run(out: &mut Vec<u8>, mut diff: i16, len: u32) {
    debug_assert!(len >= 1 && diff.abs() <= 15);
    let mut left = len;
    while left > 0 {
        let n = left.min(255);
        out.push(
            (0b10 << 6)
                | (u8::from(diff < 0) << 5)
                | (u8::from(n != 1) << 4)
                | diff.unsigned_abs() as u8,
        );
        if n != 1 {
            out.push(n as u8);
        }
        left -= n;
        diff = 0;
    }
}

/// Encode one run. Control byte `[tag:2][nlen:2][low4:4]`:
/// tag 0b00 = 0x00 (black), 0b11 = 0xFF (white), 0b01 = explicit gray (value byte follows);
/// 0b10 (diff from previous) is [`encode_diff_run`]. The run length is stored RAW (not len-1):
/// `len = low4 | (extra << 4)`, with `extra` the following 0..3 bytes big-endian.
fn encode_run(out: &mut Vec<u8>, value: u8, len: u32) {
    debug_assert!(len >= 1);
    let n = len;
    let nlen: u32 = if n < (1 << 4) {
        0
    } else if n < (1 << 12) {
        1
    } else if n < (1 << 20) {
        2
    } else {
        3
    };
    let tag: u8 = match value {
        0x00 => 0b00,
        0xFF => 0b11,
        _ => 0b01,
    };
    out.push((tag << 6) | ((nlen as u8) << 4) | (n & 0x0F) as u8);
    if tag == 0b01 {
        out.push(value);
    }
    let extra = n >> 4;
    for i in (0..nlen).rev() {
        out.push(((extra >> (8 * i)) & 0xFF) as u8);
    }
}

/// Decode a GOO RLE stream (all four chunk types).
#[cfg(test)]
fn decode_layer(data: &[u8], capacity: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(capacity);
    let mut last = 0u8;
    let mut i = 0;
    while i < data.len() {
        let ctrl = data[i];
        i += 1;
        let tag = ctrl >> 6;
        if tag == 0b10 {
            let len = if ctrl & 0x10 != 0 {
                i += 1;
                data[i - 1] as usize
            } else {
                1
            };
            let d = ctrl & 0x0F;
            last = if ctrl & 0x20 != 0 { last - d } else { last + d };
            out.resize(out.len() + len, last);
            continue;
        }
        let nlen = ((ctrl >> 4) & 0x03) as usize;
        let low4 = (ctrl & 0x0F) as u32;
        let value = match tag {
            0b00 => 0x00,
            0b11 => 0xFF,
            _ => {
                let v = data[i];
                i += 1;
                v
            }
        };
        last = value;
        let mut extra = 0u32;
        for _ in 0..nlen {
            extra = (extra << 8) | data[i] as u32;
            i += 1;
        }
        let len = low4 | (extra << 4);
        out.resize(out.len() + len as usize, value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_profiles::{ExposureSettings, LiftSettings, PrintSettings};
    use oni_slice::LayerBitmap;
    use oni_slice::SlicedLayer;
    use oni_types::AntiAlias;

    fn sample_meta(layer_count: u32) -> PrintArtifactMeta {
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let printer = reg.printer("elegoo/saturn-3-ultra").unwrap().clone();
        let settings = PrintSettings {
            layer_height_um: 50,
            bottom_layers: 5,
            anti_alias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
            exposure: ExposureSettings {
                normal_s: 2.5,
                bottom_s: 30.0,
                transition_layers: 3,
                light_off_delay_s: 0.5,
            },
            lift: LiftSettings {
                lift_height_mm: 6.0,
                lift_speed_mm_min: 65.0,
                retract_speed_mm_min: 150.0,
                rest_before_lift_s: 0.0,
                rest_after_lift_s: 0.5,
            },
            bottom_waits: None,
        };
        PrintArtifactMeta {
            resolution: printer.resolution,
            pixel_size_um: printer.pixel_size(),
            layer_height_um: settings.layer_height_um,
            layer_count,
            volume_mm3: 12500.0,
            weight_g: 13.75,
            cost: 0.62,
            previews: Vec::new(),
            printer,
            settings,
        }
    }

    fn write_sliced(
        meta: &PrintArtifactMeta,
        layer: &SlicedLayer,
        out: &mut dyn Write,
    ) -> Result<(), FormatError> {
        let encoded = EncodedLayer::new(layer, GooWriter::new().encoder())?;
        write_layer_content(meta, &encoded, out)
    }

    #[test]
    fn header_is_exact_size() {
        let meta = sample_meta(100);
        let mut buf = Vec::new();
        write_header(&meta, &mut buf).unwrap();
        assert_eq!(
            buf.len(),
            HEADER_SIZE,
            "GOO header must be exactly {HEADER_SIZE} bytes, got {}",
            buf.len()
        );
    }

    /// `printing_time` must carry the real estimate — it's what the printer shows on its own
    /// display, and it sat hardcoded at 0 until 2026-07.
    ///
    /// The field is located from the **end** of the fixed-size header, and the `header_size` field
    /// is asserted first as an anchor: if the layout ever shifts, this fails on the anchor rather
    /// than silently reading (and "passing" on) some neighboring float.
    #[test]
    fn header_carries_the_print_time_estimate() {
        const LAYERS: u32 = 500;
        // Tail after printing_time: total_volume, total_weight, total_price, price_unit[8],
        // header_size, grayscale flag, transition_layers.
        const TAIL: usize = 4 + 4 + 4 + 8 + 4 + 1 + 2;

        let meta = sample_meta(LAYERS);
        let mut buf = Vec::new();
        write_header(&meta, &mut buf).unwrap();
        let be32 = |at: usize| u32::from_be_bytes(buf[at..at + 4].try_into().unwrap());

        assert_eq!(
            be32(HEADER_SIZE - 7),
            HEADER_SIZE as u32,
            "offset anchor: the header_size field moved, so the read below is aimed wrong"
        );

        let written = be32(HEADER_SIZE - TAIL - 4);
        assert_eq!(
            written,
            meta.printer
                .estimated_print_seconds(&meta.settings, LAYERS)
                .round() as u32,
        );
        assert!(written > 0, "must not regress to the old hardcoded 0");
        // Sanity on the magnitude: 500 layers at ~2.5 s plus motion is hours — not seconds, not days.
        assert!(
            (3_000..100_000).contains(&written),
            "implausible print time: {written}s"
        );
    }

    /// Resin usage has to reach the header — the printer shows these on its display before you start
    /// the job, and they sat hardcoded at 0 until 2026-07. Located from the end of the fixed header
    /// like the print time, with the same `header_size` anchor.
    #[test]
    fn header_carries_the_resin_usage() {
        const TAIL: usize = 4 + 4 + 4 + 8 + 4 + 1 + 2;
        let meta = sample_meta(100);
        let mut buf = Vec::new();
        write_header(&meta, &mut buf).unwrap();
        let be32 = |at: usize| u32::from_be_bytes(buf[at..at + 4].try_into().unwrap());
        let bef32 = |at: usize| f32::from_be_bytes(buf[at..at + 4].try_into().unwrap());

        assert_eq!(
            be32(HEADER_SIZE - 7),
            HEADER_SIZE as u32,
            "offset anchor: the header_size field moved"
        );
        // volume / weight / price sit immediately after printing_time.
        let at = HEADER_SIZE - TAIL;
        // **mm³, not ml** — Elegoo's own file pairs 11708.4 with 12.88 g, which only reconciles at
        // 1.1 g/ml if this is mm³. Writing milliliters here under-reports by 1000×.
        assert!((bef32(at) - 12500.0).abs() < 0.1, "total_volume is mm³");
        assert!((bef32(at + 4) - 13.75).abs() < 1e-4, "total_weight");
        assert!((bef32(at + 8) - 0.62).abs() < 1e-4, "total_price");
    }

    /// The estimate has to describe *this* job: twice the layers, and the stamped time follows.
    #[test]
    fn print_time_tracks_the_layer_count() {
        let read = |layers: u32| {
            let mut buf = Vec::new();
            write_header(&sample_meta(layers), &mut buf).unwrap();
            u32::from_be_bytes(buf[HEADER_SIZE - 31..HEADER_SIZE - 27].try_into().unwrap())
        };
        let (short, long) = (read(200), read(400));
        assert!(long > short, "{long} should exceed {short}");
        // Bottom + transition layers are a one-off, so doubling the layers is a shade under 2×.
        let ratio = long as f32 / short as f32;
        assert!((1.8..2.0).contains(&ratio), "ratio {ratio}");
    }

    /// **The per-layer table carries the transition ramp**, not just the header's declaration.
    ///
    /// Verified against Elegoo's own `ROOK.goo`, whose table steps 35 → 32.0 → 29.1 → 26.1 → 23.2 →
    /// 20.2 → 2.5 s across its five transition layers. Writing a hard bottom→normal step (as this did
    /// until the reference file was read) declares a transition in the header and then delivers none
    /// — a 12× exposure cliff exactly where transition layers exist to prevent one.
    #[test]
    fn layer_records_carry_the_transition_ramp() {
        let meta = sample_meta(20); // 5 bottom @ 30 s, 3 transition, 2.5 s normal
        let bitmap = LayerBitmap::new(8, 8);
        let exposure_at = |index: u32| {
            let mut buf = Vec::new();
            write_sliced(
                &meta,
                &SlicedLayer {
                    index,
                    z_um: (index + 1) * 50,
                    bitmap: bitmap.clone(),
                },
                &mut buf,
            )
            .unwrap();
            // Layer record: u16 pause_flag, f32 pause_z, f32 z, then f32 exposure.
            f32::from_be_bytes(buf[10..14].try_into().unwrap())
        };

        for i in 0..5 {
            assert!((exposure_at(i) - 30.0).abs() < 1e-4, "bottom layer {i}");
        }
        // Three transition layers stepping 1/3, 2/3, 3/3 of the way from 30 s to 2.5 s (Lychee's
        // ramp: the last transition layer is the first at normal exposure).
        let ramp: Vec<f32> = (5..8).map(exposure_at).collect();
        assert!(
            ramp.windows(2).all(|w| w[1] < w[0]),
            "must descend: {ramp:?}"
        );
        assert!(
            ramp[0] < 30.0 && ramp[1] > 2.5 && (ramp[2] - 2.5).abs() < 1e-4,
            "lands on normal: {ramp:?}"
        );
        assert!((exposure_at(8) - 2.5).abs() < 1e-4, "then normal");
        assert!((exposure_at(19) - 2.5).abs() < 1e-4);
    }

    /// A tilt printer gets Elegoo's own motion fields: one layer height as lift and retract distance
    /// and speed, in the header and in every layer record (`ROOK.goo`: 0.05 everywhere at 50 µm).
    #[test]
    fn tilt_printers_write_the_vendor_motion_fields() {
        let mut meta = sample_meta(3);
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        meta.printer = reg.printer("elegoo/saturn-4-ultra").unwrap().clone();
        assert_eq!(meta.printer.peel, oni_profiles::PeelMode::Tilt);
        meta.resolution = oni_types::Resolution::new(16, 8);
        let mut out = Vec::new();
        let mut wr = GooWriter::new();
        wr.begin(&meta, &mut out).unwrap();
        for i in 0..3 {
            let layer = SlicedLayer {
                index: i,
                z_um: (i + 1) * 50,
                bitmap: LayerBitmap::new(16, 8),
            };
            wr.write_layer(&layer, &mut out).unwrap();
        }
        wr.finish(&mut out).unwrap();
        let f = crate::goo_read::GooFile::parse(&out).unwrap();
        for pair in [
            f.header.bottom_lift,
            f.header.lift,
            f.header.bottom_retract,
            f.header.retract,
        ] {
            assert_eq!(pair, [0.05, 0.05]);
        }
        for r in &f.layers {
            assert_eq!(
                [
                    r.lift_distance_mm,
                    r.lift_speed,
                    r.retract_distance_mm,
                    r.retract_speed
                ],
                [0.05; 4]
            );
        }
    }

    /// Bottom layers get their own waits in the header's bottom slots **and** in their per-layer
    /// records; transition and normal layers keep the normal waits. Numbers from the Lychee
    /// community profile (`feedback-data/Cali-Dragon_v1.goo`): 3 / 0 / 3 s bottom, 0.5 / 0 / 1 s.
    #[test]
    fn bottom_layers_carry_their_own_waits() {
        let mut meta = sample_meta(20); // 5 bottom layers, 3 transition
        meta.settings.lift.rest_before_lift_s = 0.5;
        meta.settings.lift.rest_after_lift_s = 0.0;
        meta.settings.exposure.light_off_delay_s = 1.0;
        meta.settings.bottom_waits = Some(oni_profiles::Waits {
            rest_before_lift_s: 3.0,
            rest_after_lift_s: 0.0,
            light_off_delay_s: 3.0,
        });

        let mut header = Vec::new();
        write_header(&meta, &mut header).unwrap();
        // After the identity strings, three u16 levels and both previews + delimiters come
        // layer_count, resolution, mirror flags, build size, layer height, exposure, the delay
        // mode and turn_off_time; then bottom (before lift, after lift, after retract), then normal.
        let previews = (116 * 116 + 290 * 290) * 2 + 2 * 2;
        let waits_at =
            4 + 8 + 32 + 24 + 24 + 32 * 3 + 6 + previews + 4 + 4 + 2 + 12 + 4 + 4 + 1 + 4;
        let f = |at: usize| f32::from_be_bytes(header[at..at + 4].try_into().unwrap());
        let slots: Vec<f32> = (0..6).map(|k| f(waits_at + 4 * k)).collect();
        assert_eq!(
            slots,
            [3.0, 0.0, 3.0, 0.5, 0.0, 1.0],
            "bottom set, then normal"
        );

        let waits_of = |index: u32| {
            let mut buf = Vec::new();
            let layer = SlicedLayer {
                index,
                z_um: (index + 1) * 50,
                bitmap: LayerBitmap::new(8, 8),
            };
            write_sliced(&meta, &layer, &mut buf).unwrap();
            // u16 pause, f32 pause_z, z, exposure, off_time, then before/after lift, after retract.
            let g = |at: usize| f32::from_be_bytes(buf[at..at + 4].try_into().unwrap());
            [g(18), g(22), g(26)]
        };
        for i in 0..5 {
            assert_eq!(waits_of(i), [3.0, 0.0, 3.0], "bottom layer {i}");
        }
        for i in [5, 7, 8, 19] {
            assert_eq!(waits_of(i), [0.5, 0.0, 1.0], "layer {i}: transition/normal");
        }
    }

    fn roundtrip(pixels: &[u8]) {
        let enc = encode_layer(pixels);
        let dec = decode_layer(&enc, pixels.len());
        assert_eq!(dec, pixels);
    }

    /// A 96×96 disc with 4×4-supersampled coverage: gray edges exactly like an anti-aliased slice.
    fn anti_aliased_rows() -> Vec<u8> {
        let (w, r, c) = (96usize, 37.3f32, 48.0f32);
        let mut px = vec![0u8; w * w];
        for y in 0..w {
            for x in 0..w {
                let mut hit = 0u32;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let fx = x as f32 + (sx as f32 + 0.5) / 4.0 - c;
                        let fy = y as f32 + (sy as f32 + 0.5) / 4.0 - c;
                        hit += u32::from(fx * fx + fy * fy <= r * r);
                    }
                }
                px[y * w + x] = (hit * 255 / 16) as u8;
            }
        }
        px
    }

    /// Diff chunks must decode to exactly what was encoded, and make anti-aliased layers smaller
    /// than spelling every gray out explicitly (the encoder's previous behavior).
    #[test]
    fn anti_aliased_layers_use_diff_chunks() {
        let px = anti_aliased_rows();
        roundtrip(&px);
        let enc = encode_layer(&px);
        assert!(enc.iter().any(|b| b >> 6 == 0b10), "diff chunks present");
        let mut explicit = Vec::new();
        for run in runs(&px) {
            encode_run(&mut explicit, run.value, run.len);
        }
        assert!(
            enc.len() < explicit.len(),
            "diff encoding {} bytes vs explicit grey {}",
            enc.len(),
            explicit.len()
        );
        // A bilevel layer has no greys, so its encoding is unchanged.
        let bilevel: Vec<u8> = px.iter().map(|&v| if v >= 128 { 255 } else { 0 }).collect();
        assert!(encode_layer(&bilevel).iter().all(|b| b >> 6 != 0b10));
    }

    #[test]
    fn goo_layer_roundtrips() {
        roundtrip(&[]);
        roundtrip(&[10, 10, 20, 0, 5, 200, 190, 190, 255, 250]);
        roundtrip(&[vec![0u8; 3], vec![12u8; 700], vec![0u8; 3]].concat());
        roundtrip(&(0..=255u8).chain((0..=255u8).rev()).collect::<Vec<_>>());
        roundtrip(&[0, 0, 0, 255, 255, 128, 0]);
        roundtrip(&[255; 100]);
        roundtrip(&(0..=255u8).collect::<Vec<_>>());
        let mut big = vec![0u8; 5000];
        big.extend(std::iter::repeat_n(255u8, 70_000));
        roundtrip(&big);
    }

    #[test]
    fn checksum_is_ones_complement() {
        // sum of [0x04, 0xC2] = 0xC6 -> !0xC6 = 0x39
        assert_eq!(layer_checksum(&[0x04, 0xC2]), 0x39);
    }

    #[test]
    fn full_layer_smoke() {
        // A tiny full file: header + one layer + ending, all streamed to a buffer.
        let meta = sample_meta(1);
        let mut buf = Vec::new();
        write_header(&meta, &mut buf).unwrap();
        let mut bitmap = LayerBitmap::new(8, 2);
        bitmap.fill_span(0, 2, 5, 255);
        let layer = SlicedLayer {
            index: 0,
            z_um: 50,
            bitmap,
        };
        write_sliced(&meta, &layer, &mut buf).unwrap();
        buf.extend_from_slice(ENDING_STRING);
        assert!(buf.len() > HEADER_SIZE);
        assert!(buf.ends_with(ENDING_STRING));
    }

    // Byte-for-byte diff of our RLE against the MIT `goo` crate: black, white, constant gray and
    // anti-aliased gradients (diff-from-previous chunks, including the 255-pixel split and the
    // never-diff-on-the-first-chunk rule). Run with:
    //   cargo test -p oni-formats --features goo-reference   (or `make test-goo`)
    #[cfg(feature = "goo-reference")]
    #[test]
    fn rle_matches_reference() {
        let cases: Vec<Vec<u8>> = vec![
            vec![0, 0, 0, 0, 0, 255, 255, 255], // bilevel
            vec![128; 40],                      // constant gray, single run
            vec![0u8; 300],                     // long black run (multi-byte length)
            vec![200u8; 5000],                  // constant gray, multi-byte length
            {
                let mut v = vec![0u8; 5000];
                v.extend(std::iter::repeat_n(255u8, 70_000));
                v
            }, // big bilevel
            anti_aliased_rows(),
            vec![10, 10, 20, 0, 5, 200, 190, 190, 255, 250], // diffs, signs, breaks on 0/255
            [vec![0u8; 3], vec![12u8; 700], vec![0u8; 3]].concat(), // diff run > 255 splits
            vec![7u8; 40],                                   // a gray first chunk is never a diff
            (0..=255u8).chain((0..=255u8).rev()).collect(),  // every step size
        ];
        for pixels in cases {
            let ours = encode_layer(&pixels);
            let mut enc = goo::LayerEncoder::new();
            for run in runs(&pixels) {
                enc.add_run(run.len as u64, run.value);
            }
            let (reference, _checksum) = enc.finish();
            assert_eq!(ours, reference, "RLE mismatch for {} pixels", pixels.len());
        }
    }
}
