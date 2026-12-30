// SPDX-License-Identifier: AGPL-3.0-or-later
//! Output-format encoders.
//!
//! Encoders implement the **streaming** [`FormatWriter`] trait: `begin` (header) → `write_layer`
//! (one layer at a time) → `finish` (footer). This lets the slice driver pipe layers straight
//! through with bounded memory. Turning a layer's pixels into the bytes of a format is a plain
//! function ([`FormatWriter::encoder`]), so the driver can do that part on every core.
//!
//! `.goo` (Elegoo), plain and encrypted `.ctb` (ChiTu boards), NanoDLP, and `.svg` for looking at
//! the layers. [`goo_read`] reads `.goo` files back, for inspecting and comparing them.

pub mod ctb;
mod ctb_common;
pub mod ctb_encrypted;
pub mod goo;
pub mod goo_read;
pub mod nanodlp;
pub mod svg;
mod zipstream;

use oni_profiles::{PrintSettings, PrinterProfile};
use oni_slice::SlicedLayer;
use oni_types::{FormatId, Resolution};
use std::io::Write;

/// A preview/thumbnail image (RGBA8 source pixels; encoders convert to their own pixel format).
#[derive(Debug, Clone)]
pub struct PreviewImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The shared intermediate every encoder consumes. Built by `oni-core` from the resolved
/// printer + print settings. `layer_count` is filled in once the driver knows it.
#[derive(Debug, Clone)]
pub struct PrintArtifactMeta {
    pub printer: PrinterProfile,
    pub settings: PrintSettings,
    pub resolution: Resolution,
    pub pixel_size_um: (f32, f32),
    pub layer_height_um: u32,
    pub layer_count: u32,
    /// Cured-resin usage for the file's own header fields — what the printer shows on its display
    /// before you start the job.
    ///
    /// Unlike the print time, these **cannot** be derived from the settings: they need the scene's
    /// geometry (and, for weight and cost, the resin's density and price). So they're carried here
    /// rather than computed in the writer. **`0` means "unknown"**, which is what these fields mean
    /// in the formats themselves — it's better to write a zero than to invent a number.
    pub volume_mm3: f32,
    pub weight_g: f32,
    pub cost: f32,
    pub previews: Vec<PreviewImage>,
}

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("i/o error: {0}")]
    Io(String),
    #[error("the file would be larger than 4 GB, which this format cannot hold; use thicker layers or fewer objects")]
    TooLarge,
}

impl From<std::io::Error> for FormatError {
    fn from(e: std::io::Error) -> Self {
        FormatError::Io(e.to_string())
    }
}

/// A layer's pixels as the bytes of a format.
pub type LayerEncoder = fn(&SlicedLayer) -> Result<Vec<u8>, FormatError>;

/// A layer on its way into a file, its pixels already encoded.
#[derive(Debug, Clone)]
pub struct EncodedLayer {
    pub index: u32,
    pub z_um: u32,
    pub data: Vec<u8>,
}

impl EncodedLayer {
    pub fn new(layer: &SlicedLayer, encoder: LayerEncoder) -> Result<Self, FormatError> {
        Ok(Self {
            index: layer.index,
            z_um: layer.z_um,
            data: encoder(layer)?,
        })
    }
}

/// A streaming output-format encoder.
pub trait FormatWriter {
    fn id(&self) -> FormatId;

    /// Write the file header (and any preview images) from `meta`.
    fn begin(&mut self, meta: &PrintArtifactMeta, out: &mut dyn Write) -> Result<(), FormatError>;

    /// How this format stores a layer's pixels. Only the layer decides the result, so this may run on
    /// any thread and in any order.
    fn encoder(&self) -> LayerEncoder;

    /// Append one layer, encoded by [`encoder`](Self::encoder). Called in order, index 0..layer_count.
    fn write_encoded(
        &mut self,
        layer: EncodedLayer,
        out: &mut dyn Write,
    ) -> Result<(), FormatError>;

    /// Encode and append one layer.
    fn write_layer(&mut self, layer: &SlicedLayer, out: &mut dyn Write) -> Result<(), FormatError> {
        let encoded = EncodedLayer::new(layer, self.encoder())?;
        self.write_encoded(encoded, out)
    }

    /// Write the file footer / finalize.
    fn finish(&mut self, out: &mut dyn Write) -> Result<(), FormatError>;
}

/// Construct a writer for the given format. New formats register here.
pub fn writer_for(id: FormatId) -> Box<dyn FormatWriter> {
    match id {
        FormatId::Goo => Box::new(goo::GooWriter::new()),
        FormatId::Ctb => Box::new(ctb::CtbWriter::new()),
        FormatId::CtbEncrypted => Box::new(ctb_encrypted::CtbEncryptedWriter::new()),
        FormatId::NanoDlp => Box::new(nanodlp::NanoDlpWriter::new()),
        FormatId::Svg => Box::new(svg::SvgWriter::new()),
    }
}
