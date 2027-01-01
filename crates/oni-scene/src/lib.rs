// SPDX-License-Identifier: AGPL-3.0-or-later
//! The OniSlicer document.
//!
//! What is on the plate, how it is edited, and what has to be recomputed when it changes, with
//! no window, no renderer and no threads. A front end (the desktop app, the CLI, a future web
//! client) drives an [`Editor`] and draws what it finds in the [`Scene`].
//!
//! The rules this crate holds, so that no front end has to:
//!
//! * **Every edit is a [`Command`].** [`Editor::apply`] validates it, applies it, and records an
//!   undo step. A drag wraps its per-frame commands in [`Editor::begin`] / [`Editor::commit`] and
//!   becomes one step.
//! * **Authored and built state are separate.** The user sets authored state (placement, wall
//!   thickness, support settings). The hollow shell and the support structure are built from it
//!   and remember what they were built from; a build that no longer matches is never used.
//! * **Background work is data.** [`Editor::take_work`] returns what needs computing,
//!   [`Work::run`] computes it on any thread, [`Editor::deliver`] applies the result or drops it
//!   as stale. Nothing here spawns or polls.
//! * **Objects are addressed by [`ObjectId`]**, never by list position, and ids are not reused.
//! * **A scene has one or more build plates** ([`PlateId`], same rules). Each object is on one,
//!   placed relative to it. The printer is the project's; resin and layer height are each
//!   plate's own ([`Editor::job_of`]). Adding, removing and moving between plates are commands;
//!   which plate is current is not an edit, like the selection.
//!
//! `wasm32`-clean, like the pipeline crates beneath it.

mod arrange;
mod check;
mod drains;
mod editor;
mod job;
mod object;
mod record;
mod work;

pub use arrange::{Arranged, ARRANGE_GAP_MM};
pub use check::{IslandFinding, IslandReport, PrintGrid, VoidReport};
pub use editor::{Command, CommandError, Editor, SavePoint, Scene, HISTORY_CAP};
pub use job::{JobChange, JobProblem, PrintJob, ResolvedJob, DEFAULT_LAYER_HEIGHT_UM};
pub use object::{
    DrainDepth, DrainHoleLocal, HollowKey, HollowState, MeshAsset, MirrorAxis, Object, ObjectId,
    Placement, PlateId, PrintKey, Stamp, SupportBuild, DEFAULT_WALL_MM, DRAIN_PENETRATION_MM,
    SCALE_MAX_PCT, SCALE_MIN_PCT,
};
pub use oni_geo::{OrientQuality, ProtectedSide, RepairReport};
pub use oni_slice::Collision;
pub use record::{ObjectRecord, PreparedRecord, StoredSupports, MAX_PLATES};
pub use work::{
    CheckWork, Delivery, HollowWork, PairWork, ProtectedOutcome, RequestedWork, SupportResult,
    SupportWork, Work, WorkResult,
};

#[cfg(test)]
mod tests;
