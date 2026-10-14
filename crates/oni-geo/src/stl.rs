// SPDX-License-Identifier: AGPL-3.0-or-later
//! STL loading (binary and ASCII), implemented from the public format with no dependencies.

use crate::mesh::{Mesh, Triangle};
use glam::Vec3;

#[derive(Debug, thiserror::Error)]
pub enum StlError {
    #[error("STL data is truncated or malformed")]
    Truncated,
    #[error("ASCII STL is not valid UTF-8")]
    NotUtf8,
    #[error("STL contains no triangles")]
    Empty,
    #[error("malformed ASCII STL near token `{0}`")]
    Malformed(String),
}

/// Load a mesh from STL bytes, auto-detecting binary vs ASCII.
///
/// Triangles with a non-finite coordinate (NaN/inf, from a corrupt or hostile file) are dropped:
/// nothing downstream can place, slice or repair them, and a NaN that reaches a sort makes the
/// comparator inconsistent, which the standard library is allowed to answer with a panic. The holes
/// they leave show up in the mesh health check like any other, so Repair can close them.
pub fn load_stl_bytes(bytes: &[u8]) -> Result<Mesh, StlError> {
    let mesh = if looks_binary(bytes) {
        parse_binary(bytes).or_else(|_| parse_ascii(bytes))
    } else {
        parse_ascii(bytes).or_else(|_| parse_binary(bytes))
    }?;
    if mesh.is_empty() {
        return Err(StlError::Empty);
    }
    Ok(mesh)
}

/// Convenience filesystem loader (native targets only).
#[cfg(not(target_arch = "wasm32"))]
pub fn load_stl_path<P: AsRef<std::path::Path>>(path: P) -> Result<Mesh, crate::GeoError> {
    let bytes = std::fs::read(path).map_err(|e| crate::GeoError::Io(e.to_string()))?;
    Ok(load_stl_bytes(&bytes)?)
}

/// Byte length of a binary STL holding `count` triangles, or `None` if that overflows `usize` (a
/// real concern on 32-bit targets such as wasm32, where a hostile count would otherwise wrap).
fn binary_len(count: u32) -> Option<usize> {
    (count as usize).checked_mul(50)?.checked_add(84)
}

/// The triangle count stored in a binary STL header.
fn binary_count(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[80], b[81], b[82], b[83]])
}

/// Heuristic: a binary STL of `n` triangles is exactly `84 + 50*n` bytes. This is the
/// reliable discriminator even when a binary file happens to start with the word "solid".
fn looks_binary(b: &[u8]) -> bool {
    b.len() >= 84 && binary_len(binary_count(b)) == Some(b.len())
}

/// Build a triangle, or `None` if any coordinate is non-finite (see [`load_stl_bytes`]).
fn finite_triangle(a: Vec3, b: Vec3, c: Vec3) -> Option<Triangle> {
    (a.is_finite() && b.is_finite() && c.is_finite()).then(|| Triangle::new(a, b, c))
}

fn read_vec3(b: &[u8], o: usize) -> Vec3 {
    let f = |i: usize| f32::from_le_bytes([b[o + i], b[o + i + 1], b[o + i + 2], b[o + i + 3]]);
    Vec3::new(f(0), f(4), f(8))
}

fn parse_binary(b: &[u8]) -> Result<Mesh, StlError> {
    if b.len() < 84 {
        return Err(StlError::Truncated);
    }
    let count = binary_count(b);
    if binary_len(count).is_none_or(|need| b.len() < need) {
        return Err(StlError::Truncated);
    }
    // The length check above bounds `count` by the file size, so this allocation can't be inflated.
    let mut tris = Vec::with_capacity(count as usize);
    for rec in b[84..].as_chunks::<50>().0.iter().take(count as usize) {
        // bytes [0..12] are the (ignored) stored normal; the three vertices follow.
        let (a, c0, c1) = (read_vec3(rec, 12), read_vec3(rec, 24), read_vec3(rec, 36));
        tris.extend(finite_triangle(a, c0, c1));
    }
    Ok(Mesh::new(tris))
}

fn parse_ascii(b: &[u8]) -> Result<Mesh, StlError> {
    let text = std::str::from_utf8(b).map_err(|_| StlError::NotUtf8)?;
    let mut verts: Vec<Vec3> = Vec::new();
    let mut it = text.split_whitespace();
    while let Some(tok) = it.next() {
        if tok == "vertex" {
            let x = next_f32(&mut it)?;
            let y = next_f32(&mut it)?;
            let z = next_f32(&mut it)?;
            verts.push(Vec3::new(x, y, z));
        }
    }
    if verts.is_empty() || !verts.len().is_multiple_of(3) {
        return Err(StlError::Malformed(format!("{} vertices", verts.len())));
    }
    let tris = verts
        .as_chunks::<3>()
        .0
        .iter()
        .filter_map(|&[a, b, c]| finite_triangle(a, b, c))
        .collect();
    Ok(Mesh::new(tris))
}

fn next_f32<'a>(it: &mut impl Iterator<Item = &'a str>) -> Result<f32, StlError> {
    let tok = it.next().ok_or(StlError::Truncated)?;
    tok.parse::<f32>()
        .map_err(|_| StlError::Malformed(tok.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASCII_TET: &str = "solid t
facet normal 0 0 0
 outer loop
  vertex 0 0 0
  vertex 1 0 0
  vertex 0 1 0
 endloop
endfacet
endsolid t";

    #[test]
    fn parses_ascii() {
        let m = load_stl_bytes(ASCII_TET.as_bytes()).unwrap();
        assert_eq!(m.triangle_count(), 1);
    }

    /// A NaN/inf coordinate must never reach the slicer: those triangles are dropped, the rest load.
    #[test]
    fn non_finite_triangles_are_dropped() {
        let text = ASCII_TET.replace("endsolid t", "") + "facet normal 0 0 0\n outer loop\n  vertex nan 0 0\n  vertex 1 0 0\n  vertex 0 1 inf\n endloop\nendfacet\nendsolid t";
        let m = load_stl_bytes(text.as_bytes()).unwrap();
        assert_eq!(m.triangle_count(), 1, "only the finite facet survives");
        let only_bad = "solid t\nfacet normal 0 0 0\n outer loop\n  vertex nan 0 0\n  vertex 1 0 0\n  vertex 0 1 0\n endloop\nendfacet\nendsolid t";
        assert!(matches!(
            load_stl_bytes(only_bad.as_bytes()),
            Err(StlError::Empty)
        ));
    }

    /// A header claiming ~4 G triangles must be rejected as truncated, not trusted for an allocation.
    #[test]
    fn absurd_triangle_count_is_truncated() {
        let mut buf = vec![0u8; 84 + 50];
        buf[80..84].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_binary(&buf).is_err());
    }

    #[test]
    fn parses_binary_roundtrip() {
        // Build a 1-triangle binary STL.
        let mut buf = vec![0u8; 84 + 50];
        buf[80..84].copy_from_slice(&1u32.to_le_bytes());
        let verts = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let mut off = 84 + 12;
        for v in verts {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
            off += 4;
        }
        let m = load_stl_bytes(&buf).unwrap();
        assert_eq!(m.triangle_count(), 1);
    }
}
