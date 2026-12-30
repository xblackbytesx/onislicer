// SPDX-License-Identifier: AGPL-3.0-or-later
//! SVG writer — a correct, dependency-free visual debug export.
//!
//! Each layer is emitted as a `<g>` group, stacked vertically into a "filmstrip" so you can eyeball
//! the cross-sections. Lit pixels are emitted as horizontal run rectangles (run-length, so a solid
//! layer is a handful of rects, not millions). Intended for small/medium models during development.

use crate::{EncodedLayer, FormatError, FormatWriter, LayerEncoder, PrintArtifactMeta};
use oni_slice::{runs, SlicedLayer};
use oni_types::FormatId;
use std::io::Write;

const GAP: u32 = 4;

pub struct SvgWriter {
    width: u32,
    height: u32,
    begun: bool,
}

impl Default for SvgWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl SvgWriter {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            begun: false,
        }
    }
}

impl FormatWriter for SvgWriter {
    fn id(&self) -> FormatId {
        FormatId::Svg
    }

    fn begin(&mut self, meta: &PrintArtifactMeta, out: &mut dyn Write) -> Result<(), FormatError> {
        self.width = meta.resolution.x;
        self.height = meta.resolution.y;
        self.begun = true;
        let total_h = (self.height + GAP) * meta.layer_count.max(1);
        write!(
            out,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" \
             viewBox=\"0 0 {w} {h}\">\n\
             <rect width=\"{w}\" height=\"{h}\" fill=\"#101014\"/>\n",
            w = self.width,
            h = total_h
        )?;
        Ok(())
    }

    fn encoder(&self) -> LayerEncoder {
        encode_group
    }

    fn write_encoded(
        &mut self,
        layer: EncodedLayer,
        out: &mut dyn Write,
    ) -> Result<(), FormatError> {
        out.write_all(&layer.data)?;
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn Write) -> Result<(), FormatError> {
        out.write_all(b"</svg>\n")?;
        Ok(())
    }
}

/// One layer as a group of rectangles, below the layers before it.
fn encode_group(layer: &SlicedLayer) -> Result<Vec<u8>, FormatError> {
    let mut out = Vec::new();
    let height = layer.bitmap.height;
    let w = layer.bitmap.width as usize;
    let y_off = layer.index * (height + GAP);
    writeln!(
        out,
        "<g id=\"layer-{idx}\" data-z-um=\"{z}\">",
        idx = layer.index,
        z = layer.z_um
    )?;
    for y in 0..height {
        let row = &layer.bitmap.pixels[y as usize * w..(y as usize + 1) * w];
        let mut x = 0u32;
        for run in runs(row) {
            if run.value != 0 {
                let v = run.value;
                write!(
                    out,
                    "<rect x=\"{x}\" y=\"{y}\" width=\"{wd}\" height=\"1\" \
                     fill=\"#{v:02x}{v:02x}{v:02x}\"/>",
                    x = x,
                    y = y_off + y,
                    wd = run.len,
                    v = v
                )?;
            }
            x += run.len;
        }
    }
    out.write_all(b"\n</g>\n")?;
    Ok(out)
}
