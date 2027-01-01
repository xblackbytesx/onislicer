// SPDX-License-Identifier: AGPL-3.0-or-later
//! How thick a model is under every spot of its surface.
//!
//! Measured straight in from the surface to where the material ends, in millimeters as scaled.
//! Large triangles are cut into small pieces first, because a flat wall is often two triangles
//! and can be thin in the middle alone. Each piece has one value.

use crate::Mesh;
use glam::Vec3;
use std::sync::atomic::{AtomicBool, Ordering};

/// Pieces are at most about this large (mm), unless that makes too many of them.
const PIECE_MM: f32 = 0.8;
const MAX_PIECES: usize = 1_500_000;
/// How far behind a surface the next one is looked for (mm).
const SKIN_MM: f32 = 1e-3;
/// Surfaces followed through overlapping parts before giving up.
const MAX_SURFACES: usize = 64;

/// A small triangle of the surface, in the mesh's own frame, and the thickness under it (mm).
/// [`f32::INFINITY`] where no other side was found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Piece {
    pub corners: [Vec3; 3],
    pub thickness_mm: f32,
}

/// What to measure: a mesh, the inner wall it was given when hollowed, and its scale.
pub struct Thickness<'a> {
    mesh: &'a Mesh,
    shell: Option<&'a Mesh>,
    scale: Vec3,
    piece_mm: f32,
    /// -1 for a mesh that is inside out.
    outward: f32,
    /// Without one, the first surface met is the other side.
    sides_known: bool,
}

impl<'a> Thickness<'a> {
    /// Also builds the ray indexes it needs, so call it off the UI thread.
    pub fn new(mesh: &'a Mesh, shell: Option<&'a Mesh>, scale: Vec3) -> Self {
        mesh.build_ray_index();
        if let Some(s) = shell {
            s.build_ray_index();
        }
        // A dense mesh has more triangles than that before any cutting.
        let most = MAX_PIECES.max(mesh.triangles.len() * 5 / 4);
        let mut piece_mm = PIECE_MM;
        let too_many = |piece_mm: f32| {
            let mut n = 0;
            mesh.triangles.iter().any(|t| {
                cut(t.vertices.map(|v| v * scale), piece_mm, |_| n += 1);
                n > most
            })
        };
        // Bounded, for a mesh with a nonsense size.
        for _ in 0..40 {
            if !too_many(piece_mm) {
                break;
            }
            piece_mm *= 1.4;
        }
        Self {
            mesh,
            shell,
            scale,
            piece_mm,
            outward: if mesh.signed_volume() < 0.0 {
                -1.0
            } else {
                1.0
            },
            sides_known: mesh.is_consistently_wound(),
        }
    }

    /// The pieces of these triangles, by index. What is done when `cancelled` is set means nothing.
    pub fn measure(&self, triangles: std::ops::Range<usize>, cancelled: &AtomicBool) -> Vec<Piece> {
        let mut out = Vec::with_capacity(triangles.len());
        for (n, t) in self.mesh.triangles[triangles].iter().enumerate() {
            if n % 1024 == 0 && cancelled.load(Ordering::Relaxed) {
                break;
            }
            let [a, b, c] = t.vertices.map(|v| v * self.scale);
            let normal = (b - a).cross(c - a).normalize_or_zero() * self.outward;
            if normal == Vec3::ZERO {
                continue;
            }
            cut([a, b, c], self.piece_mm, |[a, b, c]| {
                out.push(Piece {
                    corners: [a, b, c].map(|v| v / self.scale),
                    thickness_mm: self.behind((a + b + c) / 3.0, -normal),
                });
            });
        }
        out
    }

    /// How far the material goes on from `p` along the unit `dir`, both as scaled.
    fn behind(&self, p: Vec3, dir: Vec3) -> f32 {
        let (from, along) = (p / self.scale, dir / self.scale);
        let nearest = |m: &Mesh, at: f32| {
            m.ray_nearest(from + along * at, along)
                .map(|(t, i)| (at + t, i))
        };
        let hollow = self
            .shell
            .and_then(|s| nearest(s, SKIN_MM))
            .map_or(f32::INFINITY, |h| h.0);
        // Models are often made of parts that run into each other. Inside one of them counts as
        // inside, however many surfaces lie in there.
        let (mut at, mut deep) = (SKIN_MM, 1);
        for _ in 0..MAX_SURFACES {
            let Some((t, i)) = nearest(self.mesh, at).filter(|h| h.0 < hollow) else {
                return hollow;
            };
            let [a, b, c] = self.mesh.triangles[i].vertices;
            let leaves = (b - a).cross(c - a).dot(along) * self.outward > 0.0;
            deep += if leaves { -1 } else { 1 };
            if deep == 0 || !self.sides_known {
                return t;
            }
            at = t + SKIN_MM;
        }
        f32::INFINITY
    }
}

/// Cuts a triangle in half across its longest side until no side is longer than `piece_mm`.
fn cut(triangle: [Vec3; 3], piece_mm: f32, mut piece: impl FnMut([Vec3; 3])) {
    // Halving a side this often leaves nothing of any real one.
    const DEEPEST: u32 = 40;
    let mut todo = vec![(triangle, 0)];
    while let Some(([a, b, c], deep)) = todo.pop() {
        // The longest side first, from corner 0 to corner 1.
        let sides = [[a, b, c], [b, c, a], [c, a, b]];
        let [a, b, c] = sides
            .into_iter()
            .max_by(|x, y| x[0].distance(x[1]).total_cmp(&y[0].distance(y[1])))
            .unwrap_or([a, b, c]);
        if a.distance(b) > piece_mm && deep < DEEPEST {
            let middle = 0.5 * (a + b);
            todo.push(([middle, b, c], deep + 1));
            todo.push(([a, middle, c], deep + 1));
        } else {
            piece([a, b, c]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Primitive, Triangle};
    use glam::Mat4;

    fn all(mesh: &Mesh, shell: Option<&Mesh>, scale: Vec3) -> Vec<Piece> {
        let t = Thickness::new(mesh, shell, scale);
        t.measure(0..mesh.triangles.len(), &AtomicBool::new(false))
    }

    /// A cube of `size` around `at`.
    fn block(at: Vec3, size: Vec3) -> Mesh {
        let cube = Primitive::Cube.build(1.0);
        let middle = cube.aabb().unwrap().center();
        let to = Mat4::from_translation(at) * Mat4::from_scale(size);
        cube.transformed(&(to * Mat4::from_translation(-middle)))
    }

    fn joined(a: Mesh, b: Mesh) -> Mesh {
        let mut t = a.triangles.clone();
        t.extend(b.triangles.iter().copied());
        Mesh::new(t)
    }

    fn range(p: &[Piece]) -> (f32, f32) {
        let t = || p.iter().map(|p| p.thickness_mm);
        (t().fold(f32::MAX, f32::min), t().fold(0.0, f32::max))
    }

    /// The flat of a slab is as thick as the slab, its rim as its width. Scaling counts, and no
    /// piece is large.
    #[test]
    fn a_slab_is_as_thick_as_it_is() {
        let slab = block(Vec3::ZERO, Vec3::new(20.0, 20.0, 1.0));
        for z in [1.0, 3.0] {
            let scale = Vec3::new(1.0, 1.0, z);
            let p = all(&slab, None, scale);
            let (least, most) = range(&p);
            assert!((least - z).abs() < 0.01 && (most - 20.0).abs() < 0.01);
            let area: f32 = p
                .iter()
                .map(|p| {
                    let [a, b, c] = p.corners.map(|v| v * scale);
                    assert!(a.distance(b) <= PIECE_MM + 1e-3);
                    Triangle::new(a, b, c).area()
                })
                .sum();
            assert!((area - (800.0 + 80.0 * z)).abs() < 0.5, "{area}");
        }
    }

    /// A huge model gets larger pieces, not endless ones.
    #[test]
    fn a_huge_model_gets_larger_pieces() {
        let p = all(&block(Vec3::ZERO, Vec3::splat(900.0)), None, Vec3::ONE);
        assert!(
            p.len() <= MAX_PIECES && p.len() > MAX_PIECES / 4,
            "{}",
            p.len()
        );
    }

    /// A hollow ends the wall, whether it was made here or is part of the mesh.
    #[test]
    fn a_hollow_ends_the_wall() {
        let outer = block(Vec3::ZERO, Vec3::splat(20.0));
        let inner = block(Vec3::ZERO, Vec3::splat(17.0));
        let (least, _) = range(&all(&outer, Some(&inner), Vec3::ONE));
        assert!((least - 1.5).abs() < 0.01, "{least}");
        let inside_out = Mesh::new(
            inner
                .triangles
                .iter()
                .map(|t| Triangle::new(t.vertices[0], t.vertices[2], t.vertices[1]))
                .collect(),
        );
        let (least, _) = range(&all(&joined(outer, inside_out), None, Vec3::ONE));
        assert!((least - 1.5).abs() < 0.01, "{least}");
    }

    /// Two blocks that run into each other are one piece of material.
    #[test]
    fn overlapping_parts_count_as_one() {
        let long = Vec3::new(10.0, 10.0, 10.0);
        let both = joined(block(Vec3::ZERO, long), block(Vec3::X * 9.0, long));
        let end = all(&both, None, Vec3::ONE);
        let from_the_end = end
            .iter()
            .filter(|p| p.corners.iter().all(|c| (c.x + 5.0).abs() < 1e-3));
        for p in from_the_end {
            assert!((p.thickness_mm - 19.0).abs() < 0.01, "{p:?}");
        }
    }

    /// An inside-out model measures the same.
    #[test]
    fn inside_out_is_no_trouble() {
        let slab = block(Vec3::ZERO, Vec3::new(20.0, 20.0, 1.0));
        let turned = slab
            .triangles
            .iter()
            .map(|t| Triangle::new(t.vertices[0], t.vertices[2], t.vertices[1]));
        let (least, most) = range(&all(&Mesh::new(turned.collect()), None, Vec3::ONE));
        assert!((least - 1.0).abs() < 0.01 && (most - 20.0).abs() < 0.01);
    }
}
