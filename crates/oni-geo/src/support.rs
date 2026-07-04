// SPDX-License-Identifier: AGPL-3.0-or-later
//! Support-generation **seam**. The generator that fills these in lives in `oni-support`
//! (it needs the slicer for island detection); this crate only owns the data contract.
//!
//! The design contract: support generation is a transform `PositionedModel -> PositionedModel`
//! that fills in `supports = Some(..)`, inserted between layout and slicing. The slicer treats
//! `supports.geometry` (already in world space) as just more triangles to slice, so pre-supported
//! imported meshes also "work" with no special handling.

use crate::mesh::Mesh;
use crate::model::PositionedModel;
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Why a point needs support — drives preview colour and density/bracing logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SupportPointKind {
    /// Sits on a downward-facing (overhang) surface of the mesh.
    Overhang,
    /// A floating island found by slicing: nothing supports it in the layer below.
    Island,
    /// A local low point / tip that must be anchored.
    Minimum,
}

impl SupportPointKind {
    /// Mandatory points are each the **sole anchor** of a feature that would otherwise print
    /// detached (an island's first layer, a local minimum) — they may never be merged or thinned
    /// away. Overhang grid points are discretionary coverage that can be.
    pub fn is_mandatory(self) -> bool {
        matches!(self, SupportPointKind::Island | SupportPointKind::Minimum)
    }
}

/// A contact point where the model needs support, in world (plate) coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SupportPoint {
    pub pos: Vec3,
    pub kind: SupportPointKind,
}

/// A single contact tip touching the model — feathered: a small contact that widens into the body.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SupportTip {
    pub contact: Vec3,
    /// Bottom of the tip cone (and the top of the pillar, if any). Routing clamps this so the tip
    /// never extends below the support's landing surface — the anti-pierce guarantee.
    pub base: Vec3,
    pub radius_mm: f32,
}

/// A vertical (or near-vertical) support column from `top` (just under the tip) down to `base`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pillar {
    pub base: Vec3,
    pub top: Vec3,
    pub radius_mm: f32,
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
    /// How far the footprint extends past the support-base hull/box (mm).
    pub margin_mm: f32,
    /// Grid spacing / Voronoi seed spacing (mm).
    pub cell_mm: f32,
    /// Wall thickness of grid/voronoi bars and the lip rim (mm).
    pub wall_mm: f32,
    /// Extra height of the raised rim for [`RaftStyle::Lip`] (mm, above `thickness_mm`).
    pub lip_height_mm: f32,
}

impl Default for Raft {
    fn default() -> Self {
        Self {
            style: RaftStyle::Solid,
            footprint: RaftFootprint::Hull,
            thickness_mm: 1.5,
            margin_mm: 2.0,
            cell_mm: 3.0,
            wall_mm: 0.8,
            lip_height_mm: 1.5,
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
    /// Realized world-space mesh for the supports; sliced together with the model. Skipped on
    /// (de)serialization — it's a derived cache, rebuilt from the resolved primitives via
    /// `oni_support::realize` so projects store the editable support set, not a baked mesh.
    #[serde(skip)]
    pub geometry: Option<Mesh>,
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
        Self {
            enabled: true,
            max_unbraced_height_mm: 15.0,
            max_span_mm: 8.0,
            radius_mm: 0.5,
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
    /// How far the tip penetrates into the model surface (mm).
    pub contact_depth_mm: f32,
    /// Length of the tapered cone from the contact up to the pillar body (mm).
    pub tip_length_mm: f32,
    /// Pillar body radius (mm).
    pub pillar_radius_mm: f32,
    /// Foot radius where a pillar meets the plate (≥ `pillar_radius_mm`) (mm).
    pub base_radius_mm: f32,
    /// Allow pillars to land on lower model surfaces instead of always routing to the plate.
    pub allow_on_model: bool,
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
            contact_depth_mm: 0.3,
            tip_length_mm: 2.5,
            pillar_radius_mm: 0.6,
            base_radius_mm: 1.5,
            allow_on_model: true,
            lift_mm: 5.0,
            bracing: Bracing::default(),
            raft: None,
            hole_avoid_margin_mm: 0.6,
            route_around_steps: 4,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SupportError {
    #[error("support generation is not implemented yet")]
    NotImplemented,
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
