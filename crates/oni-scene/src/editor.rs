// SPDX-License-Identifier: AGPL-3.0-or-later
//! The scene, the commands that change it, and the history that undoes them.

use crate::check::PrintGrid;
use crate::job::PrintJob;
use crate::object::{
    Counters, DrainHoleLocal, MeshAsset, MirrorAxis, Object, ObjectId, Placement, PlateId, Stamp,
};
use crate::work::{CheckedPair, Ticket};
use oni_geo::support::{SupportConfig, SupportEdits};
use oni_geo::BlockedArea;
use oni_geo::{Infill, Mesh};
use std::collections::BTreeMap;
use std::sync::Arc;

/// How many undo steps are kept. Steps share their meshes and built geometry, so a step costs
/// little more than the list of objects.
pub const HISTORY_CAP: usize = 100;

/// Everything on the build plates. A value: cloning it is a snapshot, and the heavy parts are
/// shared.
#[derive(Clone)]
pub struct Scene {
    pub(crate) objects: Vec<Object>,
    /// The build plates in order. Never empty: a scene always has a plate to put things on.
    pub(crate) plates: Vec<PlateId>,
    /// Stamp of the last change to authored state. Two scenes with the same stamp are the same
    /// document, which is how unsaved changes are detected.
    pub(crate) stamp: Stamp,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            objects: Vec::new(),
            plates: vec![PlateId::default()],
            stamp: Stamp::default(),
        }
    }
}

impl Scene {
    /// The objects in list order, on every plate.
    pub fn objects(&self) -> &[Object] {
        &self.objects
    }

    /// The build plates in order. Never empty.
    pub fn plates(&self) -> &[PlateId] {
        &self.plates
    }

    /// The plate's number as the user sees it ("Plate 2"), counting from 1.
    pub fn plate_number(&self, plate: PlateId) -> Option<usize> {
        self.plates.iter().position(|p| *p == plate).map(|i| i + 1)
    }

    /// The objects on one plate, in list order.
    pub fn on_plate(&self, plate: PlateId) -> impl Iterator<Item = &Object> {
        self.objects.iter().filter(move |o| o.plate == plate)
    }

    pub fn get(&self, id: ObjectId) -> Option<&Object> {
        self.objects.iter().find(|o| o.id == id)
    }

    pub fn index_of(&self, id: ObjectId) -> Option<usize> {
        self.objects.iter().position(|o| o.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// A name for a copy of `name`: "Oni" becomes "Oni 2", and "Oni 2" the next one free.
    fn free_name(&self, name: &str) -> String {
        let base = name
            .rsplit_once(' ')
            .filter(|(b, n)| {
                !b.is_empty() && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())
            })
            .map_or(name, |(b, _)| b);
        (2..)
            .map(|n| format!("{base} {n}"))
            .find(|n| self.objects.iter().all(|o| o.name != *n))
            .expect("a free number")
    }

    pub(crate) fn get_mut(&mut self, id: ObjectId) -> Option<&mut Object> {
        self.objects.iter_mut().find(|o| o.id == id)
    }
}

/// One edit to the scene. Every change the user can make is one of these, which is what makes the
/// document testable without a window and gives undo a single place to hook.
#[derive(Clone)]
pub enum Command {
    /// Put a mesh on the plate. The new object's id is returned by [`Editor::apply`].
    Add {
        name: String,
        asset: Arc<MeshAsset>,
        placement: Placement,
    },
    Remove(ObjectId),
    Rename(ObjectId, String),
    SetLocked(ObjectId, bool),
    SetScaleLocked(ObjectId, bool),
    /// Mark the cosmetic side auto-orient should keep away from the supports (a direction in
    /// the mesh's own frame), or `None` to protect nothing. Changes nothing about the print.
    SetProtectedSide(ObjectId, Option<oni_geo::ProtectedSide>),
    /// Move, rotate or scale. Refused on a locked object.
    SetPlacement(ObjectId, Placement),
    /// Turn an object into its mirror image, where it stands. Drain holes, the marked side,
    /// supports set by hand and the hollow go along. Refused on a locked object.
    Mirror(ObjectId, MirrorAxis),
    /// Put a copy of an object on the same plate, with everything set on it. The copy is not
    /// locked. Its id is returned by [`Editor::apply`]; [`Editor::duplicate`] finds it a place.
    Duplicate(ObjectId, Placement),
    /// Swap the mesh for another (a repair). Hollowing and supports are rebuilt for the new mesh.
    ReplaceMesh(ObjectId, Arc<MeshAsset>),
    /// Hollow to this wall thickness in millimeters, or `None` to make solid again.
    SetHollow(ObjectId, Option<f32>),
    SetInfill(ObjectId, Option<Infill>),
    AddDrainHole(ObjectId, DrainHoleLocal),
    /// Remove the drain hole at this index in [`Object::drain_holes`].
    RemoveDrainHole(ObjectId, usize),
    /// Change the support settings. Takes effect at the next generation; existing supports stay.
    SetSupportConfig(ObjectId, SupportConfig),
    /// Generate supports with the object's current settings (again, if it already has some).
    GenerateSupports(ObjectId),
    /// Replace the manual support edits and regenerate. Turns supports on if they were off.
    SetSupportEdits(ObjectId, SupportEdits),
    /// Keep automatic supports off these areas, instead of the ones set before. Supports that are
    /// there are generated again.
    SetBlockedAreas(ObjectId, Vec<BlockedArea>),
    /// Remove supports, manual edits included, and seat the object back on the plate. Blocked
    /// areas stay: they are about the model.
    ClearSupports(ObjectId),
    /// Add an empty build plate after the others. [`Editor::add_plate`] also makes it the
    /// current plate and returns it.
    AddPlate,
    /// Remove a plate and everything on it. The last plate cannot be removed.
    RemovePlate(PlateId),
    /// Move an object to another plate. It keeps its place on the plate, and its hollowing and
    /// supports with it.
    MoveToPlate(ObjectId, PlateId),
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CommandError {
    #[error("no object {0:?} in the scene")]
    NoSuchObject(ObjectId),
    #[error("no plate {0:?} in the scene")]
    NoSuchPlate(PlateId),
    #[error("object {0:?} is locked")]
    Locked(ObjectId),
    #[error("invalid value: {0}")]
    Invalid(&'static str),
}

/// A point the history can return to.
#[derive(Clone)]
struct Snapshot {
    scene: Scene,
    selection: Option<ObjectId>,
    plate: PlateId,
}

/// An editing session over one scene: applies commands, keeps the undo history, tracks the
/// selection and unsaved changes, and hands out the background work the scene needs.
pub struct Editor {
    pub(crate) scene: Scene,
    selection: Option<ObjectId>,
    /// The plate being worked on: where new objects go, and whose job [`job`](Self::job) is.
    pub(crate) plate: PlateId,
    pub(crate) counters: Counters,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The state a transaction started from, while one is open.
    open: Option<Snapshot>,
    saved: Stamp,
    pub(crate) in_flight: Vec<Ticket>,
    /// The pairs of objects looked at for collisions, for as long as both stand as they did.
    pub(crate) pairs: Vec<CheckedPair>,
    /// Per plate: the printer's pixel grid and that plate's layer height, when a printer and
    /// resin are chosen. Kept for plates an undo removed, so a redo finds them again.
    pub(crate) grids: BTreeMap<PlateId, PrintGrid>,
    /// Checks are handed out as soon as an object's geometry is final, without being asked.
    pub(crate) auto_check: bool,
    /// A check was asked for explicitly and is still owed.
    pub(crate) check_requested: bool,
    /// No checks are handed out for now (see [`Editor::hold_checks`]).
    pub(crate) checks_held: bool,
    /// The print job of every plate. The printer and the output format are the same on all of
    /// them; resin and layer height are each plate's own. Like `grids`, entries outlive their
    /// plates.
    pub(crate) jobs: BTreeMap<PlateId, PrintJob>,
    /// The jobs as last saved, in plate order.
    pub(crate) saved_jobs: Vec<PrintJob>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            scene: Scene::default(),
            selection: None,
            plate: PlateId::default(),
            counters: Counters::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            open: None,
            saved: Stamp::default(),
            in_flight: Vec::new(),
            pairs: Vec::new(),
            grids: BTreeMap::new(),
            auto_check: true,
            check_requested: false,
            checks_held: false,
            jobs: BTreeMap::from([(PlateId::default(), PrintJob::default())]),
            saved_jobs: vec![PrintJob::default()],
        }
    }
}

/// A state of the scene, as written by a save (see [`Editor::save_point`]).
#[derive(Clone, Debug, PartialEq)]
pub struct SavePoint {
    stamp: Stamp,
    jobs: Vec<PrintJob>,
}

impl Editor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    pub fn selection(&self) -> Option<ObjectId> {
        self.selection
    }

    /// Select an object, or nothing. Selecting is not an edit: it is never an undo step on its
    /// own, though undo does put the selection back where it was. An id that is not in the scene
    /// selects nothing. An object on another plate makes that plate the current one.
    pub fn select(&mut self, id: Option<ObjectId>) {
        let found = id.and_then(|id| self.scene.get(id));
        if let Some(o) = found {
            self.plate = o.plate;
        }
        self.selection = found.map(Object::id);
    }

    /// The plate being worked on.
    pub fn plate(&self) -> PlateId {
        self.plate
    }

    /// Work on another plate. Like selecting, not an edit. The selection is dropped unless it is
    /// on that plate. Returns false for a plate that is not in the scene.
    pub fn set_plate(&mut self, plate: PlateId) -> bool {
        if !self.scene.plates.contains(&plate) {
            return false;
        }
        self.plate = plate;
        self.keep_selection_on_plate();
        true
    }

    /// The objects on the current plate.
    pub fn plate_objects(&self) -> impl Iterator<Item = &Object> {
        self.scene.on_plate(self.plate)
    }

    /// Nothing on the current plate.
    pub fn plate_is_empty(&self) -> bool {
        self.plate_objects().next().is_none()
    }

    /// Add an empty plate after the others and work on it. It starts with the current plate's
    /// resin and layer height. One undo step. Fails at [`MAX_PLATES`](crate::MAX_PLATES), the
    /// most a project can store.
    pub fn add_plate(&mut self) -> Result<PlateId, CommandError> {
        self.apply(Command::AddPlate)?;
        let new = *self.scene.plates.last().expect("a scene has plates");
        self.set_plate(new);
        Ok(new)
    }

    /// Convenience for [`Command::Add`] from a bare mesh.
    pub fn add_mesh(
        &mut self,
        name: impl Into<String>,
        mesh: impl Into<Arc<Mesh>>,
        placement: Placement,
    ) -> Result<ObjectId, CommandError> {
        let id = self.apply(Command::Add {
            name: name.into(),
            asset: Arc::new(MeshAsset::new(mesh)),
            placement,
        })?;
        Ok(id.expect("Add returns the new object's id"))
    }

    /// Apply one command. On success returns the id of the object it created, if any. A command
    /// that fails changes nothing; one that changes nothing leaves no undo step.
    ///
    /// Outside a transaction each command is its own undo step. Inside one (see
    /// [`begin`](Self::begin)) the whole transaction is.
    pub fn apply(&mut self, cmd: Command) -> Result<Option<ObjectId>, CommandError> {
        let before = self.open.is_none().then(|| self.snapshot());
        let stamp = self.scene.stamp;
        let created = self.execute(cmd)?;
        self.after_plates_changed();
        if let Some(before) = before {
            self.settle();
            if self.scene.stamp != stamp {
                self.push_undo(before);
            }
        }
        Ok(created)
    }

    /// Start a transaction: everything applied until [`commit`](Self::commit) becomes one undo
    /// step. For a drag, where the placement changes every frame and the user thinks of it as one
    /// move. Starting one while another is open continues the open one.
    pub fn begin(&mut self) {
        if self.open.is_none() {
            self.open = Some(self.snapshot());
        }
    }

    /// End the transaction, recording one undo step if anything changed.
    pub fn commit(&mut self) {
        let Some(before) = self.open.take() else {
            return;
        };
        self.settle();
        if self.scene.stamp != before.scene.stamp {
            self.push_undo(before);
        }
    }

    /// Abandon the transaction and put the scene back as it was when it began.
    pub fn cancel(&mut self) {
        if let Some(before) = self.open.take() {
            self.restore(before);
        }
    }

    pub fn in_transaction(&self) -> bool {
        self.open.is_some()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Step back. An open transaction is committed first, so its changes are what gets undone.
    pub fn undo(&mut self) -> bool {
        self.commit();
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(prev);
        true
    }

    pub fn redo(&mut self) -> bool {
        self.commit();
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.restore(next);
        true
    }

    /// Record that the scene as it stands is what is on disk.
    pub fn mark_saved(&mut self) {
        self.mark_saved_at(self.save_point());
    }

    /// The scene as it stands, for [`mark_saved_at`](Self::mark_saved_at) once a save of it made
    /// in the background is on disk.
    pub fn save_point(&self) -> SavePoint {
        SavePoint {
            stamp: self.scene.stamp,
            jobs: self.plate_jobs(),
        }
    }

    /// Record that the scene as it stood at `point` is what is on disk. Anything changed since
    /// stays unsaved; stamps never repeat, so an edit that was undone back to it reads as saved.
    pub fn mark_saved_at(&mut self, point: SavePoint) {
        self.saved = point.stamp;
        self.saved_jobs = point.jobs;
    }

    /// Whether the scene or a plate's print job differs from what was last saved. Undoing back
    /// to the saved state clears it again.
    pub fn has_unsaved_changes(&self) -> bool {
        self.scene.stamp != self.saved || self.plate_jobs() != self.saved_jobs
    }

    /// Every plate's job, in plate order.
    pub fn plate_jobs(&self) -> Vec<PrintJob> {
        self.scene
            .plates
            .iter()
            .map(|p| self.jobs.get(p).cloned().unwrap_or_default())
            .collect()
    }

    /// Replace the whole scene (a project was opened, or a new one started): history is cleared
    /// and the result counts as saved.
    /// The job and print grid of the current plate are kept, as the one plate's.
    pub fn reset(&mut self) {
        let job = self.job().clone();
        let grid = self.grids.get(&self.plate).copied();
        self.scene = Scene::default();
        self.scene.stamp = self.counters.tick();
        self.plate = self.scene.plates[0];
        self.jobs = BTreeMap::from([(self.plate, job)]);
        self.grids = grid.map(|g| (self.plate, g)).into_iter().collect();
        self.selection = None;
        self.undo.clear();
        self.redo.clear();
        self.open = None;
        self.in_flight.clear();
        self.mark_saved();
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            scene: self.scene.clone(),
            selection: self.selection,
            plate: self.plate,
        }
    }

    fn restore(&mut self, s: Snapshot) {
        self.scene = s.scene;
        self.plate = s.plate;
        self.selection = s.selection;
        self.after_plates_changed();
    }

    /// Bring the editor's own state in line after plates came or went: the current plate still
    /// exists, every plate has a job (a new one copies the current plate's), and the selection
    /// is on the current plate.
    pub(crate) fn after_plates_changed(&mut self) {
        if !self.scene.plates.contains(&self.plate) {
            self.plate = self.scene.plates[0];
        }
        let job = self.job().clone();
        let grid = self.grids.get(&self.plate).copied();
        for p in &self.scene.plates {
            self.jobs.entry(*p).or_insert_with(|| job.clone());
            if let Some(g) = grid {
                self.grids.entry(*p).or_insert(g);
            }
        }
        self.keep_selection_on_plate();
    }

    fn keep_selection_on_plate(&mut self) {
        let plate = self.plate;
        self.selection = self
            .selection
            .filter(|id| self.scene.get(*id).is_some_and(|o| o.plate == plate));
    }

    fn push_undo(&mut self, before: Snapshot) {
        self.undo.push(before);
        if self.undo.len() > HISTORY_CAP {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// After a change has come to rest: bring built supports along with their objects.
    fn settle(&mut self) {
        for o in &mut self.scene.objects {
            o.follow_placement(&mut self.counters);
        }
    }

    /// Validate, then mutate. Nothing is touched before every check has passed.
    fn execute(&mut self, cmd: Command) -> Result<Option<ObjectId>, CommandError> {
        use Command::*;
        let counters = &mut self.counters;
        let scene = &mut self.scene;
        let current_plate = self.plate;
        let mut next_plate = None;
        let mut created = None;
        // `Some(true)` = authored state changed; `Some(false)` = nothing to do.
        let changed = match cmd {
            Add {
                name,
                asset,
                placement,
            } => {
                if !placement.is_finite() {
                    return Err(CommandError::Invalid("placement is not finite"));
                }
                let id = counters.next_object();
                let stamp = counters.tick();
                let mut o = Object::new(id, name, asset, placement.clamped(), stamp);
                o.plate = current_plate;
                scene.objects.push(o);
                created = Some(id);
                true
            }
            Remove(id) => {
                let i = scene.index_of(id).ok_or(CommandError::NoSuchObject(id))?;
                scene.objects.remove(i);
                true
            }
            Rename(id, name) => {
                let o = object(scene, id)?;
                let name = name.trim().to_string();
                if name.is_empty() {
                    return Err(CommandError::Invalid("an object needs a name"));
                }
                replace(&mut o.name, name)
            }
            SetLocked(id, v) => replace(&mut object(scene, id)?.locked, v),
            SetScaleLocked(id, v) => replace(&mut object(scene, id)?.scale_locked, v),
            SetProtectedSide(id, side) => {
                let side = match side {
                    Some(s) => Some(s.sanitized().ok_or(CommandError::Invalid(
                        "the protected side needs a direction",
                    ))?),
                    None => None,
                };
                let o = object(scene, id)?;
                let changed = replace(&mut o.protected_side, side);
                if changed && o.support_cfg.skip_marked_side {
                    refresh_supports(o, counters);
                }
                changed
            }
            SetPlacement(id, placement) => {
                let o = object(scene, id)?;
                if o.locked {
                    return Err(CommandError::Locked(id));
                }
                if !placement.is_finite() {
                    return Err(CommandError::Invalid("placement is not finite"));
                }
                let changed = replace(&mut o.placement, placement.clamped());
                if changed {
                    o.refresh_transform();
                }
                changed
            }
            Mirror(id, axis) => {
                let o = object(scene, id)?;
                if o.locked {
                    return Err(CommandError::Locked(id));
                }
                o.mirror(axis, counters);
                true
            }
            Duplicate(id, placement) => {
                if !placement.is_finite() {
                    return Err(CommandError::Invalid("placement is not finite"));
                }
                let o = scene.get(id).ok_or(CommandError::NoSuchObject(id))?;
                let name = scene.free_name(&o.name);
                let copy = o.duplicate(name, placement.clamped(), counters);
                created = Some(copy.id);
                scene.objects.push(copy);
                true
            }
            ReplaceMesh(id, asset) => {
                let o = object(scene, id)?;
                o.asset = asset;
                o.mesh_stamp = counters.tick();
                o.refresh_transform();
                // The hollow shell goes stale by its key. Supports are for the old surface.
                o.session = None;
                if o.supports_on {
                    o.support = None;
                    o.support_wanted = Some(counters.tick());
                }
                true
            }
            SetHollow(id, wall) => {
                let o = object(scene, id)?;
                if let Some(w) = wall {
                    if !w.is_finite() || w <= 0.0 {
                        return Err(CommandError::Invalid("wall thickness must be positive"));
                    }
                }
                let changed = replace(&mut o.hollow_wall_mm, wall);
                if wall.is_none() {
                    o.shell = None;
                }
                if changed {
                    refresh_supports(o, counters);
                }
                changed
            }
            SetInfill(id, infill) => {
                let o = object(scene, id)?;
                let changed = replace(&mut o.infill, infill);
                if changed && o.hollow_wall_mm.is_some() {
                    refresh_supports(o, counters);
                }
                changed
            }
            AddDrainHole(id, hole) => {
                let o = object(scene, id)?;
                let ok = hole.point.is_finite()
                    && hole.dir.is_finite()
                    && hole.radius_mm.is_finite()
                    && hole.radius_mm > 0.0;
                if !ok {
                    return Err(CommandError::Invalid("drain hole is not well formed"));
                }
                o.drain_holes.push(hole);
                o.drains_stamp = counters.tick();
                true
            }
            RemoveDrainHole(id, index) => {
                let o = object(scene, id)?;
                if index >= o.drain_holes.len() {
                    return Err(CommandError::Invalid("no drain hole at that index"));
                }
                o.drain_holes.remove(index);
                o.drains_stamp = counters.tick();
                true
            }
            SetSupportConfig(id, cfg) => {
                replace(&mut object(scene, id)?.support_cfg, cfg.clamped())
            }
            GenerateSupports(id) => {
                want_supports(object(scene, id)?, counters);
                true
            }
            SetSupportEdits(id, edits) => {
                let o = object(scene, id)?;
                if o.supports_on && o.support_edits == edits {
                    false
                } else {
                    o.support_edits = edits;
                    want_supports(o, counters);
                    true
                }
            }
            SetBlockedAreas(id, areas) => {
                let count = areas.len();
                let areas = BlockedArea::sanitized(areas);
                if areas.len() < count {
                    return Err(CommandError::Invalid("a blocked area is not well formed"));
                }
                let o = object(scene, id)?;
                let changed = replace(&mut o.blocked_areas, areas);
                if changed {
                    refresh_supports(o, counters);
                }
                changed
            }
            ClearSupports(id) => {
                let o = object(scene, id)?;
                let had = o.supports_on || o.support_edits != SupportEdits::default();
                o.supports_on = false;
                o.support = None;
                o.support_wanted = None;
                o.session = None;
                o.support_edits = SupportEdits::default();
                if o.lift_mm != 0.0 {
                    o.lift_mm = 0.0;
                    o.refresh_transform();
                }
                had
            }
            AddPlate => {
                if scene.plates.len() >= crate::MAX_PLATES {
                    return Err(CommandError::Invalid("a project holds at most 64 plates"));
                }
                scene.plates.push(counters.next_plate());
                true
            }
            RemovePlate(plate) => {
                let i = scene
                    .plates
                    .iter()
                    .position(|p| *p == plate)
                    .ok_or(CommandError::NoSuchPlate(plate))?;
                if scene.plates.len() == 1 {
                    return Err(CommandError::Invalid("the last plate cannot be removed"));
                }
                scene.plates.remove(i);
                scene.objects.retain(|o| o.plate != plate);
                // Work on the plate that took its place, or the one before it.
                if current_plate == plate {
                    next_plate = Some(scene.plates[i.min(scene.plates.len() - 1)]);
                }
                true
            }
            MoveToPlate(id, plate) => {
                if !scene.plates.contains(&plate) {
                    return Err(CommandError::NoSuchPlate(plate));
                }
                replace(&mut object(scene, id)?.plate, plate)
            }
        };
        if let Some(p) = next_plate {
            self.plate = p;
        }
        if changed {
            self.scene.stamp = self.counters.tick();
        }
        Ok(created)
    }
}

fn object(scene: &mut Scene, id: ObjectId) -> Result<&mut Object, CommandError> {
    scene.get_mut(id).ok_or(CommandError::NoSuchObject(id))
}

/// Store `value`, reporting whether it differed.
fn replace<T: PartialEq>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        false
    } else {
        *slot = value;
        true
    }
}

/// Something supports depend on changed: ask for them again. The old ones stay until then.
fn refresh_supports(o: &mut Object, counters: &mut Counters) {
    if o.supports_on {
        o.support_wanted = Some(counters.tick());
    }
}

/// Turn supports on and ask for a generation with the object's current settings.
fn want_supports(o: &mut Object, counters: &mut Counters) {
    // Lift first, so supports are generated with the model already floating. Supports built at
    // a different lift would stand at the wrong height until the new ones land: drop them now.
    let lift = o.support_cfg.lift_mm.max(0.0);
    if (o.lift_mm - lift).abs() > 1e-6 {
        o.lift_mm = lift;
        o.support = None;
        o.refresh_transform();
    }
    o.supports_on = true;
    o.support_wanted = Some(counters.tick());
}
