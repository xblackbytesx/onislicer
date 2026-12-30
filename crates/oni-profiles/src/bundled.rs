// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bundled profile data, embedded at compile time so it ships in native *and* wasm builds.
//!
//! One TOML file per brand (printers + resins + matched prints), all merged into a single
//! [`ProfileFile`]. Adding a brand = drop a `.toml` next to these and add one `include_str!` line.

use crate::ProfileFile;

/// Elegoo Mars / Saturn / Jupiter printers + Elegoo resins + matched prints.
const ELEGOO_TOML: &str = include_str!("../profiles/elegoo.toml");
/// Phrozen Sonic 8K printers (ChiTu/Chitubox `.ctb`).
const PHROZEN_TOML: &str = include_str!("../profiles/phrozen.toml");
/// EPAX printers that read the encrypted Chitubox `.ctb`.
const EPAX_TOML: &str = include_str!("../profiles/epax.toml");
/// Anycubic resins (generic — Anycubic printers use the unsupported Photon Workshop format).
const ANYCUBIC_TOML: &str = include_str!("../profiles/anycubic.toml");
/// SUNLU resins (generic).
const SUNLU_TOML: &str = include_str!("../profiles/sunlu.toml");
/// Siraya Tech resins (generic).
const SIRAYATECH_TOML: &str = include_str!("../profiles/sirayatech.toml");

const BUNDLED: &[(&str, &str)] = &[
    ("elegoo.toml", ELEGOO_TOML),
    ("phrozen.toml", PHROZEN_TOML),
    ("epax.toml", EPAX_TOML),
    ("anycubic.toml", ANYCUBIC_TOML),
    ("sunlu.toml", SUNLU_TOML),
    ("sirayatech.toml", SIRAYATECH_TOML),
];

/// Parse + concatenate the bundled profile set. Panics only if embedded data is malformed, which is
/// a build-time programmer error caught by the `bundled_loads_and_resolves` test.
pub fn bundled_file() -> ProfileFile {
    let mut out = ProfileFile::default();
    for (name, toml_str) in BUNDLED {
        let f: ProfileFile = toml::from_str(toml_str)
            .unwrap_or_else(|e| panic!("bundled profile `{name}` must parse: {e}"));
        out.printers.extend(f.printers);
        out.resins.extend(f.resins);
        out.prints.extend(f.prints);
    }
    out
}
