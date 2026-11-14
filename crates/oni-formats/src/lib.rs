// SPDX-License-Identifier: AGPL-3.0-or-later
//! Output-format encoders.
//!
//! Encoders implement the **streaming** [`FormatWriter`] trait: `begin` (header) → `write_layer`
//! (one layer at a time) → `finish` (footer). This lets the slice driver pipe layers straight
//! through with bounded memory.
//!
//! v1 ships [`goo::GooWriter`] (Elegoo) and [`svg::SvgWriter`] (visual debug). `.ctb` and
//! NanoDLP land in Phase 2 behind the same trait.

pub mod ctb;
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
    #[error("format `{0:?}` is not implemented yet")]
    Unsupported(FormatId),
}

impl From<std::io::Error> for FormatError {
    fn from(e: std::io::Error) -> Self {
        FormatError::Io(e.to_string())
    }
}

/// A streaming output-format encoder.
pub trait FormatWriter {
    fn id(&self) -> FormatId;

    /// Write the file header (and any preview images) from `meta`.
    fn begin(&mut self, meta: &PrintArtifactMeta, out: &mut dyn Write) -> Result<(), FormatError>;

    /// Encode and append one layer. Called in order, index 0..layer_count.
    fn write_layer(&mut self, layer: &SlicedLayer, out: &mut dyn Write) -> Result<(), FormatError>;

    /// Write the file footer / finalize.
    fn finish(&mut self, out: &mut dyn Write) -> Result<(), FormatError>;
}

/// Construct a writer for the given format. New formats register here.
pub fn writer_for(id: FormatId) -> Result<Box<dyn FormatWriter>, FormatError> {
    match id {
        FormatId::Goo => Ok(Box::new(goo::GooWriter::new())),
        FormatId::Ctb => Ok(Box::new(ctb::CtbWriter::new())),
        FormatId::CtbEncrypted => Ok(Box::new(ctb_encrypted::CtbEncryptedWriter::new())),
        FormatId::NanoDlp => Ok(Box::new(nanodlp::NanoDlpWriter::new())),
        FormatId::Svg => Ok(Box::new(svg::SvgWriter::new())),
    }
}

/// Formats that have a v1 encoder.
pub fn supported_formats() -> &'static [FormatId] {
    &[
        FormatId::Goo,
        FormatId::Ctb,
        FormatId::CtbEncrypted,
        FormatId::NanoDlp,
        FormatId::Svg,
    ]
}
