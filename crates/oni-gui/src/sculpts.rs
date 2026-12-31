// SPDX-License-Identifier: AGPL-3.0-or-later
//! The models that come with the app, to try it with.
//!
//! Unlike the shapes they are files, because they are sculpted (`site/tools/oni.py` and
//! `daruma.py`) and not made of one simple surface. They are read like any 3MF a user opens.

use oni_geo::Mesh;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sculpt {
    /// Our mascot, about 57 mm tall.
    Oni,
    /// A Japanese doll for luck, about 49 mm tall. It stands without supports.
    Daruma,
}

impl Sculpt {
    pub const ALL: [Sculpt; 2] = [Sculpt::Oni, Sculpt::Daruma];

    pub fn name(self) -> &'static str {
        match self {
            Sculpt::Oni => "Oni",
            Sculpt::Daruma => "Daruma",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Sculpt::Oni => "Our mascot, a model to try things with",
            Sculpt::Daruma => {
                "A Japanese doll for luck. Fill in one eye when you set yourself a goal, and the \
                 other when you reach it. Prints without supports."
            }
        }
    }

    /// Millimeters, facing the front of the plate.
    pub fn mesh(self) -> Mesh {
        let file: &[u8] = match self {
            Sculpt::Oni => include_bytes!("../assets/oni.3mf"),
            Sculpt::Daruma => include_bytes!("../assets/daruma.3mf"),
        };
        let parts = oni_project::import_3mf(std::io::Cursor::new(file));
        let parts = parts.expect("a bundled model is a valid 3MF");
        parts.into_iter().next().expect("one part").mesh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first model many people see has to be one without defects.
    #[test]
    fn the_sculpts_are_clean_models() {
        for (sculpt, tall) in [(Sculpt::Oni, 57.0), (Sculpt::Daruma, 49.0)] {
            let asset = oni_scene::MeshAsset::new(sculpt.mesh());
            assert!(asset.health.is_clean(), "{sculpt:?}: {:?}", asset.health);
            assert!((asset.size_mm.z - tall).abs() < 1.0, "{}", asset.size_mm);
        }
    }

    /// Its hint promises that it prints as it stands: nothing in it starts in the air, or is loose
    /// or sealed off.
    #[test]
    fn the_daruma_prints_without_supports() {
        let mut e = oni_scene::Editor::new();
        e.set_print_grid(Some(oni_scene::PrintGrid {
            pixel_um: (19.0, 24.0),
            layer_height_um: 50,
            plate_origin_mm: glam::Vec2::ZERO,
        }));
        let at = oni_scene::Placement::default();
        let id = e.add_mesh("Daruma", Sculpt::Daruma.mesh(), at).unwrap();
        e.run_to_completion();
        assert_eq!(e.islands(id).unwrap().islands, []);
        let voids = e.scene().get(id).unwrap().voids().unwrap();
        assert!(voids.traps.is_empty() && voids.cups.is_empty(), "{voids:?}");
    }
}
