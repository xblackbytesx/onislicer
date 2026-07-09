// SPDX-License-Identifier: AGPL-3.0-or-later
//! Interior distance transform: for every **inside** voxel, the distance (mm) to the nearest
//! **outside** voxel ≈ distance to the surface. A 3D Borgefors **3-4-5 chamfer** (two causal sweeps)
//! approximates the Euclidean distance to within ~2% — ample for a hidden inner wall. (Exact
//! Felzenszwalb EDT is a future refinement.)

use crate::voxel::VoxelGrid;

/// Chamfer weights for face / edge / corner steps; the true distance ≈ `chamfer / 3 * cell`.
const W_FACE: i32 = 3;
const W_EDGE: i32 = 4;
const W_CORNER: i32 = 5;
const INF: i32 = i32::MAX / 4;

/// Per-voxel interior distance to the surface, in millimetres (0 for outside voxels).
pub fn interior_distance_mm(grid: &VoxelGrid) -> Vec<f32> {
    let (nx, ny, nz) = (grid.nx, grid.ny, grid.nz);
    // Seed: outside = 0, inside = ∞.
    let mut d: Vec<i32> = grid.occ.iter().map(|&s| if s { INF } else { 0 }).collect();

    // The 13 "already-visited" neighbour offsets for a forward (ascending) scan, with chamfer weights;
    // the backward sweep uses their negatives on a descending scan.
    let offsets = forward_offsets();

    // Forward sweep.
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                let cur = (k * ny + j) * nx + i;
                if d[cur] == 0 {
                    continue;
                }
                let mut best = d[cur];
                for &(di, dj, dk, w) in &offsets {
                    if let Some(nb) = neighbor(i, j, k, di, dj, dk, nx, ny, nz) {
                        best = best.min(d[nb].saturating_add(w));
                    }
                }
                d[cur] = best;
            }
        }
    }
    // Backward sweep (negated offsets, descending scan).
    for k in (0..nz).rev() {
        for j in (0..ny).rev() {
            for i in (0..nx).rev() {
                let cur = (k * ny + j) * nx + i;
                if d[cur] == 0 {
                    continue;
                }
                let mut best = d[cur];
                for &(di, dj, dk, w) in &offsets {
                    if let Some(nb) = neighbor(i, j, k, -di, -dj, -dk, nx, ny, nz) {
                        best = best.min(d[nb].saturating_add(w));
                    }
                }
                d[cur] = best;
            }
        }
    }

    let scale = grid.cell / W_FACE as f32;
    d.into_iter()
        .map(|v| {
            if v >= INF {
                f32::INFINITY
            } else {
                v as f32 * scale
            }
        })
        .collect()
}

#[inline]
#[allow(clippy::too_many_arguments)] // hot DT kernel: (cell, offset, dims) as scalars, deliberately
fn neighbor(
    i: usize,
    j: usize,
    k: usize,
    di: i32,
    dj: i32,
    dk: i32,
    nx: usize,
    ny: usize,
    nz: usize,
) -> Option<usize> {
    let ni = i as i32 + di;
    let nj = j as i32 + dj;
    let nk = k as i32 + dk;
    if ni < 0 || nj < 0 || nk < 0 || ni >= nx as i32 || nj >= ny as i32 || nk >= nz as i32 {
        return None;
    }
    Some((nk as usize * ny + nj as usize) * nx + ni as usize)
}

/// The 13 causal (already-visited in an ascending scan) 26-neighbourhood offsets + chamfer weights.
fn forward_offsets() -> Vec<(i32, i32, i32, i32)> {
    let mut v = Vec::with_capacity(13);
    for dk in -1..=1 {
        for dj in -1..=1 {
            for di in -1..=1 {
                if di == 0 && dj == 0 && dk == 0 {
                    continue;
                }
                // Causal = lexicographically before (0,0,0) in (dk, dj, di) order.
                let before = dk < 0 || (dk == 0 && dj < 0) || (dk == 0 && dj == 0 && di < 0);
                if !before {
                    continue;
                }
                let nz = (di != 0) as i32 + (dj != 0) as i32 + (dk != 0) as i32;
                let w = match nz {
                    1 => W_FACE,
                    2 => W_EDGE,
                    _ => W_CORNER,
                };
                v.push((di, dj, dk, w));
            }
        }
    }
    v
}
