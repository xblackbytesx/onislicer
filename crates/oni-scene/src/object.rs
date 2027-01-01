// SPDX-License-Identifier: AGPL-3.0-or-later
//! One object on the plate: what the user set, and the geometry built from it.

use crate::check::{IslandReport, PrintGrid, VoidReport};
use glam::{Mat4, Vec3};
use oni_geo::support::{ManualSupport, SupportConfig, SupportEdits, SupportStructure};
use oni_geo::{
    BlockedArea, DefectEdges, DrainHole, Infill, Mesh, MeshHealth, PositionedModel, ProtectedSide,
    Triangle,
};
use oni_support::SupportSession;
use std::sync::Arc;

/// How far past the inside of the wall a drain channel is cut, so it breaks through into the
/// cavity instead of stopping flush with it.
pub const DRAIN_PENETRATION_MM: f32 = 5.0;
/// The wall a drain channel is sized against on an object that is not hollowed.
pub const DEFAULT_WALL_MM: f32 = 1.9;
/// Scale limits, percent of the imported size.
pub const SCALE_MIN_PCT: f32 = 1.0;
pub const SCALE_MAX_PCT: f32 = 2000.0;

/// Identity of an object for as long as it exists, across list edits, undo and redo. Never reused
/// within an editing session, so a background result can always be matched to the object it was
/// computed for (or to nothing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId(pub u64);

/// Identity of a build plate, like [`ObjectId`]: stable across undo and never reused within an
/// editing session. Plates are shown by their position in [`Scene::plates`](crate::Scene::plates)
/// ("Plate 2"), never by this number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct PlateId(pub u64);

/// A point in the session's edit history. Every change takes a fresh, larger stamp, and undo never
/// hands one out twice, so "is this result for the state I have now" is a plain comparison even
/// after the user has gone back and edited again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Stamp(pub(crate) u64);

/// The session's source of stamps and object ids. Lives outside the undoable scene on purpose:
/// restoring an old scene must not rewind it.
#[derive(Debug, Default)]
pub(crate) struct Counters {
    stamp: u64,
    object: u64,
    plate: u64,
}

impl Counters {
    pub(crate) fn tick(&mut self) -> Stamp {
        self.stamp += 1;
        Stamp(self.stamp)
    }

    pub(crate) fn next_object(&mut self) -> ObjectId {
        self.object += 1;
        ObjectId(self.object)
    }

    /// Plate 0 is the one every scene starts with; added plates count up from 1.
    pub(crate) fn next_plate(&mut self) -> PlateId {
        self.plate += 1;
        PlateId(self.plate)
    }
}

/// Where an object sits: rotation, scale in its own frame (applied before the rotation), and its
/// offset on the plate. The object is always seated on the plate first; `pos_mm[2]` lifts it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub rot_deg: [f32; 3],
    pub scale_pct: [f32; 3],
    pub pos_mm: [f32; 3],
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            rot_deg: [0.0; 3],
            scale_pct: [100.0; 3],
            pos_mm: [0.0; 3],
        }
    }
}

impl Placement {
    /// Scale as a factor per axis.
    pub fn scale(&self) -> Vec3 {
        Vec3::from(self.scale_pct) / 100.0
    }

    /// True when the axes differ enough to matter (a distorted model, not float noise).
    pub fn non_uniform_scale(&self) -> bool {
        let s = self.scale_pct;
        (s[0] - s[1]).abs() > 1e-3 || (s[0] - s[2]).abs() > 1e-3
    }

    /// Largest over smallest scale factor: how much thicker a hollow wall comes out along the most
    /// stretched axis than along the least. `1.0` for a uniform scale.
    pub fn wall_spread(&self) -> f32 {
        let s = self.scale();
        s.max_element() / s.min_element().max(1e-3)
    }

    pub(crate) fn is_finite(&self) -> bool {
        self.rot_deg
            .iter()
            .chain(&self.scale_pct)
            .chain(&self.pos_mm)
            .all(|v| v.is_finite())
    }

    /// The same placement with the scale forced into the allowed range.
    pub(crate) fn clamped(mut self) -> Self {
        for s in &mut self.scale_pct {
            *s = s.clamp(SCALE_MIN_PCT, SCALE_MAX_PCT);
        }
        self
    }

    /// Whether supports built at `built` still fit the model here once moved along with it.
    ///
    /// A slide across the plate or a spin about the vertical axis keeps every overhang and every
    /// pillar exactly as it was. A tilt or a scale changes what overhangs, and a change in height
    /// leaves the pillars short of the plate or sunk into it; those need a fresh generation.
    pub fn keeps_supports_from(&self, built: &Placement) -> bool {
        built.rot_deg[0] == self.rot_deg[0]
            && built.rot_deg[1] == self.rot_deg[1]
            && built.pos_mm[2] == self.pos_mm[2]
            && built
                .scale_pct
                .iter()
                .zip(&self.scale_pct)
                .all(|(a, b)| (a - b).abs() <= 1e-4)
    }
}

/// An imported mesh together with what was measured from it once: its health, where its defects
/// are, and its size. Shared and immutable; a repair makes a new one.
#[derive(Debug, Clone)]
pub struct MeshAsset {
    pub mesh: Arc<Mesh>,
    pub health: MeshHealth,
    /// Hole rims and non-manifold edges, in the mesh's own frame.
    pub defects: DefectEdges,
    /// Bounding-box size of the mesh as imported (the basis of the Size fields).
    pub size_mm: Vec3,
    /// Center of the mesh's bounding box, in its own frame: the pivot it rotates and scales about.
    pub center: Vec3,
}

impl MeshAsset {
    pub fn new(mesh: impl Into<Arc<Mesh>>) -> Self {
        let mesh = mesh.into();
        let (health, defects) = oni_geo::analyze_with_defects(&mesh);
        let bb = mesh.aabb();
        Self {
            size_mm: bb.map(|bb| bb.size()).unwrap_or(Vec3::ZERO),
            center: bb.map(|bb| bb.center()).unwrap_or(Vec3::ZERO),
            mesh,
            health,
            defects,
        }
    }
}

/// The direction a mirror image is taken in, on the plate as the user sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorAxis {
    /// Left and right change places.
    X,
    /// Front and back change places.
    Y,
    /// Top and bottom change places.
    Z,
}

impl MeshAsset {
    /// The mirror image along `axis` of the mesh's own frame. Its health is the original's: no
    /// edge opens or closes.
    fn mirrored(&self, axis: usize) -> Self {
        let mesh = self.mesh.mirrored(axis);
        let flip = |edges: &[[Vec3; 2]]| -> Vec<[Vec3; 2]> {
            edges.iter().map(|e| e.map(|p| negated(p, axis))).collect()
        };
        Self {
            defects: DefectEdges {
                boundary: flip(&self.defects.boundary),
                non_manifold: flip(&self.defects.non_manifold),
            },
            health: self.health.clone(),
            size_mm: self.size_mm,
            center: negated(self.center, axis),
            mesh: Arc::new(mesh),
        }
    }
}

fn negated(mut v: Vec3, axis: usize) -> Vec3 {
    v[axis] = -v[axis];
    v
}

/// How deep a drain channel is cut.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DrainDepth {
    /// Through the hollow wall, whatever it currently is. Re-derived whenever the wall or the
    /// scale changes, so the channel never ends up stopping inside a wall that grew.
    ThroughWall,
    /// A fixed length in millimeters (a vent drilled to reach a specific pocket).
    Fixed(f32),
}

/// A drain hole in the object's **own** frame, so it follows every move, rotation and scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrainHoleLocal {
    /// Where the channel meets the outer surface.
    pub point: Vec3,
    /// Unit direction into the model.
    pub dir: Vec3,
    pub radius_mm: f32,
    pub depth: DrainDepth,
}

/// How long a hole from world `from` along the unit `dir` is when it goes through the wall there and
/// not through the one across: `most`, or less where the hollow (or the model) is narrower than that.
///
/// A hole ends round, so it reaches its radius farther than its length.
pub(crate) fn through_one_wall(
    mesh: &Mesh,
    shell: Option<&Mesh>,
    inverse: &Mat4,
    (from, dir): (Vec3, Vec3),
    radius_mm: f32,
    most: f32,
) -> f32 {
    // Clear of the surface the hole starts on.
    const SKIN: f32 = 0.05;
    let along = inverse.transform_vector3(dir);
    let next = |m: &Mesh, after: f32| {
        let at = after + SKIN;
        let hit = m.ray_nearest(inverse.transform_point3(from + dir * at), along);
        hit.map(|(t, _)| at + t)
    };
    // A hollow made here has a surface of its own. One that came with the model is part of its mesh,
    // and there a single surface ahead is the far side of something solid.
    let hollow = [shell, Some(mesh)].into_iter().flatten().find_map(|m| {
        let near = next(m, 0.0)?;
        Some((near, next(m, near)?))
    });
    let length = match hollow {
        Some((near, far)) => {
            let to_far_wall = far - radius_mm;
            // With hardly any room, a little of the far wall may go, or the hole opens less wide.
            let least = (near + 0.3)
                .min(far + 0.4 * near - radius_mm)
                .max(near - 0.5 * radius_mm);
            to_far_wall.max(least)
        }
        None => match next(mesh, 0.0) {
            Some(far) => (0.6 * far - radius_mm).max(0.3 * far),
            None => most,
        },
    };
    length.min(most)
}

/// What a hollow shell was built from. The shell is carved in the mesh's own frame, so it
/// survives moves and rotations; a different mesh, scale or wall makes it stale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HollowKey {
    pub(crate) mesh: Stamp,
    pub(crate) scale_pct: [f32; 3],
    pub(crate) wall_mm: f32,
}

/// The result of hollowing, kept with the key it was built for.
#[derive(Debug, Clone)]
pub(crate) struct ShellBuild {
    pub(crate) key: HollowKey,
    /// `None` when the model has no interior deeper than the wall.
    pub(crate) shell: Option<Arc<Mesh>>,
    pub(crate) under_resolved: bool,
}

/// Where an object's hollowing stands.
#[derive(Debug, Clone, PartialEq)]
pub enum HollowState {
    /// Not hollowed.
    Solid,
    /// Hollowing was asked for and the shell for the current mesh, scale and wall is not here yet.
    Pending,
    /// Too thin to hollow at this wall: it prints solid.
    TooThin,
    /// Hollow. `under_resolved` means the inner surface is coarser than ideal for this size.
    Hollow { under_resolved: bool },
}

/// Generated supports, with what they were generated from.
#[derive(Debug, Clone)]
pub struct SupportBuild {
    /// World space, at the placement below.
    pub structure: Arc<SupportStructure>,
    /// The settings this structure was actually built with. The object's live settings may have
    /// been edited since without regenerating.
    pub cfg: SupportConfig,
    /// The layer height it was made for. `None` when that is not known: without a printer and resin,
    /// or from a project saved before this was kept.
    pub layer_um: Option<u32>,
    pub(crate) placement: Placement,
    pub(crate) transform: Mat4,
    /// Identifies this generation, so checks made on it can tell when it has been replaced.
    pub(crate) stamp: Stamp,
}

/// Everything that decides what an object prints as and where: a check made for one key says
/// nothing about an object whose key has moved on. Built from the object on demand, so there is no
/// list of "things that invalidate a check" to keep in step with the code.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintKey {
    mesh: Stamp,
    placement: Placement,
    lift_mm: f32,
    /// The wall, when hollowing is on (it also sizes through-wall drains), and whether its shell
    /// is in place yet.
    hollow: Option<(HollowKey, bool)>,
    infill: Option<Infill>,
    drains: Stamp,
    supports: Option<(Stamp, Placement)>,
}

/// The expensive half of support generation (voxel grid and detected points), kept so an edit to
/// one support re-routes in milliseconds. Valid only for the exact inputs it was built from.
#[derive(Clone)]
pub(crate) struct SessionCache {
    pub(crate) session: Arc<SupportSession>,
    pub(crate) mesh: Stamp,
    pub(crate) placement: Placement,
    pub(crate) lift_mm: f32,
    pub(crate) seen: SupportInputs,
}

/// What support detection depends on beyond the mesh, its placement and the support settings.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct SupportInputs {
    /// The plate's layer height, when it has a print grid: loose pieces are looked for at it.
    pub(crate) layer_um: Option<u32>,
    /// The cavity, whose roof is supported and whose floor supports stand on.
    pub(crate) hollow: Option<HollowKey>,
    pub(crate) infill: Option<Infill>,
}

/// One object on the plate.
///
/// Fields fall in two groups. **Authored** state is what the user set: the mesh, placement,
/// hollow wall, drain holes, support settings and edits, and whether supports are wanted. It is
/// what a project stores and what undo walks through. **Built** state is geometry computed from
/// it, the hollow shell and the support structure, each kept with the inputs it was built from.
/// Built state is never edited directly: change the authored state and the editor reports the
/// work needed to bring the built state back in line.
///
/// Fields are private so that every change goes through a command and the cached transform and
/// the staleness rules cannot be bypassed.
#[derive(Clone)]
pub struct Object {
    pub(crate) id: ObjectId,
    /// The build plate it is printed on. Placement is relative to that plate.
    pub(crate) plate: PlateId,
    pub(crate) name: String,
    pub(crate) locked: bool,
    pub(crate) scale_locked: bool,
    /// The cosmetic side auto-orient keeps away from the supports, in the mesh's own frame.
    pub(crate) protected_side: Option<ProtectedSide>,
    pub(crate) asset: Arc<MeshAsset>,
    /// Changes whenever the mesh is replaced.
    pub(crate) mesh_stamp: Stamp,
    pub(crate) placement: Placement,
    /// World transform for `placement` plus the support lift. Cached: seating the model on the
    /// plate walks every vertex.
    pub(crate) transform: Mat4,

    pub(crate) hollow_wall_mm: Option<f32>,
    pub(crate) shell: Option<ShellBuild>,
    pub(crate) infill: Option<Infill>,
    pub(crate) drain_holes: Vec<DrainHoleLocal>,
    /// Changes whenever a drain hole is added or removed.
    pub(crate) drains_stamp: Stamp,

    pub(crate) support_cfg: SupportConfig,
    pub(crate) support_edits: SupportEdits,
    /// Where automatic supports may not touch the model.
    pub(crate) blocked_areas: Vec<BlockedArea>,
    /// The user asked for supports on this object (Generate, or a manual support edit).
    pub(crate) supports_on: bool,
    /// Extra height the object floats at while supported, so pillars and a raft fit underneath.
    pub(crate) lift_mm: f32,
    /// A generation is owed for the inputs as they stood at this stamp.
    pub(crate) support_wanted: Option<Stamp>,
    pub(crate) support: Option<SupportBuild>,
    pub(crate) session: Option<SessionCache>,

    /// Resin traps and suction cups found on this object, with the key they were found for.
    pub(crate) voids: Option<(PrintKey, Arc<VoidReport>)>,
    /// Islands found at print resolution, with the key and grid they were found for.
    pub(crate) scan: Option<(PrintKey, PrintGrid, Arc<IslandReport>)>,
    /// How far the placement frame is raised to sit on the plate, and what it was worked out
    /// for. Finding it walks every vertex, and a drag changes the placement every frame without
    /// ever changing the answer: moving or turning about Z cannot change the lowest point.
    seat: Option<Seat>,
}

/// A cached [`oni_geo::seat_drop`], valid for exactly this mesh, scale and rotation.
#[derive(Clone)]
struct Seat {
    /// Held, not just compared by address: the allocation cannot be reused for another mesh
    /// while this entry exists.
    mesh: Arc<Mesh>,
    scale: Vec3,
    rot_deg: [f32; 3],
    drop: f32,
}

impl Object {
    pub(crate) fn new(
        id: ObjectId,
        name: String,
        asset: Arc<MeshAsset>,
        placement: Placement,
        mesh_stamp: Stamp,
    ) -> Self {
        let mut o = Self {
            id,
            plate: PlateId::default(),
            name,
            locked: false,
            scale_locked: true,
            protected_side: None,
            asset,
            mesh_stamp,
            placement,
            transform: Mat4::IDENTITY,
            hollow_wall_mm: None,
            shell: None,
            infill: None,
            drain_holes: Vec::new(),
            drains_stamp: Stamp::default(),
            support_cfg: SupportConfig::default(),
            support_edits: SupportEdits::default(),
            blocked_areas: Vec::new(),
            supports_on: false,
            lift_mm: 0.0,
            support_wanted: None,
            support: None,
            session: None,
            voids: None,
            scan: None,
            seat: None,
        };
        o.refresh_transform();
        o
    }

    pub fn id(&self) -> ObjectId {
        self.id
    }
    pub fn plate(&self) -> PlateId {
        self.plate
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    /// The side auto-orient turns away from the supports, in the mesh's own frame.
    pub fn protected_side(&self) -> Option<ProtectedSide> {
        self.protected_side
    }
    /// Locked against moving, rotating and scaling.
    pub fn locked(&self) -> bool {
        self.locked
    }
    /// Whether the three scale axes are edited together.
    pub fn scale_locked(&self) -> bool {
        self.scale_locked
    }
    pub fn asset(&self) -> &Arc<MeshAsset> {
        &self.asset
    }
    pub fn mesh(&self) -> &Arc<Mesh> {
        &self.asset.mesh
    }
    pub fn placement(&self) -> Placement {
        self.placement
    }
    /// The object's size in millimeters along its own axes at the current scale.
    pub fn size_mm(&self) -> Vec3 {
        self.asset.size_mm * self.placement.scale()
    }
    /// World position of the object's pivot: the center it rotates and scales about.
    pub fn pivot(&self) -> Vec3 {
        self.transform.transform_point3(self.asset.center)
    }

    /// The object's frame to the world, support lift included.
    pub fn transform(&self) -> Mat4 {
        self.transform
    }
    pub fn hollow_wall_mm(&self) -> Option<f32> {
        self.hollow_wall_mm
    }
    pub fn infill(&self) -> Option<Infill> {
        self.infill
    }
    pub fn drain_holes(&self) -> &[DrainHoleLocal] {
        &self.drain_holes
    }
    pub fn support_cfg(&self) -> &SupportConfig {
        &self.support_cfg
    }
    pub fn support_edits(&self) -> &SupportEdits {
        &self.support_edits
    }
    /// Where automatic supports may not touch the model, in the mesh's own frame.
    pub fn blocked_areas(&self) -> &[BlockedArea] {
        &self.blocked_areas
    }
    /// Whether supports are wanted on this object (they may still be generating).
    pub fn supports_on(&self) -> bool {
        self.supports_on
    }
    pub fn lift_mm(&self) -> f32 {
        self.lift_mm
    }
    /// The generated supports, if a generation has landed.
    pub fn supports(&self) -> Option<&SupportBuild> {
        self.support.as_ref()
    }
    /// The built supports and the transform that draws them where the object is **now**.
    ///
    /// Outside a drag that transform is the identity (the structure is stored in world space at
    /// the object's placement). During an open transaction the structure still sits where the
    /// drag began; the transform carries it along so a viewport can show supports moving with
    /// their model without anything being rebuilt.
    pub fn supports_drawn(&self) -> Option<(&Arc<SupportStructure>, Mat4)> {
        let b = self.support.as_ref()?;
        let delta = if b.placement == self.placement {
            Mat4::IDENTITY
        } else {
            self.transform * b.transform.inverse()
        };
        Some((&b.structure, delta))
    }

    /// True while a support generation is owed and has not landed.
    pub fn supports_pending(&self) -> bool {
        self.support_wanted.is_some()
    }

    /// What a hollow shell for the object as it stands must have been built from; `None` when the
    /// object is not hollowed.
    pub fn hollow_key(&self) -> Option<HollowKey> {
        self.hollow_wall_mm.map(|wall_mm| HollowKey {
            mesh: self.mesh_stamp,
            scale_pct: self.placement.scale_pct,
            wall_mm,
        })
    }

    /// The key for what this object prints as right now.
    pub fn print_key(&self) -> PrintKey {
        PrintKey {
            mesh: self.mesh_stamp,
            placement: self.placement,
            lift_mm: self.lift_mm,
            hollow: self
                .hollow_key()
                .map(|k| (k, self.current_shell().is_some())),
            infill: self.infill,
            drains: self.drains_stamp,
            supports: self.support.as_ref().map(|b| (b.stamp, b.placement)),
        }
    }

    /// True when the hollow shell and the supports this object asks for are both in place, so
    /// what it prints as is final and worth checking.
    pub fn is_built(&self) -> bool {
        self.support_wanted.is_none()
            && self.is_hollowed()
            && self
                .support
                .as_ref()
                .is_none_or(|b| b.placement == self.placement)
    }

    /// True when hollowing has nothing left to do: solid, or carved as asked (or found too thin).
    pub(crate) fn is_hollowed(&self) -> bool {
        self.hollow_key() == self.shell.as_ref().map(|b| b.key)
    }

    /// Resin traps and suction cups, if they have been checked for the object as it stands.
    /// `None` means not checked yet (or changed since), which is not the same as "none found".
    pub fn voids(&self) -> Option<&VoidReport> {
        let key = self.print_key();
        self.voids
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, r)| r.as_ref())
    }

    /// Islands measured at the resolution of `grid`, if that scan has been made for the object as
    /// it stands.
    pub fn island_scan(&self, grid: &PrintGrid) -> Option<&IslandReport> {
        let key = self.print_key();
        self.scan
            .as_ref()
            .filter(|(k, g, _)| *k == key && g == grid)
            .map(|(_, _, r)| r.as_ref())
    }

    /// The build matching the current mesh, scale and wall, if there is one.
    fn current_shell(&self) -> Option<&ShellBuild> {
        let key = self.hollow_key()?;
        self.shell.as_ref().filter(|b| b.key == key)
    }

    pub fn hollow_state(&self) -> HollowState {
        if self.hollow_wall_mm.is_none() {
            return HollowState::Solid;
        }
        match self.current_shell() {
            None => HollowState::Pending,
            Some(b) if b.shell.is_none() => HollowState::TooThin,
            Some(b) => HollowState::Hollow {
                under_resolved: b.under_resolved,
            },
        }
    }

    /// The hollow inner shell, in the mesh's own frame. A shell built for an earlier scale or wall
    /// is never returned: its wall would be the wrong thickness.
    pub fn hollow_shell(&self) -> Option<&Arc<Mesh>> {
        self.current_shell()?.shell.as_ref()
    }

    /// The wall thickness to carve at in the mesh's own frame so that, after scaling, the wall is
    /// **at least** the requested figure everywhere: the least-scaled axis gets it exactly and the
    /// others come out thicker. Thicker is the safe side; a wall thinner than asked is what fails.
    pub(crate) fn local_wall_mm(&self, wall_mm: f32) -> f32 {
        (wall_mm / self.placement.scale().min_element().max(1e-3)).max(0.05)
    }

    /// Length of a drain channel cut through the wall: the thickest the wall can be along any
    /// axis, plus the overshoot into the cavity.
    pub fn through_wall_depth_mm(&self) -> f32 {
        self.hollow_wall_mm.unwrap_or(DEFAULT_WALL_MM) * self.placement.wall_spread()
            + DRAIN_PENETRATION_MM
    }

    /// The drain holes as world-space capsules. One that follows the wall stops in the hollow right
    /// behind it: see [`through_one_wall`].
    pub fn world_drain_holes(&self) -> Vec<DrainHole> {
        let t = self.transform;
        let inverse = t.inverse();
        self.drain_holes
            .iter()
            .map(|h| {
                let surf = t.transform_point3(h.point);
                let dir = t.transform_vector3(h.dir).normalize_or_zero();
                let length = match h.depth {
                    DrainDepth::ThroughWall => through_one_wall(
                        self.mesh(),
                        self.hollow_shell().map(|s| &**s),
                        &inverse,
                        (surf, dir),
                        h.radius_mm,
                        self.through_wall_depth_mm(),
                    ),
                    DrainDepth::Fixed(mm) => mm,
                };
                DrainHole {
                    a: surf - dir * 0.5, // start just outside the surface so the rim opens
                    b: surf + dir * length,
                    radius_mm: h.radius_mm,
                }
            })
            .collect()
    }

    /// The manual support edits (stored in the object's frame) in world space.
    pub fn world_support_edits(&self) -> SupportEdits {
        let t = self.transform;
        let e = &self.support_edits;
        SupportEdits {
            added: e
                .added
                .iter()
                .map(|m| ManualSupport {
                    pos: t.transform_point3(m.pos),
                    ..*m
                })
                .collect(),
            removed: e.removed.iter().map(|p| t.transform_point3(*p)).collect(),
            overrides: e
                .overrides
                .iter()
                .map(|(p, s)| (t.transform_point3(*p), *s))
                .collect(),
            depth_overrides: e
                .depth_overrides
                .iter()
                .map(|(p, d)| (t.transform_point3(*p), *d))
                .collect(),
            manual_only: e.manual_only,
        }
    }

    /// The marked side in world space, when the user supports that one by hand.
    pub(crate) fn side_by_hand(&self) -> Option<ProtectedSide> {
        let side = self
            .protected_side
            .filter(|_| self.support_cfg.skip_marked_side)?;
        // A direction faces look in goes through a transform by its inverse transpose.
        let dir = self
            .transform
            .inverse()
            .transpose()
            .transform_vector3(side.dir);
        ProtectedSide { dir, ..side }.sanitized()
    }

    /// The mesh at its placement, nothing attached. Shares the mesh.
    pub fn positioned(&self) -> PositionedModel {
        PositionedModel {
            transform: self.transform,
            ..PositionedModel::new(self.asset.mesh.clone())
        }
    }

    /// Everything that prints: the mesh with its hollow shell, infill, drain holes and supports.
    ///
    /// Inside an open transaction (a drag in progress) the supports may still sit at the placement
    /// the drag started from; they are brought along when the transaction commits.
    pub fn positioned_for_slice(&self) -> PositionedModel {
        let mut pm = self.positioned();
        pm.hollow_shell = self.hollow_shell().cloned();
        pm.infill = self.infill;
        pm.drain_holes = self.world_drain_holes();
        pm.supports = self.support.as_ref().map(|b| b.structure.clone());
        pm
    }

    /// A world box the mesh certainly fits in, at no cost: around its own box, turned with it.
    pub(crate) fn loose_box(&self) -> (Vec3, Vec3) {
        let m = glam::Mat3::from_mat4(self.transform);
        let half = self.asset.size_mm * 0.5;
        let reach = m.x_axis.abs() * half.x + m.y_axis.abs() * half.y + m.z_axis.abs() * half.z;
        let c = self.transform.transform_point3(self.asset.center);
        (c - reach, c + reach)
    }

    pub(crate) fn refresh_transform(&mut self) {
        let p = self.placement;
        let frame =
            oni_geo::placement_frame(self.asset.center, p.scale(), p.rot_deg.map(f32::to_radians));
        let fresh = self.seat.as_ref().is_some_and(|s| {
            Arc::ptr_eq(&s.mesh, &self.asset.mesh) && s.scale == p.scale() && s.rot_deg == p.rot_deg
        });
        if !fresh {
            self.seat = Some(Seat {
                mesh: self.asset.mesh.clone(),
                scale: p.scale(),
                rot_deg: p.rot_deg,
                drop: oni_geo::seat_drop(&self.asset.mesh, &frame),
            });
        }
        let drop = self.seat.as_ref().map_or(0.0, |s| s.drop);
        self.transform = oni_geo::seated(
            frame,
            drop,
            Vec3::new(p.pos_mm[0], p.pos_mm[1], p.pos_mm[2] + self.lift_mm),
        );
    }

    /// Turn the object into its mirror image, where it stands. Everything set on it goes along:
    /// drain holes, the marked side, supports by hand, and the hollow shell.
    ///
    /// The mesh itself is mirrored, not the transform: nothing downstream has to know about a
    /// negative scale, and a project opens in any version. Mirroring the plate along `axis` equals
    /// mirroring the mesh along its own `axis` and turning the other two rotations the other way
    /// (`M·Rx·Ry·Rz = (M·Rx·M)(M·Ry·M)(M·Rz·M)·M`, and `M` commutes with the scale).
    pub(crate) fn mirror(&mut self, axis: MirrorAxis, counters: &mut Counters) {
        let axis_index = axis as usize;
        let flip = |p: &mut Vec3| *p = negated(*p, axis_index);
        let hollow_key = self.hollow_key();
        let before = self.transform;
        let settled = self
            .support
            .as_ref()
            .is_some_and(|b| b.placement == self.placement);

        self.asset = Arc::new(self.asset.mirrored(axis_index));
        self.mesh_stamp = counters.tick();
        for (i, r) in self.placement.rot_deg.iter_mut().enumerate() {
            if i != axis_index && *r != 0.0 {
                *r = -*r;
            }
        }
        self.refresh_transform();
        for h in &mut self.drain_holes {
            flip(&mut h.point);
            flip(&mut h.dir);
        }
        self.drains_stamp = counters.tick();
        if let Some(side) = &mut self.protected_side {
            flip(&mut side.dir);
        }
        for a in &mut self.blocked_areas {
            flip(&mut a.pos);
            flip(&mut a.out);
        }
        let edits = &mut self.support_edits;
        edits.added.iter_mut().for_each(|m| flip(&mut m.pos));
        edits.removed.iter_mut().for_each(flip);
        edits.overrides.iter_mut().for_each(|(p, _)| flip(p));
        edits.depth_overrides.iter_mut().for_each(|(p, _)| flip(p));

        // The shell for the mirror image is the mirror image of the shell.
        self.shell = self
            .shell
            .take()
            .filter(|b| Some(b.key) == hollow_key)
            .and_then(|b| {
                Some(ShellBuild {
                    key: self.hollow_key()?,
                    shell: b.shell.map(|m| Arc::new(m.mirrored(axis_index))),
                    ..b
                })
            });

        self.session = None;
        if self.support_wanted.is_some() {
            self.support_wanted = Some(counters.tick());
        }
        // Sideways, the same overhangs are there and the supports are mirrored as they are.
        // Upside down, every overhang is another one.
        match self.support.take() {
            Some(mut build) if settled && axis != MirrorAxis::Z => {
                let mut across = Vec3::ONE;
                across[axis_index] = -1.0;
                let m = self.transform * Mat4::from_scale(across) * before.inverse();
                let structure = Arc::make_mut(&mut build.structure);
                transform_supports(structure, m);
                for t in structure.solids.iter_mut().flat_map(|s| &mut s.triangles) {
                    let [a, b, c] = t.vertices;
                    *t = Triangle::new(a, c, b);
                }
                build.placement = self.placement;
                build.transform = self.transform;
                build.stamp = counters.tick();
                self.support = Some(build);
            }
            Some(_) => self.support_wanted = Some(counters.tick()),
            None => {}
        }
    }

    /// A copy under another id and name, standing at `placement`. What was built for the original
    /// is shared, not built again.
    pub(crate) fn duplicate(
        &self,
        name: String,
        placement: Placement,
        counters: &mut Counters,
    ) -> Self {
        let mut o = self.clone();
        o.id = counters.next_object();
        o.name = name;
        o.locked = false;
        o.placement = placement;
        o.refresh_transform();
        // Work under way is for the original: ask for the copy's own.
        if o.support_wanted.is_some() {
            o.support_wanted = Some(counters.tick());
        }
        o
    }

    /// Bring built supports in line with the placement after it changed: carry them along if
    /// they still fit, otherwise drop them and ask for a fresh generation.
    pub(crate) fn follow_placement(&mut self, counters: &mut Counters) {
        let Some(build) = self.support.as_mut() else {
            return;
        };
        if build.placement == self.placement {
            return;
        }
        if self.placement.keeps_supports_from(&build.placement) {
            let delta = self.transform * build.transform.inverse();
            // Copy-on-write: an undo snapshot sharing the old structure keeps it.
            transform_supports(Arc::make_mut(&mut build.structure), delta);
            build.placement = self.placement;
            build.transform = self.transform;
        } else {
            self.support = None;
            self.support_wanted = Some(counters.tick());
        }
    }
}

/// Move a support structure's world-space geometry rigidly by `m`.
fn transform_supports(sup: &mut SupportStructure, m: Mat4) {
    for g in &mut sup.solids {
        *g = g.transformed(&m);
    }
    for p in sup.points.iter_mut().chain(&mut sup.unsupported) {
        p.pos = m.transform_point3(p.pos);
        p.normal = m.transform_vector3(p.normal);
    }
    for t in &mut sup.tips {
        t.contact = m.transform_point3(t.contact);
        t.base = m.transform_point3(t.base);
        t.normal = m.transform_vector3(t.normal);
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
