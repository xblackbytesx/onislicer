// SPDX-License-Identifier: AGPL-3.0-or-later
//! How hard each support is pulled while the model prints.
//!
//! Every layer is peeled off the film, which pulls on the whole print in proportion to the area
//! just cured. Until the model stands on the plate itself, that pull goes through the supports it
//! has at that height. They share it like the bolts of a bracket: evenly when they surround the
//! middle of the layer, and more on the near side when it hangs out past them.
//!
//! What is separate at a height is counted apart: an arm printing beside the body until they meet
//! is held by its own supports only.

use crate::fine::FineSolid;
use glam::{Mat2, Vec2, Vec3};

/// Pull per area of cured layer (N/mm²). From a measured 27.8 N on 625 mm² (US 9120270, on a
/// coated vat): films and speeds differ, so this is an order of magnitude, not a property.
const PULL: f32 = 0.044;
/// Tensile strength of resin as it prints, before post-curing (N/mm²). Datasheets give 23 to 38.
const STRENGTH: f32 = 25.0;
/// A contact is meant to be pulled with at most this share of what tears it off.
const SAFE_SHARE: f32 = 0.5;

/// The pull a contact of radius `r` is good for (N).
pub(crate) fn safe_pull(r: f32) -> f32 {
    std::f32::consts::PI * r * r * STRENGTH * SAFE_SHARE
}

/// A support resists being tilted as if it were spread this far (mm), so one alone holds a layer
/// that is a little off to its side.
const SPREAD_MM: f32 = 1.0;

/// A part of the print that is one piece so far.
#[derive(Default, Clone)]
struct Piece {
    on_plate: bool,
    supports: Vec<usize>,
    /// Cured in the current layer: pixels, and the sum of their positions.
    area: f64,
    at: [f64; 2],
}

/// The most each support contact is pulled with over the print (N). `None` for one in a piece
/// that stands on the plate, or that touches nothing.
pub(crate) fn peaks(solid: &FineSolid, contacts: &[Vec3]) -> Vec<Option<f32>> {
    let (_, ny, nz) = solid.dims();
    let px = solid.pixel();
    let mut order: Vec<usize> = (0..contacts.len()).collect();
    order.sort_by(|a, b| contacts[*a].z.total_cmp(&contacts[*b].z));
    let mut waiting: Vec<usize> = Vec::new();
    let mut next = 0;

    let mut out: Vec<Option<f32>> = vec![None; contacts.len()];
    let mut parent: Vec<usize> = Vec::new();
    let mut pieces: Vec<Piece> = Vec::new();
    // The runs of the layer below by row, each with its piece.
    let mut below: Vec<Vec<(u16, u16, usize)>> = vec![Vec::new(); ny];
    for k in 0..nz {
        let mut here: Vec<Vec<(u16, u16, usize)>> = vec![Vec::new(); ny];
        for j in 0..ny {
            for &(a, b) in solid.row(k, j) {
                let mut piece = None;
                let under = below[j].iter();
                let beside = j
                    .checked_sub(1)
                    .map(|j| here[j].iter())
                    .into_iter()
                    .flatten();
                for &(c, d, p) in under.chain(beside) {
                    if a < d && c < b {
                        let p = find(&mut parent, p);
                        piece = Some(match piece {
                            Some(q) if q != p => join(&mut parent, &mut pieces, q, p),
                            _ => p,
                        });
                    }
                }
                let piece = piece.unwrap_or_else(|| {
                    parent.push(pieces.len());
                    pieces.push(Piece {
                        on_plate: k == 0,
                        ..Piece::default()
                    });
                    pieces.len() - 1
                });
                let (n, mid) = (f64::from(b - a), f64::from(a + b) / 2.0);
                let p = &mut pieces[piece];
                p.area += n;
                p.at[0] += n * mid;
                p.at[1] += n * (j as f64 + 0.5);
                here[j].push((a, b, piece));
            }
        }

        // Supports whose contact has been reached join the piece they touch.
        let top = (k + 1) as f32 * solid.layer_height();
        while next < order.len() && contacts[order[next]].z <= top {
            waiting.push(order[next]);
            next += 1;
        }
        waiting.retain(|&s| {
            let (i, j) = solid.pixel_at(contacts[s].truncate());
            // A contact can sit on an edge, a pixel or two outside what was sliced.
            let near = |r: usize| {
                (j.saturating_sub(r)..(j + r + 1).min(ny)).find_map(|j| {
                    let hit = |&&(a, b, _): &&(u16, u16, usize)| {
                        (a as usize) <= i + r && i < b as usize + r
                    };
                    here[j].iter().find(hit).map(|run| run.2)
                })
            };
            match (0..=3).find_map(near) {
                Some(p) => {
                    let p = find(&mut parent, p);
                    pieces[p].supports.push(s);
                    false
                }
                None => contacts[s].z > top - 1.0,
            }
        });

        for (i, piece) in pieces.iter_mut().enumerate() {
            if parent[i] != i || piece.area == 0.0 {
                continue;
            }
            if !piece.on_plate && !piece.supports.is_empty() {
                let mid = Vec2::new(
                    (piece.at[0] / piece.area) as f32,
                    (piece.at[1] / piece.area) as f32,
                );
                let pull = PULL * piece.area as f32 * px * px;
                let at = solid.world(mid);
                share(contacts, &piece.supports, at, pull, &mut out);
            }
            piece.area = 0.0;
            piece.at = [0.0; 2];
        }
        below = here;
    }
    out
}

/// Spreads `pull` at `at` over the supports and keeps each one's highest.
fn share(contacts: &[Vec3], supports: &[usize], at: Vec2, pull: f32, out: &mut [Option<f32>]) {
    let n = supports.len() as f32;
    let xy = |s: usize| contacts[s].truncate();
    let mid = supports.iter().map(|&s| xy(s)).sum::<Vec2>() / n;
    let mut spread = Mat2::from_diagonal(Vec2::splat(n * SPREAD_MM * SPREAD_MM));
    for &s in supports {
        let d = xy(s) - mid;
        spread += Mat2::from_cols(d * d.x, d * d.y);
    }
    let tilt = spread.inverse() * (at - mid);
    for &s in supports {
        let load = pull * (1.0 / n + tilt.dot(xy(s) - mid));
        let most = out[s].get_or_insert(0.0);
        *most = most.max(load);
    }
}

fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Makes one piece of two and returns it.
fn join(parent: &mut [usize], pieces: &mut [Piece], a: usize, b: usize) -> usize {
    let (to, from) = (a.min(b), a.max(b));
    let gone = std::mem::take(&mut pieces[from]);
    parent[from] = to;
    let p = &mut pieces[to];
    p.on_plate |= gone.on_plate;
    p.supports.extend(gone.supports);
    p.area += gone.area;
    p.at[0] += gone.at[0];
    p.at[1] += gone.at[1];
    to
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Mat4;
    use oni_geo::{Mesh, PositionedModel, Primitive};

    fn solid(boxes: &[([f32; 3], [f32; 3])]) -> FineSolid {
        let mut t = Vec::new();
        for (min, size) in boxes {
            let (min, size) = (Vec3::from(*min), Vec3::from(*size));
            let at = Mat4::from_translation(min + size / 2.0) * Mat4::from_scale(size);
            t.extend(Primitive::Cube.build(1.0).transformed(&at).triangles);
        }
        FineSolid::build(&PositionedModel::new(Mesh::new(t)))
    }

    fn near(a: Option<f32>, b: f32) -> bool {
        a.is_some_and(|a| (a - b).abs() < 0.03 * b)
    }

    #[test]
    fn supports_around_the_middle_share_evenly() {
        let s = solid(&[([0.0, 0.0, 5.0], [10.0, 10.0, 3.0])]);
        let at = [(2.0, 2.0), (8.0, 2.0), (2.0, 8.0), (8.0, 8.0)];
        let loads = peaks(&s, &at.map(|(x, y)| Vec3::new(x, y, 5.0)));
        assert!(loads.iter().all(|l| near(*l, 25.0 * PULL)), "{loads:?}");
    }

    #[test]
    fn a_layer_hanging_out_pulls_the_near_side_harder() {
        // A block on four supports that widens to one side higher up.
        let s = solid(&[
            ([0.0, 0.0, 5.0], [8.0, 8.0, 3.0]),
            ([0.0, 0.0, 8.0], [24.0, 8.0, 3.0]),
        ]);
        let at = [(1.0, 1.0), (1.0, 7.0), (7.0, 1.0), (7.0, 7.0)];
        let loads = peaks(&s, &at.map(|(x, y)| Vec3::new(x, y, 5.0)));
        let whole = 24.0 * 8.0 * PULL;
        assert!(loads[2].unwrap() > 0.8 * whole, "{loads:?}");
        assert!(loads[0].unwrap() < 0.2 * whole, "{loads:?}");
    }

    #[test]
    fn pieces_are_held_apart_until_they_meet() {
        let two = [
            ([0.0, 0.0, 5.0], [4.0, 4.0, 5.0]),
            ([20.0, 0.0, 5.0], [10.0, 4.0, 5.0]),
        ];
        let at = [Vec3::new(2.0, 2.0, 5.0), Vec3::new(25.0, 2.0, 5.0)];
        let loads = peaks(&solid(&two), &at);
        assert!(
            near(loads[0], 16.0 * PULL) && near(loads[1], 40.0 * PULL),
            "{loads:?}"
        );
        let bridged = [two[0], two[1], ([0.0, 0.0, 10.0], [30.0, 4.0, 2.0])];
        let loads = peaks(&solid(&bridged), &at);
        assert!(loads.iter().all(|l| l.unwrap() > 50.0 * PULL), "{loads:?}");
    }

    #[test]
    fn a_model_on_the_plate_is_held_by_the_plate() {
        let leg = ([0.0, 0.0, 0.0], [5.0, 5.0, 10.0]);
        let shelf = ([0.0, 0.0, 8.0], [15.0, 5.0, 2.0]);
        let under_shelf = Vec3::new(12.0, 2.0, 8.0);
        assert_eq!(peaks(&solid(&[leg, shelf]), &[under_shelf]), [None]);
    }
}
