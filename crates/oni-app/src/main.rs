// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer desktop app (Phase 1 shell).
//!
//! Left: device/profile, print settings, an **object list** + per-object placement. Center: a wgpu
//! **3D viewport** (depth-buffered) of the plate + all objects, selected one highlighted. Bottom:
//! a **live per-layer preview** of the combined slice. Slice-to-file via `oni-core`.

mod viewport;

use eframe::egui;
use oni_core::{
    build_params, default_settings, slice_to_path, CancelToken, JobConfig, SliceOutcome,
};
use oni_geo::support::{ManualSupport, SupportEdits, SupportPointKind, SupportStrength};
use oni_geo::{
    stl::load_stl_path, Aabb, DefectEdges, DrainHole, Mat4, Mesh, MeshHealth, OrientQuality,
    PositionedModel, RaftFootprint, RaftStyle, RepairReport, SupportConfig, SupportStructure, Vec2,
    Vec3,
};
use oni_hollow::hollow as hollow_mesh;
use oni_profiles::{
    PrintSettings, PrinterProfile, ProfileFile, ProfileId, ProfileRegistry, ProfileSource,
    Provenance, ResinProfile,
};
use oni_slice::{
    detect_preflight, Island, IslandParams, IslandScan, MultiSlicer, ResinTrap, SliceParams,
    Slicer, SuctionCup, TrapParams, VoxelBlob,
};
use oni_support::SupportSession;
use oni_types::{AntiAlias, FormatId, Mirror, Resolution};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use viewport::{
    build_volume_box, plate_grid, Camera, LineVertex, Projection, Scene, Vertex, Viewport,
};

/// How many entries the recent-projects list / resume offer keeps.
const MAX_RECENT: usize = 8;
/// Leading segment of a generated output filename when the user hasn't picked one.
/// `-1` anticipates multiple plates per project; today there is only ever one.
const DEFAULT_SLICE_PREFIX: &str = "plate-1";
const COLOR_SELECTED: [f32; 3] = [0.95, 0.62, 0.25];
const COLOR_NORMAL: [f32; 3] = [0.55, 0.60, 0.72];
/// Models whose mesh isn't clean (open holes, non-manifold edges, or flipped normals) — tinted dark
/// red so the user repairs before slicing. The red wins over the selection amber (a broken object
/// must read as broken), so there's a brighter variant for the broken-AND-selected case so the
/// selection is still distinguishable.
const COLOR_UNHEALTHY: [f32; 3] = [0.55, 0.06, 0.05];
const COLOR_UNHEALTHY_SEL: [f32; 3] = [0.78, 0.16, 0.12];
/// Defect-location overlay on flagged models — hole rims (bright amber-yellow) and non-manifold
/// edges (magenta), chosen to read against both the dark-red unhealthy tint and the normal body
/// color (and distinct from the orange drain markers).
const COLOR_DEFECT_HOLE: [f32; 3] = [1.0, 0.85, 0.15];
const COLOR_DEFECT_NM: [f32; 3] = [0.95, 0.25, 0.85];
/// Support geometry in the viewport (distinct teal so it reads against the model).
const COLOR_SUPPORT: [f32; 3] = [0.25, 0.72, 0.66];
/// Whole-column highlights in the edit tool: a clear blue under the cursor, a deeper saturated
/// blue once selected — both read against the teal columns, amber markers and red island crosses.
const COLOR_SUPPORT_HOVER: [f32; 3] = [0.38, 0.62, 0.95];
const COLOR_SUPPORT_SELECTED: [f32; 3] = [0.22, 0.42, 1.0];
/// Support-tip pick markers in the edit tool (bright so they read on top of the teal pillars),
/// and the amber highlight for the selected one.
const COLOR_TIP_MARKER: [f32; 3] = [0.55, 0.95, 0.88];
const COLOR_TIP_SELECTED: [f32; 3] = [0.98, 0.75, 0.22];
/// Ray-to-marker distance (mm) within which a click in the edit tool selects a support.
const SUPPORT_PICK_MM: f32 = 1.0;
/// Build-volume box edges: muted by default, warning-red when a model overshoots the build height.
const BUILD_BOX_COLOR: [f32; 3] = [0.34, 0.40, 0.52];
const BUILD_BOX_OVER_COLOR: [f32; 3] = [0.90, 0.28, 0.24];
/// Drain-hole markers — a vivid orange that pops against the model + supports.
const COLOR_DRAIN: [f32; 3] = [1.0, 0.42, 0.02];
/// Resin-trap wireframes — an alarming hot magenta-red surface around each enclosed void, read as a
/// "fix this before printing" warning (distinct from the orange drain markers you fix it with).
const COLOR_TRAP: [f32; 3] = [1.0, 0.15, 0.45];
/// **Suction cups** — violet, and deliberately *not* cyan.
///
/// Traps and cups are drawn as the same kind of thing (a wireframe of the trapped volume), so colour
/// carries the entire distinction and has to survive a crowded viewport. Cyan was the obvious pick
/// and the wrong one: it sits on top of `COLOR_ATTN_WARN` (`0.0, 0.85, 1.0`) and in the same family
/// as the teal supports and tip markers — tolerable for a sparse box, a mess once a whole surface is
/// drawn in it. Violet is unused elsewhere in the palette and separates from the trap magenta by hue
/// rather than brightness, which survives both light and dark surroundings.
const COLOR_CUP: [f32; 3] = [0.72, 0.45, 1.0];
/// **Attention-point** markers — a small, half-embedded (depth-tested), tip-sized ball at every spot
/// that needs a support, in two **bright, saturated** severities so they never dissolve into the
/// shaded model: **Critical** (an *island* = geometry that WILL print detached) is vivid red;
/// **Warning** (an *unplaceable* auto-support = an overhang that may sag) is vivid cyan. The **browsed**
/// one keeps its size but switches to a lighter/glowing tint of the same colour to mark "in view".
const COLOR_ATTN_CRIT: [f32; 3] = [1.0, 0.12, 0.10];
const COLOR_ATTN_CRIT_SEL: [f32; 3] = [1.0, 0.55, 0.50];
const COLOR_ATTN_WARN: [f32; 3] = [0.0, 0.85, 1.0];
const COLOR_ATTN_WARN_SEL: [f32; 3] = [0.6, 1.0, 1.0];
/// De-dup radius (mm): a Warning within this of a Critical is the same failed anchor → drop it.
const ATTN_DEDUP_MM: f32 = 1.5;
/// "Front of the printer" marker — a warm accent so it reads as an orientation cue, distinct from the
/// cool grid/build-box. A fixed reference: whatever you face toward it is what prints at the printer's front.
const FRONT_MARKER_COLOR: [f32; 3] = [0.85, 0.60, 0.25];
/// Build-plate slab in the print simulator — a metallic grey so the upside-down part reads as hanging
/// from a plate.
const COLOR_PLATE: [f32; 3] = [0.55, 0.57, 0.60];
/// How far a drain hole reaches past the wall into the cavity (mm), added to the hollow wall.
const DRAIN_PENETRATION_MM: f32 = 5.0;
/// Idle delay (seconds) before auto-regenerating supports after a tilt/scale, so a continuous drag
/// triggers a single regen on settle rather than one per frame.
const SUPPORT_REGEN_DEBOUNCE: f64 = 0.25;
/// UI accent (amber) — active tab, selections, focus. Mirrors the viewport's selected-object colour.
const ACCENT: egui::Color32 = egui::Color32::from_rgb(238, 158, 64);
const WARN: egui::Color32 = egui::Color32::from_rgb(230, 110, 60);
/// Nominal size a built-in primitive is inserted at: big enough to show detail and to support
/// meaningfully, small enough to be a quick test print on any machine in the catalog.
const PRIMITIVE_SIZE_MM: f32 = 20.0;
/// Stage-bar band fill — darker than the default panel fill so the workflow tabs read as their
/// own chrome layer between the text menubar and the workspace.
const STAGE_BAR_FILL: egui::Color32 = egui::Color32::from_gray(21);
/// Inset background of segmented controls (darker than the side panel they sit on).
const SEGMENT_BG: egui::Color32 = egui::Color32::from_gray(18);
/// Corner margin of the floating view-controls overlay (snug top-right of the viewport). The
/// clip slider shares that edge, so its track starts *below* the overlay (see `clip_track`).
const VIEW_OVERLAY_MARGIN: f32 = 12.0;
/// How often a waiting state (history settling, a slice in progress) re-checks itself when nothing
/// else wakes the UI. Background jobs request a repaint when they finish and input repaints on its
/// own, so this is only a heartbeat; repainting every frame instead kept a core busy while idle.
const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// Named Phosphor icon glyphs used in the UI (the font is registered in `setup_style`). Aliased so
/// call sites read intent, not codepoints.
mod icons {
    pub use egui_phosphor::regular::{
        ARROW_CLOCKWISE as RESUME, ARROW_COUNTER_CLOCKWISE as RESET, COMPASS_TOOL as ORIENT,
        CUBE as BRAND, GEAR_SIX as SETTINGS, LINK, LINK_BREAK as UNLINK, LOCK_SIMPLE as LOCK,
        LOCK_SIMPLE_OPEN as UNLOCK, PAUSE, PENCIL_SIMPLE as EDIT, PLAY, PLUS as ADD,
        TRASH as DELETE, WARNING as WARN, X as REMOVE,
    };
}

/// The final outcome of a background slice job, sent back to the UI thread once.
enum SliceDone {
    Ok(Box<SliceOutcome>, PathBuf),
    Err(String),
}

/// A slice running on a background thread. Slicing every layer is heavy, so it must not block the
/// egui event loop (that's what makes the window "not responding"). Progress is shared via atomics;
/// the result arrives on `rx`.
struct SliceJob {
    rx: mpsc::Receiver<SliceDone>,
    done: Arc<AtomicU32>,
    total: Arc<AtomicU32>,
    cancel: CancelToken,
}

/// Monotonic object ids — stable across list edits, so a background hollow result maps back to the
/// right object even if the object list changed while it computed.
static NEXT_OBJ_ID: AtomicU64 = AtomicU64::new(1);

/// A finished whole-plate pre-flight check for one object: its id, the geometry key at job start,
/// and the findings. The key lets `poll_preflight` discard a result whose object was moved/reshaped
/// mid-compute (its world-space regions would otherwise pin to the new position).
struct PreflightFindings {
    id: u64,
    key: u64,
    traps: Vec<ResinTrap>,
    cups: Vec<SuctionCup>,
    islands: Vec<Island>,
}

type PreflightResult = Vec<PreflightFindings>;

/// Pre-slice estimate of a print's resin use and time (see `App::print_estimate`).
struct PrintEstimate {
    /// Cured-resin volume (millilitres): model walls (minus hollow cavity) + supports + raft.
    volume_ml: f32,
    /// Volume × the resin's density.
    weight_g: f32,
    /// Volume × the resin's price/litre; `None` when the resin has no price set.
    cost: Option<f32>,
    /// Total print time (seconds) from exposure + lift/retract motion.
    seconds: f32,
    /// Layer count the time is based on (print height ÷ layer height).
    layers: usize,
}

/// A queued/in-flight hollow request (one object). `scale` is captured at request time for the
/// wall-thickness compensation; `report` updates the status line (off for load-time re-hollows).
#[derive(Clone, Copy)]
struct HollowReq {
    id: u64,
    wall: f32,
    /// Per-axis scale at request time; the local wall is derived from its **smallest** component.
    scale: [f32; 3],
    report: bool,
}

/// Result of a background hollow, sent back once.
struct HollowDone {
    req: HollowReq,
    shell: Option<Mesh>,
    under_resolved: bool,
}

/// The in-flight hollow job (hollowing voxelizes + distance-transforms + surface-nets — heavy, so it
/// runs off the UI thread). One at a time; the rest wait in `hollow_queue`.
struct HollowActive {
    req: HollowReq,
    rx: mpsc::Receiver<HollowDone>,
}

/// A queued support generation for one object (by stable id, like `HollowReq`). Deliberately
/// light: the heavy inputs (positioned mesh, edits, drain holes) are captured when the job
/// *starts* (`pump_support_gen_queue`), not when it's queued, so a request that waited behind
/// another picks up the freshest placement + edit set.
#[derive(Clone, Copy)]
struct SupportGenReq {
    id: u64,
    cfg: SupportConfig,
}

/// Result of a background support generation, sent back once.
struct SupportGenDone {
    req: SupportGenReq,
    /// Placement the job generated for; if the object moved mid-compute the world-space result is
    /// for the wrong spot and the apply step regenerates instead of landing it.
    key: XformKey,
    xform_mat: Mat4,
    result: Result<(Arc<SupportSession>, SupportStructure), String>,
}

/// The in-flight support generation (`SupportSession::new` re-voxelizes the whole model — the
/// expensive half — so it runs off the UI thread). One at a time; the rest wait in
/// `support_gen_queue`, and a newer request for the same object supersedes its queued one.
struct SupportGenActive {
    req: SupportGenReq,
    rx: mpsc::Receiver<SupportGenDone>,
}

/// The object a live drag is moving, split into the viewport's moving layer by `rebuild`.
///
/// `t0` is its placement when the layer was built (the coordinates the layer's vertices are in);
/// each drag frame only recomputes `App::drag_delta = transform_now · t0⁻¹`. The full rebuild
/// (slicer, preview, estimate, support/hollow invalidation) runs once, when the drag ends.
struct DragLayer {
    id: u64,
    t0: Mat4,
}

/// Something that replaces the whole scene, and so asks about unsaved changes first.
#[derive(Clone, Debug, PartialEq)]
enum SceneAction {
    /// File ▸ New project.
    New,
    /// File ▸ Open project… (the file picker comes *after* the question, as in other apps).
    Open,
    /// A specific project: Open recent, or the resume banner.
    OpenPath(PathBuf),
}

/// What a viewport drag is currently doing.
#[derive(Clone, Copy)]
enum DragMode {
    None,
    Orbit,
    GizmoTranslate {
        axis: usize,
        s_grab: f32,
        pos_grab: [f32; 3],
        origin: Vec3,
    },
    GizmoScale {
        axis: usize,
        s_grab: f32,
        scale_grab: [f32; 3],
        origin: Vec3,
    },
    GizmoRotate {
        axis: usize,
        origin: Vec3,
        last_angle: f32,
    },
    /// Dragging a clip-range handle (`top` = the upper handle that strips from the top down).
    ClipHandle {
        top: bool,
    },
}

/// Which transform gizmo is active (mutually exclusive). There's always one — to inspect without
/// nudging the model, leave the Layout stage (no gizmos elsewhere) or **lock** the object
/// (`SceneObject::locked`), which hides the arms and makes a drag orbit instead.
#[derive(Clone, Copy, PartialEq)]
enum GizmoMode {
    Translate,
    Rotate,
    Scale,
}

/// How many supports — maps to point spacing (smaller spacing = more, denser supports).
#[derive(Clone, Copy, PartialEq)]
enum SupportDensity {
    Low,
    Medium,
    High,
    VeryHigh,
}

impl SupportDensity {
    const ALL: [SupportDensity; 4] = [
        SupportDensity::Low,
        SupportDensity::Medium,
        SupportDensity::High,
        SupportDensity::VeryHigh,
    ];
    fn spacing_mm(self) -> f32 {
        match self {
            SupportDensity::Low => 6.0,
            SupportDensity::Medium => 3.0,
            SupportDensity::High => 2.0,
            SupportDensity::VeryHigh => 1.3,
        }
    }
    fn label(self) -> &'static str {
        match self {
            SupportDensity::Low => "Low",
            SupportDensity::Medium => "Medium",
            SupportDensity::High => "High",
            SupportDensity::VeryHigh => "Very high",
        }
    }
}

/// Copy a strength preset's radii + tip depth into the config — the **global default**;
/// individual supports can carry their own [`SupportStrength`] class via the edit tool (per-point
/// overrides), which routing resolves per support. The class + radii/depth table lives in
/// `oni-geo` so both paths use the same numbers. Combine with density: e.g. dense + Light =
/// many gentle supports (little scarring), sparse + Heavy = a few strong ones.
fn apply_strength(s: SupportStrength, cfg: &mut SupportConfig) {
    let (p, c, b) = s.radii();
    cfg.pillar_radius_mm = p;
    cfg.contact_radius_mm = c;
    cfg.base_radius_mm = b;
    cfg.contact_depth_mm = s.depth_mm();
}

/// A support selected in the edit tool, on the selected object: a routed tip. The index is into the
/// object's *current* structure; re-resolved by contact proximity after each regeneration.
/// (Unplaceable points are no longer selected here — they're surfaced through the attention-point
/// browser instead; see [`AttentionPoint`].)
#[derive(Clone, Copy, PartialEq)]
enum SupportSel {
    Tip(usize),
}

/// One class of pre-flight finding, each with its **own** remedy and therefore its own step in the
/// fixing flow.
///
/// The pre-flight used to present every finding in one flat browser: a single critical island buried
/// among twenty-six "may sag" overhangs, with traps and cups counted but not browsable at all. That
/// makes the important thing the hardest to reach. Splitting by topic lets you work one problem to
/// completion — and lets the viewport show *only* that problem's markers while you do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PreflightTopic {
    /// Enclosed voids: resin can't get out at all. Fixed by **draining**.
    Traps,
    /// Pockets open only downward: resin does leave, but the plate has to pull it out against a
    /// vacuum every layer. Fixed by **venting** — which is why calling it "draining" was wrong: a cup
    /// already drains, that's the whole distinction from a trap.
    Cups,
    /// Cured material with no path to the plate — it prints detached. Fixed by **supporting**.
    Islands,
    /// Overhangs the auto-router couldn't anchor. They stay attached but may sag.
    Overhangs,
}

impl PreflightTopic {
    /// Overview order: worst first, so the thing that ruins a print is the thing you see first.
    const ALL: [PreflightTopic; 4] = [
        PreflightTopic::Islands,
        PreflightTopic::Traps,
        PreflightTopic::Cups,
        PreflightTopic::Overhangs,
    ];

    fn label(self) -> &'static str {
        match self {
            PreflightTopic::Traps => "Resin traps",
            PreflightTopic::Cups => "Suction cups",
            PreflightTopic::Islands => "Islands",
            PreflightTopic::Overhangs => "Unsupported overhangs",
        }
    }

    /// Singular noun for the browser's per-item line.
    fn item(self) -> &'static str {
        match self {
            PreflightTopic::Traps => "trap",
            PreflightTopic::Cups => "cup",
            PreflightTopic::Islands => "island",
            PreflightTopic::Overhangs => "overhang",
        }
    }

    /// What the finding does to a print, in one line.
    fn consequence(self) -> &'static str {
        match self {
            PreflightTopic::Traps => "resin can't escape — suction on peel, or a blowout",
            PreflightTopic::Cups => "drains only downward, so every peel fights a vacuum",
            PreflightTopic::Islands => "prints detached and falls into the vat",
            PreflightTopic::Overhangs => "stays attached but may sag or lose detail",
        }
    }

    /// The action button's verb — deliberately different per topic.
    fn remedy(self) -> &'static str {
        match self {
            PreflightTopic::Traps => "Drain this trap",
            PreflightTopic::Cups => "Vent this cup",
            PreflightTopic::Islands | PreflightTopic::Overhangs => "Add support here",
        }
    }

    fn remedy_hint(self) -> &'static str {
        match self {
            PreflightTopic::Traps => {
                "Drill a drain hole from the nearest surface into this cavity, so the resin inside \
                 can get out."
            }
            PreflightTopic::Cups => {
                "Drill a vent from the nearest surface into this pocket. It already drains downward \
                 — the hole is what stops a vacuum forming as the plate lifts."
            }
            PreflightTopic::Islands => {
                "Anchor this island: drop a manual support at the nearest surface point."
            }
            PreflightTopic::Overhangs => "Anchor this overhang: drop a manual support here.",
        }
    }

    /// Critical topics will ruin the print; the others are judgement calls.
    fn is_critical(self) -> bool {
        matches!(self, PreflightTopic::Traps | PreflightTopic::Islands)
    }

    /// Marker colour, matching what the viewport draws for this topic.
    fn color(self) -> [f32; 3] {
        match self {
            PreflightTopic::Traps => COLOR_TRAP,
            PreflightTopic::Cups => COLOR_CUP,
            PreflightTopic::Islands => COLOR_ATTN_CRIT,
            PreflightTopic::Overhangs => COLOR_ATTN_WARN,
        }
    }
}

/// How bad a "needs a support here" spot is — drives the marker colour + browser label.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Severity {
    /// An **island**: cured geometry with no path to the plate — it WILL print detached. (red)
    Critical,
    /// An **unplaceable auto-support**: an overhang the router couldn't anchor — it may sag or lose
    /// detail, but the surface is otherwise attached. (amber)
    Warning,
}

/// A unified "this spot needs a support" marker, gathered from both detectors (pre-flight islands +
/// the generator's unplaceable points), de-duplicated, and browsable with camera-centering. World
/// space; `object` indexes [`App::objects`] so "Add support here" can snap into that object's frame.
#[derive(Clone, Copy)]
struct AttentionPoint {
    pos: Vec3,
    severity: Severity,
    object: usize,
}

/// Which workflow stage the left tools panel is showing. The stages run left→right: **Layout**
/// (place/orient — the only stage with active transform gizmos), **Prepare** (hollow, drain holes,
/// supports, rafts — model-prep tools, no transforms so nothing moves by accident), **Export** (slice).
#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Layout,
    Prepare,
    Export,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Layout, Tab::Prepare, Tab::Export];
    fn label(self) -> &'static str {
        match self {
            Tab::Layout => "Layout",
            Tab::Prepare => "Prepare",
            Tab::Export => "Export",
        }
    }
}

/// The Prepare stage's active tool (Lychee-style: one tool at a time, its settings are the only
/// panel shown, and it owns viewport clicks). `Hollow` is the neutral default — it has no click
/// behavior, so clicking in the viewport still selects objects. Transient (not persisted), like
/// `Tab`. Replaces the old independent `placing_drain`/`editing_supports` booleans, making mutual
/// exclusion structural.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum PrepareTool {
    #[default]
    Hollow,
    Drain,
    Supports,
}

impl PrepareTool {
    const ALL: [PrepareTool; 3] = [
        PrepareTool::Hollow,
        PrepareTool::Drain,
        PrepareTool::Supports,
    ];
    fn label(self) -> &'static str {
        match self {
            PrepareTool::Hollow => "Hollow",
            PrepareTool::Drain => "Drain holes",
            PrepareTool::Supports => "Supports",
        }
    }
}

/// Sub-mode of the Supports tool: auto-generation settings, the raft, or the manual edit mode
/// (the only sub-mode that captures viewport clicks).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SupportsMode {
    #[default]
    Auto,
    Raft,
    Edit,
}

impl SupportsMode {
    const ALL: [SupportsMode; 3] = [SupportsMode::Auto, SupportsMode::Raft, SupportsMode::Edit];
    fn label(self) -> &'static str {
        match self {
            SupportsMode::Auto => "Auto",
            SupportsMode::Raft => "Raft",
            SupportsMode::Edit => "Edit",
        }
    }
}

/// What the central workspace shows: the 3D solid view or the 2D mask of the active layer.
#[derive(Clone, Copy, PartialEq)]
enum ViewMode {
    Solid3D,
    Mask2D,
}

impl ViewMode {
    fn label(self) -> &'static str {
        match self {
            ViewMode::Solid3D => "3D",
            ViewMode::Mask2D => "2D mask",
        }
    }
}

/// Resolution/AA tier for the 2D mask preview and the 3D cross-section cap. Trades preview slice
/// cost — paid on the UI thread on every clip-slider move / preview refresh — against how
/// faithfully thin features (support pillars especially: Ø1.2 mm ≈ 6 px at Fast, 11 px at
/// Balanced, 22 px at Crisp on a 12K printer) read in the mask. **The exported print file always
/// slices at the printer's full native resolution regardless of this setting.** Worst-case
/// measured cost per preview re-slice (plate-filling model): Fast ~1.5 ms, Balanced ~20 ms,
/// Crisp ~80 ms — and the raster is bbox-limited, so typical models cost far less.
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum PreviewQuality {
    Fast,
    Balanced,
    Crisp,
}

impl PreviewQuality {
    fn max_px(self) -> u32 {
        match self {
            PreviewQuality::Fast => 1024,
            PreviewQuality::Balanced => 2048,
            PreviewQuality::Crisp => 4096,
        }
    }

    /// Preview AA is a shape-fidelity choice, deliberately independent of the resin's print AA:
    /// the cap shader alpha-tests (≥0.5) a linearly-sampled texture, so grayscale coverage in the
    /// bitmap reconstructs a smooth sub-texel contour on the cut face.
    fn antialias(self) -> AntiAlias {
        match self {
            PreviewQuality::Fast => AntiAlias::None,
            _ => AntiAlias::Grayscale { samples: 4 },
        }
    }

    fn label(self) -> &'static str {
        match self {
            PreviewQuality::Fast => "Fast (1024 px)",
            PreviewQuality::Balanced => "Balanced (2048 px + AA)",
            PreviewQuality::Crisp => "Crisp (4096 px + AA)",
        }
    }
}

/// User preferences shown in the Settings window. Persisted across sessions via eframe storage.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Settings {
    /// Invert the vertical axis when orbiting the camera. On by default.
    invert_orbit_y: bool,
    /// Orbit around the **selected object** instead of the plate centre. On by default.
    ///
    /// The camera is an orbit rig about `Camera::target`, which `frame` parks at the middle of the
    /// build volume — so dragging swings an off-centre object around the plate rather than circling
    /// it, which is the wrong pivot the moment you are inspecting one part. With nothing selected
    /// the plate centre is still right (you are looking at the whole plate), so this keys off the
    /// selection rather than being a mode.
    orbit_around_selection: bool,
    /// On startup, offer to resume the most recent project. On by default.
    offer_resume: bool,
    /// While exporting, climb the 2D mask preview through the layers as they're sliced. On by default.
    realtime_preview: bool,
    /// Print the per-phase slice timing breakdown (build/compute/encode) after each slice. Off by
    /// default — a profiling aid.
    show_slice_timing: bool,
    /// In the print simulator, animate the plate's Z peel cycle (lift to release the layer from the FEP,
    /// then retract) instead of a smooth monotonic climb. On by default.
    sim_z_peel: bool,
    /// Mask-preview quality (2D view + 3D cut cap) — see [`PreviewQuality`]. Balanced by default.
    preview_quality: PreviewQuality,
    /// Draw support + raft geometry in the 3D viewport. On by default; turn off to unocclude the
    /// model for diagnosis (e.g. reading the resin-trap boxes or drain markers a support forest
    /// hides). Supports stay visible while the Supports ▸ Edit tool is active regardless, so you can
    /// always see what you're editing.
    show_supports: bool,
    /// Auto-orient search precision (`OrientQuality`). Balanced by default; Thorough spends more
    /// compute for the last fraction of a degree on gnarly meshes.
    #[serde(default = "default_orient_quality")]
    orient_quality: OrientQuality,
}

fn default_orient_quality() -> OrientQuality {
    OrientQuality::Balanced
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            invert_orbit_y: true,
            orbit_around_selection: true,
            offer_resume: true,
            realtime_preview: true,
            show_slice_timing: false,
            sim_z_peel: true,
            preview_quality: PreviewQuality::Balanced,
            show_supports: true,
            orient_quality: OrientQuality::Balanced,
        }
    }
}

/// One entry in the recent-projects list (persisted, most-recent first).
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct RecentProject {
    path: String,
}

/// The user's owned printers/resins (by profile id) — the curated subset of the catalog shown in the
/// dropdowns. Persisted under the `"library"` storage key.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Library {
    printers: Vec<String>,
    resins: Vec<String>,
}

/// Which screen the Manage window shows.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ManageTab {
    #[default]
    Printers,
    Resins,
}

/// Scale bounds (percent), shared by the gizmo drag and the numeric fields so neither can reach a
/// value the other rejects.
const SCALE_MIN: f32 = 1.0;
const SCALE_MAX: f32 = 2000.0;

/// An object's placement as a comparable key: `(rotation °, scale % per axis, position mm)`.
/// Supports/sessions generated for a different key are stale.
type XformKey = ([f32; 3], [f32; 3], [f32; 3]);

/// One mesh placed on the build plate with its own transform.
/// A drain hole stored in the object's **local** frame (so it follows move/rotate/scale/lift). The
/// slicer-facing world `DrainHole` is derived in `positioned_for_slice`.
#[derive(Clone, Copy)]
struct DrainHoleLocal {
    point: Vec3, // surface hit (local)
    dir: Vec3,   // unit inward direction (local)
    radius_mm: f32,
    length_mm: f32,
}

/// `Clone` so the undo/redo history can snapshot the whole scene. The clone keeps the same `id` (so an
/// in-flight background job still maps back after an undo).
#[derive(Clone)]
struct SceneObject {
    /// Stable id (monotonic), so background jobs can map results back across list edits.
    id: u64,
    name: String,
    /// Locked against transforms — hides the gizmo, makes drags orbit, and disables the numeric
    /// Transform controls / Auto-orient / Arrange for this object, so it can't be nudged by accident.
    locked: bool,
    /// Shared, never mutated in place: undo snapshots, positioned models and background jobs all
    /// hold the same triangles instead of copying them (a repair swaps in a new `Arc`).
    mesh: Arc<Mesh>,
    rot: [f32; 3], // degrees
    /// Per-axis scale (percent of imported size) in the model's **own** frame — applied before the
    /// rotation, so the factors always act on the model's X/Y/Z. Equal components = uniform.
    scale_pct: [f32; 3],
    /// Keeps the three scale axes linked while editing: a change to one drives the others by the
    /// same ratio, so the shape can only grow/shrink, never distort. Per object (not global) so it
    /// follows the selection, and persisted with the project.
    scale_locked: bool,
    /// Local bounding-box size of `mesh` at 100 % — the basis for the Size mm fields. Cached
    /// because it's needed every frame by the transform panel and only changes when the mesh does
    /// (import / repair).
    base_size: Vec3,
    pos: [f32; 3], // plate mm: (x, y) center, z lift
    /// Auto-generated supports (world space) + the transform they were built for. Cleared when the
    /// object moves so stale supports never get sliced. Shared like `mesh`; the one in-place edit
    /// (following a plain move) goes through `Arc::make_mut`.
    supports: Option<Arc<SupportStructure>>,
    support_xform: Option<XformKey>,
    /// The world placement transform the supports were built at, so a plain move / Z-spin can rigidly
    /// transform them to follow the model instead of dropping them.
    support_xform_mat: Option<Mat4>,
    /// This object's support + raft settings — a **property of the object** (each object on the
    /// plate can be supported differently, like the industry slicers). The Supports/Raft panels
    /// edit the selected object's copy; every generation path (Generate, transform regen, manual
    /// edits) reads it; persisted per object with the project.
    support_cfg: SupportConfig,
    /// The `SupportConfig` the current supports were actually built with (may lag `support_cfg`
    /// when settings were tweaked without regenerating) — persisted with the resolved set so
    /// loaded supports realize exactly as saved. `None` = unsupported.
    support_cfg_used: Option<SupportConfig>,
    /// Set when supports were dropped by a tilt/scale change and an auto-regeneration is pending.
    support_regen: bool,
    /// Last-seen `xform_key`, to debounce auto-regen while a tilt/scale is still changing.
    prev_xform: XformKey,
    /// Extra Z lift applied while supported, so the model floats off the plate and the pillars (+ a
    /// raft) have room underneath. Set on Generate from `support_cfg.lift_mm`; reset to 0 when supports
    /// are cleared or dropped.
    support_lift_mm: f32,
    /// Manual support edits in the object's **local** frame (additions / removals / per-support
    /// strength overrides + the manual-only flag). Applied over the auto set on every
    /// (re)generation, so they survive transforms; persisted with the project.
    support_edits: SupportEdits,
    /// Cached detection session (voxel grid + detected points) for the placement in
    /// `support_session_key` and the session's own config — makes edit-tool clicks re-route in
    /// milliseconds instead of re-voxelizing. `Arc` so undo snapshots clone cheaply.
    support_session: Option<Arc<SupportSession>>,
    support_session_key: Option<XformKey>,
    /// Hollow inner shell in **local** mesh coordinates (transforms with the object). `None` = solid.
    hollow_shell: Option<Arc<Mesh>>,
    /// `(scale_pct, wall_mm)` the shell was built at — survives move/rotate/lift, invalidated on scale
    /// change (which would distort the wall thickness).
    hollow_key: Option<([f32; 3], f32)>,
    /// Drain holes (local frame); subtracted from the slice to drain the cavity.
    drain_holes: Vec<DrainHoleLocal>,
    /// Cavity lattice, applied at slice time inside the hollow shell (see `oni_geo::Infill`).
    /// `None` = an empty shell. Persisted per object; meaningless without a hollow.
    infill: Option<oni_geo::Infill>,
    /// Mesh printability check (holes, non-manifold edges, …), computed on construction and refreshed
    /// after a repair. Drives the build-plate tint and the object-list warning icon.
    health: MeshHealth,
    /// Where the defects are (local frame): hole-rim + non-manifold edges, drawn as overlay lines on
    /// flagged models so the user can see what needs repairing. Refreshed with `health`.
    defects: DefectEdges,
    /// Resin traps (enclosed voids) + islands (ungrounded solid) found by the last pre-flight check,
    /// in **world** space. Advisory only (not persisted, not part of the undo signature); cleared
    /// when the object's geometry moves/reshapes/re-supports (see `preflight_key`), so stale markers
    /// never linger.
    traps: Vec<ResinTrap>,
    /// Suction cups — pockets sealed above and open only downward. Distinct from `traps`: a trap has
    /// no way out and shows as a magenta box; a cup drains, but only downward, so it fights the peel.
    cups: Vec<SuctionCup>,
    islands: Vec<Island>,
    /// The geometry key the pre-flight results were computed for; a mismatch means they're stale.
    preflight_key: Option<u64>,
}

impl SceneObject {
    fn new(
        name: String,
        mesh: impl Into<Arc<Mesh>>,
        rot: [f32; 3],
        scale_pct: [f32; 3],
        pos: [f32; 3],
    ) -> Self {
        let mesh = mesh.into();
        let (health, defects) = oni_geo::analyze_with_defects(&mesh);
        let base_size = local_size(&mesh);
        Self {
            id: NEXT_OBJ_ID.fetch_add(1, Ordering::Relaxed),
            name,
            locked: false,
            mesh,
            rot,
            scale_pct,
            scale_locked: true,
            base_size,
            pos,
            supports: None,
            support_xform: None,
            support_xform_mat: None,
            support_cfg: SupportConfig::default(),
            support_cfg_used: None,
            support_regen: false,
            prev_xform: (rot, scale_pct, pos),
            support_lift_mm: 0.0,
            support_edits: SupportEdits::default(),
            support_session: None,
            support_session_key: None,
            hollow_shell: None,
            hollow_key: None,
            drain_holes: Vec::new(),
            infill: None,
            health,
            defects,
            traps: Vec::new(),
            cups: Vec::new(),
            islands: Vec::new(),
            preflight_key: None,
        }
    }

    /// Positioned model: scale + rotate about the mesh centroid, drop onto the plate, then place
    /// (including the support elevation, so the model floats consistently in view + slice). Shares
    /// the mesh rather than copying it.
    fn positioned(&self) -> PositionedModel {
        PositionedModel {
            transform: self.transform(),
            ..PositionedModel::new(self.mesh.clone())
        }
    }

    /// The placement transform alone (what [`Self::positioned`] would carry), for the many callers
    /// that only map points between the object's frame and the world.
    fn transform(&self) -> Mat4 {
        oni_geo::placement_transform(
            &self.mesh,
            self.scale_vec(),
            self.rot.map(f32::to_radians),
            Vec3::new(self.pos[0], self.pos[1], self.pos[2] + self.support_lift_mm),
        )
    }

    /// The outer mesh in world space at transform `t` (no shell, no supports): what picking and
    /// surface snapping test against.
    fn world_tris(&self, t: Mat4) -> Vec<[Vec3; 3]> {
        self.mesh
            .triangles
            .iter()
            .map(|tri| tri.vertices.map(|v| t.transform_point3(v)))
            .collect()
    }

    /// Scale as a factor per axis (the `place_on_plate` form of `scale_pct`).
    fn scale_vec(&self) -> Vec3 {
        Vec3::from(self.scale_pct) / 100.0
    }

    /// True when the axes differ enough to matter (the model is genuinely distorted, not just
    /// carrying float noise from a linked drag).
    fn non_uniform_scale(&self) -> bool {
        let s = self.scale_pct;
        (s[0] - s[1]).abs() > 1e-3 || (s[0] - s[2]).abs() > 1e-3
    }

    /// The model's size in mm along its **own** axes (before rotation) at the current scale — what
    /// the Size fields show and edit.
    fn size_mm(&self) -> Vec3 {
        self.base_size * self.scale_vec()
    }

    /// Positioned model with its supports + hollow shell + drain holes attached, so the slicer/preview
    /// include them.
    fn positioned_for_slice(&self) -> PositionedModel {
        let mut pm = self.positioned();
        pm.supports = self.supports.clone();
        pm.hollow_shell = self.hollow_shell.clone();
        pm.drain_holes = self.world_drain_holes(pm.transform);
        pm.infill = self.infill;
        pm
    }

    /// Hash of everything that changes the **pre-flight** geometry (placement, elevation, hollow,
    /// drains, and the support structure — supports ground islands), so stale trap/island markers
    /// can be dropped when the model moves, is re-hollowed/re-drained, or is (re)supported.
    fn preflight_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for v in self.rot.iter().chain(&self.scale_pct).chain(&self.pos) {
            v.to_bits().hash(&mut h);
        }
        self.support_lift_mm.to_bits().hash(&mut h);
        self.hollow_shell.is_some().hash(&mut h);
        if let Some((s, w)) = self.hollow_key {
            for v in s.iter().chain(std::iter::once(&w)) {
                v.to_bits().hash(&mut h);
            }
        }
        // Infill is sliced material, so it changes what the pre-flight sees — a lattice can seal a
        // cavity that drained without it.
        if let Some(f) = self.infill {
            f.cell_mm.to_bits().hash(&mut h);
            f.strut_mm.to_bits().hash(&mut h);
        }
        self.drain_holes.len().hash(&mut h);
        for d in &self.drain_holes {
            for v in [
                d.point.x,
                d.point.y,
                d.point.z,
                d.dir.x,
                d.dir.y,
                d.dir.z,
                d.radius_mm,
                d.length_mm,
            ] {
                v.to_bits().hash(&mut h);
            }
        }
        // Supports change island grounding: a re-generate that anchors an island removes it, so the
        // structure's presence + size feed the key (the world tips are re-resolved on each regen).
        match self.supports.as_ref() {
            None => 0usize.hash(&mut h),
            Some(sup) => {
                (sup.tips.len() + 1).hash(&mut h);
                sup.pillars.len().hash(&mut h);
                sup.bridges.len().hash(&mut h);
                sup.unsupported.len().hash(&mut h);
            }
        }
        h.finish()
    }

    /// Drain holes as world-space capsules at placement transform `t` (empty when there are none).
    /// Shared by the slicer (`positioned_for_slice`) and support generation (so tips avoid holes).
    fn world_drain_holes(&self, t: Mat4) -> Vec<DrainHole> {
        self.drain_holes
            .iter()
            .map(|h| {
                let surf = t.transform_point3(h.point);
                let dir = t.transform_vector3(h.dir).normalize_or_zero();
                DrainHole {
                    a: surf - dir * 0.5, // start just outside the surface so the rim opens
                    b: surf + dir * h.length_mm,
                    radius_mm: h.radius_mm,
                }
            })
            .collect()
    }

    /// Key identifying the current placement; supports generated for a different key are stale.
    fn xform_key(&self) -> XformKey {
        (self.rot, self.scale_pct, self.pos)
    }

    /// Manual support edits transformed into the world (positioned) frame at transform `t` —
    /// what `SupportSession::build` consumes. Stored local so they follow the object.
    fn world_support_edits(&self, t: Mat4) -> SupportEdits {
        SupportEdits {
            added: self
                .support_edits
                .added
                .iter()
                .map(|m| ManualSupport {
                    pos: t.transform_point3(m.pos),
                    strength: m.strength,
                    depth_mm: m.depth_mm,
                })
                .collect(),
            removed: self
                .support_edits
                .removed
                .iter()
                .map(|p| t.transform_point3(*p))
                .collect(),
            overrides: self
                .support_edits
                .overrides
                .iter()
                .map(|(p, s)| (t.transform_point3(*p), *s))
                .collect(),
            depth_overrides: self
                .support_edits
                .depth_overrides
                .iter()
                .map(|(p, d)| (t.transform_point3(*p), *d))
                .collect(),
            manual_only: self.support_edits.manual_only,
        }
    }
}

/// Display name + **persistence identity**. Used for the window title, the `run_native` app name, and
/// (via [`storage_path`]) the on-disk state folder — keep those three on this one constant so they can
/// never drift apart. Changing it orphans every user's saved profiles/library/settings.
const APP_NAME: &str = "OniSlicer";

/// Wayland `app_id` / X11 `WM_CLASS` for the window. **Must** match `StartupWMClass` (and the file
/// name) of `packaging/onislicer.desktop` — that pairing is how a desktop matches the running
/// window to its launcher for the **title-bar icon**, the displayed name, task grouping and per-app
/// window rules. Without it the compositor shows a generic identity, which is what makes an otherwise
/// perfectly native title bar look foreign next to other apps.
///
/// Deliberately **not** the same string as [`APP_NAME`] (desktop-entry ids are conventionally
/// lowercase) — which is exactly why [`storage_path`] exists; see there.
const APP_ID: &str = "onislicer";

/// Where app state (settings, recents, user profiles, the owned-profiles library) lives.
///
/// **The gotcha this exists for:** eframe derives the persistence folder from the viewport's `app_id`,
/// *falling back* to the `run_native` app name — so adding an `app_id` for the window can silently
/// relocate storage and orphan everything the user saved. How bad depends on the OS, because
/// `eframe::storage_dir` normalizes differently per platform:
/// - **Linux:** lowercases (`…/.local/share/<id-lowercased>`) → `OniSlicer` and `onislicer`
///   land in the *same* folder, so the id change is harmless here.
/// - **macOS:** preserves case (`~/Library/Application Support/<id>`) → the two **differ**, which
///   would strand the old state. This is the case the pin actually protects.
/// - **Windows:** preserves case (`%APPDATA%\<id>\data`), but the filesystem is case-insensitive, so
///   in practice it resolves to the same place.
///
/// Pinning decouples the two regardless: the window gets its lowercase desktop identity, storage stays
/// keyed on [`APP_NAME`] on every platform.
///
/// Note the field wants a **RON file path**, not a folder, despite its docs saying "folder" — it feeds
/// `FileStorage::from_ron_filepath`.
fn storage_path() -> Option<std::path::PathBuf> {
    eframe::storage_dir(APP_NAME).map(|dir| dir.join("app.ron"))
}

/// The window/taskbar icon. On **X11 and Windows** this is the real icon (`_NET_WM_ICON`); on
/// **Wayland** there is no icon protocol in winit 0.30, so the icon comes from the installed
/// `.desktop` entry matched via [`APP_ID`] — hence both mechanisms, not one.
fn app_icon() -> Option<egui::IconData> {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png").as_slice()).ok()
}

fn main() -> eframe::Result<()> {
    env_logger::init();
    // Native OS decorations are deliberately left ON (eframe's default) — no custom in-app title bar.
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_NAME)
        .with_app_id(APP_ID)
        .with_min_inner_size([900.0, 600.0]);
    if let Some(icon) = app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport,
        persistence_path: storage_path(),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        native_options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

/// Max undo depth. Each entry is a full clone of the scene (meshes included), so this bounds memory;
/// Arc-sharing the immutable meshes is the obvious follow-up if deep histories on huge models bite.
const HISTORY_CAP: usize = 30;

/// A point-in-time copy of the editable scene for undo/redo. Selection is restored but is *not* part of
/// the change-signature, so merely selecting a different object never creates a history entry.
#[derive(Default, Clone)]
struct SceneSnapshot {
    objects: Vec<SceneObject>,
    selected: Option<usize>,
}

struct App {
    reg: ProfileRegistry,
    // Selected printer (hardware) and resin (all print settings); ids are kept sorted + in sync with
    // `reg` via `refresh_profile_lists`. The active slice = selected printer + selected resin's `base`.
    printer_ids: Vec<String>,
    printer_idx: usize,
    resin_ids: Vec<String>,
    resin_idx: usize,
    /// Cached active layer height (µm), synced from the selected resin in `rebuild`; the 3D clip/cap
    /// render math reads it directly.
    layer_height_um: u32,
    /// Leading segment of the default output filename — the one part a human picks.
    /// Everything after it (printer, resin, layer height, time) is derived, so this
    /// is the only thing to type when a plate deserves a real name
    /// (`alien-skull-plate-1`). Defaults to `plate-1`; the number becomes
    /// meaningful when multiple plates per project land.
    slice_name_prefix: String,
    format: FormatId,
    // The user's curated library: which catalog printers/resins they own. The dropdowns show only these
    // (the registry stays the full catalog you add from). Persisted under the `"library"` storage key.
    library: Library,
    show_manage: bool,
    manage_tab: ManageTab,
    // Inline profile editing (in the Manage overlay's detail pane). The snapshot backs "Revert".
    printer_snapshot: Option<PrinterProfile>,
    resin_snapshot: Option<ResinProfile>,
    objects: Vec<SceneObject>,
    selected: Option<usize>,
    status: String,
    /// Active workflow tab in the left tools panel.
    tab: Tab,
    /// Whether the central workspace shows the 3D view or the 2D mask of the active layer.
    view_mode: ViewMode,

    /// A clone of the egui context, so background jobs can request repaints.
    egui_ctx: egui::Context,
    /// The in-flight background slice job, if any (keeps the UI responsive while slicing).
    slice_job: Option<SliceJob>,

    // Layer preview (the 2D mask of the active/cut layer = `clip_hi`).
    slicer: Option<MultiSlicer>,
    preview_params: Option<SliceParams>,
    layer_count: u32,
    texture: Option<egui::TextureHandle>,
    preview_dirty: bool,
    needs_rebuild: bool,

    // 3D-view layer-range clip: only layers in `[clip_lo, clip_hi]` are drawn (a render-only cut,
    // no re-slice), so you can strip the model from the top down / bottom up to look inside.
    clip_lo: u32,
    clip_hi: u32,
    /// Layer index currently uploaded as the 3D solid cross-section cap (so we re-slice it only when
    /// the cut moves). `None` = no cap / needs refresh.
    cap_idx: Option<u32>,
    /// While a realtime-preview slice runs, the user's `(clip_lo, clip_hi)` saved here and restored on
    /// completion (the climb temporarily drives `clip_hi`). `None` = no climb in progress.
    clip_saved: Option<(u32, u32)>,
    /// True when some object exceeds the printer's build height (Z); drives the red box + warning.
    over_height: bool,
    /// Cured-resin volume of the whole plate (mm³), recomputed by `rebuild` whenever geometry
    /// changes. The Export tab shows the estimate every frame; deriving it there meant re-walking
    /// every triangle of every mesh, shell and support solid on each repaint.
    plate_volume_mm3: f32,

    // Print simulator (Tools ▸ Simulator): an upside-down, plate-lifting layer-by-layer playback that
    // reuses the layer clip + cap. `sim_active` swaps the scene dressing and applies the flip transform.
    sim_active: bool,
    sim_playing: bool,
    /// Simulated print-seconds elapsed (paced against the per-layer time estimate).
    sim_elapsed_s: f32,
    /// Cumulative print-time at the end of each layer (`sim_layer_cum[i]` = time after layer `i` is
    /// done); `last()` = total estimated print time. Empty when no print is loaded.
    sim_layer_cum: Vec<f32>,
    /// Wall-clock seconds to play the whole print (the speed control).
    sim_play_dur_s: f32,
    /// Last frame's egui time, for the play-loop dt. `None` between sessions.
    sim_last_t: Option<f64>,
    /// The plate's display-Z (mm) in the simulator — drives the model-matrix lift. Continuous (decoupled
    /// from the integer layer index) so it can animate the peel cycle; equals `clip_hi·h` when peel is off.
    sim_plate_z: f32,
    /// Saved `(view_mode, clip_lo, clip_hi)` to restore when the simulator closes.
    sim_saved: Option<(ViewMode, u32, u32)>,

    // 3D viewport.
    viewport: Option<Viewport>,
    cam: Camera,
    scene_upload: Option<Scene>,
    object_aabbs: Vec<Aabb>,
    drag_mode: DragMode,
    /// Set when a transform change comes from a pointer drag (gizmo or a numeric field being
    /// dragged), so the change is shown through the moving layer instead of a rebuild per frame.
    live_xform: bool,
    /// A live transform changed this frame; `drag_delta` needs refreshing.
    live_dirty: bool,
    drag_layer: Option<DragLayer>,
    /// Transform applied to the moving layer: identity outside a drag.
    drag_delta: Mat4,
    panning: bool,
    gizmo_mode: GizmoMode,
    settings: Settings,
    show_settings: bool,

    /// When a tilt/scale invalidated supports, the egui-time deadline to auto-regenerate (debounced so
    /// it fires once after the transform settles, never mid-drag).
    support_regen_at: Option<f64>,
    /// Wall thickness (mm) used by the Hollow action.
    hollow_wall_mm: f32,
    /// Background hollowing: the in-flight job and the queue of pending requests (so the UI stays
    /// responsive, and load-time multi-object re-hollows don't freeze).
    hollow_active: Option<HollowActive>,
    hollow_queue: VecDeque<HollowReq>,
    /// In-flight + queued background support generations (the re-voxelizing slow path; edit-tool
    /// clicks with a warm session stay synchronous). Same shape as the hollow pair above.
    support_gen_active: Option<SupportGenActive>,
    support_gen_queue: VecDeque<SupportGenReq>,
    /// In-flight whole-plate resin-trap check (a background thread voxelizes + flood-fills each
    /// object). One at a time; the receiver yields `(object id, traps)` per object. `Some` = running
    /// (the "Check" button is disabled and shows a spinner).
    preflight_job: Option<mpsc::Receiver<PreflightResult>>,
    /// The last export's **print-resolution** island scan (`oni_slice::island_scan`). Distinct
    /// from `SceneObject.islands`, the ≥0.3 mm voxel proxy: this is measured on the exact layers
    /// written to the file, so it's the authoritative set — and it keeps the speck count, which is
    /// what lets our total be reconciled against tools that list every one. Advisory and not
    /// persisted; cleared as soon as the scene changes, since a moved model invalidates it.
    last_scan: Option<IslandScan>,
    /// The `scene_signature` the scan above was measured at; any change makes it stale.
    last_scan_sig: u64,
    /// Set when the user pressed Slice and we're waiting on a pre-flight check before deciding
    /// whether to gate (see `request_slice`).
    pending_slice: bool,
    /// The pre-flight acknowledgment modal: shown with `preflight_issues` when Slice found problems;
    /// the user can Slice anyway or cancel.
    show_preflight_gate: bool,
    preflight_issues: Vec<String>,
    /// Browsed attention point: a flat index into `attention_points()` (islands + unplaceable
    /// supports). Drives the highlighted marker + camera focus; cleared/clamped when the set changes.
    selected_attention: Option<usize>,
    /// Which pre-flight topic the user is currently working through, if any. `None` is the overview
    /// (every topic listed, everything drawn); `Some` narrows the panel *and the viewport* to one
    /// class of problem, so fixing islands isn't done while sifting through overhang markers.
    preflight_topic: Option<PreflightTopic>,
    /// In-progress object rename: `(object index, edit buffer)`. `Some` swaps that row's label for a
    /// text field; committed on Enter/click-away, dropped on Esc. `rename_focus` grabs the caret once.
    rename: Option<(usize, String)>,
    rename_focus: bool,
    /// Active Prepare-stage tool (Hollow = neutral; Drain/Supports-Edit capture viewport clicks).
    /// Mutate via `set_prepare_tool` so marker/selection invariants hold.
    prepare_tool: PrepareTool,
    /// Sub-mode of the Supports tool. Mutate via `set_supports_mode`.
    supports_mode: SupportsMode,
    /// Diameter (mm) of newly placed drain holes.
    drain_diameter_mm: f32,
    /// The support currently selected in the edit tool (on the selected object).
    selected_support: Option<SupportSel>,
    /// The support column under the cursor in the edit tool (tip index on the selected object) —
    /// transient hover state, recomputed per frame, highlights the whole column blue.
    hovered_support: Option<usize>,
    /// World-space triangles of the selected object's positioned mesh, cached while the edit tool
    /// is active (refreshed by `rebuild`) so per-frame hover occlusion and click picking don't
    /// re-transform the whole mesh on every mouse move.
    edit_pick_tris: Vec<[Vec3; 3]>,
    /// Strength class newly placed manual supports get; `None` = the panel's global preset.
    place_strength: Option<SupportStrength>,

    // Project session / recents.
    recent: Vec<RecentProject>,
    /// Path of the project currently open on disk (set by Open/Recent/Resume and by Save As). `Ctrl+S`
    /// / "Save" overwrites this in place; `None` (never-saved scratch session) falls back to Save As.
    project_path: Option<PathBuf>,
    /// Set at startup to the project the resume banner offers; cleared once opened or dismissed.
    resume_offer: Option<PathBuf>,

    // Undo/redo: full-scene snapshots. `history_baseline`(+`_sig`) is the last committed state; a
    // settled change different from it commits the baseline to `undo` and clears `redo`.
    undo: Vec<SceneSnapshot>,
    redo: Vec<SceneSnapshot>,
    history_baseline: SceneSnapshot,
    history_baseline_sig: u64,
    /// After a project open, the baseline is reseeded once the async re-hollows finish, so their arrival
    /// isn't mistaken for an undoable edit.
    history_seed_pending: bool,
    /// `scene_signature` when the scene last matched what's on disk (saved, opened, or a fresh
    /// project). A different signature = unsaved changes, which New project asks about first.
    saved_sig: u64,
    /// An action that replaces the scene, waiting on the "unsaved changes" dialog.
    pending_scene_action: Option<SceneAction>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_style(&cc.egui_ctx);
        let mut reg = ProfileRegistry::with_bundled();
        // User-edited profiles persist as a profile delta and override the bundled set.
        if let Some(uf) = cc
            .storage
            .and_then(|s| eframe::get_value::<ProfileFile>(s, "user_profiles"))
        {
            for rejected in reg.merge_file(uf, ProfileSource::User) {
                log::warn!("skipping a stored user profile: {rejected}");
            }
        }
        let mut printer_ids: Vec<String> = reg.printers().map(|p| p.meta.id.0.clone()).collect();
        printer_ids.sort();
        let mut resin_ids: Vec<String> = reg.resins().map(|r| r.meta.id.0.clone()).collect();
        resin_ids.sort();

        let s = default_settings();
        let viewport = cc.wgpu_render_state.as_ref().map(Viewport::new);
        let settings = cc
            .storage
            .and_then(|s| eframe::get_value::<Settings>(s, "settings"))
            .unwrap_or_default();
        let recent: Vec<RecentProject> = cc
            .storage
            .and_then(|s| eframe::get_value::<Vec<RecentProject>>(s, "recent"))
            .unwrap_or_default();
        // Offer to resume the most recent project that still exists on disk.
        let resume_offer = settings
            .offer_resume
            .then(|| {
                recent
                    .iter()
                    .find(|r| Path::new(&r.path).is_file())
                    .map(|r| PathBuf::from(&r.path))
            })
            .flatten();
        // The owned-profiles library. Absent key = first run with this feature → start empty and open the
        // Manage window so the user can add the printers/resins they own.
        let stored_library = cc
            .storage
            .and_then(|s| eframe::get_value::<Library>(s, "library"));
        let first_run = stored_library.is_none();
        let library = stored_library.unwrap_or_default();
        let mut app = Self {
            reg,
            printer_ids,
            printer_idx: 0,
            resin_ids,
            resin_idx: 0,
            layer_height_um: s.layer_height_um,
            slice_name_prefix: DEFAULT_SLICE_PREFIX.to_string(),
            format: FormatId::Goo,
            library,
            show_manage: first_run,
            manage_tab: ManageTab::Printers,
            printer_snapshot: None,
            resin_snapshot: None,
            objects: Vec::new(),
            selected: None,
            status: "Add a model to begin.".to_string(),
            tab: Tab::Layout,
            view_mode: ViewMode::Solid3D,
            egui_ctx: cc.egui_ctx.clone(),
            slice_job: None,
            slicer: None,
            preview_params: None,
            layer_count: 0,
            texture: None,
            preview_dirty: false,
            needs_rebuild: false,
            clip_lo: 0,
            clip_hi: 0,
            cap_idx: None,
            clip_saved: None,
            over_height: false,
            plate_volume_mm3: 0.0,
            sim_active: false,
            sim_playing: false,
            sim_elapsed_s: 0.0,
            sim_layer_cum: Vec::new(),
            sim_play_dur_s: 15.0,
            sim_last_t: None,
            sim_plate_z: 0.0,
            sim_saved: None,
            viewport,
            cam: Camera::default(),
            scene_upload: None,
            object_aabbs: Vec::new(),
            drag_mode: DragMode::None,
            live_xform: false,
            live_dirty: false,
            drag_layer: None,
            drag_delta: Mat4::IDENTITY,
            panning: false,
            gizmo_mode: GizmoMode::Translate,
            settings,
            show_settings: false,
            support_regen_at: None,
            hollow_wall_mm: 1.9,
            hollow_active: None,
            hollow_queue: VecDeque::new(),
            support_gen_active: None,
            support_gen_queue: VecDeque::new(),
            preflight_job: None,
            last_scan: None,
            last_scan_sig: 0,
            pending_slice: false,
            show_preflight_gate: false,
            preflight_issues: Vec::new(),
            selected_attention: None,
            preflight_topic: None,
            rename: None,
            rename_focus: false,
            prepare_tool: PrepareTool::default(),
            supports_mode: SupportsMode::default(),
            drain_diameter_mm: 3.0,
            selected_support: None,
            hovered_support: None,
            edit_pick_tris: Vec::new(),
            place_strength: None,
            recent,
            project_path: None,
            resume_offer,
            undo: Vec::new(),
            redo: Vec::new(),
            history_baseline: SceneSnapshot::default(),
            history_baseline_sig: 0,
            history_seed_pending: false,
            saved_sig: 0,
            pending_scene_action: None,
        };
        // Narrow the full catalog lists (built above) down to the owned library.
        app.refresh_profile_lists(None, None);
        app.rebuild();
        app.frame_camera();
        // Seed the history baseline with the initial (empty) scene so the first edit is undoable.
        app.history_baseline = app.scene_snapshot();
        app.history_baseline_sig = app.scene_signature();
        app.saved_sig = app.history_baseline_sig;
        app
    }

    fn current_printer(&self) -> Option<PrinterProfile> {
        self.printer_ids
            .get(self.printer_idx)
            .and_then(|id| self.reg.printer(id))
            .cloned()
    }

    fn current_resin(&self) -> Option<ResinProfile> {
        self.resin_ids
            .get(self.resin_idx)
            .and_then(|id| self.reg.resin(id))
            .cloned()
    }

    // ---- Owned-profiles library (ids only; the registry is the full catalog) ------------------
    fn lib_has_printer(&self, id: &str) -> bool {
        self.library.printers.iter().any(|p| p == id)
    }
    fn lib_has_resin(&self, id: &str) -> bool {
        self.library.resins.iter().any(|r| r == id)
    }
    fn lib_add_printer(&mut self, id: &str) {
        if !self.lib_has_printer(id) {
            self.library.printers.push(id.to_string());
        }
    }
    fn lib_add_resin(&mut self, id: &str) {
        if !self.lib_has_resin(id) {
            self.library.resins.push(id.to_string());
        }
    }
    fn lib_remove_printer(&mut self, id: &str) {
        self.library.printers.retain(|p| p != id);
    }
    fn lib_remove_resin(&mut self, id: &str) {
        self.library.resins.retain(|r| r != id);
    }
    /// Swap `old` for `new` in place (fork-on-edit: the owned built-in becomes the owned custom). If
    /// `old` isn't owned, just add `new`; if `new` is already owned, drop `old`.
    fn lib_replace_printer(&mut self, old: &str, new: &str) {
        match self.library.printers.iter().position(|p| p == old) {
            Some(pos) if !self.lib_has_printer(new) => self.library.printers[pos] = new.to_string(),
            Some(pos) => {
                self.library.printers.remove(pos);
            }
            None => self.lib_add_printer(new),
        }
    }
    fn lib_replace_resin(&mut self, old: &str, new: &str) {
        match self.library.resins.iter().position(|r| r == old) {
            Some(pos) if !self.lib_has_resin(new) => self.library.resins[pos] = new.to_string(),
            Some(pos) => {
                self.library.resins.remove(pos);
            }
            None => self.lib_add_resin(new),
        }
    }

    /// The active print settings = the selected resin's `base` (printer supplies hardware separately).
    fn settings_from_ui(&self) -> PrintSettings {
        self.current_resin()
            .map(|r| r.base)
            .unwrap_or_else(default_settings)
    }

    /// After a printer change, if the selected resin isn't tuned for (or generic to) the new printer,
    /// move the selection to the first resin that is. Generics always qualify, so a match always exists.
    fn ensure_valid_resin(&mut self) {
        let Some(pid) = self.printer_ids.get(self.printer_idx).cloned() else {
            return;
        };
        let ok = self
            .resin_ids
            .get(self.resin_idx)
            .and_then(|id| self.reg.resin(id))
            .is_some_and(|r| self.reg.resin_targets_printer(r, &pid));
        if ok {
            return;
        }
        if let Some(pos) = self.resin_ids.iter().position(|id| {
            self.reg
                .resin(id)
                .is_some_and(|r| self.reg.resin_targets_printer(r, &pid))
        }) {
            self.resin_idx = pos;
            self.needs_rebuild = true;
        }
    }

    // ---- Undo / redo -------------------------------------------------------------------------

    fn scene_snapshot(&self) -> SceneSnapshot {
        SceneSnapshot {
            objects: self.objects.clone(),
            selected: self.selected,
        }
    }

    /// A cheap fingerprint of the *editable* scene (everything undo restores, minus selection). It's
    /// recomputed every frame to detect edits without hooking every mutation site; it intentionally
    /// omits raw mesh/geometry bytes and folds in only cheap proxies (triangle count + health) that move
    /// whenever the geometry meaningfully changes (add/remove/transform/support/hollow/drain/repair).
    fn scene_signature(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.objects.len().hash(&mut h);
        for o in &self.objects {
            o.id.hash(&mut h);
            for v in o.rot.iter().chain(&o.scale_pct).chain(&o.pos) {
                v.to_bits().hash(&mut h);
            }
            // The aspect-ratio link changes no geometry, but undo should still restore the editing
            // mode the user was in when they made the change.
            o.scale_locked.hash(&mut h);
            o.support_lift_mm.to_bits().hash(&mut h);
            o.supports.is_some().hash(&mut h);
            // Braces change the structure without changing `supports.is_some()` (e.g. a regenerate
            // after toggling Bracing), so they get their own signature component.
            if let Some(sup) = o.supports.as_ref() {
                sup.bridges.len().hash(&mut h);
                for b in &sup.bridges {
                    for v in [b.a.x, b.a.y, b.a.z, b.b.x, b.b.y, b.b.z, b.radius_mm] {
                        v.to_bits().hash(&mut h);
                    }
                }
            }
            o.hollow_shell.is_some().hash(&mut h);
            if let Some((s, w)) = o.hollow_key {
                for v in s.iter().chain(std::iter::once(&w)) {
                    v.to_bits().hash(&mut h);
                }
            }
            o.mesh.triangle_count().hash(&mut h);
            // Health proxies geometry changes from a repair (holes filled, faces dropped, etc.).
            // `inconsistent_winding` is included because a winding-only repair flips faces without
            // changing the triangle count — no other proxy would move.
            o.health.boundary_edges.hash(&mut h);
            o.health.non_manifold_edges.hash(&mut h);
            o.health.degenerate_tris.hash(&mut h);
            o.health.inconsistent_winding.hash(&mut h);
            o.drain_holes.len().hash(&mut h);
            for d in &o.drain_holes {
                for v in [
                    d.point.x,
                    d.point.y,
                    d.point.z,
                    d.dir.x,
                    d.dir.y,
                    d.dir.z,
                    d.radius_mm,
                    d.length_mm,
                ] {
                    v.to_bits().hash(&mut h);
                }
            }
            // Manual support edits: additions/removals/overrides are scene edits (a strength
            // override changes radii, not counts, so positions + classes must feed the hash).
            let e = &o.support_edits;
            e.manual_only.hash(&mut h);
            e.added.len().hash(&mut h);
            for m in &e.added {
                for v in [m.pos.x, m.pos.y, m.pos.z] {
                    v.to_bits().hash(&mut h);
                }
                m.strength.map(|s| s as u8).unwrap_or(u8::MAX).hash(&mut h);
                m.depth_mm.is_some().hash(&mut h);
                m.depth_mm.unwrap_or(0.0).to_bits().hash(&mut h);
            }
            e.removed.len().hash(&mut h);
            for p in &e.removed {
                for v in [p.x, p.y, p.z] {
                    v.to_bits().hash(&mut h);
                }
            }
            e.overrides.len().hash(&mut h);
            for (p, s) in &e.overrides {
                for v in [p.x, p.y, p.z] {
                    v.to_bits().hash(&mut h);
                }
                (*s as u8).hash(&mut h);
            }
            e.depth_overrides.len().hash(&mut h);
            for (p, d) in &e.depth_overrides {
                for v in [p.x, p.y, p.z, *d] {
                    v.to_bits().hash(&mut h);
                }
            }
        }
        h.finish()
    }

    /// The scene is at rest: no active gizmo/pointer drag, no focused text field, and no pending
    /// debounced/async edit (support regen or background hollow). History only commits at rest, so a
    /// whole drag or a tilt-then-regen collapses into one undo step.
    fn scene_settled(&self, ctx: &egui::Context) -> bool {
        ctx.dragged_id().is_none()
            && !ctx.egui_wants_keyboard_input()
            && matches!(self.drag_mode, DragMode::None)
            && self.support_regen_at.is_none()
            && self.support_gen_active.is_none()
            && self.support_gen_queue.is_empty()
            && self.hollow_active.is_none()
            && self.hollow_queue.is_empty()
    }

    /// Commit a history entry when the scene differs from the baseline and has settled.
    fn maybe_commit_history(&mut self, ctx: &egui::Context) {
        let sig = self.scene_signature();
        // After a project open, wait for the async re-hollows to land, then reseed the baseline to the
        // fully-restored scene (so the load itself is never an undo step).
        if self.history_seed_pending {
            if self.scene_settled(ctx) {
                self.history_baseline = self.scene_snapshot();
                self.history_baseline_sig = sig;
                self.history_seed_pending = false;
                // The fully restored scene is what's on disk, re-hollows included.
                self.saved_sig = sig;
            } else {
                ctx.request_repaint_after(POLL_INTERVAL);
            }
            return;
        }
        if sig == self.history_baseline_sig {
            return;
        }
        if !self.scene_settled(ctx) {
            ctx.request_repaint_after(POLL_INTERVAL); // keep checking until it settles
            return;
        }
        let snap = self.scene_snapshot();
        let prev = std::mem::replace(&mut self.history_baseline, snap);
        self.undo.push(prev);
        if self.undo.len() > HISTORY_CAP {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.history_baseline_sig = sig;
    }

    fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo.pop() {
            let cur = self.scene_snapshot();
            self.redo.push(cur);
            self.restore_snapshot(prev);
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            let cur = self.scene_snapshot();
            self.undo.push(cur);
            self.restore_snapshot(next);
        }
    }

    fn restore_snapshot(&mut self, snap: SceneSnapshot) {
        self.objects = snap.objects.clone();
        self.selected = snap.selected;
        // The restored scene's support structure may differ — a marker selection into the old
        // structure's indices must not survive.
        self.selected_support = None;
        self.history_baseline_sig = self.scene_signature();
        self.history_baseline = snap;
        self.needs_rebuild = true;
    }

    /// Clear history and reseed the baseline to the current scene (e.g. after opening a project — you
    /// can't undo across a load).
    fn reset_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.history_baseline = self.scene_snapshot();
        self.history_baseline_sig = self.scene_signature();
    }

    /// Re-derive the sorted printer/resin id lists from `reg` after add/edit/delete, keeping the
    /// current selection pinned to its id (or `prefer`, e.g. a freshly forked profile).
    fn refresh_profile_lists(&mut self, prefer_printer: Option<&str>, prefer_resin: Option<&str>) {
        // Only the user's owned profiles (the library) populate the dropdowns; the registry stays the
        // full catalog you add from in the Manage window. (Built into a local first so the immutable
        // catalog/library borrows don't clash with assigning the id-list field.)
        let sel_printer = prefer_printer
            .map(str::to_string)
            .or_else(|| self.printer_ids.get(self.printer_idx).cloned());
        let mut printer_ids: Vec<String> = self
            .reg
            .printers()
            .map(|p| p.meta.id.0.clone())
            .filter(|id| self.library.printers.contains(id))
            .collect();
        printer_ids.sort();
        self.printer_ids = printer_ids;
        self.printer_idx = sel_printer
            .and_then(|id| self.printer_ids.iter().position(|p| *p == id))
            .unwrap_or(0)
            .min(self.printer_ids.len().saturating_sub(1));

        let sel_resin = prefer_resin
            .map(str::to_string)
            .or_else(|| self.resin_ids.get(self.resin_idx).cloned());
        let mut resin_ids: Vec<String> = self
            .reg
            .resins()
            .map(|r| r.meta.id.0.clone())
            .filter(|id| self.library.resins.contains(id))
            .collect();
        resin_ids.sort();
        self.resin_ids = resin_ids;
        self.resin_idx = sel_resin
            .and_then(|id| self.resin_ids.iter().position(|r| *r == id))
            .unwrap_or(0)
            .min(self.resin_ids.len().saturating_sub(1));
    }

    fn frame_camera(&mut self) {
        if let Some(p) = self.current_printer() {
            let b = p.build_size();
            let zext = self
                .slicer
                .as_ref()
                .map(|s| s.z_extent_mm())
                .unwrap_or((0.0, b.2 * 0.4));
            self.cam.frame(b, zext);
        }
    }

    /// Frame the full build volume (centered on its Z midpoint, sized to the whole envelope). Used
    /// when the printer changes so the new Z height is fully visible.
    fn frame_build_volume(&mut self) {
        if let Some(p) = self.current_printer() {
            let b = p.build_size();
            self.cam.frame(b, (0.0, b.2));
        }
    }

    /// One positioned model per object (sliced together as a union by MultiSlicer).
    fn positioned_models(&self) -> Vec<PositionedModel> {
        self.objects.iter().map(|o| o.positioned()).collect()
    }

    /// Analyze the object and auto-generate supports for its current placement, using the
    /// object's own support settings (the **Generate** button).
    fn generate_supports(&mut self, idx: usize) {
        let Some(obj) = self.objects.get(idx) else {
            return;
        };
        self.run_support_gen(idx, obj.support_cfg);
    }

    /// The object's cached detection session, if it matches this placement + config (either one
    /// differing means the grid / detected points are stale). One predicate shared by the fast
    /// path and the queue pump so they can never disagree.
    fn cached_support_session(
        &self,
        idx: usize,
        key: XformKey,
        cfg: &SupportConfig,
    ) -> Option<Arc<SupportSession>> {
        self.objects[idx]
            .support_session
            .as_ref()
            .filter(|s| self.objects[idx].support_session_key == Some(key) && s.cfg() == cfg)
            .cloned()
    }

    /// Generate supports for `idx` with an explicit config. With a warm cached session (edit-tool
    /// clicks — re-routing is milliseconds) the result is built + applied synchronously and `true`
    /// is returned; otherwise the expensive re-voxelization is queued to a background thread
    /// (`false`) and lands via `poll_support_gen`, keeping the UI responsive.
    fn run_support_gen(&mut self, idx: usize, cfg: SupportConfig) -> bool {
        let Some(obj) = self.objects.get(idx) else {
            return true;
        };
        if obj.mesh.is_empty() {
            self.status = "Object has no geometry to support.".to_string();
            return true;
        }
        // Elevate the model first, so supports are generated in the lifted frame (the pillars route
        // down to the plate and a raft has room underneath). If the lift *changes* while old
        // supports exist, they'd draw/slice at the wrong height for the whole background run —
        // drop them now (the tilt-invalidation treatment); an unchanged lift keeps them visible
        // until the replacement lands.
        let lift = cfg.lift_mm.max(0.0);
        if self.objects[idx].supports.is_some()
            && (self.objects[idx].support_lift_mm - lift).abs() > 1e-6
        {
            let o = &mut self.objects[idx];
            o.supports = None;
            o.support_xform = None;
            o.support_xform_mat = None;
            self.needs_rebuild = true;
        }
        self.objects[idx].support_lift_mm = lift;
        let key = self.objects[idx].xform_key();
        let Some(session) = self.cached_support_session(idx, key, &cfg) else {
            self.enqueue_support_gen(idx, cfg);
            return false;
        };
        let mut pm = self.objects[idx].positioned();
        // Feed drain holes to the generator so support tips are kept off the hole mouths.
        pm.drain_holes = self.objects[idx].world_drain_holes(pm.transform);
        // Manual edits are stored local; the session works in the positioned (world) frame.
        let edits = self.objects[idx].world_support_edits(pm.transform);
        let s = session.build(&edits, &pm.drain_holes);
        self.store_support_result(idx, key, pm.transform, cfg, session, s);
        true
    }

    /// Land a finished generation on its object (shared by the synchronous fast path and
    /// `apply_support_gen`): store the structure plus the placement / config / session it was
    /// built with, and report the outcome on the status line.
    fn store_support_result(
        &mut self,
        idx: usize,
        key: XformKey,
        xform_mat: Mat4,
        cfg: SupportConfig,
        session: Arc<SupportSession>,
        s: SupportStructure,
    ) {
        let n = s.tips.len();
        let braces = s.bridges.len();
        let unsupported = s.unsupported.len();
        self.objects[idx].supports = Some(Arc::new(s));
        self.objects[idx].support_xform = Some(key);
        self.objects[idx].support_xform_mat = Some(xform_mat);
        self.objects[idx].support_cfg_used = Some(cfg);
        self.objects[idx].support_regen = false;
        self.objects[idx].support_session = Some(session);
        self.objects[idx].support_session_key = Some(key);
        self.needs_rebuild = true;
        let braced = if braces > 0 {
            format!(" · {braces} brace{}", if braces == 1 { "" } else { "s" })
        } else {
            String::new()
        };
        self.status = if unsupported > 0 {
            format!(
                "Generated {n} supports{braced} · {} {unsupported} point(s) couldn't be placed automatically (amber balls) — browse them under Supports ▸ Edit and Add support here, or reorient.",
                icons::WARN
            )
        } else {
            format!("Generated {n} supports{braced}.")
        };
    }

    /// Queue a background generation for object `idx` — the slow path that must re-voxelize.
    /// A newer request supersedes the object's queued one (latest config wins; the pump reads the
    /// live placement + edits anyway).
    fn enqueue_support_gen(&mut self, idx: usize, cfg: SupportConfig) {
        let Some(obj) = self.objects.get(idx) else {
            return;
        };
        let req = SupportGenReq { id: obj.id, cfg };
        self.support_gen_queue.retain(|r| r.id != req.id);
        self.support_gen_queue.push_back(req);
        self.status = "Generating supports…".to_string();
        self.pump_support_gen_queue();
    }

    /// Start the next queued support generation if none is running. Inputs (positioned mesh,
    /// edits, drain holes) are captured here — start time — so a request that waited in the queue
    /// generates for the freshest state.
    fn pump_support_gen_queue(&mut self) {
        if self.support_gen_active.is_some() {
            return;
        }
        while let Some(req) = self.support_gen_queue.pop_front() {
            let Some(idx) = self.objects.iter().position(|o| o.id == req.id) else {
                continue; // object gone — skip
            };
            let mut pm = self.objects[idx].positioned();
            pm.drain_holes = self.objects[idx].world_drain_holes(pm.transform);
            let edits = self.objects[idx].world_support_edits(pm.transform);
            let key = self.objects[idx].xform_key();
            let xform_mat = pm.transform;
            // A session cached while this request waited (an earlier job for the same object
            // landed one) skips the re-voxelization — the thread only re-routes.
            let session = self.cached_support_session(idx, key, &req.cfg);
            let cfg = req.cfg;
            let (tx, rx) = mpsc::channel();
            let ctx = self.egui_ctx.clone();
            std::thread::spawn(move || {
                let result = match session {
                    Some(s) => Ok(s),
                    None => SupportSession::new(&pm, &cfg)
                        .map(Arc::new)
                        .map_err(|e| e.to_string()),
                }
                .map(|session| {
                    let structure = session.build(&edits, &pm.drain_holes);
                    (session, structure)
                });
                let _ = tx.send(SupportGenDone {
                    req,
                    key,
                    xform_mat,
                    result,
                });
                ctx.request_repaint();
            });
            self.support_gen_active = Some(SupportGenActive { req, rx });
            return;
        }
    }

    /// Drain a finished background support generation and start the next. Called once per frame
    /// from `update`.
    fn poll_support_gen(&mut self) {
        let result = match &self.support_gen_active {
            Some(a) => a.rx.try_recv(),
            None => return,
        };
        match result {
            Ok(done) => {
                self.support_gen_active = None;
                self.apply_support_gen(done);
                self.pump_support_gen_queue();
            }
            Err(mpsc::TryRecvError::Empty) => {} // still running
            Err(mpsc::TryRecvError::Disconnected) => {
                self.support_gen_active = None;
                self.pump_support_gen_queue();
            }
        }
    }

    /// Kick off the whole-plate **pre-flight** check on a background thread (voxelizing +
    /// flood-filling each object would freeze the UI for a plate of detailed models). One
    /// voxelization of the final printable geometry (`positioned_for_slice` — model + hollow +
    /// drain + supports/raft) finds both **resin traps** and **islands**. Inputs are snapshotted on
    /// the UI thread; results land via `poll_preflight`, keyed to each object's stable id.
    fn run_preflight_check(&mut self) {
        if self.preflight_job.is_some() {
            return; // already running
        }
        if self.objects.is_empty() {
            self.status = "Nothing to check — add a model first.".to_string();
            return;
        }
        // Snapshot (id, geometry key, final-geometry model) per object now; the worker owns them.
        // The key is re-checked on apply so a mid-compute move discards its stale result.
        let jobs: Vec<(u64, u64, PositionedModel)> = self
            .objects
            .iter()
            .map(|o| (o.id, o.preflight_key(), o.positioned_for_slice()))
            .collect();
        let (tx, rx) = mpsc::channel();
        let ctx = self.egui_ctx.clone();
        std::thread::spawn(move || {
            let params = TrapParams::default();
            let out: PreflightResult = jobs
                .into_iter()
                .map(|(id, key, pm)| {
                    let mut r = detect_preflight(std::slice::from_ref(&pm), &params);
                    // Snap each island (a voxel-centroid that sits up to ~1 cell *inside* the shell —
                    // and the cell grows with print size) onto the real model surface, so its marker
                    // stays half-embedded even on large prints. Snapped to the **base model** only
                    // (not supports/raft), matching where "Add support here" attaches. Warnings are
                    // contacts, already on-surface. Done on the worker so the UI never pays for it.
                    let tris = pm.outer_world_triangles();
                    for isl in &mut r.islands {
                        if let Some(q) = closest_point_on_tris(isl.pos, &tris) {
                            isl.pos = q;
                        }
                    }
                    PreflightFindings {
                        id,
                        key,
                        traps: r.traps,
                        cups: r.cups,
                        islands: r.islands,
                    }
                })
                .collect();
            let _ = tx.send(out);
            ctx.request_repaint();
        });
        self.preflight_job = Some(rx);
        self.status = "Running pre-flight checks…".to_string();
    }

    /// Drain a finished pre-flight check: store each object's traps + islands (by stable id) and the
    /// geometry key they were computed for; report totals. If a Slice was waiting on this check
    /// (`pending_slice`), continue into the gate. Called once per frame from `update`.
    fn poll_preflight(&mut self) {
        let result = match &self.preflight_job {
            Some(rx) => rx.try_recv(),
            None => return,
        };
        match result {
            Ok(results) => {
                self.preflight_job = None;
                let (mut traps, mut cups, mut islands, mut stale) =
                    (0usize, 0usize, 0usize, 0usize);
                for f in results {
                    if let Some(o) = self.objects.iter_mut().find(|o| o.id == f.id) {
                        // Discard a result whose object moved/reshaped since the job started — its
                        // world-space regions are for the old placement.
                        if o.preflight_key() != f.key {
                            stale += 1;
                            continue;
                        }
                        traps += f.traps.len();
                        cups += f.cups.len();
                        islands += f.islands.len();
                        o.traps = f.traps;
                        o.cups = f.cups;
                        o.islands = f.islands;
                        o.preflight_key = Some(f.key);
                    }
                }
                self.status = if traps == 0 && cups == 0 && islands == 0 && stale == 0 {
                    "Pre-flight clear — no traps, suction cups or islands.".to_string()
                } else {
                    let mut parts = Vec::new();
                    if traps > 0 {
                        parts.push(format!("{traps} resin trap(s)"));
                    }
                    if cups > 0 {
                        parts.push(format!("{cups} suction cup(s)"));
                    }
                    if islands > 0 {
                        parts.push(format!("{islands} island(s)"));
                    }
                    if stale > 0 {
                        parts.push(format!("{stale} object(s) changed mid-check"));
                    }
                    format!("{} Pre-flight: {}.", icons::WARN, parts.join(" · "))
                };
                self.needs_rebuild = true;
                self.selected_attention = None; // the finding set changed — reset the browser
                                                // A Slice was waiting on this check → now decide whether to gate.
                if self.pending_slice {
                    self.pending_slice = false;
                    self.gate_or_slice();
                }
            }
            Err(mpsc::TryRecvError::Empty) => {} // still running
            Err(mpsc::TryRecvError::Disconnected) => {
                self.preflight_job = None;
                self.pending_slice = false;
            }
        }
    }

    /// True when every object's pre-flight results reflect its current geometry (nothing stale).
    fn preflight_fresh(&self) -> bool {
        !self.objects.is_empty()
            && self
                .objects
                .iter()
                .all(|o| o.preflight_key == Some(o.preflight_key()))
    }

    /// Every "needs a support" spot across all objects, unified + de-duplicated, in precision order:
    /// **print-resolution islands** from the last export first (Critical — measured on the exported
    /// layers), then the **voxel** pre-flight's islands where the print scan didn't already cover
    /// them (Critical), then the generator's **unplaceable** points (Warning — may sag), dropping
    /// any Warning within [`ATTN_DEDUP_MM`] of a Critical (the common case where a failed island
    /// anchor is flagged by both). This is the flat list `selected_attention` indexes and the browser
    /// steps through — and the single count every island readout in the UI derives from, so the
    /// panels, the browser and the Slice gate can't quote different numbers.
    fn attention_points(&self) -> Vec<AttentionPoint> {
        let mut pts: Vec<AttentionPoint> = Vec::new();
        // Islands found at **print** resolution by the last export go in **first**, because they are
        // the authoritative set: measured on the exact layers written to the file, where the voxel
        // pass below is a ≥0.3 mm proxy of the same thing. Ordering matters — a coarse island near a
        // precise one is the *same* finding described worse, so the precise one must win.
        //
        // They are never de-duplicated against **each other**: two islands a layer apart at similar
        // XY are two distinct detached features on two distinct layers, and each needs its own tip.
        // (Collapsing them is exactly the bug that made this browser disagree with the scan.)
        //
        // They carry no object index of their own, so they attribute to the selected object for
        // "Add support here"; with one object on the plate — the common case — that is right.
        let obj = self.selected.unwrap_or(0);
        for island in self.last_scan.iter().flat_map(|s| &s.islands) {
            pts.push(AttentionPoint {
                pos: Vec3::new(
                    island.pos_mm.x,
                    island.pos_mm.y,
                    island.z_um as f32 / 1000.0,
                ),
                severity: Severity::Critical,
                object: obj,
            });
        }
        let n_print = pts.len();
        for (oi, o) in self.objects.iter().enumerate() {
            for island in &o.islands {
                // Drop the coarse marker when the print scan already found this spot precisely.
                if pts[..n_print]
                    .iter()
                    .any(|c| (c.pos - island.pos).length() < ATTN_DEDUP_MM)
                {
                    continue;
                }
                pts.push(AttentionPoint {
                    pos: island.pos,
                    severity: Severity::Critical,
                    object: oi,
                });
            }
        }
        let n_crit = pts.len();
        for (oi, o) in self.objects.iter().enumerate() {
            let Some(sup) = o.supports.as_ref() else {
                continue;
            };
            for p in &sup.unsupported {
                let dup = pts[..n_crit]
                    .iter()
                    .any(|c| (c.pos - p.pos).length() < ATTN_DEDUP_MM);
                if !dup {
                    pts.push(AttentionPoint {
                        pos: p.pos,
                        severity: Severity::Warning,
                        object: oi,
                    });
                }
            }
        }
        pts
    }

    /// Point the orbit camera at attention point `idx` (of `attention_points`) and zoom to a
    /// close-up, so the highlighted marker is centred and easy to find. Never zooms *out* past a
    /// comfortable frame. `needs_rebuild` re-tints the selected marker.
    /// Every finding of one topic, in a stable order — the list its browser steps through.
    ///
    /// Traps and cups come straight off the objects; islands and overhangs are the Critical and
    /// Warning halves of the unified attention list, which already handles the print-resolution vs
    /// voxel de-duplication.
    fn topic_points(&self, topic: PreflightTopic) -> Vec<AttentionPoint> {
        match topic {
            PreflightTopic::Traps | PreflightTopic::Cups => self
                .objects
                .iter()
                .enumerate()
                .flat_map(|(oi, o)| {
                    let centroids: Vec<Vec3> = match topic {
                        PreflightTopic::Traps => o.traps.iter().map(|t| t.centroid).collect(),
                        _ => o.cups.iter().map(|c| c.centroid).collect(),
                    };
                    centroids.into_iter().map(move |pos| AttentionPoint {
                        pos,
                        severity: if topic.is_critical() {
                            Severity::Critical
                        } else {
                            Severity::Warning
                        },
                        object: oi,
                    })
                })
                .collect(),
            PreflightTopic::Islands => self
                .attention_points()
                .into_iter()
                .filter(|p| p.severity == Severity::Critical)
                .collect(),
            PreflightTopic::Overhangs => self
                .attention_points()
                .into_iter()
                .filter(|p| p.severity == Severity::Warning)
                .collect(),
        }
    }

    /// Centre the orbit camera on finding `idx` of the focused topic **and turn to face it**.
    ///
    /// Centring alone wasn't enough: a point on the model's far side stayed hidden behind the mesh,
    /// so "focus" moved the pivot without ever showing you the thing. The camera now also swings to
    /// the outside of the model — the eye is placed along the direction from the object's centre out
    /// through the point, which is the one direction guaranteed not to look through the part.
    fn focus_attention(&mut self, idx: usize) {
        let Some(topic) = self.preflight_topic else {
            return;
        };
        let Some(&ap) = self.topic_points(topic).get(idx) else {
            return;
        };
        self.selected_attention = Some(idx);
        self.cam.target = ap.pos;
        self.cam.distance = self.cam.distance.clamp(15.0, 55.0);

        // Look from outside: the eye sits on the far side of the finding from the model's middle.
        if let Some(bb) = self.object_aabbs.get(ap.object) {
            let out = ap.pos - bb.center();
            if out.length_squared() > 1e-6 {
                let d = out.normalize();
                self.cam.yaw = d.y.atan2(d.x);
                // Same clamp the orbit drag uses, so focusing can't reach a pose dragging can't.
                self.cam.pitch = d.z.clamp(-1.0, 1.0).asin().clamp(-1.4, 1.4);
            }
        }
        self.needs_rebuild = true;
    }

    /// The Slice-button entry point: ensure a fresh pre-flight, then gate. If the check is stale or
    /// never-run, kick it off and continue via `poll_preflight` once it lands; if it's fresh, gate
    /// immediately. Refuses while other geometry jobs are still in flight (they'd feed an incomplete
    /// grid).
    fn request_slice(&mut self) {
        if self.slice_job.is_some() {
            return; // already slicing
        }
        if self.support_gen_active.is_some()
            || !self.support_gen_queue.is_empty()
            || self.hollow_active.is_some()
            || !self.hollow_queue.is_empty()
        {
            self.status = "Supports/hollowing still running — wait, then Slice.".to_string();
            return;
        }
        if self.preflight_job.is_some() {
            self.pending_slice = true; // a check is mid-flight; gate when it lands
            return;
        }
        if self.preflight_fresh() {
            self.gate_or_slice();
        } else {
            self.pending_slice = true;
            self.run_preflight_check();
        }
    }

    /// Collect the pre-flight warnings; if any, raise the acknowledgment modal, else slice straight
    /// away. The user can always proceed from the modal — it's a heads-up, not a hard block.
    fn gate_or_slice(&mut self) {
        let mut issues = Vec::new();
        if self.over_height {
            issues.push("A model exceeds the printer's build height.".to_string());
        }
        let unhealthy = self.objects.iter().filter(|o| !o.health.is_clean()).count();
        if unhealthy > 0 {
            issues.push(format!(
                "{unhealthy} model(s) have mesh issues (holes / non-manifold edges)."
            ));
        }
        let traps: usize = self.objects.iter().map(|o| o.traps.len()).sum();
        if traps > 0 {
            issues.push(format!(
                "{traps} resin trap(s) — enclosed cavities that will not drain (magenta pockets)."
            ));
        }
        let cups: usize = self.objects.iter().map(|o| o.cups.len()).sum();
        if cups > 0 {
            issues.push(format!(
                "{cups} suction cup(s) — pockets sealed above that drain only downward; they fight \
                 the peel and can delaminate or blow out (violet pockets)."
            ));
        }
        // Count the same unified set the panels and the browser show, so the gate can't quote a
        // different number from the readout the user just looked at. When a previous slice's
        // print-resolution scan is still valid (it clears on any scene change) those precise islands
        // are included — strictly better information than the voxel proxy alone.
        let islands = self
            .attention_points()
            .iter()
            .filter(|p| p.severity == Severity::Critical)
            .count();
        if islands > 0 {
            let precise = if self.last_scan.is_some() {
                " (measured on the last slice's layers)"
            } else {
                ""
            };
            issues.push(format!(
                "{islands} island(s){precise} — material not connected to the plate; prints detached (red balls)."
            ));
        }
        if issues.is_empty() {
            self.slice();
        } else {
            self.preflight_issues = issues;
            self.show_preflight_gate = true;
        }
    }

    /// Land a finished background generation on its object (by stable id; a deleted object's late
    /// result is dropped). A placement that changed mid-compute re-queues with the object's live
    /// config instead of applying world-space supports built for the old spot.
    fn apply_support_gen(&mut self, done: SupportGenDone) {
        let Some(idx) = self.objects.iter().position(|o| o.id == done.req.id) else {
            return;
        };
        match done.result {
            Ok((session, s)) => {
                if self.objects[idx].xform_key() != done.key {
                    let cfg = self.objects[idx].support_cfg;
                    self.enqueue_support_gen(idx, cfg);
                    return;
                }
                // Preserve the marker selection across the rebuild by contact proximity, like
                // `regen_after_edit` — indices shift when the structure is replaced.
                let keep = (self.selected == Some(idx))
                    .then(|| {
                        self.selected_support
                            .and_then(|sel| self.selected_support_contact(idx, sel))
                    })
                    .flatten();
                self.store_support_result(idx, done.key, done.xform_mat, done.req.cfg, session, s);
                if self.selected == Some(idx) {
                    self.selected_support = self.resolve_support_selection(idx, keep);
                }
            }
            Err(e) => {
                // Failed — don't leave the model floating on its lift with nothing under it.
                if self.objects[idx].supports.is_none() {
                    self.objects[idx].support_lift_mm = 0.0;
                    self.needs_rebuild = true;
                }
                self.status = format!("Support generation failed: {e}");
            }
        }
    }

    /// True if a support generation is queued or running for the object with this stable id.
    fn support_gen_pending(&self, id: u64) -> bool {
        self.support_gen_active
            .as_ref()
            .is_some_and(|a| a.req.id == id)
            || self.support_gen_queue.iter().any(|r| r.id == id)
    }

    /// Drop any queued/in-flight generation for this object so a late result can't land (supports
    /// cleared, mesh repaired, or the user cancelled). The worker thread isn't killed — its send
    /// simply has no receiver.
    fn cancel_support_gen(&mut self, id: u64) {
        self.support_gen_queue.retain(|r| r.id != id);
        if self
            .support_gen_active
            .as_ref()
            .is_some_and(|a| a.req.id == id)
        {
            self.support_gen_active = None; // abandon the worker; its result is dropped
        }
        self.pump_support_gen_queue();
    }

    /// Regenerate object `idx` after a manual-support edit with the object's own (live) support
    /// settings — settings are object properties, so a regen always applies them — and re-resolve
    /// the marker selection by contact proximity — indices shift when the structure rebuilds.
    fn regen_after_edit(&mut self, idx: usize) {
        let keep = self
            .selected_support
            .and_then(|s| self.selected_support_contact(idx, s));
        let cfg = self.objects[idx].support_cfg;
        if self.run_support_gen(idx, cfg) {
            self.selected_support = self.resolve_support_selection(idx, keep);
        }
        // Queued to the background instead: `apply_support_gen` re-resolves when it lands.
    }

    /// "Add support here": drop a manual support that anchors attention point `ap`. Island (Critical)
    /// points are voxel-centroids that sit slightly *inside* the mesh, so we snap to the nearest
    /// surface point of that point's object first; unplaceable (Warning) points are already valid
    /// surface contacts and snap onto themselves. Then re-run the pre-flight so a newly-grounded
    /// island leaves the browser.
    ///
    /// Takes the point rather than an index: the browsers are now per-topic, so an index only means
    /// something alongside the topic it came from.
    fn add_support_at_attention(&mut self, ap: AttentionPoint) {
        let oi = ap.object;
        let Some(obj) = self.objects.get(oi) else {
            return;
        };
        let xform = obj.transform();
        let world_tris: Vec<[Vec3; 3]> = obj.world_tris(xform);
        let contact = closest_point_on_tris(ap.pos, &world_tris).unwrap_or(ap.pos);
        let fresh_start = obj.supports.is_none();
        let place = self.place_strength;
        let local = xform.inverse().transform_point3(contact);
        {
            let object = &mut self.objects[oi];
            if fresh_start {
                object.support_edits.manual_only = true;
            }
            object.support_edits.added.push(ManualSupport {
                pos: local,
                strength: place,
                depth_mm: None,
            });
        }
        self.selected = Some(oi);
        self.selected_attention = None;
        self.regen_after_edit(oi);
        // A support may have grounded the island — re-check so the browser drops the cleared spot.
        self.run_preflight_check();
        self.status = "Added a support at the flagged spot.".to_string();
    }

    /// Drill a hole from the model's nearest outer surface into the cavity at `target` — the remedy
    /// for a resin trap (let the resin out) and for a suction cup (let air in, so the peel isn't
    /// fighting a vacuum). Same geometry either way; only the reason differs.
    ///
    /// Aimed rather than clicked: the cavity's centroid is *inside* the model, so we find the closest
    /// point on the outer surface, drill along the line from there to the centroid, and run the
    /// channel past it by `DRAIN_PENETRATION_MM` so it definitely breaks through into the void
    /// instead of stopping inside the wall.
    fn drill_vent_at(&mut self, oi: usize, target: Vec3) {
        let Some(obj) = self.objects.get(oi) else {
            return;
        };
        let xform = obj.transform();
        let world_tris: Vec<[Vec3; 3]> = obj.world_tris(xform);
        let Some(surface) = closest_point_on_tris(target, &world_tris) else {
            self.status = "Couldn't find a surface to drill from.".to_string();
            return;
        };
        let inward = target - surface;
        if inward.length_squared() < 1e-6 {
            self.status = "That cavity is too close to the surface to aim at.".to_string();
            return;
        }
        let dir = inward.normalize();
        let inv = xform.inverse();
        let hole = DrainHoleLocal {
            point: inv.transform_point3(surface),
            dir: inv.transform_vector3(dir).normalize_or_zero(),
            radius_mm: (self.drain_diameter_mm * 0.5).max(0.1),
            length_mm: inward.length() + DRAIN_PENETRATION_MM,
        };
        self.objects[oi].drain_holes.push(hole);
        self.selected = Some(oi);
        self.selected_attention = None;
        self.needs_rebuild = true;
        // The hole may have cleared the cavity — re-check so a fixed finding leaves the list.
        self.run_preflight_check();
        self.status = format!(
            "Drilled a {:.1} mm hole into the flagged cavity.",
            self.drain_diameter_mm
        );
    }

    /// Re-resolve a marker selection onto the rebuilt structure: the tip whose contact sits where
    /// the kept selection's contact was (`None` = nothing survived nearby).
    fn resolve_support_selection(&self, idx: usize, keep: Option<Vec3>) -> Option<SupportSel> {
        let c = keep?;
        let sup = self.objects.get(idx)?.supports.as_ref()?;
        sup.tips
            .iter()
            .position(|t| (t.contact - c).length() < 0.3)
            .map(SupportSel::Tip)
    }

    /// World contact position of a selection in object `idx`'s current structure.
    fn selected_support_contact(&self, idx: usize, sel: SupportSel) -> Option<Vec3> {
        let sup = self.objects.get(idx)?.supports.as_ref()?;
        match sel {
            SupportSel::Tip(i) => sup.tips.get(i).map(|t| t.contact),
        }
    }

    /// The resolved point behind a tip selection (kind + strength), matched by contact position.
    fn point_for_tip(&self, idx: usize, tip: usize) -> Option<oni_geo::SupportPoint> {
        let sup = self.objects.get(idx)?.supports.as_ref()?;
        let contact = sup.tips.get(tip)?.contact;
        sup.points
            .iter()
            .find(|p| (p.pos - contact).length() < 1e-3)
            .copied()
    }

    /// Handle a click in the edit-supports tool: select a support marker under the cursor, or add
    /// a manual support on the model surface.
    fn support_edit_click(&mut self, o: Vec3, d: Vec3) {
        let Some(sel) = self.selected else {
            self.status = "Select an object first.".to_string();
            return;
        };
        let Some(obj) = self.objects.get(sel) else {
            return;
        };
        // World triangles for occlusion + the add-on-surface hit: the rebuild-maintained cache
        // while the edit tool is live (it always is when this runs); ad-hoc transform as a
        // defensive fallback for the one frame a mode flip hasn't rebuilt yet.
        let xform = obj.transform();
        let tris_fallback: Vec<[Vec3; 3]>;
        let tris: &[[Vec3; 3]] = if self.edit_pick_tris.is_empty() {
            tris_fallback = obj.world_tris(xform);
            &tris_fallback
        } else {
            &self.edit_pick_tris
        };
        let surface_hit = ray_mesh_hit(o, d, tris);
        let surface_t = surface_hit.map(|(_, _, ht)| ht);
        // Whether this object has no auto layer yet (hoisted so the object borrow ends by step 1,
        // freeing `&mut self` for the attention-sphere fix between the pick and the surface add).
        let fresh_start = obj.supports.is_none();

        // 1) Pick a support: the nearest of a tip contact marker or a column-body hit (the whole
        //    pillar is clickable, not just its tip cross) — but never one hidden behind the surface
        //    the user is actually looking at.
        if let Some(sup) = obj.supports.as_ref() {
            let occlusion = surface_t.unwrap_or(f32::INFINITY) + SUPPORT_PICK_MM;
            let mut best: Option<(f32, SupportSel)> = None;
            {
                let mut consider = |pos: Vec3, which: SupportSel| {
                    let along = (pos - o).dot(d);
                    if along <= 0.0 || along > occlusion {
                        return;
                    }
                    let dist = (pos - (o + d * along)).length();
                    if dist <= SUPPORT_PICK_MM && best.is_none_or(|(bt, _)| along < bt) {
                        best = Some((along, which));
                    }
                };
                for (i, tip) in sup.tips.iter().enumerate() {
                    consider(tip.contact, SupportSel::Tip(i));
                }
            }
            if let Some((t, i)) = pick_support_column(o, d, sup, occlusion) {
                if best.is_none_or(|(bt, _)| t < bt) {
                    best = Some((t, SupportSel::Tip(i)));
                }
            }
            if let Some((_, which)) = best {
                self.selected_support = Some(which);
                self.needs_rebuild = true; // refresh the column + marker highlight
                return;
            }
        }

        // 1.5) Click an attention sphere → anchor it (add a support at that spot). Occlusion-gated to
        //      match the rendering: the embedded balls are only clickable in front of the surface
        //      you're looking at (never a ball hidden behind the near wall). After pillar-select (an
        //      existing pillar still selects), before add-on-surface.
        {
            let attn = self.attention_points();
            let occ = surface_t.map(|t| t + ATTN_R + SUPPORT_PICK_MM);
            let mut best: Option<(f32, usize)> = None;
            for (i, ap) in attn.iter().enumerate() {
                let along = (ap.pos - o).dot(d);
                if along <= 0.0 || occ.is_some_and(|occ| along > occ) {
                    continue;
                }
                let dist = (ap.pos - (o + d * along)).length();
                if dist <= ATTN_R && best.is_none_or(|(bt, _)| along < bt) {
                    best = Some((along, i));
                }
            }
            if let Some((_, i)) = best {
                let ap = attn[i];
                self.add_support_at_attention(ap);
                return;
            }
        }

        // 2) No support hit → add a manual support where the ray meets the surface.
        let Some((hit, _, _)) = surface_hit else {
            self.status =
                "Click the model surface to add a support, or a pillar to select one.".to_string();
            return;
        };
        let inv = xform.inverse();
        let object = &mut self.objects[sel];
        if fresh_start {
            // Manually supporting an object that was never auto-generated: don't surprise-spawn
            // the whole auto set alongside the first hand-placed point.
            object.support_edits.manual_only = true;
        }
        object.support_edits.added.push(ManualSupport {
            pos: inv.transform_point3(hit),
            strength: self.place_strength,
            depth_mm: None,
        });
        self.regen_after_edit(sel);
        // Select the support that just landed (route may shift the pillar; match the contact).
        self.selected_support = self.objects[sel].supports.as_ref().and_then(|s| {
            s.tips
                .iter()
                .position(|tp| (tp.contact - hit).length() < 1.0)
                .map(SupportSel::Tip)
        });
        self.status = "Added manual support.".to_string();
    }

    /// Remove the selected support: a manual point is deleted from the edits; a generated one
    /// gets a suppression marker (both stored local, so they survive moves + regeneration).
    fn remove_selected_support(&mut self) {
        let Some(sel) = self.selected else { return };
        let Some(which) = self.selected_support else {
            return;
        };
        let Some(contact) = self.selected_support_contact(sel, which) else {
            self.selected_support = None;
            return;
        };
        let is_manual = match which {
            SupportSel::Tip(i) => self
                .point_for_tip(sel, i)
                .is_some_and(|p| p.kind == SupportPointKind::Manual),
        };
        let inv = self.objects[sel].transform().inverse();
        let local = inv.transform_point3(contact);
        let edits = &mut self.objects[sel].support_edits;
        if is_manual {
            // Delete the nearest hand-placed point (contact may be drain-nudged off it slightly).
            if let Some(i) = edits
                .added
                .iter()
                .enumerate()
                .min_by(|a, b| {
                    let da = (a.1.pos - local).length_squared();
                    let db = (b.1.pos - local).length_squared();
                    da.total_cmp(&db)
                })
                .map(|(i, _)| i)
            {
                edits.added.remove(i);
            }
        } else {
            edits.removed.push(local);
        }
        self.selected_support = None;
        self.regen_after_edit(sel);
        self.status = "Removed support.".to_string();
    }

    /// Set the strength class of the selected support: a manual point carries it directly; a
    /// generated one gets a positional override entry (`None` = back to the global preset).
    fn set_selected_strength(&mut self, class: Option<SupportStrength>) {
        let Some(sel) = self.selected else { return };
        let Some(SupportSel::Tip(i)) = self.selected_support else {
            return;
        };
        let Some(contact) = self.selected_support_contact(sel, SupportSel::Tip(i)) else {
            return;
        };
        let is_manual = self
            .point_for_tip(sel, i)
            .is_some_and(|p| p.kind == SupportPointKind::Manual);
        let inv = self.objects[sel].transform().inverse();
        let local = inv.transform_point3(contact);
        let edits = &mut self.objects[sel].support_edits;
        if is_manual {
            if let Some(m) = edits.added.iter_mut().min_by(|a, b| {
                let da = (a.pos - local).length_squared();
                let db = (b.pos - local).length_squared();
                da.total_cmp(&db)
            }) {
                m.strength = class;
            }
        } else {
            // One override per support: replace any existing entry anchored on this contact.
            edits.overrides.retain(|(p, _)| (*p - local).length() > 0.6);
            if let Some(c) = class {
                edits.overrides.push((local, c));
            }
        }
        self.regen_after_edit(sel);
    }

    /// Set/clear the selected support's per-point tip-depth override. Mirrors
    /// `set_selected_strength`: a manual point carries the depth in its `added` entry; an auto
    /// point gets a positional `depth_overrides` entry (both local-frame, persisted with the
    /// project, re-applied on every regeneration).
    fn set_selected_depth(&mut self, depth: Option<f32>) {
        let Some(sel) = self.selected else { return };
        let Some(SupportSel::Tip(i)) = self.selected_support else {
            return;
        };
        let Some(contact) = self.selected_support_contact(sel, SupportSel::Tip(i)) else {
            return;
        };
        let is_manual = self
            .point_for_tip(sel, i)
            .is_some_and(|p| p.kind == SupportPointKind::Manual);
        let inv = self.objects[sel].transform().inverse();
        let local = inv.transform_point3(contact);
        let edits = &mut self.objects[sel].support_edits;
        if is_manual {
            if let Some(m) = edits.added.iter_mut().min_by(|a, b| {
                let da = (a.pos - local).length_squared();
                let db = (b.pos - local).length_squared();
                da.total_cmp(&db)
            }) {
                m.depth_mm = depth;
            }
        } else {
            // One depth override per support: replace any entry anchored on this contact.
            edits
                .depth_overrides
                .retain(|(p, _)| (*p - local).length() > 0.6);
            if let Some(d) = depth {
                edits.depth_overrides.push((local, d));
            }
        }
        self.regen_after_edit(sel);
    }

    fn clear_supports(&mut self, idx: usize) {
        // A late background result must not resurrect what the user just cleared.
        if let Some(id) = self.objects.get(idx).map(|o| o.id) {
            self.cancel_support_gen(id);
        }
        if let Some(obj) = self.objects.get_mut(idx) {
            obj.supports = None;
            obj.support_xform = None;
            obj.support_xform_mat = None;
            obj.support_cfg_used = None;
            obj.support_regen = false;
            obj.support_lift_mm = 0.0;
            // Full reset: manual edits and the cached session go too — "Clear" means a clean slate.
            obj.support_edits = SupportEdits::default();
            obj.support_session = None;
            obj.support_session_key = None;
            self.selected_support = None;
            self.needs_rebuild = true;
            self.status = "Cleared supports (including manual edits).".to_string();
        }
    }

    /// Mesh-repair core shared by the per-row Repair button and "Repair all": runs the pipeline
    /// (weld, drop degenerate/duplicate faces, peel non-manifold fins, drop debris shells, unify
    /// winding outward, fill holes), replacing the object's mesh and refreshing its health +
    /// defect overlay. The geometry changes, so supports and the hollow shell (derived from the
    /// old mesh) are dropped as stale. Callers set the status line and request the repaint.
    fn repair_object_inner(&mut self, idx: usize) -> Option<RepairReport> {
        // Background results computed from the pre-repair mesh must not land on the repaired one.
        let id = self.objects.get(idx)?.id;
        self.cancel_support_gen(id);
        self.cancel_hollow(id);
        let obj = self.objects.get(idx)?;
        let (mesh, report) = oni_geo::repair(&obj.mesh);
        // One re-analysis serves both health and the defect overlay (equals `report.after`).
        let (health, defects) = oni_geo::analyze_with_defects(&mesh);
        let o = &mut self.objects[idx];
        // Repair can drop debris shells / fill holes, so the model's own extent — and with it the
        // Size mm fields — has to be re-measured against the mesh that's actually there now.
        o.base_size = local_size(&mesh);
        o.mesh = Arc::new(mesh);
        o.health = health;
        o.defects = defects;
        // Mesh geometry changed → supports + hollow built from the old mesh are no longer valid.
        o.supports = None;
        o.support_xform = None;
        o.support_xform_mat = None;
        o.support_cfg_used = None;
        o.support_regen = false;
        o.support_lift_mm = 0.0;
        // The session's grid + detected points came from the pre-repair mesh.
        o.support_session = None;
        o.support_session_key = None;
        o.hollow_shell = None;
        o.hollow_key = None;
        Some(report)
    }

    /// Repair a single object (the object list's per-row button).
    fn repair_object(&mut self, idx: usize) {
        let Some(report) = self.repair_object_inner(idx) else {
            return;
        };
        self.status = report.summary();
        self.needs_rebuild = true;
        // The object-list rows (icon + tooltip) were already built from the pre-repair health this
        // frame; repaint so the next frame reflects the refreshed health instead of going stale.
        self.egui_ctx.request_repaint();
    }

    /// Repair every flagged object in one click. All repairs land in the same frame, so the
    /// history signature diff collapses them into a single undo step.
    fn repair_all(&mut self) {
        let flagged: Vec<usize> = (0..self.objects.len())
            .filter(|&i| !self.objects[i].health.is_clean())
            .collect();
        if flagged.is_empty() {
            return;
        }
        let mut clean_now = 0;
        for &i in &flagged {
            if let Some(r) = self.repair_object_inner(i) {
                if r.after.is_clean() {
                    clean_now += 1;
                }
            }
        }
        let n = flagged.len();
        let s = if n == 1 { "" } else { "s" };
        self.status = if clean_now == n {
            format!("Repaired {n} model{s} — all clean now.")
        } else {
            format!(
                "Repaired {n} model{s}: {clean_now} now clean, {} still flagged (hover the ⚠ for what remains).",
                n - clean_now
            )
        };
        self.needs_rebuild = true;
        self.egui_ctx.request_repaint();
    }

    /// Hollow the object to a uniform `hollow_wall_mm` wall (synchronous, like support generation).
    fn hollow_object(&mut self, idx: usize) {
        let wall = self.hollow_wall_mm;
        self.enqueue_hollow(idx, wall, true);
    }

    /// Queue a hollow for object `idx` at `wall_world` mm. `report` updates the status line (off for
    /// load-time re-hollows, where the "Opened…" status should stand). Runs on a background thread.
    fn enqueue_hollow(&mut self, idx: usize, wall_world: f32, report: bool) {
        let Some(obj) = self.objects.get(idx) else {
            return;
        };
        if obj.mesh.is_empty() {
            if report {
                self.status = "Object has no geometry to hollow.".to_string();
            }
            return;
        }
        let req = HollowReq {
            id: obj.id,
            wall: wall_world,
            scale: obj.scale_pct,
            report,
        };
        let distorted = obj.non_uniform_scale();
        // Supersede any older queued request for the same object (latest wall wins).
        self.hollow_queue.retain(|r| r.id != req.id);
        self.hollow_queue.push_back(req);
        if report {
            // The shell is carved in the model's own frame, so a non-uniform scale stretches the
            // wall along with everything else. We size it off the smallest axis (see
            // `pump_hollow_queue`) — never thinner than asked — and say so, since the user picked a
            // number and will otherwise wonder why the walls measure thicker in one direction.
            self.status = if distorted {
                "Hollowing… (scale differs per axis — the wall is at least the requested thickness, thicker along the stretched axes)".to_string()
            } else {
                "Hollowing…".to_string()
            };
        }
        self.pump_hollow_queue();
    }

    /// Start the next queued hollow if none is running.
    fn pump_hollow_queue(&mut self) {
        if self.hollow_active.is_some() {
            return;
        }
        while let Some(req) = self.hollow_queue.pop_front() {
            let Some(obj) = self.objects.iter().find(|o| o.id == req.id) else {
                continue; // object gone — skip
            };
            let mesh = obj.mesh.clone();
            // World wall ≈ local wall × the scale along that direction, so dividing by the
            // *smallest* factor keeps the thinnest direction at (or above) the requested figure.
            // Erring thick is the safe side: a wall thinner than asked is what blows out in the vat.
            let min_scale = (Vec3::from(req.scale) / 100.0).min_element();
            let local_wall = (req.wall / min_scale.max(1e-3)).max(0.05);
            let (tx, rx) = mpsc::channel();
            let ctx = self.egui_ctx.clone();
            std::thread::spawn(move || {
                let out = hollow_mesh(&mesh, local_wall);
                let _ = tx.send(HollowDone {
                    req,
                    shell: out.shell,
                    under_resolved: out.under_resolved,
                });
                ctx.request_repaint();
            });
            self.hollow_active = Some(HollowActive { req, rx });
            return;
        }
    }

    /// Drain a finished background hollow and start the next. Called once per frame from `update`.
    fn poll_hollow(&mut self) {
        // Take the message first so the borrow of `hollow_active` ends before we mutate it.
        let result = match &self.hollow_active {
            Some(a) => a.rx.try_recv(),
            None => return,
        };
        match result {
            Ok(done) => {
                self.hollow_active = None;
                self.apply_hollow(done);
                self.pump_hollow_queue();
            }
            Err(mpsc::TryRecvError::Empty) => {} // still running
            Err(mpsc::TryRecvError::Disconnected) => {
                self.hollow_active = None;
                self.pump_hollow_queue();
            }
        }
    }

    /// Auto-regenerate supports invalidated by a tilt/scale, once the transform has settled (debounced)
    /// and no gizmo drag is active. Called once per frame from `update`.
    fn poll_support_regen(&mut self, ctx: &egui::Context) {
        let Some(at) = self.support_regen_at else {
            return;
        };
        let now = ctx.input(|i| i.time);
        if now < at || !matches!(self.drag_mode, DragMode::None) {
            // Wake exactly when the debounce expires (a drag in progress repaints by itself).
            let wait = std::time::Duration::from_secs_f64((at - now).max(0.0));
            ctx.request_repaint_after(wait.max(std::time::Duration::from_millis(10)));
            return;
        }
        self.support_regen_at = None;
        let ids: Vec<u64> = self
            .objects
            .iter()
            .filter(|o| o.support_regen)
            .map(|o| o.id)
            .collect();
        for id in ids {
            if let Some(idx) = self.objects.iter().position(|o| o.id == id) {
                self.objects[idx].support_regen = false;
                // Settings are per-object properties: a placement change regenerates with the
                // object's own live config, never some other object's or a global UI's.
                let cfg = self.objects[idx].support_cfg;
                self.run_support_gen(idx, cfg);
            }
        }
    }

    // ---- Print simulator ---------------------------------------------------------------------

    /// Open the print simulator: save the current view/clip, force the 3D view, build the upside-down
    /// "as it prints" scene (a plate slab + the part, no layout dressing), estimate the per-layer print
    /// time, frame the camera, and start playing from the first layer.
    fn enter_simulator(&mut self) {
        if self.layer_count == 0 {
            return;
        }
        self.sim_saved = Some((self.view_mode, self.clip_lo, self.clip_hi));
        self.view_mode = ViewMode::Solid3D;
        self.sim_active = true;
        self.sim_playing = true;
        self.sim_elapsed_s = 0.0;
        self.sim_last_t = None;
        self.clip_lo = 0;
        self.clip_hi = 0;
        self.sim_plate_z = 0.0;
        self.cap_idx = None;
        self.preview_dirty = true;
        self.sim_layer_cum = self.estimate_layer_times();
        self.scene_upload = Some(self.build_sim_scene());
        let build = self
            .current_printer()
            .map(|p| p.build_size())
            .unwrap_or((0.0, 0.0, 0.0));
        let h = self.layer_height_um as f32 / 1000.0;
        self.cam.frame(build, (0.0, self.layer_count as f32 * h));
    }

    /// Close the simulator, restoring the previous (right-side-up) view + clip band and rebuilding the
    /// normal scene.
    fn exit_simulator(&mut self) {
        if let Some((vm, lo, hi)) = self.sim_saved.take() {
            self.view_mode = vm;
            self.clip_lo = lo;
            self.clip_hi = hi;
        }
        self.sim_active = false;
        self.sim_playing = false;
        self.sim_last_t = None;
        self.cap_idx = None;
        self.preview_dirty = true;
        self.needs_rebuild = true;
    }

    /// The model transform for the simulator: flip the part upside-down about the build plate and lift
    /// it as it prints, so `display_z = N·h − slicer_z` (layer 0 just under the plate at the top, the
    /// newest layer `N` at the vat surface `display_z = 0`). Identity when not simulating, so normal
    /// rendering is unchanged. The clip band stays in slicer space (the shader keeps `world_z = pos.z`).
    fn sim_model_matrix(&self) -> Mat4 {
        if !self.sim_active {
            return Mat4::IDENTITY;
        }
        let lift = self.sim_plate_z; // continuous plate height (peel-shaped, or clip_hi·h when peel off)
        Mat4::from_translation(Vec3::new(0.0, 0.0, lift))
            * Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0))
    }

    /// Cumulative print time (seconds) at the end of each layer; `last()` is the total estimated
    /// print time. Drives the simulator's clock.
    ///
    /// The model is split the way the machine is (`oni-profiles`): the **resin** owns exposure,
    /// the **printer** owns motion — so a tilt-release machine isn't charged for a Z lift it never
    /// performs. Shared with the estimate below *and* with the `printing_time` the format writers
    /// stamp into the file, so the machine's own display can't contradict the number the app quoted.
    /// No printer selected → no estimate, rather than one from a guessed mechanism.
    fn estimate_layer_times(&self) -> Vec<f32> {
        let Some(printer) = self.current_printer() else {
            return Vec::new();
        };
        let s = self.settings_from_ui();
        let mut cum = Vec::with_capacity(self.layer_count as usize);
        let mut t = 0.0f32;
        for i in 0..self.layer_count {
            t += printer.layer_seconds(&s, i);
            cum.push(t);
        }
        cum
    }

    /// Total print time (seconds) for `layers` layers — the closed form of the same model
    /// `estimate_layer_times` accumulates.
    fn estimate_total_seconds(&self, layers: usize) -> f32 {
        self.current_printer()
            .map(|p| p.estimated_print_seconds(&self.settings_from_ui(), layers as u32))
            .unwrap_or(0.0)
    }

    /// Pre-slice estimate of resin volume / weight / cost / time from the current scene + resin.
    /// **Volume comes from mesh geometry**, not a slice, via `PositionedModel::cured_volume_mm3` —
    /// the same function `slice_to_writer` uses for the figure it stamps into the output file, so the
    /// number on screen and the one the printer displays are one calculation. Time reuses the
    /// exposure + motion model over the slicer's layer count; cost/weight use the resin's
    /// price/density.
    fn print_estimate(&self) -> PrintEstimate {
        let volume_ml = self.plate_volume_mm3 / 1000.0; // 1 ml = 1000 mm³
        let resin = self.current_resin();
        let density = resin
            .as_ref()
            .map(|r| {
                if r.density_g_ml > 0.0 {
                    r.density_g_ml
                } else {
                    1.1
                }
            })
            .unwrap_or(1.1);
        let cost = resin.as_ref().and_then(|r| {
            (r.price_per_liter > 0.0).then_some(volume_ml / 1000.0 * r.price_per_liter)
        });

        // The layer count is the slicer's, not a second measurement taken here. `rebuild` derives
        // `layer_count` from `MultiSlicer::z_extent_mm` — the true extent of the triangles that will
        // be sliced, supports and raft included — so the number quoted in the UI, baked into the
        // filename and stamped into the file are the same number by construction.
        let layers = self.layer_count as usize;
        PrintEstimate {
            volume_ml,
            weight_g: volume_ml * density,
            cost,
            seconds: self.estimate_total_seconds(layers),
            layers,
        }
    }

    /// Default filename for the slice save dialog:
    /// `plate-1_saturn4ultra12k_sunlu-abs-black_50um_12h03m.goo`.
    ///
    /// The point is a file that still explains itself in six months: which
    /// machine, which bottle, which layer height, and roughly how long it ties the
    /// printer up. Only the prefix is human-chosen.
    ///
    /// Segments that cannot be resolved are **dropped**, never emitted empty — no
    /// resin selected or an empty plate must not produce `plate-1__50um_.goo`.
    ///
    /// `est_seconds` is passed in rather than computed here so the Export tab can
    /// share the one estimate it already shows.
    fn default_output_name(&self, est_seconds: Option<f32>) -> String {
        compose_output_name(
            &self.slice_name_prefix,
            self.current_printer()
                .map(|p| p.meta.short_name())
                .as_deref(),
            self.current_resin().map(|r| r.meta.short_name()).as_deref(),
            self.layer_height_um,
            est_seconds,
            self.format.extension(),
        )
    }

    /// Number of layers printed by `sim_elapsed_s` (drives the clip reveal).
    fn sim_layer_for_elapsed(&self) -> u32 {
        self.sim_layer_cum
            .partition_point(|&t| t <= self.sim_elapsed_s) as u32
    }

    /// Build the simulator scene: the whole print as it slices — the part (neutral) **plus its
    /// supports and raft** (the support colour) — over a build-plate slab, no grid/box/marker.
    /// Supports/raft are part of the sliced output (`positioned_for_slice` attaches them), so the
    /// playback must show them building; the raft sits at slicer z≈0, so the flip puts it at the
    /// plate and the clip reveals it first — correct print order.
    fn build_sim_scene(&self) -> Scene {
        let mut models = self.positioned_models();
        for (m, o) in models.iter_mut().zip(self.objects.iter()) {
            m.hollow_shell = o.hollow_shell.clone();
        }
        let build = self
            .current_printer()
            .map(|p| p.build_size())
            .unwrap_or((0.0, 0.0, 0.0));
        let mut scene = sim_scene(&models, build);
        // Same world-space support/raft geometry the layout view draws (`add_supports_to_scene`), minus
        // the unsupported-island markers (a warning, not printed geometry).
        for obj in &self.objects {
            if let Some(sup) = obj.supports.as_ref() {
                for m in &sup.solids {
                    for t in &m.triangles {
                        let normal = [t.normal.x, t.normal.y, t.normal.z];
                        for v in t.vertices {
                            scene.model.push(Vertex {
                                pos: [v.x, v.y, v.z],
                                normal,
                                color: COLOR_SUPPORT,
                            });
                        }
                    }
                }
            }
        }
        scene
    }

    /// Advance the playback clock and drive the layer reveal. Runs every frame while the simulator is
    /// open (egui-time clock, like `poll_support_regen`).
    fn poll_simulator(&mut self, ctx: &egui::Context) {
        if !self.sim_active {
            return;
        }
        let total = self.sim_layer_cum.last().copied().unwrap_or(0.0);
        if self.sim_playing && total > 0.0 {
            let now = ctx.input(|i| i.time);
            let dt = self
                .sim_last_t
                .map(|p| (now - p).max(0.0) as f32)
                .unwrap_or(0.0);
            self.sim_last_t = Some(now);
            let rate = total / self.sim_play_dur_s.max(0.1); // simulated seconds per wall-clock second
            self.sim_elapsed_s = (self.sim_elapsed_s + dt * rate).min(total);
            if self.sim_elapsed_s >= total {
                self.sim_playing = false;
            }
            ctx.request_repaint(); // keep animating
        } else {
            self.sim_last_t = None;
        }
        let n = self.sim_layer_for_elapsed();
        if self.clip_hi != n || self.clip_lo != 0 {
            self.clip_lo = 0;
            self.clip_hi = n;
            self.preview_dirty = true;
            self.cap_idx = None;
        }
        self.sim_plate_z = self.sim_plate_height();
    }

    /// The plate's display-Z this frame. Smooth `clip_hi·h` climb unless the Z-peel toggle is on, in
    /// which case the current layer's cycle is shaped into hold → lift → retract: the offset above the
    /// `clip_hi·h` base ramps `0 → lift_height` (peel off the FEP) then `lift_height → h` (retract to the
    /// next layer's position). It lands at `+h` exactly as `clip_hi` ticks over, so the height is
    /// continuous and a new layer appears at the vat with no jump.
    fn sim_plate_height(&self) -> f32 {
        let h = self.layer_height_um as f32 / 1000.0;
        let base = self.clip_hi as f32 * h;
        if !self.settings.sim_z_peel {
            return base;
        }
        let k = self.clip_hi as usize; // the in-progress layer's cycle
        let Some(&cycle_end) = self.sim_layer_cum.get(k) else {
            return base; // print finished (or no layers) — rest at the final height
        };
        let start = if k == 0 {
            0.0
        } else {
            self.sim_layer_cum[k - 1]
        };
        let cycle = cycle_end - start;
        if cycle <= 0.0 {
            return base;
        }
        let s = self.settings_from_ui();
        let per_min = |v: f32| if v > 0.0 { 60.0 / v } else { 0.0 };
        let lift_height = s.lift.lift_height_mm;
        let lift_up = lift_height * per_min(s.lift.lift_speed_mm_min);
        let lift_down = lift_height * per_min(s.lift.retract_speed_mm_min);
        // The rest at the top of the peel is per layer (bottom layers can wait differently).
        let rest_at_top = s.waits_for_layer(k as u32).rest_after_lift_s;
        let expo_hold = (cycle - lift_up - lift_down - rest_at_top).max(0.0);
        let tl = (self.sim_elapsed_s - start).clamp(0.0, cycle);
        let peel = if tl < expo_hold {
            0.0
        } else if tl < expo_hold + lift_up {
            lift_height * ((tl - expo_hold) / lift_up.max(1e-4))
        } else {
            let f = ((tl - expo_hold - lift_up) / lift_down.max(1e-4)).clamp(0.0, 1.0);
            lift_height + (h - lift_height) * f
        };
        base + peel
    }

    /// Bottom transport bar for the simulator (play/pause/scrub/speed + readouts). Esc / ✕ closes it.
    fn simulator_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = &ui.ctx().clone();
        if !self.sim_active {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.exit_simulator();
            return;
        }
        let total = self.sim_layer_cum.last().copied().unwrap_or(0.0);
        let h = self.layer_height_um as f32 / 1000.0;
        let max_layer = self.layer_count;
        let mut exit = false;
        egui::Panel::bottom("simulator-transport").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.strong("Simulator");
                ui.separator();
                if ui
                    .button(icons::RESUME)
                    .on_hover_text("Restart from layer 0")
                    .clicked()
                {
                    self.sim_elapsed_s = 0.0;
                    self.sim_last_t = None;
                }
                let play_label = if self.sim_playing {
                    icons::PAUSE
                } else {
                    icons::PLAY
                };
                if ui
                    .button(play_label)
                    .on_hover_text("Play / pause")
                    .clicked()
                {
                    if self.sim_elapsed_s >= total {
                        self.sim_elapsed_s = 0.0; // replay from the start
                    }
                    self.sim_playing = !self.sim_playing;
                    self.sim_last_t = None;
                }
                let mut layer = self.clip_hi;
                if ui
                    .add(egui::Slider::new(&mut layer, 0..=max_layer).text("layer"))
                    .changed()
                {
                    self.sim_playing = false;
                    self.sim_last_t = None;
                    self.clip_lo = 0;
                    self.clip_hi = layer;
                    self.cap_idx = None;
                    self.preview_dirty = true;
                    self.sim_elapsed_s = if layer == 0 {
                        0.0
                    } else {
                        self.sim_layer_cum
                            .get(layer as usize - 1)
                            .copied()
                            .unwrap_or(total)
                    };
                }
                ui.separator();
                ui.add(
                    egui::Slider::new(&mut self.sim_play_dur_s, 3.0..=60.0)
                        .text("play (s)")
                        .fixed_decimals(0),
                )
                .on_hover_text("Wall-clock seconds to play the whole print");
                ui.checkbox(&mut self.settings.sim_z_peel, "Z peel")
                    .on_hover_text(
                        "Animate the plate lifting to release each layer, then retracting",
                    );
                ui.separator();
                ui.label(format!("Layer {}/{}", self.clip_hi, max_layer));
                ui.label(format!("Z {:.2} mm", self.clip_hi as f32 * h));
                ui.label(format!(
                    "{} / {}",
                    fmt_duration(self.sim_elapsed_s),
                    fmt_duration(total)
                ))
                .on_hover_text("Elapsed / total estimated print time");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button(format!("{} Close", icons::REMOVE))
                        .on_hover_text("Close (Esc)")
                        .clicked()
                    {
                        exit = true;
                    }
                });
            });
            ui.add_space(4.0);
        });
        if exit {
            self.exit_simulator();
        }
    }

    /// Apply a finished hollow to its object (by stable id; ignored if the object is gone).
    fn apply_hollow(&mut self, done: HollowDone) {
        let Some(idx) = self.objects.iter().position(|o| o.id == done.req.id) else {
            return;
        };
        match done.shell {
            Some(shell) => {
                self.objects[idx].hollow_shell = Some(Arc::new(shell));
                // A scale change since the request makes the wall wrong → the rebuild stale-drop will
                // catch it (key holds the request's scale).
                self.objects[idx].hollow_key = Some((done.req.scale, done.req.wall));
                self.needs_rebuild = true;
                if done.req.report {
                    self.status = if done.under_resolved {
                        format!(
                            "Hollowed (wall {:.1} mm) · {} inner shell under-resolved at this size (outer surface unchanged).",
                            done.req.wall, icons::WARN
                        )
                    } else {
                        format!("Hollowed (wall {:.1} mm).", done.req.wall)
                    };
                }
            }
            None => {
                self.objects[idx].hollow_shell = None;
                self.objects[idx].hollow_key = None;
                if done.req.report {
                    self.status = format!("Too thin to hollow at a {:.1} mm wall.", done.req.wall);
                }
            }
        }
    }

    /// True if a hollow is queued or running for the object with this stable id.
    fn hollow_pending(&self, id: u64) -> bool {
        self.hollow_active.as_ref().is_some_and(|a| a.req.id == id)
            || self.hollow_queue.iter().any(|r| r.id == id)
    }

    /// Drop any queued/in-flight hollow for this object so a late result can't re-apply
    /// (solidified, or the mesh was replaced by a repair). The worker isn't killed — its send
    /// simply has no receiver.
    fn cancel_hollow(&mut self, id: u64) {
        self.hollow_queue.retain(|r| r.id != id);
        if self.hollow_active.as_ref().is_some_and(|a| a.req.id == id) {
            self.hollow_active = None; // abandon the worker; its result is dropped
        }
        self.pump_hollow_queue();
    }

    fn solidify_object(&mut self, idx: usize) {
        let Some(id) = self.objects.get(idx).map(|o| o.id) else {
            return;
        };
        self.cancel_hollow(id);
        if let Some(obj) = self.objects.get_mut(idx) {
            obj.hollow_shell = None;
            obj.hollow_key = None;
            self.needs_rebuild = true;
            self.status = "Solid (hollow removed).".to_string();
        }
    }

    /// A click in drain-placement mode: remove a hole the ray hits, else add one on the selected
    /// object's outer surface (along the inward normal, auto-deep enough to reach the cavity).
    fn place_or_remove_drain(&mut self, o: Vec3, d: Vec3) {
        let Some(sel) = self.selected else {
            self.status = "Select an object first, then place drain holes.".to_string();
            return;
        };
        let Some(obj) = self.objects.get(sel) else {
            return;
        };
        let t = obj.transform();
        // Owned snapshots so the immutable borrow of `obj` ends before we mutate the object below.
        let hole_surfs: Vec<(Vec3, f32)> = obj
            .drain_holes
            .iter()
            .map(|h| (t.transform_point3(h.point), h.radius_mm))
            .collect();
        // Depth is auto-derived so the channel always breaks into the cavity — which means sizing it
        // for the *thickest* the wall can be, not the number the user typed (see `wall_spread`).
        let wall = obj.hollow_key.map(|k| k.1).unwrap_or(0.0) * wall_spread(obj.scale_pct);
        let tris = obj.world_tris(t);

        // 1) Removal: the click landed near an existing hole's surface point.
        let mut remove: Option<(f32, usize)> = None;
        for (i, (ps, r)) in hole_surfs.iter().enumerate() {
            let along = (*ps - o).dot(d);
            if along <= 0.0 {
                continue;
            }
            let dist = (*ps - (o + d * along)).length();
            if dist <= (r * 1.5).max(1.0) && remove.is_none_or(|(bt, _)| along < bt) {
                remove = Some((along, i));
            }
        }
        if let Some((_, i)) = remove {
            self.objects[sel].drain_holes.remove(i);
            self.needs_rebuild = true;
            self.status = "Removed drain hole.".to_string();
            return;
        }

        // 2) Add: ray vs the outer surface.
        let Some((hit, n, _)) = ray_mesh_hit(o, d, &tris) else {
            self.status = "Click the model surface to place a drain hole.".to_string();
            return;
        };
        let outward = if n.dot(d) < 0.0 { n } else { -n };
        let inv = t.inverse();
        let hole = DrainHoleLocal {
            point: inv.transform_point3(hit),
            dir: inv.transform_vector3(-outward).normalize_or_zero(),
            radius_mm: (self.drain_diameter_mm * 0.5).max(0.1),
            length_mm: wall + DRAIN_PENETRATION_MM,
        };
        self.objects[sel].drain_holes.push(hole);
        self.needs_rebuild = true;
        self.status = format!("Added drain hole ({:.1} mm).", self.drain_diameter_mm);
    }

    /// Lay all objects out in a grid on the plate so they don't stack.
    fn arrange(&mut self) {
        // Only lay out unlocked objects; locked ones stay exactly where the user pinned them.
        let movable: Vec<usize> = self
            .objects
            .iter()
            .enumerate()
            .filter(|(_, o)| !o.locked)
            .map(|(i, _)| i)
            .collect();
        let n = movable.len();
        if n == 0 {
            return;
        }
        let (bx, by) = self
            .current_printer()
            .map(|p| {
                let b = p.build_size();
                (b.0, b.1)
            })
            .unwrap_or((100.0, 100.0));
        let cols = (n as f32).sqrt().ceil().max(1.0) as usize;
        let rows = n.div_ceil(cols);
        let cw = bx / cols as f32;
        let ch = by / rows as f32;
        for (slot, &i) in movable.iter().enumerate() {
            self.objects[i].pos[0] = cw * ((slot % cols) as f32 + 0.5);
            self.objects[i].pos[1] = ch * ((slot / cols) as f32 + 0.5);
        }
        self.needs_rebuild = true;
    }

    /// Auto-orient object `idx` to minimize the surface area needing support (the same overhang
    /// criterion the generator uses, so it directly reduces the support count). Replaces the
    /// object's rotation; `rebuild`'s tilt-detection then invalidates + regenerates any supports for
    /// the new pose. Synchronous — fast for typical models; a brief hitch only on huge meshes at the
    /// Thorough tier (backgrounding is the noted follow-up). Precision from `Settings.orient_quality`.
    fn auto_orient(&mut self, idx: usize) {
        let Some(o) = self.objects.get(idx) else {
            return;
        };
        if o.mesh.is_empty() {
            self.status = "Object has no geometry to orient.".to_string();
            return;
        }
        let overhang = o.support_cfg.overhang_angle_deg;
        let cur = o.rot;
        let quality = self.settings.orient_quality;
        // Orient the mesh **as scaled**: scale is applied before rotation, so under a non-uniform
        // scale the face normals (and therefore which faces overhang) differ from the raw mesh's —
        // orienting the unscaled model would optimize a shape that isn't on the plate. It also
        // makes the reported areas true mm² instead of local units.
        let scaled;
        let mesh = if o.non_uniform_scale() {
            scaled = o.mesh.transformed(&Mat4::from_scale(o.scale_vec()));
            &scaled
        } else {
            &o.mesh
        };
        match oni_geo::best_orientation(mesh, overhang, cur, quality) {
            Some(res) => {
                self.objects[idx].rot = res.euler_deg;
                self.needs_rebuild = true;
                let (before, after) = (res.overhang_area_before, res.overhang_area_after);
                let pct = if before > 1e-3 {
                    ((1.0 - after / before) * 100.0).max(0.0)
                } else {
                    0.0
                };
                self.status = format!(
                    "Auto-oriented · overhang area {before:.0} → {after:.0} mm² (−{pct:.0}%).",
                );
            }
            None => self.status = "Couldn't orient this object.".to_string(),
        }
    }

    /// Record a transform change made by a pointer drag: shown through the moving layer, with the
    /// full rebuild deferred to the end of the drag.
    fn mark_live_transform(&mut self) {
        self.live_xform = true;
        self.live_dirty = true;
    }

    /// A live drag is in progress: a transform drag was marked and a pointer drag (gizmo or a
    /// dragged numeric field) is still held.
    fn live_drag_active(&self) -> bool {
        self.live_xform
            && (matches!(
                self.drag_mode,
                DragMode::GizmoTranslate { .. }
                    | DragMode::GizmoScale { .. }
                    | DragMode::GizmoRotate { .. }
            ) || self.egui_ctx.dragged_id().is_some())
    }

    /// Per-frame scene upkeep: end a finished live drag with one full rebuild, refresh the moving
    /// layer's transform during one, and otherwise rebuild when something asked for it.
    fn update_scene(&mut self) {
        if !self.live_drag_active() && (self.live_xform || self.drag_layer.is_some()) {
            self.live_xform = false;
            self.live_dirty = false;
            if self.drag_layer.take().is_some() {
                self.drag_delta = Mat4::IDENTITY;
                self.needs_rebuild = true;
            }
        }
        if std::mem::take(&mut self.live_dirty) && !self.needs_rebuild {
            // The fast path: one placement for the dragged object, no scene or slicer work. Falls
            // back to a rebuild (which builds the layer) when there is no valid layer yet.
            let target = self.drag_layer.as_ref().and_then(|l| {
                let i = self.objects.iter().position(|o| o.id == l.id)?;
                (self.selected == Some(i)).then_some((i, l.t0))
            });
            match target {
                Some((i, t0)) => self.drag_delta = self.objects[i].transform() * t0.inverse(),
                None => self.needs_rebuild = true,
            }
        }
        if self.needs_rebuild {
            self.rebuild();
        }
    }

    /// Recompute object AABBs, the viewport scene, and the slicer/preview from current objects.
    fn rebuild(&mut self) {
        self.needs_rebuild = false;
        let Some(printer) = self.current_printer() else {
            return;
        };
        // React to placement changes: a plain move or Z-spin keeps supports/rafts (rigidly transformed
        // to follow the model); a tilt (X/Y rotation) or scale invalidates them → debounced auto-regen.
        let now = self.egui_ctx.input(|i| i.time);
        // Print-resolution islands describe the file that was written; any edit to the scene makes
        // them stale, so they clear the moment the signature moves. (The per-object voxel markers
        // below have their own `preflight_key`; this is the whole-plate equivalent.)
        if self.last_scan.is_some() && self.scene_signature() != self.last_scan_sig {
            self.last_scan = None;
        }
        let mut rehollow: Vec<(u64, f32)> = Vec::new();
        for o in self.objects.iter_mut() {
            let cur = o.xform_key();
            let moved = cur != o.prev_xform;
            o.prev_xform = cur;

            // Drop trap markers the moment the geometry they were found on changes (move, re-hollow,
            // drain edit) — a magenta box floating off its void would mislead. A re-check re-runs them.
            if (!o.traps.is_empty() || !o.cups.is_empty() || !o.islands.is_empty())
                && o.preflight_key != Some(o.preflight_key())
            {
                o.traps.clear();
                o.cups.clear();
                o.islands.clear();
                o.preflight_key = None;
            }

            if o.supports.is_some() {
                let built = o.support_xform.unwrap_or(cur);
                if built != cur {
                    let tilt_or_scale = built.0[0] != cur.0[0]
                        || built.0[1] != cur.0[1]
                        || built
                            .1
                            .iter()
                            .zip(&cur.1)
                            .any(|(a, b)| (a - b).abs() > 1e-4);
                    if tilt_or_scale {
                        // Overhangs/spacing changed → invalidate now, regenerate once it settles.
                        o.supports = None;
                        o.support_xform = None;
                        o.support_xform_mat = None;
                        o.support_lift_mm = 0.0;
                        o.support_regen = true;
                        self.support_regen_at = Some(now + SUPPORT_REGEN_DEBOUNCE);
                    } else {
                        // Pure move and/or Z-spin → rigidly transform the world-space supports to follow.
                        let t1 = o.transform();
                        if let (Some(t0), Some(sup)) = (o.support_xform_mat, o.supports.as_mut()) {
                            // Copy-on-write: an undo snapshot sharing the old structure keeps it.
                            transform_supports(Arc::make_mut(sup), t1 * t0.inverse());
                        }
                        o.support_xform = Some(cur);
                        o.support_xform_mat = Some(t1);
                    }
                }
            } else if o.support_regen && moved {
                // Keep deferring the regen while a tilt/scale is still being adjusted.
                self.support_regen_at = Some(now + SUPPORT_REGEN_DEBOUNCE);
            }

            // The hollow shell is local (follows move/rotate/lift) but a scale change distorts its wall;
            // re-hollow at the same wall (backgrounded) instead of just going solid.
            if o.hollow_shell.is_some() && o.hollow_key.map(|k| k.0) != Some(o.scale_pct) {
                let wall = o.hollow_key.map(|k| k.1).unwrap_or(1.9);
                // Channel depth is derived from the wall, not chosen by the user, so it has to
                // track a scale change too: stretching an axis thickens the wall there (see
                // `wall_spread`) and a channel cut for the old figure would now stop inside it —
                // a hole that no longer drains, which is the failure drilling it was meant to fix.
                let depth = wall * wall_spread(o.scale_pct) + DRAIN_PENETRATION_MM;
                for h in o.drain_holes.iter_mut() {
                    h.length_mm = depth;
                }
                rehollow.push((o.id, wall));
                o.hollow_shell = None;
                o.hollow_key = None;
            }
        }
        for (id, wall) in rehollow {
            if let Some(idx) = self.objects.iter().position(|o| o.id == id) {
                self.enqueue_hollow(idx, wall, false);
            }
        }
        // Keep the browser index valid — a stale-clear, re-check, or a newly-placed support/vent can
        // shrink the list. The index belongs to the *focused topic*, so it must be measured against
        // that topic's findings, not the unified set.
        let focused_len = self.preflight_topic.map(|t| self.topic_points(t).len());
        match focused_len {
            // Topic emptied out entirely — the user fixed everything here, so drop back to the
            // overview rather than stranding them in a step with nothing in it.
            Some(0) => {
                self.preflight_topic = None;
                self.selected_attention = None;
            }
            Some(n) if self.selected_attention.is_some_and(|i| i >= n) => {
                self.selected_attention = None;
            }
            None if self.selected_attention.is_some() => self.selected_attention = None,
            _ => {}
        }
        // One placement per object, shared by everything below (all `Arc` clones, no mesh copies).
        let slice_models: Vec<PositionedModel> = self
            .objects
            .iter()
            .map(|o| o.positioned_for_slice())
            .collect();
        // The drawn models carry the hollow shell (so the layer clip reveals interior walls) but not
        // the supports, which `add_supports_to_scene` draws in their own colours.
        let models: Vec<PositionedModel> = slice_models
            .iter()
            .map(|m| PositionedModel {
                supports: None,
                drain_holes: Vec::new(),
                ..m.clone()
            })
            .collect();
        // AABBs/over-height use the outer mesh only (world_aabb ignores the shell).
        self.object_aabbs = models
            .iter()
            .map(|m| {
                m.world_aabb()
                    .unwrap_or_else(|| Aabb::from_point(Vec3::ZERO))
            })
            .collect();
        let build = printer.build_size();
        self.over_height = self.object_aabbs.iter().any(|bb| bb.max.z > build.2 + 1e-3);
        // Tint broken meshes (holes, non-manifold edges, flipped normals) dark red on the plate —
        // the same predicate as the object-list ⚠, so the two signals never disagree. Slivers and
        // duplicate faces deliberately don't flag (see `MeshHealth::is_clean`).
        let unhealthy: Vec<bool> = self.objects.iter().map(|o| !o.health.is_clean()).collect();
        // A live drag moves one object: its geometry goes to the scene's moving layer, which the
        // viewport transforms per frame instead of this function running again (see `DragLayer`).
        let moving = if self.live_drag_active() {
            self.selected.filter(|&i| i < self.objects.len())
        } else {
            None
        };
        self.drag_layer = moving.map(|i| DragLayer {
            id: self.objects[i].id,
            t0: slice_models[i].transform,
        });
        self.drag_delta = Mat4::IDENTITY;
        let mut scene = scene_from_models(
            &models,
            self.selected,
            &unhealthy,
            build,
            self.over_height,
            moving,
        );
        // Whole-column hover/selection tints apply only while the edit tool is live (mirrors the
        // marker gating below).
        let (edit_obj, hovered, selected_col) = if self.support_edit_active() {
            (self.selected, self.hovered_support, self.selected_support)
        } else {
            (None, None, None)
        };
        // Support/raft geometry is skippable (the "Show supports" toggle) so a support forest can't
        // hide the model or the trap/drain markers — but always drawn while editing supports, so
        // you can see what you're editing.
        if self.settings.show_supports || self.support_edit_active() {
            add_supports_to_scene(
                &mut scene,
                &self.objects,
                edit_obj,
                hovered,
                selected_col,
                moving,
            );
        }
        add_drain_markers_to_scene(&mut scene, &self.objects, moving);
        add_defect_markers_to_scene(&mut scene, &self.objects, moving);
        // While a pre-flight topic is focused the viewport shows **only that topic**. Sifting one
        // critical island out of twenty-six amber overhangs is exactly the problem the focused steps
        // exist to remove, and leaving every marker drawn would put it straight back.
        let topic = self.preflight_topic;
        let show = |t: PreflightTopic| topic.is_none_or(|f| f == t);
        add_trap_markers_to_scene(
            &mut scene,
            &self.objects,
            show(PreflightTopic::Traps),
            show(PreflightTopic::Cups),
            moving,
        );
        let mut attn: Vec<AttentionPoint> = match topic {
            Some(t @ (PreflightTopic::Islands | PreflightTopic::Overhangs)) => self.topic_points(t),
            // A cavity topic is focused: its wireframe is the marker, so no balls at all.
            Some(_) => Vec::new(),
            None => self.attention_points(),
        };
        let mut highlighted = self.selected_attention;
        if moving.is_some() {
            // The dragged object's markers are stale until the drag ends; filtering shifts the
            // indices, so nothing is highlighted for that short while either.
            attn.retain(|a| Some(a.object) != moving);
            highlighted = None;
        }
        add_attention_markers_to_scene(&mut scene, &attn, highlighted);
        // Cache the selected object's world triangles while editing supports, so the per-frame
        // hover pick tests occlusion without re-transforming the whole mesh on every mouse move.
        self.edit_pick_tris = if self.support_edit_active() {
            self.selected
                .and_then(|s| self.objects.get(s))
                .map(|obj| obj.world_tris(obj.transform()))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if self.support_edit_active() {
            if let Some(s) = self.selected {
                add_support_edit_markers(&mut scene, self.objects.get(s), self.selected_support);
            }
        }
        // Transform gizmos live only in the Layout stage (so Prepare/Export can't move the model),
        // and never on a locked object (its whole point is that it can't be transformed).
        if self.tab == Tab::Layout && !self.selected_locked() {
            if let Some(aabb) = self.selected.and_then(|s| self.object_aabbs.get(s)) {
                let lines = gizmo_lines(self.gizmo_mode, aabb);
                // The gizmo rides along with the object it's dragging.
                if moving.is_some() {
                    scene.moving_lines.extend(lines);
                } else {
                    scene.grid.extend(lines);
                }
            }
        }
        self.scene_upload = Some(scene);

        if models.is_empty() {
            self.slicer = None;
            self.preview_params = None;
            self.plate_volume_mm3 = 0.0;
            self.layer_count = 0;
            self.clip_lo = 0;
            self.clip_hi = 0;
            self.texture = None;
        } else {
            let slicer = MultiSlicer::new(&slice_models);
            self.plate_volume_mm3 = slice_models.iter().map(|m| m.cured_volume_mm3()).sum();
            let settings = self.settings_from_ui();
            self.layer_height_um = settings.layer_height_um.max(1);
            let full = build_params(&printer, &settings);
            let (_zmin, zmax) = slicer.z_extent_mm();
            let count = if zmax <= 0.0 {
                0
            } else {
                (zmax / full.layer_height_mm()).ceil() as u32
            };
            let prev_count = self.layer_count;
            self.layer_count = count;
            // Reset the clip band to "show everything" whenever the layer count changes (model or
            // settings edited); otherwise keep the user's current cut.
            if count != prev_count {
                self.clip_lo = 0;
                self.clip_hi = count;
            } else {
                self.clip_lo = self.clip_lo.min(count);
                self.clip_hi = self.clip_hi.clamp(self.clip_lo, count);
            }
            let q = self.settings.preview_quality;
            let mut preview = downscale_params(full, q.max_px());
            preview.antialias = q.antialias();
            self.preview_params = Some(preview);
            self.slicer = Some(slicer);
            self.preview_dirty = true;
            self.cap_idx = None; // force the 3D cross-section cap to re-slice
        }
    }

    /// Draw the right-edge two-handle layer-range slider over the viewport.
    /// Right-edge layer slider. `single` = just the top (`clip_hi`) handle for the 2D mask; otherwise
    /// the two-handle range that clips the 3D view.
    fn draw_clip_slider(&self, ui: &egui::Ui, rect: egui::Rect, single: bool) {
        if self.layer_count == 0 {
            return;
        }
        let max = self.layer_count;
        let (top, bottom, cx) = clip_track(rect);
        let p = ui.painter_at(rect);

        // Track.
        let track =
            egui::Rect::from_min_max(egui::pos2(cx - 3.0, top), egui::pos2(cx + 3.0, bottom));
        p.rect_filled(track, 3.0, egui::Color32::from_black_alpha(150));
        p.rect_stroke(
            track,
            3.0,
            egui::Stroke::new(1.0, egui::Color32::from_gray(80)),
            egui::StrokeKind::Middle,
        );

        let y_hi = clip_val_to_y(self.clip_hi, max, top, bottom);
        let y_lo = clip_val_to_y(self.clip_lo, max, top, bottom);
        if !single {
            // Active (visible) band between the two handles.
            let band =
                egui::Rect::from_min_max(egui::pos2(cx - 3.0, y_hi), egui::pos2(cx + 3.0, y_lo));
            p.rect_filled(band, 3.0, egui::Color32::from_rgb(86, 152, 235));
        }

        let dragging = matches!(self.drag_mode, DragMode::ClipHandle { .. });
        let face = if dragging {
            egui::Color32::from_rgb(120, 180, 255)
        } else {
            egui::Color32::from_gray(235)
        };
        // In single mode only the top (active-layer) handle; in range mode both.
        let handles: &[(f32, u32)] = if single {
            &[(y_hi, self.clip_hi)]
        } else {
            &[(y_hi, self.clip_hi), (y_lo, self.clip_lo)]
        };
        for &(y, label) in handles {
            p.circle(
                egui::pos2(cx, y),
                6.5,
                face,
                egui::Stroke::new(1.5, egui::Color32::from_gray(30)),
            );
            let text = if single {
                format!("{label} / {max}")
            } else {
                label.to_string()
            };
            p.text(
                egui::pos2(cx - 12.0, y),
                egui::Align2::RIGHT_CENTER,
                text,
                egui::FontId::proportional(11.0),
                egui::Color32::from_gray(220),
            );
        }
    }

    /// The 3D solid workspace: orbit/pan/gizmos, range clip slider, and the rendered viewport.
    fn workspace_3d(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        frame: &mut eframe::Frame,
        rect: egui::Rect,
        response: &egui::Response,
    ) {
        // Computed before `vp` borrows `self.viewport` (a whole-`&self` call can't run while it's held).
        let sim_model = self.sim_model_matrix();
        let drain_tool = self.drain_tool_active();
        let support_edit = self.support_edit_active();
        let selected_locked = self.selected_locked();
        // `None` = orbit the rig's own target (the plate centre), i.e. the original behaviour.
        // Suppressed in the simulator, where the subject is the plate and the part hanging off it,
        // not one object.
        let orbit_pivot = (self.settings.orbit_around_selection && !self.sim_active)
            .then(|| {
                self.selected
                    .and_then(|i| self.object_aabbs.get(i))
                    .map(|bb| bb.center())
            })
            .flatten();
        let Some(vp) = self.viewport.as_mut() else {
            ui.centered_and_justified(|ui| {
                ui.weak("3D viewport unavailable (wgpu backend not active).");
            });
            return;
        };
        let ppp = ctx.pixels_per_point();
        let w = ((rect.width() * ppp) as u32).max(1);
        let h = ((rect.height() * ppp) as u32).max(1);
        let aspect = w as f32 / h as f32;

        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.cam.distance = (self.cam.distance * (1.0 - scroll * 0.002)).clamp(5.0, 8000.0);
            }
        }

        // Right-drag pans the scene. A latch keeps panning going even if the cursor leaves mid-drag.
        let (sec_down, sec_pressed, pdelta) = ui.input(|i| {
            (
                i.pointer.secondary_down(),
                i.pointer.button_pressed(egui::PointerButton::Secondary),
                i.pointer.delta(),
            )
        });
        if sec_pressed && response.contains_pointer() {
            self.panning = true;
        }
        if !sec_down {
            self.panning = false;
        }
        if self.panning && pdelta != egui::Vec2::ZERO {
            let world_per_pt =
                2.0 * self.cam.distance * 22.5f32.to_radians().tan() / rect.height().max(1.0);
            let (right, up) = self.cam.basis();
            self.cam.target += (-pdelta.x * right + pdelta.y * up) * world_per_pt;
        }

        // Click selects the object under the cursor, or deselects on blank space.
        // Tool clicks are deferred (they need `&mut self`, but `vp` borrows `self.viewport` here).
        let mut drain_click: Option<(Vec3, Vec3)> = None;
        let mut support_click: Option<(Vec3, Vec3)> = None;
        if response.clicked() && !self.sim_active {
            if let Some(pp) = response.interact_pointer_pos() {
                if let Some(top) = clip_handle_hit(
                    rect,
                    pp,
                    self.clip_lo,
                    self.clip_hi,
                    self.layer_count,
                    false,
                ) {
                    set_clip_from_y(
                        &mut self.clip_lo,
                        &mut self.clip_hi,
                        self.layer_count,
                        top,
                        pp.y,
                        rect,
                    );
                } else if drain_tool {
                    // Drain-hole tool: add on the surface / remove an existing hole. (Drag still orbits.)
                    drain_click = Some(pointer_ray(&self.cam, rect, pp, aspect));
                } else if support_edit {
                    // Edit-supports tool: select a marker / add a manual support. (Drag still orbits.)
                    support_click = Some(pointer_ray(&self.cam, rect, pp, aspect));
                } else {
                    let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                    // A click on the (Layout-only) gizmo shouldn't change the selection.
                    let on_gizmo = self.tab == Tab::Layout
                        && !selected_locked
                        && self
                            .selected
                            .and_then(|s| self.object_aabbs.get(s))
                            .is_some_and(|aabb| {
                                let (origin, len) = gizmo_geom(aabb);
                                match self.gizmo_mode {
                                    GizmoMode::Rotate => {
                                        pick_gizmo_ring(origin, len, o, d).is_some()
                                    }
                                    _ => pick_gizmo_axis(origin, len, o, d).is_some(),
                                }
                            });
                    if !on_gizmo {
                        self.selected = pick_object(&self.object_aabbs, o, d);
                        self.needs_rebuild = true;
                    }
                }
            }
        }

        // Edit-supports hover: light the whole column under the cursor blue so it's obvious what
        // a click will select. Recomputed every frame the pointer is over the viewport; a rebuild
        // fires only when the hovered column actually *changes* (same cost class as one gizmo-drag
        // frame). Occlusion uses the cached edit tris, so columns behind the model don't glow.
        if support_edit && !self.sim_active && matches!(self.drag_mode, DragMode::None) {
            let hovered = response
                .hover_pos()
                .filter(|_| !response.dragged())
                .and_then(|pp| {
                    let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                    let sup = self
                        .selected
                        .and_then(|s| self.objects.get(s))
                        .and_then(|ob| ob.supports.as_ref())?;
                    let occlusion = ray_mesh_hit(o, d, &self.edit_pick_tris)
                        .map(|(_, _, t)| t + SUPPORT_PICK_MM)
                        .unwrap_or(f32::INFINITY);
                    pick_support_column(o, d, sup, occlusion).map(|(_, i)| i)
                });
            if hovered != self.hovered_support {
                self.hovered_support = hovered;
                self.needs_rebuild = true;
            }
            if hovered.is_some() {
                response.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }

        // Gizmo-only manipulation: in the Layout stage, a LEFT drag that grabs a gizmo arm moves/rotates/
        // scales the selection; anything else (object body or empty space) orbits — so the model never
        // moves by accident. Outside Layout there are no gizmos, so every left-drag orbits.
        // (Right-drag is panning, handled above.)
        if response.drag_started_by(egui::PointerButton::Primary) {
            self.drag_mode = DragMode::Orbit;
            // During simulation the viewport only orbits/pans (the transport bar drives the layers).
            if let Some(pp) = response.interact_pointer_pos().filter(|_| !self.sim_active) {
                if let Some(top) = clip_handle_hit(
                    rect,
                    pp,
                    self.clip_lo,
                    self.clip_hi,
                    self.layer_count,
                    false,
                ) {
                    self.drag_mode = DragMode::ClipHandle { top };
                    set_clip_from_y(
                        &mut self.clip_lo,
                        &mut self.clip_hi,
                        self.layer_count,
                        top,
                        pp.y,
                        rect,
                    );
                } else if self.tab == Tab::Layout && !selected_locked {
                    let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                    if let Some(s) = self.selected {
                        if let Some(aabb) = self.object_aabbs.get(s) {
                            let (origin, len) = gizmo_geom(aabb);
                            let gizmo = match self.gizmo_mode {
                                GizmoMode::Translate => {
                                    pick_gizmo_axis(origin, len, o, d).map(|(axis, sp)| {
                                        DragMode::GizmoTranslate {
                                            axis,
                                            s_grab: sp,
                                            pos_grab: self.objects[s].pos,
                                            origin,
                                        }
                                    })
                                }
                                GizmoMode::Scale => {
                                    pick_gizmo_axis(origin, len, o, d).map(|(axis, sp)| {
                                        DragMode::GizmoScale {
                                            axis,
                                            s_grab: sp,
                                            scale_grab: self.objects[s].scale_pct,
                                            origin,
                                        }
                                    })
                                }
                                GizmoMode::Rotate => {
                                    pick_gizmo_ring(origin, len, o, d).map(|(axis, angle)| {
                                        DragMode::GizmoRotate {
                                            axis,
                                            origin,
                                            last_angle: angle,
                                        }
                                    })
                                }
                            };
                            if let Some(m) = gizmo {
                                self.drag_mode = m;
                            }
                        }
                    }
                }
            }
        }

        if response.dragged_by(egui::PointerButton::Primary) {
            match self.drag_mode {
                DragMode::Orbit => {
                    let dd = response.drag_delta();
                    let (yaw0, pitch0, target0) = (self.cam.yaw, self.cam.pitch, self.cam.target);
                    self.cam.yaw -= dd.x * 0.01;
                    let s = if self.settings.invert_orbit_y {
                        1.0
                    } else {
                        -1.0
                    };
                    self.cam.pitch = (self.cam.pitch + s * dd.y * 0.01).clamp(-1.4, 1.4);

                    // Orbit about the selected object rather than the rig's target. Rather than
                    // moving `target` onto the object — which would re-aim the camera and undo any
                    // pan the moment you started dragging — the *whole rig* is rotated about the
                    // pivot: swing `target` around it by the same rotation the eye just took, so
                    // the pivot stays nailed to its pixel and everything else revolves around it.
                    // With no selection the pivot is `target` and this is exactly a no-op.
                    if let Some(pivot) = orbit_pivot {
                        let r = orbit_rotation(yaw0, pitch0, self.cam.yaw, self.cam.pitch);
                        self.cam.target = pivot + r * (target0 - pivot);
                    }
                }
                DragMode::GizmoTranslate {
                    axis,
                    s_grab,
                    pos_grab,
                    origin,
                } => {
                    if let Some(pp) = response.interact_pointer_pos() {
                        let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                        let u = [Vec3::X, Vec3::Y, Vec3::Z][axis];
                        if let Some((s, _, _)) = closest_axis_param(origin, u, o, d) {
                            if let Some(obj) = self.selected.and_then(|i| self.objects.get_mut(i)) {
                                obj.pos[axis] = pos_grab[axis] + (s - s_grab);
                                // `vp` holds `self.viewport`, so the fields, not `mark_live_transform()`.
                                (self.live_xform, self.live_dirty) = (true, true);
                            }
                        }
                    }
                }
                DragMode::GizmoScale {
                    axis,
                    s_grab,
                    scale_grab,
                    origin,
                } => {
                    if let Some(pp) = response.interact_pointer_pos() {
                        let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                        let u = [Vec3::X, Vec3::Y, Vec3::Z][axis];
                        if let Some((s, _, _)) = closest_axis_param(origin, u, o, d) {
                            if s_grab.abs() > 1e-3 {
                                if let Some(obj) =
                                    self.selected.and_then(|i| self.objects.get_mut(i))
                                {
                                    // Locked: the dragged arm scales all three axes together (the
                                    // old behaviour). Unlocked: only the arm you grabbed moves, so
                                    // the gizmo stretches one dimension.
                                    let ratio = s / s_grab;
                                    for (i, v) in obj.scale_pct.iter_mut().enumerate() {
                                        if obj.scale_locked || i == axis {
                                            *v =
                                                (scale_grab[i] * ratio).clamp(SCALE_MIN, SCALE_MAX);
                                        }
                                    }
                                    // `vp` holds `self.viewport`, so the fields, not `mark_live_transform()`.
                                    (self.live_xform, self.live_dirty) = (true, true);
                                }
                            }
                        }
                    }
                }
                DragMode::GizmoRotate {
                    axis,
                    origin,
                    last_angle,
                } => {
                    if let Some(pp) = response.interact_pointer_pos() {
                        let (o, d) = pointer_ray(&self.cam, rect, pp, aspect);
                        if let Some(angle) = ray_ring_angle(origin, axis, o, d) {
                            let delta = wrap_angle(angle - last_angle).to_degrees();
                            if let Some(obj) = self.selected.and_then(|i| self.objects.get_mut(i)) {
                                obj.rot[axis] += delta;
                                // `vp` holds `self.viewport`, so the fields, not `mark_live_transform()`.
                                (self.live_xform, self.live_dirty) = (true, true);
                            }
                            self.drag_mode = DragMode::GizmoRotate {
                                axis,
                                origin,
                                last_angle: angle,
                            };
                        }
                    }
                }
                DragMode::ClipHandle { top } => {
                    if let Some(pp) = response.interact_pointer_pos() {
                        set_clip_from_y(
                            &mut self.clip_lo,
                            &mut self.clip_hi,
                            self.layer_count,
                            top,
                            pp.y,
                            rect,
                        );
                    }
                }
                DragMode::None => {}
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            self.drag_mode = DragMode::None;
        }

        if let Some(scene) = self.scene_upload.take() {
            vp.set_scene(&scene);
        }
        let clip_z = if self.layer_count == 0 {
            (f32::MIN, f32::MAX)
        } else {
            let lh = self.layer_height_um as f32 / 1000.0;
            // In the simulator the clip floor drops below the plate slab (world_z ∈ [−2, 0]) so the
            // plate always shows; the printed layers live at z ≥ 0, so the reveal is unaffected.
            let lo = if self.sim_active {
                -10.0
            } else {
                self.clip_lo as f32 * lh
            };
            (lo, self.clip_hi as f32 * lh)
        };
        let uniforms = self.cam.uniforms(aspect, clip_z, sim_model);
        let moving_uniforms = uniforms.with_object(self.drag_delta);

        // Cap the top cut with the rasterized cross-section so the cut reads as solid (matches 2D).
        // Re-slice only when the cut layer changes; otherwise the stored cap is just redrawn.
        // No cap mid-drag: it comes from the slicer, which is only rebuilt once the drag ends, so it
        // would show the dragged object's cross-section where it started.
        let cut = self.layer_count > 0
            && self.clip_hi < self.layer_count
            && !self.objects.is_empty()
            && self.drag_layer.is_none();
        if cut {
            let idx = self.clip_hi.saturating_sub(1).min(self.layer_count - 1);
            if self.cap_idx != Some(idx) {
                if let (Some(slicer), Some(params)) = (&self.slicer, &self.preview_params) {
                    let mut p = *params;
                    p.mirror = Mirror::None; // 3D cap is world space, not LCD-mirrored
                    if let Ok(layer) = slicer.slice_layer(idx, &p) {
                        let (bw, bh) = p.build_size_mm();
                        let z = self.clip_hi as f32 * self.layer_height_um as f32 / 1000.0;
                        vp.set_cap(
                            layer.bitmap.width,
                            layer.bitmap.height,
                            &layer.bitmap.pixels,
                            [0.0, 0.0, bw, bh],
                            z,
                        );
                        self.cap_idx = Some(idx);
                    }
                }
            }
        } else {
            vp.clear_cap();
            self.cap_idx = None;
        }

        if let Some(rs) = frame.wgpu_render_state() {
            let mut renderer = rs.renderer.write();
            if let Some(id) = vp.render(&mut renderer, w, h, uniforms, moving_uniforms) {
                drop(renderer);
                ui.painter().image(
                    id,
                    rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
            }
        }

        // `vp`'s borrow has ended — now safe to take the full `&mut self` for tool clicks.
        if let Some((o, d)) = drain_click {
            self.place_or_remove_drain(o, d);
        }
        if let Some((o, d)) = support_click {
            self.support_edit_click(o, d);
        }

        // The simulator's transport scrubber replaces the manual clip slider while it's open.
        if !self.sim_active {
            self.draw_clip_slider(ui, rect, false);
        }
    }

    /// The 2D mask workspace: a full-size raster of the active (cut) layer + a single-handle slider.
    fn workspace_2d(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        rect: egui::Rect,
        response: &egui::Response,
    ) {
        if self.layer_count == 0 {
            ui.painter_at(rect).text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Add a model to preview layers.",
                egui::FontId::proportional(16.0),
                egui::Color32::from_gray(150),
            );
            return;
        }

        // Single-handle slider: grab/drag the active layer (latched via DragMode::ClipHandle).
        if response.clicked() {
            if let Some(pp) = response.interact_pointer_pos() {
                if clip_handle_hit(rect, pp, self.clip_lo, self.clip_hi, self.layer_count, true)
                    .is_some()
                {
                    set_clip_from_y(
                        &mut self.clip_lo,
                        &mut self.clip_hi,
                        self.layer_count,
                        true,
                        pp.y,
                        rect,
                    );
                    self.preview_dirty = true;
                }
            }
        }
        if response.drag_started_by(egui::PointerButton::Primary) {
            self.drag_mode = DragMode::None;
            if let Some(pp) = response.interact_pointer_pos() {
                if clip_handle_hit(rect, pp, self.clip_lo, self.clip_hi, self.layer_count, true)
                    .is_some()
                {
                    self.drag_mode = DragMode::ClipHandle { top: true };
                    set_clip_from_y(
                        &mut self.clip_lo,
                        &mut self.clip_hi,
                        self.layer_count,
                        true,
                        pp.y,
                        rect,
                    );
                    self.preview_dirty = true;
                }
            }
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            if let DragMode::ClipHandle { top } = self.drag_mode {
                if let Some(pp) = response.interact_pointer_pos() {
                    set_clip_from_y(
                        &mut self.clip_lo,
                        &mut self.clip_hi,
                        self.layer_count,
                        top,
                        pp.y,
                        rect,
                    );
                    self.preview_dirty = true;
                }
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            self.drag_mode = DragMode::None;
        }

        self.update_texture(ctx);
        if let Some(tex) = &self.texture {
            let img = tex.size_vec2();
            // Fit the mask into the area left of the slider, preserving aspect.
            let avail = egui::vec2(
                (rect.width() - 44.0).max(1.0),
                (rect.height() - 16.0).max(1.0),
            );
            let scale = (avail.x / img.x).min(avail.y / img.y);
            let draw = img * scale;
            let center = egui::pos2(rect.left() + (rect.width() - 44.0) * 0.5, rect.center().y);
            let img_rect = egui::Rect::from_center_size(center, draw);
            egui::Image::new(tex).paint_at(ui, img_rect);
        }
        self.draw_clip_slider(ui, rect, true);
    }

    fn add_object(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Model (STL / 3MF)", &["stl", "3mf", "onislicer"])
            .add_filter("STL mesh", &["stl"])
            .add_filter("3MF model", &["3mf", "onislicer"])
            .pick_file()
        else {
            return;
        };
        self.add_model_path(&path);
    }

    /// Load a model file (STL or 3MF) and add its mesh(es) to the scene. Shared by the **+ Add model**
    /// button and drag-and-drop. Unknown extensions are reported, not loaded.
    /// Drop a built-in shape on the plate. Same landing as an STL import — plate centre, then
    /// auto-arrange — so a primitive and a loaded model behave identically once they're in the scene.
    fn add_primitive(&mut self, p: oni_geo::Primitive) {
        let (cx, cy) = self
            .current_printer()
            .map(|pr| {
                let b = pr.build_size();
                (b.0 * 0.5, b.1 * 0.5)
            })
            .unwrap_or((50.0, 50.0));
        // 20 mm: big enough to show detail and to support meaningfully, small enough to be a quick
        // test print on any machine in the catalog.
        let mesh = p.build(PRIMITIVE_SIZE_MM);
        let name = unique_object_name(&self.objects, p.label());
        self.objects.push(SceneObject::new(
            name.clone(),
            mesh,
            [0.0; 3],
            [100.0; 3],
            [cx, cy, 0.0],
        ));
        self.selected = Some(self.objects.len() - 1);
        self.status = format!("Added {name} ({PRIMITIVE_SIZE_MM:.0} mm).");
        self.arrange();
    }

    fn add_model_path(&mut self, path: &Path) {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "stl" | "3mf" | "onislicer") {
            self.status = format!("{} Unsupported file type: {}", icons::WARN, file_name(path));
            return;
        }
        let is_3mf = ext == "3mf" || ext == "onislicer";

        // STL = one mesh; 3MF = any number of meshes with their build transforms baked in.
        let loaded: Result<Vec<(String, Mesh)>, String> = if is_3mf {
            oni_project::import_3mf_path(path)
                .map(|v| v.into_iter().map(|im| (im.name, im.mesh)).collect())
                .map_err(|e| e.to_string())
        } else {
            load_stl_path(path)
                .map(|m| vec![(file_stem(path), m)])
                .map_err(|e| e.to_string())
        };

        match loaded {
            Err(e) => self.status = format!("Failed to load: {e}"),
            Ok(meshes) if meshes.is_empty() => {
                self.status = format!("No objects found in {}.", file_name(path))
            }
            Ok(meshes) => {
                let (cx, cy) = self
                    .current_printer()
                    .map(|p| {
                        let b = p.build_size();
                        (b.0 * 0.5, b.1 * 0.5)
                    })
                    .unwrap_or((50.0, 50.0));
                let added = meshes.len();
                // Name after the file (the importer only hands back placeholder "object N" names),
                // so the list reads e.g. `cali-dragon` — with a `stem 2/3/…` suffix when one file
                // carries several meshes, to keep them distinct.
                let stem = file_stem(path);
                for (idx, (_name, mesh)) in meshes.into_iter().enumerate() {
                    let obj_name = if added == 1 {
                        stem.clone()
                    } else {
                        format!("{stem} {}", idx + 1)
                    };
                    // 3MF meshes carry their source placement (transform baked in): keep that XY
                    // layout and just drop to the plate. STL meshes have no placement → plate center.
                    let pos = if is_3mf {
                        let c = mesh.aabb().map(|bb| bb.center()).unwrap_or(Vec3::ZERO);
                        [c.x, c.y, 0.0]
                    } else {
                        [cx, cy, 0.0]
                    };
                    self.objects
                        .push(SceneObject::new(obj_name, mesh, [0.0; 3], [100.0; 3], pos));
                }
                self.selected = Some(self.objects.len() - 1);
                self.status = format!("Added {} ({added} object(s)).", file_name(path));
                // Flag any imported mesh that isn't print-ready so the user notices before slicing.
                if let Some(bad) = self
                    .objects
                    .iter()
                    .rev()
                    .take(added)
                    .find(|o| !o.health.is_clean())
                {
                    self.status = format!(
                        "{} {} — mesh issues: {}; use Repair.",
                        icons::WARN,
                        bad.name,
                        bad.health.summary()
                    );
                }
                // Preserve the source layout for 3MF imports; auto-arrange single STL adds.
                if is_3mf {
                    self.needs_rebuild = true;
                } else {
                    self.arrange();
                }
            }
        }
    }

    /// Drag-and-drop from the file manager: a hover hint while files are over the window, and on drop
    /// each file is routed through [`add_model_path`](Self::add_model_path) (same as **+ Add model**).
    fn handle_file_drops(&mut self, ctx: &egui::Context) {
        // While files hover, dim the window and prompt — so it's clear the drop target is the app.
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop-overlay"),
            ));
            let screen = ctx.input(|i| i.viewport_rect());
            painter.rect_filled(screen, 0.0, egui::Color32::from_black_alpha(150));
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                format!("{} Drop model to add", icons::ADD),
                egui::FontId::proportional(26.0),
                egui::Color32::WHITE,
            );
        }
        // Add anything dropped this frame (native-only app, so the path is always absolute).
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        for path in dropped {
            self.add_model_path(&path);
        }
    }

    /// The scene has changes that aren't saved anywhere. An empty plate never counts: there is
    /// nothing to lose.
    fn has_unsaved_changes(&self) -> bool {
        !self.objects.is_empty() && self.scene_signature() != self.saved_sig
    }

    /// Entry point for everything that replaces the scene (New, Open, Open recent, the resume
    /// banner): asks Save / Discard / Cancel first when there are unsaved changes.
    fn request_scene_action(&mut self, action: SceneAction) {
        if action == SceneAction::New && self.slice_job.is_some() {
            self.status =
                "A slice is still running; wait for it (or cancel it), then start a new project."
                    .to_string();
            return;
        }
        if self.has_unsaved_changes() {
            self.pending_scene_action = Some(action);
        } else {
            self.perform_scene_action(action);
        }
    }

    fn perform_scene_action(&mut self, action: SceneAction) {
        match action {
            SceneAction::New => self.new_project(),
            SceneAction::Open => self.open_project(),
            SceneAction::OpenPath(path) => {
                self.resume_offer = None;
                self.load_project_from(path);
            }
        }
    }

    /// Start an empty project: clear the plate and every per-scene state, forget the file on disk
    /// (so Save asks where), and keep the printer and resin selection, like the other slicers do.
    /// Background work for the old scene is abandoned so none of it can land on the new one.
    fn new_project(&mut self) {
        if self.sim_active {
            self.exit_simulator();
        }
        self.hollow_queue.clear();
        self.hollow_active = None;
        self.support_gen_queue.clear();
        self.support_gen_active = None;
        self.support_regen_at = None;
        self.preflight_job = None;
        self.pending_slice = false;
        self.show_preflight_gate = false;
        self.preflight_issues.clear();
        self.objects.clear();
        self.selected = None;
        self.rename = None;
        self.edit_pick_tris.clear();
        self.last_scan = None;
        self.preflight_topic = None;
        self.selected_attention = None;
        self.reset_prepare_tools();
        self.drag_mode = DragMode::None;
        self.live_xform = false;
        self.live_dirty = false;
        self.drag_layer = None;
        self.drag_delta = Mat4::IDENTITY;
        self.project_path = None;
        self.resume_offer = None;
        self.slice_name_prefix = DEFAULT_SLICE_PREFIX.to_string();
        self.history_seed_pending = false;
        self.rebuild();
        self.frame_build_volume();
        self.reset_history();
        self.saved_sig = self.history_baseline_sig;
        self.status = "New project.".to_string();
    }

    /// "Unsaved changes" before an action that replaces the scene: Save (then carry on, unless the
    /// save was cancelled or failed), Discard, or Cancel.
    fn unsaved_changes_window(&mut self, ctx: &egui::Context) {
        let Some(action) = self.pending_scene_action.clone() else {
            return;
        };
        let what = match &action {
            SceneAction::New => "starting a new project".to_string(),
            SceneAction::Open => "opening another project".to_string(),
            SceneAction::OpenPath(p) => format!("opening {}", file_name(p)),
        };
        let (mut save, mut discard, mut cancel) = (false, false, false);
        let close = modal_overlay(
            ctx,
            "unsaved-changes",
            "Unsaved changes",
            egui::vec2(420.0, 170.0),
            |ui| {
                let name = self
                    .project_path
                    .as_deref()
                    .map(file_name)
                    .unwrap_or_else(|| "This project".to_string());
                ui.label(format!(
                    "{name} has changes that aren't saved. Save them before {what}?"
                ));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let btn = egui::Button::new(egui::RichText::new("Save").strong())
                        .fill(ACCENT.gamma_multiply(0.85));
                    save = ui.add(btn).clicked();
                    discard = ui.button("Discard").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            },
        );
        if save {
            self.pending_scene_action = None;
            self.save_project();
            // Only carry on if the changes really are on disk now (the save dialog may have been
            // cancelled, or the write may have failed).
            if !self.has_unsaved_changes() {
                self.perform_scene_action(action);
            }
        } else if discard {
            self.pending_scene_action = None;
            self.perform_scene_action(action);
        } else if cancel || close {
            self.pending_scene_action = None;
        }
    }

    /// `Ctrl+S` / File ▸ Save. Overwrites the open project in place; if this is a never-saved scratch
    /// session (no `project_path`), falls back to Save As so the user picks a destination once.
    fn save_project(&mut self) {
        if !self.can_save() {
            return;
        }
        match self.project_path.clone() {
            Some(path) => self.write_project_to(path),
            None => self.save_project_as(),
        }
    }

    /// `Ctrl+Shift+S` / File ▸ Save as…. Always prompts for a destination; the chosen file becomes the
    /// new `project_path` (so subsequent `Ctrl+S` overwrites it). Used for the first save and for
    /// branching a derivative copy.
    fn save_project_as(&mut self) {
        if !self.can_save() {
            return;
        }
        // Pre-fill the dialog with the current file's name (so a re-save lands next to the original).
        let default_name = self
            .project_path
            .as_deref()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "project.onislicer".to_string());
        let Some(path) = rfd::FileDialog::new()
            .add_filter("OniSlicer project", &["onislicer"])
            .set_file_name(default_name)
            .save_file()
        else {
            return;
        };
        self.write_project_to(path);
    }

    /// Shared precondition for both Save and Save As; sets `status` and returns `false` when there's
    /// nothing valid to write.
    fn can_save(&mut self) -> bool {
        if self.current_printer().is_none() {
            self.status = "No printer selected.".to_string();
            return false;
        }
        if self.objects.is_empty() {
            self.status = "Nothing to save.".to_string();
            return false;
        }
        true
    }

    /// Build the project from the current scene and write it to `path`, then adopt `path` as the open
    /// project (recents + `project_path`). Callers guarantee `can_save()`.
    fn write_project_to(&mut self, path: PathBuf) {
        let resin_id = self.resin_ids.get(self.resin_idx).cloned();
        let project = oni_project::Project {
            plates: Vec::new(),
            printer_id: self
                .printer_ids
                .get(self.printer_idx)
                .cloned()
                .unwrap_or_default(),
            settings: self.settings_from_ui(),
            format: self.format,
            objects: self
                .objects
                .iter()
                .map(|o| oni_project::ProjectObject {
                    plate: 0,
                    name: o.name.clone(),
                    mesh: o.mesh.clone(),
                    rotation_deg: o.rot,
                    scale_pct: o.scale_pct,
                    scale_locked: o.scale_locked,
                    position_mm: o.pos,
                    // Persist the wall (deterministic re-hollow on load); None when solid.
                    hollow_wall_mm: o.hollow_key.map(|k| k.1),
                    infill: o.infill,
                    drain_holes: o
                        .drain_holes
                        .iter()
                        .map(|h| oni_project::DrainHoleData {
                            point: h.point.to_array(),
                            dir: h.dir.to_array(),
                            radius_mm: h.radius_mm,
                            length_mm: h.length_mm,
                            through_wall: false,
                        })
                        .collect(),
                    // Persist generated supports as the resolved set (the cached mesh is dropped via
                    // `#[serde(skip)]` and rebuilt on load). Both fields are Some together.
                    support: match (o.support_cfg_used, &o.supports) {
                        (Some(config), Some(structure)) => Some(oni_project::SupportData {
                            config,
                            structure: SupportStructure::clone(structure),
                        }),
                        _ => None,
                    },
                    // The live per-object settings, saved even with no supports generated yet —
                    // distinct from the as-built `SupportData.config` above.
                    support_cfg: Some(o.support_cfg),
                    support_edits: o.support_edits.clone(),
                    locked: o.locked,
                    // The old app has no protected side; one set in the new app is not kept here.
                    protected_side: None,
                })
                .collect(),
            resin_id,
            print_profile_id: None,
            // Only worth storing when it differs from the default — a project
            // that never touched it should not pin `plate-1` forever.
            slice_name_prefix: Some(self.slice_name_prefix.clone())
                .filter(|p| p != DEFAULT_SLICE_PREFIX),
        };
        match oni_project::save_path(&project, &path) {
            Ok(()) => {
                self.push_recent(&path);
                self.saved_sig = self.scene_signature();
                self.status = format!(
                    "Saved {} ({} objects).",
                    file_name(&path),
                    self.objects.len()
                );
                self.project_path = Some(path);
            }
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    fn open_project(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("OniSlicer project", &["onislicer"])
            .pick_file()
        else {
            return;
        };
        self.load_project_from(path);
    }

    /// Load a `.onislicer` from a known path (used by Open, the Recent menu, and resume).
    fn load_project_from(&mut self, path: PathBuf) {
        let project = match oni_project::load_path(&path) {
            Ok(p) => p,
            Err(e) => {
                self.status = format!("Open failed: {e}");
                return;
            }
        };
        self.slice_name_prefix = project
            .slice_name_prefix
            .clone()
            .unwrap_or_else(|| DEFAULT_SLICE_PREFIX.to_string());
        let hollow_walls: Vec<Option<f32>> =
            project.objects.iter().map(|o| o.hollow_wall_mm).collect();
        let drains: Vec<Vec<oni_project::DrainHoleData>> = project
            .objects
            .iter()
            .map(|o| o.drain_holes.clone())
            .collect();
        let support_data: Vec<Option<oni_project::SupportData>> =
            project.objects.iter().map(|o| o.support.clone()).collect();
        let support_cfgs: Vec<Option<SupportConfig>> =
            project.objects.iter().map(|o| o.support_cfg).collect();
        let support_edits: Vec<SupportEdits> = project
            .objects
            .iter()
            .map(|o| o.support_edits.clone())
            .collect();
        self.objects = project
            .objects
            .into_iter()
            .map(|o| {
                let mut so =
                    SceneObject::new(o.name, o.mesh, o.rotation_deg, o.scale_pct, o.position_mm);
                so.locked = o.locked;
                so.scale_locked = o.scale_locked;
                so.infill = o.infill;
                so
            })
            .collect();
        // Restore each object's live support settings (per-object property). Older files predate
        // the field — fall back to the as-built config so Generate reproduces what was loaded,
        // then to defaults.
        for ((obj, cfg), data) in self
            .objects
            .iter_mut()
            .zip(support_cfgs)
            .zip(support_data.iter())
        {
            obj.support_cfg = cfg
                .or_else(|| data.as_ref().map(|d| d.config))
                .unwrap_or_default();
        }
        // Manual support edits are stored verbatim (local frame) — restore before supports so a
        // later regen re-applies them.
        for (obj, e) in self.objects.iter_mut().zip(support_edits) {
            obj.support_edits = e;
        }
        // Drain holes are stored verbatim (explicit placements) — restore them onto each object.
        for (obj, ds) in self.objects.iter_mut().zip(drains) {
            obj.drain_holes = ds
                .iter()
                .map(|d| DrainHoleLocal {
                    point: Vec3::from_array(d.point),
                    dir: Vec3::from_array(d.dir),
                    radius_mm: d.radius_mm,
                    length_mm: d.length_mm,
                })
                .collect();
        }
        // Restore generated supports as the resolved set (tips/pillars/bridges + raft + the config they
        // were built with), rebuilding the realized mesh immediately so supports + raft show the instant
        // the scene draws. Synchronous and independent of the async hollow (supports use the outer
        // model, not the shell). `position_mm` excludes the lift, so re-applying `lift_mm` reproduces the
        // exact placement the world-space primitives were generated at.
        for (i, data) in support_data.into_iter().enumerate() {
            let Some(data) = data else { continue };
            let Some(obj) = self.objects.get_mut(i) else {
                continue;
            };
            obj.support_cfg_used = Some(data.config);
            obj.support_lift_mm = data.config.lift_mm.max(0.0);
            let mut structure = data.structure;
            structure.solids = oni_support::realize(&structure, &data.config);
            obj.supports = Some(Arc::new(structure));
            let key = obj.xform_key();
            let mat = obj.transform();
            obj.support_xform = Some(key);
            obj.support_xform_mat = Some(mat);
            obj.support_regen = false;
        }
        // Re-generate hollow shells deterministically from the saved wall (they're not stored, keeping
        // the project's model mesh interop-clean). Queued onto background threads so the load doesn't
        // freeze; the shells pop in as they finish.
        for (i, wall) in hollow_walls.iter().enumerate() {
            if let Some(w) = wall {
                self.enqueue_hollow(i, *w, false);
            }
        }
        self.selected = if self.objects.is_empty() {
            None
        } else {
            Some(0)
        };
        // A fresh scene shouldn't inherit a click-capturing tool from the previous one.
        self.reset_prepare_tools();
        // The project names its printer and resin by id. One that isn't in this install's library
        // silently falling back to whatever is selected would slice with other exposure settings
        // than the project was set up for, so say so.
        let mut missing: Vec<String> = Vec::new();
        match self
            .printer_ids
            .iter()
            .position(|p| p == &project.printer_id)
        {
            Some(i) => self.printer_idx = i,
            None => missing.push(format!("printer `{}`", project.printer_id)),
        }
        // Re-select the saved resin if it's present in this install; its `base` becomes the active
        // settings (the active model is printer hardware + resin settings).
        if let Some(rid) = &project.resin_id {
            match self.resin_ids.iter().position(|r| r == rid) {
                Some(i) => self.resin_idx = i,
                None => missing.push(format!("resin `{rid}`")),
            }
        }
        self.layer_height_um = project.settings.layer_height_um.max(1);
        self.format = project.format;
        self.resume_offer = None;
        self.push_recent(&path);
        // Adopt the opened file as the live project so File ▸ Save / Ctrl+S overwrites it in place.
        self.project_path = Some(path.clone());
        self.status = format!(
            "Opened {} ({} objects).",
            file_name(&path),
            self.objects.len()
        );
        if let Some(bad) = self.objects.iter().find(|o| !o.health.is_clean()) {
            self.status = format!(
                "{} {} — mesh issues: {}; use Repair.",
                icons::WARN,
                bad.name,
                bad.health.summary()
            );
        }
        if !missing.is_empty() {
            self.status = format!(
                "{} Opened {}, but its {} isn't in your library; check the printer and resin before slicing.",
                icons::WARN,
                file_name(&path),
                missing.join(" and ")
            );
        }
        self.rebuild();
        self.frame_camera();
        // A project open is a fresh session — you can't undo across it. Clear now and reseed the
        // baseline once the background re-hollows finish (see `maybe_commit_history`).
        self.reset_history();
        self.history_seed_pending = true;
    }

    /// Move `path` to the front of the recent list (dedup).
    fn push_recent(&mut self, path: &Path) {
        let p = path.to_string_lossy().to_string();
        self.recent.retain(|r| r.path != p);
        self.recent.insert(0, RecentProject { path: p });
        self.recent.truncate(MAX_RECENT);
    }

    fn update_texture(&mut self, ctx: &egui::Context) {
        if !self.preview_dirty || self.layer_count == 0 {
            return;
        }
        let (Some(slicer), Some(params)) = (&self.slicer, &self.preview_params) else {
            return;
        };
        // The active layer is the top clip handle (`clip_hi`) — the cut surface in 3D.
        let idx = self.clip_hi.saturating_sub(1).min(self.layer_count - 1);
        if let Ok(layer) = slicer.slice_layer(idx, params) {
            let pixels: Vec<egui::Color32> = layer
                .bitmap
                .pixels
                .iter()
                .map(|&v| egui::Color32::from_gray(v))
                .collect();
            let img = egui::ColorImage {
                size: [layer.bitmap.width as usize, layer.bitmap.height as usize],
                source_size: egui::vec2(layer.bitmap.width as f32, layer.bitmap.height as f32),
                pixels,
            };
            // Linear so the preview's grayscale AA reads as a smooth contour when magnified
            // (nearest turned every preview texel into a hard square).
            self.texture =
                Some(ctx.load_texture("layer-preview", img, egui::TextureOptions::LINEAR));
        }
        self.preview_dirty = false;
    }

    fn slice(&mut self) {
        if self.slice_job.is_some() {
            return; // a slice is already running
        }
        // Background supports/hollows still landing: slicing now would silently export without
        // them (a failed print, not a slower one) — refuse instead.
        if self.support_gen_active.is_some() || !self.support_gen_queue.is_empty() {
            self.status =
                "Supports are still generating — wait for them to finish, then Slice.".to_string();
            return;
        }
        if self.hollow_active.is_some() || !self.hollow_queue.is_empty() {
            self.status =
                "Hollowing is still running — wait for it to finish, then Slice.".to_string();
            return;
        }
        let Some(printer) = self.current_printer() else {
            self.status = "No printer selected.".to_string();
            return;
        };
        if self.objects.is_empty() {
            self.status = "No objects to slice.".to_string();
            return;
        }
        let format = self.format;
        let default_name = self.default_output_name(Some(self.print_estimate().seconds));
        let Some(out) = rfd::FileDialog::new()
            .set_file_name(&default_name)
            .save_file()
        else {
            return;
        };
        let models: Vec<PositionedModel> = self
            .objects
            .iter()
            .map(|o| o.positioned_for_slice())
            .collect();

        // The resin's density/price ride along so the file can advertise weight and cost, not just
        // volume. Absent values stay 0, which is these fields' own "unknown".
        let resin = self.current_resin();
        let cfg = JobConfig {
            printer,
            settings: self.settings_from_ui(),
            format,
            density_g_ml: resin.as_ref().map(|r| r.density_g_ml).unwrap_or(0.0),
            price_per_liter: resin.as_ref().map(|r| r.price_per_liter).unwrap_or(0.0),
        };

        // Slice on a background thread so the UI loop stays responsive (otherwise GNOME flags the
        // window "not responding" for the whole slice). Progress is shared via atomics; the result
        // comes back on a channel. Each tick wakes the UI with `request_repaint`.
        let cancel = CancelToken::new();
        let done = Arc::new(AtomicU32::new(0));
        let total = Arc::new(AtomicU32::new(0));
        let (tx, rx) = mpsc::channel();
        let ctx = self.egui_ctx.clone();
        let (cancel_t, done_t, total_t) = (cancel.clone(), done.clone(), total.clone());
        std::thread::spawn(move || {
            let ctx_p = ctx.clone();
            let progress = move |d: u32, t: u32| {
                done_t.store(d, Ordering::Relaxed);
                total_t.store(t, Ordering::Relaxed);
                ctx_p.request_repaint();
            };
            let msg = match slice_to_path(&models, &cfg, &out, &cancel_t, &progress) {
                Ok(outcome) => SliceDone::Ok(Box::new(outcome), out),
                Err(e) => SliceDone::Err(e.to_string()),
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
        self.slice_job = Some(SliceJob {
            rx,
            done,
            total,
            cancel,
        });
        self.status = "Slicing…".to_string();

        // Realtime preview: switch to 2D and start the layer climb from the plate. `poll_slice` then
        // drives `clip_hi` from the export's progress; `end_climb` restores the band when it finishes.
        if self.settings.realtime_preview && self.layer_count > 0 && self.slicer.is_some() {
            self.clip_saved = Some((self.clip_lo, self.clip_hi));
            self.clip_lo = 0;
            self.clip_hi = 0;
            self.view_mode = ViewMode::Mask2D;
            self.preview_dirty = true;
        }
    }

    /// Restore the user's clip band after a realtime-preview slice ends (success, error, or cancel).
    fn end_climb(&mut self) {
        if let Some((lo, hi)) = self.clip_saved.take() {
            self.clip_lo = lo;
            self.clip_hi = hi;
            self.preview_dirty = true;
        }
    }

    /// Drain a finished/ongoing background slice. Called once per frame from `update`.
    fn poll_slice(&mut self, ctx: &egui::Context) {
        // Take the message first so the immutable borrow of `slice_job` ends before we mutate it.
        let Some(result) = self.slice_job.as_ref().map(|j| j.rx.try_recv()) else {
            return;
        };
        match result {
            Ok(SliceDone::Ok(outcome, path)) => {
                let summary = outcome.summary;
                if self.settings.show_slice_timing {
                    self.status = format!("Done: {} → {}", summary.status_line(), path.display());
                    // Full per-phase breakdown to the launch terminal (independent of RUST_LOG).
                    eprintln!("{}\n  → {}", summary.report(), path.display());
                } else {
                    self.status =
                        format!("Done: {} layers → {}", summary.layer_count, path.display());
                }
                // The print-resolution island scan rode along with the export. This is the
                // authoritative answer — the coarse voxel pre-flight can only see gross detachment —
                // so it leads the status line when it finds anything, and the points land in the
                // attention browser so each one can be flown to and supported.
                let scan = outcome.islands;
                self.last_scan_sig = self.scene_signature();
                if !scan.is_empty() {
                    let n = scan.islands.len();
                    let specks = scan.specks;
                    let extra = if specks > 0 {
                        format!(
                            " (+{specks} speck(s) under {:.2} mm²)",
                            IslandParams::default().min_area_mm2
                        )
                    } else {
                        String::new()
                    };
                    self.status = format!(
                        "{} Sliced, but {n} island(s){extra} will print detached — browse them in Prepare ▸ Supports ▸ Edit. File: {}",
                        icons::WARN,
                        path.display()
                    );
                }
                self.last_scan = Some(scan);
                self.slice_job = None;
                self.end_climb();
            }
            Ok(SliceDone::Err(e)) => {
                self.status = format!("Slice failed: {e}");
                self.slice_job = None;
                self.end_climb();
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.status = "Slice aborted.".to_string();
                self.slice_job = None;
                self.end_climb();
            }
            Err(mpsc::TryRecvError::Empty) => {
                let dt = self.slice_job.as_ref().map(|j| {
                    (
                        j.done.load(Ordering::Relaxed),
                        j.total.load(Ordering::Relaxed),
                    )
                });
                if let Some((d, t)) = dt {
                    self.status = if t > 0 {
                        format!("Slicing… {d}/{t} layers")
                    } else {
                        "Slicing…".to_string()
                    };
                    // Realtime preview: ride the 2D mask up to the latest completed layer.
                    if self.clip_saved.is_some() {
                        let hi = d.min(self.layer_count);
                        if self.clip_hi != hi {
                            self.clip_hi = hi;
                            self.preview_dirty = true;
                        }
                    }
                }
                // The worker wakes us after every batch; this is just the fallback heartbeat.
                ctx.request_repaint_after(POLL_INTERVAL);
            }
        }
    }

    /// Persistent top bar: a traditional plain-text menu row (File/Edit/Manage/Tools). Styled
    /// deliberately quiet — small regular text, subtle gray hover, no accent chrome — so it reads
    /// as the lowest layer of the navigation hierarchy (the stage bar below is the loud one).
    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let mut do_new = false;
        let mut do_open = false;
        let mut do_save = false;
        let mut do_save_as = false;
        let mut do_add = false;
        let mut add_shape: Option<oni_geo::Primitive> = None;
        let mut open_recent: Option<PathBuf> = None;
        let mut open_settings = false;
        let mut open_manage: Option<ManageTab> = None;
        let mut open_simulator = false;
        let (mut do_undo, mut do_redo) = (false, false);
        let (can_undo, can_redo) = (self.can_undo(), self.can_redo());
        let recent = self.recent.clone();
        let can_simulate = self.layer_count > 0;

        // Scoped to the bar only: menu *popups* rebuild their style from `ctx.style()`, so their
        // items keep the normal size/padding. The bar's menu entries must read as plain text
        // ("links"), not buttons: no background rectangle in ANY state — feedback is text-colour
        // only (brighten on hover, accent while the menu is open).
        {
            let style = ui.style_mut();
            if let Some(f) = style.text_styles.get_mut(&egui::TextStyle::Button) {
                f.size = 12.5;
            }
            style.spacing.button_padding = egui::vec2(6.0, 3.0);
            let v = &mut style.visuals.widgets;
            for w in [&mut v.inactive, &mut v.hovered, &mut v.active, &mut v.open] {
                w.weak_bg_fill = egui::Color32::TRANSPARENT;
                w.bg_fill = egui::Color32::TRANSPARENT;
                w.bg_stroke = egui::Stroke::NONE;
                w.expansion = 0.0;
            }
            v.inactive.fg_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(185));
            v.hovered.fg_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(245));
            v.active.fg_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(245));
            v.open.fg_stroke = egui::Stroke::new(1.0, ACCENT);
        }

        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(icons::BRAND).size(13.0).color(ACCENT));
            ui.label(egui::RichText::new("OniSlicer").size(12.5));
            ui.add_space(6.0);
            ui.menu_button("File", |ui| {
                if ui
                    .add(egui::Button::new("New project").shortcut_text("Ctrl+N"))
                    .clicked()
                {
                    do_new = true;
                    ui.close();
                }
                if ui.button("Open project…").clicked() {
                    do_open = true;
                    ui.close();
                }
                // "Save" overwrites the open file in place (Save As if it's a never-saved session);
                // "Save as…" always prompts, e.g. to branch a derivative copy.
                if ui
                    .add(egui::Button::new("Save project").shortcut_text("Ctrl+S"))
                    .clicked()
                {
                    do_save = true;
                    ui.close();
                }
                if ui
                    .add(egui::Button::new("Save project as…").shortcut_text("Ctrl+Shift+S"))
                    .clicked()
                {
                    do_save_as = true;
                    ui.close();
                }
                ui.add_enabled_ui(!recent.is_empty(), |ui| {
                    ui.menu_button("Open recent", |ui| {
                        for r in &recent {
                            let name = Path::new(&r.path)
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| r.path.clone());
                            if ui.button(name).clicked() {
                                open_recent = Some(PathBuf::from(&r.path));
                                ui.close();
                            }
                        }
                    });
                });
                ui.separator();
                if ui.button(format!("{} Add model…", icons::ADD)).clicked() {
                    do_add = true;
                    ui.close();
                }
                ui.menu_button(format!("{} Add shape", icons::ADD), |ui| {
                    for p in oni_geo::Primitive::ALL {
                        if ui.button(p.label()).on_hover_text(p.hint()).clicked() {
                            add_shape = Some(p);
                            ui.close();
                        }
                    }
                });
                ui.separator();
                if ui
                    .button(format!("{} Settings…", icons::SETTINGS))
                    .clicked()
                {
                    open_settings = true;
                    ui.close();
                }
            });

            ui.menu_button("Edit", |ui| {
                if ui
                    .add_enabled(can_undo, egui::Button::new("Undo").shortcut_text("Ctrl+Z"))
                    .clicked()
                {
                    do_undo = true;
                    ui.close();
                }
                if ui
                    .add_enabled(can_redo, egui::Button::new("Redo").shortcut_text("Ctrl+Y"))
                    .clicked()
                {
                    do_redo = true;
                    ui.close();
                }
            });

            ui.menu_button("Manage", |ui| {
                if ui.button("Printers…").clicked() {
                    open_manage = Some(ManageTab::Printers);
                    ui.close();
                }
                if ui.button("Resins…").clicked() {
                    open_manage = Some(ManageTab::Resins);
                    ui.close();
                }
            });

            ui.menu_button("Tools", |ui| {
                if ui
                    .add_enabled(can_simulate, egui::Button::new("Simulator…"))
                    .on_hover_text("Play back the print layer-by-layer, as it prints (upside-down)")
                    .clicked()
                {
                    open_simulator = true;
                    ui.close();
                }
            });

            // View controls (3D/2D + projection) live in `viewport_overlay`, not here — a
            // traditional menubar is text-only.
        });

        if do_undo {
            self.undo();
        }
        if do_redo {
            self.redo();
        }
        if do_new {
            self.request_scene_action(SceneAction::New);
        }
        if do_open {
            self.request_scene_action(SceneAction::Open);
        }
        if do_save {
            self.save_project();
        }
        if do_save_as {
            self.save_project_as();
        }
        if do_add {
            self.add_object();
        }
        if let Some(p) = add_shape {
            self.add_primitive(p);
        }
        if let Some(path) = open_recent {
            self.request_scene_action(SceneAction::OpenPath(path));
        }
        if open_settings {
            self.show_settings = true;
            self.show_manage = false; // one overlay at a time
        }
        if let Some(tab) = open_manage {
            self.manage_tab = tab;
            self.show_manage = true;
            self.show_settings = false;
            // Snapshot the current selections so the detail pane's Revert has a baseline.
            self.begin_edit_printer();
            self.begin_edit_resin();
        }
        if open_simulator {
            self.show_settings = false;
            self.show_manage = false;
            self.enter_simulator();
        }
    }

    /// The drain tool captures viewport clicks right now.
    fn drain_tool_active(&self) -> bool {
        self.tab == Tab::Prepare && self.prepare_tool == PrepareTool::Drain
    }

    /// The manual support-edit mode captures viewport clicks right now.
    fn support_edit_active(&self) -> bool {
        self.tab == Tab::Prepare
            && self.prepare_tool == PrepareTool::Supports
            && self.supports_mode == SupportsMode::Edit
    }

    /// Whether the currently selected object is locked against transforms (gizmo hidden, drags orbit,
    /// numeric transform controls disabled). `false` when nothing is selected.
    fn selected_locked(&self) -> bool {
        self.selected
            .and_then(|s| self.objects.get(s))
            .is_some_and(|o| o.locked)
    }

    /// Single mutation chokepoint for the Prepare tool: clears the marker selection and rebuilds
    /// the scene only when the edit mode actually flips (its tip markers appear/disappear).
    fn set_prepare_tool(&mut self, t: PrepareTool) {
        let was_edit = self.support_edit_active();
        self.prepare_tool = t;
        if was_edit != self.support_edit_active() {
            self.selected_support = None;
            self.hovered_support = None;
            self.needs_rebuild = true;
        }
    }

    /// Like [`Self::set_prepare_tool`] for the Supports sub-mode pills.
    fn set_supports_mode(&mut self, m: SupportsMode) {
        let was_edit = self.support_edit_active();
        self.supports_mode = m;
        if was_edit != self.support_edit_active() {
            self.selected_support = None;
            self.hovered_support = None;
            self.needs_rebuild = true;
        }
    }

    /// Back to the neutral Prepare state: Hollow tool, and Edit demoted to Auto so re-entering
    /// Prepare (or the Supports tool) never silently resumes click capture.
    fn reset_prepare_tools(&mut self) {
        self.prepare_tool = PrepareTool::Hollow;
        if self.supports_mode == SupportsMode::Edit {
            self.supports_mode = SupportsMode::Auto;
        }
        self.selected_support = None;
        self.hovered_support = None;
    }

    /// The workflow-stage bar: a full-width band under the menubar with the Layout / Prepare /
    /// Export tabs centered and rendered as real filled tabs (active = amber fill + white text,
    /// same treatment as the Slice button; hover = subtle fill) — the loudest layer of the
    /// navigation hierarchy, deliberately unlike the quiet text menubar above it and the small
    /// segmented tool strips inside the panels below. Hand-painted like `segmented`, because
    /// `Button::fill` can't vary per state.
    fn stage_bar(&mut self, ui: &mut egui::Ui) {
        const TAB_FONT: f32 = 14.5;
        const TAB_H: f32 = 30.0;
        const TAB_PAD_X: f32 = 20.0;
        const TAB_GAP: f32 = 8.0;
        egui::Panel::top("stage-bar")
            .frame(
                egui::Frame::NONE
                    .fill(STAGE_BAR_FILL)
                    .inner_margin(egui::Margin::symmetric(10, 7)),
            )
            .show(ui, |ui| {
                // Measure the row to center it (galley width is colour-independent, so the
                // active tab's tint never shifts the layout).
                let font = egui::FontId::proportional(TAB_FONT);
                let widths: Vec<f32> = Tab::ALL
                    .iter()
                    .map(|t| {
                        ui.ctx()
                            .fonts_mut(|f| {
                                f.layout_no_wrap(
                                    t.label().to_owned(),
                                    font.clone(),
                                    egui::Color32::WHITE,
                                )
                            })
                            .size()
                            .x
                            + 2.0 * TAB_PAD_X
                    })
                    .collect();
                let total: f32 = widths.iter().sum::<f32>() + TAB_GAP * (Tab::ALL.len() - 1) as f32;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = TAB_GAP;
                    ui.add_space(((ui.available_width() - total) * 0.5).max(0.0));
                    for (t, w) in Tab::ALL.into_iter().zip(widths) {
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(w, TAB_H), egui::Sense::click());
                        if resp.clicked() && self.tab != t {
                            self.tab = t;
                            // Gizmo visibility depends on the stage, and leaving a stage cancels
                            // its active tool.
                            self.reset_prepare_tools();
                            self.needs_rebuild = true;
                        }
                        // Paint from post-click state so a switch shows in the same frame.
                        let active = self.tab == t;
                        if active {
                            ui.painter().rect_filled(
                                rect,
                                egui::CornerRadius::same(6),
                                ACCENT.gamma_multiply(0.85),
                            );
                        } else if resp.hovered() {
                            ui.painter().rect_filled(
                                rect,
                                egui::CornerRadius::same(6),
                                egui::Color32::from_gray(40),
                            );
                        }
                        let color = if active {
                            egui::Color32::WHITE
                        } else if resp.hovered() {
                            egui::Color32::from_gray(235)
                        } else {
                            egui::Color32::from_gray(190)
                        };
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            t.label(),
                            font.clone(),
                            color,
                        );
                    }
                });
            });
    }

    /// Project-scope bar (Printer + Resin + build volume) directly under the menubar. The printer
    /// sets the build volume / over-height check / default format and the resin sets exposure +
    /// motion, so both are **project-wide** choices — not an Export-stage afterthought. It states
    /// what the project targets; the pre-flight checks live in the Prepare tools.
    fn project_bar(&mut self, ui: &mut egui::Ui) {
        let prev_printer = self.printer_idx;
        let prev_resin = self.resin_idx;
        let mut open_printer_editor = false;
        let mut open_resin_editor = false;

        // Read-only display data (the combo closures only mutate the selection indices).
        let printer_names: Vec<String> = self
            .printer_ids
            .iter()
            .map(|id| {
                self.reg
                    .printer(id)
                    .map(|p| p.meta.name.clone())
                    .unwrap_or_else(|| id.clone())
            })
            .collect();
        let resin_names: Vec<String> = self
            .resin_ids
            .iter()
            .map(|id| {
                self.reg
                    .resin(id)
                    .map(|r| r.meta.name.clone())
                    .unwrap_or_else(|| id.clone())
            })
            .collect();
        let cur_printer = self.current_printer();
        let printer_id: Option<String> = cur_printer.as_ref().map(|p| p.meta.id.0.clone());
        // Resin picker shows generics + resins tuned for the selected printer (see resin affinity).
        let resin_visible: Vec<bool> = self
            .resin_ids
            .iter()
            .map(|id| match &printer_id {
                Some(pid) => self
                    .reg
                    .resin(id)
                    .is_none_or(|r| self.reg.resin_targets_printer(r, pid.as_str())),
                None => true,
            })
            .collect();
        // Whether each resin is tuned **for the currently selected printer** — so the picker groups
        // "tuned for this printer" vs generic under headers. (A resin tuned for a *different* printer
        // is normally filtered out; if force-shown as the live selection, or tuned to a since-deleted
        // printer, it falls under generic rather than mislabelling the tuned header.) Precomputed here
        // so the dropdown closure holds no `self.reg` borrow.
        let resin_tuned: Vec<bool> = self
            .resin_ids
            .iter()
            .map(|id| {
                match (
                    &printer_id,
                    self.reg.resin(id).and_then(|r| r.tuned_for.as_ref()),
                ) {
                    (Some(pid), Some(t)) => &t.0 == pid,
                    _ => false,
                }
            })
            .collect();
        let tuned_header = cur_printer
            .as_ref()
            .map(|p| p.meta.name.clone())
            .unwrap_or_else(|| "this printer".to_string());
        // How trustworthy the selected resin's exposure actually is. Shown beside the picker because
        // a manufacturer's figure and our own extrapolation otherwise look identically authoritative
        // — and most of the catalog is the latter.
        let resin_provenance = self.current_resin().map(|r| r.provenance);
        let build = cur_printer.as_ref().map(|p| p.build_size());
        let over_height = self.over_height;
        let top_z = self
            .object_aabbs
            .iter()
            .map(|bb| bb.max.z)
            .fold(0.0_f32, f32::max);

        egui::Panel::top("project-bar")
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_gray(27))
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Printer").color(ACCENT).strong());
                    egui::ComboBox::from_id_salt("project-printer")
                        .selected_text(
                            printer_names
                                .get(self.printer_idx)
                                .cloned()
                                .unwrap_or_else(|| "—".into()),
                        )
                        .show_ui(ui, |ui| {
                            for (i, name) in printer_names.iter().enumerate() {
                                ui.selectable_value(&mut self.printer_idx, i, name.clone());
                            }
                        })
                        .response
                        .on_hover_text("Target printer — sets the build volume, over-height check and default format.");
                    if ui
                        .button(icons::EDIT)
                        .on_hover_text("Edit printer")
                        .clicked()
                    {
                        open_printer_editor = true;
                    }

                    ui.add_space(16.0);
                    ui.label(egui::RichText::new("Resin").color(ACCENT).strong());
                    egui::ComboBox::from_id_salt("project-resin")
                        .selected_text(
                            resin_names
                                .get(self.resin_idx)
                                .cloned()
                                .unwrap_or_else(|| "—".into()),
                        )
                        .show_ui(ui, |ui| {
                            // Show this printer's resins (+ generics); keep the current selection
                            // visible so it's never silently lost after a retag. Grouped under
                            // headers so **tuned-for-this-printer** resins are obvious vs generic.
                            let shown = |i: usize| resin_visible[i] || i == self.resin_idx;
                            let tuned: Vec<usize> =
                                (0..resin_names.len()).filter(|&i| shown(i) && resin_tuned[i]).collect();
                            let generic: Vec<usize> =
                                (0..resin_names.len()).filter(|&i| shown(i) && !resin_tuned[i]).collect();
                            // Only add group headers when there's actually a tuned set to separate;
                            // otherwise it's a plain flat list (the common case).
                            if !tuned.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!("Tuned for {tuned_header}"))
                                        .small()
                                        .color(ACCENT),
                                );
                                for i in tuned {
                                    ui.selectable_value(&mut self.resin_idx, i, resin_names[i].clone());
                                }
                                ui.separator();
                                ui.label(egui::RichText::new("Generic / any printer").small().weak());
                            }
                            for i in generic {
                                ui.selectable_value(&mut self.resin_idx, i, resin_names[i].clone());
                            }
                        })
                        .response
                        .on_hover_text("Print resin — sets exposure times, bottom layers and lift/retract motion. Resins tuned for the selected printer are grouped at the top.");
                    if ui.button(icons::EDIT).on_hover_text("Edit resin").clicked() {
                        open_resin_editor = true;
                    }
                    if let Some(p) = resin_provenance {
                        let text = egui::RichText::new(p.label()).small();
                        // Anything unmeasured is worth a second look before a long print; a figure
                        // you calibrated yourself isn't.
                        ui.label(if p.needs_test() {
                            text.color(WARN)
                        } else {
                            text.weak()
                        })
                        .on_hover_text(p.hint());
                    }

                    // Build-volume readout + over-height warning, pinned to the right edge.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        match build {
                            Some((x, y, z)) => {
                                if over_height {
                                    ui.colored_label(WARN, format!("{} {top_z:.0} > {z:.0} mm Z", icons::WARN))
                                        .on_hover_text("A model exceeds the printer's build height — scale down or reposition it.");
                                    ui.add_space(10.0);
                                }
                                ui.weak(format!("{x:.0}×{y:.0}×{z:.0} mm"))
                                    .on_hover_text("Printer build volume (X × Y × Z).");
                            }
                            None => {
                                ui.colored_label(WARN, "No printer — Manage ▸ Printers");
                            }
                        }
                    });
                });
            });

        // Deferred side effects (mirror the old Export-tab handling).
        if self.printer_idx != prev_printer {
            self.frame_build_volume();
            self.ensure_valid_resin();
            self.needs_rebuild = true;
        }
        if self.resin_idx != prev_resin {
            self.needs_rebuild = true;
        }
        if open_printer_editor {
            self.manage_tab = ManageTab::Printers;
            self.show_manage = true;
            self.show_settings = false;
            self.begin_edit_printer();
        }
        if open_resin_editor {
            self.manage_tab = ManageTab::Resins;
            self.show_manage = true;
            self.show_settings = false;
            self.begin_edit_resin();
        }
    }

    /// Layout stage: objects on the plate + the selected object's transform (the only stage with
    /// active gizmos — drag a gizmo arm to move/rotate/scale; the body and empty space orbit).
    fn layout_tab(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        section(ui, "Objects", |ui| {
            ui.horizontal(|ui| {
                if ui.button(format!("{} Add model…", icons::ADD)).clicked() {
                    self.add_object();
                }
                if let Some(p) = add_shape_menu(ui) {
                    self.add_primitive(p);
                }
                if !self.objects.is_empty() && ui.button("Arrange").clicked() {
                    self.arrange();
                }
                let any_flagged = self.objects.iter().any(|o| !o.health.is_clean());
                if !self.objects.is_empty()
                    && ui
                        .add_enabled(any_flagged, egui::Button::new("Repair all"))
                        .on_hover_text(
                            "Repair every flagged model: weld vertices, drop bad faces, remove \
                             non-manifold fins, fix normals, fill holes",
                        )
                        .on_disabled_hover_text("No mesh issues detected")
                        .clicked()
                {
                    self.repair_all();
                }
            });
            // Snapshot name + lock + mesh health so the row body can mutate `self.objects` without a
            // borrow clash.
            let rows: Vec<(String, bool, bool, String)> = self
                .objects
                .iter()
                .map(|o| {
                    (
                        o.name.clone(),
                        o.locked,
                        o.health.is_clean(),
                        o.health.summary(),
                    )
                })
                .collect();
            if rows.is_empty() {
                ui.weak("No models yet — Add a model to begin.");
            }
            let sel = self.selected;
            let mut new_selected = None;
            let mut to_remove = None;
            let mut to_repair = None;
            let mut to_toggle_lock = None;
            let mut to_start_rename = None;
            let mut to_commit_rename: Option<(usize, String)> = None;
            for (i, (name, locked, clean, summary)) in rows.iter().enumerate() {
                let (locked, clean) = (*locked, *clean);
                ui.horizontal(|ui| {
                    if !clean {
                        ui.colored_label(WARN, icons::WARN)
                            .on_hover_text(format!("Mesh issues: {summary}"));
                    }
                    if self.rename.as_ref().map(|(ri, _)| *ri) == Some(i) {
                        // Inline rename: take the buffer so the TextEdit doesn't hold a `self` borrow.
                        let mut buf = self.rename.take().map(|(_, b)| b).unwrap_or_default();
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut buf)
                                .desired_width(150.0)
                                .id(egui::Id::new(("rename-edit", i))),
                        );
                        if self.rename_focus {
                            resp.request_focus();
                            self.rename_focus = false;
                        }
                        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                        let enter =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if esc {
                            // Cancel: drop the buffer, keep the old name.
                        } else if enter || resp.lost_focus() {
                            to_commit_rename = Some((i, buf)); // Enter or click-away commits.
                        } else {
                            self.rename = Some((i, buf)); // Still editing.
                        }
                    } else {
                        let resp = ui
                            .selectable_label(Some(i) == sel, truncate_name(name, 22))
                            .on_hover_text(name);
                        if resp.clicked() {
                            new_selected = Some(i);
                        }
                        if resp.double_clicked() {
                            to_start_rename = Some(i);
                        }
                        resp.context_menu(|ui| {
                            if ui.button(format!("{} Rename", icons::EDIT)).clicked() {
                                to_start_rename = Some(i);
                                ui.close();
                            }
                        });
                    }
                    // Lock toggle: closed accent lock when locked, dim open lock when free.
                    let lock_btn = if locked {
                        egui::Button::new(egui::RichText::new(icons::LOCK).color(ACCENT))
                            .frame(false)
                    } else {
                        egui::Button::new(egui::RichText::new(icons::UNLOCK).weak()).frame(false)
                    };
                    if ui
                        .add(lock_btn)
                        .on_hover_text(if locked {
                            "Locked against moving/rotating/scaling — click to unlock"
                        } else {
                            "Lock this object so it can't be transformed by accident"
                        })
                        .clicked()
                    {
                        to_toggle_lock = Some(i);
                    }
                    if ui.small_button(icons::REMOVE).clicked() {
                        to_remove = Some(i);
                    }
                    if !clean
                        && ui
                            .small_button("Repair")
                            .on_hover_text(
                                "Weld vertices, drop bad faces, remove non-manifold fins, fix \
                                 normals, fill holes",
                            )
                            .clicked()
                    {
                        to_repair = Some(i);
                    }
                });
            }
            if let Some(i) = new_selected {
                self.selected = Some(i);
                changed = true;
            }
            if let Some((i, new_name)) = to_commit_rename {
                let trimmed = new_name.trim();
                if !trimmed.is_empty() {
                    if let Some(o) = self.objects.get_mut(i) {
                        o.name = trimmed.to_string();
                    }
                    changed = true;
                }
            }
            if let Some(i) = to_start_rename {
                if let Some(o) = self.objects.get(i) {
                    self.rename = Some((i, o.name.clone()));
                    self.rename_focus = true;
                }
            }
            if let Some(i) = to_toggle_lock {
                if let Some(o) = self.objects.get_mut(i) {
                    o.locked = !o.locked;
                }
                changed = true;
            }
            if let Some(i) = to_repair {
                self.repair_object(i);
            }
            if let Some(i) = to_remove {
                self.rename = None; // list indices shift — abandon any in-flight rename
                self.objects.remove(i);
                self.selected = match self.selected {
                    _ if self.objects.is_empty() => None,
                    Some(s) if s == i => None,
                    Some(s) if s > i => Some(s - 1),
                    other => other,
                };
                changed = true;
            }
        });

        if let Some(s) = self.selected {
            let mut do_orient = false;
            let mut do_unlock = false;
            let locked = self.objects.get(s).is_some_and(|o| o.locked);
            section(ui, "Transform", |ui| {
                if locked {
                    ui.horizontal(|ui| {
                        ui.colored_label(ACCENT, format!("{} Locked", icons::LOCK));
                        if ui
                            .button("Unlock")
                            .on_hover_text("Allow moving, rotating and scaling this object again")
                            .clicked()
                        {
                            do_unlock = true;
                        }
                    });
                    ui.add_space(2.0);
                }
                ui.add_enabled_ui(!locked, |ui| {
                    if ui
                        .button(format!("{} Auto-orient", icons::ORIENT))
                        .on_hover_text(
                            "Rotate the model to minimize the area needing support (fewer, shorter \
                             pillars). Precision is set in Settings.",
                        )
                        .clicked()
                    {
                        do_orient = true;
                    }
                    ui.add_space(4.0);
                    form(ui, "transform", |ui| {
                        ui.label("Gizmo").on_hover_text(
                            "Which drag handle shows on the model. Only a drag on a gizmo arm \
                             transforms; a drag on the body or empty space orbits the camera.",
                        );
                        ui.horizontal(|ui| {
                            changed |= ui
                                .selectable_value(&mut self.gizmo_mode, GizmoMode::Translate, "Move")
                                .changed();
                            changed |= ui
                                .selectable_value(&mut self.gizmo_mode, GizmoMode::Rotate, "Rotate")
                                .changed();
                            changed |= ui
                                .selectable_value(&mut self.gizmo_mode, GizmoMode::Scale, "Scale")
                                .changed();
                        });
                        ui.end_row();
                        if let Some(o) = self.objects.get_mut(s) {
                            ui.label("Rotate °")
                                .on_hover_text("Orientation about each axis (degrees). Tilting X/Y regenerates supports.");
                            ui.horizontal(|ui| {
                                changed |= ui
                                    .add(egui::DragValue::new(&mut o.rot[0]).speed(1.0).prefix("X "))
                                    .changed();
                                changed |= ui
                                    .add(egui::DragValue::new(&mut o.rot[1]).speed(1.0).prefix("Y "))
                                    .changed();
                                changed |= ui
                                    .add(egui::DragValue::new(&mut o.rot[2]).speed(1.0).prefix("Z "))
                                    .changed();
                            });
                            ui.end_row();
                            ui.label("Size mm").on_hover_text(
                                "The model's own X/Y/Z size at the current scale (measured before \
                                 rotation). Type a dimension to scale the model to it.",
                            );
                            let base = o.base_size;
                            ui.horizontal(|ui| {
                                for (axis, prefix) in ["X ", "Y ", "Z "].iter().enumerate() {
                                    // Re-read per axis rather than snapshotting the row: with the
                                    // link on, editing X moves Y and Z too, and they should show it
                                    // in the same frame.
                                    let mut mm = o.size_mm()[axis];
                                    let r = ui.add(
                                        egui::DragValue::new(&mut mm)
                                            .speed(0.1)
                                            .range(0.01..=f32::INFINITY)
                                            .max_decimals(3)
                                            .prefix(*prefix)
                                            .suffix(" mm"),
                                    );
                                    // Size is scale in disguise: convert back through the model's
                                    // own extent. A degenerate axis (flat model) has no scale that
                                    // produces a size, so it's left alone rather than divided by 0.
                                    if r.changed() && base[axis] > 1e-6 {
                                        apply_scale_edit(
                                            o,
                                            axis,
                                            mm / base[axis] * 100.0,
                                        );
                                        changed = true;
                                    }
                                }
                            });
                            ui.end_row();
                            ui.label("Scale %").on_hover_text(
                                "Scale per axis (percent of imported size). With the link on, all \
                                 three follow the one you edit; turn it off to stretch a single axis.",
                            );
                            ui.horizontal(|ui| {
                                for (axis, prefix) in ["X ", "Y ", "Z "].iter().enumerate() {
                                    let mut pct = o.scale_pct[axis];
                                    let r = ui.add(
                                        egui::DragValue::new(&mut pct)
                                            .speed(0.5)
                                            .range(SCALE_MIN..=SCALE_MAX)
                                            .prefix(*prefix)
                                            .suffix(" %"),
                                    );
                                    if r.changed() {
                                        apply_scale_edit(o, axis, pct);
                                        changed = true;
                                    }
                                }
                                let (icon, hint) = if o.scale_locked {
                                    (
                                        icons::LINK,
                                        "Axes are linked — editing one scales the model uniformly. \
                                         Click to unlink and scale each axis on its own.",
                                    )
                                } else {
                                    (
                                        icons::UNLINK,
                                        "Axes are independent — each scales on its own (the model \
                                         can be stretched). Click to re-link; the current \
                                         proportions are kept.",
                                    )
                                };
                                if ui
                                    .selectable_label(o.scale_locked, icon)
                                    .on_hover_text(hint)
                                    .clicked()
                                {
                                    // Re-linking keeps the shape it has now: the ratios are frozen
                                    // as-is and subsequent edits move all three together. (Snapping
                                    // back to uniform here would silently undo deliberate work.)
                                    o.scale_locked = !o.scale_locked;
                                    changed = true;
                                }
                            });
                            ui.end_row();
                            ui.label("Position mm").on_hover_text(
                                "Placement on the plate: X/Y across the bed, Z lifts off the plate.",
                            );
                            ui.horizontal(|ui| {
                                changed |= ui
                                    .add(egui::DragValue::new(&mut o.pos[0]).speed(0.5).prefix("X "))
                                    .changed();
                                changed |= ui
                                    .add(egui::DragValue::new(&mut o.pos[1]).speed(0.5).prefix("Y "))
                                    .changed();
                                changed |= ui
                                    .add(egui::DragValue::new(&mut o.pos[2]).speed(0.5).prefix("Z "))
                                    .changed();
                            });
                            ui.end_row();
                        }
                    });
                });
            });
            if do_unlock {
                if let Some(o) = self.objects.get_mut(s) {
                    o.locked = false;
                }
                changed = true;
            }
            if do_orient {
                self.auto_orient(s);
            }
        } else if !self.objects.is_empty() {
            ui.weak("Select an object to move, rotate or scale it.");
        }
        if changed {
            // A numeric field being dragged changes the transform every frame, exactly like a
            // gizmo drag, so it takes the same cheap path; typed values and clicks rebuild at once.
            if ui.ctx().dragged_id().is_some() && self.selected.is_some() {
                self.mark_live_transform();
            } else {
                self.needs_rebuild = true;
            }
        }
    }

    /// Prepare stage: model-prep tools for the selected object — hollow, drain holes, supports, rafts.
    /// No transform gizmos here, so working on holes/supports never nudges the model.
    /// Prepare stage: an object picker + a Lychee-style tool strip (Hollow | Drain holes |
    /// Supports) showing exactly **one** tool's panel at a time. The active tool owns viewport
    /// clicks (Drain places/removes holes, Supports▸Edit edits supports); Hollow is the neutral
    /// tool, so clicks keep selecting objects. Esc from any tool returns to Hollow.
    fn prepare_tab(&mut self, ui: &mut egui::Ui) {
        if self.objects.is_empty() {
            ui.weak("Add a model in the Layout stage to prepare it.");
            return;
        }
        self.object_picker_row(ui);
        self.prepare_tool_strip(ui);
        ui.separator();
        let Some(s) = self.selected else {
            ui.weak("Pick an object above.");
            return;
        };
        match self.prepare_tool {
            PrepareTool::Hollow => self.hollow_panel(ui, s),
            PrepareTool::Drain => self.drain_panel(ui, s),
            PrepareTool::Supports => self.supports_panel(ui, s),
        }
        // Esc backs any click-capturing tool out to the neutral one — unless a modal is open
        // (the overlay closes on Esc itself; without this guard one keypress would do both).
        if self.prepare_tool != PrepareTool::Hollow
            && !self.show_settings
            && !self.show_manage
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.set_prepare_tool(PrepareTool::Hollow);
        }
    }

    /// Compact object selector at the top of Prepare — the way to switch objects while a tool
    /// (Drain / Supports▸Edit) is capturing viewport clicks. Switching drops the support-marker
    /// selection (it indexes the old object's structure) but keeps the active tool.
    fn object_picker_row(&mut self, ui: &mut egui::Ui) {
        let names: Vec<String> = self.objects.iter().map(|o| o.name.clone()).collect();
        let current = self.selected.and_then(|s| names.get(s).cloned());
        let mut pick: Option<usize> = None;
        form(ui, "prepare-object-row", |ui| {
            ui.label("Object")
                .on_hover_text("Which object the tools below act on — switch objects without leaving the active tool.");
            egui::ComboBox::from_id_salt("prepare-object")
                .selected_text(current.unwrap_or_else(|| "Select an object…".into()))
                .show_ui(ui, |ui| {
                    for (i, n) in names.iter().enumerate() {
                        if ui.selectable_label(self.selected == Some(i), n).clicked() {
                            pick = Some(i);
                        }
                    }
                });
            ui.end_row();
        });
        if let Some(i) = pick {
            if self.selected != Some(i) {
                self.selected = Some(i);
                self.selected_support = None;
                self.hovered_support = None;
                self.needs_rebuild = true;
            }
        }
    }

    /// The segmented Prepare tool strip: selecting a tool shows its panel and activates its
    /// viewport behavior — there are no separate "start placing" buttons anymore.
    fn prepare_tool_strip(&mut self, ui: &mut egui::Ui) {
        let opts = PrepareTool::ALL.map(|t| (t, t.label()));
        if let Some(t) = segmented(ui, "prepare-tools", self.prepare_tool, &opts, 26.0) {
            self.set_prepare_tool(t);
        }
    }

    /// Hollow tool panel (the neutral tool — no viewport click behavior).
    fn hollow_panel(&mut self, ui: &mut egui::Ui, s: usize) {
        let mut do_hollow = false;
        let mut do_solid = false;
        let mut set_infill: Option<Option<oni_geo::Infill>> = None;
        let infill = self.objects.get(s).and_then(|o| o.infill);
        let pending = self
            .objects
            .get(s)
            .is_some_and(|o| self.hollow_pending(o.id));
        // A distorted model can't have one wall figure: the shell is carved in the model's own frame,
        // so each axis's scale stretches it. We guarantee the *minimum* (see `pump_hollow_queue`) and
        // say so here, on the field that sets the number, as well as on the status line.
        let spread = self
            .objects
            .get(s)
            .filter(|o| o.non_uniform_scale())
            .map(|o| wall_spread(o.scale_pct));
        section(ui, "Hollow", |ui| {
            let has = self
                .objects
                .get(s)
                .map(|o| o.hollow_shell.is_some())
                .unwrap_or(false);
            form(ui, "hollow", |ui| {
                let mut hint = "Thickness of the shell left behind (mm). Thinner saves resin but risks weak/warped walls; hollowing carves an inner shell this far inside the surface.".to_string();
                if let Some(spread) = spread {
                    hint.push_str(&format!(
                        "\n\nThis model is scaled differently per axis, so one wall figure can't \
                         hold everywhere: the shell is at least this thick, up to ×{spread:.2} \
                         along the most-stretched axis."
                    ));
                }
                ui.label("Wall thickness").on_hover_text(hint);
                ui.add(
                    egui::DragValue::new(&mut self.hollow_wall_mm)
                        .speed(0.1)
                        .range(0.2..=10.0)
                        .suffix(" mm"),
                );
                ui.end_row();
            });
            ui.add_space(2.0);
            ui.add_enabled_ui(!pending, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .button("Hollow")
                        .on_hover_text("Carve the cavity at the wall thickness above (background).")
                        .clicked()
                    {
                        do_hollow = true;
                    }
                    if has
                        && ui
                            .button("Solid")
                            .on_hover_text("Remove the cavity and make the model solid again.")
                            .clicked()
                    {
                        do_solid = true;
                    }
                });
            });
            if pending {
                ui.weak("Hollowing… (running in the background)");
            } else if has {
                ui.weak("Hollow · outer surface unchanged; the cap / 2D preview show the cavity.");
            } else {
                ui.weak("Solid · Hollow offsets an inner shell inward by the wall thickness.");
            }

            // Infill only means something once there's a cavity to put it in.
            if has {
                ui.add_space(6.0);
                let mut on = infill.is_some();
                let mut cfg = infill.unwrap_or_default();
                if ui
                    .checkbox(&mut on, "Infill")
                    .on_hover_text(
                        "Stiffen a thin shell with a lattice inside the cavity. Struts are drawn \
                         straight into each layer at print resolution — no mesh is built — and the \
                         pattern stays fixed to the model, so rotating it doesn't reshuffle the \
                         infill.\n\nKeep it sparse: infill raises the cross-section per layer, and \
                         with it the peel force you hollowed the model to reduce.",
                    )
                    .changed()
                {
                    set_infill = Some(on.then_some(cfg));
                }
                if on {
                    form(ui, "infill", |ui| {
                        ui.label("Cell size").on_hover_text(
                            "Spacing between struts (mm). Bigger cells mean a lighter, more open \
                             lattice that resin drains through more freely.",
                        );
                        let mut changed = ui
                            .add(
                                egui::DragValue::new(&mut cfg.cell_mm)
                                    .speed(0.1)
                                    .range(1.0..=20.0)
                                    .suffix(" mm"),
                            )
                            .changed();
                        ui.end_row();
                        ui.label("Strut").on_hover_text(
                            "Strut diameter (mm). Below roughly twice your layer height the struts \
                             get fragile and may not survive cleaning.",
                        );
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut cfg.strut_mm)
                                    .speed(0.05)
                                    .range(0.2..=5.0)
                                    .suffix(" mm"),
                            )
                            .changed();
                        ui.end_row();
                        if changed {
                            set_infill = Some(Some(cfg));
                        }
                    });
                    ui.weak(format!(
                        "≈{:.0}% of the cavity solid · re-run the pre-flight after changing this.",
                        cfg.solid_fraction() * 100.0
                    ));
                }
            }
        });
        if let Some(next) = set_infill {
            if let Some(o) = self.objects.get_mut(s) {
                o.infill = next;
            }
            // The lattice is sliced material, so the last pre-flight no longer describes this model.
            self.needs_rebuild = true;
            self.preview_dirty = true;
        }
        if do_hollow {
            self.hollow_object(s);
        }
        if do_solid {
            self.solidify_object(s);
        }
        // Pre-flight check, reachable here (right after hollowing) and in the Drain panel.
        self.preflight_section(ui);
    }

    /// The pre-flight control, shared by the **Hollow** and **Drain** tool panels so it's reachable
    /// wherever you'd think to check. One pass flags **resin traps** (enclosed voids, magenta boxes)
    /// and **islands** (material not connected to the plate — including in pre-supported/supportless
    /// models — red attention balls). Whole-plate, backgrounded (see `run_preflight_check`); also
    /// runs automatically when you Slice. Browsing/fixing the balls is the shared attention browser.
    fn preflight_section(&mut self, ui: &mut egui::Ui) {
        let mut do_check = false;
        let mut do_focus: Option<usize> = None;
        let mut do_fix = false;
        let mut set_topic: Option<Option<PreflightTopic>> = None;
        let running = self.preflight_job.is_some();
        let counts: Vec<(PreflightTopic, usize)> = PreflightTopic::ALL
            .iter()
            .map(|&t| (t, self.topic_points(t).len()))
            .collect();
        let total: usize = counts.iter().map(|(_, n)| n).sum();
        let focused = self.preflight_topic;
        let sel = self.selected_attention;
        let bare_roofs = self
            .objects
            .iter()
            .filter(|o| o.hollow_shell.is_some() && !o.support_cfg.support_internal)
            .count();

        section(ui, "Pre-flight checks", |ui| {
            if running {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("Checking all objects…");
                });
                return;
            }
            match focused {
                // ---------------------------------------------------------------- overview
                None => {
                    ui.add_enabled_ui(!self.objects.is_empty(), |ui| {
                        if ui
                            .button("Check for problems")
                            .on_hover_text(
                                "Voxelizes each object's final printable geometry (hollow, drains, \
                                 supports) and flags enclosed voids, pockets that fight the peel, \
                                 and material not connected to the plate.",
                            )
                            .clicked()
                        {
                            do_check = true;
                        }
                    });
                    if total == 0 {
                        ui.weak(
                            "Flags traps, suction cups and floating geometry. Also runs on Slice.",
                        );
                    }
                    // One row per problem class, worst first. Each is its own job of work.
                    for &(topic, n) in counts.iter().filter(|(_, n)| *n > 0) {
                        ui.horizontal(|ui| {
                            let c = topic.color();
                            let tint = egui::Color32::from_rgb(
                                (c[0] * 255.0) as u8,
                                (c[1] * 255.0) as u8,
                                (c[2] * 255.0) as u8,
                            );
                            ui.colored_label(tint, if topic.is_critical() { icons::WARN } else { "●" });
                            if ui
                                .button(format!("{n} {} ▸", topic.label().to_lowercase()))
                                .on_hover_text(format!(
                                    "{} — {}.\n\nOpens a focused step: the viewport shows only these, \
                                     and you can walk them one at a time.",
                                    topic.label(),
                                    topic.consequence()
                                ))
                                .clicked()
                            {
                                set_topic = Some(Some(topic));
                            }
                        });
                    }
                    // A *setting*, not a detection — so it can't be a browsable topic, but it has to
                    // be said here: no check will ever flag a bare cavity roof. The roof stays
                    // attached to its walls, so it is neither an island nor an overhang the
                    // generator reports; it just sags, and the user chose that.
                    if bare_roofs > 0 {
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(WARN, icons::WARN);
                            ui.weak(format!(
                                "{bare_roofs} hollow object{} printing with support inside hollows \
                                 off — the cavity roof spans unsupported and may sag or tear. \
                                 Nothing above detects this.",
                                if bare_roofs == 1 { "" } else { "s" }
                            ));
                        });
                    }
                    last_scan_line(ui, self.last_scan.as_ref());
                }
                // ---------------------------------------------------------------- one topic
                Some(topic) => {
                    let n = counts
                        .iter()
                        .find(|(t, _)| *t == topic)
                        .map(|(_, n)| *n)
                        .unwrap_or(0);
                    match topic_step_ui(ui, topic, n, sel, true) {
                        Some(TopicAction::Back) => set_topic = Some(None),
                        Some(TopicAction::Focus(i)) => do_focus = Some(i),
                        Some(TopicAction::Fix) => do_fix = true,
                        None => {}
                    }
                }
            }
        });

        if let Some(t) = set_topic {
            self.preflight_topic = t;
            self.selected_attention = None;
            self.needs_rebuild = true;
        }
        if do_check {
            self.run_preflight_check();
        }
        if let Some(i) = do_focus {
            self.focus_attention(i);
        }
        if do_fix {
            self.fix_focused_finding();
        }
    }

    /// Apply the focused topic's remedy to the selected finding: a drain/vent for a cavity, a manual
    /// support for an island or overhang. Re-runs the pre-flight afterwards so a fixed problem
    /// actually leaves the list.
    fn fix_focused_finding(&mut self) {
        let (Some(topic), Some(i)) = (self.preflight_topic, self.selected_attention) else {
            return;
        };
        let Some(&ap) = self.topic_points(topic).get(i) else {
            return;
        };
        match topic {
            PreflightTopic::Traps | PreflightTopic::Cups => self.drill_vent_at(ap.object, ap.pos),
            PreflightTopic::Islands | PreflightTopic::Overhangs => {
                self.add_support_at_attention(ap)
            }
        }
    }

    /// Drain-hole tool panel — while this tool is selected, viewport clicks add/remove holes
    /// (the how-to lives in the status bar, not here).
    fn drain_panel(&mut self, ui: &mut egui::Ui, s: usize) {
        let mut do_clear_drain = false;
        section(ui, "Drain holes", |ui| {
            let count = self
                .objects
                .get(s)
                .map(|o| o.drain_holes.len())
                .unwrap_or(0);
            form(ui, "drain", |ui| {
                ui.label("Diameter")
                    .on_hover_text("Diameter of each drain channel (mm). The depth auto-derives from the hollow wall so a hole always reaches the cavity.");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut self.drain_diameter_mm)
                            .speed(0.1)
                            .range(1.0..=8.0)
                            .suffix(" mm"),
                    );
                    if count > 0
                        && ui
                            .button("Clear")
                            .on_hover_text("Remove all drain holes from this object.")
                            .clicked()
                    {
                        do_clear_drain = true;
                    }
                });
                ui.end_row();
            });
            ui.weak(format!(
                "{count} hole(s) · click the surface to add, a hole to remove."
            ));
        });
        if do_clear_drain {
            if let Some(o) = self.objects.get_mut(s) {
                o.drain_holes.clear();
            }
            self.needs_rebuild = true;
            self.status = "Cleared drain holes.".to_string();
        }
        // Pre-flight trap check, also reachable here so you can re-check right after draining.
        self.preflight_section(ui);
    }

    /// Supports tool panel: Auto | Raft | Edit sub-mode pills, one sub-view at a time. Edit is
    /// the only sub-mode that captures viewport clicks; Generate/Clear are shown for Auto + Raft
    /// (Edit regenerates implicitly per click).
    fn supports_panel(&mut self, ui: &mut egui::Ui, s: usize) {
        let opts = SupportsMode::ALL.map(|m| (m, m.label()));
        if let Some(m) = segmented(ui, "supports-mode", self.supports_mode, &opts, 22.0) {
            self.set_supports_mode(m);
        }
        match self.supports_mode {
            SupportsMode::Auto => self.supports_auto_view(ui, s),
            SupportsMode::Raft => self.raft_view(ui, s),
            SupportsMode::Edit => self.supports_edit_view(ui, s),
        }
        if self.supports_mode == SupportsMode::Edit {
            return;
        }

        let mut do_generate = false;
        let mut do_clear = false;
        let mut do_cancel = false;
        let has = self
            .objects
            .get(s)
            .map(|o| o.supports.is_some())
            .unwrap_or(false);
        let count = self
            .objects
            .get(s)
            .and_then(|o| o.supports.as_ref())
            .map(|x| x.tips.len())
            .unwrap_or(0);
        let pending = self
            .objects
            .get(s)
            .map(|o| self.support_gen_pending(o.id))
            .unwrap_or(false);
        ui.add_space(4.0);
        if pending {
            // Generation is running on a background thread — offer an abort, not the buttons.
            ui.horizontal(|ui| {
                ui.spinner();
                if ui.button("Cancel").clicked() {
                    do_cancel = true;
                }
            });
            ui.weak("Generating supports… (running in the background)");
        } else {
            ui.horizontal(|ui| {
                if ui.button("Generate supports").clicked() {
                    do_generate = true;
                }
                if has && ui.button("Clear").clicked() {
                    do_clear = true;
                }
            });
            if has {
                ui.weak(format!("{count} supports on this object."));
            } else {
                ui.weak("No supports yet — Generate to analyze overhangs + islands.");
            }
            ui.weak("Raft + elevation apply on the next Generate.");
        }

        if do_generate {
            // Generate always (re)enables the auto layer; manual edits stay applied on top.
            if let Some(o) = self.objects.get_mut(s) {
                o.support_edits.manual_only = false;
            }
            self.generate_supports(s);
        }
        if do_clear {
            self.clear_supports(s);
        }
        if do_cancel {
            if let Some(id) = self.objects.get(s).map(|o| o.id) {
                self.cancel_support_gen(id);
            }
            // The dispatch lifted the model for the pending pillars; nothing landed, so re-seat it.
            if let Some(o) = self.objects.get_mut(s) {
                if o.supports.is_none() {
                    o.support_lift_mm = 0.0;
                    self.needs_rebuild = true;
                }
            }
            self.status = "Support generation cancelled.".to_string();
        }
    }

    /// The Auto sub-view: Density/Strength presets up front, the numeric tuning folded away
    /// behind a collapsed "Advanced" header (Lychee-style — presets are the primary interface).
    /// Every setting edits object `s`'s own `support_cfg` (a per-object property, persisted with
    /// the project) via a local copy written back at the end.
    fn supports_auto_view(&mut self, ui: &mut egui::Ui, s: usize) {
        let Some(mut cfg) = self.objects.get(s).map(|o| o.support_cfg) else {
            return;
        };
        section(ui, "Auto-support", |ui| {
            // The preset combos are **derived from the object's config**, never stored: they show
            // whichever preset the numbers currently match — "Custom" otherwise — so they always
            // agree with Advanced, follow the selected object, and restore correctly from a saved
            // project (the numbers are what persists).
            let density = SupportDensity::ALL
                .into_iter()
                .find(|d| (d.spacing_mm() - cfg.point_spacing_mm).abs() < 1e-4);
            let strength = SupportStrength::ALL.into_iter().find(|s| {
                let (p, c, b) = s.radii();
                (cfg.pillar_radius_mm - p).abs() < 1e-4
                    && (cfg.contact_radius_mm - c).abs() < 1e-4
                    && (cfg.base_radius_mm - b).abs() < 1e-4
                    && (cfg.contact_depth_mm - s.depth_mm()).abs() < 1e-4
            });
            form(ui, "supports-presets", |ui| {
                ui.label("Density").on_hover_text(
                    "How many support points — closer spacing means more, denser supports.",
                );
                egui::ComboBox::from_id_salt("sup-density")
                    .selected_text(density.map_or("Custom", |d| d.label()))
                    .show_ui(ui, |ui| {
                        for d in SupportDensity::ALL {
                            if ui.selectable_label(density == Some(d), d.label()).clicked() {
                                cfg.point_spacing_mm = d.spacing_mm();
                            }
                        }
                    });
                ui.end_row();
                ui.label("Strength").on_hover_text(
                    "Support thickness preset — sets pillar, tip and foot radii plus tip depth.",
                );
                egui::ComboBox::from_id_salt("sup-strength")
                    .selected_text(strength.map_or("Custom", |s| s.label()))
                    .show_ui(ui, |ui| {
                        for st in SupportStrength::ALL {
                            if ui
                                .selectable_label(strength == Some(st), st.label())
                                .clicked()
                            {
                                apply_strength(st, &mut cfg);
                            }
                        }
                    });
                ui.end_row();
            });
            let d = SupportConfig::default();
            // One param per row, grid-aligned (label | value ↺). A reset ↺ appears only when the
            // value differs from its default. Advanced starts open (show everything) but collapses.
            egui::CollapsingHeader::new("Advanced")
                .id_salt("supports-advanced")
                .default_open(true)
                .show(ui, |ui| {
                    form(ui, "supports-advanced-grid", |ui| {
                        ui.label("Overhang °")
                            .on_hover_text("Downward faces shallower than this angle from horizontal need support (higher = more gets supported).");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut cfg.overhang_angle_deg).speed(1.0).suffix(" °"));
                            reset_btn(ui, &mut cfg.overhang_angle_deg, d.overhang_angle_deg, "the overhang angle");
                        });
                        ui.end_row();
                        ui.label("Spacing")
                            .on_hover_text("Target distance between support points on overhangs and islands (mm).");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut cfg.point_spacing_mm).speed(0.1).suffix(" mm"));
                            reset_btn(ui, &mut cfg.point_spacing_mm, d.point_spacing_mm, "spacing");
                        });
                        ui.end_row();
                        ui.label("Pillar radius")
                            .on_hover_text("Radius of the support pillar body (mm).");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut cfg.pillar_radius_mm).speed(0.05).suffix(" mm"));
                            reset_btn(ui, &mut cfg.pillar_radius_mm, d.pillar_radius_mm, "the pillar radius");
                        });
                        ui.end_row();
                        ui.label("Tip radius")
                            .on_hover_text("Radius where the tip touches the model (mm) — smaller leaves a smaller scar.");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut cfg.contact_radius_mm).speed(0.01).suffix(" mm"));
                            reset_btn(ui, &mut cfg.contact_radius_mm, d.contact_radius_mm, "the tip radius");
                        });
                        ui.end_row();
                        ui.label("Tip depth")
                            .on_hover_text("How far the tip's spike embeds past the surface (mm). Deeper grips better but scars more; the buried part tapers to a point so it snaps off cleanly.");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut cfg.contact_depth_mm).speed(0.01).range(0.05..=1.0).suffix(" mm"));
                            reset_btn(ui, &mut cfg.contact_depth_mm, d.contact_depth_mm, "the tip depth");
                        });
                        ui.end_row();
                        ui.label("Elevation")
                            .on_hover_text("Lift the model off the plate when generating supports so the pillars (and a raft) have room underneath (0 = flat).");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut cfg.lift_mm).speed(0.5).range(0.0..=50.0).suffix(" mm"));
                            reset_btn(ui, &mut cfg.lift_mm, d.lift_mm, "the elevation");
                        });
                        ui.end_row();
                        ui.label("On model")
                            .on_hover_text("Let pillars land on lower model surfaces instead of always routing to the plate.");
                        ui.checkbox(&mut cfg.allow_on_model, "Allow supports on model");
                        ui.end_row();
                        ui.label("Inside")
                            .on_hover_text(
                                "Support overhangs on a hollow model's inner surface — mainly the \
                                 cavity roof, which is a real unsupported span.\n\nTurning this off \
                                 is a trade, not a cleanup: the roof then prints as a bare bridge \
                                 and can sag or tear away from the walls. But internal pillars are \
                                 sealed in the part forever, add resin exactly where hollowing \
                                 removed it, and show through a clear resin.\n\nDetached islands \
                                 inside the cavity are still anchored either way — that material \
                                 would otherwise fall into the vat.",
                            );
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut cfg.support_internal, "Support inside hollows");
                            reset_btn(
                                ui,
                                &mut cfg.support_internal,
                                d.support_internal,
                                "internal support",
                            );
                        });
                        ui.end_row();
                        ui.label("Bracing")
                            .on_hover_text("X-cross braces between neighbouring pillars, regenerated live with every support change.");
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut cfg.bracing.enabled, "Enabled");
                            reset_btn(ui, &mut cfg.bracing, d.bracing, "all bracing settings");
                        });
                        ui.end_row();
                        if cfg.bracing.enabled {
                            ui.label("  Interval")
                                .on_hover_text("Pillars taller than this get braced, one X per interval of shared height (mm).");
                            ui.add(egui::DragValue::new(&mut cfg.bracing.max_unbraced_height_mm).speed(0.5).suffix(" mm"));
                            ui.end_row();
                            ui.label("  Max span")
                                .on_hover_text("Only pillars closer together than this brace to each other (mm).");
                            ui.add(egui::DragValue::new(&mut cfg.bracing.max_span_mm).speed(0.2).suffix(" mm"));
                            ui.end_row();
                            ui.label("  Brace radius")
                                .on_hover_text("Radius of each brace strut (mm).");
                            ui.add(egui::DragValue::new(&mut cfg.bracing.radius_mm).speed(0.02).suffix(" mm"));
                            ui.end_row();
                        }
                    });
                });
            // Clamps run unconditionally — the presets above write these fields even while the
            // Advanced foldout is closed.
            cfg.overhang_angle_deg = cfg.overhang_angle_deg.clamp(5.0, 85.0);
            cfg.point_spacing_mm = cfg.point_spacing_mm.clamp(0.5, 20.0);
            cfg.pillar_radius_mm = cfg.pillar_radius_mm.clamp(0.1, 3.0);
            cfg.contact_radius_mm = cfg.contact_radius_mm.clamp(0.05, 1.0);
            cfg.contact_depth_mm = cfg.contact_depth_mm.clamp(0.05, 1.0);
            cfg.bracing.max_unbraced_height_mm =
                cfg.bracing.max_unbraced_height_mm.clamp(2.0, 100.0);
            cfg.bracing.max_span_mm = cfg.bracing.max_span_mm.clamp(1.0, 30.0);
            cfg.bracing.radius_mm = cfg.bracing.radius_mm.clamp(0.1, 2.0);
        });
        if let Some(o) = self.objects.get_mut(s) {
            o.support_cfg = cfg;
        }
    }

    /// The Edit sub-view (manual supports): while active, viewport clicks add supports on the
    /// surface and select markers — the how-to lives in the status bar. This panel holds the
    /// placement class, the standing-edits summary, and the selected support's card.
    fn supports_edit_view(&mut self, ui: &mut egui::Ui, s: usize) {
        let mut do_remove = false;
        let mut set_strength: Option<Option<SupportStrength>> = None;
        let mut set_depth: Option<Option<f32>> = None;
        section(ui, "Manual edit", |ui| {
            // Standing edits summary (state, not hints).
            if let Some(o) = self.objects.get(s) {
                let e = &o.support_edits;
                if !e.is_empty() {
                    ui.weak(format!(
                        "{} manual · {} removed · {} override(s){}",
                        e.added.len(),
                        e.removed.len(),
                        e.overrides.len() + e.depth_overrides.len(),
                        if e.manual_only { " · manual-only" } else { "" }
                    ));
                }
            }

            // Placement class for new supports; "Default" = the global preset (Auto sub-mode).
            form(ui, "place-as", |ui| {
                ui.label("Place as")
                    .on_hover_text("Strength class for supports you add by clicking the surface. Default = the object's global preset.");
                egui::ComboBox::from_id_salt("place-as")
                    .selected_text(self.place_strength.map_or("Default", |c| c.label()))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.place_strength, None, "Default");
                        for c in SupportStrength::ALL {
                            ui.selectable_value(&mut self.place_strength, Some(c), c.label());
                        }
                    });
                ui.end_row();
            });

            if let Some(SupportSel::Tip(i)) = self.selected_support {
                ui.separator();
                let (kind_label, cur, cur_depth) = {
                    let p = self.point_for_tip(s, i);
                    let manual = p.is_some_and(|p| p.kind == SupportPointKind::Manual);
                    (
                        if manual {
                            "Manual support"
                        } else {
                            "Auto support"
                        },
                        p.and_then(|p| p.strength),
                        p.and_then(|p| p.depth_mm),
                    )
                };
                ui.strong(format!("Selected: {kind_label}"));
                {
                    let default_depth = cur.map(|c| c.depth_mm()).unwrap_or_else(|| {
                        self.objects
                            .get(s)
                            .map(|o| o.support_cfg.contact_depth_mm)
                            .unwrap_or(0.2)
                    });
                    form(ui, "sel-support", |ui| {
                        let mut sel_class = cur;
                        ui.label("Strength")
                            .on_hover_text("Override this one support's thickness class. Default = the object's global preset.");
                        egui::ComboBox::from_id_salt("sel-strength")
                            .selected_text(sel_class.map_or("Default", |c| c.label()))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut sel_class, None, "Default");
                                for c in SupportStrength::ALL {
                                    ui.selectable_value(&mut sel_class, Some(c), c.label());
                                }
                            });
                        ui.end_row();
                        if sel_class != cur {
                            set_strength = Some(sel_class);
                        }
                        // Tip depth: shows the resolved value (override > class default > the
                        // object's global setting); editing creates a per-support override, the ↺
                        // clears it back to the default — the app-wide reset convention.
                        ui.label("Tip depth")
                            .on_hover_text("How far this support's spike embeds past the surface (mm). Editing sets a per-support override.");
                        ui.horizontal(|ui| {
                            let resolved = cur_depth.unwrap_or(default_depth);
                            let mut v = resolved;
                            let resp = ui.add(
                                egui::DragValue::new(&mut v)
                                    .speed(0.01)
                                    .range(0.05..=1.0)
                                    .suffix(" mm"),
                            );
                            if resp.changed() && (v - resolved).abs() > 1e-6 {
                                set_depth = Some(Some(v.clamp(0.05, 1.0)));
                            }
                            if cur_depth.is_some()
                                && ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new(icons::RESET).size(11.0).weak(),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_text(
                                        "Overridden — reset to the class/global default depth",
                                    )
                                    .clicked()
                            {
                                set_depth = Some(None);
                            }
                        });
                        ui.end_row();
                    });
                }
                if ui
                    .button(format!("{} Remove (Del)", icons::DELETE))
                    .on_hover_text("Delete this support (or press Del).")
                    .clicked()
                {
                    do_remove = true;
                }
            } else {
                ui.weak("No support selected.");
            }

            // Del removes the selection (Esc is handled tab-wide in `prepare_tab`). Skipped while
            // a text field has focus so typing in a DragValue can't trigger it.
            if !ui.ctx().egui_wants_keyboard_input()
                && ui.input(|i| i.key_pressed(egui::Key::Delete))
                && self.selected_support.is_some()
            {
                do_remove = true;
            }
        });
        // The same focused step the pre-flight panel shows, for the two topics a support fixes —
        // one browser, one index space. Picking a topic here also narrows the viewport to it.
        let mut do_focus: Option<usize> = None;
        let mut do_add = false;
        let mut set_topic: Option<Option<PreflightTopic>> = None;
        let support_topics = [PreflightTopic::Islands, PreflightTopic::Overhangs];
        let counts: Vec<usize> = support_topics
            .iter()
            .map(|&t| self.topic_points(t).len())
            .collect();
        if counts.iter().any(|&n| n > 0) {
            let focused = self.preflight_topic.filter(|t| support_topics.contains(t));
            let sel = self.selected_attention;
            section(ui, "Needs support", |ui| match focused {
                Some(topic) => {
                    let n = counts[support_topics.iter().position(|t| *t == topic).unwrap_or(0)];
                    match topic_step_ui(ui, topic, n, sel, true) {
                        Some(TopicAction::Back) => set_topic = Some(None),
                        Some(TopicAction::Focus(i)) => do_focus = Some(i),
                        Some(TopicAction::Fix) => do_add = true,
                        None => {}
                    }
                }
                None => {
                    ui.weak("Work one kind at a time:");
                    for (&topic, &n) in support_topics.iter().zip(&counts) {
                        if n > 0
                            && ui
                                .button(format!("{n} {} ▸", topic.label().to_lowercase()))
                                .on_hover_text(topic.consequence())
                                .clicked()
                        {
                            set_topic = Some(Some(topic));
                        }
                    }
                }
            });
        }
        if let Some(t) = set_topic {
            self.preflight_topic = t;
            self.selected_attention = None;
            self.needs_rebuild = true;
        }
        if let Some(class) = set_strength {
            self.set_selected_strength(class);
        }
        if let Some(depth) = set_depth {
            self.set_selected_depth(depth);
        }
        if do_remove {
            self.remove_selected_support();
        }
        if let Some(i) = do_focus {
            self.focus_attention(i);
        }
        if do_add {
            self.fix_focused_finding();
        }
    }

    /// The Raft sub-view of the Supports tool (applied on the next Generate). Raft settings live
    /// inside object `s`'s own `support_cfg` (per-object, persisted with the project).
    fn raft_view(&mut self, ui: &mut egui::Ui, s: usize) {
        let Some(mut cfg) = self.objects.get(s).map(|o| o.support_cfg) else {
            return;
        };
        section(ui, "Raft", |ui| {
            let mut style_sel: Option<RaftStyle> = cfg.raft.map(|r| r.style);
            let label = match style_sel {
                None => "None",
                Some(RaftStyle::Solid) => "Solid",
                Some(RaftStyle::Grid) => "Grid",
                Some(RaftStyle::Lip) => "Lip",
                Some(RaftStyle::Voronoi) => "Voronoi",
            };
            form(ui, "raft-type", |ui| {
                ui.label("Type").on_hover_text(
                    "Base platform under the supports for plate adhesion + easy removal. None = pillars go straight to the plate.",
                );
                egui::ComboBox::from_id_salt("raft-type")
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut style_sel, None, "None");
                        ui.selectable_value(&mut style_sel, Some(RaftStyle::Solid), "Solid");
                        ui.selectable_value(&mut style_sel, Some(RaftStyle::Grid), "Grid");
                        ui.selectable_value(&mut style_sel, Some(RaftStyle::Lip), "Lip");
                        ui.selectable_value(&mut style_sel, Some(RaftStyle::Voronoi), "Voronoi");
                    });
                ui.end_row();
            });
            // Apply the choice, preserving the other params across style switches.
            match style_sel {
                None => cfg.raft = None,
                Some(style) => {
                    let mut r = cfg.raft.unwrap_or_default();
                    r.style = style;
                    cfg.raft = Some(r);
                }
            }

            if let Some(r) = cfg.raft.as_mut() {
                // Per-field resets against the raft defaults (never the raft Type itself: its
                // default is None, and a subtle reset icon must not delete the raft).
                let rd = oni_geo::support::Raft::default();
                form(ui, "raft-params", |ui| {
                    ui.label("Footprint")
                        .on_hover_text("Hull hugs the support cloud (organic); Rectangle is a square bounding box.");
                    egui::ComboBox::from_id_salt("raft-footprint")
                        .selected_text(match r.footprint {
                            RaftFootprint::Hull => "Hull (organic)",
                            RaftFootprint::Rectangle => "Rectangle (square)",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut r.footprint,
                                RaftFootprint::Hull,
                                "Hull (organic)",
                            );
                            ui.selectable_value(
                                &mut r.footprint,
                                RaftFootprint::Rectangle,
                                "Rectangle (square)",
                            );
                        });
                    ui.end_row();
                    ui.label("Thickness").on_hover_text(
                        "Height of the raft slab (mm). The default is about 15 layers at 35 µm — \
                         enough to survive the scrape and hold the bottom layers down. Every extra \
                         layer is resin, print time and peel force on a part you throw away.",
                    );
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut r.thickness_mm)
                                .speed(0.05)
                                .range(0.2..=10.0)
                                .suffix(" mm"),
                        );
                        reset_btn(ui, &mut r.thickness_mm, rd.thickness_mm, "the thickness");
                    });
                    ui.end_row();
                    ui.label("Margin")
                        .on_hover_text("How far the raft extends past the support footprint (mm). Also the budget the beveled rim draws from.");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut r.margin_mm)
                                .speed(0.1)
                                .range(0.0..=20.0)
                                .suffix(" mm"),
                        );
                        reset_btn(ui, &mut r.margin_mm, rd.margin_mm, "the margin");
                    });
                    ui.end_row();
                    // The scoop-under rim, applied by every style.
                    ui.label("Edge").on_hover_text(
                        "Height of the raft's thin outer edge — what a scraper slides under (mm).",
                    );
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut r.edge_height_mm)
                                .speed(0.05)
                                .range(0.05..=2.0)
                                .suffix(" mm"),
                        );
                        reset_btn(
                            ui,
                            &mut r.edge_height_mm,
                            rd.edge_height_mm,
                            "the edge height",
                        );
                    });
                    ui.end_row();
                    ui.label("Bevel")
                        .on_hover_text("The rim thins to the edge height over this width so a scraper slides under (≈53° at defaults). 0 = square edge; wider than the margin allows halves to fit.");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut r.bevel_width_mm)
                                .speed(0.1)
                                .range(0.0..=8.0)
                                .suffix(" mm"),
                        );
                        reset_btn(
                            ui,
                            &mut r.bevel_width_mm,
                            rd.bevel_width_mm,
                            "the bevel width",
                        );
                    });
                    ui.end_row();
                    match r.style {
                        RaftStyle::Grid | RaftStyle::Voronoi => {
                            ui.label("Cell")
                                .on_hover_text("Grid spacing (mm). For the web style the bars run between pillar feet, so this only sets the rim sampling and how big a gap gets a filler node — larger cells save resin.");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::DragValue::new(&mut r.cell_mm)
                                        .speed(0.1)
                                        .range(1.0..=15.0)
                                        .suffix(" mm"),
                                );
                                reset_btn(ui, &mut r.cell_mm, rd.cell_mm, "the cell size");
                            });
                            ui.end_row();
                            ui.label("Wall")
                                .on_hover_text("Thickness of the grid / voronoi bars (mm).");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::DragValue::new(&mut r.wall_mm)
                                        .speed(0.05)
                                        .range(0.2..=3.0)
                                        .suffix(" mm"),
                                );
                                reset_btn(ui, &mut r.wall_mm, rd.wall_mm, "the wall width");
                            });
                            ui.end_row();
                        }
                        RaftStyle::Lip => {
                            ui.label("Rim height").on_hover_text(
                                "Extra height of the raised perimeter rim above the slab (mm).",
                            );
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::DragValue::new(&mut r.lip_height_mm)
                                        .speed(0.1)
                                        .range(0.2..=10.0)
                                        .suffix(" mm"),
                                );
                                reset_btn(
                                    ui,
                                    &mut r.lip_height_mm,
                                    rd.lip_height_mm,
                                    "the rim height",
                                );
                            });
                            ui.end_row();
                            ui.label("Rim wall")
                                .on_hover_text("Thickness of the raised rim wall (mm).");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::DragValue::new(&mut r.wall_mm)
                                        .speed(0.05)
                                        .range(0.2..=3.0)
                                        .suffix(" mm"),
                                );
                                reset_btn(ui, &mut r.wall_mm, rd.wall_mm, "the rim wall");
                            });
                            ui.end_row();
                        }
                        RaftStyle::Solid => {}
                    }
                });
            } else {
                ui.weak("No raft — supports route straight to the plate.");
            }
        });
        if let Some(o) = self.objects.get_mut(s) {
            o.support_cfg = cfg;
        }
    }

    /// Export stage: a read-only print-job summary (printer/resin are set in the project bar),
    /// output format, the pre-flight readout, and the Slice action.
    fn export_tab(&mut self, ui: &mut egui::Ui) {
        let mut do_slice = false;

        // Read-only summary of the resolved print job — printer/resin are chosen in the project bar.
        let cur_printer = self.current_printer();
        let cur_resin = self.current_resin();
        section(ui, "Print job", |ui| {
            form(ui, "export-job", |ui| {
                ui.label("Printer");
                ui.label(
                    cur_printer
                        .as_ref()
                        .map_or("—".into(), |p| p.meta.name.clone()),
                );
                ui.end_row();
                ui.label("Resin");
                ui.label(
                    cur_resin
                        .as_ref()
                        .map_or("—".into(), |r| r.meta.name.clone()),
                );
                ui.end_row();
                if let Some(r) = &cur_resin {
                    let s = &r.base;
                    ui.label("Layer / exposure");
                    ui.label(format!(
                        "{} µm · {:.1}s / {:.0}s bottom",
                        s.layer_height_um, s.exposure.normal_s, s.exposure.bottom_s
                    ));
                    ui.end_row();
                    ui.label("Lift / retract");
                    ui.label(format!(
                        "{:.0} mm @ {:.0} · {:.0} mm/min",
                        s.lift.lift_height_mm,
                        s.lift.lift_speed_mm_min,
                        s.lift.retract_speed_mm_min
                    ));
                    ui.end_row();
                }
            });
            ui.weak("Change the printer or resin in the bar at the top.");
        });

        // Shared with the filename preview below.
        let estimate = (!self.objects.is_empty()).then(|| self.print_estimate());

        section(ui, "Estimate", |ui| {
            let Some(est) = &estimate else {
                ui.weak("Add a model to estimate resin + time.");
                return;
            };
            {
                form(ui, "export-estimate", |ui| {
                    ui.label("Resin volume").on_hover_text(
                        "Cured resin: model walls (minus any hollow cavity) plus supports and raft.",
                    );
                    ui.label(format!("{:.1} ml", est.volume_ml));
                    ui.end_row();
                    ui.label("Weight")
                        .on_hover_text("Volume × the resin's density (set in the resin editor).");
                    ui.label(format!("{:.0} g", est.weight_g));
                    ui.end_row();
                    if let Some(c) = est.cost {
                        ui.label("Cost").on_hover_text(
                            "Volume × the resin's price per litre (set in the resin editor).",
                        );
                        ui.label(format!("≈ {c:.2}"));
                        ui.end_row();
                    }
                    ui.label("Print time").on_hover_text(
                        "From the resin's exposure + lift/retract motion over the layer count.",
                    );
                    ui.label(format!(
                        "{} · {} layers",
                        fmt_duration(est.seconds),
                        est.layers
                    ));
                    ui.end_row();
                });
                if est.cost.is_none() {
                    ui.weak("Set a price/L in the resin editor to estimate cost.");
                }
                ui.weak("Estimate — the exact volume comes from the slice.");
            }
        });

        section(ui, "Output", |ui| {
            form(ui, "export-output", |ui| {
                ui.label("Format");
                egui::ComboBox::from_id_salt("output-format")
                    .selected_text(self.format.display_name())
                    .show_ui(ui, |ui| {
                        for f in [
                            FormatId::Goo,
                            FormatId::Ctb,
                            FormatId::CtbEncrypted,
                            FormatId::NanoDlp,
                            FormatId::Svg,
                        ] {
                            ui.selectable_value(&mut self.format, f, f.display_name());
                        }
                    })
                    .response
                    .on_hover_text("File format written for your printer. Encrypted .ctb is required by newer ChiTu boards.");
                ui.end_row();
                ui.label("Realtime preview");
                ui.checkbox(&mut self.settings.realtime_preview, "")
                    .on_hover_text(
                    "Watch layers build in the 2D view while exporting — no effect on slice speed.",
                );
                ui.end_row();

                // The save dialog preselects the whole filename, so without this
                // field renaming a plate means retyping the generated half too.
                ui.label("Name prefix");
                ui.add(
                    egui::TextEdit::singleline(&mut self.slice_name_prefix)
                        .hint_text(DEFAULT_SLICE_PREFIX)
                        .desired_width(f32::INFINITY),
                )
                .on_hover_text(
                    "Start of the suggested filename. The printer, resin, layer height \
                     and print time are appended automatically.",
                );
                ui.end_row();
            });
            ui.weak(format!(
                "Saves as  {}",
                self.default_output_name(estimate.as_ref().map(|e| e.seconds)),
            ));
        });

        self.export_preflight(ui);

        ui.add_space(6.0);
        if let Some(job) = &self.slice_job {
            // A slice is running on a background thread — show progress + a cancel, not the button.
            let (d, t) = (
                job.done.load(Ordering::Relaxed),
                job.total.load(Ordering::Relaxed),
            );
            let frac = if t > 0 { d as f32 / t as f32 } else { 0.0 };
            ui.add(egui::ProgressBar::new(frac).text(if t > 0 {
                format!("Slicing… {d}/{t}")
            } else {
                "Slicing…".to_string()
            }));
            if ui.button("Cancel").clicked() {
                job.cancel.cancel();
            }
        } else if self.pending_slice {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Running pre-flight before slicing…");
            });
        } else {
            ui.add_enabled_ui(!self.objects.is_empty(), |ui| {
                let btn = egui::Button::new(egui::RichText::new("Slice…").strong())
                    .fill(ACCENT.gamma_multiply(0.85));
                if ui
                    .add_sized([ui.available_width(), 30.0], btn)
                    .on_hover_text("Runs the pre-flight checks first; warns before slicing if anything's flagged.")
                    .clicked()
                {
                    do_slice = true;
                }
            });
        }

        if do_slice {
            self.request_slice();
        }
    }

    /// Pre-flight readout above the Slice button: surfaces the checks the user might miss —
    /// mesh issues (Layout ▸ Repair) and resin traps (Prepare ▸ Drain) — so a bad print is caught
    /// before export, and confirms "ready" when nothing is flagged.
    fn export_preflight(&mut self, ui: &mut egui::Ui) {
        let unhealthy = self.objects.iter().filter(|o| !o.health.is_clean()).count();
        let trap_total: usize = self.objects.iter().map(|o| o.traps.len()).sum();
        // One island number for the whole UI (see `attention_points`), so this readout, the browser
        // and the Slice gate agree.
        let island_total = self
            .attention_points()
            .iter()
            .filter(|p| p.severity == Severity::Critical)
            .count();
        let bare_roofs = self
            .objects
            .iter()
            .filter(|o| o.hollow_shell.is_some() && !o.support_cfg.support_internal)
            .count();
        let fresh = self.preflight_fresh();
        section(ui, "Pre-flight", |ui| {
            if self.over_height {
                ui.colored_label(
                    WARN,
                    format!("{} A model exceeds the build height.", icons::WARN),
                );
            }
            if unhealthy > 0 {
                ui.colored_label(
                    WARN,
                    format!(
                        "{} {unhealthy} model(s) have mesh issues — repair in the Layout stage.",
                        icons::WARN
                    ),
                );
            }
            if trap_total > 0 {
                ui.colored_label(
                    WARN,
                    format!(
                        "{} {trap_total} resin trap(s) — drain in Prepare ▸ Drain.",
                        icons::WARN
                    ),
                );
            }
            if bare_roofs > 0 {
                ui.colored_label(
                    WARN,
                    format!(
                        "{} {bare_roofs} hollow object(s) with support inside hollows off — the \
                         cavity roof spans unsupported.",
                        icons::WARN
                    ),
                );
            }
            if island_total > 0 {
                ui.colored_label(
                    WARN,
                    format!(
                        "{} {island_total} island(s) — support or reorient (Prepare / Layout).",
                        icons::WARN
                    ),
                );
            }
            last_scan_line(ui, self.last_scan.as_ref());
            let clean = !self.over_height && unhealthy == 0 && trap_total == 0 && island_total == 0;
            if clean && fresh {
                ui.weak("✓ Pre-flight clear.");
            } else if clean {
                ui.weak(
                    "Traps/islands not checked for the current geometry — they'll run on Slice.",
                );
            }
        });
    }

    /// The pre-flight acknowledgment modal (raised by `gate_or_slice` when Slice found problems).
    /// The user can **Slice anyway** — it's a heads-up, never a hard block — or Cancel. Slicing
    /// proceeds only on explicit acknowledgment.
    fn preflight_gate_window(&mut self, ctx: &egui::Context) {
        if !self.show_preflight_gate {
            return;
        }
        let issues = self.preflight_issues.clone();
        let mut do_slice = false;
        let mut cancel = false;
        let close = modal_overlay(
            ctx,
            "preflight-gate",
            "Pre-flight warnings",
            egui::vec2(480.0, 420.0),
            |ui| {
                ui.label(
                    "These may cause a failed print. Slicing anyway is fine — it's your call:",
                );
                ui.add_space(8.0);
                for issue in &issues {
                    ui.horizontal(|ui| {
                        ui.colored_label(WARN, icons::WARN);
                        ui.label(issue);
                    });
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let btn = egui::Button::new(egui::RichText::new("Slice anyway").strong())
                        .fill(ACCENT.gamma_multiply(0.85));
                    if ui.add(btn).clicked() {
                        do_slice = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            },
        );
        if do_slice {
            self.show_preflight_gate = false;
            self.slice();
        } else if cancel || close {
            self.show_preflight_gate = false;
        }
    }

    /// Full-width app status bar: last action on the left (truncating), contextual key hints for
    /// the active tool on the right. The hints replace the per-section weak help texts.
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let hints = self.tool_hints();
        egui::Panel::bottom("status-bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(h) = hints {
                        ui.weak(h);
                        ui.separator();
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(&self.status).truncate());
                    });
                });
            });
        });
    }

    /// Floating view controls (projection + 3D/2D) pinned snug in the viewport's top-right
    /// corner — moved out of the menubar so that stays a traditional text menu. `fixed_pos`
    /// against the *computed* central rect tracks the banner/simulator stacking; the clip
    /// slider's track starts below the pill (see `clip_track`), so the shared edge never
    /// collides. The `Area` claims pointer input only over its own rect, so orbit/click work
    /// everywhere else.
    fn viewport_overlay(&mut self, ctx: &egui::Context, viewport: egui::Rect) {
        // Precomputed to avoid re-borrowing `self` inside the nested overlay closures.
        let has_supports = self.objects.iter().any(|o| o.supports.is_some());
        let supports_toggle_enabled =
            self.view_mode == ViewMode::Solid3D && !self.support_edit_active();
        egui::Area::new(egui::Id::new("view-overlay"))
            .order(egui::Order::Middle)
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(viewport.right_top() + egui::vec2(-VIEW_OVERLAY_MARGIN, VIEW_OVERLAY_MARGIN))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(egui::Color32::from_black_alpha(160))
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            // Projection only applies to the 3D view; greyed (not hidden) in 2D
                            // so nothing reflows.
                            ui.add_enabled_ui(self.view_mode == ViewMode::Solid3D, |ui| {
                                egui::ComboBox::from_id_salt("projection-combo")
                                    .selected_text(match self.cam.projection {
                                        Projection::Perspective => "Perspective",
                                        Projection::Orthographic => "Orthographic",
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.cam.projection,
                                            Projection::Perspective,
                                            "Perspective",
                                        );
                                        ui.selectable_value(
                                            &mut self.cam.projection,
                                            Projection::Orthographic,
                                            "Orthographic",
                                        );
                                    })
                                    .response
                                    .on_hover_text("Projection");
                            });
                            let prev_view = self.view_mode;
                            egui::ComboBox::from_id_salt("view-mode-combo")
                                .selected_text(self.view_mode.label())
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.view_mode,
                                        ViewMode::Solid3D,
                                        "3D",
                                    );
                                    ui.selectable_value(
                                        &mut self.view_mode,
                                        ViewMode::Mask2D,
                                        "2D mask",
                                    );
                                })
                                .response
                                .on_hover_text("Workspace view");
                            if self.view_mode != prev_view && self.view_mode == ViewMode::Mask2D {
                                self.preview_dirty = true;
                            }
                            // A quick support-visibility toggle, shown only when there's something
                            // to hide (any object has supports). Handy for reading the trap/drain
                            // markers a support forest occludes. Greyed in 2D (supports aren't 3D
                            // geometry there) and while editing supports (forced visible).
                            if has_supports {
                                ui.add_enabled_ui(supports_toggle_enabled, |ui| {
                                    if ui
                                        .checkbox(&mut self.settings.show_supports, "Supports")
                                        .on_hover_text(
                                            "Show support + raft geometry (off unoccludes the \
                                             model for diagnosis)",
                                        )
                                        .changed()
                                    {
                                        self.needs_rebuild = true;
                                    }
                                });
                            }
                        });
                    });
            });
    }

    /// Key hints for the tool that currently owns viewport clicks; `None` when no tool is
    /// capturing (or clicks can't reach it: simulator playback, 2D mask view).
    fn tool_hints(&self) -> Option<&'static str> {
        if self.sim_active || self.view_mode == ViewMode::Mask2D {
            return None;
        }
        if self.drain_tool_active() {
            Some("Click surface: add hole · Click hole: remove · Esc: done")
        } else if self.support_edit_active() {
            Some("Click surface: add · Hover/click pillar: select · Del: remove · Esc: done")
        } else {
            None
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let close = modal_overlay(
            ctx,
            "settings",
            "Settings",
            egui::vec2(460.0, 600.0),
            |ui| {
                section(ui, "Camera", |ui| {
                    ui.checkbox(&mut self.settings.invert_orbit_y, "Invert vertical orbit");
                    ui.checkbox(
                        &mut self.settings.orbit_around_selection,
                        "Orbit around the selected object",
                    )
                    .on_hover_text(
                        "Dragging circles the selected object, keeping it put on screen. Off, the \
                         camera always pivots on the middle of the build volume, so an off-centre \
                         object swings around the plate instead.\n\nWith nothing selected the plate \
                         centre is the pivot either way.",
                    );
                });
                section(ui, "Projects", |ui| {
                    ui.checkbox(
                        &mut self.settings.offer_resume,
                        "Offer to resume recent project on startup",
                    );
                    ui.weak("Takes effect on next launch.");
                });
                section(ui, "Preview", |ui| {
                    ui.label("Mask preview quality");
                    if let Some(q) = segmented(
                        ui,
                        "preview-quality",
                        self.settings.preview_quality,
                        &[
                            (PreviewQuality::Fast, "Fast"),
                            (PreviewQuality::Balanced, "Balanced"),
                            (PreviewQuality::Crisp, "Crisp"),
                        ],
                        22.0,
                    ) {
                        if q != self.settings.preview_quality {
                            self.settings.preview_quality = q;
                            // preview_params is derived in rebuild(); re-slice the mask + cut cap.
                            self.needs_rebuild = true;
                        }
                    }
                    ui.weak(format!(
                        "Resolution of the 2D mask and the 3D cross-section cap ({}). Thin \
                         features (support pillars) read rounder at higher tiers; Crisp costs the \
                         most on plate-filling prints. Exported files always slice at the \
                         printer's full native resolution.",
                        self.settings.preview_quality.label(),
                    ));
                });
                section(ui, "Auto-orient", |ui| {
                    ui.label("Search precision");
                    if let Some(q) = segmented(
                        ui,
                        "orient-quality",
                        self.settings.orient_quality,
                        &[
                            (OrientQuality::Fast, "Fast"),
                            (OrientQuality::Balanced, "Balanced"),
                            (OrientQuality::Thorough, "Thorough"),
                        ],
                        22.0,
                    ) {
                        self.settings.orient_quality = q;
                    }
                    ui.weak(
                        "How many candidate orientations the Auto-orient button searches. Thorough \
                         spends more compute for the last fraction of a degree on complex meshes; \
                         Balanced is near-optimal for most models.",
                    );
                });
                section(ui, "Debug", |ui| {
                    ui.checkbox(
                        &mut self.settings.show_slice_timing,
                        "Show slice timing breakdown",
                    );
                    ui.weak(
                        "Prints build/compute/encode timings to the terminal after each slice.",
                    );
                });
            },
        );
        if close {
            self.show_settings = false;
        }
    }

    /// The "Manage" modal: a master-detail overlay — left lists your owned printers/resins (+ add from
    /// catalog), right edits the selected one inline (no second window).
    fn manage_window(&mut self, ctx: &egui::Context) {
        if !self.show_manage {
            return;
        }
        let close = modal_overlay(ctx, "manage", "Manage", egui::vec2(920.0, 700.0), |ui| {
            ui.scope(|ui| {
                ui.set_max_width(240.0);
                if let Some(t) = segmented(
                    ui,
                    "manage-tab",
                    self.manage_tab,
                    &[
                        (ManageTab::Printers, "Printers"),
                        (ManageTab::Resins, "Resins"),
                    ],
                    24.0,
                ) {
                    self.manage_tab = t;
                }
            });
            ui.separator();
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                ui.vertical(|ui| {
                    ui.set_width(280.0);
                    match self.manage_tab {
                        ManageTab::Printers => self.manage_printer_list_ui(ui),
                        ManageTab::Resins => self.manage_resin_list_ui(ui),
                    }
                });
                ui.separator();
                ui.vertical(|ui| match self.manage_tab {
                    ManageTab::Printers => self.printer_editor_form(ui),
                    ManageTab::Resins => self.resin_editor_form(ui),
                });
            });
        });
        if close {
            self.show_manage = false;
        }
    }

    /// Left pane of the Printers tab: the owned list (rows index ↔ `printer_idx`) + add-from-catalog.
    fn manage_printer_list_ui(&mut self, ui: &mut egui::Ui) {
        section(ui, "Your printers", |ui| {
            let rows: Vec<(String, String, bool)> = self
                .printer_ids
                .iter()
                .filter_map(|id| {
                    self.reg.printer(id).map(|p| {
                        (
                            id.clone(),
                            p.meta.name.clone(),
                            p.meta.source == ProfileSource::User,
                        )
                    })
                })
                .collect();
            if rows.is_empty() {
                ui.weak("No printers yet — add the ones you own below.");
            }
            let sel = self.printer_idx;
            let (mut new_sel, mut to_remove, mut to_delete) = (None, None, None);
            for (i, (id, name, is_user)) in rows.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(*is_user, egui::Button::new(icons::DELETE).small())
                        .on_hover_text("Delete this custom profile")
                        .clicked()
                    {
                        to_delete = Some(id.clone());
                    }
                    if ui
                        .small_button(icons::REMOVE)
                        .on_hover_text("Remove from your library")
                        .clicked()
                    {
                        to_remove = Some(id.clone());
                    }
                    if ui.selectable_label(sel == i, name).clicked() {
                        new_sel = Some(i);
                    }
                });
            }
            // Selecting / removing / deleting re-pins the selection and re-snapshots it for Revert.
            if let Some(i) = new_sel {
                self.printer_idx = i;
                self.begin_edit_printer();
            }
            if let Some(id) = to_remove {
                self.lib_remove_printer(&id);
                self.refresh_profile_lists(None, None);
                self.begin_edit_printer();
                self.needs_rebuild = true;
            }
            if let Some(id) = to_delete {
                self.lib_remove_printer(&id);
                self.reg.remove_printer(&id);
                self.refresh_profile_lists(None, None);
                self.begin_edit_printer();
                self.needs_rebuild = true;
            }
        });
        section(ui, "Add from catalog", |ui| {
            let avail: Vec<(String, String)> = self
                .reg
                .printers()
                .filter(|p| !self.library.printers.contains(&p.meta.id.0))
                .map(|p| (p.meta.id.0.clone(), p.meta.name.clone()))
                .collect();
            let mut to_add = None;
            if avail.is_empty() {
                ui.weak("Every catalog printer is already in your library.");
            } else {
                egui::ComboBox::from_id_salt("add-printer-combo")
                    .selected_text("Add a printer…")
                    .show_ui(ui, |ui| {
                        for (id, name) in &avail {
                            if ui.selectable_label(false, name).clicked() {
                                to_add = Some(id.clone());
                            }
                        }
                    });
            }
            if let Some(id) = to_add {
                self.lib_add_printer(&id);
                self.refresh_profile_lists(Some(&id), None);
                self.begin_edit_printer();
                self.needs_rebuild = true;
            }
        });
    }

    /// Left pane of the Resins tab: the owned list (rows index ↔ `resin_idx`) + add-from-catalog + import.
    fn manage_resin_list_ui(&mut self, ui: &mut egui::Ui) {
        section(ui, "Your resins", |ui| {
            let rows: Vec<(String, String, bool)> = self
                .resin_ids
                .iter()
                .filter_map(|id| {
                    self.reg.resin(id).map(|r| {
                        (
                            id.clone(),
                            r.meta.name.clone(),
                            r.meta.source == ProfileSource::User,
                        )
                    })
                })
                .collect();
            if rows.is_empty() {
                ui.weak("No resins yet — add the ones you use below.");
            }
            let sel = self.resin_idx;
            let (mut new_sel, mut to_remove, mut to_delete) = (None, None, None);
            for (i, (id, name, is_user)) in rows.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(*is_user, egui::Button::new(icons::DELETE).small())
                        .on_hover_text("Delete this custom profile")
                        .clicked()
                    {
                        to_delete = Some(id.clone());
                    }
                    if ui
                        .small_button(icons::REMOVE)
                        .on_hover_text("Remove from your library")
                        .clicked()
                    {
                        to_remove = Some(id.clone());
                    }
                    if ui.selectable_label(sel == i, name).clicked() {
                        new_sel = Some(i);
                    }
                });
            }
            if let Some(i) = new_sel {
                self.resin_idx = i;
                self.begin_edit_resin();
            }
            if let Some(id) = to_remove {
                self.lib_remove_resin(&id);
                self.refresh_profile_lists(None, None);
                self.begin_edit_resin();
                self.needs_rebuild = true;
            }
            if let Some(id) = to_delete {
                self.lib_remove_resin(&id);
                self.reg.remove_resin(&id);
                self.refresh_profile_lists(None, None);
                self.begin_edit_resin();
                self.needs_rebuild = true;
            }
        });
        section(ui, "Add from catalog", |ui| {
            let avail: Vec<(String, String)> = self
                .reg
                .resins()
                .filter(|r| !self.library.resins.contains(&r.meta.id.0))
                .map(|r| {
                    let facets = [r.vendor.as_str(), r.material.as_str()]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ");
                    let label = if facets.is_empty() {
                        r.meta.name.clone()
                    } else {
                        format!("{} ({facets})", r.meta.name)
                    };
                    (r.meta.id.0.clone(), label)
                })
                .collect();
            let mut to_add = None;
            if avail.is_empty() {
                ui.weak("Every catalog resin is already in your library.");
            } else {
                egui::ComboBox::from_id_salt("add-resin-combo")
                    .selected_text("Add a resin…")
                    .show_ui(ui, |ui| {
                        for (id, label) in &avail {
                            if ui.selectable_label(false, label).clicked() {
                                to_add = Some(id.clone());
                            }
                        }
                    });
            }
            let mut do_import = false;
            if ui.button(format!("{} Import…", icons::ADD)).clicked() {
                do_import = true;
            }
            if let Some(id) = to_add {
                self.lib_add_resin(&id);
                self.refresh_profile_lists(None, Some(&id));
                self.begin_edit_resin();
                self.needs_rebuild = true;
            }
            if do_import {
                self.import_profiles_into_library();
            }
        });
    }

    /// Select a library printer in the dropdown and open its editor (used by the ✎ deep-links).
    /// Import a profile TOML and add every printer/resin it brings into the library.
    fn import_profiles_into_library(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Profile (TOML)", &["toml"])
            .pick_file()
        else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            self.status = "Could not read the profile file.".to_string();
            return;
        };
        // Capture which User ids exist before, so we add only what the import newly introduces.
        let before_uf = self.reg.user_profiles();
        let before: std::collections::HashSet<String> = before_uf
            .printers
            .iter()
            .map(|p| p.meta.id.0.clone())
            .chain(before_uf.resins.iter().map(|r| r.meta.id.0.clone()))
            .collect();
        if let Err(e) = self.reg.import_str(&text, ProfileSource::User) {
            // Say *why*: "invalid" alone sends the user hunting through the whole file.
            self.status = format!("Couldn't import that profile: {e}");
            return;
        }
        let uf = self.reg.user_profiles();
        for id in uf.printers.iter().map(|p| p.meta.id.0.clone()) {
            if !before.contains(&id) {
                self.lib_add_printer(&id);
            }
        }
        for id in uf.resins.iter().map(|r| r.meta.id.0.clone()) {
            if !before.contains(&id) {
                self.lib_add_resin(&id);
            }
        }
        self.refresh_profile_lists(None, None);
        self.needs_rebuild = true;
    }

    /// Open the printer editor. Forks a read-only (bundled/community) profile into a `User` copy first
    /// so edits never touch the originals, then snapshots it for "Revert".
    // Editing a built-in/community profile only forks a `User` copy on the **first actual change**
    // (see the editors' `changed` branch), so merely opening the editor to look around never spawns a
    // "(custom)" profile. We just snapshot the current values for Revert and open the window.
    /// Snapshot the currently-selected profile (for Revert). The detail pane in the Manage overlay
    /// edits the selected profile inline, so there's no separate editor window to open.
    fn begin_edit_printer(&mut self) {
        self.printer_snapshot = self.current_printer();
    }

    fn begin_edit_resin(&mut self) {
        self.resin_snapshot = self.current_resin();
    }

    /// Revert: if this session created a `User` fork (the selected id no longer matches the snapshot's,
    /// because the first edit forked a built-in), discard that fork and return to the original;
    /// otherwise restore the snapshotted values in place.
    fn revert_printer_edit(&mut self) {
        let Some(snap) = self.printer_snapshot.clone() else {
            return;
        };
        let snap_id = snap.meta.id.0.clone();
        let cur_id = self.printer_ids.get(self.printer_idx).cloned();
        if cur_id.as_deref() != Some(snap_id.as_str()) {
            if let Some(cur) = cur_id {
                self.reg.remove_printer(&cur);
            }
            self.refresh_profile_lists(Some(&snap_id), None);
        } else {
            self.reg.upsert_printer(snap);
        }
        self.needs_rebuild = true;
    }

    fn revert_resin_edit(&mut self) {
        let Some(snap) = self.resin_snapshot.clone() else {
            return;
        };
        let snap_id = snap.meta.id.0.clone();
        let cur_id = self.resin_ids.get(self.resin_idx).cloned();
        if cur_id.as_deref() != Some(snap_id.as_str()) {
            if let Some(cur) = cur_id {
                self.reg.remove_resin(&cur);
            }
            self.refresh_profile_lists(None, Some(&snap_id));
        } else {
            self.reg.upsert_resin(snap);
        }
        self.needs_rebuild = true;
    }

    /// The right (detail) pane of the Manage ▸ Printers screen: edit the selected owned printer inline.
    fn printer_editor_form(&mut self, ui: &mut egui::Ui) {
        let Some(mut p) = self.current_printer() else {
            ui.weak("Select a printer on the left, or add one from the catalog.");
            return;
        };
        let mut changed = false;
        let (mut do_delete, mut do_revert, mut do_export, mut do_duplicate) =
            (false, false, false, false);
        section(ui, "Identity", |ui| {
            ui.horizontal(|ui| {
                ui.label("Name");
                changed |= ui.text_edit_singleline(&mut p.meta.name).changed();
            });
        });
        section(ui, "Build volume (mm)", |ui| {
            ui.horizontal(|ui| {
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut p.build_volume_mm[0])
                            .speed(0.1)
                            .range(1.0..=10_000.0)
                            .prefix("X "),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut p.build_volume_mm[1])
                            .speed(0.1)
                            .range(1.0..=10_000.0)
                            .prefix("Y "),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut p.build_volume_mm[2])
                            .speed(0.1)
                            .range(1.0..=10_000.0)
                            .prefix("Z "),
                    )
                    .changed();
            });
        });
        section(ui, "Panel", |ui| {
            ui.horizontal(|ui| {
                ui.label("Resolution (px)");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut p.resolution.x)
                            .speed(1.0)
                            .range(1..=PrinterProfile::MAX_RESOLUTION),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut p.resolution.y)
                            .speed(1.0)
                            .range(1..=PrinterProfile::MAX_RESOLUTION),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Pixel size (µm)");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut p.pixel_size_um[0])
                            .speed(0.05)
                            .range(1.0..=1000.0),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut p.pixel_size_um[1])
                            .speed(0.05)
                            .range(1.0..=1000.0),
                    )
                    .changed();
            });
            let bx = p.resolution.x as f32 * p.pixel_size_um[0] / 1000.0;
            let by = p.resolution.y as f32 * p.pixel_size_um[1] / 1000.0;
            ui.weak(format!("panel ~ {bx:.1} × {by:.1} mm (resolution × pixel)"));
        });
        section(ui, "Mirror & output", |ui| {
            ui.horizontal(|ui| {
                ui.label("Mirror");
                changed |= mirror_combo(ui, &mut p.mirror);
            });
            changed |= ui
                .checkbox(&mut p.supports_anti_aliasing, "Supports anti-aliasing")
                .on_hover_text(
                    "Whether this printer's panel can expose grey pixels. Off: every slice for it is \
                     black and white, whatever the resin's anti-aliasing setting says.",
                )
                .changed();
            ui.horizontal(|ui| {
                ui.label("Default format");
                egui::ComboBox::from_id_salt("printer-edit-format")
                    .selected_text(p.default_format.display_name())
                    .show_ui(ui, |ui| {
                        for f in [
                            FormatId::Goo,
                            FormatId::Ctb,
                            FormatId::CtbEncrypted,
                            FormatId::NanoDlp,
                            FormatId::Svg,
                        ] {
                            changed |= ui
                                .selectable_value(&mut p.default_format, f, f.display_name())
                                .changed();
                        }
                    });
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Duplicate").clicked() {
                do_duplicate = true;
            }
            if ui
                .button("Revert")
                .on_hover_text("Discard edits since opening")
                .clicked()
            {
                do_revert = true;
            }
            if ui.button("Export…").clicked() {
                do_export = true;
            }
            // Only user copies can be deleted — built-ins aren't really removable.
            let is_user = p.meta.source == ProfileSource::User;
            if ui
                .add_enabled(
                    is_user,
                    egui::Button::new(format!("{} Delete", icons::DELETE)),
                )
                .on_hover_text("Remove this user profile")
                .clicked()
            {
                do_delete = true;
            }
        });
        ui.weak("Editing a built-in profile creates a user copy on the first change.");

        let id = p.meta.id.0.clone();
        if do_delete {
            self.reg.remove_printer(&id);
            self.lib_remove_printer(&id);
            self.refresh_profile_lists(None, None);
            self.begin_edit_printer();
            self.needs_rebuild = true;
            return;
        }
        if do_duplicate {
            let dup = fork_printer(p.clone());
            let did = dup.meta.id.0.clone();
            self.reg.upsert_printer(dup);
            self.lib_add_printer(&did); // the explicit copy joins your library
            self.refresh_profile_lists(Some(did.as_str()), None);
            self.printer_snapshot = self.current_printer();
            self.needs_rebuild = true;
            return;
        }
        if do_revert {
            self.revert_printer_edit();
        } else if changed {
            // First change to a built-in → fork to a User copy now; otherwise update in place.
            if p.meta.source != ProfileSource::User {
                let forked = fork_printer(p);
                let new_id = forked.meta.id.0.clone();
                self.reg.upsert_printer(forked);
                // The owned built-in becomes the owned custom (before refresh, so it stays in the list).
                self.lib_replace_printer(&id, &new_id);
                self.refresh_profile_lists(Some(&new_id), None);
            } else {
                self.reg.upsert_printer(p);
            }
            self.needs_rebuild = true;
        }
        if do_export {
            if let Ok(toml) = self.reg.export_printer(&id) {
                export_profile_toml(&toml, "printer.toml");
            }
        }
    }

    /// The right (detail) pane of the Manage ▸ Resins screen: edit the selected owned resin inline.
    fn resin_editor_form(&mut self, ui: &mut egui::Ui) {
        let Some(mut r) = self.current_resin() else {
            ui.weak("Select a resin on the left, or add one from the catalog.");
            return;
        };
        let mut changed = false;
        let mut color = r.color.clone().unwrap_or_default();
        let mut aa = r.base.anti_alias.factor().max(1) as u8;
        // The selected printer's name when it can't use anti-aliasing (for the note beside the field).
        let no_aa_printer = self
            .current_printer()
            .filter(|p| !p.supports_anti_aliasing)
            .map(|p| p.meta.name);
        let (mut do_delete, mut do_revert, mut do_export, mut do_import, mut do_duplicate) =
            (false, false, false, false, false);
        // "Tuned for" choices — built before rendering so the field closures (holding `&mut r`) never
        // borrow `self`. Index 0 = generic; the rest are the available printers.
        let printer_choices: Vec<(Option<ProfileId>, String)> =
            std::iter::once((None, "Generic / any printer".to_string()))
                .chain(self.printer_ids.iter().map(|id| {
                    let name = self
                        .reg
                        .printer(id)
                        .map(|p| p.meta.name.clone())
                        .unwrap_or_else(|| id.clone());
                    (Some(ProfileId(id.clone())), name)
                }))
                .collect();
        // The selected printer's pixel pitch (µm), precomputed for the same borrow reason — it turns
        // the compensation the user types in mm into the whole pixels the panel can actually express.
        let pitch_um: Option<(f32, f32)> = self.current_printer().map(|p| p.pixel_size());
        let mut tuned_idx = printer_choices
            .iter()
            .position(|(pid, _)| pid == &r.tuned_for)
            .unwrap_or(0);
        // Remember the opening index so a dangling `tuned_for` (printer since deleted → defaults to
        // "Generic") doesn't read as an edit and spuriously fork the profile on open.
        let tuned_idx0 = tuned_idx;
        section(ui, "Identity", |ui| {
            ui.horizontal(|ui| {
                ui.label("Name");
                changed |= ui.text_edit_singleline(&mut r.meta.name).changed();
            });
            ui.horizontal(|ui| {
                ui.label("Vendor");
                changed |= ui.text_edit_singleline(&mut r.vendor).changed();
            });
            ui.horizontal(|ui| {
                ui.label("Type");
                changed |= ui.text_edit_singleline(&mut r.material).changed();
            });
            ui.horizontal(|ui| {
                ui.label("Color");
                changed |= ui.text_edit_singleline(&mut color).changed();
            });
            ui.horizontal(|ui| {
                ui.label("Tuned for");
                egui::ComboBox::from_id_salt("resin-tuned-for")
                    .selected_text(printer_choices.get(tuned_idx).map(|(_, n)| n.as_str()).unwrap_or(""))
                    .show_ui(ui, |ui| {
                        for (i, (_, name)) in printer_choices.iter().enumerate() {
                            ui.selectable_value(&mut tuned_idx, i, name.clone());
                        }
                    })
                    .response
                    .on_hover_text("Which printer this resin was tuned for (filters the resin list). Generic = any printer.");
            });
            ui.horizontal(|ui| {
                ui.label("Settings from");
                let cur = r.provenance;
                egui::ComboBox::from_id_salt("resin-provenance")
                    .selected_text(cur.label())
                    .show_ui(ui, |ui| {
                        for p in [
                            Provenance::Published,
                            Provenance::VendorRange,
                            Provenance::Derived,
                            Provenance::Measured,
                            Provenance::Unknown,
                        ] {
                            if ui
                                .selectable_label(cur == p, p.label())
                                .on_hover_text(p.hint())
                                .clicked()
                            {
                                r.provenance = p;
                                changed = true;
                            }
                        }
                    })
                    .response
                    .on_hover_text(
                        "Where these exposure numbers came from. Set this to \"measured by you\" \
                         once you've run an exposure test — it's the only value that's ground truth \
                         for your printer, and the picker stops flagging it.",
                    );
            });
        });
        section(ui, "Material (for the estimate)", |ui| {
            form(ui, "resin-material", |ui| {
                ui.label("Density")
                    .on_hover_text("Resin density for the weight estimate (g/ml). Most UV resins are 1.05–1.25; 0 uses the ~1.1 fallback.");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.density_g_ml)
                            .speed(0.01)
                            .range(0.0..=3.0)
                            .suffix(" g/ml"),
                    )
                    .changed();
                ui.end_row();
                ui.label("Price / L")
                    .on_hover_text("Price per litre in your own currency, for the cost estimate. 0 hides the cost line.");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.price_per_liter)
                            .speed(0.5)
                            .range(0.0..=100000.0),
                    )
                    .changed();
                ui.end_row();
            });
        });
        section(ui, "Layers", |ui| {
            ui.horizontal(|ui| {
                ui.label("Layer height (µm)");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.layer_height_um)
                            .speed(1.0)
                            .range(1..=200),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Bottom layers");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.bottom_layers)
                            .speed(1.0)
                            .range(0..=50),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Transition layers");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.exposure.transition_layers)
                            .speed(1.0)
                            .range(0..=50),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Anti-alias (×)");
                changed |= ui
                    .add(egui::DragValue::new(&mut aa).speed(1.0).range(1..=8))
                    .changed();
            });
            // Resins are shared across printers, so the field stays editable; say plainly when the
            // selected printer will slice without it.
            if aa > 1 {
                if let Some(p) = no_aa_printer.as_deref() {
                    ui.colored_label(
                        WARN,
                        format!(
                            "{} {p} can't show grey pixels: slices without anti-aliasing.",
                            icons::WARN
                        ),
                    );
                }
            }
        });
        section(ui, "Dimensional accuracy", |ui| {
            ui.weak("X/Y compensation — cancels UV light bleed.");
            for (axis, label) in [(0usize, "X"), (1usize, "Y")] {
                ui.horizontal(|ui| {
                    ui.label(format!("{label} (mm)"));
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut r.base.xy_compensation_mm[axis])
                                .speed(0.005)
                                .range(-0.2..=0.2)
                                .fixed_decimals(3),
                        )
                        .on_hover_text(
                            "Negative shrinks the exposed area — the usual direction, because cured \
                             resin spreads past the lit pixel, so parts print oversized and holes \
                             undersized. 0 = off (no change to output). Measure it: print a part \
                             with a known hole, and if a 5.00 mm hole measures 4.90, enter -0.05.",
                        )
                        .changed();
                    // Whole pixels are all the panel can express, so show what will actually be
                    // applied — typing -0.05 on a 19 µm pitch really means -3 px (-0.057 mm).
                    if let Some((px, py)) = pitch_um {
                        let pitch = if axis == 0 { px } else { py };
                        let mm = r.base.xy_compensation_mm[axis];
                        if pitch > 0.0 {
                            let n = (mm * 1000.0 / pitch).round();
                            if n == 0.0 && mm != 0.0 {
                                ui.weak("→ 0 px (below half a pixel — no effect)");
                            } else if n != 0.0 {
                                ui.weak(format!("→ {n:+.0} px ({:+.3} mm)", n * pitch / 1000.0));
                            }
                        }
                    }
                });
            }
            if r.base.xy_compensation_mm != [0.0, 0.0] {
                ui.weak("Erosion removes features thinner than twice the radius — keep it small.");
            }
        });
        section(ui, "Exposure (s)", |ui| {
            ui.horizontal(|ui| {
                ui.label("Normal");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.exposure.normal_s)
                            .speed(0.1)
                            .range(0.1..=60.0),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Bottom");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.exposure.bottom_s)
                            .speed(0.5)
                            .range(0.1..=200.0),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Light-off delay");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.exposure.light_off_delay_s)
                            .speed(0.1)
                            .range(0.0..=20.0),
                    )
                    .changed();
            });
        });
        section(ui, "Lift / retract", |ui| {
            ui.horizontal(|ui| {
                ui.label("Lift height (mm)");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.lift.lift_height_mm)
                            .speed(0.1)
                            .range(0.0..=20.0),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Lift speed (mm/min)");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.lift.lift_speed_mm_min)
                            .speed(1.0)
                            .range(1.0..=600.0),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Retract speed (mm/min)");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.lift.retract_speed_mm_min)
                            .speed(1.0)
                            .range(1.0..=600.0),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Rest before lift (s)");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.lift.rest_before_lift_s)
                            .speed(0.1)
                            .range(0.0..=20.0),
                    )
                    .changed();
            });
            ui.horizontal(|ui| {
                ui.label("Rest after lift (s)");
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut r.base.lift.rest_after_lift_s)
                            .speed(0.1)
                            .range(0.0..=20.0),
                    )
                    .changed();
            });
        });
        section(ui, "Bottom-layer waits", |ui| {
            let mut separate = r.base.bottom_waits.is_some();
            if ui
                .checkbox(&mut separate, "Separate waits for the bottom layers")
                .on_hover_text(
                    "The settle before each burn-in exposure lets resin flow back under a large, flat \
                     first layer, which is what makes it stick to the plate. Community profiles often \
                     rest several seconds (up to ~40 s) here. Off = the bottom layers wait like every \
                     other layer. Transition layers always use the normal waits, as in CHITUBOX and \
                     Lychee.",
                )
                .changed()
            {
                // Start from the normal values, so switching it on changes nothing until edited.
                r.base.bottom_waits = separate.then(|| r.base.normal_waits());
                changed = true;
            }
            if let Some(w) = r.base.bottom_waits.as_mut() {
                for (label, v) in [
                    ("Rest before lift (s)", &mut w.rest_before_lift_s),
                    ("Rest after lift (s)", &mut w.rest_after_lift_s),
                    ("Light-off delay (s)", &mut w.light_off_delay_s),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(label);
                        changed |= ui
                            .add(egui::DragValue::new(v).speed(0.1).range(0.0..=120.0))
                            .changed();
                    });
                }
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Duplicate").clicked() {
                do_duplicate = true;
            }
            if ui
                .button("Revert")
                .on_hover_text("Discard edits since opening")
                .clicked()
            {
                do_revert = true;
            }
            if ui.button("Export…").clicked() {
                do_export = true;
            }
            if ui.button("Import…").clicked() {
                do_import = true;
            }
            // Only user copies can be deleted — built-ins aren't really removable.
            let is_user = r.meta.source == ProfileSource::User;
            if ui
                .add_enabled(
                    is_user,
                    egui::Button::new(format!("{} Delete", icons::DELETE)),
                )
                .on_hover_text("Remove this user profile")
                .clicked()
            {
                do_delete = true;
            }
        });
        ui.weak("Editing a built-in profile creates a user copy on the first change.");

        // Fold the edited scratch fields back onto the profile.
        r.color = (!color.trim().is_empty()).then(|| color.trim().to_string());
        r.base.anti_alias = if aa <= 1 {
            AntiAlias::None
        } else {
            AntiAlias::Grayscale { samples: aa }
        };
        if tuned_idx != tuned_idx0 {
            r.tuned_for = printer_choices
                .get(tuned_idx)
                .and_then(|(pid, _)| pid.clone());
            changed = true;
        }

        let id = r.meta.id.0.clone();
        if do_delete {
            self.reg.remove_resin(&id);
            self.lib_remove_resin(&id);
            self.refresh_profile_lists(None, None);
            self.begin_edit_resin();
            self.needs_rebuild = true;
            return;
        }
        if do_duplicate {
            let dup = fork_resin(r.clone());
            let did = dup.meta.id.0.clone();
            self.reg.upsert_resin(dup);
            self.lib_add_resin(&did); // the explicit copy joins your library
            self.refresh_profile_lists(None, Some(did.as_str()));
            self.resin_snapshot = self.current_resin();
            self.needs_rebuild = true;
            return;
        }
        if do_import {
            self.import_profiles_into_library();
            return;
        }
        if do_revert {
            self.revert_resin_edit();
        } else if changed {
            // First change to a built-in → fork to a User copy now; otherwise update in place.
            if r.meta.source != ProfileSource::User {
                let forked = fork_resin(r);
                let new_id = forked.meta.id.0.clone();
                self.reg.upsert_resin(forked);
                // The owned built-in becomes the owned custom (before refresh, so it stays in the list).
                self.lib_replace_resin(&id, &new_id);
                self.refresh_profile_lists(None, Some(&new_id));
            } else {
                self.reg.upsert_resin(r);
            }
            self.needs_rebuild = true;
        }
        if do_export {
            if let Ok(toml) = self.reg.export_resin(&id) {
                export_profile_toml(&toml, "resin.toml");
            }
        }
    }

    /// A dismissable top banner offering to resume the most recent project.
    fn resume_banner(&mut self, ui: &mut egui::Ui) {
        let Some(path) = self.resume_offer.clone() else {
            return;
        };
        let mut open = false;
        let mut dismiss = false;
        egui::Panel::top("resume-banner")
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(38, 52, 70))
                    .inner_margin(egui::Margin::same(6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("{} Resume “{}”?", icons::RESUME, file_name(&path)));
                    open = ui.button("Open").clicked();
                    dismiss = ui.button("Dismiss").clicked();
                });
            });
        if open {
            self.request_scene_action(SceneAction::OpenPath(path));
        } else if dismiss {
            self.resume_offer = None;
        }
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "settings", &self.settings);
        eframe::set_value(storage, "recent", &self.recent);
        // Persist only the user-edited profile delta; bundled profiles reload from their own source.
        eframe::set_value(storage, "user_profiles", &self.reg.user_profiles());
        // The curated owned-profiles library (just ids).
        eframe::set_value(storage, "library", &self.library);
    }

    // eframe 0.35 replaced `update(ctx)` with `ui(root_ui)`: panels are now shown *into* a root
    // `Ui` rather than registered on the `Context`. The frame body is otherwise unchanged: `ctx`
    // is taken from the root ui so every non-panel call site (input, memory, repaint) reads as it
    // did before.
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.poll_slice(ctx);
        self.poll_hollow();
        self.poll_support_gen();
        self.poll_support_regen(ctx);
        self.poll_preflight();
        self.poll_simulator(ctx);
        // Global keyboard shortcuts (Ctrl+Z/Y/Shift+Z undo-redo, Ctrl+N new, Ctrl+S save, Ctrl+Shift+S save-as).
        // COMMAND = Ctrl/⌘ per platform. Skipped while a text field is focused so it keeps its own
        // text-undo; checked Shift+S before plain S so the modified chord wins.
        let (mut do_undo, mut do_redo) = (false, false);
        let (mut do_save, mut do_save_as) = (false, false);
        let mut do_new = false;
        if !ctx.egui_wants_keyboard_input() {
            ctx.input_mut(|i| {
                use egui::{Key, KeyboardShortcut as Sc, Modifiers as M};
                if i.consume_shortcut(&Sc::new(M::COMMAND, Key::Z)) {
                    do_undo = true;
                }
                if i.consume_shortcut(&Sc::new(M::COMMAND, Key::Y))
                    || i.consume_shortcut(&Sc::new(M::COMMAND | M::SHIFT, Key::Z))
                {
                    do_redo = true;
                }
                if i.consume_shortcut(&Sc::new(M::COMMAND | M::SHIFT, Key::S)) {
                    do_save_as = true;
                } else if i.consume_shortcut(&Sc::new(M::COMMAND, Key::S)) {
                    do_save = true;
                }
                if i.consume_shortcut(&Sc::new(M::COMMAND, Key::N)) {
                    do_new = true;
                }
            });
        }
        if do_new {
            self.request_scene_action(SceneAction::New);
        }
        if do_undo {
            self.undo();
        }
        if do_redo {
            self.redo();
        }
        if do_save {
            self.save_project();
        }
        if do_save_as {
            self.save_project_as();
        }
        self.handle_file_drops(ctx);
        self.settings_window(ctx);
        self.manage_window(ctx);
        self.preflight_gate_window(ctx);
        self.unsaved_changes_window(ctx);
        egui::Panel::top("menubar").show(ui, |ui| self.menu_bar(ui));
        // Project scope (printer + resin + build volume) sits directly under the menubar — above the
        // workflow stages, since it's a project-wide choice, not a per-stage step.
        self.project_bar(ui);
        // The stage band sits under the project bar; the (transient) resume banner stacks below the
        // navigation chrome.
        self.stage_bar(ui);
        self.resume_banner(ui);
        // Added before the side panel so the bottom bar claims the full window width.
        self.status_bar(ui);
        egui::Panel::left("tools")
            .min_size(300.0)
            .default_size(320.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        Tab::Layout => self.layout_tab(ui),
                        Tab::Prepare => self.prepare_tab(ui),
                        Tab::Export => self.export_tab(ui),
                    });
            });

        // Transport bar (reserves the bottom of the viewport area) while the simulator is open. Drawn
        // before the rebuild so that closing it (which re-flags a rebuild) restores the normal scene
        // this same frame — no one-frame flicker of the upside-down dressing.
        self.simulator_bar(ui);

        // The simulator owns the scene (its own upside-down dressing) and animates only the clip/matrix,
        // so suppress scene rebuilds while it's open; `exit_simulator` re-flags a rebuild on close.
        if !self.sim_active {
            self.update_scene();
        }

        // Everything remaining after all panels = the central viewport rect (tracks the banner /
        // simulator stacking), used to pin the floating view controls.
        let viewport_rect = ui.available_rect_before_wrap();
        egui::CentralPanel::default().show(ui, |ui| {
            let size = ui.available_size();
            let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
            match self.view_mode {
                ViewMode::Solid3D => self.workspace_3d(ui, ctx, frame, rect, &response),
                ViewMode::Mask2D => self.workspace_2d(ui, ctx, rect, &response),
            }
        });
        self.viewport_overlay(ctx, viewport_rect);

        // Capture an undo entry once a scene edit has settled (last thing each frame).
        self.maybe_commit_history(ctx);
    }
}

/// Clone a printer into a fresh `User` profile (id/name suffixed) — the clone-on-edit unit.
fn fork_printer(mut p: PrinterProfile) -> PrinterProfile {
    p.meta.id = oni_profiles::ProfileId(format!("{}-custom", p.meta.id.0));
    p.meta.name = format!("{} (custom)", p.meta.name);
    p.meta.source = ProfileSource::User;
    p.meta.revision = p.meta.revision.saturating_add(1);
    p
}

/// Clone a resin into a fresh `User` profile (id/name suffixed).
fn fork_resin(mut r: ResinProfile) -> ResinProfile {
    r.meta.id = oni_profiles::ProfileId(format!("{}-custom", r.meta.id.0));
    r.meta.name = format!("{} (custom)", r.meta.name);
    r.meta.source = ProfileSource::User;
    r.meta.revision = r.meta.revision.saturating_add(1);
    r
}

/// A `Mirror` dropdown; returns whether the selection changed.
fn mirror_combo(ui: &mut egui::Ui, m: &mut Mirror) -> bool {
    let mut changed = false;
    egui::ComboBox::from_id_salt("mirror-combo")
        .selected_text(format!("{m:?}"))
        .show_ui(ui, |ui| {
            for opt in [Mirror::None, Mirror::X, Mirror::Y, Mirror::Both] {
                changed |= ui.selectable_value(m, opt, format!("{opt:?}")).changed();
            }
        });
    changed
}

/// Save a profile TOML string to a user-picked file.
fn export_profile_toml(toml: &str, default_name: &str) {
    if let Some(path) = rfd::FileDialog::new()
        .add_filter("Profile (TOML)", &["toml"])
        .set_file_name(default_name)
        .save_file()
    {
        let _ = std::fs::write(path, toml);
    }
}

/// Apply the app's visual theme: refined dark visuals, one accent colour, gentle rounding + spacing.
fn setup_style(ctx: &egui::Context) {
    // Register the Phosphor icon font as a fallback so the UI glyphs (edit/settings/add/…) render
    // instead of "tofu" boxes — egui's bundled fonts don't include them.
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);

    // egui 0.32+ keeps one `Style` per theme, so there is no single `ctx.style()` any more.
    // `all_styles_mut` writes both; that matches the previous behaviour, which pinned the dark
    // visuals unconditionally rather than following the system theme.
    ctx.all_styles_mut(|style| {
        let mut v = egui::Visuals::dark();
        v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
        v.selection.stroke = egui::Stroke::new(1.0, ACCENT);
        v.hyperlink_color = ACCENT;
        v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.6));
        v.window_corner_radius = egui::CornerRadius::same(6);
        v.menu_corner_radius = egui::CornerRadius::same(6);
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = egui::CornerRadius::same(4);
        }
        style.visuals = v;
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
    });
}

/// The app-wide **reset-to-default convention** (VS Code/JetBrains-style): renders *nothing* while
/// `value` equals `default` — panels stay clean in the common case — and once the value deviates,
/// a small frameless ↺ appears right after the widget it governs. That icon doubles as a "this was
/// changed" marker (open a loaded project and the deviations are visible at a glance); clicking it
/// restores the default. Granularity: per-widget for standalone scalars, one icon for a tight
/// group (e.g. the whole Bracing block). Never attach it where "default" destroys work (a raft's
/// default style is None — resetting must not delete the raft).
fn reset_btn<T: PartialEq>(ui: &mut egui::Ui, value: &mut T, default: T, what: &str) -> bool {
    if *value == default {
        return false;
    }
    let clicked = ui
        .add(egui::Button::new(egui::RichText::new(icons::RESET).size(11.0).weak()).frame(false))
        .on_hover_text(format!("Changed — reset {what} to its default"))
        .clicked();
    if clicked {
        *value = default;
    }
    clicked
}

/// A joined segmented control: one rounded inset container holding equal-width segments; the
/// active segment gets an accent-tinted fill + white text, inactive ones are transparent with a
/// gray hover. Hand-painted (`Button::fill` can't vary per state) in the same style as the clip
/// slider. Returns the clicked value — even a click on the active segment (callers route through
/// no-op-safe `set_*` chokepoints). The middle weight of the nav hierarchy: quieter than the
/// stage tabs, chunkier than menu text.
fn segmented<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id_salt: &str,
    current: T,
    options: &[(T, &str)],
    height: f32,
) -> Option<T> {
    let mut picked = None;
    ui.push_id(id_salt, |ui| {
        egui::Frame::NONE
            .fill(SEGMENT_BG)
            .corner_radius(egui::CornerRadius::same(6))
            .inner_margin(egui::Margin::same(3))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.x = 3.0;
                let n = options.len().max(1) as f32;
                let seg_w = ((ui.available_width() - 3.0 * (n - 1.0)) / n).max(24.0);
                ui.horizontal(|ui| {
                    for (val, label) in options {
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(seg_w, height), egui::Sense::click());
                        let active = current == *val;
                        if active {
                            ui.painter().rect_filled(
                                rect,
                                egui::CornerRadius::same(4),
                                ACCENT.gamma_multiply(0.30),
                            );
                        } else if resp.hovered() {
                            ui.painter().rect_filled(
                                rect,
                                egui::CornerRadius::same(4),
                                egui::Color32::from_gray(38),
                            );
                        }
                        let color = if active {
                            egui::Color32::WHITE
                        } else if resp.hovered() {
                            egui::Color32::from_gray(230)
                        } else {
                            egui::Color32::from_gray(185)
                        };
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            *label,
                            egui::FontId::proportional(if height >= 25.0 { 13.5 } else { 12.5 }),
                            color,
                        );
                        if resp.clicked() {
                            picked = Some(*val);
                        }
                    }
                });
            });
    });
    picked
}

/// A titled "card": an accent header label above a bordered, full-width group frame.
fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(2.0);
    ui.label(egui::RichText::new(title).strong().color(ACCENT));
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    ui.add_space(4.0);
}

/// A two-column **label | control** grid — the shared alignment primitive so every panel's labels
/// line up in one column and their controls in the next (the ad-hoc `horizontal(label, input)`
/// rows staggered because labels differ in width). Put a `ui.label(...)` then the control(s) per
/// row and call `ui.end_row()`; the label column auto-sizes to the widest label.
fn form(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| add(ui));
}

/// A centered **modal**: a dimmed full-screen backdrop that swallows clicks (so the panels behind don't
/// react) over a centered card (title + ✕, scrollable body). Returns `true` when the user asked to
/// close — ✕, Esc, or a click on the dimmed backdrop — so the caller clears its `show_*` flag. egui 0.29
/// has no built-in modal, so this is built from a backdrop `Area` (Foreground) + a card `Area` (Tooltip,
/// drawn above it).
fn modal_overlay(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    max_size: egui::Vec2,
    add: impl FnOnce(&mut egui::Ui),
) -> bool {
    let mut close = false;
    let screen = ctx.input(|i| i.viewport_rect());

    // Backdrop: dim + absorb clicks (anything outside the card closes the modal). `Order::Middle`:
    // it must cover the panels + the viewport overlay (also Middle, but registered since startup —
    // areas added later stack higher within an order), yet stay strictly BELOW the Foreground card
    // so no press/drag sequence can ever raise the backdrop over it.
    egui::Area::new(egui::Id::new(format!("{id}-backdrop")))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let r = ui.allocate_response(screen.size(), egui::Sense::click());
            ui.painter()
                .rect_filled(screen, 0.0, egui::Color32::from_black_alpha(160));
            if r.clicked() {
                close = true;
            }
        });

    // Card: centered, content-sized up to `max_size` (and never touching the screen edges).
    // `Order::Foreground`, NOT `Tooltip`: egui 0.29 renders ComboBox popups at Foreground, so a
    // Tooltip-order card hid any dropdown opened inside the modal behind itself (it "wouldn't
    // open"). A popup opened from the card stacks above it (registered later within the same
    // order), and real tooltips (Tooltip order) keep working on top of everything.
    let cap = (screen.size() - egui::vec2(96.0, 96.0)).max(egui::vec2(320.0, 220.0));
    let card = max_size.min(cap);
    egui::Area::new(egui::Id::new(format!("{id}-card")))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            egui::Frame::window(ui.style()).show(ui, |ui| {
                ui.set_max_size(card);
                ui.set_min_width(card.x.min(360.0));
                ui.horizontal(|ui| {
                    ui.heading(title);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(icons::REMOVE)
                            .on_hover_text("Close (Esc)")
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(card.y - 56.0)
                    .auto_shrink([false, true])
                    .show(ui, add);
            });
        });

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        close = true;
    }
    close
}

/// Build viewport geometry from already-positioned models (selected highlighted) + plate grid +
/// the build-volume box (red when `over_height`, i.e. a model exceeds the printer's Z).
fn scene_from_models(
    models: &[PositionedModel],
    selected: Option<usize>,
    unhealthy: &[bool],
    build: (f32, f32, f32),
    over_height: bool,
    moving: Option<usize>,
) -> Scene {
    let mut model = Vec::new();
    let mut moving_model = Vec::new();
    for (i, m) in models.iter().enumerate() {
        let out = if Some(i) == moving {
            &mut moving_model
        } else {
            &mut model
        };
        // A broken (holed / non-manifold / flipped-normal) model must read as dark red even when
        // it's the selected object — the freshly-imported object is selected, and that's exactly
        // the one you want flagged.
        let sel = Some(i) == selected;
        let bad = unhealthy.get(i).copied().unwrap_or(false);
        let color = match (bad, sel) {
            (true, true) => COLOR_UNHEALTHY_SEL,
            (true, false) => COLOR_UNHEALTHY,
            (false, true) => COLOR_SELECTED,
            (false, false) => COLOR_NORMAL,
        };
        for t in m.world_triangles() {
            let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
            let normal = [n.x, n.y, n.z];
            for v in t {
                out.push(Vertex {
                    pos: [v.x, v.y, v.z],
                    normal,
                    color,
                });
            }
        }
    }
    let box_color = if over_height {
        BUILD_BOX_OVER_COLOR
    } else {
        BUILD_BOX_COLOR
    };
    let mut grid = plate_grid(build.0, build.1);
    grid.extend(build_volume_box(build.0, build.1, build.2, box_color));
    front_marker(build, &mut model);
    Scene {
        model,
        grid,
        moving_model,
        ..Default::default()
    }
}

/// A fixed "front of the printer" indicator: a wide, very shallow filled triangle on the ground just
/// outside the plate's near (+Y) edge, apex pointing toward the viewer. It marks which way the plate
/// faces (the edge nearest the default camera), so whatever you orient toward it in the right-side-up
/// working view is what prints at the front of the printer. World-anchored (stays on the same edge as
/// you orbit) and scaled to the build volume. Pushed into the triangle channel (`Vertex`), since the
/// grid channel is lines-only; `normal = +Z` so it shades flat, and at z = 0 it shows in both the Layout
/// and slice-preview views and never overlaps the in-plate grid.
fn front_marker(build: (f32, f32, f32), out: &mut Vec<Vertex>) {
    let (bx, by, _) = build;
    if bx <= 0.0 || by <= 0.0 {
        return;
    }
    let cx = bx * 0.5;
    let gap = (by * 0.02).clamp(2.0, 6.0); // standoff so it doesn't touch the plate edge
    let halfw = bx * 0.30; // "very long": base ~60% of plate width
    let depth = (by * 0.05).clamp(6.0, 14.0); // "very short": shallow outward depth
    let base_y = by + gap;
    let apex_y = base_y + depth;
    let normal = [0.0, 0.0, 1.0];
    // Apex first so the front-facing winding points up; the model pipeline draws no backfaces anyway.
    for p in [
        Vec3::new(cx, apex_y, 0.0),
        Vec3::new(cx - halfw, base_y, 0.0),
        Vec3::new(cx + halfw, base_y, 0.0),
    ] {
        out.push(Vertex {
            pos: [p.x, p.y, p.z],
            normal,
            color: FRONT_MARKER_COLOR,
        });
    }
}

/// The print-simulator scene: the part triangles (neutral colour) in slicer space + a build-plate slab
/// just below the plate (`z ∈ [−t, 0]`), and an empty grid channel (no layout grid/box/front-marker).
/// The upside-down + rising flip is applied at draw time via the `Uniforms.model` matrix, which maps the
/// slab to the top (the plate the part hangs from) and `z = 0` to the vat surface.
fn sim_scene(models: &[PositionedModel], build: (f32, f32, f32)) -> Scene {
    let mut model = Vec::new();
    for m in models {
        for t in m.world_triangles() {
            let n = (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero();
            let normal = [n.x, n.y, n.z];
            for v in t {
                model.push(Vertex {
                    pos: [v.x, v.y, v.z],
                    normal,
                    color: COLOR_NORMAL,
                });
            }
        }
    }
    let (bx, by, _) = build;
    if bx > 0.0 && by > 0.0 {
        push_box(
            Vec3::new(0.0, 0.0, -2.0),
            Vec3::new(bx, by, 0.0),
            COLOR_PLATE,
            &mut model,
        );
    }
    Scene {
        model,
        grid: Vec::new(),
        ..Default::default()
    }
}

/// Append an axis-aligned box (12 triangles, per-face normals) to a triangle `Vertex` buffer.
fn push_box(min: Vec3, max: Vec3, color: [f32; 3], out: &mut Vec<Vertex>) {
    let p = [
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(min.x, max.y, max.z),
    ];
    let mut quad = |a: usize, b: usize, c: usize, d: usize, n: Vec3| {
        let normal = [n.x, n.y, n.z];
        for v in [p[a], p[b], p[c], p[a], p[c], p[d]] {
            out.push(Vertex {
                pos: [v.x, v.y, v.z],
                normal,
                color,
            });
        }
    };
    quad(0, 3, 2, 1, Vec3::new(0.0, 0.0, -1.0)); // bottom
    quad(4, 5, 6, 7, Vec3::new(0.0, 0.0, 1.0)); // top
    quad(0, 1, 5, 4, Vec3::new(0.0, -1.0, 0.0)); // -Y
    quad(2, 3, 7, 6, Vec3::new(0.0, 1.0, 0.0)); // +Y
    quad(1, 2, 6, 5, Vec3::new(1.0, 0.0, 0.0)); // +X
    quad(0, 4, 7, 3, Vec3::new(-1.0, 0.0, 0.0)); // -X
}

/// Format a duration in seconds as `Hh MMm` (≥1 h) or `Mm SSs`, for the simulator's print-time readout.
/// Builds the suggested output filename from already-resolved pieces.
///
/// Free function rather than an `App` method so it is testable without standing
/// up the whole application state — the same reason the pipeline crates keep
/// their logic free of framework types.
///
/// Missing pieces are **dropped**, never emitted as empty segments: no printer,
/// no resin or an empty plate must not yield `plate-1___.goo`.
/// The world rotation an orbit drag applied, i.e. the `R` with
/// `eye_dir(yaw1, pitch1) == R · eye_dir(yaw0, pitch0)`.
///
/// Needed to orbit about something other than the rig's target: rotating the *whole* rig about a
/// pivot means swinging `target` by exactly the rotation the eye took, and the eye's motion is
/// expressed as yaw/pitch rather than as a rotation. Takes the **post-clamp** angles, so a pitch
/// drag that ran into the limit rotates by what was actually applied, not what was asked for.
///
/// Pitch turns about the horizontal axis across the view, `(-sin yaw, cos yaw, 0)`, and under
/// `viewport::Camera::eye_dir`'s convention increasing pitch is a **negative** rotation about it —
/// a sign that is easy to get backwards and would show up only as the pivot sliding during
/// vertical drags, which is why `orbit_rotation_matches_the_eye` exists.
fn orbit_rotation(yaw0: f32, pitch0: f32, yaw1: f32, pitch1: f32) -> oni_geo::Quat {
    let axis = Vec3::new(-yaw0.sin(), yaw0.cos(), 0.0);
    oni_geo::Quat::from_rotation_z(yaw1 - yaw0)
        * oni_geo::Quat::from_axis_angle(axis, -(pitch1 - pitch0))
}

fn compose_output_name(
    prefix: &str,
    printer_short: Option<&str>,
    resin_short: Option<&str>,
    layer_height_um: u32,
    est_seconds: Option<f32>,
    ext: &str,
) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(5);

    // The prefix is hand-typed, so it gets the same slug treatment as the
    // bundled short names — spaces or a stray slash must not reach the path.
    let prefix = oni_profiles::slugify(prefix);
    parts.push(if prefix.is_empty() {
        DEFAULT_SLICE_PREFIX.to_string()
    } else {
        prefix
    });

    parts.extend(printer_short.map(str::to_owned));
    parts.extend(resin_short.map(str::to_owned));
    if layer_height_um > 0 {
        // The one *setting* that belongs here: a resin's 35 µm and 50 µm
        // profiles are the same bottle and share a short_name, so without this
        // the two files would be indistinguishable.
        parts.push(format!("{layer_height_um}um"));
    }
    if let Some(secs) = est_seconds.filter(|s| *s >= 1.0) {
        parts.push(fmt_duration_compact(secs));
    }

    format!("{}.{}", parts.join("_"), ext)
}

/// Duration for a **filename** — no spaces, minutes zero-padded so names of
/// similar prints line up: `12h03m`, `45m`, `1m` at the floor.
///
/// Separate from [`fmt_duration`] on purpose: that one is tuned for reading in
/// the UI (spaced, seconds under an hour) and neither format should be bent to
/// serve the other.
fn fmt_duration_compact(secs: f32) -> String {
    let s = secs.max(0.0).round() as u64;
    let (h, m) = (s / 3600, (s % 3600) / 60);
    if h > 0 {
        format!("{h}h{m:02}m")
    } else {
        // A sub-minute print is still a print; never render it as "0m".
        format!("{}m", m.max(1))
    }
}

fn fmt_duration(secs: f32) -> String {
    let s = secs.max(0.0).round() as u64;
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}m {sec:02}s")
    }
}

/// Rigidly transform a support structure's world-space geometry by `m` (used to make supports/rafts
/// follow a plain move or Z-spin without regenerating).
fn transform_supports(sup: &mut SupportStructure, m: Mat4) {
    for g in &mut sup.solids {
        *g = g.transformed(&m);
    }
    for p in &mut sup.points {
        p.pos = m.transform_point3(p.pos);
    }
    for p in &mut sup.unsupported {
        p.pos = m.transform_point3(p.pos);
    }
    for t in &mut sup.tips {
        t.contact = m.transform_point3(t.contact);
        t.base = m.transform_point3(t.base);
    }
    for p in &mut sup.pillars {
        p.base = m.transform_point3(p.base);
        p.top = m.transform_point3(p.top);
    }
    for b in &mut sup.bridges {
        b.a = m.transform_point3(b.a);
        b.b = m.transform_point3(b.b);
    }
}

/// Overlay each object's realized support geometry into the scene, in the distinct support colour,
/// plus red cross markers for any island the auto-supporter couldn't anchor. While the edit tool
/// is live (`edit_obj` = the object being edited), individual columns get the whole-column tints:
/// blue under the cursor (`hovered`), deeper blue when selected — only the per-tip columns
/// (`solids[i] ↔ tips[i]`, the tessellation ordering contract) have an editable identity; trailing
/// bridge/raft solids stay teal.
fn add_supports_to_scene(
    scene: &mut Scene,
    objects: &[SceneObject],
    edit_obj: Option<usize>,
    hovered: Option<usize>,
    selected: Option<SupportSel>,
    moving: Option<usize>,
) {
    for (oi, obj) in objects.iter().enumerate() {
        let Some(sup) = obj.supports.as_ref() else {
            continue;
        };
        let out = if Some(oi) == moving {
            &mut scene.moving_model
        } else {
            &mut scene.model
        };
        let editing = edit_obj == Some(oi);
        for (i, m) in sup.solids.iter().enumerate() {
            let color = if editing && i < sup.tips.len() {
                if selected == Some(SupportSel::Tip(i)) {
                    COLOR_SUPPORT_SELECTED
                } else if hovered == Some(i) {
                    COLOR_SUPPORT_HOVER
                } else {
                    COLOR_SUPPORT
                }
            } else {
                COLOR_SUPPORT
            };
            for t in &m.triangles {
                let normal = [t.normal.x, t.normal.y, t.normal.z];
                for v in t.vertices {
                    out.push(Vertex {
                        pos: [v.x, v.y, v.z],
                        normal,
                        color,
                    });
                }
            }
        }
        // Unplaceable points are no longer drawn here — they surface as amber attention-point
        // spheres (see `add_attention_markers_to_scene`), unified with the pre-flight islands.
    }
}

/// Pick markers for the edit-supports tool: a small 3-axis cross at every tip contact of the
/// selected object (bright teal), amber + larger for the selected one. (Unplaceable points aren't
/// drawn here — they surface as attention-point spheres via `add_attention_markers_to_scene`.)
fn add_support_edit_markers(
    scene: &mut Scene,
    obj: Option<&SceneObject>,
    selected: Option<SupportSel>,
) {
    let Some(sup) = obj.and_then(|o| o.supports.as_ref()) else {
        return;
    };
    let mut cross = |c: Vec3, r: f32, color: [f32; 3]| {
        for d in [Vec3::X, Vec3::Y, Vec3::Z] {
            scene.grid.push(LineVertex {
                pos: [(c - d * r).x, (c - d * r).y, (c - d * r).z],
                color,
            });
            scene.grid.push(LineVertex {
                pos: [(c + d * r).x, (c + d * r).y, (c + d * r).z],
                color,
            });
        }
    };
    for (i, t) in sup.tips.iter().enumerate() {
        let sel = selected == Some(SupportSel::Tip(i));
        cross(
            t.contact,
            if sel { 0.9 } else { 0.5 },
            if sel {
                COLOR_TIP_SELECTED
            } else {
                COLOR_TIP_MARKER
            },
        );
    }
}

/// Mark each drain hole with a **solid filled disc** the size of the hole, sat on the surface — so you
/// see exactly where and how big each hole is (no outline).
fn add_drain_markers_to_scene(scene: &mut Scene, objects: &[SceneObject], moving: Option<usize>) {
    const SEG: usize = 24;
    for (oi, obj) in objects.iter().enumerate() {
        if obj.drain_holes.is_empty() {
            continue;
        }
        let out = if Some(oi) == moving {
            &mut scene.moving_model
        } else {
            &mut scene.model
        };
        let t = obj.transform();
        for h in &obj.drain_holes {
            let surf = t.transform_point3(h.point);
            let outward = -t.transform_vector3(h.dir).normalize_or_zero();
            // Basis perpendicular to the hole axis.
            let mut u = outward.cross(Vec3::Z);
            if u.length_squared() < 1e-6 {
                u = outward.cross(Vec3::X);
            }
            let u = u.normalize_or_zero();
            let v = outward.cross(u).normalize_or_zero();
            let r = h.radius_mm;
            let center = surf + outward * 0.2; // lift off the surface to avoid z-fighting
            let normal = [outward.x, outward.y, outward.z];
            let ring = |k: usize| {
                let a = std::f32::consts::TAU * k as f32 / SEG as f32;
                center + (u * a.cos() + v * a.sin()) * r
            };
            // Filled disc (triangle fan; the model pipeline draws no backfaces, so one winding suffices).
            for k in 0..SEG {
                for p in [center, ring(k), ring((k + 1) % SEG)] {
                    out.push(Vertex {
                        pos: [p.x, p.y, p.z],
                        normal,
                        color: COLOR_DRAIN,
                    });
                }
            }
        }
    }
}

/// Overlay the defect locations on every flagged model: hole rims in amber-yellow, non-manifold
/// edges in magenta, so the dark-red "broken" tint also says *where* it's broken. Segments come
/// pre-lifted off the surface (see `oni_geo::DefectEdges`) in the object's local frame; they
/// disappear on their own once a repair makes the health clean.
fn add_defect_markers_to_scene(scene: &mut Scene, objects: &[SceneObject], moving: Option<usize>) {
    for (oi, obj) in objects.iter().enumerate() {
        if obj.health.is_clean() || obj.defects.is_empty() {
            continue;
        }
        let out = if Some(oi) == moving {
            &mut scene.moving_lines
        } else {
            &mut scene.grid
        };
        let t = obj.transform();
        let mut lines = |segs: &[[Vec3; 2]], color: [f32; 3]| {
            for s in segs {
                for p in s {
                    let w = t.transform_point3(*p);
                    out.push(LineVertex {
                        pos: [w.x, w.y, w.z],
                        color,
                    });
                }
            }
        };
        lines(&obj.defects.boundary, COLOR_DEFECT_HOLE);
        lines(&obj.defects.non_manifold, COLOR_DEFECT_NM);
    }
}

/// Draw a **magenta** wireframe box around each resin trap, in the **overlay** line channel
/// (depth-test disabled) so a box inside a hollow cavity still shows.
/// Draw resin traps and suction cups as **wireframes of the trapped volume itself**, not as bounding
/// boxes.
///
/// A box tells you roughly where a cavity is; the cavity's own surface tells you what it is — which
/// way it drains, how it snakes through the model, whether one drain hole can reach all of it. Since
/// `Scene::overlay` is drawn with depth-testing disabled, these read as an x-ray of the fluid sitting
/// inside the part, which is precisely the mental model you need to aim a drain hole.
///
/// Traps and cups differ only by colour, because they *are* the same kind of object — an enclosed
/// voxel region — separated by how they drain (see `oni_slice::trap`).
fn add_trap_markers_to_scene(
    scene: &mut Scene,
    objects: &[SceneObject],
    traps: bool,
    cups: bool,
    skip: Option<usize>,
) {
    for (oi, obj) in objects.iter().enumerate() {
        if Some(oi) == skip {
            continue; // being dragged: its findings describe where it was, not where it is
        }
        if traps {
            for trap in &obj.traps {
                blob_wireframe(&mut scene.overlay, &trap.shape, COLOR_TRAP, trap.aabb);
            }
        }
        if cups {
            for cup in &obj.cups {
                blob_wireframe(&mut scene.overlay, &cup.shape, COLOR_CUP, cup.aabb);
            }
        }
    }
}

/// How many Laplacian passes to smooth an extracted cavity surface.
///
/// The detectors run on a ≥0.3 mm grid, so the raw isosurface is visibly faceted. Smoothing can't
/// invent detail below the cell size, but it turns a stair-stepped lump into something that reads as
/// a fluid volume — and it costs nothing next to the detection that produced it.
const BLOB_SMOOTH_PASSES: usize = 3;

/// Build the wireframe for one cavity: mask → distance field → isosurface → smooth → unique edges.
///
/// Reuses the hollowing pipeline wholesale (`dt` + `surface_nets`), which is why this is a handful of
/// lines rather than a meshing project. Falls back to the bounding box if the region is too small to
/// extract a surface from — better a crude marker than none.
fn blob_wireframe(out: &mut Vec<LineVertex>, blob: &VoxelBlob, color: [f32; 3], aabb: Aabb) {
    let Some(grid) = oni_hollow::voxel::VoxelGrid::from_occupancy(
        blob.origin,
        blob.cell,
        blob.nx,
        blob.ny,
        blob.nz,
        blob.occ.clone(),
    ) else {
        wire_box(out, aabb.min, aabb.max, color);
        return;
    };
    let dist = oni_hollow::dt::interior_distance_mm(&grid);
    // Half a cell in from the mask boundary — the surface of the void itself rather than a shell
    // inside it (which is what the same call means when hollowing).
    let tris = oni_hollow::surface_nets::extract(&grid, &dist, blob.cell * 0.5);
    if tris.is_empty() {
        wire_box(out, aabb.min, aabb.max, color);
        return;
    }

    // Weld by quantized position: surface nets emits a triangle soup, and smoothing needs to know
    // which corners are the same point.
    let quant = (blob.cell * 0.05).max(1e-4);
    let key = |p: Vec3| {
        (
            (p.x / quant).round() as i64,
            (p.y / quant).round() as i64,
            (p.z / quant).round() as i64,
        )
    };
    let mut index: std::collections::HashMap<(i64, i64, i64), u32> =
        std::collections::HashMap::new();
    let mut verts: Vec<Vec3> = Vec::new();
    let mut faces: Vec<[u32; 3]> = Vec::with_capacity(tris.len());
    for t in &tris {
        let mut f = [0u32; 3];
        for (n, v) in t.vertices.iter().enumerate() {
            f[n] = *index.entry(key(*v)).or_insert_with(|| {
                verts.push(*v);
                (verts.len() - 1) as u32
            });
        }
        faces.push(f);
    }

    // Unique undirected edges, which also give us the smoothing adjacency for free.
    let mut edges: std::collections::HashSet<(u32, u32)> = std::collections::HashSet::new();
    for f in &faces {
        for (a, b) in [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
            if a != b {
                edges.insert((a.min(b), a.max(b)));
            }
        }
    }

    // Laplacian smoothing: pull every vertex toward the average of its neighbours.
    let mut adj: Vec<Vec<u32>> = vec![Vec::new(); verts.len()];
    for &(a, b) in &edges {
        adj[a as usize].push(b);
        adj[b as usize].push(a);
    }
    for _ in 0..BLOB_SMOOTH_PASSES {
        let prev = verts.clone();
        for (i, v) in verts.iter_mut().enumerate() {
            if adj[i].is_empty() {
                continue;
            }
            let mean: Vec3 =
                adj[i].iter().map(|&n| prev[n as usize]).sum::<Vec3>() / adj[i].len() as f32;
            *v = prev[i].lerp(mean, 0.5);
        }
    }

    for (a, b) in edges {
        out.push(LineVertex {
            pos: verts[a as usize].to_array(),
            color,
        });
        out.push(LineVertex {
            pos: verts[b as usize].to_array(),
            color,
        });
    }
}

/// The last export's **print-resolution** island scan, shown in **both** pre-flight panels.
///
/// It lives next to the coarse check rather than only in a status line for a reason learned the hard
/// way: a user who pressed "Check traps + islands" and read the voxel numbers off the panel never
/// saw the authoritative figure at all, and went looking for the specks it mentions in the one place
/// they can't appear. The precise result has to sit beside the proxy it supersedes.
fn last_scan_line(ui: &mut egui::Ui, scan: Option<&IslandScan>) {
    let Some(scan) = scan else {
        return;
    };
    let specks = if scan.specks > 0 {
        format!(
            " · {} fleck(s) too small to mark (under {:.2} mm²)",
            scan.specks,
            IslandParams::default().min_area_mm2
        )
    } else {
        String::new()
    };
    ui.weak(format!(
        "Last slice, measured on the exported layers: {} island(s){specks}.",
        scan.islands.len()
    ))
    .on_hover_text(
        "Counted on the exact layers written to the file, so this is the authoritative figure — the \
         check above voxelizes at ≥0.3 mm and can only see gross detachment. It appears after a \
         Slice, since the layers have to exist to be measured. The flecks are single-pixel \
         detections, real but far too small to be worth a marker each; they're counted so the total \
         reconciles with tools like UVtools that list every one.",
    );
}

/// Radius (mm) of the attention-point spheres. Small because the marker sits half-in the surface
/// (a tip-sized nub, not a beach ball); the browsed one keeps this size and only changes colour.
const ATTN_R: f32 = 0.6;

/// Draw the unified **attention-point** markers: a small, bright, half-embedded ball at every spot
/// that needs a support — vivid red for Critical (islands), vivid cyan for Warning (unplaceable
/// supports). All go in the **depth-tested, back-face-culled** `overlay_tris` channel, so each is
/// occluded by the model and reads as a nub sunk into its surface — you only see the ones on
/// surfaces facing you (no all-of-them-through-the-model soup). The **browsed** one (`selected`)
/// keeps the same size + embedding and only switches to the lighter "in view" tint.
fn add_attention_markers_to_scene(
    scene: &mut Scene,
    points: &[AttentionPoint],
    selected: Option<usize>,
) {
    for (i, ap) in points.iter().enumerate() {
        let color = match (ap.severity, selected == Some(i)) {
            (Severity::Critical, false) => COLOR_ATTN_CRIT,
            (Severity::Critical, true) => COLOR_ATTN_CRIT_SEL,
            (Severity::Warning, false) => COLOR_ATTN_WARN,
            (Severity::Warning, true) => COLOR_ATTN_WARN_SEL,
        };
        solid_sphere(&mut scene.overlay_tris, ap.pos, ATTN_R, color);
    }
}

/// What the focused-topic step wants the caller to do.
enum TopicAction {
    /// Leave the step, back to the overview list.
    Back,
    /// Browse to finding `i` of the focused topic.
    Focus(usize),
    /// Apply this topic's remedy to the selected finding.
    Fix,
}

/// The focused step for one pre-flight topic: header, browser, and the topic's own fix button.
///
/// A free function returning an action rather than an `App` method, so the two panels that show it —
/// Prepare ▸ Pre-flight and Supports ▸ Edit — share **one** browser and therefore one meaning for
/// `selected_attention`. When each panel had its own browser over a different list, the same index
/// referred to different findings depending on which one you'd last touched.
fn topic_step_ui(
    ui: &mut egui::Ui,
    topic: PreflightTopic,
    n: usize,
    sel: Option<usize>,
    show_back: bool,
) -> Option<TopicAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        if show_back && ui.button("← Back").clicked() {
            action = Some(TopicAction::Back);
        }
        ui.label(egui::RichText::new(topic.label()).strong());
    });
    if n == 0 {
        ui.weak("✓ All clear.");
        return action;
    }
    ui.weak(topic.consequence());
    ui.horizontal(|ui| {
        if ui
            .button("◀ Prev")
            .on_hover_text("Fly to the previous one")
            .clicked()
        {
            action = Some(TopicAction::Focus(match sel {
                Some(i) if i > 0 => i - 1,
                _ => n - 1,
            }));
        }
        ui.label(match sel {
            Some(i) => format!("{} {}/{n}", topic.item(), i + 1),
            None => format!("—/{n}"),
        });
        if ui
            .button("Next ▶")
            .on_hover_text("Fly to the next one")
            .clicked()
        {
            action = Some(TopicAction::Focus(match sel {
                Some(i) if i + 1 < n => i + 1,
                _ => 0,
            }));
        }
    });
    if sel.is_some() {
        if ui
            .button(format!("{} {}", icons::ADD, topic.remedy()))
            .on_hover_text(topic.remedy_hint())
            .clicked()
        {
            action = Some(TopicAction::Fix);
        }
    } else {
        ui.weak("Step to one, then fix it.");
    }
    action
}

/// A solid UV-sphere (outward-facing CCW triangles with per-vertex outward normals) appended to a
/// `Vertex` buffer — for the depth-tested, back-face-culled attention markers.
fn solid_sphere(out: &mut Vec<Vertex>, center: Vec3, r: f32, color: [f32; 3]) {
    const RINGS: usize = 8; // latitude bands (0..π)
    const SECT: usize = 12; // longitude sectors (0..2π)
    let dir = |i: usize, j: usize| -> Vec3 {
        let theta = std::f32::consts::PI * i as f32 / RINGS as f32;
        let phi = std::f32::consts::TAU * j as f32 / SECT as f32;
        Vec3::new(
            theta.sin() * phi.cos(),
            theta.sin() * phi.sin(),
            theta.cos(),
        )
    };
    for i in 0..RINGS {
        for j in 0..SECT {
            // Two triangles per quad, wound CCW as seen from outside (see the winding derivation:
            // (i,j),(i+1,j),(i+1,j+1) and (i,j),(i+1,j+1),(i,j+1) both face outward).
            for d in [
                dir(i, j),
                dir(i + 1, j),
                dir(i + 1, j + 1),
                dir(i, j),
                dir(i + 1, j + 1),
                dir(i, j + 1),
            ] {
                let p = center + d * r;
                out.push(Vertex {
                    pos: [p.x, p.y, p.z],
                    normal: [d.x, d.y, d.z],
                    color,
                });
            }
        }
    }
}

/// Append the 12 edges of an axis-aligned box (world min→max) to a `LineVertex` buffer.
fn wire_box(v: &mut Vec<LineVertex>, min: Vec3, max: Vec3, color: [f32; 3]) {
    let c = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
    let corners = [
        c(min.x, min.y, min.z),
        c(max.x, min.y, min.z),
        c(max.x, max.y, min.z),
        c(min.x, max.y, min.z),
        c(min.x, min.y, max.z),
        c(max.x, min.y, max.z),
        c(max.x, max.y, max.z),
        c(min.x, max.y, max.z),
    ];
    const EDGES: [(usize, usize); 12] = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 0), // bottom
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 4), // top
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7), // verticals
    ];
    for &(a, b) in &EDGES {
        line(v, corners[a], corners[b], color);
    }
}

/// Slab ray/AABB test; returns the near hit distance if the ray hits the box.
fn ray_aabb(o: Vec3, d: Vec3, min: Vec3, max: Vec3) -> Option<f32> {
    let inv = Vec3::new(
        if d.x != 0.0 { 1.0 / d.x } else { f32::INFINITY },
        if d.y != 0.0 { 1.0 / d.y } else { f32::INFINITY },
        if d.z != 0.0 { 1.0 / d.z } else { f32::INFINITY },
    );
    let t1 = (min - o) * inv;
    let t2 = (max - o) * inv;
    let near = t1.min(t2).max_element();
    let far = t1.max(t2).min_element();
    if far >= near.max(0.0) {
        Some(if near >= 0.0 { near } else { far })
    } else {
        None
    }
}

/// Nearest ray hit over the *editable* support columns of `sup` within `max_t`, as
/// `(distance, tip index)`. Only the first `tips.len()` solids are tested — the tessellation
/// ordering contract (`solids[i] ↔ tips[i]`) gives each an editable identity; trailing
/// bridge/raft/unpaired solids are not pickable. Solids are already world-space. ~40k triangle
/// tests for a 200-column forest → sub-millisecond, fine to run per hovered frame.
fn pick_support_column(
    o: Vec3,
    d: Vec3,
    sup: &SupportStructure,
    max_t: f32,
) -> Option<(f32, usize)> {
    let mut best: Option<(f32, usize)> = None;
    for (i, m) in sup.solids.iter().take(sup.tips.len()).enumerate() {
        for tri in &m.triangles {
            if let Some((t, _)) =
                ray_triangle(o, d, tri.vertices[0], tri.vertices[1], tri.vertices[2])
            {
                if t < max_t && best.is_none_or(|(bt, _)| t < bt) {
                    best = Some((t, i));
                }
            }
        }
    }
    best
}

/// Nearest ray↔triangle hit over world-space triangles → (hit point, geometric normal, distance).
fn ray_mesh_hit(o: Vec3, d: Vec3, tris: &[[Vec3; 3]]) -> Option<(Vec3, Vec3, f32)> {
    let mut best: Option<(f32, Vec3)> = None;
    for tri in tris {
        if let Some((t, n)) = ray_triangle(o, d, tri[0], tri[1], tri[2]) {
            if best.is_none_or(|(bt, _)| t < bt) {
                best = Some((t, n));
            }
        }
    }
    best.map(|(t, n)| (o + d * t, n, t))
}

/// Closest point to `p` on a soup of world triangles (per-triangle closest, nearest wins). `None`
/// for an empty soup. Used to snap an island's voxel-centroid marker onto the real surface before
/// dropping a manual support there.
fn closest_point_on_tris(p: Vec3, tris: &[[Vec3; 3]]) -> Option<Vec3> {
    let mut best: Option<(f32, Vec3)> = None;
    for t in tris {
        let q = closest_point_on_tri(p, t[0], t[1], t[2]);
        let d2 = (q - p).length_squared();
        if best.is_none_or(|(bd, _)| d2 < bd) {
            best = Some((d2, q));
        }
    }
    best.map(|(_, q)| q)
}

/// Closest point to `p` on triangle `abc` (Ericson, *Real-Time Collision Detection*): classifies `p`
/// against the triangle's Voronoi regions (vertices, edges, face) and returns the barycentric point.
fn closest_point_on_tri(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return a + ab * v;
    }
    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return a + ac * w;
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return b + (c - b) * w;
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    a + ab * v + ac * w
}

/// Möller–Trumbore ray↔triangle (two-sided) → (distance, geometric normal).
fn ray_triangle(o: Vec3, d: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<(f32, Vec3)> {
    let (e1, e2) = (b - a, c - a);
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-8 {
        return None;
    }
    let inv = 1.0 / det;
    let tv = o - a;
    let u = tv.dot(p) * inv;
    if !(-1e-5..=1.0 + 1e-5).contains(&u) {
        return None;
    }
    let q = tv.cross(e1);
    let v = d.dot(q) * inv;
    if v < -1e-5 || u + v > 1.0 + 1e-5 {
        return None;
    }
    let t = e2.dot(q) * inv;
    (t > 1e-4).then(|| (t, e1.cross(e2).normalize_or_zero()))
}

// --- Layer-range clip slider (right-edge overlay) geometry ---

/// Vertical clip-slider track within the viewport `rect`: `(track_top_y, track_bottom_y, center_x)`.
/// Value 0 maps to the bottom, `max` to the top. The track starts well below the top edge so the
/// view-controls overlay (pinned in the top-right corner, ~34 px tall + margins) never collides
/// with the top handle or its label.
fn clip_track(rect: egui::Rect) -> (f32, f32, f32) {
    let top_margin = 58.0;
    let bottom_margin = 18.0;
    let cx = (rect.right() - 26.0).max(rect.left());
    (
        rect.top() + top_margin,
        (rect.bottom() - bottom_margin).max(rect.top() + top_margin + 1.0),
        cx,
    )
}

/// Layer value -> track Y (0 at the bottom, `max` at the top).
fn clip_val_to_y(v: u32, max: u32, top: f32, bottom: f32) -> f32 {
    let t = if max == 0 { 0.0 } else { v as f32 / max as f32 };
    bottom + (top - bottom) * t
}

/// Track Y -> layer value, clamped to `0..=max`.
fn clip_y_to_val(y: f32, max: u32, top: f32, bottom: f32) -> u32 {
    if (bottom - top).abs() < 1e-3 {
        return 0;
    }
    let t = ((bottom - y) / (bottom - top)).clamp(0.0, 1.0);
    (t * max as f32).round() as u32
}

/// Move a clip handle to the pointer Y (`top` = upper handle), keeping `lo <= hi`. Free function
/// (mutates the two fields directly) so it can run while the viewport holds `&mut self.viewport`.
fn set_clip_from_y(
    clip_lo: &mut u32,
    clip_hi: &mut u32,
    max: u32,
    top: bool,
    y: f32,
    rect: egui::Rect,
) {
    if max == 0 {
        return;
    }
    let (t, b, _) = clip_track(rect);
    let v = clip_y_to_val(y, max, t, b);
    if top {
        *clip_hi = v.max(*clip_lo);
    } else {
        *clip_lo = v.min(*clip_hi);
    }
}

/// If the pointer is over the clip track, which handle it grabs: `Some(true)` = upper (top-down)
/// handle, `Some(false)` = lower (bottom-up) handle, picking the nearer one. `None` otherwise. In
/// `single` mode only the upper handle exists, so any grab on the track returns `Some(true)`.
fn clip_handle_hit(
    rect: egui::Rect,
    pp: egui::Pos2,
    lo: u32,
    hi: u32,
    max: u32,
    single: bool,
) -> Option<bool> {
    if max == 0 {
        return None;
    }
    let (top, bottom, cx) = clip_track(rect);
    if (pp.x - cx).abs() > 14.0 || pp.y < top - 14.0 || pp.y > bottom + 14.0 {
        return None;
    }
    if single {
        return Some(true);
    }
    let y_lo = clip_val_to_y(lo, max, top, bottom);
    let y_hi = clip_val_to_y(hi, max, top, bottom);
    Some((pp.y - y_hi).abs() <= (pp.y - y_lo).abs())
}

/// Nearest object whose AABB the ray hits.
fn pick_object(aabbs: &[Aabb], o: Vec3, d: Vec3) -> Option<usize> {
    let mut best: Option<(f32, usize)> = None;
    for (i, bb) in aabbs.iter().enumerate() {
        if let Some(t) = ray_aabb(o, d, bb.min, bb.max) {
            if best.is_none_or(|(bt, _)| t < bt) {
                best = Some((t, i));
            }
        }
    }
    best.map(|(_, i)| i)
}

/// Map a screen pointer within `rect` to a world ray via the camera.
fn pointer_ray(cam: &Camera, rect: egui::Rect, pp: egui::Pos2, aspect: f32) -> (Vec3, Vec3) {
    let local = pp - rect.min;
    let ndc = Vec2::new(
        2.0 * local.x / rect.width() - 1.0,
        1.0 - 2.0 * local.y / rect.height(),
    );
    cam.ray(aspect, ndc)
}

/// Apply a scale edit to one axis of `o`, honouring its aspect-ratio link. Shared by the Scale %
/// and Size mm fields so the two rows can't disagree about what the link means.
///
/// Linked, the edit becomes a **ratio** applied to all three axes — and the *ratio* is what gets
/// clamped, not each axis afterwards: hitting a bound then holds the model's proportions instead of
/// quietly reshaping it. Unlinked, only `axis` moves.
fn apply_scale_edit(o: &mut SceneObject, axis: usize, new_pct: f32) {
    let old = o.scale_pct[axis];
    if !o.scale_locked || old.abs() < 1e-6 {
        o.scale_pct[axis] = new_pct.clamp(SCALE_MIN, SCALE_MAX);
        return;
    }
    let lo = o
        .scale_pct
        .iter()
        .fold(f32::NEG_INFINITY, |a, &v| a.max(SCALE_MIN / v));
    let hi = o
        .scale_pct
        .iter()
        .fold(f32::INFINITY, |a, &v| a.min(SCALE_MAX / v));
    let ratio = (new_pct / old).clamp(lo, hi.max(lo));
    for v in o.scale_pct.iter_mut() {
        *v = (*v * ratio).clamp(SCALE_MIN, SCALE_MAX);
    }
}

/// How much thicker than requested a hollow wall can come out at `scale`.
///
/// The shell is carved in the model's own frame at `wall / min(scale)` (see `pump_hollow_queue`), so
/// in the world it measures exactly the requested figure along the least-scaled axis and up to
/// `wall × spread` along the most-scaled one. `1.0` for a uniform scale — the whole notion only
/// exists because the axes can differ. Anything that has to get *through* a wall (drain channels)
/// sizes itself against this, not against the nominal wall.
fn wall_spread(scale: [f32; 3]) -> f32 {
    let s = Vec3::from(scale);
    s.max_element() / s.min_element().max(1e-3)
}

/// A mesh's own bounding-box size (local frame, no placement transform). `Vec3::ZERO` for an empty
/// mesh — callers guard against dividing by it.
fn local_size(mesh: &Mesh) -> Vec3 {
    mesh.aabb().map(|bb| bb.max - bb.min).unwrap_or(Vec3::ZERO)
}

/// Gizmo origin (object center) and axis-arm length, sized to the object.
fn gizmo_geom(aabb: &Aabb) -> (Vec3, f32) {
    let len = (aabb.size().max_element() * 0.6).max(5.0);
    (aabb.center(), len)
}

/// Closest-point parameters between an axis line (`origin + s*axis`, `axis` unit) and a ray.
/// Returns `(s, t, distance)`.
fn closest_axis_param(origin: Vec3, axis: Vec3, ro: Vec3, rd: Vec3) -> Option<(f32, f32, f32)> {
    let w0 = origin - ro;
    let b = axis.dot(rd);
    let denom = 1.0 - b * b;
    if denom.abs() < 1e-6 {
        return None; // axis and ray nearly parallel
    }
    let d = axis.dot(w0);
    let e = rd.dot(w0);
    let s = (b * e - d) / denom;
    let t = (e - b * d) / denom;
    let p_axis = origin + axis * s;
    let p_ray = ro + rd * t;
    Some((s, t, (p_axis - p_ray).length()))
}

/// Pick the translate-gizmo axis (0=X,1=Y,2=Z) the ray is closest to, with its `s` parameter.
fn pick_gizmo_axis(origin: Vec3, len: f32, ro: Vec3, rd: Vec3) -> Option<(usize, f32)> {
    let axes = [Vec3::X, Vec3::Y, Vec3::Z];
    let thresh = len * 0.2;
    let mut best: Option<(f32, usize, f32)> = None;
    for (i, &u) in axes.iter().enumerate() {
        if let Some((s, t, dist)) = closest_axis_param(origin, u, ro, rd) {
            if t >= 0.0
                && (0.0..=len * 1.25).contains(&s)
                && dist < thresh
                && best.is_none_or(|(bd, _, _)| dist < bd)
            {
                best = Some((dist, i, s));
            }
        }
    }
    best.map(|(_, i, s)| (i, s))
}

fn ring_basis(axis: usize) -> (Vec3, Vec3) {
    match axis {
        0 => (Vec3::Y, Vec3::Z), // X ring lies in the YZ plane
        1 => (Vec3::Z, Vec3::X), // Y ring lies in the ZX plane
        _ => (Vec3::X, Vec3::Y), // Z ring lies in the XY plane
    }
}

/// Angle of the ray's hit on the rotate-gizmo ring plane (through `origin`, normal = axis).
fn ray_ring_angle(origin: Vec3, axis: usize, ro: Vec3, rd: Vec3) -> Option<f32> {
    let normal = [Vec3::X, Vec3::Y, Vec3::Z][axis];
    let denom = rd.dot(normal);
    if denom.abs() < 1e-6 {
        return None;
    }
    let t = (origin - ro).dot(normal) / denom;
    if t < 0.0 {
        return None;
    }
    let rel = (ro + rd * t) - origin;
    let (u, w) = ring_basis(axis);
    Some(rel.dot(w).atan2(rel.dot(u)))
}

/// Pick the rotate-gizmo ring (axis + grab angle) the ray crosses near its radius.
fn pick_gizmo_ring(origin: Vec3, radius: f32, ro: Vec3, rd: Vec3) -> Option<(usize, f32)> {
    let tol = radius * 0.18;
    let mut best: Option<(f32, usize, f32)> = None;
    for axis in 0..3 {
        let normal = [Vec3::X, Vec3::Y, Vec3::Z][axis];
        let denom = rd.dot(normal);
        if denom.abs() < 1e-6 {
            continue;
        }
        let t = (origin - ro).dot(normal) / denom;
        if t < 0.0 {
            continue;
        }
        let rel = (ro + rd * t) - origin;
        let err = (rel.length() - radius).abs();
        if err < tol {
            let (u, w) = ring_basis(axis);
            let angle = rel.dot(w).atan2(rel.dot(u));
            if best.is_none_or(|(be, _, _)| err < be) {
                best = Some((err, axis, angle));
            }
        }
    }
    best.map(|(_, axis, angle)| (axis, angle))
}

/// Wrap an angle to (-π, π].
fn wrap_angle(a: f32) -> f32 {
    use std::f32::consts::PI;
    (a + PI).rem_euclid(2.0 * PI) - PI
}

const GIZMO_COLORS: [[f32; 3]; 3] = [[0.90, 0.25, 0.25], [0.25, 0.80, 0.30], [0.35, 0.45, 0.95]];

fn line(v: &mut Vec<LineVertex>, a: Vec3, b: Vec3, color: [f32; 3]) {
    v.push(LineVertex {
        pos: [a.x, a.y, a.z],
        color,
    });
    v.push(LineVertex {
        pos: [b.x, b.y, b.z],
        color,
    });
}

/// Gizmo geometry for the selected object, depending on the active mode.
fn gizmo_lines(mode: GizmoMode, aabb: &Aabb) -> Vec<LineVertex> {
    let (origin, len) = gizmo_geom(aabb);
    let axes = [Vec3::X, Vec3::Y, Vec3::Z];
    let mut v = Vec::new();
    match mode {
        GizmoMode::Translate => {
            for axis in 0..3 {
                let tip = origin + axes[axis] * len;
                line(&mut v, origin, tip, GIZMO_COLORS[axis]);
                arrowhead(
                    &mut v,
                    tip,
                    axes[axis],
                    axis,
                    len * 0.18,
                    len * 0.07,
                    GIZMO_COLORS[axis],
                );
            }
        }
        GizmoMode::Scale => {
            for axis in 0..3 {
                let tip = origin + axes[axis] * len;
                line(&mut v, origin, tip, GIZMO_COLORS[axis]);
                wire_cube(&mut v, tip, len * 0.06, GIZMO_COLORS[axis]);
            }
        }
        GizmoMode::Rotate => {
            let segs = 48;
            for axis in 0..3 {
                let (u, w) = ring_basis(axis);
                let mut prev = origin + u * len;
                for k in 1..=segs {
                    let th = std::f32::consts::TAU * k as f32 / segs as f32;
                    let p = origin + (u * th.cos() + w * th.sin()) * len;
                    line(&mut v, prev, p, GIZMO_COLORS[axis]);
                    prev = p;
                }
                // Grab handle: a diamond bead threaded on the ring at its start angle, poles aligned
                // to the rotation axis (so it reads as a knob strung on the wire), equator in-plane.
                let bead = origin + u * len;
                wire_octahedron(
                    &mut v,
                    bead,
                    axes[axis],
                    u,
                    w,
                    len * 0.09,
                    GIZMO_COLORS[axis],
                );
            }
        }
    }
    v
}

/// A small wireframe arrowhead (pyramid) at the tip of a translate-gizmo arm.
fn arrowhead(
    v: &mut Vec<LineVertex>,
    tip: Vec3,
    dir: Vec3,
    axis: usize,
    head_len: f32,
    head_rad: f32,
    color: [f32; 3],
) {
    let apex = tip + dir * head_len;
    let (u, w) = ring_basis(axis);
    let base = [
        tip + u * head_rad,
        tip + w * head_rad,
        tip - u * head_rad,
        tip - w * head_rad,
    ];
    for i in 0..4 {
        line(v, apex, base[i], color);
        line(v, base[i], base[(i + 1) % 4], color);
    }
}

/// A small wireframe cube centered at `center` (scale-gizmo handle).
fn wire_cube(v: &mut Vec<LineVertex>, center: Vec3, half: f32, color: [f32; 3]) {
    let mut corners = [Vec3::ZERO; 8];
    for x in 0..2 {
        for y in 0..2 {
            for z in 0..2 {
                let s = |b: usize| if b == 1 { half } else { -half };
                corners[x * 4 + y * 2 + z] = center + Vec3::new(s(x), s(y), s(z));
            }
        }
    }
    const EDGES: [(usize, usize); 12] = [
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
        (0, 2),
        (1, 3),
        (4, 6),
        (5, 7),
        (0, 1),
        (2, 3),
        (4, 5),
        (6, 7),
    ];
    for &(a, b) in &EDGES {
        line(v, corners[a], corners[b], color);
    }
}

/// A small wireframe octahedron (diamond bead) — the rotate-gizmo handle, threaded onto a ring.
/// `n` is the rotation axis (poles point along it); `r`/`t` span the ring plane (the equator).
fn wire_octahedron(
    v: &mut Vec<LineVertex>,
    center: Vec3,
    n: Vec3,
    r: Vec3,
    t: Vec3,
    half: f32,
    color: [f32; 3],
) {
    let top = center + n * half;
    let bot = center - n * half;
    let eq = [
        center + r * half,
        center + t * half,
        center - r * half,
        center - t * half,
    ];
    for i in 0..4 {
        line(v, top, eq[i], color); // upper faces
        line(v, bot, eq[i], color); // lower faces
        line(v, eq[i], eq[(i + 1) % 4], color); // equator
    }
}

/// Downscale slice params so the longest side is at most `max_px`, preserving physical scale.
fn downscale_params(mut p: SliceParams, max_px: u32) -> SliceParams {
    let maxdim = p.resolution.x.max(p.resolution.y);
    if maxdim > max_px {
        let scale = max_px as f32 / maxdim as f32;
        let nx = ((p.resolution.x as f32 * scale).round() as u32).max(1);
        let ny = ((p.resolution.y as f32 * scale).round() as u32).max(1);
        p.pixel_size_um.0 *= p.resolution.x as f32 / nx as f32;
        p.pixel_size_um.1 *= p.resolution.y as f32 / ny as f32;
        p.resolution = Resolution::new(nx, ny);
    }
    p
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// File name without its extension (e.g. `cali-dragon.stl` → `cali-dragon`) — used to name objects.
/// The "Add shape" menu. Returns the picked primitive, so the caller owns the `&mut self` borrow
/// rather than this closure — the same reason the pre-flight topic UI is a free function.
fn add_shape_menu(ui: &mut egui::Ui) -> Option<oni_geo::Primitive> {
    let mut picked = None;
    ui.menu_button(format!("{} Add shape", icons::ADD), |ui| {
        for p in oni_geo::Primitive::ALL {
            // The mascot is not a geometric primitive — set it apart from the test shapes.
            if p == oni_geo::Primitive::Daruma {
                ui.separator();
            }
            if ui.button(p.label()).on_hover_text(p.hint()).clicked() {
                picked = Some(p);
                ui.close();
            }
        }
    })
    .response
    .on_hover_text(
        "Drop a built-in test shape on the plate — no file needed. Each one exercises something: \
         a dome is a suction cup, a tube is the bore that looks like one but drains, a sphere is \
         the canonical support test.",
    );
    picked
}

/// `Sphere`, then `Sphere 2`, `Sphere 3`… Primitives have no filename to distinguish them, so
/// without this a plate of test shapes is a list of identical rows.
fn unique_object_name(objects: &[SceneObject], base: &str) -> String {
    if !objects.iter().any(|o| o.name == base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|c| !objects.iter().any(|o| &o.name == c))
        .unwrap_or_else(|| base.to_string())
}

fn file_stem(path: &std::path::Path) -> String {
    path.file_stem()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| file_name(path))
}

/// Truncate a name to `max` characters (ellipsised), so a long file name doesn't stretch the object
/// list — the row shows this while the full name stays on hover.
fn truncate_name(name: &str, max: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max {
        name.to_string()
    } else {
        let head: String = chars[..max.saturating_sub(1)].iter().collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A unit quad in the z=0 plane, centred at the origin ([-1,1]²), as two triangles.
    fn quad_z0() -> [[Vec3; 3]; 2] {
        let a = Vec3::new(-1.0, -1.0, 0.0);
        let b = Vec3::new(1.0, -1.0, 0.0);
        let c = Vec3::new(1.0, 1.0, 0.0);
        let d = Vec3::new(-1.0, 1.0, 0.0);
        [[a, b, c], [a, c, d]]
    }

    /// The whole point of the feature: a file that still explains itself later.
    #[test]
    fn output_name_carries_printer_resin_layer_and_time() {
        assert_eq!(
            compose_output_name(
                "plate-1",
                Some("saturn4ultra12k"),
                Some("sunlu-abs-black"),
                50,
                Some(12.0 * 3600.0 + 3.0 * 60.0),
                "goo",
            ),
            "plate-1_saturn4ultra12k_sunlu-abs-black_50um_12h03m.goo",
        );
    }

    /// A resin's 35 µm and 50 µm profiles are the same bottle and share a
    /// short_name — the layer-height segment is the only thing telling the two
    /// exports apart, so it must be the *only* difference.
    #[test]
    fn only_the_layer_height_segment_distinguishes_the_same_bottle() {
        let at = |um| {
            compose_output_name(
                "plate-1",
                Some("saturn4ultra12k"),
                Some("sunlu-abs-black"),
                um,
                Some(3600.0),
                "goo",
            )
        };
        assert_eq!(
            at(50),
            "plate-1_saturn4ultra12k_sunlu-abs-black_50um_1h00m.goo"
        );
        assert_eq!(
            at(35),
            "plate-1_saturn4ultra12k_sunlu-abs-black_35um_1h00m.goo"
        );
    }

    /// Unresolved pieces vanish rather than leaving `__` holes.
    #[test]
    fn missing_pieces_are_dropped_not_left_empty() {
        assert_eq!(
            compose_output_name("plate-1", None, None, 0, None, "goo"),
            "plate-1.goo",
        );
        // No model on the plate → no time, but everything else still stands.
        assert_eq!(
            compose_output_name(
                "plate-1",
                Some("mars4ultra"),
                Some("siraya-blu"),
                50,
                None,
                "goo"
            ),
            "plate-1_mars4ultra_siraya-blu_50um.goo",
        );
        // A sub-second estimate is not a print; it must not read as a segment.
        assert_eq!(
            compose_output_name("plate-1", None, None, 0, Some(0.4), "goo"),
            "plate-1.goo",
        );
    }

    #[test]
    fn a_hand_typed_prefix_cannot_break_the_path() {
        assert_eq!(
            compose_output_name("Alien Skull / v2", None, None, 0, None, "ctb"),
            "alien-skull-v2.ctb",
        );
        // Nothing usable left after slugging → fall back, never emit ".goo".
        assert_eq!(
            compose_output_name("///", None, None, 0, None, "goo"),
            "plate-1.goo"
        );
        assert_eq!(
            compose_output_name("", None, None, 0, None, "goo"),
            "plate-1.goo"
        );
    }

    #[test]
    fn compact_duration_is_filename_safe_and_sorts() {
        assert_eq!(fmt_duration_compact(12.0 * 3600.0 + 3.0 * 60.0), "12h03m");
        assert_eq!(fmt_duration_compact(3600.0), "1h00m");
        assert_eq!(fmt_duration_compact(45.0 * 60.0), "45m");
        // Never "0m": a print that rounds below a minute is still a print.
        assert_eq!(fmt_duration_compact(20.0), "1m");
        assert_eq!(fmt_duration_compact(0.0), "1m");
        assert_eq!(fmt_duration_compact(-5.0), "1m");
        for s in [0.0, 59.0, 3599.0, 86_400.0] {
            let out = fmt_duration_compact(s);
            assert!(
                out.chars().all(|c| c.is_ascii_alphanumeric()),
                "{s}s produced {out:?}, which is not filename-safe",
            );
        }
    }

    /// During a live drag the dragged object (and only it) lands in the moving layer, so the
    /// viewport can transform it per frame without rebuilding everything else.
    #[test]
    fn the_dragged_object_goes_to_the_moving_layer() {
        let tri = |x: f32| {
            PositionedModel::new(Mesh::new(vec![oni_geo::Triangle::new(
                Vec3::new(x, 0.0, 0.0),
                Vec3::new(x + 1.0, 0.0, 0.0),
                Vec3::new(x, 1.0, 0.0),
            )]))
        };
        let models = [tri(0.0), tri(5.0), tri(10.0)];
        let build = (100.0, 100.0, 100.0);
        let still = scene_from_models(&models, Some(1), &[], build, false, None);
        assert!(still.moving_model.is_empty());
        let drag = scene_from_models(&models, Some(1), &[], build, false, Some(1));
        assert_eq!(drag.moving_model.len(), 3, "one triangle moves");
        assert_eq!(
            drag.model.len(),
            still.model.len() - 3,
            "the rest stays put"
        );
        assert!(drag
            .moving_model
            .iter()
            .all(|v| v.pos[0] >= 5.0 && v.pos[0] <= 6.0));
    }

    #[test]
    fn snap_projects_onto_the_face() {
        // A point above the middle of the quad snaps straight down to the plane, same x/y.
        let tris = quad_z0();
        let q = closest_point_on_tris(Vec3::new(0.3, -0.2, 5.0), &tris).unwrap();
        assert!((q - Vec3::new(0.3, -0.2, 0.0)).length() < 1e-4, "got {q:?}");
    }

    #[test]
    fn snap_clamps_to_edge_and_vertex() {
        let tris = quad_z0();
        // Outside past the +x edge → clamps to x=1 (edge), y preserved.
        let e = closest_point_on_tris(Vec3::new(5.0, 0.4, 0.0), &tris).unwrap();
        assert!((e - Vec3::new(1.0, 0.4, 0.0)).length() < 1e-4, "edge {e:?}");
        // Past the +x+y corner → clamps to the (1,1) vertex.
        let v = closest_point_on_tris(Vec3::new(9.0, 9.0, 3.0), &tris).unwrap();
        assert!(
            (v - Vec3::new(1.0, 1.0, 0.0)).length() < 1e-4,
            "corner {v:?}"
        );
    }

    #[test]
    fn empty_soup_snaps_to_nothing() {
        assert!(closest_point_on_tris(Vec3::ZERO, &[]).is_none());
    }

    /// Storage must stay keyed on `APP_NAME`, **not** the window's `APP_ID`. eframe otherwise derives
    /// the persistence folder from `app_id`, which on **macOS** (case-preserving `storage_dir`) is a
    /// *different* folder and would orphan the user's saved profiles/library/settings. On Linux
    /// `storage_dir` lowercases, so the two coincide there — hence comparing against
    /// `storage_dir(APP_NAME)` rather than a literal folder name. If this fails, someone re-pointed
    /// `persistence_path` at the app id — don't "fix" the test, keep the path stable.
    #[test]
    fn storage_path_is_keyed_on_app_name_not_app_id() {
        assert_ne!(
            APP_NAME, APP_ID,
            "the two identities are intentionally different — that's why the pin exists"
        );
        let Some(path) = storage_path() else {
            return; // no home dir in this environment; nothing to assert
        };
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("app.ron"),
            "persistence_path must be the RON *file*, not its folder"
        );
        assert_eq!(
            path.parent(),
            eframe::storage_dir(APP_NAME).as_deref(),
            "storage must resolve from APP_NAME, not APP_ID"
        );
    }

    #[test]
    fn solid_sphere_is_outward_wound_and_watertight_ish() {
        // Every triangle's geometric normal should point outward (same side as its centroid minus
        // the sphere centre) — that's what back-face culling relies on to show the near hemisphere.
        let mut v = Vec::new();
        let center = Vec3::new(2.0, -1.0, 3.0);
        solid_sphere(&mut v, center, 1.5, [1.0, 0.0, 0.0]);
        assert!(!v.is_empty());
        for tri in v.as_chunks::<3>().0 {
            let p = |i: usize| Vec3::from_array(tri[i].pos);
            let (a, b, c) = (p(0), p(1), p(2));
            let gn = (b - a).cross(c - a);
            if gn.length_squared() < 1e-9 {
                continue; // degenerate pole triangle
            }
            let outward = (a + b + c) / 3.0 - center;
            assert!(
                gn.dot(outward) > 0.0,
                "triangle wound inward: n·out = {}",
                gn.dot(outward)
            );
        }
    }

    /// `orbit_rotation` has to be *exactly* the rotation the eye underwent, or orbiting about a
    /// pivot slides instead of pivoting. Checked against the camera's own `eye_dir` formula across a
    /// spread of angles and both drag axes — a flipped pitch sign passes every horizontal drag and
    /// fails only on vertical ones, so both are exercised.
    #[test]
    fn orbit_rotation_matches_the_eye() {
        // Mirrors `viewport::Camera::eye_dir` (private there).
        let eye_dir = |yaw: f32, pitch: f32| {
            Vec3::new(
                pitch.cos() * yaw.cos(),
                pitch.cos() * yaw.sin(),
                pitch.sin(),
            )
        };
        for &(y0, p0) in &[(0.0f32, 0.0f32), (0.9, 0.6), (-2.3, -0.8), (3.0, 1.2)] {
            for &(dy, dp) in &[
                (0.0f32, 0.0f32),
                (0.30, 0.0), // pure horizontal drag
                (0.0, 0.25), // pure vertical drag — where a sign error hides
                (0.0, -0.25),
                (-0.40, 0.18),
            ] {
                let (y1, p1) = (y0 + dy, (p0 + dp).clamp(-1.4, 1.4));
                let r = orbit_rotation(y0, p0, y1, p1);
                let got = r * eye_dir(y0, p0);
                let want = eye_dir(y1, p1);
                assert!(
                    got.distance(want) < 1e-5,
                    "yaw {y0}+{dy}, pitch {p0}+{dp}: rotated to {got:?}, eye is at {want:?}"
                );
            }
        }
    }

    /// The property that matters in the viewport: the pivot holds still. Rotating the rig about it
    /// must move eye and target rigidly, so their distances to the pivot — and the angle they
    /// subtend at it — are all preserved.
    #[test]
    fn orbiting_a_pivot_keeps_it_fixed() {
        let eye_of = |yaw: f32, pitch: f32, dist: f32, target: Vec3| {
            target
                + Vec3::new(
                    pitch.cos() * yaw.cos(),
                    pitch.cos() * yaw.sin(),
                    pitch.sin(),
                ) * dist
        };
        let pivot = Vec3::new(14.0, -3.0, 8.0);
        let (target0, dist) = (Vec3::new(60.0, 60.0, 10.0), 180.0);
        let (y0, p0) = (0.9f32, 0.6f32);
        let (y1, p1) = (y0 - 0.35, (p0 + 0.22).clamp(-1.4, 1.4));

        let target1 = pivot + orbit_rotation(y0, p0, y1, p1) * (target0 - pivot);
        let (eye0, eye1) = (eye_of(y0, p0, dist, target0), eye_of(y1, p1, dist, target1));

        assert!(
            ((eye1 - pivot).length() - (eye0 - pivot).length()).abs() < 1e-3,
            "the eye must stay the same distance from the pivot"
        );
        assert!(
            ((target1 - pivot).length() - (target0 - pivot).length()).abs() < 1e-3,
            "so must the target"
        );
        // Same rigid motion for both ⇒ the pivot projects to the same pixel, which is the whole point.
        let ang = |e: Vec3, t: Vec3| {
            (e - pivot)
                .normalize()
                .dot((t - pivot).normalize())
                .clamp(-1.0, 1.0)
                .acos()
        };
        assert!(
            (ang(eye1, target1) - ang(eye0, target0)).abs() < 1e-3,
            "eye and target must swing together, not shear apart"
        );
    }
}
