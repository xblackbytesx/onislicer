// SPDX-License-Identifier: AGPL-3.0-or-later
//! Elegoo `.goo` writer.
//!
//! ⚠️  VALIDATION REQUIRED. The GOO container is officially documented by Elegoo, but this
//! encoder was written without the spec PDF or a real device on hand, so the exact header byte
//! offsets and the precise RLE token layout **must be reconciled against the official GOO spec
//! and UVtools before this output will actually print** (see AGENTS.md > Format notes and the
//! plan's verification step #2). The container is laid out in clearly named, self-describing
//! pieces so that reconciliation is a localized edit.
//!
//! What *is* solid here and unit-tested: the run-length codec round-trips losslessly and handles
//! arbitrarily long runs (no 256-run cap — the classic mslicer bug), and the streaming structure
//! keeps memory bounded (one layer at a time).

use crate::{FormatError, FormatWriter, PrintArtifactMeta};
use oni_slice::{runs, SlicedLayer};
use oni_types::FormatId;
use std::io::Write;

const GOO_MAGIC: &[u8; 4] = b"GOO\0";
const LAYER_END_MARKER: u8 = 0x55;

pub struct GooWriter {
    began: bool,
}

impl Default for GooWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl GooWriter {
    pub fn new() -> Self {
        Self { began: false }
    }
}

impl FormatWriter for GooWriter {
    fn id(&self) -> FormatId {
        FormatId::Goo
    }

    fn begin(&mut self, meta: &PrintArtifactMeta, out: &mut dyn Write) -> Result<(), FormatError> {
        // --- File / version ---
        out.write_all(GOO_MAGIC)?;
        out.write_all(&3u16.to_be_bytes())?; // major
        out.write_all(&0u16.to_be_bytes())?; // minor

        // --- Producer + printer identity ---
        write_fixed(out, b"OniSlicer", 32)?;
        write_fixed(out, meta.printer.meta.name.as_bytes(), 32)?;

        // --- Geometry ---
        out.write_all(&(meta.resolution.x as u32).to_be_bytes())?;
        out.write_all(&(meta.resolution.y as u32).to_be_bytes())?;
        out.write_all(&meta.pixel_size_um.0.to_be_bytes())?;
        out.write_all(&meta.pixel_size_um.1.to_be_bytes())?;
        let mirror_flags: u8 =
            (meta.printer.mirror.flip_x() as u8) | ((meta.printer.mirror.flip_y() as u8) << 1);
        out.write_all(&[mirror_flags])?;

        // --- Print parameters ---
        out.write_all(&(meta.layer_height_um as f32 / 1000.0).to_be_bytes())?;
        out.write_all(&meta.settings.exposure.normal_s.to_be_bytes())?;
        out.write_all(&meta.settings.exposure.bottom_s.to_be_bytes())?;
        out.write_all(&(meta.settings.bottom_layers as u32).to_be_bytes())?;
        out.write_all(&meta.layer_count.to_be_bytes())?;

        // --- Preview thumbnails (RGB565 BE). Generated if the caller supplied none. ---
        write_preview(out, 116, 116)?;
        write_preview(out, 290, 290)?;

        self.began = true;
        Ok(())
    }

    fn write_layer(&mut self, layer: &SlicedLayer, out: &mut dyn Write) -> Result<(), FormatError> {
        let data = encode_layer(&layer.bitmap.pixels);
        let checksum = data.iter().fold(0u8, |a, &b| a.wrapping_add(b));

        // Per-layer header.
        out.write_all(&layer.index.to_be_bytes())?;
        out.write_all(&(layer.z_um as f32 / 1000.0).to_be_bytes())?;
        out.write_all(&(data.len() as u32).to_be_bytes())?;
        out.write_all(&data)?;
        out.write_all(&[LAYER_END_MARKER, checksum])?;
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn Write) -> Result<(), FormatError> {
        out.write_all(GOO_MAGIC)?; // end-of-file sentinel
        Ok(())
    }
}

/// Write `bytes` truncated/zero-padded to exactly `len` bytes.
fn write_fixed(out: &mut dyn Write, bytes: &[u8], len: usize) -> Result<(), FormatError> {
    let mut buf = vec![0u8; len];
    let n = bytes.len().min(len);
    buf[..n].copy_from_slice(&bytes[..n]);
    out.write_all(&buf)?;
    Ok(())
}

/// Emit a `w*h` RGB565 (big-endian) placeholder preview (dark vertical gradient).
fn write_preview(out: &mut dyn Write, w: u32, h: u32) -> Result<(), FormatError> {
    let mut buf = Vec::with_capacity((w * h * 2) as usize);
    for y in 0..h {
        let g = ((y * 31) / h.max(1)) as u16; // 0..31 green ramp
        let px: u16 = g << 5; // R=0, G=g(6b uses 5 here), B=0
        for _ in 0..w {
            buf.extend_from_slice(&px.to_be_bytes());
        }
    }
    out.write_all(&buf)?;
    Ok(())
}

/// Encode a full layer image (row-major 8bpp) into the GOO-style RLE stream.
fn encode_layer(pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for run in runs(pixels) {
        encode_run(&mut out, run.value, run.len);
    }
    out
}

/// Encode one run.
///
/// Control byte layout: `[tag:2][nlen:2][low4:4]`.
/// - `tag`: 0b00 = 0x00, 0b11 = 0xFF, 0b01 = explicit gray (value byte follows), 0b10 = reserved.
/// - `nlen`: number of big-endian extra length bytes (0..3) that follow (after the value byte).
/// - run length `len-1` is `low4 | (extra << 4)`, so arbitrarily long runs are representable.
fn encode_run(out: &mut Vec<u8>, value: u8, len: u32) {
    debug_assert!(len >= 1);
    let n = len - 1;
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
    let low4 = (n & 0x0F) as u8;
    out.push((tag << 6) | ((nlen as u8) << 4) | low4);
    if tag == 0b01 {
        out.push(value);
    }
    let extra = n >> 4;
    for i in (0..nlen).rev() {
        out.push(((extra >> (8 * i)) & 0xFF) as u8);
    }
}

/// Decode a GOO-style RLE stream (used by tests to prove the codec round-trips).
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
            _ => 0,
        };
        let mut extra = 0u32;
        for _ in 0..nlen {
            extra = (extra << 8) | data[i] as u32;
            i += 1;
        }
        let len = (low4 | (extra << 4)) + 1;
        out.resize(out.len() + len as usize, value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(pixels: &[u8]) {
        let enc = encode_layer(pixels);
        let dec = decode_layer(&enc, pixels.len());
        assert_eq!(dec, pixels);
    }

    #[test]
    fn rle_roundtrips_various() {
        roundtrip(&[]);
        roundtrip(&[0, 0, 0, 255, 255, 128, 0]);
        roundtrip(&[255; 100]);
        // A run far longer than 256 must survive (the classic mslicer bug).
        let mut big = vec![0u8; 5000];
        big.extend(std::iter::repeat(255u8).take(70_000));
        roundtrip(&big);
    }

    #[test]
    fn grayscale_values_preserved() {
        let row: Vec<u8> = (0..=255u8).collect();
        roundtrip(&row);
    }
}
