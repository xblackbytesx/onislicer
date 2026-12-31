#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Sculpts the OniSlicer mascot as a watertight model.

The oni is described with distance functions (spheres, capsules and boxes that melt into each
other), sampled on a grid and turned into triangles. The same script gives the same model every
time, so the pictures on the website can be made again by anyone.

    pip install -r requirements.txt
    python3 oni.py oni.stl [grid size in mm, default 0.15]
    python3 oni.py oni.3mf   the one in the app, crates/oni-gui/assets

Millimeters, Z up, facing -Y, standing on Z = 0. About 57 mm tall.
"""
import sys
import zipfile

import numpy as np
from skimage.measure import label, marching_cubes

LO = np.array([-23.0, -17.0, -1.0])
HI = np.array([25.0, 17.0, 60.0])
TRIANGLES = 200_000


def smin(a, b, k):
    """Union with a soft seam of about k mm."""
    h = np.clip(0.5 + 0.5 * (b - a) / k, 0, 1)
    return b * (1 - h) + a * h - k * h * (1 - h)


def smax(a, b, k):
    """Overlap with a soft edge."""
    return -smin(-a, -b, k)


def cut(a, b, k=0.25):
    """a without b, with the edge rounded off a little."""
    return -smin(-a, b, k)


def bump(t):
    """1 below -1, 0 above 1, and a soft slope between."""
    t = np.clip(0.5 - 0.5 * t, 0, 1)
    return t * t * (3 - 2 * t)


class Grid:
    def __init__(self, step, lo=LO, hi=HI):
        axes = [np.arange(lo[i], hi[i], step, dtype=np.float32) for i in range(3)]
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

    # The tiger skin: a skirt with a zigzag hem, a belt and short tapered stripes pressed into it.
    skirt = g.ball((0, 0.4, 11.4), (9.9, 8.8, 11.0))
    around = np.arctan2(g.x, -g.y)  # 0 at the front.
    zigzag = np.arcsin(0.96 * np.cos(around * 10)) / np.arcsin(0.96)
    # Divided by its slope, so the hem is as smooth as the rest of the model.
    # Only the outer 2 mm hang down in points; inside them the skirt is flat from below. In front
    # of the legs the points reach all the way in, or they would hang where no support gets to.
    legs = bump((np.hypot(np.abs(g.x) - 5.1, g.y - 0.3) - 5.6) / 0.6) * bump(g.y + 1)
    inside = np.sqrt((g.x / 9.9) ** 2 + ((g.y - 0.4) / 8.8) ** 2)
    shell = bump((0.8 - 0.3 * legs - inside) / 0.08)
    hem = (8.8 + (1.15 * zigzag - 1.1) * shell - g.z) / 1.7
    skirt = -smin(-skirt, -hem, 0.4)
    skirt = -smin(-skirt, 14.4 - g.z, 0.4)
    for z, count, shift, half in ((12.5, 7, 0.0, 0.30), (10.4, 8, 0.4, 0.24)):
        # Where in its stretch of the circle, from -1 to 1 along the stripe.
        turn = 2 * np.pi / count
        t = (np.mod(around + shift + turn / 2, turn) - turn / 2) / half
        width = 0.62 * np.sqrt(np.clip(1 - t * t, 0, 1))
        across = np.abs(g.z - z - 0.35 * t) - width
        skirt = skirt + 0.5 * bump(across / 0.55) * np.clip(2.5 * (1 - t * t), 0, 1)
    belt = smax(g.ball((0, 0.4, 11.4), (10.6, 9.5, 11.7)), np.abs(g.z - 14.6) - 0.8, 0.7)
    skirt = smin(skirt, belt, 0.5)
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
    # The hairline: smaller curls over the forehead, dipping between the horns.
    for x, z, size in ((0, 42.2, 2.3), (3.4, 42.6, 2.0), (9.0, 41.0, 2.4), (11.6, 37.4, 2.3)):
        for side in (1, -1) if x else (1,):
            hair = smin(hair, g.ball((side * x, face(x, z) + 0.7, z), size), 0.4)
    s = smin(s, hair, 0.3)

    # Horns, curving up and out, with the rings that make them read as layers.
    horn = both(
        lambda m: g.path(
            [m((6.0, -3.6, 42.0)), m((8.4, -4.4, 47.2)), m((9.6, -4.2, 51.8)), m((9.4, -3.4, 56.4))],
            [3.3, 2.6, 1.7, 0.45],
            0.8,
        )
    )
    for z in (46.4, 49.2, 52.0):
        # The bands follow the lean of the horn.
        horn = horn - 0.38 * bump((np.abs(g.z - z - 0.25 * (np.abs(g.x) - 8.5)) - 0.55) / 0.3)
    s = smin(s, horn, 0.35)

    # Face. Eyes are bulging balls with a pupil and a glint in it; the brows are heavy and slanted:
    # a stern look that the grin gives away.
    eye = lambda m: g.ball(m((5.1, -9.9, 33.9)), (3.1, 2.5, 3.3))
    s = smin(s, both(eye), 0.15)
    pupil = lambda m: np.maximum(g.limb(m((4.5, -16, 33.6)), m((4.5, -8, 33.6)), 1.5, 1.5), -(eye(m) + 0.6))
    s = cut(s, both(pupil), 0.15)
    s = smin(s, np.minimum(*(g.ball((x, g.front(eye(m), x, 34.2) + 0.55, 34.2), 0.55) for m, x in ((lambda p: p, 5.0), (mirrored, -4.0)))), 0.1)
    s = smin(s, both(lambda m: g.path([m((2.0, -11.9, 36.2)), m((5.2, -11.6, 38.0)), m((8.6, face(8.6, 38.4) + 0.2, 38.4))], [1.15, 1.5, 0.8])), 0.35)
    s = smin(s, g.ball((0, -12.6, 31.2), (2.2, 1.7, 1.6)), 0.5)
    # The grin: a crescent, carved to an even depth so it follows the curve of the face.
    top = 26.9 + 0.050 * g.x**2
    bottom = 24.3 + 0.094 * g.x**2
    grin = smax(g.z - top, bottom - g.z, 0.3) / 1.25
    grin = np.maximum(grin, np.maximum(-(head + 1.6), g.y))
    s = cut(s, grin, 0.3)
    # Fangs: wide at the lower lip, where they grow out of it, and pointed at the top.
    fang = lambda m: g.limb(m((4.1, face(4.1, 25.4) + 1.25, 25.5)), m((3.7, face(3.7, 28.6) - 0.1, 29.0)), 1.6, 0.2)
    # Nothing of them below the lip.
    s = smin(s, smax(both(fang), (bottom - 0.35 - g.z) / 1.25, 0.3), 0.25)

    # Left arm on the hip, right arm around the club.
    s = smin(s, g.path([(-7.0, 0.4, 20.6), (-13.0, 0.4, 17.4), (-9.2, -3.2, 13.6)], [2.9, 2.6, 2.4], 1.0), 0.6)
    s = smin(s, g.ball((-8.8, -4.2, 13.6), 2.7), 0.5)
    s = smin(s, g.path([(7.0, 0.2, 20.6), (12.6, -2.6, 18.8), (16.0, -6.6, 19.6)], [2.9, 2.6, 2.4], 1.0), 0.6)

    # The kanabo, standing on the ground: thin where it is held, thick and studded at the top.
    cx, cy = 17.6, -8.6
    club = g.path([(cx, cy, 1.6), (cx, cy, 6.0), (cx, cy, 24.0), (cx, cy, 41.0)], [1.6, 1.5, 2.1, 3.1], 0.3)
    club = smin(club, g.ball((cx, cy, 1.8), (2.5, 2.5, 1.9)), 0.3)
    for row, z in enumerate((25.6, 29.4, 33.2, 37.0, 40.8)):
        r = 2.1 + 1.0 * (z - 24) / 17
        for j in range(6):
            a = np.pi / 3 * (j + 0.5 * (row % 2))
            club = smin(club, g.ball((cx + r * np.cos(a), cy + r * np.sin(a), z), 1.15), 0.2)
    s = smin(s, club, 0.25)
    for dz in (-2.1, 0, 2.1):
        s = smin(s, g.path([(cx - 1.4, cy - 2.4, 19.6 + dz), (cx + 1.8, cy - 1.7, 19.6 + dz)], [1.25, 1.1]), 0.3)
    s = smin(s, g.ball((cx - 0.6, cy + 1.6, 19.6), (2.8, 2.6, 3.0)), 0.6)

    # Flat soles.
    return np.maximum(s, -g.z)


def build(shape=oni, lo=LO, hi=HI, step=0.15):
    """The surface of a shape as points and triangles."""
    field = shape(Grid(step, lo, hi)).astype(np.float32)
    # Fill what is closed off inside: resin would stay in it.
    air = label(field > 0, connectivity=1)
    field[(air > 0) & (air != air[0, 0, -1])] = -step
    # Keep the surface a little off the grid points: one that touches a point makes slivers so thin
    # that a slicer takes them for damage.
    off = step * 0.05
    field = np.where(np.abs(field) < off, np.copysign(off, field), field)
    verts, faces, _, _ = marching_cubes(field, 0.0, spacing=(step,) * 3)
    return verts + lo, faces[:, ::-1]


def thin_out(verts, faces, count):
    """Fewer, larger triangles where the surface is smooth."""
    import fast_simplification

    # Around the middle, because it counts in 32 bits.
    middle = verts.mean(axis=0)
    v, f = fast_simplification.simplify((verts - middle).astype(np.float32), faces.astype(np.int32), target_count=count, agg=3)
    v = v + middle
    v[:, 2] = np.maximum(v[:, 2] - v[:, 2].min(), 0)
    return v.round(3), f


def outward(verts, faces):
    tri = verts[faces]
    volume = np.einsum("ij,ij->", tri[:, 0], np.cross(tri[:, 1], tri[:, 2]))
    return faces if volume > 0 else faces[:, ::-1]


def write_stl(path, verts, faces):
    tri = verts[faces].astype("<f4")
    normal = np.cross(tri[:, 1] - tri[:, 0], tri[:, 2] - tri[:, 0])
    normal /= np.maximum(np.linalg.norm(normal, axis=1, keepdims=True), 1e-12)
    out = np.zeros(len(tri), dtype=[("n", "<f4", 3), ("v", "<f4", (3, 3)), ("a", "<u2")])
    out["n"], out["v"] = normal, tri
    with open(path, "wb") as f:
        f.write(b"OniSlicer mascot".ljust(80, b"\0"))
        f.write(np.uint32(len(tri)).tobytes())
        f.write(out.tobytes())


def write_3mf(path, verts, faces, name="Oni"):
    core = "http://schemas.microsoft.com/3dmanufacturing/core/2015/02"
    points = "".join(f'<vertex x="{x:.3f}" y="{y:.3f}" z="{z:.3f}"/>' for x, y, z in verts)
    triangles = "".join(f'<triangle v1="{a}" v2="{b}" v3="{c}"/>' for a, b, c in faces)
    parts = {
        "[Content_Types].xml": '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/></Types>',
        "_rels/.rels": '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>',
        "3D/3dmodel.model": f'<model unit="millimeter" xmlns="{core}"><resources><object id="1" type="model" name="{name}"><mesh><vertices>{points}</vertices><triangles>{triangles}</triangles></mesh></object></resources><build><item objectid="1"/></build></model>',
    }
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for file, text in parts.items():
            # A fixed date, so the same model is the same file.
            info = zipfile.ZipInfo(file, (2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(info, '<?xml version="1.0" encoding="UTF-8"?>' + text)


def save(path, name, verts, faces, triangles):
    v, f = thin_out(verts, faces, triangles)
    f = outward(v, f)
    if path.endswith(".3mf"):
        write_3mf(path, v, f, name)
    else:
        write_stl(path, v, f)
    print(f"{path}: {len(f)} triangles, {np.ptp(v, axis=0).round(1)} mm")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    save(sys.argv[1], "Oni", *build(step=float(sys.argv[2]) if len(sys.argv) > 2 else 0.15), TRIANGLES)
