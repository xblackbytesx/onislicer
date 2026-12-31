// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reading and writing files without stopping the window.
//!
//! The file dialogs already ran on their own thread, but what followed the answer did not:
//! reading, parsing and analysing a 3-million-triangle model (24 s on the UI thread), writing its
//! project (22 s) and opening it again (33 s). A window that does not answer for that long is
//! offered to be killed by the desktop. Now every one of those runs on a thread of its own; the
//! UI thread only installs the result, which takes milliseconds. One file task at a time;
//! models asked for meanwhile wait their turn.

use super::*;
use oni_project::lychee::{self, LycheeScene};
use oni_scene::{MeshAsset, PreparedRecord};

/// File work on its own thread (see the module docs).
pub struct FileTask {
    /// What the status line says while it runs.
    pub what: String,
    rx: Receiver<FileDone>,
}

/// One model file read: its meshes ready to add (several for a 3MF), or why not.
type ModelRead = Result<Vec<(String, Arc<MeshAsset>)>, String>;

/// What a file task brings back.
enum FileDone {
    /// Per file, in the order asked: its name, and its meshes ready to add (several for a 3MF).
    Models(Vec<(PathBuf, ModelRead)>),
    Opened(PathBuf, Result<Opened, String>),
    /// Which project was saved (`App::document`), the state of it, and how it went.
    Saved(PathBuf, u64, SavePoint, Result<(), String>),
}

/// A project read and prepared, ready to replace the scene.
struct Opened {
    from: Source,
    records: Vec<PreparedRecord>,
}

/// What was opened, without its objects: they are in [`Opened::records`].
enum Source {
    Project(Box<oni_project::Project>),
    /// Another slicer's scene. It becomes a new project; its file is never written.
    Lychee(LycheeScene),
}

/// Whether this is a scene from Lychee, by its name.
pub(super) fn is_lychee(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lys"))
}

/// Read a project or a scene from Lychee, and its objects.
fn read_project(path: &Path) -> Result<(Source, Vec<oni_project::ProjectObject>), String> {
    if is_lychee(path) {
        let mut scene = lychee::load_path(path).map_err(|e| e.to_string())?;
        let objects = std::mem::take(&mut scene.objects);
        return Ok((Source::Lychee(scene), objects));
    }
    let mut project = oni_project::load_path(path).map_err(|e| e.to_string())?;
    let objects = std::mem::take(&mut project.objects);
    Ok((Source::Project(Box::new(project)), objects))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Read one model file into meshes ready for the scene. Runs on the file thread.
fn read_model(path: &Path) -> ModelRead {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "model".into());
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let meshes = if ext == "stl" {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        vec![oni_geo::load_stl_bytes(&bytes).map_err(|e| e.to_string())?]
    } else {
        oni_project::import_3mf_path(path)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|m| m.mesh)
            .collect()
    };
    let many = meshes.len() > 1;
    Ok(meshes
        .into_iter()
        .enumerate()
        .map(|(i, mesh)| {
            let name = if many {
                format!("{stem} {}", i + 1)
            } else {
                stem.clone()
            };
            // The mesh analysis (welding, defects) is the slow part of adding a model.
            (name, Arc::new(MeshAsset::new(mesh)))
        })
        .collect())
}

/// `work` on every item, each on a thread of its own; the answers come back in order.
fn each_on_a_thread<T: Send, R: Send>(items: Vec<T>, work: impl Fn(T) -> R + Sync) -> Vec<R> {
    let work = &work;
    std::thread::scope(|scope| {
        let jobs: Vec<_> = items
            .into_iter()
            .map(|item| scope.spawn(move || work(item)))
            .collect();
        jobs.into_iter()
            .map(|j| j.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    })
}

impl App {
    /// Start `work` on its own thread; `what` is shown in the status line until it is done.
    fn start_file_task(&mut self, what: String, work: impl FnOnce() -> FileDone + Send + 'static) {
        let (tx, rx) = channel();
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work());
            wake();
        });
        self.file_task = Some(FileTask { what, rx });
    }

    /// Whether a project is being written right now (the window must not close under it).
    pub fn saving(&self) -> bool {
        self.file_task
            .as_ref()
            .is_some_and(|t| t.what.starts_with("Saving"))
    }

    /// Add model files to the plate. Read in the background; files asked for while another file
    /// task runs are added after it.
    pub(super) fn add_model_file(&mut self, path: &Path) {
        self.models_waiting.push(path.to_path_buf());
        self.start_waiting_models();
    }

    fn start_waiting_models(&mut self) {
        if self.file_task.is_some() || self.models_waiting.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut self.models_waiting);
        let what = match paths.as_slice() {
            [one] => format!("Reading {}", file_name(one)),
            many => format!("Reading {} files", many.len()),
        };
        self.start_file_task(what, move || {
            FileDone::Models(
                paths
                    .into_iter()
                    .map(|p| {
                        let read = read_model(&p);
                        (p, read)
                    })
                    .collect(),
            )
        });
    }

    /// Open a project: read and prepared in the background, then it replaces the scene.
    pub(super) fn open_project(&mut self, path: PathBuf) {
        self.resume_offer = None;
        if let Some(task) = &self.file_task {
            return self.say(format!("{} first; open again when it is done.", task.what));
        }
        self.agreed_to_lose = Some(self.editor.save_point());
        let p = path.clone();
        self.start_file_task(format!("Opening {}", file_name(&path)), move || {
            let opened = read_project(&p).map(|(from, objects)| {
                // Each object's mesh analysis and supports on a thread of its own; the
                // records come back in order.
                // Copies share a mesh, which is analysed once.
                let records = oni_project::scene_records(objects);
                let mut meshes: Vec<Arc<Mesh>> = Vec::new();
                for r in &records {
                    if !meshes.iter().any(|m| Arc::ptr_eq(m, &r.mesh)) {
                        meshes.push(r.mesh.clone());
                    }
                }
                let assets = each_on_a_thread(meshes, |m| Arc::new(oni_scene::MeshAsset::new(m)));
                let records = each_on_a_thread(records, |r| {
                    let asset = assets.iter().find(|a| Arc::ptr_eq(&a.mesh, &r.mesh));
                    let asset = asset.expect("every mesh was analysed").clone();
                    r.prepare_with(asset)
                });
                Opened { from, records }
            });
            FileDone::Opened(p, opened)
        });
    }

    /// Save the project. The scene is captured now; the file is written in the background, and
    /// only the state captured counts as saved.
    pub(super) fn save_project(&mut self, path: PathBuf) {
        if let Some(task) = &self.file_task {
            return self.say(format!("{} first; save again when it is done.", task.what));
        }
        if !self.editor.is_settled() {
            self.say("Still computing; save again in a moment so the supports are included.");
            return;
        }
        let project = match oni_project::project_from_editor(
            &self.editor,
            &self.reg,
            Some(self.name_prefix.clone()),
        ) {
            Ok(p) => p,
            Err(e) if self.editor.scene().plates().len() > 1 => {
                return self.say(format!("Cannot save yet: on plate 1, {e}."));
            }
            Err(e) => return self.say(format!("Cannot save yet: {e}.")),
        };
        let (document, point) = (self.document, self.editor.save_point());
        let p = path.clone();
        self.start_file_task(format!("Saving {}", file_name(&path)), move || {
            let saved = oni_project::save_path(&project, &p).map_err(|e| e.to_string());
            FileDone::Saved(p, document, point, saved)
        });
    }

    /// Put a scene from Lychee in place, as a new project that has not been saved.
    fn install_lychee(&mut self, path: &Path, scene: LycheeScene, records: Vec<PreparedRecord>) {
        self.name_prefix = path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.project_path = None;
        self.focused_issue = None;

        // The printer comes along if we have it. The resin stays the one chosen here: exposure
        // set up for another slicer is not ours to pass on as a profile.
        let mut job = self.editor.job().clone();
        let mut notes = Vec::new();
        match (scene.printer_in(&self.reg), &scene.printer) {
            (Some(p), _) => {
                if job.printer.as_ref() != Some(&p.meta.id) {
                    job.printer = Some(p.meta.id.clone());
                    job.format = None;
                }
            }
            (None, Some(name)) => notes.push(format!(
                "It was made for the {name}, which is not in our list. Check the printer."
            )),
            (None, None) => {}
        }
        if let Some(um) = scene.layer_height_um {
            job.layer_height_um = um;
        }
        notes.push("Resin settings stay in Lychee. Check which resin is chosen here.".into());

        // Lychee measures from the middle of the plate, we from its corner.
        let plate = job.printer.as_ref().and_then(|id| self.reg.printer(&id.0));
        let size = plate.map_or(self.plate(), |p| Vec3::from(p.build_size()));
        let records = records
            .into_iter()
            .map(|r| r.shifted(size.x / 2.0, size.y / 2.0))
            .collect();
        let ids = self.editor.load_prepared(scene.plates, records);
        self.editor
            .load_jobs(&self.reg, vec![job; self.editor.scene().plates().len()]);
        let supported: Vec<_> = self
            .editor
            .scene()
            .objects()
            .iter()
            .filter(|o| !o.support_edits().added.is_empty())
            .map(|o| o.id())
            .collect();
        self.editor.begin();
        for id in &supported {
            self.apply(Command::GenerateSupports(*id));
        }
        self.editor.commit();
        if !supported.is_empty() {
            let kept = "Supports touch the models where they did in Lychee, just as thick. \
                        What is below that is built again here, so look it over before you print.";
            notes.insert(0, kept.into());
        }
        if scene.saved_unloaded {
            let mut early =
                "Lychee saved this scene before its models were loaded. The models are \
                             in the file and opened here."
                    .to_string();
            if supported.is_empty() {
                early += " Their supports are not in it, so make new ones in Prepare.";
            }
            notes.insert(0, early);
        }
        notes.extend(scene.notes.iter().map(|n| format!("Left out: {n}.")));
        self.lychee_notes = Some(notes);
        self.editor.select(ids.first().copied());
        self.frame_plate();
        self.say(format!("Opened {} as a new project.", path.display()));
    }

    /// Once per frame: install what a finished file task brought back. Returns true when the
    /// scene changed.
    pub fn poll_files(&mut self, now: f64) -> bool {
        let Some(task) = &self.file_task else {
            return false;
        };
        let done = match task.rx.try_recv() {
            Ok(done) => done,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.file_task = None;
                self.after_save = None;
                self.say("A file task stopped without an answer.");
                self.start_waiting_models();
                return false;
            }
        };
        self.file_task = None;
        match done {
            FileDone::Models(files) => {
                for (path, read) in files {
                    match read {
                        Ok(meshes) => {
                            // One undo step per file, as before.
                            self.editor.begin();
                            for (name, asset) in meshes {
                                self.add_asset(&name, asset);
                            }
                            self.editor.commit();
                        }
                        Err(e) => self.say(format!("Could not read {}: {e}.", path.display())),
                    }
                }
            }
            // Work done while it was being read was not part of what was agreed to go: ask.
            FileDone::Opened(path, Ok(_)) if self.changed_since_agreed() => {
                self.pending = Some(Pending::OpenPath(path));
            }
            FileDone::Opened(path, Ok(opened)) => {
                self.document += 1;
                let records = opened.records;
                let project = match opened.from {
                    Source::Project(project) => project,
                    Source::Lychee(scene) => {
                        self.install_lychee(&path, scene, records);
                        self.start_waiting_models();
                        return true;
                    }
                };
                self.name_prefix = project
                    .slice_name_prefix
                    .clone()
                    // Projects used to store the placeholder itself.
                    .filter(|p| !p.trim().is_empty() && p.as_str() != DEFAULT_NAME_PREFIX)
                    .unwrap_or_default();
                let jobs = oni_project::print_jobs(&project, &self.reg);
                let ids = self.editor.load_prepared(jobs.len(), records);
                self.editor.load_jobs(&self.reg, jobs);
                self.editor.select(ids.first().copied());
                self.focused_issue = None;
                self.frame_plate();
                self.say(match self.job() {
                    Ok(_) => format!("Opened {}.", path.display()),
                    Err(e) => format!("Opened {}, but {e}.", path.display()),
                });
                self.remember(&path);
                self.project_path = Some(path);
            }
            FileDone::Opened(path, Err(e)) => {
                self.say(format!("Could not open {}: {e}.", path.display()))
            }
            // The scene was replaced while its project was being written: that file is complete,
            // and the scene on screen is not it.
            FileDone::Saved(path, document, _, Ok(())) if document != self.document => {
                self.say(format!("Saved {}.", path.display()));
                self.remember(&path);
                self.after_save = None;
            }
            FileDone::Saved(path, _, point, Ok(())) => {
                self.editor.mark_saved_at(point);
                self.say(format!("Saved {}.", path.display()));
                self.remember(&path);
                self.project_path = Some(path);
                // "Save" from the unsaved-changes prompt: now do what it held back.
                match self.after_save.take() {
                    Some(what) if !self.editor.has_unsaved_changes() => self.carry_out(what, now),
                    _ => {}
                }
            }
            FileDone::Saved(_, _, _, Err(e)) => {
                self.after_save = None;
                self.say(format!("Could not save: {e}."));
            }
        }
        self.start_waiting_models();
        true
    }
}
