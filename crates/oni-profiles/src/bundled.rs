// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bundled profile data, embedded at compile time so it ships in native *and* wasm builds.

use crate::ProfileFile;

/// Elegoo Mars / Saturn / Jupiter printers, a couple of resins, and matched print profiles.
const ELEGOO_TOML: &str = include_str!("../profiles/elegoo.toml");

/// Parse the bundled profile set. Panics only if the embedded data is malformed, which is a
/// build-time programmer error caught by the `bundled_loads_and_resolves` test.
pub fn bundled_file() -> ProfileFile {
    toml::from_str(ELEGOO_TOML).expect("bundled elegoo.toml must parse")
}
