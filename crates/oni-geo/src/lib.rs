// SPDX-License-Identifier: AGPL-3.0-or-later
//! Geometry layer for OniSlicer: meshes, an STL loader, positioned models, the
//! plane-mesh intersection primitive used by the slicer, and the (reserved, v1-empty)
//! support-generation seam.
//!
//! Pure math + parsing, no I/O beyond an optional filesystem STL helper. `wasm32`-clean.

pub mod blocked;
pub mod bvh;
pub mod extent;
pub mod infill_cut;
pub mod mesh;
pub mod model;
pub mod orient;
pub mod primitive;
pub mod repair;
pub mod slice_plane;
pub mod stl;
pub mod support;
pub mod thickness;

pub use blocked::{BlockedArea, BlockedAreas};
pub use bvh::{ray_triangle, Bvh};
pub use extent::{top_z, ExtentIndex};
pub use glam::{Mat4, Quat, Vec2, Vec3};
pub use infill_cut::InfillField;
pub use mesh::{Aabb, Mesh, Triangle};
pub use model::{
    place_on_plate, placement_frame, placement_transform, seat_drop, seated, DrainHole, Infill,
    InfillPattern, PositionedModel,
};
pub use orient::{best_orientation, OrientQuality, OrientResult, ProtectedSide};
pub use primitive::Primitive;
pub use repair::{
    analyze, analyze_with_defects, repair, DefectEdges, MeshHealth, RepairReport, WindingFaults,
};
pub use slice_plane::{intersect_triangle_z, Segment2};
pub use stl::{load_stl_bytes, StlError};
pub use support::{
    Bracing, Bridge, ManualSupport, Pillar, Raft, RaftFootprint, RaftStyle, SupportConfig,
    SupportDensity, SupportEdits, SupportError, SupportGenerator, SupportPoint, SupportPointKind,
    SupportShape, SupportStrength, SupportStructure, SupportTip,
};

/// Errors produced by the geometry layer.
#[derive(Debug, thiserror::Error)]
pub enum GeoError {
    #[error("STL parse error: {0}")]
    Stl(#[from] StlError),
    #[error("i/o error: {0}")]
    Io(String),
    #[error("mesh is empty")]
    EmptyMesh,
}
