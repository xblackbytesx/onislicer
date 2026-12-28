// SPDX-License-Identifier: AGPL-3.0-or-later
//! The oni, our mascot, as a model to try the app with.
//!
//! Unlike the shapes it is a file, because it is sculpted (`site/tools/oni.py`) and not made of
//! one simple surface. It is read like any 3MF a user opens.

use oni_geo::Mesh;

pub const NAME: &str = "Oni";

/// Millimeters, facing the front of the plate. About 57 mm tall.
pub fn mesh() -> Mesh {
    let file = std::io::Cursor::new(include_bytes!("../assets/oni.3mf"));
    let parts = oni_project::import_3mf(file).expect("the bundled oni is a valid 3MF");
    parts.into_iter().next().expect("one part").mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first model many people see has to be one without defects.
    #[test]
    fn the_oni_is_a_clean_model() {
        let asset = oni_scene::MeshAsset::new(mesh());
        assert!(asset.health.is_clean(), "{:?}", asset.health);
        assert!((50.0..65.0).contains(&asset.size_mm.z), "{}", asset.size_mm);
    }
}
