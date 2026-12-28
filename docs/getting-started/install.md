# Install OniSlicer

All downloads are on the
[latest release page](https://github.com/xblackbytesx/onislicer/releases/latest). Pick the
file for your system.

| Your system | File |
|---|---|
| Windows 10 and 11 | `-setup.exe` |
| Windows, nothing to install | `-windows-x86_64.zip` |
| macOS 11 or newer | `.dmg` |
| Any Linux, nothing to install | `.AppImage` |
| Debian, Ubuntu, Mint | `.deb` |
| Fedora, openSUSE | `.rpm` |
| Arch, CachyOS, Manjaro | `.pkg.tar.zst` |
| Any Linux, unpack it yourself | `.tar.gz` |

The macOS download runs on both Apple Silicon and Intel. The others are for 64-bit Intel
and AMD computers.

## Windows

1. Start the `-setup.exe` file.
2. Windows says it doesn't know the app. Choose **More info**, then **Run anyway**.
3. Follow the steps of the installer.

With the `.zip`, unpack it and start `onislicer.exe`. Windows can show the same warning.

## macOS

1. Open the `.dmg` file and drag OniSlicer to **Applications**.
2. Start OniSlicer once and close the warning.
3. Open **System Settings > Privacy & Security**, scroll down and choose **Open Anyway**.

You only do this the first time.

> **Why the warning?** Windows and Apple trust apps that are signed with a paid
> certificate, and OniSlicer doesn't have one. Only download it from the release page
> above.

## Linux

### AppImage

Make the file executable and start it. Most file managers can do that under
**Properties**, or use a terminal:

```sh
chmod +x ./*.AppImage
./*.AppImage
```

### Packages

Run the line for your system in the folder with the download. OniSlicer then shows up
between your other apps.

| Your system | Command |
|---|---|
| Debian, Ubuntu, Mint | `sudo apt install ./onislicer_*.deb` |
| Fedora | `sudo dnf install ./onislicer-*.rpm` |
| openSUSE | `sudo zypper install --allow-unsigned-rpm ./onislicer-*.rpm` |
| Arch, CachyOS, Manjaro | `sudo pacman -U ./onislicer-*.pkg.tar.zst` |

### Archive

Unpack the `.tar.gz` and start `bin/onislicer`.

## If it doesn't start

OniSlicer draws with your graphics card. If it closes right away or says it could not
start, update your graphics driver first. Still stuck?
[Tell us](https://github.com/xblackbytesx/onislicer/issues) which system and graphics card
you have.

Next: [set up your printer and resin](setup.md).
