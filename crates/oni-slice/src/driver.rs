// SPDX-License-Identifier: AGPL-3.0-or-later
//! The slice driver: computes the layer count, runs layers (optionally in parallel), and
//! streams each finished layer to a [`LayerSink`] so total memory stays bounded.

use crate::slicer::{SliceError, SliceParams, SlicedLayer, Slicer};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A streaming consumer of sliced layers (typically a format encoder writing to disk/stream).
///
/// `begin` is called once with the total layer count, then `push` is called for every layer in
/// order (index 0, 1, 2, ...), then `finish` once. Implementors must never need to hold all
/// layers at once.
pub trait LayerSink {
    fn begin(&mut self, total_layers: u32) -> Result<(), SliceError>;
    fn push(&mut self, layer: SlicedLayer) -> Result<(), SliceError>;
    fn finish(&mut self) -> Result<(), SliceError>;
}

/// Cheap, cloneable cancellation flag shared with a running slice job.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Result of a completed slice run, including a per-phase timing breakdown (a measurement aid).
///
/// `compute_ns`/`encode_ns` are wall-clock (summed over chunks); `build_ns`/`total_ns` are filled by
/// the orchestration layer; `tri_scan_ns`/`raster_ns` are CPU-time summed across worker threads (use
/// as a ratio). All zero until set by their owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SliceSummary {
    pub layer_count: u32,
    pub triangles: u64,
    pub total_ns: u64,
    pub build_ns: u64,
    /// Slicing the layers (triangle scan + rasterize), wall-clock.
    pub compute_ns: u64,
    /// Encoding/writing the layers to the format, wall-clock.
    pub encode_ns: u64,
    pub tri_scan_ns: u64,
    pub raster_ns: u64,
}

impl SliceSummary {
    /// One-line summary for a status bar.
    pub fn status_line(&self) -> String {
        format!(
            "{} layers ({} tris) in {:.1}s — compute {:.1}s · encode {:.1}s",
            self.layer_count,
            human_count(self.triangles),
            secs(self.total_ns),
            secs(self.compute_ns),
            secs(self.encode_ns),
        )
    }

    /// Multi-line breakdown for a terminal.
    pub fn report(&self) -> String {
        let (scan, raster) = (self.tri_scan_ns, self.raster_ns);
        let denom = (scan + raster).max(1);
        format!(
            "Sliced {} layers ({} triangles) in {:.2}s\n  build     {:.2}s\n  compute   {:.2}s  (scan:raster \u{2248} {}:{})\n  encode    {:.2}s",
            self.layer_count,
            human_count(self.triangles),
            secs(self.total_ns),
            secs(self.build_ns),
            secs(self.compute_ns),
            (scan * 100 / denom),
            (raster * 100 / denom),
            secs(self.encode_ns),
        )
    }
}

fn secs(ns: u64) -> f64 {
    ns as f64 / 1e9
}

fn human_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.0}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

/// Drives a [`Slicer`] over all layers.
pub struct SliceDriver;

impl SliceDriver {
    /// How many layers to compute before flushing them to the sink. Bounds peak memory to
    /// roughly `CHUNK * layer_size` even with parallelism enabled.
    const CHUNK: u32 = 64;

    /// Run the full slice. `progress(done, total)` is called after each chunk.
    pub fn run(
        slicer: &(dyn Slicer),
        params: &SliceParams,
        sink: &mut dyn LayerSink,
        cancel: &CancelToken,
        progress: &(dyn Fn(u32, u32) + Sync),
    ) -> Result<SliceSummary, SliceError> {
        let h = params.layer_height_mm();
        if h <= 0.0 {
            return Err(SliceError::InvalidParams("layer height must be > 0".into()));
        }
        let (_zmin, zmax) = slicer.z_extent_mm();
        let count = if zmax <= 0.0 {
            0
        } else {
            (zmax / h).ceil() as u32
        };

        sink.begin(count)?;
        let mut done = 0u32;
        let mut start = 0u32;
        let (mut compute_ns, mut encode_ns) = (0u64, 0u64);
        while start < count {
            if cancel.is_cancelled() {
                return Err(SliceError::Cancelled);
            }
            let end = (start + Self::CHUNK).min(count);
            let t_compute = std::time::Instant::now();
            let layers = slice_range(slicer, params, start, end)?;
            compute_ns += t_compute.elapsed().as_nanos() as u64;
            let t_encode = std::time::Instant::now();
            for layer in layers {
                sink.push(layer)?;
                done += 1;
            }
            encode_ns += t_encode.elapsed().as_nanos() as u64;
            progress(done, count);
            start = end;
        }
        sink.finish()?;
        Ok(SliceSummary {
            layer_count: count,
            compute_ns,
            encode_ns,
            ..Default::default()
        })
    }
}

#[cfg(feature = "parallel")]
fn slice_range(
    slicer: &(dyn Slicer),
    params: &SliceParams,
    start: u32,
    end: u32,
) -> Result<Vec<SlicedLayer>, SliceError> {
    use rayon::prelude::*;
    (start..end)
        .into_par_iter()
        .map(|i| slicer.slice_layer(i, params))
        .collect()
}

#[cfg(not(feature = "parallel"))]
fn slice_range(
    slicer: &(dyn Slicer),
    params: &SliceParams,
    start: u32,
    end: u32,
) -> Result<Vec<SlicedLayer>, SliceError> {
    (start..end)
        .map(|i| slicer.slice_layer(i, params))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::CpuSlicer;
    use glam::{Vec2, Vec3};
    use oni_geo::{Mesh, PositionedModel, Triangle};
    use oni_types::{AntiAlias, Mirror, Resolution};

    struct CountingSink {
        begun: u32,
        pushed: u32,
        last_index: i64,
        finished: bool,
    }

    impl LayerSink for CountingSink {
        fn begin(&mut self, total: u32) -> Result<(), SliceError> {
            self.begun = total;
            Ok(())
        }
        fn push(&mut self, layer: SlicedLayer) -> Result<(), SliceError> {
            // Layers must arrive strictly in order.
            assert_eq!(layer.index as i64, self.last_index + 1);
            self.last_index = layer.index as i64;
            self.pushed += 1;
            Ok(())
        }
        fn finish(&mut self) -> Result<(), SliceError> {
            self.finished = true;
            Ok(())
        }
    }

    fn tall_tri() -> Mesh {
        Mesh::new(vec![Triangle::new(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 2.0),
        )])
    }

    #[test]
    fn streams_layers_in_order() {
        let model = PositionedModel::new(tall_tri());
        let slicer = CpuSlicer::new(&model);
        let params = SliceParams {
            resolution: Resolution::new(40, 40),
            pixel_size_um: (100.0, 100.0),
            layer_height_um: 100, // 0.1mm -> 2mm tall = 20 layers
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
        };
        let mut sink = CountingSink {
            begun: 0,
            pushed: 0,
            last_index: -1,
            finished: false,
        };
        let cancel = CancelToken::new();
        let summary = SliceDriver::run(&slicer, &params, &mut sink, &cancel, &|_, _| {}).unwrap();
        assert_eq!(summary.layer_count, 20);
        assert_eq!(sink.begun, 20);
        assert_eq!(sink.pushed, 20);
        assert!(sink.finished);
    }
}
