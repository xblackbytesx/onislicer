// SPDX-License-Identifier: AGPL-3.0-or-later
//! Elegoo `.goo` **reader**: the mirror image of [`crate::goo`]'s writer, for inspecting files from
//! any slicer (ours, Lychee, CHITUBOX) and comparing them field by field.
//!
//! Files are untrusted input. Every read is bounds-checked and malformed data comes back as a
//! [`GooReadError`], never a panic. Beyond parsing, decoding a layer verifies the two things a
//! printer silently depends on: the RLE checksum, and that the runs cover **exactly** width ×
//! height pixels (the reference encoder notes that firmware decodes into uninitialised memory, so a
//! short layer prints whatever was in the buffer before).

use oni_slice::LayerBitmap;
use oni_types::Resolution;

/// Size of the two RGB565 previews plus their delimiters, between the level fields and the
/// geometry block.
const PREVIEWS_BYTES: usize = (116 * 116 + 290 * 290) * 2 + 2 * 2;
const LAYER_START_MARKER: u8 = 0x55;

#[derive(Debug, thiserror::Error)]
pub enum GooReadError {
    #[error("not a .goo file (bad version/magic)")]
    NotGoo,
    #[error("file is truncated at byte {0}")]
    Truncated(usize),
    #[error("layer {layer}: {reason}")]
    Layer { layer: u32, reason: String },
}

/// Everything in the fixed header that matters for printing, in file order.
#[derive(Debug, Clone, PartialEq)]
pub struct GooHeader {
    pub software: String,
    pub software_version: String,
    pub printer_name: String,
    pub anti_aliasing: u16,
    pub layer_count: u32,
    pub resolution: Resolution,
    pub mirror_x: bool,
    pub mirror_y: bool,
    pub build_mm: [f32; 3],
    pub layer_height_mm: f32,
    pub exposure_s: f32,
    /// `true` = the individual waits below are used; `false` = the single `turn_off_s`.
    pub delay_mode_waits: bool,
    pub turn_off_s: f32,
    /// `[before lift, after lift, after retract]` for the bottom layers, then for the rest.
    pub bottom_waits_s: [f32; 3],
    pub waits_s: [f32; 3],
    pub bottom_exposure_s: f32,
    pub bottom_layers: u32,
    /// `[distance mm, speed]` for the bottom lift, normal lift, bottom retract, normal retract.
    pub bottom_lift: [f32; 2],
    pub lift: [f32; 2],
    pub bottom_retract: [f32; 2],
    pub retract: [f32; 2],
    pub printing_time_s: u32,
    pub volume_mm3: f32,
    pub weight_g: f32,
    pub price: f32,
    pub header_size: u32,
    pub grey_scale_level: bool,
    pub transition_layers: u16,
}

/// One layer's parameter record (what the machine executes for that layer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GooLayerRecord {
    pub z_mm: f32,
    pub exposure_s: f32,
    pub off_time_s: f32,
    /// `[before lift, after lift, after retract]`.
    pub waits_s: [f32; 3],
    pub lift_distance_mm: f32,
    pub lift_speed: f32,
    pub retract_distance_mm: f32,
    pub retract_speed: f32,
    pub pwm: u16,
    /// Byte range of the RLE data (marker and checksum excluded) in the file.
    data_start: usize,
    data_len: usize,
    checksum: u8,
}

/// A parsed `.goo`: header + every layer record. Layer images are decoded on demand
/// ([`Self::layer_bitmap`]) so inspecting a 1 GB file doesn't hold 1000 bitmaps.
pub struct GooFile<'a> {
    bytes: &'a [u8],
    pub header: GooHeader,
    pub layers: Vec<GooLayerRecord>,
}

/// Bounds-checked big-endian cursor.
struct Cursor<'a> {
    b: &'a [u8],
    o: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], GooReadError> {
        let end = self.o.checked_add(n).filter(|&e| e <= self.b.len());
        let end = end.ok_or(GooReadError::Truncated(self.o))?;
        let s = &self.b[self.o..end];
        self.o = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, GooReadError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, GooReadError> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, GooReadError> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, GooReadError> {
        Ok(f32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32s<const N: usize>(&mut self) -> Result<[f32; N], GooReadError> {
        let mut out = [0.0; N];
        for v in &mut out {
            *v = self.f32()?;
        }
        Ok(out)
    }
    fn string(&mut self, n: usize) -> Result<String, GooReadError> {
        let raw = self.take(n)?;
        let end = raw.iter().position(|&c| c == 0).unwrap_or(n);
        Ok(String::from_utf8_lossy(&raw[..end]).trim().to_string())
    }
}

impl<'a> GooFile<'a> {
    /// Parse the header and every layer record. Layer *data* is located but not decoded.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, GooReadError> {
        if bytes.len() < 12 || &bytes[..4] != b"V3.0" {
            return Err(GooReadError::NotGoo);
        }
        let mut c = Cursor { b: bytes, o: 12 };
        let software = c.string(32)?;
        let software_version = c.string(24)?;
        c.take(24)?; // file time
        let printer_name = c.string(32)?;
        c.take(32 + 32)?; // printer type, profile name
        let anti_aliasing = c.u16()?;
        c.take(2 + 2 + PREVIEWS_BYTES)?; // gray level, blur level, previews
        let layer_count = c.u32()?;
        let resolution = Resolution::new(u32::from(c.u16()?), u32::from(c.u16()?));
        let (mirror_x, mirror_y) = (c.u8()? != 0, c.u8()? != 0);
        let build_mm = c.f32s::<3>()?;
        let layer_height_mm = c.f32()?;
        let exposure_s = c.f32()?;
        let delay_mode_waits = c.u8()? != 0;
        let turn_off_s = c.f32()?;
        let bottom_waits_s = c.f32s::<3>()?;
        let waits_s = c.f32s::<3>()?;
        let bottom_exposure_s = c.f32()?;
        let bottom_layers = c.u32()?;
        let bottom_lift = c.f32s::<2>()?;
        let lift = c.f32s::<2>()?;
        let bottom_retract = c.f32s::<2>()?;
        let retract = c.f32s::<2>()?;
        c.take(8 * 4 + 2 * 2 + 1)?; // second lift/retract, light PWMs, advance mode
        let printing_time_s = c.u32()?;
        let [volume_mm3, weight_g, price] = c.f32s::<3>()?;
        c.take(8)?; // price unit
        let header_size = c.u32()?;
        let grey_scale_level = c.u8()? != 0;
        let transition_layers = c.u16()?;
        let header = GooHeader {
            software,
            software_version,
            printer_name,
            anti_aliasing,
            layer_count,
            resolution,
            mirror_x,
            mirror_y,
            build_mm,
            layer_height_mm,
            exposure_s,
            delay_mode_waits,
            turn_off_s,
            bottom_waits_s,
            waits_s,
            bottom_exposure_s,
            bottom_layers,
            bottom_lift,
            lift,
            bottom_retract,
            retract,
            printing_time_s,
            volume_mm3,
            weight_g,
            price,
            header_size,
            grey_scale_level,
            transition_layers,
        };

        // Layers start at the declared header size (every slicer we have seen writes 195,477). It
        // may not point back into the fields just read.
        let header_end = c.o;
        c.o = header_size as usize;
        if c.o < header_end || c.o > bytes.len() {
            return Err(GooReadError::Truncated(c.o));
        }
        // A hostile count can't inflate this: each layer needs >= 70 bytes of file.
        let mut layers = Vec::with_capacity((layer_count as usize).min(bytes.len() / 70));
        for index in 0..layer_count {
            c.u16()?; // pause flag
            c.f32()?; // pause z
            let z_mm = c.f32()?;
            let exposure_s = c.f32()?;
            let off_time_s = c.f32()?;
            let waits_s = c.f32s::<3>()?;
            let [lift_distance_mm, lift_speed] = c.f32s::<2>()?;
            c.take(8)?; // second lift
            let [retract_distance_mm, retract_speed] = c.f32s::<2>()?;
            c.take(8)?; // second retract
            let pwm = c.u16()?;
            c.take(2)?; // delimiter
            let len = c.u32()? as usize;
            if len < 2 {
                return Err(GooReadError::Layer {
                    layer: index,
                    reason: format!("data length {len} is shorter than marker + checksum"),
                });
            }
            if c.u8()? != LAYER_START_MARKER {
                return Err(GooReadError::Layer {
                    layer: index,
                    reason: "missing 0x55 layer start marker".into(),
                });
            }
            let data_start = c.o;
            c.take(len - 2)?;
            let checksum = c.u8()?;
            c.take(2)?; // delimiter
            layers.push(GooLayerRecord {
                z_mm,
                exposure_s,
                off_time_s,
                waits_s,
                lift_distance_mm,
                lift_speed,
                retract_distance_mm,
                retract_speed,
                pwm,
                data_start,
                data_len: len - 2,
                checksum,
            });
        }
        Ok(Self {
            bytes,
            header,
            layers,
        })
    }

    /// Decode layer `index` into a bitmap, verifying its checksum and that it covers exactly
    /// width × height pixels.
    pub fn layer_bitmap(&self, index: usize) -> Result<LayerBitmap, GooReadError> {
        let rec = self.layers.get(index).ok_or(GooReadError::Layer {
            layer: index as u32,
            reason: "no such layer".into(),
        })?;
        let data = &self.bytes[rec.data_start..rec.data_start + rec.data_len];
        let layer = index as u32;
        let err = |reason: String| GooReadError::Layer { layer, reason };
        let sum = !data.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        if sum != rec.checksum {
            return Err(err(format!(
                "checksum {:#04x} does not match the data ({sum:#04x})",
                rec.checksum
            )));
        }
        let Resolution { x: w, y: h } = self.header.resolution;
        let total = w as usize * h as usize;
        let mut bmp = LayerBitmap::new(w, h);
        let (mut pos, mut last, mut i) = (0usize, 0u8, 0usize);
        let byte = |i: usize| {
            data.get(i)
                .copied()
                .ok_or_else(|| err("RLE ends mid-chunk".into()))
        };
        while i < data.len() {
            let head = data[i];
            i += 1;
            let (value, len) = match head >> 6 {
                0b10 => {
                    let len = if head & 0x10 != 0 {
                        i += 1;
                        byte(i - 1)? as usize
                    } else {
                        1
                    };
                    let d = head & 0x0F;
                    let v = if head & 0x20 != 0 {
                        last.checked_sub(d)
                    } else {
                        last.checked_add(d)
                    };
                    (
                        v.ok_or_else(|| err("diff chunk leaves the 0..255 range".into()))?,
                        len,
                    )
                }
                tag => {
                    let value = match tag {
                        0b00 => 0x00,
                        0b11 => 0xFF,
                        _ => {
                            i += 1;
                            byte(i - 1)?
                        }
                    };
                    let mut extra = 0usize;
                    for _ in 0..(head >> 4) & 0x03 {
                        extra = (extra << 8) | byte(i)? as usize;
                        i += 1;
                    }
                    (value, (head & 0x0F) as usize | (extra << 4))
                }
            };
            last = value;
            let end = pos + len;
            if end > total {
                return Err(err(format!("runs overflow the {w}×{h} panel")));
            }
            if value != 0 {
                bmp.pixels[pos..end].fill(value);
            }
            pos = end;
        }
        if pos != total {
            return Err(err(format!(
                "runs cover {pos} of {total} pixels: the rest would print whatever was in the buffer"
            )));
        }
        Ok(bmp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goo::HEADER_SIZE;
    use crate::{FormatWriter, PrintArtifactMeta};
    use oni_slice::SlicedLayer;

    fn written_file(pixels: Vec<Vec<u8>>, w: u32, h: u32) -> (Vec<u8>, PrintArtifactMeta) {
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let printer = reg.printer("elegoo/saturn-4-ultra").unwrap().clone();
        let settings = reg
            .resin("sunlu/abs-like-black-saturn4ultra-35")
            .unwrap()
            .base;
        let meta = PrintArtifactMeta {
            resolution: Resolution::new(w, h),
            pixel_size_um: printer.pixel_size(),
            printer,
            settings,
            layer_height_um: settings.layer_height_um,
            layer_count: pixels.len() as u32,
            volume_mm3: 123.0,
            weight_g: 0.1,
            cost: 0.0,
            previews: Vec::new(),
        };
        let mut out = Vec::new();
        let mut wr = crate::goo::GooWriter::new();
        wr.begin(&meta, &mut out).unwrap();
        for (index, px) in pixels.into_iter().enumerate() {
            let mut bitmap = LayerBitmap::new(w, h);
            bitmap.pixels = px;
            let layer = SlicedLayer {
                index: index as u32,
                z_um: (index as u32 + 1) * 35,
                bitmap,
            };
            wr.write_layer(&layer, &mut out).unwrap();
        }
        wr.finish(&mut out).unwrap();
        (out, meta)
    }

    /// Our own output reads back exactly: header, every layer record, every pixel.
    #[test]
    fn reads_back_what_the_writer_wrote() {
        let (w, h) = (16, 8);
        let mut layers = Vec::new();
        for k in 0..12u8 {
            let px: Vec<u8> = (0..w * h)
                .map(|i| ((i as u8).wrapping_mul(k) | 1) & 0xF7)
                .collect();
            layers.push(px);
        }
        let (bytes, meta) = written_file(layers.clone(), w, h);
        let f = GooFile::parse(&bytes).unwrap();
        assert_eq!(f.header.software, "OniSlicer");
        assert_eq!(f.header.layer_count, 12);
        assert_eq!(f.header.resolution, Resolution::new(w, h));
        // The Saturn 4 Ultra declares what Lychee's proven file declares.
        assert!(!f.header.mirror_x && f.header.mirror_y);
        assert_eq!(f.header.bottom_waits_s, [3.0, 0.0, 3.0]);
        assert_eq!(f.header.waits_s, [0.5, 0.0, 1.0]);
        assert_eq!(f.header.volume_mm3, 123.0);
        for (i, px) in layers.iter().enumerate() {
            let rec = f.layers[i];
            assert_eq!(
                rec.exposure_s,
                meta.settings.layer_exposure_seconds(i as u32)
            );
            assert_eq!(f.layer_bitmap(i).unwrap().pixels, *px, "layer {i}");
        }
    }

    /// Damage is reported, never panics: a flipped data byte fails the checksum, and truncation is
    /// caught wherever it lands.
    #[test]
    fn damaged_files_are_errors_not_panics() {
        let (mut bytes, _) = written_file(vec![vec![255u8; 128], vec![0u8; 128]], 16, 8);
        let first_data = GooFile::parse(&bytes).unwrap().layers[0].data_start;
        bytes[first_data] ^= 0x01;
        let f = GooFile::parse(&bytes).unwrap();
        assert!(f.layer_bitmap(0).is_err(), "checksum must catch the flip");
        for cut in [0, 11, 500, HEADER_SIZE + 10, bytes.len() - 20] {
            let r = GooFile::parse(&bytes[..cut]);
            assert!(r.is_err(), "truncated at {cut} must not parse");
        }
    }

    /// A layer whose runs stop short of the panel is flagged: firmware would print stale memory.
    #[test]
    fn a_short_layer_is_flagged() {
        let (bytes, _) = written_file(vec![vec![0u8; 128]], 16, 8);
        let mut f = GooFile::parse(&bytes).unwrap();
        // Pretend the panel is one row taller than the runs cover.
        f.header.resolution = Resolution::new(16, 9);
        let e = f.layer_bitmap(0).unwrap_err().to_string();
        assert!(e.contains("cover 128 of 144"), "{e}");
    }
}
