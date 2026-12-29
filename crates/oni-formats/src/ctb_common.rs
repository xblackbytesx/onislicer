// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the plain and the encrypted CTB writers share.

use crate::{FormatError, PrintArtifactMeta};

/// Both containers address everything in the file with 32-bit offsets. Refuse a file that does
/// not fit: written anyway, its offsets would wrap and the printer would read the wrong layers.
pub(crate) fn check_size(total: usize) -> Result<(), FormatError> {
    match u32::try_from(total) {
        Ok(_) => Ok(()),
        Err(_) => Err(FormatError::TooLarge),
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

/// Whether the file declares its layers mirrored (1) or not (0). Like the flags in a `.goo` header it
/// is a label, copied from what other slicers write for the same machine; it changes no pixel.
pub(crate) fn projector_type(printer: &oni_profiles::PrinterProfile) -> u32 {
    let declared = printer.file_mirror.unwrap_or(printer.mirror);
    u32::from(declared != oni_types::Mirror::None)
}

// ---- little-endian writers ----
pub(crate) fn u16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn u64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn f32(b: &mut Vec<u8>, v: f32) {
    b.extend_from_slice(&v.to_le_bytes());
}
pub(crate) fn zeros(b: &mut Vec<u8>, n: usize) {
    b.extend(std::iter::repeat_n(0u8, n));
}

// ---- RLE15 (preview image), solid color ----

fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    (((r as u16) >> 3) << 11) | (((g as u16) >> 2) << 5) | ((b as u16) >> 3)
}

/// A solid-color preview encoded as RLE15 runs (run flag = bit 5 of the RGB565 word).
pub(crate) fn encode_rle15_solid(w: u32, h: u32) -> Vec<u8> {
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

    #[test]
    fn a_file_past_32_bit_offsets_is_refused() {
        assert!(check_size(u32::MAX as usize).is_ok());
        assert!(matches!(
            check_size(u32::MAX as usize + 1),
            Err(FormatError::TooLarge)
        ));
    }

    /// Every printer here that reads `.ctb` is declared mirrored by UVtools, and so by us.
    #[test]
    fn ctb_printers_are_declared_mirrored() {
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let mut printer = reg.printer("elegoo/mars-3").unwrap().clone();
        assert_eq!(projector_type(&printer), 1);
        printer.file_mirror = None;
        assert_eq!(projector_type(&printer), 0);
        assert_eq!(
            projector_type(reg.printer("phrozen/sonic-mini-8k").unwrap()),
            1
        );
    }
}
