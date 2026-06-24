// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lightweight slice timing accumulators (a measurement aid, not part of the output).
//!
//! Shared by all of a [`MultiSlicer`](crate::MultiSlicer)'s sub-slicers so the totals are per slice
//! run. Because layers are sliced in parallel, these are **CPU-time summed across worker threads** —
//! use them as a ratio (triangle-scan vs rasterize), not as wall-clock.

use std::sync::atomic::{AtomicU64, Ordering};

/// Per-phase nanosecond counters accumulated during a slice.
#[derive(Debug, Default)]
pub struct SliceTimings {
    /// Time building cross-section edges (the per-layer triangle scan + edge sort).
    pub tri_scan_ns: AtomicU64,
    /// Time rasterizing the scanline fill into the layer bitmap.
    pub raster_ns: AtomicU64,
}

impl SliceTimings {
    #[inline]
    pub fn add_tri_scan(&self, ns: u64) {
        self.tri_scan_ns.fetch_add(ns, Ordering::Relaxed);
    }
    #[inline]
    pub fn add_raster(&self, ns: u64) {
        self.raster_ns.fetch_add(ns, Ordering::Relaxed);
    }
    /// `(tri_scan_ns, raster_ns)` snapshot.
    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.tri_scan_ns.load(Ordering::Relaxed),
            self.raster_ns.load(Ordering::Relaxed),
        )
    }
}
