// SPDX-License-Identifier: AGPL-3.0-or-later
//! The orchestration façade: a slice job that wires geometry → slicing → encoding.
//!
//! This is the single entry point every shell (CLI, GUI, and later the remote server / wasm
//! worker) calls. It is deliberately transport-agnostic and `wasm32`-clean.

use glam::Vec2;
use oni_formats::{writer_for, FormatError, FormatWriter, PrintArtifactMeta};
use oni_geo::PositionedModel;
use oni_profiles::{PrintSettings, PrinterProfile};
use oni_slice::{
    IslandParams, IslandScan, IslandScanner, LayerSink, MultiSlicer, SliceDriver, SliceError,
    SliceParams, SlicedLayer,
};
use oni_types::FormatId;
use std::io::Write;

// Re-export the bits shells need so they can depend on `oni-core` alone.
pub use oni_slice::{CancelToken, PrintIsland, SliceSummary};

/// Everything a finished slice reports back.
///
/// `summary` is the timing/geometry tally; `islands` is the **print-resolution** island scan taken
/// while the layers streamed past (see `oni_slice::island_scan`). The scan rides along with the
/// export rather than running separately because the layers only exist once, at full resolution,
/// right here — re-rasterizing them for a second opinion would double the most expensive part of
/// the job to learn the same thing.
#[derive(Debug, Clone, Default)]
pub struct SliceOutcome {
    pub summary: SliceSummary,
    pub islands: IslandScan,
}

/// Everything needed to slice a prepared model to a chosen format.
#[derive(Debug, Clone)]
pub struct JobConfig {
    pub printer: PrinterProfile,
    pub settings: PrintSettings,
    pub format: FormatId,
    /// Resin density (g/ml) and price per litre, used only to turn the geometric volume into the
    /// weight and cost the output file advertises. **`0` = unknown**, and the corresponding header
    /// field is then written as 0 rather than guessed — the same convention the app uses to hide its
    /// cost line. The volume itself needs neither, so it's always written.
    pub density_g_ml: f32,
    pub price_per_liter: f32,
}

impl JobConfig {
    /// Use the printer's default output format, with no resin density/price (so the file reports
    /// volume but leaves weight and cost unknown).
    pub fn new(printer: PrinterProfile, settings: PrintSettings) -> Self {
        let format = printer.default_format;
        Self {
            printer,
            settings,
            format,
            density_g_ml: 0.0,
            price_per_liter: 0.0,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Geo(#[from] oni_geo::GeoError),
    #[error(transparent)]
    Slice(#[from] SliceError),
    #[error(transparent)]
    Format(#[from] FormatError),
    #[error("i/o error: {0}")]
    Io(String),
}

/// Center the model on the plate and drop it onto the build surface (z = 0).
pub fn prepare_model(model: &mut PositionedModel, printer: &PrinterProfile) {
    let (bx, by, _bz) = printer.build_size();
    model.center_on_plate(bx, by);
    model.drop_to_plate();
}

/// Translate a printer + print settings into slicer parameters.
pub fn build_params(printer: &PrinterProfile, settings: &PrintSettings) -> SliceParams {
    SliceParams {
        resolution: printer.resolution,
        pixel_size_um: printer.pixel_size(),
        layer_height_um: settings.layer_height_um,
        plate_origin_mm: Vec2::ZERO,
        mirror: printer.mirror,
        antialias: settings.anti_alias,
        xy_compensation_mm: settings.xy_compensation_mm,
    }
}

/// Slice `model` and stream the encoded result to `out`. Memory stays bounded regardless of the
/// layer count. `progress(done, total)` is invoked as chunks complete.
pub fn slice_to_writer(
    models: &[PositionedModel],
    cfg: &JobConfig,
    out: &mut dyn Write,
    cancel: &CancelToken,
    progress: &(dyn Fn(u32, u32) + Sync),
) -> Result<SliceOutcome, CoreError> {
    let t_total = std::time::Instant::now();
    let params = build_params(&cfg.printer, &cfg.settings);
    let t_build = std::time::Instant::now();
    let slicer = MultiSlicer::new(models);
    let build_ns = t_build.elapsed().as_nanos() as u64;
    let triangles = slicer.triangle_count() as u64;
    let writer = writer_for(cfg.format)?;

    // Resin usage from the geometry itself (`PositionedModel::cured_volume_mm3` — the same function
    // the app's estimate reads, so the figure on screen and the one in the file are one calculation).
    // Kept in **mm³**, the unit these header fields actually use (Elegoo's own file pairs a volume
    // of 11708.4 with 12.88 g, which only reconciles at 1.1 g/ml if it's mm³). Weight and cost
    // convert to millilitres at the point of use.
    let volume_mm3 = models.iter().map(|m| m.cured_volume_mm3()).sum::<f32>();
    let volume_ml = volume_mm3 / 1000.0;
    let meta = PrintArtifactMeta {
        printer: cfg.printer.clone(),
        settings: cfg.settings,
        resolution: cfg.printer.resolution,
        pixel_size_um: cfg.printer.pixel_size(),
        layer_height_um: cfg.settings.layer_height_um,
        layer_count: 0, // filled in by the sink once the driver knows it
        volume_mm3,
        weight_g: volume_ml * cfg.density_g_ml,
        cost: volume_ml / 1000.0 * cfg.price_per_liter,
        previews: Vec::new(),
    };

    let mut sink = FormatSink {
        writer,
        out,
        meta,
        islands: IslandScanner::new(&params, IslandParams::default()),
    };
    let mut summary = SliceDriver::run(&slicer, &params, &mut sink, cancel, progress)?;
    let (tri_scan_ns, raster_ns) = slicer.timings().snapshot();
    summary.triangles = triangles;
    summary.build_ns = build_ns;
    summary.tri_scan_ns = tri_scan_ns;
    summary.raster_ns = raster_ns;
    summary.total_ns = t_total.elapsed().as_nanos() as u64;
    Ok(SliceOutcome {
        summary,
        islands: sink.islands.finish(),
    })
}

/// Convenience: slice straight to a file path (native targets only).
#[cfg(not(target_arch = "wasm32"))]
pub fn slice_to_path<P: AsRef<std::path::Path>>(
    models: &[PositionedModel],
    cfg: &JobConfig,
    path: P,
    cancel: &CancelToken,
    progress: &(dyn Fn(u32, u32) + Sync),
) -> Result<SliceOutcome, CoreError> {
    let file = std::fs::File::create(path).map_err(|e| CoreError::Io(e.to_string()))?;
    let mut buf = std::io::BufWriter::new(file);
    let outcome = slice_to_writer(models, cfg, &mut buf, cancel, progress)?;
    buf.flush().map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(outcome)
}

/// Bridges the slice driver's [`LayerSink`] to a streaming [`FormatWriter`].
struct FormatSink<'a> {
    writer: Box<dyn FormatWriter>,
    out: &'a mut dyn Write,
    meta: PrintArtifactMeta,
    /// Watches the same layers on their way to the encoder — the one place they exist at print
    /// resolution.
    islands: IslandScanner,
}

impl LayerSink for FormatSink<'_> {
    fn begin(&mut self, total_layers: u32) -> Result<(), SliceError> {
        self.meta.layer_count = total_layers;
        self.writer
            .begin(&self.meta, &mut *self.out)
            .map_err(to_sink_err)
    }
    fn push(&mut self, layer: SlicedLayer) -> Result<(), SliceError> {
        self.islands.push(&layer);
        self.writer
            .write_layer(&layer, &mut *self.out)
            .map_err(to_sink_err)
    }
    fn finish(&mut self) -> Result<(), SliceError> {
        self.writer.finish(&mut *self.out).map_err(to_sink_err)
    }
}

fn to_sink_err(e: FormatError) -> SliceError {
    SliceError::Sink(e.to_string())
}

/// A reasonable default print setting when no resin/print profile is selected.
pub fn default_settings() -> PrintSettings {
    use oni_profiles::{ExposureSettings, LiftSettings};
    PrintSettings {
        layer_height_um: 50,
        bottom_layers: 5,
        anti_alias: oni_types::AntiAlias::None,
        // Off by default — compensation is only correct once measured against a real print.
        xy_compensation_mm: [0.0, 0.0],
        exposure: ExposureSettings {
            normal_s: 2.5,
            bottom_s: 30.0,
            transition_layers: 3,
            light_off_delay_s: 0.5,
        },
        lift: LiftSettings {
            lift_height_mm: 6.0,
            lift_speed_mm_min: 65.0,
            retract_speed_mm_min: 150.0,
            rest_before_lift_s: 0.0,
            rest_after_lift_s: 0.5,
        },
    }
}
