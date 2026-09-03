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

/// Heuristic: a binary STL of `n` triangles is exactly `84 + 50*n` bytes. This is the
/// reliable discriminator even when a binary file happens to start with the word "solid".
fn looks_binary(b: &[u8]) -> bool {
    if b.len() < 84 {
        return false;
    }
    let count = u32::from_le_bytes([b[80], b[81], b[82], b[83]]) as usize;
    b.len() == 84 + count * 50
}

fn read_vec3(b: &[u8], o: usize) -> Vec3 {
    let f = |i: usize| f32::from_le_bytes([b[o + i], b[o + i + 1], b[o + i + 2], b[o + i + 3]]);
    Vec3::new(f(0), f(4), f(8))
}

fn parse_binary(b: &[u8]) -> Result<Mesh, StlError> {
    if b.len() < 84 {
        return Err(StlError::Truncated);
    }
    let count = u32::from_le_bytes([b[80], b[81], b[82], b[83]]) as usize;
    if b.len() < 84 + count * 50 {
        return Err(StlError::Truncated);
    }
    let mut tris = Vec::with_capacity(count);
    let mut off = 84;
    for _ in 0..count {
        // bytes [off..off+12] are the (ignored) stored normal; vertices follow.
        let a = read_vec3(b, off + 12);
        let c0 = read_vec3(b, off + 24);
        let c1 = read_vec3(b, off + 36);
        tris.push(Triangle::new(a, c0, c1));
        off += 50;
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
        .chunks_exact(3)
        .map(|c| Triangle::new(c[0], c[1], c[2]))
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
