// SPDX-License-Identifier: AGPL-3.0-or-later
//! Resins as the user thinks of them: one entry per bottle, holding a table of settings.
//!
//! The right exposure depends on three things at once: the resin, the printer's light engine,
//! and the layer height. Storing it on one record per combination (a [`ResinProfile`]) makes one
//! bottle show up many times over: twelve entries for a single grey resin across five printers
//! and two layer heights. Here the bottle is one [`Resin`], and each combination is a
//! [`SettingsRow`] inside it. The user picks a printer, a resin and a layer height; the row is
//! *found*, not picked, and [`Resolved`] says which one it was and how far to trust it.
//!
//! **Staging.** The stored schema is still the per-combination [`ResinProfile`], which the
//! current desktop app edits directly. This module is a view over it ([`resins_from_profiles`]
//! groups profiles into bottles), so both run side by side until the app is replaced; then the
//! stored schema becomes this one and the bundled files are rewritten to match.

use crate::{PrintSettings, ProfileId, ProfileSource, Provenance, ResinProfile};
use std::collections::BTreeMap;

/// One resin product: the bottle.
#[derive(Clone, Debug, PartialEq)]
pub struct Resin {
    pub id: ProfileId,
    /// The product name, without any printer or layer height in it.
    pub name: String,
    /// Compact token for filenames (`sunlu-abs-black`).
    pub short_name: String,
    pub vendor: String,
    pub material: String,
    pub color: Option<String>,
    /// g/ml; `0` = unknown.
    pub density_g_ml: f32,
    /// Per litre in the user's currency; `0` = unknown.
    pub price_per_liter: f32,
    /// Every known combination, best first within each (printer, layer height).
    pub rows: Vec<SettingsRow>,
}

/// Print settings for this resin at one layer height, for one printer or for any.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsRow {
    /// The printer these numbers were tuned on; `None` = generic.
    pub printer: Option<ProfileId>,
    /// How far the numbers can be trusted.
    pub provenance: Provenance,
    /// Who shipped the row (bundled, community, the user).
    pub source: ProfileSource,
    /// The stored profile this row is, for editing it and for referring to it from a project.
    pub profile: ProfileId,
    pub settings: PrintSettings,
}

impl SettingsRow {
    pub fn layer_height_um(&self) -> u32 {
        self.settings.layer_height_um
    }

    /// Ordering among rows for the same printer and layer height: the user's own row beats a
    /// community one beats a bundled one; within that, better-grounded numbers first.
    fn rank(&self) -> (u8, u8) {
        let source = match self.source {
            ProfileSource::User => 0,
            ProfileSource::Community => 1,
            ProfileSource::Bundled => 2,
        };
        let provenance = match self.provenance {
            Provenance::Measured => 0,
            Provenance::Verified => 1,
            Provenance::Published => 2,
            Provenance::Community => 3,
            Provenance::VendorRange => 4,
            Provenance::Derived => 5,
            Provenance::Unknown => 6,
        };
        (source, provenance)
    }
}

/// How the row in use relates to the selected printer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowMatch {
    /// Tuned on the selected printer.
    Tuned,
    /// A generic row: not tuned on any particular printer.
    Generic,
    /// Tuned on a *different* printer, used because this resin has nothing closer at this layer
    /// height. Exposure differs between light engines; treat it as a starting point only.
    Borrowed(ProfileId),
}

/// The settings found for a printer, resin and layer height, and where they came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved<'a> {
    pub row: &'a SettingsRow,
    pub matched: RowMatch,
}

impl Resolved<'_> {
    /// Whether an exposure test is advisable before a long print with these settings.
    pub fn needs_test(&self) -> bool {
        self.row.provenance.needs_test() || matches!(self.matched, RowMatch::Borrowed(_))
    }

    /// One line saying which row is in use and how good it is, for display next to the pickers:
    /// `Tuned for this printer · community-proven`. `printer_name` resolves a printer id to its
    /// display name, for the borrowed case.
    pub fn describe(&self, printer_name: impl Fn(&ProfileId) -> Option<String>) -> String {
        let origin = match &self.matched {
            RowMatch::Tuned => "Tuned for this printer".to_string(),
            RowMatch::Generic => "Generic".to_string(),
            RowMatch::Borrowed(id) => format!(
                "Borrowed from {}",
                printer_name(id).unwrap_or_else(|| id.0.clone())
            ),
        };
        format!("{origin} · {}", self.row.provenance.label())
    }
}

impl Resin {
    /// The settings to use on `printer` at `layer_height_um`: a row tuned on that printer if
    /// there is one, else a generic row, else one borrowed from another printer. `None` when the
    /// resin has no row at that layer height at all.
    pub fn resolve(&self, printer: &str, layer_height_um: u32) -> Option<Resolved<'_>> {
        let at = |m: fn(&SettingsRow, &str) -> bool| {
            // `rows` is sorted best first, so the first hit is the best one.
            self.rows
                .iter()
                .find(|r| r.layer_height_um() == layer_height_um && m(r, printer))
        };
        if let Some(row) = at(|r, p| r.printer.as_ref().is_some_and(|id| id.0 == p)) {
            return Some(Resolved {
                row,
                matched: RowMatch::Tuned,
            });
        }
        if let Some(row) = at(|r, _| r.printer.is_none()) {
            return Some(Resolved {
                row,
                matched: RowMatch::Generic,
            });
        }
        at(|_, _| true).map(|row| Resolved {
            row,
            matched: RowMatch::Borrowed(row.printer.clone().expect("not generic, so tuned")),
        })
    }

    /// Every layer height this resin has settings for, ascending.
    pub fn layer_heights(&self) -> Vec<u32> {
        let mut h: Vec<u32> = self.rows.iter().map(SettingsRow::layer_height_um).collect();
        h.sort_unstable();
        h.dedup();
        h
    }

    /// The layer height to start from on `printer` when the user has not chosen one, or the one
    /// they had is not available here.
    ///
    /// Stays as close as possible to `preferred_um` (the height in use before a printer or resin
    /// switch), since a changed layer height changes the print far more visibly than a changed
    /// exposure. Ties go to the height with the better match for this printer.
    pub fn nearest_layer_height(&self, printer: &str, preferred_um: u32) -> Option<u32> {
        self.layer_heights().into_iter().min_by_key(|&h| {
            let quality = match self.resolve(printer, h).map(|r| r.matched) {
                Some(RowMatch::Tuned) => 0,
                Some(RowMatch::Generic) => 1,
                _ => 2,
            };
            (h.abs_diff(preferred_um), quality, h)
        })
    }

    /// The row stored as `profile`, if it belongs to this resin.
    /// True for a bottle the user made: every row is theirs, so there is no original under it.
    pub fn is_users(&self) -> bool {
        self.rows.iter().all(|r| r.source == ProfileSource::User)
    }

    pub fn row_for_profile(&self, profile: &str) -> Option<&SettingsRow> {
        self.rows.iter().find(|r| r.profile.0 == profile)
    }
}

/// Group stored per-combination profiles into bottles.
///
/// Profiles belong to the same bottle when they share a `short_name`: that is what the field
/// already means (it names the product, never a setting). The bottle takes its id from its
/// shortest profile id (the plain 50 µm generic entry in the bundled set) and its name from the
/// part of a profile name before the ` — ` that introduces the variant.
///
/// A third-party profile with no `short_name` falls back to a slug of its full name, so it
/// groups with nothing and becomes a resin with a single row: correct, if less tidy.
pub fn resins_from_profiles<'a>(
    profiles: impl IntoIterator<Item = &'a ResinProfile>,
) -> Vec<Resin> {
    let mut groups: BTreeMap<String, Vec<&ResinProfile>> = BTreeMap::new();
    for p in profiles {
        groups.entry(p.meta.short_name()).or_default().push(p);
    }
    let mut out: Vec<Resin> = groups
        .into_iter()
        .map(|(short_name, mut members)| {
            // The representative: shortest id, then alphabetical, so the choice is stable.
            members.sort_by(|a, b| {
                (a.meta.id.0.len(), &a.meta.id.0).cmp(&(b.meta.id.0.len(), &b.meta.id.0))
            });
            let head = members[0];
            let first_known = |f: fn(&ResinProfile) -> f32| {
                members
                    .iter()
                    .map(|m| f(m))
                    .find(|v| *v > 0.0)
                    .unwrap_or(0.0)
            };
            let mut rows: Vec<SettingsRow> = members
                .iter()
                .map(|m| SettingsRow {
                    printer: m.tuned_for.clone(),
                    provenance: m.provenance,
                    source: m.meta.source,
                    profile: m.meta.id.clone(),
                    settings: m.base,
                })
                .collect();
            rows.sort_by(|a, b| {
                (
                    a.layer_height_um(),
                    &a.printer.as_ref().map(|p| &p.0),
                    a.rank(),
                    &a.profile.0,
                )
                    .cmp(&(
                        b.layer_height_um(),
                        &b.printer.as_ref().map(|p| &p.0),
                        b.rank(),
                        &b.profile.0,
                    ))
            });
            Resin {
                id: head.meta.id.clone(),
                name: product_name(&head.meta.name),
                short_name,
                vendor: head.vendor.clone(),
                material: head.material.clone(),
                color: head.color.clone(),
                density_g_ml: first_known(|m| m.density_g_ml),
                price_per_liter: first_known(|m| m.price_per_liter),
                rows,
            }
        })
        .collect();
    out.sort_by(|a, b| (&a.vendor, &a.name).cmp(&(&b.vendor, &b.name)));
    out
}

/// `"Elegoo Standard Grey — Saturn 4 Ultra · 35 µm"` → `"Elegoo Standard Grey"`.
fn product_name(profile_name: &str) -> String {
    let base = profile_name.split(" — ").next().unwrap_or(profile_name);
    // A forked copy carries the app's "(custom)" marker; that names the row, not the product.
    base.trim_end_matches("(custom)").trim().to_string()
}

/// The id of the user's own settings row for a bottle on a printer at a layer height.
///
/// Always longer than the bottle's own id, which is what keeps the bottle's id (the shortest id
/// among its rows) from changing when the user saves a row.
fn user_row_id(resin: &ProfileId, printer: &ProfileId, layer_height_um: u32) -> ProfileId {
    let printer = crate::slugify(printer.0.rsplit('/').next().unwrap_or(&printer.0));
    ProfileId(format!("{}/mine-{printer}-{layer_height_um}", resin.0))
}

impl crate::ProfileRegistry {
    /// Save `settings` as **the user's own row** for this bottle on this printer, at the layer
    /// height the settings carry. It takes over from whatever row was in use there (a user's row
    /// beats a community one beats a bundled one) and leaves that row untouched, so removing it
    /// brings the original back. Saving again replaces it. Returns the row's profile id.
    pub fn set_user_row(
        &mut self,
        resin: &Resin,
        printer: &ProfileId,
        settings: PrintSettings,
        provenance: Provenance,
    ) -> Result<ProfileId, crate::ProfileError> {
        let id = user_row_id(&resin.id, printer, settings.layer_height_um);
        let invalid = |reason: String| crate::ProfileError::Invalid {
            kind: "resin",
            id: id.0.clone(),
            reason,
        };
        settings.validate().map_err(invalid)?;
        // A row that is already the user's, and already the one in use here, is changed where it
        // is: a bottle the user made has no original underneath to keep.
        let in_use = resin
            .resolve(&printer.0, settings.layer_height_um)
            .filter(|f| f.row.source == ProfileSource::User)
            .filter(|f| !matches!(f.matched, RowMatch::Borrowed(_)))
            .and_then(|f| self.resin(&f.row.profile.0))
            .cloned();
        if let Some(mut profile) = in_use {
            profile.provenance = provenance;
            profile.base = settings;
            let id = profile.meta.id.clone();
            self.upsert_resin(profile);
            return Ok(id);
        }
        let mut profile = self
            .resin(&resin.id.0)
            .ok_or_else(|| crate::ProfileError::NotFound(resin.id.0.clone()))?
            .clone();
        let printer_name = self
            .printer(&printer.0)
            .map_or_else(|| printer.0.clone(), |p| p.meta.name.clone());
        profile.meta.id = id.clone();
        // " — " ends the product name (see `product_name`), so the bottle keeps its name.
        profile.meta.name = format!(
            "{} — {printer_name} · {} µm (yours)",
            resin.name, settings.layer_height_um
        );
        profile.meta.short_name = Some(resin.short_name.clone());
        profile.meta.source = ProfileSource::User;
        profile.meta.author = String::new();
        profile.meta.revision = 0;
        profile.tuned_for = Some(printer.clone());
        profile.provenance = provenance;
        profile.base = settings;
        self.upsert_resin(profile);
        Ok(id)
    }

    /// Remove a row the user saved, so the row it stood in for is in use again. Returns false,
    /// and removes nothing, for anything that is not the user's.
    pub fn remove_user_row(&mut self, profile: &ProfileId) -> bool {
        let users = self
            .resin(&profile.0)
            .is_some_and(|r| r.meta.source == ProfileSource::User);
        if users {
            self.remove_resin(&profile.0);
        }
        users
    }

    /// Add a bottle of the user's own, named `name`, with a copy of `template`'s settings (for
    /// `printer`, at each layer height the template has) as its starting rows. The rows are
    /// generic and unverified: nobody has printed this resin with them yet. Returns its id.
    pub fn add_bottle(
        &mut self,
        name: &str,
        vendor: &str,
        template: &Resin,
        printer: &str,
    ) -> Result<ProfileId, crate::ProfileError> {
        let name = name.trim();
        let slug = crate::slugify(name);
        let invalid = |reason: &str| crate::ProfileError::Invalid {
            kind: "resin",
            id: slug.clone(),
            reason: reason.to_string(),
        };
        if slug.is_empty() {
            return Err(invalid("a resin needs a name"));
        }
        // Unique among bottles: the short name is what groups rows into a bottle.
        let taken: Vec<String> = self.resins().map(|r| r.meta.short_name()).collect();
        let short = (1..)
            .map(|n| {
                if n == 1 {
                    slug.clone()
                } else {
                    format!("{slug}-{n}")
                }
            })
            .find(|s| !taken.contains(s))
            .expect("an unbounded range");
        let head = self
            .resin(&template.id.0)
            .ok_or_else(|| crate::ProfileError::NotFound(template.id.0.clone()))?
            .clone();
        let id = ProfileId(format!("user/{short}"));
        for (i, um) in template.layer_heights().into_iter().enumerate() {
            let Some(found) = template.resolve(printer, um) else {
                continue;
            };
            let mut p = head.clone();
            // The first row carries the bottle's id; the others are longer, so it stays the head.
            p.meta.id = if i == 0 {
                id.clone()
            } else {
                ProfileId(format!("{}/{um}", id.0))
            };
            p.meta.name = format!("{name} — {um} µm");
            p.meta.short_name = Some(short.clone());
            p.meta.source = ProfileSource::User;
            p.meta.author = String::new();
            p.meta.revision = 0;
            p.vendor = vendor.trim().to_string();
            p.tuned_for = None;
            p.provenance = Provenance::Unknown;
            p.density_g_ml = template.density_g_ml;
            p.price_per_liter = 0.0;
            p.base = found.row.settings;
            self.upsert_resin(p);
        }
        if self.resin(&id.0).is_none() {
            return Err(invalid("the template has no settings to start from"));
        }
        Ok(id)
    }

    /// Remove a bottle the user made, rows and details. Refused (false) while any of its rows
    /// is not the user's: a bundled bottle cannot be deleted, only its user rows taken back.
    pub fn remove_bottle(&mut self, resin: &Resin) -> bool {
        let mine = !resin.rows.is_empty() && resin.is_users();
        if mine {
            for row in &resin.rows {
                self.remove_resin(&row.profile.0);
            }
            self.set_bottle_details(crate::BottleDetails {
                short_name: resin.short_name.clone(),
                ..Default::default()
            });
        }
        mine
    }

    /// A bottle as a file others can import: its rows and the user's details for it.
    pub fn export_bottle(&self, resin: &Resin) -> Result<String, crate::ProfileError> {
        let file = crate::ProfileFile {
            resins: resin
                .rows
                .iter()
                .filter_map(|r| self.resin(&r.profile.0).cloned())
                .collect(),
            bottles: self
                .bottle_details(&resin.short_name)
                .cloned()
                .into_iter()
                .collect(),
            ..Default::default()
        };
        toml::to_string_pretty(&file).map_err(|e| crate::ProfileError::Serialize(e.to_string()))
    }

    /// The printer as it was shipped, when the one in the registry is the user's changed copy.
    pub fn original_printer(&self, id: &str) -> Option<crate::PrinterProfile> {
        let changed = self
            .printer(id)
            .is_some_and(|p| p.meta.source == ProfileSource::User);
        // Asked every frame by the library window: parse the bundled profiles once.
        static BUNDLED: std::sync::OnceLock<crate::ProfileRegistry> = std::sync::OnceLock::new();
        changed
            .then(|| BUNDLED.get_or_init(Self::with_bundled).printer(id).cloned())
            .flatten()
    }

    /// Save a printer as the user's. Under the id of a bundled printer it stands in for that one
    /// (see [`Self::reset_printer`]); under a new id it is a printer of the user's own.
    pub fn save_user_printer(
        &mut self,
        mut printer: crate::PrinterProfile,
    ) -> Result<(), crate::ProfileError> {
        printer
            .validate()
            .map_err(|reason| crate::ProfileError::Invalid {
                kind: "printer",
                id: printer.meta.id.0.clone(),
                reason,
            })?;
        printer.meta.source = ProfileSource::User;
        self.upsert_printer(printer);
        Ok(())
    }

    /// Undo the user's changes to a bundled printer. False when there is no original to go
    /// back to.
    pub fn reset_printer(&mut self, id: &str) -> bool {
        match self.original_printer(id) {
            Some(original) => {
                self.upsert_printer(original);
                true
            }
            None => false,
        }
    }

    /// Add a printer of the user's own as a copy of `template` under a new name. Returns its id.
    pub fn add_printer_like(
        &mut self,
        template: &crate::PrinterProfile,
        name: &str,
    ) -> Result<ProfileId, crate::ProfileError> {
        let name = name.trim();
        let slug = crate::slugify(name);
        if slug.is_empty() {
            return Err(crate::ProfileError::Invalid {
                kind: "printer",
                id: slug,
                reason: "a printer needs a name".to_string(),
            });
        }
        let id = (1..)
            .map(|n| {
                if n == 1 {
                    format!("user/{slug}")
                } else {
                    format!("user/{slug}-{n}")
                }
            })
            .find(|id| self.printer(id).is_none())
            .expect("an unbounded range");
        let mut p = template.clone();
        p.meta.id = ProfileId(id.clone());
        p.meta.name = name.to_string();
        p.meta.short_name = None;
        p.meta.author = String::new();
        p.meta.revision = 0;
        self.save_user_printer(p)?;
        Ok(ProfileId(id))
    }

    /// Remove a printer of the user's own. Refused (false) for a bundled printer and for the
    /// user's changed copy of one, which is reset instead.
    pub fn remove_user_printer(&mut self, id: &str) -> bool {
        let mine = self
            .printer(id)
            .is_some_and(|p| p.meta.source == ProfileSource::User)
            && self.original_printer(id).is_none();
        if mine {
            self.remove_printer(id);
        }
        mine
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProfileRegistry;

    fn bundled() -> Vec<Resin> {
        ProfileRegistry::with_bundled().resins_by_bottle()
    }

    fn find<'a>(resins: &'a [Resin], id: &str) -> &'a Resin {
        resins
            .iter()
            .find(|r| r.id.0 == id)
            .unwrap_or_else(|| panic!("no resin {id}"))
    }

    /// The point of the exercise: one bottle is one entry, however many combinations it has.
    #[test]
    fn a_bottle_is_one_resin_with_many_rows() {
        let reg = ProfileRegistry::with_bundled();
        let resins = reg.resins_by_bottle();
        let grey = find(&resins, "elegoo/standard-grey");
        assert_eq!(grey.name, "Elegoo Standard Grey");
        assert_eq!(
            grey.rows.len(),
            24,
            "generic and five printers, at 50, 35, 30 and 20 µm"
        );
        assert_eq!(grey.layer_heights(), vec![20, 30, 35, 50]);
        // Nothing is lost and nothing is counted twice.
        let rows: usize = resins.iter().map(|r| r.rows.len()).sum();
        assert_eq!(rows, reg.resins().count());
        assert!(
            resins.len() * 2 <= rows,
            "every bundled bottle has at least two heights"
        );
        let mut ids: Vec<&str> = resins.iter().map(|r| r.id.0.as_str()).collect();
        ids.dedup();
        assert_eq!(ids.len(), resins.len());
    }

    /// The project's print-verified row: ABS-Like Pro 2 Black on the Saturn 4 Ultra at 20 µm is
    /// the Lychee community profile verbatim, and it is chosen there by default; other printers
    /// and heights keep the generic rows.
    #[test]
    fn the_verified_pro2_black_row_is_the_default_on_the_saturn_4_ultra() {
        let resins = bundled();
        let pro2 = find(&resins, "anycubic/abs-like-pro-2-black");
        let r = pro2.resolve("elegoo/saturn-4-ultra", 20).unwrap();
        assert_eq!(r.matched, RowMatch::Tuned);
        assert_eq!(r.row.provenance, Provenance::Verified);
        assert!(!r.needs_test());
        let s = &r.row.settings;
        assert_eq!((s.bottom_layers, s.exposure.transition_layers), (3, 6));
        assert_eq!((s.exposure.normal_s, s.exposure.bottom_s), (1.8, 18.5));
        assert_eq!(
            (
                s.normal_waits().light_off_delay_s,
                s.normal_waits().rest_before_lift_s
            ),
            (1.0, 0.0)
        );
        assert_eq!(s.bottom_layer_waits().light_off_delay_s, 3.0);

        let other = pro2.resolve("phrozen/sonic-mini-8k", 20).unwrap();
        assert_eq!(other.matched, RowMatch::Generic);
        let coarse = pro2.resolve("elegoo/saturn-4-ultra", 50).unwrap();
        assert_eq!(coarse.matched, RowMatch::Generic);
    }

    /// A row tuned on the selected printer wins; otherwise the generic one; and the answer says
    /// which it was.
    #[test]
    fn the_row_follows_the_printer() {
        let resins = bundled();
        let grey = find(&resins, "elegoo/standard-grey");
        let tuned = grey.resolve("elegoo/saturn-4-ultra", 50).unwrap();
        assert_eq!(tuned.matched, RowMatch::Tuned);
        assert_eq!(tuned.row.provenance, Provenance::Published);
        assert!(!tuned.needs_test());

        let generic = grey.resolve("phrozen/sonic-mini-8k", 50).unwrap();
        assert_eq!(generic.matched, RowMatch::Generic);
        assert_eq!(generic.row.profile.0, "elegoo/standard-grey");
        assert_ne!(tuned.row.settings, generic.row.settings);

        let fine = grey.resolve("elegoo/saturn-4-ultra", 35).unwrap();
        assert_eq!(fine.matched, RowMatch::Tuned);
        assert!(fine.needs_test(), "the fine tier is extrapolated");
        for um in [30, 20] {
            let finer = grey.resolve("elegoo/saturn-4-ultra", um).unwrap();
            assert_eq!(finer.matched, RowMatch::Tuned);
            assert!(finer.needs_test());
        }
        assert!(grey.resolve("elegoo/saturn-4-ultra", 25).is_none());
        assert_eq!(
            tuned.describe(|_| None),
            "Tuned for this printer · manufacturer setting"
        );
    }

    fn row(printer: Option<&str>, um: u32, source: ProfileSource, id: &str) -> ResinProfile {
        let mut p = ProfileRegistry::with_bundled()
            .resin("elegoo/standard-grey")
            .unwrap()
            .clone();
        p.meta.id = id.into();
        p.meta.source = source;
        p.tuned_for = printer.map(Into::into);
        p.base.layer_height_um = um;
        p
    }

    /// A resin known only on another printer is still usable, and says loudly what it is.
    #[test]
    fn a_row_from_another_printer_is_borrowed_not_hidden() {
        let only = [row(
            Some("elegoo/mars-5-ultra"),
            50,
            ProfileSource::User,
            "x/a",
        )];
        let resins = resins_from_profiles(&only);
        let r = resins[0].resolve("elegoo/saturn-4-ultra", 50).unwrap();
        assert_eq!(r.matched, RowMatch::Borrowed("elegoo/mars-5-ultra".into()));
        assert!(r.needs_test());
        assert_eq!(
            r.describe(|_| Some("Mars 5 Ultra".into())),
            format!("Borrowed from Mars 5 Ultra · {}", r.row.provenance.label())
        );
    }

    /// The user's own copy of a row replaces the bundled one it was made from.
    #[test]
    fn the_users_row_wins_over_the_bundled_one() {
        let mut mine = row(None, 50, ProfileSource::User, "x/grey-custom");
        mine.meta.name = "Elegoo Standard Grey (custom)".into();
        mine.base.exposure.normal_s = 9.9;
        let stock = row(None, 50, ProfileSource::Bundled, "x/grey");
        let resins = resins_from_profiles([&stock, &mine]);
        assert_eq!(resins.len(), 1);
        assert_eq!(resins[0].name, "Elegoo Standard Grey");
        let r = resins[0].resolve("any/printer", 50).unwrap();
        assert_eq!(r.row.profile.0, "x/grey-custom");
        assert_eq!(r.row.settings.exposure.normal_s, 9.9);
    }

    /// Switching printer or resin keeps the layer height when it can, and moves as little as
    /// possible when it cannot.
    #[test]
    fn the_layer_height_stays_put_where_possible() {
        let rows = [
            row(None, 50, ProfileSource::Bundled, "x/a"),
            row(None, 30, ProfileSource::Bundled, "x/b"),
        ];
        let resins = resins_from_profiles(&rows);
        let r = &resins[0];
        assert_eq!(r.nearest_layer_height("p", 50), Some(50));
        assert_eq!(r.nearest_layer_height("p", 35), Some(30));
        assert_eq!(r.nearest_layer_height("p", 45), Some(50));
    }

    /// The user's own row takes over on its printer only, the bottle keeps its identity, and
    /// removing the row brings the original back.
    #[test]
    fn a_users_row_takes_over_and_can_be_taken_back() {
        let mut reg = ProfileRegistry::with_bundled();
        let printer = ProfileId::from("elegoo/saturn-4-ultra");
        let grey = find(&reg.resins_by_bottle(), "elegoo/standard-grey").clone();
        let original = grey.resolve(&printer.0, 50).unwrap().row.clone();
        let mut mine = original.settings;
        mine.exposure.normal_s += 0.4;

        let id = reg
            .set_user_row(&grey, &printer, mine, Provenance::Measured)
            .unwrap();
        let resins = reg.resins_by_bottle();
        let after = find(&resins, "elegoo/standard-grey");
        assert_eq!(after.name, grey.name);
        assert_eq!(after.rows.len(), grey.rows.len() + 1);
        let found = after.resolve(&printer.0, 50).unwrap();
        assert_eq!(found.row.profile, id);
        assert_eq!(found.row.source, ProfileSource::User);
        assert_eq!(found.matched, RowMatch::Tuned);
        assert_eq!(found.row.settings, mine);
        assert!(!found.needs_test());
        // Another printer, and another layer height, are as they were.
        assert_eq!(
            after.resolve("elegoo/mars-5-ultra", 50).unwrap().row,
            grey.resolve("elegoo/mars-5-ultra", 50).unwrap().row
        );
        assert_eq!(
            after.resolve(&printer.0, 35).unwrap().row,
            grey.resolve(&printer.0, 35).unwrap().row
        );
        // It is what gets stored.
        assert_eq!(reg.user_profiles().resins.len(), 1);

        // Saving again replaces it; a new layer height is a new row and a new choice.
        mine.exposure.normal_s += 0.1;
        assert_eq!(
            reg.set_user_row(&grey, &printer, mine, Provenance::Unknown)
                .unwrap(),
            id
        );
        let mut thin = mine;
        thin.layer_height_um = 25;
        reg.set_user_row(&grey, &printer, thin, Provenance::Unknown)
            .unwrap();
        let resins = reg.resins_by_bottle();
        let after = find(&resins, "elegoo/standard-grey");
        assert_eq!(after.layer_heights(), vec![20, 25, 30, 35, 50]);
        assert!(after.resolve(&printer.0, 50).unwrap().needs_test());

        // Nonsense is refused and changes nothing.
        let mut bad = mine;
        bad.exposure.normal_s = f32::NAN;
        assert!(reg
            .set_user_row(&grey, &printer, bad, Provenance::Unknown)
            .is_err());

        // Taking it back: the original row again. A bundled row cannot be removed this way.
        assert!(reg.remove_user_row(&id));
        assert!(!reg.remove_user_row(&original.profile));
        let resins = reg.resins_by_bottle();
        let after = find(&resins, "elegoo/standard-grey");
        assert_eq!(after.resolve(&printer.0, 50).unwrap().row, &original);
    }

    /// A bottle of the user's own: starts from a template's settings, generic and unverified;
    /// its settings are changed in place; details can be set on any bottle; it exports and
    /// imports whole, and can be deleted where a bundled one cannot.
    #[test]
    fn a_users_own_bottle_and_bottle_details() {
        let mut reg = ProfileRegistry::with_bundled();
        let printer = ProfileId::from("elegoo/saturn-4-ultra");
        let grey = find(&reg.resins_by_bottle(), "elegoo/standard-grey").clone();
        let id = reg
            .add_bottle("Acme Tough Clear", "Acme", &grey, &printer.0)
            .unwrap();
        assert_eq!(id.0, "user/acme-tough-clear");
        let mine = find(&reg.resins_by_bottle(), &id.0).clone();
        assert_eq!(
            (mine.name.as_str(), mine.vendor.as_str()),
            ("Acme Tough Clear", "Acme")
        );
        assert_eq!(mine.layer_heights(), grey.layer_heights());
        assert!(mine.is_users() && !grey.is_users());
        let found = mine.resolve(&printer.0, 50).unwrap();
        assert_eq!(found.matched, RowMatch::Generic);
        assert!(found.needs_test());
        assert_eq!(
            found.row.settings,
            grey.resolve(&printer.0, 50).unwrap().row.settings
        );
        // A second bottle of the same name is a second bottle.
        let twin = reg
            .add_bottle("Acme Tough Clear", "Acme", &grey, &printer.0)
            .unwrap();
        assert_eq!(twin.0, "user/acme-tough-clear-2");
        assert!(reg.add_bottle("  ", "", &grey, &printer.0).is_err());

        // Its settings are changed where they are: no second row appears.
        let mut s = found.row.settings;
        s.exposure.normal_s = 4.5;
        let row = reg
            .set_user_row(&mine, &printer, s, Provenance::Measured)
            .unwrap();
        assert_eq!(row, found.row.profile, "the row that was in use");
        let mine = find(&reg.resins_by_bottle(), &id.0).clone();
        assert_eq!(mine.rows.len(), grey.layer_heights().len());
        assert_eq!(
            mine.resolve("elegoo/mars-5-ultra", 50)
                .unwrap()
                .row
                .settings,
            s
        );

        // Details: a price on a bundled bottle, a new name on the user's.
        reg.set_bottle_details(crate::BottleDetails {
            short_name: grey.short_name.clone(),
            price_per_liter: 32.5,
            ..Default::default()
        });
        reg.set_bottle_details(crate::BottleDetails {
            short_name: mine.short_name.clone(),
            name: Some("Acme Tough".into()),
            density_g_ml: 1.18,
            ..Default::default()
        });
        let resins = reg.resins_by_bottle();
        let g = find(&resins, "elegoo/standard-grey");
        assert_eq!(g.price_per_liter, 32.5);
        assert_eq!(
            g.density_g_ml, grey.density_g_ml,
            "left as the profile says"
        );
        assert_eq!(g.rows, grey.rows, "the profiles are untouched");
        let m = find(&resins, &id.0).clone();
        assert_eq!((m.name.as_str(), m.density_g_ml), ("Acme Tough", 1.18));

        // Stored and brought back whole; the file is also what import takes.
        let stored = toml::to_string(&reg.user_profiles()).unwrap();
        let mut again = ProfileRegistry::with_bundled();
        again.import_str(&stored, ProfileSource::User).unwrap();
        assert_eq!(again.resins_by_bottle(), reg.resins_by_bottle());
        let mut third = ProfileRegistry::with_bundled();
        third
            .import_str(&reg.export_bottle(&m).unwrap(), ProfileSource::User)
            .unwrap();
        assert_eq!(find(&third.resins_by_bottle(), &id.0), &m);

        // Only the user's own bottle can be deleted; clearing details removes them.
        assert!(!reg.remove_bottle(g));
        assert!(reg.remove_bottle(&m));
        assert!(reg.resins_by_bottle().iter().all(|r| r.id != id));
        assert!(reg.bottle_details(&m.short_name).is_none());
    }

    /// A changed bundled printer is the user's copy under the same id and can be put back; a
    /// printer of the user's own gets its own id and can be removed.
    #[test]
    fn printers_can_be_changed_added_and_put_back() {
        let mut reg = ProfileRegistry::with_bundled();
        let id = "elegoo/mars-5-ultra";
        let original = reg.printer(id).unwrap().clone();
        assert!(reg.original_printer(id).is_none(), "nothing changed yet");
        let mut p = original.clone();
        p.peel = crate::PeelMode::Tilt;
        p.peel_cycle_s = 2.5;
        reg.save_user_printer(p).unwrap();
        assert_eq!(reg.printer(id).unwrap().peel, crate::PeelMode::Tilt);
        assert_eq!(reg.original_printer(id).as_ref(), Some(&original));
        assert_eq!(reg.user_profiles().printers.len(), 1);
        assert!(
            !reg.remove_user_printer(id),
            "a changed bundled printer is reset, not removed"
        );
        assert!(reg.reset_printer(id));
        assert_eq!(reg.printer(id), Some(&original));
        assert!(reg.user_profiles().printers.is_empty());

        let own = reg.add_printer_like(&original, "My Mars").unwrap();
        assert_eq!(own.0, "user/my-mars");
        assert_eq!(reg.printer(&own.0).unwrap().meta.name, "My Mars");
        let mut bad = reg.printer(&own.0).unwrap().clone();
        bad.pixel_size_um = [0.0, 0.0];
        assert!(reg.save_user_printer(bad).is_err());
        assert!(!reg.reset_printer(&own.0));
        assert!(reg.remove_user_printer(&own.0));
        assert!(reg.printer(&own.0).is_none());
    }
}
