// SPDX-License-Identifier: AGPL-3.0-or-later
//! Objects as plain data, for loading and saving.
//!
//! The scene does not know any file format. It hands out and takes in [`ObjectRecord`]s, which
//! hold exactly what is worth storing: the authored state, plus the generated supports as their
//! resolved primitives (so a reopened project shows the same supports it was saved with, without
//! regenerating). The hollow shell is never stored; it is rebuilt from the wall thickness, which
//! keeps the saved mesh the user's own.

use crate::editor::Editor;
use crate::object::{DrainHoleLocal, MeshAsset, Object, ObjectId, Placement, SupportBuild};
use crate::Scene;
use oni_geo::support::{SupportConfig, SupportEdits, SupportStructure};
use oni_geo::{Infill, Mesh};
use std::sync::Arc;

/// One object as stored.
#[derive(Clone)]
pub struct ObjectRecord {
    /// Which build plate it is on, by position: 0 is the first plate.
    pub plate: usize,
    pub name: String,
    pub mesh: Arc<Mesh>,
    pub placement: Placement,
    pub locked: bool,
    pub scale_locked: bool,
    pub protected_side: Option<oni_geo::ProtectedSide>,
    pub hollow_wall_mm: Option<f32>,
    pub infill: Option<Infill>,
    pub drain_holes: Vec<DrainHoleLocal>,
    pub support_cfg: SupportConfig,
    pub support_edits: SupportEdits,
    pub blocked_areas: Vec<oni_geo::BlockedArea>,
    /// Generated supports as saved, with the settings they were built with.
    pub supports: Option<StoredSupports>,
}

/// A generated support structure and the settings it was built with. The realized solids need
/// not be present: they are rebuilt from the primitives on load.
#[derive(Clone)]
pub struct StoredSupports {
    pub cfg: SupportConfig,
    /// See [`SupportBuild::layer_um`].
    pub layer_um: Option<u32>,
    pub structure: SupportStructure,
}

/// An [`ObjectRecord`] with the slow half of loading done: the mesh analysed and stored supports
/// rebuilt into solids. Made by [`ObjectRecord::prepare`] on any thread, so a host can keep its
/// window answering while a large project opens; [`Editor::load_prepared`] puts it in the scene.
pub struct PreparedRecord {
    /// `supports` is already checked, put into range and realized.
    record: ObjectRecord,
    asset: Arc<MeshAsset>,
}

impl PreparedRecord {
    /// Moved over its plate, for a scene whose plate has its origin elsewhere. Supports in place
    /// are world positions, so this is for records that have none yet.
    pub fn shifted(mut self, x: f32, y: f32) -> Self {
        debug_assert!(self.record.supports.is_none());
        self.record.placement.pos_mm[0] += x;
        self.record.placement.pos_mm[1] += y;
        self
    }
}

impl ObjectRecord {
    /// Do the slow half of loading this record (see [`PreparedRecord`]). Seconds for a model of
    /// millions of triangles. Loading prepared records gives exactly what
    /// [`Editor::load_plates`] gives for the records themselves.
    pub fn prepare(self) -> PreparedRecord {
        let asset = Arc::new(MeshAsset::new(self.mesh.clone()));
        self.prepare_with(asset)
    }

    /// [`prepare`](Self::prepare) with the analysis of this record's mesh, for records that share
    /// one.
    pub fn prepare_with(mut self, asset: Arc<MeshAsset>) -> PreparedRecord {
        debug_assert!(Arc::ptr_eq(&asset.mesh, &self.mesh));
        self.supports = self.supports.filter(|s| s.structure.is_sane()).map(|s| {
            let cfg = s.cfg.clamped();
            let mut structure = s.structure;
            structure.raft = structure.raft.map(|raft| raft.clamped());
            structure.solids = oni_support::realize(&structure, &cfg);
            StoredSupports {
                cfg,
                structure,
                ..s
            }
        });
        PreparedRecord {
            record: self,
            asset,
        }
    }

    /// A record for a bare mesh, everything else at its default.
    pub fn new(name: impl Into<String>, mesh: impl Into<Arc<Mesh>>) -> Self {
        Self {
            plate: 0,
            name: name.into(),
            mesh: mesh.into(),
            placement: Placement::default(),
            locked: false,
            scale_locked: true,
            protected_side: None,
            hollow_wall_mm: None,
            infill: None,
            drain_holes: Vec::new(),
            support_cfg: SupportConfig::default(),
            support_edits: SupportEdits::default(),
            blocked_areas: Vec::new(),
            supports: None,
        }
    }
}

impl Object {
    /// This object as it should be stored.
    ///
    /// Supports are included only when they are in place for the object as it stands. An object
    /// whose supports are still generating is stored without them; save when
    /// [`Editor::is_settled`] holds to avoid that.
    /// `plate` is left at 0: only the scene knows the plate's position (see [`Scene::records`]).
    pub fn record(&self) -> ObjectRecord {
        ObjectRecord {
            plate: 0,
            name: self.name.clone(),
            mesh: self.asset.mesh.clone(),
            placement: self.placement,
            locked: self.locked,
            scale_locked: self.scale_locked,
            protected_side: self.protected_side,
            hollow_wall_mm: self.hollow_wall_mm,
            infill: self.infill,
            drain_holes: self.drain_holes.clone(),
            support_cfg: self.support_cfg,
            support_edits: self.support_edits.clone(),
            blocked_areas: self.blocked_areas.clone(),
            supports: self
                .support
                .as_ref()
                .filter(|b| b.placement == self.placement && self.support_wanted.is_none())
                .map(|b| StoredSupports {
                    cfg: b.cfg,
                    layer_um: b.layer_um,
                    structure: SupportStructure::clone(&b.structure),
                }),
        }
    }
}

impl Scene {
    /// Every object as it should be stored, in list order, with its plate's position.
    pub fn records(&self) -> Vec<ObjectRecord> {
        self.objects
            .iter()
            .map(|o| ObjectRecord {
                plate: self.plate_number(o.plate).map_or(0, |n| n - 1),
                ..o.record()
            })
            .collect()
    }
}

/// More plates than anyone lays out; a file asking for more is not trusted with them.
pub const MAX_PLATES: usize = 64;

impl Editor {
    /// Replace the scene with stored objects (a project was opened). History is cleared and the
    /// result counts as saved. Returns the new ids, in order.
    ///
    /// Stored supports appear at once. Hollow shells are rebuilt: they come back through
    /// [`take_work`](Self::take_work) like any other hollowing.
    ///
    /// Values are forced into range rather than trusted: a record can come from a file someone
    /// else made.
    ///
    /// There are as many plates as `plates`, or as the records ask for if more (up to
    /// [`MAX_PLATES`]); empty plates are kept. The first plate is the current one. Every plate
    /// starts with the current job; [`load_jobs`](Self::load_jobs) gives them their own.
    pub fn load(&mut self, records: Vec<ObjectRecord>) -> Vec<ObjectId> {
        self.load_plates(1, records)
    }

    /// [`load`](Self::load), with at least `plates` plates.
    pub fn load_plates(&mut self, plates: usize, records: Vec<ObjectRecord>) -> Vec<ObjectId> {
        let mut assets: Vec<Arc<MeshAsset>> = Vec::new();
        let prepared = records
            .into_iter()
            .map(|r| {
                let known = assets.iter().find(|a| Arc::ptr_eq(&a.mesh, &r.mesh));
                let asset = known.cloned().unwrap_or_else(|| {
                    assets.push(Arc::new(MeshAsset::new(r.mesh.clone())));
                    assets[assets.len() - 1].clone()
                });
                r.prepare_with(asset)
            })
            .collect();
        self.load_prepared(plates, prepared)
    }

    /// [`load_plates`](Self::load_plates) for records already prepared
    /// ([`ObjectRecord::prepare`]): quick, whatever the size of the meshes.
    pub fn load_prepared(&mut self, plates: usize, records: Vec<PreparedRecord>) -> Vec<ObjectId> {
        self.reset();
        let wanted = records
            .iter()
            .map(|r| r.record.plate + 1)
            .chain([plates])
            .max()
            .unwrap_or(1)
            .clamp(1, MAX_PLATES);
        while self.scene.plates.len() < wanted {
            let p = self.counters.next_plate();
            self.scene.plates.push(p);
        }
        self.after_plates_changed();
        let mut ids = Vec::with_capacity(records.len());
        for PreparedRecord { record: r, asset } in records {
            let plate = self.scene.plates[r.plate.min(wanted - 1)];
            let id = self.counters.next_object();
            let placement = if r.placement.is_finite() {
                r.placement.clamped()
            } else {
                Placement::default()
            };
            // Copies have the same mesh and say so, so what is built from it can be shared.
            let mut before = self.scene.objects.iter();
            let twin = before.find(|o| Arc::ptr_eq(&o.asset, &asset));
            let stamp = twin.map(|o| o.mesh_stamp);
            let stamp = stamp.unwrap_or_else(|| self.counters.tick());
            let mut o = Object::new(id, r.name, asset, placement, stamp);
            o.locked = r.locked;
            o.scale_locked = r.scale_locked;
            o.protected_side = r.protected_side.and_then(oni_geo::ProtectedSide::sanitized);
            o.hollow_wall_mm = r.hollow_wall_mm.filter(|w| w.is_finite() && *w > 0.0);
            o.infill = r.infill;
            o.drain_holes = r
                .drain_holes
                .into_iter()
                .filter(|h| {
                    h.point.is_finite()
                        && h.dir.is_finite()
                        && h.radius_mm.is_finite()
                        && h.radius_mm > 0.0
                })
                .collect();
            o.drains_stamp = self.counters.tick();
            o.support_cfg = r.support_cfg.clamped();
            o.support_edits = r.support_edits.sanitized();
            o.blocked_areas = oni_geo::BlockedArea::sanitized(r.blocked_areas);
            // Checked, put into range and realized by `prepare`.
            if let Some(StoredSupports {
                cfg,
                layer_um,
                structure,
            }) = r.supports
            {
                // The stored primitives are world positions at the saved placement plus the
                // lift the supports were generated with; restoring that lift reproduces it.
                o.supports_on = true;
                o.lift_mm = cfg.lift_mm.max(0.0);
                o.refresh_transform();
                o.support = Some(SupportBuild {
                    structure: Arc::new(structure),
                    cfg,
                    layer_um,
                    placement: o.placement,
                    transform: o.transform,
                    stamp: self.counters.tick(),
                });
            }
            o.plate = plate;
            ids.push(id);
            self.scene.objects.push(o);
        }
        self.scene.stamp = self.counters.tick();
        self.mark_saved();
        ids
    }
}
