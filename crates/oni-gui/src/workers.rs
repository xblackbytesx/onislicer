// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runs the editor's background work on threads and brings the results back.

use oni_scene::{Editor, ObjectId, Work, WorkResult};
use std::collections::VecDeque;
use std::mem::{discriminant, Discriminant};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// What a piece of work is about: a newer one about the same replaces it.
type About = (ObjectId, Option<ObjectId>, Discriminant<Work>);

fn about(work: &Work) -> About {
    (work.object(), work.other_object(), discriminant(work))
}

struct Running {
    about: About,
    cancel: Arc<AtomicBool>,
    check: bool,
    label: &'static str,
}

/// A small pool: a few threads at a time, builds before checks.
pub struct Workers {
    tx: Sender<(usize, Option<WorkResult>)>,
    rx: Receiver<(usize, Option<WorkResult>)>,
    queue: VecDeque<Work>,
    running: Vec<(usize, Running)>,
    next: usize,
    limit: usize,
    /// Called from a worker when it finishes, to wake the UI.
    wake: Arc<dyn Fn() + Send + Sync>,
}

/// A short name for the status bar.
fn label(work: &Work) -> &'static str {
    match work {
        Work::Hollow(_) => "Hollowing",
        Work::Supports(_) => "Generating supports",
        Work::Voids(_) => "Checking for traps",
        Work::Islands(..) => "Scanning for islands",
        Work::Collision(_) => "Checking for collisions",
        Work::Repair(_) => "Repairing",
        Work::Orient(..) => "Finding the best orientation",
        Work::Drain(_) => "Finding where to drill",
    }
}

impl Workers {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, rx) = channel();
        // Leave a core for the UI; more than four at once mostly fights over memory bandwidth.
        let limit = std::thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1))
            .unwrap_or(1)
            .clamp(1, 4);
        Self {
            tx,
            rx,
            queue: VecDeque::new(),
            running: Vec::new(),
            next: 0,
            limit,
            wake: Arc::new(wake),
        }
    }

    /// Queue work. A new check for an object means any check of that object still queued or
    /// running is for a state that no longer exists: those are dropped or told to stop.
    pub fn submit(&mut self, work: Vec<Work>) {
        // Per kind of check: a new island scan says nothing about a trap check still waiting,
        // which the editor counts as handed out and would never hand out again. And per pair: an
        // object is held against each of its neighbors on its own.
        let rechecked: Vec<About> = work.iter().filter(|w| w.is_check()).map(about).collect();
        for (_, r) in &self.running {
            if rechecked.contains(&r.about) {
                r.cancel.store(true, Ordering::Relaxed);
            }
        }
        self.queue.retain(|w| !rechecked.contains(&about(w)));
        // Supports are only asked for again when the ones still waiting are out of date.
        let supports: Vec<About> = work
            .iter()
            .filter(|w| matches!(w, Work::Supports(_)))
            .map(about)
            .collect();
        self.queue.retain(|w| !supports.contains(&about(w)));
        for w in work {
            if w.is_check() {
                self.queue.push_back(w);
            } else {
                // Builds go ahead of checks: a check only means something once they have landed.
                let at = self
                    .queue
                    .iter()
                    .position(Work::is_check)
                    .unwrap_or(self.queue.len());
                self.queue.insert(at, w);
            }
        }
    }

    /// Stop and forget every check. The editor hands out what is still owed later.
    fn drop_checks(&mut self) {
        self.queue.retain(|w| !w.is_check());
        for (_, r) in &self.running {
            if r.check {
                r.cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Start queued work while there is room.
    fn start(&mut self) {
        while self.running.len() < self.limit {
            let Some(work) = self.queue.pop_front() else {
                return;
            };
            let id = self.next;
            self.next += 1;
            let cancel = Arc::new(AtomicBool::new(false));
            self.running.push((
                id,
                Running {
                    about: about(&work),
                    cancel: cancel.clone(),
                    check: work.is_check(),
                    label: label(&work),
                },
            ));
            let (tx, wake) = (self.tx.clone(), self.wake.clone());
            std::thread::spawn(move || {
                let result = work.run_unless(&cancel);
                let _ = tx.send((id, result));
                wake();
            });
        }
    }

    /// Once per frame: hand finished results to the editor, collect the work it now needs, and
    /// keep the threads busy. Returns what was delivered, for the status line.
    pub fn pump(&mut self, editor: &mut Editor) -> Vec<oni_scene::Delivery> {
        let mut delivered = Vec::new();
        while let Ok((id, result)) = self.rx.try_recv() {
            self.running.retain(|(i, _)| *i != id);
            if let Some(result) = result {
                delivered.push(editor.deliver(result));
            }
        }
        let (quick, slow): (Vec<Work>, Vec<Work>) =
            editor.take_work().into_iter().partition(Work::is_quick);
        if editor.checks_held() {
            self.drop_checks();
        }
        // A re-route on a warm detection session takes milliseconds: do it now, so the click
        // that caused it shows its result in the same frame.
        for work in quick {
            delivered.push(editor.deliver(work.run()));
        }
        self.submit(slow);
        self.start();
        delivered
    }

    /// Run a piece of requested work (repair, auto-orient) alongside the rest.
    pub fn request(&mut self, work: Work) {
        self.submit(vec![work]);
        self.start();
    }

    /// What is running, for the status bar: `Hollowing`, or `Hollowing +2`.
    pub fn activity(&self) -> Option<String> {
        let first = self.running.first()?.1.label;
        let more = self.running.len() + self.queue.len() - 1;
        Some(if more == 0 {
            format!("{first}…")
        } else {
            format!("{first}… +{more}")
        })
    }

    /// Whether anything is queued or running for this object.
    pub fn busy_with(&self, object: ObjectId) -> bool {
        let concerns = |(a, b, _): About| a == object || b == Some(object);
        self.running.iter().any(|(_, r)| concerns(r.about))
            || self.queue.iter().any(|w| concerns(about(w)))
    }
}
