// SPDX-License-Identifier: AGPL-3.0-or-later
//! Support-generation **seam**. Reserved for Phase 6 — there are deliberately **no**
//! implementors of [`SupportGenerator`] in v1.
//!
//! The design contract: support generation is a transform `PositionedModel -> PositionedModel`
//! that fills in `supports = Some(..)`, inserted between layout and slicing. The slicer treats
//! `supports.geometry` as just more triangles to slice. Pre-supported imported meshes already
//! "work" today because they're plain geometry.

use crate::mesh::Mesh;
use crate::model::PositionedModel;
use glam::Vec3;

/// A single contact point where a support touches the model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SupportTip {
    pub contact: Vec3,
    pub radius_mm: f32,
}

/// A vertical (or near-vertical) support column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pillar {
    pub base: Vec3,
    pub top: Vec3,
    pub radius_mm: f32,
}

/// A base raft beneath the model/supports.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Raft {
    pub thickness_mm: f32,
    pub margin_mm: f32,
}

/// The realized support structure attached to a [`PositionedModel`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SupportStructure {
    pub tips: Vec<SupportTip>,
    pub pillars: Vec<Pillar>,
    pub raft: Option<Raft>,
    /// Realized mesh for the supports (lazily generated); sliced together with the model.
    pub geometry: Option<Mesh>,
}

/// Tunables for a future support generator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SupportConfig {
    /// Overhang angle (degrees from vertical) below which supports are needed.
    pub overhang_angle_deg: f32,
    pub tip_radius_mm: f32,
    pub pillar_radius_mm: f32,
    pub density: f32,
    pub raft: Option<Raft>,
}

impl Default for SupportConfig {
    fn default() -> Self {
        Self {
            overhang_angle_deg: 45.0,
            tip_radius_mm: 0.25,
            pillar_radius_mm: 0.8,
            density: 1.0,
            raft: Some(Raft {
                thickness_mm: 1.5,
                margin_mm: 2.0,
            }),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SupportError {
    #[error("support generation is not implemented yet")]
    NotImplemented,
}

/// The reserved support-generation interface. v1 ships no implementors.
pub trait SupportGenerator {
    fn generate(
        &self,
        model: &PositionedModel,
        config: &SupportConfig,
    ) -> Result<SupportStructure, SupportError>;
}
