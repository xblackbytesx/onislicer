#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Sculpts the daruma that comes with OniSlicer, with the tools of `oni.py`.

A daruma is a Japanese doll for luck, after the monk Bodhidharma: he sat in his robe until his arms
and legs were gone. It is sold with blank eyes. You fill in one when you set yourself a goal, and
the other when you reach it. The eyebrows stand for a crane and the moustache for a turtle, which
are both said to live very long, and the sign on the belly (fuku) means good fortune.

This one follows the general folk form, from no particular maker.

    pip install -r requirements.txt
    python3 daruma.py daruma.3mf [grid size in mm, default 0.15]

Millimeters, Z up, facing -Y, standing on Z = 0. 49 mm tall.
"""
import sys

import numpy as np

import oni
from oni import Grid, bump, cut, smax, smin

LO = np.array([-27.0, -28.0, -1.0])
HI = np.array([27.0, 26.0, 51.0])
TRIANGLES = 160_000

WIDE, WAIST, TOP = 24.5, 21.0, 49.0


def body(g):
    """Round and squat, narrowing to a flat foot, a little flatter in front and behind."""
    r = np.sqrt(g.x**2 + (g.y * 1.06) ** 2)
    z = g.z - WAIST
    half = np.where(z > 0, TOP - WAIST, 28.0)
    p = 2.25
    a, b = np.maximum(r / WIDE, 1e-4), np.maximum(np.abs(z) / half, 1e-4)
    n = (a**p + b**p) ** (1 / p)
    slope = np.sqrt((a ** (p - 1) / WIDE) ** 2 + (b ** (p - 1) / half) ** 2) * n ** (1 - p)
    return (n - 1) / slope


class Drawing:
    """A flat sheet for brush strokes, `u` mm around the body and `z` mm up, to wrap around it."""

    STEP, SIDE = 0.05, 40.0

    def __init__(self, g):
        self.z = g.z[0, 0, :][None, :]
        self.u = np.arange(-self.SIDE, self.SIDE, self.STEP, dtype=np.float32)[:, None]
        # Along the sides by angle. Towards the top that would pinch, so there straight from the front.
        turn = bump((g.z - 29.0) / 7.0)
        u = turn * np.arctan2(g.x, -g.y) * 21.5 + (1 - turn) * g.x * 1.1
        at = np.clip((u + self.SIDE) / self.STEP, 0, len(self.u) - 1.001)
        self.at, self.part = at.astype(np.int32), (at % 1).astype(np.float32)
        self.level = np.arange(self.z.size, dtype=np.int32)

    def wrap(self, sheet):
        """The sheet around the body, the same at every depth."""
        sheet = np.broadcast_to(sheet, (self.u.size, self.z.size)).astype(np.float32)
        return sheet[self.at, self.level] * (1 - self.part) + sheet[self.at + 1, self.level] * self.part

    def stroke(self, points, radii, smooth=8):
        """A brush stroke through the points, its half width going through `radii`."""
        points, radii = np.asarray(points, float), np.asarray(radii, float)
        if smooth and len(points) > 2:
            points, radii = curve(points, radii, smooth)
        out = None
        for a, b, ra, rb in zip(points, points[1:], radii, radii[1:]):
            d = b - a
            pu, pz = self.u - a[0], self.z - a[1]
            t = np.clip((pu * d[0] + pz * d[1]) / max(float(d @ d), 1e-9), 0, 1)
            part = np.hypot(pu - t * d[0], pz - t * d[1]) - (ra + (rb - ra) * t)
            out = part if out is None else np.minimum(out, part)
        return out

    def strokes(self, many):
        out = None
        for points, radii in many:
            part = self.stroke(points, radii)
            out = part if out is None else np.minimum(out, part)
        return out


def curve(points, radii, n):
    """More points, on a smooth line through the given ones (Catmull-Rom)."""
    v = np.column_stack([points, radii])
    v = np.vstack([2 * v[0] - v[1], v, 2 * v[-1] - v[-2]])
    out = []
    for i in range(1, len(v) - 2):
        a, b, c, d = v[i - 1 : i + 3]
        for t in np.arange(n) / n:
            out.append(0.5 * (2 * b + (c - a) * t + (2 * a - 5 * b + 4 * c - d) * t**2 + (3 * b - a - 3 * c + d) * t**3))
    out = np.array(out + [v[-2]])
    return out[:, :2], np.maximum(out[:, 2], 0.05)


def flip(strokes):
    return [([(-u, z) for u, z in p], r) for p, r in strokes]


def raised(distance, height, edge=0.9):
    """How far a stroke stands out: round on top, sloping off over about `edge` mm."""
    return height * bump((distance + 0.25 * edge) / edge)


# Eyebrows: feathers of a crane, from the bridge of the nose up and out over the eye.
BROW = [
    ([(1.5, 36.2), (3.4, 38.6), (7.4, 40.0), (12.0, 38.8), (14.9, 35.2)], [0.7, 0.95, 1.05, 0.85, 0.25]),
    ([(1.7, 38.2), (3.9, 40.6), (7.9, 41.9), (12.0, 40.9), (15.0, 37.8)], [0.6, 0.9, 1.0, 0.8, 0.25]),
    ([(1.4, 40.0), (3.5, 41.9), (6.6, 42.8), (9.8, 42.3)], [0.5, 0.8, 0.75, 0.25]),
]
# Moustache: the shell of a turtle, from under the nose out and curling up along the cheek.
BEARD = [
    ([(1.4, 26.9), (4.4, 26.9), (8.4, 26.5), (12.0, 28.2), (13.9, 31.6)], [0.7, 0.95, 1.0, 0.85, 0.25]),
    ([(2.3, 25.1), (5.4, 24.8), (9.4, 24.6), (13.0, 26.4), (14.9, 29.4)], [0.6, 0.95, 0.95, 0.8, 0.25]),
    ([(4.5, 23.1), (7.4, 22.8), (10.6, 22.9), (13.4, 24.6)], [0.5, 0.85, 0.85, 0.25]),
]
CHIN = [
    ([(0.0, 21.0), (0.0, 19.4)], [0.75, 0.3]),
    ([(1.9, 21.1), (2.2, 19.7)], [0.7, 0.3]),
    ([(-1.9, 21.1), (-2.2, 19.7)], [0.7, 0.3]),
]
# The robe: folds that fall from the hood and swing back at the sides.
ROBE = [
    ([(8.6, 15.4), (12.2, 13.8), (14.6, 10.4), (13.6, 6.4), (10.2, 4.6)], [0.4, 0.85, 1.05, 0.85, 0.3]),
    ([(13.0, 17.0), (16.9, 14.6), (19.0, 10.4), (17.8, 6.0), (15.0, 3.9)], [0.4, 0.85, 1.05, 0.85, 0.3]),
    ([(18.0, 20.5), (21.6, 16.8), (23.4, 11.4), (22.4, 6.6), (19.8, 4.2)], [0.4, 0.85, 1.05, 0.85, 0.3]),
    ([(21.6, 27.0), (25.6, 21.0), (27.9, 14.0), (27.2, 8.0), (24.8, 4.8)], [0.4, 0.85, 1.05, 0.85, 0.3]),
]
# Fuku, stroke by stroke in a square from -1 to 1.
FUKU = [
    ([(-0.72, 0.98), (-0.54, 0.80)], [0.08, 0.13]),
    ([(-1.0, 0.56), (-0.32, 0.62)], [0.09, 0.11]),
    ([(-0.34, 0.60), (-0.62, 0.10), (-1.04, -0.24)], [0.11, 0.10, 0.04]),
    ([(-0.62, 0.14), (-0.62, -1.0)], [0.10, 0.11]),
    ([(-0.46, 0.08), (-0.26, -0.12)], [0.06, 0.11]),
    ([(-0.08, 0.92), (1.0, 0.92)], [0.09, 0.10]),
    ([(0.12, 0.62), (0.12, 0.18)], [0.09, 0.09]),
    ([(0.12, 0.62), (0.82, 0.62), (0.80, 0.20)], [0.09, 0.10, 0.09]),
    ([(0.12, 0.20), (0.80, 0.20)], [0.08, 0.08]),
    ([(-0.02, -0.12), (-0.02, -1.0)], [0.10, 0.10]),
    ([(-0.02, -0.12), (0.94, -0.12), (0.94, -1.0)], [0.10, 0.11, 0.10]),
    ([(-0.02, -0.54), (0.94, -0.54)], [0.08, 0.08]),
    ([(0.46, -0.12), (0.46, -0.94)], [0.08, 0.08]),
    ([(-0.02, -0.94), (0.94, -0.94)], [0.09, 0.09]),
]


def daruma(g):
    skin = body(g)
    front = bump((g.y + 2.0) / 2.0)  # Nothing drawn in front shows up behind.
    draw = Drawing(g)
    u, z = draw.u, draw.z

    # The hood: a thick rolled edge around an opening, with the face lying deeper inside.
    across, up = np.abs(u) / 17.4, (z - 31.0) / np.where(z > 31.0, 14.2, 12.4)
    n = (across**2.5 + np.abs(up) ** 2.5) ** (1 / 2.5)
    opening = (n - 1) * 14.0
    relief = 1.5 * bump((np.abs(opening - 1.3) - 1.0) / 1.5)
    # Folds of the robe, and the good wish on the belly.
    relief = relief + raised(draw.strokes(ROBE + flip(ROBE)), 0.8)
    size, mu, mz = 5.6, 0.0, 9.9
    fuku = None
    for points, radii in FUKU:
        p = [(mu + size * a, mz + size * b) for a, b in points]
        part = draw.stroke(p, [size * r * 0.95 for r in radii], 0)
        fuku = part if fuku is None else np.minimum(fuku, part)
    hood = skin - draw.wrap(relief + raised(fuku, 1.0, 0.6)) * front
    opening = draw.wrap(opening)

    depth = 2.0
    face = skin + depth
    hole = np.maximum(np.maximum(opening, -face), g.y)
    s = cut(hood, hole, 0.5)

    # The face, laid on the ground of the opening.
    cheeks = sum(1.0 * np.exp(-(((u - m * 9.0) / 4.2) ** 2) - ((z - 25.5) / 3.6) ** 2) for m in (-1, 1))
    ground = cheeks
    ground = ground + raised(draw.strokes(BROW + flip(BROW)), 1.7, 1.0)
    ground = ground + raised(draw.strokes(BEARD + flip(BEARD)), 1.5, 1.0)
    ground = ground + raised(draw.strokes(CHIN), 0.9)
    for m in (-1, 1):
        r = np.hypot(u - m * 7.0, z - 32.6)
        # Wide open: a ball to paint on inside a thick lid, with a fine circle where the pupil goes.
        ground = ground + 1.3 * np.sqrt(np.clip(1 - (r / 4.5) ** 2, 0, 1))
        ground = ground + raised(np.abs(r - 5.2) - 0.45, 1.7, 0.8)
        ground = ground - 0.35 * bump((np.abs(r - 1.9) - 0.15) / 0.25)
    # A stern mouth: two lips that turn down at the ends.
    lip = draw.stroke([(-3.0, 22.6), (-1.5, 23.5), (0, 23.7), (1.5, 23.5), (3.0, 22.6)], [0.3, 0.7, 0.75, 0.7, 0.3])
    low = draw.stroke([(-2.0, 22.0), (0, 22.3), (2.0, 22.0)], [0.3, 0.65, 0.3])
    ground = ground + raised(np.minimum(lip, low), 1.1)

    ground = face - draw.wrap(ground)

    s = smin(s, np.maximum(ground, opening - 0.6), 0.25)
    # The nose: broad, with wide wings.
    at = lambda x, z: g.front(face, x, z)
    nose = g.path([(0, at(0, 35.0) + 0.4, 35.0), (0, at(0, 31.5) - 0.3, 31.5), (0, at(0, 29.4) - 0.9, 29.4)], [1.0, 1.5, 2.1], 0.8)
    for m in (-1, 1):
        nose = smin(nose, g.ball((m * 2.1, at(2.1, 29.0) - 0.1, 29.0), (1.5, 1.6, 1.25)), 0.5)
    s = smin(s, nose, 0.5)

    # A flat foot.
    return np.maximum(s, -g.z)


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    oni.save(sys.argv[1], "Daruma", *oni.build(daruma, LO, HI, float(sys.argv[2]) if len(sys.argv) > 2 else 0.15), TRIANGLES)
