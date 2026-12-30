// SPDX-License-Identifier: AGPL-3.0-or-later
//! The slice driver: computes the layer count, slices the layers (optionally on every core), and
//! hands what is left of each to a [`LayerSink`], in order, so total memory stays bounded.
//!
//! A sliced layer is a picture of the whole panel, tens of megabytes. Whoever sliced it also
//! *prepares* it: everything that has to look at the picture happens there and then, on that core,
//! and only the small result is kept. So there is never more than one picture per core.

use crate::slicer::{SliceError, SliceParams, SlicedLayer, Slicer};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
#[cfg(feature = "parallel")]
use std::sync::{atomic::AtomicU32, Condvar, Mutex, PoisonError};
use std::time::Instant;

/// A streaming consumer of prepared layers (typically a format encoder writing to disk/stream).
///
/// `begin` is called once with the total layer count, then `push` is called for every layer in
/// order (0, 1, 2, ...), then `finish` once. Implementors must never need to hold all layers at
/// once. All of it happens on the thread that called [`SliceDriver::run`], one layer at a time, so
/// work that could be done while preparing a layer does not belong in `push`.
pub trait LayerSink<T> {
    fn begin(&mut self, total_layers: u32) -> Result<(), SliceError>;
    fn push(&mut self, layer: T) -> Result<(), SliceError>;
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
/// `compute_ns` is summed over the threads that slice, so it can be more than the total; the total
/// is what the user waits for. `build_ns`/`total_ns` are filled by the orchestration layer;
/// `tri_scan_ns`/`raster_ns` are summed across threads too (use as a ratio). All zero until set by
/// their owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SliceSummary {
    pub layer_count: u32,
    pub triangles: u64,
    pub total_ns: u64,
    pub build_ns: u64,
    /// Slicing and preparing the layers, summed over the threads that do it.
    pub compute_ns: u64,
    /// Taking the prepared layers in order and writing them, wall-clock.
    pub write_ns: u64,
    pub tri_scan_ns: u64,
    pub raster_ns: u64,
}

impl SliceSummary {
    /// Multi-line breakdown for a terminal.
    pub fn report(&self) -> String {
        let (scan, raster) = (self.tri_scan_ns, self.raster_ns);
        let denom = (scan + raster).max(1);
        format!(
            "Sliced {} layers ({} triangles) in {:.2}s\n  build     {:.2}s\n  compute   {:.2}s over all threads  (scan:raster \u{2248} {}:{})\n  write     {:.2}s",
            self.layer_count,
            human_count(self.triangles),
            secs(self.total_ns),
            secs(self.build_ns),
            secs(self.compute_ns),
            (scan * 100 / denom),
            (raster * 100 / denom),
            secs(self.write_ns),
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
    /// See the check in [`Self::run`].
    const MAX_LAYERS: u32 = 1_000_000;

    /// Run the full slice. `prepare` turns a layer into what `sink` needs of it; it is called on any
    /// thread and in any order, so it can only depend on the layer. `progress(done, total)` is
    /// called after each layer.
    pub fn run<T: Send>(
        slicer: &dyn Slicer,
        params: &SliceParams,
        prepare: &(dyn Fn(SlicedLayer) -> Result<T, SliceError> + Sync),
        sink: &mut dyn LayerSink<T>,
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
        let compute_ns = AtomicU64::new(0);
        let mut write_ns = 0u64;
        let make = |i: u32| {
            let t = Instant::now();
            let made = slicer.slice_layer(i, params).and_then(prepare);
            compute_ns.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
            made
        };
        in_order(count, &make, |i, layer| {
            if cancel.is_cancelled() {
                return Err(SliceError::Cancelled);
            }
            let t = Instant::now();
            sink.push(layer)?;
            write_ns += t.elapsed().as_nanos() as u64;
            progress(i + 1, count);
            Ok(())
        })?;
        sink.finish()?;
        Ok(SliceSummary {
            layer_count: count,
            compute_ns: compute_ns.into_inner(),
            write_ns,
            ..Default::default()
        })
    }
}

/// `make(i)` for every `i` below `count` on every core, and `take(i, made)` for each of them on this
/// thread, in order. The first error, in that order, ends it.
///
/// Threads of its own rather than rayon's: `take` needs the sink, which is not `Send`, and a batch
/// of layers is only as quick as its slowest one, while here every core goes on with the next.
#[cfg(feature = "parallel")]
fn in_order<T: Send>(
    count: u32,
    make: &(dyn Fn(u32) -> Result<T, SliceError> + Sync),
    mut take: impl FnMut(u32, T) -> Result<(), SliceError>,
) -> Result<(), SliceError> {
    use std::collections::BTreeMap;
    use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

    let threads = (rayon::current_num_threads() as u32).min(count);
    let queue = Queue::new(threads * AHEAD_PER_THREAD);
    let next = AtomicU32::new(0);
    std::thread::scope(|s| {
        let (send, made) = std::sync::mpsc::channel();
        for _ in 0..threads {
            let (send, next, queue) = (send.clone(), &next, &queue);
            s.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= count || !queue.wait_for(i) {
                    break;
                }
                // A panic is passed on like any result. Left alone, its layer would never come and
                // everyone would wait for it.
                let layer = catch_unwind(AssertUnwindSafe(|| make(i)));
                if send.send((i, layer)).is_err() {
                    break;
                }
            });
        }
        drop(send);
        // However this ends, nobody is left waiting for their turn.
        let _end = EndQueue(&queue);
        let mut early = BTreeMap::new();
        for i in 0..count {
            let layer = loop {
                if let Some(layer) = early.remove(&i) {
                    break layer;
                }
                let (n, layer) = made
                    .recv()
                    .map_err(|_| SliceError::Sink("a slicing thread stopped".into()))?;
                early.insert(n, layer);
            };
            take(i, layer.unwrap_or_else(|panic| resume_unwind(panic))?)?;
            queue.done(i + 1);
        }
        Ok(())
    })
}

/// Without threads (the wasm build), one after the other.
#[cfg(not(feature = "parallel"))]
fn in_order<T: Send>(
    count: u32,
    make: &(dyn Fn(u32) -> Result<T, SliceError> + Sync),
    mut take: impl FnMut(u32, T) -> Result<(), SliceError>,
) -> Result<(), SliceError> {
    (0..count).try_for_each(|i| take(i, make(i)?))
}

/// How many layers, per thread, may be ahead of the one being written: enough that a slow layer does
/// not hold up the others, and a limit on what is kept when writing is what takes long.
#[cfg(feature = "parallel")]
const AHEAD_PER_THREAD: u32 = 4;

/// Keeps the threads from running too far ahead of the layer being written.
#[cfg(feature = "parallel")]
struct Queue {
    ahead: u32,
    /// Layers written so far; `None` once it is over.
    written: Mutex<Option<u32>>,
    moved: Condvar,
}

#[cfg(feature = "parallel")]
impl Queue {
    fn new(ahead: u32) -> Self {
        Self {
            ahead,
            written: Mutex::new(Some(0)),
            moved: Condvar::new(),
        }
    }

    /// Wait until layer `i` is close enough. False when it is over.
    fn wait_for(&self, i: u32) -> bool {
        let too_far = |written: &mut Option<u32>| written.is_some_and(|w| i >= w + self.ahead);
        let written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        self.moved
            .wait_while(written, too_far)
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn done(&self, written: u32) {
        self.set(Some(written));
    }

    fn set(&self, to: Option<u32>) {
        *self.written.lock().unwrap_or_else(PoisonError::into_inner) = to;
        self.moved.notify_all();
    }
}

#[cfg(feature = "parallel")]
struct EndQueue<'a>(&'a Queue);

#[cfg(feature = "parallel")]
impl Drop for EndQueue<'_> {
    fn drop(&mut self) {
        self.0.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::CpuSlicer;
    use glam::{Vec2, Vec3};
    use oni_geo::{Mesh, PositionedModel, Triangle};
    use oni_types::{AntiAlias, Mirror, Resolution};
    use std::sync::atomic::AtomicU32;

    struct CountingSink {
        begun: u32,
        pushed: u32,
        last_index: i64,
        finished: bool,
    }

    impl LayerSink<SlicedLayer> for CountingSink {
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
        let summary = SliceDriver::run(
            &slicer,
            &params,
            &Ok,
            &mut sink,
            &CancelToken::new(),
            &|_, _| {},
        )
        .unwrap();
        assert_eq!(summary.layer_count, 300);
        assert_eq!(sink.pushed, 300);
        assert!(sink.finished);
    }

    /// Slices blank layers, the early ones slowest, so they are ready in anything but their order.
    struct Uneven {
        layers: u32,
        started: AtomicU32,
    }

    impl Slicer for Uneven {
        fn z_extent_mm(&self) -> (f32, f32) {
            (0.0, self.layers as f32 * 0.1)
        }
        fn slice_layer(&self, i: u32, p: &SliceParams) -> Result<SlicedLayer, SliceError> {
            self.started.fetch_max(i, Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_micros(u64::from(7 - i % 8) * 200));
            Ok(SlicedLayer {
                index: i,
                z_um: (i + 1) * 100,
                bitmap: crate::bitmap::LayerBitmap::new(p.resolution.x, p.resolution.y),
            })
        }
    }

    fn uneven(layers: u32) -> (Uneven, SliceParams) {
        let params = SliceParams {
            resolution: Resolution::new(2, 2),
            pixel_size_um: (100.0, 100.0),
            layer_height_um: 100,
            plate_origin_mm: Vec2::ZERO,
            mirror: Mirror::None,
            antialias: AntiAlias::None,
            xy_compensation_mm: [0.0, 0.0],
        };
        let started = AtomicU32::new(0);
        (Uneven { layers, started }, params)
    }

    fn counting() -> CountingSink {
        CountingSink {
            begun: 0,
            pushed: 0,
            last_index: -1,
            finished: false,
        }
    }

    /// Whatever order the threads finish in, the sink gets every layer in its own, and nobody runs
    /// far ahead of what is written.
    #[test]
    fn uneven_layers_arrive_in_order_and_close_together() {
        let (slicer, params) = uneven(200);
        let mut sink = counting();
        let far = AtomicU32::new(0);
        let progress = |done: u32, _| {
            let ahead = slicer.started.load(Ordering::Relaxed).saturating_sub(done);
            far.fetch_max(ahead, Ordering::Relaxed);
        };
        let cancel = CancelToken::new();
        SliceDriver::run(&slicer, &params, &Ok, &mut sink, &cancel, &progress).unwrap();
        assert_eq!((sink.pushed, sink.finished), (200, true));
        #[cfg(feature = "parallel")]
        assert!(far.into_inner() <= rayon::current_num_threads() as u32 * AHEAD_PER_THREAD);
    }

    /// An error, a cancel and a panic halfway all end the run. None of them hangs or reaches
    /// `finish`, which would make a file that stops early look complete.
    #[test]
    fn stopping_halfway_never_hangs_or_finishes() {
        let (slicer, params) = uneven(200);
        let run = |prepare: &(dyn Fn(SlicedLayer) -> Result<SlicedLayer, SliceError> + Sync),
                   cancel: &CancelToken,
                   progress: &(dyn Fn(u32, u32) + Sync)| {
            let mut sink = counting();
            let r = SliceDriver::run(&slicer, &params, prepare, &mut sink, cancel, progress);
            assert!(!sink.finished);
            (r, sink.pushed)
        };
        // The error of the first layer that has one, however soon a later one is found.
        let bad = |l: SlicedLayer| match l.index {
            i if i >= 50 => Err(SliceError::Sink(format!("layer {i}"))),
            _ => Ok(l),
        };
        let (r, pushed) = run(&bad, &CancelToken::new(), &|_, _| {});
        assert!(matches!(r, Err(SliceError::Sink(e)) if e == "layer 50"));
        assert_eq!(pushed, 50);

        let cancel = CancelToken::new();
        let stop = cancel.clone();
        let (r, pushed) = run(&Ok, &cancel, &move |done, _| {
            if done == 20 {
                stop.cancel();
            }
        });
        assert!(matches!(r, Err(SliceError::Cancelled)));
        assert_eq!(pushed, 20);

        let panics = |l: SlicedLayer| {
            assert!(l.index != 30, "a broken layer");
            Ok(l)
        };
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(&panics, &CancelToken::new(), &|_, _| {})
        }));
        assert!(caught.is_err(), "the caller hears about it");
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
        let summary =
            SliceDriver::run(&slicer, &params, &Ok, &mut sink, &cancel, &|_, _| {}).unwrap();
        assert_eq!(summary.layer_count, 20);
        assert_eq!(sink.begun, 20);
        assert_eq!(sink.pushed, 20);
        assert!(sink.finished);
    }
}
