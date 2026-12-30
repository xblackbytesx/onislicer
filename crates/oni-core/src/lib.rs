// SPDX-License-Identifier: AGPL-3.0-or-later
//! The orchestration façade: a slice job that wires geometry → slicing → encoding.
//!
//! This is the single entry point every shell (CLI, GUI, and later the remote server / wasm
//! worker) calls. It is deliberately transport-agnostic and `wasm32`-clean.

use glam::Vec2;
use oni_formats::{writer_for, EncodedLayer, FormatError, FormatWriter, PrintArtifactMeta};
use oni_geo::PositionedModel;
use oni_profiles::{PrintSettings, PrinterProfile};
use oni_slice::{
    IslandParams, IslandScan, IslandScanner, LayerRuns, LayerSink, MultiSlicer, SliceDriver,
    SliceError, SliceParams, SlicedLayer,
};
use oni_types::FormatId;
use std::io::Write;

pub mod compare;
pub mod inspect;
pub mod report;

// Re-export the bits shells need so they can depend on `oni-core` alone.
pub use oni_slice::{Base, CancelToken, PrintIsland, SliceSummary};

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
    /// Resin density (g/ml) and price per liter, used only to turn the geometric volume into the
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
    #[error("cannot slice with these settings: {0}")]
    InvalidProfile(String),
}

/// Center the model on the plate and drop it onto the build surface (z = 0).
pub fn prepare_model(model: &mut PositionedModel, printer: &PrinterProfile) {
    let (bx, by, _bz) = printer.build_size();
    model.center_on_plate(bx, by);
    model.drop_to_plate();
}

/// Slice parameters for `printer` + `settings`, after the printer has had its say
/// ([`PrinterProfile::effective_settings`]: no anti-aliasing on a panel that can't show gray).
pub fn build_params(printer: &PrinterProfile, settings: &PrintSettings) -> SliceParams {
    let settings = &printer.effective_settings(settings);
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
    // The last line of defence for every shell: the app's editor, a CLI flag and an imported file
    // all funnel through here, and a zero pixel pitch or a 10⁶-px panel must fail with a message
    // rather than as a division by zero or an allocation the size of the disk.
    cfg.printer
        .validate()
        .and_then(|()| cfg.settings.validate())
        .map_err(CoreError::InvalidProfile)?;
    // What this printer will actually run: the rasterizer, the file header and the time estimate
    // all read these, so a printer without gray levels gets black-and-white layers *and* a header
    // that says so.
    let settings = cfg.printer.effective_settings(&cfg.settings);
    let params = build_params(&cfg.printer, &settings);
    let t_build = std::time::Instant::now();
    let slicer = MultiSlicer::new(models);
    let build_ns = t_build.elapsed().as_nanos() as u64;
    let triangles = slicer.triangle_count() as u64;
    let writer = writer_for(cfg.format);

    // Resin usage from the geometry itself (`PositionedModel::cured_volume_mm3` — the same function
    // the app's estimate reads, so the figure on screen and the one in the file are one calculation).
    // Kept in **mm³**, the unit these header fields actually use (Elegoo's own file pairs a volume
    // of 11708.4 with 12.88 g, which only reconciles at 1.1 g/ml if it's mm³). Weight and cost
    // convert to milliliters at the point of use.
    let volume_mm3 = models.iter().map(|m| m.cured_volume_mm3()).sum::<f32>();
    let volume_ml = volume_mm3 / 1000.0;
    let meta = PrintArtifactMeta {
        printer: cfg.printer.clone(),
        settings,
        resolution: cfg.printer.resolution,
        pixel_size_um: cfg.printer.pixel_size(),
        layer_height_um: settings.layer_height_um,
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
        islands: IslandScanner::new(&params, IslandParams::default()).with_bases(),
    };
    // Both need every pixel of the layer, so both are done by the thread that sliced it.
    let encoder = sink.writer.encoder();
    let prepare = |layer: SlicedLayer| {
        Ok(ReadyLayer {
            runs: LayerRuns::of(&layer),
            encoded: EncodedLayer::new(&layer, encoder).map_err(to_sink_err)?,
        })
    };
    let mut summary = SliceDriver::run(&slicer, &params, &prepare, &mut sink, cancel, progress)?;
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

/// Slice straight to a file, **atomically**: the output is written to a temporary sibling and only
/// renamed over `path` once it is complete and flushed to disk.
///
/// Writing in place meant a cancelled, failed or crashed export left a truncated file under the
/// real name (and had already destroyed whatever good file was there). A half-written `.goo`
/// copied to a printer is a failed print at best; now `path` is either the previous file or the
/// finished new one, never something in between.
#[cfg(not(target_arch = "wasm32"))]
pub fn slice_to_path<P: AsRef<std::path::Path>>(
    models: &[PositionedModel],
    cfg: &JobConfig,
    path: P,
    cancel: &CancelToken,
    progress: &(dyn Fn(u32, u32) + Sync),
) -> Result<SliceOutcome, CoreError> {
    write_atomically(path.as_ref(), |out| {
        slice_to_writer(models, cfg, out, cancel, progress)
    })
}

/// Run `write` against a buffered temporary file next to `path`, then flush, sync and rename it
/// into place. On any error the temporary file is removed and `path` is left untouched.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_atomically<T>(
    path: &std::path::Path,
    write: impl FnOnce(&mut dyn Write) -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    let io = |e: std::io::Error| CoreError::Io(format!("{}: {e}", path.display()));
    let tmp = temp_sibling(path);
    let result = (|| {
        let file = std::fs::File::create(&tmp).map_err(io)?;
        let mut buf = std::io::BufWriter::new(file);
        let value = write(&mut buf)?;
        let file = buf.into_inner().map_err(|e| io(e.into_error()))?;
        file.sync_all().map_err(io)?;
        drop(file);
        std::fs::rename(&tmp, path).map_err(io)?;
        Ok(value)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// `dir/.name.partial`: same directory (so the final rename never crosses a filesystem), hidden,
/// and with an extension no slicer or printer will mistake for a print file.
#[cfg(not(target_arch = "wasm32"))]
fn temp_sibling(path: &std::path::Path) -> std::path::PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".into());
    path.with_file_name(format!(".{name}.partial"))
}

/// What is kept of a sliced layer: its bytes in the file, and what the island search needs.
struct ReadyLayer {
    encoded: EncodedLayer,
    runs: LayerRuns,
}

/// Bridges the slice driver's [`LayerSink`] to a streaming [`FormatWriter`].
struct FormatSink<'a> {
    writer: Box<dyn FormatWriter>,
    out: &'a mut dyn Write,
    meta: PrintArtifactMeta,
    /// Watches the same layers, the one time they exist at print resolution.
    islands: IslandScanner,
}

impl LayerSink<ReadyLayer> for FormatSink<'_> {
    fn begin(&mut self, total_layers: u32) -> Result<(), SliceError> {
        self.meta.layer_count = total_layers;
        self.writer
            .begin(&self.meta, &mut *self.out)
            .map_err(to_sink_err)
    }
    fn push(&mut self, layer: ReadyLayer) -> Result<(), SliceError> {
        self.islands.push_runs(layer.runs);
        self.writer
            .write_encoded(layer.encoded, &mut *self.out)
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
        bottom_waits: None,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("oni-core-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A failed write must leave the previous file exactly as it was, and no temporary behind.
    #[test]
    fn failed_write_keeps_the_old_file() {
        let dir = scratch_dir("atomic-fail");
        let path = dir.join("print.goo");
        std::fs::write(&path, b"the good print").unwrap();
        let r: Result<(), CoreError> = write_atomically(&path, |out| {
            out.write_all(b"half a layer").unwrap();
            Err(CoreError::Slice(SliceError::Cancelled))
        });
        assert!(r.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"the good print");
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            1,
            "temp file removed"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn successful_write_replaces_the_file() {
        let dir = scratch_dir("atomic-ok");
        let path = dir.join("print.goo");
        std::fs::write(&path, b"old").unwrap();
        write_atomically(&path, |out| {
            out.write_all(b"new")
                .map_err(|e| CoreError::Io(e.to_string()))
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A printer without anti-aliasing gets binary layers and a `.goo` header saying AA is off,
    /// even when the resin asks for it.
    #[test]
    fn printers_without_anti_aliasing_slice_binary() {
        use oni_geo::{Mesh, Triangle, Vec3};
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let mut printer = reg.printer("elegoo/saturn-4-ultra").unwrap().clone();
        // Same plate at a tenth of the resolution: the property under test doesn't need 59 Mpx.
        printer.resolution = oni_types::Resolution::new(1152, 512);
        printer.pixel_size_um = [190.0, 240.0];
        let mut settings = default_settings();
        settings.anti_alias = oni_types::AntiAlias::Grayscale { samples: 4 };
        // A sloped triangle (prism-free, but enough to put partial-coverage edges in the layers).
        let tri = |a: [f32; 3], b: [f32; 3], c: [f32; 3]| {
            Triangle::new(Vec3::from(a), Vec3::from(b), Vec3::from(c))
        };
        let mesh = Mesh::new(vec![
            tri([10.0, 10.0, 0.0], [30.3, 10.0, 0.0], [10.0, 30.7, 0.0]),
            tri([10.0, 10.0, 0.0], [10.0, 30.7, 0.0], [10.0, 10.0, 2.0]),
            tri([10.0, 10.0, 0.0], [10.0, 10.0, 2.0], [30.3, 10.0, 0.0]),
            tri([30.3, 10.0, 0.0], [10.0, 10.0, 2.0], [10.0, 30.7, 0.0]),
        ]);
        let params = build_params(&printer, &settings);
        assert_eq!(params.antialias, oni_types::AntiAlias::None);
        let cfg = JobConfig::new(printer, settings);
        let mut out = Vec::new();
        slice_to_writer(
            &[PositionedModel::new(mesh)],
            &cfg,
            &mut out,
            &CancelToken::new(),
            &|_, _| {},
        )
        .unwrap();
        // `.goo` header: the anti-aliasing level is the first u16 after the identity strings.
        let aa_at = 4 + 8 + 32 + 24 + 24 + 32 * 3;
        assert_eq!(u16::from_be_bytes([out[aa_at], out[aa_at + 1]]), 0);
    }

    /// An invalid printer is refused before anything is sliced or written.
    #[test]
    fn invalid_printer_is_refused() {
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let mut printer = reg.printers().next().unwrap().clone();
        printer.pixel_size_um = [0.0, 0.0];
        let cfg = JobConfig::new(printer, default_settings());
        let mut out = Vec::new();
        let r = slice_to_writer(&[], &cfg, &mut out, &CancelToken::new(), &|_, _| {});
        assert!(matches!(r, Err(CoreError::InvalidProfile(_))));
        assert!(out.is_empty());
    }
}
