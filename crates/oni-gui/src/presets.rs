//! Support presets: the built-in Light, Medium and Heavy, and the user's own. The user's live
//! in the app settings, not in a project, so they are there in every project. A project keeps
//! the numbers, never a preset name, so it opens the same where the presets are missing.

use oni_geo::support::{SupportShape, SupportStrength};

/// The longest preset name, in characters.
pub const MAX_NAME: usize = 40;

/// A preset name being typed: a new preset (Save as) or a new name for one (Rename).
#[derive(Clone, Debug, PartialEq)]
pub struct Naming {
    pub text: String,
    /// The user's preset being renamed; `None` saves the current shape as a new preset.
    pub renaming: Option<String>,
}

/// One of the user's presets.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UserPreset {
    pub name: String,
    pub shape: SupportShape,
}

/// The user's presets, in the order they were made.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SupportPresets {
    pub mine: Vec<UserPreset>,
}

/// A preset, built-in or the user's.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PresetRef {
    Builtin(SupportStrength),
    Mine(String),
}

impl PresetRef {
    pub fn name(&self) -> &str {
        match self {
            PresetRef::Builtin(s) => s.label(),
            PresetRef::Mine(n) => n,
        }
    }

    pub fn is_mine(&self) -> bool {
        matches!(self, PresetRef::Mine(_))
    }
}

/// How an object's support shape stands against the presets.
#[derive(Clone, Debug, PartialEq)]
pub enum PresetState {
    /// Exactly this preset.
    Is(PresetRef),
    /// Started from this preset and changed since.
    Modified(PresetRef),
    /// Matches no preset and came from none that still exists.
    Custom,
}

impl PresetState {
    /// The picker's text: "Medium · built-in", "my-tips", "my-tips · modified", "Custom".
    pub fn label(&self) -> String {
        match self {
            PresetState::Is(r @ PresetRef::Builtin(_)) => format!("{} · built-in", r.name()),
            PresetState::Is(r) => r.name().to_string(),
            PresetState::Modified(r) => format!("{} · modified", r.name()),
            PresetState::Custom => "Custom".to_string(),
        }
    }

    /// The name of the preset these sizes are or started from.
    pub fn origin_name(&self) -> Option<String> {
        match self {
            PresetState::Is(r) | PresetState::Modified(r) => Some(r.name().to_string()),
            PresetState::Custom => None,
        }
    }

    /// The preset is one of the user's own.
    pub fn is_mine(&self) -> bool {
        matches!(
            self,
            PresetState::Is(PresetRef::Mine(_)) | PresetState::Modified(PresetRef::Mine(_))
        )
    }
}

impl SupportPresets {
    /// The user's presets as read from the settings: sizes clamped, blank and repeated names
    /// dropped.
    pub fn cleaned(self) -> Self {
        let mut out = SupportPresets::default();
        for p in self.mine {
            let name = tidy(&p.name);
            if name_problem_in(&out, &name, None).is_none() {
                out.mine.push(UserPreset {
                    name,
                    shape: p.shape.clamped(),
                });
            }
        }
        out
    }

    pub fn shape(&self, r: &PresetRef) -> Option<SupportShape> {
        match r {
            PresetRef::Builtin(s) => Some(SupportShape::builtin(*s)),
            PresetRef::Mine(n) => self.mine.iter().find(|p| &p.name == n).map(|p| p.shape),
        }
    }

    pub fn exists(&self, r: &PresetRef) -> bool {
        self.shape(r).is_some()
    }

    /// Every preset: the built-ins, then the user's.
    pub fn all(&self) -> impl Iterator<Item = PresetRef> + '_ {
        SupportStrength::ALL
            .into_iter()
            .map(PresetRef::Builtin)
            .chain(self.mine.iter().map(|p| PresetRef::Mine(p.name.clone())))
    }

    /// Where `shape` stands, given the preset it was last set from (`origin`, if known). The
    /// origin wins when it still matches, so a preset saved with built-in sizes keeps its name.
    pub fn state(&self, shape: &SupportShape, origin: Option<&PresetRef>) -> PresetState {
        let live = origin.filter(|r| self.exists(r));
        if let Some(r) = live {
            if self.shape(r).is_some_and(|s| s.same(shape)) {
                return PresetState::Is(r.clone());
            }
        }
        if let Some(r) = self
            .all()
            .find(|r| self.shape(r).is_some_and(|s| s.same(shape)))
        {
            return PresetState::Is(r);
        }
        match live {
            Some(r) => PresetState::Modified(r.clone()),
            None => PresetState::Custom,
        }
    }

    /// Why `name` cannot name a new preset (or `renaming` one), or `None` when it can.
    pub fn name_problem(&self, name: &str, renaming: Option<&str>) -> Option<&'static str> {
        name_problem_in(self, &tidy(name), renaming)
    }

    /// Store `shape` as the user's preset `name`, replacing one of that name.
    pub fn save(&mut self, name: &str, shape: SupportShape) -> PresetRef {
        let name = tidy(name);
        match self.mine.iter_mut().find(|p| p.name == name) {
            Some(p) => p.shape = shape,
            None => self.mine.push(UserPreset {
                name: name.clone(),
                shape,
            }),
        }
        PresetRef::Mine(name)
    }

    /// Rename one of the user's presets. False when there is none of that name.
    pub fn rename(&mut self, from: &str, to: &str) -> bool {
        let to = tidy(to);
        match self.mine.iter_mut().find(|p| p.name == from) {
            Some(p) => {
                p.name = to;
                true
            }
            None => false,
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.mine.retain(|p| p.name != name);
    }
}

/// A name as stored: trimmed, inner runs of space kept as typed.
pub fn tidy(name: &str) -> String {
    name.trim().to_string()
}

fn name_problem_in(
    presets: &SupportPresets,
    name: &str,
    renaming: Option<&str>,
) -> Option<&'static str> {
    if name.is_empty() {
        return Some("Give the preset a name.");
    }
    if name.chars().count() > MAX_NAME {
        return Some("That name is too long.");
    }
    if SupportStrength::ALL
        .iter()
        .any(|s| s.label().eq_ignore_ascii_case(name))
    {
        return Some("That is the name of a built-in preset.");
    }
    let taken = presets
        .mine
        .iter()
        .any(|p| p.name.eq_ignore_ascii_case(name) && Some(p.name.as_str()) != renaming);
    taken.then_some("You already have a preset of that name.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tips() -> SupportShape {
        SupportShape {
            tip_length_mm: 2.7,
            ..SupportShape::builtin(SupportStrength::Light)
        }
    }

    #[test]
    fn built_ins_are_recognized_and_changes_show_as_modified() {
        let p = SupportPresets::default();
        let medium = SupportShape::builtin(SupportStrength::Medium);
        let is_medium = PresetState::Is(PresetRef::Builtin(SupportStrength::Medium));
        assert_eq!(p.state(&medium, None), is_medium);
        assert_eq!(is_medium.label(), "Medium · built-in");
        let changed = SupportShape {
            pillar_radius_mm: 0.7,
            ..medium
        };
        assert_eq!(p.state(&changed, None), PresetState::Custom);
        let from = PresetRef::Builtin(SupportStrength::Medium);
        let modified = p.state(&changed, Some(&from));
        assert_eq!(modified, PresetState::Modified(from));
        assert_eq!(modified.label(), "Medium · modified");
    }

    #[test]
    fn saving_overwriting_renaming_and_removing_mine() {
        let mut p = SupportPresets::default();
        assert!(p.name_problem("  ", None).is_some());
        assert!(
            p.name_problem("light", None).is_some(),
            "built-in names are taken"
        );
        assert!(p.name_problem(&"x".repeat(MAX_NAME + 1), None).is_some());
        let r = p.save(" my-perfect-tips ", tips());
        assert_eq!(r, PresetRef::Mine("my-perfect-tips".into()));
        assert_eq!(p.state(&tips(), None), PresetState::Is(r.clone()));
        assert!(p.name_problem("My-Perfect-Tips", None).is_some());
        assert!(p
            .name_problem("my-perfect-tips", Some("my-perfect-tips"))
            .is_none());

        // Tweak, then overwrite: the preset follows, the state is exact again.
        let better = SupportShape {
            contact_depth_mm: 0.2,
            ..tips()
        };
        assert_eq!(p.state(&better, Some(&r)), PresetState::Modified(r.clone()));
        p.save("my-perfect-tips", better);
        assert_eq!(p.mine.len(), 1, "overwritten, not added");
        assert_eq!(p.state(&better, Some(&r)), PresetState::Is(r.clone()));

        assert!(p.rename("my-perfect-tips", "fine"));
        assert!(!p.exists(&r));
        assert_eq!(
            p.state(&better, None),
            PresetState::Is(PresetRef::Mine("fine".into()))
        );
        p.remove("fine");
        assert_eq!(p.state(&better, Some(&r)), PresetState::Custom);
    }

    #[test]
    fn a_preset_with_built_in_sizes_keeps_its_own_name() {
        let mut p = SupportPresets::default();
        let heavy = SupportShape::builtin(SupportStrength::Heavy);
        let r = p.save("big", heavy);
        assert_eq!(p.state(&heavy, Some(&r)), PresetState::Is(r));
        assert_eq!(
            p.state(&heavy, None),
            PresetState::Is(PresetRef::Builtin(SupportStrength::Heavy))
        );
    }

    #[test]
    fn stored_presets_survive_and_bad_ones_are_dropped() {
        let mut p = SupportPresets::default();
        p.save("a", tips());
        let text = serde_json::to_string(&p).unwrap();
        let back: SupportPresets = serde_json::from_str(&text).unwrap();
        assert_eq!(back.clone().cleaned(), p);

        let messy = SupportPresets {
            mine: vec![
                UserPreset {
                    name: "a".into(),
                    shape: tips(),
                },
                UserPreset {
                    name: "A".into(),
                    shape: tips(),
                },
                UserPreset {
                    name: " ".into(),
                    shape: tips(),
                },
                UserPreset {
                    name: "Heavy".into(),
                    shape: tips(),
                },
            ],
        };
        assert_eq!(messy.cleaned().mine.len(), 1);
    }
}
