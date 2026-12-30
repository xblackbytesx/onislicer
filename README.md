# OniSlicer

A fast, open source slicer for resin 3D printers. Load a model, orient it,
hollow it, add supports, check it for problems and export a file your printer
understands. No account, no subscription, no cloud.

**New here? [Read the documentation](https://onislicer.app/docs/).**

[![CI](https://github.com/xblackbytesx/onislicer/actions/workflows/ci.yml/badge.svg)](https://github.com/xblackbytesx/onislicer/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/xblackbytesx/onislicer?sort=semver)](https://github.com/xblackbytesx/onislicer/releases/latest)
[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](LICENSE)
[![Rust 1.99](https://img.shields.io/badge/Rust-1.99-B7410E?logo=rust&logoColor=white)](rust-toolchain.toml)
[![Built with egui](https://img.shields.io/badge/GUI-egui_%2B_wgpu-7B61FF)](https://github.com/emilk/egui)

![Our mascot, a small oni with a club, leaning back on a raft and held up by braced supports](docs/screenshots/supports.png)

> **Early days.** The app is complete enough to prepare and slice real models,
> but it is young. Development and testing happen on Linux. Check your first files in
> [UVtools](https://github.com/sn4k3/UVtools) before you print them, and start
> with something small.

## What it does

- **Automatic supports** that go where the model needs them, reach around it
  and are checked against it before they are placed. Their thickness follows how hard
  the print pulls on them.
- **Supports by hand**: click to add one, select one to change or remove it.
  Your edits survive when the rest is generated again.
- **Blocked areas**: click the spots that automatic supports should stay away from.
- **Rafts** in four styles (solid, grid, lip and web), with a sloped edge that
  a scraper can get under.
- **Hollowing** with a wall thickness you choose, lattice infill, and drain
  holes you place with a click.
- **Auto-orient**, which can keep a side you mark free of supports, or click the face
  that goes on the plate.
- **Copies and mirror images** of a model, with its supports and drain holes.
- **Problem checks** for islands, resin traps, suction cups, colliding models and a weak hold on
  the plate. Each one is listed and shown on the model, and most can be fixed from the list.
- **Mesh repair** for holes, flipped faces and loose debris.
- **Layer view and print simulator**, sliced by the same code as the export. The layer view
  follows along while you slice.
- **Several plates per project**, each with its own resin and layer height.
- **Resin profiles that say where they come from**, so you can tell a tested
  setting from an estimate. Your own changes never overwrite the original.
- **A command line** to slice without the app, and to inspect or compare
  `.goo` files from any slicer.

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/layout.png" alt="Four onis on one build plate, three of them on different rafts"></td>
    <td width="50%"><img src="docs/screenshots/orient.png" alt="A large bust, tilted by auto-orient, with a green arrow on the side to keep clean"></td>
  </tr>
  <tr>
    <td align="center">Layout, with several models and plates</td>
    <td align="center">Auto-orient, keeping the marked side clean</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/edit.png" alt="One support selected, with its strength and tip depth in the panel"></td>
    <td><img src="docs/screenshots/raft.png" alt="A web raft that connects the feet of the supports"></td>
  </tr>
  <tr>
    <td align="center">Editing a single support</td>
    <td align="center">A web raft</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/hollow.png" alt="A hollow bust cut open, showing the lattice inside"></td>
    <td><img src="docs/screenshots/layers.png" alt="One layer seen from above, with the walls, the infill and the supports"></td>
  </tr>
  <tr>
    <td align="center">Hollow, with infill, cut open</td>
    <td align="center">The layer view</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/simulator.png" alt="The oni hanging upside down from the plate, partly printed"></td>
    <td><img src="docs/screenshots/export.png" alt="The export panel with resin use, weight, print time and the list of problems"></td>
  </tr>
  <tr>
    <td align="center">The print simulator</td>
    <td align="center">Export, with the estimate and the checks</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/settings.png" alt="Exposure and wait times for one resin on one printer"></td>
    <td><img src="docs/screenshots/library.png" alt="The list of resins, with the settings of one of them per printer and layer height"></td>
  </tr>
  <tr>
    <td align="center">Print settings</td>
    <td align="center">The printer and resin library</td>
  </tr>
</table>

<sub>Models: Sukuna by Bulkamancer, which is not included in this repository, and
our own Oni, which you can add to the plate with **Add shape**.</sub>

## Printers and formats

OniSlicer opens **STL** and **3MF** files and saves projects as `.oni`. From 0.5.0 it also opens
scenes from **LycheeSlicer** (`.lys`), with their supports, hollowing and drain holes.

| Output | Used by | State |
|---|---|---|
| `.goo` | Newer Elegoo printers | Compared layer by layer with LycheeSlicer's output for the Saturn 4 Ultra |
| `.ctb` | Older ChiTu based printers | Written and tested in code, not yet confirmed on a printer |
| `.ctb` (encrypted) | Newer ChiTu based printers, such as the Elegoo Mars 3 and Saturn 2, Phrozen and EPAX | Same |
| NanoDLP | NanoDLP machines | Same |
| `.svg` | Looking at layers | For checking, not for printing |

Printers that come with the app:

- **Elegoo**: Mars 3, 3 Pro, 4, 4 DLP, 4 Ultra, 4 Max, 5 and 5 Ultra. Saturn S, 8K,
  2, 3 12K, 3 Ultra, 4 12K, 4 Ultra 12K and 4 Ultra 16K. Jupiter and Jupiter SE.
- **Phrozen**: Sonic Mini 8K, Mighty 8K, Mighty Revo 14K and Mega 8K.
- **EPAX**: X1-4KS, X10-5K, E10-5K, E10-8K, DX10 Pro 5K and 8K, and X133-6K.

You can add your own in the library. Resin settings are included for bottles
from Elegoo, Anycubic, SUNLU and Siraya Tech. Many of them are estimates, and
the app shows which. Anycubic's own file formats are not supported yet.

If you get a good print out of a printer or format that isn't confirmed here,
[please report it](https://github.com/xblackbytesx/onislicer/issues). That is
one of the most useful things you can do for the project.

## Install

Get the file for your system from the
[latest release](https://github.com/xblackbytesx/onislicer/releases/latest).

| Your system | File | How |
|---|---|---|
| Windows 10 and 11 | `-setup.exe` | Start it and follow the steps |
| Windows, nothing to install | `-windows-x86_64.zip` | Unpack it and start `onislicer.exe` |
| macOS 11 or newer | `.dmg` | Open it and drag OniSlicer to Applications |
| Any Linux | `.AppImage` | Make it executable and start it |
| Debian, Ubuntu, Mint | `.deb` | `sudo apt install ./onislicer_*.deb` |
| Fedora | `.rpm` | `sudo dnf install ./onislicer-*.rpm` |
| openSUSE | `.rpm` | `sudo zypper install --allow-unsigned-rpm ./onislicer-*.rpm` |
| Arch, CachyOS, Manjaro | `.pkg.tar.zst` | `sudo pacman -U ./onislicer-*.pkg.tar.zst` |
| Any Linux | `.tar.gz` | Unpack it and start `bin/onislicer` |

The macOS download runs on both Apple Silicon and Intel. The others are for
64-bit Intel and AMD computers.

**Windows and macOS warn you the first time**, because the downloads are not
signed with a paid certificate:

- **Windows**: choose **More info**, then **Run anyway**.
- **macOS**: start OniSlicer once and close the warning. Then open **System
  Settings > Privacy & Security**, scroll down and choose **Open Anyway**.

OniSlicer is developed on Linux. The Windows and macOS versions are new and pass
the same tests, but few people have used them yet, so
[tell us](https://github.com/xblackbytesx/onislicer/issues) what you run into.

**Dropping files on the window** does not work in a native Wayland session,
because the window library [doesn't support it yet](https://github.com/rust-windowing/winit/issues/1881).
Use **Add model**, or start the app with `env -u WAYLAND_DISPLAY onislicer`.

## Build

The only thing you need is Docker. The Rust toolchain lives in a builder image.

```sh
git clone https://github.com/xblackbytesx/onislicer.git
cd onislicer
make image             # once, builds the builder image
make app               # builds the desktop app
./dist/onislicer
```

On Linux, `make install-desktop` adds the icon and a launcher entry. The
launcher expects `onislicer` on your `PATH`.

If you already have Rust, this works too. The right version is picked up from
`rust-toolchain.toml`.

```sh
cargo run --release -p oni-gui
```

## Command line

The downloads include the `oni` command. The Linux packages put it on your
`PATH`. On Windows it is next to `onislicer.exe`, and on macOS it is
`/Applications/OniSlicer.app/Contents/MacOS/oni`. The AppImage leaves it out.

```sh
oni profiles list                                # the printers and resins it knows
oni slice model.stl --printer elegoo/saturn-3-ultra --layer-height 50 -o model.goo
oni inspect print.goo                            # settings, layers, islands and integrity
oni inspect ours.goo --compare other.goo --report report.html
```

The last one compares two files pixel by pixel and writes a page with
pictures and a score.

## What's next

- More printers and file formats
- Slicing on the GPU

## Contributing

Bug reports, printer profiles and code are all welcome.
[CONTRIBUTING.md](CONTRIBUTING.md) explains the checks and the sign-off, and
[AGENTS.md](AGENTS.md) describes how the code is put together and why.

While researching the idea for OniSlicer I came across
[mslicer](https://github.com/connorslade/mslicer), another open source resin
slicer written in Rust. It's a lovely project, and its
[write-up](https://connorslade.com/projects/mslicer) is a great read if you want
to know how resin slicing works.

OniSlicer owes a lot to the file format knowledge gathered by
[UVtools](https://github.com/sn4k3/UVtools) and
[catibo](https://github.com/cbiffle/catibo). Its Elegoo files are checked against
the [goo](https://github.com/connorslade/goo) library by the author of mslicer.

## License

OniSlicer is free software under the [GNU AGPL, version 3 or later](LICENSE),
with the additional terms in [NOTICE](NOTICE). You may use, study, change and
share it. If you distribute a version of it, or offer one over a network, its
source has to come with it under the same license.

The name and logo are not part of that license, so forks need a name of their
own. See [TRADEMARKS.md](TRADEMARKS.md). The bundled printer and resin profiles
are CC0-1.0 and free for any tool to use.
