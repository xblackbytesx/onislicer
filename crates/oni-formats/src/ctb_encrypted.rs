// SPDX-License-Identifier: AGPL-3.0-or-later
//! Chitubox **encrypted** `.ctb` writer — the "CBT" container, magic `0x12FD0107`, version 4.
//!
//! Newer ChiTu-board printers (recent Elegoo Saturn / Mars, Anycubic ChiTu variants, …) reject the
//! plain unencrypted `.ctb` [`crate::ctb`] emits and require this container. It differs from plain
//! CTB in three ways:
//!   1. the fixed-layout **`SlicerSettings`** block (288 bytes) is **AES-256-CBC encrypted**
//!      (hardcoded key + IV, no padding) and a trailing **signature** = `AES(SHA-256(checksum))`
//!      lets the printer verify integrity;
//!   2. each **layer's RLE** is scrambled with a per-file/per-layer **XOR keystream**
//!      (`layer_rle_crypt`, `LayerXorKey`);
//!   3. the layer image uses a distinct **grey-7 run-length** encoding (7-bit grey in the low bits,
//!      bit 7 = run flag, 1–4 byte run lengths) — not plain CTB's RLE7.
//!
//! Clean-room from the UVtools reader (`CTBEncryptedFile`, AGPL project but the *format* is not
//! copyrightable) + the catibo CTB notes; **no** UVtools source is copied. The AES key/IV are the
//! well-known constants embedded in every CTB-capable slicer (they are the format, not a secret);
//! we ship the writer so the *user's own* slices reach the *user's own* printer — we do not
//! decrypt or redistribute anyone else's files.
//!
//! Like plain CTB this needs file offsets into a layer table, so layers are RLE-encoded (and
//! XOR-scrambled) in `write_layer` and the whole file is assembled in `finish`.
//!
//! ⚠️ VALIDATE IN UVTOOLS / ON HARDWARE before trusting a print. The struct layout, AES wiring and
//! RLE are unit-tested (settings/signature round-trip through decrypt; RLE round-trips), but two
//! things depend on the target machine and can only be confirmed there: the **machine-name string**
//! must match what the printer expects for its model (it is taken from the printer profile name),
//! and the **projector/mirror** convention is written to match [`crate::ctb`] (no extra mirror), on
//! the assumption the rasterizer already orients for the LCD.

use crate::{FormatError, FormatWriter, PrintArtifactMeta};
use oni_slice::{runs, SlicedLayer};
use oni_types::FormatId;
use std::io::Write;

const MAGIC_CBT_ENCRYPTED: u32 = 0x12FD_0107;
const VERSION: u32 = 4;
const FILE_HEADER_SIZE: usize = 48;
/// `PerLayerSettings` value that makes the board read each layer's own `LayerDef` (exposure, waits,
/// lift) instead of only the global block; 0 means global settings only. Value per UVtools' reader.
const PER_LAYER_SETTINGS_ON: u8 = 0x40;
const SETTINGS_SIZE: usize = 288;
const LAYER_DEF_SIZE: usize = 88;
const LAYER_POINTER_SIZE: usize = 16;
const PREVIEW_HEADER_SIZE: usize = 16;
const DISCLAIMER_SIZE: usize = 320;
/// Default per-file layer XOR seed (UVtools `LAYER_XOR_KEY`); any non-zero seed enables scrambling.
const LAYER_XOR_KEY: u32 = 0xEFBE_ADDE;
/// Settings-block integrity constant (UVtools `SlicerSettings.ChecksumValue`); the signature is
/// `AES(SHA-256(this as 8 LE bytes))`, which the firmware recomputes and compares.
const CHECKSUM_VALUE: u64 = 0xCAFE_BABE;
/// Trailer written after the signature on v4 files (UVtools writes this literal `uint`).
const V4_TRAILER: u32 = 1_833_054_899;

const LARGE_PREVIEW: (u32, u32) = (400, 300);
const SMALL_PREVIEW: (u32, u32) = (200, 125);

/// The mandatory CBD copyright notice every CTB carries (exactly [`DISCLAIMER_SIZE`] bytes).
const DISCLAIMER: &str = "Layout and record format for the ctb and cbddlp file types are the copyrighted programs or codes of CBD Technology (China) Inc..The Customer or User shall not in any manner reproduce, distribute, modify, decompile, disassemble, decrypt, extract, reverse engineer, lease, assign, or sublicense the said programs or codes.";

// AES-256-CBC key + IV — the fixed constants CTB firmware uses for the settings/signature blocks.
const AES_KEY: [u8; 32] = [
    0xd0, 0x5b, 0x8e, 0x33, 0x71, 0xde, 0x3d, 0x1a, 0xe5, 0x4f, 0x22, 0xdd, 0xdf, 0x5b, 0xfd, 0x94,
    0xab, 0x5d, 0x64, 0x3a, 0x9d, 0x7e, 0xbf, 0xaf, 0x42, 0x03, 0xf3, 0x10, 0xd8, 0x52, 0x2a, 0xea,
];
const AES_IV: [u8; 16] = [
    0x0f, 0x01, 0x0a, 0x05, 0x05, 0x0b, 0x06, 0x07, 0x08, 0x06, 0x0a, 0x0c, 0x0c, 0x0d, 0x09, 0x0f,
];

struct EncLayer {
    z_mm: f32,
    exposure_s: f32,
    /// The waits this layer performs (bottom or normal set); written into its LayerDef in whichever
    /// timing mode the file uses (see [`Timing`]).
    waits: oni_profiles::Waits,
    /// RLE bytes, already XOR-scrambled for this layer index.
    rle: Vec<u8>,
}

pub struct CtbEncryptedWriter {
    meta: Option<PrintArtifactMeta>,
    layers: Vec<EncLayer>,
}

impl Default for CtbEncryptedWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl CtbEncryptedWriter {
    pub fn new() -> Self {
        Self {
            meta: None,
            layers: Vec::new(),
        }
    }
}

impl FormatWriter for CtbEncryptedWriter {
    fn id(&self) -> FormatId {
        FormatId::CtbEncrypted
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
            .expect("CtbEncryptedWriter::begin must be called before write_layer");
        let s = &meta.settings;
        let mut rle = encode_grey7_rle(&layer.bitmap.pixels);
        layer_rle_crypt(LAYER_XOR_KEY, layer.index, &mut rle);
        self.layers.push(EncLayer {
            z_mm: layer.z_um as f32 / 1000.0,
            // The board executes this table (`PerLayerSettings = 0x40`), so the transition ramp
            // lives here, exactly as in plain CTB and `.goo`. `TransitionLayerCount` stays 0 so a
            // firmware can never ramp a second time on top of it.
            exposure_s: s.layer_exposure_seconds(layer.index),
            waits: s.waits_for_layer(layer.index),
            rle,
        });
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn Write) -> Result<(), FormatError> {
        let meta = self.meta.take().unwrap_or_else(|| unreachable!());
        let layers = std::mem::take(&mut self.layers);
        let p = &meta.printer;
        let s = &meta.settings;
        let (bx, by, bz) = p.build_size();
        let n = layers.len();
        let timing = Timing::for_settings(s);
        // The normal-layer waits for the global block (the per-layer records carry each layer's own).
        let w = s.normal_waits();
        let (light_off, bottom_light_off, rest_before, rest_after, rest_retract) = match timing {
            Timing::LightOff => (
                w.light_off_delay_s,
                s.bottom_layer_waits().light_off_delay_s,
                0.0,
                0.0,
                0.0,
            ),
            Timing::Waits => (
                0.0,
                0.0,
                w.rest_before_lift_s,
                w.rest_after_lift_s,
                w.light_off_delay_s,
            ),
        };

        let large = encode_rle15_solid(LARGE_PREVIEW.0, LARGE_PREVIEW.1);
        let small = encode_rle15_solid(SMALL_PREVIEW.0, SMALL_PREVIEW.1);
        let machine = p.meta.name.as_bytes().to_vec();

        // --- Layout (all offsets absolute; files are < 4 GB so every page number is 0) ---
        let off_settings = FILE_HEADER_SIZE;
        let off_large = off_settings + SETTINGS_SIZE;
        let off_large_data = off_large + PREVIEW_HEADER_SIZE;
        let off_small = off_large_data + large.len();
        let off_small_data = off_small + PREVIEW_HEADER_SIZE;
        let off_machine = off_small_data + small.len();
        let off_disclaimer = off_machine + machine.len();
        let off_layer_pointers = off_disclaimer + DISCLAIMER_SIZE;
        let off_first_layer = off_layer_pointers + n * LAYER_POINTER_SIZE;

        // Per-layer positions: the LayerDef header, then its RLE right after.
        let mut def_pos = Vec::with_capacity(n);
        let mut data_pos = Vec::with_capacity(n);
        let mut cur = off_first_layer;
        for l in &layers {
            def_pos.push(cur);
            data_pos.push(cur + LAYER_DEF_SIZE);
            cur += LAYER_DEF_SIZE + l.rle.len();
        }
        let off_signature = cur;
        let total = off_signature + 32 + 4; // signature + v4 trailer

        let overall_h = layers.last().map(|l| l.z_mm).unwrap_or(0.0);
        // Everything up to the first layer; each layer's record + data is then streamed out on its
        // own rather than the whole file being assembled in memory a second time.
        let mut buf: Vec<u8> = Vec::with_capacity(off_first_layer);

        // --- FileHeader (48 bytes, plaintext) ---
        u32(&mut buf, MAGIC_CBT_ENCRYPTED);
        u32(&mut buf, SETTINGS_SIZE as u32);
        u32(&mut buf, off_settings as u32);
        u32(&mut buf, 0); // Unknown1
        u32(&mut buf, VERSION);
        u32(&mut buf, 32); // SignatureSize
        u32(&mut buf, off_signature as u32);
        u32(&mut buf, 0); // Unknown
        u16(&mut buf, 1); // Unknown4
        u16(&mut buf, 1); // Unknown5
        u32(&mut buf, 0); // Unknown6
        u32(&mut buf, 42); // Unknown7
        u32(&mut buf, 0); // Unknown8
        debug_assert_eq!(buf.len(), off_settings);

        // --- SlicerSettings (288 bytes) — built plaintext, AES-encrypted in place below ---
        let mut set = Vec::with_capacity(SETTINGS_SIZE);
        u64(&mut set, CHECKSUM_VALUE);
        u32(&mut set, off_layer_pointers as u32);
        f32(&mut set, bx);
        f32(&mut set, by);
        f32(&mut set, bz);
        u32(&mut set, 0); // Unknown1
        u32(&mut set, 0); // Unknown2
        f32(&mut set, overall_h);
        f32(&mut set, meta.layer_height_um as f32 / 1000.0);
        f32(&mut set, s.exposure.normal_s);
        f32(&mut set, s.exposure.bottom_s);
        f32(&mut set, light_off); // LightOffDelay (0 in wait-time mode)
        u32(&mut set, s.bottom_layers);
        u32(&mut set, meta.resolution.x);
        u32(&mut set, meta.resolution.y);
        u32(&mut set, n as u32);
        u32(&mut set, off_large as u32);
        u32(&mut set, off_small as u32);
        // With per-layer settings on, the board runs exactly the model's per-layer exposures and
        // waits, so the header time is the plain estimate.
        u32(&mut set, crate::ctb::print_time_s(&meta, s, n)); // PrintTime (seconds)
        u32(&mut set, 0); // ProjectorType (0 = normal; rasterizer already orients — see module doc)
        let lh = s.lift.lift_height_mm;
        let ls = s.lift.lift_speed_mm_min;
        let rs = s.lift.retract_speed_mm_min;
        f32(&mut set, lh); // BottomLiftHeight
        f32(&mut set, ls); // BottomLiftSpeed
        f32(&mut set, lh); // LiftHeight
        f32(&mut set, ls); // LiftSpeed
        f32(&mut set, rs); // RetractSpeed
        f32(&mut set, 0.0); // MaterialMilliliters
        f32(&mut set, 0.0); // MaterialGrams
        f32(&mut set, 0.0); // MaterialCost
        f32(&mut set, bottom_light_off); // BottomLightOffDelay (0 in wait-time mode)
        u32(&mut set, 1); // Unknown3
        u16(&mut set, 255); // LightPWM
        u16(&mut set, 255); // BottomLightPWM
        u32(&mut set, LAYER_XOR_KEY);
        f32(&mut set, 0.0); // BottomLiftHeight2
        f32(&mut set, 0.0); // BottomLiftSpeed2
        f32(&mut set, 0.0); // LiftHeight2
        f32(&mut set, 0.0); // LiftSpeed2
        f32(&mut set, 0.0); // RetractHeight2
        f32(&mut set, 0.0); // RetractSpeed2
        f32(&mut set, rest_after); // RestTimeAfterLift
        u32(&mut set, off_machine as u32);
        u32(&mut set, machine.len() as u32);
        set.push(0x0F); // AntiAliasFlag
        u16(&mut set, 0); // Padding
                          // Per-layer settings ON: the board reads exposure, light-off/rests and lift from each
                          // LayerDef, which is what carries the transition ramp and the bottom-layer waits.
        set.push(PER_LAYER_SETTINGS_ON); // PerLayerSettings
        u32(&mut set, 0); // ModifiedTimestampMinutes (fixed → deterministic output)
        u32(&mut set, 1); // AntiAliasLevel (grey RLE carries AA inherently)
        f32(&mut set, rest_retract); // RestTimeAfterRetract = the settle before curing
        f32(&mut set, rest_after); // RestTimeAfterLift2
        u32(&mut set, 0); // TransitionLayerCount
        f32(&mut set, rs); // BottomRetractSpeed
        f32(&mut set, 0.0); // BottomRetractSpeed2
        u32(&mut set, 0); // Padding1
        f32(&mut set, 4.0); // Four1
        u32(&mut set, 0); // Padding2
        f32(&mut set, 4.0); // Four2
        f32(&mut set, rest_retract); // RestTimeAfterRetract2
        f32(&mut set, rest_after); // RestTimeAfterLift3
        f32(&mut set, rest_before); // RestTimeBeforeLift
        f32(&mut set, 0.0); // BottomRetractHeight2
        u32(&mut set, 0); // Unknown6
        u32(&mut set, 0); // Unknown7
        u32(&mut set, 4); // Unknown8
        u32(&mut set, n.saturating_sub(1) as u32); // LastLayerIndex
        u32(&mut set, 0); // Padding3
        u32(&mut set, 0); // Padding4
        u32(&mut set, 0); // Padding5
        u32(&mut set, 0); // Padding6
        u32(&mut set, off_disclaimer as u32);
        u32(&mut set, DISCLAIMER_SIZE as u32);
        u32(&mut set, 0); // Padding7
        u32(&mut set, 0); // ResinParametersAddress (v4: none)
        u32(&mut set, 0); // Padding8
        u32(&mut set, 0); // Padding9
        debug_assert_eq!(set.len(), SETTINGS_SIZE);
        buf.extend_from_slice(&aes_cbc_encrypt(&set));
        debug_assert_eq!(buf.len(), off_large);

        // --- Previews (16-byte header + RLE15 each) ---
        write_preview(&mut buf, LARGE_PREVIEW, off_large_data, large.len());
        buf.extend_from_slice(&large);
        write_preview(&mut buf, SMALL_PREVIEW, off_small_data, small.len());
        buf.extend_from_slice(&small);
        debug_assert_eq!(buf.len(), off_machine);

        // --- Machine name + disclaimer ---
        buf.extend_from_slice(&machine);
        buf.extend_from_slice(DISCLAIMER.as_bytes());
        debug_assert_eq!(buf.len(), off_layer_pointers);

        // --- Layer pointer table (points at each LayerDef) ---
        for &pos in &def_pos {
            u32(&mut buf, pos as u32); // LayerOffset
            u32(&mut buf, 0); // PageNumber
            u32(&mut buf, LAYER_DEF_SIZE as u32); // LayerTableSize
            u32(&mut buf, 0); // Padding
        }
        debug_assert_eq!(buf.len(), off_first_layer);
        out.write_all(&buf)?;
        let mut pos = buf.len();

        // --- Per-layer: LayerDef (88 bytes) then its scrambled RLE ---
        for (i, l) in layers.iter().enumerate() {
            buf.clear();
            u32(&mut buf, LAYER_DEF_SIZE as u32); // TableSize
            f32(&mut buf, l.z_mm);
            f32(&mut buf, l.exposure_s);
            // LightOffDelay, or 0 in wait-time mode (the rests below carry the settle instead).
            f32(&mut buf, timing.layer_light_off(&l.waits));
            u32(&mut buf, data_pos[i] as u32); // LayerDataOffset
            u32(&mut buf, 0); // PageNumber
            u32(&mut buf, l.rle.len() as u32); // DataLength
            u32(&mut buf, 0); // Unknown3
            u32(&mut buf, 0); // EncryptedDataOffset (no per-layer AES on write)
            u32(&mut buf, 0); // EncryptedDataLength
            f32(&mut buf, lh); // LiftHeight
            f32(&mut buf, ls); // LiftSpeed
            f32(&mut buf, 0.0); // LiftHeight2
            f32(&mut buf, 0.0); // LiftSpeed2
            f32(&mut buf, rs); // RetractSpeed
            f32(&mut buf, 0.0); // RetractHeight2
            f32(&mut buf, 0.0); // RetractSpeed2
            let r = timing.layer_rests(&l.waits);
            f32(&mut buf, r[0]); // RestTimeBeforeLift
            f32(&mut buf, r[1]); // RestTimeAfterLift
            f32(&mut buf, r[2]); // RestTimeAfterRetract
            f32(&mut buf, 255.0); // LightPWM
            u32(&mut buf, 0); // Unknown6
            debug_assert_eq!(buf.len(), LAYER_DEF_SIZE);
            out.write_all(&buf)?;
            out.write_all(&l.rle)?;
            pos += buf.len() + l.rle.len();
        }
        debug_assert_eq!(pos, off_signature);

        // --- Signature: AES(SHA-256(checksum as 8 LE bytes)) ---
        buf.clear();
        let hash = sha256(&CHECKSUM_VALUE.to_le_bytes());
        buf.extend_from_slice(&aes_cbc_encrypt(&hash));
        u32(&mut buf, V4_TRAILER);
        debug_assert_eq!(pos + buf.len(), total);
        out.write_all(&buf)?;
        Ok(())
    }
}

/// How the file times each layer. The container has two **mutually exclusive** modes (setting a
/// value in one zeroes the other, per UVtools' reading of the format):
///
/// - **light-off**: `LightOffDelay` / `BottomLightOffDelay` and no rests. Used whenever the profile
///   has no rests (the light-off fields alone can carry its timing).
/// - **wait-time**: `RestTimeBeforeLift`, `RestTimeAfterLift` (`…2`, `…3`) and `RestTimeAfterRetract`
///   (`…2`, the settle before curing, i.e. our light-off delay), with both light-off fields 0. Used
///   as soon as any rest is set, since light-off mode can't express them.
///
/// The global block has one set of rests and no bottom set; the normal waits go there, and each
/// `LayerDef` carries its own layer's waits (bottom set included), which the board uses because
/// `PerLayerSettings` is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Timing {
    LightOff,
    Waits,
}

impl Timing {
    fn for_settings(s: &oni_profiles::PrintSettings) -> Self {
        let rests =
            |w: oni_profiles::Waits| w.rest_before_lift_s > 0.0 || w.rest_after_lift_s > 0.0;
        if rests(s.normal_waits()) || rests(s.bottom_layer_waits()) {
            Timing::Waits
        } else {
            Timing::LightOff
        }
    }

    fn layer_light_off(self, w: &oni_profiles::Waits) -> f32 {
        match self {
            Timing::LightOff => w.light_off_delay_s,
            Timing::Waits => 0.0,
        }
    }

    /// `[RestTimeBeforeLift, RestTimeAfterLift, RestTimeAfterRetract]` for a LayerDef.
    fn layer_rests(self, w: &oni_profiles::Waits) -> [f32; 3] {
        match self {
            Timing::LightOff => [0.0; 3],
            Timing::Waits => [
                w.rest_before_lift_s,
                w.rest_after_lift_s,
                w.light_off_delay_s,
            ],
        }
    }
}

// ---- little-endian writers ----
fn u16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn f32(b: &mut Vec<u8>, v: f32) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn write_preview(b: &mut Vec<u8>, size: (u32, u32), data_offset: usize, data_len: usize) {
    u32(b, size.0);
    u32(b, size.1);
    u32(b, data_offset as u32);
    u32(b, data_len as u32);
}

// ---- AES-256-CBC (no padding) + SHA-256 ----

/// AES-256-CBC encrypt with the fixed CTB key/IV. `data.len()` must be a multiple of 16 (both
/// callers — the 288-byte settings and the 32-byte hash — are block-aligned).
fn aes_cbc_encrypt(data: &[u8]) -> Vec<u8> {
    use cbc::cipher::{block_padding::NoPadding, BlockModeEncrypt, KeyIvInit};
    debug_assert_eq!(
        data.len() % 16,
        0,
        "CBC/NoPadding needs block-aligned input"
    );
    cbc::Encryptor::<aes::Aes256>::new(&AES_KEY.into(), &AES_IV.into())
        .encrypt_padded_vec::<NoPadding>(data)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).into()
}

// ---- Per-layer XOR keystream ----

/// Scramble (or, being an involution, unscramble) a layer's RLE bytes in place with CTB's
/// per-file/per-layer keystream. A zero `seed` is a no-op. All arithmetic is `u32`-wrapping; the
/// keystream advances one byte at a time and re-seeds every 4 bytes.
fn layer_rle_crypt(seed: u32, layer_index: u32, buf: &mut [u8]) {
    if seed == 0 {
        return;
    }
    let init = seed.wrapping_mul(0x2d83_cdac).wrapping_add(0xd8a8_3423);
    let mut key = layer_index
        .wrapping_mul(0x1e15_30cd)
        .wrapping_add(0xec3d_47cd)
        .wrapping_mul(init);
    let mut index = 0u32;
    for byte in buf.iter_mut() {
        *byte ^= (key >> (8 * index)) as u8;
        index += 1;
        if index & 3 == 0 {
            key = key.wrapping_add(init);
            index = 0;
        }
    }
}

// ---- Grey-7 run-length layer image ----

/// Encode a row-major 8bpp layer into the encrypted-CTB grey-7 RLE: each pixel is quantized to 7
/// bits (`px >> 1`); a single pixel is one byte, a run is `grey | 0x80` followed by a 1–4 byte
/// length. Distinct from plain CTB's RLE7 (which stores the length differently).
fn encode_grey7_rle(pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 * 1024);
    // Mirror the reference exactly: a sentinel start colour with zero stride, so the first pixel
    // opens a fresh run (an `add_rep` with stride 0 emits nothing).
    let mut color: u8 = 0x7f;
    let mut stride: u32 = 0;
    // Walk 8-bit runs (the shared word-at-a-time scanner skips the empty plate fast) and merge the
    // neighbours that quantize to the same grey-7 value (254 and 255 both become 127), which is
    // exactly what the per-pixel reference loop does.
    for run in runs(pixels) {
        let grey7 = run.value >> 1;
        if grey7 == color {
            stride += run.len;
        } else {
            add_rep(&mut out, color, stride);
            color = grey7;
            stride = run.len;
        }
    }
    add_rep(&mut out, color, stride);
    out
}

/// Longest run one grey-7 token can carry (the 4-byte form has 28 length bits).
const MAX_GREY7_RUN: u32 = (1 << 28) - 1;

/// Emit one grey-7 run of `stride` pixels of `color` (0..=127). Nothing for `stride == 0`.
fn add_rep(out: &mut Vec<u8>, color: u8, mut stride: u32) {
    // Split what one token can't hold (unreachable on today's panels; keeps bigger ones valid).
    while stride > MAX_GREY7_RUN {
        add_rep(out, color, MAX_GREY7_RUN);
        stride -= MAX_GREY7_RUN;
    }
    if stride == 0 {
        return;
    }
    if stride == 1 {
        out.push(color);
        return;
    }
    out.push(color | 0x80);
    if stride <= 0x7f {
        out.push(stride as u8);
    } else if stride <= 0x3fff {
        out.push(((stride >> 8) | 0x80) as u8);
        out.push(stride as u8);
    } else if stride <= 0x1f_ffff {
        out.push(((stride >> 16) | 0xc0) as u8);
        out.push((stride >> 8) as u8);
        out.push(stride as u8);
    } else {
        out.push(((stride >> 24) | 0xe0) as u8);
        out.push((stride >> 16) as u8);
        out.push((stride >> 8) as u8);
        out.push(stride as u8);
    }
}

// ---- RLE15 preview (solid color), shared shape with plain CTB ----

fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    (((r as u16) >> 3) << 11) | (((g as u16) >> 2) << 5) | ((b as u16) >> 3)
}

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
mod tests {
    use super::*;

    /// Decode the grey-7 RLE back to 8bpp pixels (mirrors the printer's decoder), for round-trips.
    /// The per-pixel encoder the run-based one replaced, kept as the reference it must match.
    fn grey7_reference(pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let (mut color, mut stride) = (0x7fu8, 0u32);
        for &px in pixels {
            let grey7 = px >> 1;
            if grey7 == color {
                stride += 1;
            } else {
                add_rep(&mut out, color, stride);
                color = grey7;
                stride = 1;
            }
        }
        add_rep(&mut out, color, stride);
        out
    }

    #[test]
    fn run_based_grey7_matches_the_per_pixel_reference() {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u32
        };
        for _ in 0..200 {
            let len = (next() % 900) as usize;
            // Include 254/255 neighbours: different bytes, the same grey-7 value, one run.
            let palette = [0u8, 0, 0, 254, 255, 128, 129, 7];
            let row: Vec<u8> = (0..len)
                .map(|_| palette[(next() % palette.len() as u32) as usize])
                .collect();
            assert_eq!(encode_grey7_rle(&row), grey7_reference(&row), "{row:?}");
        }
    }

    fn decode_grey7_rle(data: &[u8], cap: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(cap);
        let mut i = 0;
        while i < data.len() {
            let code = data[i];
            i += 1;
            let grey7 = code & 0x7f;
            // Bit-extend 7→8 exactly like the firmware: 0 stays 0, else (g<<1)|1.
            let value = if grey7 == 0 { 0 } else { (grey7 << 1) | 1 };
            let stride = if code & 0x80 == 0 {
                1
            } else {
                let b0 = data[i];
                if b0 & 0x80 == 0 {
                    i += 1;
                    b0 as usize
                } else if b0 & 0xc0 == 0x80 {
                    let s = (((b0 & 0x3f) as usize) << 8) | data[i + 1] as usize;
                    i += 2;
                    s
                } else if b0 & 0xe0 == 0xc0 {
                    let s = (((b0 & 0x1f) as usize) << 16)
                        | ((data[i + 1] as usize) << 8)
                        | data[i + 2] as usize;
                    i += 3;
                    s
                } else {
                    let s = (((b0 & 0x0f) as usize) << 24)
                        | ((data[i + 1] as usize) << 16)
                        | ((data[i + 2] as usize) << 8)
                        | data[i + 3] as usize;
                    i += 4;
                    s
                }
            };
            out.resize(out.len() + stride, value);
        }
        out
    }

    /// Values as the grey-7 codec preserves them (`px>>1` then bit-extend) — its fixed points.
    fn quantize(px: u8) -> u8 {
        let g = px >> 1;
        if g == 0 {
            0
        } else {
            (g << 1) | 1
        }
    }

    #[test]
    fn grey7_rle_roundtrips() {
        for pixels in [
            vec![],
            vec![0, 0, 0, 255, 255, 255],
            vec![255; 300],        // 2-byte run length
            vec![0u8; 100_000],    // 3-byte run length
            (0u8..=255).collect(), // every value, singletons + short runs
        ] {
            let enc = encode_grey7_rle(&pixels);
            let dec = decode_grey7_rle(&enc, pixels.len());
            let expect: Vec<u8> = pixels.iter().map(|&p| quantize(p)).collect();
            assert_eq!(dec, expect, "grey-7 RLE round-trip mismatch");
        }
    }

    #[test]
    fn xor_crypt_is_an_involution() {
        let original = b"the quick brown fox jumps over 13 lazy dogs.....".to_vec();
        for layer in [0u32, 1, 7, 5200] {
            let mut buf = original.clone();
            layer_rle_crypt(LAYER_XOR_KEY, layer, &mut buf);
            assert_ne!(buf, original, "layer {layer} must actually scramble");
            layer_rle_crypt(LAYER_XOR_KEY, layer, &mut buf);
            assert_eq!(buf, original, "layer {layer} must round-trip");
        }
        // A zero seed is a documented no-op.
        let mut buf = original.clone();
        layer_rle_crypt(0, 3, &mut buf);
        assert_eq!(buf, original);
    }

    #[test]
    fn xor_keystream_matches_reference_vector() {
        // Guards the exact keystream constants against a hand-computed reference for layer 0:
        // init = KEY*0x2d83cdac + 0xd8a83423, key0 = 0xec3d47cd * init, first 4 bytes are key0's
        // little-endian bytes, then key += init.
        let init = LAYER_XOR_KEY
            .wrapping_mul(0x2d83_cdac)
            .wrapping_add(0xd8a8_3423);
        let key0 = 0xec3d_47cdu32.wrapping_mul(init);
        let expect = key0.to_le_bytes();
        let mut buf = [0u8; 4];
        layer_rle_crypt(LAYER_XOR_KEY, 0, &mut buf);
        assert_eq!(buf, expect, "first 4 keystream bytes must equal key0 LE");
    }

    /// Write a small file and return the decrypted settings block plus the whole file.
    fn write_and_decrypt(settings: oni_profiles::PrintSettings) -> (Vec<u8>, Vec<u8>) {
        use cbc::cipher::{block_padding::NoPadding, BlockModeDecrypt, KeyIvInit};
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let printer = reg.printers().next().unwrap().clone();
        let meta = crate::PrintArtifactMeta {
            resolution: oni_types::Resolution::new(8, 8),
            pixel_size_um: printer.pixel_size(),
            printer,
            settings,
            layer_height_um: 50,
            layer_count: 12,
            volume_mm3: 0.0,
            weight_g: 0.0,
            cost: 0.0,
            previews: Vec::new(),
        };
        let mut w = CtbEncryptedWriter::new();
        let mut out = Vec::new();
        w.begin(&meta, &mut out).unwrap();
        for index in 0..12 {
            let layer = SlicedLayer {
                index,
                z_um: (index + 1) * 50,
                bitmap: oni_slice::LayerBitmap::new(8, 8),
            };
            w.write_layer(&layer, &mut out).unwrap();
        }
        w.finish(&mut out).unwrap();
        let ct = &out[FILE_HEADER_SIZE..FILE_HEADER_SIZE + SETTINGS_SIZE];
        let set = cbc::Decryptor::<aes::Aes256>::new(&AES_KEY.into(), &AES_IV.into())
            .decrypt_padded_vec::<NoPadding>(ct)
            .unwrap();
        (set, out)
    }

    fn rd_f32(b: &[u8], at: usize) -> f32 {
        f32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    /// Settings-block byte offsets, following the field order the writer emits.
    const RES_X: usize = 56;
    const LIGHT_OFF: usize = 48;
    const BOTTOM_LIGHT_OFF: usize = 116;
    const REST_AFTER_LIFT: usize = 156;
    const REST_AFTER_RETRACT: usize = 180;
    const REST_AFTER_LIFT2: usize = 184;
    const REST_AFTER_RETRACT2: usize = 216;
    const REST_AFTER_LIFT3: usize = 220;
    const REST_BEFORE_LIFT: usize = 224;
    const PRINT_TIME: usize = 76;
    const PER_LAYER: usize = 171;
    const TRANSITION_COUNT: usize = 188;

    fn base_settings() -> oni_profiles::PrintSettings {
        let mut s = oni_profiles::ProfileRegistry::with_bundled()
            .resins()
            .next()
            .unwrap()
            .base;
        s.bottom_layers = 3;
        s.exposure.light_off_delay_s = 1.0;
        s.lift.rest_before_lift_s = 0.0;
        s.lift.rest_after_lift_s = 0.0;
        s.bottom_waits = None;
        s
    }

    /// No rests: light-off mode (rest slots all zero).
    #[test]
    fn profiles_without_rests_keep_light_off_mode() {
        let mut s = base_settings();
        s.bottom_waits = Some(oni_profiles::Waits {
            rest_before_lift_s: 0.0,
            rest_after_lift_s: 0.0,
            light_off_delay_s: 4.0,
        });
        let (set, _) = write_and_decrypt(s);
        assert_eq!(
            u32::from_le_bytes(set[RES_X..RES_X + 4].try_into().unwrap()),
            8
        );
        assert_eq!(rd_f32(&set, LIGHT_OFF), 1.0);
        assert_eq!(rd_f32(&set, BOTTOM_LIGHT_OFF), 4.0);
        for at in [
            REST_AFTER_LIFT,
            REST_AFTER_RETRACT,
            REST_AFTER_LIFT2,
            REST_AFTER_RETRACT2,
            REST_AFTER_LIFT3,
            REST_BEFORE_LIFT,
        ] {
            assert_eq!(rd_f32(&set, at), 0.0, "offset {at}");
        }
    }

    /// Rests switch the file to wait-time mode: the rest slots carry the normal waits (the settle
    /// before curing in both after-retract slots), both light-off fields are 0, and every LayerDef
    /// carries that layer's own waits, bottom set included.
    #[test]
    fn rests_are_written_in_wait_time_mode() {
        let mut s = base_settings();
        s.lift.rest_before_lift_s = 0.5;
        s.lift.rest_after_lift_s = 0.25;
        s.bottom_waits = Some(oni_profiles::Waits {
            rest_before_lift_s: 3.0,
            rest_after_lift_s: 0.0,
            light_off_delay_s: 3.0,
        });
        let (set, out) = write_and_decrypt(s);
        assert_eq!(rd_f32(&set, LIGHT_OFF), 0.0);
        assert_eq!(rd_f32(&set, BOTTOM_LIGHT_OFF), 0.0);
        assert_eq!(rd_f32(&set, REST_BEFORE_LIFT), 0.5);
        for at in [REST_AFTER_LIFT, REST_AFTER_LIFT2, REST_AFTER_LIFT3] {
            assert_eq!(rd_f32(&set, at), 0.25, "offset {at}");
        }
        for at in [REST_AFTER_RETRACT, REST_AFTER_RETRACT2] {
            assert_eq!(rd_f32(&set, at), 1.0, "offset {at}");
        }

        // LayerDefs: TableSize u32, z, exposure, LightOffDelay, then after 6 u32/f32 fields and the
        // lift block (7 f32), RestTimeBeforeLift / AfterLift / AfterRetract at +68 / +72 / +76.
        let pointers = u32::from_le_bytes(set[8..12].try_into().unwrap()) as usize;
        let def_at = |i: usize| {
            u32::from_le_bytes(
                out[pointers + i * 16..pointers + i * 16 + 4]
                    .try_into()
                    .unwrap(),
            ) as usize
        };
        let def = |i: usize| {
            let d = def_at(i);
            [
                rd_f32(&out, d + 12),
                rd_f32(&out, d + 68),
                rd_f32(&out, d + 72),
                rd_f32(&out, d + 76),
            ]
        };
        for i in 0..3 {
            assert_eq!(def(i), [0.0, 3.0, 0.0, 3.0], "bottom layer {i}");
        }
        for i in [3, 8, 11] {
            assert_eq!(def(i), [0.0, 0.5, 0.25, 1.0], "layer {i}");
        }
    }

    /// Per-layer settings are on and the header's transition count stays 0 (the table carries the
    /// ramp), so the header time is the plain estimate: ramp, bottom waits and rests included.
    #[test]
    fn per_layer_settings_are_on_and_the_time_is_the_full_estimate() {
        let mut s = base_settings();
        s.exposure.transition_layers = 4;
        s.lift.rest_before_lift_s = 0.5;
        s.bottom_waits = Some(oni_profiles::Waits {
            rest_before_lift_s: 3.0,
            rest_after_lift_s: 0.0,
            light_off_delay_s: 3.0,
        });
        let (set, _) = write_and_decrypt(s);
        assert_eq!(set[PER_LAYER], PER_LAYER_SETTINGS_ON);
        let rd_u32 = |at: usize| u32::from_le_bytes(set[at..at + 4].try_into().unwrap());
        assert_eq!(
            rd_u32(TRANSITION_COUNT),
            0,
            "the ramp lives in the table only"
        );
        let printer = oni_profiles::ProfileRegistry::with_bundled()
            .printers()
            .next()
            .unwrap()
            .clone();
        let expected = printer.estimated_print_seconds(&s, 12).round() as u32;
        assert_eq!(rd_u32(PRINT_TIME), expected);

        // Only bottom rests set: still wait-time mode, since light-off mode can't express them.
        let mut only_bottom = base_settings();
        only_bottom.bottom_waits = Some(oni_profiles::Waits {
            rest_before_lift_s: 2.0,
            rest_after_lift_s: 0.0,
            light_off_delay_s: 1.0,
        });
        assert_eq!(Timing::for_settings(&only_bottom), Timing::Waits);
        assert_eq!(Timing::for_settings(&base_settings()), Timing::LightOff);
    }

    #[test]
    fn aes_settings_block_roundtrips() {
        use cbc::cipher::{block_padding::NoPadding, BlockModeDecrypt, KeyIvInit};
        let plain: Vec<u8> = (0..SETTINGS_SIZE as u16).map(|i| i as u8).collect();
        let ct = aes_cbc_encrypt(&plain);
        assert_eq!(ct.len(), SETTINGS_SIZE);
        assert_ne!(ct, plain, "ciphertext must differ from plaintext");
        let pt = cbc::Decryptor::<aes::Aes256>::new(&AES_KEY.into(), &AES_IV.into())
            .decrypt_padded_vec::<NoPadding>(&ct)
            .unwrap();
        assert_eq!(pt, plain, "AES-256-CBC must round-trip the settings block");
    }
}
