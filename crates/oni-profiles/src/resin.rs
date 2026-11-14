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
            Provenance::Published => 1,
            Provenance::Community => 2,
            Provenance::VendorRange => 3,
            Provenance::Derived => 4,
            Provenance::Unknown => 5,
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
            12,
            "generic and five printers, at 50 and 35 µm"
        );
        assert_eq!(grey.layer_heights(), vec![35, 50]);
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
        assert!(grey.resolve("elegoo/saturn-4-ultra", 20).is_none());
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
}
