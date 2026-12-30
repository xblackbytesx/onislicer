// SPDX-License-Identifier: AGPL-3.0-or-later
//! NanoDLP writer — a ZIP package of 8-bit grayscale layer PNGs + JSON metadata.
//!
//! Layout (NanoDLP native):
//! ```text
//! out.nanodlp (ZIP)
//!   meta.json          program identity (well-defined)
//!   plate.json         job geometry          (schema loosely documented — best effort)
//!   info.json          aggregate stats        (best effort)
//!   profile.json       resin/exposure         (best effort)
//!   override.json      profile overrides ({})
//!   3d.png             200×100 preview
//!   1.png, 2.png, …    layer images (8-bit grayscale, 1-indexed, no padding)
//! ```
//!
//! ⚠️ The PNG layers + `meta.json` are the well-defined parts; the other JSON schemas are sparsely
//! documented, so **validate by importing into NanoDLP**. PNGs are stored uncompressed in the ZIP
//! (already deflate-compressed). Like CTB, layers are buffered and the archive is built in `finish`.

use crate::zipstream::ZipStream;
use crate::{EncodedLayer, FormatError, FormatWriter, LayerEncoder, PrintArtifactMeta};
use oni_types::FormatId;
use std::io::Write;

/// Streams the archive: the metadata entries go out in `begin` (everything they need, including
/// the layer count, is known by then), each layer's PNG goes out as it is sliced, and `finish`
/// writes only the central directory. It used to keep every PNG in memory and then build the whole
/// zip in a second buffer, so a print's entire output existed twice before a byte was written.
pub struct NanoDlpWriter {
    zip: Option<ZipStream>,
}

impl Default for NanoDlpWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl NanoDlpWriter {
    pub fn new() -> Self {
        Self { zip: None }
    }
}

impl FormatWriter for NanoDlpWriter {
    fn id(&self) -> FormatId {
        FormatId::NanoDlp
    }

    fn begin(&mut self, meta: &PrintArtifactMeta, out: &mut dyn Write) -> Result<(), FormatError> {
        let layers = meta.layer_count as usize;
        let mut zip = ZipStream::new();
        zip.add(out, "meta.json", meta_json().as_bytes())?;
        zip.add(out, "plate.json", plate_json(meta, layers).as_bytes())?;
        zip.add(out, "info.json", info_json(layers).as_bytes())?;
        zip.add(out, "profile.json", profile_json(meta).as_bytes())?;
        zip.add(out, "override.json", b"{}")?;
        let preview = encode_gray_png(200, 100, &vec![24u8; 200 * 100])?;
        zip.add(out, "3d.png", &preview)?;
        self.zip = Some(zip);
        Ok(())
    }

    fn encoder(&self) -> LayerEncoder {
        |layer| {
            let b = &layer.bitmap;
            encode_gray_png(b.width, b.height, &b.pixels)
        }
    }

    fn write_encoded(
        &mut self,
        layer: EncodedLayer,
        out: &mut dyn Write,
    ) -> Result<(), FormatError> {
        let zip = self
            .zip
            .as_mut()
            .expect("NanoDlpWriter::begin must be called before a layer is written");
        // NanoDLP numbers layers from 1.
        zip.add(out, &format!("{}.png", layer.index + 1), &layer.data)?;
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn Write) -> Result<(), FormatError> {
        let zip = self
            .zip
            .take()
            .expect("NanoDlpWriter::begin must be called before finish");
        zip.finish(out)?;
        Ok(())
    }
}

/// Encode an 8-bit grayscale PNG to bytes.
fn encode_gray_png(w: u32, h: u32, pixels: &[u8]) -> Result<Vec<u8>, FormatError> {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, w, h);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc
            .write_header()
            .map_err(|e| FormatError::Io(e.to_string()))?;
        writer
            .write_image_data(pixels)
            .map_err(|e| FormatError::Io(e.to_string()))?;
    }
    Ok(buf)
}

fn meta_json() -> String {
    serde_json::json!({
        "FormatVersion": 1,
        "Distro": "generic",
        "Program": "OniSlicer",
        "Version": env!("CARGO_PKG_VERSION"),
        "OS": std::env::consts::OS,
        "Arch": std::env::consts::ARCH,
        "Profile": false,
    })
    .to_string()
}

fn plate_json(meta: &PrintArtifactMeta, layers: usize) -> String {
    serde_json::json!({
        "LayerThickness": meta.layer_height_um as f32 / 1000.0,
        "LayerCount": layers,
        "ResolutionX": meta.resolution.x,
        "ResolutionY": meta.resolution.y,
        "PixelSizeX": meta.pixel_size_um.0,
        "PixelSizeY": meta.pixel_size_um.1,
    })
    .to_string()
}

fn info_json(layers: usize) -> String {
    serde_json::json!({
        "LayerCount": layers,
        "TotalSolidArea": 0.0,
        "LargestArea": 0.0,
        "SmallestArea": 0.0,
    })
    .to_string()
}

fn profile_json(meta: &PrintArtifactMeta) -> String {
    let s = &meta.settings;
    serde_json::json!({
        "LayerTime": (s.exposure.normal_s * 1000.0) as u32,        // ms
        "BottomLayerTime": (s.exposure.bottom_s * 1000.0) as u32,  // ms
        "BottomLayers": s.bottom_layers,
        "LayerThickness": meta.layer_height_um as f32 / 1000.0,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_profiles::{ExposureSettings, LiftSettings, PrintSettings};
    use oni_slice::LayerBitmap;
    use oni_slice::SlicedLayer;
    use oni_types::AntiAlias;
    use std::io::Cursor;
    use zip::ZipArchive;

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
            volume_mm3: 0.0,
            weight_g: 0.0,
            cost: 0.0,
            previews: Vec::new(),
            printer,
            settings,
        }
    }

    #[test]
    fn nanodlp_zip_structure() {
        let mut w = NanoDlpWriter::new();
        let m = sample_meta(2);
        let mut sink = Vec::new();
        w.begin(&m, &mut sink).unwrap();
        for i in 0..2u32 {
            let mut bmp = LayerBitmap::new(8, 4);
            bmp.fill_span(0, 0, 7, 255);
            w.write_layer(
                &SlicedLayer {
                    index: i,
                    z_um: (i + 1) * 50,
                    bitmap: bmp,
                },
                &mut sink,
            )
            .unwrap();
        }
        w.finish(&mut sink).unwrap();

        let mut archive = ZipArchive::new(Cursor::new(sink)).unwrap();
        assert!(archive.by_name("meta.json").is_ok());
        assert!(archive.by_name("3d.png").is_ok());
        assert!(archive.by_name("1.png").is_ok());
        assert!(archive.by_name("2.png").is_ok());
        assert!(archive.by_name("3.png").is_err());

        // The first layer PNG must decode to the bitmap size.
        let mut f = archive.by_name("1.png").unwrap();
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut f, &mut bytes).unwrap();
        let decoder = png::Decoder::new(Cursor::new(bytes));
        let reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().width, 8);
        assert_eq!(reader.info().height, 4);
    }
}
