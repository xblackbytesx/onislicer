// SPDX-License-Identifier: AGPL-3.0-or-later
//! Application state and the frame.
//!
//! The UI never changes the document directly. Panels and the viewport push [`Act`]s; the frame
//! applies them in order once the UI has been built. That keeps every edit on one path (so undo,
//! unsaved changes and background work cannot be bypassed) and keeps UI code free of borrows on
//! the document it is drawing.

use crate::camera::{Camera, ViewPreset};
use crate::gizmo::{Drag, Mode};
use crate::render::Renderer;
use crate::sliced::{SliceReport, SlicedPlate};
use crate::tools::{SidePick, Tool};
use crate::workers::Workers;
use glam::Vec3;
use oni_core::{CancelToken, JobConfig, SliceOutcome};
use oni_geo::{Mesh, Primitive};
use oni_profiles::{ProfileId, ProfileRegistry, Resin};
use oni_scene::{
    Command, Delivery, Editor, IslandReport, ObjectId, OrientQuality, Placement, PlateId,
    ResolvedJob, SavePoint,
};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

/// Plate assumed while no printer is chosen (mm).
const DEFAULT_PLATE: Vec3 = Vec3::new(218.0, 122.0, 220.0);
/// Seconds a camera transition takes.
const FLY_SECONDS: f64 = 0.2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Layout,
    Prepare,
    Export,
}

impl Stage {
    pub const ALL: [Stage; 3] = [Stage::Layout, Stage::Prepare, Stage::Export];
    pub fn label(self) -> &'static str {
        match self {
            Stage::Layout => "Layout",
            Stage::Prepare => "Prepare",
            Stage::Export => "Export",
        }
    }
}

/// Something the user asked for this frame.
pub enum Act {
    Cmd(Command),
    /// Open / close a transaction around a drag.
    Begin,
    Commit,
    Select(Option<ObjectId>),
    AddModelDialog,
    AddPrimitive(Primitive),
    /// Our mascot, to try things with.
    AddSculpt(crate::sculpts::Sculpt),
    Arrange,
    Orient(ObjectId),
    /// Drill holes where its hollows need them.
    SuggestDrains(ObjectId),
    Repair(ObjectId),
    Undo,
    Redo,
    New,
    Open,
    Save,
    SaveAs,
    SetPrinter(Option<ProfileId>),
    SetResin(Option<ProfileId>),
    SetLayerHeight(u32),
    FocusIssue(usize),
    View(ViewPreset),
    FrameAll,
    FrameSelection,
    Slice,
    /// Slice every plate with something on it, each to its own file in one folder.
    SliceAll,
    CancelSlice,
    /// Show the layers of the slice that is running, as they are made.
    FollowSlice,
    CloseSliceReport,
    /// Open the layers of what was just sliced.
    ViewSliced,
    /// Go to an island the slice found: which plate of the report, which of its islands.
    ShowSlicedIsland(usize, usize),
    /// Go to the first resin trap on a plate.
    ShowTrap(PlateId),
    /// Go to the first collision on a plate.
    ShowCollision(PlateId),
    SetTool(Tool),
    /// Work on this plate.
    SetPlate(PlateId),
    /// Add an empty plate and work on it.
    AddPlate,
    RemovePlate(PlateId),
    MoveToPlate(ObjectId, PlateId),
    /// Add a plate and move the object onto it, as one step, and work on that plate.
    MoveToNewPlate(ObjectId),
    /// Move the cut (and the layer shown in the layer view) up or down by this many layers.
    StepLayer(i32),
    /// Save these as the user's own settings for the resin, printer and layer height in use
    /// (the layer height is the one the settings carry).
    SaveSettings(oni_profiles::PrintSettings, oni_profiles::Provenance),
    /// Remove the user's own settings in use, going back to the row they stood in for.
    ResetSettings,
    SetFormat(Option<oni_types::FormatId>),
    /// The user chose these in a file dialog.
    Picked(Asked, Vec<PathBuf>),
    /// Choose a tool on the rail of the Layout or the Prepare stage.
    LayoutTool(crate::tools::LayoutTool),
    PrepareTool(crate::tools::PrepareTool),
    /// Focus mode on or off: nothing but the view, the menu and the status line.
    Focus(bool),
    /// Turn the view to look from this direction (the view cube).
    ViewFrom(Vec3),
    /// Start or stop choosing a side: the next click on a model marks it, or puts it down.
    PickSide(Option<SidePick>),
    /// Turn `object` so that the face at world `point`, looking along `normal`, lies on the plate.
    PlaceOnFace {
        object: ObjectId,
        point: Vec3,
        normal: Vec3,
    },
    Mirror(ObjectId, oni_scene::MirrorAxis),
    /// Add this many copies beside the object, as far as there is room.
    Duplicate(ObjectId, usize),
    /// Add a plate with a copy of the object on it, in the same place.
    DuplicateToNewPlate(ObjectId),
    /// Mark the side of `object` that faces along world `normal` as the one to protect.
    Protect {
        object: ObjectId,
        normal: Vec3,
    },
    /// Play the print back layer by layer.
    Simulate,
    StopSimulation,
    /// Play or pause the simulator.
    ToggleSimulation,
    SetPrefs(Prefs),
    /// Check the plate now (with automatic checks off).
    CheckNow,
    /// List the suction cups too small to matter as well, or leave them out again.
    ShowSmallCups(bool),
    /// The user's name, vendor, density and price for a resin bottle.
    SetBottleDetails(oni_profiles::BottleDetails),
    /// A resin of the user's own, starting from the settings of `template`.
    AddBottle {
        name: String,
        template: ProfileId,
    },
    RemoveBottle(ProfileId),
    ExportBottle(ProfileId),
    /// Save a printer as the user's: a changed bundled one, or one of their own.
    SavePrinter(Box<oni_profiles::PrinterProfile>),
    ResetPrinter(ProfileId),
    AddPrinter {
        name: String,
        template: ProfileId,
    },
    RemovePrinter(ProfileId),
    ExportPrinter(ProfileId),
    ImportProfiles,
    /// The user has seen what is wrong with the plate and wants the file anyway.
    SliceAnyway,
    /// Do the usual thing about the issue at this index: support an island, open a void.
    FixIssue(usize),
    /// Select the support whose contact is at this world point, in the selected object.
    SelectSupport(Option<Vec3>),
    RemoveSupport,
    TuneSupport(crate::tools::Tune),
    /// A click on an object's surface while a Prepare tool is active.
    ToolClick {
        object: ObjectId,
        point: Vec3,
        normal: Vec3,
    },
    OpenPath(PathBuf),
    /// Generate supports for an object, automatic ones included.
    Generate(ObjectId),
    /// Make the supports on this plate again that were made for another layer height.
    RegenerateForLayers,
    Quit,
}

/// The start of a suggested file name when the user has typed none and there is one plate.
/// With several, each plate's own (`plate-2`). The name field stays empty until the user types
/// one, showing this as its placeholder, so it never claims a plate it is not.
pub const DEFAULT_NAME_PREFIX: &str = "plate-1";

/// A duration for a file name: no spaces, minutes zero-padded so similar prints line up
/// (`12h03m`, `45m`), and never `0m`.
fn compact_duration(seconds: f32) -> String {
    let s = seconds.max(0.0).round() as u64;
    let (h, m) = (s / 3600, (s % 3600) / 60);
    if h > 0 {
        format!("{h}h{m:02}m")
    } else {
        format!("{}m", m.max(1))
    }
}

/// The suggested name of a sliced file: prefix, printer, resin, layer height and print time, so
/// a file found months later still says what it is for. `plate-1_saturn4ultra12k_
/// sunlu-abs-black_50um_12h03m.goo`. The prefix is typed by hand, so it is made path-safe.
pub fn output_name(
    prefix: &str,
    printer: &str,
    resin: &str,
    layer_height_um: u32,
    seconds: f32,
    ext: &str,
) -> String {
    let prefix = oni_profiles::slugify(prefix);
    let mut parts = vec![if prefix.is_empty() {
        DEFAULT_NAME_PREFIX.to_string()
    } else {
        prefix
    }];
    parts.extend(
        [printer, resin]
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    );
    parts.push(format!("{layer_height_um}um"));
    if seconds >= 1.0 {
        parts.push(compact_duration(seconds));
    }
    format!("{}.{ext}", parts.join("_"))
}

/// What a file dialog was opened for. The dialog runs on its own thread, so the window keeps
/// drawing and answering the system while it is open; the answer comes back as [`Act::Picked`].
pub enum Asked {
    /// Models to add to the plate.
    Models,
    OpenProject,
    SaveProject,
    /// Where to write this plate's sliced file.
    Slice(PlateId),
    /// The folder to write every plate's sliced file to.
    SliceAll,
    /// Where to write this text (an exported profile).
    ExportText(String),
    ImportProfiles,
}

/// How the app behaves, as the user set it. Kept between sessions.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Dragging up tilts the view the other way.
    pub invert_orbit_y: bool,
    /// Scrolling zooms the other way.
    pub invert_zoom: bool,
    /// How hard auto-orient looks for the best orientation.
    pub orient_quality: OrientQuality,
    /// Check for islands, traps, suction cups and collisions after every change. Off: only when asked. A slice
    /// looks for islands either way.
    pub auto_check: bool,
    /// Open the layer view on every slice and follow it through the layers.
    pub follow_slice: bool,
    /// Open the most recent project when the app starts.
    pub reopen_last: bool,
    /// The left (tools) and right (objects and issues) panels folded away to a strip.
    pub left_collapsed: bool,
    pub right_collapsed: bool,
    /// When not opening it outright: offer the most recent project, quietly, on an empty plate.
    pub offer_last: bool,
    /// Seconds the simulator takes to play a whole print.
    pub sim_play_seconds: f32,
    /// Shade the 3D view with a key light, sky light and a rim around the selection. Off:
    /// the plain light from the eye.
    pub soft_shading: bool,
    /// Show frame times and what the 3D view draws, in its corner: for measuring, not for use.
    pub show_frame_stats: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            invert_orbit_y: false,
            invert_zoom: false,
            orient_quality: OrientQuality::Balanced,
            auto_check: true,
            follow_slice: true,
            reopen_last: false,
            left_collapsed: false,
            right_collapsed: false,
            offer_last: true,
            sim_play_seconds: 60.0,
            soft_shading: true,
            show_frame_stats: false,
        }
    }
}

/// What the unsaved-changes prompt is holding back.
pub enum Pending {
    New,
    Open,
    OpenPath(PathBuf),
    Quit,
}

/// Something wrong with what will print, with where it is.
#[derive(Clone)]
pub struct Issue {
    pub object: ObjectId,
    pub kind: IssueKind,
    /// World position to look at (mm).
    pub pos: Vec3,
    /// World box of the void, for traps and cups.
    pub bounds: Option<(Vec3, Vec3)>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum IssueKind {
    /// A point the support generator wanted to hold but could not reach.
    Unreached,
    /// A support the peel is estimated to pull harder than it is good for.
    Overloaded,
    Island {
        layer: Option<u32>,
        area_mm2: Option<f32>,
    },
    Trap {
        volume_mm3: f32,
    },
    /// It runs into this other object. The issue is at the place where they first meet.
    Collision {
        with: ObjectId,
    },
    Cup {
        area_mm2: f32,
    },
    /// It stands on this little (mm²) for what `layer` pulls with (mm²), and may come loose.
    WeakBase {
        area_mm2: f32,
        layer: u32,
        layer_area_mm2: f32,
    },
}

/// Something to know before slicing.
#[derive(Debug, Clone, PartialEq)]
pub struct Concern {
    pub text: String,
    /// It cannot be printed like this at all, so there is no slicing anyway.
    pub blocks: bool,
}

/// How far (mm) something may stick out of the plate before it is worth a word: rounding, not a
/// part that is cut off.
const OUTSIDE_MM: f32 = 0.05;

/// A slice running on its own thread.
pub struct SliceRun {
    rx: Receiver<Result<SliceOutcome, String>>,
    pub done: Arc<AtomicU32>,
    pub total: Arc<AtomicU32>,
    cancel: CancelToken,
    path: PathBuf,
    /// Which plate, when slicing more than one: "Plate 2 of 3".
    pub label: Option<String>,
    plate: PlateId,
    /// What is being sliced: the plate as it stood when the slice started.
    of: Sliced,
}

/// Everything on a plate that decides its layers.
pub type Sliced = (oni_scene::PrintJob, Vec<(ObjectId, oni_scene::PrintKey)>);

/// The layer view and the slice that is running. Kept until the slice ends, also when the user has
/// taken over, so what was shown before it can come back.
struct Follow {
    /// Going along now; false while the user looks around.
    on: bool,
    /// The plate that was open before a slice of several plates went through them, and its cut.
    home: PlateId,
    cut: Option<f32>,
    /// When the layer last changed.
    moved_at: f64,
}

/// "Dragon", "Dragon and Knight", "Dragon, Knight and 3 more".
fn names(of: &[String]) -> String {
    match of {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
    }
}

/// That these models may come loose, as one line.
pub fn weak_line(models: &[String]) -> String {
    let stand = if models.len() == 1 { "stands" } else { "stand" };
    format!(
        "{} {stand} on very little and may come loose from the plate",
        names(models)
    )
}

/// Seconds between the layers shown while following. Slicing makes far more layers than anyone can
/// look at, so the ones in between are skipped; this is calm to watch and costs little.
const FOLLOW_EVERY: f64 = 0.1;

pub struct App {
    pub editor: Editor,
    pub reg: ProfileRegistry,
    /// The resins by bottle, rebuilt when the profile library changes.
    pub bottles: Vec<Resin>,
    pub workers: Workers,
    pub renderer: Option<Renderer>,
    pub cam: Camera,
    /// A camera transition in progress: from, to, start time.
    fly: Option<(Camera, Camera, f64)>,
    pub stage: Stage,
    pub status: String,
    pub project_path: Option<PathBuf>,
    /// What to know about a scene just opened from Lychee, until the user closes it.
    pub lychee_notes: Option<Vec<String>>,
    pub acts: Vec<Act>,
    pub show_supports: bool,
    /// Coloring thin walls.
    pub thin: crate::thin::ThinView,
    pub focused_issue: Option<usize>,
    /// Suction cups too small to matter are listed too.
    pub small_cups: bool,
    /// Object being renamed in the list, with the text so far.
    pub rename: Option<(ObjectId, String)>,
    pub slice: Option<SliceRun>,
    follow: Option<Follow>,
    /// What the last slice wrote and found.
    pub last_slice: Option<String>,
    /// A unit sphere, drawn scaled as the island marker.
    pub marker: Arc<Mesh>,
    /// Height of the tallest thing on the plate (mm), refreshed when the plate changes.
    pub plate_height_mm: f32,
    /// The top of each support structure seen by the last height measurement, so a frame of a
    /// drag does not walk every support solid again. Holding the structure keeps the entry true:
    /// a structure is changed in place only while nothing else holds it.
    support_tops: std::cell::RefCell<Vec<(Arc<oni_geo::SupportStructure>, f32)>>,
    /// Wall thickness offered in the Hollow panel.
    pub wall_mm: f32,
    /// Aspect ratio of the 3D view, kept from the last frame for framing.
    pub view_aspect: f32,
    pub gizmo_mode: Mode,
    /// A gizmo handle being dragged, and the object it moves.
    pub gizmo_drag: Option<(ObjectId, Drag)>,
    /// The Prepare tool that owns clicks on the model.
    pub tool: Tool,
    pub drain_diameter_mm: f32,
    /// How wide the next area kept free of supports is.
    pub block_diameter_mm: f32,
    /// The spot and its normal under the pointer while blocking areas.
    pub block_at: Option<(Vec3, Vec3)>,
    /// The areas of the selected object with their edge on its mesh, while they are shown.
    blocked_edges: Option<(Arc<oni_geo::Mesh>, Vec<BlockedEdge>)>,
    /// The user's support presets (app settings, kept between sessions).
    pub presets: crate::presets::SupportPresets,
    /// The preset each object's supports were last set from, this session. Lets the panel say
    /// "my-tips · modified" and offer Save; without it a changed shape reads as Custom.
    pub support_origin: std::collections::HashMap<ObjectId, crate::presets::PresetRef>,
    /// The support preset name being typed (Save as, Rename), while it is.
    pub preset_naming: Option<crate::presets::Naming>,
    /// The user's preset waiting on "Delete?" to be confirmed.
    pub preset_deleting: Option<String>,
    /// The Supports tool's open tab: shape, bracing or placement.
    pub support_tab: usize,
    /// The support being edited: its contact in the selected object's own frame, which is where
    /// it stays through a regeneration.
    pub support_sel: Option<Vec3>,
    /// Height (mm) above which the 3D view is cut away; `None` shows everything.
    pub clip_mm: Option<f32>,
    /// The cross-section at the cut, drawn in the 3D view (see `LayerView::cap`).
    pub cap: Option<Arc<Mesh>>,
    /// Show one layer from above instead of the 3D view.
    pub view2d: bool,
    /// The start of the suggested file name for a slice; kept in the project.
    pub name_prefix: String,
    /// Slice was asked for while supports or hollowing were still being built: it starts when they
    /// are done.
    pub slice_wanted: bool,
    /// The plate the views were last showing.
    shown_plate: PlateId,
    /// The slice asked for is of every plate, not just the current one.
    pub slice_all: bool,
    /// Plates still to slice after the one running, with their files.
    slice_queue: VecDeque<(PlateId, PathBuf)>,
    /// Files written so far by a slice of every plate.
    slice_written: Vec<PathBuf>,
    /// What is wrong with the plate, shown before slicing until the user decides.
    pub slice_concerns: Option<Vec<Concern>>,
    /// What the last slice wrote and found, until it is closed.
    pub slice_report: Option<SliceReport>,
    /// Cured volume of the plate (mm³) and what it was measured for.
    volume: Option<(Vec<(ObjectId, oni_scene::PrintKey)>, f32)>,
    pub library: crate::library::Library,
    /// The file dialog that is open, if one is: its answer arrives here.
    dialog: Option<Receiver<(Asked, Vec<PathBuf>)>>,
    /// Reading or writing a file on its own thread (see `app::files`).
    pub file_task: Option<files::FileTask>,
    /// Model files waiting for the file task before them.
    models_waiting: Vec<PathBuf>,
    /// The window was closed while a project was being written: close once it is on disk.
    close_after_save: bool,
    /// What to carry on with once "Save" from the unsaved-changes prompt has a file to save to.
    after_save: Option<Pending>,
    /// Counts the projects this window has held (New and Open start another), so a save that
    /// lands after the scene was replaced is not taken for the new one's.
    document: u64,
    /// The scene as it stood when the user agreed to replace it with a project being opened.
    agreed_to_lose: Option<SavePoint>,
    /// Wakes the UI from another thread.
    wake: Arc<dyn Fn() + Send + Sync>,
    /// Tests: what the next file dialog "returns", instead of opening one.
    #[cfg(test)]
    pub fake_pick: Vec<PathBuf>,
    /// The project offered for continuing, at startup, until something else happens.
    pub resume_offer: Option<PathBuf>,
    /// The tool open on the left in each stage.
    pub layout_tool: crate::tools::LayoutTool,
    pub prepare_tool: crate::tools::PrepareTool,
    /// Focus mode: the panels, the job bar and the stage tabs are hidden.
    pub focus: bool,
    /// Focus mode was turned on by the simulator, which turns it off again when it closes.
    focus_by_sim: bool,
    /// How many copies the Duplicate button adds.
    pub copies: usize,
    /// What the next click on a model chooses, if it is about one of its sides (Layout).
    pub side_pick: Option<SidePick>,
    pub prefs: Prefs,
    pub show_prefs: bool,
    /// Frame times for the readout (see [`Prefs::show_frame_stats`]); always measured, it costs
    /// two clock reads a frame.
    pub frame_stats: crate::view3d::FrameStats,
    /// The About dialog (license notices) is open.
    pub show_about: bool,
    /// The simulator, while it is open.
    pub sim: Option<crate::sim::Sim>,
    /// The print settings editor is open.
    pub show_settings: bool,
    /// The layer height typed into "another layer height" in the settings editor.
    pub new_layer_um: u32,
    pub layers: crate::layers::LayerView,
    /// Recently opened or saved projects, newest first.
    pub recent: Vec<PathBuf>,
    /// An action waiting on the unsaved-changes prompt.
    pub pending: Option<Pending>,
    /// The user chose to discard changes: let the window close.
    quit_confirmed: bool,
    /// Set while an answered prompt carries its action out, so it is not asked again.
    discarding: bool,
}

/// An area kept free of supports, with its edge on the mesh as line segments.
pub type BlockedEdge = (oni_geo::BlockedArea, Vec<[Vec3; 2]>);

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, files: Vec<PathBuf>) -> Self {
        // A file double-clicked in Finder is not among the arguments.
        #[cfg(target_os = "macos")]
        let files = {
            crate::macos::wake(&cc.egui_ctx);
            [files, crate::macos::take().0].concat()
        };
        crate::theme::apply(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        let renderer = cc.wgpu_render_state.as_ref().map(|rs| {
            let ctx = ctx.clone();
            Renderer::new(rs, move || ctx.request_repaint())
        });
        let mut app = Self::with(renderer, move || ctx.request_repaint());
        // The user's own profiles and settings rows, before the job that may point at them.
        let stored = cc
            .storage
            .and_then(|s| eframe::get_value::<oni_profiles::ProfileFile>(s, "user_profiles"));
        if let Some(file) = stored {
            for rejected in app.reg.merge_file(file, oni_profiles::ProfileSource::User) {
                log::warn!("skipping a stored user profile: {rejected}");
            }
            app.bottles = app.reg.resins_by_bottle();
        }
        // Pick up the printer, resin and layer height from the last session.
        let last: Option<(Option<String>, Option<String>, u32)> =
            cc.storage.and_then(|s| eframe::get_value(s, "job"));
        if let Some((printer, resin, um)) = last {
            app.editor.load_job(
                &app.reg,
                oni_scene::PrintJob {
                    printer: printer.map(ProfileId),
                    resin: resin.map(ProfileId),
                    layer_height_um: um,
                    format: None,
                },
            );
        }
        let recent: Option<Vec<String>> = cc.storage.and_then(|s| eframe::get_value(s, "recent"));
        app.recent = recent
            .unwrap_or_default()
            .into_iter()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .collect();
        if let Some(presets) = cc
            .storage
            .and_then(|s| eframe::get_value::<crate::presets::SupportPresets>(s, "support_presets"))
        {
            app.presets = presets.cleaned();
        }
        if let Some(prefs) = cc
            .storage
            .and_then(|s| eframe::get_value::<Prefs>(s, "prefs"))
        {
            app.run(Act::SetPrefs(prefs), 0.0);
        }
        match app.recent.first().cloned() {
            // Files to open come before what was open last.
            _ if !files.is_empty() => app.open_given(files, 0.0),
            Some(path) if app.prefs.reopen_last => app.open_project(path),
            Some(path) if app.prefs.offer_last => app.resume_offer = Some(path),
            _ => {}
        }
        app.frame_plate();
        app
    }

    /// Open files from outside: those the app was started with ("Open with" in a file manager,
    /// or the command line), dropped on the window, or opened from Finder. The first project,
    /// then every model onto its plate. Models wait for the project.
    fn open_given(&mut self, files: Vec<PathBuf>, now: f64) {
        let (projects, models): (Vec<_>, Vec<_>) = files.into_iter().partition(|p| {
            files::is_lychee(p) || p.extension().is_some_and(|e| e.eq_ignore_ascii_case("oni"))
        });
        if let Some(project) = projects.into_iter().next() {
            self.run(Act::OpenPath(project), now);
            if self.pending.is_some() {
                // Asking about unsaved work first. The models are for the project, which may
                // not come.
                return;
            }
        }
        for model in models {
            self.add_model_file(&model);
        }
    }

    /// The app without a window: everything but the egui context and the saved session.
    fn with(renderer: Option<Renderer>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let reg = ProfileRegistry::with_bundled();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let wake_workers = wake.clone();
        // The island marker: a unit sphere centered on its own middle, wherever the primitive
        // happens to put its origin.
        let sphere = Primitive::Sphere.build(1.0);
        let center = sphere.aabb().map(|b| b.center()).unwrap_or(Vec3::ZERO);
        let marker = sphere.transformed(&glam::Mat4::from_translation(-center));
        Self {
            editor: Editor::new(),
            bottles: reg.resins_by_bottle(),
            workers: Workers::new(move || wake_workers()),
            renderer,
            cam: Camera::default(),
            fly: None,
            stage: Stage::Layout,
            status: "Add a model to begin.".to_string(),
            project_path: None,
            lychee_notes: None,
            acts: Vec::new(),
            show_supports: true,
            thin: Default::default(),
            focused_issue: None,
            small_cups: false,
            rename: None,
            slice: None,
            last_slice: None,
            follow: None,
            marker: Arc::new(marker),
            plate_height_mm: 0.0,
            support_tops: Default::default(),
            wall_mm: oni_scene::DEFAULT_WALL_MM,
            view_aspect: 1.6,
            gizmo_mode: Mode::Move,
            gizmo_drag: None,
            tool: Tool::Select,
            support_sel: None,
            drain_diameter_mm: 3.0,
            block_diameter_mm: 6.0,
            block_at: None,
            blocked_edges: None,
            presets: Default::default(),
            support_origin: Default::default(),
            preset_naming: None,
            preset_deleting: None,
            support_tab: 0,
            clip_mm: None,
            cap: None,
            view2d: false,
            show_settings: false,
            library: Default::default(),
            dialog: None,
            after_save: None,
            document: 0,
            agreed_to_lose: None,
            wake: wake.clone(),
            #[cfg(test)]
            fake_pick: Vec::new(),
            file_task: None,
            models_waiting: Vec::new(),
            close_after_save: false,
            resume_offer: None,
            layout_tool: Default::default(),
            prepare_tool: Default::default(),
            focus: false,
            focus_by_sim: false,
            copies: 1,
            side_pick: None,
            prefs: Prefs::default(),
            show_prefs: false,
            frame_stats: Default::default(),
            show_about: false,
            sim: None,
            name_prefix: String::new(),
            slice_wanted: false,
            slice_all: false,
            shown_plate: PlateId::default(),
            slice_queue: VecDeque::new(),
            slice_written: Vec::new(),
            slice_concerns: None,
            slice_report: None,
            volume: None,
            new_layer_um: 30,
            layers: Default::default(),
            recent: Vec::new(),
            pending: None,
            quit_confirmed: false,
            discarding: false,
            reg,
        }
    }

    /// The build volume (mm) of the chosen printer, or a stand-in while there is none. The same
    /// for every plate: they share the printer.
    pub fn plate(&self) -> Vec3 {
        self.editor
            .job()
            .printer
            .as_ref()
            .and_then(|id| self.reg.printer(&id.0))
            .map(|p| Vec3::from(p.build_size()))
            .unwrap_or(DEFAULT_PLATE)
    }

    pub fn job(&self) -> Result<ResolvedJob, oni_scene::JobProblem> {
        self.editor.resolved_job(&self.reg)
    }

    /// The objects on this plate whose supports were made for another layer height than it prints
    /// at, with both heights.
    pub fn for_other_layers(&self) -> Vec<(ObjectId, (u32, u32))> {
        let on_plate = self.editor.scene().on_plate(self.editor.plate());
        on_plate
            .into_iter()
            .filter_map(|o| Some((o.id(), self.editor.supports_for_other_layers(o.id())?)))
            .collect()
    }

    /// What there is to say after the printer, resin or layer height changed.
    fn say_job_change(&mut self, notice: Option<String>) {
        let supports = (!self.for_other_layers().is_empty())
            .then(|| "The supports were made for another layer height. See Issues.".to_string());
        let said: Vec<_> = notice.into_iter().chain(supports).collect();
        if !said.is_empty() {
            self.say(said.join(" "));
        }
    }

    /// Everything the checks have found on the plate, worst kind first. Rebuilt on demand: it is
    /// a few dozen entries read out of results the editor already holds.
    pub fn issues(&self) -> Vec<Issue> {
        self.issues_on(self.editor.plate())
    }

    /// What the checks found on one plate.
    pub fn issues_on(&self, plate: PlateId) -> Vec<Issue> {
        let mut out = Vec::new();
        for o in self.editor.scene().on_plate(plate) {
            let report: Option<IslandReport> = self.editor.islands(o.id());
            for i in report.iter().flat_map(|r| &r.islands) {
                out.push(Issue {
                    object: o.id(),
                    kind: IssueKind::Island {
                        layer: i.layer,
                        area_mm2: i.area_mm2,
                    },
                    pos: i.pos,
                    bounds: None,
                });
            }
            let bases = report.iter().flat_map(|r| &r.bases);
            for b in bases.filter(|b| b.is_weak()) {
                // Its edge, a little above the grid of the plate.
                let edge = |p: glam::Vec2| p.extend(0.05);
                out.push(Issue {
                    object: o.id(),
                    kind: IssueKind::WeakBase {
                        area_mm2: b.area_mm2,
                        layer: b.layer,
                        layer_area_mm2: b.layer_area_mm2,
                    },
                    pos: b.middle_mm.extend(0.0),
                    bounds: Some((edge(b.min_mm).with_z(0.0), edge(b.max_mm))),
                });
            }
        }
        for (a, b, c) in self.editor.collisions(plate) {
            out.push(Issue {
                object: a,
                kind: IssueKind::Collision { with: b },
                pos: c.start,
                bounds: Some((c.aabb.min, c.aabb.max)),
            });
        }
        for o in self.editor.scene().on_plate(plate) {
            for p in o.supports().iter().flat_map(|b| &b.structure.unsupported) {
                out.push(Issue {
                    object: o.id(),
                    kind: IssueKind::Unreached,
                    pos: p.pos,
                    bounds: None,
                });
            }
            let tips = o.supports().map(|b| &b.structure.tips);
            for t in tips.into_iter().flatten().filter(|t| t.overloaded) {
                out.push(Issue {
                    object: o.id(),
                    kind: IssueKind::Overloaded,
                    pos: t.contact,
                    bounds: None,
                });
            }
        }
        for o in self.editor.scene().on_plate(plate) {
            let Some(v) = o.voids() else { continue };
            for t in &v.traps {
                out.push(Issue {
                    object: o.id(),
                    kind: IssueKind::Trap {
                        volume_mm3: t.volume_mm3,
                    },
                    pos: t.centroid,
                    bounds: Some((t.aabb.min, t.aabb.max)),
                });
            }
            for c in v.cups.iter().filter(|c| c.is_serious() || self.small_cups) {
                out.push(Issue {
                    object: o.id(),
                    kind: IssueKind::Cup {
                        area_mm2: c.area_mm2,
                    },
                    pos: c.centroid,
                    bounds: Some((c.aabb.min, c.aabb.max)),
                });
            }
        }
        out
    }

    /// The layer (counting from 1) a height is on, printed as this plate will be.
    pub fn layer_at(&self, plate: PlateId, z_mm: f32) -> u32 {
        let lh = self.editor.job_of(plate).layer_height_um.max(1) as f32 / 1000.0;
        // Just above it: a height on the line between two layers is the start of the upper one.
        ((z_mm + 1e-3) / lh).max(0.0) as u32 + 1
    }

    /// "A and B collide from layer 1230", for every pair on a plate that does.
    pub fn collisions_on(&self, plate: PlateId) -> Vec<String> {
        let name = |id| self.editor.scene().get(id).map_or("", |o| o.name());
        self.editor
            .collisions(plate)
            .into_iter()
            .map(|(a, b, c)| {
                let layer = self.layer_at(plate, c.start.z);
                format!("{} and {} collide from layer {layer}", name(a), name(b))
            })
            .collect()
    }

    /// The models on a plate that stand on too little for what they hold up.
    pub fn weakly_held_on(&self, plate: PlateId) -> Vec<String> {
        let weak = |o: &&oni_scene::Object| {
            let report = self.editor.islands(o.id());
            report.is_some_and(|r| r.bases.iter().any(|b| b.is_weak()))
        };
        let on = self.editor.scene().on_plate(plate);
        on.filter(weak).map(|o| o.name().to_string()).collect()
    }

    /// Suction cups on the current plate too small to be listed unasked.
    pub fn small_cup_count(&self) -> usize {
        self.editor
            .plate_objects()
            .filter_map(|o| o.voids())
            .flat_map(|v| &v.cups)
            .filter(|c| !c.is_serious())
            .count()
    }

    /// World bounds of one object, or of everything on the plate.
    pub fn bounds(&self, only: Option<ObjectId>) -> Option<(Vec3, Vec3)> {
        let mut acc: Option<(Vec3, Vec3)> = None;
        for o in self.editor.plate_objects() {
            if only.is_some_and(|id| id != o.id()) {
                continue;
            }
            if let Some(bb) = o.positioned().world_aabb() {
                acc = Some(match acc {
                    Some((lo, hi)) => (lo.min(bb.min), hi.max(bb.max)),
                    None => (bb.min, bb.max),
                });
            }
        }
        acc
    }

    fn fly_to(&mut self, goal: Camera, now: f64) {
        self.fly = Some((self.cam, goal, now));
    }

    fn frame_plate(&mut self) {
        let p = self.plate();
        self.cam.look_from(ViewPreset::Home);
        self.cam.frame(
            Vec3::ZERO,
            Vec3::new(p.x, p.y, p.z * 0.35),
            self.view_aspect,
        );
    }

    /// Advance a camera transition; true while one is running.
    pub fn animate_camera(&mut self, now: f64) -> bool {
        let Some((from, to, t0)) = self.fly else {
            return false;
        };
        let t = ((now - t0) / FLY_SECONDS) as f32;
        // Ease out: quick to start, settling at the end.
        let eased = 1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3);
        self.cam = from.toward(&to, eased);
        if t >= 1.0 {
            self.fly = None;
        }
        true
    }

    /// Stop any transition: the user took hold of the camera.
    pub fn grab_camera(&mut self) {
        self.fly = None;
    }

    fn refresh_plate_height(&mut self) {
        self.plate_height_mm = self.height_of(self.editor.plate());
    }

    /// How tall the print on a plate is (mm): the highest point of every model, hollow shell and
    /// support solid on it, exactly as a walk over `world_triangles` finds it. It runs on every
    /// frame of a drag, so the models are read through their extent index when it is built
    /// (`oni_geo::top_z`, the same f32 as the walk) and each support structure's top is kept.
    fn height_of(&self, plate: PlateId) -> f32 {
        let mut kept = self.support_tops.borrow_mut();
        // Let go of structures nothing else holds any more (replaced, or undone past).
        kept.retain(|(s, _)| Arc::strong_count(s) > 1);
        let mut top = 0.0f32;
        for o in self.editor.scene().on_plate(plate) {
            let pm = o.positioned_for_slice();
            top = top.max(oni_geo::top_z(&pm.mesh, &pm.transform));
            if let Some(shell) = &pm.hollow_shell {
                top = top.max(oni_geo::top_z(shell, &pm.transform));
            }
            if let Some(sup) = pm.supports {
                let known = kept
                    .iter()
                    .find(|(s, _)| Arc::ptr_eq(s, &sup))
                    .map(|(_, z)| *z);
                let z = known.unwrap_or_else(|| {
                    sup.solids
                        .iter()
                        .flat_map(|m| &m.triangles)
                        .flat_map(|t| t.vertices)
                        .map(|v| v.z)
                        .fold(f32::NEG_INFINITY, f32::max)
                });
                top = top.max(z);
                if known.is_none() {
                    kept.push((sup, z));
                }
            }
        }
        top
    }

    /// "Plate 2", for messages.
    pub fn plate_name(&self, plate: PlateId) -> String {
        format!(
            "Plate {}",
            self.editor.scene().plate_number(plate).unwrap_or(1)
        )
    }

    /// The plates with something on them, in order.
    fn plates_to_slice(&self) -> Vec<PlateId> {
        let scene = self.editor.scene();
        scene
            .plates()
            .iter()
            .copied()
            .filter(|p| scene.on_plate(*p).next().is_some())
            .collect()
    }

    fn say(&mut self, msg: impl Into<String>) {
        self.status = msg.into();
        log::info!("{}", self.status);
    }

    fn apply(&mut self, cmd: Command) -> Option<ObjectId> {
        // Work has started on something: the offer to continue the last project has lapsed.
        self.resume_offer = None;
        // A slice that was waiting for the plate to settle was asked for before this edit.
        self.slice_wanted = false;
        match self.editor.apply(cmd) {
            Ok(id) => id,
            Err(e) => {
                self.say(format!("{e}."));
                None
            }
        }
    }

    /// Put a mesh on the plate, centered, and lay the plate out again so nothing stacks.
    fn add_mesh(&mut self, name: &str, mesh: Mesh) {
        self.add_asset(name, Arc::new(oni_scene::MeshAsset::new(mesh)));
    }

    /// [`add_mesh`](Self::add_mesh) for a mesh already analysed (on a file thread).
    fn add_asset(&mut self, name: &str, asset: Arc<oni_scene::MeshAsset>) {
        let plate = self.plate();
        let placement = Placement {
            pos_mm: [plate.x * 0.5, plate.y * 0.5, 0.0],
            ..Placement::default()
        };
        let was_open = self.editor.in_transaction();
        self.editor.begin();
        let added = self.editor.apply(Command::Add {
            name: name.into(),
            asset,
            placement,
        });
        match added.map(|id| id.expect("Add returns the new object's id")) {
            Ok(id) => {
                if self.editor.plate_objects().count() > 1 {
                    self.editor.arrange((plate.x, plate.y));
                }
                self.editor.select(Some(id));
                let health = &self.editor.scene().get(id).unwrap().asset().health;
                if health.is_clean() {
                    self.say(format!("Added {name}."));
                } else {
                    self.say(format!(
                        "Added {name}. The mesh has defects; Repair is under Objects."
                    ));
                }
            }
            Err(e) => self.say(format!("Could not add {name}: {e}.")),
        }
        if !was_open {
            self.editor.commit();
        }
    }

    fn selected(&self) -> Option<&oni_scene::Object> {
        self.editor
            .selection()
            .and_then(|id| self.editor.scene().get(id))
    }

    /// The support being edited, if it exists in what is built right now.
    pub fn selected_support(&self) -> Option<(&oni_scene::Object, crate::tools::SupportInfo)> {
        let o = self.selected()?;
        let at = o.transform().transform_point3(self.support_sel?);
        Some((o, crate::tools::support_info(o, at)?))
    }

    /// Put a project at the top of the recent list.
    fn remember(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(8);
    }

    /// Hold `what` back behind the unsaved-changes prompt if there is anything to lose.
    /// Returns true when it may go ahead now.
    fn may_replace_scene(&mut self, what: Pending) -> bool {
        if self.editor.has_unsaved_changes() && !self.discarding {
            self.pending = Some(what);
            false
        } else {
            true
        }
    }

    /// Whether the scene has unsaved work the user has not agreed to lose: anything edited since
    /// they last said the scene may be replaced.
    fn changed_since_agreed(&self) -> bool {
        self.editor.has_unsaved_changes()
            && self.agreed_to_lose.as_ref() != Some(&self.editor.save_point())
    }

    /// The user answered the unsaved-changes prompt.
    pub fn resolve_pending(&mut self, save_first: bool, now: f64) {
        let Some(what) = self.pending.take() else {
            return;
        };
        if save_first {
            self.run(Act::Save, now);
            if self.editor.has_unsaved_changes() {
                // Not saved yet. If that is because the dialog asking where to is still open,
                // carry on when it answers; if the save failed, keep everything.
                if self.dialog.is_some() || self.saving() {
                    self.after_save = Some(what);
                }
                return;
            }
        }
        self.carry_out(what, now);
    }

    /// Do what the unsaved-changes prompt was holding back.
    fn carry_out(&mut self, what: Pending, now: f64) {
        // The changes stay "unsaved" until something really replaces them: canceling the file
        // dialog after choosing Discard must leave the work, and the prompt, intact.
        self.discarding = true;
        match what {
            Pending::New => self.run(Act::New, now),
            Pending::Open => self.run(Act::Open, now),
            Pending::OpenPath(p) => self.run(Act::OpenPath(p), now),
            Pending::Quit => self.quit_confirmed = true,
        }
        self.discarding = false;
    }

    /// Open a file dialog without stopping the window: `dialog` runs on its own thread and its
    /// answer comes back as [`Act::Picked`]. A blocking dialog on the UI thread is what made
    /// the system offer to kill the app, since a window that is waiting for a dialog answers
    /// nothing. One dialog at a time.
    fn ask(&mut self, asked: Asked, dialog: impl FnOnce() -> Vec<PathBuf> + Send + 'static) {
        if self.dialog.is_some() {
            return self.say("A file dialog is already open.");
        }
        let (tx, rx) = channel();
        self.dialog = Some(rx);
        #[cfg(test)]
        let dialog = {
            let _ = dialog;
            let fake = std::mem::take(&mut self.fake_pick);
            move || fake
        };
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let _ = tx.send((asked, dialog()));
            wake();
        });
    }

    /// Once per frame: take the answer of the open file dialog, if it has one.
    pub fn poll_dialog(&mut self, now: f64) {
        let Some(rx) = &self.dialog else { return };
        match rx.try_recv() {
            Ok((asked, paths)) => {
                self.dialog = None;
                if paths.is_empty() {
                    // Cancelled: nothing happens, and nothing that waited on it goes ahead.
                    self.after_save = None;
                } else {
                    self.run(Act::Picked(asked, paths), now);
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.dialog = None;
                self.after_save = None;
            }
        }
    }

    /// Bring the cross-section at the cut up to date with the plate. Called before the 3D view
    /// is drawn. Nothing is shown without a cut, without a job to slice with, or in the middle
    /// of a drag (the section would be re-sliced on every frame of it).
    pub fn refresh_cap(&mut self) {
        self.cap = None;
        let Some(clip) = self.clip_mm else { return };
        if self.editor.in_transaction() {
            return;
        }
        let Ok(job) = self.job() else { return };
        let params = oni_core::build_params(&job.printer, &job.row.settings);
        let mut layers = std::mem::take(&mut self.layers);
        self.cap = layers.cap(&self.editor, &params, clip);
        self.layers = layers;
    }

    /// The click tool that goes with the open panel, and none outside Prepare. Editing supports
    /// has two; the one chosen stays.
    fn sync_tool(&mut self) {
        let own = self.prepare_tool.tool();
        self.tool = match self.stage {
            Stage::Prepare if own == Tool::Supports && self.tool == Tool::Block => Tool::Block,
            Stage::Prepare => own,
            _ => Tool::Select,
        };
    }

    /// Find the edge of each blocked area on the selected model, for those not found yet. A new
    /// one costs a walk over the mesh, so only while the support tools are open.
    pub fn refresh_blocked_edges(&mut self) {
        use crate::tools::PrepareTool as P;
        let shown = self.stage == Stage::Prepare
            && matches!(self.prepare_tool, P::Supports | P::Edit)
            && self.sim.is_none();
        let old = self.blocked_edges.take();
        let Some(o) = self.selected().filter(|_| shown) else {
            return;
        };
        let known = old.filter(|(m, _)| Arc::ptr_eq(m, o.mesh()));
        let known = known.map(|(_, e)| e).unwrap_or_default();
        let edge = |a: &oni_geo::BlockedArea| {
            let found = known.iter().find(|(k, _)| k == a);
            found.cloned().unwrap_or_else(|| (*a, a.outline(o.mesh())))
        };
        let edges = o.blocked_areas().iter().map(edge).collect();
        self.blocked_edges = Some((o.mesh().clone(), edges));
    }

    /// The blocked areas to show on the selected object, with their edge in its own frame.
    pub fn blocked_edges(&self) -> &[BlockedEdge] {
        self.blocked_edges.as_ref().map_or(&[], |(_, e)| e)
    }

    /// Bring the wall thickness view up to date. Called before the 3D view is drawn.
    pub fn refresh_thin(&mut self) {
        self.thin.refresh(&self.editor, &self.wake);
    }

    /// Choosing a tool on the rail opens the panel if it was folded away.
    fn show_left_panel(&mut self) {
        self.prefs.left_collapsed = false;
    }

    /// Once per frame while the simulator is open: move its clock and show what is printed so
    /// far. A plate or job that no longer has the layers it was opened for closes it.
    pub fn tick_simulation(&mut self, wall_seconds: f32) {
        let Some(sim) = &self.sim else { return };
        let layers = self.job().map(|j| self.print_time(&j).0).unwrap_or(0);
        if layers != sim.layers() {
            return self.run(Act::StopSimulation, 0.0);
        }
        let play = self.prefs.sim_play_seconds;
        if let Some(sim) = &mut self.sim {
            sim.advance(wall_seconds, play);
            self.clip_mm = Some(sim.height_mm());
        }
    }

    /// The profile library changed: list the bottles again and find the job's settings again.
    /// Returns what the job has to say about it, if anything.
    fn library_changed(&mut self) -> Option<String> {
        self.bottles = self.reg.resins_by_bottle();
        let job = self.editor.job().clone();
        // A printer or resin that is gone is no longer chosen.
        if job
            .printer
            .as_ref()
            .is_some_and(|id| self.reg.printer(&id.0).is_none())
        {
            self.editor.set_printer(&self.reg, None);
        }
        if job
            .resin
            .as_ref()
            .is_some_and(|id| !self.bottles.iter().any(|r| r.id == *id))
        {
            self.editor.set_resin(&self.reg, None);
        }
        self.editor.refresh_job(&self.reg).notice
    }

    fn bottle(&self, id: &ProfileId) -> Option<Resin> {
        self.bottles.iter().find(|r| r.id == *id).cloned()
    }

    /// Write `text` to a file the user picks.
    fn export_text(&mut self, name: &str, text: Result<String, oni_profiles::ProfileError>) {
        let text = match text {
            Ok(t) => t,
            Err(e) => return self.say(format!("Could not export: {e}.")),
        };
        let name = format!("{name}.toml");
        self.ask(Asked::ExportText(text), move || {
            rfd::FileDialog::new()
                .set_file_name(name)
                .add_filter("OniSlicer profiles", &["toml"])
                .save_file()
                .into_iter()
                .collect()
        });
    }

    /// Take in a profile file's printers and resins as the user's. All or nothing.
    pub fn import_profiles(&mut self, toml: &str) {
        let before = (self.reg.printers().count(), self.reg.resins().count());
        match self.reg.import_str(toml, oni_profiles::ProfileSource::User) {
            Ok(()) => {
                self.library_changed();
                let after = (self.reg.printers().count(), self.reg.resins().count());
                self.say(format!(
                    "Imported: {} new printer(s), {} new settings row(s); the rest replaced what was there.",
                    after.0 - before.0,
                    after.1 - before.1
                ));
            }
            Err(e) => self.say(format!("Nothing imported: {e}.")),
        }
    }

    /// Cured resin on the plate in milliliters: models less their cavities, plus infill,
    /// supports and rafts. Measured once per state of the plate.
    pub fn volume_ml(&mut self) -> f32 {
        let key: Vec<_> = self
            .editor
            .plate_objects()
            .map(|o| (o.id(), o.print_key()))
            .collect();
        if self.volume.as_ref().is_none_or(|(k, _)| *k != key) {
            let mm3 = self
                .editor
                .plate_objects()
                .map(|o| o.positioned_for_slice().cured_volume_mm3())
                .sum();
            self.volume = Some((key, mm3));
        }
        // An empty sum of floats is -0.0, which would show as "-0.0 ml".
        self.volume
            .as_ref()
            .map_or(0.0, |(_, v)| if *v > 0.0 { v / 1000.0 } else { 0.0 })
    }

    /// Layers and seconds of the print as the plate stands.
    pub fn print_time(&self, job: &ResolvedJob) -> (u32, f32) {
        self.print_time_of(self.plate_height_mm, job)
    }

    fn print_time_of(&self, height_mm: f32, job: &ResolvedJob) -> (u32, f32) {
        let layers = crate::layers::layer_count(height_mm, job.settings.layer_height_um);
        (
            layers,
            job.printer.estimated_print_seconds(&job.settings, layers),
        )
    }

    /// The name a slice would be saved under.
    pub fn output_name(&self, job: &ResolvedJob) -> String {
        self.output_name_of(self.editor.plate(), job)
    }

    /// The start of a plate's file name when the user has typed none: `plate-2`.
    pub fn default_name_of(&self, plate: PlateId) -> String {
        format!(
            "plate-{}",
            self.editor.scene().plate_number(plate).unwrap_or(1)
        )
    }

    /// The name one plate's slice would be saved under. With more than one plate the name says
    /// which: `plate-2_…`, or `dragons-plate-2_…` under a name of the user's own.
    fn output_name_of(&self, plate: PlateId, job: &ResolvedJob) -> String {
        let scene = self.editor.scene();
        let prefix = match scene.plate_number(plate) {
            Some(n) if scene.plates().len() > 1 => {
                if oni_profiles::slugify(&self.name_prefix).is_empty() {
                    format!("plate-{n}")
                } else {
                    format!("{}-plate-{n}", self.name_prefix)
                }
            }
            _ => self.name_prefix.clone(),
        };
        output_name(
            &prefix,
            &job.printer.meta.short_name(),
            &job.resin.short_name,
            job.settings.layer_height_um,
            self.print_time_of(self.height_of(plate), job).1,
            job.format.extension(),
        )
    }

    pub fn document(&self) -> u64 {
        self.document
    }

    /// How tall the plate is, when that is more than the printer builds.
    fn too_tall(&self, plate: PlateId) -> Option<f32> {
        // The current plate's height is already measured.
        let height = if plate == self.editor.plate() {
            self.plate_height_mm
        } else {
            self.height_of(plate)
        };
        (height > self.plate().z + 1e-3).then_some(height)
    }

    /// The objects that are wholly off the plate, and the ones with a part cut off: past an edge,
    /// or sunk below the plate. Supports and raft count, they have to print too.
    fn off_the_plate(&self, plate: PlateId) -> (Vec<String>, Vec<String>) {
        let size = self.plate();
        let (mut gone, mut cut) = (Vec::new(), Vec::new());
        for o in self.editor.scene().on_plate(plate) {
            let mut all: Option<(Vec3, Vec3)> = None;
            for v in o.positioned_for_slice().world_triangles().iter().flatten() {
                let (lo, hi) = all.get_or_insert((*v, *v));
                (*lo, *hi) = (lo.min(*v), hi.max(*v));
            }
            let Some((lo, hi)) = all else { continue };
            let e = OUTSIDE_MM;
            if hi.x <= e || hi.y <= e || hi.z <= e || lo.x >= size.x - e || lo.y >= size.y - e {
                gone.push(o.name().to_string());
            } else if lo.min_element() < -e || hi.x > size.x + e || hi.y > size.y + e {
                cut.push(o.name().to_string());
            }
        }
        (gone, cut)
    }

    /// What is known to be wrong with a plate, one line each, for before a slice. A slice does not
    /// wait for the checks, so this is what they have found by now; the rest is on the card
    /// afterwards. Suction cups are left to the Issues panel.
    fn concerns_on(&self, plate: PlateId) -> Vec<Concern> {
        let mut out = Vec::new();
        if let Some(height) = self.too_tall(plate) {
            out.push(Concern {
                text: format!(
                    "The plate is {height:.1} mm tall and this printer builds {:.0} mm.",
                    self.plate().z
                ),
                blocks: true,
            });
        }
        let lines = self.warnings_on(plate).into_iter();
        out.extend(lines.map(|text| Concern {
            text,
            blocks: false,
        }));
        out
    }

    fn warnings_on(&self, plate: PlateId) -> Vec<String> {
        let mut out = Vec::new();
        let issues = self.issues_on(plate);
        let count = |f: fn(&IssueKind) -> bool| issues.iter().filter(|i| f(&i.kind)).count();
        let plural =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let (gone, cut) = self.off_the_plate(plate);
        if !gone.is_empty() {
            let is = if gone.len() == 1 { "is" } else { "are" };
            out.push(format!(
                "{} {is} off the plate and will not print.",
                names(&gone)
            ));
        }
        if !cut.is_empty() {
            let (sticks, its) = match cut.len() {
                1 => ("sticks", "that part"),
                _ => ("stick", "those parts"),
            };
            out.push(format!(
                "{} {sticks} out of the plate. The file will be missing {its}.",
                names(&cut)
            ));
        }
        let mut hits = self.collisions_on(plate).into_iter();
        out.extend(hits.by_ref().take(3).map(|h| format!("{h}.")));
        match hits.count() {
            0 => {}
            1 => out.push("1 more pair of models collides.".into()),
            n => out.push(format!("{n} more pairs of models collide.")),
        }
        let broken = self
            .editor
            .scene()
            .on_plate(plate)
            .filter(|o| !o.asset().health.is_clean())
            .count();
        if broken > 0 {
            out.push(format!(
                "{} with holes or bad edges; it may slice wrong. Repair is under Objects.",
                plural(broken, "model", "models")
            ));
        }
        let n = count(|k| matches!(k, IssueKind::Island { .. }));
        if n > 0 {
            out.push(format!(
                "{} that would print detached and fall into the vat.",
                plural(n, "island", "islands")
            ));
        }
        let weak = self.weakly_held_on(plate);
        if !weak.is_empty() {
            out.push(format!("{}.", weak_line(&weak)));
        }
        let n = count(|k| matches!(k, IssueKind::Unreached));
        if n > 0 {
            out.push(format!(
                "{} left without a support.",
                plural(n, "point", "points")
            ));
        }
        let n = count(|k| matches!(k, IssueKind::Overloaded));
        if n > 0 {
            out.push(format!(
                "{} likely too weak for the pull. A denser spacing spreads it.",
                plural(n, "support", "supports")
            ));
        }
        let n = count(|k| matches!(k, IssueKind::Trap { .. }));
        if n > 0 {
            out.push(format!(
                "{}: sealed voids that keep liquid resin inside.",
                plural(n, "resin trap", "resin traps")
            ));
        }
        out
    }

    /// Slice was asked for, of the current plate or (with `slice_all`) of every plate: wait for
    /// supports and hollowing, show what is known to be wrong if anything is, and only then start.
    /// The checks are not waited for: a model known to print well should not have to be, and the
    /// slice looks for islands itself.
    fn request_slice(&mut self) {
        if self.slice.is_some() {
            return;
        }
        let plates = self.slice_targets();
        if plates.is_empty() {
            self.slice_wanted = false;
            return self.say("Nothing to slice: the plate is empty.");
        }
        for p in &plates {
            if let Err(e) = self.editor.resolved_job_of(*p, &self.reg) {
                self.slice_wanted = false;
                return self.say(if plates.len() > 1 {
                    format!("Cannot slice {}: {e}.", self.plate_name(*p))
                } else {
                    format!("Cannot slice: {e}.")
                });
            }
        }
        if !self.targets_settled() {
            self.slice_wanted = true;
            return self.say("Finishing supports and hollowing first; the slice starts after.");
        }
        self.slice_wanted = false;
        let concerns: Vec<Concern> = if plates.len() > 1 {
            plates
                .iter()
                .flat_map(|p| {
                    let name = self.plate_name(*p);
                    self.concerns_on(*p).into_iter().map(move |c| Concern {
                        text: format!("{name}: {}", c.text),
                        ..c
                    })
                })
                .collect()
        } else {
            self.concerns_on(plates[0])
        };
        if concerns.is_empty() {
            self.start_slice();
        } else {
            self.slice_concerns = Some(concerns);
        }
    }

    /// The plates a slice asked for now would cover.
    fn slice_targets(&self) -> Vec<PlateId> {
        if self.slice_all {
            self.plates_to_slice()
        } else if self.editor.plate_is_empty() {
            Vec::new()
        } else {
            vec![self.editor.plate()]
        }
    }

    fn targets_settled(&self) -> bool {
        let settled = |p: &PlateId| self.editor.is_plate_settled(*p);
        self.slice_targets().iter().all(settled)
    }

    fn start_slice(&mut self) {
        self.slice_concerns = None;
        if self.slice.is_some() {
            return;
        }
        let plates = self.slice_targets();
        let Some(&plate) = plates.first() else {
            return self.say("Nothing to slice: the plate is empty.");
        };
        if !self.targets_settled() {
            return self.say("Still computing supports or hollowing; slice when it has finished.");
        }
        if self.slice_all {
            return self.ask(Asked::SliceAll, || {
                rfd::FileDialog::new()
                    .set_title("Folder for the sliced plates")
                    .pick_folder()
                    .into_iter()
                    .collect()
            });
        }
        let job = match self.editor.resolved_job_of(plate, &self.reg) {
            Ok(j) => j,
            Err(e) => return self.say(format!("Cannot slice: {e}.")),
        };
        let ext = job.format.extension();
        let name = self.output_name_of(plate, &job);
        let filter = job.format.display_name();
        self.ask(Asked::Slice(plate), move || {
            rfd::FileDialog::new()
                .set_file_name(name)
                .add_filter(filter, &[ext])
                .save_file()
                .into_iter()
                .collect()
        });
    }

    /// Slice every plate with something on it into `folder`, one after another, each under
    /// the name it would be suggested. A file of the same name is replaced, as re-slicing the
    /// same plate should.
    fn slice_all_to(&mut self, folder: PathBuf) {
        if self.slice.is_some() {
            return;
        }
        let mut queue = VecDeque::new();
        for p in self.plates_to_slice() {
            match self.editor.resolved_job_of(p, &self.reg) {
                Ok(job) => queue.push_back((p, folder.join(self.output_name_of(p, &job)))),
                Err(e) => return self.say(format!("Cannot slice {}: {e}.", self.plate_name(p))),
            }
        }
        self.slice_written.clear();
        self.slice_queue = queue;
        self.next_slice();
    }

    /// Start the next plate of a slice of every plate.
    fn next_slice(&mut self) {
        let total = self.slice_written.len() + self.slice_queue.len();
        let Some((plate, path)) = self.slice_queue.pop_front() else {
            return;
        };
        let label = (total > 1).then(|| {
            format!(
                "{} ({} of {total})",
                self.plate_name(plate),
                self.slice_written.len() + 1
            )
        });
        self.slice_plate(plate, path, label);
    }

    /// Slice one plate as it stands to `path`, on a thread of its own.
    fn slice_plate(&mut self, plate: PlateId, path: PathBuf, label: Option<String>) {
        if self.slice.is_some() {
            return;
        }
        let job = match self.editor.resolved_job_of(plate, &self.reg) {
            Ok(j) => j,
            Err(e) => {
                self.slice_queue.clear();
                return self.say(format!("Cannot slice: {e}."));
            }
        };
        let models: Vec<_> = self
            .editor
            .scene()
            .on_plate(plate)
            .map(|o| o.positioned_for_slice())
            .collect();
        // The plate may have changed while the dialog was open.
        if models.is_empty() || !self.editor.is_plate_settled(plate) {
            self.slice_queue.clear();
            return self.say("The plate changed while choosing the file; slice again.");
        }
        if let Some(height) = self.too_tall(plate) {
            self.slice_queue.clear();
            return self.say(format!(
                "Cannot slice: {height:.1} mm is taller than this printer builds."
            ));
        }
        if self.slice_written.is_empty() {
            self.slice_report = None;
        }
        let cfg = JobConfig {
            printer: job.printer.clone(),
            // The profile's own settings: the core applies the printer's say itself.
            settings: job.row.settings,
            format: job.format,
            density_g_ml: job.resin.density_g_ml,
            price_per_liter: job.resin.price_per_liter,
        };
        let (tx, rx) = channel();
        let (done, total) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let cancel = CancelToken::new();
        let (d, t, c, p) = (done.clone(), total.clone(), cancel.clone(), path.clone());
        std::thread::spawn(move || {
            let progress = move |n: u32, of: u32| {
                d.store(n, Ordering::Relaxed);
                t.store(of, Ordering::Relaxed);
            };
            let out = oni_core::slice_to_path(&models, &cfg, &p, &c, &progress)
                .map_err(|e| e.to_string());
            let _ = tx.send(out);
        });
        self.say(match &label {
            Some(l) => format!("Slicing {l}…"),
            None => "Slicing…".to_string(),
        });
        self.slice = Some(SliceRun {
            rx,
            done,
            total,
            cancel,
            path,
            label,
            plate,
            of: self.as_sliced(plate),
        });
        // The first plate is followed when the user wants that; the next ones only while they
        // have not taken over.
        if self.is_following() || (self.slice_written.is_empty() && self.prefs.follow_slice) {
            self.follow_slice();
        }
    }

    pub fn as_sliced(&self, plate: PlateId) -> Sliced {
        let objects = self.editor.scene().on_plate(plate);
        (
            self.editor.job_of(plate).clone(),
            objects.map(|o| (o.id(), o.print_key())).collect(),
        )
    }

    pub fn is_following(&self) -> bool {
        self.follow.as_ref().is_some_and(|f| f.on)
    }

    /// The layers on screen would be the ones being written: the plate has not changed since the
    /// slice started.
    pub fn can_follow(&self) -> bool {
        self.sim.is_none()
            && self
                .slice
                .as_ref()
                .is_some_and(|run| run.of == self.as_sliced(run.plate))
    }

    /// Open the layer view on the slice that is running and stay with it.
    fn follow_slice(&mut self) {
        if !self.can_follow() {
            return;
        }
        let Some(plate) = self.slice.as_ref().map(|run| run.plate) else {
            return;
        };
        let follow = self.follow.take().unwrap_or(Follow {
            on: true,
            home: self.editor.plate(),
            cut: self.clip_mm,
            moved_at: f64::NEG_INFINITY,
        });
        self.follow = Some(Follow {
            on: true,
            moved_at: f64::NEG_INFINITY,
            ..follow
        });
        self.show_plate(plate);
        if !self.view2d {
            self.view2d = true;
            self.layers.fit = true;
        }
        // Someone who had zoomed in on something keeps that.
        self.layers.fit_models |= self.layers.fit;
        self.clip_mm = Some(self.editor.job().layer_height_um as f32 / 1000.0);
    }

    /// The user looks around for themselves: the layer stays where it is, the slice goes on.
    pub fn stop_following(&mut self) {
        if let Some(f) = &mut self.follow {
            f.on = false;
        }
    }

    /// Following is over without the user having picked a layer: the cut is what it was.
    pub fn end_following(&mut self) {
        if let Some(f) = self.follow.take().filter(|f| f.on) {
            self.clip_mm = f.cut.filter(|_| f.home == self.editor.plate());
        }
    }

    /// Once per frame: show the layer the slice has come to.
    fn tick_follow(&mut self, now: f64) {
        if !self.is_following() {
            return;
        }
        let Some(run) = &self.slice else {
            return self.end_following();
        };
        if run.plate != self.editor.plate() || !self.can_follow() {
            return self.stop_following();
        }
        let done = run.done.load(Ordering::Relaxed);
        let total = run.total.load(Ordering::Relaxed);
        let lh = self.editor.job().layer_height_um as f32 / 1000.0;
        if let Some(f) = self.follow.as_mut().filter(|_| done > 0) {
            if now - f.moved_at >= FOLLOW_EVERY {
                f.moved_at = now;
                self.clip_mm = (done < total).then_some(done as f32 * lh);
            }
        }
    }

    /// Go to a plate. What was shown of the last one does not carry over.
    fn show_plate(&mut self, plate: PlateId) {
        if self.editor.plate() != plate && self.editor.set_plate(plate) {
            self.enter_plate();
            self.refresh_plate_height();
        }
    }

    fn enter_plate(&mut self) {
        self.shown_plate = self.editor.plate();
        self.clip_mm = None;
        self.focused_issue = None;
        self.layers.fit = true;
        self.layers.fit_models = false;
    }

    /// The last slice is done. Someone who followed it to the end keeps the layer view, on the
    /// whole of the plate they came from.
    fn followed_to_the_end(&mut self) {
        if let Some(f) = self.follow.take().filter(|f| f.on) {
            self.clip_mm = None;
            self.show_plate(f.home);
        }
    }

    fn poll_slice(&mut self) {
        let Some(run) = &self.slice else { return };
        let result = match run.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            // The thread is gone without an answer: it panicked.
            Err(TryRecvError::Disconnected) => Err("the slicer stopped unexpectedly".into()),
        };
        let path = run.path.clone();
        let (plate, of) = (run.plate, run.of.clone());
        self.slice = None;
        match result {
            Ok(out) => {
                let found = if out.islands.is_empty() {
                    "no islands in the exported layers".to_string()
                } else {
                    format!(
                        "{} island(s) and {} speck(s) in the exported layers",
                        out.islands.islands.len(),
                        out.islands.specks
                    )
                };
                let document = self.document;
                let report = self.slice_report.get_or_insert_with(|| SliceReport {
                    document,
                    plates: Vec::new(),
                    at: None,
                });
                report.plates.push(SlicedPlate {
                    plate,
                    layer_height_um: of.0.layer_height_um,
                    of,
                    path: path.clone(),
                    layers: out.summary.layer_count,
                    islands: out.islands.islands.clone(),
                });
                if self.slice_queue.is_empty() {
                    self.followed_to_the_end();
                }
                if self.slice_written.is_empty() && self.slice_queue.is_empty() {
                    let msg = format!(
                        "Wrote {} ({} layers); {found}.",
                        path.display(),
                        out.summary.layer_count
                    );
                    self.last_slice = Some(msg.clone());
                    return self.say(msg);
                }
                self.slice_written.push(path.clone());
                if !self.slice_queue.is_empty() {
                    return self.next_slice();
                }
                let n = self.slice_written.len();
                self.slice_written.clear();
                let folder = path.parent().unwrap_or(&path);
                let msg = format!("Wrote {n} plates to {}.", folder.display());
                self.last_slice = Some(msg.clone());
                self.say(msg);
            }
            Err(e) => {
                let home = self.follow.as_ref().filter(|f| f.on).map(|f| f.home);
                if let Some(home) = home {
                    self.show_plate(home);
                }
                self.end_following();
                let written = self.slice_written.len();
                self.slice_queue.clear();
                self.slice_written.clear();
                self.say(if written > 0 {
                    format!("Slice failed: {e}. {written} plate(s) were written before it.")
                } else {
                    format!("Slice failed: {e}.")
                });
            }
        }
    }

    fn report(&mut self, d: Delivery) {
        let name = |id: ObjectId, e: &Editor| {
            e.scene()
                .get(id)
                .map(|o| o.name().to_string())
                .unwrap_or_default()
        };
        let msg = match d {
            Delivery::Stale | Delivery::VoidsChecked { .. } => return,
            Delivery::Hollowed {
                wall_mm,
                under_resolved,
                ..
            } => {
                if under_resolved {
                    format!(
                        "Hollowed at {wall_mm:.1} mm; the inner surface is coarse at this size."
                    )
                } else {
                    format!("Hollowed at {wall_mm:.1} mm.")
                }
            }
            Delivery::TooThinToHollow { id, wall_mm } => format!(
                "{} is too thin to hollow at a {wall_mm:.1} mm wall; it stays solid.",
                name(id, &self.editor)
            ),
            Delivery::Supported {
                supports,
                braces,
                unplaced,
                ..
            } => {
                let mut s = format!("Generated {supports} supports");
                if braces > 0 {
                    s += &format!(", {braces} braces");
                }
                if unplaced > 0 {
                    s += &format!(
                        "; {unplaced} point(s) were left without one and need a manual support"
                    );
                }
                s + "."
            }
            Delivery::SupportsFailed { error, .. } => {
                format!("Support generation failed: {error}.")
            }
            Delivery::IslandsScanned { id, islands, .. } => {
                if islands == 0 {
                    return;
                }
                format!(
                    "{}: {islands} island(s) at print resolution. See Issues.",
                    name(id, &self.editor)
                )
            }
            Delivery::CollisionChecked { found: None, .. } => return,
            Delivery::CollisionChecked {
                a,
                b,
                found: Some(c),
            } => {
                let plate = self.editor.scene().get(a).map(|o| o.plate());
                let layer = self.layer_at(plate.unwrap_or(self.editor.plate()), c.start.z);
                let (a, b) = (name(a, &self.editor), name(b, &self.editor));
                format!("{a} and {b} collide from layer {layer}. See Issues.")
            }
            Delivery::CheckFailed { error, .. } => format!("A check failed: {error}."),
            Delivery::HollowFailed { id, error } => format!(
                "Hollowing {} failed: {error}. It stays solid.",
                name(id, &self.editor)
            ),
            Delivery::RequestFailed { id, what, error } => {
                format!("{what} of {} failed: {error}.", name(id, &self.editor))
            }
            Delivery::Repaired { report, .. } => {
                if report.after.is_clean() {
                    "Repaired: the mesh is clean.".to_string()
                } else {
                    "Repaired what could be repaired; some defects remain.".to_string()
                }
            }
            Delivery::Oriented {
                overhang_before_mm2: b,
                overhang_after_mm2: a,
                protected: None,
                ..
            } => format!("Oriented: overhang area {b:.0} to {a:.0} mm²."),
            Delivery::Oriented {
                overhang_after_mm2: a,
                protected: Some(p),
                ..
            } => {
                let side = if p.after_mm2 < 0.5 {
                    "nothing to support on the protected side".to_string()
                } else {
                    format!(
                        "{:.0} mm² still to support on the protected side (was {:.0}); no orientation clears it",
                        p.after_mm2, p.before_mm2
                    )
                };
                // What protecting it cost, against the best the plain search finds.
                let extra = a - p.unprotected_best_mm2;
                let cost = if extra < 0.5 {
                    "at no cost in supported area".to_string()
                } else if p.unprotected_best_mm2 < 0.5 {
                    format!("{extra:.0} mm² more to support overall")
                } else {
                    format!(
                        "{extra:.0} mm² more to support overall (+{:.0}%)",
                        extra / p.unprotected_best_mm2 * 100.0
                    )
                };
                format!("Oriented: {side}, {cost}.")
            }
            Delivery::Drained { hollows: 0, .. } => {
                "There is no closed hollow to drain.".to_string()
            }
            Delivery::Drained {
                added, unsolved: 0, ..
            } => match added {
                0 => "The holes it has are enough.".to_string(),
                1 => "Drilled 1 hole. Check that you like the spot.".to_string(),
                n => format!("Drilled {n} holes. Check that you like the spots."),
            },
            Delivery::Drained {
                added, unsolved, ..
            } => format!(
                "Drilled {added} hole(s), but {unsolved} hollow(s) still can't drain. See Issues."
            ),
            Delivery::NotOriented { .. } => "Could not find a better orientation.".to_string(),
        };
        self.say(msg);
    }

    fn run(&mut self, act: Act, now: f64) {
        match act {
            Act::Cmd(c) => {
                self.apply(c);
            }
            Act::Begin => self.editor.begin(),
            Act::Commit => self.editor.commit(),
            Act::Select(id) => {
                if id != self.editor.selection() {
                    self.support_sel = None;
                }
                self.editor.select(id)
            }
            Act::SelectSupport(at) => {
                self.support_sel = at.and_then(|at| {
                    let o = self.selected()?;
                    Some(o.transform().inverse().transform_point3(at))
                });
            }
            Act::RemoveSupport => {
                let cmd = self
                    .selected_support()
                    .and_then(|(o, info)| crate::tools::remove_support(o, info.tip.contact));
                if let Some(cmd) = cmd {
                    self.apply(cmd);
                    self.support_sel = None;
                }
            }
            Act::TuneSupport(tune) => {
                let cmd = self
                    .selected_support()
                    .and_then(|(o, info)| crate::tools::tune_support(o, info.tip.contact, tune));
                if let Some(cmd) = cmd {
                    self.apply(cmd);
                }
            }
            Act::AddModelDialog => self.ask(Asked::Models, || {
                rfd::FileDialog::new()
                    .add_filter("Models", &["stl", "3mf"])
                    .pick_files()
                    .unwrap_or_default()
            }),
            Act::Picked(asked, paths) => {
                let first = paths[0].clone();
                match asked {
                    Asked::Models => {
                        for path in &paths {
                            self.add_model_file(path);
                        }
                    }
                    // Work done while the dialog was open was not part of what was agreed to go.
                    Asked::OpenProject if self.changed_since_agreed() => {
                        self.pending = Some(Pending::OpenPath(first));
                    }
                    Asked::OpenProject => self.open_project(first),
                    Asked::SaveProject => {
                        self.save_project(first);
                        // What "Save" in the unsaved-changes prompt held back goes ahead once
                        // the file is written (`poll_files`); not at all if no save started.
                        if !self.saving() {
                            self.after_save = None;
                        }
                    }
                    Asked::Slice(plate) => self.slice_plate(plate, first, None),
                    Asked::SliceAll => self.slice_all_to(first),
                    Asked::ExportText(text) => match oni_core::write_atomically(&first, |out| {
                        out.write_all(text.as_bytes())
                            .map_err(|e| oni_core::CoreError::Io(e.to_string()))
                    }) {
                        Ok(()) => self.say(format!("Exported {}.", first.display())),
                        Err(e) => self.say(format!("Could not export: {e}.")),
                    },
                    Asked::ImportProfiles => match std::fs::read_to_string(&first) {
                        Ok(text) => self.import_profiles(&text),
                        Err(e) => self.say(format!("Could not read {}: {e}.", first.display())),
                    },
                }
            }
            Act::AddPrimitive(p) => self.add_mesh(p.label(), p.build(20.0)),
            Act::AddSculpt(s) => self.add_mesh(s.name(), s.mesh()),
            Act::Arrange => {
                let plate = self.plate();
                let out = self.editor.arrange((plate.x, plate.y));
                self.say(if out.placed == 0 {
                    "Nothing to arrange.".to_string()
                } else if out.fits {
                    format!("Arranged {} object(s).", out.placed)
                } else {
                    format!(
                        "Arranged {} object(s), but they do not all fit on the plate.",
                        out.placed
                    )
                });
            }
            Act::Orient(id) => match self.editor.orient_work(id, self.prefs.orient_quality) {
                Ok(w) => self.workers.request(w),
                Err(e) => self.say(format!("{e}.")),
            },
            Act::SuggestDrains(id) => match self.editor.drain_work(id, self.drain_diameter_mm) {
                Ok(w) => self.workers.request(w),
                Err(e) => self.say(format!("{e}.")),
            },
            Act::Repair(id) => match self.editor.repair_work(id) {
                Ok(w) => self.workers.request(w),
                Err(e) => self.say(format!("{e}.")),
            },
            Act::Undo => {
                if self.editor.undo() {
                    self.say("Undone.");
                }
            }
            Act::Redo => {
                if self.editor.redo() {
                    self.say("Redone.");
                }
            }
            Act::New => {
                if !self.may_replace_scene(Pending::New) {
                    return;
                }
                // Keeps the printer and resin, as every slicer does.
                self.editor.reset();
                self.document += 1;
                self.name_prefix = String::new();
                self.project_path = None;
                self.focused_issue = None;
                self.frame_plate();
                self.say("New project.");
            }
            Act::Open => {
                if !self.may_replace_scene(Pending::Open) {
                    return;
                }
                self.agreed_to_lose = Some(self.editor.save_point());
                self.ask(Asked::OpenProject, || {
                    rfd::FileDialog::new()
                        .add_filter("Projects and Lychee scenes", &["oni", "lys"])
                        .pick_file()
                        .into_iter()
                        .collect()
                });
            }
            Act::Save => match self.project_path.clone() {
                Some(path) => self.save_project(path),
                None => self.run(Act::SaveAs, now),
            },
            Act::SaveAs => {
                let name = match oni_profiles::slugify(&self.name_prefix) {
                    s if s.is_empty() => "project.oni".to_string(),
                    s => format!("{s}.oni"),
                };
                self.ask(Asked::SaveProject, move || {
                    rfd::FileDialog::new()
                        .add_filter("OniSlicer project", &["oni"])
                        .set_file_name(name)
                        .save_file()
                        .into_iter()
                        .collect()
                });
            }
            Act::SetPrinter(id) => {
                let change = self.editor.set_printer(&self.reg, id);
                self.frame_plate();
                self.say_job_change(change.notice);
            }
            Act::SetResin(id) => {
                let change = self.editor.set_resin(&self.reg, id);
                self.say_job_change(change.notice);
            }
            Act::SetLayerHeight(um) => {
                let change = self.editor.set_layer_height(&self.reg, um);
                self.say_job_change(change.notice);
            }
            Act::RegenerateForLayers => {
                let ids: Vec<_> = self.for_other_layers().iter().map(|(id, _)| *id).collect();
                self.editor.begin();
                for id in ids {
                    self.apply(Command::GenerateSupports(id));
                }
                self.editor.commit();
            }
            Act::FocusIssue(i) => {
                if let Some(issue) = self.issues().get(i).cloned() {
                    self.stop_following();
                    self.focused_issue = Some(i);
                    self.editor.select(Some(issue.object));
                    if self.view2d {
                        // In the layer view: go to its layer and put it mid-screen.
                        let lh = self.editor.job().layer_height_um as f32 / 1000.0;
                        let z = match issue.kind {
                            IssueKind::Island { layer: Some(l), .. } => (l + 1) as f32 * lh,
                            IssueKind::Collision { .. } => {
                                self.layer_at(self.editor.plate(), issue.pos.z) as f32 * lh
                            }
                            _ => issue.pos.z,
                        };
                        self.clip_mm = Some(z.max(lh));
                        self.layers.center_mm = issue.pos.truncate();
                        self.layers.fit = false;
                    }
                    // Look at it from outside the part: along the line from the object's center
                    // through the issue, which is the one direction sure not to look through it.
                    let mut goal = self.cam;
                    goal.target = issue.pos;
                    if let Some((lo, hi)) = self.bounds(Some(issue.object)) {
                        let out = issue.pos - (lo + hi) * 0.5;
                        if out.truncate().length() > 0.5 {
                            goal.yaw = out.y.atan2(out.x);
                        }
                    }
                    // Islands hang underneath: look up at them a little.
                    goal.pitch = match issue.kind {
                        IssueKind::Island { .. } => -0.25,
                        // Along the plate, under the model.
                        IssueKind::WeakBase { .. } => 0.1,
                        _ => 0.45,
                    };
                    goal.distance = goal.distance.clamp(25.0, 70.0);
                    self.fly_to(goal, now);
                }
            }
            Act::SetBottleDetails(details) => {
                self.reg.set_bottle_details(details);
                self.library_changed();
            }
            Act::AddBottle { name, template } => {
                let Some(template) = self.bottle(&template) else {
                    return;
                };
                let printer = self
                    .editor
                    .job()
                    .printer
                    .clone()
                    .unwrap_or(ProfileId(String::new()));
                // The bottle's label usually starts with who makes it.
                let vendor = name.split_whitespace().next().unwrap_or("").to_owned();
                match self.reg.add_bottle(&name, &vendor, &template, &printer.0) {
                    Ok(id) => {
                        self.library_changed();
                        self.library.resin = Some(id.clone());
                        self.run(Act::SetResin(Some(id)), now);
                        self.say(format!(
                            "Added {name} with {}'s settings as a start. Run an exposure test.",
                            template.name
                        ));
                    }
                    Err(e) => self.say(format!("Not added: {e}.")),
                }
            }
            Act::RemoveBottle(id) => {
                let Some(resin) = self.bottle(&id) else {
                    return;
                };
                if self.reg.remove_bottle(&resin) {
                    self.library_changed();
                    self.say(format!("Removed {}.", resin.name));
                }
            }
            Act::ExportBottle(id) => {
                let Some(resin) = self.bottle(&id) else {
                    return;
                };
                let text = self.reg.export_bottle(&resin);
                self.export_text(&resin.short_name, text);
            }
            Act::SavePrinter(printer) => {
                let in_use = self.editor.job().printer.as_ref() == Some(&printer.meta.id);
                match self.reg.save_user_printer(*printer) {
                    Ok(()) => {
                        let notice = self.library_changed();
                        if in_use {
                            self.frame_plate();
                        }
                        if let Some(n) = notice {
                            self.say(n);
                        }
                    }
                    Err(e) => self.say(format!("Not saved: {e}.")),
                }
            }
            Act::ResetPrinter(id) => {
                if self.reg.reset_printer(&id.0) {
                    self.library_changed();
                    self.frame_plate();
                    self.say("The printer is as shipped again.");
                }
            }
            Act::AddPrinter { name, template } => {
                let Some(template) = self.reg.printer(&template.0).cloned() else {
                    return;
                };
                match self.reg.add_printer_like(&template, &name) {
                    Ok(id) => {
                        self.library_changed();
                        self.library.printer = Some(id);
                        self.say(format!("Added {name} as a copy of {}.", template.meta.name));
                    }
                    Err(e) => self.say(format!("Not added: {e}.")),
                }
            }
            Act::RemovePrinter(id) => {
                if self.reg.remove_user_printer(&id.0) {
                    self.library_changed();
                    self.frame_plate();
                    self.say("Removed the printer.");
                }
            }
            Act::ExportPrinter(id) => {
                let name = self
                    .reg
                    .printer(&id.0)
                    .map(|p| p.meta.short_name())
                    .unwrap_or_default();
                let text = self.reg.export_printer(&id.0);
                self.export_text(&name, text);
            }
            Act::ImportProfiles => self.ask(Asked::ImportProfiles, || {
                rfd::FileDialog::new()
                    .add_filter("OniSlicer profiles", &["toml"])
                    .pick_file()
                    .into_iter()
                    .collect()
            }),
            Act::SaveSettings(settings, provenance) => {
                let job = match self.job() {
                    Ok(job) => job,
                    Err(e) => return self.say(format!("No settings to change: {e}.")),
                };
                let was_mine = job.row.source == oni_profiles::ProfileSource::User;
                let um = settings.layer_height_um;
                match self
                    .reg
                    .set_user_row(&job.resin, &job.printer.meta.id, settings, provenance)
                {
                    Ok(_) => {
                        // The job is found again from the changed library; a row at a new
                        // layer height is also the one to use now.
                        self.bottles = self.reg.resins_by_bottle();
                        let change = if um == job.row.layer_height_um() {
                            self.editor.refresh_job(&self.reg)
                        } else {
                            self.editor.set_layer_height(&self.reg, um)
                        };
                        if um != job.row.layer_height_um() {
                            self.say(format!(
                                "Started your settings for {} at {um} µm; adjust the exposure and test.",
                                job.resin.name
                            ));
                        } else if !was_mine {
                            self.say(format!(
                                "Saved as your settings for {} on {}. The original is untouched.",
                                job.resin.name, job.printer.meta.name
                            ));
                        } else if let Some(n) = change.notice {
                            self.say(n);
                        }
                    }
                    Err(e) => self.say(format!("Not saved: {e}.")),
                }
            }
            Act::ResetSettings => {
                let Ok(job) = self.job() else { return };
                if self.reg.remove_user_row(&job.row.profile) {
                    let notice = self.library_changed();
                    self.say(notice.unwrap_or_else(|| {
                        "Removed your settings; the original ones are in use again.".into()
                    }));
                }
            }
            Act::FixIssue(i) => {
                let Some(issue) = self.issues().get(i).cloned() else {
                    return;
                };
                let Some(o) = self.editor.scene().get(issue.object) else {
                    return;
                };
                use crate::tools::SupportClick;
                // A raft joins the feet of all supports, which is the most grip there is.
                if let IssueKind::WeakBase { .. } = issue.kind {
                    let mut cfg = *o.support_cfg();
                    if !o.supports_on() {
                        return self.say(
                            "Turn it onto a larger flat side, or give it supports with a raft.",
                        );
                    }
                    if cfg.raft.is_some() {
                        return self.say("Give it more supports, or a wider raft.");
                    }
                    cfg.raft = Some(oni_geo::support::Raft::default());
                    let id = issue.object;
                    self.editor.select(Some(id));
                    self.editor.begin();
                    self.apply(Command::SetSupportConfig(id, cfg));
                    self.apply(Command::GenerateSupports(id));
                    self.editor.commit();
                    self.focused_issue = None;
                    return self.say("Adding a raft under the supports.");
                }
                let (cmd, done, failed) = match issue.kind {
                    IssueKind::WeakBase { .. } => return,
                    IssueKind::Island { .. } | IssueKind::Unreached => (
                        // The finding is a point in or near the model: the support goes on the
                        // surface nearest to it.
                        crate::pick::closest_on_surface(o, issue.pos).and_then(|p| {
                            match crate::tools::support_click(o, p) {
                                SupportClick::Add(cmd) => Some(cmd),
                                SupportClick::Select(_) => None,
                            }
                        }),
                        "Added a support there.",
                        "There is already a support at that spot; try a heavier one or one beside it.",
                    ),
                    IssueKind::Collision { .. } => (None, "", "Move one of the two away."),
                    IssueKind::Overloaded => (
                        None,
                        "",
                        "Place another support beside it, or use a denser spacing.",
                    ),
                    IssueKind::Trap { .. } => (
                        crate::tools::open_void(o, issue.pos, false, self.drain_diameter_mm),
                        "Drilled a drain hole into the trap.",
                        "Found no way to drill into that trap; place a hole by hand.",
                    ),
                    // Resin has to get in where the pocket starts, before it can pull.
                    IssueKind::Cup { .. } => (
                        o.voids()
                            .and_then(|v| v.cups.iter().find(|c| c.centroid == issue.pos))
                            .map(|c| c.vent_spot(self.drain_diameter_mm * 0.5))
                            .and_then(|at| {
                                crate::tools::open_void(o, at, true, self.drain_diameter_mm)
                            }),
                        "Drilled a vent hole on the plate side of the pocket.",
                        "Found no way to vent that pocket; place a hole near its plate side by hand.",
                    ),
                };
                match cmd {
                    Some(cmd) => {
                        self.editor.select(Some(issue.object));
                        self.apply(cmd);
                        // The list is about to change under this index.
                        self.focused_issue = None;
                        self.say(done);
                    }
                    None => self.say(failed),
                }
            }
            Act::Focus(on) => {
                self.focus = on;
                // Chosen by hand now, whoever turned it on: the simulator leaves it alone.
                self.focus_by_sim = false;
                self.say(if on {
                    "Focus mode. Tab or Esc brings the panels back."
                } else {
                    ""
                });
            }
            Act::ViewFrom(dir) => {
                let goal = crate::viewcube::looking_from(&self.cam, dir);
                self.fly_to(goal, now);
            }
            Act::View(preset) => {
                let mut goal = self.cam;
                goal.look_from(preset);
                self.fly_to(goal, now);
            }
            Act::FrameAll | Act::FrameSelection => {
                let only = match act {
                    Act::FrameSelection => self.editor.selection(),
                    _ => None,
                };
                let plate = self.plate();
                let (lo, hi) = self
                    .bounds(only)
                    .unwrap_or((Vec3::ZERO, Vec3::new(plate.x, plate.y, plate.z * 0.35)));
                let mut goal = self.cam;
                goal.frame(lo, hi, self.view_aspect);
                self.fly_to(goal, now);
            }
            Act::Slice => {
                self.slice_all = false;
                self.request_slice();
            }
            Act::SliceAll => {
                self.slice_all = true;
                self.request_slice();
            }
            Act::SetPlate(plate) => {
                self.editor.set_plate(plate);
            }
            Act::AddPlate => {
                if self.editor.in_transaction() {
                    self.editor.commit();
                }
                let plate = match self.editor.add_plate() {
                    Ok(plate) => plate,
                    Err(e) => return self.say(format!("Cannot add a plate: {e}.")),
                };
                self.say(format!(
                    "Added {}. It prints with the same resin and layer height; change them \
                     above for this plate alone.",
                    self.plate_name(plate)
                ));
            }
            Act::RemovePlate(plate) => {
                let name = self.plate_name(plate);
                self.apply(Command::RemovePlate(plate));
                if !self.editor.scene().plates().contains(&plate) {
                    self.say(format!("Removed {name}. Undo brings it back."));
                }
            }
            Act::MoveToNewPlate(id) => {
                if self.editor.in_transaction() {
                    self.editor.commit();
                }
                self.editor.begin();
                let plate = match self.editor.add_plate() {
                    Ok(plate) => plate,
                    Err(e) => {
                        self.editor.cancel();
                        return self.say(format!("Cannot add a plate: {e}."));
                    }
                };
                self.apply(Command::MoveToPlate(id, plate));
                self.editor.commit();
                self.editor.select(Some(id));
                self.say(format!("Moved to {}, a new plate.", self.plate_name(plate)));
            }
            Act::MoveToPlate(id, plate) => {
                let name = self.plate_name(plate);
                self.apply(Command::MoveToPlate(id, plate));
                if self
                    .editor
                    .scene()
                    .get(id)
                    .is_some_and(|o| o.plate() == plate)
                {
                    self.say(format!("Moved to {name}."));
                }
            }
            Act::SliceAnyway => self.start_slice(),
            Act::SetFormat(format) => {
                // The printer's own format is "no choice made", so it follows a printer switch.
                let printers = self.job().ok().map(|j| j.printer.default_format);
                let change = self
                    .editor
                    .set_format(&self.reg, format.filter(|f| Some(*f) != printers));
                if let Some(n) = change.notice {
                    self.say(n);
                }
            }
            Act::OpenPath(path) => {
                if self.may_replace_scene(Pending::OpenPath(path.clone())) {
                    self.open_project(path);
                }
            }
            Act::Quit => {
                if self.may_replace_scene(Pending::Quit) {
                    self.quit_confirmed = true;
                }
            }
            Act::StepLayer(by) if self.sim.is_some() => {
                if let Some(sim) = &mut self.sim {
                    sim.playing = false;
                    sim.set_layer((sim.layer() as i64 + by as i64).max(0) as u32);
                }
            }
            Act::PickSide(pick) => {
                self.side_pick = pick;
                match pick {
                    Some(SidePick::KeepClean) => self.say(
                        "Click the model on the side that should come out clean. Esc cancels.",
                    ),
                    Some(SidePick::Down) => {
                        self.say("Click the face to put on the plate. Esc cancels.");
                    }
                    None => {}
                }
            }
            Act::PlaceOnFace {
                object,
                point,
                normal,
            } => {
                self.side_pick = None;
                self.editor.select(Some(object));
                let Some(o) = self.selected() else {
                    return;
                };
                let local = o.transform().inverse().transform_point3(point);
                let turned = crate::tools::face_down(o, point, normal);
                if o.locked() {
                    return self.say("This model is locked, so it stays as it is.");
                }
                self.apply(Command::SetPlacement(object, turned));
                // A face in a hollow looks down now, but the model stands on what sticks out.
                let height = self.selected().map_or(0.0, |o| {
                    o.transform().transform_point3(local).z - o.lift_mm()
                });
                self.say(if height > 0.1 {
                    "That face looks down now, but the model stands on a lower part."
                } else {
                    "Placed on that face."
                });
            }
            Act::Mirror(id, axis) => {
                if self.editor.scene().get(id).is_some_and(|o| o.locked()) {
                    return self.say("This model is locked, so it stays as it is.");
                }
                self.apply(Command::Mirror(id, axis));
                self.support_sel = None;
                self.say("Mirrored.");
            }
            Act::Duplicate(id, count) => {
                let plate = self.plate();
                // A slice that was waiting for the plate to settle was asked for before this.
                self.slice_wanted = false;
                match self.editor.duplicate(id, count, (plate.x, plate.y)) {
                    Ok(copies) => {
                        self.support_sel = None;
                        self.say(match copies.len() {
                            0 => "No free spot for a copy. Arrange may make room, or right-click the \
                                  object to put one on a new plate."
                                .to_string(),
                            n if n < count => {
                                format!(
                                    "Added {n} of {count} copies: no free spot is left. Arrange \
                                     may make room."
                                )
                            }
                            1 => "Added a copy.".to_string(),
                            n => format!("Added {n} copies."),
                        });
                    }
                    Err(e) => self.say(format!("Cannot copy it: {e}.")),
                }
            }
            Act::DuplicateToNewPlate(id) => {
                let Some(placement) = self.editor.scene().get(id).map(|o| o.placement()) else {
                    return;
                };
                self.slice_wanted = false;
                if self.editor.in_transaction() {
                    self.editor.commit();
                }
                self.editor.begin();
                let made = self.editor.add_plate().and_then(|plate| {
                    let copy = self
                        .editor
                        .apply(Command::Duplicate(id, placement))?
                        .expect("Duplicate returns the copy's id");
                    self.editor.apply(Command::MoveToPlate(copy, plate))?;
                    Ok((copy, plate))
                });
                match made {
                    Ok((copy, plate)) => {
                        self.editor.commit();
                        self.support_sel = None;
                        self.editor.select(Some(copy));
                        self.say(format!(
                            "The copy is on {}, a new plate.",
                            self.plate_name(plate)
                        ));
                    }
                    Err(e) => {
                        self.editor.cancel();
                        self.say(format!("Cannot add a plate: {e}."));
                    }
                }
            }
            Act::Protect { object, normal } => {
                self.side_pick = None;
                let Some(o) = self.editor.scene().get(object) else {
                    return;
                };
                // Into the mesh's own frame, so the mark turns with the model. A normal goes
                // back through the transform by its transpose.
                let dir = glam::Mat3::from_mat4(o.transform()).transpose() * normal;
                let reach_deg = o
                    .protected_side()
                    .map_or(oni_scene::ProtectedSide::DEFAULT_REACH_DEG, |s| s.reach_deg);
                self.editor.select(Some(object));
                let side = oni_scene::ProtectedSide { dir, reach_deg };
                if self
                    .apply(Command::SetProtectedSide(object, Some(side)))
                    .is_some()
                    || self
                        .selected()
                        .is_some_and(|o| o.protected_side().is_some())
                {
                    self.say("Marked. Auto-orient now keeps that side away from the supports.");
                }
            }
            Act::Simulate => {
                let job = match self.job() {
                    Ok(job) => job,
                    Err(e) => return self.say(format!("Nothing to simulate yet: {e}.")),
                };
                let layers = self.print_time(&job).0;
                if layers == 0 {
                    return self.say("Nothing to simulate: the plate is empty.");
                }
                if !self.editor.is_settled() {
                    return self.say(
                        "Still computing supports or hollowing; simulate when it has finished.",
                    );
                }
                self.end_following();
                self.sim = Some(crate::sim::Sim::new(&job, layers, self.clip_mm));
                self.tool = Tool::Select;
                // The simulator is something to watch: give it the window.
                if !self.focus {
                    self.focus = true;
                    self.focus_by_sim = true;
                }
                self.say("Simulating the print. Space plays and pauses, Esc closes.");
            }
            Act::StopSimulation => {
                if let Some(sim) = self.sim.take() {
                    self.clip_mm = sim.saved_clip;
                    if self.focus_by_sim {
                        self.focus = false;
                        self.focus_by_sim = false;
                    }
                    self.say("");
                }
            }
            Act::SetPrefs(prefs) => {
                self.prefs = Prefs {
                    sim_play_seconds: prefs.sim_play_seconds.clamp(5.0, 3600.0),
                    ..prefs
                };
                self.editor.set_auto_check(self.prefs.auto_check);
            }
            Act::CheckNow => self.editor.request_check(),
            Act::ShowSmallCups(on) => {
                self.small_cups = on;
                // The list changes under this index.
                self.focused_issue = None;
            }
            Act::ToggleSimulation => {
                if let Some(sim) = &mut self.sim {
                    sim.toggle();
                }
            }
            Act::FollowSlice => self.follow_slice(),
            Act::CloseSliceReport => self.slice_report = None,
            Act::ViewSliced => {
                let plate = self.slice_report.as_ref().and_then(|r| r.plates.first());
                if let Some(plate) = plate.map(|p| p.plate) {
                    // On a plate of the slice already: stay there.
                    if self
                        .slice_report
                        .as_ref()
                        .is_some_and(|r| r.plates.iter().all(|p| p.plate != self.editor.plate()))
                    {
                        self.show_plate(plate);
                    }
                    self.view2d = true;
                    self.layers.fit = true;
                    self.layers.fit_models = true;
                }
            }
            Act::ShowSlicedIsland(p, i) => {
                let Some(report) = &mut self.slice_report else {
                    return;
                };
                let Some(plate) = report.plates.get(p) else {
                    return;
                };
                let Some(island) = plate.islands.get(i).copied() else {
                    return;
                };
                let (id, um) = (plate.plate, plate.layer_height_um);
                report.at = Some((p, i));
                self.show_plate(id);
                self.focused_issue = None;
                self.view2d = true;
                self.clip_mm = Some((island.layer + 1) as f32 * um as f32 / 1000.0);
                self.layers.look_at(island.pos_mm);
            }
            Act::ShowCollision(plate) => {
                self.show_plate(plate);
                let hit = |i: &Issue| matches!(i.kind, IssueKind::Collision { .. });
                if let Some(i) = self.issues().iter().position(hit) {
                    self.run(Act::FocusIssue(i), now);
                }
            }
            Act::ShowTrap(plate) => {
                self.show_plate(plate);
                if let Some(i) = self.traps_on(plate).next() {
                    self.run(Act::FocusIssue(i), now);
                }
            }
            Act::StepLayer(by) => {
                self.stop_following();
                let lh = self.editor.job().layer_height_um as f32 / 1000.0;
                let top = self.plate_height_mm;
                if lh > 0.0 && top > 0.0 {
                    let z = self.clip_mm.unwrap_or(top).min(top) + by as f32 * lh;
                    // At the very top nothing is cut.
                    self.clip_mm = (z < top - lh * 0.5).then_some(z.max(lh));
                }
            }
            Act::LayoutTool(tool) => {
                self.layout_tool = tool;
                self.side_pick = None;
                if let Some(mode) = tool.mode() {
                    self.gizmo_mode = mode;
                }
                self.show_left_panel();
            }
            Act::PrepareTool(tool) => {
                self.prepare_tool = tool;
                self.show_left_panel();
                self.run(Act::SetTool(tool.tool()), now);
            }
            Act::SetTool(tool) => {
                use crate::tools::PrepareTool as P;
                // The rail follows: a click tool has its own panel, and putting one down
                // (Esc) goes back to the panel beside it.
                self.prepare_tool = match (tool, self.prepare_tool) {
                    (Tool::Drain, _) => P::Drain,
                    (Tool::Supports | Tool::Block, _) => P::Edit,
                    (Tool::Select, P::Drain) => P::Hollow,
                    (Tool::Select, P::Edit) => P::Supports,
                    (Tool::Select, other) => other,
                };
                self.tool = tool;
                self.support_sel = None;
            }
            Act::ToolClick {
                object,
                point,
                normal,
            } => {
                let Some(o) = self.editor.scene().get(object) else {
                    return;
                };
                use crate::tools::SupportClick;
                let cmd = match self.tool {
                    Tool::Select => return,
                    Tool::Drain => {
                        crate::tools::drain_click(o, point, normal, self.drain_diameter_mm)
                    }
                    Tool::Block => {
                        crate::tools::block_click(o, point, normal, self.block_diameter_mm)
                    }
                    Tool::Supports => match crate::tools::support_click(o, point) {
                        SupportClick::Select(at) => {
                            return self.run(Act::SelectSupport(Some(at)), now)
                        }
                        SupportClick::Add(cmd) => cmd,
                    },
                };
                let added = self.tool == Tool::Supports;
                self.apply(cmd);
                if added {
                    // The new support is the one being worked on.
                    self.run(Act::SelectSupport(Some(point)), now);
                }
            }
            Act::Generate(id) => {
                // Generate means the automatic supports too, whatever a hand-placed start
                // left switched off.
                let manual_only = self
                    .editor
                    .scene()
                    .get(id)
                    .filter(|o| o.support_edits().manual_only)
                    .map(|o| {
                        let mut e = o.support_edits().clone();
                        e.manual_only = false;
                        e
                    });
                match manual_only {
                    Some(edits) => self.apply(Command::SetSupportEdits(id, edits)),
                    None => self.apply(Command::GenerateSupports(id)),
                };
            }
            Act::CancelSlice => {
                self.slice_wanted = false;
                self.slice_queue.clear();
                self.slice_concerns = None;
                if let Some(run) = &self.slice {
                    run.cancel.cancel();
                    self.say("Cancelling the slice…");
                }
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        // A dialog owns the keyboard while it is open: Esc closes it, and nothing behind it
        // should also hear the key.
        let dialog = self.show_settings
            || self.library.open
            || self.show_prefs
            || self.show_about
            || self.pending.is_some()
            || self.slice_concerns.is_some();
        if ctx.egui_wants_keyboard_input() || dialog {
            return;
        }
        let selection = self.editor.selection();
        let (tool, stage) = (self.tool, self.stage);
        let simulating = self.sim.is_some();
        let picking = self.side_pick.is_some();
        let focus = self.focus;
        let acts = &mut self.acts;
        ctx.input_mut(|i| {
            use egui::{Key, Modifiers as M};
            if i.consume_shortcut(&keys::REDO_SHIFT) || i.consume_shortcut(&keys::REDO) {
                acts.push(Act::Redo);
            } else if i.consume_shortcut(&keys::UNDO) {
                acts.push(Act::Undo);
            }
            if i.consume_shortcut(&keys::SAVE_AS) {
                acts.push(Act::SaveAs);
            } else if i.consume_shortcut(&keys::SAVE) {
                acts.push(Act::Save);
            }
            if i.consume_shortcut(&keys::NEW) {
                acts.push(Act::New);
            }
            if i.consume_shortcut(&keys::OPEN) {
                acts.push(Act::Open);
            }
            if i.consume_shortcut(&keys::DUPLICATE) {
                // Adding a model belongs to these two stages, like removing one.
                if let Some(id) = selection.filter(|_| !simulating && stage != Stage::Export) {
                    acts.push(Act::Duplicate(id, 1));
                }
            }
            if i.key_pressed(Key::F) {
                acts.push(if selection.is_some() {
                    Act::FrameSelection
                } else {
                    Act::FrameAll
                });
            }
            if i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace) {
                if tool == Tool::Supports {
                    // While editing supports, Delete is about supports, never the model.
                    acts.push(Act::RemoveSupport);
                } else if let Some(id) = selection.filter(|_| tool != Tool::Block) {
                    acts.push(Act::Cmd(Command::Remove(id)));
                }
            }
            for (key, by) in [
                (Key::ArrowUp, 1),
                (Key::ArrowDown, -1),
                (Key::PageUp, 10),
                (Key::PageDown, -10),
            ] {
                if i.key_pressed(key) {
                    acts.push(Act::StepLayer(by));
                }
            }
            // Tab would otherwise move the keyboard focus between widgets.
            if i.consume_key(M::NONE, Key::Tab) {
                acts.push(Act::Focus(!focus));
            }
            if simulating && i.key_pressed(Key::Space) {
                acts.push(Act::ToggleSimulation);
            }
            if i.key_pressed(Key::Escape) {
                acts.push(if simulating {
                    Act::StopSimulation
                } else if picking {
                    Act::PickSide(None)
                } else if focus && tool == Tool::Select {
                    Act::Focus(false)
                } else if tool != Tool::Select {
                    Act::SetTool(Tool::Select)
                } else {
                    Act::Select(None)
                });
            }
            if stage == Stage::Layout && i.modifiers.is_none() {
                for mode in Mode::ALL {
                    if i.key_pressed(mode.key()) {
                        acts.push(Act::LayoutTool(crate::tools::LayoutTool::of(mode)));
                    }
                }
            }
        });
    }
}

/// The shortcuts the menus name.
pub mod keys {
    use egui::{Key, KeyboardShortcut as Sc, Modifiers as M};
    pub const NEW: Sc = Sc::new(M::COMMAND, Key::N);
    pub const OPEN: Sc = Sc::new(M::COMMAND, Key::O);
    pub const SAVE: Sc = Sc::new(M::COMMAND, Key::S);
    pub const SAVE_AS: Sc = Sc::new(M::COMMAND.plus(M::SHIFT), Key::S);
    pub const DUPLICATE: Sc = Sc::new(M::COMMAND, Key::D);
    pub const UNDO: Sc = Sc::new(M::COMMAND, Key::Z);
    pub const REDO: Sc = Sc::new(M::COMMAND, Key::Y);
    pub const REDO_SHIFT: Sc = Sc::new(M::COMMAND.plus(M::SHIFT), Key::Z);
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let job = self.editor.job();
        let ids = (
            job.printer.as_ref().map(|p| p.0.clone()),
            job.resin.as_ref().map(|r| r.0.clone()),
            job.layer_height_um,
        );
        eframe::set_value(storage, "job", &ids);
        let recent: Vec<String> = self
            .recent
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        eframe::set_value(storage, "recent", &recent);
        eframe::set_value(storage, "user_profiles", &self.reg.user_profiles());
        eframe::set_value(storage, "prefs", &self.prefs);
        eframe::set_value(storage, "support_presets", &self.presets);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let started = std::time::Instant::now();
        self.ui_frame(ui, frame);
        #[cfg(target_os = "macos")]
        crate::macos::set_unsaved(self.saving() || self.editor.has_unsaved_changes());
        self.frame_stats.end(started);
        // A frame this long is what makes the desktop offer to kill the window. Nothing should
        // take it any more (files are read and written on their own thread); if something
        // does, the terminal says when, and the status line says what was going on.
        let held = started.elapsed().as_secs_f32();
        if held > 1.0 {
            eprintln!(
                "onislicer: one frame held the window {held:.1} s (status: {:?})",
                self.status
            );
        }
    }
}

impl App {
    fn ui_frame(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);

        // Results from the background, and the work the scene now needs. While slicing, the slicer
        // has the processor to itself.
        self.editor.hold_checks(self.slice.is_some());
        let delivered = self.workers.pump(&mut self.editor);
        // A landed shell or support structure changes what is on the plate.
        let landed = !delivered.is_empty();
        for d in delivered {
            self.report(d);
        }
        self.poll_slice();
        self.tick_follow(now);
        self.poll_dialog(now);
        let files_landed = self.poll_files(now);
        self.tick_simulation(ctx.input(|i| i.stable_dt));
        if self.sim.as_ref().is_some_and(|s| s.playing) {
            ctx.request_repaint();
        }
        if self.slice_wanted && self.targets_settled() {
            self.request_slice();
        }
        if self.animate_camera(now) || self.slice.is_some() {
            ctx.request_repaint();
        }
        self.shortcuts(&ctx);
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            self.open_given(dropped, now);
        }
        #[cfg(target_os = "macos")]
        {
            let (files, quit) = crate::macos::take();
            if !files.is_empty() {
                self.open_given(files, now);
            }
            if quit {
                self.run(Act::Quit, now);
            }
        }

        // Closing the window with unsaved changes asks first. While a project is being written
        // the window stays until it is on disk, then closes as asked.
        let close_asked = ctx.input(|i| i.viewport().close_requested());
        if self.saving() {
            if close_asked {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if !self.quit_confirmed && !self.close_after_save {
                    self.close_after_save = true;
                    self.say("Closing once the project is saved.");
                }
            }
        } else if close_asked && !self.quit_confirmed {
            if self.editor.has_unsaved_changes() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.pending = Some(Pending::Quit);
            }
        } else if self.quit_confirmed {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.close_after_save {
            // Asks again, so work left unsaved (an edit made during the save, a failed save)
            // still gets the prompt.
            self.close_after_save = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.stage != Stage::Layout {
            self.side_pick = None;
        }
        // A click tool belongs to the Prepare stage; leaving the stage puts it down.
        self.sync_tool();
        crate::settings::window(self, &ctx);
        crate::library::window(self, &ctx);
        crate::panels::prefs_window(self, &ctx);
        crate::panels::about_window(self, &ctx);
        crate::panels::slice_prompt(self, &ctx);
        crate::panels::unsaved_prompt(self, &ctx, now);
        crate::panels::lychee_notice(self, &ctx);

        crate::panels::top_bar(self, ui);
        crate::panels::status_bar(self, ui);
        if !self.focus {
            crate::panels::tools(self, ui);
            crate::panels::plate(self, ui);
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                crate::panels::sim_bar(self, ui);
                if self.view2d {
                    crate::layers::show(self, ui);
                } else {
                    crate::view3d::show(self, ui, frame);
                }
            });

        // A drag that ended without its field noticing (the panel changed under it) must not
        // leave a transaction open: nothing is computed while one is.
        if self.editor.in_transaction()
            && self.acts.is_empty()
            && !ctx.input(|i| i.pointer.any_down())
        {
            self.editor.commit();
            // The work the drag calls for is handed out at the start of a frame.
            ctx.request_repaint();
        }

        // Apply what the user asked for, in the order they asked.
        let acts = std::mem::take(&mut self.acts);
        let changed = landed || files_landed || !acts.is_empty();
        for act in acts {
            self.run(act, now);
        }
        if changed {
            // Another plate (picked, added, removed, or brought back by undo): what was shown
            // of the last one does not carry over.
            if self.editor.plate() != self.shown_plate {
                if self.sim.is_some() {
                    self.run(Act::StopSimulation, now);
                }
                self.enter_plate();
            }
            self.refresh_plate_height();
            // The issue the user was looking at may be gone.
            if self.focused_issue.is_some_and(|i| i >= self.issues().len()) {
                self.focused_issue = None;
            }
            ctx.request_repaint();
        }
    }
}

mod files;
#[cfg(test)]
mod perf;
#[cfg(test)]
mod shots;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sliced::Traps;

    fn app() -> App {
        App::with(None, || {})
    }

    /// Let the background work finish, delivering as the frame loop would.
    fn settle(app: &mut App) {
        // Generous: an unoptimised test build scans islands slowly.
        for _ in 0..60_000 {
            let delivered = app.workers.pump(&mut app.editor);
            for d in delivered {
                app.report(d);
            }
            if app.editor.is_settled()
                && app.editor.is_checked()
                && app.workers.activity().is_none()
            {
                app.refresh_plate_height();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("background work did not settle");
    }

    #[test]
    fn output_names_say_what_the_file_is_for() {
        assert_eq!(
            output_name(
                "Alien skull!",
                "saturn4ultra12k",
                "sunlu-abs-black",
                50,
                43_380.0,
                "goo"
            ),
            "alien-skull_saturn4ultra12k_sunlu-abs-black_50um_12h03m.goo"
        );
        assert_eq!(
            output_name("  ", "p", "", 35, 20.0, "ctb"),
            "plate-1_p_35um_1m.ctb"
        );
        assert_eq!(
            output_name("a/b", "p", "r", 35, 0.0, "goo"),
            "a-b_p_r_35um.goo"
        );
    }

    /// A clean plate has nothing to warn about; a sealed hollow cube has a resin trap, and asking
    /// to slice shows it instead of starting. Too tall for the printer cannot be waved away.
    #[test]
    fn slicing_a_plate_with_problems_asks_first() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        settle(&mut app);
        let plate = app.editor.plate();
        assert!(
            app.concerns_on(plate).is_empty(),
            "{:?}",
            app.concerns_on(plate)
        );
        let ml = app.volume_ml();
        assert!((ml - 8.0).abs() < 0.05, "a 20 mm cube is 8 ml, got {ml}");
        let job = app.job().unwrap();
        let (layers, seconds) = app.print_time(&job);
        assert_eq!(layers, 400);
        assert!(seconds > 600.0);
        assert!(app
            .output_name(&job)
            .starts_with("plate-1_saturn4ultra12k_elegoo-standard-grey_50um_"));

        let cube = app.editor.scene().objects()[0].id();
        app.run(Act::Cmd(Command::SetHollow(cube, Some(2.0))), 0.0);
        // Asked while hollowing still runs: it waits for that.
        app.run(Act::Slice, 0.0);
        assert!(app.slice_wanted && app.slice_concerns.is_none());
        settle(&mut app);
        // Taller than the printer builds (set directly: a real 230 mm part is slow to check).
        app.plate_height_mm = 230.0;
        app.request_slice();
        let shown = app
            .slice_concerns
            .clone()
            .expect("problems are shown first");
        let has = |what: &str, blocks| {
            let mut found = shown.iter().filter(|c| c.text.contains(what));
            found.next().is_some_and(|c| c.blocks == blocks)
        };
        assert!(has("tall", true), "{shown:?}");
        assert!(has("resin trap", false), "{shown:?}");
        assert!(app.slice.is_none(), "nothing started");
        app.run(Act::CancelSlice, 0.0);
        assert!(app.slice_concerns.is_none());
    }

    /// A part cut off by an edge of the plate, one that is not on it at all and one sunk below it
    /// are each named before slicing, and can be sliced anyway.
    #[test]
    fn what_is_off_the_plate_is_named() {
        let mut app = cube_app();
        let plate = app.editor.plate();
        let id = app.editor.scene().objects()[0].id();
        let at = |app: &mut App, x: f32, z: f32| {
            let mut p = app.editor.scene().get(id).unwrap().placement();
            let (lo, _) = app.bounds(Some(id)).unwrap();
            p.pos_mm[0] += x - lo.x;
            p.pos_mm[2] += z - lo.z;
            app.run(Act::Cmd(Command::SetPlacement(id, p)), 0.0);
            app.refresh_plate_height();
            app.concerns_on(plate)
        };
        let wide = app.plate().x;
        assert!(at(&mut app, 0.0, 0.0).is_empty(), "flush with the edge");
        assert!(at(&mut app, wide - 20.0, 0.0).is_empty());
        for (x, z, what) in [
            (-1.0, 0.0, "sticks out"),
            (wide - 19.0, 0.0, "sticks out"),
            (50.0, -1.0, "sticks out"),
            (-30.0, 0.0, "is off the plate"),
            (wide + 5.0, 0.0, "is off the plate"),
        ] {
            let found = at(&mut app, x, z);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(
                found[0].text.contains(what) && !found[0].blocks,
                "{found:?}"
            );
        }
        let n = |k: usize| names(&["A", "B", "C", "D"].map(String::from)[..k]);
        assert_eq!(n(2), "A and B");
        assert_eq!(n(3), "A, B and C");
        assert_eq!(n(4), "A, B and 2 more");
    }

    /// Slice starts at once, with the checks still owed. What it finds itself is on the card, and
    /// a row there goes to the island's layer.
    #[test]
    fn a_slice_does_not_wait_for_the_checks() {
        use egui_kittest::kittest::Queryable;
        let path = std::env::temp_dir().join(format!("oni-at-once-{}.goo", std::process::id()));
        let mut h = egui_kittest::Harness::builder()
            .with_size([1400.0, 900.0])
            .with_max_steps(u64::MAX)
            .build_eframe(|cc| App::new(cc, Vec::new()));
        let app = h.state_mut();
        app.prefs.follow_slice = false;
        for act in [
            Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())),
            Act::SetResin(Some("elegoo/standard-grey".into())),
            Act::SetLayerHeight(50),
            Act::AddPrimitive(Primitive::Cube),
        ] {
            app.run(act, 0.0);
        }
        // A small cube that hangs 1 mm above the plate.
        let id = app.editor.scene().objects()[0].id();
        let mut p = app.editor.scene().get(id).unwrap().placement();
        p.scale_pct = [10.0; 3];
        p.pos_mm[2] = 1.0;
        app.run(Act::Cmd(Command::SetPlacement(id, p)), 0.0);
        let plate = app.editor.plate();
        assert!(!app.editor.is_plate_checked(plate));
        app.fake_pick = vec![path.clone()];
        app.run(Act::Slice, 0.0);
        assert!(!app.slice_wanted && app.slice_concerns.is_none());
        answer(app);
        assert!(app.slice.is_some() && !app.editor.is_plate_checked(plate));
        while h.state_mut().slice.is_some() {
            h.step();
            if h.state_mut().slice.is_some() {
                assert!(h.state_mut().editor.checks_held());
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        std::fs::remove_file(&path).unwrap();

        // The checks carry on by themselves, and the card says so until they are done.
        for _ in 0..20_000 {
            h.step();
            if h.state_mut().editor.is_plate_checked(plate) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        h.step();
        h.get_by_label_contains("1 island found");
        h.get_by_label_contains("No resin traps");
        assert!(!h.state_mut().view2d, "it stays in the view it was in");
        h.get_by_label("Layer 21").click();
        for _ in 0..3 {
            h.step();
        }
        let app = h.state_mut();
        assert!(app.view2d);
        assert_eq!(crate::layers::layer_at(app.clip_mm, 50, 60), 20);

        // Another state of the plate: the rows would point at the wrong thing.
        app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
        let report = app.slice_report.as_ref().unwrap();
        assert_eq!(app.traps_after(&report.plates[0]), Traps::Changed);
        h.step();
        h.get_by_label("Close").click();
        for _ in 0..3 {
            h.step();
        }
        assert!(h.state_mut().slice_report.is_none());
    }

    /// A second plate starts with the first one's resin and layer height and then has its own;
    /// suggested file names say which plate; moving an object to a new plate is one step.
    #[test]
    fn plates_have_their_own_job_and_file_names() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::SetLayerHeight(50), 0.0);
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
        let first = app.editor.plate();
        let ball = app.editor.scene().objects()[1].id();
        app.run(Act::AddPlate, 0.0);
        let empty = app.volume_ml();
        assert!(empty == 0.0 && empty.is_sign_positive(), "not -0.0 ml");
        app.run(Act::Undo, 0.0);

        app.run(Act::MoveToNewPlate(ball), 0.0);
        let second = app.editor.plate();
        assert_ne!(first, second);
        assert_eq!(app.editor.scene().get(ball).unwrap().plate(), second);
        assert_eq!(app.editor.selection(), Some(ball));
        assert_eq!(app.editor.job().layer_height_um, 50, "copied from plate 1");
        app.run(Act::SetLayerHeight(30), 0.0);
        assert_eq!(app.editor.job_of(first).layer_height_um, 50);

        let name = |app: &App, plate| {
            let job = app.editor.resolved_job_of(plate, &app.reg).unwrap();
            app.output_name_of(plate, &job)
        };
        assert!(
            name(&app, first).starts_with("plate-1_"),
            "{}",
            name(&app, first)
        );
        assert!(name(&app, second).starts_with("plate-2_"));
        // Nothing typed: the name field is empty and shows the plate's own name.
        assert!(app.name_prefix.is_empty());
        assert_eq!(app.default_name_of(second), "plate-2");
        assert!(name(&app, second).contains("_30um"));
        app.name_prefix = "Dragons".into();
        assert!(name(&app, second).starts_with("dragons-plate-2_"));
        assert_eq!(app.plates_to_slice(), vec![first, second]);

        // Undo puts the ball back on plate 1 and removes the new plate, in one step.
        app.run(Act::Undo, 0.0);
        assert_eq!(app.editor.scene().plates(), &[first]);
        assert_eq!(app.editor.scene().get(ball).unwrap().plate(), first);
    }

    /// Let the (faked) file dialog answer and the file work after it finish, as the frame loop
    /// would.
    fn answer(app: &mut App) {
        for _ in 0..20_000 {
            app.poll_dialog(0.0);
            app.poll_files(0.0);
            if app.dialog.is_none() && app.file_task.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("the dialog never answered");
    }

    /// Any face can be put down, from any rotation, and ends up level on the plate.
    #[test]
    fn a_clicked_face_lies_flat_on_the_plate() {
        let mut app = app();
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        let id = app.editor.scene().objects()[0].id();
        let start = app.editor.scene().get(id).unwrap().placement();
        for rot_deg in [
            [0.0; 3],
            [90.0, 0.0, 0.0],
            [20.0, -35.0, 110.0],
            [0.0, 90.0, 45.0],
        ] {
            for local in [
                Vec3::X,
                Vec3::NEG_X,
                Vec3::Y,
                Vec3::NEG_Y,
                Vec3::Z,
                Vec3::NEG_Z,
            ] {
                let p = Placement {
                    rot_deg,
                    scale_pct: [100.0, 150.0, 70.0],
                    ..start
                };
                app.run(Act::Cmd(Command::SetPlacement(id, p)), 0.0);
                app.run(Act::PickSide(Some(SidePick::Down)), 0.0);
                let o = app.editor.scene().get(id).unwrap();
                let half = o.asset().size_mm * 0.5;
                let at = o.asset().center + local * half;
                let act = Act::PlaceOnFace {
                    object: id,
                    point: o.transform().transform_point3(at),
                    normal: (glam::Mat3::from_mat4(o.transform()).inverse().transpose() * local)
                        .normalize(),
                };
                app.run(act, 0.0);
                assert!(app.side_pick.is_none());
                assert_eq!(app.status, "Placed on that face.", "{rot_deg:?} {local}");
                let t = app.editor.scene().get(id).unwrap().transform();
                let sides = [
                    local.any_orthonormal_vector(),
                    local.any_orthonormal_vector().cross(local),
                ];
                for s in [sides[0], -sides[0], sides[1], -sides[1]] {
                    let z = t.transform_point3(at + s * half).z;
                    assert!(z.abs() < 1e-3, "{z} from {rot_deg:?}, face {local}");
                }
            }
        }
        // A locked model does not turn.
        app.run(Act::Cmd(Command::SetLocked(id, true)), 0.0);
        let before = app.editor.scene().get(id).unwrap().placement();
        app.run(
            Act::PlaceOnFace {
                object: id,
                point: Vec3::ZERO,
                normal: Vec3::X,
            },
            0.0,
        );
        assert_eq!(app.editor.scene().get(id).unwrap().placement(), before);
    }

    /// Copies fill the plate and stop when it is full, and one can go to a plate of its own.
    #[test]
    fn copies_go_where_there_is_room() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        let first = app.editor.selection().unwrap();
        app.run(Act::Duplicate(first, 1), 0.0);
        assert_eq!(app.status, "Added a copy.");
        assert_eq!(app.editor.plate_objects().count(), 2);
        app.run(Act::Duplicate(first, 100), 0.0);
        assert!(
            app.status.contains("no free spot is left"),
            "{}",
            app.status
        );
        let full = app.editor.plate_objects().count();
        app.run(Act::Duplicate(first, 1), 0.0);
        assert!(app.status.starts_with("No free spot"), "{}", app.status);
        assert_eq!(app.editor.plate_objects().count(), full);

        app.run(Act::DuplicateToNewPlate(first), 0.0);
        assert_eq!(app.editor.scene().plates().len(), 2);
        assert_eq!(app.editor.plate_objects().count(), 1);
        assert_eq!(
            app.editor.selection(),
            app.editor.plate_objects().next().map(|o| o.id())
        );
        app.run(Act::Undo, 0.0);
        assert_eq!(app.editor.scene().plates().len(), 1);
        assert_eq!(app.editor.plate_objects().count(), full);
    }

    /// Marking a side and auto-orienting turns that side up and away from the plate, wherever it
    /// started, and the status line says how the side fared. The mark is in the model's own
    /// frame, survives save and load, and is one undo step.
    #[test]
    fn a_marked_side_is_kept_away_from_the_supports() {
        let mut app = app();
        app.run(Act::AddPrimitive(Primitive::Cone), 0.0);
        let id = app.editor.scene().objects()[0].id();
        // Lay the cone on its side, then mark its base, which now faces along a world axis.
        let mut p = app.editor.scene().get(id).unwrap().placement();
        p.rot_deg = [90.0, 0.0, 0.0];
        app.run(Act::Cmd(Command::SetPlacement(id, p)), 0.0);
        let t = app.editor.scene().get(id).unwrap().transform();
        let base_out = t.transform_vector3(Vec3::NEG_Z).normalize();
        app.run(Act::PickSide(Some(SidePick::KeepClean)), 0.0);
        app.run(
            Act::Protect {
                object: id,
                normal: base_out,
            },
            0.0,
        );
        assert!(app.side_pick.is_none());
        let side = app
            .editor
            .scene()
            .get(id)
            .unwrap()
            .protected_side()
            .unwrap();
        assert!(
            (side.dir - Vec3::NEG_Z).length() < 1e-3,
            "kept in the mesh's frame: {}",
            side.dir
        );

        app.run(Act::Orient(id), 0.0);
        settle(&mut app);
        assert!(
            app.status
                .starts_with("Oriented: nothing to support on the protected side"),
            "{}",
            app.status
        );
        let t = app.editor.scene().get(id).unwrap().transform();
        let now = t.transform_vector3(Vec3::NEG_Z).normalize();
        assert!(now.z > 0.3, "the base looks up: {now}");

        // Without the mark the plain search puts that same flat base on the plate.
        app.run(Act::Cmd(Command::SetProtectedSide(id, None)), 0.0);
        app.run(Act::Undo, 0.0);
        assert!(app
            .editor
            .scene()
            .get(id)
            .unwrap()
            .protected_side()
            .is_some());
    }

    /// Cutting through the model shows what is cured at the cut: all of a solid cube, only the
    /// wall of a hollowed one, at the thickness that was asked for.
    #[test]
    fn the_cut_shows_solid_as_solid_and_hollow_at_its_wall() {
        let area = |app: &App| -> f32 {
            app.cap.as_ref().map_or(0.0, |m| {
                m.triangles
                    .iter()
                    .map(|t| {
                        let [a, b, c] = t.vertices;
                        (b - a).cross(c - a).length() * 0.5
                    })
                    .sum()
            })
        };
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        settle(&mut app);
        app.refresh_cap();
        assert!(app.cap.is_none(), "no cut, no cross-section");
        app.clip_mm = Some(10.0);
        app.refresh_cap();
        assert!((area(&app) - 400.0).abs() < 3.0, "solid: {}", area(&app));
        let frame = crate::draw::frame(&app, 1.6);
        assert_eq!(frame.draws.len(), 2, "the cube and its cross-section");

        // Hollowed to 2 mm: a 20 mm square less a 16 mm one.
        let cube = app.editor.scene().objects()[0].id();
        app.run(Act::Cmd(Command::SetHollow(cube, Some(2.0))), 0.0);
        settle(&mut app);
        app.refresh_cap();
        let wall = area(&app);
        assert!(
            (wall - 144.0).abs() < 6.0,
            "a 2 mm wall is 144 mm², got {wall}"
        );
        // A thicker wall shows thicker.
        app.run(Act::Cmd(Command::SetHollow(cube, Some(4.0))), 0.0);
        settle(&mut app);
        app.refresh_cap();
        assert!(
            (area(&app) - 256.0).abs() < 8.0,
            "a 4 mm wall is 256 mm², got {}",
            area(&app)
        );
    }

    /// File dialogs do not stop the app: asking returns at once, the answer arrives later, and
    /// the flows that go through a dialog still complete. Save from the unsaved-changes prompt
    /// carries on with what it held back once the file is chosen, and a cancelled dialog
    /// changes nothing.
    #[test]
    fn file_dialogs_answer_later_and_the_flows_still_complete() {
        let dir = std::env::temp_dir().join(format!("onislicer-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("p.oni");
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        settle(&mut app);

        // Save as, cancelled: still unsaved, no file.
        app.run(Act::SaveAs, 0.0);
        assert!(
            app.dialog.is_some(),
            "asked, not answered: the app carries on meanwhile"
        );
        app.run(Act::Open, 0.0);
        answer(&mut app);
        assert!(app.editor.has_unsaved_changes() && !file.exists());

        // New with unsaved work, "Save": the dialog answers later, then New goes ahead.
        app.run(Act::New, 0.0);
        app.fake_pick = vec![file.clone()];
        app.resolve_pending(true, 0.0);
        assert_eq!(
            app.editor.scene().objects().len(),
            1,
            "nothing replaced before the save"
        );
        answer(&mut app);
        assert!(file.exists(), "{}", app.status);
        assert!(
            app.editor.scene().objects().is_empty(),
            "then the new project"
        );

        // Open through the dialog brings the cube back.
        app.fake_pick = vec![file.clone()];
        app.run(Act::Open, 0.0);
        answer(&mut app);
        assert_eq!(app.editor.scene().objects().len(), 1);

        // Exporting a printer writes the file that was chosen.
        let out = dir.join("printer.toml");
        app.fake_pick = vec![out.clone()];
        app.run(Act::ExportPrinter("elegoo/saturn-4-ultra".into()), 0.0);
        answer(&mut app);
        assert!(std::fs::read_to_string(&out)
            .unwrap()
            .contains("saturn-4-ultra"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The simulator follows the print: it shows the layers printed so far, restores the view
    /// when closed, and closes itself when the plate changes under it. Preferences reach the
    /// editor.
    #[test]
    fn the_simulator_plays_the_print_and_gets_out_of_the_way() {
        let mut app = app();
        app.run(Act::Simulate, 0.0);
        assert!(app.sim.is_none(), "{}", app.status);
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        settle(&mut app);
        app.clip_mm = Some(7.0);
        app.run(Act::Simulate, 0.0);
        assert_eq!(app.sim.as_ref().unwrap().layers(), 400);
        app.tick_simulation(0.0);
        assert_eq!(app.clip_mm, Some(0.05), "one layer in");
        // Half the playing time: more than half the bottom-heavy clock, less than half the height.
        app.tick_simulation(app.prefs.sim_play_seconds / 2.0);
        let z = app.clip_mm.unwrap();
        assert!(z > 2.0 && z < 10.0, "{z}");
        let frame = crate::draw::frame(&app, 1.6);
        assert_ne!(
            frame.view_proj,
            app.cam.view_proj(1.6),
            "the scene hangs from the plate"
        );
        app.run(Act::StepLayer(-5), 0.0);
        assert!(!app.sim.as_ref().unwrap().playing);
        app.tick_simulation(1000.0);
        assert!(
            (app.clip_mm.unwrap() - (z - 0.25)).abs() < 1e-3,
            "paused five layers back"
        );
        app.run(Act::ToggleSimulation, 0.0);
        app.tick_simulation(1000.0);
        assert_eq!(app.clip_mm, Some(20.0));
        assert!(app.focus, "the simulator takes the window");
        app.run(Act::StopSimulation, 0.0);
        assert_eq!(app.clip_mm, Some(7.0), "the cut is where it was");
        assert!(!app.focus, "and gives it back");
        // Focus chosen by hand stays when the simulator closes.
        app.run(Act::Focus(true), 0.0);
        app.run(Act::Simulate, 0.0);
        app.run(Act::StopSimulation, 0.0);
        assert!(app.focus);
        app.run(Act::Focus(false), 0.0);

        // The plate changes under it: it closes.
        app.run(Act::Simulate, 0.0);
        app.run(Act::AddPrimitive(Primitive::Cylinder), 0.0);
        let id = app.editor.scene().objects()[1].id();
        let mut p = app.editor.scene().get(id).unwrap().placement();
        p.scale_pct = [100.0, 100.0, 150.0];
        app.run(Act::Cmd(Command::SetPlacement(id, p)), 0.0);
        app.refresh_plate_height();
        app.tick_simulation(0.1);
        assert!(app.sim.is_none());

        let prefs = Prefs {
            auto_check: false,
            sim_play_seconds: 1.0,
            ..Prefs::default()
        };
        app.run(Act::SetPrefs(prefs), 0.0);
        assert_eq!(app.prefs.sim_play_seconds, 5.0, "kept in range");
        assert!(!app.prefs.auto_check);
    }

    /// The library, end to end: a price on a bundled bottle reaches the job, a resin of the
    /// user's own becomes the job's resin and leaves it when deleted, a changed printer changes
    /// the plate and can be put back, and an exported bottle imports elsewhere.
    #[test]
    fn the_library_can_be_extended_and_put_back() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/mars-5-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        let short = app.job().unwrap().resin.short_name.clone();
        app.run(
            Act::SetBottleDetails(oni_profiles::BottleDetails {
                short_name: short,
                price_per_liter: 30.0,
                ..Default::default()
            }),
            0.0,
        );
        assert_eq!(app.job().unwrap().resin.price_per_liter, 30.0);

        app.run(
            Act::AddBottle {
                name: "Acme Tough Clear".into(),
                template: "elegoo/standard-grey".into(),
            },
            0.0,
        );
        let job = app.job().unwrap();
        assert_eq!(job.resin.name, "Acme Tough Clear");
        assert_eq!(job.resin.vendor, "Acme");
        assert!(job.needs_test);
        let mine = job.resin.clone();
        let exported = app.reg.export_bottle(&mine).unwrap();
        // Its settings change in place.
        let mut s = job.row.settings;
        s.exposure.normal_s = 5.0;
        app.run(
            Act::SaveSettings(s, oni_profiles::Provenance::Measured),
            0.0,
        );
        assert_eq!(app.job().unwrap().resin.rows.len(), mine.rows.len());
        app.run(Act::RemoveBottle(mine.id.clone()), 0.0);
        assert!(
            app.editor.job().resin.is_none(),
            "a deleted resin is no longer chosen"
        );
        assert!(app.bottles.iter().all(|r| r.id != mine.id));
        // Someone else's export brings it back.
        app.import_profiles(&exported);
        assert!(
            app.bottles.iter().any(|r| r.id == mine.id),
            "{}",
            app.status
        );
        app.import_profiles("printers = 3");
        assert!(app.status.starts_with("Nothing imported"), "{}", app.status);

        // A changed printer: the plate follows, and goes back.
        let before = app.plate();
        let mut p = app.reg.printer("elegoo/mars-5-ultra").unwrap().clone();
        p.build_volume_mm[2] += 40.0;
        p.peel = oni_profiles::PeelMode::Tilt;
        app.run(Act::SavePrinter(Box::new(p)), 0.0);
        assert_eq!(app.plate().z, before.z + 40.0);
        app.run(Act::ResetPrinter("elegoo/mars-5-ultra".into()), 0.0);
        assert_eq!(app.plate(), before);
        // A printer of the user's own, used and then removed.
        app.run(
            Act::AddPrinter {
                name: "Shed printer".into(),
                template: "elegoo/mars-5-ultra".into(),
            },
            0.0,
        );
        let own = app.library.printer.clone().unwrap();
        app.run(Act::SetPrinter(Some(own.clone())), 0.0);
        app.run(Act::RemovePrinter(own), 0.0);
        assert!(app.editor.job().printer.is_none());
    }

    /// Changing a print setting saves the user's own row, which the job then uses; the original
    /// is untouched and comes back on reset. A row at a new layer height becomes the one in use.
    #[test]
    fn changed_settings_are_the_users_own_and_can_be_taken_back() {
        use oni_profiles::{ProfileSource, Provenance};
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        let original = app.job().unwrap();
        assert_eq!(original.row.source, ProfileSource::Bundled);

        let mut s = original.row.settings;
        s.exposure.normal_s = 3.3;
        app.run(Act::SaveSettings(s, Provenance::Unknown), 0.0);
        let job = app.job().unwrap();
        assert_eq!(job.row.source, ProfileSource::User);
        assert_eq!(job.settings.exposure.normal_s, 3.3);
        assert!(job.needs_test, "unverified until ticked as tested");
        assert_eq!(job.resin.id, original.resin.id, "still the same bottle");
        assert!(
            app.status.starts_with("Saved as your settings"),
            "{}",
            app.status
        );
        app.run(Act::SaveSettings(s, Provenance::Measured), 0.0);
        assert!(!app.job().unwrap().needs_test);
        // On another printer the bottle is as it always was.
        app.run(Act::SetPrinter(Some("elegoo/mars-5-ultra".into())), 0.0);
        assert_ne!(app.job().unwrap().row.source, ProfileSource::User);
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);

        // A new layer height, started from these.
        let mut thin = s;
        thin.layer_height_um = 30;
        app.run(Act::SaveSettings(thin, Provenance::Unknown), 0.0);
        assert_eq!(app.editor.job().layer_height_um, 30);
        assert_eq!(app.job().unwrap().row.layer_height_um(), 30);
        assert_eq!(app.reg.user_profiles().resins.len(), 2);

        // Back to the original, at 50 µm.
        app.run(Act::SetLayerHeight(50), 0.0);
        app.run(Act::ResetSettings, 0.0);
        let job = app.job().unwrap();
        assert_eq!(job.row, original.row);
        assert_eq!(app.reg.user_profiles().resins.len(), 1);
    }

    /// Another layer height says that the supports were made for the old one; one click makes them
    /// again, and one undo takes that back.
    #[test]
    fn another_layer_height_asks_for_new_supports() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::SetLayerHeight(50), 0.0);
        app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
        let ball = app.editor.scene().objects()[0].id();
        app.run(Act::SetLayerHeight(30), 0.0);
        assert!(!app.status.contains("supports"), "it has none yet");
        app.run(Act::SetLayerHeight(50), 0.0);
        app.run(Act::Cmd(Command::GenerateSupports(ball)), 0.0);
        settle(&mut app);
        assert!(app.for_other_layers().is_empty());

        app.run(Act::SetLayerHeight(30), 0.0);
        assert_eq!(app.for_other_layers(), [(ball, (50, 30))]);
        assert!(
            app.status.contains("another layer height"),
            "{}",
            app.status
        );
        app.run(Act::RegenerateForLayers, 0.0);
        settle(&mut app);
        assert!(app.for_other_layers().is_empty());
        app.run(Act::Undo, 0.0);
        assert_eq!(app.for_other_layers(), [(ball, (50, 30))]);
    }

    /// The same under Issues, clicked for real.
    #[test]
    fn supports_for_another_layer_height_are_made_again_from_issues() {
        use egui_kittest::kittest::Queryable;
        let mut h = egui_kittest::Harness::builder()
            .with_size([1400.0, 900.0])
            .with_max_steps(u64::MAX)
            .build_eframe(|cc| {
                let mut app = App::new(cc, Vec::new());
                app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
                app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
                app.run(Act::SetLayerHeight(50), 0.0);
                app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
                let ball = app.editor.scene().objects()[0].id();
                app.run(Act::Cmd(Command::GenerateSupports(ball)), 0.0);
                settle(&mut app);
                app.run(Act::SetLayerHeight(30), 0.0);
                app
            });
        for _ in 0..4 {
            h.step();
        }
        if h.query_by_label("Regenerate them").is_none() {
            h.get_by_label_contains("Issues").click();
            for _ in 0..4 {
                h.step();
            }
        }
        if let Ok(to) = std::env::var("ONI_HINT_PICTURE") {
            h.render().unwrap().save(to).unwrap();
        }
        h.get_by_label("Regenerate them").click();
        for _ in 0..3 {
            h.step();
        }
        settle(h.state_mut());
        h.step();
        assert!(h.query_by_label("Regenerate them").is_none());
    }

    /// Fix on a resin trap drills a hole that really opens it: the trap is gone at the next check.
    /// Fix on an island puts a support under it.
    #[test]
    fn fixing_an_issue_makes_it_go_away() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
        let ball = app.editor.scene().objects()[0].id();
        app.run(Act::Cmd(Command::SetHollow(ball, Some(2.0))), 0.0);
        settle(&mut app);
        let trap = |app: &App| {
            app.issues()
                .iter()
                .position(|i| matches!(i.kind, IssueKind::Trap { .. }))
        };
        app.run(
            Act::FixIssue(trap(&app).expect("a sealed sphere traps resin")),
            0.0,
        );
        settle(&mut app);
        let o = app.editor.scene().get(ball).unwrap();
        assert_eq!(o.drain_holes().len(), 1);
        assert!(o.world_drain_holes()[0].a.z > 1.0, "not through the plate");
        assert_eq!(trap(&app), None, "{}", app.status);
        // One undo takes the hole away again.
        app.run(Act::Undo, 0.0);
        assert!(app
            .editor
            .scene()
            .get(ball)
            .unwrap()
            .drain_holes()
            .is_empty());

        // An island: a ball lifted off the plate with nothing under it but what Fix adds.
        let mut p = app.editor.scene().get(ball).unwrap().placement();
        p.pos_mm[2] = 6.0;
        app.run(Act::Cmd(Command::SetPlacement(ball, p)), 0.0);
        settle(&mut app);
        let island = app
            .issues()
            .iter()
            .position(|i| matches!(i.kind, IssueKind::Island { .. }))
            .expect("a floating ball is an island");
        app.run(Act::FixIssue(island), 0.0);
        settle(&mut app);
        let o = app.editor.scene().get(ball).unwrap();
        assert_eq!(o.support_edits().added.len(), 1);
        assert_eq!(o.supports().unwrap().structure.tips.len(), 1);
    }

    /// Thin walls are measured when asked for, again after hollowing, and not after a move. Turned
    /// off, the model is drawn as before and nothing is kept.
    #[test]
    fn the_wall_thickness_view_follows_the_model() {
        let measure = |app: &mut App| {
            for _ in 0..4000 {
                app.refresh_thin();
                if !app.thin.busy() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("still measuring");
        };
        let thin_drawn = |app: &App| {
            let f = crate::draw::frame(app, 1.0);
            let thin =
                |d: &&crate::render::Draw| matches!(d.geometry, crate::render::Geometry::Thin(_));
            f.draws.iter().filter(thin).count()
        };
        let mut app = app();
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        let id = app.editor.scene().objects()[0].id();
        measure(&mut app);
        assert_eq!(thin_drawn(&app), 0);

        app.thin.on = true;
        measure(&mut app);
        assert_eq!(thin_drawn(&app), 1);
        let least = |app: &App| {
            let o = app.editor.scene().get(id).unwrap();
            let p = app.thin.of(o).expect("measured as it is now").clone();
            let t = p.iter().map(|p| p.thickness_mm);
            (t.fold(f32::MAX, f32::min), p)
        };
        let (solid, before) = least(&app);
        assert!((solid - 20.0).abs() < 0.01, "{solid}");

        let mut p = app.editor.scene().get(id).unwrap().placement();
        p.pos_mm[0] += 15.0;
        p.rot_deg = [0.0, 0.0, 30.0];
        app.run(Act::Cmd(Command::SetPlacement(id, p)), 0.0);
        measure(&mut app);
        assert!(
            Arc::ptr_eq(&before, &least(&app).1),
            "a move changes no wall"
        );

        app.run(Act::Cmd(Command::SetHollow(id, Some(2.0))), 0.0);
        settle(&mut app);
        measure(&mut app);
        let (hollow, _) = least(&app);
        assert!((1.5..2.5).contains(&hollow), "{hollow}");

        app.thin.on = false;
        measure(&mut app);
        assert_eq!(thin_drawn(&app), 0);
    }

    /// Suggest holes drains a hollow model, says how many it drilled, and leaves no trap behind.
    #[test]
    fn suggested_holes_drain_the_hollow() {
        let mut app = app();
        app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
        let ball = app.editor.scene().objects()[0].id();
        app.run(Act::Cmd(Command::SetHollow(ball, Some(2.0))), 0.0);
        settle(&mut app);
        app.run(Act::SuggestDrains(ball), 0.0);
        settle(&mut app);
        let o = app.editor.scene().get(ball).unwrap();
        assert_eq!(o.drain_holes().len(), 2, "{}", app.status);
        assert!(!app
            .issues()
            .iter()
            .any(|i| matches!(i.kind, IssueKind::Trap { .. } | IssueKind::Cup { .. })));
        app.run(Act::Undo, 0.0);
        let o = app.editor.scene().get(ball).unwrap();
        assert!(o.drain_holes().is_empty(), "one undo step");
    }

    /// Blocking an area by clicks: shown with its edge, one undo step, and kept apart from
    /// placing supports.
    #[test]
    fn areas_are_blocked_by_clicking_and_shown_on_the_model() {
        let mut app = app();
        app.add_mesh("Ball", oni_geo::Primitive::Sphere.build(20.0));
        let id = app.editor.selection().unwrap();
        app.stage = Stage::Prepare;
        app.run(Act::PrepareTool(crate::tools::PrepareTool::Edit), 0.0);
        assert_eq!(app.tool, Tool::Supports);
        app.run(Act::SetTool(Tool::Block), 0.0);
        app.sync_tool();
        assert_eq!(app.tool, Tool::Block, "the next frame keeps it");
        assert_eq!(app.prepare_tool, crate::tools::PrepareTool::Edit);
        let click = Act::ToolClick {
            object: id,
            point: app.editor.scene().get(id).unwrap().pivot() + Vec3::X * 10.0,
            normal: Vec3::X,
        };
        app.run(click, 0.0);
        let areas = |app: &App| app.editor.scene().get(id).unwrap().blocked_areas().len();
        assert_eq!(areas(&app), 1);
        assert!(app.selected_support().is_none());
        assert!(!app.editor.scene().get(id).unwrap().supports_on());
        app.refresh_blocked_edges();
        assert!(app.blocked_edges()[0].1.len() > 20);
        app.run(Act::Undo, 0.0);
        app.refresh_blocked_edges();
        assert!(areas(&app) == 0 && app.blocked_edges().is_empty());
        // Putting the tool down goes to the settings beside it.
        app.run(Act::SetTool(Tool::Select), 0.0);
        assert_eq!(app.prepare_tool, crate::tools::PrepareTool::Supports);
    }

    /// Two models in the same place: said before a slice, listed, and a click goes to where they
    /// meet.
    #[test]
    fn colliding_models_are_named_with_the_layer_they_meet_on() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::SetLayerHeight(50), 0.0);
        for (name, x, z) in [("Bust", 60.0, 0.0), ("Leg", 72.0, 10.0)] {
            let at = Placement {
                pos_mm: [x, 60.0, z],
                ..Placement::default()
            };
            let mesh = Primitive::Cube.build(20.0);
            app.editor.add_mesh(name, mesh, at).unwrap();
        }
        settle(&mut app);
        let plate = app.editor.plate();
        // Layer 201 is the one that starts at 10 mm.
        let said = "Bust and Leg collide from layer 201";
        assert_eq!(app.collisions_on(plate), [said]);
        assert!(app.warnings_on(plate).contains(&format!("{said}.")));
        assert!(app.concerns_on(plate).iter().all(|c| !c.blocks));

        app.view2d = true;
        app.run(Act::ShowCollision(plate), 0.0);
        let issue = app.issues()[app.focused_issue.unwrap()].clone();
        assert!(matches!(issue.kind, IssueKind::Collision { .. }));
        assert!((app.clip_mm.unwrap() - 201.0 * 0.05).abs() < 1e-3);
        app.run(Act::FixIssue(app.focused_issue.unwrap()), 0.0);
        assert_eq!(app.status, "Move one of the two away.");
    }

    /// A ball touches the plate in one spot. It is said before a slice, supports with too little under
    /// them get a raft from Fix, and that is enough.
    #[test]
    fn a_model_that_stands_on_too_little_is_named_and_gets_a_raft() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::SetLayerHeight(50), 0.0);
        app.add_mesh("Ball", Primitive::Sphere.build(20.0));
        let id = app.editor.selection().unwrap();
        settle(&mut app);
        let plate = app.editor.plate();
        let weak = |app: &App| {
            let issues = app.issues();
            let of = |i: &Issue| matches!(i.kind, IssueKind::WeakBase { .. });
            issues.iter().position(of)
        };
        let said = "Ball stands on very little and may come loose from the plate.";
        assert!(app.warnings_on(plate).iter().any(|w| w == said));
        assert!(app.concerns_on(plate).iter().all(|c| !c.blocks));
        app.run(Act::FixIssue(weak(&app).unwrap()), 0.0);
        assert!(app.status.starts_with("Turn it"), "{}", app.status);

        // Held by one support, in the middle.
        let o = app.editor.scene().get(id).unwrap();
        let low = o.pivot() - Vec3::Z * 10.0;
        app.run(Act::PrepareTool(crate::tools::PrepareTool::Edit), 0.0);
        let click = Act::ToolClick {
            object: id,
            point: low,
            normal: Vec3::NEG_Z,
        };
        app.run(click, 0.0);
        settle(&mut app);
        app.run(Act::FixIssue(weak(&app).unwrap()), 0.0);
        settle(&mut app);
        let o = app.editor.scene().get(id).unwrap();
        assert!(o.support_cfg().raft.is_some() && o.supports().is_some());
        assert_eq!(o.supports().unwrap().structure.tips.len(), 1);
        app.run(Act::Undo, 0.0);
        assert!(app
            .editor
            .scene()
            .get(id)
            .unwrap()
            .support_cfg()
            .raft
            .is_none());

        app.run(Act::Generate(id), 0.0);
        settle(&mut app);
        assert_eq!(weak(&app), None, "a full set of supports is enough");
        assert!(app.warnings_on(plate).iter().all(|w| w != said));
    }

    /// A tube on the plate is a suction cup, and Fix vents it where it starts. One that pulls too
    /// little to matter is only listed when asked for.
    #[test]
    fn a_suction_cup_is_vented_on_the_plate_side_and_a_small_one_waits_to_be_asked() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::AddPrimitive(Primitive::Tube), 0.0);
        let tube = app.editor.scene().objects()[0].id();
        settle(&mut app);
        let cup = |app: &App| {
            app.issues()
                .iter()
                .position(|i| matches!(i.kind, IssueKind::Cup { .. }))
        };
        app.run(Act::FixIssue(cup(&app).expect("sealed by the plate")), 0.0);
        settle(&mut app);
        let holes = app.editor.scene().get(tube).unwrap().world_drain_holes();
        assert_eq!(holes.len(), 1, "{}", app.status);
        assert!(holes[0].a.z < 3.0, "near the plate: {}", holes[0].a);
        assert_eq!(cup(&app), None);
        assert_eq!(app.small_cup_count(), 0);

        app.run(Act::Undo, 0.0);
        let mut p = app.editor.scene().get(tube).unwrap().placement();
        p.scale_pct = [50.0; 3];
        app.run(Act::Cmd(Command::SetPlacement(tube, p)), 0.0);
        settle(&mut app);
        assert_eq!(cup(&app), None);
        assert_eq!(app.small_cup_count(), 1);
        app.run(Act::ShowSmallCups(true), 0.0);
        assert!(cup(&app).is_some());
        app.run(Act::ShowSmallCups(false), 0.0);
        assert_eq!(cup(&app), None);
    }

    /// New with work on the plate waits for an answer; Cancel keeps the work, Discard goes ahead.
    #[test]
    fn unsaved_work_is_asked_about_before_it_is_replaced() {
        let mut app = app();
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        assert!(app.editor.has_unsaved_changes());

        app.run(Act::New, 0.0);
        assert!(matches!(app.pending, Some(Pending::New)));
        assert_eq!(app.editor.scene().objects().len(), 1, "nothing is lost yet");

        // Cancel: the prompt closes and the work is still there, still unsaved.
        app.pending = None;
        assert!(app.editor.has_unsaved_changes());

        app.run(Act::New, 0.0);
        app.resolve_pending(false, 0.0);
        assert!(app.pending.is_none());
        assert!(app.editor.scene().objects().is_empty());

        // Quit with changes waits too, and Discard lets the window close.
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        app.run(Act::Quit, 0.0);
        assert!(!app.quit_confirmed);
        app.resolve_pending(false, 0.0);
        assert!(app.quit_confirmed);
    }

    /// Let the file thread finish and install what it brought back.
    fn land_files(app: &mut App) {
        for _ in 0..12_000 {
            app.poll_files(0.0);
            if app.file_task.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the file task did not finish");
    }

    fn with_job() -> App {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app
    }

    fn project_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("onislicer-{name}-{}.oni", std::process::id()))
    }

    /// New while the project is still being written: the file is complete, but the new project is
    /// not it. Taking it for the new one made the next Save overwrite the old project.
    #[test]
    fn a_save_that_lands_after_new_does_not_claim_the_new_project() {
        let path = project_file("new-during-save");
        let mut app = with_job();
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        settle(&mut app);
        app.save_project(path.clone());
        assert!(app.saving());
        app.discarding = true;
        app.run(Act::New, 0.0);
        app.discarding = false;
        land_files(&mut app);
        assert_eq!(app.project_path, None);
        assert!(
            !app.editor.has_unsaved_changes(),
            "the new project is empty"
        );
        assert!(path.exists(), "the old one was written");

        // Without anything in between, the save is this project's.
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        settle(&mut app);
        app.save_project(path.clone());
        land_files(&mut app);
        assert_eq!(app.project_path.as_ref(), Some(&path));
        std::fs::remove_file(&path).unwrap();
    }

    /// A scene from Lychee opens as a new project: its supports are built where they were, its
    /// printer comes along, and saving never offers to write over the scene.
    #[test]
    fn a_lychee_scene_opens_as_a_new_project() {
        let scene = Path::new(env!("CARGO_MANIFEST_DIR")).join("../oni-project/testdata/cube.lys");
        let mut app = with_job();
        app.project_path = Some("/somewhere/else.oni".into());
        app.open_given(vec![scene], 0.0);
        // Choosing a printer was a change: it asks first, as for any project.
        app.resolve_pending(false, 0.0);
        land_files(&mut app);
        settle(&mut app);
        assert_eq!(app.project_path, None);
        assert_eq!(app.name_prefix, "cube");
        assert!(app.recent.is_empty());
        assert!(app.editor.has_unsaved_changes());
        let job = app.editor.job();
        let printer = job.printer.as_ref().map(|p| p.0.as_str());
        assert_eq!(printer, Some("elegoo/saturn-4-ultra-16k"));
        assert!(job.resin.is_some(), "the resin chosen here stays");
        let notes = app.lychee_notes.clone().unwrap();
        assert!(notes.iter().any(|n| n.contains("locked")), "{notes:?}");

        let supports = |app: &App| {
            let o = &app.editor.scene().objects()[0];
            let at = o.transform().transform_point3(Vec3::splat(-0.0));
            // From the middle of the plate there, from its corner here.
            let middle = Vec3::new(app.plate().x, app.plate().y, 0.0) / 2.0;
            assert!(
                (at - middle - Vec3::new(10.0, 5.0, 11.0)).length() < 1e-3,
                "{at}"
            );
            let s = &o.supports().unwrap().structure;
            assert!(s.unsupported.is_empty());
            let mut wide: Vec<_> = s.tips.iter().map(|t| t.radius_mm).collect();
            wide.sort_by(f32::total_cmp);
            assert!(s.tips.iter().all(|t| (t.contact.z - 6.0).abs() < 1e-3));
            wide
        };
        assert_eq!(supports(&app), [0.2, 0.2, 0.2, 0.2, 0.3]);

        // Saved as a project of ours, it comes back the same.
        let path = project_file("from-lychee");
        app.save_project(path.clone());
        land_files(&mut app);
        app.open_project(path.clone());
        land_files(&mut app);
        settle(&mut app);
        assert_eq!(supports(&app), [0.2, 0.2, 0.2, 0.2, 0.3]);
        let added = &app.editor.scene().objects()[0].support_edits().added;
        assert_eq!(added[4].contact_radius_mm, Some(0.3));
        std::fs::remove_file(&path).unwrap();
    }

    /// Work done while a project is being read, or while its dialog is open, is asked about, not
    /// replaced.
    #[test]
    fn work_done_while_a_project_opens_is_asked_about() {
        let path = project_file("edit-during-open");
        let mut app = with_job();
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        settle(&mut app);
        app.save_project(path.clone());
        land_files(&mut app);

        app.open_project(path.clone());
        app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
        land_files(&mut app);
        assert!(matches!(app.pending, Some(Pending::OpenPath(_))));
        assert_eq!(app.editor.scene().objects().len(), 2, "the work is there");
        // Discard: it opens after all.
        app.resolve_pending(false, 0.0);
        land_files(&mut app);
        assert!(app.pending.is_none());
        assert_eq!(app.editor.scene().objects().len(), 1);
        assert!(!app.editor.has_unsaved_changes());

        // The same between Open and the dialog's answer.
        app.fake_pick = vec![path.clone()];
        app.run(Act::Open, 0.0);
        app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
        while app.dialog.is_some() {
            app.poll_dialog(0.0);
        }
        assert!(app.file_task.is_none());
        assert!(matches!(app.pending, Some(Pending::OpenPath(_))));
        // Work given up at the prompt before the dialog opened is not asked about twice.
        app.fake_pick = vec![path.clone()];
        app.pending = Some(Pending::Open);
        app.resolve_pending(false, 0.0);
        while app.dialog.is_some() {
            app.poll_dialog(0.0);
        }
        land_files(&mut app);
        assert!(app.pending.is_none());
        assert_eq!(app.editor.scene().objects().len(), 1);
        std::fs::remove_file(&path).unwrap();
    }

    /// Started with files: the project is opened and the models are added to it, whatever the
    /// order they were given in.
    #[test]
    fn files_given_at_startup_are_opened() {
        let dir = std::env::temp_dir().join(format!("oni-given-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("plate.ONI");
        let model = dir.join("part.STL");
        let mut app = with_job();
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        settle(&mut app);
        app.save_project(project.clone());
        land_files(&mut app);
        let mut stl = b"solid t\n".to_vec();
        for t in &Primitive::Cube.build(10.0).triangles {
            stl.extend_from_slice(b"facet normal 0 0 0\nouter loop\n");
            for v in t.vertices {
                stl.extend_from_slice(format!("vertex {} {} {}\n", v.x, v.y, v.z).as_bytes());
            }
            stl.extend_from_slice(b"endloop\nendfacet\n");
        }
        stl.extend_from_slice(b"endsolid t\n");
        std::fs::write(&model, stl).unwrap();

        let mut app = self::app();
        app.open_given(vec![model.clone(), project.clone()], 0.0);
        land_files(&mut app);
        assert_eq!(app.editor.scene().objects().len(), 2, "{}", app.status);
        assert_eq!(app.project_path.as_ref(), Some(&project));
        assert!(app.editor.has_unsaved_changes(), "the model is new to it");

        // Given to a running app with unsaved work, it asks before the project replaces that.
        app.open_given(vec![project.clone(), model.clone()], 0.0);
        assert!(matches!(app.pending, Some(Pending::OpenPath(_))));
        land_files(&mut app);
        assert_eq!(app.editor.scene().objects().len(), 2, "nothing was touched");

        // A file that is not there says so and leaves the app usable.
        let mut app = self::app();
        app.open_given(vec![dir.join("gone.stl")], 0.0);
        land_files(&mut app);
        assert!(app.editor.scene().objects().is_empty());
        assert!(app.status.contains("gone.stl"), "{}", app.status);
        for f in [&project, &model] {
            std::fs::remove_file(f).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
    }

    /// A cube on a plate that is ready to slice.
    fn cube_app() -> App {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::SetLayerHeight(50), 0.0);
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        settle(&mut app);
        app
    }

    /// A slice of the current plate that goes only as far as the test says.
    fn stand_in_slice(app: &mut App) -> std::sync::mpsc::Sender<Result<SliceOutcome, String>> {
        let (tx, rx) = channel();
        let plate = app.editor.plate();
        app.slice = Some(SliceRun {
            rx,
            done: Arc::default(),
            total: Arc::new(AtomicU32::new(400)),
            cancel: CancelToken::new(),
            path: PathBuf::from("x.goo"),
            label: None,
            plate,
            of: app.as_sliced(plate),
        });
        tx
    }

    /// The layer view goes along with a slice until the user takes over, and never shows layers
    /// that are not the ones being written.
    #[test]
    fn the_layer_view_follows_the_slice() {
        let mut app = cube_app();
        app.clip_mm = Some(5.0);
        let tx = stand_in_slice(&mut app);
        let shown = |app: &App| crate::layers::layer_at(app.clip_mm, 50, 400) + 1;
        let made = |app: &App, n| app.slice.as_ref().unwrap().done.store(n, Ordering::Relaxed);

        app.run(Act::FollowSlice, 0.0);
        assert!(app.is_following() && app.view2d);
        assert_eq!(shown(&app), 1);
        made(&app, 64);
        app.tick_follow(1.0);
        assert_eq!(shown(&app), 64);
        // Layers in between are skipped, not queued.
        made(&app, 100);
        app.tick_follow(1.01);
        assert_eq!(shown(&app), 64);
        made(&app, 128);
        app.tick_follow(1.2);
        assert_eq!(shown(&app), 128);

        // Stepping takes over; the slice goes on and the view stays.
        app.run(Act::StepLayer(-1), 0.0);
        made(&app, 192);
        app.tick_follow(2.0);
        assert!(!app.is_following() && app.slice.is_some());
        assert_eq!(shown(&app), 127);
        app.run(Act::FollowSlice, 0.0);
        app.tick_follow(3.0);
        assert_eq!(shown(&app), 192);

        // A plate that has changed is not the one being sliced.
        app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
        app.tick_follow(4.0);
        assert!(!app.is_following() && !app.can_follow());
        app.run(Act::FollowSlice, 0.0);
        assert!(!app.is_following());
        app.run(Act::Undo, 0.0);
        assert!(app.can_follow());

        // A slice that ends early puts the cut back where it was.
        app.clip_mm = Some(5.0);
        app.run(Act::FollowSlice, 0.0);
        app.tick_follow(5.0);
        assert_eq!(shown(&app), 192);
        tx.send(Err("cancelled".into())).unwrap();
        app.poll_slice();
        assert!(!app.is_following());
        assert_eq!(app.clip_mm, Some(5.0));
    }

    /// Slicing every plate goes through them with the view, and ends on the plate it started from.
    #[test]
    fn following_every_plate_comes_back_to_the_first() {
        let dir = std::env::temp_dir().join(format!("oni-follow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = cube_app();
        let first = app.editor.plate();
        app.run(Act::AddPlate, 0.0);
        let second = app.editor.plate();
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        app.run(Act::SetPlate(first), 0.0);
        for o in [0, 1] {
            let id = app.editor.scene().objects()[o].id();
            let p = app.editor.scene().get(id).unwrap().placement();
            let small = Placement {
                scale_pct: [10.0; 3],
                ..p
            };
            app.run(Act::Cmd(Command::SetPlacement(id, small)), 0.0);
        }
        settle(&mut app);

        let slice_all = |app: &mut App, take_over: bool| {
            let mut seen = Vec::new();
            app.slice_all_to(dir.clone());
            while app.slice.is_some() {
                seen.push((app.editor.plate(), app.is_following()));
                if take_over {
                    app.stop_following();
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
                app.poll_slice();
                app.tick_follow(0.0);
            }
            seen.dedup();
            seen
        };
        assert_eq!(slice_all(&mut app, false), [(first, true), (second, true)]);
        assert_eq!(app.editor.plate(), first);
        assert_eq!(app.clip_mm, None);
        assert!(app.view2d && !app.is_following());

        // Someone who looks around during the first plate is not taken to the second.
        let seen = slice_all(&mut app, true);
        assert!(seen.iter().all(|(p, _)| *p == first), "{seen:?}");
        // Turned off, a slice leaves the view alone.
        app.view2d = false;
        app.prefs.follow_slice = false;
        assert_eq!(slice_all(&mut app, false), [(first, false)]);
        assert!(!app.view2d);
        for f in std::fs::read_dir(&dir).unwrap() {
            std::fs::remove_file(f.unwrap().path()).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
    }

    /// The card on the layer view and the progress in the status bar, clicked for real.
    #[test]
    fn the_slice_card_follows_and_lets_go() {
        use egui_kittest::kittest::Queryable;
        let mut h = egui_kittest::Harness::builder()
            .with_size([1400.0, 900.0])
            .with_max_steps(u64::MAX)
            .build_eframe(|cc| {
                let mut app = App::new(cc, Vec::new());
                app.editor.set_auto_check(false);
                app.prefs = Prefs {
                    auto_check: false,
                    ..Prefs::default()
                };
                app.acts.extend([
                    Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())),
                    Act::SetResin(Some("elegoo/standard-grey".into())),
                    Act::SetLayerHeight(50),
                    Act::AddPrimitive(Primitive::Cube),
                ]);
                app
            });
        for _ in 0..4 {
            h.step();
        }
        let _tx = stand_in_slice(h.state_mut());
        let run = h.state_mut().slice.as_ref().unwrap();
        run.done.store(120, Ordering::Relaxed);
        h.step();
        h.get_by_label("Slicing layer 120 of 400").click();
        for _ in 0..12 {
            h.step();
        }
        assert!(h.state_mut().view2d && h.state_mut().is_following());
        assert!((h.state_mut().clip_mm.unwrap() - 6.0).abs() < 0.03);

        let click = |h: &mut egui_kittest::Harness<'_, App>, what: &str| {
            h.get_by_label(what).click();
            for _ in 0..3 {
                h.step();
            }
        };
        click(&mut h, "Follow");
        assert!(!h.state_mut().is_following());
        click(&mut h, "Follow");
        assert!(h.state_mut().is_following());
        // Back to 3D: the model is whole again, as it was before.
        click(&mut h, "3D");
        assert!(!h.state_mut().is_following());
        assert_eq!(h.state_mut().clip_mm, None);
    }

    /// A slice whose thread died ends as a failed slice, so the next one can start.
    #[test]
    fn a_slice_that_dies_does_not_block_the_next() {
        let mut app = app();
        let (tx, rx) = channel();
        drop(tx);
        app.slice = Some(SliceRun {
            rx,
            done: Arc::default(),
            total: Arc::default(),
            cancel: CancelToken::new(),
            path: PathBuf::from("x.goo"),
            label: None,
            plate: app.editor.plate(),
            of: app.as_sliced(app.editor.plate()),
        });
        app.slice_queue
            .push_back((app.editor.plate(), PathBuf::from("y.goo")));
        app.poll_slice();
        assert!(app.slice.is_none());
        assert!(app.slice_queue.is_empty());
        assert!(app.status.contains("failed"), "{}", app.status);
    }

    /// Dragging a support or raft value is one undo step, and nothing is computed until it ends.
    /// It was one step per frame, which pushed everything before it out of the history.
    #[test]
    fn dragging_a_raft_value_is_one_undo_step() {
        use egui_kittest::kittest::Queryable;
        let mut h = egui_kittest::Harness::builder()
            .with_size([1400.0, 900.0])
            .with_max_steps(u64::MAX)
            .build_eframe(|cc| App::new(cc, Vec::new()));
        h.state_mut().editor.set_auto_check(false);
        h.state_mut().prefs.auto_check = false;
        h.state_mut().acts.push(Act::AddPrimitive(Primitive::Cube));
        h.step();
        let id = h.state_mut().editor.selection().unwrap();
        let mut cfg = *h.state_mut().selected().unwrap().support_cfg();
        cfg.raft = Some(Default::default());
        let app = h.state_mut();
        app.stage = Stage::Prepare;
        app.acts.extend([
            Act::Cmd(Command::SetSupportConfig(id, cfg)),
            Act::PrepareTool(crate::tools::PrepareTool::Raft),
        ]);
        for _ in 0..3 {
            h.step();
        }
        let at = h
            .query_all_by_role(egui::accesskit::Role::SpinButton)
            .next()
            .expect("the raft's thickness")
            .rect()
            .center();
        let button = |pressed| {
            move |pos| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }
        };
        h.event(egui::Event::PointerMoved(at));
        h.step();
        h.event(button(true)(at));
        h.step();
        for i in 1..=20 {
            h.event(egui::Event::PointerMoved(
                at + egui::vec2(3.0 * i as f32, 0.0),
            ));
            h.step();
        }
        assert!(h.state_mut().editor.in_transaction());
        h.event(button(false)(at + egui::vec2(60.0, 0.0)));
        for _ in 0..3 {
            h.step();
        }
        let app = h.state_mut();
        assert!(!app.editor.in_transaction());
        assert_ne!(
            *app.selected().unwrap().support_cfg(),
            cfg,
            "it was dragged"
        );
        assert!(app.editor.undo());
        assert_eq!(*app.selected().unwrap().support_cfg(), cfg, "one step back");
    }

    /// The path a user takes on a first run, with no window: pick a printer and resin, add
    /// shapes, hollow one, support it, and look at what the checks say and what gets drawn.
    #[test]
    fn a_first_session_end_to_end() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        assert!(app.job().is_ok());
        assert!(app.plate().x > 200.0, "the plate is the printer's");

        app.run(Act::AddPrimitive(Primitive::Sphere), 0.0);
        app.run(Act::AddPrimitive(Primitive::Cube), 0.0);
        assert_eq!(app.editor.scene().objects().len(), 2);
        let ball = app.editor.scene().objects()[0].id();
        // Adding the second laid the plate out: the two do not overlap.
        let (a, b) = (
            app.bounds(Some(ball)).unwrap(),
            app.bounds(app.editor.selection()).unwrap(),
        );
        assert!(a.1.x <= b.0.x || b.1.x <= a.0.x || a.1.y <= b.0.y || b.1.y <= a.0.y);
        // One undo takes the cube and its arrange away together.
        app.run(Act::Undo, 0.0);
        assert_eq!(app.editor.scene().objects().len(), 1);
        app.run(Act::Redo, 0.0);

        app.run(Act::Cmd(Command::SetHollow(ball, Some(2.0))), 0.0);
        settle(&mut app);
        let issues = app.issues();
        assert!(
            issues
                .iter()
                .any(|i| matches!(i.kind, IssueKind::Trap { .. }) && i.object == ball),
            "a sealed hollow sphere is a resin trap"
        );
        assert!(
            !issues
                .iter()
                .any(|i| matches!(i.kind, IssueKind::Island { .. })),
            "resting on the plate, nothing prints detached"
        );
        assert!(
            app.editor.print_grid().is_some(),
            "islands were measured at print resolution"
        );

        app.run(Act::Cmd(Command::GenerateSupports(ball)), 0.0);
        settle(&mut app);
        assert!(
            app.status.starts_with("Generated") || app.status.contains("island"),
            "{}",
            app.status
        );
        assert!(app.plate_height_mm > 20.0, "lifted on its supports");

        // The draw list: two meshes, the supports, a marker per island; and it is cheap to ask.
        let frame = crate::draw::frame(&app, 1.6);
        let islands = app
            .issues()
            .iter()
            .filter(|i| matches!(i.kind, IssueKind::Island { .. }))
            .count();
        assert_eq!(frame.draws.len(), 3 + islands);
        assert!(!frame.lines.is_empty());

        // Flying to an issue selects its object and ends looking at it.
        app.run(Act::FocusIssue(0), 0.0);
        assert!(app.animate_camera(FLY_SECONDS * 2.0));
        assert!((app.cam.target - app.issues()[0].pos).length() < 1e-3);
        assert!(
            !app.animate_camera(FLY_SECONDS * 3.0),
            "the transition is over"
        );
    }

    /// A printer switch that changes the settings in use is announced in the status line.
    #[test]
    fn a_settings_change_from_a_printer_switch_reaches_the_status_line() {
        let mut app = app();
        app.run(Act::SetPrinter(Some("elegoo/saturn-4-ultra".into())), 0.0);
        app.run(Act::SetResin(Some("elegoo/standard-grey".into())), 0.0);
        app.run(Act::SetPrinter(Some("phrozen/sonic-mini-8k".into())), 0.0);
        assert!(
            app.status
                .starts_with("Print settings changed with the printer"),
            "{}",
            app.status
        );
    }

    /// Framing with nothing selected and nothing on the plate still has something to look at.
    #[test]
    fn framing_an_empty_plate_shows_the_plate() {
        let mut app = app();
        app.run(Act::FrameAll, 0.0);
        app.animate_camera(FLY_SECONDS * 2.0);
        let p = app.plate();
        assert!((app.cam.target.truncate() - glam::Vec2::new(p.x, p.y) * 0.5).length() < 1.0);
    }
}
