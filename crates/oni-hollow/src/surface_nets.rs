// SPDX-License-Identifier: AGPL-3.0-or-later
//! Naive **Surface Nets**: extract the `g = 0` isosurface of the field `g = interior_distance - wall`
//! as a watertight triangle mesh (the inner shell). One vertex per sign-change cell (at the averaged
//! edge zero-crossings); quads bridge the four cells around each sign-change grid edge. Far less code
//! than marching cubes and no lookup tables. The slicer carves the shell by parity, so its winding
//! does not matter there; we orient quads toward the cavity so 3D-view shading is sane.
//!
//! Sign convention: `g > 0` = deep interior (cavity), `g < 0` = wall or outside. The outer surface is
//! *not* extracted — there both sides are `g < 0` (wall vs. outside, both negative), so only the inner
//! wall flips sign.

use crate::voxel::VoxelGrid;
use glam::Vec3;
use oni_geo::Triangle;

/// Corner id `= a + 2b + 4c` ↔ offset `(a, b, c)` within a cell.
#[inline]
fn corner(cid: usize) -> (usize, usize, usize) {
    (cid & 1, (cid >> 1) & 1, (cid >> 2) & 1)
}

/// The 12 cube edges as corner-id pairs (x-edges, y-edges, z-edges).
const EDGES: [(usize, usize); 12] = [
    (0, 1),
    (2, 3),
    (4, 5),
    (6, 7),
    (0, 2),
    (1, 3),
    (4, 6),
    (5, 7),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];

pub fn extract(grid: &VoxelGrid, dist_mm: &[f32], wall_mm: f32) -> Vec<Triangle> {
    let (nx, ny, nz) = (grid.nx, grid.ny, grid.nz);
    if nx < 2 || ny < 2 || nz < 2 {
        return Vec::new();
    }
    let g = |i: usize, j: usize, k: usize| -> f32 {
        let v = dist_mm[(k * ny + j) * nx + i];
        if v.is_infinite() {
            1e6
        } else {
            v - wall_mm
        }
    };

    let (cx, cy, cz) = (nx - 1, ny - 1, nz - 1);

    // A vertex per cell whose 8 corners straddle g = 0, for one layer of cells.
    let cell_layer = |ck: usize, verts: &mut [Option<Vec3>]| {
        verts.fill(None);
        for cj in 0..cy {
            for ci in 0..cx {
                let mut gv = [0f32; 8];
                let mut pos = [false; 8];
                let (mut any_pos, mut any_neg) = (false, false);
                for cid in 0..8 {
                    let (a, b, c) = corner(cid);
                    let val = g(ci + a, cj + b, ck + c);
                    gv[cid] = val;
                    pos[cid] = val > 0.0;
                    any_pos |= pos[cid];
                    any_neg |= !pos[cid];
                }
                if !(any_pos && any_neg) {
                    continue;
                }
                let mut acc = Vec3::ZERO;
                let mut count = 0.0f32;
                for &(a, b) in &EDGES {
                    if pos[a] != pos[b] {
                        let (ga, gb) = (gv[a], gv[b]);
                        let t = ga / (ga - gb); // opposite signs → t ∈ (0, 1)
                        let (aa, ab, ac) = corner(a);
                        let (ba, bb, bc) = corner(b);
                        let pa = Vec3::new((ci + aa) as f32, (cj + ab) as f32, (ck + ac) as f32);
                        let pb = Vec3::new((ci + ba) as f32, (cj + bb) as f32, (ck + bc) as f32);
                        acc += pa + (pb - pa) * t;
                        count += 1.0;
                    }
                }
                if count > 0.0 {
                    verts[cj * cx + ci] = Some(grid.lattice_to_local(acc / count));
                }
            }
        }
    };

    // Bridge the cells around each sign-change grid edge into a quad. An edge at layer `k` only
    // touches the cells below and above it, so two layers of cells are all that is ever kept: for
    // the whole grid they came to a gigabyte at the largest size.
    let mut below: Vec<Option<Vec3>> = vec![None; cx * cy];
    let mut above: Vec<Option<Vec3>> = vec![None; cx * cy];
    let mut tris = Vec::new();
    for k in 0..nz {
        std::mem::swap(&mut below, &mut above);
        if k < cz {
            cell_layer(k, &mut above);
        } else {
            above.fill(None);
        }
        let vert = |ci: i32, cj: i32, ck: i32| -> Option<Vec3> {
            if ci < 0 || cj < 0 || ci >= cx as i32 || cj >= cy as i32 {
                return None;
            }
            let layer = if ck == k as i32 { &above } else { &below };
            layer[cj as usize * cx + ci as usize]
        };
        for j in 0..ny {
            for i in 0..nx {
                let g0 = g(i, j, k);
                let s0 = g0 > 0.0;
                let (ii, jj, kk) = (i as i32, j as i32, k as i32);
                if i + 1 < nx {
                    let g1 = g(i + 1, j, k);
                    if s0 != (g1 > 0.0) {
                        emit_quad(
                            [
                                vert(ii, jj - 1, kk - 1),
                                vert(ii, jj, kk - 1),
                                vert(ii, jj, kk),
                                vert(ii, jj - 1, kk),
                            ],
                            g0 > g1,
                            &mut tris,
                        );
                    }
                }
                if j + 1 < ny {
                    let g1 = g(i, j + 1, k);
                    if s0 != (g1 > 0.0) {
                        // These corners go around the other way than for x and z, so the flip is
                        // the other way as well.
                        emit_quad(
                            [
                                vert(ii - 1, jj, kk - 1),
                                vert(ii, jj, kk - 1),
                                vert(ii, jj, kk),
                                vert(ii - 1, jj, kk),
                            ],
                            g0 < g1,
                            &mut tris,
                        );
                    }
                }
                if k + 1 < nz {
                    let g1 = g(i, j, k + 1);
                    if s0 != (g1 > 0.0) {
                        emit_quad(
                            [
                                vert(ii - 1, jj - 1, kk),
                                vert(ii, jj - 1, kk),
                                vert(ii, jj, kk),
                                vert(ii - 1, jj, kk),
                            ],
                            g0 > g1,
                            &mut tris,
                        );
                    }
                }
            }
        }
    }
    tris
}

/// Emit a quad (two triangles) if all four cell vertices exist; `flip` reverses the winding.
fn emit_quad(v: [Option<Vec3>; 4], flip: bool, out: &mut Vec<Triangle>) {
    let (Some(a), Some(b), Some(c), Some(d)) = (v[0], v[1], v[2], v[3]) else {
        return;
    };
    if flip {
        out.push(Triangle::new(a, c, b));
        out.push(Triangle::new(a, d, c));
    } else {
        out.push(Triangle::new(a, b, c));
        out.push(Triangle::new(a, c, d));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The version that kept a vertex slot for every cell of the grid, as the reference the
    /// layered one must match, triangle for triangle.
    fn extract_reference(grid: &VoxelGrid, dist_mm: &[f32], wall_mm: f32) -> Vec<Triangle> {
        let (nx, ny, nz) = (grid.nx, grid.ny, grid.nz);
        if nx < 2 || ny < 2 || nz < 2 {
            return Vec::new();
        }
        let g = |i: usize, j: usize, k: usize| -> f32 {
            let v = dist_mm[(k * ny + j) * nx + i];
            if v.is_infinite() {
                1e6
            } else {
                v - wall_mm
            }
        };

        let (cx, cy, cz) = (nx - 1, ny - 1, nz - 1);
        let cidx = |ci: usize, cj: usize, ck: usize| -> usize { (ck * cy + cj) * cx + ci };
        let mut cell_vert: Vec<Option<Vec3>> = vec![None; cx * cy * cz];

        // Pass 1 — a vertex per cell whose 8 corners straddle g = 0.
        for ck in 0..cz {
            for cj in 0..cy {
                for ci in 0..cx {
                    let mut gv = [0f32; 8];
                    let mut pos = [false; 8];
                    let (mut any_pos, mut any_neg) = (false, false);
                    for cid in 0..8 {
                        let (a, b, c) = corner(cid);
                        let val = g(ci + a, cj + b, ck + c);
                        gv[cid] = val;
                        pos[cid] = val > 0.0;
                        any_pos |= pos[cid];
                        any_neg |= !pos[cid];
                    }
                    if !(any_pos && any_neg) {
                        continue;
                    }
                    let mut acc = Vec3::ZERO;
                    let mut count = 0.0f32;
                    for &(a, b) in &EDGES {
                        if pos[a] != pos[b] {
                            let (ga, gb) = (gv[a], gv[b]);
                            let t = ga / (ga - gb); // opposite signs → t ∈ (0, 1)
                            let (aa, ab, ac) = corner(a);
                            let (ba, bb, bc) = corner(b);
                            let pa =
                                Vec3::new((ci + aa) as f32, (cj + ab) as f32, (ck + ac) as f32);
                            let pb =
                                Vec3::new((ci + ba) as f32, (cj + bb) as f32, (ck + bc) as f32);
                            acc += pa + (pb - pa) * t;
                            count += 1.0;
                        }
                    }
                    if count > 0.0 {
                        cell_vert[cidx(ci, cj, ck)] = Some(grid.lattice_to_local(acc / count));
                    }
                }
            }
        }

        // Pass 2 — bridge cells around each sign-change grid edge into a quad.
        let vert = |ci: i32, cj: i32, ck: i32| -> Option<Vec3> {
            if ci < 0 || cj < 0 || ck < 0 || ci >= cx as i32 || cj >= cy as i32 || ck >= cz as i32 {
                return None;
            }
            cell_vert[cidx(ci as usize, cj as usize, ck as usize)]
        };

        let mut tris = Vec::new();
        for k in 0..nz {
            for j in 0..ny {
                for i in 0..nx {
                    let g0 = g(i, j, k);
                    let s0 = g0 > 0.0;
                    let (ii, jj, kk) = (i as i32, j as i32, k as i32);
                    if i + 1 < nx {
                        let g1 = g(i + 1, j, k);
                        if s0 != (g1 > 0.0) {
                            emit_quad(
                                [
                                    vert(ii, jj - 1, kk - 1),
                                    vert(ii, jj, kk - 1),
                                    vert(ii, jj, kk),
                                    vert(ii, jj - 1, kk),
                                ],
                                g0 > g1,
                                &mut tris,
                            );
                        }
                    }
                    if j + 1 < ny {
                        let g1 = g(i, j + 1, k);
                        if s0 != (g1 > 0.0) {
                            emit_quad(
                                [
                                    vert(ii - 1, jj, kk - 1),
                                    vert(ii, jj, kk - 1),
                                    vert(ii, jj, kk),
                                    vert(ii - 1, jj, kk),
                                ],
                                g0 < g1,
                                &mut tris,
                            );
                        }
                    }
                    if k + 1 < nz {
                        let g1 = g(i, j, k + 1);
                        if s0 != (g1 > 0.0) {
                            emit_quad(
                                [
                                    vert(ii - 1, jj - 1, kk),
                                    vert(ii, jj - 1, kk),
                                    vert(ii, jj, kk),
                                    vert(ii - 1, jj, kk),
                                ],
                                g0 > g1,
                                &mut tris,
                            );
                        }
                    }
                }
            }
        }
        tris
    }

    #[test]
    fn two_layers_of_cells_give_the_same_surface() {
        // A field with structure everywhere, the grid's borders included.
        let (nx, ny, nz) = (13, 11, 17);
        let grid = VoxelGrid {
            nx,
            ny,
            nz,
            cell: 0.3,
            origin: Vec3::new(-1.0, 2.0, 0.5),
            occ: vec![true; nx * ny * nz],
        };
        let mut dist = Vec::with_capacity(nx * ny * nz);
        for k in 0..nz {
            for j in 0..ny {
                for i in 0..nx {
                    let (x, y, z) = (i as f32, j as f32, k as f32);
                    dist.push(1.0 + (x * 0.9).sin() + (y * 0.7).cos() * (z * 0.8).sin());
                }
            }
        }
        dist[5] = f32::INFINITY;
        let (new, old) = (
            extract(&grid, &dist, 1.0),
            extract_reference(&grid, &dist, 1.0),
        );
        assert!(old.len() > 500, "{} triangles", old.len());
        assert_eq!(new, old);
    }
}
