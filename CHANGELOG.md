# Changelog

## Unreleased

**What is new**

- **Suggest holes** finds where to drill a hollow model so that the resin runs out: low for the resin,
  high for the air, and in every leg that would seal while printing. Mark the front under **Orient**
  first and it keeps off that side where it can.
- **Wall thickness** colors every wall that is thinner than a limit you choose, so you see what may
  break before you print it.

**What is better**

- Drain holes only keep supports away from their own opening, no longer from everything above and
  below it. Scenes from Lychee keep more of their supports this way.
- A drain hole goes through one wall only. In a narrow hollow, such as an arm, it could come out on
  the other side.
- Supports you place right beside a drain hole stay where you put them.
- A support you placed that can't be built is always reported, even with another one close by.

## 0.5.0

You can now open scenes from LycheeSlicer, slicing is faster and takes less memory, and 13 more
printers are included.

**What is new**

- **Open** also reads scenes saved by LycheeSlicer (`.lys`), with their plates, supports, hollowing
  and drain holes. Supports touch the model where they did, just as thick, and the columns below are
  built again here. Resin settings don't come along, and a model its maker locked stays in Lychee.
  This is new and tried on few scenes, and now and then a support can't be built, so look them over
  before you print. Please [tell us](https://github.com/xblackbytesx/onislicer/issues) about a scene
  that opens wrong.
- 13 more printers: the Elegoo Mars 4, Mars 4 DLP, Saturn S, Saturn 8K and Jupiter SE, the Phrozen
  Sonic Mighty Revo 14K, and the EPAX X1-4KS, X10-5K, E10-5K, E10-8K, DX10 Pro 5K, DX10 Pro 8K and
  X133-6K. Their sizes and formats come from the makers and from other slicers. We have not been able
  to try them, so start with a small print that has raised text on it, and please
  [tell us](https://github.com/xblackbytesx/onislicer/issues) how it went.
- When you change the layer height after making supports, **Issues** and **Supports** tell you, and
  **Regenerate them** makes them again for the new height. Projects saved by an older version don't
  say which height their supports were made for, so nothing is shown for those.
- A new daruma under **Add shape**, sculpted like a real one, with a stern face in a hood and the sign
  for good fortune on its belly. It is made to print without supports. Its eyes are blank: fill in
  one when you set yourself a goal, and the other when you reach it.

**What is better**

- Slicing uses all processor cores from start to end and needs about half the memory or less. On our
  test laptop our Oni went from 20 to 7 seconds, and larger models take 15 to 45 percent less time.
  The files are exactly the same as before.
- On the command line, `oni slice` with a `.ctb` file name writes the kind of `.ctb` the printer
  reads. Before, it always wrote the plain one, which the Mars 3 and other newer printers can't open.
- The [documentation](https://onislicer.app/docs/) has new guides about orienting, hollowing, plates,
  checking your print, and your own printers and resins.

Our thanks go to the DragonFruit and Breadslicer projects, who worked out and published how Lychee's
files are laid out.

**Which file do I need?**

| Your system | File |
|---|---|
| Windows 10 and 11 | `-setup.exe` |
| Windows, nothing to install | `-windows-x86_64.zip` |
| macOS 11 or newer, Apple Silicon or Intel | `.dmg` |
| Any Linux, nothing to install | `.AppImage` |
| Debian, Ubuntu, Mint | `.deb` |
| Fedora, openSUSE | `.rpm` |
| Arch, CachyOS, Manjaro | `.pkg.tar.zst` |
| Any Linux, unpack it yourself | `.tar.gz` |

**The first start on Windows and macOS**

The downloads are not signed with a paid certificate, so both systems warn you once.

- Windows: choose **More info**, then **Run anyway**.
- macOS: start OniSlicer once and close the warning. Then open **System Settings > Privacy &
  Security**, scroll down and choose **Open Anyway**.

## 0.4.0

You can now copy and mirror a model with everything on it, choose where automatic supports stay away,
and get a warning when a model may come loose from the plate.

**What is new**

- **Duplicate** adds copies of a model where there is room, with its hollow, drain holes and supports.
  Press `Ctrl+D` for one, or set a number under **Plate**. Right-click an object to put a copy on a
  new plate.
- **Mirror**, under **Rotate**, turns a model into its mirror image. Drain holes and supports by hand
  go along. From left to right or front to back, the supports are mirrored just as they are.
- **Place on face**, under **Orient**, puts the face you click flat on the plate.
- **Block areas**, under **Edit supports**, keeps automatic supports off the spots you click, such as
  a face or fine detail. Supports go right beside a small area. What can't be held from there is
  listed under **Issues**.
- **Weak hold** is a new warning for a model that stands on very little for its size and may come
  loose from the plate. **Fix** puts a raft under its supports. It is an estimate, and you can slice
  anyway.

**What is better**

- A project with copies stores their mesh once, so it stays small and opens faster. OniSlicer 0.3.1
  and older can't open such a project and say so. Projects without copies still open there.
- A project that would be too large to open again is no longer saved. You are told instead.

**Which file do I need?**

| Your system | File |
|---|---|
| Windows 10 and 11 | `-setup.exe` |
| Windows, nothing to install | `-windows-x86_64.zip` |
| macOS 11 or newer, Apple Silicon or Intel | `.dmg` |
| Any Linux, nothing to install | `.AppImage` |
| Debian, Ubuntu, Mint | `.deb` |
| Fedora, openSUSE | `.rpm` |
| Arch, CachyOS, Manjaro | `.pkg.tar.zst` |
| Any Linux, unpack it yourself | `.tar.gz` |

**The first start on Windows and macOS**

The downloads are not signed with a paid certificate, so both systems warn you once.

- Windows: choose **More info**, then **Run anyway**.
- macOS: start OniSlicer once and close the warning. Then open **System Settings > Privacy &
  Security**, scroll down and choose **Open Anyway**.

## 0.3.1

Some Elegoo and Phrozen printers were set up wrong. If you have one of the printers below, please
update and slice your models again.

**What is fixed**

- The Elegoo Mars 3, Mars 3 Pro, Saturn 2 and Jupiter now get an encrypted `.ctb` file. They cannot
  read the `.goo` file they got before. Projects you saved earlier are corrected when you open them.
- Prints on the Phrozen Sonic Mighty 8K were 1.8% too large.
- The Phrozen Sonic Mini 8K, Mighty 8K and Mega 8K now get the encrypted `.ctb` file they expect.
  A project you saved earlier keeps the old format, so set **Format** to the one marked "this
  printer's".
- The Elegoo Saturn 3 Ultra can use its full height of 260 mm.
- A `.ctb` file now says that its layers are mirrored, like other slicers do for these printers.

We have not been able to try these `.ctb` files on a printer ourselves. Start with a small print that
has raised text on it, and please
[tell us](https://github.com/xblackbytesx/onislicer/issues) how it went.

**Which file do I need?**

| Your system | File |
|---|---|
| Windows 10 and 11 | `-setup.exe` |
| Windows, nothing to install | `-windows-x86_64.zip` |
| macOS 11 or newer, Apple Silicon or Intel | `.dmg` |
| Any Linux, nothing to install | `.AppImage` |
| Debian, Ubuntu, Mint | `.deb` |
| Fedora, openSUSE | `.rpm` |
| Arch, CachyOS, Manjaro | `.pkg.tar.zst` |
| Any Linux, unpack it yourself | `.tar.gz` |

**The first start on Windows and macOS**

The downloads are not signed with a paid certificate, so both systems warn you once.

- Windows: choose **More info**, then **Run anyway**.
- macOS: start OniSlicer once and close the warning. Then open **System Settings > Privacy &
  Security**, scroll down and choose **Open Anyway**.

## 0.3.0

Infill and drain holes now work well together, and there is a model in the app to try everything with.
There is also [documentation](https://onislicer.app/docs/), which takes you from an empty plate to a
sliced file.

**What is new**

- **Add shape** has our mascot, the Oni: a model with thin, hanging and solid parts to try everything
  with.
- The daruma faces the front of the plate.

**What is fixed**

- Infill no longer leaves loose pieces around a drain hole. Struts that the hole would cut are left
  out as a whole, where their upper halves used to start in mid-air. If you use infill together with
  drain holes, slice those models again.
- The resin estimate for hollow models was too high, because only a part of the hollow was taken off.
  What was printed was always right.

**Which file do I need?**

| Your system | File |
|---|---|
| Windows 10 and 11 | `-setup.exe` |
| Windows, nothing to install | `-windows-x86_64.zip` |
| macOS 11 or newer, Apple Silicon or Intel | `.dmg` |
| Any Linux, nothing to install | `.AppImage` |
| Debian, Ubuntu, Mint | `.deb` |
| Fedora, openSUSE | `.rpm` |
| Arch, CachyOS, Manjaro | `.pkg.tar.zst` |
| Any Linux, unpack it yourself | `.tar.gz` |

**The first start on Windows and macOS**

The downloads are not signed with a paid certificate, so both systems warn you once.

- Windows: choose **More info**, then **Run anyway**.
- macOS: start OniSlicer once and close the warning. Then open **System Settings > Privacy &
  Security**, scroll down and choose **Open Anyway**.

## 0.2.0

Slicing no longer makes you wait, you can watch the layers while it runs, and the checks only speak
up when something can really go wrong.

**What is new**

- Slicing starts right away and no longer waits for the checks. When it is done, a card shows the
  islands and resin traps that were found, and takes you to each one.
- The layer view opens when you slice and follows along. Move the slider or zoom in to look around
  while slicing goes on, and choose **Follow** to catch up again. You can turn this off in
  Preferences.
- Before slicing, you are told when a model sticks out of the plate or is not on it. A plate that is
  too tall for the printer can no longer be sliced.
- With automatic checks turned off, slicing no longer runs them anyway.
- You are told when two models run into each other, with the layer where they meet. Overlapping rafts
  and supports are fine and are left out, also in presupported files.
- Suction cups are now the ones that really pull. Hollow parts that are open toward the plate and
  stand on supports are no longer reported, and tubes, domes and bowls that seal while they print
  now are. **Fix** drills the vent on the plate side, and small ones are only listed when you ask.
- The Issues panel now counts layers from 1, like the layer slider does.

**Which file do I need?**

| Your system | File |
|---|---|
| Windows 10 and 11 | `-setup.exe` |
| Windows, nothing to install | `-windows-x86_64.zip` |
| macOS 11 or newer, Apple Silicon or Intel | `.dmg` |
| Any Linux, nothing to install | `.AppImage` |
| Debian, Ubuntu, Mint | `.deb` |
| Fedora, openSUSE | `.rpm` |
| Arch, CachyOS, Manjaro | `.pkg.tar.zst` |
| Any Linux, unpack it yourself | `.tar.gz` |

**The first start on Windows and macOS**

The downloads are not signed with a paid certificate, so both systems warn you once.

- Windows: choose **More info**, then **Run anyway**.
- macOS: start OniSlicer once and close the warning. Then open **System Settings > Privacy &
  Security**, scroll down and choose **Open Anyway**.

## 0.1.1

You can now get OniSlicer for Windows and macOS too. The macOS download runs on both Apple
Silicon and Intel.

**Which file do I need?**

| Your system | File |
|---|---|
| Windows 10 and 11 | `-setup.exe` |
| Windows, nothing to install | `-windows-x86_64.zip` |
| macOS 11 or newer, Apple Silicon or Intel | `.dmg` |
| Any Linux, nothing to install | `.AppImage` |
| Debian, Ubuntu, Mint | `.deb` |
| Fedora, openSUSE | `.rpm` |
| Arch, CachyOS, Manjaro | `.pkg.tar.zst` |
| Any Linux, unpack it yourself | `.tar.gz` |

**The first start on Windows and macOS**

The downloads are not signed with a paid certificate, so both systems warn you once.

- Windows: choose **More info**, then **Run anyway**.
- macOS: start OniSlicer once and close the warning. Then open **System Settings > Privacy &
  Security**, scroll down and choose **Open Anyway**.

The Windows and macOS versions pass the same tests as the Linux one, but few people have used
them yet. Please [report](https://github.com/xblackbytesx/onislicer/issues) what you run into.

**Also new**

- You can drop a project on the window to open it.
- The menus show the shortcuts of your system, so Cmd instead of Ctrl on a Mac.

## 0.1.0

The first release of OniSlicer, a free and open source slicer for resin 3D printers.

You can load STL and 3MF models, orient and hollow them, add supports and rafts, check for
islands, resin traps and suction cups, and export a file for your printer. The
[README](https://github.com/xblackbytesx/onislicer#readme) shows what it looks like.

**Which file do I need?**

| Your system | File |
|---|---|
| Any Linux, nothing to install | `.AppImage` |
| Debian, Ubuntu, Mint | `.deb` |
| Fedora, openSUSE | `.rpm` |
| Arch, CachyOS, Manjaro | `.pkg.tar.zst` |
| Any Linux, unpack it yourself | `.tar.gz` |

They are for 64-bit Intel and AMD computers and need a graphics card with Vulkan or OpenGL.
The packages also install `oni`, the command line version. Windows and macOS will follow.

**Before you print**

- Elegoo `.goo` files were compared with LycheeSlicer's output for the Saturn 4 Ultra. The
  `.ctb` and NanoDLP files have not been confirmed on a printer yet.
- Many resin settings are estimates, and the app shows which. Print an exposure test first.
- Look at your first files in [UVtools](https://github.com/sn4k3/UVtools), and start small.

**Known limits**

- Dropping files on the window does not work under Wayland. Use Add model.

Please [report](https://github.com/xblackbytesx/onislicer/issues) what works and what doesn't,
with the name of your printer.
