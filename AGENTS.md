# AGENTS.md — OniSlicer

Canonical onboarding + decision record for both human and AI contributors. Keep this
**living**: when an architectural decision changes, update the relevant section here in
the same change.

**Names** (2026-12-24): the product is OniSlicer in prose; `onislicer` for the app binary, the
Wayland app id and the repository; `oni-*` for the crates; `oni` for the command line; `.oni` for
projects; `com.onislicer.OniSlicer` for the macOS bundle; `ONI_*` for environment variables.

## Mission & non-goals

OniSlicer is a performance-focused, **free software (AGPL-3.0-or-later)**,
cross-platform **MSLA resin slicer** in Rust. It exists because the resin-slicing space
is dominated by proprietary tools (Chitubox, LycheeSlicer, VoxelDance), and we aim to be a
welcoming, contribution-friendly alternative.

Core premise: **an MSLA slicer mostly just outputs one bitmap per layer.** Everything else
(profiles, formats, UI, supports) hangs off that pipeline.

**Deferred (the seams exist):** the web/remote client, the GPU slicing backend. Automatic
supports were on this list and are built.

## Confirmed architectural decisions (ADR-style)

1. **Native desktop first**, web/remote later — everything behind a UI-agnostic core + a
   (future) job API so the *same* slicing code runs native / remote / in-browser.
2. **Elegoo `.goo` is the first format** (documented, no encryption, lowest risk). `.svg`
   ships alongside as a verifiable visual debug output. `.ctb` + NanoDLP come in Phase 2.
3. **License: AGPL-3.0-or-later**, with section 7
   terms in `NOTICE` (keep "Based on OniSlicer", mark modified versions, no trademark
   rights; name and logo per `TRADEMARKS.md`). Contributions are signed off under the DCO
   (`DCO`, `CONTRIBUTING.md`), no CLA. Code from other projects only under an
   AGPL-3.0-or-later compatible license, notices kept. Bundled profiles stay CC0-1.0 data.
4. **Slicing engine is CPU-first behind a `Slicer` trait** (the correctness "oracle"); a
   wgpu compute GPU backend lands later and is validated byte-for-byte against the CPU output.
5. **Streaming + RLE memory rule (non-negotiable):** a 5200-layer print is 300+ GB
   uncompressed. Layers are produced one at a time and handed straight to the format encoder,
   which RLE-compresses and writes immediately. **No full-print buffer ever exists.**
   *Perf (measured, profiled with `SliceTimings`; Settings ▸ Debug ▸ "Show slice timing breakdown"
   gates the per-slice terminal report):* both hot phases were `O(layers × full-res)` over a
   mostly-empty plate. Two **byte-identical** fixes took a real slice **28.3 s → 6.2 s** (compute 12.4→2.5,
   encode 15.9→3.8): `CpuSlicer::rasterize` only zeroes/writes the cross-section's **pixel bbox**
   (rows/cols outside stay background); `rle::runs` skips equal-byte stretches **8 bytes at a time** (the
   empty background). Triangle-scan Z-acceleration was profiled and **rejected** (≈2% of compute).
   **Banked next lever (encode is now the top phase, ~60%):** make the encoder emit the empty plate as
   long background runs **without scanning** it. `.goo`/`.ctb` RLE is whole-image row-major with long-run
   support and `.goo`'s checksum is over RLE bytes (not pixels), so it's sound; the work is to thread a
   content **pixel bbox** from the slicer (`SlicedLayer`/`LayerBitmap`) into `FormatWriter::write_layer`
   and emit `[bg run before bbox][per-content-row: bg→content→bg][bg run after]`, splitting background
   into ≤(2²⁰−1)-px `.goo` tokens / ≤(2²⁸−1) `.ctb`. Est. encode → ~1–2 s, total → ~4 s. More invasive
   (per-format, bbox plumbing) — only worth it if large plates still nag.
6. **Profiles are decoupled, versioned, shareable data** (Printer / Resin / matched Print
   profile) — the basis of a future community library. The on-disk schema is a public contract.

## Workspace map

Pipeline vertical (`types → geo → slice → profiles → formats → core`) is **wasm-clean**:
it must keep compiling for `wasm32-unknown-unknown` so it can later run in the browser.
Only `cli`, `app` (and future `server`) are native-only.

| Crate | Responsibility | wasm-clean |
|---|---|---|
| `oni-types` | Cross-cutting value types: `Resolution`, `Mirror`, `FormatId`, `AntiAlias`, unit newtypes. (Small foundational crate — a pragmatic addition beyond the original plan list to keep the dep DAG acyclic.) | ✅ |
| `oni-geo` | `Mesh`/`Triangle`/`Aabb` (+ `Triangle::area`, `Mesh::signed_volume` — divergence-theorem volume in f64, `× sx·sy·sz` for a scaled model), STL load (binary+ASCII), `PositionedModel` (`world_triangles()` includes any realized support geometry; `scale`/`place_on_plate` take a **per-axis `Vec3`** — see the non-uniform-scale bullet), plane↔mesh intersection, the support seam (`SupportGenerator` trait + `SupportStructure`/`SupportConfig`/`SupportPoint`/`Pillar`/`Bridge`), **auto-orientation** (`orient.rs`: `best_orientation` minimizes supported-overhang area over build directions — see the Prepare/roadmap notes), mesh **health + repair** (`repair.rs`: weld-based `analyze`/`analyze_with_defects`/`repair` — non-manifold fin/membrane peel, debris-shell drop, ear-clip hole fill, defect-edge locations). | ✅ |
| `oni-slice` | `Slicer` trait + `CpuSlicer` (active-edge-table scanline fill over **per-solid triangle groups**: group 0 = the model's own mesh, filled by **winding number** (even-odd per shell on the layers crossing its flipped faces, see the fill-rule bullet under Quality invariants), with the hollow shell cut out of it; one group per support solid from `PositionedModel::support_solid_triangles()`, filled even-odd; every group **ORs** into the layer via pixel max, with per-group Z-extent culling — this is what makes overlapping support solids union instead of XOR-cancelling hollow), 8bpp `LayerBitmap`, `SliceParams`/`SlicedLayer`, RLE run primitive, streaming `SliceDriver`/`LayerSink`. `parallel` feature (rayon) is **off by default** so wasm stays clean. Per-phase `SliceTimings` (build/compute(scan:raster)/write) surfaced after each slice. **`island_scan.rs`** — print-resolution island detection riding along with the export (see the two-tier island bullet). | ✅ |
| `oni-support` | Auto-support generator (`AutoSupportGenerator`). Slices the model once, into `FineSolid` (0.05 mm pixels × 0.1 mm layers, stored as runs), which decides where supports go and answers **every** question about whether one touches the model. See "Supports never cut the model" below for the contract. Pipeline: **placement** (`place.rs`, see "Supports go where material hangs" below) → **drain-hole avoidance** (`avoid_holes`: nudge contacts off hole mouths) → **routing** (straight down, else a nearby column with the tip leaned ≤45°, else an arm to a farther one, else `unsupported`; mandatory anchors have two more fallbacks) → **X-cross bracing** (`brace.rs`, Lychee-style cross brackets; defaults tuned to the industry per user: interval 3 mm, max span 5 mm, radius 0.35 mm: pairs of pillars within `Bracing.max_span_mm` whose shared window — off feet/joints by 1 mm — is ≥2 mm and where at least one exceeds `max_unbraced_height_mm` get opposing diagonals per interval band; each pillar braces to its **2 nearest** partners (clutter cap, pair survives if either side keeps it), every strut collision-checked via `FineSolid::strut_clear` and dropped individually, brace radius capped at 0.8× the thinner pillar; deterministic, no RNG. **Always-live by design**: the pass runs at the end of `SupportSession::build` — the single funnel for Generate, transform regen, project load and every manual-edit click — so braces re-knit on any change and there is deliberately **no separate "create bracings" action** (user-approved; a button could never produce a different result). UI: Bracing toggle + Interval/Max span/Brace r in the Advanced foldout; brace count in the Generate status; bridges hashed into `scene_signature` for undo). Tessellation (`tessellate.rs`): each column is **one closed lathed surface** — base cap → flared plate foot / **short on-model skirt** (1.5×r, no geometry below the base so nothing pokes through thin walls) → body → **oblique cone reaching the contact at exactly the contact radius, then an embedded spike tapering to a point** (`TIP_APEX_R_MM` 0.02) over the tip's resolved depth → apex cap — at **24 radial segments**. **Tip-shape decision (2026-07, after "tips scar too deep")**: the old build ended the cone at `contact + dir·depth` still at the *full* contact radius + flat cap — a blunt plug whose entry hole was wider than the nominal tip radius (~0.4 mm wide, flat 0.3 mm floor at Medium defaults); now the entry mark *is* the advertised tip diameter, the buried cone snaps clean, ~6× less buried volume at Medium (round, not the old octagonal 8), tip paired to its pillar via the exact `tip.base == pillar.top` point, **no blend spheres** (a sphere overlapping the pillar tube XOR-carved hollow crescents under even-odd fill). One mesh per column/bridge/raft-piece → `supports.solids`, each a watertight manifold (asserted by `analyze(..).is_clean()` tests) sliced as its own OR-composited fill region — see the `SupportGenerator` bullet for the invariant. **Manual supports + per-support strength** (decided architecture: *manual edits are edits to the point set, never the pillar set* — routing/tessellation stay automatic so every hardening applies to manual points for free): geo owns `SupportStrength` (Light/Medium/Heavy **absolute radii table + per-class tip depth** `depth_mm()`: 0.15/0.20/0.30 — depth scales with the class so a Light tip's scar stays proportionate; `SupportConfig.contact_depth_mm` default dropped 0.3 → **0.2** for Medium parity; single source for the app's global preset *and* per-point overrides), `SupportPoint.strength: Option<SupportStrength>` + `SupportPoint.depth_mm: Option<f32>` (route resolves pillar/contact/foot radii **and depth** per point — precedence: explicit per-point depth > class depth > cfg; `SupportTip.pillar_radius_mm` + `Pillar.foot_radius_mm` + `SupportTip.depth_mm` carry the resolved values, serde-default 0 → cfg fallback for legacy projects), `SupportPointKind::Manual` (mandatory), and `SupportEdits {added, removed, overrides, depth_overrides, manual_only}` stored in the object's **local frame** (survive move/rotate/scale, persisted in projects via `ProjectObject.support_edits`). `oni_support::SupportSession` caches the expensive half (slicing + placement) per (placement, cfg) — `build(edits, drain_holes)` merges auto+manual, hole-avoids, matches removal/override markers to the **nearest point within 0.6 mm** (markers are keyed by contact position — the only stable identity across regens; matched *post*-hole-nudge = what the user clicked; removals skip `Manual` kind so the app's direct `added`-deletion is the only way to kill a manual point), then routes; `AutoSupportGenerator.generate` = session + empty edits. **Generation is backgrounded in the app** (hollow-style job queue: `SupportGenReq`/`SupportGenActive` + `support_gen_queue`, results keyed to the stable `SceneObject.id`): `run_support_gen` is a dispatcher — a warm cached session builds **synchronously** (edit-tool clicks stay instant, selection re-resolved inline), a cold/stale session queues a worker thread (voxelize + detect + route off the UI loop; one at a time; a newer request supersedes the object's queued one; heavy inputs are captured at job *start*, not enqueue, so a waiting request generates for the freshest placement + edits, and the pump reuses a session another job landed meanwhile). Apply guards: object gone → drop; placement changed mid-compute → re-enqueue with the object's live cfg; marker selection re-resolved by contact proximity. `cancel_support_gen` runs on Clear, on mesh repair (`repair_object_inner` also cancels in-flight **hollows** via the factored `cancel_hollow` — a result computed from the pre-repair mesh must never land), and from the panel's Cancel button (which re-seats the lift if nothing landed). Lift semantics at dispatch: old supports are dropped only when the lift *changes* (they'd draw/slice at the wrong height for the whole run); an unchanged lift keeps them visible until the replacement lands. `slice()` refuses while support/hollow jobs are pending (the export would silently miss them — a failed print, not a slower one), and `scene_settled` waits for the queue so a whole Generate stays one undo step. `manual_only` drops the auto layer (set when hand-supporting a never-generated object; Generate always re-enables auto). App UI: the Prepare stage's **Supports tool** (Auto | Raft | Edit sub-mode pills — see "Workflow stages"); the Edit pill activates the manual tool (structurally exclusive with the drain tool via `PrepareTool`; Esc exits, Del removes): click surface = add (`place_strength` "Place as" combo, Default = global), **hover/click a whole pillar to select it** — `pick_support_column` ray-tests the per-tip column solids (the tessellation **ordering contract**: `solids[i] ↔ tips[i]`, a degenerate column stays as an *empty* mesh at its index so indices never shift; trailing bridge/raft solids aren't pickable), the hovered column tints **blue** (`COLOR_SUPPORT_HOVER`, pointer becomes a hand) and the selected one **deeper blue** (`COLOR_SUPPORT_SELECTED`, selected wins over hover) via per-solid colors in `add_supports_to_scene`; tip contact markers stay clickable too (ray-vs-contact ≤ `SUPPORT_PICK_MM`; unplaceable points are no longer clicked here — they're anchored via the attention-ball "Add support here" / step-1.5 ball-click), everything occlusion-guarded by `ray_mesh_hit` over `edit_pick_tris` (the selected object's world triangles, **cached by `rebuild` while editing** so per-frame hover doesn't re-transform the mesh; hover fires a rebuild only when the hovered index *changes* — a lightweight recolor-only scene refresh is the noted follow-up if that ever feels heavy); a column-body hit beats add-on-surface, so clicking an existing pillar never spawns a new support; selected card = strength combo + **Tip depth** DragValue (shows the resolved value; editing creates a per-support override — manual points carry both in their `added` entry, auto points get positional `overrides`/`depth_overrides` entries — with a ↺ back to the class/global default per the app-wide reset convention) + Remove; the global **Tip depth** lives in Supports ▸ Advanced (clamped 0.05–1.0; `apply_strength` copies the class depth into cfg and the preset label match includes it); markers = teal crosses, amber when selected, drawn only while editing; selection re-resolved by contact proximity after each regen; edits hashed into `scene_signature` so undo covers them. **Roadmap**: Phase 2 *adaptive* tip penetration (auto-varying by surface curvature/feature — the preset/per-point depth controls landed 2026-07), Phase 3 feathering, Phase 4 force/suction-aware density + a precision slider (`SupportConfig.route_around_steps` is the first dial). Remaining: multi-object collision awareness, dragging existing tips. Implements geo's `SupportGenerator`. | ✅ |
| `oni-profiles` | `ProfileMeta`, `PrinterProfile`/`ResinProfile`/`PrintProfile`, `PrintSettings`, `ProfileRegistry`, import/export, bundled Elegoo profiles. | ✅ |
| `oni-formats` | `FormatWriter` trait, `PrintArtifactMeta`, `GooWriter`, `SvgWriter`, registry. | ✅ |
| `oni-scene` | **The document, headless** (2026-11): objects on the plate, the `Command`s that edit them, undo/redo with transactions, unsaved-change tracking, and the background work their built geometry needs, as data. No UI, no threads. The desktop app is built on this. See "The scene crate" below. | ✅ |
| `oni-core` | `SliceJob` façade tying geo→slice→formats; progress/cancel. | ✅ |
| `oni-project` | `.oni` (3MF/OPC ZIP) project read/write: meshes + `<build>` transforms + an `onislicer.json` metadata part. zip+roxmltree+serde_json. | ❌ (native; not in wasm gate) |
| `oni-cli` | `oni slice model.stl --printer <id> -o out.goo`; `oni inspect file.goo [--compare other.goo]` (see "Inspecting `.goo` files"). | ❌ |
| `oni-gui` | **The desktop app** (2026-11), on `oni-scene`. Binary `onislicer`, `make app`. See "The new app" below. | ❌ |

**The first app is gone** (`oni-app`, removed 2026-12-23, user decision; it is in the git
history). Notes below that name `SceneObject`, `Settings`, `PrepareTool`, `App::print_estimate`,
the Manage window or `modal_overlay` describe how *it* was built: read them for the reasons, not
as a map of today's code. Its settings file (`app.ron`) is neither read nor deleted; the app
keeps its own in `studio.ron` beside it.

## The downward-only dependency rule (enforced)

Dependencies point **down the table only**: `app/cli → core → {formats, profiles, support, hollow, slice, geo} → types`
(and `support → {slice, geo}`, `hollow → {slice, geo}`, `scene → {profiles, support, hollow, slice, geo}`, `project → scene`).
Never let a native-only dep (tokio, winit, wgpu, rfd, …) leak into a wasm-clean crate.
CI runs `cargo build --target wasm32-unknown-unknown` over the wasm-clean crates on every PR
(`make build-wasm`) — if that breaks, you introduced a forbidden dependency.

## The scene crate (`oni-scene`, 2026-11)

The start of the app rewrite: everything about the document that needs no window, so it can be
tested and reused. Rules it holds so that no front end has to:

- **Every edit is a `Command`** through `Editor::apply`: validated before anything changes, a
  no-op leaves no undo step, a failure changes nothing. A drag wraps its per-frame commands in
  `begin` / `commit` (or `cancel`) and is one undo step.
- **Authored vs built state.** Authored: mesh, placement, hollow wall, infill, drain holes, support
  settings and edits, "supports on". Built: the hollow shell and the support structure, each stored
  with what it was built from. A build that no longer matches is never returned
  (`Object::hollow_shell`), never edited in place.
- **Background work is data.** `Editor::take_work()` returns `Work` values that carry their inputs;
  the host runs `Work::run()` on any thread and passes the result to `Editor::deliver()`, which
  applies it or reports `Delivery::Stale`. Nothing is handed out twice, nothing during an open
  transaction. `Work::is_quick()` marks a re-route on a warm detection session (run it inline).
  `is_settled()` is the "safe to slice" test.
- **Stamps, not hashes.** Each change takes a fresh `Stamp` from a counter that undo never rewinds,
  so "is this result for the state I have" and "does the scene differ from the saved one" are
  plain comparisons, also after undo-then-edit. Object ids come from the same kind of counter and
  are never reused.
- **Objects are addressed by `ObjectId`**, never by list index. Selection is an id.
- **Supports follow a slide or a Z spin** (rigidly moved, normals included); a tilt, a scale or a
  height change drops them and owes a new generation. The object stays on its lift meanwhile.
- **A through-wall drain's depth is derived** from the wall and the scale when it is used
  (`DrainDepth::ThroughWall`), never stored, so it cannot go stale.
- **Replacing the mesh (repair) keeps intent**: hollowing and supports are rebuilt for the new mesh.

Differences from the old app's behaviour, on purpose: the lift is kept while supports regenerate
after a tilt (the old app dropped the model to the plate and lifted it again); a height change
regenerates supports (the old app moved the pillars off the plate with the model); repair no
longer discards hollowing and supports.

- **Checks are work too, and islands are measured at print resolution.** Once an object's builds
  have landed, `take_work` hands out `Work::Voids` (resin traps, suction cups) and, when a
  `PrintGrid` is set (`Editor::set_print_grid`: pixel pitch, layer height, plate origin),
  `Work::Islands`: the object sliced on the printer's own pixel grid, **cropped to the object** and
  aligned to the panel's pixels, through the same `IslandScanner` the export uses. That makes the
  authoritative scan the interactive one; the coarse voxel islands only stand in while no grid is
  known (`IslandReport::print_resolution` says which). Results are kept with the `PrintKey` they
  were made for (`Object::print_key`, built from the object on demand), so a finding for a state
  that has moved on is never returned and nothing has to clear it. Automatic by default
  (`set_auto_check(false)` + `request_check()` for on-demand). `is_checked()` = the whole plate
  has been checked as it stands. Per object: one object resting on another is not seen as
  grounded by it; the export-time scan of the composited plate remains the final word.
- **Loading and saving go through `ObjectRecord`** (`Scene::records`, `Editor::load`), plain data
  with no file format in it. `oni-project` maps records to and from the project file
  (`scene_records`, `project_objects`). Stored supports appear at once (solids re-realized); the
  hollow shell comes back as ordinary work. `load` forces values into range. Project files gained
  `DrainHoleData::through_wall` (absent = a literal length, as before).

- **Supports remember their layer height** (`SupportBuild::layer_um`, `SupportData::layer_height_um`
  in the file, absent = unknown and nothing is claimed). `Editor::supports_for_other_layers` compares
  it with the plate's. They are never remade by themselves: the user may have checked them already.
- **Repair and auto-orient are requested work** (`Editor::repair_work`, `orient_work`): computed
  off the UI thread, mesh analysis included, and delivered as one undo step each. A result for an
  object edited in the meantime is dropped. Both were synchronous in the old app.
- **`Editor::arrange(plate)` packs by real footprints** (mesh plus supports and raft), in rows,
  deepest first, `ARRANGE_GAP_MM` apart, centred, one undo step, and reports whether everything
  fits. Locked objects stay put. (The old app spread objects over a fixed grid of equal cells,
  whatever their size.)
- **`Work::run_unless(&cancelled)`** lets a host abandon a check the moment its object changes or a
  slice starts; other work ignores the flag.

- **The print job is three choices: printer, resin, layer height** (`PrintJob`, `Editor::set_printer`
  / `set_resin` / `set_layer_height`). The settings are found from them, never picked, and
  `resolved_job(&registry)` returns them with their origin (`ResolvedJob::origin`, `needs_test`).
  Changing the job is not an undo step but does count as an unsaved change. It also sets the island
  scan's `PrintGrid`. **A printer switch may change the settings in use, but never silently**
  (decided 2026-11, user): `JobChange::notice` carries the sentence for the status line, and the
  origin is always available for display. The layer height is kept across switches; when the resin
  has no settings at it, the nearest is used and reported.

- **Build plates** (2026-11-17, user: "a known paradigm", Bambu/Orca style). `Scene::plates()` is
  never empty; `PlateId` follows the `ObjectId` rules; every `Object` is on one plate and its
  placement is relative to it. `Command::AddPlate` / `RemovePlate` (takes its objects, the last
  plate stays) / `MoveToPlate` are undoable; `Editor::add_plate()` also switches to the new
  plate. The **current plate** (`Editor::plate`, `set_plate`) is editor state like the
  selection: in undo snapshots, never an edit; selecting an object on another plate switches to
  it, switching drops a selection that is not on it. New objects and `arrange` use the current
  plate. **One printer and format per project; resin and layer height per plate** (user,
  2026-11-17): `job()` is the current plate's, `job_of(plate)` any plate's; `set_printer` /
  `set_format` change every plate, `set_resin` / `set_layer_height` the current one; a new plate
  copies the current plate's job. Each plate has its own `PrintGrid`, so islands are scanned at
  their plate's layer height. Jobs and grids of plates an undo removed are kept, so redo finds
  them. Records carry the plate's position (`ObjectRecord::plate`); `load_plates(n, records)` +
  `load_jobs(reg, jobs)` restore them (`MAX_PLATES` = 64). `is_settled` / `is_checked` still
  cover every plate.

- **Contracts from the full review of 2026-12-23**, each with a test:
  - **Work never takes the app down.** `Work::run` catches a panic and delivers a failure
    (`Delivery::HollowFailed`, `RequestFailed`, a failed `Voids` report); a slice or file thread
    that dies counts as a failure too. Nothing waits forever.
  - **An analysis grid's cell is a whole number of micrometers** (`oni_slice::whole_um_cell`,
    rounded up). Layer heights are whole micrometers, so a fractional cell made the voxel
    layers drift from the slices they came from, by up to 0.2 mm at the top. Hollowing, support collision and
    the pre-flight all go through it.
  - **`Editor::add_plate` can fail**: `MAX_PLATES` holds for editing as it does for loading.
  - **A save or an open belongs to the document it started on** (`App::document`). A save that
    lands after New names nothing; edits made while a project opens are asked about.
  - **A drag on a panel value is one undo step** (`panels::push_edit` opens a transaction while
    the button is down). One command per frame used to push everything else out of the history.
  - **Nothing in a result may follow hash order.** Ties in the repair and in
    `winding_faults` go to the earlier face in the mesh.
  - **A window sliced for the screen is wider than what it shows by the compensation's reach**
    (`layers::compensation_px`).
  - **CTB offsets are 32 bits**: a file past 4 GB is refused (`FormatError::TooLarge`), never
    written with wrapped offsets. `ctb_common.rs` holds what the two CTB writers share.
  - **Surface nets keeps two layers of cells**, not the grid: the same triangles in the same
    order (`two_layers_of_cells_give_the_same_surface`), up to a gigabyte less memory.

## Key traits & contracts

- `Slicer::slice_layer(&model, z_index, &params) -> SlicedLayer` — one layer; the driver owns parallelism.
- `LayerSink<T>::push(T)`: streaming consumer of prepared layers, in order.
- `FormatWriter::{begin, encoder, write_encoded, finish}`: streaming encoder, bounded memory.
  `encoder` is a plain function of the layer, so it runs on every core.
- `PrintArtifactMeta` — shared intermediate (`PrinterProfile` + `PrintSettings` + resolution + previews).
- `SupportGenerator::generate(...)` — implemented by `oni-support::AutoSupportGenerator`.
  Supports realize into **`SupportStructure.solids: Vec<Mesh>`** — one **closed, self-overlap-free
  solid per piece** (a support column, a raft slab/wall bar, a brace), inserted between layout and
  slicing. **THE INVARIANT (learned the hard way — pillars printed with hollow crescents):** the
  slicer fills by even-odd crossings, so overlapping geometry in ONE fill region **XOR-cancels into
  voids**, it does not union. Therefore `PositionedModel::slice_groups()` gives the slicer the
  model+hollow-shell as group 0 and **each support solid as its own group**; `CpuSlicer` rasterizes
  every group independently and **ORs** them (pixel max, like `MultiSlicer` across objects). That is
  what lets a tip legally penetrate the model, feet stand inside the raft, wall bars cross, and a
  future brace lean through a pillar — all union into solid material. Never merge support solids
  into one soup for slicing, and never emit a solid that overlaps *itself* (each mesh in `solids`
  must stay a watertight manifold — tests assert `analyze(..).is_clean()` per solid).
  `world_triangles()` still concatenates everything for viewport/AABB/picking. **Support + raft
  settings are per-object properties** (`SceneObject.support_cfg: SupportConfig` — decided after a
  real bug: the settings used to live in one app-global config that was never saved, so re-Generate
  after load produced vastly different supports than the file loaded with). The Supports/Raft
  panels edit the **selected object's** config (local-copy + write-back in
  `supports_auto_view`/`raft_view`; the Density/Strength preset combos hold **no state at all** —
  their label is **derived each frame from the object's config** (the preset whose numbers match,
  else "Custom"), so they can never disagree with Advanced, follow the selected object, and restore
  from a saved project for free — a fix for "presets aren't saved": the *numbers* are what
  persists); **every** generation path — the Generate
  button, transform auto-regen, manual-edit regen — reads `objects[idx].support_cfg`, so each
  object on the plate can be supported differently and a regen always applies the object's own live
  settings. Two configs persist per object, deliberately distinct: `ProjectObject.support_cfg` =
  the **live** settings (saved even with no supports generated; `#[serde(default)]`, older files
  fall back to the as-built config, then defaults) and `SupportData.config` = the **as-built**
  snapshot (`support_cfg_used`, may lag live edits) that realizes the stored structure exactly on
  load. **Persisted** as the **resolved set** (`ProjectObject.support: Option<SupportData>` = the
  routed `SupportStructure` — points/tips/pillars/bridges/raft — **plus** that as-built config);
  the realized solids are **not** stored (`SupportStructure.solids` is `#[serde(skip)]`) and are
  **rebuilt immediately on load** via `oni_support::realize` (tessellate + raft → `Vec<Mesh>`,
  deterministic — exact, 3MF stays interop-clean). This is the editable substrate the manual-support
  feature plugs into (each pillar/point is a stored entity; manual edits extend the same struct).
- **Orbit pivots on the selected object** (`Settings.orbit_around_selection`, default **on**, 2026-08,
  user). The camera is an orbit rig about `Camera::target`, which `frame` parks at the middle of the
  build volume — so dragging swung an off-centre object *around the plate* instead of circling it.
  **Not a regression** (`viewport.rs` predates all of this; `focus_attention` is the only thing that
  has ever moved `target`), just the original behaviour finally being wrong for the job once you are
  inspecting one part rather than laying out a plate.
  **The pivot is not implemented by moving `target` onto the object**, which is the obvious approach
  and is wrong twice over: it re-aims the camera (the object snaps to screen centre) and it throws
  away any pan the moment a drag starts. Instead the **whole rig rotates about the pivot** — `target`
  is swung around it by exactly the rotation the eye just took, so the pivot stays nailed to its pixel
  and the scene revolves around it. With nothing selected the pivot *is* `target`, making it a literal
  no-op, and it is suppressed in the simulator (there the subject is the plate, not an object).
  That rotation is `orbit_rotation`, factored out precisely because it is easy to get wrong: pitch
  turns about `(-sin yaw, cos yaw, 0)` and, under `eye_dir`'s convention, **increasing pitch is a
  negative rotation about it**. A flipped sign passes every horizontal drag and fails only on vertical
  ones, so `orbit_rotation_matches_the_eye` exercises both axes across several starting angles, and
  `orbiting_a_pivot_keeps_it_fixed` asserts the property that actually matters — eye and target stay
  equidistant from the pivot and subtend a constant angle at it, i.e. they move as one rigid body.
  It takes the **post-clamp** angles, so a pitch drag that hit the ±1.4 limit rotates by what was
  applied rather than what was requested.
- **Tips bury along the surface normal, not their own axis** (`SupportTip.normal` /
  `SupportPoint.normal`, 2026-08, user — from a screenshot of an auto-supported sphere). The spike
  used to embed along `contact − base`, making the advertised `depth_mm` a **vertical** measurement.
  But what holds a tip in is the wedge of material between the buried spike and the nearby surface,
  and that is a **perpendicular** distance: on a face θ off horizontal, axis-aligned burying reaches
  only `depth · cos θ`, so a 45° face keeps 71% of its grip and a 60° face 50%. On a curved underside
  the steepest faces are the outer ones — exactly the tips a sweeping peel front loads hardest.
  Now `bury_dir` follows the contact's inward normal when known. It is also the *shortest* path to a
  given bite, so it displaces the least material, leaves a round dimple instead of an elongated
  gouge, and is the direction least likely to punch out through a thin wall.
  **The normal is exact**: `place.rs` moves each contact onto the nearest downward triangle and takes
  its normal. An **island** anchor on a face steeper than 45° keeps the axis fallback: at a sharp tip
  or an edge no one face says which way is in.
  **Manual points also fall back** (documented in `session.rs`): the click knows the normal, but it
  would have to persist through `ManualSupport` in the object's local frame, with the
  inverse-transpose transform that implies — worth doing, deliberately not folded into this change.
  **Geometry:** only the apex station moves; both rings keep the tip's axis, so the buried section is
  a *sheared* frustum between parallel circles — a ruled surface that stays simple at any lean, where
  rotating the apex ring would twist the strip. Guarded, not clamped: a normal pointing away from the
  tip's own direction is incoherent and falls back, but lean beyond that is left alone, since
  clamping would quietly reintroduce the shortfall this exists to remove.
  `a_sphere_gets_angled_burying_that_still_tessellates_cleanly` pins
  the angled bury at two spacings, along with the invariant that every tip keeps a normal through
  place → hole-avoid → route, and that each sheared column is still one clean manifold.
  A test-methodology trap worth remembering: the first version measured bury depth as the max
  projection over *all* column vertices, which the 0.3 mm contact ring's rim dominates — it read
  0.212 either way and hid the whole effect. Measure at the apex.
- **Supports never cut the model** (2026-12, owner; pinned by
  `oni-support/tests/nothing_cuts_the_model.rs`, which slices the finished solids against the
  model). Pillars were always sound; the damage was at the tips, because the coarse grid read a
  cell of the supported slope as a landing and straight tips were never checked at all.
  - **Every part is checked on `FineSolid` before it is accepted**: tip cone, pillar body, plate
    foot (shrunk to fit), braces. The one part that is not is the on-model skirt (1.5 × r, 0.6 mm
    high), which may touch a wall right beside its landing.
  - **Contacts are on the sliced underside by construction**, then moved onto the exact face. A
    crease (under `MIN_GAP_MM` 0.3 mm above other surface) gets none, unless it is an island.
  - **A stub** (tip with no pillar) needs a real gap of `MIN_GAP_MM` and keeps a full tip's taper.
  - **A tip or an embedded base uses at most 60% of the wall it enters.** An explicit per-support
    depth is the user's and is not held back.
  - **Mandatory anchors** with no clean route retry with a Light body, then stand straight down on
    the model and may graze what is beside them. The axis is clear even then.
  - **Supports on the model are off by default** (`allow_on_model`, 2026-12-23, owner: hardly ever
    wanted). What cannot be reached from the plate is reported, islands and hand-placed points
    included. The exception is a contact on a cavity wall (`SupportPoint::internal`): its support
    stands on the cavity floor whatever the setting, since there is no plate to reach in there.
    Settings saved in a project keep their own value.
  - Slicing for detection uses all cores under the `parallel` feature (`oni-gui` turns it on);
    the result is identical without it.
- **Supports go where material hangs** (`oni-support/src/place.rs`, 2026-12-23, owner: auto-supports
  were "not very smart"). One walk up the layers; every pixel with nothing below it is fresh, and its
  *reach* is the way through the layer to material that is held. A support goes in where the reach
  passes the limit, farthest first, and nowhere else. Contracts:
  - **Limits come from the spacing setting**: 1.0 × from a support, 0.35 × from the printed part. So a
    fold under about 1 mm (Normal) gets no support. This is where most supports on sculpts used to go.
  - **Slopes earn reach back per layer** (`SETTLE` 0.7): density falls from 1 at 20° to about half at
    44°, and past the overhang angle only edges that start in mid-air get supports. Do not raise it
    to 1.0: slopes just inside the angle then get next to nothing (72 mm² per support, measured).
  - **Every loose piece gets its anchor**, at 0.05 mm, whatever is near it. A piece only touching the
    layer below side by side is an overhang, not an island.
  - **Pieces thinner than a layer here are looked for at the print's own layer height**
    (`flakes.rs`, `SupportSession::for_print`, 2026-12-23): the 0.1 mm layers hide a piece that starts
    loose and joins up within one. Same size threshold as the app's island check, so every island listed
    there is either held or reported as unreachable. The layer height is part of what a cached session
    is valid for. Costs one more slicing pass (Sukuna, 3 M triangles at 20 µm: 11 s to 55 s).
    Hollow Sukuna 21 to 9 islands, eight dragon poses at 50 µm 17 to 5; all that are left are reported as
    unreachable.
  - **The spot is chosen with its support**: candidates within 0.6 × spacing, the first that
    `route::reachable` accepts (the very check routing makes). Only when none is, the point is kept
    and reported.
  - Infill never gets supports of its own. Deterministic, sequential, no RNG.
  - Measured, old to new: dragon over 8 poses 1384 to 496 supports, 154 to 24 unreachable, 33 to 21
    islands at print resolution; a plain 30 mm slab the same or slightly more at every slope up to
    40° (before the print-layer search was added).
  - **Arms** (`route.rs` `arm_landing`, 2026-12-23, owner): where the model fills everything within a
    leaned tip (3.75 mm), a full-width strut behind the usual tip cone (`SupportTip::cone_mm`) reaches a
    column up to 20 mm away, at 45° or steeper and 0.15 mm clear of the model. Arm, column and foot
    thicken with the cube root of the reach, which keeps the bend at the joint no weaker than the longest
    leaned tip: do not drop that to save resin. A plain support anywhere in the candidate ring beats an
    arm. Sukuna: 135 to 34 unreachable with 104 arms.
  - **Arms share columns** (`best_join`): from the top down, an arm ends on a column that already
    stands (another arm's or a plain support's) when that takes less resin than its own. The column
    grows to carry the sum of the bends, at most 2 × a plain one, and is checked again at that size. A
    column whose strength the user set is never thickened. Shared columns run on past the topmost
    joint, so every arm starts inside at full width. `tip.base` is then on the column's axis, not at a
    pillar top: use `SupportStructure::pillar_under`. Sukuna: 81 of 104 arms share, support resin 26 ml
    without arms, 52 with, 44 shared.
  - **A marked side is supported like any other** (owner, 2026-12-24: a mark on the face beats a failed
    print). `SupportConfig::skip_marked_side`, off by default, leaves that side to the user: automatic
    contacts there, islands included, are reported instead. A hand-placed support takes the spots
    within 0.6 × spacing off that list.
  - **Blocked areas** (`oni-geo/src/blocked.rs`, `Command::SetBlockedAreas`, 2026-12-30): balls around
    clicked spots, stored in the mesh's frame, so they follow every move, scale, copy and mirror. No
    automatic contact and no foot on the model in one; contacts beside it are preferred, and what only
    a blocked spot could hold is reported, islands included. Hand-placed supports go anywhere.
    - Faces turned more than 120° away from the middle are not in it (the back of a thin wall), nor is
      a cavity wall.
    - They are not part of `SupportEdits`: clearing supports keeps them, they are about the model.
    - Changing them reuses the slices of a session (`SupportSession::blocking`) and chooses the contacts
      again; which spots can be reached is remembered (`place::Reached`). On 3 M triangles about 3 s
      instead of 36 s. With none blocked the result is exactly what it was before.
    - 0.3.1 and older ignore them in a project (the supports saved with it stay as they are).
  - **Sizes follow the pull** (`load.rs`, `route.rs` `fit_to_pull`, `SupportConfig::size_by_pull`, on by
    default, 2026-12-24). Each layer pulls with 0.044 N/mm² of cured area on the piece it belongs to; the
    supports that piece has at that height share it like a bolt group, so what hangs out past them loads
    the near side more. A piece standing on the plate loads none. Each support keeps its highest pull.
    - A contact is good for half of what tears it (25 N/mm² before post-curing): 0.88 N at 0.15 mm
      radius. Pulled harder it grows, up to a Heavy contact, and deeper with it. What leans is as thick as
      pull × reach asks (never below plain, and at least half a safe pull is assumed).
    - Still too weak: `SupportTip::overloaded`, listed under Issues as "likely too weak". Supports with a
      strength the user set are never resized, but are checked too.
    - **The constants are estimates** from one published measurement on another film and from resin
      datasheets, not from this printer. Not counted: suction (cups have their own check), lift speed,
      the tilt release. Change them only on print evidence.
    - Measured: Sukuna 73 of 380 supports over a safe pull (at most 1.9 ×) to none by more than 10%,
      support resin 44 to 35 ml because lightly pulled arms are thinner.
- **Internal supports are a toggle, on by default** (`SupportConfig.support_internal`, 2026-07, user).
  Placement sees the **hollow shell** — and the shell is
  wound **inward** (verified: our real shells report a negative `signed_volume` against the outer
  mesh's positive one), so the cavity roof presents as a downward face. A hollowed model therefore
  grows a full forest of pillars sealed inside it. Measured on a hollow 30 mm box: **81 of 81** tips
  internal, standing on the cavity floor and reaching the roof.
  **On by default because it is structurally right** — the roof is a genuine unsupported span, and
  this is what Lychee does too. The toggle exists because the trade is real and the user's call: an
  internal pillar can *never* be removed, it puts cured resin exactly where hollowing took it out,
  and it is plainly visible through a clear resin. Same shape as `allow_on_model`, which is off by default.
  **Only overhang *faces* are filtered**, never islands: a detached blob inside the cavity is
  material that will drop into the vat, so it is anchored regardless of this setting.
  `PositionedModel::outer_world_triangles()` (public, mesh only — the surface a tool can physically
  reach) is the geometry source when it's off; the container-level `#[serde(default)]` on
  `SupportConfig` means saved projects inherit `true` with no migration.
  **Surfaced in the pre-flight, because nothing detects it.** A bare cavity roof stays attached to
  its walls, so it is neither an island nor a reported overhang — no check will ever flag it. Both
  pre-flight readouts (Prepare ▸ Pre-flight overview and Export ▸ Pre-flight) therefore carry an
  explicit amber line counting hollow objects with the toggle off, and the Prepare one says outright
  that nothing above detects it. It is deliberately **not** a browsable topic (topics are findings
  with positions) and deliberately **not** a Slice-gate modal — it's a setting the user chose, and
  nagging on every slice is the failure mode the trap modal already flirts with.
  **The app hands the hollow and infill to the generator** (`SupportWork::model`). From 2026-11-14 to
  2026-12-23 it did not, so this setting did nothing. Supports wait for the shell, and are made again
  when the hollow or its infill changes (`SupportInputs`).
  **Infill does not interfere** (measured, since the collision model (`FineSolid`) slices the model and so
  now sees lattice struts as solid): with infill on, the same box still placed all 81 internal tips —
  one pillar merely landed on a strut instead of the floor.
- **Rafts + elevation.** Elevation is a *support-generation* setting: Generate lifts the object by
  `SupportConfig.lift_mm` (default 5 mm, 0 = flat) via `SceneObject.support_lift_mm`, folded into
  `positioned()`'s Z so the model floats consistently in view + slice (pillars route down to z=0).
  Reset to 0 on clear / stale-drop. The **raft** (`SupportConfig.raft: Option<Raft>`, default None) is
  built in `oni-support/src/raft.rs` from the plate-anchored pillar bases and appended to
  **`supports.solids` as one closed solid per piece** — slab, each perimeter/grid/Voronoi wall bar —
  so bars crossing at junctions and pillar feet standing in the slab OR at slice time instead of
  XOR-carving (so it slices + 3D-draws for free; rebuilt on every Generate and on load via
  `realize`). Footprint
  **The web (`RaftStyle::Voronoi`) is a Delaunay truss over the pillar feet** (2026-07, user, from a
  Lychee reference shot: *"the placement of the pillars on the intersections seems very neat and
  smart"*). It used to scatter jittered seeds, take their Delaunay, and draw the **Voronoi cell walls**
  between circumcenters — organic, but with no relationship to where the pillars stood, so a foot
  landed wherever it happened to fall along a wall. It now draws the **Delaunay edges of the bases
  themselves**, which is the dual of that: every bar is a direct strut between two feet (shortest load
  path) and every foot is a node where several bars meet. The old build could not have satisfied this
  even in principle — a circumcenter is equidistant from its seeds, so a wall never passes through one.
  Nodes come from three sources in priority order: **pillar bases** (never moved or filtered — the
  point of the exercise); **boundary samples** along the bar-clip outline at `cell_mm` spacing, without
  which the triangulation spans only the hull of the feet and leaves the margin ring bare between the
  outermost bars and the rim; and **gap fill** (jittered seeds kept only where nothing is already
  within `0.75 · cell`), so a sparsely supported plate still gets a braced web while dense clusters are
  left alone. Everything after the bases is admitted only if clear of what's there — coincident nodes
  give the triangulation degenerate circumcircles. Edges joining two boundary samples are dropped: they
  run along the outline, exactly where the rim band already stands. The enum variant keeps the name
  `Voronoi` for serde stability on saved projects; `cell_mm` no longer means seed spacing for this
  style and its tooltip says so. `web_segments` is split out from `web` so the property that matters is
  asserted on centrelines rather than reverse-engineered from tessellated meshes
  (`web_bars_meet_at_every_pillar_foot` requires ≥3 bars at each foot).
  **Default thickness is ~15 layers, not 43** (2026-07, same reference): `thickness_mm` 1.5 → **0.55**
  (≈16 layers at 35 µm, ≈11 at 50 µm). A raft only has to survive the scrape and hold the bottom layers
  down; the rest is resin, print time and peel force on a part that gets thrown away. The rim geometry
  is **proportional to the slab, not absolute**, so it had to move with it: `edge_height_mm` 0.4 → 0.15
  and `bevel_width_mm` 2.0 → **0.3** (user-picked, over an intermediate 0.8) keep a real scoop-under
  edge: 0.4/2.0 against a 0.55 slab would have flattened the ramp to about **4°**, a shelf rather than
  an edge. At 0.3 it is a short, steep (~53°) chamfer — still the thin outer lip a scraper wedges
  under, with far less flat apron than a long shallow ramp.
  `lip_height_mm` 1.5 → 0.6 keeps the Lip rim in proportion. `margin_mm` stays 3.0 (the bevel
  budget `bevel ≤ margin − 0.55` is still satisfied with room to spare).
  `default_raft_is_about_fifteen_layers_at_35um` pins the height **as a layer count** — the unit the
  comparison was actually made in — and bounds the ramp angle **from below only**. The first cut
  bounded it 20–40°, which failed the moment the bevel was deliberately narrowed: the real failure is
  the rim staying absolute while the slab shrinks and flattening into a shelf, so an upper bound just
  pins one taste in defaults as a rule. It also asserts the default stays above `MIN_BEVEL_MM`, or the
  rim would silently fall through to the legacy square edge.
  **Narrowing the bevel exposed a latent Lip-rim bug** (caught by `every_style_builds_a_slab`, which
  asserts nothing full-height stands at the outline). `perimeter_wall` centres its bar on the line it
  is given, and the Lip rim was placed on `slope_end` — correct only while the bevel was wider than
  half the wall. At bevel 0.3 against a 0.8 wall the rim straddled the outline and planted a
  full-height wall on the thin scoop-under edge, the one place it must never be. `Bevel` now carries
  a dedicated `rim` line at `at(bevel + wall/2)`, so the wall's **outer face** lands on the slope end
  and the whole rim sits on full-thickness slab at any bevel width. A related trap was fixed
  in passing: `every_style_builds_a_slab` asserted `mx.z >= 1.4`, a literal silently pinned to the
  then-current default, so a deliberate retune read as a regression; it now derives the expectation
  from the config.
  Footprint
  covers all bases + margin (default **3.0** — the bevel's budget, see below) via **Hull**
  (**32**-point rings→convex-hull = Minkowski rounded offset, chord error ~0.015 mm; the old 8
  printed visibly faceted arcs) or **Rectangle** (bbox); styles **Solid / Grid / Lip / Voronoi**
  (the last is the Bowyer–Watson Delaunay **truss over the pillar feet** described just above,
  clipped to the footprint, falling back to a grid if the node set degenerates). Sparse patterns
  rely on the existing per-pillar feet as coverage pads.
  **Beveled scoop-under rim (2026-07, user-picked over top-chamfer/cupped-lip):** the outline stays a
  thin edge (`Raft.edge_height_mm`, default 0.4) and the top slopes up to full thickness over
  `Raft.bevel_width_mm` (default 2.0 → ~29° ramp, the commercial removal edge; both fields
  **per-field `#[serde(default)]` → 0.0 = bevel off**, so pre-bevel projects realize their exact
  square-edge geometry — a container default would silently re-shape saved rafts). Geometry
  decisions: **Solid/Lip bake the bevel into one lofted genus-0 slab** (`extrude_beveled` — a
  separate rim band would only *touch* the slab face-to-face, a hairline-seam risk between even-odd
  regions); **Grid/Voronoi get a genus-1 annular band** (`bevel_band`, five quad strips, no caps —
  a slice of it is two nested contours) with a 0.5 mm full-thickness **plateau** whose midline the
  interior bars are re-clipped to, so full-height bar ends terminate *inside* full-height band
  material (volume overlap, never poking through the slope); the Lip rim bars move to the slope-end
  line and embed 0.3 mm into the slab top. **Insets come from a parametric `FootprintFamily`**
  (per-vertex generator = base + unit ring direction; `at(w)` shrinks the ring radius), giving
  every inset **exact 1:1 vertex correspondence** with the outline — chosen after a miter-offset
  inset provably degenerates once `w` exceeds the corner-arc radius (= margin), which silently
  halved the default bevel and let bars poke through the slope. Bevel too wide for the footprint →
  halve up to twice, else fall back to the square edge (never panic, never a dirty mesh); pillar
  feet stay clear of the slope region because `bevel ≤ margin − 0.55` at defaults. UI: a Raft
  sub-section in the Supports tab, with Edge/Bevel rows shown for every style.
- **Hollow walls were half a voxel thin, fixed 2026-11-15.** The chamfer distance counts from
  voxel centre to voxel centre, so the first voxel inside the model reads one cell deep while
  the surface is only half a cell away. Cutting the shell at `dist = wall` made every wall
  `wall - cell/2`: 1.75 mm for 2 mm asked (12.5% at four voxels per wall), exactly so on a cube.
  Found the first time the app drew a true cross-section and its area was measured. `hollow`
  now cuts at `wall + cell/2`. `the_wall_is_as_thick_as_asked` pins it: flat faces within 2%,
  a sphere 0 to 12% over on average and nowhere more than 7% under. Shells are re-derived on
  load, so existing projects get the corrected (thicker) wall the next time they open.
- **3D hollowing** (`oni-hollow`). `hollow(mesh, wall_mm) -> {shell: Option<Mesh>, under_resolved}`:
  slice-based **voxelize** (robust, like `FineSolid`, padded all 6 faces) → 3D **Borgefors chamfer**
  interior distance transform → **surface-nets** isosurface at `dist = wall` = the inner shell. The
  even-odd, winding-independent slicer carves the cavity from the nested shell with **no slicer change**;
  the outer mesh stays the exact original triangles. **Resolution is deterministic + device-independent**:
  `cell = max(wall/4, model_max_dim/400, 0.05mm)` — same input → identical geometry on every machine
  (a weaker device is only slower); thin-wall-on-huge-model warns (`under_resolved`) but proceeds. The
  shell is stored **local** on `SceneObject.hollow_shell` (so it moves/rotates/**lifts** with the object
  and is transformed by `PositionedModel::world_triangles` — distinct from world-space `supports.solids`);
  invalidated only on **scale** change (`hollow_key`, which holds the whole `[f32; 3]`; under a
  non-uniform scale the wall is carved at `wall / min(scale)` — see the per-axis-scaling bullet).
  The existing clip-plane **cap** visualizes the
  cross-section for free. UI: a Hollow section in the Prepare tab (default wall **1.9 mm**). **Persisted**
  by storing just the wall thickness per object (`ProjectObject.hollow_wall_mm`) and **re-hollowing
  deterministically on load** — the inner shell is never written to the project, keeping the 3MF model
  mesh interop-clean. Hollowing runs on a **background thread** (`HollowActive`/`hollow_queue`, polled in
  `update`; results map back via a stable `SceneObject.id` so list edits mid-compute are safe), so the
  Hollow action *and* the multi-object re-hollow on load never freeze the UI.
- **Non-uniform (per-axis) scaling** (`SceneObject.scale_pct: [f32; 3]` + `scale_locked`, 2026-07,
  user). `place_on_plate`/`PositionedModel::scale` take a **`Vec3`**; `Vec3::splat(s)` is the old
  behaviour, so uniform scaling is the equal-components case rather than a separate path. **Scale is
  applied before rotation** (unchanged), which is what makes the factors mean "the model's own
  X/Y/Z": rotating a stretched model turns the stretched shape instead of re-mapping which axis is
  stretched (test `scale_applies_in_the_models_own_frame`). **UI is the industry pattern** (Chitubox/
  Lychee): a **Size mm** row and a **Scale %** row, three fields each, with a 🔗 **link toggle** —
  size is just scale expressed through the model's own extent (`SceneObject.base_size`, cached at
  import and re-measured on repair), and both rows funnel through one `apply_scale_edit` so they can
  never disagree about what the link means. Linked, an edit becomes a **ratio** applied to all three
  axes and the *ratio* is what's clamped (hitting a bound then preserves proportions instead of
  quietly reshaping); **re-linking keeps the current proportions** rather than snapping back to
  uniform, which would silently undo deliberate work. The Scale **gizmo** follows the same lock: a
  linked drag scales all three arms (the old behaviour), an unlinked drag stretches only the arm you
  grabbed. The lock is **per object** (follows the selection) and **persisted**, defaulting to
  **locked** on legacy files — every pre-existing project was uniform by construction, so loading one
  unlocked would invite an accidental distorting drag.
  **What non-uniform scale actually breaks, and the rule that fixes it:** the hollow shell is carved
  in the model's **own** frame, so the wall stretches with the axes and no single world figure holds.
  We carve at **`wall / min(scale)`** — the thinnest direction meets the requested figure exactly and
  the others come out **over**-spec (`wall_spread()` = `max/min` = how much thicker). Erring thick is
  the safe direction: a wall thinner than asked is what blows out in the vat. Consequence with teeth:
  a **drain channel's depth is auto-derived from the wall**, so it must be sized for `wall × spread`,
  not the nominal wall, or it stops *inside* the thickened wall and the hole silently stops draining
  — both the placement path and the scale-change re-hollow in `rebuild` re-derive it. Surfaced, not
  hidden: the Wall-thickness hover gains an "at least this thick, up to ×N" line and the hollow status
  line says so, but only when the selected object is genuinely distorted. **Auto-orient** runs on the
  **scaled** mesh when the axes differ (scale precedes rotation, so the raw mesh's normals — and thus
  which faces overhang — aren't the ones on the plate; it also makes the reported areas true mm²).
  Everything downstream needed **no change**, which is the design paying off: supports voxelize the
  *positioned* world geometry, and both manual support edits and drain holes store local and restore
  through an exact `M`/`M⁻¹` pair, valid under any invertible transform. **Persistence** adds
  `scale_pct_xyz: Option<[f32;3]>` + `scale_locked` to the project's `MetaObject` while still writing
  the legacy scalar `scale_pct` (the X factor): new files stay openable by older builds (applied
  uniformly — a wrong shape they can render and re-save, not a parse failure), and old files load via
  `unwrap_or([scale_pct; 3])`. Purely additive, so the schema version stays at 2. Tests:
  `legacy_uniform_scale_loads_as_locked_per_axis`, `per_axis_scale_still_writes_the_legacy_field`.
- **X/Y size compensation** (`PrintSettings.xy_compensation_mm: [f32; 2]`, 2026-07) — cancels **UV
  light bleed**: cured resin spreads past the lit pixel, so parts print oversized and (the complaint
  users actually hit) **holes print undersized**. Negative shrinks the exposed area, positive grows it;
  **`[0.0, 0.0]` is the default and a true no-op** (returns before any work, byte-identical output).
  **Taken in millimetres, not pixels** (Chitubox makes you enter pixels) and converted per axis via
  `multi::compensation_radii` using that axis's real pitch — several bundled panels are **non-square**
  (Saturn 4 Ultra 19 × 24 µm), so the same physical offset is a different pixel count per axis; the UI
  shows the effective `±N px (±x.xxx mm)` since whole pixels are all the panel can express.
  **Lives on the resin** (bleed tracks resin/pigment/exposure), matching the "resin owns print
  settings" split; per-printer values come from `tuned_for` resins. Implemented as **grayscale**
  morphology (`LayerBitmap::compensate`: erode = local min, dilate = local max) — grayscale, not
  binary, so `AntiAlias::Grayscale` coverage shrinks smoothly instead of snapping to 0/255.
  **Applied to the composited layer** in `MultiSlicer::slice_layer`, *after* drain holes and never per
  object: `erode(A) ∪ erode(B) ⊊ erode(A ∪ B)`, so per-object erosion would carve a false seam where
  two parts touch (regression-tested); running it after the holes is deliberate, since shrinking solid
  correctly *enlarges* holes. Analysis paths deliberately pass `[0.0, 0.0]` — pre-flight (`trap.rs`),
  hollowing (`oni-hollow/voxel.rs`) and support collision (`oni-support/solid.rs`) must see true
  geometry, not an exposure correction. **Perf (measured, 94 Mpx 16K layer):** the naive per-pixel
  window cost **503 ms/layer** (≈16 min on a 2000-layer print). Fixed by exploiting the fact that
  morphology only changes pixels within `r` of a **value transition** — a part's interior is uniform —
  turning O(area·r) into ~O(perimeter·r), plus word-at-a-time blank-row rejection in `lit_bounds` and a
  contiguous row-band vertical pass instead of strided column access: **67 ms** big part / **25 ms**
  small / **0 ms disabled**. **Caveat (inherent, shared with every slicer offering this):** erosion
  deletes features thinner than 2× the radius — keep values to a few pixels.
- **Drain holes** — break resin traps/suction by cutting a channel through the wall. **Raster
  subtraction, not mesh CSG**: `PositionedModel.drain_holes: Vec<DrainHole>` (world capsule a→b + radius)
  are erased from the composited bitmap in `MultiSlicer::slice_layer` (after the OR loop, via
  `world_to_pixel` + distance-to-segment) — robust on any mesh, and one place covers preview *and*
  export. The hole cuts both the outer wall and the inner-shell rings → cavity connected out; the
  clip-cap shows it for free. **Manual placement**: the Prepare stage's Drain tool
  (`PrepareTool::Drain` — selecting it in the tool strip captures viewport clicks) — click
  the outer surface (`ray_mesh_hit` Möller–Trumbore picker) to add along the inward normal, click a
  hole to remove; **depth auto-derives** from the hollow wall so a hole always reaches the cavity (one
  knob: diameter). Stored **local** on `SceneObject.drain_holes` (follow move/rotate/scale/lift; no
  invalidation), drawn as orange ring markers, and **persisted verbatim** in the project
  (`ProjectObject.drain_holes`). UI: a Drain holes section in the Prepare tab. (Auto lowest-point
  placement + conical holes are noted follow-ups.)
- **Pre-flight checks** (`oni-slice/src/trap.rs`) — **resin traps** + **islands**, the mirror-image
  failures, from **one voxelization** of the final printable geometry. A **resin trap** is empty
  space fully enclosed by cured material (a hollow with no drain → suction/blowout); an **island** is
  cured material with no path to the plate (prints detached → falls in the vat). The grid is built
  through `MultiSlicer` (the export compositor, so hollow shell, drains **and** supports/raft are all
  reflected), padded one empty cell on all faces, shifted so the plate is at grid layer ~1. **Two
  gotchas the island path exposed (fixed):** size the grid from `full_world_aabb` (`world_triangles`
  = base + hollow + **supports/raft**), NOT `world_aabb` (base mesh only — it drops the supports, so
  grounding never sees what anchors the model → the whole model reads as one floating island); and
  up-shift the **whole** geometry via `shifted_up` (world-space `supports.solids` + `drain_holes`
  don't move with `PositionedModel::translate`, so they'd desync a cell below the model). Regression-
  tested (a pillar solid grounds a floating box; removing it flags it).
  `detect_preflight` (the one entry point) **floods empty from the boundary**, once, for traps and
  cups alike: unreached empty = a `ResinTrap`. It also finds islands **per layer** (carried-up 3×3-dilated `grounded`
  mask; each layer's ungrounded 2D solid component that isn't on the plate = one island), so
  `Island` is a **localized point** (`{ pos: Vec3 }` at the component's first-appearance layer /
  centroid — where a support tip belongs), NOT a whole floating volume: a big unsupported overhang
  yields one point at its first layer; a fully-floating object a handful at its lowest features. That
  makes each finding a discrete "missing support here" spot the camera can jump to (see the browser
  below), instead of one giant AABB that (before) engulfed the whole model. The carried-up dilation
  lets steep-but-attached features stay grounded on the coarse grid (matching the support detector's
  3×3-dilation tolerance).
  **One grid frame, two masks (2026-07 — corrects an assumption that was simply wrong).** The two
  checks used to share a single mask, justified as "islands need the supports attached, and thin
  exterior geometry can't seal a cavity, so traps are unaffected." **It can seal a cavity.** A
  heavily-supported dragon reported a resin trap standing in open air *beside* the model, drawn as a
  tall razor-thin box parallel to the pillars, its magenta marker nowhere near the mesh:
  at the 0.3 mm cell floor (a 57 mm print → 57/256 = 0.22, so the floor wins) a braced support
  forest — 1.2 mm pillars on 3 mm spacing, cross-braced every 3 mm, every surface fattened a cell by
  the over-seal rule below — rasterizes into closed walls, and the channel between two pillars becomes
  an unreachable empty region. So now: **traps flood the model-only mask** (base + hollow + drains,
  **supports/raft excluded**), **islands read the full mask** (supports attached — grounding must see
  what anchors the model). The deciding argument is *actionability*: the UI's remedy is "drain each
  magenta box" and traps gate Slice behind a modal, but you cannot drill a drain hole into the gap
  between two pillars — a trap must be a property of the **model's** geometry. Both masks share one
  frame (sizing still from `full_world_aabb`), so cell/origin/`shift_z` stay single-sourced; the extra
  pass is the *cheap* one (model triangles only, no tessellated support soup).
  **Thin-void guard (`TrapParams.min_thickness_mm`, default 0.5 mm).** Second layer, since the
  over-seal rule also bridges two *model* surfaces passing within a cell (a tail resting on a body),
  sealing a crevice that's wide open in reality. A component is dropped when it is nowhere thicker
  than the threshold — thickness from a multi-source BFS inward from the component's own surface
  (`thickness_cells`: deepest cell at `d_max` ⇒ ≈ `2·d_max−1` cells; even thicknesses read one low,
  erring toward dropping). Deliberately **physical, not a voxel count**: cells run 0.3 mm on a
  miniature to ~0.8 mm on a full plate, so a fixed "erode once" rule (≥3 cells) would silently get 3×
  more aggressive as models grow and start discarding millimetre-scale voids; in mm it means the same
  thing at every size and correctly becomes a **no-op** where one cell already exceeds it. Honest
  framing: this one is a **heuristic**, not a correctness fix — a genuinely sealed thin gap
  traps resin too, so the threshold stays well under the
  1.9 mm default hollow wall. Regression-tested both ways (a support cage around open air yields no
  trap while a real cavity in the same scene still does; the same one-cell void is dropped at a fine
  cell and kept at a coarse one).
  Traps report world AABB + centroid + volume; capped at 256³ cells (min 0.3 mm), min-volume +
  4-cell floors (and `MIN_ISLAND_CELLS`) drop specks. **THE GOTCHA
  (learned the hard way for traps):** the scanline rasterizer drops a whole row when a triangle
  diagonal's cross-section endpoint lands exactly on the row's single scan line (even crossings
  cancel); at coarse resolution that 1-row gap tunnels through a wall and a sealed cavity leaks.
  Fixed by voxelizing with **`AntiAlias::Grayscale{samples:4}`, any nonzero coverage = solid** — a
  sub-scanline dodges the degeneracy, walls stay watertight (over-sealing edge cells is the safe
  direction). **App wiring** (first app): `SceneObject.{traps,islands}` (world-space, advisory —
  not persisted, not in undo) + a `preflight_key` hash of the pre-flight geometry
  (placement/lift/hollow/drains **and the support structure**, since supports ground islands); a
  **whole-plate background job** (`preflight_job`, `run_preflight_check`/`poll_preflight`, input =
  `positioned_for_slice`) runs it off the UI thread, snapshots each object's key at start and
  **discards any result whose object changed mid-compute**. UI: a **Pre-flight checks** section in
  Prepare ▸ Hollow **and** Drain (shared `preflight_section`) with a "Check traps + islands" button;
  traps draw as **magenta** wire boxes (`add_trap_markers_to_scene`, `Scene::overlay` line channel).
  **Unified "attention points" (2026-07, user — "where are the missing supports?"):** islands
  (pre-flight) and the auto-generator's leftover **unplaceable** points (`SupportStructure.unsupported`)
  are two detection engines answering different questions (an island *will detach* — verification
  truth; an unplaceable point is *the router gave up*, often a would-sag overhang on attached
  geometry), but the user acts on both the same way — "add a support here." So the **visualization**
  unifies while the engines stay separate: `App::attention_points()` gathers `AttentionPoint {pos,
  severity, object}` — **Critical** (island) first, then **Warning** (unplaceable), dropping any
  Warning within `ATTN_DEDUP_MM` (1.5 mm) of a Critical (the common failed-anchor double-flag). They
  render as small solid balls (`solid_sphere`, `ATTN_R` 0.6 mm) in the `Scene::overlay_tris`
  channel — **depth-tested + back-face-culled** with a bright, nearly-flat, clip-less shader
  (`fs_overlay_tri`, ambient floor 0.7). Design landed over three user rounds: (1) *depth-tested*, so
  each ball is occluded by the model and reads as a **half-embedded nub** — you only see the ones on
  surfaces facing you (the first cut drew *all* balls see-through → an everything-through-the-model
  soup with no depth cue); (2) **vivid colours** — Critical `COLOR_ATTN_CRIT` bright red, Warning
  `COLOR_ATTN_WARN` bright cyan — on a near-flat marker shader so they *pop* instead of dissolving
  into the identically-shaded model (they were faded when they shared `fs_model`); (3) the **browsed**
  ball keeps the same size + embedding and only switches to a lighter "in view" tint (`*_SEL`) — no
  more see-through/enlarged (that trade-off: a browsed point on the model's far side is occluded until
  you orbit to it; `focus_attention` centres it, so orbiting reveals it). This whole system replaced
  the faint cyan wire balls **and** the depth-tested red crosses that hid inside the mesh when bunched
  (`SupportSel::Unsupported` and the cross-drawing were deleted). For the half-embedded look to hold on
  **large prints** (where the voxel cell — and thus an island centroid's distance inside the shell —
  can exceed the ball radius), each `Island.pos` is **snapped to the base-model surface in the
  pre-flight worker** (`closest_point_on_tris` over `pm.mesh`×`transform`, off the UI thread, base
  mesh only so it matches where "Add support here" attaches); Warnings are contacts, already on the
  surface, so they need no snap. **Note:** the un-placeable **count is unchanged** by any of this
  (detection/routing untouched — it's the same number the Generate status always reported); the first
  see-through cut merely made every previously-hidden one visible.
  **Browser + one-click fix** (`attention_browser_ui`, shared by `preflight_section` and
  Supports ▸ Edit): ◀ Prev / "Point i/N · severity" / Next ▶ over `selected_attention` (flat index);
  `focus_attention` re-targets the orbit camera (`cam.target = pos`, distance clamped 15–55 mm) and
  tints the browsed ball its lighter `*_SEL` "in view" colour (same size/embedding). In the Edit
  panel an **"Add support here"** button (and clicking a ball in the viewport — `support_edit_click`
  step 1.5, occlusion-gated to the visible balls) calls `add_support_at_attention`:
  snap the point to the nearest mesh surface (`closest_point_on_tris`, Ericson closest-point — island
  centroids sit *inside* the shell), push a `ManualSupport` in that object's local frame,
  `regen_after_edit`, then re-run the pre-flight so a newly-grounded island leaves the browser.
  `selected_attention` resets on new results and is clamped in `rebuild` when the list shrinks
  (rehollow, or a support just placed). Markers auto-clear in `rebuild` on `preflight_key` change. **Export gate
  (decided 2026-07, user):** Slice routes through `request_slice` → if the pre-flight is stale/unrun
  it **auto-runs** first (`pending_slice`), then `gate_or_slice` collects issues (over-height, mesh,
  traps, islands) and, if any, raises the **`preflight_gate_window` acknowledgment modal** — "Slice
  anyway" / "Cancel". Printing is **never hard-blocked** (your call), but you always see the warning
  first; a clean plate slices with no modal. Verified end-to-end: one grid finds a trap + an island
  together; a floating box is flagged, the same box on the plate is grounded, a pillar clears it.
  Suction cups are **done** (see the bullet below). Follow-up: click-a-region-to-fix.
- **Suction cups** (`trap.rs::cups_in_grid`, rewritten 2026-12-28). A pocket **nothing reaches from
  the plate side while it prints**: its newest layer lies on the film, so if what is already printed
  (or the plate) closes the rest, every peel pulls a vacuum over its whole area. A bowl standing
  upright is one; so are a tube and a dome standing **on the plate**, which the plate seals.
  **A hollow open toward the plate and held up on supports is not one, however big**: resin follows
  in from behind. That is how presupported parts are hollowed. Until this date the check had it
  upside down: it flagged the owner's four horns (`feedback-data/base_horns_*.stl`, 340 to 1100 mm²,
  all printed fine) and missed the real cups. Turned upside down, the same four are flagged. UVtools
  draws the same line (first pass up from the plate); never go back to "sealed above, open below".
  - It follows the layers upward and keeps which empty space is open **without using a later layer**.
    A vent ends the cup at the layer where it opens. Fully enclosed space stays with the traps.
  - Pockets under `min_cup_height_mm` (2.0) are dropped: the raft in those files has dozens, under
    1.5 mm deep and up to 80 mm², and the floor of a hollow part up to its vent is one.
  - `SuctionCup::is_serious` is 100 mm², about 10 N for a perfect vacuum. Smaller ones are only
    listed on request (`Act::ShowSmallCups`).
  - **Model-only mask, like traps**: there is no drilling a hole into a support or raft cell.
- **Colliding models** (`oni-slice/collide.rs`, `Work::Collision`, 2026-12-28, user). Overlapping
  rafts and crossing supports are how a plate gets full and must never warn; a knee inside a bust
  must. In a presupported file those are one mesh, so the test is thickness: 0.5 mm voxels, closed
  hollows filled in per layer, everything nowhere 2 mm thick dropped (`THIN_MM`), and what is left
  of both in one place is a collision. Overlaps only below 3 mm (`RAFT_ZONE_MM`) are ignored, and so
  is something standing free inside a hollow. Our own supports are left out exactly.
  - Measured on the four horns pushed into each other: with 1.5 mm it warned about their supports
    (1.4 mm thick), with 2.5 mm it missed more. **Measure again before moving `THIN_MM`.** Known
    limits: supports or rafts over 2 mm can warn, blades and hair under 2 mm are not seen.
  - **Per pair, not per plate**: moving one object only rechecks its own pairs. Slicing a body is
    nearly all the cost, so `Body` does it once and all pairs of an object share it. `workers.rs`
    tells checks apart by both objects; by the first alone, one pair would cancel another for good.
  - A warning, never a block: in the slice prompt when known by then, in Issues, and on the card
    after a slice.
- **Weak hold on the plate** (`oni-slice/grip.rs`, `IssueKind::WeakBase`, 2026-12-30, user). Rides
  along in `IslandScanner::with_bases`, supports and raft included, so it costs no extra slicing.
  Per connected piece it takes the pull at the worst edge of its first layer, leaning counted in, as a
  multiple of the pull on a layer. Over 20 (`WEAK`) warns, never blocks.
  - No adhesion figure is published, so the limit sits between measurements, listed at `WEAK`. **No
    print that came loose has been measured.** If one turns up, measure it before moving the limit.
  - Layers under 25 mm² of a piece are not looked at (`MIN_LAYER_MM2`): a lone support with a small
    part leaning off it came out as bad as a figure on its toes.
  - Left out: swaying, thin necks higher up, suction, exposure of the first layers.
  - glam's `DMat2::default()` is the identity, not zero. It made small bases look up to five times
    better until a test with a known answer caught it.
  - Fix adds a raft when there are supports; without them it only gives advice.
- **Voids are drawn as their own shape, not a bounding box** (2026-07, user — "seeing a wireframed
  fluid mesh inside the model is the best way to convey something residing inside"). Both `ResinTrap`
  and `SuctionCup` carry a `VoxelBlob`: the component's cells cropped to their own extent with one
  empty cell of padding (which is what lets an isosurface close around them). The app turns that into
  a wireframe via **the hollowing pipeline, reused wholesale** — `VoxelGrid::from_occupancy` →
  `dt::interior_distance_mm` → `surface_nets::extract` at half a cell → weld → 3 Laplacian passes →
  unique edges. It's a handful of lines precisely because that machinery already existed; the only
  new code in `oni-hollow` is the `from_occupancy` constructor, since the detectors can't call
  into that crate (it depends on `oni-slice`, not the reverse) and so hand back a mask instead.
  `Scene::overlay` is already depth-test-disabled, so these read as an **x-ray of the fluid inside
  the part** — which is the mental model you need to aim a drain hole. Falls back to the box if a
  region is too small to extract a surface from. Smoothing can't invent detail below the ≥0.3 mm
  cell, so the blobs stay chunkier than a print-resolution tool's; that's the honest ceiling here.
  **Colour carries the whole trap/cup distinction now**, so it had to survive a crowded viewport:
  cups moved from cyan to **violet** (`COLOR_CUP`), because cyan sat on top of `COLOR_ATTN_WARN` and
  in the same family as the teal supports and tip markers — tolerable for a sparse box, a mess once a
  whole surface is drawn in it. Traps keep the magenta; the two separate by hue rather than
  brightness. `detected_voids_carry_their_shape_not_just_a_box` uses an L-shaped cavity, whose box is
  nearly twice its volume, so a mask that degraded back to a box fails loudly.
- **Lattice infill is an implicit field sampled per pixel, never a mesh** (`oni_geo::Infill`,
  2026-07, user). Hollowing to 1.9 mm to cut resin and peel force leaves a thin shell that can bow or
  crack; infill braces it from inside. FDM slicers must build infill as toolpaths, but **MSLA only
  ever emits a bitmap**, so the whole feature is one predicate: `Infill::is_solid(p: Vec3) -> bool`
  evaluated at each pixel's **local** position. Phase 1 ships `InfillPattern::Cubic` (three orthogonal
  rod families on a period, `cell_mm` 6.0 / `strut_mm` 1.0 by default).
  **Where it plugs in**: `CpuSlicer` carries an optional `cavity: (TriGroup, Infill, Mat4)` built from
  `model.infill` + `model.hollow_shell`, and the group loop chains it after the real groups with a
  gate — inside the cavity's even-odd span it writes 255 **only** where the field says solid. The
  slicer walks the local position **incrementally** (`p += step`) rather than materializing a mask: a
  full-resolution lattice mask on a 12K panel is 59 MB *per layer*, which would violate the streaming
  memory rule for a feature that needs no memory at all.
  **The field is evaluated in the model's own frame** (`transform.inverse()`), so rotating an object
  turns the lattice with it instead of re-cutting the struts at new angles — the same reasoning that
  puts scale before rotation. It also means `cell_mm`/`strut_mm` are pre-scale figures: a 2× scaled
  model gets 2× cells.
  **Interaction with the pre-flight, which is the part with teeth**: infill is cured material, so it
  is hashed into `preflight_key` and a lattice **can re-seal a cavity that drained without it** — a
  strut passing across a drain channel's mouth is exactly the geometry the trap detector should
  flag. It is deliberately not special-cased away (`a_strut_lattice_does_not_re_trap_a_drained_cavity`
  pins the sane case: an open cell stays drained). Cubic is chosen first partly for this reason — it
  is the pattern with straight, mutually-orthogonal drain paths. **Gyroid and friends are Phase 2 with
  a drainage caveat attached**, not because they're harder to evaluate (they're a one-line implicit
  surface) but because a triply-periodic minimal surface separates space into two channels, and resin
  in the wrong one has a long, tortuous path out.
  **`solid_fraction()` is analytic** (three rods minus their pairwise overlaps, over the cell volume),
  used for the panel's "≈N% solid" readout *and* by `cured_volume_mm3`, which now adds
  `cavity × solid_fraction` back — without it an infilled model under-quotes resin, weight and cost.
  The fraction is a ratio of volumes so it survives any affine transform unchanged.
  UI lives in the **Hollow** panel and only appears once a shell exists (infill without a cavity is
  meaningless). Persisted per object (`ProjectObject.infill`, `#[serde(default)]`).
  **The honest caveat, surfaced in the tooltip:** infill raises each layer's cross-section, and peel
  force scales with cross-section — so a dense lattice gives back the force reduction hollowing bought.
  Keep it sparse.
  **Verified: the cross-build struts don't print detached** (`infill_struts_never_print_as_islands`,
  2026-07, user asked). A cubic lattice's X and Y rods run across the build direction, so every one's
  underside is an overhang, and a rotated model turns each into a long shallow beam whose
  cross-section migrates layer by layer. They hold because the lattice is **one downward-connected
  network**: each rod meets the two families it crosses at a node, under any rotation every node has
  arms leading downward, and clipped rod ends terminate on the shell. Confirmed by slicing an infilled
  hollow box for real, axis-aligned and tilted, and feeding the export layers to `IslandScanner`.
  Sag isn't a concern either — cured resin is near-neutrally buoyant in liquid resin, and nodes are
  `cell_mm` apart, a shorter span than the support bracing already prints at a thinner radius.
  **The test is differential** (infill must add no island the model lacks without it), not absolute,
  and that distinction is load-bearing: the first cut asserted zero and failed with 23 islands, none
  of which were struts. They were **one-pixel-wide rows spanning the whole cavity**, lying on the
  diagonal the test cuboid's ±X faces are triangulated along — the scanline degeneracy already
  documented for the trap voxelizer, reproduced at print resolution because that test picked
  0.05 mm pixels with 0.05 mm layers, so the 45° diagonal landed on a pixel row *every* layer. The
  same scene without infill scored **27**, i.e. infill was bridging four of them. At an incommensurate
  35 µm / 50 µm pitch both counts go to zero. Two things worth keeping: an absolute island assertion
  measures the mesh as much as the feature under test, and commensurate pixel/layer pitch turns a
  measure-zero rasterizer degeneracy into a systematic one.
  **Struts a drain hole touches are left out from joint to joint** (`oni_geo::InfillField`,
  2026-12-28). A hole goes 5 mm past the wall and used to cut struts in half: the upper halves hung in
  the air as islands inside the cavity, where no support can reach. Measured on the Oni, every island
  infill added lay on the surface of a drain hole, and infill without holes added none. Keeping the
  struts whole inside the channel is not enough, because one that ended on the drilled wall then has
  nothing under it. A joint needs one of its three struts going down; one that loses all three takes
  the struts above it along. That stays within the box around the holes. Without holes the lattice is
  exactly what it was. Checked on the Oni in six setups (angle, cell, strut): no island that was not
  there without infill.
- **Pre-flight is a set of focused steps, one per problem class** (`PreflightTopic`, 2026-07, user).
  It used to be one flat browser: a single critical island buried among twenty-six "may sag"
  overhangs, with traps and cups counted but not browsable at all — the important thing was the
  hardest to reach, and every marker was drawn at once. Now `Islands · Traps · Cups · Overhangs`
  (worst first) each get their own step, entered from an overview list.
  **`App.preflight_topic` narrows the viewport, not just the panel** — that's the point. While a
  topic is focused only its markers draw, so fixing islands isn't done while sifting overhang balls;
  a cavity topic draws its wireframes and no balls at all. `selected_attention` indexes the *focused
  topic's* list, and `topic_step_ui` is a free function precisely so the two panels that show it
  (Prepare ▸ Pre-flight and Supports ▸ Edit) share **one** browser and therefore one meaning for that
  index — previously each had its own browser over a different list, so the same index meant
  different findings depending on which you last touched. A topic that empties out drops you back to
  the overview rather than stranding you in an empty step.
  **Each step carries its own remedy, and the verbs differ on purpose.** Traps *drain*; cups **vent**:
  a cup is open in the finished part, and it's the vacuum on peel that hurts. `fix_focused_finding` dispatches: `drill_vent_at`
  for cavities (closest surface point → drill along the line to the centroid, overshooting by
  `DRAIN_PENETRATION_MM` so it breaks through rather than stopping in the wall), `add_support_at_attention`
  for islands/overhangs. Both re-run the pre-flight so a fixed finding leaves the list.
  **`focus_attention` now turns to face the finding**, not just centre on it: the eye is placed along
  the direction from the object's centre out through the point, the one direction guaranteed not to
  look through the part. Centring alone left far-side findings hidden behind the mesh — "focus" moved
  the pivot without ever showing you the thing.
- **Two-tier island detection** (2026-07, after the first real `.goo` was cross-checked in UVtools).
  Islands are found **twice, at different resolutions, on purpose**:
  1. **Voxel pass** (`trap.rs`, ≥0.3 mm grid) — the fast *interactive* check, run on demand while
     editing. Cheap enough to press repeatedly; only sees gross detachment.
  2. **Print pass** (`oni-slice/src/island_scan.rs`) — the **authoritative** one, run on the exact
     layers being exported.
  **Why both:** the voxel grid is ~250× coarser than a 35 µm × 19 µm print, and on a real plate it
  reported **1 island where the exported file contained 122**. A check that coarse can't be the one
  the user trusts before committing six hours of resin. But it's also the only one that can run
  interactively, so it stays.
  **`IslandScanner` is a `LayerSink` decorator in spirit**: `oni-core`'s `FormatSink::push` feeds
  it every layer on its way to the encoder — the one moment those layers exist at full resolution.
  Re-rasterizing them for a second opinion would double the most expensive phase of the job to learn
  the same thing. Only the previous layer's runs are retained, so memory stays flat at any print
  height, and the result rides back on a new `SliceOutcome { summary, islands }` (a `Vec` can't go on
  `SliceSummary`, which is `Copy`).
  **Run-based, not pixel-based** — a 12K layer is 59 M pixels × thousands of layers, so per-pixel CCL
  is out. Rows are reduced to runs of lit pixels (background skipped 8 bytes at a time, as the RLE
  encoder does); in-layer labelling (union-find over runs overlapping between adjacent rows) and the
  grounding test (two-pointer merge against the previous layer's runs) then cost *perimeter*, not
  *area*. Grounding semantics match the voxel pass exactly — plate or overlap below grounds a
  component, then every component grounds the next layer — so a floating stack is reported **once, at
  its base**, where a tip belongs.
  **`min_area_mm2` (default 0.05) is physical, not a pixel count**, for the same reason as the
  resin-trap thickness guard: pitch runs 19–50 µm across machines. A single lit pixel at 19 × 24 µm
  is 0.00046 mm² — invariably the leading edge of an overhang, which fuses to its neighbours. Those
  are **real** detections, so they're still **counted** (`IslandScan::specks`) and only excluded from
  the per-marker list; reporting both numbers is what makes our total reconcilable against UVtools,
  which lists every one. Detailed entries cap at 1024 (`MAX_REPORTED`) so a pathological model can't
  grow an unusable browser. App: results land in `App.last_scan` and clear on the next
  `scene_signature` change. CLI prints them too.
  **One island number for the whole UI (2026-07, after the first cross-check).** The first wiring
  produced *three* different island counts on screen — the Slice gate summed `SceneObject.islands`
  (voxel only), the panels counted `attention_points()` (voxel + print), and the two disagreed. Worse,
  the print scan's own de-duplication was written as "skip if near **any** point already collected",
  which silently included *other print islands*: four genuine islands a layer apart collapsed to one,
  so the browser contradicted the scan that produced it. Both are fixed by making
  `attention_points()` the **single source every readout derives from**, assembled in **precision
  order**: print-resolution islands first (never de-duplicated against each other — two islands a
  layer apart at similar XY are two distinct detached features, each needing its own tip), then voxel
  islands *only where the print scan didn't already cover that spot* (a coarse island near a precise
  one is the same finding described worse, so the precise one wins), then Warnings. The gate, the
  Export readout and the browser all count that list.
  **And the authoritative number gets a persistent home**: the Export ▸ Pre-flight section shows
  "Last slice, measured on the exported layers: N island(s) · M speck(s)". The status line alone was
  not enough — in practice the user read the coarse proxy off a panel and never saw the real figure
  scroll past, which defeats the entire point of measuring it.
- **`world_aabb` measures geometry, not the transformed box** (2026-07). It used to transform the
  **eight corners of the local AABB** — exact only for a mesh that fills its own corners. Rotate
  anything else and it overshoots: a 45°-rotated octahedron reported **twice** its real height. Two
  consequences, both found from a real export: the print height (and so the layer count and the time
  estimate) was inflated — a tilted dragon quoted **1616 layers against the 1485 actually written** —
  and, because `drop_to_plate` zeroes the *reported* minimum, **rotated models floated above the
  plate** (3.54 mm for the test octahedron). Now measured over transformed vertices; `place_on_plate`
  still reads the local `Mesh::aabb` for its centring step, where the transform is identity and the
  two agree, so the cost is one extra pass, in `drop_to_plate` only. **Compatibility:** a rotated
  model in a project saved before this now seats *lower*; its stored world-space supports were routed
  to the old position, so **regenerate supports on any such project**.
  Relatedly, `App::print_estimate` no longer measures height itself — it reads `self.layer_count`,
  which `rebuild` derives from `MultiSlicer::z_extent_mm` (true triangle extent, supports included).
  Same principle as the print-time model: the number quoted in the UI, baked into the filename and
  stamped into the file is now **one** number, not three measurements that happened to agree.
- **Auto-orient** (`oni-geo/src/orient.rs`, `best_orientation`). Rotates a model to minimize the
  area needing support. **Objective = supported overhang area** — the exact criterion the generator
  uses (`normal·down > cos(overhang_angle)`), so minimizing it minimizes the support points (and
  shrinks the big downward flats driving peel force). **Key simplification: overhang area depends
  only on the build *direction*, not the in-plane spin**, so the search is over the 2-sphere, not
  SO(3); and testing a candidate = keeping the mesh fixed and using down-direction `d = R⁻¹(-Z)`, so
  the inner loop is just a precomputed `normal·d` dot vs threshold (vectorizes tightly). Search =
  uniform **Fibonacci-sphere** sweep → min-overhang direction, near-ties broken by **lower print
  height** → local coordinate-descent refinement for sub-degree precision (deterministic, no RNG).
  Precision is a **`Settings.orient_quality`** (`OrientQuality` Fast/Balanced/**Thorough**) — dir
  budget + refinement passes; measured cost is `dirs × triangles`: instant for typical models
  (~0.1 s), ~2 s only for a ~500 k-tri mesh at Thorough (hence the setting, and **backgrounding is
  the noted follow-up**; today it's synchronous like repair). App: an **Auto-orient** button in
  Layout ▸ Transform (`auto_orient`) sets the object's `rot` and reports the overhang-area drop;
  `rebuild`'s tilt-detection then regenerates supports for the new pose; undoable (rot is hashed).
  A **non-uniformly scaled** object is oriented from its **scaled** mesh (one `transformed` clone) —
  scale precedes rotation, so the raw mesh's normals aren't the ones that will face the plate.
  **Verified end-to-end**: an elevated flat plate needing 100 support tips drops to 1 after orient.
- **A side to keep clean** (`ProtectedSide`, the `protect` argument of `best_orientation`, 2026-11-15, user).
  Auto-orient minimizes supported area and so, often enough, lays the detailed front of a model
  on the supports. Nothing in a mesh says which side is the cosmetic one, so the user marks it:
  a direction in the mesh's own frame plus a reach (default 60°); every face whose normal is
  within the reach belongs to the side. The search is unchanged, only its score: supported area
  on the side counts `ProtectedSide::WEIGHT` (25) times. **A strong preference, not a rule**,
  because some models have no orientation that clears the side, and then the one with the least
  there is wanted. A second, small term charges a protected face for facing the plate at all,
  in proportion to how squarely: without it the search parks the side one degree past the
  support angle, which is unsupported by the letter and still a down-facing surface (found by
  the first test). With nothing marked the result is bit-for-bit what it was. The result reports
  the supported area on the side before and after and the plain search's own best, so the app
  can say what the protection cost. Scene: `Object::protected_side`, `Command::SetProtectedSide`
  (undoable, changes nothing about the print), carried into `Work::Orient` (divided by the scale
  on a non-uniformly scaled mesh, as a normal must be); saved per object in the project
  (`protected_side`, absent in older files; the old app drops it on save). App: Layout ▸ "Side
  to keep clean": Mark the side, click the model, a green arrow shows it; Auto-orient then
  honours it. Considered and left out: guessing the side from triangle density (wrong on
  decimated meshes, and a wrong guess reads as being ignored), painting faces (same weighting,
  more UI: a later step), offering several candidate orientations.
- **Print estimate** (`App::print_estimate` → the Export ▸ Estimate section). Pre-slice **resin
  volume / weight / cost / time**, live and instant (no slice). Volume from **geometry** via
  `Mesh::signed_volume`: per object wall = |model vol| − |hollow-cavity vol|, `× sx·sy·sz`, **plus**
  the support+raft solids (already world-scaled); `/1000` → ml. Weight = vol × the resin's
  `density_g_ml` (0 → ~1.1 fallback); cost = vol × `price_per_liter` (0 → **hidden**, no misleading
  zero) — both new `#[serde(default)]` `ResinProfile` fields, edited in the Manage resin form. Time
  reuses the exposure + lift/retract motion model (`estimate_total_seconds`, factored from the
  simulator's `estimate_layer_times`) over the layer count = tallest object ÷ layer height.
- **Self-describing output filenames** (2026-07, user). The slice save dialog prefills
  `plate-1_saturn4ultra12k_sunlu-abs-black_50um_12h03m.goo` — prefix, printer, resin, layer height,
  estimated time — so a `.goo` found months later still says which machine, which bottle and roughly
  how long it ties the printer up, instead of the old literal `plate.goo`. Built by the free function
  `compose_output_name` (free, so it is unit-testable without standing up `App`); any unresolvable
  segment is **dropped**, never emitted empty. The prefix is the only human part
  (`App::slice_name_prefix`, default `plate-1`, an Export ▸ Output field with a live "Saves as …"
  preview, persisted as `Project.slice_name_prefix`) — a native save dialog preselects the whole
  stem, so without an in-app field renaming a plate would mean retyping the generated half. Time
  comes from the existing `print_estimate().seconds` via `fmt_duration_compact` (`12h03m`, no space,
  never `0m`); the estimate is passed **in** rather than recomputed, since `print_estimate` folds
  over every mesh's triangles and the Export tab already computes it once per frame.
  **`ProfileMeta.short_name`** (`#[serde(default)]`, `Option`) supplies the printer/resin tokens, with
  `ProfileMeta::short_name()` falling back to `slugify(name)` for third-party profiles. Two
  conventions, deliberately: printers are model-only and squashed (`saturn4ultra12k` — you own one or
  two, so the model is unambiguous), resins are vendor-prefixed and hyphenated (`sunlu-abs-black` —
  "ABS-Like Black" exists from Elegoo, SUNLU *and* Anycubic). **`short_name` is NOT an identifier**
  (`id` stays the only key) and sharing is the *point*: a resin's 35 µm and every `tuned_for` variant
  are the same bottle, so they carry the same name — 12 bundled profiles share
  `elegoo-standard-grey`. `short_names_are_shared_across_variants_of_one_bottle` pins that so nobody
  later "fixes" it into a uniqueness constraint. Layer height rides in the **filename only**, never in
  `short_name` (which describes products/hardware, not settings) — and it has to, or the 35 and 50 µm
  exports of one bottle would be indistinguishable. (The former known gap — `.goo` writing
  `printing_time = 0` — is **closed**; see the print-time-model bullet below.)
- **Validated against the vendor's own file** (`ROOK.goo`, Elegoo's Saturn 4 Ultra 12K test print,
  2026-07). Reading a manufacturer file byte-for-byte settled every `.goo` unknown at once and
  **corrected four things we had wrong**. Cheapest verification in the project's history — do this
  first for any new format or machine.
  1. **`MirrorX = 1`.** Every Elegoo profile shipped `mirror = "none"`; every print would have come
     out **mirrored**. Now `mirror = "x"` vendor-wide (evidence is the Saturn 4 Ultra 12K; the rest is
     same-vendor inference, flagged as such in `elegoo.toml`).
     **Reversed (2026-12-04, owner's prints):** the evidence was the header flag only; a rook has no
     lettering, so its pixels never showed handedness. Lychee 8.0.5's cones file for the Saturn 4
     Ultra lights the exact mirror image of ours (99.98 % overlap only after an X flip), and the
     owner has printed it several times with correctly reading lettering. So our pixels were
     mirrored. Elegoo profiles are now `mirror = "none"` (pixels as Lychee's) with
     `file_mirror = "y"` (`PrinterProfile::file_mirror`: the header flag Lychee writes, kept
     separate because each slicer's flag is a label in its own convention and whether the firmware
     reads it is unknown, so we copy the proven file). Pinned by
     `saturn_4_ultra_matches_the_proven_files`. **Lesson: a header flag is not evidence of
     handedness; only pixels of a chiral model from a file proven by a print are.**
  2. **The transition ramp lives in the per-layer table.** Elegoo's table steps 35 → 32.0 → 29.1 →
     26.1 → 23.2 → 20.2 → 2.5 s; the header only *declares* `transition_layers`. We wrote a hard
     bottom→normal step, i.e. declared a transition and delivered none — a 12× exposure cliff exactly
     where transition layers exist to prevent one. `write_layer_content` now calls the shared
     `layer_exposure_seconds`, so the file and the time estimate ramp identically. What matches is
     *where* the ramp lives; its *shape* is Lychee's (`k/t`, landing on normal), not CHITUBOX's
     (steps of `(bottom − normal) / (bottom_layers + transition_layers + 1)`, then a jump), because
     the community profiles we bundle were tuned in Lychee.
  3. **`total_volume` is mm³, not ml** — the vendor pairs 11708.4 with 12.88 g, which only reconciles
     at 1.1 g/ml as mm³. Our brand-new plumbing was under-reporting 1000×.
  4. **`exposure_delay_mode = 1`** with `turn_off_time = 0` and the settle in **after-retract**. We
     now write each of our two values once, in the slot matching its meaning, instead of writing the
     light-off delay *and* duplicating a rest.
  Also matched: `anti_aliasing_level = 0` (not 1) for "off", and `grey_scale_level = true` always —
  the vendor sets it with AA off, so it describes the 8-bit layer data, not anti-aliasing. **AA is off
  in the vendor's own file**, which settles a standing question.
- **Anti-aliasing support is a printer property** (`PrinterProfile::supports_anti_aliasing`,
  2026-10-16, user decision). Absent = `true`, not written when `true`. When `false`,
  `PrinterProfile::effective_settings` forces `anti_alias = None`, and oni-core applies it in
  both `build_params` and `slice_to_writer`, so the rasterizer, the file header (`.goo` AA level,
  CTB level) and the app preview agree: no grey pixel ever reaches a printer that can't show one.
  The resin keeps its setting (resins are shared across printers); the resin editor shows a note
  when the selected printer will ignore it, the printer editor has the switch, the CLI prints a
  note. Marked `false`: the whole Saturn 4 series (`saturn-4`, `saturn-4-ultra`,
  `saturn-4-ultra-16k`). Evidence: one review says the 16K panel reads only 8 grey levels and `.goo`
  anti-aliasing is disabled on it; the 12K panels are taken to behave the same per the user, and
  Elegoo's own `ROOK.goo` has anti-aliasing off. Re-enable per printer if a print proves otherwise.
- **`PeelMode` — the peel mechanism is a printer property** (`oni-profiles`, 2026-07). The same
  reference file writes a lift distance of exactly one layer height and a **lift speed of `0`**: the
  Saturn 4 Ultra **tilts the vat** instead of lifting the plate, so the resin's `LiftSettings`
  describe motion that never happens. Our 7 mm @ 60 mm/min was invented, and was the entire reason the
  time estimate ran **~1.7× the vendor's**.
  The fix is a split along the real seam: **the resin owns exposure, the printer owns motion.**
  `PrinterProfile::{layer_motion_seconds, layer_seconds, estimated_print_seconds}` take the settings
  and consult the resin's lift numbers *only* when `peel == Lift`; a `Tilt` machine charges
  `peel_cycle_s` instead (2.72 s for the Saturn 4 Ultras, derived from the vendor file: 6497 s over
  1000 layers minus its 2780.7 s of exposure and 997.5 s of waits). `goo.rs` writes what the machine
  actually does via `peel_motion`. A resin can *tune* a lift cycle; it cannot decide whether one
  happens — that's hardware, so it belongs on the printer. `peel_cycle_s = 0` means "not
  characterised" and is simply omitted, since an under-estimate beats an invented number.
- **The print-time model** (split across `PrintSettings`/`PrinterProfile` in `oni-profiles`,
  2026-07). One implementation,
  three consumers: the app's pre-slice **estimate**, the simulator's per-layer **clock**, and the
  **`printing_time`** stamped into the `.goo` header. A layer costs its exposure plus the machine's
  motion. **Exposure is the resin's** (`PrintSettings::layer_exposure_seconds(i)` — bottom layers,
  then `transition_layers` ramping `k/t` down to normal, Lychee's ramp, so the last transition layer
  is exactly `normal_s`; changed from our earlier `k/(t+1)` on 2026-10-16 after reading Lychee's own
  output, since the bundled community profiles were tuned in Lychee); the **waits** are per layer
  (`waits_for_layer`, bottom layers can differ); **motion is the printer's**
  (`PrinterProfile::layer_peel_seconds`, which reads the resin's lift numbers only when the machine
  actually lifts; see `PeelMode` above).
  `PrinterProfile::estimated_print_seconds(settings, layers)` is the total.
  **It lives in `oni-profiles`, not in the app**, for a specific reason: the number the machine
  displays disagreeing with the number the app quoted is the kind of small lie that erodes trust in
  every other estimate — so there is one model and the app's two copies were deleted in favour of it.
  It also means the writer needs **no new plumbing**: `PrintArtifactMeta` already carries `settings`
  + `layer_count`, so `goo.rs` derives the figure itself and the **CLI gets a correct print time for
  free** (the field-on-meta approach originally sketched would have left CLI exports at 0). Guards:
  zero/unset speeds contribute 0 rather than `inf` (a bad profile skews an estimate, never poisons
  it), `as u32` saturates and maps NaN to 0, and `header_carries_the_print_time_estimate` locates the
  field from the end of the fixed header with the `header_size` field asserted first as an anchor, so
  a layout shift fails loudly instead of silently reading a neighbouring float.
  **Resin usage followed the same principle, one step later** (`meta.volume_ml`/`weight_g`/`cost` →
  `.goo`'s `total_volume`/`total_weight`/`total_price`, 2026-07). Unlike the time these genuinely
  *can't* be derived from settings — volume needs the scene's geometry, weight and cost need the
  resin — so they are carried on `PrintArtifactMeta`, with **0 meaning "unknown"** (the fields' own
  convention; better a zero than an invented number). The volume itself comes from
  **`PositionedModel::cured_volume_mm3`** in `oni-geo` — solid − hollow cavity + support solids,
  the local mesh's `signed_volume` scaled by **`|det(transform)|`** (the exact volume factor of any
  affine map, so per-axis scale needs no special case). `App::print_estimate` was rewritten onto that
  same function, so the figure on screen and the figure the printer displays are **one calculation**,
  not two that agree. Density/price ride on `JobConfig`, so the **CLI fills them too**.
  **`.ctb` `print_time_s` / encrypted `PrintTime`** (2026-10-16): the same model, applied to the
  settings as the container carries them (`ctb::print_time_s(meta, carried, layers)`). v2 CTB has
  no rest fields, so its time counts light-off delays only (and can read lower than the app's
  estimate by exactly the rests). The encrypted container runs per-layer settings, so its
  `PrintTime` is the plain estimate.
- **Encrypted CTB timing modes** (2026-10-16, field semantics from UVtools' reader). The container
  has two **mutually exclusive** modes: *light-off* (`LightOffDelay` / `BottomLightOffDelay`, no
  rests) and *wait-time* (`RestTimeBeforeLift`, `RestTimeAfterLift` + `…2` + `…3`,
  `RestTimeAfterRetract` + `…2` = the settle before curing; both light-off fields 0). `Timing`
  picks light-off when the profile has no rests (files unchanged from before) and wait-time as soon
  as any rest is set. The global block has **one** set of rests and no bottom set, so the normal
  waits go there; every `LayerDef` carries its layer's exact waits (bottom set included).
  **`PerLayerSettings = 0x40` (on, 2026-10-16, user decision):** the board executes each
  `LayerDef`, which is what delivers the transition ramp and the bottom-layer waits on this
  container. `TransitionLayerCount` stays 0 so firmware can't ramp a second time on top of the
  table. Not yet confirmed on a ChiTu board: check one export in UVtools (per-layer values present)
  and on hardware before relying on it. Pinned by `rests_are_written_in_wait_time_mode`,
  `profiles_without_rests_keep_light_off_mode` and
  `per_layer_settings_are_on_and_the_time_is_the_full_estimate`.
  **(Superseded.)** This bullet used to record a "known discrepancy, needs hardware": that
  `write_layer_content` wrote bottom-or-normal exposure with no transition ramp while the header
  declared `transition_layers`, with the open question of whether the machine ramps from the header
  or the table. **`ROOK.goo` answered it** — Elegoo's own file steps the ramp in the **per-layer
  table** (35 → 32.0 → 29.1 → 26.1 → 23.2 → 20.2 → 2.5 s) — and `write_layer_content` now calls the
  shared `layer_exposure_seconds`, so file and estimate ramp identically. Left here as a marker
  because the note outlived its fix by a while and read as an open hardware risk that no longer
  existed.
  **Bottom-layer waits (closed 2026-10-16).** `PrintSettings::bottom_waits: Option<Waits>` carries
  separate rests + light-off delay for the `bottom_layers`; `None` (every older profile) means the
  bottom layers wait like the rest, and it is not written on export. `waits_for_layer(index)` is the
  single source for the `.goo` per-layer table, the `.goo` header's bottom slots, the CTB bottom
  light-off, the time estimate (`PrinterProfile::layer_seconds` = exposure + waits(index) + peel;
  `layer_peel_seconds` is the peel alone) and the simulator. Semantics read from two vendor files
  for the Saturn 4 Ultra: `ROOK.goo` (CHITUBOX, bottom settle 0.5 s vs 1.0 s) and
  `Cali-Dragon_v1.goo` (Lychee, SUNLU ABS-Like 35 µm community profile: bottom 3 / 0 / 3 s vs
  0.5 / 0 / 1 s). In both, **transition layers use the normal waits**; only their exposure ramps.
  The SUNLU 35 µm Saturn 4 Ultra profile carries the Lychee values; the 50 µm one has no file
  behind it and carries the 35 µm values over (user decision; noted as an estimate in
  `sunlu.toml`, to be replaced by a reading if a Lychee export of that profile turns up). Pinned by `bottom_layers_carry_their_own_waits` (goo) and
  `bottom_waits_apply_to_the_bottom_layers_only` (profiles).
- **Built-in primitives** (`oni-geo/src/primitive.rs`, 2026-07, user — "should we ship something
  like Lychee's chicken / Blender's Suzanne?"). Seven shapes (six primitives plus the mascot) generated **procedurally, not shipped as
  STLs**: a generated mesh is watertight and outward-wound *by construction*, costs no repository
  bytes, and re-tessellates to any smoothness later — and a bundled model that tripped our own
  mesh-health check would be a poor first impression. `Primitive::{Cube, Sphere, Cylinder, Cone,
  Tube, Dome, Daruma}` with `build(size_mm)`, inserted at 20 mm from an **Add shape** menu (Objects header +
  the File menu), landing exactly like an STL import (plate centre → auto-arrange).
  **The set is chosen for resin, not for geometry class.** Each shape past the baselines is the
  simplest thing that produces one of the failures the pre-flight looks for, so "show me what a
  suction cup is" stops requiring you to go find a model: the **Dome** (a shell
  resting rim-down) and the **Tube** (a bore) are cups standing on the plate and not on supports; the
  **Sphere** is the canonical support test, and hollowing it makes a resin trap, which is why there is
  deliberately **no** hollow-sphere primitive — the app's own Hollow button makes one and walking that
  path teaches more than a pre-made shape.
  **`the_primitives_demonstrate_what_they_claim_to` (in `trap.rs`) checks those claims against the
  real detector** rather than trusting the tooltips: dome and tube ⇒ cup on the plate, nothing when raised;
  cube ⇒ neither. It also gets the cup detector off synthetic grids for once — a lathed shell is real
  tessellated geometry through the real voxelizer.
  **Implementation:** everything but the cube is one `revolve` of an `(r, z)` profile — open with both
  ends on the axis (genus 0, poles collapsing to single vertices, quads degenerating to triangles) or
  a closed loop clear of the axis (genus 1, the tube). Two winding traps, both caught by asserting
  `signed_volume() > 0`: the revolve rule was globally inverted at first, and the **Dome's profile has
  to run up the inside and back down the outside** — the intuitive direction traverses it the other
  way and returns a dome with every normal flipped. The dome is also a *single* lathed surface rather
  than a sphere nested in a sphere, because a `SceneObject` holds one mesh and the slicer fills
  even-odd: a self-overlapping merge of separate solids would XOR-cancel into voids, the same
  invariant that keeps support solids separate. RADIAL = 64 puts the chord error at ~12 µm on a 10 mm
  radius — under one pixel on a 12K panel, so the facets can't print.
  **The oni is the exception** (2026-12-28, user): our mascot since the rename, at the top of the same
  menu, and a file (`crates/oni-gui/assets/oni.3mf`, sculpted by `site/tools/oni.py`, `make oni`),
  because it is too detailed to make on the spot. It has thin, hanging and large solid parts on
  purpose, so people have something real to try. `the_oni_is_a_clean_model` keeps it free of defects.
  **The first mascot was a daruma** (`Primitive::Daruma`, user's pick, still in the menu), and it is **a lathe with relief, not
  an SDF** — which retired the plan recorded here a day earlier. That plan was an SDF extracted
  through `VoxelGrid → dt → surface_nets → weld → smooth`, generated offline and committed as an
  asset because that pipeline sits in `oni-hollow`, *above* `oni-geo` in the DAG. Then the
  observation that dissolved it: **a daruma is a body of revolution with a face on the front**, so
  displacing the lathe radius by a function of (angle, height) gets the whole thing. One closed
  surface, grid topology, no booleans, no voxel grid, no crate-DAG problem, no binary asset, and
  runtime-cheap — `revolve_with` is a dozen lines on top of `revolve`. Features are *molded into* the
  surface, which is how the real papier-mâché article is made anyway, and it satisfies the
  one-mesh/no-self-overlap constraint for free (a body with stuck-on eyeballs would XOR-cancel).
  **It is also the honest end-to-end test model**: the silhouette tucks to a flat base so it stands
  without supports at the default 45°, and its real-world form is a hollow shell, so it is a natural
  subject for Hollow → drain hole → trap check.
  **That no-supports property cost two attempts and is now a test.** A downward face is an overhang
  once `dr/dz > 1`; with `r_max = 0.46 h` that bounds the profile's control slope at
  `Δr_frac/Δt < 2.17`. The first silhouette tucked to a pretty 0.42 base over 0.06 of the height —
  slope 4.0, a **61° skirt** around the foot. The second obeyed the bound at 1.75 and *still* failed
  at **49°**, because the profile does not get the whole budget: face relief adds its own gradient,
  and a Gaussian ridge is steeper than intuition says (peak slope `0.86 · height/width`, twice the
  `0.43` a first guess gives). The shipped points peak at 1.0, leaving about half the budget for
  relief. `the_daruma_stands_on_its_own_without_supports` caught both.
  **`the_daruma_has_a_face` exists because every other assertion passes on a plain egg** — watertight,
  outward, right size are all true of the undisplaced lathe, so a displacement function that silently
  returned zero would look perfectly healthy. It compares front and back radii at eye height: the back
  must be smooth (it is a pure revolution) while the front must show relief in *both* directions,
  raised rims and dished centres.
  **Feature spacing was tuned by ASCII-rendering the relief field**, since the mesh can't be eyeballed
  from here. The first pass merged brows into eyes into moustache — one raised blob covering the whole
  face — because a Gaussian's real footprint is ~±2σ, not σ. Halving the widths and sharing the brow
  arcs' centre with the eyes (so a brow can never drift off its eye) separated them into a readable
  face.
  Traditional daruma form is centuries-old folk art and free to model; the specific character design
  from *As the Gods Will* is not, and is deliberately not what this is.
- **Mesh health + repair** (`oni-geo/src/repair.rs`). STL is triangle soup with no shared vertices, so
  both steps first **weld** coincident vertices, then build an **edge→face adjacency** map. Welding uses a
  spatial hash with a **3×3×3 neighbour search** (`tol = max_dim·1e-5`) so copies of a point that straddle a
  cell boundary still merge — plain grid-snapping misses those and manufactures phantom boundary edges.
  `analyze(&Mesh) -> MeshHealth` reports holes (boundary-edge loops), non-manifold edges (>2 faces),
  degenerate + duplicate faces, shell count (union-find), and winding inconsistency. **Aggressiveness was a
  real trap** (everything got flagged): (1) "degenerate" is an **aspect-ratio sliver test**
  (`2·area < 1e-6·longest_edge²`, scale- & vertex-order-invariant), NOT an absolute-area test — the old
  absolute test flagged every small triangle on a large model, *dropped them from adjacency, and turned
  their neighbours' edges into false holes* (one bad threshold inflated BOTH counts); (2) `is_clean()` keys
  only on watertight + manifold + consistent winding — **degenerate slivers and duplicate faces are reported
  but never flag** (an even-odd raster slicer tolerates them). `analyze_with_defects` additionally returns
  **`DefectEdges`** — the hole-rim + non-manifold edges as local-space line segments, pre-lifted
  `max_dim·1e-3` along the average incident-face normal so overlay lines don't z-fight the surface
  (`analyze` is a thin wrapper; one weld pass serves both). `repair(&Mesh) -> (Mesh, RepairReport)`:
  weld → drop degenerate/duplicate → **peel non-manifold fins/membranes** → **drop debris shells** →
  **unify winding** (BFS flood-fill across manifold edges, then per-shell outward flip by signed volume) →
  **fill holes** (ear-clip in the rim's best-fit Newell plane — correct for concave rims a naive corner fan
  folds over; a self-intersecting/degenerate projection falls back to a **centroid fan**; patches wound
  opposite the boundary; a 2nd consistency pass orients them). The **peel** groups faces into patches by
  flood-fill across manifold edges; at each >2-face edge only patches *terminating* there (exactly one
  face) are candidates — a surface passing through with two faces (the hull under a fin) is never touched —
  and the smallest-area candidates are dropped until the edge is down to two faces. Handles fins and the
  doubled interior wall a CSG union leaves (weld → duplicate-drop → the survivor terminates at
  incidence-3 ring edges); **two closed shells kissing at an edge have no terminating patch → honestly left
  unfixed** (deleting either would eat real geometry). **Debris shells**: a disconnected shell with bbox
  diagonal < 1 % of the largest shell's (`NOISE_SHELL_REL`) is dropped — conservative, so legitimate
  multi-part meshes (comparable shells) are never eaten. Self-intersecting-but-manifold geometry is an
  explicit **non-goal** (Netfabb-class remeshing; the commercial slicers are weak there too). Pure std
  `HashMap`/`HashSet` + glam → **wasm-clean**; unit tests in the module (`make test`). **App wiring**
  (first app): `SceneObject.health: MeshHealth` + `SceneObject.defects: DefectEdges` are computed in
  `SceneObject::new` (the single import chokepoint — covers STL/3MF/project load) and refreshed by repair;
  imports that aren't clean append a `⚠` hint to the status. **Dark-red plate tint (`COLOR_UNHEALTHY`,
  brighter `COLOR_UNHEALTHY_SEL` when also selected — red wins over selection amber) whenever
  `!is_clean()`** (holes, non-manifold edges, or flipped normals — the same predicate as the object-list
  `⚠`, so the two signals never disagree; slivers/duplicates still only inform), plus a **defect-location
  overlay** on flagged models (`add_defect_markers_to_scene`: hole rims amber-yellow `COLOR_DEFECT_HOLE`,
  non-manifold edges magenta `COLOR_DEFECT_NM` — beyond what Chitubox/Lychee show; auto-clears when repair
  turns the health clean). Repairs run via the per-row **Repair** button and a plate-level **"Repair all"**
  (Objects header, enabled only when something is flagged) — both share `repair_object_inner(idx)`
  (replaces the mesh, refreshes health+defects, drops now-stale supports/hollow); Repair-all lands every
  fix in one frame → one undo step (`scene_signature` hashes `inconsistent_winding` too, since a
  winding-only repair changes no other proxy). Detection on import + repair on click are both
  **synchronous** (brief hitch on huge meshes) — backgrounding via the hollow-style job queue is the
  noted follow-up, along with a "Auto-repair on load" preference.

## Profile schema = a versioned public contract

`ProfileMeta.schema_version` gates compatibility. Unknown fields from a newer schema are
currently **tolerated** (serde ignores them, so an older binary still loads the profile); a
catch-all that *preserves* them losslessly on round-trip is a planned refinement (it was
deferred from v1 because `#[serde(flatten)]` + the `toml` backend is fragile). `ProfileRegistry`
resolves by namespaced `id` with precedence
**User > Community-cached > Bundled**. A `PrintProfile` references a printer + resin **by id**
(loose coupling), never by embedding. This is what lets the future community library
(`onislicer-profiles` repo) grow without breaking installed clients.

**Separation of concerns (decided):** the **printer profile is pure hardware** (build volume,
resolution, pixel pitch, mirror, default format, name); the **resin profile owns all print settings**
— exposure (normal/bottom/transition/light-off), bottom-layer count, and lift/retract/rest motion (in
`base: PrintSettings`). A slice = selected printer (hardware) + selected resin (`base`). `ResinProfile`
still carries the `(vendor, material, color)` facets for display/library grouping. `PrintProfile`
(printer+resin+tuned-settings join) remains in the schema for bundled per-µm presets and export/compat,
but is **not** on the app's active path.

**Bundled catalog (expanded 2026-07).** Data is TOML embedded via `include_str!`, **one file per brand**
under `crates/oni-profiles/profiles/` (`elegoo.toml`, `phrozen.toml`, `epax.toml`, `anycubic.toml`, `sunlu.toml`,
`sirayatech.toml`); `bundled.rs` parses + concatenates them into one `ProfileFile`. Adding a brand = drop
a `.toml` + one `include_str!`. **Printers are limited to formats we write:** Elegoo `.goo` (Mars/Saturn/
Jupiter incl. Mars 5 / 5 Ultra / 4 Max, Saturn 3 / 4 / 4 Ultra 16K) and Phrozen ChiTu `.ctb` (Sonic Mini/
Mighty/Mega 8K — the non-"S" models; the "S" variants use the unsupported `.PRZ`). **Anycubic printers are
absent by design** (Photon Workshop format unsupported) — but Anycubic **resins** are bundled (resins are
printer-agnostic). **Since the app slices from `current_resin().base` (no layer-height picker), each resin
ships as separate `…-50`/`…-35` entries** (id + "— NN µm" name); the 35 µm exposure is the 50 µm baseline
scaled for the thinner layer. Resins carry `density_g_ml` (weight estimate); `price_per_liter` left 0
(region-specific → cost line hidden). **Accuracy invariant** (test `bundled_printer_specs_are_consistent`):
every printer's `build_volume_mm == resolution × pixel_size_um / 1000` (so the advertised, slightly-rounded
build volume is stored as the derived value) and `default_format ∈ {goo, ctb}`. Exposures are
manufacturer-**range** baselines (vendors publish ranges + "test on your printer"), disclaimed in each
file header; printer specs were cross-checked ≥2 sources. Phrozen `mirror`/CTB-encryption version are
"confirm on first print" (kept `mirror = none`, `ctb` unencrypted v2).

**`ResinProfile.provenance` (2026-07, user).** A **second axis** beside `ProfileMeta.source`: that one
records *who shipped* a profile (bundled/community/user, for registry precedence), this records **how
good the numbers are**. They're independent, and conflating them hid a real problem — a manufacturer's
setting and our own extrapolation looked *identically authoritative* in the picker. `Published` (the
vendor's own figure for this resin+printer+height) · `Community` (a shared profile with a real track
record) · `VendorRange` (the baseline of a published range) · `Derived` (extrapolated by us) ·
`Verified` (print-proven by the project on this exact printer + resin + height, see below) ·
`Measured` (you ran an exposure test — the only ground truth for your setup) · `Unknown`
(`#[serde(default)]`, the honest answer for a third-party file).
**`Community` deliberately outranks `VendorRange`** — the surprising bit, and the point: a vendor's
range is one lab's number for an idealised machine and ships with "test on your printer" attached,
while a profile behind 500+ users and 100+ finished prints is empirical evidence from the exact
combination. `needs_test()` therefore flags only `Unknown`/`VendorRange`/`Derived` — the line is
between numbers grounded in *this* combination working and somebody's starting point.
The bundled split is **5 published / 19 vendor-range / 26 derived**: only Elegoo's per-printer
**50 µm** figures are published, because even inside that tuned set the 35 µm entries are the 50 µm
baseline scaled, and the cross-brand tuned entries say outright they are "not first-party". So **the
entire fine-layer tier is `Derived`** — pinned by `extrapolated_fine_layer_profiles_are_never_marked_published`,
which a future genuinely-published 35 µm profile would have to change deliberately.
**Why extrapolation is the honest label, not laziness:** exposure follows the Jacobs relation
`Cd = Dp·ln(E/Ec)` — **logarithmic in layer thickness, not proportional**. Elegoo's own published
pairs show 50→35 µm needs ×0.80 on normal exposure and ×0.90 on bottom, where the thickness ratio is
0.70; our derived profiles follow that observed curve (×0.82/×0.91) rather than dividing by thickness.
That also means **no layer height makes the arithmetic "cleaner"** — a proposal to re-base the fine
tier to 30 µm was rejected on those grounds, and because it would abandon the only vendor-published
anchor we have (Elegoo publishes 50 and 35, not 30). Relatedly, UVtools' "layer height … up to 2
decimal digits" warning is a **generic default in its Suggestions system**, not a machine limit —
Elegoo themselves publish 35 µm settings for these printers, and our layer Z is exact integer
micrometres (`z_um = (i+1)·layer_height_um`, `cpu.rs`) so nothing rounds on our side.
**Fine tier re-based to 30 and 20 µm (2026-11-17, user).** This reverses the earlier refusal
recorded above, on the user's call that 20 and 30 are the conventional fine steps. Every bottle
now has 50, 30 and 20 µm rows on every printer it has settings for (pinned in
`fine_layer_profiles_are_never_marked_published`). The 30 and 20 µm rows are `Derived`: the 50 µm
row down the same logarithmic curve (normal x0.77 / x0.67, bottom x0.88 / x0.82; a bottle with a
35 µm row of its own uses its own 50 to 35 step), two and four more bottom and transition layers.
The merely estimated 35 µm rows were dropped (18 of them). 35 µm stays where it is more than our
estimate of nothing: Elegoo Standard Grey (the height Elegoo publishes beside 50, and the anchor
of the curve) and the SUNLU ABS-Like Black community row for the Saturn 4 Ultra. That SUNLU
bottle's 30 µm row on the Saturn 4 Ultra uses the researched 2.0 s / 28 s.
Added the same day: Anycubic ABS-Like Pro 2 Black (50 µm from the
upper part of Anycubic's range for its own printers, 2.0 to 2.6 s). **Print-verified row (2026-12-02, user):** Anycubic ABS-Like Pro 2 Black on the Saturn 4
Ultra 12K at 20 µm is `Provenance::Verified`, `tuned_for` that printer: the Lychee community
profile verbatim (3 x 18.5 s bottom, 6 transition, 1.8 s, waits 1/0 s, bottom 3/0 s), which the
owner prints with and found very reliable. `Verified` exists so a bundled row can say "tested"
without reusing `Measured` ("measured by you", which would be false for other users); it ranks
just under the user's own `Measured` and never asks for a test. Pinned by
`the_verified_pro2_black_row_is_the_default_on_the_saturn_4_ultra`. A project that stored a
dropped 35 µm row still finds its bottle (`oni_project::print_job` falls back from
`<id>-35` to the bottle that owns `<id>`) and opens at the nearest height the bottle has, 30 µm.

**Retuned from community data (2026-07, user).** LycheeSlicer's shared library had vetted profiles for
the exact Saturn 4 Ultra + SUNLU ABS-Like combination, and they showed our extrapolation ran **10–12 %
hot**: 2.5 s at 50 µm where we had 2.8 (500+ users, 100+ prints), 2.1 s at 35 µm where we had 2.3.
Those SUNLU `tuned_for` entries are now `Community`. Three cross-checks fell out of the same data:
the community's Mars 3 Pro figure at 35 µm is **exactly our 2.3 s**, so the *scaling method* is sound
and only the per-machine anchor was off; every Saturn 4 Ultra profile shows **"Lift/Retract Distance
Settings: off"**, a third independent confirmation of `PeelMode::Tilt`; and all four use a **1 s**
settle before curing where we had 0.5 s — matching Elegoo's own reference file, which retroactively
vindicates the UVtools wait-time warning that was dismissed here as generic advice.
**Gap this exposed (closed 2026-10-16):** community profiles set **bottom-specific waits** (the
30 µm one rests 40 s before each burn-in layer). `PrintSettings::bottom_waits` now carries them; see
the bottom-layer waits bullet under the print-time model.
UI: the label sits beside the resin picker, tinted `WARN` when `needs_test()`, with `hint()` on hover;
the resin editor has a "Settings from" combo so a calibrated profile can be marked `Measured`. The
real follow-up is the **calibration-print generator** (Tier 2) — provenance labels the problem,
an exposure test solves it.

**Printer-tuned resins (`tuned_for`, 2026-07, user).** A curated set of **first-party** profiles —
Elegoo Standard Grey on the current-gen Elegoo printers (Saturn 4 Ultra 12K/16K, Mars 5 Ultra, Saturn 3
Ultra, Mars 4 Ultra), 50 + 35 µm — from Elegoo's own per-printer setting sheet. These set
`ResinProfile.tuned_for` to the printer id, so `resin_targets_printer` shows them in the picker **only**
when that printer is selected. **Deliberately explicit, never silent** (user requirement): a tuned
profile is just a differently-named resin you pick yourself ("Elegoo Standard Grey — <Printer> · NN µm"),
its settings fully visible in the resin editor — the app still slices from `current_resin().base`, so
choosing a printer never rewrites a resin's numbers. **The resin picker groups them** under an accent
"**Tuned for <printer>**" header (resins whose `tuned_for` == the selected printer) above a "Generic /
any printer" header — so tuned vs generic is obvious at a glance instead of buried in a flat list
(headers only appear when a tuned set exists; `resin_tuned` precomputed to keep the dropdown closure
free of a `self.reg` borrow). Tuning any resin (e.g. a SUNLU one via the editor's "Tuned for" field)
makes it appear in that printer's group automatically. The dormant `PrintProfile` matched-combo /
auto-apply path is **intentionally left unused** for this reason. Scope is "high confidence only":
same-generation exposure deltas are small (the 16K panel is the main differentiator), so this stays a
short, sourced list rather than a Lychee-style matrix; cross-brand combos remain generic. Tests
(`printer_tuned_resins_target_only_their_printer`) assert a tuned resin targets only its (existing)
printer.

**Resin↔printer affinity (soft):** since exposure/lift genuinely differ per printer, `ResinProfile` has an
optional `tuned_for: Option<ProfileId>` (`#[serde(default)]`; `None` = generic/any printer; bundled resins
stay generic). It is a **UI hint + picker filter, never a slice constraint** — `build_params` still pairs
any resin with any printer. The Export-tab resin dropdown shows only generics + resins targeting the
selected printer (`reg.resin_targets_printer`, which treats a dangling ref as generic), always keeps the
current selection visible, labels the active resin ("Tuned for …" / "Generic · any printer"), and re-pins
to a valid resin on printer change (`ensure_valid_resin`, only there — not mid-edit). The resin editor's
Identity card has a "Tuned for" combo. Distinct roles: `tuned_for` = soft per-resin hint; `PrintProfile` =
the (still-unused) hard printer+resin combo.

**Owned-profiles library + Manage screen.** The registry holds the **full catalog** (bundled + user), but
the dropdowns only show the user's **owned subset** — an app-level persisted id-set `Library {printers,
resins}` (own `"library"` storage key; **not** a registry/schema concept, since the registry has no
ownership notion and `remove_*` can't restore a shadowed bundled original). `refresh_profile_lists` is the
single chokepoint: it filters `reg.printers()`/`resins()` to `library` membership, so every consumer stays
consistent. The **Manage** menu (next to File/Edit; "Printers…"/"Resins…") opens a **master-detail modal
overlay** (`manage_window`, tabbed Printers/Resins): **left** lists your owned profiles (rows index ↔
`printer_idx`/`resin_idx`; selecting one *is* the edit target) with Remove ✕ / Delete 🗑
`add_enabled(source==User)` + "Add from catalog" (catalog minus library) + Import; **right** edits the
selected profile **inline** via `printer_editor_form`/`resin_editor_form` — no separate window, no
popup-over-popup. **Library stays coherent**: fork-on-edit `lib_replace_*(old,new)` (owned built-in →
owned custom), Duplicate/Import/add-from-catalog `lib_add_*`; Remove-from-library never deletes from the
registry (re-addable), Delete does both. First run (no `"library"` key) starts **empty** and auto-opens
Manage; the ✎ pencils deep-link into the Manage overlay (right tab) with the selected profile editing. The
resin dropdown is **owned ∩ tuned-for-this-printer** (the two filters compose).

**Modal overlays.** Settings + Manage render via a shared `modal_overlay(ctx, id, title, max_size, add)`
helper (egui 0.29 had no built-in `Modal`; 0.32+ does, but this helper still owns the backdrop/stacking behaviour described here): a dimmed full-screen backdrop `Area` (**Order::Middle** —
above the panels + the startup-registered viewport overlay, since later-registered areas stack higher
within an order) that **swallows clicks** (so the panels behind don't react; click-outside closes) + a
centered card `Area` (**Order::Foreground — NOT Tooltip**: egui draws ComboBox popups at
Foreground, so a Tooltip-order card rendered any dropdown opened inside the modal *behind* itself —
"the selector doesn't open"; at Foreground the popup, registered later, stacks above the card, the
strictly-lower backdrop can never be press-raised over it, and real tooltips still top everything) with
a `Frame::window`, header + ✕, and a scroll body. Prefer the `segmented()` control over ComboBox inside
modals for small fixed choices (Manage tabs, Settings preview quality). Esc / ✕ / click-outside close it
(returns a `bool`; the caller clears its `show_*` flag). One overlay at a time (opening one clears the
other's flag).

**GUI selection + editing.** The Printer + Resin dropdowns live in the **project bar** (see
"Navigation hierarchy") — by name, from your **library**, the resin one **filtered to the selected
printer** (generics + that printer's tuned resins, see "Resin↔printer affinity" above), each with a ✎
that deep-links into the Manage overlay (right tab) editing that profile. The **Export** stage keeps
only a read-only Print-job summary, output format, the pre-flight readout, and Slice. The old
brand→type→color→µm cascade was retired in favour of the flat resin selector.
Profile editing (`printer_editor_form`/`resin_editor_form`, the Manage detail pane) is
**fork-on-first-change**: `begin_edit_*` only snapshots (no fork — just *looking* at a built-in never spawns
a `(custom)`), and the **first actual `changed`** forks a `User` copy (`fork_printer`/`fork_resin`, id/name
suffixed `-custom`) and re-selects it; further edits update it in place. **Revert** discards a fork created
this session (selected id ≠ snapshot id → `remove_*` + reselect original) else restores the snapshot;
**Delete** is disabled for non-`User` profiles. Edits apply live (`needs_rebuild`), plus
Duplicate/Export…/Import…. Registry mutation API: `upsert_*`/`remove_*`/`user_profiles()`/`export_resin`
(alongside `import_str`/`export_printer`).

**User-profile persistence** rides eframe storage (like `settings`/`recent`): `App::save` writes the
`reg.user_profiles()` delta under key `"user_profiles"`; `App::new` re-loads it after `with_bundled()`
via `merge_file(.., User)`, so user edits override bundled and survive restarts. Layer height is no
longer a separate cascade facet — it's a field on the resin's `base` (duplicate a resin to make a
35/20 µm variant).

## The new app (`oni-gui`, 2026-11)

The window around `oni-scene`. It replaced `oni-app` on 2026-12-23; the
development sandbox has no GPU, so treat rendering and input as unverified until the owner has
tried them. Logic is covered without a window (`app::tests`).

- **Modules by concern**: `app` (state, the frame, actions), `panels` (everything but the 3D
  view), `view3d` (3D view and its input), `draw` (scene to draw list), `render` (wgpu), `camera`,
  `pick`, `workers` (threads for `oni_scene::Work`), `theme` (every colour and the egui style),
  `gizmo`, `tools` (what a click means), `layers` (2D layer view), `settings` (print settings
  editor), `library` (printers and resins), `sim` (print simulator), `viewcube`.
- **The UI never edits the document.** Panels and the viewport push `Act`s; the frame applies them
  in order after the UI is built. One path for every edit, and no borrows on the document while
  it is being drawn. A numeric drag pushes `Begin` / `Commit` around its commands, so it is one
  undo step.
- **Geometry is uploaded once and drawn by transform** (`render`): a vertex buffer per mesh and
  per support structure, in its own frame, kept while it keeps being drawn; a uniform per draw
  carries transform and colour. Moving, selecting or recolouring an object uploads no vertices,
  so there is no "moving layer". Supports during a drag are drawn through
  `Object::supports_drawn`. **Buffers are positions only, indexed** (corners welded by exact
  bits, 12 B each + u32 indices, ~1/4 of the old 72 B per triangle); the flat normal is
  `cross(dpdx, dpdy)` of the world position in `fs_mesh`, taken **before** the clip `discard`
  (derivatives need uniform control flow), and its sign is irrelevant because both shadings
  face it toward the viewer. **Geometry over `INLINE_TRIANGLES` (100k) is prepared on a
  thread** (weld + the mesh's ray index), uploaded when it lands; meanwhile a draw shows what
  its `Draw::owner` showed last (`draw::owner(id, part)`, `CUT_OWNER`; 0 = none, e.g. markers),
  so a support edit or a clip-slider step never flickers. Measured on the 1.1M-triangle cones:
  the per-corner build took 23 ms and 81 MB on the UI thread (2026-12-05).
- **The plate seat is cached** (`Object::seat`): `placement_transform` is split into
  `placement_frame` / `seat_drop` / `seated`, and `refresh_transform` re-walks the vertices for
  the lowest point only when the mesh (held `Arc`, compared by pointer), scale or rotation
  changed. A drag used to re-walk the whole mesh every frame (7.8 ms per 1.1M triangles) for an
  answer a move cannot change. Pinned by `the_cached_seat_matches_a_fresh_one_after_every_change`.
- **Lowest and highest points through an extent index** (`oni_geo::ExtentIndex`, 2026-12-05,
  owner's frame-time shots: 30 ms app time per frame of a tilt drag, 16 ms of a move drag, on
  the 3.1M-triangle torso). **Golden rule (owner): a speed-up never changes a result, on any
  machine.** The index holds the mesh's distinct vertices in spatial clusters with bounding
  spheres; a query skips a cluster only when its sphere proves no vertex in it can beat the best
  so far (margin ~40× the f32 rounding), and puts every other vertex through the same
  `transform_point3(v).z` as the walk, so `seat_drop` and `top_z` return **the same f32, bit
  for bit**. A convex hull was rejected for exactly that reason: a floating-point hull can drop
  a near-coplanar vertex whose rounded value is the lowest. Max is min of the negated z row
  (negation flips rounding exactly). Built once per mesh on the renderer's thread after the
  model is on screen (1.5 s for the torso); the walk serves until then. Torso: 10.75 ms → 0.04
  ms per query; pinned against the walk by `the_index_finds_exactly_the_brute_force_minimum`
  (min and max, scaled and tilted), `axis_aligned_flats_with_ties_agree`, and the opt-in
  `real_mesh_agrees_and_is_fast` (`ONI_EXTENT_STL`).
  The move-drag cost was `App::height_of`, run on every changed frame: it built
  `world_triangles()` for the whole plate (~100 MB) to read one number. It now reads each model
  and shell through `top_z` and keeps each support structure's top per `Arc` (the cache holds
  the structure, so `Arc::make_mut` can never change one under it). `app::perf::move_drag_frame_cost`
  (opt-in, the torso with supports, the real frame without a GPU) asserts the height equals the
  old walk bit for bit on every frame: move drag 13.7 → 0.7 ms, tilt drag 0.7 ms.
- **Frame-time readout** (Preferences > View, `Prefs::show_frame_stats`, `view3d::FrameStats`):
  frame interval and app time (mean/worst over 120 frames, gaps over 500 ms dropped since the view
  only redraws on change), the renderer's CPU time, triangles drawn, GPU bytes, geometry still
  preparing. For measuring before/after, not a user feature.
- **Camera** (`camera`, tested): turntable, Z up. Orbit turns the view **about the point of the
  model under the cursor** when the drag starts (then the selection, then the look-at point) and
  that point stays fixed on screen; zoom closes in on the point under the cursor; pan follows the
  pointer exactly. Named views, fit-to-view (`F`), orthographic toggle, short eased transitions.
  Mouse: left-drag orbit, right/middle-drag pan, scroll zoom, click select, double-click centre.
- **Selection is by ray against the mesh** (`pick`), not its bounding box. Through the mesh's
  **ray index** (`oni_geo::Bvh`, median-split BVH, leaves of 8, cached on `Mesh::rays` and
  dropped by `transformed`) once built: the renderer's preparation thread builds it for every
  large mesh it shows; until then `Mesh::ray_nearest` tests every triangle (12.6 ms per 1.1M,
  paid per zoom tick and orbit start before the index). Pinned against brute force by
  `the_index_agrees_with_testing_every_triangle`.
- **The job bar** shows printer, resin (grouped by vendor, one entry per bottle) and layer height,
  and next to them which settings row is in use and whether it needs an exposure test.
- **Issues panel** (right, every stage): each island, trap, suction cup and collision as a row with layer and
  size (small suction cups only on request); a click flies the camera to it from outside the part. Islands are drawn as markers, voids
  as boxes seen through the model.
- **Gizmos** (`gizmo`, tested): Move / Rotate / Scale on the selected, unlocked object in Layout
  (keys from `Mode::key`, buttons above the transform fields). A left-drag that starts on a handle
  edits; any other drag orbits. A drag is one undo step (`Begin` ... `Commit`). The scale gizmo
  follows the object's link toggle. Handle maths is ray against axis or ring plane and is tested
  without a window.
- **Click tools** (`tools`, tested): the Prepare stage has Select / Drain / Supports. A click on
  the selected object goes through `tools::drain_click` (surface adds a hole, a hole removes it)
  or `support_click` (surface adds a support, a support selects it); a click on another object
  still selects. Esc puts the tool down, and so does leaving Prepare.
- **One support can be selected and tuned** (`App::support_sel`, `tools::support_info` /
  `tune_support` / `remove_support`): click its tip or anywhere on its column
  (`tools::pick_support`, ray against the tip and pillar segments, in front of the model), then
  set its strength and tip depth in the panel or remove it (Del; while the support tool is active
  Del never removes the model). The selection is the contact in the object's own frame, re-found
  by proximity after each regeneration. A hand-placed support carries its settings in its `added`
  entry; a generated one gets `overrides` / `depth_overrides` markers, one per support (setting
  twice replaces, reset removes). "Restore removed" clears the removal markers.
- **Layer view** (`layers`, tested): "Layers" in the view controls shows one layer from above.
  Only the visible window is sliced, at screen resolution (`layers::Window`), through the same
  `MultiSlicer` as the export, so it is sharp at any zoom. Once a printer pixel is at least a
  screen pixel the window is on the printer's own pixel grid with the job's anti-aliasing and X/Y
  compensation (the readout says "printer pixels"), and the pixel grid is drawn from 7 points per
  pixel. Never mirrored: it is the plate from above. The slicer is rebuilt only when an object's
  `PrintKey` changes; the texture only when layer, window or job change. Drag pans, scroll zooms
  about the cursor, double-click fits the plate. The layer shown is the 3D view's cut height
  (`App::clip_mm`, `layers::layer_at`), so both views share the slider; arrow up/down step one
  layer, Page up/down ten (`Act::StepLayer`).
- **A slice never waits for the checks** (2026-12-27, user): a trusted, presupported STL has to go
  from file to sliced without delay, and the export scans every layer for islands anyway.
  - It waits only for supports and hollowing on the plates being sliced (`is_plate_settled`), not
    on the others.
  - Before it starts, `App::concerns_on` shows what is **known by then**. Only too tall blocks;
    off the plate (past an edge, or sunk below it), collisions, islands and traps can be sliced
    anyway.
    Suction cups are not in the prompt, only in the Issues panel.
  - While slicing, checks are held (`Editor::hold_checks`): the ones running are stopped, and handed
    out again afterwards. Automatic checks off means off; the export's own scan always runs.
  - Afterwards `sliced.rs` shows a card that stays until closed: the export's islands, each going
    to its layer, and the resin traps once that check is done. It says so when the plate has
    changed since, and its rows no longer go anywhere.
- **The layer view follows a slice** (2026-12-27, user): it opens when a slice starts
  (`Prefs::follow_slice`, on by default) and shows the layer the slice has come to, at most ten a
  second (`FOLLOW_EVERY`); a film of every layer would be a blur. The view slices what it shows
  itself, so the export is not touched and any layer can be looked at meanwhile. Rules to keep:
  - Whatever the user does to look around (slider, step, pan, zoom, an Issues row) ends the
    following (`App::stop_following`) and leaves the layer; Follow on the card resumes.
  - Only while the plate is as it was when the slice started (`SliceRun::of`), or the layers shown
    would not be the ones being written.
  - Back to 3D, a cancelled or a failed slice puts the cut back where it was
    (`App::end_following`). Followed to the end, the layer view stays, uncut.
  - It opens zoomed to the models (`LayerView::fit_models`), not the plate, unless the user had
    zoomed in on something. Fit and double-click show the plate.
  - Slicing all plates goes through them and ends on the plate it started from.
- **`Act::Generate` turns the automatic supports back on** when the object was hand-supported
  only (`manual_only`), then generates. Points the generator could not reach are Issues rows
  (`IssueKind::Unreached`).
- **Layer clip**: a vertical slider on the right edge of the 3D view (`App::clip_mm`), in layer
  steps, cuts the view from the top down; the hollow shell is drawn while it is on.
- **Raft, tips, pillars and bracing** are folded sections under Supports and edit the object's
  own `SupportConfig`.
- **Unsaved changes are asked about** before New, Open, Open recent, Quit and closing the window
  (`Pending`, `App::resolve_pending`). Discard does not mark anything saved: if the file dialog
  that follows is cancelled, the work is still there and still unsaved.
- **Files given at startup are opened** (`App::open_given`, 2026-12-23): the first project, then
  every model onto its plate, instead of what was open last. This is what the desktop entry's
  `%F` and "Open with" on Windows use. The same function takes files dropped on the window and
  files opened from Finder; a project then goes through the unsaved-changes prompt.
- **macOS requests** (`src/macos.rs`, 2026-12-25): winit 0.30 passes on neither the files Finder
  opens nor a request to quit, and Cmd+Q would have ended the app without asking about unsaved
  work. winit's application delegate is made an instance of a subclass with those two methods.
  When winit gains them (0.31 lets an app bring its own delegate), this file can go.
- **Recent projects** (8, newest first) are kept in eframe storage under `recent`.
- **Fix from an issue** (`Act::FixIssue`, tested end to end): each Issues row has a Fix button.
  An island or unreached point gets a hand-placed support on the surface nearest to it
  (`pick::closest_on_surface`). A resin trap gets a drain hole and a suction cup a vent where it
  starts, on the plate side (`SuctionCup::vent_spot`), found by `pick::way_out`: 128 evenly spread directions from the void, each followed to the
  **last** surface it crosses, shortest wins. Following to the last surface is what makes it work
  for a cavity that is part of the mesh, where the nearest surface is the cavity's own wall. Ways
  out through the face on the plate are skipped; a vent goes out a side. The hole is
  `DrainDepth::Fixed`, the full distance to the void. In the layer view, a click on a row goes to
  the issue's layer and centres it, and issues on the shown layer are outlined.
- **Infill** is a switch with cell and strut size under Hollow, shown once the object is hollow.
- **Export** shows the estimate (cured volume from `PositionedModel::cured_volume_mm3`, cached per
  state of the plate in `App::volume_ml`; weight and cost when the resin has a density and a
  price; layers and time from `App::print_time`), the output format (a choice equal to the
  printer's own is stored as "no choice", so it follows a printer switch) and the name prefix
  (kept in the project). The suggested file name is `app::output_name`: prefix, printer, resin,
  layer height, print time.
- **Slice never starts unseen** (`App::request_slice`): asked while supports, hollowing or checks
  still run, it waits for them (`slice_wanted`; any edit withdraws it). Then `App::concerns` lists
  what makes a failed print likely (too tall, broken meshes, islands, unreached points, traps,
  cups); if there is anything, a prompt shows it with "Slice anyway" and "Cancel". Printing is
  never refused. A clean plate slices at once.
- **The cut shows the sliced layer** (`LayerView::cap`, `App::refresh_cap`, 2026-11-15, user).
  With the layer slider down, the 3D view used to show the model cut open and empty, solid or
  not. Now the layer the cut exposes is **sliced by the export's own `MultiSlicer`** and drawn in
  white at the cut height, so solid is solid and a hollow wall has the thickness it will print
  with, infill, drain holes and supports included. It is geometry, not a texture: one quad per
  run of lit pixels (`layers::cap_mesh`), a few thousand triangles through the ordinary mesh
  pipeline, so no new GPU code. Sliced over everything on the plate on the printer's own pixel
  grid, with the job's anti-aliasing and compensation, while that fits in 3000 px
  (`cap_window`); a fuller plate gets a coarser square grid. Remade only when the plate, layer
  or job changes; not drawn during a drag. The simulator shows it too (the layer being printed).
- **File dialogs never run on the UI thread** (`App::ask`, 2026-11-15, user-reported). A blocking
  `rfd` dialog stops the event loop for as long as it is open, the window stops answering the
  compositor, and the system offers to kill the app: true of every open, save and slice since
  the first version. Every dialog now runs on its own thread; its answer comes back through a
  channel as `Act::Picked(Asked, paths)` and is handled like any other action. One dialog at a
  time. What this changes in the flows: slicing re-reads the job and the plate when the file is
  chosen (`slice_to`), and "Save" from the unsaved-changes prompt remembers what it held back
  (`after_save`) and carries on once the file is chosen, or drops it if the dialog is cancelled.
  Never call `rfd` outside a closure passed to `ask`. Tests set `App::fake_pick` in place of a
  dialog.
  **That was half the fix, and the half that mattered least** (2026-12-06, owner: the "not
  responding" prompt still came on every add, open and save). The "short hitch" this bullet
  used to promise was measured on the 3.1M-triangle torso at **24 s** (add: parse + mesh
  analysis), **22 s** (save: 131 MB zip) and **33 s** (open: parse + analysis + realizing the
  supports), all on the UI thread after the dialog had closed. **Everything after the answer
  now runs on a file thread too** (`app::files`, one `FileTask` at a time, shown with a spinner
  in the status line): models are read and analysed there (`MeshAsset::new`), and the UI thread
  only adds the ready asset (`Command::Add`); a project is read and prepared there
  (`ObjectRecord::prepare`: mesh analysis + `realize`), then installed by
  `Editor::load_prepared` (`load_plates` is now prepare + that, so both give the same scene);
  a save captures the project on the UI thread and writes it there, and only the captured
  state counts as saved (`Editor::save_point` / `mark_saved_at`), so an edit made during the
  write stays unsaved. Models picked or dropped during a task wait their turn; opening or
  saving during one is refused with a message. The window will not close while a project is
  being written: it waits, then closes as asked, through the unsaved-changes check again.
  What "Save" in the unsaved-changes prompt held back goes ahead when the write lands.
  Measured after (`app::perf::file_handling_ui_thread_cost`, opt-in, asserts < 1 s): longest
  UI-thread stretch 28 ms (add), 106 ms (save), 26 ms (open). Any frame that still holds the
  window over a second prints one line to stderr with the status text, so a remaining cause
  names itself.
  **Then the work itself got faster** (2026-12-06, owner: opening "still takes a LONG time").
  On the torso, total time for open 32 s to 4 s, save 16 s to 6 s, add 20 s to 5 s, with the
  same results bit for bit:
  - **Mesh analysis** 10.5 s to 3 s. Every step was waiting on cache misses in hash maps with
    millions of entries (the torso STL stores triangles in no spatial order). The weld keeps
    its exact rule, but points with no other point within tolerance (nearly all of them),
    found by a sorted sweep (`lonely_points`), take the rule's answer directly; only the rest
    use the grid. Duplicate faces are found by sorting, adjacency is a counted and sorted
    `EdgeTable`, and one pass gives every count. Defect segments now come out in edge order
    instead of hash order. The old code is kept in the tests as `*_reference` and pinned
    (`the_fast_analysis_matches_the_reference_*`, ignored `real_mesh_analysis_*` on a real
    STL). A mutation of the lonely shortcut or the scan order fails them.
  - **Project files** store each distinct vertex once (`Mesh::indexed`), so the torso's XML
    is 255 MB instead of 696 MB and its file 54 MB instead of 131 MB. Older builds read these
    files unchanged. The model part is deflated at level 3 (same size, under half the time).
    Our own layout is read line by line on several threads (`parse_own_meshes`), and anything
    else (other tools' 3MF, any deviation) goes through `roxmltree` as before. It is pinned to
    the tree reader, including in many pieces and with signed zeros, subnormals, inf and NaN.
  - Opening prepares a project's objects on a thread each. Phase timings:
    `oni-project` `project_phases` and the open phases in `file_handling_ui_thread_cost`.
- **Simulator** (`sim`, tested; `Act::Simulate`, View menu and Export): the print played back
  layer by layer. Its clock is print time from `PrinterProfile::layer_seconds`, the same model as
  the estimate and the file, so bottom layers take their real share. In the 3D view the scene is
  drawn **as the printer holds it**: `Sim::hanging` turns the whole frame upside-down about the
  plate (a half turn about X, not a mirror image, so handedness and face winding are kept),
  with the newest layer at z = 0, the vat surface, and the plate rising above it. It is one
  matrix multiplied into `Frame::view_proj`, with the light turned back by its inverse; the clip
  stays in world z, so no shader changed. Nothing can be picked while it is open (the scene on
  screen is not where the scene is). The layer view just follows the layer. The bar under the
  view has play/pause (Space), a scrubber, the pace (whole print in 15 s to 5 min) and Close
  (Esc); arrow keys step. It closes itself when the layer count changes under it and puts the
  cut height back. Not modelled: the peel motion within a layer.
- **Look and structure (redesign started 2026-11-17, user, from screenshots in `screenshots/`).**
  The owner asked for the calm, structured look of Lychee and Elegoo's slicer. Decided: dark
  only; amber stays the accent; a tool rail on the left; one top bar. Rules now
  in `theme.rs`, to be kept:
  - **Three surface tones separate, not lines**: `PANEL` for bars and sidebars, `CARD` for what
    is raised (windows, menus), `FIELD` (darker) for values. Section titles are small muted
    capitals with air above, no rule.
  - **A field does not look like a button.** Inside `theme::form` widgets are dark and hairlined
    (a value to change); buttons elsewhere are the lighter `BUTTON`. The one action a panel is
    for is `theme::primary_button`: accent fill, near-black text (`ON_ACCENT`, about 9:1; white
    on amber was about 2:1).
  - **One label column** (`theme::LABEL_WIDTH`) for every form, so fields line up down a panel.
  - **One type scale** (18 / 14 / 11.5) and one spacing scale (8; 10 by 5 in a button).
  - **Colour is never the only signal, and hues are chosen for colour-blind eyes**: status is
    vermilion / yellow / bluish green, each with its icon; gizmo axes are vermilion, bluish green
    and sky blue; the selected model is told apart by lightness and warmth (ivory against cool
    grey), not by hue, which also frees the accent for the interface.
  - **One top bar** (`panels::top_bar`): brand and menus, the stage steps centred, the job as
    chips on the right (printer, resin, layer, the exposure in use, a gear menu for Print
    settings / Printers and resins / Preferences). The origin of the settings moved into the
    exposure chip's hover; a row that needs a test still shows a warning icon there.
  - **Issues**: what fails a print gets a row each; points the supports could not reach are one
    line that opens, since there can be dozens.
  - **Viewport**: the build volume is drawn only when the plate is above three quarters of it.
  - **A tool rail on the left** (`panels::tools`, `tools::LayoutTool` / `PrepareTool`): a 52 px
    strip of icons for the stage and the panel of the one tool that is open. Layout: Plate,
    Move, Rotate, Scale, Orient. Prepare: Hollow, Drain holes, Supports, Raft, Edit supports.
    Export has one panel and no rail. The rail is the source of truth: `App::tool` (what a click
    on the model means) is derived from `prepare_tool` every frame, and the gizmo follows
    `layout_tool`; Esc on a click tool goes to the panel beside it. X, Y and Z are three rows in
    their axis colours, so the panel is about 290 px wide where the old one needed 540. Folding
    the panel leaves the rail; choosing a tool opens it again.
  - **Void boxes** are drawn for the focused issue only, or all of them while the drain tool is
    open. The plate's front is the word FRONT at its near edge, not a chevron.
  - **Hints live in the panel of the tool**, not in the status line, which went stale the
    moment the tool changed. Markers above the cut are not drawn (they floated over the
    cross-section). Points the supports could not reach are drawn in the Prepare stage only.
    Repair is a button on the object's own row. Gizmo handles are drawn three pixels wide.
  - **Overlays belong to the tool that uses them**: the gizmo shows only with Move, Rotate or
    Scale open; the protected-side arrow only with Orient, and short, just off the surface. Drain
    rings above the cut are not drawn, like the issue markers.
  - **Every window is a `theme::dialog`** (Print settings, Printers and resins, Preferences,
    Unsaved changes, Before you slice): a card over a dimmed window, title and close button,
    a body that scrolls (`DialogBody::Scroll`) or hands its full height to columns that
    scroll themselves (`Fill`, the Library), and a footer on the panel tone that never
    scrolls away. The main action is `theme::accent_button` on the right; a secondary or
    destructive one on the left. Never taller than the window; Esc, the close button and a
    click outside close it, and the app's own shortcuts are off while one is open. Changes in
    Settings, Library and Preferences apply at once, so their main action is Done.
  - **Soft shading** (`Prefs::soft_shading`, on by default, 2026-11-17, to be judged by the
    owner): a key light from above-left of the eye (`Frame::key_dir`, turned with the
    simulator's hang), a sky/ground term so undersides are darker, a small broad highlight, a
    faint light edge on faces seen edge-on, and an amber rim on the selected object
    (`Shading::Selected`, `SELECTION_RIM`) in place of an outline pass: one shader branch, no
    new pipeline. Off restores the plain light from the eye exactly. The shader is checked by
    `render::tests::the_shader_is_valid_wgsl` with naga (the version wgpu already pulls in,
    a dev-dependency), which also asserts the WGSL uniform block is the size of the Rust one,
    since the sandbox has no GPU. Software rendering (lavapipe, `make screenshots`) and the owner's
  own screenshots are how the look is checked.
- **View cube** (`viewcube`, tested; 2026-11-16, user, after Lychee's): the cube stands alone
  in the top-right corner, no card around it. The other view controls (2026-11-17, user: the
  card was cramped and misaligned) are one floating pill at the bottom centre
  (`view3d::toolbar`): 3D | Layers as a segmented pair, a divider, home / fit / perspective /
  show supports, a divider, focus. Every control is 30 pt tall; toggles that are on show an
  amber icon on a faint amber fill; the meaning is in each hover text. The cube turns with
  the camera. Each visible face is nine patches: the middle looks straight at that face, the
  rim patches look from the edge or corner they border, so 26 directions; a drag on the cube
  turns the view. It is drawn with the egui painter from the camera's own basis, no GPU code.
  `viewcube::looking_from` turns the camera without moving its target; straight up or down
  keeps the heading, squared to the nearest side. The named views stay in the View menu. The
  layer slider starts below the card.
- **Room for the view** (2026-11-17, user): each sidebar folds to a 28 px strip with a button at
  its top (`Prefs::left_collapsed` / `right_collapsed`, remembered); the folded right strip
  still shows a count when the plate has issues, so folding it never hides a problem. **Focus
  mode** (`App::focus`, `Act::Focus`, Tab, or the button under the view cube) hides both
  sidebars, the job bar and the stage tabs; the menu and the status line stay so there is
  always a way back; Tab or Esc leaves it. The simulator enters it on its own and leaves it
  when it closes, unless the user had chosen focus themselves (`focus_by_sim`). Auto-hiding
  panels were considered and rejected: the left panel is where numbers are dragged.
- **The last project is offered, quietly** (`App::resume_offer`, `view3d::resume_offer`): at
  startup, a small "Last time: <name>" card in the corner of the empty plate, with a link to
  open it and a dismiss. It never asks: it is gone as soon as any edit is made, a project is
  opened or the plate is no longer empty. Preferences can turn it off or open the project
  outright instead.
- **Plates in the app** (2026-11-17): one plate is shown at a time; everything that draws,
  picks, measures, checks or slices reads `Editor::plate_objects()` (never `scene().objects()`
  outside tests and saving). The plate strip (`view3d::plate_strip`) floats top left in both
  views: numbered chips, the current one amber, hover shows contents, resin and layer height,
  right-click removes, `+` adds. Object rows have "Move to plate" (including "A new plate",
  `Act::MoveToNewPlate`, one undo step). A change of plate, by any route, stops the simulator,
  clears the cut and refits the layer view (`App::shown_plate`). Slice slices the current plate;
  **Slice all plates** (Export panel and File menu, with 2+ plates) asks for a folder once and
  slices the non-empty plates one after another (`slice_queue`), concerns listed per plate
  first. File names say the plate when there are several: `plate-2_…`, or `<name>-plate-2_…`.
  The Name field holds only what the user typed (empty by default); its placeholder is the
  current plate's name, so it never shows `plate-1` on plate 2. Files that stored the old
  `plate-1` default load as empty.
  The project file keeps the first plate's job in its old top-level fields, so older builds still
  open it (as one plate, objects overlapping); `Meta::plates` (`resin`, `layer_height_um`) and
  `MetaObject::plate` are new and absent in older files, which open as one plate.
- **Support presets and density** (2026-11-17, user): the Supports panel is short and does not
  scroll. On top, the two choices made before generating: Preset and Density. Below them, tabs
  (`theme::tabs`, `App::support_tab`) for fine-tuning: Shape, Bracing, Placement (Spacing,
  Overhang, Lift, On model, Inside hollows). Tabs share one minimum height so the buttons under
  them stay put.
  - A preset is a `SupportShape`: tip diameter, depth and length, pillar and base diameter, and
    bracing. Not spacing, overhang or lift, so one shape works at any density (user decision).
  - Built-ins are Light / Medium / Heavy (`SupportShape::builtin`) and cannot be changed. The
    user's own (`presets.rs`, `SupportPresets`) live in the app settings under
    `support_presets`, never in a project; a project keeps the numbers only.
  - The picker reads the shape against the presets (`SupportPresets::state`): Is, Modified (from
    the preset it was last set from this session, `App::support_origin`), or Custom. The row
    shows the one action a change calls for (Save on a modified own preset, Save as otherwise);
    the rest (Revert, Save as new, Rename, Delete) sits in the `...` menu. Naming and delete
    confirmation take a row below. Built-in names and duplicates (any case) are refused.
  - Saving over a preset never changes objects already using it (user decision): they keep their
    numbers and read as modified until the preset is picked again.
  - Density is a `theme::segmented` bar (fixed segments, nothing shifts on hover) over
    `SupportDensity::spacing_mm()` (4.5 / 3.0 / 2.0 mm); Spacing stays to fine-tune.
  - Shape and Bracing are legends (`diagram::Legend`): a schematic picture on the left, not to
    scale, drawn from the object's numbers, and the fields on the right, each joined to its part
    by a leader line. The picture carries no text; values live in the fields only. Hovering a
    part lights its field and the other way around, in the same frame.
  - A legend never lets a label run into its field (user, 2026-11-17). It measures its labels:
    with room for label, field and a picture of at least 112 pt, label and field sit side by
    side; otherwise the label goes above its field and the picture takes what is left (92 to
    150 pt). Only a label wider than the whole column is cut short with "…", its full name on
    hover. Pictures scale with their width. Labels are given once, to `Legend::new`.
  - The per-support strength in Edit offers the built-ins only; its Default names the object's
    preset.
- **Preferences** (`Prefs`, Edit menu, stored under `prefs`): orbit and zoom direction,
  auto-orient quality, automatic checks (off: `Check now` in Issues, and a slice still runs them
  first), reopen the last project at startup, simulator pace.
- **Done so far**: Layout (add STL/3MF/shapes, drop files, arrange, gizmos, transform fields with
  linked scale, auto-orient, repair, lock, rename, remove), Prepare (hollow, drain holes,
  generate/clear supports, manual supports with per-support strength and tip depth, raft and
  bracing settings), layer clip, 2D layer view, Export (job summary, print time, checks, slice to file), projects (open/save/recent, unsaved prompt),
  undo/redo. Also infill, fix-from-issue and the print settings editor (see "Resins by bottle").
  The library window covers printers, bottles, import and export. Simulator and preferences are
  in. Everything the old app did that was meant to be kept is here, and the old app is
  retired (2026-12-23). **Next: the owner's trial of this one** (and moving the stored resin
  schema to per-bottle, see "Staging").

## Resins by bottle (`oni-profiles::resin`, 2026-11)

The model the rewritten app uses, replacing "one resin entry per combination" in the UI. Decided
with the user: **one `Resin` per bottle**, holding `SettingsRow`s keyed by layer height and an
optional printer, each with its own provenance and source.

- `Resin::resolve(printer, layer_height)`: a row tuned on that printer, else a generic row, else
  one **borrowed** from another printer (`RowMatch::Borrowed`, always `needs_test`). Among rows for
  the same key the user's beats community beats bundled, then better provenance first, so a user's
  edited copy of a row replaces the one it was made from.
- `Resolved::describe` gives the origin line (`Tuned for this printer · community-proven`).
- `nearest_layer_height` keeps a layer height across printer and resin switches where it can.

**A changed setting is the user's own row** (decided 2026-11-14, user; the alternative was the
old app's duplicate-first "(custom)" forks). `ProfileRegistry::set_user_row(resin, printer,
settings, provenance)` stores a `User` row for that bottle, **tuned for that printer**, at the layer
height the settings carry; it outranks the row it was made from and leaves it untouched, and
`remove_user_row` brings the original back. Saving at a layer height the bottle has none for is how
a new layer height is started. The row's profile id is `<bottle id>/mine-<printer>-<um>`:
deliberately longer than the bottle's id, because the bottle's id is the shortest id among its
rows and must not change when a row is added (the job stores it). The row is unverified
(`Provenance::Unknown`, so the job bar asks for a test) until the user marks it tested
(`Measured`). In `oni-gui` this is the "Settings…" window (`settings.rs`, `Act::SaveSettings` /
`ResetSettings`): every change saves at once, there is no separate save step. User rows persist in
eframe storage under `user_profiles`, the same key and format the old app uses.

**The library is extended, never edited** (2026-11-14). Three mechanisms, one rule: nothing
shipped with the app is changed, and everything the user adds can be taken back.

- **`BottleDetails`** (`ProfileFile::bottles`, by `short_name`): the user's name, vendor, density
  and price for a bottle, applied on top of the profiles in `resins_by_bottle`. This is how a
  bundled resin gets a price. An entry with nothing set is removed.
- **A bottle of the user's own** (`add_bottle`): starts as a copy of a listed resin's settings for
  the job's printer at each of its layer heights, **generic and unverified**. Its first row
  carries the bottle id `user/<slug>`, the others `user/<slug>/<um>` (longer, so the first stays
  the head). On such a bottle `set_user_row` changes the row in use **in place**: there is no
  original underneath to keep, so no second row is stacked. `remove_bottle` only takes a bottle
  whose rows are all the user's.
- **Printers**: `save_user_printer` under a bundled id is the user's copy standing in for it
  (`original_printer` finds the shipped one, `reset_printer` puts it back); `add_printer_like`
  makes one of the user's own under `user/<slug>`, which `remove_user_printer` takes. The build
  area is always derived from resolution times pixel size in the editor.
- `export_bottle` / `export_printer` write a `ProfileFile` as TOML; `import_str` takes one in as
  the user's, all or nothing.

In `oni-gui` this is the "Library…" window (`library.rs`): Resins and Printers tabs, a list and
the details of the pick. `App::library_changed` re-lists the bottles and re-finds the job after
every change, and un-chooses a printer or resin that no longer exists. The old app's "owned
subset" of the catalog is not carried over: the pickers list everything.

**Staging.** The stored schema is still `ResinProfile` (one per combination), which the old app
edits. `ProfileRegistry::resins_by_bottle()` builds the new model from it by grouping on
`short_name` (already defined as "names the bottle, shared by its variants"). A project file still
stores the row's profile id in `resin_id`, so old and new builds read each other's files. When the
old app is deleted, the stored schema becomes the per-bottle one and the bundled TOML is rewritten.

## Build & dev workflow

The host needs **only Docker** — no local Rust. Everything runs in the builder image.

- `make image` — build the builder (zig + cargo-zigbuild + targets). Run once.
- `make build` — cross-compile the CLI (Linux x86_64+arm64, Windows x86_64) + wasm gate → `./dist`.
- `make app` — build the native GUI for this host.
- `make package-linux` — the Linux release downloads, see "Releases".
- `make test` / `make clippy` / `make fmt` / `make clean`.
- `make site` / `make site-pictures` — the website, locally, and its pictures (see "The website").
- `make docs` / `make docs-pictures` — the documentation, built from `docs/`, and its pictures.
- `make screenshots` — the README pictures (`docs/screenshots/*.png`, 2026-12-02, user). Ignored
  tests in `crates/oni-gui/src/app/shots.rs` drive the real `oni-gui` app through
  `egui_kittest` at a fixed size, job, camera and order of steps, wait for all background work,
  and render through wgpu on **Mesa's lavapipe** (CPU Vulkan, in the builder image): no GPU
  involved, so the pixels are the same on every machine and change only when the app does.
  Two scripts, one per model (2026-12-23, user: a wider range of objects and features), each
  runnable alone by name: `readme_screenshots_sukuna` (Anycubic ABS-Like Pro 2 Black, 20 µm:
  orient, hollow + infill, layers, settings) and `readme_screenshots_oni` (Elegoo Standard Grey,
  50 µm: supports, edit, export, simulator, raft, layout, library). Since 2026-12-28 (user) our own
  oni is the example everywhere, and Sukuna the one real-life print. Sukuna is not ours to ship: it
  is read from the ignored `screenshots/` (`option_1_torso_grin.stl`, exported Y-up and stood up by
  the script). **Our pictures show good practice**: the oni is hollow, drained, vented and
  supported, and the scripts stop when anything is left under Issues.
  The oni takes minutes; Sukuna takes tens of minutes, almost all of it print-resolution
  island scans of a 3 M-triangle mesh at 20 µm. `ONI_SHOTS_STOP_AFTER=<name>` stops a script
  after one picture, `ONI_SHOTS_OUT` redirects. Outside Docker it needs lavapipe on the loader
  path (`VK_ICD_FILENAMES`). Screenshots use the app's default support settings, so nothing
  stands on the model.

Cross-compilation of the CLI and the Linux app uses **cargo-zigbuild** (Zig as the cross C linker).
The Windows and macOS apps are built on their own systems, on GitHub's runners: Apple's frameworks
are not in the image, and MSVC is what the Windows graphics libraries are made for.

### Duplicate, mirror and place on face (2026-12-29)

- **Mirror flips the mesh, not the transform** (`Mesh::mirrored`: one coordinate negated, triangles
  turned round). No negative scale reaches slicing, hollowing or the project file, and negating
  rounds nothing, so mirroring twice is the identical mesh. The user mirrors along the **plate's** axis:
  the mesh is mirrored along its own axis of the same name and the other two rotations change sign.
- Holes, the marked side, support edits and the shell go along. Built supports are mirrored too for X
  and Y, so tuned supports are not lost to a new detection; for Z they are generated again. The infill
  lattice is its own mirror image about the mesh's origin, which keeps supports inside standing on it.
- **A copy shares the mesh, shell and supports** with the original (`Object::duplicate`). It goes to
  the nearest free spot (`arrange.rs`, `free_spot`) and never moves what is there.
- **The project file stores a shared mesh once** (2026-12-29): one `<object>`, an `<item>` per copy
  (plain 3MF), and `MetaObject::mesh` says whose it is. Versions up to 0.3.1 pair meshes and objects by
  position and silently drop the rest, so they must refuse such a file: `schema` is then the text
  "needs OniSlicer 0.4.0 or newer" where they expect a number, which their error shows. Without shared
  meshes the file is unchanged. An unknown `schema` is refused with its own text; use that for the next
  layout change too. A missing mesh is an error, never a dropped object.
- **Saving stops at the size loading accepts** (`MAX_PART_BYTES`): 9 copies of a 3 M triangle model
  used to save and never open again.
- Opening analyses a shared mesh once, and copies wait for one hollow shell together: a `HollowKey` is
  everything a shell depends on, and copies have the same mesh stamp.
- **Place on face** levels everything within 0.1 mm and 3 degrees of the clicked triangle by area
  (`tools::face_down`), because one triangle of a scanned base can be far off.

### Scenes from Lychee (`oni-project::lychee`, 2026-12-30)

**File > Open** and a drop read `.lys`; nothing writes it. It becomes a new, unsaved project
(`App::install_lychee`), never listed under Open recent.

- **Our own reader**, after the published work of DragonFruit (mesh specification and import plugin,
  MIT) and Breadslicer (`sc-lys`, Apache-2.0). No code copied; both are thanked in the changelog.
- **A maker's lock is kept**: a model with `no3dExportable` or `proSlicingOnly` is left out and named.
  Do not add a way around it.
- **Poses were checked, not believed**: turns are about the plate's X, Y, Z in that order (glam's
  `XYZ` is the other way round), `position.z` is the *lowest* point, `x, y` are from the *middle* of
  the plate. In a public Lychee 7.6 scene the trunk's tip then ends exactly where its branches meet
  it; every other order misses. Pinned by `a_turned_and_stretched_model_stands_where_it_did`.
- **Contacts come along, columns are ours.** Each contact becomes a `ManualSupport` with its own
  `contact_radius_mm`, which the pull estimate never changes: rounding a 0.6 mm tip to our nearest
  class would weaken it unseen. Weak ones still show under Issues. Lift, pillar, foot and tip length
  are the most common ones in the scene.
- Resin settings are not taken over. Not brought along: solid blocks in a hollow model, cutting
  models, their raft's shape (ours is used if theirs was on).
- **Saved before it was loaded** (`LycheeScene::saved_unloaded`): every model has `isOnScene: false`
  and `loaded: false`, the meshes are in the file and the supports are not. The owner's 19-model
  Sukuna scene is like that. Those models are opened, on the plate. In any other scene a model that
  is off the scene stays out.
- Tried on four scenes: two public ones (a bare model; one part with seven supports), that Sukuna
  scene (two plates, 22 s and 1.5 GB to open) and a pre-supported 122 mm base with 723 supports, 7
  drain holes and a cavity. Of those 723, 687 were built on the same spot and 18 a little
  beside it; 18 were not built, of which 5 are reported. That took 44 s on five laptop cores, so the
  message says it is still going on. 12 loose pieces under 0.5 mm² remain; 11 had no support in
  Lychee either. Whether its drain holes point the right way could not be told from our checks.
  Infill and mirrored models follow the descriptions and are untested on a real file. `real_scenes` in its tests reads a whole folder of them.

### Releases (2026-12-25)

- **Linux first**, x86_64: AppImage, `.deb`, `.rpm`, Arch package and `.tar.gz`, all from one build
  and one staged tree (`packaging/linux/package.sh`, run by `make package-linux`, output in
  `dist/release`). The release workflow calls the same make target, so a download can be
  reproduced at home. ARM Linux when someone asks.
- **Windows** (0.1.1), x86_64: `packaging/windows/package.ps1` makes an Inno Setup installer and a
  `.zip`. The C library is linked in (`+crt-static`), so Microsoft's runtime is not needed. The
  installer is per user by default and needs no administrator. `.oni` opens in OniSlicer; for STL
  and 3MF it only joins "Open with".
- **macOS** (0.1.1): `packaging/macos/package.sh` makes **one** disk image for Apple Silicon and
  Intel, so nobody has to know which Mac they have. macOS 11 or newer.
- **Neither is signed** with a paid certificate, so both systems warn once (README, Install). The
  macOS app has an ad-hoc signature, because Apple Silicon starts nothing without one.
- **Neither is tried by hand while developing.** The release run stands in: it
  installs each download, slices with it, opens files in the window and keeps pictures of the
  screen (artifacts `pictures-*`). Look at them before publishing. GitHub's Intel Macs may have no
  usable graphics, so there a window that does not open is not a failure.
- **The app links only the C library**, and zig pins that to glibc 2.28. Everything else (Wayland,
  X11, EGL, Vulkan, D-Bus) is opened at startup, so no packaging tool sees it: the dependencies in
  `packaging/linux/nfpm.yaml` are kept by hand, and `packaging/linux/try.sh` checks them in clean
  containers of five distributions. For the same reason the AppImage bundles no libraries.
- **To release**: set the version in `Cargo.toml` (a build then updates `Cargo.lock`), add a
  `CHANGELOG.md` section (it becomes the release page) and a `<release>` line in the metainfo file, then push the
  tag `vX.Y.Z`. The workflow runs all CI checks, builds, and makes a **draft**; publishing it is
  done by hand. A tag that differs from `Cargo.toml` fails.
- **Third-party licenses** go into every package (`packaging/notices.sh`, cargo-about). A dependency
  under a license that is not on the list stops the packaging.
- `onislicer --version` answers without a window, for checking a package.

Toolchain is pinned in `rust-toolchain.toml` for reproducibility: **1.99.0** as of 2026-10 (raised
from 1.92; egui 0.36 needs 1.95). The same version is pinned in four places that must move together:
`rust-toolchain.toml`, `rust-version` in the workspace manifest, the `FROM rust:` line and the
`RUST_TOOLCHAIN` argument of `docker/builder.Dockerfile` (the image installs the pinned toolchain
itself, so a `docker run` never downloads one), and the three `dtolnay/rust-toolchain@` steps in CI. **Zig stays at
0.13.0 on purpose**: newer Zig changes the default glibc that `cargo-zigbuild` links the Linux CLI
against, which would silently raise the minimum distro. Bump it only together with an explicit
`--target x86_64-unknown-linux-gnu.<glibc>` and a check on an older system.

**Dependency currency is now enforced by CI** (2026-09). A `Security audit` job installs
`cargo-audit` and fails on any advisory affecting a locked dependency; before it existed, 96
packages had drifted behind their latest release unnoticed. Vet a new hit before silencing it,
and prefer a bump over `--ignore`. One is ignored: RUSTSEC-2026-0724 in zbus 5 (2026-12-28), which
only `egui_kittest`'s `eframe` feature brings in, through accesskit, for the tests. Even egui 0.38
and the latest accesskit need zbus 5. CI checks that zbus stays out of the program itself; remove
the exception when accesskit moves to zbus 6.9 or newer.
Two later ones (2026-12-30) had fixes within zbus 5 and were updated. `cargo update -p` also moved
Windows crates back to older `windows-sys` versions then: look at the `Cargo.lock` diff and keep only
what was meant, checked with `cargo metadata --locked`.

**Current GUI stack (2026-10):** egui/eframe/egui-wgpu **0.36**, wgpu **30**, egui-phosphor **0.14**,
glam **0.34**. The step from 0.35 / wgpu 29 was small: wgpu 30 made `VertexState::buffers` a slice of
`Option<VertexBufferLayout>`, egui 0.36 turned dropped files into `Arc<dyn DroppedFile>` (read the
path with `.path()`), and glam 0.34 removed the deprecated `*_rh` camera constructors.
`Camera::view_proj` now uses `glam::camera::rh::{proj::directx, view::look_at_mat4}`: wgpu wants
NDC depth in [0, 1] with Y up, which is the `directx` module (`vulkan` flips Y, `opengl` maps depth
to [-1, 1]). The test `view_proj_matches_the_pre_glam_034_formulas` reproduces the old glam 0.33
maths and asserts the new matrices match, which is the check the earlier note asked for in place of
an eyeball comparison. The `egui-phosphor` ceiling described below is gone (0.14 targets egui 0.36).
The one `cargo audit` notice left is `ttf-parser` marked unmaintained (RUSTSEC-2026-0192), pulled in by
winit's `wayland-csd-adwaita` feature for GNOME window decorations; informational only, and winit
0.30.13 is the latest release.

**The egui 0.29 to 0.35 / wgpu 22 to 29 migration (2026-09)** is worth recording because two of
its constraints are not obvious:

- **egui and wgpu are one upgrade, not two.** `egui-wgpu` pins an exact wgpu major (0.35 requires
  wgpu 29), so the 148 wgpu call sites and the 312 egui ones move together or not at all.
- **`egui-phosphor` sets the ceiling** for egui: it names the egui version it works with, so an
  egui upgrade waits for its release. Going past it means vendoring the crate: it is used
  in exactly two places (the `icons` module's 16 re-exported constants, and one `add_to_fonts`
  call), so the cost is a committed Phosphor TTF plus a small constants module, not a rewrite.
- eframe's `App` trait replaced `update(ctx)` with **`ui(root_ui)`** plus an optional `logic(ctx)`,
  and egui merged `TopBottomPanel`/`SidePanel` into one **`Panel`** shown *into* a `Ui` rather than
  registered on the `Context`. `Area` still takes a `Context`, which is why the modal overlays and
  the viewport overlay were untouched. Other renames: `Rounding` to `CornerRadius`, `Margin` to
  integer values, `Frame::none()` to `Frame::NONE`, `ui.close_menu()` to `ui.close()`,
  `ctx.style()`/`set_style` to the per-theme `all_styles_mut`.
- *(Superseded 2026-10, see above.)* `Camera::view_proj` kept glam's deprecated `*_rh`
  constructors because the convention-named replacements differ in NDC depth and Y direction and a
  wrong pick renders a plausible but subtly wrong viewport.

**Quality invariants (2026-10 audit).** Each of these fixed a real defect; keep them.

- **Geometry is shared, never copied.** `PositionedModel::{mesh, hollow_shell, supports}` and the
  app's `SceneObject::{mesh, hollow_shell, supports}` are `Arc`s. Undo snapshots, every
  `rebuild`, background jobs and saves used to deep-copy every mesh (a 30-step history held 30
  copies of each). Change geometry by building a new mesh, or through `Arc::make_mut`, which
  copies only when shared. `SceneObject::transform()` (backed by `oni_geo::placement_transform`)
  is the way to get a placement matrix; `positioned()` only when a model is actually needed.
- **The plate volume is cached** in `App::plate_volume_mm3`, refreshed by `rebuild`; the Export tab
  shows the estimate every frame and must not walk the triangles to do it.
- **The model is filled by winding number, not even-odd** (2026-11). Even-odd cancels wherever two
  shells of one mesh overlap, so kitbashed models, nested solids, doubled shells and pre-supported
  files printed with voids (two overlapping cubes sliced with the overlap empty).
  A consistently wound mesh (`Mesh::is_consistently_wound()`, the same test as
  `MeshHealth::inconsistent_winding`, cached and seeded by `analyze`) is filled by winding number
  throughout. Otherwise `Mesh::winding_faults()` (`repair::WindingFaults`, cached, index-based so
  it holds in any placement) gives each face's shell and the **suspect** faces: those outside
  their shell's largest consistently oriented patch (plus both faces of a clash inside one
  patch). The slicer fills a shell **even-odd only on layers whose plane crosses one of its
  suspect faces** (world-Z ranges built in `CpuSlicer::new`), winding number everywhere else,
  and unions the two (`Crossing::PARITY` beside the winding and carve counts). Why per layer: a
  flipped face can only break the count on a cross-section through it, and a whole-mesh (or
  whole-shell) fallback turned the V3 cones' raised lettering into sealed pockets over a fold
  6 mm higher. **Exception, `everywhere`:** a clean shell facing the other way from the largest
  shell (a modelled cavity) next to a broken shell puts the whole mesh on parity, since filled by
  winding alone it would print solid. "Other way" is relative to the largest shell, so mirrored
  placements and inside-out exports read the same. Repair unifies the winding, so repairing a
  flagged mesh is what moves it fully to the union fill.
  `intersect_triangle_z` returns its segment **oriented by the triangle's winding** (from the
  vertex order, never a computed normal); the crossing sign comes from that. The hollow shell is
  cut out by its **own parity**, tracked beside the body's winding, never summed into it: summed,
  a cavity under two overlapping body shells stays filled (2 - 1). Support solids stay even-odd
  (our own clean manifolds, one region each). Behaviour to know: a cavity modelled with
  inward-facing walls stays empty; a nested shell with outward-facing walls is now solid.
  Any code that edits `Mesh::triangles` in place must build a new `Mesh` (the answer is cached).
- **An unbalanced scanline is re-sampled, never filled as found** (2026-11). A scanline exactly on
  a contour vertex can lose a crossing (two triangles compute the shared vertex a rounding step
  apart), which used to drop the row or fill the space between parts: 3 rows on a 60-layer,
  40-sphere 12K plate. `rasterize_into` checks that entries and exits balance and, if not, samples
  up to `SCAN_RETRIES` times a hair higher. Pinned by
  `a_scanline_through_a_contour_vertex_is_not_dropped`. This is the degeneracy behind the false
  one-pixel islands and the reason `trap.rs` voxelizes with grayscale sampling.
- **Mirror last.** `CpuSlicer::rasterize_into` composites unmirrored into one shared frame;
  `MultiSlicer` then erases drain holes, applies X/Y compensation and mirrors once. Holes are
  world-space, so carving them after the flip put them on the wrong side of a MirrorX panel (every
  Elegoo printer), leaving cavities sealed. Pinned by `drain_holes_follow_the_model_on_a_mirrored_panel`.
- **The slice driver keeps one picture per core** (2026-12-30; it used to slice in batches and write
  on one core). The thread that slices a layer also does everything that has to look at its pixels
  (`prepare`: `FormatWriter::encoder` and `LayerRuns::of`) and drops the picture. The calling thread
  takes the small results in order (`write_encoded`, `IslandScanner::push_runs`), and no thread runs
  more than `AHEAD_PER_THREAD` layers per thread ahead of it. New per-pixel work goes into `prepare`,
  never into `push`. The file does not depend on the number of threads. A job over 1,000,000 layers
  is refused as nonsense (an infinite or absurd extent). Compared with the old version, nine files in
  all five formats, gray pixels included, came out byte for byte the same.
- **Measured against DragonFruit** (2026-12-30, its command line at 2c910f0 built with its app's
  optimization, Saturn 4 Ultra, 50 µm, `.goo`, five cores of a Ryzen 5 PRO 3500U, same cured volume,
  runs in turn on a warm laptop): our oni 6.7 s against 7.6, base horns 42 to 45 s against 74 to
  93, Sukuna 37 to 41 s against 54. Before, we took 20, 77 and 45 s. Ours includes the island
  search, theirs has none.
  Heat matters: on a cool laptop DragonFruit took 5.4, 48 and 33 s, so only compare runs in turn.
- **Writes are atomic.** `oni_core::slice_to_path` and `oni_project::save_path` write a hidden
  `.<name>.partial` sibling, sync it and rename it into place; on any error the temp is removed and
  the old file survives. A cancelled export no longer leaves a truncated print file behind.
- **Untrusted input is bounded.** `PrinterProfile::validate` / `PrintSettings::validate` run on
  import (all or nothing), on stored user profiles at startup (bad ones skipped and logged) and
  before every slice (`CoreError::InvalidProfile`). Project loads pass through
  `ProjectObject::sanitized` (`SupportConfig::clamped`, `Raft::clamped`,
  `SupportStructure::is_sane`, `SupportEdits::sanitized`), because support numbers bound loops: a
  raft margin of 1e30 made the grid walk stall. Zip parts are capped at 2 GiB decompressed. STL and
  3MF loaders drop triangles with non-finite vertices; slicer sorts use `total_cmp`. 3MF honours
  `unit` (inch, cm, ...).
- **Determinism.** Support placement breaks ties by pixel index and `repair`'s hole loops walk rim vertices
  in id order, so the same input always gives the same supports and the same repaired mesh.
- **A drag never rebuilds the plate.** While a transform is being dragged (a gizmo, or a numeric
  field being dragged), `rebuild` runs once to split the dragged object into the scene's moving
  layer (`Scene::moving_model`/`moving_lines`, with its gizmo), and every following frame only sets
  `App::drag_delta = transform_now · t0⁻¹`, which the viewport applies through the per-draw
  `object` uniform (also folded into the clip key, so the layer clip still cuts the moving object
  correctly). The full rebuild (slicer, preview, estimate, support and hollow invalidation) runs once
  when the drag ends (`update_scene`). The section cap is hidden mid-drag because the slicer is
  stale. Typed values and clicks still rebuild immediately. Changes go through
  `mark_live_transform()`; setting `needs_rebuild` from a drag handler would bring back the
  per-frame rebuild.
- **NanoDLP streams.** `zipstream::ZipStream` writes stored entries (size and CRC known up front, so
  no data descriptors) straight to the output and keeps only the central-directory list; Zip64
  records appear only when needed. The writer used to hold every layer PNG and then a second full
  copy of the zip. `oni-formats` no longer depends on `zip` (dev-dependency only, to read the
  output back in tests).
- **No per-frame polling.** Waiting states use `request_repaint_after` (`POLL_INTERVAL`, or the exact
  debounce deadline); jobs wake the UI themselves when they finish.
- **CTB exposure tables carry the transition ramp** (plain CTB v2 has no header field for it; the
  encrypted container has per-layer settings on and `TransitionLayerCount = 0`, so the table is the
  only ramp either board sees).

## The website (`site/`, 2026-12-26)

Plain HTML and CSS, published to GitHub Pages by `.github/workflows/pages.yml`; `site/README.md`
has the layout and the domain setup. Decided with the owner:

- **No JavaScript and no build step on the front page, nothing from another host anywhere.** Fonts are subset and served from
  `site/fonts`. Questions are `<details name>`, the climb through the layers is a CSS scroll-driven
  animation that stands still where that is not supported or less motion is asked for.
- **A design system other projects can reuse.** `tokens.css` holds the brand and what its colors are
  for, per surface (`data-surface`); `system.css` holds components and names no color or font;
  `site.css` is only this page. `design.html` shows it all. Mobile first, intrinsic sizes, container
  queries instead of width media queries.
- **Humble words.** What the app does today, what is unconfirmed, and other open source tools by name.
- **The mascot is an oni**, because it was in the name. `brand/mascot.svg` is the drawing,
  `site/tools/oni.py` the same character as a printable mesh, `brand/mark.svg` the logo: an oni mask
  cut into layers. The model is red in the drawing and the supports are blue in the app, after the
  story of the red oni and his blue friend.
- **Pictures come from the app**, of our own model: `make site-pictures` runs the ignored
  `site_pictures` test (`shots.rs`). A red model in them means the app found the mesh broken.
- The domain is written down only in the repository's Pages settings; the workflow fills it in.
- **The documentation is part of the site** (2026-12-28), at `/docs/`: Markdown in `docs/`, turned into
  pages by mdBook with our own template (`site/book`). `site/tools/docs.py` writes the menu into every
  page, so reading needs no JavaScript; `css/docs.js` is only the search. It also checks the links.
  One version, for the latest release; what is not out yet says "From" and the
  version it will be in, and a release takes those remarks out.
- **The example in the documentation is the built-in oni**, so anyone can follow along, and the
  ignored `docs_pictures` test does the same steps for its pictures. Change them together: angle, wall
  and holes were picked so that nothing is left under Issues.
- **The guides under "In depth"** (2026-12-30) have their own ignored test, `docs_pictures_in_depth`.
  Its picture for "Checking your print" leaves the drain holes out on purpose: it is the one that
  shows an issue.
- **The documentation is about the slicer, not about resin printing** (2026-12-28, user), for people who
  know the terms. Newcomers get a short explanation where a term first comes up.

## Inspecting `.goo` files (2026-10-16)

`oni inspect` reads a `.goo` from **any** slicer and reports what it would make a printer do, so
our output can be checked against a trusted slicer's (Lychee, CHITUBOX) without risking a printer.
It reads files only; nothing is executed, nothing reverse-engineered.

- `oni_formats::goo_read::GooFile`: bounds-checked parser, the mirror of our writer. Untrusted
  input never panics. `layer_bitmap(i)` verifies the RLE checksum **and** that the runs cover
  exactly width × height pixels (firmware decodes into uninitialised memory, so a short layer
  prints stale data).
- `oni_core::inspect::inspect_goo`: header sanity, Z steps, exposure plausibility, per-layer
  cured area, cross-sections and median pillar diameter, cured volume vs the header's claim, and
  print-resolution islands by our own `IslandScanner`. Layers decode in parallel batches (1 GiB
  budget, like the slice driver). About 17 s for a 1075-layer 12K file (9 s with `--no-islands`).
- `--compare` prints both reports and a side-by-side table: settings, the per-layer
  exposure/wait table for every common layer, the mirror flags (informational only: see `--report`),
  volume, islands.
- **Learned from Lychee's own `Cali-Dragon_v1.goo`:** its header says anti-aliasing ×8 while every
  layer is pure black and white (supports `supports_anti_aliasing = false` on the Saturn 4); our
  scanner finds 8 tiny islands (0.06 to 0.13 mm²) + 59 specks in it, a calibration point for how
  seriously to take islands that small; its volume field matches its layers exactly (mm³), and it
  writes the volume into the weight field too.
- **`--report <html>` (2026-12-04, owner asked for it as part of the project):** `oni_core::compare`
  decodes every layer of both files and compares lit pixels (grey >= 128) after **lining them up**:
  each of the four flips with the centroid shift refined +/-2 px over three probe layers. The winning
  flip is the handedness verdict (one flip = mirror images; both = a half turn), called only when it
  beats the runner-up by > 2 points of overlap. Differences within `FAR_PX` (2) of the other file
  are edge rounding; farther ones form bands of consecutive layers; a short band that vanishes
  when one file is read a layer later is a one-layer offset (a flat face on a layer boundary).
  `oni_core::report` writes one self-contained HTML page (PNG data URIs, inline CSS + chart
  script, every file string escaped, light/dark, validated colour pair: orange = only ours, blue =
  only the reference). Pictures are drawn in our file's panel frame, at true pixel aspect, and a
  shrink keeps differences visible (priority max, not averaging). **Score**: starts at 10, fixed
  deductions (undecodable 10; Z 3; exposure >5 % 3, else 1; waits 1; LED power 2; inspect problems
  0.5 each up to 2; far-difference volume 0.5 per 1 % up to 2; 0.25 per extra island up to 2;
  lift/retract and orientation unscored). It scores print success only and is shown with its
  working, never as a measurement.
- **Learned from Lychee's V3 Cones of Calibration (2026-12-04, 20 um, S4U):** settings and every
  per-layer instruction identical; pixels identical to +/-2 px except (1) the mirror above, (2)
  the parts of the raised SUCCESS/FAILURE letters (and a few dots) that overlap the base
  (layers 49-76): Lychee fills them solid, we cut letter-shaped pockets that the raised letters
  then cap (layer 77 on), i.e. **sealed hollow letters full of trapped resin**, plus 4 small
  floating specks where a base bump pokes into a pocket, (3) four flat faces timed one layer
  apart (fixed, see the tie-break bullet). **Lychee is right** (owner: its prints show the
  lettering fine): overlapping shells must union, the November fill-rule bug class. Ours cancels
  them on some path. **Fixed (same day, from the STL):** the 14 letters are clean, outward
  shells; the 1.07M-face base was judged "inconsistently wound" because the tolerance weld
  collapses ~480 slivers in a fold on a cone at z ~7.5 mm (exact-vertex topology is
  consistent), and that one verdict put the whole mesh on even-odd. Now decided per shell and
  per layer (see the fill-rule bullet). Result vs Lychee: 500/500 layers within 2 px, 437
  pixel-identical, far difference 0.001 mm2 total, no islands, score 10.0.
- **Tie-break follows Lychee (2026-12-04, owner's call):** the four one-layer faces sat exactly on
  our mid-layer cut (5.25/5.35/5.45/5.65 mm at 20 µm), and Lychee broke all four the same way. A
  face on the cut covers exactly half the layer, so neither side is more correct; agreement with
  the slicer most owners have printed with for years decides. The cut stays at **exactly** mid-layer
  (`SliceParams::plane_z_mm`, Lychee's height too: ~460 layers were pixel-identical); the tie is
  decided by `intersect_triangle_z` counting an on-plane vertex as *above*, so material that ends
  on the cut is cured and material that starts on it waits a layer. **Tried first and reverted the
  same day:** cutting 0.5 µm lower fixed the four ties but moved every sloped outline by
  0.5 µm / tan(slope), several µm on the cones' shallow slopes, and the owner's re-slice agreed
  with Lychee slightly *less* (460 vs 462 layers; 42 of 500 layers left pixel-identical to the
  previous slice). Pinned by `faces_on_the_cutting_height_break_ties_like_lychee` and
  `a_vertex_on_the_plane_counts_as_above`.
- **Tilt motion fields follow Elegoo, not Lychee (2026-12-04, owner's call):** re-reading the raw
  bytes showed `ROOK.goo` writes 0.05 in lift and retract distance **and speed** (header and every
  layer; second-stage fields 0); our old "speed 0" reading was wrong. We now write the layer height
  in all four; Lychee writes zeros. One vendor file cannot separate "speed = layer height" from a
  fixed 0.05; the printer ignores both. CHITUBOX has no Linux build, so no second sample is coming.
  Pinned by `tilt_printers_write_the_vendor_motion_fields`. Anti-aliasing: Lychee's header says ×8
  with no grey pixels; Elegoo's says off, as do we. Not copied (a header claim with no effect).

## Format notes & gotchas

- **`.goo`**: big-endian; fixed **195,477-byte** header (`HEADER_SIZE`) with two RGB565 previews
  (116² and 290²); per-layer motion block; RLE (`[tag:2][nlen:2][low4:4]`, tags 00=black/11=white/
  01=grey+value); one's-complement checksum; no encryption. `oni-formats/src/goo.rs` is a
  clean-room reimplementation mapped from the **MIT** `connorslade/goo` crate, written as a
  *streaming* writer. Guards: `header_is_exact_size` (must equal 195,477), our decoder round-trip,
  and a byte-diff vs the `goo` crate behind `--features goo-reference` (`make test-goo`). Since
  2026-10-16 we emit all four chunk types, including **diff-from-previous** (tag 0b10: a grey run
  within ±15 of the previous chunk's value, never the layer's first chunk, split at 255 pixels), so
  output is byte-identical to the reference for anti-aliased layers too (`rle_matches_reference`
  covers gradients, sign changes, the 255 split and every step size). The saving is modest (about
  3% of RLE bytes on an anti-aliased sphere: most bytes are long black/white runs, and only small
  grey steps qualify). Evidence that firmware decodes the chunk is Elegoo's published spec plus the
  reference encoder; neither vendor file we have uses anti-aliasing, so no vendor file shows one. `printing_time` carries a real estimate as of 2026-07 (see the
  print-time-model bullet); `total_volume`/`weight`/`price` are still 0. **Still confirm on hardware
  / in UVtools**: the per-layer `data_len` convention (currently marker+data+checksum), lift-speed
  units (mm/min vs mm/s; moot on tilt machines, which write one layer height there) are the likely tweaks. The
  transition ramp question is settled: the per-layer table carries it (see the `ROOK.goo` bullet).
- **Which format a printer gets comes from its maker, not from another slicer** (2026-12-29). We wrote
  `.goo` for every Elegoo, but the Mars 3, 3 Pro, Saturn 2 and Jupiter only read CTB (Elegoo's wiki,
  "USB Drive Not Inserted"; CHITUBOX's printer list agrees). Pinned by
  `every_elegoo_gets_a_format_it_reads`. The encrypted container for those and for the Phrozen 8K
  machines comes from UVtools' profiles. The CTB mirror flag (`projector_type`) follows `file_mirror`:
  UVtools and DragonFruit both write 1 for mirrored printers. No CTB file is confirmed on a printer yet.
  A project saves its format, so one from 0.3.0 would keep the wrong `.goo`: `print_job` drops it for
  these Elegoos. A plain `.ctb` on a Phrozen can be a choice and stays.
  Check a vendor's pixel pitch against its build volume: the Mighty 8K's "28 µm" is 28.5.
- **When a printer is added** (2026-12-30): its size must agree in two sources, and its format must come
  from the maker, with UVtools for which kind of CTB. Good sources: Elegoo's wiki, Phrozen's help
  center ("Printer sizes and resolutions", "Exporting file formats"), UVtools' `PrusaSlicer/printer`,
  and mslicer's `printers.toml`, which was read out of CHITUBOX. Printers left out are named with the
  reason in the brand's `.toml`. Printers that need the **plain CTB** (Mars 2, first Saturn, Phrozen
  4K, Creality LD, older EPAX) wait until such a file of ours has been opened in another program: we
  write version 2 and UVtools writes 3 or 4 for them. `site/index.html` says "the next version adds"
  until the release; merge that line into its list then.
- **RLE traps** (from mslicer's writeup): runs longer than the per-token max must be split;
  never leave undefined trailing pixels — zero-pad each row to full width.
- **`.ctb`**: `oni-formats/src/ctb.rs` writes **unencrypted** CTB (magic `0x12FD0086` v2,
  `encryption_key=0`; little-endian header + ExtConfig/ExtConfig2 + two RLE15 previews + 36-byte layer
  table + **RLE7** layers). Clean-room from catibo (BSD-2) + UVtools. CTB needs file offsets, so the
  writer **buffers all layers** and emits in `finish`. RLE7 codec is round-trip tested; the container
  has `debug_assert` offset self-checks but **must be validated in UVtools** (open questions: LayerHeader
  size 36 vs 44, RLE7 bit-0 precision).
- **Encrypted `.ctb`** (`oni-formats/src/ctb_encrypted.rs`, `FormatId::CtbEncrypted`, GUI
  "Chitubox encrypted (.ctb)", CLI `--format ctb-encrypted`): the **"CBT" container** newer ChiTu
  boards require (magic `0x12FD0107`, **v4**) — the Saturn 4 / Mars 5 generation rejects the plain
  writer above. Layout: 48-byte plaintext FileHeader → **288-byte SlicerSettings, AES-256-CBC
  encrypted** (fixed key/IV, no padding) → two 16-byte-header RLE15 previews → machine name →
  320-byte CBD disclaimer → 16-byte LayerPointer table → per layer a **88-byte LayerDef + grey-7
  RLE** (7-bit grey low bits, bit-7 run flag, 1–4 byte lengths — *distinct* from plain CTB's RLE7)
  **XOR-scrambled** per (`LayerXorKey`=0xEFBEADDE, layer index) via `layer_rle_crypt` → **signature**
  `AES(SHA-256(ChecksumValue=0xCAFEBABE))` → 4-byte v4 trailer. Crypto via RustCrypto `aes`+`cbc`+
  `sha2` (pure-Rust, wasm-clean, MIT/Apache — the wasm gate builds them). Clean-room from the UVtools
  *reader* (no source copied; the AES key/IV are format constants, not secrets). **Verified
  end-to-end**: a CLI slice for `elegoo/saturn-4-ultra` decrypts to the right bed/res/layer count,
  the integrity signature recomputes, and layer 0 un-scrambles + RLE-decodes to the exact pixel
  count. Unit tests: grey-7 RLE round-trip, XOR involution + a hand-computed keystream vector, AES
  settings round-trip. **⚠️ Still needs hardware/UVtools confirmation** of two machine-specific
  points: the **machine-name string** must match the printer's expected model token (taken from the
  profile name), and the **projector/mirror** flag (written `0`/no-extra-mirror to match `ctb.rs`,
  assuming the rasterizer already orients for the LCD). Per-layer AES (`EncryptedDataLength`) is a
  read-only concern — we never emit it. **Not yet shipped:** the v5 variant (ResinParameters block)
  and standard-CTB-with-XOR (v3/v4 magic `0x12FD0106`, plaintext settings + XOR layers) for the
  in-between printer generation.
- **NanoDLP** (`oni-formats/src/nanodlp.rs`): a ZIP of 8-bit grayscale layer PNGs (1-indexed
  `N.png`) + `meta.json` + best-effort `plate/info/profile/override.json` + a `3d.png` preview
  (zip+png+serde_json deps; PNGs `Stored`). meta.json + PNGs are well-defined; the other JSON schemas
  are sparse — **validate by importing into NanoDLP**. Buffers layers, builds the archive in `finish`.
- The GUI output-format picker lists Goo/Ctb/Ctb-encrypted/NanoDLP/Svg; CLI uses `--format` (or the
  output extension). `.ctb` is **ambiguous** (encrypted + unencrypted share it): `from_extension`
  resolves it to the unencrypted `Ctb`, so the encrypted container must be chosen explicitly (GUI
  picker, printer `default_format`, or CLI `--format ctb-encrypted`).

## Roadmap / phase status

- **Phase 1 (in progress):** STL → `.goo`/`.svg` on the desktop. Core vertical + CLI + GUI (device/
  settings, live layer preview, **wgpu 3D viewport** of plate+model with orbit camera) + Docker/Makefile
  build + bundled Elegoo profiles. The GUI is a **multi-object scene**: a list of `SceneObject`s,
  each with its own placement (rotate/scale/position), rendered in a **depth-buffered** wgpu viewport
  (offscreen color+depth texture shown as an egui image; selected object highlighted). Slicing the
  union uses `oni_slice::MultiSlicer` (slice each object, OR-composite the layers, Z-cull), so
  overlapping/touching objects are correct. New objects grid-**auto-arrange** so they don't stack.
  The `slice_to_*` APIs take `&[PositionedModel]`. The viewport supports **click-to-select**
  (`Camera::ray` unprojects + AABB ray-picking; **right-drag pans** via `Camera::basis`, scroll zooms);
  clicking blank space **deselects** (`selected: Option<usize>`).
  **Navigation hierarchy (decided)** — horizontal nav layers, each visually distinct so the
  chrome self-explains: (1) a **plain-text menubar** (`menu_bar`: bar-scoped style — 12.5 pt button
  text, tight padding, and **transparent backgrounds in every widget state** so entries read as
  links, not buttons — feedback is text-colour only (gray → bright on hover, `ACCENT` while a menu
  is open); menu *popups* keep normal styling since they rebuild from `ctx.style()`; brand = small
  amber icon + regular-weight name; **no widgets other than menus** — the view controls moved out);
  (1b) a **project bar** (`project_bar`, a `TopBottomPanel` under the menubar, `from_gray(27)`
  fill) holding the **Printer + Resin selectors** (each with an ✎ deep-link into the Manage overlay)
  and a right-aligned **build-volume readout + over-height warning**. **Decided (2026-07, user):
  printer/resin are project scope, not an Export step** — the printer sets the build volume /
  over-height check / default format and the resin sets exposure + motion, so they belong above the
  workflow stages and stay visible in every stage (they used to live three tabs deep in Export). The
  resin picker is still filtered to generics + resins tuned for the selected printer, and the
  printer/resin change side-effects (`frame_build_volume`/`ensure_valid_resin`/`needs_rebuild`,
  editor deep-links) moved here from `export_tab`; Export is now a slim read-only **Print job**
  summary + Output format + **Pre-flight** readout + Slice.
  (2) a **full-width stage band** (`stage_bar`, a `TopBottomPanel` with the darker `STAGE_BAR_FILL`
  frame directly under the project bar) holding the Layout/Prepare/Export tabs centered as **real
  filled tabs**, hand-painted (measured-width centering; 30 px tall, 14.5 pt; active = amber fill
  `ACCENT@0.85` + white text — the Slice-button treatment; hover = subtle gray fill; same switch
  semantics as the old `tab_bar`, which it replaced — the side panel now starts straight at the
  scroll content); (3) **segmented controls** inside panels via the shared `segmented()` helper
  (rounded `SEGMENT_BG` inset container, equal-width hand-painted segments, active = faint
  amber-tint fill so it stays quieter than the stage tabs; used by the Prepare tool strip at 26 px,
  the Supports Auto/Raft/Edit row at 22 px, and the Manage modal's Printers/Resins tabs).
  **Panel alignment (decided, user):** every tool panel's rows go through the **`form(ui, id, add)`**
  helper — a 2-column `egui::Grid` (**label | control**) — so labels line up in one column and
  controls in the next (the old ad-hoc `horizontal(label, input)` rows staggered because label
  widths differ). Convention: `ui.label("…").on_hover_text("what it affects")` then the control(s),
  then `ui.end_row()`; numeric fields carry unit suffixes and **every input has a tooltip**. Panels
  **show everything by default** (user-chosen over hide-behind-Advanced): the Supports "Advanced"
  `CollapsingHeader` now `default_open(true)` — all params visible on load, still collapsible; the
  `reset_btn` ↺ still marks per-field deviations. **Pre-flight surfacing:** the unified traps+islands
  check is a shared `preflight_section` shown in **both** the Hollow and Drain tool panels, Export
  shows an `export_preflight` summary above Slice, and Slice itself runs it + gates via the
  `preflight_gate_window` modal (see the pre-flight contract note above).
  The **view controls** (Projection + 3D/2D combos, and a **Supports** visibility checkbox) float in
  `viewport_overlay`: an `egui::Area` pinned **snug in the central rect's top-right corner** (pivot
  RIGHT_TOP, `VIEW_OVERLAY_MARGIN` = 12 px; `fixed_pos` against the computed rect tracks
  banner/simulator stacking; input is claimed only over the pill, so orbit/click pass through
  elsewhere). The **Supports checkbox** (`Settings.show_supports`, persisted, default on) appears
  only when an object has supports; unchecking skips `add_supports_to_scene` in `rebuild` so the
  support+raft geometry stops occluding the model and the trap/drain/defect markers — **view-only**
  (never touches `positioned_for_slice`, so export always includes supports). Forced visible (and the
  checkbox greyed) while the Supports ▸ Edit tool is active — you must see what you edit — and in 2D;
  exiting edit re-hides via the existing rebuild-on-`support_edit_active()`-flip. (Transparency
  instead of hide would need a per-vertex alpha channel + a depth-sorted transparent pass; hide fully
  serves the diagnosis goal.) The clip slider shares that edge, so
  `clip_track` starts its track 58 px below the viewport top — overlay and top handle can't collide
  at any handle position.
  **Workflow stages (`enum Tab`): Layout → Prepare → Export** (Lychee-style), gating what a left-drag
  does so the model never moves by accident:
  - **Layout** (`layout_tab`): Objects list + the selected object's Transform. The **only** stage with
    active **transform gizmos** (`gizmo_mode`: Move/Rotate/Scale toggle — there's always one; the old
    `None` mode was **removed 2026-07** as redundant with per-object lock and "leave Layout to just
    inspect") — translate/scale arms (ray-vs-axis, `closest_axis_param`) + rotate rings
    (ray-vs-ring-plane, `ray_ring_angle`/`pick_gizmo_ring`), per-vertex-colored lines (Move arms =
    wireframe arrowheads, Scale = cubes). **Gizmo-only manipulation**: a left-drag moves/rotates/scales
    **only** when it grabs a gizmo arm; a drag on the body or empty space **orbits** (there is no
    drag-to-move-on-plate — removed). Precise nudging via the Rotate/Size/Scale/Position DragValues
    (Size + Scale are **per axis** behind a link toggle — see the non-uniform-scaling bullet; the
    Scale gizmo honours that lock, stretching one arm when unlinked).
    **Per-object lock (`SceneObject.locked`, 2026-07, user):** a generic lock (not per-property — one
    toggle, industry-standard) so an object can't be nudged by accident. Toggled from a lock icon in
    the Objects row (closed accent lock when locked); when the selected object is locked the gizmo is
    hidden + non-interactive (drag orbits — this is what `None` used to do), the whole Transform
    section is `add_enabled_ui(false)` with a Locked banner + Unlock button, and `arrange()` skips it.
    Gated in the viewport via a `selected_locked` bool hoisted before the `vp` borrow. **Persisted**
    (`ProjectObject.locked` + `MetaObject`'s `#[serde(default)]`, round-trip-tested).
    **Object naming:** imported objects take the **file stem** (`file_stem`; multi-mesh files get
    `stem 2/3/…`) — the 3MF importer only hands back placeholder `object N` names, so the app overrides
    them at import. The Objects row shows a `truncate_name(…, 22)` label with the full name on hover.
    **User rename** (2026-07): right-click a row (context menu → Rename) *or* double-click it → the
    label swaps for an inline `TextEdit` (`App::rename = Some((idx, buf))`, `rename_focus` grabs the
    caret once); **Enter or click-away commits** (empty = keep old), **Esc cancels**, and it's dropped
    if the list changes (remove). The name is already persisted (`ProjectObject.name`), so a rename
    survives save/load — no new plumbing.
  - **Prepare** (`prepare_tab`): Lychee-style **one tool at a time** — an object picker row (switch
    objects while a tool captures clicks) + a segmented **tool strip** (`PrepareTool`: Hollow |
    Drain holes | Supports) showing exactly one contextual panel (`hollow_panel`/`drain_panel`/
    `supports_panel`). The active tool owns viewport clicks: Drain places/removes holes,
    Supports▸Edit edits supports; **Hollow is the neutral default** (no click behavior, so clicks
    still select objects); Esc from any tool → Hollow (guarded against open modals, which consume
    Esc themselves). The Supports panel has **sub-mode pills** (`SupportsMode`: Auto | Raft | Edit —
    `supports_auto_view`/`raft_view`/`supports_edit_view`); Auto keeps Density/Strength presets
    primary (labels **derived from the object's config**, "Custom" when hand-tuned — never stored)
    with the numeric tuning (overhang/spacing/radii/on-model/elevation) in a collapsed
    **"Advanced" `CollapsingHeader`** whose clamps run unconditionally outside the foldout (presets
    write those fields while it's closed); Generate/Clear show for Auto+Raft only.
    **Reset-to-default convention (`reset_btn`, app-wide):** a parameter that deviates from its
    default grows a small frameless weak ↺ right after its widget (hover: "Changed — reset … to its
    default"); at the default it renders **nothing**, so panels stay clean and the icon doubles as
    a "this was changed" marker when opening someone else's project. Per-widget for standalone
    scalars, **one icon per tight group** (the whole Bracing block resets as one), and never where
    the default would destroy work (a raft's default style is None — the raft *Type* has no reset).
    Applied across Supports ▸ Advanced, Bracing, and the Raft parameter rows; use it for any new
    numeric setting. Tool state is
    the `prepare_tool`/`supports_mode` enums (transient, not persisted, not undoable), mutated only
    via `set_prepare_tool`/`set_supports_mode` (clear the marker selection + rebuild exactly when
    `support_edit_active()` flips) and `reset_prepare_tools` (tab switch + project load: back to
    Hollow, Edit demoted to Auto so click capture never silently resumes). These replaced the old
    independent `placing_drain`/`editing_supports` booleans; the viewport dispatch reads the
    hoisted `drain_tool_active()`/`support_edit_active()` predicates. No gizmos drawn/picked in
    Prepare, so working on holes/supports can't nudge the model.
  - **Export** (`export_tab`): printer/resin selectors + Slice.
  Gizmo draw + pick are gated on `self.tab == Tab::Layout`; switching stage sets `needs_rebuild`
  (refreshes gizmo visibility) and resets the Prepare tools.
  A **full-width app status bar** (`status_bar`, a bottom panel added before the side panel so it
  spans the window) shows the last action (left, truncating) and `tool_hints()` (right): the
  click/Del/Esc key hints for whichever tool currently captures clicks, suppressed in the simulator
  and 2D view. The per-section weak hint texts were removed in its favour — panel bodies carry
  state, the status bar carries how-to.
  Gizmos pivot about the bbox center: `place_on_plate` centers the mesh on its bbox center (then
  `drop_to_plate` re-seats it), so scale/rotate happen in place. Rotate maps each ring to one Euler
  component (simple, no pivot-TRS refactor). Cached per-object world AABBs in `object_aabbs`. A **Settings** window
  (`Settings` struct / `show_settings`) holds user prefs — **invert vertical orbit** (default on),
  **offer resume on startup** (default on), **show supports** (default on; the viewport-overlay
  Supports checkbox, see the view-controls note above), and **mask preview quality** (`PreviewQuality`:
  Fast 1024 px/no-AA · **Balanced 2048 px + 4× gray AA (default)** · Crisp 4096 px + AA — sets the
  resolution the 2D mask + 3D cut cap are sliced at; `preview_params = downscale_params(full,
  q.max_px())` with AA forced per tier). **The preview is a downscale of the printer, never the
  export**: exported files always slice at native resolution — a Ø1.2 mm pillar is ~6 preview px at
  Fast (reads square/jagged; a user bug report) but ~63 px in the exported file. Preview AA is a
  *shape-fidelity* choice independent of the resin's print AA: the cap shader alpha-tests (≥0.5) a
  **linear-sampled** R8 texture, so grayscale coverage reconstructs a smooth sub-texel contour; the
  2D view texture is uploaded `LINEAR` for the same reason. Tier costs are measured worst case
  (plate-filling layer, re-sliced per clip-drag frame on the UI thread): ~1.5/20/80 ms — raster is
  bbox-limited, so typical models cost far less. **Settings + a recent-projects list persist**
  across sessions via eframe storage (`App::save`/`get_value`, keys `settings` + `recent` + `user_profiles`).
  **The extension is `.oni`** (2026-12-24, owner; its only other known use is OpenNI depth-camera
  recordings; `.osl` was rejected, Blender uses it for shaders).
  **Projects** Open/Save as `.oni` (a 3MF/OPC package — `oni-project`): meshes + build
  transforms in standard 3MF parts, our printer/settings/placement **+ the selected resin id** in
  `Metadata/onislicer.json` (the saved resin is re-selected on load if present; its `base` is then
  the active settings). **Save** (`Ctrl+S`, File ▸ Save) overwrites the open file in place — the live
  path is tracked in `App::project_path`, set on Open/Recent/Resume and on Save As, so no re-prompt;
  **Save as…** (`Ctrl+Shift+S`) always prompts and re-points `project_path` (first save of a scratch
  session, or branching a derivative). A never-saved session has `project_path: None`, so `Ctrl+S`
  falls through to Save As. **New project** (File menu, `Ctrl+N`, 2026-10-16): `new_project()`
  clears the plate and every per-scene state, abandons the old scene's background jobs, sets
  `project_path: None` and keeps the printer/resin selection (as Lychee and CHITUBOX do); refused
  while a slice runs. **Everything that replaces the scene** (New, Open, Open recent, the resume
  banner) goes through `request_scene_action(SceneAction)`, which asks Save / Discard / Cancel first
  when `has_unsaved_changes()`: the scene signature differs from `saved_sig`, set on save, on open
  (once the re-hollows land) and on a new project. Open asks *before* the file picker. Save only
  carries on if the save really happened. Object names and unapplied per-object support settings
  are not in the signature, so they don't count as unsaved.
  Both go through `write_project_to(path)` (shared writer, guarded by
  `can_save()`). A **Recent ▾** menu reopens past projects; with resume
  enabled (Settings, default on), startup shows a dismissable top **banner** offering the most recent
  project that still exists on disk (`RecentProject`, persisted under the `recent` storage key).
  **Undo/redo** (menubar **Edit** menu — Undo `Ctrl+Z`, Redo `Ctrl+Y`/`Ctrl+Shift+Z`, each greyed when
  its stack is empty) uses **full-scene snapshots** (`SceneSnapshot` = cloned `objects` + `selected`;
  `SceneObject: Clone`; depth `HISTORY_CAP`). Rather than hooking every mutation, `maybe_commit_history`
  (last thing in `update`) diffs a cheap per-frame `scene_signature` (object ids/transforms, support &
  hollow presence + `hollow_key`, triangle count + health proxies, drain holes — **not** selection) and
  commits one entry **only when `scene_settled`** (no pointer/keyboard drag, no `drag_mode`, no pending
  support-regen or background hollow) — so a whole gizmo drag, or a tilt-that-regenerates-supports,
  collapses into one undo step. Covers scene edits (add/remove/transform/arrange/supports/hollow/drain/
  repair); printer/resin/format selection is **not** undoable. Opening a project clears history and
  reseeds the baseline after the async re-hollows land (`history_seed_pending`). Follow-up: `Arc`-share
  immutable meshes so deep histories on huge models stay cheap.
  Placement math is shared via `oni_geo::place_on_plate`. A right-edge **layer-range clip slider**
  (two handles, `clip_lo`/`clip_hi`) dissects the model in the 3D view: the model fragment shader
  discards world-Z outside `[clip_lo, clip_hi] * layer_height` (a **render-only cut**, no re-slice;
  `Uniforms.clip`), so you can strip layers top-down / bottom-up to inspect interiors, resin traps,
  drain-hole spots. It's a screen-space overlay wired into the drag state machine as
  `DragMode::ClipHandle` (so it doesn't fight orbit/select); resets to full range when the layer count
  changes. The **build volume** is drawn as a wireframe box up to the printer's Z height
  (`build_volume_box`, from `PrinterProfile::build_size().2`); it turns **red** with a side-panel
  warning when any object exceeds the build height (`over_height`). A fixed **"front of the printer"
  marker** (`front_marker`, emitted by `scene_from_models` as a wide-shallow filled triangle in the
  model channel, on the ground just outside the +Y plate edge, apex toward the viewer) shows which way
  the plate faces. It's a **fixed reference**, deliberately *not* coupled to `PrinterProfile.mirror` or
  the camera: the viewport is world-space/un-mirrored and the LCD mirror is compensated in slicing, so
  whatever you orient toward the marker is what prints at the printer's front (Lychee/Chitubox
  semantics). **Tools ▸ Simulator** (`enter_simulator`/`poll_simulator`/`simulator_bar`, gated on
  `layer_count>0`) plays the print back **physically upside-down** — plate slab on top, the part hanging
  and growing downward, the plate **lifting** as it builds — with a bottom transport (play/pause/scrub/
  speed) and an **estimated print-time** readout (`estimate_layer_times`, from the resin's exposure +
  lift/retract/rest settings) the playback is paced against. The plate animates the real **peel cycle**
  (hold → lift to release the layer from the FEP → retract a layer higher) via a continuous
  `sim_plate_z` (`sim_plate_height`, shaped from the resin's lift-height + lift/retract speeds, scaled by
  playback; decoupled from the integer `clip_hi`); default-on via `Settings.sim_z_peel`, toggled in the
  transport bar — off = a smooth monotonic climb. It **reuses the layer clip + cap + on-demand
  `MultiSlicer`**; the only new renderer piece is a `Uniforms.model` matrix (identity normally; the sim's
  `display_z = sim_plate_z − slicer_z` flip+lift, applied in all three vertex shaders — `world_z` stays
  pre-model so the clip band remains in slicer space; the peel is a display translation, so the reveal,
  cap, and plate slab all ride it for free). It's **world-space** (no LCD mirror, like the cap) and
  `sim_active` swaps the scene dressing (`build_sim_scene`: part + its **supports/raft** + plate slab, no
  grid/box/marker — supports/raft are sliced via `positioned_for_slice`, so the playback shows them
  building too), drops the clip floor below the slab, and gates gizmos/tools off. *Island/print-failure flagging is deferred.*
  Next GUI steps: gizmo polish (always-on-top pass, mesh-accurate picking), snapping, capping the cut
  face. GUI graphics: egui/eframe/egui-wgpu 0.36, wgpu 30 (see `oni-gui/src/render.rs`).
- Phase 2 (in progress): **`.ctb` + NanoDLP + 3MF import done** (validate `.ctb` in UVtools, NanoDLP
  by import). **3MF import** (`oni_project::import_3mf{,_path}`) reads any `.3mf`/`.oni`,
  parses every `<object>`'s mesh + its `<build>` item transform (12-float row-vector → glam, baked
  into the returned mesh), and the GUI's **"➕ Add model…"** loads STL *or* 3MF — 3MF imports keep
  their source XY layout (each object's baked centroid) and just drop to the plate; STL adds plate-
  center then auto-arrange. The button and **file-manager drag-and-drop** share one path
  (`add_model_path`); `update` watches `raw.hovered_files` (a dimmed "Drop model to add" overlay) +
  `raw.dropped_files`, routing each drop through `add_model_path`. **Linux/Wayland caveat:** winit has
  **no** file DnD on native Wayland (egui#1563 / winit#1881) — `dropped_files` stays empty and the cursor
  shows "forbidden"; works under **X11/XWayland** only (`env -u WAYLAND_DISPLAY …`). Both eframe
  `x11`+`wayland` features are on so the XWayland fallback exists; **+ Add model** is the always-works
  path. **Window chrome (decided 2026-07, user "the title bar looks foreign"):** decorations stay
  **native** — we never draw an in-app title bar (`decorations` is left at eframe's `true`; a custom
  bar was explicitly rejected). Two real gaps were fixed instead. (1) **Desktop identity**: `main()`
  now sets `ViewportBuilder::with_app_id(APP_ID)` + `with_icon` (embedded `assets/icon.png` via
  `eframe::icon_data::from_png_bytes`) + explicit title/min-size. `APP_ID` (`"onislicer"`) **must**
  stay equal to `packaging/onislicer.desktop`'s file name + `StartupWMClass` — on **Wayland** that
  pairing is the *only* way to get a title-bar icon/name (winit 0.30 has no Wayland icon protocol, so
  `with_icon` is X11/Windows-only), hence `make install-desktop` (installs the entry +
  hicolor 256×256 icon). Missing identity = generic compositor fallback = the "foreign" look.
  (2) **Wayland CSD**: `default-features = false` on eframe dropped `winit/default`, and eframe's own
  `wayland` feature does *not* include `winit/wayland-csd-adwaita` → `sctk-adwaita` was absent, so
  **CSD-only compositors (GNOME/Mutter) got a completely undecorated window**. A dependency line can
  only name features that crate defines, so `"winit/default"` can't go on the eframe line: fixed with a
  Linux-only direct `winit = { features = ["wayland-csd-adwaita"] }` dep in `oni-gui` (unused by our
  code — it exists purely for Cargo feature-unification). Verify with
  `grep '^name = "sctk-adwaita"' Cargo.lock`. **`app_id` ⇄ persistence coupling (gotcha):** eframe picks
  the state folder from `viewport.app_id`, *falling back* to the `run_native` app name — so adding an
  app_id can silently relocate `app.ron` and orphan saved profiles/library/settings. Impact is per-OS
  (`eframe::storage_dir`): Linux **lowercases** (`OniSlicer`≡`onislicer` → harmless), Windows is
  case-preserving but case-insensitive on disk (harmless), **macOS preserves case → genuinely different
  folder**. `main()` therefore pins `persistence_path` = `storage_dir(APP_NAME)/studio.ron`,
  keeping storage on `APP_NAME` ("OniSlicer") while the window keeps the lowercase `APP_ID`. (Note `persistence_path` is a **RON file path**, not a
  folder, despite its doc.) **Cross-platform icon parity (2026-07):** each OS sources the icon
  differently, so all three are covered — **Linux** `.desktop`+hicolor PNG (`make install-desktop`),
  **Windows** an icon resource compiled into the `.exe` by `crates/oni-gui/build.rs` (uses
  `winresource`; gated on `CARGO_CFG_TARGET_OS` — **not** `cfg!(windows)`, since a build script runs on
  the *host* and we cross-compile from Linux — and **non-fatal** if no resource compiler exists),
  **macOS** `Contents/Resources/icon.icns` in the bundle from `packaging/macos/bundle.sh` +
  `packaging/Info.plist` (must run on a Mac; macOS ignores the window-level `with_icon`). All artwork
  comes from **one resolution-independent drawing** in `packaging/icongen/` (workspace-`exclude`d dev
  tool, `make icons`) which emits png/ico/icns at every size — no resampling; `--preview` renders a
  magnified 16/24/32/48 sheet to check small-size legibility. The first app was verified to `cargo check`
  cleanly for linux-gnu, windows-gnu **and** aarch64-apple-darwin. **`accesskit` is deliberately OFF**
  (2026-07): it was briefly restored as a lost `default-features = false` casualty (it bridges egui to
  AT-SPI / UIA / macOS a11y via `accesskit_unix`/`_windows`/`_macos`), then **reverted the same month
  for performance** — with an assistive-tech client attached (the default on a KDE/GNOME session with
  AT-SPI running) egui allocates an accessibility node for **every widget on every frame**
  (`egui/context.rs:1170`) and ships a full `TreeUpdate` per frame (`context.rs:2309`), and
  `accesskit_unix` spawns a thread that blocks on a D-Bus connection to the a11y bus at window
  creation; on this widget-dense UI that made startup and general interaction visibly sluggish.
  Re-enable only behind an opt-in build flag, measured with an AT client actually connected (full
  rationale in the workspace `Cargo.toml` comment). **Lesson stands:** when eframe's defaults are off,
  audit its `default = [...]` list on upgrade — losing an entry is silent; this one is the documented
  exception, dropped on purpose. **Encrypted `.ctb` (`0x12FD0107` "CBT", v4) done** (`ctb_encrypted.rs`; see Format notes) —
  unblocks the newest ChiTu boards (Saturn 4 / Mars 5). Next: golden-file format tests, expanded
  (Chitubox/Anycubic/Phrozen) profiles with `default_format=ctb`.
- Phase 3: web/remote (`oni-proto`/`-client`/`-server` + TS/three.js frontend), community profile library.
- Phase 4: GPU (`wgpu` compute) slicer.
- Phase 6 (automatic supports — **brought forward, in progress**): `oni-support` does detection
  (overhang + slice islands, 8-connected grounding) → thinning (mandatory anchors kept, Z-banded
  overhang buckets) → routing (body-clear plate/on-model landings, 45°-capped tapered-checked angled
  tips, embedded on-model bases + skirts, mandatory graze-fallback, **per-point strength radii**) →
  **always-live X-cross bracing** → tessellation, wired into the GUI Supports panel with viewport
  preview; supports persist in projects as the resolved set + the manual-edit set. **Manual supports
  are done** (`SupportSession` + `SupportEdits` + the ✏ Edit tool: add / select / remove /
  per-support Light-Medium-Heavy — see the `oni-support` row above). **Bracing is done**
  (`brace.rs`, always-live in `session.build` — see the row above). **Generation is backgrounded**
  (the re-voxelizing path runs on a hollow-style job queue; warm-session edit clicks stay
  synchronous — see the row above). **Print-resolution islands are done** (`island_scan.rs`, 2026-07
  — see the two-tier island bullet). Remaining: tree-merge mode, local-minima detection,
  multi-object collision awareness, dragging existing tips.

## Competitive gaps vs Lychee / Chitubox / UVtools (prioritized backlog)

Gap analysis against the incumbent slicers, ordered by how hard a migrating user hits each. This is
the standing "what's missing" list — pull from Tier 1 first.

**Tier 1 — can-I-print-at-all / will-it-fail blockers**
- **Encrypted CTB — DONE** (`ctb_encrypted.rs`, 2026-07). Follow-ups: the **v5** ResinParameters
  variant and **standard CTB v4 (`0x12FD0106`) + XOR layers** for the in-between printer generation;
  other vendors (**Anycubic `.pwmx/.pwma`**, **Phrozen `.prz`**, legacy `.photon/.cbddlp`).
- **Printer library breadth.** Bundled profiles are Elegoo-only; "my printer isn't listed" is a
  first-run dealbreaker. Mostly data entry + `default_format` per machine. Pairs with the Phase 2
  "expanded profiles" note above and the Phase 3 community library.
- **Pre-flight failure detection.** **Traps + islands are DONE** (`trap.rs`, 2026-07 — one
  voxelization flags enclosed voids (magenta) and ungrounded solid (cyan); runs on demand and on
  Slice behind an acknowledgment gate; covers pre-supported/supportless models since it checks the
  final geometry, not the generator's output — see the Prepare contract note). **Suction cups —
  DONE** (`trap.rs`, see the bullet above). Islands
  are additionally checked at **print resolution** during export (`island_scan.rs`). Remaining: a
  per-layer **failure browser** in the simulator.
- **Auto-orient — DONE** (`orient.rs`, 2026-07; Layout ▸ Transform button + `Settings.orient_quality`
  Fast/Balanced/Thorough — see the key-contracts note). Follow-up: background the Thorough tier on
  huge meshes (~2 s today); optional secondary objectives (minimize footprint/cross-section, keep
  a chosen cosmetic face support-free).
- **Resin volume + cost + print-time estimate — DONE** (`App::print_estimate`, Export ▸ Estimate;
  geometry-based volume + reused time model + resin `density_g_ml`/`price_per_liter` — see the
  key-contracts note). Follow-up: show the *exact* sliced volume in the post-slice `SliceSummary`.

**Tier 2 — daily-workflow conveniences**
- Object **duplicate / clone ×N** (auto-arrange already exists), object **mirror** (negative-axis
  scale + winding flip; distinct from the LCD `PrinterProfile.mirror`). Mirror got materially closer
  with per-axis scaling — the transform is already a `Vec3`, so it's a matter of admitting negative
  factors (the `SCALE_MIN` clamp currently forbids them) and flipping winding to match.
- ~~Non-uniform (per-axis) scaling~~ — **DONE** (2026-07; Size mm + Scale % rows with a link toggle,
  see the key-contracts bullet).
- **Tree/trunk-merged supports** (Phase 6 "tree-merge mode"), **auto drain-hole placement**
  (lowest-point detection — noted follow-up).
- ~~Hollow infill lattice~~ — **Phase 1 DONE** (2026-07; implicit `Infill` field sampled per pixel,
  Cubic pattern, see the key-contracts bullet). Phase 2: more patterns (gyroid/schwarz — implicit
  one-liners, but note the drainage caveat there), adaptive density. Phase 3: grayscale "dimming" of
  infill pixels to soften the shell/lattice junction, off by default.
- **Plane-cut tool** to split oversized models into printable parts with capped cut faces (we only
  have the render-only clip today).
- ~~X/Y size compensation~~ — **DONE** (2026-07, see the slicing-contract note above).
- **Wall-thickness / overhang heatmap** view modes (the analysis machinery — FineSolid, health —
  exists; only the visualization is missing).
- **Calibration-print generator** (exposure test matrices) — cheap, high community goodwill.

**Tier 3 — ecosystem (mostly already phased)**
- Community profile library (Phase 3), multi-plate scenes,
  text embossing / part tagging, RERF plates, per-support tip dragging (Phase 6 remaining).

**Where we already lead:** mesh analyze+repair with a defect-location overlay (beyond
Chitubox/Lychee), deterministic re-hollow/re-realize on load (interop-clean 3MF), the upside-down
peel-cycle simulator, and being open (AGPL) with documented formats.

## Contribution conventions

- **Outside code:** only under a license compatible with AGPL-3.0-or-later, its notices kept and
  its source named in the commit. Every commit carries a DCO `Signed-off-by` line.
- Every source file carries the `SPDX-License-Identifier: AGPL-3.0-or-later` header.
- The app shows its Appropriate Legal Notices (AGPL section 5d) in Help > About.
- Validate format output against **UVtools** before claiming a format works.
- Keep the wasm-clean crates wasm-clean (run `make build-wasm`).
- `cargo fmt` + `cargo clippy -D warnings` before pushing.
