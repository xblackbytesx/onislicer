// SPDX-License-Identifier: AGPL-3.0-or-later
//! The print job: which printer, which resin, which layer height.
//!
//! Three choices, made by the user. The print settings are not a fourth: they are *found* from
//! those three (see `oni_profiles::resin`), and every change here reports which settings are
//! now in use, so a printer switch that changes the exposure is never silent.

use crate::check::PrintGrid;
use crate::editor::Editor;
use crate::object::PlateId;
use glam::Vec2;
use oni_profiles::{
    PrintSettings, PrinterProfile, ProfileId, ProfileRegistry, Resin, RowMatch, SettingsRow,
};
use oni_types::FormatId;

/// The layer height a job starts at before anything suggests otherwise.
pub const DEFAULT_LAYER_HEIGHT_UM: u32 = 50;

/// What the user chose for this print. Saved with the project; not part of undo (as in every
/// slicer, undo walks through edits to the plate, not through the printer menu).
#[derive(Debug, Clone, PartialEq)]
pub struct PrintJob {
    pub printer: Option<ProfileId>,
    pub resin: Option<ProfileId>,
    pub layer_height_um: u32,
    /// Output format, when the user overrode the printer's own.
    pub format: Option<FormatId>,
}

impl Default for PrintJob {
    fn default() -> Self {
        Self {
            printer: None,
            resin: None,
            layer_height_um: DEFAULT_LAYER_HEIGHT_UM,
            format: None,
        }
    }
}

/// Why a job cannot be sliced as it stands.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum JobProblem {
    #[error("no printer selected")]
    NoPrinter,
    #[error("no resin selected")]
    NoResin,
    #[error("printer `{0}` is not in the profile library")]
    UnknownPrinter(ProfileId),
    #[error("resin `{0}` is not in the profile library")]
    UnknownResin(ProfileId),
    #[error("{resin} has no settings at {layer_height_um} µm")]
    NoSettings { resin: String, layer_height_um: u32 },
}

/// A job with everything looked up: ready to slice, and to show.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedJob {
    pub printer: PrinterProfile,
    pub resin: Resin,
    /// The settings row in use, and how it relates to the printer.
    pub row: SettingsRow,
    pub matched: RowMatch,
    /// The row's settings after the printer has had its say (no anti-aliasing on a panel that
    /// cannot show grey). This is what gets sliced.
    pub settings: PrintSettings,
    pub format: FormatId,
    /// Which row is in use and how good it is: `Tuned for this printer · community-proven`.
    pub origin: String,
    /// Whether an exposure test is advisable before trusting these settings with a long print.
    pub needs_test: bool,
}

/// What a change to the job did to the settings in use.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JobChange {
    /// Set when the settings in use are now a different row than before, or the layer height had
    /// to move: one sentence for the status line. `None` when the user changed nothing they did
    /// not ask to change.
    pub notice: Option<String>,
}

fn resolve(job: &PrintJob, reg: &ProfileRegistry) -> Result<ResolvedJob, JobProblem> {
    let printer_id = job.printer.as_ref().ok_or(JobProblem::NoPrinter)?;
    let printer = reg
        .printer(&printer_id.0)
        .ok_or_else(|| JobProblem::UnknownPrinter(printer_id.clone()))?;
    let resin_id = job.resin.as_ref().ok_or(JobProblem::NoResin)?;
    let resin = reg
        .resins_by_bottle()
        .into_iter()
        .find(|r| r.id == *resin_id)
        .ok_or_else(|| JobProblem::UnknownResin(resin_id.clone()))?;
    let found = resin
        .resolve(&printer_id.0, job.layer_height_um)
        .ok_or_else(|| JobProblem::NoSettings {
            resin: resin.name.clone(),
            layer_height_um: job.layer_height_um,
        })?;
    let origin = found.describe(|id| reg.printer(&id.0).map(|p| p.meta.name.clone()));
    let needs_test = found.needs_test();
    let (row, matched) = (found.row.clone(), found.matched.clone());
    Ok(ResolvedJob {
        settings: printer.effective_settings(&row.settings),
        format: job.format.unwrap_or(printer.default_format),
        printer: printer.clone(),
        resin,
        row,
        matched,
        origin,
        needs_test,
    })
}

/// The job of a plate no longer in the scene, or of a scene before any was set.
static NO_JOB: std::sync::LazyLock<PrintJob> = std::sync::LazyLock::new(PrintJob::default);

impl Editor {
    /// The current plate's job.
    pub fn job(&self) -> &PrintJob {
        self.job_of(self.plate)
    }

    /// One plate's job.
    pub fn job_of(&self, plate: PlateId) -> &PrintJob {
        self.jobs.get(&plate).unwrap_or(&NO_JOB)
    }

    /// The current plate's job with printer, resin and settings looked up, or what is missing.
    pub fn resolved_job(&self, reg: &ProfileRegistry) -> Result<ResolvedJob, JobProblem> {
        resolve(self.job(), reg)
    }

    pub fn resolved_job_of(
        &self,
        plate: PlateId,
        reg: &ProfileRegistry,
    ) -> Result<ResolvedJob, JobProblem> {
        resolve(self.job_of(plate), reg)
    }

    /// Choose the printer, for every plate: a project prints on one printer. Each plate keeps its
    /// resin and layer height; the settings follow, and the result says so when the current
    /// plate's changed.
    pub fn set_printer(&mut self, reg: &ProfileRegistry, id: Option<ProfileId>) -> JobChange {
        self.change_all(reg, |job| job.printer = id.clone())
    }

    /// Choose the current plate's resin. The layer height is kept when the new resin has it,
    /// otherwise moved to the nearest one it does have.
    pub fn set_resin(&mut self, reg: &ProfileRegistry, id: Option<ProfileId>) -> JobChange {
        self.change_job(self.plate, reg, |job| job.resin = id)
    }

    /// The current plate's layer height.
    pub fn set_layer_height(&mut self, reg: &ProfileRegistry, um: u32) -> JobChange {
        self.change_job(self.plate, reg, |job| job.layer_height_um = um)
    }

    /// Override the output format, or `None` to use the printer's own. For every plate.
    pub fn set_format(&mut self, reg: &ProfileRegistry, format: Option<FormatId>) -> JobChange {
        self.change_all(reg, |job| job.format = format)
    }

    /// Give every plate this job (a project with one job was opened). Counts as saved.
    pub fn load_job(&mut self, reg: &ProfileRegistry, job: PrintJob) {
        self.load_jobs(reg, vec![job]);
    }

    /// Give the plates their jobs, in plate order (a project was opened). A plate without one
    /// gets the first plate's. The printer and format are the first job's on every plate.
    /// Counts as saved.
    pub fn load_jobs(&mut self, reg: &ProfileRegistry, jobs: Vec<PrintJob>) {
        let first = jobs.first().cloned().unwrap_or_default();
        for (i, plate) in self.scene.plates.clone().into_iter().enumerate() {
            let mut job = jobs.get(i).cloned().unwrap_or_else(|| first.clone());
            job.printer = first.printer.clone();
            job.format = first.format;
            self.change_job(plate, reg, |j| *j = job);
        }
        self.saved_jobs = self.plate_jobs();
    }

    /// Re-read the profile library after it changed (a row was edited, a profile imported), so
    /// the settings in use and the scan resolution are current.
    pub fn refresh_job(&mut self, reg: &ProfileRegistry) -> JobChange {
        self.change_all(reg, |_| {})
    }

    /// The same change on every plate. The notice is the current plate's.
    fn change_all(&mut self, reg: &ProfileRegistry, edit: impl Fn(&mut PrintJob)) -> JobChange {
        let mut notice = None;
        for plate in self.jobs.keys().copied().collect::<Vec<_>>() {
            let change = self.change_job(plate, reg, &edit);
            if plate == self.plate {
                notice = change.notice;
            }
        }
        JobChange { notice }
    }

    fn change_job(
        &mut self,
        plate: PlateId,
        reg: &ProfileRegistry,
        edit: impl FnOnce(&mut PrintJob),
    ) -> JobChange {
        let mut job = self.job_of(plate).clone();
        let before = resolve(&job, reg).ok();
        edit(&mut job);
        let asked_height = job.layer_height_um;
        // Keep the layer height if the resin has it for this printer; otherwise the nearest.
        if let (Some(printer), Some(resin_id)) = (&job.printer, &job.resin) {
            let resin = reg
                .resins_by_bottle()
                .into_iter()
                .find(|r| r.id == *resin_id);
            if let Some(h) = resin.and_then(|r| r.nearest_layer_height(&printer.0, asked_height)) {
                job.layer_height_um = h;
            }
        }
        let after = resolve(&job, reg).ok();
        self.jobs.insert(plate, job);
        // The island scan runs at the job's resolution.
        match after.as_ref() {
            Some(j) => {
                self.grids.insert(
                    plate,
                    PrintGrid {
                        pixel_um: j.printer.pixel_size(),
                        layer_height_um: j.settings.layer_height_um,
                        plate_origin_mm: Vec2::ZERO,
                    },
                );
            }
            None => {
                self.grids.remove(&plate);
            }
        }
        let notice = match (&before, &after) {
            // The layer height the user asked for (or had) is not available: it moved.
            (_, Some(a)) if a.settings.layer_height_um != asked_height => Some(format!(
                "{} has no settings at {asked_height} µm; using {} µm ({}).",
                a.resin.name, a.settings.layer_height_um, a.origin
            )),
            // Same resin, same layer height, different printer, and a different row came with
            // it: the one change the user did not ask for directly.
            (Some(b), Some(a))
                if b.printer.meta.id != a.printer.meta.id
                    && b.resin.id == a.resin.id
                    && b.row.profile != a.row.profile =>
            {
                Some(format!(
                    "Print settings changed with the printer: now {} (was {}).",
                    a.origin, b.origin
                ))
            }
            _ => None,
        };
        JobChange { notice }
    }
}
