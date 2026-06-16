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

/// Result of a completed slice run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliceSummary {
    pub layer_count: u32,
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
        while start < count {
            if cancel.is_cancelled() {
                return Err(SliceError::Cancelled);
            }
            let end = (start + Self::CHUNK).min(count);
            let layers = slice_range(slicer, params, start, end)?;
            for layer in layers {
                sink.push(layer)?;
                done += 1;
            }
            progress(done, count);
            start = end;
        }
        sink.finish()?;
        Ok(SliceSummary { layer_count: count })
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
    (start..end).map(|i| slicer.slice_layer(i, params)).collect()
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
        };
        let mut sink = CountingSink {
            begun: 0,
            pushed: 0,
            last_index: -1,
            finished: false,
        };
        let cancel = CancelToken::new();
        let summary =
            SliceDriver::run(&slicer, &params, &mut sink, &cancel, &|_, _| {}).unwrap();
        assert_eq!(summary.layer_count, 20);
        assert_eq!(sink.begun, 20);
        assert_eq!(sink.pushed, 20);
        assert!(sink.finished);
    }
}
