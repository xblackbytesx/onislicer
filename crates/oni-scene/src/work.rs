// SPDX-License-Identifier: AGPL-3.0-or-later
//! The background work a scene needs, as plain values.
//!
//! The editor never starts a thread. It says what has to be computed ([`Editor::take_work`]),
//! each piece carrying everything it needs; the host runs [`Work::run`] wherever it likes (a
//! thread, a worker, inline in a test) and hands the result back ([`Editor::deliver`]). A result
//! computed for inputs that have since changed is recognised and dropped, and the work is handed
//! out again for the current inputs.

use crate::check::{self, IslandReport, PrintGrid, VoidReport};
use crate::drains::{self, Drill, Suggestion};
use crate::editor::{Command, CommandError, Editor};
use crate::object::{
    DrainHoleLocal, HollowKey, MeshAsset, Object, ObjectId, Placement, PrintKey, SessionCache,
    ShellBuild, Stamp, SupportBuild, SupportInputs,
};
use crate::PlateId;
use glam::Mat4;
use oni_geo::support::{SupportConfig, SupportEdits, SupportStructure};
use oni_geo::{BlockedAreas, Mesh, PositionedModel};
use oni_geo::{OrientQuality, OrientResult, RepairReport};
use oni_slice::{Body, Collision};
use oni_support::SupportSession;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// What a piece of work was handed out for; identifies a result when it comes back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Ticket {
    Hollow(ObjectId, HollowKey),
    Supports(ObjectId, Stamp),
    Voids(ObjectId, PrintKey),
    Islands(ObjectId, PrintKey, PrintGrid),
    Collision(PairKey),
}

/// Two objects, in list order, each as it stood.
pub(crate) type PairKey = [(ObjectId, PrintKey); 2];

/// What looking at a pair of objects for a collision found.
pub(crate) struct CheckedPair {
    key: PairKey,
    found: Option<Collision>,
}

/// One self-contained computation. `Send`, so it can be moved to any thread.
pub enum Work {
    Hollow(HollowWork),
    Supports(Box<SupportWork>),
    /// Look for resin traps and suction cups.
    Voids(CheckWork),
    /// Slice the object at print resolution and look for islands.
    Islands(CheckWork, PrintGrid),
    /// See whether two objects run into each other.
    Collision(Box<PairWork>),
    /// Repair the mesh. Asked for with [`Editor::repair_work`].
    Repair(RequestedWork),
    /// Find the rotation needing the least support. Asked for with [`Editor::orient_work`].
    Orient(RequestedWork, OrientQuality),
    /// Find where to drill so that its hollows drain. Asked for with [`Editor::drain_work`].
    Drain(Box<DrainWork>),
}

/// Work the user asked for on one object, with the state it was asked in: its result is an edit,
/// and it only applies if the object has not been changed in the meantime.
pub struct RequestedWork {
    id: ObjectId,
    mesh_stamp: Stamp,
    mesh: Arc<Mesh>,
    placement: Placement,
    overhang_angle_deg: f32,
    protected_side: Option<oni_geo::ProtectedSide>,
}

/// One object exactly as it will be sliced, and the key that says what state that was.
pub struct CheckWork {
    id: ObjectId,
    key: PrintKey,
    model: PositionedModel,
}

/// An object to find drain holes for, and the key that says what state it was in.
pub struct DrainWork {
    id: ObjectId,
    key: PrintKey,
    drill: Drill,
}

/// Two objects to hold against each other. The bodies are shared by all pairs an object is in.
pub struct PairWork {
    key: PairKey,
    bodies: [Arc<Body>; 2],
}

pub struct HollowWork {
    id: ObjectId,
    key: HollowKey,
    mesh: Arc<Mesh>,
    /// Wall to carve at in the mesh's own frame.
    local_wall_mm: f32,
}

pub struct SupportWork {
    id: ObjectId,
    stamp: Stamp,
    mesh: Stamp,
    /// What prints, without supports: hollow, with its infill and drain holes (tips keep off the
    /// hole mouths).
    model: PositionedModel,
    /// Manual edits, in world space.
    edits: SupportEdits,
    cfg: SupportConfig,
    /// The side the user supports by hand, in world space.
    by_hand: Option<oni_geo::ProtectedSide>,
    /// The areas supports keep off.
    blocked: BlockedAreas,
    placement: Placement,
    lift_mm: f32,
    seen: SupportInputs,
    /// A detection session that is still valid for these inputs, when the object has one.
    session: Option<Arc<SupportSession>>,
}

impl Work {
    /// The object this is for.
    pub fn object(&self) -> ObjectId {
        match self {
            Work::Hollow(w) => w.id,
            Work::Supports(w) => w.id,
            Work::Voids(w) | Work::Islands(w, _) => w.id,
            Work::Collision(w) => w.key[0].0,
            Work::Repair(w) | Work::Orient(w, _) => w.id,
            Work::Drain(w) => w.id,
        }
    }

    /// The other object, for a check of two.
    pub fn other_object(&self) -> Option<ObjectId> {
        match self {
            Work::Collision(w) => Some(w.key[1].0),
            _ => None,
        }
    }

    /// True for a check, as opposed to work that builds printable geometry. A host with one
    /// worker should run builds first: checks only start once an object's builds have landed.
    pub fn is_check(&self) -> bool {
        matches!(
            self,
            Work::Voids(_) | Work::Islands(..) | Work::Collision(_)
        )
    }

    /// True when this takes milliseconds (supports re-routed on a warm detection session), so a
    /// host may run it inline instead of on a thread: that is what keeps a click in the support
    /// editor feeling instant.
    pub fn is_quick(&self) -> bool {
        matches!(self, Work::Supports(w)
            if w.session.as_ref().is_some_and(|s| *s.blocked() == w.blocked))
    }

    /// Do the computation. Pure: reads only what the work carries. Never panics: a panic inside
    /// comes back as a failed result, so the scene is told and does not wait for it forever.
    pub fn run(self) -> WorkResult {
        self.run_unless(&AtomicBool::new(false))
            .expect("nothing sets the flag")
    }

    /// Like [`run`](Self::run), but gives up (returning `None`) once `cancelled` is set. Worth
    /// using for checks: a print-resolution scan of a tall model takes a while, and the moment the
    /// user edits the object its result is already stale. Other work runs to the end regardless.
    pub fn run_unless(self, cancelled: &AtomicBool) -> Option<WorkResult> {
        let failed = self.failure();
        or_failure(failed, || self.compute(cancelled))
    }

    /// What to deliver if this work cannot be finished, given the reason.
    pub(crate) fn failure(&self) -> Box<dyn FnOnce(String) -> WorkResult> {
        match self {
            Work::Hollow(w) => {
                let (id, key) = (w.id, w.key);
                Box::new(move |error| WorkResult::Hollow {
                    id,
                    key,
                    outcome: Err(error),
                })
            }
            Work::Supports(w) => {
                let (id, stamp, mesh, cfg) = (w.id, w.stamp, w.mesh, w.cfg);
                let (placement, lift_mm, transform) = (w.placement, w.lift_mm, w.model.transform);
                let seen = w.seen;
                Box::new(move |error| {
                    WorkResult::Supports(Box::new(SupportResult {
                        id,
                        stamp,
                        mesh,
                        cfg,
                        placement,
                        lift_mm,
                        seen,
                        transform,
                        built: Err(error),
                    }))
                })
            }
            Work::Voids(w) => {
                let (id, key) = (w.id, w.key);
                Box::new(move |error| WorkResult::Voids {
                    id,
                    key,
                    report: Err(error),
                })
            }
            Work::Islands(w, grid) => {
                let (id, key, grid) = (w.id, w.key, *grid);
                Box::new(move |error| WorkResult::Islands {
                    id,
                    key,
                    grid,
                    report: Err(error),
                })
            }
            Work::Collision(w) => {
                let key = w.key;
                Box::new(move |error| WorkResult::Collision {
                    key,
                    found: Err(error),
                })
            }
            Work::Repair(w) => {
                let id = w.id;
                Box::new(move |error| WorkResult::RequestFailed {
                    id,
                    what: "Repair",
                    error,
                })
            }
            Work::Orient(w, _) => {
                let id = w.id;
                Box::new(move |error| WorkResult::RequestFailed {
                    id,
                    what: "Auto-orient",
                    error,
                })
            }
            Work::Drain(w) => {
                let id = w.id;
                Box::new(move |error| WorkResult::RequestFailed {
                    id,
                    what: "Suggesting drain holes",
                    error,
                })
            }
        }
    }

    /// The computation itself. `None` only when cancelled.
    fn compute(self, cancelled: &AtomicBool) -> Option<WorkResult> {
        Some(match self {
            Work::Repair(w) => {
                let (mesh, report) = oni_geo::repair(&w.mesh);
                WorkResult::Repaired {
                    id: w.id,
                    mesh_stamp: w.mesh_stamp,
                    // Analysed here, on the worker, so the editor never pays for it.
                    asset: Arc::new(MeshAsset::new(mesh)),
                    report,
                }
            }
            Work::Orient(w, quality) => {
                // Orient the mesh as scaled: scale comes before rotation, so under a non-uniform
                // scale the faces that overhang are not the raw mesh's.
                let scaled;
                let mesh = if w.placement.non_uniform_scale() {
                    scaled = w.mesh.transformed(&Mat4::from_scale(w.placement.scale()));
                    &scaled
                } else {
                    w.mesh.as_ref()
                };
                WorkResult::Oriented {
                    id: w.id,
                    mesh_stamp: w.mesh_stamp,
                    placement: w.placement,
                    result: oni_geo::best_orientation(
                        mesh,
                        w.overhang_angle_deg,
                        w.placement.rot_deg,
                        quality,
                        // A normal goes through a scale by its inverse, so on the scaled mesh
                        // the side's direction is the stored one divided by the scale.
                        w.protected_side.map(|s| oni_geo::ProtectedSide {
                            dir: s.dir / w.placement.scale(),
                            ..s
                        }),
                    ),
                }
            }
            Work::Drain(w) => WorkResult::Drains {
                id: w.id,
                key: w.key,
                radius_mm: w.drill.radius_mm,
                found: drains::suggest(&w.drill, cancelled)?,
            },
            Work::Voids(w) => WorkResult::Voids {
                id: w.id,
                key: w.key,
                report: Ok(Arc::new(check::find_voids(&w.model, cancelled)?)),
            },
            Work::Islands(w, grid) => WorkResult::Islands {
                id: w.id,
                key: w.key,
                grid,
                report: check::scan_islands(&w.model, &grid, cancelled)?.map(Arc::new),
            },
            Work::Collision(w) => WorkResult::Collision {
                key: w.key,
                found: Ok(check::find_collision(
                    &w.bodies[0],
                    &w.bodies[1],
                    cancelled,
                )?),
            },
            Work::Hollow(w) => {
                let out = oni_hollow::hollow(&w.mesh, w.local_wall_mm);
                // Drain holes look for it with rays, on the UI thread.
                if let Some(s) = &out.shell {
                    s.build_ray_index();
                }
                WorkResult::Hollow {
                    id: w.id,
                    key: w.key,
                    outcome: Ok((out.shell.map(Arc::new), out.under_resolved)),
                }
            }
            Work::Supports(w) => {
                let w = *w;
                let session = match w.session {
                    Some(s) => Ok(s),
                    None => SupportSession::for_print(&w.model, &w.cfg, w.seen.layer_um)
                        .map(Arc::new)
                        .map_err(|e| e.to_string()),
                };
                let built = session.map(|s| {
                    // The slices do not depend on what is blocked, only the contacts do.
                    let s = if *s.blocked() == w.blocked {
                        s
                    } else {
                        Arc::new(s.blocking(&w.model, w.blocked))
                    };
                    let structure = s.build_beside(&w.edits, &w.model.drain_holes, w.by_hand);
                    (s, structure)
                });
                WorkResult::Supports(Box::new(SupportResult {
                    id: w.id,
                    stamp: w.stamp,
                    mesh: w.mesh,
                    cfg: w.cfg,
                    placement: w.placement,
                    lift_mm: w.lift_mm,
                    seen: w.seen,
                    transform: w.model.transform,
                    built,
                }))
            }
        })
    }
}

/// Run `job`; if it panics, the reason goes through `failed` instead.
fn or_failure(
    failed: impl FnOnce(String) -> WorkResult,
    job: impl FnOnce() -> Option<WorkResult>,
) -> Option<WorkResult> {
    // The job owns everything it touches, so a panic leaves nothing half-changed behind.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)) {
        Ok(result) => result,
        Err(panic) => {
            let why = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "it stopped unexpectedly".into());
            Some(failed(format!("internal error: {why}")))
        }
    }
}

/// What [`Work::run`] produced. Opaque: it only goes back into [`Editor::deliver`].
pub enum WorkResult {
    Hollow {
        id: ObjectId,
        key: HollowKey,
        /// The shell (`None`: too thin for one) and whether it is coarser than ideal.
        outcome: Result<(Option<Arc<Mesh>>, bool), String>,
    },
    Supports(Box<SupportResult>),
    Voids {
        id: ObjectId,
        key: PrintKey,
        report: Result<Arc<VoidReport>, String>,
    },
    Islands {
        id: ObjectId,
        key: PrintKey,
        grid: PrintGrid,
        report: Result<Arc<IslandReport>, String>,
    },
    Collision {
        key: [(ObjectId, PrintKey); 2],
        found: Result<Option<Collision>, String>,
    },
    Repaired {
        id: ObjectId,
        mesh_stamp: Stamp,
        asset: Arc<MeshAsset>,
        report: RepairReport,
    },
    Oriented {
        id: ObjectId,
        mesh_stamp: Stamp,
        placement: Placement,
        result: Option<OrientResult>,
    },
    Drains {
        id: ObjectId,
        key: PrintKey,
        radius_mm: f32,
        found: Suggestion,
    },
    /// Requested work (`what`) that could not be finished.
    RequestFailed {
        id: ObjectId,
        what: &'static str,
        error: String,
    },
}

pub struct SupportResult {
    id: ObjectId,
    stamp: Stamp,
    mesh: Stamp,
    cfg: SupportConfig,
    placement: Placement,
    lift_mm: f32,
    seen: SupportInputs,
    transform: Mat4,
    built: Result<(Arc<SupportSession>, SupportStructure), String>,
}

/// How auto-orient fared with a protected side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProtectedOutcome {
    /// Supported area on the protected side (mm²), before and after.
    pub before_mm2: f32,
    pub after_mm2: f32,
    /// The least supported area overall that an orientation reaches with nothing protected.
    pub unprotected_best_mm2: f32,
}

/// What became of a delivered result, for the host's status line.
#[derive(Debug, Clone, PartialEq)]
pub enum Delivery {
    /// The object changed (or went away) while this was computing. Nothing was applied; if the
    /// work is still needed it will be handed out again.
    Stale,
    Hollowed {
        id: ObjectId,
        wall_mm: f32,
        under_resolved: bool,
    },
    /// The model has no interior deeper than the wall; it stays solid.
    TooThinToHollow {
        id: ObjectId,
        wall_mm: f32,
    },
    /// Hollowing failed; the model stays solid, as when it is too thin.
    HollowFailed {
        id: ObjectId,
        error: String,
    },
    Supported {
        id: ObjectId,
        supports: usize,
        braces: usize,
        /// Points the generator could not reach. They need a manual support.
        unplaced: usize,
    },
    /// Generation failed. Supports were turned off again if the object had none, so it does not
    /// stay floating on its lift with nothing underneath.
    SupportsFailed {
        id: ObjectId,
        error: String,
    },
    /// Traps and cups were looked for; the counts found.
    VoidsChecked {
        id: ObjectId,
        traps: usize,
        cups: usize,
    },
    /// Islands were measured at print resolution.
    IslandsScanned {
        id: ObjectId,
        islands: usize,
        specks: u32,
    },
    /// Two objects were held against each other.
    CollisionChecked {
        a: ObjectId,
        b: ObjectId,
        found: Option<Collision>,
    },
    CheckFailed {
        id: ObjectId,
        error: String,
    },
    /// The mesh was replaced by its repaired version (one undo step). `report` says what was
    /// fixed and what the mesh's health is now.
    Repaired {
        id: ObjectId,
        report: RepairReport,
    },
    /// The object was rotated to the orientation needing the least support (one undo step).
    Oriented {
        id: ObjectId,
        overhang_before_mm2: f32,
        overhang_after_mm2: f32,
        /// With a protected side: the supported area on it before and after, and the least
        /// supported area reachable with nothing protected (what the protection cost against).
        protected: Option<ProtectedOutcome>,
    },
    /// No orientation could be found (a degenerate mesh), or the object is locked.
    NotOriented {
        id: ObjectId,
    },
    /// Drain holes were looked for, and drilled as one undo step.
    Drained {
        id: ObjectId,
        /// Holes added.
        added: usize,
        /// Hollows in the model, open or not.
        hollows: usize,
        /// Of those, the ones that still trap resin or pull a serious vacuum.
        unsolved: usize,
    },
    /// Work the user asked for (`what`: "Repair", "Auto-orient") failed; nothing changed.
    RequestFailed {
        id: ObjectId,
        what: &'static str,
        error: String,
    },
}

fn object_settled(o: &Object) -> bool {
    o.mesh().is_empty() || (o.support_wanted.is_none() && o.is_hollowed())
}

impl Editor {
    /// The work the scene needs that has not been handed out yet. Call it after applying commands
    /// (and after delivering results); run each piece and [`deliver`](Self::deliver) what comes
    /// back. Returns nothing while a transaction is open: a drag is not a state worth computing
    /// for.
    pub fn take_work(&mut self) -> Vec<Work> {
        if self.in_transaction() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut live: Vec<Ticket> = Vec::new();
        for o in &self.scene.objects {
            if o.mesh().is_empty() {
                continue;
            }
            if let (Some(key), Some(wall)) = (o.hollow_key(), o.hollow_wall_mm) {
                // The key is all a shell depends on, so copies wait for one shell together.
                let shared = live
                    .iter()
                    .any(|t| matches!(t, Ticket::Hollow(_, k) if *k == key));
                if o.shell.as_ref().map(|b| b.key) != Some(key) && !shared {
                    let t = Ticket::Hollow(o.id, key);
                    live.push(t);
                    if !self.in_flight.contains(&t) {
                        out.push(Work::Hollow(HollowWork {
                            id: o.id,
                            key,
                            mesh: o.mesh().clone(),
                            local_wall_mm: o.local_wall_mm(wall),
                        }));
                    }
                }
            }
            // Supports are placed in the hollow too, so they wait for it.
            if let Some(stamp) = o.support_wanted.filter(|_| o.is_hollowed()) {
                let t = Ticket::Supports(o.id, stamp);
                live.push(t);
                if !self.in_flight.contains(&t) {
                    let model = PositionedModel {
                        supports: None,
                        ..o.positioned_for_slice()
                    };
                    let cfg = o.support_cfg;
                    let seen = SupportInputs {
                        layer_um: self.grid_of(o.plate).map(|g| g.layer_height_um),
                        hollow: o.hollow_key(),
                        infill: o.infill,
                    };
                    let session = o
                        .session
                        .as_ref()
                        .filter(|c| {
                            c.mesh == o.mesh_stamp
                                && c.placement == o.placement
                                && c.lift_mm == o.lift_mm
                                && c.seen == seen
                                && *c.session.cfg() == cfg.clamped()
                        })
                        .map(|c| c.session.clone());
                    out.push(Work::Supports(Box::new(SupportWork {
                        id: o.id,
                        stamp,
                        mesh: o.mesh_stamp,
                        edits: o.world_support_edits(),
                        model,
                        cfg,
                        by_hand: o.side_by_hand(),
                        blocked: BlockedAreas::new(o.blocked_areas.clone(), o.transform),
                        placement: o.placement,
                        lift_mm: o.lift_mm,
                        seen,
                        session,
                    })));
                }
            }
        }
        // Checks, once what an object prints as is final. Checking a state that is about to be
        // replaced by a landing shell or support structure would be thrown away.
        if self.wants_checks() && !self.checks_held {
            let mut bodies: Vec<(ObjectId, Arc<Body>)> = Vec::new();
            for (a, b) in self.near_pairs() {
                let key = [(a.id, a.print_key()), (b.id, b.print_key())];
                if !(a.is_built() && b.is_built()) || self.pair(&key).is_some() {
                    continue;
                }
                let t = Ticket::Collision(key);
                live.push(t);
                if !self.in_flight.contains(&t) {
                    let bodies = [a, b].map(|o| {
                        if let Some((_, body)) = bodies.iter().find(|(id, _)| *id == o.id) {
                            return body.clone();
                        }
                        let body = Arc::new(Body::new(o.positioned_for_slice()));
                        bodies.push((o.id, body.clone()));
                        body
                    });
                    out.push(Work::Collision(Box::new(PairWork { key, bodies })));
                }
            }
            for o in &self.scene.objects {
                if o.mesh().is_empty() || !o.is_built() {
                    continue;
                }
                let grid = self.grid_of(o.plate);
                let key = o.print_key();
                let check = || CheckWork {
                    id: o.id,
                    key,
                    model: o.positioned_for_slice(),
                };
                if o.voids.as_ref().map(|(k, _)| *k) != Some(key) {
                    let t = Ticket::Voids(o.id, key);
                    live.push(t);
                    if !self.in_flight.contains(&t) {
                        out.push(Work::Voids(check()));
                    }
                }
                let Some(grid) = grid else { continue };
                if o.scan.as_ref().map(|(k, g, _)| (*k, *g)) != Some((key, grid)) {
                    let t = Ticket::Islands(o.id, key, grid);
                    live.push(t);
                    if !self.in_flight.contains(&t) {
                        out.push(Work::Islands(check(), grid));
                    }
                }
            }
        }
        // Whatever is no longer wanted can be forgotten; whatever is wanted is now out.
        self.in_flight = live;
        out
    }

    /// Work that repairs this object's mesh. Run it and [`deliver`](Self::deliver) the result:
    /// the mesh is then replaced as one undo step, and hollowing and supports are rebuilt for
    /// it. If the object is edited before the result arrives, the result is dropped.
    pub fn repair_work(&self, id: ObjectId) -> Result<Work, CommandError> {
        self.requested(id).map(Work::Repair)
    }

    /// Work that finds the rotation of this object needing the least support (the same overhang
    /// criterion its support settings use). Delivering the result rotates the object as one undo
    /// step. Refused on a locked object.
    pub fn orient_work(&self, id: ObjectId, quality: OrientQuality) -> Result<Work, CommandError> {
        let w = self.requested(id)?;
        if self.scene.get(id).is_some_and(|o| o.locked()) {
            return Err(CommandError::Locked(id));
        }
        Ok(Work::Orient(w, quality))
    }

    /// Work that finds where to drill holes of `diameter_mm` so that every hollow in this object
    /// drains. Delivering the result drills them as one undo step. Refused while the hollow or the
    /// supports are still being built: the holes depend on both.
    pub fn drain_work(&self, id: ObjectId, diameter_mm: f32) -> Result<Work, CommandError> {
        let o = self.scene.get(id).ok_or(CommandError::NoSuchObject(id))?;
        if o.mesh().is_empty() {
            return Err(CommandError::Invalid("the object has no geometry"));
        }
        if !(diameter_mm.is_finite() && diameter_mm > 0.0) {
            return Err(CommandError::Invalid("the diameter must be positive"));
        }
        if !o.is_built() {
            return Err(CommandError::Invalid("the model is still being built"));
        }
        // A direction faces look in goes through a transform by its inverse transpose.
        let facing = o.transform().inverse().transpose();
        Ok(Work::Drain(Box::new(DrainWork {
            id,
            key: o.print_key(),
            drill: Drill {
                model: o.positioned_for_slice(),
                radius_mm: 0.5 * diameter_mm,
                through_wall_mm: o.hollow_shell().map(|_| o.through_wall_depth_mm()),
                marked: o.protected_side().and_then(|s| {
                    let dir = facing.transform_vector3(s.dir);
                    oni_geo::ProtectedSide { dir, ..s }.sanitized()
                }),
            },
        })))
    }

    fn requested(&self, id: ObjectId) -> Result<RequestedWork, CommandError> {
        let o = self.scene.get(id).ok_or(CommandError::NoSuchObject(id))?;
        if o.mesh().is_empty() {
            return Err(CommandError::Invalid("the object has no geometry"));
        }
        Ok(RequestedWork {
            id,
            mesh_stamp: o.mesh_stamp,
            mesh: o.mesh().clone(),
            placement: o.placement(),
            overhang_angle_deg: o.support_cfg().overhang_angle_deg,
            protected_side: o.protected_side(),
        })
    }

    /// Give every plate this pixel grid and layer height, or `None` for no print resolution.
    /// Choosing the printer and resin does this per plate already; this is for a front end (or a
    /// test) without a profile library. Islands are then measured at that resolution; changing
    /// it makes earlier scans stale.
    pub fn set_print_grid(&mut self, grid: Option<PrintGrid>) {
        let plates: Vec<_> = self
            .jobs
            .keys()
            .chain(&self.scene.plates)
            .copied()
            .collect();
        for p in plates {
            match grid {
                Some(g) => {
                    self.grids.insert(p, g);
                }
                None => {
                    self.grids.remove(&p);
                }
            }
        }
    }

    /// The current plate's print grid.
    pub fn print_grid(&self) -> Option<PrintGrid> {
        self.grids.get(&self.plate).copied()
    }

    /// A plate's print grid, when it is usable.
    pub(crate) fn grid_of(&self, plate: crate::PlateId) -> Option<PrintGrid> {
        self.grids.get(&plate).copied().filter(PrintGrid::is_usable)
    }

    /// Whether checks run on their own as soon as an object's geometry is final (the default), or
    /// only after [`request_check`](Self::request_check).
    pub fn set_auto_check(&mut self, on: bool) {
        self.auto_check = on;
    }

    /// Ask for every object to be checked as it stands. Needed only with automatic checks off.
    pub fn request_check(&mut self) {
        self.check_requested = true;
    }

    /// Hand out no checks for now, and forget the ones that are out: a slice needs the processor
    /// more. What is still owed is handed out again once this is off.
    pub fn hold_checks(&mut self, hold: bool) {
        self.checks_held = hold;
    }

    pub fn checks_held(&self) -> bool {
        self.checks_held
    }

    /// Whether a check that is missing will come: checks are automatic, or were asked for.
    pub fn wants_checks(&self) -> bool {
        self.auto_check || self.check_requested
    }

    /// True when every object has been checked as it stands: [`islands`](Self::islands) and
    /// [`Object::voids`] answer for the whole plate.
    pub fn is_checked(&self) -> bool {
        self.is_settled()
            && self.scene.objects.iter().all(|o| self.object_checked(o))
            && self.pairs_checked(None)
    }

    /// [`is_checked`](Self::is_checked) for the objects on one plate.
    pub fn is_plate_checked(&self, plate: PlateId) -> bool {
        self.is_plate_settled(plate)
            && self.scene.on_plate(plate).all(|o| self.object_checked(o))
            && self.pairs_checked(Some(plate))
    }

    /// The pairs that may touch: on the same plate, with their boxes overlapping.
    fn near_pairs(&self) -> impl Iterator<Item = (&Object, &Object)> {
        let boxes: Vec<(&Object, (glam::Vec3, glam::Vec3))> = self
            .scene
            .objects
            .iter()
            .filter(|o| !o.mesh().is_empty())
            .map(|o| (o, o.loose_box()))
            .collect();
        let mut near = Vec::new();
        for (i, (a, (a_lo, a_hi))) in boxes.iter().enumerate() {
            for (b, (b_lo, b_hi)) in &boxes[i + 1..] {
                if a.plate == b.plate && a_lo.cmplt(*b_hi).all() && b_lo.cmplt(*a_hi).all() {
                    near.push((*a, *b));
                }
            }
        }
        near.into_iter()
    }

    fn pair(&self, key: &PairKey) -> Option<&CheckedPair> {
        self.pairs.iter().find(|p| p.key == *key)
    }

    fn pairs_checked(&self, plate: Option<PlateId>) -> bool {
        self.near_pairs()
            .filter(|(a, _)| plate.is_none_or(|p| a.plate == p))
            .all(|(a, b)| {
                self.pair(&[(a.id, a.print_key()), (b.id, b.print_key())])
                    .is_some()
            })
    }

    /// The objects on a plate that run into each other as they stand, as far as that is known.
    pub fn collisions(&self, plate: PlateId) -> Vec<(ObjectId, ObjectId, Collision)> {
        self.pairs
            .iter()
            .filter(|p| self.pair_stands(&p.key))
            .filter(|p| self.scene.get(p.key[0].0).is_some_and(|o| o.plate == plate))
            .filter_map(|p| Some((p.key[0].0, p.key[1].0, p.found?)))
            .collect()
    }

    /// Whether both objects are still there, on one plate, just as they were.
    fn pair_stands(&self, key: &PairKey) -> bool {
        let [a, b] = key.map(|(id, k)| self.scene.get(id).filter(|o| o.print_key() == k));
        matches!((a, b), (Some(a), Some(b)) if a.plate == b.plate)
    }

    fn object_checked(&self, o: &Object) -> bool {
        o.mesh().is_empty()
            || (o.voids().is_some()
                && self
                    .grid_of(o.plate)
                    .is_none_or(|g| o.island_scan(&g).is_some()))
    }

    /// The islands in an object as it stands, or `None` if that has not been established yet.
    /// Measured at print resolution when a print grid is set; otherwise the coarse estimate.
    pub fn islands(&self, id: ObjectId) -> Option<IslandReport> {
        let o = self.scene.get(id)?;
        match self.grid_of(o.plate) {
            Some(grid) => o.island_scan(&grid).cloned(),
            None => o.voids().map(VoidReport::coarse_island_report),
        }
    }

    /// The layer heights an object's supports were made for and its plate prints at now, when those
    /// differ. Thinner layers can have loose pieces that thicker ones don't, so supports are made
    /// for one height. Those placed by hand alone are not. They are not made again by themselves: that would change a print the user
    /// may already have checked.
    pub fn supports_for_other_layers(&self, id: ObjectId) -> Option<(u32, u32)> {
        let o = self.scene.get(id)?;
        if o.supports_pending() || o.support_edits().manual_only {
            return None;
        }
        let made_for = o.supports()?.layer_um?;
        let now = self.grid_of(o.plate)?.layer_height_um;
        (made_for != now).then_some((made_for, now))
    }

    /// True when nothing is owed: every hollow shell and support structure matches its object.
    /// Slice only when this holds, or the export silently misses what is still computing.
    pub fn is_settled(&self) -> bool {
        !self.in_transaction() && self.scene.objects.iter().all(object_settled)
    }

    /// [`is_settled`](Self::is_settled) for the objects on one plate: enough to slice that plate.
    pub fn is_plate_settled(&self, plate: PlateId) -> bool {
        !self.in_transaction() && self.scene.on_plate(plate).all(object_settled)
    }

    /// Hand a finished result back. Applying one is not an undo step of its own: it completes the
    /// command that asked for it.
    pub fn deliver(&mut self, result: WorkResult) -> Delivery {
        match result {
            WorkResult::Repaired {
                id,
                mesh_stamp,
                asset,
                report,
            } => {
                if self.scene.get(id).map(|o| o.mesh_stamp) != Some(mesh_stamp) {
                    return Delivery::Stale;
                }
                match self.apply(Command::ReplaceMesh(id, asset)) {
                    Ok(_) => Delivery::Repaired { id, report },
                    Err(_) => Delivery::Stale,
                }
            }
            WorkResult::Oriented {
                id,
                mesh_stamp,
                placement,
                result,
            } => {
                let unchanged = self
                    .scene
                    .get(id)
                    .is_some_and(|o| o.mesh_stamp == mesh_stamp && o.placement() == placement);
                if !unchanged {
                    return Delivery::Stale;
                }
                let Some(r) = result else {
                    return Delivery::NotOriented { id };
                };
                let turned = Placement {
                    rot_deg: r.euler_deg,
                    ..placement
                };
                match self.apply(Command::SetPlacement(id, turned)) {
                    Ok(_) => {
                        Delivery::Oriented {
                            id,
                            overhang_before_mm2: r.overhang_area_before,
                            overhang_after_mm2: r.overhang_area_after,
                            protected: self.scene.get(id).and_then(|o| o.protected_side()).map(
                                |_| ProtectedOutcome {
                                    before_mm2: r.protected_area_before,
                                    after_mm2: r.protected_area_after,
                                    unprotected_best_mm2: r.overhang_area_unprotected,
                                },
                            ),
                        }
                    }
                    Err(_) => Delivery::NotOriented { id },
                }
            }
            WorkResult::Drains {
                id,
                key,
                radius_mm,
                found,
            } => {
                let now = self.scene.get(id).filter(|o| o.print_key() == key);
                let Some(o) = now.filter(|_| !self.in_transaction()) else {
                    return Delivery::Stale;
                };
                let inverse = o.transform().inverse();
                self.begin();
                for h in &found.holes {
                    let hole = DrainHoleLocal {
                        point: inverse.transform_point3(h.point),
                        dir: inverse.transform_vector3(h.dir).normalize_or_zero(),
                        radius_mm,
                        depth: h.depth,
                    };
                    if self.apply(Command::AddDrainHole(id, hole)).is_err() {
                        self.cancel();
                        return Delivery::Stale;
                    }
                }
                self.commit();
                Delivery::Drained {
                    id,
                    added: found.holes.len(),
                    hollows: found.hollows,
                    unsolved: found.unsolved,
                }
            }
            WorkResult::RequestFailed { id, what, error } => {
                Delivery::RequestFailed { id, what, error }
            }
            WorkResult::Voids { id, key, report } => {
                self.in_flight.retain(|t| *t != Ticket::Voids(id, key));
                let Some(o) = self.scene.get_mut(id) else {
                    return Delivery::Stale;
                };
                if o.print_key() != key {
                    return Delivery::Stale;
                }
                // A failed check is recorded as an empty report, for the reason given below.
                let (report, error) = match report {
                    Ok(report) => (report, None),
                    Err(e) => (Arc::default(), Some(e)),
                };
                let (traps, cups) = (report.traps.len(), report.cups.len());
                o.voids = Some((key, report));
                self.finish_check_request();
                match error {
                    Some(error) => Delivery::CheckFailed { id, error },
                    None => Delivery::VoidsChecked { id, traps, cups },
                }
            }
            WorkResult::Islands {
                id,
                key,
                grid,
                report,
            } => {
                self.in_flight
                    .retain(|t| *t != Ticket::Islands(id, key, grid));
                let current = self.scene.get(id).and_then(|o| self.grid_of(o.plate));
                let Some(o) = self.scene.get_mut(id) else {
                    return Delivery::Stale;
                };
                if o.print_key() != key || current != Some(grid) {
                    return Delivery::Stale;
                }
                // A failed scan is still recorded (as an empty report): left unrecorded, the same
                // scan would be handed out again and fail again, forever. The error is reported
                // once and the object is scanned again when it next changes.
                match report {
                    Ok(report) => {
                        let (islands, specks) = (report.islands.len(), report.specks);
                        o.scan = Some((key, grid, report));
                        self.finish_check_request();
                        Delivery::IslandsScanned {
                            id,
                            islands,
                            specks,
                        }
                    }
                    Err(error) => {
                        o.scan = Some((key, grid, Arc::new(IslandReport::default())));
                        self.finish_check_request();
                        Delivery::CheckFailed { id, error }
                    }
                }
            }
            WorkResult::Collision { key, found } => {
                self.in_flight.retain(|t| *t != Ticket::Collision(key));
                if !self.pair_stands(&key) {
                    return Delivery::Stale;
                }
                // A failure is recorded as nothing found, for the reason given above.
                let (found, error) = match found {
                    Ok(found) => (found, None),
                    Err(e) => (None, Some(e)),
                };
                let mut pairs = std::mem::take(&mut self.pairs);
                pairs.retain(|p| p.key != key && self.pair_stands(&p.key));
                pairs.push(CheckedPair { key, found });
                self.pairs = pairs;
                self.finish_check_request();
                let [a, b] = key.map(|(id, _)| id);
                match error {
                    Some(error) => Delivery::CheckFailed { id: a, error },
                    None => Delivery::CollisionChecked { a, b, found },
                }
            }
            WorkResult::Hollow { id, key, outcome } => {
                self.in_flight.retain(|t| *t != Ticket::Hollow(id, key));
                let Some(o) = self.scene.get(id) else {
                    return Delivery::Stale;
                };
                if o.hollow_key() != Some(key) {
                    return Delivery::Stale;
                }
                // A failure is recorded like "too thin": unrecorded, it would be tried forever.
                let (shell, under_resolved, error) = match outcome {
                    Ok((shell, coarse)) => (shell, coarse, None),
                    Err(e) => (None, false, Some(e)),
                };
                let too_thin = shell.is_none();
                // Copies with the same mesh, scale and wall waited for this one.
                for o in &mut self.scene.objects {
                    if o.hollow_key() == Some(key) && !o.is_hollowed() {
                        o.shell = Some(ShellBuild {
                            key,
                            shell: shell.clone(),
                            under_resolved,
                        });
                    }
                }
                if let Some(error) = error {
                    Delivery::HollowFailed { id, error }
                } else if too_thin {
                    Delivery::TooThinToHollow {
                        id,
                        wall_mm: key.wall_mm,
                    }
                } else {
                    Delivery::Hollowed {
                        id,
                        wall_mm: key.wall_mm,
                        under_resolved,
                    }
                }
            }
            WorkResult::Supports(r) => {
                let r = *r;
                let id = r.id;
                self.in_flight
                    .retain(|t| *t != Ticket::Supports(id, r.stamp));
                let counters = &mut self.counters;
                let Some(o) = self.scene.get_mut(id) else {
                    return Delivery::Stale;
                };
                if o.support_wanted != Some(r.stamp) || o.mesh_stamp != r.mesh {
                    return Delivery::Stale;
                }
                let (session, structure) = match r.built {
                    Ok(b) => b,
                    Err(error) => {
                        o.support_wanted = None;
                        if o.support.is_none() {
                            o.supports_on = false;
                            if o.lift_mm != 0.0 {
                                o.lift_mm = 0.0;
                                o.refresh_transform();
                            }
                        }
                        return Delivery::SupportsFailed { id, error };
                    }
                };
                // The object may have slid or spun while this ran. That keeps the result usable
                // (it is carried along just below); a tilt, scale or height change does not.
                if !o.placement.keeps_supports_from(&r.placement) {
                    o.support_wanted = Some(counters.tick());
                    return Delivery::Stale;
                }
                let report = Delivery::Supported {
                    id,
                    supports: structure.tips.len(),
                    braces: structure.bridges.len(),
                    unplaced: structure.unsupported.len(),
                };
                o.session = Some(SessionCache {
                    session,
                    mesh: r.mesh,
                    placement: r.placement,
                    lift_mm: r.lift_mm,
                    seen: r.seen,
                });
                o.support = Some(SupportBuild {
                    structure: Arc::new(structure),
                    cfg: r.cfg,
                    layer_um: r.seen.layer_um,
                    placement: r.placement,
                    transform: r.transform,
                    stamp: counters.tick(),
                });
                o.support_wanted = None;
                o.follow_placement(counters);
                report
            }
        }
    }

    /// An explicit check request is done once the whole plate has been checked.
    fn finish_check_request(&mut self) {
        if self.check_requested && self.is_checked() {
            self.check_requested = false;
        }
    }

    /// Run everything the scene needs, here and now, until nothing is owed. For tests, the CLI
    /// and anywhere else blocking is fine.
    pub fn run_to_completion(&mut self) -> Vec<Delivery> {
        let mut out = Vec::new();
        loop {
            let work = self.take_work();
            if work.is_empty() {
                return out;
            }
            for w in work {
                out.push(self.deliver(w.run()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_a_failed_result() {
        let mut e = Editor::new();
        let id = e
            .add_mesh(
                "cube",
                oni_geo::Primitive::Cube.build(5.0),
                Placement::default(),
            )
            .unwrap();
        let failed = e.repair_work(id).unwrap().failure();
        match or_failure(failed, || panic!("index out of range")) {
            Some(WorkResult::RequestFailed { error, .. }) => {
                assert_eq!(error, "internal error: index out of range")
            }
            _ => panic!("the panic should have been reported"),
        }
        assert!(or_failure(|_| unreachable!(), || None).is_none());
    }
}
