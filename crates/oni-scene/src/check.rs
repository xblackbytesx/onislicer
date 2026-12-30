// SPDX-License-Identifier: AGPL-3.0-or-later
//! Checking what will print: resin traps, suction cups and islands.
//!
//! Each check looks at one object exactly as it will be sliced (mesh, hollow shell, infill, drain
//! holes, supports) and its result is kept with the [`PrintKey`](crate::PrintKey) it was made for.
//! Change anything that affects the print and the result simply stops being returned; nothing has
//! to remember to clear it.
//!
//! Islands are measured **at the printer's resolution** whenever a [`PrintGrid`] is known: the
//! object is sliced on the printer's own pixel grid at the print's layer height, cropped to the
//! object so it costs what the object costs and not what the plate does. A coarse voxel check
//! cannot stand in for this; on a real plate it reported one island where the exported file had
//! over a hundred.

use glam::{Vec2, Vec3};
use oni_geo::PositionedModel;
use oni_slice::{
    detect_preflight_unless, Base, Body, Collision, IslandParams, IslandScanner, MultiSlicer,
    ResinTrap, SliceParams, Slicer, SuctionCup, TrapParams,
};
use oni_types::{AntiAlias, Mirror, Resolution};
use std::sync::atomic::{AtomicBool, Ordering};

/// More layers than any printer has; a model claiming more has a nonsense extent.
const MAX_LAYERS: u32 = 1_000_000;
/// Empty border around the object in the cropped scan, in pixels.
const CROP_MARGIN_PX: f32 = 2.0;

/// The printer's pixel grid and the print's layer height: what "print resolution" means.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintGrid {
    /// Pixel pitch in micrometers, per axis. Several panels are not square.
    pub pixel_um: (f32, f32),
    pub layer_height_um: u32,
    /// World XY (mm) of the panel's pixel (0, 0). The cropped scan stays aligned to this, so it
    /// rasterizes each object on exactly the pixels the export will.
    pub plate_origin_mm: Vec2,
}

impl PrintGrid {
    pub(crate) fn is_usable(&self) -> bool {
        let ok = |v: f32| v.is_finite() && v > 0.0;
        ok(self.pixel_um.0)
            && ok(self.pixel_um.1)
            && self.layer_height_um > 0
            && self.plate_origin_mm.is_finite()
    }
}

/// Enclosed voids in one object.
#[derive(Debug, Clone, Default)]
pub struct VoidReport {
    /// Empty space sealed inside cured material: resin that can never drain.
    pub traps: Vec<ResinTrap>,
    /// Pockets sealed on the plate side while they print: every peel pulls a vacuum in them. Most
    /// are harmless; see [`SuctionCup::is_serious`].
    pub cups: Vec<SuctionCup>,
    /// Detached material seen by the same coarse pass. Only a stand-in for the print-resolution
    /// scan, used while no [`PrintGrid`] is known.
    pub(crate) coarse_islands: Vec<Vec3>,
}

/// One island: cured material with nothing beneath it on the layer it first appears.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IslandFinding {
    /// World position (mm) of the island's center on its first layer: where a support tip belongs.
    pub pos: Vec3,
    /// Layer it first appears on and its area there. `None` from the coarse stand-in pass, which
    /// knows neither.
    pub layer: Option<u32>,
    pub area_mm2: Option<f32>,
}

/// Islands in one object.
#[derive(Debug, Clone, Default)]
pub struct IslandReport {
    /// In layer order.
    pub islands: Vec<IslandFinding>,
    /// Detached specks too small to list one by one (the leading pixel of an overhang, which fuses
    /// to its neighbors). Counted so the total can be compared with other tools.
    pub specks: u32,
    /// What each piece of the object stands on, the hardest pulled first. Empty from the coarse pass.
    pub bases: Vec<Base>,
    /// Measured on the printer's pixel grid, as opposed to estimated from the coarse pass.
    pub print_resolution: bool,
}

/// Find traps and cups in one object as it will print. `None` when `cancelled` was set before it
/// finished.
pub(crate) fn find_voids(model: &PositionedModel, cancelled: &AtomicBool) -> Option<VoidReport> {
    let model = std::slice::from_ref(model);
    let r = detect_preflight_unless(model, &TrapParams::default(), cancelled);
    (!cancelled.load(Ordering::Relaxed)).then(|| VoidReport {
        traps: r.traps,
        cups: r.cups,
        coarse_islands: r.islands.into_iter().map(|i| i.pos).collect(),
    })
}

/// Whether two objects run into each other, supports and rafts aside. The outer `None` when
/// `cancelled` was set before it was known.
pub(crate) fn find_collision(
    a: &Body,
    b: &Body,
    cancelled: &AtomicBool,
) -> Option<Option<Collision>> {
    let found = oni_slice::find_collision(a, b, cancelled);
    (!cancelled.load(Ordering::Relaxed)).then_some(found)
}

impl VoidReport {
    /// The coarse pass's islands as a report, for when no print-resolution scan is possible.
    pub(crate) fn coarse_island_report(&self) -> IslandReport {
        IslandReport {
            islands: self
                .coarse_islands
                .iter()
                .map(|&pos| IslandFinding {
                    pos,
                    layer: None,
                    area_mm2: None,
                })
                .collect(),
            specks: 0,
            bases: Vec::new(),
            print_resolution: false,
        }
    }
}

/// Slice one object on the printer's grid, cropped to the object, and find its islands.
///
/// `None` when `cancelled` was set before the scan finished.
pub(crate) fn scan_islands(
    model: &PositionedModel,
    grid: &PrintGrid,
    cancelled: &AtomicBool,
) -> Option<Result<IslandReport, String>> {
    let report = scan(model, grid, cancelled);
    // A cancelled scan stopped early: what it found so far is not a result.
    (!cancelled.load(Ordering::Relaxed)).then_some(report)
}

fn scan(
    model: &PositionedModel,
    grid: &PrintGrid,
    cancelled: &AtomicBool,
) -> Result<IslandReport, String> {
    let mut report = IslandReport {
        print_resolution: true,
        ..IslandReport::default()
    };
    let (mut lo, mut hi) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
    for v in model.world_triangles().iter().flatten() {
        lo = lo.min(v.truncate());
        hi = hi.max(v.truncate());
    }
    if !lo.is_finite() || !hi.is_finite() {
        return Ok(report); // nothing to print
    }
    // Crop to the object, on the panel's own pixel boundaries.
    let pitch = Vec2::new(grid.pixel_um.0, grid.pixel_um.1) / 1000.0;
    let first = ((lo - grid.plate_origin_mm) / pitch).floor() - CROP_MARGIN_PX;
    let last = ((hi - grid.plate_origin_mm) / pitch).ceil() + CROP_MARGIN_PX;
    let size = last - first;
    if size.x > 65_536.0 || size.y > 65_536.0 {
        return Err("the object is larger than any panel".into());
    }
    let params = SliceParams {
        resolution: Resolution::new(size.x as u32, size.y as u32),
        pixel_size_um: grid.pixel_um,
        layer_height_um: grid.layer_height_um,
        plate_origin_mm: grid.plate_origin_mm + first * pitch,
        // World orientation, true geometry: no panel mirror, no exposure compensation, and hard
        // edges, since an island is about whether a pixel cures at all.
        mirror: Mirror::None,
        antialias: AntiAlias::None,
        xy_compensation_mm: [0.0, 0.0],
    };
    let slicer = MultiSlicer::new(std::slice::from_ref(model));
    let top_mm = slicer.z_extent_mm().1;
    let layers = (top_mm.max(0.0) / params.layer_height_mm()).ceil();
    if !layers.is_finite() || layers > MAX_LAYERS as f32 {
        return Err("the object's height is not usable".into());
    }
    let mut scanner = IslandScanner::new(&params, IslandParams::default()).with_bases();
    for z in 0..layers as u32 {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(report);
        }
        let layer = slicer.slice_layer(z, &params).map_err(|e| e.to_string())?;
        scanner.push(&layer);
    }
    let scan = scanner.finish();
    report.specks = scan.specks;
    report.bases = scan.bases;
    report.islands = scan
        .islands
        .iter()
        .map(|i| IslandFinding {
            pos: i.pos_mm.extend(i.z_um as f32 / 1000.0),
            layer: Some(i.layer),
            area_mm2: Some(i.area_mm2),
        })
        .collect();
    Ok(report)
}
