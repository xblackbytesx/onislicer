// SPDX-License-Identifier: AGPL-3.0-or-later
//! Support-generation **seam**. The generator that fills these in lives in `oni-support`
//! (it needs the slicer for island detection); this crate only owns the data contract.
//!
//! The design contract: support generation is a transform `PositionedModel -> PositionedModel`
//! that fills in `supports = Some(..)`, inserted between layout and slicing. The slicer treats
//! each mesh in `supports.solids` (already in world space) as its own even-odd fill region ORed
//! onto the model's, so overlaps union into solid material; pre-supported imported meshes still
//! "work" with no special handling (their supports are simply part of the base mesh).

use crate::mesh::Mesh;
use crate::model::PositionedModel;
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Why a point needs support — drives preview color and density/bracing logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SupportPointKind {
    /// Sits on a downward-facing (overhang) surface of the mesh.
    Overhang,
    /// A floating island found by slicing: nothing supports it in the layer below.
    Island,
    /// A local low point / tip that must be anchored.
    Minimum,
    /// Placed by the user (the manual-support tool). Never thinned, mandatory to route.
    Manual,
}

impl SupportPointKind {
    /// Mandatory points are each the **sole anchor** of a feature that would otherwise print
    /// detached (an island's first layer, a local minimum), or an explicit user placement —
    /// they may never be merged or thinned away. Overhang grid points are discretionary
    /// coverage that can be.
    pub fn is_mandatory(self) -> bool {
        matches!(
            self,
            SupportPointKind::Island | SupportPointKind::Minimum | SupportPointKind::Manual
        )
    }
}

/// Per-support strength class: the **single source of truth** for the Light/Medium/Heavy radii,
/// shared by the app's global preset (which copies these values into [`SupportConfig`]) and by
/// per-support overrides (routing resolves a point's radii from its own class, falling back to
/// the config). Absolute values, so "Heavy" means the same thing everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SupportStrength {
    Light,
    Medium,
    Heavy,
}

impl SupportStrength {
    pub const ALL: [SupportStrength; 3] = [
        SupportStrength::Light,
        SupportStrength::Medium,
        SupportStrength::Heavy,
    ];

    /// `(pillar_radius_mm, contact_radius_mm, base_radius_mm)`.
    pub fn radii(self) -> (f32, f32, f32) {
        match self {
            SupportStrength::Light => (0.4, 0.10, 1.0),
            SupportStrength::Medium => (0.6, 0.15, 1.5),
            SupportStrength::Heavy => (0.9, 0.25, 2.2),
        }
    }

    /// How far the tip's embedded spike penetrates past the model surface (mm). Scales with the
    /// class: the spike tapers to a point, so grip comes from its lateral surface — a Light tip
    /// (small radius) neither needs nor tolerates a Heavy tip's depth, and its removal scar stays
    /// proportionate to its contact.
    pub fn depth_mm(self) -> f32 {
        match self {
            SupportStrength::Light => 0.15,
            SupportStrength::Medium => 0.20,
            SupportStrength::Heavy => 0.30,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SupportStrength::Light => "Light",
            SupportStrength::Medium => "Medium",
            SupportStrength::Heavy => "Heavy",
        }
    }
}

/// How close together the generated supports stand: the one number behind it is
/// [`SupportConfig::point_spacing_mm`], the distance between support points on an overhang (and
/// across a large island). Independent of [`SupportStrength`]: many light supports and a few heavy
/// ones are both sound choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SupportDensity {
    Sparse,
    Normal,
    Dense,
}

impl SupportDensity {
    pub const ALL: [SupportDensity; 3] = [
        SupportDensity::Sparse,
        SupportDensity::Normal,
        SupportDensity::Dense,
    ];

    /// Distance between support points (mm). Normal is the long-standing default.
    pub fn spacing_mm(self) -> f32 {
        match self {
            SupportDensity::Sparse => 4.5,
            SupportDensity::Normal => 3.0,
            SupportDensity::Dense => 2.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SupportDensity::Sparse => "Sparse",
            SupportDensity::Normal => "Normal",
            SupportDensity::Dense => "Dense",
        }
    }
}

/// A contact point where the model needs support, in world (plate) coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SupportPoint {
    pub pos: Vec3,
    pub kind: SupportPointKind,
    /// Per-support strength override; `None` = use the [`SupportConfig`] radii (the global
    /// preset). Set by manual placement or a per-support override edit.
    #[serde(default)]
    pub strength: Option<SupportStrength>,
    /// Per-support tip penetration depth override (mm); `None` = the strength class's depth if a
    /// class is set, else [`SupportConfig::contact_depth_mm`]. An explicit depth wins over both.
    #[serde(default)]
    pub depth_mm: Option<f32>,
    /// Radius of this contact alone (mm), whatever its class or the config says. It was chosen for
    /// this spot (in the slicer the support came from), so the pull estimate leaves it as it is.
    #[serde(default)]
    pub contact_radius_mm: Option<f32>,
    /// Unit **inward** surface normal at the contact — the direction that goes *into* the material.
    /// `Vec3::ZERO` = unknown, and the tip then buries along its own axis (see [`SupportTip::normal`]).
    ///
    /// Known for overhang points, which is where it matters: those sit on angled faces by
    /// definition. Grid-derived island anchors have no surface to read a normal from, but they sit
    /// on near-horizontal undersides — that is what makes them islands — so the vertical fallback is
    /// already the right answer for them.
    #[serde(default)]
    pub normal: Vec3,
    /// On the wall of a hollow, sealed inside the part. Its support can only ever stand on the
    /// cavity floor, so [`SupportConfig::allow_on_model`] does not apply to it.
    #[serde(default)]
    pub internal: bool,
}

impl SupportPoint {
    pub fn new(pos: Vec3, kind: SupportPointKind) -> Self {
        Self {
            pos,
            kind,
            strength: None,
            depth_mm: None,
            contact_radius_mm: None,
            normal: Vec3::ZERO,
            internal: false,
        }
    }

    /// A point that knows which way the surface faces. `normal` points **into** the material.
    pub fn with_normal(pos: Vec3, kind: SupportPointKind, normal: Vec3) -> Self {
        Self {
            normal: normal.normalize_or_zero(),
            ..Self::new(pos, kind)
        }
    }
}

/// A user-placed support contact, in the object's **local** frame (so it follows
/// move/rotate/scale and re-applies on every regeneration).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ManualSupport {
    pub pos: Vec3,
    /// `None` = inherit the global preset at build time.
    #[serde(default)]
    pub strength: Option<SupportStrength>,
    /// Per-point tip depth override (mm); `None` = class/global default (see
    /// [`SupportPoint::depth_mm`]).
    #[serde(default)]
    pub depth_mm: Option<f32>,
    /// A contact size of its own (see [`SupportPoint::contact_radius_mm`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_radius_mm: Option<f32>,
}

/// Manual edits layered over auto-generation, stored in the object's **local** frame and
/// persisted with the project. Regeneration = detect + thin (auto) → apply these edits → route,
/// so removals/overrides survive transforms and re-runs. Removal and override markers each act
/// on the **single nearest** generated point within a small match radius (they're keyed by
/// contact position, the only stable identity a regenerated point has).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SupportEdits {
    /// User-placed contacts, routed as mandatory points.
    pub added: Vec<ManualSupport>,
    /// Suppression markers: each removes the nearest generated point.
    pub removed: Vec<Vec3>,
    /// Per-support strength overrides: `(contact anchor, class)` applied to the nearest point.
    pub overrides: Vec<(Vec3, SupportStrength)>,
    /// Per-support tip-depth overrides: `(contact anchor, depth mm)` applied to the nearest
    /// point. Independent of `overrides` — a point can carry either or both (an explicit depth
    /// wins over the class's default depth).
    pub depth_overrides: Vec<(Vec3, f32)>,
    /// When true, the auto-detected points are excluded entirely — the object is supported by
    /// `added` alone. This is the state you get by manually supporting a model that was never
    /// auto-generated; "Generate supports" always switches auto back on.
    pub manual_only: bool,
}

impl SupportEdits {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.overrides.is_empty()
            && self.depth_overrides.is_empty()
            && !self.manual_only
    }
}

/// A single contact tip touching the model — feathered: a small contact that widens into the body.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SupportTip {
    pub contact: Vec3,
    /// Bottom of the tip cone (and the top of the pillar, if any). Routing clamps this so the tip
    /// never extends below the support's landing surface — the anti-pierce guarantee.
    pub base: Vec3,
    pub radius_mm: f32,
    /// Radius of the tip cone at its base — the pillar body it widens into. `0` (legacy projects
    /// saved before per-support strength) = fall back to `SupportConfig::pillar_radius_mm`.
    #[serde(default)]
    pub pillar_radius_mm: f32,
    /// Resolved penetration depth of the embedded spike past the contact (mm), carried so the
    /// stored structure realizes exactly on load. `0` (legacy projects saved before per-support
    /// depth) = fall back to `SupportConfig::contact_depth_mm`.
    #[serde(default)]
    pub depth_mm: f32,
    /// Unit **inward** surface normal at the contact; `Vec3::ZERO` = unknown.
    ///
    /// The spike buries along this rather than along the tip's own axis, so `depth_mm` is a *true
    /// perpendicular* bite on an angled face. Burying along the axis instead only reaches
    /// `depth · cos θ` into the material — a 45° face loses 29% of its grip, and it is precisely the
    /// outermost tips on a curved underside (the ones a sweeping peel front loads hardest) that sit
    /// on the steepest faces. `ZERO` reproduces the old axis-aligned behavior exactly, which is
    /// what legacy projects and normal-less island anchors get.
    #[serde(default)]
    pub normal: Vec3,
    /// How much of the way from the contact to `base` is the cone (mm); the rest is a full-width
    /// arm reaching over to the pillar. `0` = all of it is the cone.
    #[serde(default)]
    pub cone_mm: f32,
    /// The peel is estimated to pull this contact harder than its size is good for, and it is as
    /// thick as it gets.
    #[serde(default)]
    pub overloaded: bool,
}

/// A vertical (or near-vertical) support column from `top` (just under the tip) down to `base`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pillar {
    pub base: Vec3,
    pub top: Vec3,
    pub radius_mm: f32,
    /// Flared-foot radius where a plate-anchored pillar meets the plate. `0` (legacy projects) =
    /// fall back to `SupportConfig::base_radius_mm`.
    #[serde(default)]
    pub foot_radius_mm: f32,
    /// True when the base rests on the build plate (gets a foot/raft); false = lands on the model.
    pub on_plate: bool,
}

/// A diagonal/horizontal brace between two pillars, for buckling resistance.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bridge {
    pub a: Vec3,
    pub b: Vec3,
    pub radius_mm: f32,
}

/// Pattern of a raft's base slab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RaftStyle {
    /// A filled slab.
    Solid,
    /// A lattice of bars (saves resin).
    Grid,
    /// A filled slab with a raised perimeter rim.
    Lip,
    /// An organic web of cell walls (saves resin).
    Voronoi,
}

/// Footprint outline a raft is built on — both always cover every support base + margin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RaftFootprint {
    /// Convex hull of the support bases, rounded-offset by the margin (hugs the supports).
    Hull,
    /// Axis-aligned bounding box of the support bases, expanded by the margin (square).
    Rectangle,
}

/// A base raft beneath the supports. The footprint is derived from the plate-anchored pillar bases.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Raft {
    pub style: RaftStyle,
    pub footprint: RaftFootprint,
    /// Slab height; the raft occupies world Z in `[0, thickness_mm]`.
    pub thickness_mm: f32,
    /// How far the footprint extends past the support-base hull/box (mm). Also the budget the
    /// beveled rim draws from: the slope (`bevel_width_mm`) plus the band's plateau must fit
    /// inside it (`bevel_width_mm ≤ margin_mm − 0.55`), else the bevel halves to fit.
    pub margin_mm: f32,
    /// Grid spacing / Voronoi seed spacing (mm).
    pub cell_mm: f32,
    /// Wall thickness of grid/voronoi bars and the lip rim (mm).
    pub wall_mm: f32,
    /// Extra height of the raised rim for [`RaftStyle::Lip`] (mm, above `thickness_mm`).
    pub lip_height_mm: f32,
    /// Height of the thin outer edge of the beveled rim (mm): the raft's outline stays this thin
    /// so a scraper can scoop under it, and the top slopes up to full `thickness_mm` over
    /// `bevel_width_mm`. `#[serde(default)]` → `0.0` in projects saved before the bevel existed,
    /// which — together with a zero `bevel_width_mm` — realizes the legacy square 90° edge
    /// exactly (a container-level default would silently re-shape saved rafts on load).
    #[serde(default)]
    pub edge_height_mm: f32,
    /// Horizontal run of the slope from the outline in to full thickness (mm). Below 0.2 the
    /// bevel is off (legacy square edge). The default equals `margin_mm` so pillar feet (which
    /// sit ≥ margin inside the outline) never pierce the sloped surface; a wider bevel only
    /// costs cosmetic cone pokes, like pillars poking through the raft top by design.
    #[serde(default)]
    pub bevel_width_mm: f32,
}

impl Default for Raft {
    fn default() -> Self {
        Self {
            style: RaftStyle::Solid,
            footprint: RaftFootprint::Hull,
            // ~16 layers at 35 µm, ~11 at 50 µm — matched to what the commercial slicers actually
            // print (measured off a Lychee raft at 35 µm: about 15 layers). The old 1.5 mm was
            // nearly three times that: a raft only has to survive the scrape and hold the bottom
            // layers down, and every extra layer is resin, print time and peel force.
            thickness_mm: 0.55,
            // 3.0 = the bevel + plateau with room to spare (commercial rafts carry a similar
            // border), and it keeps pillar feet clear of the sloped rim region.
            margin_mm: 3.0,
            cell_mm: 3.0,
            wall_mm: 0.8,
            lip_height_mm: 0.6,
            // The rim geometry is proportional to the slab, not absolute — left at the old 0.4/2.0
            // against a 0.55 slab these would have flattened the ramp to about 4°, losing the edge
            // entirely. 0.15 rising to 0.55 over 0.3 mm is a short, steep (~53°) chamfer: it still
            // leaves the thin outer lip a scraper wedges under, with far less of a flat apron than
            // a long shallow ramp. User-picked over the wider 0.8.
            edge_height_mm: 0.15,
            bevel_width_mm: 0.3,
        }
    }
}

/// The realized support structure attached to a [`PositionedModel`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SupportStructure {
    /// Detected contact points (analysis result; kept for preview + regeneration).
    pub points: Vec<SupportPoint>,
    pub tips: Vec<SupportTip>,
    pub pillars: Vec<Pillar>,
    pub bridges: Vec<Bridge>,
    /// Islands the generator could not anchor without cutting through the model — surfaced to the
    /// user (e.g. highlighted) rather than supported by a piercing pillar.
    pub unsupported: Vec<SupportPoint>,
    pub raft: Option<Raft>,
    /// Realized world-space support solids; sliced and drawn together with the model. **One mesh
    /// per solid piece** (a support column, a raft slab/wall bar, a brace), each a closed,
    /// self-overlap-free surface: the slicer fills each solid as its own even-odd region and ORs
    /// them together, so the deliberate overlaps (tip penetration into the model, feet into the
    /// raft, wall bars crossing) union instead of XOR-carving hollow. **Ordering contract:** the
    /// first `tips.len()` entries are the per-tip columns in tip order (`solids[i] ↔ tips[i]`;
    /// a degenerate column is an *empty* mesh at its index, never dropped), then unpaired
    /// pillars, then bridges, then raft pieces — the app's edit-tool hover/click picking indexes
    /// columns by this. Skipped on (de)serialization — a derived cache, rebuilt from the resolved
    /// primitives via `oni_support::realize` so projects store the editable support set, not
    /// baked meshes.
    #[serde(skip)]
    pub solids: Vec<Mesh>,
}

/// Bracing (cross-bridge) tunables. Generated as a pass over the pillar set, independent of the
/// pillars themselves so it can be toggled/regenerated on its own.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bracing {
    pub enabled: bool,
    /// A pillar with more unbraced free height than this gets braced to nearby pillars (mm).
    pub max_unbraced_height_mm: f32,
    /// Only brace pillars whose horizontal separation is within this (mm).
    pub max_span_mm: f32,
    pub radius_mm: f32,
}

impl Default for Bracing {
    fn default() -> Self {
        // Tuned to match the industry tools (LycheeSlicer-style cross brackets): braces every few
        // mm between close neighbors, struts noticeably thinner than the pillars they tie.
        Self {
            enabled: true,
            max_unbraced_height_mm: 3.0,
            max_span_mm: 5.0,
            radius_mm: 0.35,
        }
    }
}

/// Tunables for the auto-support generator. Defaults favour **small feathered tips** (large stem,
/// very small contact) for clean removal, per the project's stated preference.
///
/// `#[serde(default)]` (container-level): any field absent from an older saved project is filled from
/// [`SupportConfig::default`], so adding tunables here stays backward-compatible.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SupportConfig {
    /// Downward faces inclined within this angle of the *horizontal* plane are overhangs needing
    /// support (so 0° = a flat ceiling, always supported; a near-vertical wall never is).
    pub overhang_angle_deg: f32,
    /// Target spacing between support points on overhangs / large islands (mm).
    pub point_spacing_mm: f32,
    /// Islands smaller than this still get a single support but are never subdivided (mm²).
    pub island_min_area_mm2: f32,
    /// Tiny feathered tip contact radius (mm).
    pub contact_radius_mm: f32,
    /// How far the tip's embedded spike penetrates past the model surface (mm). The buried part
    /// tapers to a point (the scar is a shallow cone, not a flat-floored plug), so grip comes
    /// from the spike's lateral surface. Global default; a point's strength class or explicit
    /// per-point depth override takes precedence (see [`SupportPoint::depth_mm`]).
    pub contact_depth_mm: f32,
    /// Length of the tapered cone from the contact up to the pillar body (mm).
    pub tip_length_mm: f32,
    /// Pillar body radius (mm).
    pub pillar_radius_mm: f32,
    /// Foot radius where a pillar meets the plate (≥ `pillar_radius_mm`) (mm).
    pub base_radius_mm: f32,
    /// Allow pillars to land on lower model surfaces where they cannot reach the plate.
    ///
    /// Off by default (owner): every such base is a second scar, usually on an upward face that
    /// shows. What cannot be reached from the plate is reported instead. Supports inside a hollow
    /// stand on the cavity floor either way: there is no plate in there and no surface to spoil
    /// (see [`SupportPoint::internal`]).
    pub allow_on_model: bool,
    /// Support overhangs on a hollow model's **inner** surface — chiefly the cavity roof, which is a
    /// genuine unsupported span and the reason this defaults to `true`.
    ///
    /// Turning it off is a real trade, not a cleanup: the roof then prints as a bare bridge and can
    /// sag or tear off its walls. But internal pillars are sealed inside the part forever — you can
    /// never reach in to remove them — so they add cured resin exactly where hollowing removed it,
    /// and they are visible through the shell on a clear resin. Same shape of choice as
    /// [`SupportConfig::allow_on_model`], but on by default because it is structurally right; off when
    /// the finish matters more.
    ///
    /// Only overhang *faces* are filtered. A detached island inside the cavity is material that will
    /// fall into the vat, so it is still anchored regardless.
    pub support_internal: bool,
    /// Leave the side marked to come out clean ([`ProtectedSide`](crate::ProtectedSide)) to the
    /// user: no automatic support touches it, and what hangs there is reported.
    ///
    /// Off by default (owner): a mark on the face beats a failed print.
    pub skip_marked_side: bool,
    /// Make supports thicker where the peel is estimated to pull harder than they are good for.
    pub size_by_pull: bool,
    /// Lift the model this far off the plate when generating supports, leaving room for the pillars
    /// (and a raft) underneath. `0.0` = model stays on the plate. Applied by the caller before
    /// generation (the generator works in the already-positioned frame).
    pub lift_mm: f32,
    pub bracing: Bracing,
    /// Base raft beneath the supports; `None` = no raft.
    pub raft: Option<Raft>,
    /// Extra clearance (mm), beyond a drain hole's own radius, to keep support contacts off the hole
    /// mouth so no tip prints inside a hole. Contacts that fall inside are nudged out to the rim.
    pub hole_avoid_margin_mm: f32,
    /// Radial search steps when routing a pillar around an obstruction to a nearby clear column
    /// (higher = more thorough but costlier; the future precision slider scales this).
    pub route_around_steps: u32,
}

impl Default for SupportConfig {
    fn default() -> Self {
        Self {
            overhang_angle_deg: 45.0,
            point_spacing_mm: 3.0,
            island_min_area_mm2: 0.2,
            contact_radius_mm: 0.15,
            // Medium-parity (the other defaults are the Medium row too): deep enough to weld at
            // 50 µm layers (4 layers of overlap), shallow enough not to scar. The old 0.3 default
            // paired with the flat-capped tip left ~0.4 mm-wide, 6-layer-deep divots.
            contact_depth_mm: 0.2,
            tip_length_mm: 2.5,
            pillar_radius_mm: 0.6,
            base_radius_mm: 1.5,
            allow_on_model: false,
            support_internal: true,
            skip_marked_side: false,
            size_by_pull: true,
            lift_mm: 5.0,
            bracing: Bracing::default(),
            raft: None,
            hole_avoid_margin_mm: 0.6,
            route_around_steps: 4,
        }
    }
}

// ---- Sanitizing values that came from a file ----------------------------------------------------
//
// Projects are shareable files, and every support number feeds a loop bound somewhere: a raft
// margin of 1e30 mm makes the grid walk `x += cell` without `x` ever changing, a `route_around_steps`
// of 4e9 spins for hours, a pillar 1e30 mm tall asks bracing for 1e30 bands. Serde can't express
// NaN in JSON, but it happily reads 1e30, so everything is clamped to a range far wider than any
// real print and narrower than "hangs the app". The ranges are supersets of what the UI offers, so
// clamping is the identity for anything the app itself saved.

/// Largest coordinate magnitude accepted from a file (mm): 100 m, well past any build plate.
pub const MAX_COORD_MM: f32 = 100_000.0;

/// `v` clamped to `[lo, hi]`, or `default` if it isn't a finite number (`f32::clamp` passes NaN
/// straight through).
fn fin(v: f32, lo: f32, hi: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        default
    }
}

/// A point that is finite and inside [`MAX_COORD_MM`].
pub fn sane_point(p: Vec3) -> bool {
    p.is_finite() && p.abs().max_element() <= MAX_COORD_MM
}

impl Raft {
    /// Every field forced into a sane range (see the module notes above).
    pub fn clamped(self) -> Self {
        let d = Raft::default();
        Self {
            thickness_mm: fin(self.thickness_mm, 0.05, 20.0, d.thickness_mm),
            margin_mm: fin(self.margin_mm, 0.0, 50.0, d.margin_mm),
            cell_mm: fin(self.cell_mm, 0.5, 100.0, d.cell_mm),
            wall_mm: fin(self.wall_mm, 0.05, 20.0, d.wall_mm),
            lip_height_mm: fin(self.lip_height_mm, 0.0, 20.0, d.lip_height_mm),
            edge_height_mm: fin(self.edge_height_mm, 0.0, 20.0, 0.0),
            bevel_width_mm: fin(self.bevel_width_mm, 0.0, 50.0, 0.0),
            ..self
        }
    }
}

/// What a support preset holds: the shape of one support, from the tip in the model down to
/// the foot on the plate, and how tall supports are braced. Not where supports go (spacing,
/// overhang) and not the lift: those stay per object, so one shape works at any density.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SupportShape {
    pub contact_radius_mm: f32,
    pub contact_depth_mm: f32,
    pub tip_length_mm: f32,
    pub pillar_radius_mm: f32,
    pub base_radius_mm: f32,
    pub bracing: Bracing,
}

impl Default for SupportShape {
    fn default() -> Self {
        SupportConfig::default().shape()
    }
}

impl SupportShape {
    /// The built-in shape of a strength class: its sizes and tip depth on the default tip
    /// length and bracing.
    pub fn builtin(strength: SupportStrength) -> Self {
        SupportConfig::default().with_strength(strength).shape()
    }

    /// The same shape, within what a drag in millimeters can tell apart.
    pub fn same(&self, other: &Self) -> bool {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
        let (a, b) = (self.bracing, other.bracing);
        near(self.contact_radius_mm, other.contact_radius_mm)
            && near(self.contact_depth_mm, other.contact_depth_mm)
            && near(self.tip_length_mm, other.tip_length_mm)
            && near(self.pillar_radius_mm, other.pillar_radius_mm)
            && near(self.base_radius_mm, other.base_radius_mm)
            && a.enabled == b.enabled
            && near(a.max_unbraced_height_mm, b.max_unbraced_height_mm)
            && near(a.max_span_mm, b.max_span_mm)
            && near(a.radius_mm, b.radius_mm)
    }

    /// Every size forced into the range a support config accepts (a preset file is user data).
    pub fn clamped(self) -> Self {
        SupportConfig::default().with_shape(self).clamped().shape()
    }
}

impl SupportConfig {
    /// The shape of these supports, as a preset holds it.
    pub fn shape(&self) -> SupportShape {
        SupportShape {
            contact_radius_mm: self.contact_radius_mm,
            contact_depth_mm: self.contact_depth_mm,
            tip_length_mm: self.tip_length_mm,
            pillar_radius_mm: self.pillar_radius_mm,
            base_radius_mm: self.base_radius_mm,
            bracing: self.bracing,
        }
    }

    /// These settings with a preset's shape; spacing, overhang, lift and the rest are kept.
    pub fn with_shape(self, shape: SupportShape) -> Self {
        Self {
            contact_radius_mm: shape.contact_radius_mm,
            contact_depth_mm: shape.contact_depth_mm,
            tip_length_mm: shape.tip_length_mm,
            pillar_radius_mm: shape.pillar_radius_mm,
            base_radius_mm: shape.base_radius_mm,
            bracing: shape.bracing,
            ..self
        }
    }

    /// Make every generated support this strong: the class's pillar, tip and base sizes and its
    /// tip depth. Supports given a class of their own keep it.
    pub fn with_strength(self, strength: SupportStrength) -> Self {
        let (pillar, contact, base) = strength.radii();
        Self {
            pillar_radius_mm: pillar,
            contact_radius_mm: contact,
            base_radius_mm: base,
            contact_depth_mm: strength.depth_mm(),
            ..self
        }
    }

    /// The strength class these sizes are, or `None` when they were set by hand.
    pub fn strength(&self) -> Option<SupportStrength> {
        SupportStrength::ALL
            .into_iter()
            .find(|s| self.with_strength(*s).same_sizes(self))
    }

    /// Space the generated supports this far apart.
    pub fn with_density(self, density: SupportDensity) -> Self {
        Self {
            point_spacing_mm: density.spacing_mm(),
            ..self
        }
    }

    /// The density these supports are spaced at, or `None` when the spacing was set by hand.
    pub fn density(&self) -> Option<SupportDensity> {
        SupportDensity::ALL
            .into_iter()
            .find(|d| (d.spacing_mm() - self.point_spacing_mm).abs() < 1e-3)
    }

    /// Same sizes, within what a drag in millimeters can tell apart.
    fn same_sizes(&self, other: &Self) -> bool {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
        near(self.pillar_radius_mm, other.pillar_radius_mm)
            && near(self.contact_radius_mm, other.contact_radius_mm)
            && near(self.base_radius_mm, other.base_radius_mm)
            && near(self.contact_depth_mm, other.contact_depth_mm)
    }

    /// Every field forced into a sane range (see the module notes above). The identity for any
    /// value the app's own controls can produce.
    pub fn clamped(self) -> Self {
        let d = SupportConfig::default();
        let b = self.bracing;
        Self {
            overhang_angle_deg: fin(self.overhang_angle_deg, 0.0, 89.0, d.overhang_angle_deg),
            point_spacing_mm: fin(self.point_spacing_mm, 0.3, 50.0, d.point_spacing_mm),
            island_min_area_mm2: fin(self.island_min_area_mm2, 0.0, 1.0e4, d.island_min_area_mm2),
            contact_radius_mm: fin(self.contact_radius_mm, 0.01, 5.0, d.contact_radius_mm),
            contact_depth_mm: fin(self.contact_depth_mm, 0.0, 5.0, d.contact_depth_mm),
            tip_length_mm: fin(self.tip_length_mm, 0.0, 50.0, d.tip_length_mm),
            pillar_radius_mm: fin(self.pillar_radius_mm, 0.05, 10.0, d.pillar_radius_mm),
            base_radius_mm: fin(self.base_radius_mm, 0.05, 20.0, d.base_radius_mm),
            lift_mm: fin(self.lift_mm, 0.0, 200.0, d.lift_mm),
            hole_avoid_margin_mm: fin(self.hole_avoid_margin_mm, 0.0, 20.0, d.hole_avoid_margin_mm),
            route_around_steps: self.route_around_steps.min(64),
            bracing: Bracing {
                max_unbraced_height_mm: fin(b.max_unbraced_height_mm, 0.1, 1000.0, 3.0),
                max_span_mm: fin(b.max_span_mm, 0.1, 100.0, 5.0),
                radius_mm: fin(b.radius_mm, 0.01, 10.0, 0.35),
                ..b
            },
            raft: self.raft.map(Raft::clamped),
            ..self
        }
    }
}

impl SupportStructure {
    /// The pillar a tip stands on: the one it tops, or for an arm the column it ends on.
    pub fn pillar_under(&self, tip: &SupportTip) -> Option<&Pillar> {
        let topped = self.pillars.iter().find(|p| p.top == tip.base);
        topped.or_else(|| {
            let near = |p: &&Pillar| {
                p.base.truncate().distance(tip.base.truncate()) < 1e-2
                    && (p.base.z..p.top.z).contains(&tip.base.z)
            };
            let arm = tip.cone_mm > 0.0;
            self.pillars.iter().filter(|_| arm).find(near)
        })
    }

    /// Every stored coordinate finite and within [`MAX_COORD_MM`], every radius/depth finite and
    /// plausible. A structure that fails this came from a damaged or hostile file and is safer
    /// regenerated than realized.
    pub fn is_sane(&self) -> bool {
        let r = |v: f32| v.is_finite() && (0.0..=50.0).contains(&v);
        self.points
            .iter()
            .chain(&self.unsupported)
            .all(|p| sane_point(p.pos) && p.normal.is_finite() && p.depth_mm.is_none_or(r))
            && self.tips.iter().all(|t| {
                sane_point(t.contact)
                    && sane_point(t.base)
                    && t.normal.is_finite()
                    && r(t.radius_mm)
                    && r(t.pillar_radius_mm)
                    && r(t.depth_mm)
                    && r(t.cone_mm)
            })
            && self.pillars.iter().all(|p| {
                sane_point(p.base) && sane_point(p.top) && r(p.radius_mm) && r(p.foot_radius_mm)
            })
            && self
                .bridges
                .iter()
                .all(|b| sane_point(b.a) && sane_point(b.b) && r(b.radius_mm))
    }
}

impl SupportEdits {
    /// Drop edits with an unusable position and clamp per-point depths into range.
    pub fn sanitized(mut self) -> Self {
        let depth = |d: f32| fin(d, 0.0, 5.0, 0.2);
        self.added.retain(|m| sane_point(m.pos));
        for m in &mut self.added {
            m.depth_mm = m.depth_mm.map(depth);
            m.contact_radius_mm = m.contact_radius_mm.map(|r| fin(r, 0.01, 5.0, 0.15));
        }
        self.removed.retain(|p| sane_point(*p));
        self.overrides.retain(|(p, _)| sane_point(*p));
        self.depth_overrides.retain(|(p, _)| sane_point(*p));
        for (_, d) in &mut self.depth_overrides {
            *d = depth(*d);
        }
        self
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SupportError {
    #[error("model is empty")]
    EmptyModel,
}

/// The support-generation interface. The concrete generator lives in `oni-support`.
pub trait SupportGenerator {
    fn generate(
        &self,
        model: &PositionedModel,
        config: &SupportConfig,
    ) -> Result<SupportStructure, SupportError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defaults are Medium supports at Normal density; choosing a class or a density sets
    /// exactly what it says and leaves the rest alone, and hand-set sizes are no class.
    #[test]
    fn strength_and_density_are_read_back_from_the_settings() {
        let d = SupportConfig::default();
        assert_eq!(d.strength(), Some(SupportStrength::Medium));
        assert_eq!(d.density(), Some(SupportDensity::Normal));

        let light_dense = d
            .with_strength(SupportStrength::Light)
            .with_density(SupportDensity::Dense);
        assert_eq!(light_dense.strength(), Some(SupportStrength::Light));
        assert_eq!(light_dense.density(), Some(SupportDensity::Dense));
        assert_eq!(light_dense.pillar_radius_mm, 0.4);
        assert_eq!(
            light_dense.contact_depth_mm,
            SupportStrength::Light.depth_mm()
        );
        assert_eq!(light_dense.lift_mm, d.lift_mm, "nothing else changes");
        assert_eq!(light_dense.tip_length_mm, d.tip_length_mm);

        let custom = SupportConfig {
            pillar_radius_mm: 0.75,
            point_spacing_mm: 2.6,
            ..d
        };
        assert_eq!(custom.strength(), None);
        assert_eq!(custom.density(), None);
        assert_eq!(
            custom.clamped(),
            custom,
            "the app's choices survive clamping"
        );
        let heavy_sparse = d
            .with_strength(SupportStrength::Heavy)
            .with_density(SupportDensity::Sparse);
        assert_eq!(heavy_sparse.clamped(), heavy_sparse);
    }

    /// A preset's shape goes on and comes back off; where supports go is never touched.
    #[test]
    fn a_shape_moves_between_settings_and_leaves_placement_alone() {
        let d = SupportConfig::default();
        assert!(d
            .shape()
            .same(&SupportShape::builtin(SupportStrength::Medium)));
        let mine = SupportShape {
            tip_length_mm: 2.7,
            contact_radius_mm: 0.12,
            bracing: Bracing {
                enabled: false,
                ..Bracing::default()
            },
            ..SupportShape::builtin(SupportStrength::Light)
        };
        let placed = SupportConfig {
            point_spacing_mm: 2.0,
            lift_mm: 7.0,
            overhang_angle_deg: 50.0,
            ..d
        };
        let c = placed.with_shape(mine);
        assert!(c.shape().same(&mine));
        assert_eq!(c.point_spacing_mm, 2.0);
        assert_eq!(c.lift_mm, 7.0);
        assert_eq!(c.overhang_angle_deg, 50.0);
        assert!(!mine.same(&SupportShape::builtin(SupportStrength::Light)));
        assert_eq!(mine.clamped(), mine, "real values survive clamping");
        let wild = SupportShape {
            pillar_radius_mm: f32::NAN,
            ..mine
        };
        assert!(wild.clamped().pillar_radius_mm.is_finite());
    }

    /// Absurd numbers from a file are pulled back into range; values the app produces pass through.
    #[test]
    fn clamping_tames_hostile_values_and_keeps_real_ones() {
        let d = SupportConfig {
            raft: Some(Raft::default()),
            ..SupportConfig::default()
        };
        assert_eq!(d.clamped(), d, "defaults are untouched");
        let hostile = SupportConfig {
            point_spacing_mm: f32::NAN,
            lift_mm: 1e30,
            route_around_steps: u32::MAX,
            raft: Some(Raft {
                margin_mm: 1e30,
                cell_mm: 0.0,
                ..Raft::default()
            }),
            ..SupportConfig::default()
        }
        .clamped();
        assert_eq!(hostile.point_spacing_mm, d.point_spacing_mm);
        assert!(hostile.lift_mm <= 200.0);
        assert!(hostile.route_around_steps <= 64);
        let raft = hostile.raft.unwrap();
        assert!(raft.margin_mm <= 50.0 && raft.cell_mm >= 0.5);

        let mut s = SupportStructure::default();
        assert!(s.is_sane());
        s.pillars.push(Pillar {
            base: Vec3::new(1e30, 0.0, 0.0),
            top: Vec3::ZERO,
            radius_mm: 0.5,
            foot_radius_mm: 1.0,
            on_plate: true,
        });
        assert!(!s.is_sane());
    }

    #[test]
    fn legacy_raft_json_loads_with_bevel_off() {
        // A raft saved before the beveled rim existed carries only the original seven fields.
        // It must still deserialize, with both bevel fields at 0.0 — the legacy square-edge
        // geometry — so old projects realize exactly as they were saved.
        let legacy = r#"{
            "style": "Solid",
            "footprint": "Hull",
            "thickness_mm": 1.5,
            "margin_mm": 2.0,
            "cell_mm": 3.0,
            "wall_mm": 0.8,
            "lip_height_mm": 1.5
        }"#;
        let raft: Raft = serde_json::from_str(legacy).expect("legacy raft must load");
        assert_eq!(
            raft.edge_height_mm, 0.0,
            "missing field defaults to bevel-off"
        );
        assert_eq!(raft.bevel_width_mm, 0.0);
        // New rafts get the bevel by default.
        let d = Raft::default();
        assert!(d.edge_height_mm > 0.0 && d.bevel_width_mm > 0.0);
    }
}
