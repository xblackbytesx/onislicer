#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Turns the raw screenshots of `site_pictures` into the pictures the website serves.

    python3 pictures.py <raw folder> <img folder>

Everything is cropped from a 2000 x 1250 picture of the app's window. AVIF first, WebP for browsers
without it.
"""
import sys
from pathlib import Path

from PIL import Image

FRAMES = 24  # STEPS in shots.rs and --frames in site.css.
FILM = 560  # Pixels of one frame of the climb.

# name: (screenshot, left, top, width, height), all of them 4:3.
CROPS = {
    "orient": ("site-orient", 428, 152, 1100, 825),
    "hollow": ("site-hollow", 560, 365, 1020, 765),
    "supports": ("site-tips", 530, 215, 1050, 787),
    "simulator": ("site-simulator", 460, 130, 1000, 750),
    "export": ("site-export", 0, 0, 1480, 1110),
}
# The square around the oni in the climb: left, top, side.
CLIMB = (630, 185, 905)


def save(image, path, quality=62):
    image = image.convert("RGB")
    image.save(path.with_suffix(".avif"), quality=quality, speed=4)
    image.save(path.with_suffix(".webp"), quality=quality + 18, method=6)
    sizes = [path.with_suffix(s).stat().st_size // 1024 for s in (".avif", ".webp")]
    print(f"{path.name}: {sizes[0]} KB avif, {sizes[1]} KB webp")


def main(raw, out):
    out.mkdir(parents=True, exist_ok=True)
    shot = lambda name: Image.open(raw / f"{name}.png")

    app = shot("site-supports")
    save(app, out / "app-2000")
    app.resize((1000, 625), Image.LANCZOS).convert("RGB").save(out / "app-1000.avif", quality=62, speed=4)

    for name, (source, x, y, w, h) in CROPS.items():
        save(shot(source).crop((x, y, x + w, y + h)).resize((1040, 780), Image.LANCZOS), out / name)

    x, y, side = CLIMB
    for name in ("climb-model", "climb-layer"):
        film = Image.new("RGB", (FILM, FILM * FRAMES))
        for i in range(FRAMES):
            frame = shot(f"{name}-{i:02}").convert("RGB").crop((x, y, x + side, y + side))
            film.paste(frame.resize((FILM, FILM), Image.LANCZOS), (0, i * FILM))
        save(film, out / name, quality=55)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(Path(sys.argv[1]), Path(sys.argv[2]))
