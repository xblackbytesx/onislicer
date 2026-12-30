// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer project files (`.oni`).
//!
//! The container is a valid **3MF** (OPC/ZIP) package so other tools can read the meshes +
//! placements, while our slicer-specific data (printer id, print settings, per-object placement)
//! lives in a `Metadata/onislicer.json` part:
//!
//! ```text
//! model.oni (ZIP)
//!   [Content_Types].xml
//!   _rels/.rels
//!   3D/3dmodel.model            <- standard 3MF: meshes + <build> item transforms
//!   Metadata/onislicer.json  <- our printer + settings + per-object placement
//! ```
//!
//! Our own round-trip uses the JSON for placements (robust); the 3MF `<build>` transforms are for
//! interop (validate in PrusaSlicer/Orca).
//!
//! [`import_3mf`] goes the other way: it reads *any* `.3mf` (no `onislicer.json` required) — every
//! `<object>`'s mesh, with its `<build>` item transform baked in — so models authored elsewhere can be
//! dropped onto the plate.

use glam::{Mat4, Vec3};
use oni_geo::support::{SupportConfig, SupportEdits, SupportStructure};
pub mod lychee;

use oni_geo::BlockedArea;
use oni_geo::{placement_transform, Mesh, Triangle};
use oni_profiles::PrintSettings;
use oni_types::FormatId;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, Write};
use std::sync::Arc;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

/// A drain hole in the object's local frame (stored verbatim — explicit user placement).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct DrainHoleData {
    pub point: [f32; 3],
    pub dir: [f32; 3],
    pub radius_mm: f32,
    /// Channel length as it stood when saved.
    pub length_mm: f32,
    /// The channel is "through the wall": its length follows the hollow wall and the scale, and
    /// `length_mm` is only what that came to at save time (kept so older builds, which read the
    /// length alone, still open the file). Absent in older files, where every length is literal.
    #[serde(default)]
    pub through_wall: bool,
}

/// Generated supports + raft persisted as the **resolved set** (Lychee/Chitubox-style), not a baked
/// mesh: the routed primitives (`structure`'s tips/pillars/bridges + raft params) plus the
/// `SupportConfig` they were built with. The realized `geometry` mesh is `#[serde(skip)]` on
/// `SupportStructure`, so it isn't stored — it's rebuilt on load via `oni_support::realize`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SupportData {
    pub config: SupportConfig,
    /// The layer height they were made for. Absent when unknown, as in older files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer_height_um: Option<u32>,
    pub structure: SupportStructure,
}

/// One object in a project: a mesh plus its editable placement.
#[derive(Clone, Debug)]
pub struct ProjectObject {
    /// The build plate it is on, by position: 0 is the first. Placement is relative to it.
    pub plate: usize,
    pub name: String,
    /// Shared so saving a scene doesn't copy every mesh just to serialize it.
    pub mesh: Arc<Mesh>,
    pub rotation_deg: [f32; 3],
    /// Per-axis scale (percent of imported size), in the model's own frame. Equal components = a
    /// uniform scale. See [`MetaObject::scale_pct_xyz`] for how this stays compatible with files
    /// written before per-axis scaling.
    pub scale_pct: [f32; 3],
    /// Whether the UI keeps the three scale axes linked. Purely an editing affordance, but
    /// persisted so a model saved with its aspect ratio locked can't be distorted by an
    /// unsuspecting drag after reload.
    pub scale_locked: bool,
    pub position_mm: [f32; 3],
    /// World wall thickness (mm) the object was hollowed at, or `None` if solid. The inner shell is
    /// re-generated deterministically on load (it's not stored — the model mesh stays interop-clean).
    pub hollow_wall_mm: Option<f32>,
    /// Drain holes (local frame); stored verbatim and restored on load.
    pub drain_holes: Vec<DrainHoleData>,
    /// Cavity lattice, or `None` for an empty shell. Absent in files written before infill existed.
    pub infill: Option<oni_geo::Infill>,
    /// Generated supports + raft (resolved set), or `None` if unsupported. Re-realized on load.
    pub support: Option<SupportData>,
    /// The object's **live** support + raft settings — a per-object property, saved even when no
    /// supports have been generated yet (distinct from `SupportData.config`, the as-built snapshot
    /// that realizes the stored structure exactly). `None` only in pre-existing files.
    pub support_cfg: Option<SupportConfig>,
    /// Manual support edits (local frame): user-placed points, removals, per-support strength
    /// overrides. Stored verbatim so they re-apply on every regeneration after load.
    pub support_edits: SupportEdits,
    /// Where automatic supports may not touch the model (mesh frame).
    pub blocked_areas: Vec<BlockedArea>,
    /// Locked against transforms (move/rotate/scale) so it can't be nudged by accident. Persisted so
    /// a locked object stays locked across save/load.
    pub locked: bool,
    /// The cosmetic side auto-orient keeps away from the supports (mesh frame), if one is marked.
    pub protected_side: Option<oni_geo::ProtectedSide>,
}

impl ProjectObject {
    /// Pull every number from the file into a usable range, dropping what can't be repaired.
    ///
    /// A project is a shareable file, and these values bound loops and allocations downstream (a
    /// support coordinate of 1e30 mm stalls raft generation; a 1e30 % scale puts the model at
    /// infinity). Stored supports that fail the check are dropped rather than clamped: they are a
    /// derived result, and regenerating them is always possible and always correct.
    fn sanitized(mut self) -> Self {
        use oni_geo::support::{sane_point, MAX_COORD_MM};
        let finite3 = |v: [f32; 3]| v.iter().all(|x| x.is_finite() && x.abs() <= MAX_COORD_MM);
        if !finite3(self.rotation_deg) {
            self.rotation_deg = [0.0; 3];
        }
        if !finite3(self.position_mm) {
            self.position_mm = [0.0; 3];
        }
        for s in &mut self.scale_pct {
            *s = if s.is_finite() && *s > 0.0 {
                s.clamp(0.01, 100_000.0)
            } else {
                100.0
            };
        }
        self.hollow_wall_mm = self
            .hollow_wall_mm
            .filter(|w| w.is_finite() && *w > 0.0 && *w <= 100.0);
        self.drain_holes.retain(|d| {
            sane_point(Vec3::from(d.point))
                && sane_point(Vec3::from(d.dir))
                && d.radius_mm.is_finite()
                && (0.0..=100.0).contains(&d.radius_mm)
                && d.length_mm.is_finite()
                && (0.0..=1000.0).contains(&d.length_mm)
        });
        self.infill = self.infill.filter(|f| {
            f.cell_mm.is_finite()
                && (0.1..=1000.0).contains(&f.cell_mm)
                && f.strut_mm.is_finite()
                && (0.01..=1000.0).contains(&f.strut_mm)
        });
        self.support = self.support.filter(|s| s.structure.is_sane()).map(|mut s| {
            s.config = s.config.clamped();
            s.structure.raft = s.structure.raft.map(|r| r.clamped());
            s
        });
        self.support_cfg = self.support_cfg.map(SupportConfig::clamped);
        self.support_edits = self.support_edits.sanitized();
        self.blocked_areas = BlockedArea::sanitized(self.blocked_areas);
        self
    }
}

/// The stored objects of a project as scene records, ready for `oni_scene::Editor::load`.
pub fn scene_records(objects: Vec<ProjectObject>) -> Vec<oni_scene::ObjectRecord> {
    use oni_scene::{DrainDepth, DrainHoleLocal, ObjectRecord, Placement, StoredSupports};
    objects
        .into_iter()
        .map(|o| ObjectRecord {
            plate: o.plate,
            name: o.name,
            mesh: o.mesh,
            placement: Placement {
                rot_deg: o.rotation_deg,
                scale_pct: o.scale_pct,
                pos_mm: o.position_mm,
            },
            locked: o.locked,
            protected_side: o.protected_side,
            scale_locked: o.scale_locked,
            hollow_wall_mm: o.hollow_wall_mm,
            infill: o.infill,
            drain_holes: o
                .drain_holes
                .iter()
                .map(|d| DrainHoleLocal {
                    point: Vec3::from(d.point),
                    dir: Vec3::from(d.dir),
                    radius_mm: d.radius_mm,
                    depth: if d.through_wall {
                        DrainDepth::ThroughWall
                    } else {
                        DrainDepth::Fixed(d.length_mm)
                    },
                })
                .collect(),
            // Files from before per-object settings existed fall back to the settings their
            // supports were built with, so Generate reproduces what was loaded.
            support_cfg: o
                .support_cfg
                .or(o.support.as_ref().map(|s| s.config))
                .unwrap_or_default(),
            support_edits: o.support_edits,
            blocked_areas: o.blocked_areas,
            supports: o.support.map(|s| StoredSupports {
                cfg: s.config,
                layer_um: s.layer_height_um,
                structure: s.structure,
            }),
        })
        .collect()
}

/// A scene's objects as they are stored in a project.
pub fn project_objects(scene: &oni_scene::Scene) -> Vec<ProjectObject> {
    use oni_scene::DrainDepth;
    scene
        .objects()
        .iter()
        .zip(scene.records())
        .map(|(o, r)| ProjectObject {
            plate: r.plate,
            name: r.name,
            mesh: r.mesh,
            rotation_deg: r.placement.rot_deg,
            scale_pct: r.placement.scale_pct,
            scale_locked: r.scale_locked,
            position_mm: r.placement.pos_mm,
            hollow_wall_mm: r.hollow_wall_mm,
            drain_holes: r
                .drain_holes
                .iter()
                .map(|h| DrainHoleData {
                    point: h.point.to_array(),
                    dir: h.dir.to_array(),
                    radius_mm: h.radius_mm,
                    length_mm: match h.depth {
                        DrainDepth::ThroughWall => o.through_wall_depth_mm(),
                        DrainDepth::Fixed(mm) => mm,
                    },
                    through_wall: h.depth == DrainDepth::ThroughWall,
                })
                .collect(),
            infill: r.infill,
            support: r.supports.map(|s| SupportData {
                config: s.cfg,
                layer_height_um: s.layer_um,
                structure: s.structure,
            }),
            support_cfg: Some(r.support_cfg),
            support_edits: r.support_edits,
            blocked_areas: r.blocked_areas,
            locked: r.locked,
            protected_side: r.protected_side,
        })
        .collect()
}

/// The print job a project was saved with.
///
/// The file names the stored settings profile that was in use (`resin_id`). That identifies both
/// the bottle and the layer height, so the job comes back as the same three choices. A profile
/// this install does not have leaves the resin unset and keeps the saved layer height; the job
/// then reports the missing resin instead of slicing with something else.
pub fn print_job(project: &Project, reg: &oni_profiles::ProfileRegistry) -> oni_scene::PrintJob {
    let bottles = reg.resins_by_bottle();
    let row = project.resin_id.as_deref().and_then(|profile| {
        bottles
            .iter()
            .find_map(|resin| {
                let um = resin.row_for_profile(profile)?.layer_height_um();
                Some((resin.id.clone(), um))
            })
            // A row that is no longer shipped (the estimated 35 µm rows were dropped for 30 and
            // 20 µm): the same bottle, at the layer height the project was saved with. The job
            // then moves to the nearest height the bottle has and says so.
            .or_else(|| {
                let base = profile.strip_suffix("-35")?;
                let resin = bottles.iter().find(|r| {
                    r.row_for_profile(base).is_some()
                        || r.row_for_profile(&format!("{base}-50")).is_some()
                })?;
                Some((resin.id.clone(), project.settings.layer_height_um))
            })
    });
    let printer = Some(project.printer_id.as_str())
        .filter(|id| !id.is_empty())
        .map(Into::into);
    // Only an override is stored: a format equal to the printer's own follows the printer.
    let printer_format = printer
        .as_ref()
        .and_then(|id: &oni_profiles::ProfileId| reg.printer(&id.0))
        .map(|p| p.default_format);
    oni_scene::PrintJob {
        printer,
        layer_height_um: row
            .as_ref()
            .map_or(project.settings.layer_height_um, |(_, um)| *um),
        resin: row.map(|(id, _)| id),
        format: Some(project.format)
            .filter(|f| Some(*f) != printer_format)
            .filter(|f| !is_former_elegoo_default(&project.printer_id, *f, printer_format)),
    }
}

/// Up to 0.3.0 the Elegoo printers that only read encrypted `.ctb` were listed with `.goo`, and a
/// project saves the format in use. That was never a choice, and the printer cannot read it, so
/// such a project follows the printer again.
fn is_former_elegoo_default(
    printer_id: &str,
    saved: FormatId,
    printer_format: Option<FormatId>,
) -> bool {
    saved == FormatId::Goo
        && printer_format == Some(FormatId::CtbEncrypted)
        && printer_id.starts_with("elegoo/")
}

/// Every plate's print job, in plate order. A project from before plates has one, from
/// [`print_job`]. The printer and format are the project's on every plate.
pub fn print_jobs(
    project: &Project,
    reg: &oni_profiles::ProfileRegistry,
) -> Vec<oni_scene::PrintJob> {
    let first = print_job(project, reg);
    if project.plates.is_empty() {
        return vec![first];
    }
    project
        .plates
        .iter()
        .map(|p| oni_scene::PrintJob {
            resin: p.resin.as_deref().map(Into::into),
            layer_height_um: p.layer_height_um,
            ..first.clone()
        })
        .collect()
}

/// A project file's contents for everything in an editor: every plate with its job. The first
/// plate's job is what a build from before plates reads, so it has to be complete.
pub fn project_from_editor(
    editor: &oni_scene::Editor,
    reg: &oni_profiles::ProfileRegistry,
    slice_name_prefix: Option<String>,
) -> Result<Project, oni_scene::JobProblem> {
    let first = editor.resolved_job_of(editor.scene().plates()[0], reg)?;
    let mut project = project_from_scene(editor.scene(), &first, slice_name_prefix);
    project.plates = editor
        .plate_jobs()
        .into_iter()
        .map(|j| ProjectPlate {
            resin: j.resin.map(|r| r.0),
            layer_height_um: j.layer_height_um,
        })
        .collect();
    Ok(project)
}

/// A project file's contents for a scene and one job, as if every plate printed with it.
pub fn project_from_scene(
    scene: &oni_scene::Scene,
    job: &oni_scene::ResolvedJob,
    slice_name_prefix: Option<String>,
) -> Project {
    Project {
        printer_id: job.printer.meta.id.0.clone(),
        // The row's own settings, before the printer's say: what the profile holds.
        settings: job.row.settings,
        format: job.format,
        objects: project_objects(scene),
        resin_id: Some(job.row.profile.0.clone()),
        print_profile_id: None,
        slice_name_prefix,
        plates: Vec::new(),
    }
}

/// One build plate's own part of the job.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectPlate {
    /// The resin bottle, as the profile library names it.
    pub resin: Option<String>,
    pub layer_height_um: u32,
}

/// A full slicing project.
#[derive(Clone, Debug)]
pub struct Project {
    pub printer_id: String,
    pub settings: PrintSettings,
    pub format: FormatId,
    pub objects: Vec<ProjectObject>,
    /// The matched print profile + its resin that the user had selected, for restoring the UI on
    /// load. `settings` above stays authoritative for slicing; these are `None` for custom settings.
    pub resin_id: Option<String>,
    pub print_profile_id: Option<String>,
    /// Leading segment of the suggested output filename (`plate-1`, `alien-skull`).
    /// Saved so a reopened project suggests the same name it was last exported
    /// under — `None` for projects written before this existed.
    pub slice_name_prefix: Option<String>,
    /// Every build plate's resin and layer height, in order. Empty in files from before plates:
    /// then there is one plate, printing with `resin_id` and `settings` above, which also stay
    /// the first plate's so an older build can still open the file.
    pub plates: Vec<ProjectPlate>,
}

/// A mesh imported from a generic `.3mf`, with its `<build>` transform baked in (world coords).
#[derive(Clone, Debug)]
pub struct ImportedMesh {
    pub name: String,
    pub mesh: Mesh,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("i/o error: {0}")]
    Io(String),
    #[error("zip error: {0}")]
    Zip(String),
    #[error("xml error: {0}")]
    Xml(String),
    #[error("json error: {0}")]
    Json(String),
    /// Written by a version that stores something this one cannot read. The text is the file's own.
    #[error("this project {0}")]
    Newer(String),
    #[error("the models are too large for one project: split it over several")]
    TooLarge,
}

const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
 <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
 <Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/>
 <Default Extension="json" ContentType="application/json"/>
</Types>
"#;

const RELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
 <Relationship Id="rel0" Target="/3D/3dmodel.model" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>
</Relationships>
"#;

// ---- metadata JSON ----

/// How the file is laid out.
///
/// A number is the layout every version reads: one mesh per object, in order. Versions up to 0.3.1
/// pair meshes and objects by position and drop what is left over without a word, so a file that
/// stores a shared mesh once must not open there. Those versions expect a number and show whatever
/// else they find in their error, so the text is what their user gets to read.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
enum Schema {
    Number(u32),
    Text(String),
}

/// One mesh per object.
const SCHEMA: u32 = 2;
/// Meshes stored once, objects naming theirs by [`MetaObject::mesh`].
const SCHEMA_SHARED: &str = "needs OniSlicer 0.4.0 or newer";

#[derive(Serialize, Deserialize)]
struct Meta {
    schema: Schema,
    printer_id: String,
    settings: PrintSettings,
    format: FormatId,
    objects: Vec<MetaObject>,
    #[serde(default)]
    resin_id: Option<String>,
    #[serde(default)]
    print_profile_id: Option<String>,
    #[serde(default)]
    slice_name_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plates: Vec<ProjectPlate>,
}

#[derive(Serialize, Deserialize)]
struct MetaObject {
    /// Absent in files from before plates: the first plate.
    #[serde(default, skip_serializing_if = "is_zero")]
    plate: usize,
    /// Which mesh of the model part it is, counted from 0. Only in a file whose objects share
    /// meshes ([`SCHEMA_SHARED`]); absent, it is the one in the object's own position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mesh: Option<usize>,
    name: String,
    rotation_deg: [f32; 3],
    /// **Legacy uniform scale.** Superseded by `scale_pct_xyz` but still written (as the X factor)
    /// and still read as the fallback, so files move both ways across the per-axis-scale change:
    /// an older build opening a new file applies the X factor uniformly — a wrong shape it can at
    /// least render and re-save, rather than a parse failure.
    scale_pct: f32,
    /// Per-axis scale. `None` in files written before per-axis scaling → `[scale_pct; 3]`.
    #[serde(default)]
    scale_pct_xyz: Option<[f32; 3]>,
    /// Aspect-ratio lock. Defaults to **locked** (not `bool::default()`), since every pre-per-axis
    /// file was uniform by construction and loading one unlocked would invite an accidental
    /// distorting drag.
    #[serde(default = "locked_by_default")]
    scale_locked: bool,
    position_mm: [f32; 3],
    #[serde(default)]
    hollow_wall_mm: Option<f32>,
    #[serde(default)]
    drain_holes: Vec<DrainHoleData>,
    #[serde(default)]
    infill: Option<oni_geo::Infill>,
    #[serde(default)]
    support: Option<SupportData>,
    #[serde(default)]
    support_cfg: Option<SupportConfig>,
    #[serde(default)]
    support_edits: SupportEdits,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    blocked_areas: Vec<BlockedArea>,
    #[serde(default)]
    locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protected_side: Option<oni_geo::ProtectedSide>,
}

fn locked_by_default() -> bool {
    true
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl Meta {
    fn from_project(p: &Project) -> Self {
        let (meshes, of) = distinct_meshes(p);
        let shared = meshes.len() < p.objects.len();
        Self {
            schema: if shared {
                Schema::Text(SCHEMA_SHARED.into())
            } else {
                Schema::Number(SCHEMA)
            },
            printer_id: p.printer_id.clone(),
            settings: p.settings,
            format: p.format,
            resin_id: p.resin_id.clone(),
            print_profile_id: p.print_profile_id.clone(),
            slice_name_prefix: p.slice_name_prefix.clone(),
            plates: p.plates.clone(),
            objects: p
                .objects
                .iter()
                .zip(of)
                .map(|(o, mesh)| MetaObject {
                    plate: o.plate,
                    mesh: shared.then_some(mesh),
                    name: o.name.clone(),
                    rotation_deg: o.rotation_deg,
                    scale_pct: o.scale_pct[0],
                    scale_pct_xyz: Some(o.scale_pct),
                    scale_locked: o.scale_locked,
                    position_mm: o.position_mm,
                    hollow_wall_mm: o.hollow_wall_mm,
                    drain_holes: o.drain_holes.clone(),
                    infill: o.infill,
                    support: o.support.clone(),
                    support_cfg: o.support_cfg,
                    support_edits: o.support_edits.clone(),
                    blocked_areas: o.blocked_areas.clone(),
                    locked: o.locked,
                    protected_side: o.protected_side,
                })
                .collect(),
        }
    }
}

// ---- save ----

/// Write a project as a `.oni` (3MF) package.
pub fn save<W: Write + Seek>(project: &Project, writer: W) -> Result<(), ProjectError> {
    let mut zip = ZipWriter::new(writer);
    let opts = SimpleFileOptions::default();
    write_part(
        &mut zip,
        "[Content_Types].xml",
        CONTENT_TYPES.as_bytes(),
        opts,
    )?;
    write_part(&mut zip, "_rels/.rels", RELS.as_bytes(), opts)?;
    // Streamed into the zip rather than built as one String first: the XML for a detailed mesh runs
    // to hundreds of MB, which used to exist in memory in full before compression even started.
    // Level 3 rather than the default 6 for the big part: 54 MB instead of 53 for a 3-million-
    // triangle sculpt, in under half the time (2 s instead of 4.4). The bytes stored are the same
    // either way.
    zip.start_file("3D/3dmodel.model", opts.compression_level(Some(3)))
        .map_err(|e| ProjectError::Zip(e.to_string()))?;
    {
        let mut w = std::io::BufWriter::new(Capped {
            to: &mut zip,
            left: MAX_PART_BYTES,
        });
        write_model_xml(project, &mut w)
            .and_then(|()| w.flush())
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::FileTooLarge => ProjectError::TooLarge,
                _ => ProjectError::Io(e.to_string()),
            })?;
    }
    let json = serde_json::to_string_pretty(&Meta::from_project(project))
        .map_err(|e| ProjectError::Json(e.to_string()))?;
    write_part(&mut zip, "Metadata/onislicer.json", json.as_bytes(), opts)?;
    zip.finish().map_err(|e| ProjectError::Zip(e.to_string()))?;
    Ok(())
}

/// Save to a filesystem path, **atomically**: the package is written to a hidden temporary sibling,
/// synced, and renamed over `path` only once complete. Writing in place meant a crash, a full disk
/// or a failed write mid-save truncated the user's only copy of their project.
pub fn save_path(project: &Project, path: impl AsRef<std::path::Path>) -> Result<(), ProjectError> {
    let path = path.as_ref();
    let io = |e: std::io::Error| ProjectError::Io(format!("{}: {e}", path.display()));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let tmp = path.with_file_name(format!(".{name}.partial"));
    let result = (|| {
        let file = std::fs::File::create(&tmp).map_err(io)?;
        let mut buf = std::io::BufWriter::new(file);
        save(project, &mut buf)?;
        let file = buf.into_inner().map_err(|e| io(e.into_error()))?;
        file.sync_all().map_err(io)?;
        drop(file);
        std::fs::rename(&tmp, path).map_err(io)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn write_part<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    name: &str,
    bytes: &[u8],
    opts: SimpleFileOptions,
) -> Result<(), ProjectError> {
    zip.start_file(name, opts)
        .map_err(|e| ProjectError::Zip(e.to_string()))?;
    zip.write_all(bytes)
        .map_err(|e| ProjectError::Io(e.to_string()))?;
    Ok(())
}

/// A writer that fails past the size [`load`] reads: a project that saves has to open again.
struct Capped<W> {
    to: W,
    left: u64,
}

impl<W: Write> Write for Capped<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() as u64 > self.left {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        let n = self.to.write(buf)?;
        self.left -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.to.flush()
    }
}

/// The meshes of a project, each once, in order of first use, and which of them every object has.
/// Copies of an object share theirs.
fn distinct_meshes(project: &Project) -> (Vec<&Arc<Mesh>>, Vec<usize>) {
    let mut meshes: Vec<&Arc<Mesh>> = Vec::new();
    let of = project
        .objects
        .iter()
        .map(|o| {
            let known = meshes.iter().position(|m| Arc::ptr_eq(m, &o.mesh));
            known.unwrap_or_else(|| {
                meshes.push(&o.mesh);
                meshes.len() - 1
            })
        })
        .collect();
    (meshes, of)
}

/// The first lines of the model part as [`write_model_xml`] writes it; [`parse_own_meshes`]
/// expects exactly these.
const MODEL_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
    <model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">\n \
    <resources>\n";

fn write_model_xml(project: &Project, s: &mut impl Write) -> std::io::Result<()> {
    let (meshes, of) = distinct_meshes(project);
    s.write_all(MODEL_HEAD.as_bytes())?;
    for (i, mesh) in meshes.iter().enumerate() {
        writeln!(s, "  <object id=\"{}\" type=\"model\">", i + 1)?;
        writeln!(s, "   <mesh>\n    <vertices>")?;
        // Each distinct point once, the triangles indexing them: about a sixth of the vertices
        // a copy per corner took on a sculpt, and the same mesh, bit for bit, when read back.
        let (points, corners) = mesh.indexed();
        for v in &points {
            writeln!(
                s,
                "     <vertex x=\"{}\" y=\"{}\" z=\"{}\"/>",
                v.x, v.y, v.z
            )?;
        }
        writeln!(s, "    </vertices>\n    <triangles>")?;
        for [a, b, c] in corners.as_chunks::<3>().0 {
            writeln!(s, "     <triangle v1=\"{a}\" v2=\"{b}\" v3=\"{c}\"/>")?;
        }
        writeln!(s, "    </triangles>\n   </mesh>\n  </object>")?;
    }
    writeln!(s, " </resources>\n <build>")?;
    for (obj, mesh) in project.objects.iter().zip(of) {
        let m = placement_transform(
            &obj.mesh,
            Vec3::from(obj.scale_pct) / 100.0,
            rot_rad(obj),
            Vec3::new(obj.position_mm[0], obj.position_mm[1], obj.position_mm[2]),
        );
        writeln!(
            s,
            "  <item objectid=\"{}\" transform=\"{}\"/>",
            mesh + 1,
            transform_3mf(m)
        )?;
    }
    writeln!(s, " </build>\n</model>")
}

fn rot_rad(o: &ProjectObject) -> [f32; 3] {
    [
        o.rotation_deg[0].to_radians(),
        o.rotation_deg[1].to_radians(),
        o.rotation_deg[2].to_radians(),
    ]
}

/// Convert a glam (column-major) matrix to the 3MF 12-float row-vector transform string.
fn transform_3mf(m: Mat4) -> String {
    let c = m.to_cols_array();
    let v = [
        c[0], c[1], c[2], c[4], c[5], c[6], c[8], c[9], c[10], c[12], c[13], c[14],
    ];
    v.iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

// ---- load ----

/// Read a project from a `.oni` (3MF) package.
pub fn load<R: Read + Seek>(reader: R) -> Result<Project, ProjectError> {
    let mut archive = ZipArchive::new(reader).map_err(|e| ProjectError::Zip(e.to_string()))?;
    let meta_json = read_part(&mut archive, "Metadata/onislicer.json")?;
    check_schema(&meta_json)?;
    let meta: Meta =
        serde_json::from_str(&meta_json).map_err(|e| ProjectError::Json(e.to_string()))?;
    let model = read_part(&mut archive, "3D/3dmodel.model")?;
    let meshes: Vec<Arc<Mesh>> = parse_meshes(&model)?.into_iter().map(Arc::new).collect();
    drop(model);

    // Every object has a mesh, or the file is damaged. Leaving out the ones that have none would
    // look like a project that opened fine.
    let mesh_of = |(i, m): (usize, &MetaObject)| {
        let mesh = meshes.get(m.mesh.unwrap_or(i)).cloned();
        mesh.ok_or_else(|| ProjectError::Xml(format!("no mesh for \"{}\"", m.name)))
    };
    let found = meta.objects.iter().enumerate().map(mesh_of);
    let found = found.collect::<Result<Vec<_>, _>>()?;
    let objects = found
        .into_iter()
        .zip(meta.objects)
        .map(|(mesh, m)| ProjectObject {
            plate: m.plate,
            name: m.name,
            mesh,
            rotation_deg: m.rotation_deg,
            scale_pct: m.scale_pct_xyz.unwrap_or([m.scale_pct; 3]),
            scale_locked: m.scale_locked,
            position_mm: m.position_mm,
            hollow_wall_mm: m.hollow_wall_mm,
            drain_holes: m.drain_holes,
            infill: m.infill,
            support: m.support,
            support_cfg: m.support_cfg,
            support_edits: m.support_edits,
            blocked_areas: m.blocked_areas,
            locked: m.locked,
            protected_side: m.protected_side,
        })
        .map(ProjectObject::sanitized)
        .collect();

    Ok(Project {
        printer_id: meta.printer_id,
        settings: meta.settings,
        format: meta.format,
        objects,
        resin_id: meta.resin_id,
        print_profile_id: meta.print_profile_id,
        slice_name_prefix: meta.slice_name_prefix,
        plates: meta.plates,
    })
}

/// Refuse a layout this version does not know, before anything else in it can fail to parse.
fn check_schema(meta_json: &str) -> Result<(), ProjectError> {
    #[derive(Deserialize)]
    struct Head {
        schema: Schema,
    }
    let head: Head =
        serde_json::from_str(meta_json).map_err(|e| ProjectError::Json(e.to_string()))?;
    match head.schema {
        Schema::Number(n) if n <= SCHEMA => Ok(()),
        Schema::Text(t) if t == SCHEMA_SHARED => Ok(()),
        Schema::Number(_) => Err(ProjectError::Newer("needs a newer OniSlicer".into())),
        Schema::Text(t) => Err(ProjectError::Newer(t.chars().take(80).collect())),
    }
}

/// Convenience: load from a filesystem path.
pub fn load_path(path: impl AsRef<std::path::Path>) -> Result<Project, ProjectError> {
    let file = std::fs::File::open(path).map_err(|e| ProjectError::Io(e.to_string()))?;
    load(file)
}

/// Import meshes from a generic 3MF package (or our `.oni`), with `<build>` transforms
/// baked into the returned meshes (world coordinates).
pub fn import_3mf<R: Read + Seek>(reader: R) -> Result<Vec<ImportedMesh>, ProjectError> {
    let mut archive = ZipArchive::new(reader).map_err(|e| ProjectError::Zip(e.to_string()))?;
    let model = read_model_part(&mut archive)?;
    parse_3mf_objects(&model)
}

/// Convenience: import from a filesystem path.
pub fn import_3mf_path(
    path: impl AsRef<std::path::Path>,
) -> Result<Vec<ImportedMesh>, ProjectError> {
    let file = std::fs::File::open(path).map_err(|e| ProjectError::Io(e.to_string()))?;
    import_3mf(file)
}

/// Most bytes one package part may decompress to. Real model parts reach hundreds of MB for a
/// dense sculpt; the cap exists for the hostile case, a few KB of zip that inflates to terabytes
/// (a "zip bomb") and would otherwise be read straight into memory.
const MAX_PART_BYTES: u64 = 2 << 30;

fn read_part<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
) -> Result<String, ProjectError> {
    let file = archive
        .by_name(name)
        .map_err(|e| ProjectError::Zip(format!("{name}: {e}")))?;
    let too_big = || ProjectError::Zip(format!("{name}: larger than {MAX_PART_BYTES} bytes"));
    // The declared size is only a hint (the header can lie), so the read is capped as well.
    if file.size() > MAX_PART_BYTES {
        return Err(too_big());
    }
    let mut s = String::with_capacity(file.size() as usize);
    file.take(MAX_PART_BYTES + 1)
        .read_to_string(&mut s)
        .map_err(|e| ProjectError::Io(e.to_string()))?;
    if s.len() as u64 > MAX_PART_BYTES {
        return Err(too_big());
    }
    Ok(s)
}

/// Locate the 3MF model part (`3D/3dmodel.model`, or any `*.model`) and read it.
fn read_model_part<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Result<String, ProjectError> {
    // zip 9 reports names that aren't valid UTF-8 as errors; such a part can't be the model anyway.
    let names: Vec<String> = archive
        .file_names()
        .filter_map(|s| s.ok().map(|s| s.into_owned()))
        .collect();
    let model = names
        .iter()
        .find(|n| n.as_str() == "3D/3dmodel.model")
        .or_else(|| names.iter().find(|n| n.ends_with(".model")))
        .cloned()
        .ok_or_else(|| ProjectError::Zip("no 3MF model part found".into()))?;
    read_part(archive, &model)
}

/// Millimeters per unit of a 3MF `<model unit="…">` (the spec's six values; absent = millimeter).
/// `None` for anything else, which is refused rather than guessed at.
fn unit_scale(doc: &roxmltree::Document<'_>) -> Result<f32, ProjectError> {
    let unit = doc.root_element().attribute("unit").unwrap_or("millimeter");
    match unit {
        "micron" => Ok(0.001),
        "millimeter" => Ok(1.0),
        "centimeter" => Ok(10.0),
        "inch" => Ok(25.4),
        "foot" => Ok(304.8),
        "meter" => Ok(1000.0),
        other => Err(ProjectError::Xml(format!("unknown 3MF unit `{other}`"))),
    }
}

/// Parse one `<object>`'s `<mesh>` into a Mesh (local coordinates, millimeters). Triangles with a
/// non-finite or out-of-range vertex index are skipped (`f32::from_str` happily accepts "NaN" and
/// "inf", and a NaN that reaches the slicer's sorts can panic).
fn object_to_mesh(object: &roxmltree::Node<'_, '_>, mm_per_unit: f32) -> Option<Mesh> {
    let mesh_node = object
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "mesh")?;
    let mut verts: Vec<Vec3> = Vec::new();
    if let Some(vs) = mesh_node
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "vertices")
    {
        for v in vs
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "vertex")
        {
            verts.push(
                Vec3::new(attr_f32(&v, "x"), attr_f32(&v, "y"), attr_f32(&v, "z")) * mm_per_unit,
            );
        }
    }
    let mut tris = Vec::new();
    if let Some(ts) = mesh_node
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "triangles")
    {
        for t in ts
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "triangle")
        {
            push_triangle(
                &mut tris,
                &verts,
                [
                    attr_usize(&t, "v1"),
                    attr_usize(&t, "v2"),
                    attr_usize(&t, "v3"),
                ],
            );
        }
    }
    Some(Mesh::new(tris))
}

/// Add the triangle on `corners`, unless one is out of range or not finite.
fn push_triangle(tris: &mut Vec<Triangle>, verts: &[Vec3], corners: [usize; 3]) {
    let [a, b, c] = corners;
    if let (Some(va), Some(vb), Some(vc)) = (verts.get(a), verts.get(b), verts.get(c)) {
        if va.is_finite() && vb.is_finite() && vc.is_finite() {
            tris.push(Triangle::new(*va, *vb, *vc));
        }
    }
}

/// [`parse_meshes`] for a model part laid out exactly as [`write_model_xml`] writes it, line by
/// line, without building an XML tree: a sculpt's part runs to hundreds of MB and millions of
/// elements, and the tree took most of the time opening a project. `None` for anything else,
/// which then goes through the XML parser as before.
///
/// Equal to the XML parser's answer on every part it accepts: it accepts only that one layout,
/// with values made of letters, digits, `.`, `+` and `-` (which XML passes through unchanged),
/// read with the same `str::parse` and the same rules as [`object_to_mesh`].
fn parse_own_meshes(xml: &str) -> Option<Vec<Mesh>> {
    /// A value XML reads exactly as written.
    fn plain(v: &str) -> bool {
        v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
    }
    /// The values between `parts`, in a line that is exactly `parts` joined by them.
    fn values<'a, const N: usize>(line: &'a str, parts: [&str; N]) -> Option<[&'a str; N]> {
        let mut rest = line.strip_prefix(parts[0])?;
        let mut out = [""; N];
        for (i, part) in parts.iter().enumerate().skip(1) {
            let end = rest.find(part)?;
            out[i - 1] = &rest[..end];
            if !plain(out[i - 1]) {
                return None;
            }
            rest = &rest[end + part.len()..];
        }
        rest.is_empty().then_some(out)
    }
    /// The next line of `rest` (without its newline), and what follows it.
    fn line(rest: &str) -> Option<(&str, &str)> {
        rest.split_once('\n')
    }
    /// The lines of `rest` up to the line `close`, and what follows that line.
    fn block<'a>(rest: &'a str, close: &str) -> Option<(&'a str, &'a str)> {
        let close = format!("{close}\n");
        if let Some(after) = rest.strip_prefix(close.as_str()) {
            return Some(("", after));
        }
        let at = rest.find(&format!("\n{close}"))? + 1;
        Some((&rest[..at], &rest[at + close.len()..]))
    }
    /// Every line of `block` (each ending in a newline) through `each`, in order, on several
    /// threads: the same answer as one pass, sooner. `None` if any line is refused.
    fn lines<T: Send>(block: &str, each: impl Fn(&str) -> Option<T> + Sync) -> Option<Vec<T>> {
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(16);
        let mut pieces = Vec::new();
        let mut rest = block;
        while !rest.is_empty() {
            let mut at = (block.len() / threads).max(1 << 16).min(rest.len());
            at = match rest[at - 1..].find('\n') {
                Some(i) => at + i,
                None => rest.len(),
            };
            pieces.push(&rest[..at]);
            rest = &rest[at..];
        }
        let each = &each;
        let parsed: Vec<Option<Vec<T>>> = std::thread::scope(|scope| {
            let jobs: Vec<_> = pieces
                .iter()
                .map(|piece| {
                    scope.spawn(move || {
                        piece
                            .strip_suffix('\n')?
                            .split('\n')
                            .map(each)
                            .collect::<Option<Vec<T>>>()
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap_or(None)).collect()
        });
        let mut out = Vec::new();
        for piece in parsed {
            out.extend(piece?);
        }
        Some(out)
    }
    let f = |v: &str| v.parse::<f32>().unwrap_or(0.0);
    let u = |v: &str| v.parse::<usize>().unwrap_or(0);
    let mut rest = xml.strip_prefix(MODEL_HEAD)?;
    let mut meshes = Vec::new();
    loop {
        let (open, after) = line(rest)?;
        rest = after;
        if open == " </resources>" {
            break;
        }
        values(open, ["  <object id=\"", "\" type=\"model\">", ""])?;
        rest = rest.strip_prefix("   <mesh>\n    <vertices>\n")?;
        let (vertex_lines, after) = block(rest, "    </vertices>")?;
        let verts = lines(vertex_lines, |l| {
            let [x, y, z, _] = values(l, ["     <vertex x=\"", "\" y=\"", "\" z=\"", "\"/>"])?;
            Some(Vec3::new(f(x), f(y), f(z)) * 1.0)
        })?;
        rest = after.strip_prefix("    <triangles>\n")?;
        let (triangle_lines, after) = block(rest, "    </triangles>")?;
        let corners = lines(triangle_lines, |l| {
            let [a, b, c, _] = values(l, ["     <triangle v1=\"", "\" v2=\"", "\" v3=\"", "\"/>"])?;
            Some([u(a), u(b), u(c)])
        })?;
        let mut tris = Vec::with_capacity(corners.len());
        for c in corners {
            push_triangle(&mut tris, &verts, c);
        }
        rest = after.strip_prefix("   </mesh>\n  </object>\n")?;
        meshes.push(Mesh::new(tris));
    }
    rest = rest.strip_prefix(" <build>\n")?;
    loop {
        let (item, after) = line(rest)?;
        rest = after;
        if item == " </build>" {
            break;
        }
        // The transform is numbers separated by single spaces.
        let (id, transform) = item
            .strip_prefix("  <item objectid=\"")?
            .strip_suffix("\"/>")?
            .split_once("\" transform=\"")?;
        (plain(id) && transform.split(' ').all(plain)).then_some(())?;
    }
    (rest == "</model>\n").then_some(meshes)
}

fn parse_meshes(xml: &str) -> Result<Vec<Mesh>, ProjectError> {
    match parse_own_meshes(xml) {
        Some(meshes) => Ok(meshes),
        None => parse_meshes_tree(xml),
    }
}

/// [`parse_meshes`] through an XML tree: any 3MF model part.
fn parse_meshes_tree(xml: &str) -> Result<Vec<Mesh>, ProjectError> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ProjectError::Xml(e.to_string()))?;
    let scale = unit_scale(&doc)?;
    Ok(doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "object")
        .filter_map(|o| object_to_mesh(&o, scale))
        .collect())
}

/// Parse objects + `<build>` item transforms; returns meshes with their transforms baked in.
fn parse_3mf_objects(xml: &str) -> Result<Vec<ImportedMesh>, ProjectError> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ProjectError::Xml(e.to_string()))?;
    let scale = unit_scale(&doc)?;
    let mut by_id: std::collections::HashMap<u32, Mesh> = std::collections::HashMap::new();
    let mut order: Vec<u32> = Vec::new();
    for object in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "object")
    {
        if let Some(id) = object.attribute("id").and_then(|s| s.parse::<u32>().ok()) {
            if let Some(mesh) = object_to_mesh(&object, scale) {
                if !mesh.is_empty() {
                    by_id.insert(id, mesh);
                    order.push(id);
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut had_items = false;
    for item in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "item")
    {
        had_items = true;
        if let Some(oid) = item
            .attribute("objectid")
            .and_then(|s| s.parse::<u32>().ok())
        {
            if let Some(mesh) = by_id.get(&oid) {
                // The transform's translation is in model units too, so it scales with the mesh:
                // conjugating by the unit scale keeps the item where its file put it.
                let xform = item
                    .attribute("transform")
                    .map(parse_transform)
                    .unwrap_or(Mat4::IDENTITY);
                let unit = Mat4::from_scale(Vec3::splat(scale));
                let xform = unit * xform * unit.inverse();
                out.push(ImportedMesh {
                    name: format!("object {oid}"),
                    mesh: mesh.transformed(&xform),
                });
            }
        }
    }
    if !had_items {
        for id in order {
            if let Some(mesh) = by_id.remove(&id) {
                out.push(ImportedMesh {
                    name: format!("object {id}"),
                    mesh,
                });
            }
        }
    }
    Ok(out)
}

/// Parse a 3MF `transform` attribute (12 row-vector floats) into a glam matrix.
fn parse_transform(s: &str) -> Mat4 {
    let v: Vec<f32> = s
        .split_whitespace()
        .filter_map(|t| t.parse().ok())
        .collect();
    if v.len() == 12 && v.iter().all(|x| x.is_finite()) {
        Mat4::from_cols_array(&[
            v[0], v[1], v[2], 0.0, v[3], v[4], v[5], 0.0, v[6], v[7], v[8], 0.0, v[9], v[10],
            v[11], 1.0,
        ])
    } else {
        Mat4::IDENTITY
    }
}

fn attr_f32(node: &roxmltree::Node<'_, '_>, name: &str) -> f32 {
    node.attribute(name)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0)
}

fn attr_usize(node: &roxmltree::Node<'_, '_>, name: &str) -> usize {
    node.attribute(name)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_profiles::{ExposureSettings, LiftSettings};
    use oni_types::AntiAlias;
    use std::io::Cursor;

    fn sample_settings() -> PrintSettings {
        PrintSettings {
            layer_height_um: 50,
            bottom_layers: 5,
            anti_alias: AntiAlias::None,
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

    fn sample_project() -> Project {
        Project {
            printer_id: "elegoo/saturn-3-ultra".into(),
            settings: sample_settings(),
            format: FormatId::Goo,
            plates: Vec::new(),
            objects: vec![ProjectObject {
                plate: 0,
                name: "part".into(),
                mesh: Arc::new(Mesh::new(vec![
                    Triangle::new(
                        Vec3::new(0.0, 0.0, 0.0),
                        Vec3::new(2.0, 0.0, 0.0),
                        Vec3::new(0.0, 2.0, 1.0),
                    ),
                    Triangle::new(
                        Vec3::new(0.0, 0.0, 0.0),
                        Vec3::new(0.0, 2.0, 1.0),
                        Vec3::new(0.0, 0.0, 3.0),
                    ),
                ])),
                rotation_deg: [10.0, 0.0, 45.0],
                scale_pct: [120.0, 80.0, 150.0],
                scale_locked: false,
                position_mm: [50.0, 30.0, 0.0],
                hollow_wall_mm: Some(1.9),
                infill: Some(oni_geo::Infill::default()),
                drain_holes: vec![DrainHoleData {
                    through_wall: false,
                    point: [1.0, 0.5, 0.2],
                    dir: [0.0, 0.0, -1.0],
                    radius_mm: 1.5,
                    length_mm: 6.9,
                }],
                support: Some(SupportData {
                    config: SupportConfig {
                        lift_mm: 5.0,
                        ..SupportConfig::default()
                    },
                    layer_height_um: None,
                    structure: SupportStructure {
                        tips: vec![oni_geo::support::SupportTip {
                            contact: Vec3::new(1.0, 1.0, 3.0),
                            base: Vec3::new(1.0, 1.0, 2.0),
                            radius_mm: 0.15,
                            pillar_radius_mm: 0.9,
                            depth_mm: 0.25,
                            // Deliberately angled, not ZERO: a normal that round-trips as zero
                            // would silently fall back to axis-aligned burying on reload, and a
                            // zero fixture could never catch that.
                            normal: Vec3::new(0.0, 0.6, 0.8),
                            cone_mm: 0.0,
                            overloaded: false,
                        }],
                        pillars: vec![oni_geo::support::Pillar {
                            base: Vec3::new(1.0, 1.0, 0.0),
                            top: Vec3::new(1.0, 1.0, 2.0),
                            radius_mm: 0.6,
                            foot_radius_mm: 2.2,
                            on_plate: true,
                        }],
                        raft: Some(oni_geo::support::Raft::default()),
                        bridges: vec![oni_geo::support::Bridge {
                            a: Vec3::new(1.0, 1.0, 0.8),
                            b: Vec3::new(3.0, 1.0, 1.6),
                            radius_mm: 0.5,
                        }],
                        // Set so the round-trip proves the cached solids are dropped (`#[serde(skip)]`).
                        solids: vec![Mesh::new(vec![Triangle::new(Vec3::ZERO, Vec3::X, Vec3::Y)])],
                        ..Default::default()
                    },
                }),
                // The live per-object settings, deliberately different from the as-built
                // `SupportData.config` above (lift 5.0) to prove both are stored independently.
                support_cfg: Some(SupportConfig {
                    point_spacing_mm: 7.5,
                    ..SupportConfig::default()
                }),
                support_edits: SupportEdits {
                    added: vec![oni_geo::support::ManualSupport {
                        pos: Vec3::new(0.3, 0.4, 2.5),
                        strength: Some(oni_geo::support::SupportStrength::Heavy),
                        depth_mm: Some(0.35),
                        ..Default::default()
                    }],
                    removed: vec![Vec3::new(0.8, 0.8, 3.0)],
                    overrides: vec![(
                        Vec3::new(1.0, 1.0, 3.0),
                        oni_geo::support::SupportStrength::Light,
                    )],
                    depth_overrides: vec![(Vec3::new(1.0, 1.0, 3.0), 0.1)],
                    manual_only: true,
                },
                blocked_areas: vec![BlockedArea {
                    pos: Vec3::new(0.5, 0.5, 3.0),
                    out: Vec3::NEG_Z,
                    radius_mm: 2.5,
                }],
                locked: true,
                protected_side: Some(oni_geo::ProtectedSide {
                    dir: Vec3::new(0.0, -1.0, 0.0),
                    reach_deg: 50.0,
                }),
            }],
            resin_id: Some("elegoo/standard-grey".into()),
            print_profile_id: Some("elegoo/saturn-3-ultra+standard-grey-50".into()),
            slice_name_prefix: Some("alien-skull-plate-1".into()),
        }
    }

    /// Values a hostile or damaged file could carry are tamed on load instead of reaching loops.
    #[test]
    fn hostile_values_are_sanitized_on_load() {
        let mut project = sample_project();
        let o = &mut project.objects[0];
        o.scale_pct = [1e30, -5.0, 100.0];
        o.position_mm = [1e30, 0.0, 0.0];
        if let Some(sd) = o.support.as_mut() {
            sd.structure.pillars[0].base = Vec3::new(1e30, 0.0, 0.0);
            sd.config.route_around_steps = u32::MAX;
        }
        o.support_cfg = Some(SupportConfig {
            lift_mm: 1e30,
            ..SupportConfig::default()
        });
        let mut cursor = Cursor::new(Vec::new());
        save(&project, &mut cursor).unwrap();
        cursor.set_position(0);
        let o = load(cursor).unwrap().objects.remove(0);
        assert_eq!(o.scale_pct, [100_000.0, 100.0, 100.0]);
        assert_eq!(o.position_mm, [0.0; 3]);
        assert!(
            o.support.is_none(),
            "an insane stored structure is dropped, not realized"
        );
        assert!(o.support_cfg.unwrap().lift_mm <= 200.0);
    }

    /// A 3MF in inches must import at 25.4× its numbers, transform translation included.
    #[test]
    fn import_3mf_honours_the_unit() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<model unit="inch" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">
 <resources>
  <object id="1" type="model"><mesh>
   <vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices>
   <triangles><triangle v1="0" v2="1" v3="2"/></triangles>
  </mesh></object>
 </resources>
 <build><item objectid="1" transform="1 0 0 0 1 0 0 0 1 2 0 0"/></build>
</model>"#;
        let meshes = parse_3mf_objects(xml).unwrap();
        let bb = meshes[0].mesh.aabb().unwrap();
        assert!((bb.min.x - 50.8).abs() < 1e-3, "translated 2 in: {bb:?}");
        assert!((bb.max.x - 76.2).abs() < 1e-3, "1 in wide: {bb:?}");
        assert!(parse_3mf_objects(&xml.replace("inch", "furlong")).is_err());
    }

    /// A scene saved to a project file and opened again is the same scene: supports where they
    /// stood, the hollow wall, and a through-wall drain that is still through-wall (so it keeps
    /// following the wall), not frozen at the length it had when saved.
    #[test]
    fn a_scene_survives_the_project_file() {
        use oni_scene::{Command, DrainDepth, DrainHoleLocal, Editor, Placement};
        let mut e = Editor::new();
        e.set_auto_check(false);
        let placement = Placement {
            pos_mm: [40.0, 30.0, 0.0],
            rot_deg: [0.0, 0.0, 20.0],
            ..Placement::default()
        };
        let id = e
            .add_mesh("orb", oni_geo::Primitive::Sphere.build(20.0), placement)
            .unwrap();
        e.apply(Command::SetHollow(id, Some(2.5))).unwrap();
        e.apply(Command::GenerateSupports(id)).unwrap();
        for depth in [DrainDepth::ThroughWall, DrainDepth::Fixed(7.0)] {
            let hole = DrainHoleLocal {
                point: Vec3::new(0.0, 0.0, -10.0),
                dir: Vec3::Z,
                radius_mm: 1.0,
                depth,
            };
            e.apply(Command::AddDrainHole(id, hole)).unwrap();
        }
        e.set_print_grid(Some(oni_scene::PrintGrid {
            pixel_um: (100.0, 100.0),
            layer_height_um: 50,
            plate_origin_mm: glam::Vec2::ZERO,
        }));
        e.run_to_completion();
        let tips = e
            .scene()
            .get(id)
            .unwrap()
            .supports()
            .unwrap()
            .structure
            .tips
            .clone();

        let project = Project {
            objects: project_objects(e.scene()),
            ..sample_project()
        };
        // What an older build reads: the through-wall length as it stood.
        assert!((project.objects[0].drain_holes[0].length_mm - 7.5).abs() < 1e-4);
        let mut bytes = Cursor::new(Vec::new());
        save(&project, &mut bytes).unwrap();
        bytes.set_position(0);
        let loaded = load(bytes).unwrap();

        let mut f = Editor::new();
        f.set_auto_check(false);
        let ids = f.load(scene_records(loaded.objects));
        let o = f.scene().get(ids[0]).unwrap();
        assert_eq!(o.name(), "orb");
        assert_eq!(o.placement(), placement);
        assert_eq!(o.hollow_wall_mm(), Some(2.5));
        assert_eq!(o.drain_holes()[0].depth, DrainDepth::ThroughWall);
        assert_eq!(o.drain_holes()[1].depth, DrainDepth::Fixed(7.0));
        let back = &o.supports().unwrap().structure;
        assert_eq!(back.tips.len(), tips.len());
        assert!((back.tips[0].contact - tips[0].contact).length() < 1e-3);
        assert!(!back.solids.is_empty(), "realized on load");
        assert_eq!(o.supports().unwrap().layer_um, Some(50));
        f.run_to_completion();
        assert!(f.is_settled() && f.scene().get(ids[0]).unwrap().hollow_shell().is_some());
    }

    /// Plates come back with their objects and their own resin and layer height. The first
    /// plate's job also stays where a build from before plates reads it.
    #[test]
    fn plates_survive_the_project_file() {
        use oni_scene::Editor;
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let mut e = Editor::new();
        e.set_auto_check(false);
        e.set_printer(&reg, Some("elegoo/saturn-4-ultra".into()));
        e.set_resin(&reg, Some("elegoo/standard-grey".into()));
        e.set_layer_height(&reg, 50);
        let cube = || Arc::new(oni_geo::Primitive::Cube.build(10.0));
        e.add_mesh("a", cube(), Default::default()).unwrap();
        e.add_plate().unwrap();
        e.add_plate().unwrap();
        e.set_layer_height(&reg, 30);
        e.add_mesh("c", cube(), Default::default()).unwrap();

        let project = project_from_editor(&e, &reg, None).unwrap();
        assert_eq!(project.settings.layer_height_um, 50, "the first plate's");
        let mut bytes = Cursor::new(Vec::new());
        save(&project, &mut bytes).unwrap();
        bytes.set_position(0);
        let loaded = load(bytes).unwrap();
        let jobs = print_jobs(&loaded, &reg);

        let mut f = Editor::new();
        f.set_auto_check(false);
        f.load_plates(jobs.len(), scene_records(loaded.objects.clone()));
        f.load_jobs(&reg, jobs);
        assert_eq!(f.plate_jobs(), e.plate_jobs());
        let plates = f.scene().plates().to_vec();
        assert_eq!(plates.len(), 3);
        assert_eq!(f.scene().on_plate(plates[0]).count(), 1);
        assert_eq!(f.scene().on_plate(plates[1]).count(), 0);
        assert_eq!(f.scene().on_plate(plates[2]).next().unwrap().name(), "c");
        assert!(!f.has_unsaved_changes());

        // A file from before plates is one plate, with the job it always had.
        let old = Project {
            plates: Vec::new(),
            ..loaded
        };
        assert_eq!(print_jobs(&old, &reg), vec![print_job(&old, &reg)]);
    }

    /// The job comes back from the file as the same printer, bottle and layer height.
    #[test]
    fn the_print_job_survives_the_project_file() {
        use oni_scene::Editor;
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let mut e = Editor::new();
        e.set_printer(&reg, Some("elegoo/saturn-4-ultra".into()));
        e.set_resin(&reg, Some("elegoo/standard-grey".into()));
        e.set_layer_height(&reg, 35);
        let project = project_from_scene(e.scene(), &e.resolved_job(&reg).unwrap(), None);
        assert_eq!(
            project.resin_id.as_deref(),
            Some("elegoo/standard-grey-saturn4ultra-35"),
            "older builds read this as the resin profile to select"
        );
        let mut bytes = Cursor::new(Vec::new());
        save(&project, &mut bytes).unwrap();
        bytes.set_position(0);
        let job = print_job(&load(bytes).unwrap(), &reg);
        assert_eq!(&job, e.job());

        // A resin this install does not have: say so, do not substitute.
        let mut foreign = project;
        foreign.resin_id = Some("acme/mystery-resin".into());
        let job = print_job(&foreign, &reg);
        assert_eq!(job.resin, None);
        assert_eq!(job.layer_height_um, 35);

        // A project saved with one of the estimated 35 µm rows that are no longer shipped
        // still finds its bottle; loading it into an editor then moves to a height it has.
        for (old_row, bottle) in [
            ("sunlu/abs-like-grey-35", "sunlu/abs-like-grey"),
            ("sirayatech/blu-35", "sirayatech/blu"),
        ] {
            assert!(reg.resin(old_row).is_none(), "{old_row} is gone");
            foreign.resin_id = Some(old_row.into());
            let job = print_job(&foreign, &reg);
            assert_eq!(job.resin.as_ref().map(|r| r.0.as_str()), Some(bottle));
            assert_eq!(job.layer_height_um, 35);
            let mut e = Editor::new();
            e.load_job(&reg, job);
            assert_eq!(e.job().layer_height_um, 30, "the nearest it has");
            assert!(e.resolved_job(&reg).is_ok());
        }
    }

    /// A project from 0.3.0 does not bring back the `.goo` that a Mars 3 cannot read, while a
    /// format somebody chose stays.
    #[test]
    fn an_old_project_gets_the_corrected_elegoo_format() {
        let reg = oni_profiles::ProfileRegistry::with_bundled();
        let format_of = |printer: &str, format| {
            let project = Project {
                printer_id: printer.into(),
                format,
                ..sample_project()
            };
            print_job(&project, &reg).format
        };
        for id in [
            "elegoo/mars-3",
            "elegoo/mars-3-pro",
            "elegoo/saturn-2",
            "elegoo/jupiter",
        ] {
            assert!(reg.printer(id).is_some(), "{id}");
            assert_eq!(format_of(id, FormatId::Goo), None, "{id}");
            assert_eq!(format_of(id, FormatId::Ctb), Some(FormatId::Ctb), "{id}");
        }
        assert_eq!(
            format_of("elegoo/saturn-4-ultra", FormatId::CtbEncrypted),
            Some(FormatId::CtbEncrypted)
        );
    }

    #[test]
    fn project_roundtrips() {
        let project = sample_project();
        let mut cursor = Cursor::new(Vec::new());
        save(&project, &mut cursor).unwrap();
        let bytes = cursor.into_inner();
        assert!(!bytes.is_empty());

        let loaded = load(Cursor::new(bytes)).unwrap();
        assert_eq!(loaded.printer_id, "elegoo/saturn-3-ultra");
        assert_eq!(loaded.format, FormatId::Goo);
        assert_eq!(loaded.objects.len(), 1);
        let o = &loaded.objects[0];
        assert_eq!(o.name, "part");
        assert_eq!(o.blocked_areas, sample_project().objects[0].blocked_areas);
        let side = o.protected_side.expect("the protected side round-trips");
        assert_eq!(
            (side.dir, side.reach_deg),
            (Vec3::new(0.0, -1.0, 0.0), 50.0)
        );
        assert_eq!(o.mesh.triangle_count(), 2);
        assert!((o.scale_pct[0] - 120.0).abs() < 1e-3);
        assert!((o.scale_pct[1] - 80.0).abs() < 1e-3);
        assert!((o.scale_pct[2] - 150.0).abs() < 1e-3);
        assert!(!o.scale_locked, "the aspect-ratio lock round-trips");
        assert!((o.position_mm[0] - 50.0).abs() < 1e-3);
        assert!((o.rotation_deg[2] - 45.0).abs() < 1e-3);
        assert_eq!(o.hollow_wall_mm, Some(1.9));
        assert_eq!(
            o.infill,
            Some(oni_geo::Infill::default()),
            "the cavity lattice round-trips"
        );
        assert_eq!(o.drain_holes.len(), 1);
        assert!((o.drain_holes[0].radius_mm - 1.5).abs() < 1e-3);
        assert!((o.drain_holes[0].point[0] - 1.0).abs() < 1e-3);
        // Supports persist as the resolved set; the realized mesh is dropped (rebuilt on load).
        let sup = o.support.as_ref().expect("supports persisted");
        assert_eq!(sup.structure.pillars.len(), 1);
        assert!(sup.structure.pillars[0].on_plate);
        assert!((sup.config.lift_mm - 5.0).abs() < 1e-3);
        assert!(sup.structure.raft.is_some());
        assert!(
            sup.structure.solids.is_empty(),
            "solids must be #[serde(skip)] — not stored, rebuilt on load"
        );
        // Braces are part of the persisted resolved set (their solids rebuild via `realize`).
        assert_eq!(sup.structure.bridges.len(), 1);
        assert!((sup.structure.bridges[0].radius_mm - 0.5).abs() < 1e-6);
        // The live per-object settings round-trip independently of the as-built snapshot.
        let live = o
            .support_cfg
            .as_ref()
            .expect("per-object settings persisted");
        assert!((live.point_spacing_mm - 7.5).abs() < 1e-6);
        assert!(
            (live.point_spacing_mm - sup.config.point_spacing_mm).abs() > 1.0,
            "live vs as-built stay distinct"
        );
        // Per-support radii + manual edits round-trip verbatim.
        assert!((sup.structure.tips[0].pillar_radius_mm - 0.9).abs() < 1e-6);
        assert!((sup.structure.pillars[0].foot_radius_mm - 2.2).abs() < 1e-6);
        assert_eq!(o.support_edits.added.len(), 1);
        assert_eq!(
            o.support_edits.added[0].strength,
            Some(oni_geo::support::SupportStrength::Heavy)
        );
        assert_eq!(o.support_edits.removed.len(), 1);
        assert_eq!(o.support_edits.overrides.len(), 1);
        assert_eq!(
            o.support_edits.overrides[0].1,
            oni_geo::support::SupportStrength::Light
        );
        assert!(o.support_edits.manual_only);
        assert!(o.locked, "lock state round-trips");
        assert_eq!(loaded.resin_id.as_deref(), Some("elegoo/standard-grey"));
        assert_eq!(
            loaded.print_profile_id.as_deref(),
            Some("elegoo/saturn-3-ultra+standard-grey-50")
        );
        assert_eq!(
            loaded.slice_name_prefix.as_deref(),
            Some("alien-skull-plate-1"),
            "the export filename prefix round-trips",
        );
    }

    fn saved(p: &Project) -> Vec<u8> {
        let mut buf = Vec::new();
        save(p, Cursor::new(&mut buf)).expect("save");
        buf
    }

    /// `n` objects with one mesh between them, around one with a mesh of its own.
    fn project_with_copies(n: usize) -> Project {
        let mut p = awkward_project();
        p.objects.reverse();
        for i in 0..n {
            let mut copy = p.objects[0].clone();
            copy.name = format!("part {}", i + 2);
            copy.position_mm[0] += 30.0 * (i + 1) as f32;
            p.objects.push(copy);
        }
        p
    }

    /// Copies are stored once, come back as the same objects in the same order, and share their
    /// mesh again. Another program sees every copy where it stands.
    #[test]
    fn a_shared_mesh_is_stored_once() {
        let p = project_with_copies(20);
        let xml = model_xml(&p);
        assert_eq!(xml.matches("<mesh>").count(), 2);
        assert_eq!(xml.matches("<item ").count(), 22);
        assert_eq!(
            mesh_bits(&parse_own_meshes(&xml).expect("read fast")),
            mesh_bits(&parse_meshes_tree(&xml).unwrap())
        );
        let bytes = saved(&p);
        let loaded = load(Cursor::new(&bytes)).unwrap();
        assert_eq!(loaded.objects.len(), p.objects.len());
        for (a, b) in p.objects.iter().zip(&loaded.objects) {
            assert_eq!((&a.name, a.position_mm), (&b.name, b.position_mm));
        }
        assert_eq!(loaded.objects[0].mesh, p.objects[0].mesh);
        assert_eq!(distinct_meshes(&loaded).1, distinct_meshes(&p).1);
        // Written again, it is the same file.
        assert_eq!(model_xml(&loaded).matches("<mesh>").count(), 2);

        let imported = import_3mf(Cursor::new(&bytes)).unwrap();
        assert_eq!(imported.len(), 22);
        let left = |i: usize| imported[i].mesh.aabb().unwrap().min.x;
        assert!((left(3) - left(2) - 30.0).abs() < 1e-3);
    }

    /// Without copies the file is what it always was, so older versions open it. With copies they
    /// refuse it and say why; they would drop the copies otherwise.
    #[test]
    fn older_versions_open_or_refuse_but_never_drop_objects() {
        #[derive(Deserialize)]
        struct Old {
            #[allow(dead_code)]
            schema: u32,
        }
        let json = |p: &Project| {
            let mut archive = ZipArchive::new(Cursor::new(saved(p))).unwrap();
            read_part(&mut archive, "Metadata/onislicer.json").unwrap()
        };
        let plain = json(&awkward_project());
        assert!(serde_json::from_str::<Old>(&plain).is_ok());
        assert!(!plain.contains("\"mesh\""));
        let refused = serde_json::from_str::<Old>(&json(&project_with_copies(1)));
        let why = refused.err().expect("refused").to_string();
        assert!(why.contains("needs OniSlicer 0.4.0 or newer"), "{why}");
    }

    /// The same for this version and what comes after it, and for a file with a mesh missing.
    #[test]
    fn unknown_layouts_and_missing_meshes_are_refused() {
        let why = |schema: &str| check_schema(&format!("{{\"schema\": {schema}, \"new\": 1}}"));
        assert!(why("1").is_ok() && why("2").is_ok());
        assert!(matches!(why("3"), Err(ProjectError::Newer(_))));
        assert_eq!(
            why("\"needs OniSlicer 9.0.0 or newer\"")
                .unwrap_err()
                .to_string(),
            "this project needs OniSlicer 9.0.0 or newer"
        );

        // A package whose model part has fewer meshes than there are objects.
        let p = project_with_copies(1);
        for objects in [&p.objects[..1], &p.objects[..0]] {
            let mut less = p.clone();
            less.objects = objects.to_vec();
            let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
            let opts = SimpleFileOptions::default();
            write_part(
                &mut zip,
                "3D/3dmodel.model",
                model_xml(&less).as_bytes(),
                opts,
            )
            .unwrap();
            let json = serde_json::to_string(&Meta::from_project(&p)).unwrap();
            write_part(&mut zip, "Metadata/onislicer.json", json.as_bytes(), opts).unwrap();
            assert!(matches!(
                load(zip.finish().unwrap()),
                Err(ProjectError::Xml(_))
            ));
        }
    }

    /// What is too large to be read is not written.
    #[test]
    fn a_part_that_could_not_be_read_back_is_not_written() {
        let mut out = Vec::new();
        let mut w = Capped {
            to: &mut out,
            left: 5,
        };
        w.write_all(b"12345").unwrap();
        let e = w.write_all(b"6").unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::FileTooLarge);
        assert_eq!(out, b"12345");
    }

    /// Projects written before the filename prefix existed must still load, with
    /// the field simply absent — the app then falls back to its default.
    #[test]
    fn slice_name_prefix_is_optional_in_older_projects() {
        let mut p = sample_project();
        p.slice_name_prefix = None;
        let mut buf = Vec::new();
        save(&p, std::io::Cursor::new(&mut buf)).expect("save");
        let loaded = load(std::io::Cursor::new(&buf)).expect("load");
        assert_eq!(loaded.slice_name_prefix, None);
    }

    /// A file written before per-axis scaling has no `scale_pct_xyz` and no `scale_locked`: the
    /// single legacy factor must expand to all three axes, and the object must come back **locked**
    /// (it was uniform by construction, so an unlocked default would invite a distorting drag).
    #[test]
    fn legacy_uniform_scale_loads_as_locked_per_axis() {
        let legacy = r#"{
            "name": "part",
            "rotation_deg": [0.0, 0.0, 0.0],
            "scale_pct": 140.0,
            "position_mm": [10.0, 20.0, 0.0]
        }"#;
        let m: MetaObject = serde_json::from_str(legacy).expect("legacy object parses");
        assert_eq!(m.scale_pct_xyz, None);
        let scale = m.scale_pct_xyz.unwrap_or([m.scale_pct; 3]);
        assert_eq!(scale, [140.0, 140.0, 140.0]);
        assert!(m.scale_locked, "legacy objects default to a locked ratio");
    }

    /// The legacy `scale_pct` field keeps being written, so an older build can still open a project
    /// saved by this one (it applies the X factor uniformly rather than failing to parse).
    #[test]
    fn per_axis_scale_still_writes_the_legacy_field() {
        let project = sample_project();
        let mut cursor = Cursor::new(Vec::new());
        save(&project, &mut cursor).unwrap();
        let mut archive = ZipArchive::new(Cursor::new(cursor.into_inner())).unwrap();
        let json = read_part(&mut archive, "Metadata/onislicer.json").unwrap();
        let meta: Meta = serde_json::from_str(&json).unwrap();
        assert!((meta.objects[0].scale_pct - 120.0).abs() < 1e-3);
        assert_eq!(meta.objects[0].scale_pct_xyz, Some([120.0, 80.0, 150.0]));
    }

    #[test]
    fn import_3mf_bakes_build_transform() {
        let project = sample_project();
        let mut cursor = Cursor::new(Vec::new());
        save(&project, &mut cursor).unwrap();

        let imported = import_3mf(Cursor::new(cursor.into_inner())).unwrap();
        assert_eq!(imported.len(), 1);
        let mesh = &imported[0].mesh;
        assert_eq!(mesh.triangle_count(), 2);

        // The object sits at position_mm=[50,30,0]; with the build transform baked in,
        // the imported mesh must live around there rather than at the origin.
        let bb = mesh.aabb().expect("non-empty mesh");
        let c = bb.center();
        assert!(c.x > 30.0, "expected baked X near 50, got {}", c.x);
        assert!(c.y > 10.0, "expected baked Y near 30, got {}", c.y);
    }

    /// Triangles as bits, so -0.0 and NaN compare as stored.
    fn mesh_bits(meshes: &[Mesh]) -> Vec<Vec<[u32; 9]>> {
        meshes
            .iter()
            .map(|m| {
                m.triangles
                    .iter()
                    .map(|t| {
                        let [a, b, c] = t.vertices;
                        [a.x, a.y, a.z, b.x, b.y, b.z, c.x, c.y, c.z].map(f32::to_bits)
                    })
                    .collect()
            })
            .collect()
    }

    fn model_xml(project: &Project) -> String {
        let mut out = Vec::new();
        write_model_xml(project, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    /// A project whose meshes hold the awkward values: signed zeros, the smallest subnormal,
    /// extremes, infinities and NaN (dropped on reading, either way), shared and repeated corners.
    fn awkward_project() -> Project {
        let mut p = sample_project();
        let odd = [
            0.0,
            -0.0,
            f32::from_bits(1),
            f32::MAX,
            f32::MIN,
            1e-7,
            123456.79,
            -2.5,
            f32::INFINITY,
            f32::NAN,
        ];
        let mut tris = Vec::new();
        for (i, &a) in odd.iter().enumerate() {
            for &b in &odd[i..] {
                tris.push(Triangle::new(
                    Vec3::new(a, b, 1.0),
                    Vec3::new(b, a, 1.0),
                    Vec3::new(a, a, b),
                ));
            }
        }
        tris.push(tris[0]);
        p.objects[0].mesh = Arc::new(Mesh::new(tris));
        let mut second = p.objects[0].clone();
        second.mesh = sample_project().objects[0].mesh.clone();
        p.objects.push(second);
        p
    }

    /// The line reader gives what the XML tree gives on every part we write, and the mesh read
    /// back is the one written, bit for bit.
    #[test]
    fn own_parts_read_fast_and_exactly() {
        for project in [sample_project(), awkward_project()] {
            let xml = model_xml(&project);
            let fast = parse_own_meshes(&xml).expect("our own layout is recognised");
            let tree = parse_meshes_tree(&xml).unwrap();
            assert_eq!(mesh_bits(&fast), mesh_bits(&tree));
            // Written meshes come back whole, minus triangles with a corner that is not finite.
            let finite: Vec<Mesh> = project
                .objects
                .iter()
                .map(|o| {
                    Mesh::new(
                        o.mesh
                            .triangles
                            .iter()
                            .filter(|t| t.vertices.iter().all(|v| v.is_finite()))
                            .copied()
                            .collect(),
                    )
                })
                .collect();
            assert_eq!(mesh_bits(&fast), mesh_bits(&finite));
        }
    }

    /// A part big enough to be read in many pieces reads the same as through the tree.
    #[test]
    fn big_parts_read_in_pieces_exactly() {
        let mut project = sample_project();
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 40) as f32 / 1e3 - 8000.0
        };
        let tris = (0..60_000)
            .map(|_| {
                let mut v = || Vec3::new(next(), next(), next());
                Triangle::new(v(), v(), v())
            })
            .collect();
        project.objects[0].mesh = Arc::new(Mesh::new(tris));
        let xml = model_xml(&project);
        assert!(xml.len() > 16 << 16, "spans many pieces");
        let fast = parse_own_meshes(&xml).expect("recognised");
        assert_eq!(
            mesh_bits(&fast),
            mesh_bits(&parse_meshes_tree(&xml).unwrap())
        );
        assert_eq!(
            mesh_bits(&fast),
            mesh_bits(&[(*project.objects[0].mesh).clone()])
        );
    }

    /// The layout written before vertices were shared (three per triangle) reads the same way.
    #[test]
    fn parts_with_a_vertex_per_corner_read_fast_and_exactly() {
        let project = awkward_project();
        let mut xml = String::from(MODEL_HEAD);
        for (i, o) in project.objects.iter().enumerate() {
            xml += &format!(
                "  <object id=\"{}\" type=\"model\">\n   <mesh>\n    <vertices>\n",
                i + 1
            );
            for t in &o.mesh.triangles {
                for v in t.vertices {
                    xml += &format!("     <vertex x=\"{}\" y=\"{}\" z=\"{}\"/>\n", v.x, v.y, v.z);
                }
            }
            xml += "    </vertices>\n    <triangles>\n";
            for k in 0..o.mesh.triangles.len() {
                let b = k * 3;
                xml += &format!(
                    "     <triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>\n",
                    b,
                    b + 1,
                    b + 2
                );
            }
            xml += "    </triangles>\n   </mesh>\n  </object>\n";
        }
        xml += " </resources>\n <build>\n  <item objectid=\"1\" transform=\"1 0 0 0 1 0 0 0 1 0 0 0\"/>\n </build>\n</model>\n";
        let fast = parse_own_meshes(&xml).expect("recognised");
        assert_eq!(
            mesh_bits(&fast),
            mesh_bits(&parse_meshes_tree(&xml).unwrap())
        );
    }

    /// Anything but our exact layout is left to the XML tree, which reads it as before.
    #[test]
    fn other_parts_go_through_the_xml_tree() {
        let xml = model_xml(&awkward_project());
        let first_vertex = xml.find("<vertex x=\"").unwrap() + "<vertex x=\"".len();
        let variants = [
            // An entity in a value: "&#49;" is "1".
            format!("{}&#49;{}", &xml[..first_vertex], &xml[first_vertex + 1..]),
            xml.replace("<vertex x=", "<vertex  x="),
            xml.replace("\n", "\r\n"),
            xml.replace(" <build>", " <!-- note -->\n <build>"),
            xml.replace("unit=\"millimeter\"", "unit=\"inch\""),
            xml.replace("v3=", "v4="),
            xml.replace("</model>\n", "</model>\n\n"),
            xml[..xml.len() / 2].to_string(),
            xml.replace("<triangles>", "<triangles color=\"red\">"),
        ];
        for v in &variants {
            assert!(parse_own_meshes(v).is_none(), "not our exact layout");
            match (parse_meshes(v), parse_meshes_tree(v)) {
                (Ok(a), Ok(b)) => assert_eq!(mesh_bits(&a), mesh_bits(&b)),
                (Err(_), Err(_)) => {}
                (a, b) => panic!("differ: {:?} vs {:?}", a.is_ok(), b.is_ok()),
            }
        }
    }

    /// Where saving and opening a heavy project spend their time: `ONI_PROJECT_STL=path
    /// ONI_PERF_DIR=dir cargo test --release -p oni-project project_phases -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore]
    fn project_phases() {
        let stl = std::env::var("ONI_PROJECT_STL").expect("ONI_PROJECT_STL");
        let dir = std::env::var_os("ONI_PERF_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
        let mesh = oni_geo::load_stl_bytes(&std::fs::read(stl).unwrap()).unwrap();
        let mut project = sample_project();
        project.objects[0].mesh = Arc::new(mesh);
        project.objects[0].support = None;
        let path = dir.join("phases.oni");
        let t = std::time::Instant::now();
        save_path(&project, &path).unwrap();
        println!(
            "save {:.0} ms, {:.0} MB",
            ms(t),
            std::fs::metadata(&path).unwrap().len() as f64 / 1e6
        );
        let t = std::time::Instant::now();
        let mut archive = ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
        let model = read_part(&mut archive, "3D/3dmodel.model").unwrap();
        println!(
            "inflate {:.0} ms, {:.0} MB of XML",
            ms(t),
            model.len() as f64 / 1e6
        );
        let t = std::time::Instant::now();
        let fast = parse_own_meshes(&model).unwrap();
        println!("line reader {:.0} ms", ms(t));
        drop(fast);
        let t = std::time::Instant::now();
        let (points, _) = project.objects[0].mesh.indexed();
        println!("indexed {:.0} ms ({} points)", ms(t), points.len());
        let t = std::time::Instant::now();
        let mut sink = std::io::BufWriter::new(std::io::sink());
        write_model_xml(&project, &mut sink).unwrap();
        println!("model xml to nowhere {:.0} ms", ms(t));
        let t = std::time::Instant::now();
        let doc = roxmltree::Document::parse(&model).unwrap();
        println!("xml tree {:.0} ms", ms(t));
        let t = std::time::Instant::now();
        let n: usize = doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "object")
            .filter_map(|o| object_to_mesh(&o, 1.0))
            .map(|m| m.triangles.len())
            .sum();
        println!("meshes from the tree {:.0} ms ({n} triangles)", ms(t));
        drop(doc);
        let t = std::time::Instant::now();
        let loaded = load_path(&path).unwrap();
        println!("load_path {:.0} ms", ms(t));
        assert_eq!(
            loaded.objects[0].mesh.triangles,
            project.objects[0].mesh.triangles
        );
        let _ = std::fs::remove_file(&path);
    }
}
