// SPDX-License-Identifier: AGPL-3.0-or-later
//! Decoupled, versioned, shareable profiles — the foundation of a future community library.
//!
//! Three independent entities, linked **by id** (never embedded):
//! - [`PrinterProfile`] — hardware (build volume, resolution, pixel pitch, mirror, format).
//! - [`ResinProfile`] — material (baseline exposures/lifts), independent of any printer.
//! - [`PrintProfile`] — a LycheeSlicer-style matched combo referencing a printer + resin by id.
//!
//! The on-disk schema is a **public contract** (`ProfileMeta::schema_version`); unknown fields
//! are preserved on round-trip (the `extra` catch-all) so newer community profiles aren't
//! corrupted by older clients. [`ProfileRegistry`] resolves by id with precedence
//! **User > Community > Bundled**.

pub mod bundled;
pub mod resin;

pub use resin::{resins_from_profiles, Resin, Resolved, RowMatch, SettingsRow};

use oni_types::{FormatId, Mirror, Resolution};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Stable, namespaced profile identifier, e.g. `"elegoo/saturn-3-ultra"`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProfileId(pub String);

impl From<&str> for ProfileId {
    fn from(s: &str) -> Self {
        ProfileId(s.to_string())
    }
}
impl std::fmt::Display for ProfileId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a profile came from. Drives registry precedence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSource {
    #[default]
    Bundled,
    Community,
    User,
}

impl ProfileSource {
    fn rank(self) -> u8 {
        match self {
            ProfileSource::Bundled => 0,
            ProfileSource::Community => 1,
            ProfileSource::User => 2,
        }
    }
}

/// Common metadata carried by every profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfileMeta {
    pub id: ProfileId,
    pub schema_version: u32,
    #[serde(default)]
    pub revision: u32,
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub source: ProfileSource,
    #[serde(default = "default_license")]
    pub license: String,
    /// Compact token for filenames and dense UI — `saturn4ultra12k`,
    /// `sunlu-abs-black`.
    ///
    /// **Not an identifier.** [`ProfileMeta::id`] is, and remains the only thing
    /// `tuned_for`, matched-print references and every registry lookup key on.
    /// Profiles sharing a `short_name` is the *intended* behaviour, not a
    /// collision to resolve: a resin's 35 µm variant and its printer-tuned
    /// variants all describe the **same bottle of resin**, so they carry the same
    /// name (12 bundled profiles share `elegoo-standard-grey`). Never key a map
    /// on this, and never add a uniqueness check.
    ///
    /// `None` for third-party profiles written before this existed — read it
    /// through [`ProfileMeta::short_name`], which falls back to a slug of `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
}

impl ProfileMeta {
    /// The filename/UI token: the explicit [`Self::short_name`], else a slug of
    /// [`Self::name`] so an imported profile still produces a usable filename.
    pub fn short_name(&self) -> String {
        self.short_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(slugify)
            .unwrap_or_else(|| slugify(&self.name))
    }
}

/// Lowercase ASCII `[a-z0-9-]`, every other run collapsed to a single `-`.
///
/// Shared by profile short names and the app's filename builder so a hand-typed
/// prefix and a bundled short name can never disagree about what is legal in a
/// filename. Non-ASCII is dropped rather than transliterated — `µ` and `·` show
/// up in bundled profile names and have no sensible ASCII spelling here.
pub fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

fn default_license() -> String {
    "CC0-1.0".to_string()
}

/// Where a resin's print settings actually came from — how far they can be trusted before you run an
/// exposure test.
///
/// A separate axis from [`ProfileSource`], which records *who shipped* the profile (bundled /
/// community / user) for registry precedence. This records *how good the numbers are*, and the two
/// are independent: a bundled profile can hold a manufacturer's own figures or our extrapolation,
/// and they look identical in the UI unless we say otherwise.
///
/// It exists because they were, in fact, identical: every bundled resin ships a 50 µm and a 35 µm
/// variant, and the 35 µm exposure is the 50 µm one scaled — an extrapolation, presented in the
/// picker with exactly the same authority as a figure off a manufacturer's setting sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// Not recorded — third-party or older profiles written before this field existed.
    #[default]
    Unknown,
    /// The manufacturer's own recommended settings for this exact resin, printer and layer height.
    Published,
    /// The baseline of a published **range**. Every vendor publishes a range and says "test on your
    /// printer"; this is the middle of one, not a guaranteed value.
    VendorRange,
    /// Extrapolated by us — a different layer height, or another printer's numbers carried across.
    /// Reasoned, but nobody measured it.
    Derived,
    /// A **community profile with a real track record** — many people printing this resin on this
    /// printer at this layer height, successfully.
    ///
    /// Deliberately ranked *above* [`Self::VendorRange`], which is the surprising part: a vendor's
    /// published range is one lab's number for an idealised machine, while a profile behind hundreds
    /// of users and hundreds of finished prints is empirical evidence from the exact combination.
    /// Vendors even say so themselves — every range ships with "test on your printer".
    ///
    /// Record the sample size in a comment beside the profile; it's context for a human reading the
    /// TOML, not something the slicer reasons about.
    Community,
    /// **Print-proven by the project**: a bundled row the maintainers print with on this exact
    /// printer, resin and layer height, reliably, across real parts (not only calibration prints).
    /// Ranked above every other bundled provenance; only the user's own [`Self::Measured`] beats it.
    ///
    /// Record what was printed and when in a comment beside the profile.
    Verified,
    /// Measured with an exposure test. The only value that is ground truth for *your* setup.
    Measured,
}

impl Provenance {
    /// Short label for the picker.
    pub fn label(self) -> &'static str {
        match self {
            Provenance::Unknown => "unverified",
            Provenance::Published => "manufacturer setting",
            Provenance::VendorRange => "vendor range baseline",
            Provenance::Derived => "estimated",
            Provenance::Community => "community-proven",
            Provenance::Verified => "print-verified",
            Provenance::Measured => "measured by you",
        }
    }

    /// The longer explanation, for a hover.
    pub fn hint(self) -> &'static str {
        match self {
            Provenance::Unknown => {
                "No record of where these settings came from. Treat them as a starting point and \
                 confirm with an exposure test."
            }
            Provenance::Published => {
                "The manufacturer's own recommended settings for this resin, printer and layer \
                 height. The best starting point available — still worth an exposure test, since \
                 vats, temperature and LCD age all shift the answer."
            }
            Provenance::VendorRange => {
                "The baseline of a range the manufacturer publishes for this resin. Vendors quote a \
                 range and say 'test on your printer', so this is the middle of one rather than a \
                 figure anyone guaranteed."
            }
            Provenance::Derived => {
                "Extrapolated — from the same resin at a different layer height, or from another \
                 printer's numbers. Exposure is logarithmic in layer thickness, not proportional, so \
                 this is a reasoned estimate rather than measured data. Run an exposure test before \
                 trusting it for a long print."
            }
            Provenance::Community => {
                "Settings many people have printed successfully with, on this exact printer and \
                 resin. Empirical rather than theoretical — which is why they rank above a vendor's \
                 published range, since a range is one lab's figure and ships with 'test on your \
                 printer' attached. Still worth confirming on yours; vats, temperature and LCD age \
                 all shift the answer."
            }
            Provenance::Verified => {
                "Printed with on this exact printer and resin, reliably, across real parts: tested \
                 and verified by the OniSlicer project. Still worth one exposure test on yours; \
                 vats, temperature and LCD age all shift the answer."
            }
            Provenance::Measured => {
                "You calibrated these on your own printer. The only settings here that are ground \
                 truth for your setup."
            }
        }
    }

    /// Whether the UI should nudge toward an exposure test.
    /// Whether the UI should flag these settings as wanting an exposure test.
    ///
    /// The line sits between numbers grounded in *this* combination working — `Published`,
    /// `Community`, `Verified`, `Measured` — and numbers that are somebody's starting point: an unattributed
    /// profile, the middle of a vendor's range, or our own extrapolation.
    pub fn needs_test(self) -> bool {
        matches!(
            self,
            Provenance::Unknown | Provenance::VendorRange | Provenance::Derived
        )
    }
}

/// Exposure parameters (seconds).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExposureSettings {
    pub normal_s: f32,
    pub bottom_s: f32,
    #[serde(default)]
    pub transition_layers: u32,
    #[serde(default)]
    pub light_off_delay_s: f32,
}

/// Lift/retract motion parameters.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiftSettings {
    pub lift_height_mm: f32,
    pub lift_speed_mm_min: f32,
    pub retract_speed_mm_min: f32,
    #[serde(default)]
    pub rest_before_lift_s: f32,
    #[serde(default)]
    pub rest_after_lift_s: f32,
}

/// The three waits in one layer cycle, in the order the machine performs them. All seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Waits {
    /// Pause after exposure, before the peel starts.
    #[serde(default)]
    pub rest_before_lift_s: f32,
    /// Pause at the top of the peel, before the plate returns.
    #[serde(default)]
    pub rest_after_lift_s: f32,
    /// Settle after the plate is back in position, before the next layer cures.
    #[serde(default)]
    pub light_off_delay_s: f32,
}

impl Waits {
    pub fn total(&self) -> f32 {
        self.rest_before_lift_s + self.rest_after_lift_s + self.light_off_delay_s
    }

    fn validate(&self, which: &str) -> Result<(), String> {
        for (name, v) in [
            ("rest before lift", self.rest_before_lift_s),
            ("rest after lift", self.rest_after_lift_s),
            ("light-off delay", self.light_off_delay_s),
        ] {
            if !(v.is_finite() && v >= 0.0) {
                return Err(format!(
                    "{which} {name} must be a non-negative number, got {v}"
                ));
            }
        }
        Ok(())
    }
}

/// The concrete knobs the slicer + encoder consume.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrintSettings {
    pub layer_height_um: u32,
    pub exposure: ExposureSettings,
    pub lift: LiftSettings,
    #[serde(default)]
    pub bottom_layers: u32,
    #[serde(default)]
    pub anti_alias: oni_types::AntiAlias,
    /// **X/Y size compensation** in millimetres, per axis `[x, y]` — corrects UV light bleed, where
    /// resin cures slightly past the lit pixel so parts print oversized and holes undersized.
    /// **Negative shrinks** the exposed area (the usual direction: it opens up tight holes),
    /// positive grows it. `[0.0, 0.0]` (the default, and what every older profile loads as) is a
    /// no-op producing byte-identical output.
    ///
    /// Lives on the **resin** because bleed depends mostly on resin/pigment/exposure — matching the
    /// "resin owns all print settings" split. (Chitubox instead puts it on the printer, since the
    /// optics are hardware; it genuinely depends on both. Printer-tuned resins via `tuned_for` give
    /// per-printer values either way.)
    #[serde(default)]
    pub xy_compensation_mm: [f32; 2],
    /// Waits for the **bottom (burn-in) layers**, when they differ from the normal ones; `None` =
    /// the bottom layers wait like every other layer (what every profile written before this field
    /// means, so they load unchanged, and an absent value stays absent on export).
    ///
    /// The settle before each burn-in exposure is what lets resin flow back under a large, flat
    /// first layer, so it drives plate adhesion. Both vendor slicers carry it separately in `.goo`:
    /// Elegoo's own `ROOK.goo` (CHITUBOX) settles 0.5 s on bottom layers and 1.0 s after, and the
    /// Lychee community profile for SUNLU ABS-Like at 35 µm rests 3 s before lift and 3 s before
    /// cure on its bottom layers against 0.5 / 1.0 s normally. Applies to the `bottom_layers` only:
    /// in both vendor files the transition layers already use the normal waits (only their
    /// exposure ramps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bottom_waits: Option<Waits>,
}

/// **The print-time model**, split the way the machine is: the **resin** owns exposure, the
/// **printer** owns motion (see [`PrinterProfile::layer_peel_seconds`]). One implementation, three
/// consumers — the app's pre-slice estimate, the simulator's per-layer clock, and the `printing_time`
/// written into the output file — because a machine's own display disagreeing with the number the
/// app quoted is exactly the kind of small lie that erodes trust in every other estimate.
impl PrintSettings {
    /// Thickest layer accepted (µm). Real resin printing tops out around 200 µm; this only exists to
    /// reject garbage, not to second-guess an unusual setup.
    pub const MAX_LAYER_HEIGHT_UM: u32 = 1000;
    /// Highest anti-aliasing factor accepted. Each step adds a supersampled scanline per pixel row,
    /// so an unchecked `u8` (255) would make every layer cost hundreds of times what it should.
    pub const MAX_AA_SAMPLES: u8 = 16;

    /// Reject settings no printer could use. Called on import and before every slice, so a typo in
    /// a hand-edited TOML fails with a message instead of an absurd allocation or a NaN exposure.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=Self::MAX_LAYER_HEIGHT_UM).contains(&self.layer_height_um) {
            return Err(format!(
                "layer height {} µm is outside 1..={} µm",
                self.layer_height_um,
                Self::MAX_LAYER_HEIGHT_UM
            ));
        }
        if let oni_types::AntiAlias::Grayscale { samples } = self.anti_alias {
            if samples > Self::MAX_AA_SAMPLES {
                return Err(format!(
                    "anti-aliasing ×{samples} exceeds ×{}",
                    Self::MAX_AA_SAMPLES
                ));
            }
        }
        let e = &self.exposure;
        let l = &self.lift;
        for (name, v) in [
            ("normal exposure", e.normal_s),
            ("bottom exposure", e.bottom_s),
            ("lift height", l.lift_height_mm),
            ("lift speed", l.lift_speed_mm_min),
            ("retract speed", l.retract_speed_mm_min),
        ] {
            if !(v.is_finite() && v >= 0.0) {
                return Err(format!("{name} must be a non-negative number, got {v}"));
            }
        }
        self.normal_waits().validate("normal")?;
        if let Some(w) = self.bottom_waits {
            w.validate("bottom")?;
        }
        for v in self.xy_compensation_mm {
            if !(v.is_finite() && v.abs() <= 2.0) {
                return Err(format!("X/Y compensation {v} mm is outside ±2 mm"));
            }
        }
        Ok(())
    }

    /// The waits of a normal layer (the two rests and the light-off delay).
    pub fn normal_waits(&self) -> Waits {
        Waits {
            rest_before_lift_s: self.lift.rest_before_lift_s,
            rest_after_lift_s: self.lift.rest_after_lift_s,
            light_off_delay_s: self.exposure.light_off_delay_s,
        }
    }

    /// The waits of a bottom layer: [`Self::bottom_waits`] if set, else the normal ones.
    pub fn bottom_layer_waits(&self) -> Waits {
        self.bottom_waits.unwrap_or_else(|| self.normal_waits())
    }

    /// The waits layer `index` performs: bottom layers get [`Self::bottom_layer_waits`], every
    /// other layer (transition layers included, as in both vendor slicers) the normal ones. The one
    /// source for the file's per-layer table, its header, the time estimate and the simulator.
    pub fn waits_for_layer(&self, index: u32) -> Waits {
        if index < self.bottom_layers {
            self.bottom_layer_waits()
        } else {
            self.normal_waits()
        }
    }

    /// Total wait time of layer `index`: what happens regardless of how the machine peels. Kept
    /// apart from the peel motion, which belongs to the printer.
    pub fn layer_wait_seconds(&self, index: u32) -> f32 {
        self.waits_for_layer(index).total()
    }

    /// Exposure (seconds) for layer `index`: the first `bottom_layers` get `bottom_s`, the next
    /// `transition_layers` ramp linearly down to `normal_s`, and the rest get `normal_s`.
    ///
    /// **Lychee's ramp**: with `t` transition layers the k-th (k = 1..t) steps `k/t` of the way, so
    /// the last transition layer lands exactly on `normal_s`. Read from a `.goo` Lychee exported for
    /// the Saturn 4 Ultra (`feedback-data/Cali-Dragon_v1.goo`: 30 s bottom, 2.1 s normal, 6
    /// transition layers → 25.35, 20.70, 16.05, 11.40, 6.75, 2.1). Matched rather than our older
    /// `k/(t+1)` (one layer longer) because the community profiles we bundle were tuned in Lychee,
    /// so their `transition_layers` means this. CHITUBOX ramps differently again (smaller steps, then
    /// a jump to normal; see `ROOK.goo`).
    pub fn layer_exposure_seconds(&self, index: u32) -> f32 {
        let bottom = self.bottom_layers;
        let trans = self.exposure.transition_layers;
        if index < bottom {
            return self.exposure.bottom_s;
        }
        if trans > 0 && index < bottom + trans {
            let k = (index - bottom + 1) as f32 / trans as f32;
            return self.exposure.bottom_s + (self.exposure.normal_s - self.exposure.bottom_s) * k;
        }
        self.exposure.normal_s
    }
}

/// HARDWARE profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrinterProfile {
    pub meta: ProfileMeta,
    /// Usable build volume in millimetres `[x, y, z]`.
    pub build_volume_mm: [f32; 3],
    pub resolution: Resolution,
    /// Physical pixel pitch in micrometres `[x, y]` (may be non-square on some panels).
    pub pixel_size_um: [f32; 2],
    #[serde(default)]
    pub mirror: Mirror,
    /// The mirror flags a printer file's header **declares**, when they differ from what is done to
    /// the pixels ([`Self::mirror`]). Absent = the same as `mirror`. Each slicer has its own panel
    /// convention, so the flag is a label, not an instruction we can reason from: the Elegoo
    /// profiles copy the file proven on the printer (Lychee's, whose prints read correctly):
    /// pixels unflipped, header `MirrorY`. Whether the firmware reads the flag is unknown, which is
    /// exactly why we write what the proven file writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_mirror: Option<Mirror>,
    /// How this machine separates each cured layer from the film — see [`PeelMode`]. Hardware, so it
    /// lives here rather than on the resin, even though the *tuning* of a lift cycle is resin-ish.
    #[serde(default)]
    pub peel: PeelMode,
    /// Seconds the peel mechanism costs per layer on a [`PeelMode::Tilt`] machine, where the resin's
    /// lift height/speed describe nothing the printer does. `0` = not characterised, and the time
    /// estimate then simply omits it (an under-estimate is better than an invented number).
    /// Irrelevant for [`PeelMode::Lift`], which derives its motion time from the lift settings.
    #[serde(default)]
    pub peel_cycle_s: f32,
    /// Whether the panel can expose **grey** (anti-aliased) pixels. Hardware, so it lives here
    /// rather than on the resin: when `false`, every slice for this printer is written black and
    /// white whatever the resin's `anti_alias` says (see [`Self::effective_settings`]), so a file can
    /// never carry grey pixels the machine would ignore or misread. Absent = `true` (every profile
    /// written before this field), and `true` is not written on export.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub supports_anti_aliasing: bool,
    pub default_format: FormatId,
}

/// How a printer separates each cured layer from the film.
///
/// This is the difference between "the plate hauls itself up 7 mm every layer" and "the vat tilts
/// and the plate just steps to the next layer", and it changes what the slicer must write **and**
/// what the time estimate may charge for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeelMode {
    /// Conventional Z peel: the plate lifts clear, then returns. The resin's [`LiftSettings`] are
    /// the motion the machine actually performs.
    #[default]
    Lift,
    /// **Tilt release** — the vat tilts to break suction and the plate only advances one layer
    /// height. Elegoo's Saturn 4 Ultra works this way.
    ///
    /// Established from Elegoo's own `.goo` for that machine: every lift/retract distance is `0.05`
    /// (exactly one layer) and every lift/retract **speed is `0`**. Those fields describe nothing, so
    /// a slicer must not invent a lift cycle here — writing our conventional 7 mm at 60 mm/min was
    /// both wrong and the entire reason our print-time estimate ran ~1.7× the vendor's.
    Tilt,
}

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

impl PrinterProfile {
    /// The settings a slice for this printer actually uses: the resin's, with anti-aliasing forced
    /// off on a panel that can't show grey. The single place this is decided, so the slicer, the
    /// file header and the preview can never disagree about it.
    pub fn effective_settings(&self, s: &PrintSettings) -> PrintSettings {
        let mut s = *s;
        if !self.supports_anti_aliasing {
            s.anti_alias = oni_types::AntiAlias::None;
        }
        s
    }

    /// Largest panel axis accepted (px). The biggest shipping panels are ~15K wide; this leaves
    /// headroom while keeping one layer bitmap within reason (an unchecked `u32` pair asks for
    /// up to 16 EB, and `.goo` stores each axis in 16 bits anyway).
    pub const MAX_RESOLUTION: u32 = 32_768;

    /// Reject hardware no slice could be produced for: a zero or absurd panel, a non-positive
    /// pixel pitch (division by zero in every pixel↔mm conversion) or build volume. Called on import
    /// and before every slice.
    pub fn validate(&self) -> Result<(), String> {
        let r = self.resolution;
        for (axis, v) in [("X", r.x), ("Y", r.y)] {
            if !(1..=Self::MAX_RESOLUTION).contains(&v) {
                return Err(format!(
                    "{axis} resolution {v} px is outside 1..={}",
                    Self::MAX_RESOLUTION
                ));
            }
        }
        for (axis, v) in [("X", self.pixel_size_um[0]), ("Y", self.pixel_size_um[1])] {
            if !(v.is_finite() && (1.0..=1000.0).contains(&v)) {
                return Err(format!("{axis} pixel size {v} µm is outside 1..=1000 µm"));
            }
        }
        for (axis, v) in ["X", "Y", "Z"].into_iter().zip(self.build_volume_mm) {
            if !(v.is_finite() && v > 0.0 && v <= 10_000.0) {
                return Err(format!("{axis} build size {v} mm is outside (0, 10000] mm"));
            }
        }
        if !(self.peel_cycle_s.is_finite() && self.peel_cycle_s >= 0.0) {
            return Err(format!(
                "peel cycle {} s must be non-negative",
                self.peel_cycle_s
            ));
        }
        Ok(())
    }

    /// Per-layer **peel** time (seconds) for **this machine**, reading the resin's lift numbers only
    /// when the machine actually performs a lift. The waits are separate (they depend on the layer,
    /// see [`PrintSettings::waits_for_layer`]).
    ///
    /// The printer owns this, not the resin, because the *mechanism* is hardware: a resin can tune a
    /// lift cycle but it cannot decide whether one happens. Charging a tilt-release machine for
    /// 7 mm of Z travel it never performs is what made our estimate run ~1.7× the vendor's.
    ///
    /// A zero or negative speed contributes no time rather than an infinity — a bad profile should
    /// skew an estimate, never poison it with `inf`/`NaN`.
    pub fn layer_peel_seconds(&self, settings: &PrintSettings) -> f32 {
        match self.peel {
            PeelMode::Tilt => self.peel_cycle_s.max(0.0),
            PeelMode::Lift => {
                let per_mm = |speed_mm_min: f32| {
                    if speed_mm_min > 0.0 {
                        60.0 / speed_mm_min
                    } else {
                        0.0
                    }
                };
                let lift = &settings.lift;
                lift.lift_height_mm * per_mm(lift.lift_speed_mm_min)
                    + lift.lift_height_mm * per_mm(lift.retract_speed_mm_min)
            }
        }
    }

    /// Wall-clock duration of layer `index`: the resin's exposure and waits plus this machine's peel.
    pub fn layer_seconds(&self, settings: &PrintSettings, index: u32) -> f32 {
        settings.layer_exposure_seconds(index)
            + settings.layer_wait_seconds(index)
            + self.layer_peel_seconds(settings)
    }

    /// Estimated total print time (seconds) for a job of `layers` layers: exactly the sum of
    /// [`Self::layer_seconds`], which is what the simulator clocks one layer at a time.
    pub fn estimated_print_seconds(&self, settings: &PrintSettings, layers: u32) -> f32 {
        (0..layers).map(|i| self.layer_seconds(settings, i)).sum()
    }

    pub fn pixel_size(&self) -> (f32, f32) {
        (self.pixel_size_um[0], self.pixel_size_um[1])
    }
    pub fn build_size(&self) -> (f32, f32, f32) {
        (
            self.build_volume_mm[0],
            self.build_volume_mm[1],
            self.build_volume_mm[2],
        )
    }
}

/// MATERIAL profile, independent of any printer. The `vendor` / `material` / `color` triple is the
/// facet set the UI filters on (brand → type → color), e.g. `("SUNLU", "ABS-Like", "Black")`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResinProfile {
    pub meta: ProfileMeta,
    #[serde(default)]
    pub vendor: String,
    /// Resin type/category: `"Standard"`, `"ABS-Like"`, `"Water-Washable"`, `"Tough"`, `"Fast"`, …
    #[serde(default)]
    pub material: String,
    #[serde(default)]
    pub color: Option<String>,
    /// Printer this resin's settings were tuned for. `None` = generic / any printer. Loose coupling by
    /// id (same convention as [`PrintProfile::printer`]); never a hard slice constraint — it only filters
    /// the resin picker and labels the resin in the UI.
    #[serde(default)]
    pub tuned_for: Option<ProfileId>,
    /// Density (g/ml) for the weight estimate. `#[serde(default)]` → `0` in older profiles, which
    /// the app treats as the generic-resin fallback (~1.1 g/ml). Most UV resins are 1.05–1.25.
    #[serde(default)]
    pub density_g_ml: f32,
    /// Price per litre (in the user's own currency) for the cost estimate. `0` = unknown → the app
    /// hides the cost line rather than showing a misleading zero.
    #[serde(default)]
    pub price_per_liter: f32,
    /// Where `base`'s numbers came from — see [`Provenance`]. `#[serde(default)]` → `Unknown` for
    /// profiles written before this existed, which is the honest answer for them.
    #[serde(default)]
    pub provenance: Provenance,
    pub base: PrintSettings,
}

/// MATCHED combo: loosely couples a printer + resin by id (LycheeSlicer-style).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrintProfile {
    pub meta: ProfileMeta,
    pub printer: ProfileId,
    pub resin: ProfileId,
    pub settings: PrintSettings,
}

/// A profile file/bundle (single or many of each kind) for import/export and bundled data.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProfileFile {
    #[serde(default)]
    pub printers: Vec<PrinterProfile>,
    #[serde(default)]
    pub resins: Vec<ResinProfile>,
    #[serde(default)]
    pub prints: Vec<PrintProfile>,
    /// The user's own details for resin bottles (see [`BottleDetails`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bottles: Vec<BottleDetails>,
}

/// What the user has set about a resin **bottle**, whichever settings rows it has: its name and
/// vendor as they want them shown, its density and what they pay for it. Keyed by the bottle's
/// `short_name`. An unset field leaves what the profiles say. This is how a bundled resin gets a
/// price without its profiles being copied or changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BottleDetails {
    pub short_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    /// g/ml; 0 = not set.
    #[serde(default)]
    pub density_g_ml: f32,
    /// Per litre, in the user's currency; 0 = not set.
    #[serde(default)]
    pub price_per_liter: f32,
}

impl BottleDetails {
    /// Values that are finite and not negative, names trimmed; an empty name is no name.
    pub fn sanitized(mut self) -> Self {
        let ok = |v: f32| {
            if v.is_finite() && v > 0.0 {
                v.min(1.0e6)
            } else {
                0.0
            }
        };
        self.density_g_ml = ok(self.density_g_ml).min(20.0);
        self.price_per_liter = ok(self.price_per_liter);
        let text = |s: Option<String>| {
            s.map(|s| s.trim().chars().take(120).collect::<String>())
                .filter(|s| !s.is_empty())
        };
        self.name = text(self.name);
        self.vendor = text(self.vendor);
        self
    }

    fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.vendor.is_none()
            && self.density_g_ml == 0.0
            && self.price_per_liter == 0.0
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("profile not found: {0}")]
    NotFound(String),
    #[error("failed to parse profile data: {0}")]
    Parse(String),
    #[error("failed to serialize profile data: {0}")]
    Serialize(String),
    #[error("print profile `{print}` references missing {kind} `{id}`")]
    DanglingReference {
        print: String,
        kind: &'static str,
        id: String,
    },
    #[error("{kind} profile `{id}` is invalid: {reason}")]
    Invalid {
        kind: &'static str,
        id: String,
        reason: String,
    },
}

impl ProfileFile {
    /// Every problem [`PrinterProfile::validate`] / [`PrintSettings::validate`] finds in this file.
    pub fn problems(&self) -> Vec<ProfileError> {
        let bad = |kind, id: &ProfileId, r: Result<(), String>| {
            r.err().map(|reason| ProfileError::Invalid {
                kind,
                id: id.0.clone(),
                reason,
            })
        };
        let printers = self
            .printers
            .iter()
            .filter_map(|p| bad("printer", &p.meta.id, p.validate()));
        let resins = self
            .resins
            .iter()
            .filter_map(|r| bad("resin", &r.meta.id, r.base.validate()));
        let prints = self
            .prints
            .iter()
            .filter_map(|p| bad("print", &p.meta.id, p.settings.validate()));
        printers.chain(resins).chain(prints).collect()
    }

    /// Drop every profile that fails validation, returning what was dropped (for a warning).
    fn retain_valid(&mut self) -> Vec<ProfileError> {
        let problems = self.problems();
        self.printers.retain(|p| p.validate().is_ok());
        self.resins.retain(|r| r.base.validate().is_ok());
        self.prints.retain(|p| p.settings.validate().is_ok());
        problems
    }
}

/// In-memory store of all known profiles, resolved by id with source precedence.
#[derive(Clone, Debug, Default)]
pub struct ProfileRegistry {
    printers: BTreeMap<String, PrinterProfile>,
    resins: BTreeMap<String, ResinProfile>,
    prints: BTreeMap<String, PrintProfile>,
    /// The user's details per bottle, by `short_name`.
    bottles: BTreeMap<String, BottleDetails>,
}

impl ProfileRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry preloaded with the bundled (Elegoo) profiles.
    pub fn with_bundled() -> Self {
        let mut r = Self::new();
        let rejected = r.merge_file(bundled::bundled_file(), ProfileSource::Bundled);
        debug_assert!(
            rejected.is_empty(),
            "bundled profiles must validate: {rejected:?}"
        );
        r
    }

    /// Merge a parsed file, tagging every profile with `source` and applying precedence. Profiles
    /// that fail validation are skipped and returned, so one bad entry in a stored or shared file
    /// can't take the rest down with it (or reach the slicer).
    pub fn merge_file(
        &mut self,
        mut file: ProfileFile,
        source: ProfileSource,
    ) -> Vec<ProfileError> {
        let rejected = file.retain_valid();
        for mut p in file.printers.drain(..) {
            p.meta.source = source;
            self.insert_printer(p);
        }
        for mut r in file.resins.drain(..) {
            r.meta.source = source;
            self.insert_resin(r);
        }
        for mut pr in file.prints.drain(..) {
            pr.meta.source = source;
            self.insert_print(pr);
        }
        for b in file.bottles.drain(..) {
            self.set_bottle_details(b);
        }
        rejected
    }

    /// Import a TOML string (single profile or bundle) as a user/community source. All or nothing:
    /// a file with any invalid profile is refused with the first problem, rather than half-imported.
    pub fn import_str(
        &mut self,
        toml_str: &str,
        source: ProfileSource,
    ) -> Result<(), ProfileError> {
        let file: ProfileFile =
            toml::from_str(toml_str).map_err(|e| ProfileError::Parse(e.to_string()))?;
        if let Some(problem) = file.problems().into_iter().next() {
            return Err(problem);
        }
        self.merge_file(file, source);
        Ok(())
    }

    /// Export a single printer profile (plus optional matched resins/prints) as TOML.
    pub fn export_printer(&self, id: &str) -> Result<String, ProfileError> {
        let printer = self
            .printer(id)
            .ok_or_else(|| ProfileError::NotFound(id.to_string()))?
            .clone();
        let file = ProfileFile {
            printers: vec![printer],
            ..Default::default()
        };
        toml::to_string_pretty(&file).map_err(|e| ProfileError::Serialize(e.to_string()))
    }

    fn insert_printer(&mut self, p: PrinterProfile) {
        let id = p.meta.id.0.clone();
        if should_replace(self.printers.get(&id).map(|e| e.meta.source), p.meta.source) {
            self.printers.insert(id, p);
        }
    }
    fn insert_resin(&mut self, p: ResinProfile) {
        let id = p.meta.id.0.clone();
        if should_replace(self.resins.get(&id).map(|e| e.meta.source), p.meta.source) {
            self.resins.insert(id, p);
        }
    }
    fn insert_print(&mut self, p: PrintProfile) {
        let id = p.meta.id.0.clone();
        if should_replace(self.prints.get(&id).map(|e| e.meta.source), p.meta.source) {
            self.prints.insert(id, p);
        }
    }

    /// Insert or replace a profile by id, ignoring source precedence (used by the editor + import to
    /// commit user edits). Unlike `insert_*`, this always overwrites.
    pub fn upsert_printer(&mut self, p: PrinterProfile) {
        self.printers.insert(p.meta.id.0.clone(), p);
    }
    pub fn upsert_resin(&mut self, p: ResinProfile) {
        self.resins.insert(p.meta.id.0.clone(), p);
    }
    pub fn upsert_print(&mut self, p: PrintProfile) {
        self.prints.insert(p.meta.id.0.clone(), p);
    }

    pub fn remove_printer(&mut self, id: &str) {
        self.printers.remove(id);
    }
    pub fn remove_resin(&mut self, id: &str) {
        self.resins.remove(id);
    }
    pub fn remove_print(&mut self, id: &str) {
        self.prints.remove(id);
    }

    /// All `User`-sourced profiles, gathered into a file for persistence/export. This is exactly the
    /// delta the app saves (bundled/community come back from their own sources on load).
    pub fn user_profiles(&self) -> ProfileFile {
        let is_user = |s: ProfileSource| s == ProfileSource::User;
        ProfileFile {
            printers: self
                .printers
                .values()
                .filter(|p| is_user(p.meta.source))
                .cloned()
                .collect(),
            resins: self
                .resins
                .values()
                .filter(|p| is_user(p.meta.source))
                .cloned()
                .collect(),
            prints: self
                .prints
                .values()
                .filter(|p| is_user(p.meta.source))
                .cloned()
                .collect(),
            bottles: self.bottles.values().cloned().collect(),
        }
    }

    /// Set the user's details for a bottle; details with nothing set remove the entry.
    pub fn set_bottle_details(&mut self, details: BottleDetails) {
        let details = details.sanitized();
        if details.is_empty() {
            self.bottles.remove(&details.short_name);
        } else {
            self.bottles.insert(details.short_name.clone(), details);
        }
    }

    /// The user's details for a bottle, if any were set.
    pub fn bottle_details(&self, short_name: &str) -> Option<&BottleDetails> {
        self.bottles.get(short_name)
    }

    /// Export a single resin profile as TOML (mirrors [`Self::export_printer`]).
    pub fn export_resin(&self, id: &str) -> Result<String, ProfileError> {
        let resin = self
            .resin(id)
            .ok_or_else(|| ProfileError::NotFound(id.to_string()))?
            .clone();
        let file = ProfileFile {
            resins: vec![resin],
            ..Default::default()
        };
        toml::to_string_pretty(&file).map_err(|e| ProfileError::Serialize(e.to_string()))
    }

    pub fn printer(&self, id: &str) -> Option<&PrinterProfile> {
        self.printers.get(id)
    }
    pub fn resin(&self, id: &str) -> Option<&ResinProfile> {
        self.resins.get(id)
    }
    pub fn print_profile(&self, id: &str) -> Option<&PrintProfile> {
        self.prints.get(id)
    }

    pub fn printers(&self) -> impl Iterator<Item = &PrinterProfile> {
        self.printers.values()
    }
    pub fn resins(&self) -> impl Iterator<Item = &ResinProfile> {
        self.resins.values()
    }
    pub fn prints(&self) -> impl Iterator<Item = &PrintProfile> {
        self.prints.values()
    }

    /// The resins grouped by bottle, each with its table of settings rows (see [`resin`]). Built
    /// from the stored profiles on each call; a few dozen entries, so there is nothing to cache.
    pub fn resins_by_bottle(&self) -> Vec<Resin> {
        let mut resins = resins_from_profiles(self.resins.values());
        for r in &mut resins {
            let Some(d) = self.bottles.get(&r.short_name) else {
                continue;
            };
            if let Some(name) = &d.name {
                r.name = name.clone();
            }
            if let Some(vendor) = &d.vendor {
                r.vendor = vendor.clone();
            }
            if d.density_g_ml > 0.0 {
                r.density_g_ml = d.density_g_ml;
            }
            if d.price_per_liter > 0.0 {
                r.price_per_liter = d.price_per_liter;
            }
        }
        resins.sort_by(|a, b| (&a.vendor, &a.name).cmp(&(&b.vendor, &b.name)));
        resins
    }

    /// Whether `resin` should appear for `printer_id`: a generic resin (`tuned_for` is `None`), an exact
    /// match, or a **dangling** reference to a printer that no longer exists (treated as generic so the
    /// resin is never permanently hidden). This is a soft picker filter, not a slice constraint.
    pub fn resin_targets_printer(&self, resin: &ResinProfile, printer_id: &str) -> bool {
        match &resin.tuned_for {
            None => true,
            Some(t) => t.0 == printer_id || self.printer(&t.0).is_none(),
        }
    }

    /// Matched print profiles whose `printer` references `printer_id` — the candidate set the resin
    /// brand/type/color/layer-height filter narrows down.
    pub fn prints_for_printer<'a>(
        &'a self,
        printer_id: &'a str,
    ) -> impl Iterator<Item = &'a PrintProfile> + 'a {
        self.prints
            .values()
            .filter(move |p| p.printer.0 == printer_id)
    }

    /// Resolve a matched print profile and its referenced printer + resin, validating the links.
    pub fn resolve_print(
        &self,
        id: &str,
    ) -> Result<(&PrintProfile, &PrinterProfile, &ResinProfile), ProfileError> {
        let print = self
            .print_profile(id)
            .ok_or_else(|| ProfileError::NotFound(id.to_string()))?;
        let printer =
            self.printer(&print.printer.0)
                .ok_or_else(|| ProfileError::DanglingReference {
                    print: id.to_string(),
                    kind: "printer",
                    id: print.printer.0.clone(),
                })?;
        let resin = self
            .resin(&print.resin.0)
            .ok_or_else(|| ProfileError::DanglingReference {
                print: id.to_string(),
                kind: "resin",
                id: print.resin.0.clone(),
            })?;
        Ok((print, printer, resin))
    }
}

fn should_replace(existing: Option<ProfileSource>, incoming: ProfileSource) -> bool {
    match existing {
        None => true,
        Some(e) => incoming.rank() >= e.rank(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2 s normal / 20 s bottom exposure, 3 bottom layers, 2 transition layers, and 15 s of motion
    /// per layer (6 mm lifted and retracted at 60 mm/min = 6 s each, plus 3 s of rests + light-off).
    fn timing_settings() -> PrintSettings {
        PrintSettings {
            layer_height_um: 50,
            bottom_layers: 3,
            anti_alias: oni_types::AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
            exposure: ExposureSettings {
                normal_s: 2.0,
                bottom_s: 20.0,
                transition_layers: 2,
                light_off_delay_s: 0.5,
            },
            lift: LiftSettings {
                lift_height_mm: 6.0,
                lift_speed_mm_min: 60.0,    // 6 mm at 1 mm/s = 6 s up
                retract_speed_mm_min: 60.0, // and 6 s back down
                rest_before_lift_s: 1.0,
                rest_after_lift_s: 1.5,
            },
            bottom_waits: None,
        }
    }

    /// A conventional printer, whose lift settings describe motion it really performs.
    fn lift_printer() -> PrinterProfile {
        ProfileRegistry::with_bundled()
            .printers()
            .find(|p| p.peel == PeelMode::Lift)
            .expect("a lift-peel printer in the bundle")
            .clone()
    }

    /// A tilt-release printer, where the vat moves instead of the plate.
    fn tilt_printer() -> PrinterProfile {
        ProfileRegistry::with_bundled()
            .printers()
            .find(|p| p.peel == PeelMode::Tilt)
            .expect("a tilt-peel printer in the bundle")
            .clone()
    }

    #[test]
    fn layer_motion_is_lift_plus_retract_plus_rests() {
        let s = timing_settings();
        // 6 s up + 6 s down, then 1.0 before + 1.5 after + 0.5 light-off of waits.
        assert!((lift_printer().layer_peel_seconds(&s) - 12.0).abs() < 1e-4);
        assert!((s.layer_wait_seconds(10) - 3.0).abs() < 1e-4);
    }

    /// Bottom waits apply to the bottom layers only; transition and normal layers wait normally,
    /// matching both vendor files. Unset, the bottom layers wait like the rest.
    #[test]
    fn bottom_waits_apply_to_the_bottom_layers_only() {
        let mut s = timing_settings(); // 3 bottom layers, 2 transition layers
        assert_eq!(
            s.waits_for_layer(0),
            s.normal_waits(),
            "unset = same as normal"
        );
        let burn_in = Waits {
            rest_before_lift_s: 3.0,
            rest_after_lift_s: 0.0,
            light_off_delay_s: 3.0,
        };
        s.bottom_waits = Some(burn_in);
        for i in 0..3 {
            assert_eq!(s.waits_for_layer(i), burn_in, "bottom layer {i}");
        }
        for i in [3, 4, 5, 500] {
            assert_eq!(s.waits_for_layer(i), s.normal_waits(), "layer {i}");
        }
        // The estimate charges the difference on exactly the bottom layers: 3 × (6 − 3) s more.
        let p = lift_printer();
        let mut plain = s;
        plain.bottom_waits = None;
        let extra = p.estimated_print_seconds(&s, 100) - p.estimated_print_seconds(&plain, 100);
        assert!((extra - 9.0).abs() < 1e-3, "got {extra}");
    }

    /// The SUNLU 35 µm Saturn 4 Ultra profile carries the bottom waits read from the Lychee file
    /// exported with it; the 50 µm one carries the same values over (no file behind it).
    #[test]
    fn the_community_35um_profile_has_its_bottom_waits() {
        let reg = ProfileRegistry::with_bundled();
        let r = reg.resin("sunlu/abs-like-black-saturn4ultra-35").unwrap();
        assert_eq!(
            r.base.bottom_waits,
            Some(Waits {
                rest_before_lift_s: 3.0,
                rest_after_lift_s: 0.0,
                light_off_delay_s: 3.0,
            })
        );
        let fifty = reg.resin("sunlu/abs-like-black-saturn4ultra-50").unwrap();
        assert_eq!(
            fifty.base.bottom_waits, r.base.bottom_waits,
            "carried over from 35 µm"
        );
    }

    /// The exact table Lychee wrote for the SUNLU 35 µm Saturn 4 Ultra profile.
    #[test]
    fn transition_ramp_matches_lychee() {
        let reg = ProfileRegistry::with_bundled();
        let s = reg
            .resin("sunlu/abs-like-black-saturn4ultra-35")
            .unwrap()
            .base;
        let lychee = [
            30.0, 30.0, 30.0, 30.0, 30.0, 25.35, 20.7, 16.05, 11.4, 6.75, 2.1, 2.1,
        ];
        for (i, want) in lychee.iter().enumerate() {
            let got = s.layer_exposure_seconds(i as u32);
            assert!(
                (got - want).abs() < 1e-3,
                "layer {i}: {got} vs Lychee's {want}"
            );
        }
    }

    /// The Saturn 4 series is marked as not supporting anti-aliasing, and a slice for it drops the
    /// resin's anti-aliasing; other printers keep it.
    #[test]
    fn saturn_4_series_slices_without_anti_aliasing() {
        let reg = ProfileRegistry::with_bundled();
        let mut s = reg.resins().next().unwrap().base;
        s.anti_alias = oni_types::AntiAlias::Grayscale { samples: 4 };
        for id in [
            "elegoo/saturn-4",
            "elegoo/saturn-4-ultra",
            "elegoo/saturn-4-ultra-16k",
        ] {
            let p = reg.printer(id).unwrap();
            assert!(!p.supports_anti_aliasing, "{id}");
            assert_eq!(
                p.effective_settings(&s).anti_alias,
                oni_types::AntiAlias::None
            );
        }
        let other = reg.printer("elegoo/saturn-3-ultra").unwrap();
        assert!(other.supports_anti_aliasing);
        assert_eq!(other.effective_settings(&s), s);
        // `true` is the default and is not written; `false` round-trips.
        let toml_other = toml::to_string(other).unwrap();
        assert!(!toml_other.contains("supports_anti_aliasing"));
        let s4 = reg.printer("elegoo/saturn-4-ultra").unwrap();
        let back: PrinterProfile = toml::from_str(&toml::to_string(s4).unwrap()).unwrap();
        assert!(!back.supports_anti_aliasing);
    }

    /// Absent stays absent on export (no churn in shared profiles); present round-trips; garbage
    /// is refused.
    #[test]
    fn bottom_waits_serialize_only_when_set() {
        let mut s = timing_settings();
        assert!(!toml::to_string(&s).unwrap().contains("bottom_waits"));
        s.bottom_waits = Some(Waits {
            rest_before_lift_s: 3.0,
            rest_after_lift_s: 0.0,
            light_off_delay_s: 3.0,
        });
        let back: PrintSettings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        s.bottom_waits.as_mut().unwrap().light_off_delay_s = -1.0;
        assert!(s.validate().is_err());
    }

    /// **A tilt-release machine must not be charged for a lift it never performs.** Established from
    /// Elegoo's own file for the Saturn 4 Ultra, which writes a lift distance of one layer height and
    /// a speed of zero. Charging the resin's 6 mm cycle here is what made our estimate run ~1.7× the
    /// vendor's.
    #[test]
    fn a_tilt_printer_charges_its_peel_cycle_not_the_resins_lift() {
        let s = timing_settings();
        let tilt = tilt_printer();
        let motion = tilt.layer_peel_seconds(&s);
        // Only the peel cycle, none of the 12 s of Z travel.
        assert!((motion - tilt.peel_cycle_s).abs() < 1e-4, "got {motion}");
        assert!(
            motion < lift_printer().layer_peel_seconds(&s),
            "tilt must be cheaper than hauling the plate 6 mm and back"
        );
    }

    /// Bottom layers, then a ramp whose last step lands on `normal_s`, then normal.
    #[test]
    fn exposure_ramps_through_the_transition_layers() {
        let s = timing_settings();
        for i in 0..3 {
            assert!(
                (s.layer_exposure_seconds(i) - 20.0).abs() < 1e-4,
                "layer {i}"
            );
        }
        // 2 transition layers step 1/2 and 2/2 of the way from 20 s to 2 s.
        assert!((s.layer_exposure_seconds(3) - 11.0).abs() < 1e-4);
        assert!((s.layer_exposure_seconds(4) - 2.0).abs() < 1e-4);
        assert!((s.layer_exposure_seconds(5) - 2.0).abs() < 1e-4);
        assert!((s.layer_exposure_seconds(9_999) - 2.0).abs() < 1e-4);
    }

    #[test]
    fn total_print_time_sums_exposure_and_motion() {
        let s = timing_settings();
        let p = lift_printer();
        assert_eq!(p.estimated_print_seconds(&s, 0), 0.0, "no layers, no time");
        // 3×20 + 11 + 2 + 2 = 75 s of exposure over 6 layers, plus 6×15 s of motion.
        assert!((p.estimated_print_seconds(&s, 6) - (75.0 + 90.0)).abs() < 1e-3);
        // The whole-job number must equal summing the per-layer durations, since the simulator
        // clocks layers one at a time while the estimate quotes the total.
        let summed: f32 = (0..250).map(|i| p.layer_seconds(&s, i)).sum();
        assert!((p.estimated_print_seconds(&s, 250) - summed).abs() < 0.05);
    }

    /// A profile with an unset (zero) speed must skew the estimate, never poison it with infinity.
    #[test]
    fn zero_speeds_do_not_produce_infinite_time() {
        let mut s = timing_settings();
        s.lift.lift_speed_mm_min = 0.0;
        s.lift.retract_speed_mm_min = 0.0;
        let p = lift_printer();
        let t = p.estimated_print_seconds(&s, 100);
        assert!(t.is_finite(), "got {t}");
        // No peel time at all; only the rests + light-off (3 s) remain per layer.
        assert!(p.layer_peel_seconds(&s).abs() < 1e-4);
    }

    /// The Saturn 4 Ultras peel by tilting (Elegoo's `ROOK.goo`) and are sliced the way Lychee's
    /// proven file is: pixels unflipped, header `MirrorY` (its prints read correctly; ours,
    /// mirrored in X from ROOK's header flag, were the mirror image). A mirrored print is six
    /// wasted hours.
    #[test]
    fn saturn_4_ultra_matches_the_proven_files() {
        let reg = ProfileRegistry::with_bundled();
        for id in ["elegoo/saturn-4-ultra", "elegoo/saturn-4-ultra-16k"] {
            let p = reg.printer(id).unwrap_or_else(|| panic!("{id} missing"));
            assert_eq!(
                p.mirror,
                Mirror::None,
                "{id}: Lychee's pixels are unflipped"
            );
            assert_eq!(
                p.file_mirror,
                Some(Mirror::Y),
                "{id}: Lychee's header says MirrorY"
            );
            assert_eq!(p.peel, PeelMode::Tilt, "{id}: tilt release, not a Z lift");
            assert!(
                p.peel_cycle_s > 0.0,
                "{id}: tilt needs a characterised cycle"
            );
        }
        // Verified on the Saturn 4 Ultra, applied vendor-wide.
        for p in reg
            .printers()
            .filter(|p| p.meta.id.0.starts_with("elegoo/"))
        {
            assert_eq!(p.mirror, Mirror::None, "{}", p.meta.id);
            assert_eq!(p.file_mirror, Some(Mirror::Y), "{}", p.meta.id);
        }
    }

    /// Every bundled profile passes the same validation an import does (release builds don't run
    /// the `debug_assert` in `with_bundled`, so this is the check that counts).
    #[test]
    fn bundled_profiles_validate() {
        let problems = bundled::bundled_file().problems();
        assert!(problems.is_empty(), "{problems:#?}");
    }

    /// Garbage hardware or settings are refused at import, with the reason, and nothing is merged.
    #[test]
    fn invalid_profiles_are_refused_on_import() {
        let reg = ProfileRegistry::with_bundled();
        let mut bad = reg.printers().next().unwrap().clone();
        bad.meta.id = ProfileId("user/broken".into());
        bad.resolution = Resolution::new(0, 1_000_000);
        let toml = toml::to_string(&ProfileFile {
            printers: vec![bad],
            ..Default::default()
        })
        .unwrap();
        let mut fresh = ProfileRegistry::with_bundled();
        let err = fresh.import_str(&toml, ProfileSource::User).unwrap_err();
        assert!(matches!(err, ProfileError::Invalid { .. }), "{err}");
        assert!(
            fresh.printer("user/broken").is_none(),
            "nothing half-imported"
        );

        let mut s = reg.resins().next().unwrap().base;
        s.layer_height_um = 0;
        assert!(s.validate().is_err());
        s.layer_height_um = 50;
        s.anti_alias = oni_types::AntiAlias::Grayscale { samples: 255 };
        assert!(s.validate().is_err());
        s.anti_alias = oni_types::AntiAlias::Grayscale { samples: 8 };
        s.exposure.normal_s = f32::NAN;
        assert!(s.validate().is_err());
    }

    #[test]
    fn bundled_loads_and_resolves() {
        let reg = ProfileRegistry::with_bundled();
        assert!(
            reg.printers().count() >= 3,
            "expect Mars/Saturn/Jupiter set"
        );
        // Every matched print profile must resolve its printer + resin.
        let print_ids: Vec<String> = reg.prints().map(|p| p.meta.id.0.clone()).collect();
        for id in print_ids {
            reg.resolve_print(&id)
                .expect("matched profile must resolve");
        }
    }

    #[test]
    fn every_bundled_printer_and_resin_has_an_explicit_short_name() {
        let reg = ProfileRegistry::with_bundled();
        let named: Vec<(&str, Option<&String>)> = reg
            .printers()
            .map(|p| (p.meta.id.0.as_str(), p.meta.short_name.as_ref()))
            .chain(
                reg.resins()
                    .map(|r| (r.meta.id.0.as_str(), r.meta.short_name.as_ref())),
            )
            .collect();
        assert!(named.len() >= 60, "expected the full bundled set");
        for (id, short) in named {
            let short = short.unwrap_or_else(|| panic!("{id}: bundled profiles set short_name"));
            assert!(!short.is_empty(), "{id}: empty short_name");
            assert!(
                short
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{id}: short_name {short:?} must be filename-safe [a-z0-9-]",
            );
            assert_eq!(
                short,
                &slugify(short),
                "{id}: short_name must be its own slug"
            );
        }
    }

    /// **`short_name` is not an identifier and must never become one.** A resin's
    /// 35 µm and printer-tuned variants are the same bottle, so they share a
    /// name; `id` is what stays unique. This pins the sharing so a future
    /// "duplicate short_name" cleanup fails loudly here first.
    #[test]
    fn short_names_are_shared_across_variants_of_one_bottle() {
        let reg = ProfileRegistry::with_bundled();
        let count = |want: &str| {
            reg.resins()
                .filter(|r| r.meta.short_name.as_deref() == Some(want))
                .count()
        };
        // Generic plus five printers (Saturn 4 Ultra 12K/16K, Saturn 3 Ultra, Mars 4 Ultra,
        // Mars 5 Ultra), each at 50, 35, 30 and 20 µm.
        assert_eq!(count("elegoo-standard-grey"), 24);
        // Generic at 50, 30 and 20 µm; the Saturn 4 Ultra at those and the community 35 µm.
        assert_eq!(count("sunlu-abs-black"), 7);
        // Ids stay unique even though names are shared.
        let ids: Vec<&str> = reg.resins().map(|r| r.meta.id.0.as_str()).collect();
        let unique: std::collections::HashSet<&str> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len(), "resin ids must stay unique");
    }

    /// Every bundled resin must say where its numbers came from. `Unknown` is the honest default for
    /// a third-party file, but shipping it ourselves would just be the old problem with a new field.
    #[test]
    fn every_bundled_resin_records_its_provenance() {
        let reg = ProfileRegistry::with_bundled();
        for r in reg.resins() {
            assert_ne!(
                r.provenance,
                Provenance::Unknown,
                "{}: bundled resins must record provenance",
                r.meta.id
            );
        }
    }

    /// The distinction that makes the field worth having: **no manufacturer publishes our fine-layer
    /// numbers**. A 35 µm variant is either the 50 µm baseline scaled (`Derived`) or replaced with a
    /// community profile for that exact combination (`Community`) — never `Published`, which would
    /// claim a vendor stands behind it.
    ///
    /// This test already earned its keep once: it failed the moment the SUNLU Saturn 4 Ultra entries
    /// moved to community data, forcing the change to be deliberate rather than silent.
    #[test]
    fn fine_layer_profiles_are_never_marked_published() {
        let reg = ProfileRegistry::with_bundled();
        let fine: Vec<&ResinProfile> = reg
            .resins()
            .filter(|r| r.base.layer_height_um < 50)
            .collect();
        assert!(fine.len() >= 55, "expected the whole fine-layer tier");
        // Every bottle offers 50, 30 and 20 µm on every printer it has settings for.
        for r in reg.resins().filter(|r| r.base.layer_height_um == 50) {
            for um in [30, 20] {
                assert!(
                    reg.resins().any(|o| o.meta.short_name == r.meta.short_name
                        && o.tuned_for == r.tuned_for
                        && o.base.layer_height_um == um
                        && o.base.exposure.normal_s < r.base.exposure.normal_s),
                    "{}: no {um} µm row with a shorter exposure",
                    r.meta.id
                );
            }
        }
        for r in &fine {
            assert!(
                matches!(
                    r.provenance,
                    Provenance::Derived
                        | Provenance::Community
                        | Provenance::Verified
                        | Provenance::Measured
                ),
                "{}: no vendor publishes a fine-layer figure for us to claim, got {:?}",
                r.meta.id,
                r.provenance
            );
        }
        // The bulk is still our own extrapolation; only the combinations with real-world evidence
        // have been promoted out of it.
        assert!(
            fine.iter()
                .filter(|r| r.provenance == Provenance::Derived)
                .count()
                >= 18,
            "most of the fine tier is still derived"
        );
        // And the manufacturer's own per-printer figures are recorded as such.
        assert!(
            reg.resins()
                .any(|r| r.provenance == Provenance::Published && r.tuned_for.is_some()),
            "the Elegoo per-printer set should be marked published"
        );
    }

    /// The community entries must actually differ from the extrapolation they replaced — otherwise
    /// the promotion is a label change with no substance behind it.
    #[test]
    fn community_profiles_carry_real_measured_numbers() {
        let reg = ProfileRegistry::with_bundled();
        let community: Vec<&ResinProfile> = reg
            .resins()
            .filter(|r| r.provenance == Provenance::Community)
            .collect();
        assert!(!community.is_empty(), "the SUNLU Saturn 4 Ultra set");
        for r in community {
            // A 1 s settle before curing is what every community profile and Elegoo's own reference
            // file use; our extrapolated profiles had 0.5 s.
            assert!(
                (r.base.exposure.light_off_delay_s - 1.0).abs() < 1e-4,
                "{}: community profiles rest 1 s before curing",
                r.meta.id
            );
            assert!(
                r.base.exposure.transition_layers >= 6,
                "{}: community profiles ramp over more layers than our flat 4-5",
                r.meta.id
            );
        }
    }

    #[test]
    fn short_name_falls_back_to_a_slug_of_the_name() {
        let mut meta = ProfileRegistry::with_bundled()
            .printers()
            .next()
            .expect("bundled printers")
            .meta
            .clone();

        meta.short_name = None;
        meta.name = "Elegoo Saturn 4 Ultra 12K".into();
        assert_eq!(meta.short_name(), "elegoo-saturn-4-ultra-12k");

        // Blank is treated as absent, not as a legitimate empty name.
        meta.short_name = Some("   ".into());
        assert_eq!(meta.short_name(), "elegoo-saturn-4-ultra-12k");

        meta.short_name = Some("saturn4ultra12k".into());
        assert_eq!(meta.short_name(), "saturn4ultra12k");
    }

    #[test]
    fn slugify_keeps_filenames_safe() {
        assert_eq!(
            slugify("SUNLU ABS-Like Black — 50 µm"),
            "sunlu-abs-like-black-50-m"
        );
        assert_eq!(slugify("  spaced  out  "), "spaced-out");
        assert_eq!(slugify("a/b\\c:d"), "a-b-c-d");
        assert_eq!(slugify("---"), "");
        assert_eq!(slugify("Mars 4 Ultra"), "mars-4-ultra");
    }

    /// Older profiles predate the field and must still load and round-trip.
    #[test]
    fn short_name_is_optional_on_disk() {
        let toml = r#"
            [[printers]]
            meta = { id = "x/y", schema_version = 1, name = "X Y", source = "user" }
            build_volume_mm = [100.0, 60.0, 150.0]
            resolution = { x = 2000, y = 1200 }
            pixel_size_um = [50.0, 50.0]
            default_format = "goo"
        "#;
        let f: ProfileFile = toml::from_str(toml).expect("legacy profile must load");
        let meta = &f.printers[0].meta;
        assert_eq!(meta.short_name, None);
        assert_eq!(meta.short_name(), "x-y");
        // Absent stays absent on write — no churn in exported profiles.
        let out = toml::to_string(&f).expect("serialize");
        assert!(!out.contains("short_name"), "None must not serialize");
    }

    #[test]
    fn bundled_printer_specs_are_consistent() {
        use oni_types::FormatId;
        let reg = ProfileRegistry::with_bundled();
        for p in reg.printers() {
            let id = &p.meta.id.0;
            // Bundled printers must target a container the slicer actually writes for real hardware.
            assert!(
                matches!(p.default_format, FormatId::Goo | FormatId::Ctb),
                "{id}: bundled printer format must be goo or ctb, got {:?}",
                p.default_format
            );
            // build_volume must equal resolution * pixel pitch (pixel-accurate mapping invariant).
            let (rx, ry) = (p.resolution.x as f32, p.resolution.y as f32);
            let ex = rx * p.pixel_size_um[0] / 1000.0;
            let ey = ry * p.pixel_size_um[1] / 1000.0;
            assert!(
                (ex - p.build_volume_mm[0]).abs() < 0.1 && (ey - p.build_volume_mm[1]).abs() < 0.1,
                "{id}: build {:?} != resolution*pitch ({ex:.3} x {ey:.3})",
                p.build_volume_mm
            );
            assert!(p.build_volume_mm[2] > 0.0, "{id}: zero Z build height");
        }
    }

    #[test]
    fn bundled_covers_all_four_resin_brands() {
        let reg = ProfileRegistry::with_bundled();
        for vendor in ["Elegoo", "Anycubic", "SUNLU", "Siraya Tech"] {
            assert!(
                reg.resins().any(|r| r.vendor == vendor),
                "expected bundled resins for {vendor}"
            );
        }
        // Phrozen printers were added alongside the Elegoo set.
        assert!(
            reg.printers().any(|p| p.meta.id.0.starts_with("phrozen/")),
            "expected bundled Phrozen printers"
        );
        // Both 50 µm and 35 µm variants exist for a representative resin.
        assert!(reg.resin("elegoo/standard-grey").is_some());
        assert!(reg.resin("elegoo/standard-grey-35").is_some());
    }

    #[test]
    fn printer_tuned_resins_target_only_their_printer() {
        let reg = ProfileRegistry::with_bundled();
        let tuned = reg
            .resin("elegoo/standard-grey-saturn4ultra16k-50")
            .expect("tuned resin present");
        assert_eq!(
            tuned.tuned_for.as_ref().map(|p| p.0.as_str()),
            Some("elegoo/saturn-4-ultra-16k")
        );
        // A printer-tuned resin shows in the picker for its printer, hidden for a different one.
        assert!(reg.resin_targets_printer(tuned, "elegoo/saturn-4-ultra-16k"));
        assert!(!reg.resin_targets_printer(tuned, "elegoo/mars-5-ultra"));
        // Its `tuned_for` must point at a printer that actually exists (no dangling tune target).
        let target = &tuned.tuned_for.as_ref().unwrap().0;
        assert!(reg.printer(target).is_some(), "tuned_for target must exist");
        // Generic resins still show for that printer alongside the tuned one.
        let generic = reg.resin("elegoo/standard-grey").unwrap();
        assert!(reg.resin_targets_printer(generic, "elegoo/saturn-4-ultra-16k"));
    }

    #[test]
    fn user_overrides_bundled() {
        let mut reg = ProfileRegistry::with_bundled();
        let first = reg.printers().next().unwrap().meta.id.0.clone();
        let toml = format!(
            r#"
[[printers]]
meta = {{ id = "{first}", schema_version = 1, name = "Custom Override" }}
build_volume_mm = [100.0, 100.0, 100.0]
resolution = {{ x = 1000, y = 1000 }}
pixel_size_um = [100.0, 100.0]
default_format = "goo"
"#
        );
        reg.import_str(&toml, ProfileSource::User).unwrap();
        assert_eq!(reg.printer(&first).unwrap().meta.name, "Custom Override");
    }

    #[test]
    fn user_profiles_roundtrip_through_toml() {
        // Edit a bundled resin into a User copy, snapshot the user delta, and reload it into a fresh
        // bundled registry — the override must survive the TOML round-trip and win precedence.
        let mut reg = ProfileRegistry::with_bundled();
        let rid = reg.resins().next().unwrap().meta.id.0.clone();
        let mut edited = reg.resin(&rid).unwrap().clone();
        edited.meta.source = ProfileSource::User;
        edited.base.exposure.normal_s = 9.99;
        reg.upsert_resin(edited);

        // Only the edited resin is a User profile.
        let delta = reg.user_profiles();
        assert_eq!(delta.resins.len(), 1);
        assert!(delta.printers.is_empty() && delta.prints.is_empty());

        let toml = toml::to_string_pretty(&delta).unwrap();
        let mut fresh = ProfileRegistry::with_bundled();
        fresh.import_str(&toml, ProfileSource::User).unwrap();
        assert_eq!(fresh.resin(&rid).unwrap().base.exposure.normal_s, 9.99);
    }

    #[test]
    fn remove_user_resin_restores_nothing_but_clears_entry() {
        let mut reg = ProfileRegistry::with_bundled();
        let rid = reg.resins().next().unwrap().meta.id.0.clone();
        let mut edited = reg.resin(&rid).unwrap().clone();
        edited.meta.id = ProfileId("user/scratch-resin".to_string());
        edited.meta.source = ProfileSource::User;
        reg.upsert_resin(edited);
        assert!(reg.resin("user/scratch-resin").is_some());
        reg.remove_resin("user/scratch-resin");
        assert!(reg.resin("user/scratch-resin").is_none());
    }

    #[test]
    fn resin_tuned_for_is_optional_and_roundtrips() {
        // `tuned_for` is optional: a resin that omits it loads as None (generic). The bundle now
        // ships **both** — most resins are generic, plus a few printer-tuned first-party ones.
        let reg = ProfileRegistry::with_bundled();
        assert!(
            reg.resins().any(|r| r.tuned_for.is_none()),
            "generic (untuned) resins exist"
        );
        assert!(
            reg.resins().any(|r| r.tuned_for.is_some()),
            "printer-tuned resins exist"
        );
        // A specific generic resin loads with no tune target.
        assert!(reg
            .resin("elegoo/standard-grey")
            .unwrap()
            .tuned_for
            .is_none());

        // A resin TOML that sets `tuned_for` round-trips.
        let toml = r#"
[[resins]]
meta = { id = "user/grey-saturn", schema_version = 1, name = "Grey (Saturn)" }
tuned_for = "elegoo/saturn-4-ultra"
base = { layer_height_um = 50, exposure = { normal_s = 2.5, bottom_s = 30.0 }, lift = { lift_height_mm = 6.0, lift_speed_mm_min = 60.0, retract_speed_mm_min = 180.0 } }
"#;
        let mut reg2 = ProfileRegistry::with_bundled();
        reg2.import_str(toml, ProfileSource::User).unwrap();
        let r = reg2.resin("user/grey-saturn").unwrap();
        assert_eq!(
            r.tuned_for.as_ref().map(|p| p.0.as_str()),
            Some("elegoo/saturn-4-ultra")
        );
    }

    #[test]
    fn resin_targets_printer_filter() {
        let reg = ProfileRegistry::with_bundled();
        let printer = reg.printers().next().unwrap().meta.id.0.clone();

        let mut generic = reg.resins().next().unwrap().clone();
        generic.tuned_for = None;
        assert!(
            reg.resin_targets_printer(&generic, &printer),
            "generic matches any printer"
        );

        let mut exact = generic.clone();
        exact.tuned_for = Some(ProfileId(printer.clone()));
        assert!(
            reg.resin_targets_printer(&exact, &printer),
            "exact id matches"
        );
        assert!(
            !reg.resin_targets_printer(&exact, "elegoo/some-other-printer"),
            "a real-but-different printer does not match"
        );

        let mut dangling = generic.clone();
        dangling.tuned_for = Some(ProfileId("elegoo/deleted-printer".to_string()));
        assert!(
            reg.resin_targets_printer(&dangling, &printer),
            "dangling reference falls back to generic"
        );
    }
}
