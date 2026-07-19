// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small, dependency-light value types shared across the whole OniSlicer workspace.
//!
//! This crate sits at the bottom of the dependency DAG so that higher crates
//! (`oni-geo`, `oni-slice`, `oni-profiles`, `oni-formats`) can all share these
//! types without creating cycles. It must stay `wasm32`-clean (serde only).

use serde::{Deserialize, Serialize};

/// Pixel dimensions of a printer's light-engine (LCD/DLP) area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub x: u32,
    pub y: u32,
}

impl Resolution {
    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }

    /// Total number of pixels in one layer.
    pub const fn pixel_count(&self) -> u64 {
        self.x as u64 * self.y as u64
    }
}

/// Optical flip applied by the printer's panel. Models must be mirrored to match so the
/// physical print isn't a mirror image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mirror {
    #[default]
    None,
    X,
    Y,
    Both,
}

impl Mirror {
    pub const fn flip_x(self) -> bool {
        matches!(self, Mirror::X | Mirror::Both)
    }
    pub const fn flip_y(self) -> bool {
        matches!(self, Mirror::Y | Mirror::Both)
    }
}

/// Output file formats OniSlicer can write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatId {
    /// Elegoo `.goo`.
    Goo,
    /// Chitubox `.ctb`, unencrypted (magic `0x12FD0086`, v2).
    Ctb,
    /// Chitubox `.ctb`, encrypted "CBT" container (magic `0x12FD0107`, v4). Same extension as
    /// [`FormatId::Ctb`]; required by newer ChiTu-board printers that reject unencrypted files.
    CtbEncrypted,
    /// NanoDLP archive (Phase 2).
    NanoDlp,
    /// Vector `.svg` (visual debug).
    Svg,
}

impl FormatId {
    /// File extension without the leading dot.
    pub const fn extension(self) -> &'static str {
        match self {
            FormatId::Goo => "goo",
            FormatId::Ctb => "ctb",
            FormatId::CtbEncrypted => "ctb",
            FormatId::NanoDlp => "nanodlp",
            FormatId::Svg => "svg",
        }
    }

    /// Parse from a file extension (case-insensitive, with or without leading dot). `.ctb` is
    /// ambiguous (encrypted and unencrypted share it) and resolves to the unencrypted
    /// [`FormatId::Ctb`]; pick [`FormatId::CtbEncrypted`] explicitly for the encrypted container.
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "goo" => Some(FormatId::Goo),
            "ctb" => Some(FormatId::Ctb),
            "nanodlp" => Some(FormatId::NanoDlp),
            "svg" => Some(FormatId::Svg),
            _ => None,
        }
    }

    /// Human-facing name.
    pub const fn display_name(self) -> &'static str {
        match self {
            FormatId::Goo => "Elegoo (.goo)",
            FormatId::Ctb => "Chitubox (.ctb)",
            FormatId::CtbEncrypted => "Chitubox encrypted (.ctb)",
            FormatId::NanoDlp => "NanoDLP",
            FormatId::Svg => "SVG (vector)",
        }
    }
}

/// Anti-aliasing strategy used when rasterizing a layer.
///
/// `LayerBitmap` is always 8bpp; `None` simply produces hard 0/255 edges, while
/// `Grayscale` supersamples and box-downsamples to 8-bit edge coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AntiAlias {
    #[default]
    None,
    /// Supersample each axis by `samples` (e.g. 2, 4, 8) then downsample to coverage.
    Grayscale { samples: u8 },
}

impl AntiAlias {
    /// Per-axis supersampling factor (1 when AA is disabled).
    pub const fn factor(self) -> u32 {
        match self {
            AntiAlias::None => 1,
            AntiAlias::Grayscale { samples } => {
                if samples == 0 {
                    1
                } else {
                    samples as u32
                }
            }
        }
    }
}

/// Convenience: microns per millimetre.
pub const UM_PER_MM: f32 = 1000.0;

/// Convert a length in micrometres to millimetres.
#[inline]
pub fn um_to_mm(um: u32) -> f32 {
    um as f32 / UM_PER_MM
}

/// Convert a length in millimetres to (rounded) micrometres.
#[inline]
pub fn mm_to_um(mm: f32) -> u32 {
    (mm * UM_PER_MM).round().max(0.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_extension_roundtrip() {
        // Unambiguous formats round-trip exactly; `.ctb` is shared, so parsing it back yields a
        // format with the same extension (the unencrypted default) rather than the same variant.
        for f in [FormatId::Goo, FormatId::NanoDlp, FormatId::Svg] {
            assert_eq!(FormatId::from_extension(f.extension()), Some(f));
        }
        for f in [FormatId::Ctb, FormatId::CtbEncrypted] {
            assert_eq!(
                FormatId::from_extension(f.extension()).unwrap().extension(),
                f.extension()
            );
        }
        assert_eq!(FormatId::from_extension("ctb"), Some(FormatId::Ctb));
        assert_eq!(FormatId::from_extension(".GOO"), Some(FormatId::Goo));
        assert_eq!(FormatId::from_extension("stl"), None);
    }

    #[test]
    fn mirror_flips() {
        assert!(Mirror::Both.flip_x() && Mirror::Both.flip_y());
        assert!(!Mirror::None.flip_x() && !Mirror::None.flip_y());
    }

    #[test]
    fn aa_factor() {
        assert_eq!(AntiAlias::None.factor(), 1);
        assert_eq!(AntiAlias::Grayscale { samples: 4 }.factor(), 4);
        assert_eq!(AntiAlias::Grayscale { samples: 0 }.factor(), 1);
    }

    #[test]
    fn unit_conversions() {
        assert_eq!(mm_to_um(0.05), 50);
        assert!((um_to_mm(50) - 0.05).abs() < 1e-6);
    }
}
