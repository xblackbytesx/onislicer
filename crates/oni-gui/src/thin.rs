// SPDX-License-Identifier: AGPL-3.0-or-later
//! The wall thickness view: what is thinner than the user's limit is colored on the model.
//!
//! Measuring takes seconds on a large model, so it happens on threads and each object is measured
//! again only when its mesh, its scale or its hollow changes. The limit is only a color.

use glam::Vec3;
use oni_geo::thickness::{Piece, Thickness};
use oni_geo::Mesh;
use oni_scene::{Editor, HollowState, Object, ObjectId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

/// Threads that measure. The window and the rest of the work need the others.
const THREADS: usize = 4;

/// What a measurement was made from. Holding the meshes keeps their addresses theirs.
#[derive(Clone)]
struct Key {
    mesh: Arc<Mesh>,
    shell: Option<Arc<Mesh>>,
    scale: Vec3,
}

impl Key {
    fn of(o: &Object) -> Self {
        Self {
            mesh: o.mesh().clone(),
            shell: o.hollow_shell().cloned(),
            scale: o.placement().scale(),
        }
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        let shell = match (&self.shell, &other.shell) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        shell && Arc::ptr_eq(&self.mesh, &other.mesh) && self.scale == other.scale
    }
}

struct Running {
    id: ObjectId,
    key: Key,
    cancel: Arc<AtomicBool>,
    done: Receiver<Vec<Piece>>,
}

pub struct ThinView {
    pub on: bool,
    /// Walls thinner than this (mm) are colored.
    pub limit_mm: f32,
    measured: HashMap<ObjectId, (Key, Arc<Vec<Piece>>)>,
    running: Option<Running>,
}

impl Default for ThinView {
    fn default() -> Self {
        Self {
            on: false,
            limit_mm: 1.0,
            measured: HashMap::new(),
            running: None,
        }
    }
}

impl ThinView {
    /// Is there an object still to measure?
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// The measured surface of `o` as it is now.
    pub fn of(&self, o: &Object) -> Option<&Arc<Vec<Piece>>> {
        let (key, pieces) = self.measured.get(&o.id()).filter(|_| self.on)?;
        (*key == Key::of(o)).then_some(pieces)
    }

    /// Once per frame: take in what was measured, and start on the next object that needs it.
    pub fn refresh(&mut self, editor: &Editor, wake: &Arc<dyn Fn() + Send + Sync>) {
        if let Some(r) = &self.running {
            let now = editor.scene().get(r.id).map(Key::of);
            if !self.on || now.as_ref() != Some(&r.key) {
                r.cancel.store(true, Ordering::Relaxed);
                self.running = None;
            } else {
                match r.done.try_recv() {
                    Ok(pieces) => {
                        self.measured
                            .insert(r.id, (r.key.clone(), Arc::new(pieces)));
                        self.running = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => return,
                    // It panicked. Never again for this state.
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.measured.insert(r.id, (r.key.clone(), Arc::default()));
                        self.running = None;
                    }
                }
            }
        }
        if !self.on {
            self.measured.clear();
            return;
        }
        self.measured
            .retain(|id, _| editor.scene().get(*id).is_some());
        // Every step of a scale drag is another scale.
        if editor.in_transaction() {
            return;
        }
        let next = editor.plate_objects().find(|o| {
            !o.mesh().is_empty() && o.hollow_state() != HollowState::Pending && {
                let key = Key::of(o);
                self.measured.get(&o.id()).is_none_or(|(k, _)| *k != key)
            }
        });
        if let Some(o) = next {
            self.running = Some(start(o.id(), Key::of(o), wake.clone()));
        }
    }
}

fn start(id: ObjectId, key: Key, wake: Arc<dyn Fn() + Send + Sync>) -> Running {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, done) = channel();
    let (k, stop) = (key.clone(), cancel.clone());
    std::thread::spawn(move || {
        let t = Thickness::new(&k.mesh, k.shell.as_deref(), k.scale);
        let n = k.mesh.triangles.len();
        let share = n.div_ceil(THREADS).max(1);
        let pieces: Vec<Piece> = std::thread::scope(|s| {
            let parts: Vec<_> = (0..n)
                .step_by(share)
                .map(|from| {
                    let (t, stop) = (&t, &stop);
                    s.spawn(move || t.measure(from..(from + share).min(n), stop))
                })
                .collect();
            parts
                .into_iter()
                .flat_map(|p| p.join().expect("measuring does not panic"))
                .collect()
        });
        if !stop.load(Ordering::Relaxed) {
            let _ = tx.send(pieces);
        }
        drop(tx);
        wake();
    });
    Running {
        id,
        key,
        cancel,
        done,
    }
}
