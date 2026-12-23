<h1 align="center">OniSlicer</h1>

<p align="center">A fast, open-source, cross-platform MSLA resin slicer in Rust.</p>

---

OniSlicer turns 3D models into the per-layer images that MSLA (LCD/DLP) resin printers
expose, and writes them in real printer formats. It's a free software
(**AGPL-3.0-or-later**) alternative to closed tools like Chitubox and LycheeSlicer, designed
to be performant and welcoming to contributions.

> **Status: early Phase 1.** The CLI slices an STL to Elegoo `.goo` (and `.svg` for inspection).
> The desktop GUI and more formats are landing next.

## Screenshots

<p align="center"><img src="docs/screenshots/supports.png" alt="Generated supports on a raft" width="900"></p>
<p align="center"><b>Supports.</b> Generated from the plate up, braced, and checked so that none cuts into the model.</p>

| | |
|---|---|
| <img src="docs/screenshots/raft.png" alt="Raft settings"> | <img src="docs/screenshots/edit.png" alt="Editing one support"> |
| **Rafts.** Solid, grid, lip or web, fitted to the supports or a plain rectangle. | **Edit supports.** Click to add one, select one to change its strength and tip depth, or remove it. |
| <img src="docs/screenshots/layout.png" alt="Several models and plates"> | <img src="docs/screenshots/orient.png" alt="Auto-orient with a side kept clean"> |
| **Layout.** Several models, each with its own supports and raft, arranged over as many plates as you need. | **Orient.** Mark the side to keep clean; auto-orient tilts for the fewest supports and keeps them off it. |
| <img src="docs/screenshots/hollow.png" alt="Hollowed, with infill, and cut open"> | <img src="docs/screenshots/layers.png" alt="Layer view"> |
| **Hollow.** Wall thickness and infill to choose, drain holes where you want them, and the layer as it will print where the view is cut. | **Layers.** Any layer from above, sliced by the same code as the export. |
| <img src="docs/screenshots/simulator.png" alt="Print simulator"> | <img src="docs/screenshots/export.png" alt="Export stage"> |
| **Simulator.** The print played back as the printer holds it. | **Export.** Resin, weight and print time, the checks, and the file. |
| <img src="docs/screenshots/settings.png" alt="Print settings"> | <img src="docs/screenshots/library.png" alt="Printer and resin library"> |
| **Print settings.** Per bottle, printer and layer height, with where the numbers come from. | **Library.** Bundled printers and resins, your own beside them, import and export. |

<sub>Models: Sukuna by Bulkamancer and the Cali Dragon test print by McGybeer, not included in
this repository. The pictures are rendered from the app itself by `make screenshots`, the same way
on every machine.</sub>

## Features (Phase 1)

- Load binary/ASCII **STL**, place it on the build plate, set layer height + exposure.
- Add models the easy way: **drag-and-drop** straight from your file manager, or the **+ Add model**
  button.<sup>[†](#-drag-and-drop-on-linux)</sup>
- **CPU slicer** (active-edge-table scanline fill), streaming + RLE so memory stays flat even
  on huge prints.
- Export **`.goo`** (Elegoo) and **`.svg`** (visual debug).
- Decoupled, shareable **printer / resin / matched profiles**, with a bundled Elegoo
  Mars / Saturn / Jupiter set.

> <a id="-drag-and-drop-on-linux"></a>**† Drag-and-drop on Linux:** file drops work on Windows, macOS,
> and X11/XWayland, but **not on a native Wayland session** — the underlying windowing library
> ([winit](https://github.com/rust-windowing/winit/issues/1881)) doesn't support it yet. On Wayland
> (e.g. GNOME's default) you'll get a "forbidden" cursor; either use the **+ Add model** button
> (always works) or launch under XWayland with `env -u WAYLAND_DISPLAY ./dist/onislicer`.

> **Desktop integration:** the app uses your **native window decorations** on every platform — it never
> draws its own title bar. Each OS takes its icon from a different place, so there's one step per
> platform:
>
> | Platform | Icon comes from | What to run |
> |---|---|---|
> | **Linux** | an installed `.desktop` entry matched to the window's `app_id` (`onislicer`) — the windowing library has no Wayland icon protocol, so the binary alone can't supply one | `make install-desktop` (required on Wayland; on X11 the embedded icon already works) |
> | **Windows** | an icon resource compiled into `onislicer.exe` | nothing — `build.rs` embeds it (needs `windres`/`llvm-rc`/`rc.exe`; it warns and continues if absent) |
> | **macOS** | `Contents/Resources/icon.icns` inside the `.app` bundle | `make bundle-macos` (run on a Mac) |
>
> All three come from one source drawing; `make icons` regenerates `icon.png`/`.ico`/`.icns` if you
> replace the artwork.

## Output formats

| Format | Status |
|---|---|
| Elegoo `.goo` | Phase 1 (validate against UVtools) |
| `.svg` (vector / debug) | Phase 1 |
| Chitubox `.ctb` | Phase 2 |
| NanoDLP | Phase 2 |

## Build — you only need Docker

There is **no local Rust dependency**. The whole toolchain runs in a builder image.

```sh
make image     # once: builds the cross-compilation builder image
make build     # cross-compiles the CLI (Linux/Windows) + verifies the wasm gate -> ./dist
make app       # builds the native desktop GUI for your machine
make test
```

## Usage (CLI)

```sh
oni slice model.stl --printer elegoo/saturn-3-ultra --layer-height 50 -o model.goo
oni slice model.stl --format svg -o model.svg     # inspect cross-sections
oni profiles list                                  # show bundled printers/resins
oni inspect print.goo                              # settings, layer table, supports, islands, integrity
oni inspect ours.goo --compare lychee.goo          # the same model from two slicers, side by side
oni inspect ours.goo --compare lychee.goo --report cmp.html  # pixel-by-pixel, with pictures and a score
make compare OURS=ours.goo REF=lychee.goo                       # the same, inside the builder image
```

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](./CONTRIBUTING.md): every commit is signed
off under the [Developer Certificate of Origin](./DCO), and code from other projects comes in
only under a license compatible with ours. How the code is built is in [AGENTS.md](./AGENTS.md).

While researching the idea for OniSlicer I came across
[mslicer](https://github.com/connorslade/mslicer), another open source resin
slicer written in Rust. It's a lovely project, and its
[write-up](https://connorslade.com/projects/mslicer) is a great read if you want
to know how resin slicing works.

## License

OniSlicer is free software under the
[GNU Affero General Public License, version 3 or later](./LICENSE), with the additional terms
in [NOTICE](./NOTICE): forks keep a "Based on OniSlicer" attribution and mark themselves as
modified versions. You may use, study, change and share it; a version you distribute or offer
over a network must come with its source under the same license.

The name and logo are not covered by the license: forks are welcome under a name of their own.
See [TRADEMARKS.md](./TRADEMARKS.md).

The bundled printer and resin profiles are CC0-1.0, free for any tool to use.
