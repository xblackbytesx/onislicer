// SPDX-License-Identifier: AGPL-3.0-or-later
//! The OniSlicer slicing engine.
//!
//! - [`LayerBitmap`] — the always-8bpp per-layer image (1bpp is just the 0/255 case).
//! - [`Slicer`] — the backend trait. [`CpuSlicer`] is the v1 reference (active-edge-table
//!   scanline fill with analytic X + supersampled Y anti-aliasing). A GPU backend will slot
//!   in behind the same trait later.
//! - [`SliceDriver`] — owns per-layer parallelism, progress and cancellation, and streams
//!   layers to a [`LayerSink`] so memory stays bounded regardless of layer count.

pub mod bitmap;
pub mod collide;
pub mod cpu;
pub mod driver;
mod grip;
pub mod island_scan;
pub mod multi;
pub mod rle;
pub mod slicer;
pub mod timings;
pub mod trap;

pub use bitmap::LayerBitmap;
pub use collide::{find_collision, Body, Collision};
pub use cpu::CpuSlicer;
pub use driver::{CancelToken, LayerSink, SliceDriver, SliceSummary};
pub use grip::Base;
pub use island_scan::{IslandParams, IslandScan, IslandScanner, LayerRuns, PrintIsland};
pub use multi::MultiSlicer;
pub use rle::{runs, Run, Runs};
pub use slicer::{whole_um_cell, SliceError, SliceParams, SlicedLayer, Slicer};
pub use timings::SliceTimings;
pub use trap::{
    detect_preflight, detect_preflight_unless, dilate3x3, Island, PreflightReport, ResinTrap,
    SuctionCup, TrapParams, VoxelBlob,
};
