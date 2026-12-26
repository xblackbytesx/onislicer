#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Sculpts the OniSlicer mascot as a watertight model.

The oni is described with distance functions (spheres, capsules and boxes that melt into each
other), sampled on a grid and turned into triangles. The same script gives the same model every
time, so the pictures on the website can be made again by anyone.

    pip install numpy scikit-image
    python3 oni.py oni.stl [grid size in mm, default 0.2]

Millimeters, Z up, facing -Y, standing on Z = 0. About 57 mm tall.
"""
import sys

import numpy as np
from skimage.measure import marching_cubes

LO = np.array([-23.0, -17.0, -1.0])
HI = np.array([25.0, 17.0, 60.0])


def smin(a, b, k):
    """Union with a soft seam of about k mm."""
    h = np.clip(0.5 + 0.5 * (b - a) / k, 0, 1)
    return b * (1 - h) + a * h - k * h * (1 - h)


def cut(a, b, k=0.25):
    """a without b, with the edge rounded off a little."""
    return -smin(-a, b, k)


class Grid:
    def __init__(self, step):
        axes = [np.arange(LO[i], HI[i], step, dtype=np.float32) for i in range(3)]
        self.x, self.y, self.z = np.meshgrid(*axes, indexing="ij", sparse=True)

    def ball(self, c, r):
        """An ellipsoid; r is one radius or three."""
        r = np.broadcast_to(np.asarray(r, np.float32), 3)
        q = [(a - o) / s for a, o, s in zip((self.x, self.y, self.z), c, r)]
        n = np.sqrt(q[0] ** 2 + q[1] ** 2 + q[2] ** 2)
        return (n - 1) * float(r.min())

    def limb(self, a, b, ra, rb):
        """A capsule from a to b whose radius goes from ra to rb."""
        a, b = np.asarray(a, np.float32), np.asarray(b, np.float32)
        d = b - a
        px, py, pz = self.x - a[0], self.y - a[1], self.z - a[2]
        t = np.clip((px * d[0] + py * d[1] + pz * d[2]) / float(d @ d), 0, 1)
        dist = np.sqrt((px - t * d[0]) ** 2 + (py - t * d[1]) ** 2 + (pz - t * d[2]) ** 2)
        return dist - (ra + (rb - ra) * t)

    def front(self, field, x, z):
        """How far forward the surface of a field reaches at x, z."""
        i = int(np.argmin(np.abs(self.x[:, 0, 0] - x)))
        k = int(np.argmin(np.abs(self.z[0, 0, :] - z)))
        return float(self.y[0, int(np.argmax(field[i, :, k] < 0)), 0])

    def path(self, points, radii, k=0.4):
        """Capsules joined end to end."""
        out = None
        for a, b, ra, rb in zip(points, points[1:], radii, radii[1:]):
            part = self.limb(a, b, ra, rb)
            out = part if out is None else smin(out, part, k)
        return out


def mirrored(p):
    return (-p[0], p[1], p[2])


def oni(g):
    both = lambda f: np.minimum(f(lambda p: p), f(mirrored))
    HEAD = (0, 0, 33)

    # Body: a round belly on two short legs with wide feet.
    s = g.ball((0, 0.4, 15.5), (8.6, 7.4, 8.8))
    s = smin(s, both(lambda m: g.path([m((4.6, 0.5, 10)), m((5.6, 0.2, 3.4))], [4.4, 3.7])), 1.6)
    s = smin(s, both(lambda m: g.ball(m((6.0, -1.8, 1.9)), (4.3, 5.6, 3.0))), 1.0)
    for i in (-1, 0, 1):
        s = smin(s, both(lambda m: g.ball(m((6.0 + i * 2.5, -6.6 + abs(i) * 0.7, 1.7)), 1.55)), 0.35)

    # The tiger skin: a skirt with a ragged hem and engraved stripes.
    skirt = g.ball((0, 0.4, 11.4), (9.8, 8.7, 11.0))
    angle = np.arctan2(g.x, -g.y)
    hem = 7.6 + 1.1 * np.abs(np.sin(angle * 4.0))
    skirt = -smin(-skirt, g.z - hem, 0.5)
    skirt = -smin(-skirt, 14.6 - g.z, 0.5)
    wave = np.sin(g.z * 2.5 + 1.1 * np.abs(np.sin(angle * 4.0)))
    skirt = skirt + 0.42 * np.clip((wave - 0.35) / 0.3, 0, 1)
    s = smin(s, skirt, 0.25)
    belly = g.ball((0, -7.0, 17.3), 0.75)
    s = cut(s, belly, 0.4)

    # Head: wide and round, a little flat on top, with cheeks.
    head = g.ball(HEAD, (13.6, 12.0, 11.6))
    head = smin(head, both(lambda m: g.ball(m((7.2, -5.0, 28.6)), (5.6, 5.4, 4.6))), 2.5)
    # Pointed ears.
    ear = both(lambda m: g.path([m((12.4, 0.6, 31.0)), m((16.2, 1.0, 33.4)), m((19.0, 1.6, 36.6))], [2.7, 1.9, 0.55]))
    head = smin(head, ear, 1.0)
    head = cut(head, both(lambda m: g.path([m((14.4, -1.7, 32.0)), m((17.0, -0.9, 34.4))], [1.0, 0.45])), 0.4)
    face = lambda x, z: g.front(head, x, z)
    s = smin(s, head, 1.2)

    # Hair: a cap of curls that leaves the face free.
    hair = None
    rng = np.random.default_rng(8)
    n = 74
    for i in range(n):
        # Evenly spread directions over the ball, kept where hair grows.
        h = 1 - 2 * (i + 0.5) / n
        a = i * np.pi * (3 - 5**0.5)
        r = np.sqrt(1 - h * h)
        d = np.array([r * np.cos(a), r * np.sin(a), h])
        front = -d[1]
        if d[2] < (0.72 if front > 0.45 else 0.30 if front > 0 else -0.45):
            continue
        size = 3.1 + 0.6 * rng.random()
        c = np.array(HEAD) + d * np.array([12.7, 11.3, 11.0])
        curl = g.ball(c, size)
        hair = curl if hair is None else smin(hair, curl, 0.45)
    s = smin(s, hair, 0.3)

    # Horns, curving up and out, with the rings that make them read as layers.
    horn = both(
        lambda m: g.path(
            [m((6.0, -3.6, 42.0)), m((8.4, -4.4, 47.2)), m((9.6, -4.2, 51.8)), m((9.4, -3.4, 56.4))],
            [3.3, 2.6, 1.7, 0.45],
            0.8,
        )
    )
    horn = horn + 0.34 * np.clip((np.sin(g.z * 3.2) - 0.2) / 0.5, 0, 1) * (g.z > 44.6)
    s = smin(s, horn, 0.35)

    # Face. Eyes are bulging balls with a pupil; the brows are heavy and slanted: a stern look that
    # the grin gives away.
    s = smin(s, both(lambda m: g.ball(m((5.1, -10.0, 34.0)), (3.0, 2.2, 3.3))), 0.2)
    s = cut(s, both(lambda m: g.ball(m((4.7, -12.4, 33.6)), (1.35, 1.6, 1.7))), 0.25)
    s = smin(s, both(lambda m: g.path([m((2.0, -11.9, 36.2)), m((5.2, -11.6, 38.0)), m((8.6, face(8.6, 38.4) + 0.2, 38.4))], [1.15, 1.5, 0.8])), 0.35)
    s = smin(s, g.ball((0, -12.6, 31.2), (2.2, 1.7, 1.6)), 0.5)
    # The grin is carved to an even depth, so it follows the curve of the face.
    lip = 25.6 + 0.062 * g.x**2
    grin = np.maximum(lip - 1.15 - g.z, g.z - lip - 1.15 + 0.03 * g.x**2)
    grin = np.maximum(np.maximum(grin, np.abs(g.x) - 7.2), np.maximum(-(head + 1.5), g.y))
    s = cut(s, grin, 0.3)
    fang = lambda m: g.path(
        [m((3.7, face(3.7, 25.0) + 0.5, 24.9)), m((3.8, face(3.8, 27.0) - 0.1, 27.0)), m((3.9, face(3.9, 29.2) - 0.2, 29.2))],
        [1.2, 1.05, 0.35],
    )
    s = smin(s, both(fang), 0.2)

    # Left arm on the hip, right arm around the club.
    s = smin(s, g.path([(-7.0, 0.4, 20.6), (-13.0, 0.4, 17.4), (-9.2, -3.2, 13.6)], [2.9, 2.6, 2.4], 1.0), 0.6)
    s = smin(s, g.ball((-8.8, -4.2, 13.6), 2.7), 0.5)
    s = smin(s, g.path([(7.0, 0.2, 20.6), (12.6, -2.6, 18.8), (16.0, -6.6, 19.6)], [2.9, 2.6, 2.4], 1.0), 0.6)

    # The kanabo, standing on the ground: thin where it is held, thick and studded at the top.
    cx, cy = 17.6, -8.6
    club = g.path([(cx, cy, 1.6), (cx, cy, 6.0), (cx, cy, 24.0), (cx, cy, 41.0)], [1.6, 1.5, 2.2, 3.7], 0.3)
    club = smin(club, g.ball((cx, cy, 1.8), (2.5, 2.5, 1.9)), 0.3)
    for row, z in enumerate((25.6, 29.4, 33.2, 37.0, 40.8)):
        r = 2.2 + 1.5 * (z - 24) / 17
        for j in range(6):
            a = np.pi / 3 * (j + 0.5 * (row % 2))
            club = smin(club, g.ball((cx + r * np.cos(a), cy + r * np.sin(a), z), 1.15), 0.2)
    s = smin(s, club, 0.25)
    for dz in (-2.1, 0, 2.1):
        s = smin(s, g.path([(cx - 1.4, cy - 2.4, 19.6 + dz), (cx + 1.8, cy - 1.7, 19.6 + dz)], [1.25, 1.1]), 0.3)
    s = smin(s, g.ball((cx - 0.6, cy + 1.6, 19.6), (2.8, 2.6, 3.0)), 0.6)

    # Flat soles.
    return np.maximum(s, -g.z)


def build(step=0.2):
    g = Grid(step)
    field = oni(g).astype(np.float32)
    # Keep the surface a little off the grid points: one that touches a point makes slivers so thin
    # that a slicer takes them for damage.
    off = step * 0.05
    field = np.where(np.abs(field) < off, np.copysign(off, field), field)
    verts, faces, _, _ = marching_cubes(field, 0.0, spacing=(step,) * 3)
    return field, verts + LO, faces[:, ::-1]


def write_stl(path, verts, faces):
    tri = verts[faces].astype("<f4")
    normal = np.cross(tri[:, 1] - tri[:, 0], tri[:, 2] - tri[:, 0])
    if (np.einsum("ij,ij->i", tri[:, 0], normal)).sum() < 0:  # The volume's sign: faces look outward.
        tri, normal = tri[:, ::-1], -normal
    normal /= np.maximum(np.linalg.norm(normal, axis=1, keepdims=True), 1e-12)
    out = np.zeros(len(tri), dtype=[("n", "<f4", 3), ("v", "<f4", (3, 3)), ("a", "<u2")])
    out["n"], out["v"] = normal, tri
    with open(path, "wb") as f:
        f.write(b"OniSlicer mascot".ljust(80, b"\0"))
        f.write(np.uint32(len(tri)).tobytes())
        f.write(out.tobytes())


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    _, v, f = build(float(sys.argv[2]) if len(sys.argv) > 2 else 0.2)
    write_stl(sys.argv[1], v, f)
    print(f"{sys.argv[1]}: {len(f)} triangles, {np.ptp(v, axis=0).round(1)} mm")
