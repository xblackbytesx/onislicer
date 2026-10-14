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
//!   3. `rle_matches_reference` (behind `--features goo-reference`) — byte-for-byte diff of our
//!      RLE against the `goo` crate.
//!
//! **Validated against Elegoo's own `ROOK.goo`** (Saturn 4 Ultra 12K, 2026-07) — reading the vendor's
//! file byte-for-byte settled every field that had been guesswork, and corrected four:
//! `MirrorX = 1` (we shipped "none", so prints would have come out mirrored), the transition ramp
//! belongs in the **per-layer table** (the header only *declares* it), `total_volume` is **mm³** not
//! ml, and `exposure_delay_mode = 1` with the settle time in *after-retract*. It also showed the
//! Saturn 4 Ultra writes a lift distance of one layer height at **speed 0** — it peels by tilting the
//! vat — which is why motion now comes from the printer's [`PeelMode`] rather than the resin's lift
//! settings. Anti-aliasing is off in the vendor file (`aa`/`grey`/`blur` all 0).

use crate::{FormatError, FormatWriter, PrintArtifactMeta};
use oni_slice::{runs, SlicedLayer};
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

    fn write_layer(&mut self, layer: &SlicedLayer, out: &mut dyn Write) -> Result<(), FormatError> {
        let meta = self
            .meta
            .as_ref()
            .expect("GooWriter::begin must be called before write_layer");
        write_layer_content(meta, layer, out)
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
                        // 3. AA / grey / blur levels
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
    boolb(out, p.mirror.flip_x())?;
    boolb(out, p.mirror.flip_y())?;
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
    let (before, after_lift, before_cure) = (
        s.lift.rest_before_lift_s,
        s.lift.rest_after_lift_s,
        s.exposure.light_off_delay_s,
    );
    // bottom before/after lift, after retract
    f32be(out, before)?;
    f32be(out, after_lift)?;
    f32be(out, before_cure)?;
    // normal before/after lift, after retract
    f32be(out, before)?;
    f32be(out, after_lift)?;
    f32be(out, before_cure)?;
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
    // isn't "AA is on"; it describes the layer data, which in `.goo` is 8-bit grey by definition.
    boolb(out, true)?;
    u16be(out, s.exposure.transition_layers as u16)?;
    Ok(())
}

/// The `(lift_distance, lift_speed, retract_speed)` this machine actually performs.
///
/// A [`PeelMode::Tilt`] printer separates by tilting the vat, so the plate only steps to the next
/// layer: Elegoo's own file writes a distance of exactly one layer height and **speed 0**, and we
/// match it rather than inventing a lift cycle the machine will not run. A conventional printer gets
/// the resin's lift settings, which are the motion it really performs.
fn peel_motion(
    printer: &oni_profiles::PrinterProfile,
    s: &oni_profiles::PrintSettings,
    layer_height_um: u32,
) -> (f32, f32, f32) {
    match printer.peel {
        oni_profiles::PeelMode::Tilt => (layer_height_um as f32 / 1000.0, 0.0, 0.0),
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
    layer: &SlicedLayer,
    out: &mut dyn Write,
) -> Result<(), FormatError> {
    let s = &meta.settings;
    // **The per-layer table is authoritative** — Elegoo's own file ramps exposure across its
    // transition layers here (35 s → 32.0 → 29.1 → … → 20.2 → 2.5 s) while the header merely
    // *declares* `transition_layers`. Writing a hard bottom→normal step, as this did until 2026-07,
    // silently delivered no transition at all: a 12× exposure cliff right above the bottom layers,
    // which is exactly the discontinuity transition layers exist to prevent.
    let exposure = s.layer_exposure_seconds(layer.index);
    let z = layer.z_um as f32 / 1000.0;
    let (lift_dist, lift_speed, retract_speed) =
        peel_motion(&meta.printer, s, meta.layer_height_um);

    u16be(out, 0)?; // pause_flag
    f32be(out, 0.0)?; // pause_position_z
    f32be(out, z)?; // layer_position_z
    f32be(out, exposure)?;
    f32be(out, 0.0)?; // layer_off_time — the waits below carry it (see the header's delay mode)
    f32be(out, s.lift.rest_before_lift_s)?; // before_lift_time
    f32be(out, s.lift.rest_after_lift_s)?; // after_lift_time
    f32be(out, s.exposure.light_off_delay_s)?; // after_retract_time = the settle before curing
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
    let data = encode_layer(&layer.bitmap.pixels);
    let checksum = layer_checksum(&data);
    // data_len counts the 0x55 marker + rle data + checksum byte.
    let data_len = (data.len() + 2) as u32;
    u32be(out, data_len)?;
    out.write_all(&[LAYER_START_MARKER])?;
    out.write_all(&data)?;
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
    for run in runs(pixels) {
        // A token's length field is 28 bits. Today's largest panels (~94 Mpx) can't produce a
        // longer run, but splitting keeps a bigger panel valid instead of silently truncating it.
        let mut left = run.len;
        while left > 0 {
            let n = left.min(MAX_RUN);
            encode_run(&mut out, run.value, n);
            left -= n;
        }
    }
    out
}

/// Longest run one GOO token can carry: `low4` plus up to three extra bytes = 28 bits.
const MAX_RUN: u32 = (1 << 28) - 1;

/// Encode one run. Control byte `[tag:2][nlen:2][low4:4]`:
/// tag 0b00 = 0x00 (black), 0b11 = 0xFF (white), 0b01 = explicit grey (value byte follows).
/// (0b10 = "diff from previous" exists in the spec but we never emit it — emitting only
/// black/white/grey is always valid.) The run length is stored RAW (not len-1):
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

/// Decode a GOO RLE stream (handles the tags we emit; tolerates the grey tag's value byte).
#[cfg(test)]
fn decode_layer(data: &[u8], capacity: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(capacity);
    let mut i = 0;
    while i < data.len() {
        let ctrl = data[i];
        i += 1;
        let tag = ctrl >> 6;
        let nlen = ((ctrl >> 4) & 0x03) as usize;
        let low4 = (ctrl & 0x0F) as u32;
        let value = match tag {
            0b00 => 0x00,
            0b11 => 0xFF,
            0b01 => {
                let v = data[i];
                i += 1;
                v
            }
            _ => panic!("unexpected diff tag in our own output"),
        };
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
    /// than silently reading (and "passing" on) some neighbouring float.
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
        // 1.1 g/ml if this is mm³. Writing millilitres here under-reports by 1000×.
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
            write_layer_content(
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
        // Three transition layers stepping 1/4, 2/4, 3/4 of the way from 30 s toward 2.5 s.
        let ramp: Vec<f32> = (5..8).map(exposure_at).collect();
        assert!(
            ramp.windows(2).all(|w| w[1] < w[0]),
            "must descend: {ramp:?}"
        );
        assert!(
            ramp[0] < 30.0 && ramp[2] > 2.5,
            "strictly between: {ramp:?}"
        );
        assert!((exposure_at(8) - 2.5).abs() < 1e-4, "then normal");
        assert!((exposure_at(19) - 2.5).abs() < 1e-4);
    }

    fn roundtrip(pixels: &[u8]) {
        let enc = encode_layer(pixels);
        let dec = decode_layer(&enc, pixels.len());
        assert_eq!(dec, pixels);
    }

    #[test]
    fn goo_layer_roundtrips() {
        roundtrip(&[]);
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
        write_layer_content(&meta, &layer, &mut buf).unwrap();
        buf.extend_from_slice(ENDING_STRING);
        assert!(buf.len() > HEADER_SIZE);
        assert!(buf.ends_with(ENDING_STRING));
    }

    // Byte-for-byte diff of our RLE against the MIT `goo` crate, for the encodings we emit:
    // black runs, white runs, and constant grey runs. Run with:
    //   cargo test -p oni-formats --features goo-reference   (or `make test-goo`)
    //
    // We deliberately do NOT emit the optional "diff-from-previous" chunk (tag 0b10) that the
    // reference uses to compress smooth grey GRADIENTS, so those would differ byte-wise while
    // staying valid GOO. Gradient *validity* is covered by `goo_layer_roundtrips`. Adding
    // diff-compression (smaller anti-aliased files + full byte-identity) is a planned optimization.
    #[cfg(feature = "goo-reference")]
    #[test]
    fn rle_matches_reference() {
        let cases: Vec<Vec<u8>> = vec![
            vec![0, 0, 0, 0, 0, 255, 255, 255], // bilevel
            vec![128; 40],                      // constant grey, single run
            vec![0u8; 300],                     // long black run (multi-byte length)
            vec![200u8; 5000],                  // constant grey, multi-byte length
            {
                let mut v = vec![0u8; 5000];
                v.extend(std::iter::repeat(255u8).take(70_000));
                v
            }, // big bilevel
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
