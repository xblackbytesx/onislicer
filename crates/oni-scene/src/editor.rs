// SPDX-License-Identifier: AGPL-3.0-or-later
//! The scene, the commands that change it, and the history that undoes them.

use crate::check::PrintGrid;
use crate::job::PrintJob;
use crate::object::{Counters, DrainHoleLocal, MeshAsset, Object, ObjectId, Placement, Stamp};
use crate::work::Ticket;
use oni_geo::support::{SupportConfig, SupportEdits};
use oni_geo::{Infill, Mesh};
use std::sync::Arc;

/// How many undo steps are kept. Steps share their meshes and built geometry, so a step costs
/// little more than the list of objects.
pub const HISTORY_CAP: usize = 100;

/// Everything on the plate. A value: cloning it is a snapshot, and the heavy parts are shared.
#[derive(Clone, Default)]
pub struct Scene {
    pub(crate) objects: Vec<Object>,
    /// Stamp of the last change to authored state. Two scenes with the same stamp are the same
    /// document, which is how unsaved changes are detected.
    pub(crate) stamp: Stamp,
}

impl Scene {
    /// The objects in list order.
    pub fn objects(&self) -> &[Object] {
        &self.objects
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
    /// Swap the mesh for another (a repair). Hollowing and supports are rebuilt for the new mesh.
    ReplaceMesh(ObjectId, Arc<MeshAsset>),
    /// Hollow to this wall thickness in millimetres, or `None` to make solid again.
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
    /// Remove supports, manual edits included, and seat the object back on the plate.
    ClearSupports(ObjectId),
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CommandError {
    #[error("no object {0:?} in the scene")]
    NoSuchObject(ObjectId),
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
}

/// An editing session over one scene: applies commands, keeps the undo history, tracks the
/// selection and unsaved changes, and hands out the background work the scene needs.
pub struct Editor {
    pub(crate) scene: Scene,
    selection: Option<ObjectId>,
    pub(crate) counters: Counters,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The state a transaction started from, while one is open.
    open: Option<Snapshot>,
    saved: Stamp,
    pub(crate) in_flight: Vec<Ticket>,
    /// The printer's pixel grid and the layer height, when a printer and resin are chosen.
    pub(crate) grid: Option<PrintGrid>,
    /// Checks are handed out as soon as an object's geometry is final, without being asked.
    pub(crate) auto_check: bool,
    /// A check was asked for explicitly and is still owed.
    pub(crate) check_requested: bool,
    pub(crate) job: PrintJob,
    /// The job as last saved.
    pub(crate) saved_job: PrintJob,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            scene: Scene::default(),
            selection: None,
            counters: Counters::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            open: None,
            saved: Stamp::default(),
            in_flight: Vec::new(),
            grid: None,
            auto_check: true,
            check_requested: false,
            job: PrintJob::default(),
            saved_job: PrintJob::default(),
        }
    }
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
    /// selects nothing.
    pub fn select(&mut self, id: Option<ObjectId>) {
        self.selection = id.filter(|id| self.scene.get(*id).is_some());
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
        self.saved = self.scene.stamp;
        self.saved_job = self.job.clone();
    }

    /// Whether the scene or the print job differs from what was last saved. Undoing back to the
    /// saved state clears it again.
    pub fn has_unsaved_changes(&self) -> bool {
        self.scene.stamp != self.saved || self.job != self.saved_job
    }

    /// Replace the whole scene (a project was opened, or a new one started): history is cleared
    /// and the result counts as saved.
    pub fn reset(&mut self) {
        self.scene = Scene::default();
        self.scene.stamp = self.counters.tick();
        self.selection = None;
        self.undo.clear();
        self.redo.clear();
        self.open = None;
        self.in_flight.clear();
        self.saved = self.scene.stamp;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            scene: self.scene.clone(),
            selection: self.selection,
        }
    }

    fn restore(&mut self, s: Snapshot) {
        self.scene = s.scene;
        self.selection = s.selection.filter(|id| self.scene.get(*id).is_some());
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
                scene
                    .objects
                    .push(Object::new(id, name, asset, placement.clamped(), stamp));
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
                replace(&mut object(scene, id)?.protected_side, side)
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
                changed
            }
            SetInfill(id, infill) => replace(&mut object(scene, id)?.infill, infill),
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
        };
        if changed {
            scene.stamp = counters.tick();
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
