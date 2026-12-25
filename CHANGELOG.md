# Changelog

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
