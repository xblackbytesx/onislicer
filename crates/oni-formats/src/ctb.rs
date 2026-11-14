// SPDX-License-Identifier: AGPL-3.0-or-later
//! Chitubox `.ctb` writer (unencrypted CTB, magic `0x12FD0086`, version 2).
//!
//! Clean-room from the catibo reverse-engineering doc (cbiffle/catibo, BSD-2) + UVtools. CTB needs
//! file offsets into a layer table, so this buffers each layer's RLE in memory during `write_layer`
//! and emits the whole file in `finish` (compressed layers held in RAM — acceptable for v1).
//!
//! ⚠️ VALIDATE IN UVTOOLS before printing. The RLE7 codec is unit-tested (round-trips), but a few
//! container details are reconstructed from the spec and need confirmation against a real `.ctb`:
//! the per-layer `LayerHeader` is taken as 36 bytes (`table_size = 0x24`), and RLE7 stores the pixel
//! in the low 7 bits (bit 0 is dropped on decode → effectively 6-bit grey, exact for bilevel).
//! Encryption is intentionally disabled (`encryption_key = 0`).

use crate::{FormatError, FormatWriter, PrintArtifactMeta};
use oni_slice::{runs, SlicedLayer};
use oni_types::FormatId;
use std::io::Write;

const CTB_MAGIC: u32 = 0x12FD_0086;
const CTB_VERSION: u32 = 2;
const HEADER_SIZE: usize = 0x70; // MagicHeader (8) + SplitHeader (104)
const EXT_CONFIG_SIZE: usize = 0x3C;
const EXT_CONFIG2_SIZE: usize = 0x4C;
const IMAGE_HEADER_SIZE: usize = 32;
const LAYER_HEADER_SIZE: usize = 36;
const LARGE_PREVIEW: (u32, u32) = (400, 300);
const SMALL_PREVIEW: (u32, u32) = (200, 125);

struct CtbLayer {
    z_mm: f32,
    exposure_s: f32,
    light_off_s: f32,
    rle: Vec<u8>,
}

pub struct CtbWriter {
    meta: Option<PrintArtifactMeta>,
    layers: Vec<CtbLayer>,
}

impl Default for CtbWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl CtbWriter {
    pub fn new() -> Self {
        Self {
            meta: None,
            layers: Vec::new(),
        }
    }
}

impl FormatWriter for CtbWriter {
    fn id(&self) -> FormatId {
        FormatId::Ctb
    }

    fn begin(&mut self, meta: &PrintArtifactMeta, _out: &mut dyn Write) -> Result<(), FormatError> {
        self.meta = Some(meta.clone());
        Ok(())
    }

    fn write_layer(
        &mut self,
        layer: &SlicedLayer,
        _out: &mut dyn Write,
    ) -> Result<(), FormatError> {
        let meta = self
            .meta
            .as_ref()
            .expect("CtbWriter::begin must be called before write_layer");
        let s = &meta.settings;
        self.layers.push(CtbLayer {
            z_mm: layer.z_um as f32 / 1000.0,
            // v2 has no header transition field, so the per-layer table is the only place a
            // bottom → normal ramp can be expressed (the same model `.goo` and the time estimate
            // use; no risk of a board applying it twice). A hard step here is a 10×-plus exposure
            // cliff right above the bottom layers. Confirm in UVtools before relying on it.
            exposure_s: s.layer_exposure_seconds(layer.index),
            light_off_s: s.waits_for_layer(layer.index).light_off_delay_s,
            rle: encode_rle7(&layer.bitmap.pixels),
        });
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn Write) -> Result<(), FormatError> {
        let meta = self.meta.take().unwrap_or_else(|| unreachable!());
        let layers = std::mem::take(&mut self.layers);
        let p = &meta.printer;
        let s = &meta.settings;
        let (bx, by, bz) = p.build_size();

        let large = encode_rle15_solid(LARGE_PREVIEW.0, LARGE_PREVIEW.1);
        let small = encode_rle15_solid(SMALL_PREVIEW.0, SMALL_PREVIEW.1);
        let machine = p.meta.name.as_bytes().to_vec();

        // --- Layout offsets ---
        let off_ext = HEADER_SIZE;
        let off_ext2 = off_ext + EXT_CONFIG_SIZE;
        let off_machine = off_ext2 + EXT_CONFIG2_SIZE;
        let off_large_hdr = off_machine + machine.len();
        let off_large_data = off_large_hdr + IMAGE_HEADER_SIZE;
        let off_small_hdr = off_large_data + large.len();
        let off_small_data = off_small_hdr + IMAGE_HEADER_SIZE;
        let off_layer_table = off_small_data + small.len();
        let off_layer_data = off_layer_table + layers.len() * LAYER_HEADER_SIZE;

        let overall_h = layers.last().map(|l| l.z_mm).unwrap_or(0.0);
        // Header, previews and layer table only: the layer data (the bulk of the file) is written
        // straight from each layer's own buffer below, not copied into this one first.
        let mut buf: Vec<u8> = Vec::with_capacity(off_layer_data);

        // --- MagicHeader + SplitHeader ---
        u32(&mut buf, CTB_MAGIC);
        u32(&mut buf, CTB_VERSION);
        f32(&mut buf, bx);
        f32(&mut buf, by);
        f32(&mut buf, bz);
        zeros(&mut buf, 8);
        f32(&mut buf, overall_h);
        f32(&mut buf, meta.layer_height_um as f32 / 1000.0);
        f32(&mut buf, s.exposure.normal_s);
        f32(&mut buf, s.exposure.bottom_s);
        f32(&mut buf, s.exposure.light_off_delay_s);
        u32(&mut buf, s.bottom_layers);
        u32(&mut buf, meta.resolution.x);
        u32(&mut buf, meta.resolution.y);
        u32(&mut buf, off_large_hdr as u32);
        u32(&mut buf, off_layer_table as u32);
        u32(&mut buf, layers.len() as u32);
        u32(&mut buf, off_small_hdr as u32);
        u32(
            &mut buf,
            print_time_s(&meta, &without_rests(s), layers.len()),
        ); // print_time_s
        u32(&mut buf, 0); // mirror
        u32(&mut buf, off_ext as u32);
        u32(&mut buf, EXT_CONFIG_SIZE as u32);
        u32(&mut buf, 1); // level_set_count (no AA in 7-bit)
        u16(&mut buf, 255); // pwm_level
        u16(&mut buf, 255); // bot_pwm_level
        u32(&mut buf, 0); // encryption_key (0 = unencrypted)
        u32(&mut buf, off_ext2 as u32);
        u32(&mut buf, EXT_CONFIG2_SIZE as u32);
        debug_assert_eq!(buf.len(), HEADER_SIZE);

        // --- ExtConfig (motion) ---
        let lh = s.lift.lift_height_mm;
        let ls = s.lift.lift_speed_mm_min;
        let rs = s.lift.retract_speed_mm_min;
        f32(&mut buf, lh); // bot_lift_dist
        f32(&mut buf, ls); // bot_lift_speed
        f32(&mut buf, lh); // lift_dist
        f32(&mut buf, ls); // lift_speed
        f32(&mut buf, rs); // retract_speed
        f32(&mut buf, 0.0); // volume ml
        f32(&mut buf, 0.0); // mass g
        f32(&mut buf, 0.0); // price
        f32(&mut buf, s.bottom_layer_waits().light_off_delay_s); // bot_light_off
        f32(&mut buf, s.exposure.light_off_delay_s); // light_off
        u32(&mut buf, s.bottom_layers);
        zeros(&mut buf, 16);
        debug_assert_eq!(buf.len(), off_ext2);

        // --- ExtConfig2 ---
        zeros(&mut buf, 28);
        u32(&mut buf, off_machine as u32);
        u32(&mut buf, machine.len() as u32);
        u32(&mut buf, 0xF); // encryption_mode = CTB
        u32(&mut buf, 0); // mysterious_id
        let aa = s.anti_alias.factor().max(1);
        u32(&mut buf, aa);
        u32(&mut buf, 0x0100_0000); // software_version
        u32(&mut buf, 0x200);
        zeros(&mut buf, 20);
        debug_assert_eq!(buf.len(), off_machine);

        // --- machine name + previews ---
        buf.extend_from_slice(&machine);
        write_image_header(&mut buf, LARGE_PREVIEW, off_large_data, large.len());
        buf.extend_from_slice(&large);
        write_image_header(&mut buf, SMALL_PREVIEW, off_small_data, small.len());
        buf.extend_from_slice(&small);
        debug_assert_eq!(buf.len(), off_layer_table);

        // --- layer table ---
        let mut data_at = off_layer_data;
        for l in &layers {
            f32(&mut buf, l.z_mm);
            f32(&mut buf, l.exposure_s);
            f32(&mut buf, l.light_off_s);
            u32(&mut buf, data_at as u32);
            u32(&mut buf, l.rle.len() as u32);
            u32(&mut buf, 0); // page_number
            u32(&mut buf, 0x24); // table_size
            zeros(&mut buf, 8);
            data_at += l.rle.len();
        }
        debug_assert_eq!(buf.len(), off_layer_data);

        out.write_all(&buf)?;
        drop(buf);
        // --- layer data ---
        for l in &layers {
            out.write_all(&l.rle)?;
        }
        Ok(())
    }
}

/// The print-time header field for a CTB file: the shared print-time model
/// (`PrinterProfile::estimated_print_seconds`, the same one behind the app's estimate and `.goo`'s
/// `printing_time`) applied to `carried`, the settings **as this container carries them**, so the
/// printer's display describes what the board will actually do with the file. Whole seconds; `as
/// u32` saturates and maps NaN to 0 (the field's old "unknown").
pub(crate) fn print_time_s(
    meta: &PrintArtifactMeta,
    carried: &oni_profiles::PrintSettings,
    layers: usize,
) -> u32 {
    meta.printer
        .estimated_print_seconds(carried, layers as u32)
        .round() as u32
}

/// `s` as a v2 CTB carries it: the format has no rest fields, so only the light-off delays remain
/// (the per-layer table still carries the exposure ramp).
fn without_rests(s: &oni_profiles::PrintSettings) -> oni_profiles::PrintSettings {
    let mut s = *s;
    s.lift.rest_before_lift_s = 0.0;
    s.lift.rest_after_lift_s = 0.0;
    if let Some(w) = s.bottom_waits.as_mut() {
        w.rest_before_lift_s = 0.0;
        w.rest_after_lift_s = 0.0;
    }
    s
}

// ---- little-endian writers ----
fn u16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn f32(b: &mut Vec<u8>, v: f32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn zeros(b: &mut Vec<u8>, n: usize) {
    b.extend(std::iter::repeat_n(0u8, n));
}

fn write_image_header(b: &mut Vec<u8>, size: (u32, u32), data_offset: usize, data_len: usize) {
    u32(b, size.0);
    u32(b, size.1);
    u32(b, data_offset as u32);
    u32(b, data_len as u32);
    zeros(b, 16);
}

// ---- RLE7 (layer image) ----

/// Encode a row-major 8bpp layer into CTB's RLE7. Pixel value is stored in the low 7 bits
/// (`value >> 1`); bit 7 is the run flag. Run lengths use 1–4 big-endian bytes.
fn encode_rle7(pixels: &[u8]) -> Vec<u8> {
    // Pre-size to skip the first reallocations (per-layer hot path).
    let mut out = Vec::with_capacity(8 * 1024);
    for run in runs(pixels) {
        let v7 = run.value >> 1; // 0..=127, msb clear
                                 // The 4-byte length form holds 28 bits; split anything longer (no current panel gets there).
        let mut left = run.len;
        while left > 0 {
            let n = left.min((1 << 28) - 1);
            if n == 1 {
                out.push(v7);
            } else {
                out.push(0x80 | v7);
                push_run_len(&mut out, n);
            }
            left -= n;
        }
    }
    out
}

fn push_run_len(out: &mut Vec<u8>, len: u32) {
    if len < 0x80 {
        out.push(len as u8);
    } else if len < 0x4000 {
        out.push(0x80 | (len >> 8) as u8);
        out.push((len & 0xFF) as u8);
    } else if len < 0x0020_0000 {
        out.push(0xC0 | (len >> 16) as u8);
        out.push(((len >> 8) & 0xFF) as u8);
        out.push((len & 0xFF) as u8);
    } else {
        out.push(0xE0 | (len >> 24) as u8);
        out.push(((len >> 16) & 0xFF) as u8);
        out.push(((len >> 8) & 0xFF) as u8);
        out.push((len & 0xFF) as u8);
    }
}

// ---- RLE15 (preview image), solid color ----

fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    (((r as u16) >> 3) << 11) | (((g as u16) >> 2) << 5) | ((b as u16) >> 3)
}

/// A solid-color preview encoded as RLE15 runs (run flag = bit 5 of the RGB565 word).
fn encode_rle15_solid(w: u32, h: u32) -> Vec<u8> {
    let color = rgb565(24, 32, 56) | 0x0020; // bit 5 set = run flag
    let mut out = Vec::new();
    let mut remaining = (w as usize) * (h as usize);
    while remaining > 0 {
        let run = remaining.min(0x1000); // 12-bit count
        out.extend_from_slice(&color.to_le_bytes());
        let len_word = 0x3000u16 | ((run as u16 - 1) & 0x0FFF);
        out.extend_from_slice(&len_word.to_le_bytes());
        remaining -= run;
    }
    out
}

#[cfg(test)]
fn decode_rle7(data: &[u8], cap: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(cap);
    let mut i = 0;
    while i < data.len() {
        let head = data[i];
        i += 1;
        let value = (head & 0x7F) << 1;
        if head & 0x80 == 0 {
            out.push(value);
        } else {
            let b1 = data[i];
            i += 1;
            let len = if b1 < 0x80 {
                b1 as usize
            } else if b1 < 0xC0 {
                let b2 = data[i] as usize;
                i += 1;
                (((b1 & 0x3F) as usize) << 8) | b2
            } else if b1 < 0xE0 {
                let (b2, b3) = (data[i] as usize, data[i + 1] as usize);
                i += 2;
                (((b1 & 0x1F) as usize) << 16) | (b2 << 8) | b3
            } else {
                let (b2, b3, b4) = (data[i] as usize, data[i + 1] as usize, data[i + 2] as usize);
                i += 3;
                (((b1 & 0x0F) as usize) << 24) | (b2 << 16) | (b3 << 8) | b4
            };
            out.resize(out.len() + len, value);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(pixels: &[u8]) {
        let enc = encode_rle7(pixels);
        let dec = decode_rle7(&enc, pixels.len());
        assert_eq!(dec, pixels, "RLE7 round-trip mismatch");
    }

    #[test]
    fn rle7_roundtrips() {
        // Even values only (RLE7 keeps 7 bits; 0/254 round-trip exactly, like bilevel 0/255->254).
        roundtrip(&[]);
        roundtrip(&[0, 0, 0, 254, 254, 254]);
        roundtrip(&[254; 200]); // 2-byte run length
        roundtrip(&{
            let mut v = vec![0u8; 5000]; // 3-byte run length
            v.extend(std::iter::repeat_n(254u8, 70_000));
            v
        });
    }

    /// The per-layer table must carry the transition ramp, not a hard bottom → normal step.
    #[test]
    fn layer_table_ramps_through_the_transition_layers() {
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let printer = reg.printers().next().unwrap().clone();
        let mut settings = reg.resins().next().unwrap().base;
        settings.bottom_layers = 2;
        settings.exposure.transition_layers = 3;
        settings.exposure.bottom_s = 30.0;
        settings.exposure.normal_s = 2.0;
        let meta = crate::PrintArtifactMeta {
            resolution: oni_types::Resolution::new(8, 8),
            pixel_size_um: printer.pixel_size(),
            printer,
            settings,
            layer_height_um: 50,
            layer_count: 7,
            volume_mm3: 0.0,
            weight_g: 0.0,
            cost: 0.0,
            previews: Vec::new(),
        };
        let mut w = CtbWriter::new();
        let mut sink = Vec::new();
        w.begin(&meta, &mut sink).unwrap();
        for index in 0..7 {
            let layer = SlicedLayer {
                index,
                z_um: (index + 1) * 50,
                bitmap: oni_slice::LayerBitmap::new(8, 8),
            };
            w.write_layer(&layer, &mut sink).unwrap();
        }
        let got: Vec<f32> = w.layers.iter().map(|l| l.exposure_s).collect();
        let want: Vec<f32> = (0..7).map(|i| settings.layer_exposure_seconds(i)).collect();
        assert_eq!(got, want);
        assert!(
            got[2] < 30.0 && got[2] > got[3] && got[3] > 2.0,
            "a ramp: {got:?}"
        );
        assert!((got[4] - 2.0).abs() < 1e-4, "landing on normal: {got:?}");
        w.finish(&mut sink).unwrap();
    }

    /// The header's print time is the shared estimate for what the file carries: per-layer ramp,
    /// light-off delays, no rests (v2 CTB has no field for them).
    #[test]
    fn print_time_describes_what_the_container_carries() {
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let printer = reg.printers().next().unwrap().clone();
        let mut settings = reg.resins().next().unwrap().base;
        settings.bottom_layers = 3;
        settings.exposure.transition_layers = 4;
        settings.lift.rest_before_lift_s = 2.0;
        settings.lift.rest_after_lift_s = 1.0;
        let meta = crate::PrintArtifactMeta {
            resolution: oni_types::Resolution::new(8, 8),
            pixel_size_um: printer.pixel_size(),
            printer: printer.clone(),
            settings,
            layer_height_um: 50,
            layer_count: 200,
            volume_mm3: 0.0,
            weight_g: 0.0,
            cost: 0.0,
            previews: Vec::new(),
        };
        let mut no_rests = settings;
        no_rests.lift.rest_before_lift_s = 0.0;
        no_rests.lift.rest_after_lift_s = 0.0;
        let expected = printer.estimated_print_seconds(&no_rests, 200).round() as u32;
        assert!(expected > 0);
        assert_eq!(
            print_time_s(&meta, &without_rests(&settings), 200),
            expected
        );
        // Rests would have added 3 s × 200 layers; they must not be charged.
        let with_rests = printer.estimated_print_seconds(&settings, 200).round() as u32;
        assert!(with_rests >= expected + 590, "{with_rests} vs {expected}");
    }

    #[test]
    fn rle7_single_pixels_have_clear_msb() {
        let enc = encode_rle7(&[0, 254, 100]);
        assert!(enc.iter().all(|&b| b & 0x80 == 0)); // all singletons
    }
}
