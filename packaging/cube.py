# SPDX-License-Identifier: AGPL-3.0-or-later
"""Writes a 10 mm cube as an STL file, for trying the packages: cube.py OUT.stl"""

import itertools
import sys

out = ["solid cube"]
for axis, side in itertools.product(range(3), (0, 1)):
    u, v = (axis + 1) % 3, (axis + 2) % 3
    corners = []
    for a, b in ((0, 0), (1, 0), (1, 1), (0, 1)):
        p = [0, 0, 0]
        p[axis], p[u], p[v] = side * 10, a * 10, b * 10
        corners.append(p)
    if side == 0:
        corners.reverse()
    for tri in ((0, 1, 2), (0, 2, 3)):
        out += ["facet normal 0 0 0", "outer loop"]
        out += ["vertex {} {} {}".format(*corners[i]) for i in tri]
        out += ["endloop", "endfacet"]
out.append("endsolid cube")
with open(sys.argv[1], "w", encoding="ascii") as f:
    f.write("\n".join(out) + "\n")
