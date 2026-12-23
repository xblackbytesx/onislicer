// SPDX-License-Identifier: AGPL-3.0-or-later
//! The slice driver: computes the layer count, runs layers (optionally in parallel), and
//! streams each finished layer to a [`LayerSink`] so total memory stays bounded.

use crate::slicer::{SliceError, SliceParams, SlicedLayer, Slicer};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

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
/// `compute_ns`/`encode_ns` are wall-clock (summed over chunks). With the `parallel` feature the two
/// **overlap** (the next chunk is sliced while the current one encodes), so they can add up to more
/// than the total; the total is what the user waits for. `build_ns`/`total_ns` are filled by the
/// orchestration layer; `tri_scan_ns`/`raster_ns` are CPU-time summed across worker threads (use as
/// a ratio). All zero until set by their owner.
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
    /// Most layers sliced as one batch before they are handed to the sink.
    const MAX_CHUNK: u32 = 64;
    /// Memory allowed for finished-but-unencoded layers, across both batches in flight (the one
    /// being encoded and the one being sliced). A fixed layer count alone was `64 × layer size`,
    /// which is ~6 GB on a 16K panel; the budget keeps big panels bounded and small ones fast.
    const CHUNK_BUDGET_BYTES: u64 = 1 << 30;
    /// See the check in [`Self::run`].
    const MAX_LAYERS: u32 = 1_000_000;

    /// Layers per batch for these params: as many as the budget allows, but never fewer than there
    /// are worker threads (a smaller batch would leave cores idle) and never more than
    /// [`Self::MAX_CHUNK`].
    fn chunk_len(params: &SliceParams) -> u32 {
        let per_layer = params.resolution.pixel_count().max(1);
        let budget = (Self::CHUNK_BUDGET_BYTES / 2 / per_layer) as u32;
        budget.max(worker_threads()).clamp(1, Self::MAX_CHUNK)
    }

    /// Run the full slice. `progress(done, total)` is called after each chunk.
    pub fn run(
        slicer: &dyn Slicer,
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
        // A sanity bound, not a printer limit: a meter at 1 µm layers is a million. Anything past it
        // is an absurd placement or a non-finite extent (`inf as u32` saturates to u32::MAX), and
        // would otherwise grind through billions of empty layers.
        if count > Self::MAX_LAYERS {
            return Err(SliceError::InvalidParams(format!(
                "{count} layers is not a printable job (model top at {zmax} mm)"
            )));
        }

        sink.begin(count)?;
        let chunk = Self::chunk_len(params);
        let mut done = 0u32;
        let (mut compute_ns, mut encode_ns) = (0u64, 0u64);
        // Prime the pipeline with the first batch, then keep one batch encoding while the next one
        // slices: encoding is serial and is the larger phase, so overlapping the two hides most of
        // the slicing time. Layers still reach the sink strictly in order.
        let mut next_start = chunk.min(count);
        let mut pending = if count > 0 {
            let (layers, ns) = timed_slice(slicer, params, 0, next_start);
            compute_ns += ns;
            Some(layers?)
        } else {
            None
        };
        while let Some(layers) = pending.take() {
            if cancel.is_cancelled() {
                return Err(SliceError::Cancelled);
            }
            let range = (next_start < count).then(|| {
                let end = (next_start + chunk).min(count);
                (next_start, end)
            });
            let encode = |layers: Vec<SlicedLayer>| -> Result<(u32, u64), SliceError> {
                let t = Instant::now();
                let n = layers.len() as u32;
                for layer in layers {
                    sink.push(layer)?;
                }
                Ok((n, t.elapsed().as_nanos() as u64))
            };
            let compute = move || range.map(|(a, b)| timed_slice(slicer, params, a, b));
            let (encoded, sliced) = overlap(encode, layers, compute);
            let (n, ns) = encoded?;
            done += n;
            encode_ns += ns;
            progress(done, count);
            if let Some((layers, ns)) = sliced {
                compute_ns += ns;
                pending = Some(layers?);
                next_start = range.map_or(count, |(_, end)| end);
            }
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

/// Slice `[start, end)` and report how long it took (wall-clock ns).
fn timed_slice(
    slicer: &dyn Slicer,
    params: &SliceParams,
    start: u32,
    end: u32,
) -> (Result<Vec<SlicedLayer>, SliceError>, u64) {
    let t = Instant::now();
    let r = slice_range(slicer, params, start, end);
    (r, t.elapsed().as_nanos() as u64)
}

/// Run `encode(batch)` on this thread while `compute` runs on another, returning both results.
///
/// A scoped OS thread rather than `rayon::join`: the sink is not `Send` (it holds the format writer
/// and output stream), so encoding has to stay on the calling thread, and the slicing side fans out
/// over rayon's pool by itself. The scope joins before returning, so an early encode error still
/// waits for the in-flight batch rather than leaking a thread.
#[cfg(feature = "parallel")]
fn overlap<B, E, C>(
    encode: impl FnOnce(B) -> E,
    batch: B,
    compute: impl FnOnce() -> C + Send,
) -> (E, C)
where
    C: Send,
{
    std::thread::scope(|s| {
        let handle = s.spawn(compute);
        let encoded = encode(batch);
        let computed = handle
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (encoded, computed)
    })
}

/// Without threads (the wasm build), encode then compute, one after the other.
#[cfg(not(feature = "parallel"))]
fn overlap<B, E, C>(encode: impl FnOnce(B) -> E, batch: B, compute: impl FnOnce() -> C) -> (E, C) {
    let encoded = encode(batch);
    (encoded, compute())
}

/// Threads the slicing side can keep busy.
#[cfg(feature = "parallel")]
fn worker_threads() -> u32 {
    rayon::current_num_threads() as u32
}

#[cfg(not(feature = "parallel"))]
fn worker_threads() -> u32 {
    1
}

#[cfg(feature = "parallel")]
fn slice_range(
    slicer: &dyn Slicer,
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
    slicer: &dyn Slicer,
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

    /// More layers than one batch: the overlapped pipeline must still deliver every layer, in order,
    /// exactly once, and finish.
    #[test]
    fn streams_many_batches_in_order() {
        let model = PositionedModel::new(Mesh::new(vec![Triangle::new(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 30.0),
        )]));
        let slicer = CpuSlicer::new(&model);
        let params = SliceParams {
            resolution: Resolution::new(16, 16),
            pixel_size_um: (200.0, 200.0),
            layer_height_um: 100, // 30 mm / 0.1 mm = 300 layers, several batches of <= 64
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
        let summary =
            SliceDriver::run(&slicer, &params, &mut sink, &CancelToken::new(), &|_, _| {}).unwrap();
        assert_eq!(summary.layer_count, 300);
        assert_eq!(sink.pushed, 300);
        assert!(sink.finished);
    }

    #[test]
    fn chunks_are_bounded_by_memory_not_just_count() {
        let mut p = SliceParams {
            resolution: Resolution::new(15120, 6230), // a 16K panel, ~94 MB per layer
            pixel_size_um: (19.0, 24.0),
            layer_height_um: 50,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
        };
        let big = SliceDriver::chunk_len(&p);
        assert!(
            big < SliceDriver::MAX_CHUNK,
            "16K batches must be smaller, got {big}"
        );
        p.resolution = Resolution::new(64, 64);
        assert_eq!(SliceDriver::chunk_len(&p), SliceDriver::MAX_CHUNK);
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
