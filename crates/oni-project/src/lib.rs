// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer project files (`.onislicer`).
//!
//! The container is a valid **3MF** (OPC/ZIP) package so other tools can read the meshes +
//! placements, while our slicer-specific data (printer id, print settings, per-object placement)
//! lives in a `Metadata/onislicer.json` part:
//!
//! ```text
//! model.onislicer (ZIP)
//!   [Content_Types].xml
//!   _rels/.rels
//!   3D/3dmodel.model            <- standard 3MF: meshes + <build> item transforms
//!   Metadata/onislicer.json  <- our printer + settings + per-object placement
//! ```
//!
//! Our own round-trip uses the JSON for placements (robust); the 3MF `<build>` transforms are for
//! interop (validate in PrusaSlicer/Orca).

use glam::{Mat4, Vec3};
use oni_geo::{place_on_plate, Mesh, Triangle};
use oni_profiles::PrintSettings;
use oni_types::FormatId;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, Write};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

/// One object in a project: a mesh plus its editable placement.
#[derive(Clone, Debug)]
pub struct ProjectObject {
    pub name: String,
    pub mesh: Mesh,
    pub rotation_deg: [f32; 3],
    pub scale_pct: f32,
    pub position_mm: [f32; 3],
}

/// A full slicing project.
#[derive(Clone, Debug)]
pub struct Project {
    pub printer_id: String,
    pub settings: PrintSettings,
    pub format: FormatId,
    pub objects: Vec<ProjectObject>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("i/o error: {0}")]
    Io(String),
    #[error("zip error: {0}")]
    Zip(String),
    #[error("xml error: {0}")]
    Xml(String),
    #[error("json error: {0}")]
    Json(String),
}

const CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
 <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
 <Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/>
 <Default Extension="json" ContentType="application/json"/>
</Types>
"#;

const RELS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
 <Relationship Id="rel0" Target="/3D/3dmodel.model" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>
</Relationships>
"#;

// ---- metadata JSON ----

#[derive(Serialize, Deserialize)]
struct Meta {
    schema: u32,
    printer_id: String,
    settings: PrintSettings,
    format: FormatId,
    objects: Vec<MetaObject>,
}

#[derive(Serialize, Deserialize)]
struct MetaObject {
    name: String,
    rotation_deg: [f32; 3],
    scale_pct: f32,
    position_mm: [f32; 3],
}

impl Meta {
    fn from_project(p: &Project) -> Self {
        Self {
            schema: 1,
            printer_id: p.printer_id.clone(),
            settings: p.settings,
            format: p.format,
            objects: p
                .objects
                .iter()
                .map(|o| MetaObject {
                    name: o.name.clone(),
                    rotation_deg: o.rotation_deg,
                    scale_pct: o.scale_pct,
                    position_mm: o.position_mm,
                })
                .collect(),
        }
    }
}

// ---- save ----

/// Write a project as a `.onislicer` (3MF) package.
pub fn save<W: Write + Seek>(project: &Project, writer: W) -> Result<(), ProjectError> {
    let mut zip = ZipWriter::new(writer);
    let opts = SimpleFileOptions::default();
    write_part(&mut zip, "[Content_Types].xml", CONTENT_TYPES.as_bytes(), opts)?;
    write_part(&mut zip, "_rels/.rels", RELS.as_bytes(), opts)?;
    write_part(&mut zip, "3D/3dmodel.model", model_xml(project).as_bytes(), opts)?;
    let json = serde_json::to_string_pretty(&Meta::from_project(project))
        .map_err(|e| ProjectError::Json(e.to_string()))?;
    write_part(&mut zip, "Metadata/onislicer.json", json.as_bytes(), opts)?;
    zip.finish().map_err(|e| ProjectError::Zip(e.to_string()))?;
    Ok(())
}

/// Convenience: save to a filesystem path.
pub fn save_path(project: &Project, path: impl AsRef<std::path::Path>) -> Result<(), ProjectError> {
    let file = std::fs::File::create(path).map_err(|e| ProjectError::Io(e.to_string()))?;
    save(project, file)
}

fn write_part<W: Write + Seek>(
    zip: &mut ZipWriter<W>,
    name: &str,
    bytes: &[u8],
    opts: SimpleFileOptions,
) -> Result<(), ProjectError> {
    zip.start_file(name, opts)
        .map_err(|e| ProjectError::Zip(e.to_string()))?;
    zip.write_all(bytes).map_err(|e| ProjectError::Io(e.to_string()))?;
    Ok(())
}

fn model_xml(project: &Project) -> String {
    let mut s = String::new();
    s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str("<model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">\n");
    s.push_str(" <resources>\n");
    for (i, obj) in project.objects.iter().enumerate() {
        s.push_str(&format!("  <object id=\"{}\" type=\"model\">\n   <mesh>\n    <vertices>\n", i + 1));
        for t in &obj.mesh.triangles {
            for v in t.vertices {
                s.push_str(&format!("     <vertex x=\"{}\" y=\"{}\" z=\"{}\"/>\n", v.x, v.y, v.z));
            }
        }
        s.push_str("    </vertices>\n    <triangles>\n");
        for k in 0..obj.mesh.triangles.len() {
            let b = k * 3;
            s.push_str(&format!("     <triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>\n", b, b + 1, b + 2));
        }
        s.push_str("    </triangles>\n   </mesh>\n  </object>\n");
    }
    s.push_str(" </resources>\n <build>\n");
    for (i, obj) in project.objects.iter().enumerate() {
        let m = place_on_plate(
            obj.mesh.clone(),
            obj.scale_pct / 100.0,
            rot_rad(obj),
            Vec3::new(obj.position_mm[0], obj.position_mm[1], obj.position_mm[2]),
        )
        .transform;
        s.push_str(&format!("  <item objectid=\"{}\" transform=\"{}\"/>\n", i + 1, transform_3mf(m)));
    }
    s.push_str(" </build>\n</model>\n");
    s
}

fn rot_rad(o: &ProjectObject) -> [f32; 3] {
    [
        o.rotation_deg[0].to_radians(),
        o.rotation_deg[1].to_radians(),
        o.rotation_deg[2].to_radians(),
    ]
}

/// Convert a glam (column-major) matrix to the 3MF 12-float row-vector transform string.
fn transform_3mf(m: Mat4) -> String {
    let c = m.to_cols_array();
    let v = [
        c[0], c[1], c[2], c[4], c[5], c[6], c[8], c[9], c[10], c[12], c[13], c[14],
    ];
    v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(" ")
}

// ---- load ----

/// Read a project from a `.onislicer` (3MF) package.
pub fn load<R: Read + Seek>(reader: R) -> Result<Project, ProjectError> {
    let mut archive = ZipArchive::new(reader).map_err(|e| ProjectError::Zip(e.to_string()))?;
    let model = read_part(&mut archive, "3D/3dmodel.model")?;
    let meta_json = read_part(&mut archive, "Metadata/onislicer.json")?;
    let meta: Meta = serde_json::from_str(&meta_json).map_err(|e| ProjectError::Json(e.to_string()))?;
    let meshes = parse_meshes(&model)?;

    let objects = meshes
        .into_iter()
        .zip(meta.objects.into_iter())
        .map(|(mesh, m)| ProjectObject {
            name: m.name,
            mesh,
            rotation_deg: m.rotation_deg,
            scale_pct: m.scale_pct,
            position_mm: m.position_mm,
        })
        .collect();

    Ok(Project {
        printer_id: meta.printer_id,
        settings: meta.settings,
        format: meta.format,
        objects,
    })
}

/// Convenience: load from a filesystem path.
pub fn load_path(path: impl AsRef<std::path::Path>) -> Result<Project, ProjectError> {
    let file = std::fs::File::open(path).map_err(|e| ProjectError::Io(e.to_string()))?;
    load(file)
}

fn read_part<R: Read + Seek>(archive: &mut ZipArchive<R>, name: &str) -> Result<String, ProjectError> {
    let mut file = archive
        .by_name(name)
        .map_err(|e| ProjectError::Zip(format!("{name}: {e}")))?;
    let mut s = String::new();
    file.read_to_string(&mut s)
        .map_err(|e| ProjectError::Io(e.to_string()))?;
    Ok(s)
}

fn parse_meshes(xml: &str) -> Result<Vec<Mesh>, ProjectError> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ProjectError::Xml(e.to_string()))?;
    let mut meshes = Vec::new();
    for object in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "object")
    {
        let Some(mesh_node) = object
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "mesh")
        else {
            continue;
        };
        let mut verts: Vec<Vec3> = Vec::new();
        if let Some(vs) = mesh_node
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "vertices")
        {
            for v in vs.children().filter(|n| n.is_element() && n.tag_name().name() == "vertex") {
                verts.push(Vec3::new(attr_f32(&v, "x"), attr_f32(&v, "y"), attr_f32(&v, "z")));
            }
        }
        let mut tris = Vec::new();
        if let Some(ts) = mesh_node
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "triangles")
        {
            for t in ts.children().filter(|n| n.is_element() && n.tag_name().name() == "triangle") {
                let (a, b, c) = (attr_usize(&t, "v1"), attr_usize(&t, "v2"), attr_usize(&t, "v3"));
                if let (Some(va), Some(vb), Some(vc)) = (verts.get(a), verts.get(b), verts.get(c)) {
                    tris.push(Triangle::new(*va, *vb, *vc));
                }
            }
        }
        meshes.push(Mesh::new(tris));
    }
    Ok(meshes)
}

fn attr_f32(node: &roxmltree::Node<'_, '_>, name: &str) -> f32 {
    node.attribute(name).and_then(|s| s.parse().ok()).unwrap_or(0.0)
}

fn attr_usize(node: &roxmltree::Node<'_, '_>, name: &str) -> usize {
    node.attribute(name).and_then(|s| s.parse().ok()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oni_profiles::{ExposureSettings, LiftSettings};
    use oni_types::AntiAlias;
    use std::io::Cursor;

    fn sample_settings() -> PrintSettings {
        PrintSettings {
            layer_height_um: 50,
            bottom_layers: 5,
            anti_alias: AntiAlias::None,
            exposure: ExposureSettings {
                normal_s: 2.5,
                bottom_s: 30.0,
                transition_layers: 3,
                light_off_delay_s: 0.5,
            },
            lift: LiftSettings {
                lift_height_mm: 6.0,
                lift_speed_mm_min: 65.0,
                retract_speed_mm_min: 150.0,
                rest_before_lift_s: 0.0,
                rest_after_lift_s: 0.5,
            },
        }
    }

    fn sample_project() -> Project {
        Project {
            printer_id: "elegoo/saturn-3-ultra".into(),
            settings: sample_settings(),
            format: FormatId::Goo,
            objects: vec![ProjectObject {
                name: "part".into(),
                mesh: Mesh::new(vec![
                    Triangle::new(Vec3::new(0.0, 0.0, 0.0), Vec3::new(2.0, 0.0, 0.0), Vec3::new(0.0, 2.0, 1.0)),
                    Triangle::new(Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 2.0, 1.0), Vec3::new(0.0, 0.0, 3.0)),
                ]),
                rotation_deg: [10.0, 0.0, 45.0],
                scale_pct: 120.0,
                position_mm: [50.0, 30.0, 0.0],
            }],
        }
    }

    #[test]
    fn project_roundtrips() {
        let project = sample_project();
        let mut cursor = Cursor::new(Vec::new());
        save(&project, &mut cursor).unwrap();
        let bytes = cursor.into_inner();
        assert!(!bytes.is_empty());

        let loaded = load(Cursor::new(bytes)).unwrap();
        assert_eq!(loaded.printer_id, "elegoo/saturn-3-ultra");
        assert_eq!(loaded.format, FormatId::Goo);
        assert_eq!(loaded.objects.len(), 1);
        let o = &loaded.objects[0];
        assert_eq!(o.name, "part");
        assert_eq!(o.mesh.triangle_count(), 2);
        assert!((o.scale_pct - 120.0).abs() < 1e-3);
        assert!((o.position_mm[0] - 50.0).abs() < 1e-3);
        assert!((o.rotation_deg[2] - 45.0).abs() < 1e-3);
    }
}
