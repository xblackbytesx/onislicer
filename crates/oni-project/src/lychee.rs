// SPDX-License-Identifier: AGPL-3.0-or-later
//! Opening scenes saved by Lychee Slicer (`.lys`), so work done there can be continued here.
//!
//! Only reading. How such a file is laid out was described before us by the DragonFruit project
//! (its mesh specification and import plugin) and by Breadslicer (its `sc-lys` crate); this is our
//! own reader after those descriptions, checked on scenes people made public.
//!
//! The file is an index in JSON and the entries it names: a mesh per model, and `scene.bin`, which
//! is MessagePack with a repeating key added to its bytes. A model stands scaled, then turned
//! about the plate's X, Y and Z in that order, with its lowest point at `position.z`. Supports and
//! drain holes are in the mesh's own frame, their sizes in real millimeters.
//!
//! What comes along is where each support touches the model and how thick it is there. The columns
//! below are ours to build: that is what keeps them editable like any other support.
//!
//! **A maker's lock is kept.** Lychee lets a maker say that a model may not leave it, or may only
//! be sliced there. Such a model is left out and named in [`LycheeScene::notes`].

use crate::{DrainHoleData, ProjectObject};
use glam::{EulerRot, Mat3, Quat, Vec3};
use oni_geo::support::{ManualSupport, Raft, SupportConfig, SupportEdits};
use oni_geo::{Infill, Mesh, Triangle};
use oni_profiles::{PrinterProfile, ProfileRegistry};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Added to the bytes of `scene.bin`, over and over.
const KEY: &[u8] = b"a8ee1146-8d03-4b69-8a67-59009a3f9ee7";

/// Scales an object can have here (1 = as made). Outside it the size goes into the mesh: models in
/// meters or inches are scaled hundreds of times.
const SCALES: std::ops::RangeInclusive<f32> = 0.01..=20.0;

/// What a Lychee scene holds, as far as it means something here.
#[derive(Debug, Default)]
pub struct LycheeScene {
    /// Their supports are still to be generated from `support_edits`. Positions are from the
    /// **middle** of the plate, where ours are from its corner: the plate they go on is not known
    /// here.
    pub objects: Vec<ProjectObject>,
    pub plates: usize,
    /// Brand and model, as Lychee names it.
    pub printer: Option<String>,
    /// Width and depth of its plate (mm).
    pub plate_mm: Option<[f32; 2]>,
    pub layer_height_um: Option<u32>,
    /// What was left out or comes back differently, each a short phrase for the user.
    pub notes: Vec<String>,
    /// Lychee saved it before its models were loaded. They are in the file, but what stood on them
    /// is usually lost.
    pub saved_unloaded: bool,
}

impl LycheeScene {
    /// The printer the scene was made for, if it is one of these.
    pub fn printer_in<'a>(&self, reg: &'a ProfileRegistry) -> Option<&'a PrinterProfile> {
        let theirs = self.printer.as_deref()?;
        let same = |ours: &str| ours.eq_ignore_ascii_case(theirs);
        // We say which screen a Saturn has where there were two. Then the plate has to agree.
        let fits = |p: &PrinterProfile| {
            self.plate_mm.is_some_and(|[w, d]| {
                let [x, y, _] = p.build_volume_mm;
                (x - w).abs() < 1.0 && (y - d).abs() < 1.0
            })
        };
        let short = |p: &PrinterProfile| p.meta.name.strip_suffix(" 12K").is_some_and(same);
        reg.printers()
            .find(|p| same(&p.meta.name))
            .or_else(|| reg.printers().find(|p| short(p) && fits(p)))
    }
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum LycheeError {
    #[error("i/o error: {0}")]
    Io(String),
    #[error("this is not a Lychee scene we can read ({0})")]
    Unreadable(&'static str),
    #[error("this Lychee scene has no models we can open{0}")]
    Empty(String),
}

use LycheeError::Unreadable;

/// Read a scene from a file.
pub fn load_path(path: impl AsRef<std::path::Path>) -> Result<LycheeScene, LycheeError> {
    load(&std::fs::read(path).map_err(|e| LycheeError::Io(e.to_string()))?)
}

/// Read a scene from the bytes of a whole `.lys` file.
pub fn load(bytes: &[u8]) -> Result<LycheeScene, LycheeError> {
    let entries = entries(bytes)?;
    let raised = *entries.get("scene.bin").ok_or(Unreadable("no scene"))?;
    let plain: Vec<u8> = raised
        .iter()
        .zip(KEY.iter().cycle())
        .map(|(b, k)| b.wrapping_sub(*k))
        .collect();
    let scene = Value::parse(&plain).ok_or(Unreadable("a damaged or newer scene"))?;
    let objects = scene.at(&["objects", "present"]);
    if objects.get("byId").is_null() {
        return Err(Unreadable("no list of models"));
    }

    let plate_rows = rows(scene.at(&["plates", "present"]));
    let mut out = LycheeScene {
        plates: plate_rows.len().max(1),
        printer: selected(scene.get("printers")).text("name"),
        plate_mm: plate_rows.first().and_then(|(_, p)| {
            let size = p.get("size");
            Some([size.get("x").size()?, size.get("y").size()?])
        }),
        layer_height_um: layer_height(selected(scene.get("resins"))),
        ..Default::default()
    };
    let mut parts = Parts::of(&scene);
    let mut meshes = HashMap::new();
    let (mut locked, mut cutters, mut broken) = (Vec::new(), Vec::new(), Vec::new());
    let rows = rows(objects);
    // One that is not on the scene is not meant to print. When none of them is, the scene was saved
    // too early instead, and they are what there is to open.
    let absent = |o: &Value| o.get("isOnScene").is(false);
    out.saved_unloaded = !rows.is_empty() && rows.iter().all(|(_, o)| absent(o));
    for (id, o) in rows {
        if absent(o) && !out.saved_unloaded {
            continue;
        }
        let name = o.text("name").unwrap_or_else(|| "model".into());
        let restrictions = o.get("restrictions");
        if ["no3dExportable", "proSlicingOnly"]
            .iter()
            .any(|r| restrictions.get(r).is(true))
        {
            locked.push(name);
            continue;
        }
        // It cuts another model instead of being printed. Printing it would be worse than nothing.
        let mode = o.text("booleanMode");
        if o.get("isHole").is(true) || mode.is_some_and(|m| m != "none") {
            cutters.push(name);
            continue;
        }
        let hash = o.get("properties").text("hash").unwrap_or_default();
        let plate_id = o.get("plateId").str();
        let plate = plate_rows.iter().position(|(id, _)| Some(*id) == plate_id);
        let plate = plate.unwrap_or(0);
        let origin = plate_rows.get(plate).map(|(_, p)| p.get("position"));
        let origin = origin.and_then(Value::vec3).unwrap_or(Vec3::ZERO);

        let scale = o.get("scale").vec3().unwrap_or(Vec3::ONE);
        if scale.min_element() == 0.0 && scale.max_element() == 0.0 {
            broken.push(name);
            continue;
        }
        let (baked, scale) = split_scale(scale);
        let key = (hash.clone(), baked.to_array().map(f32::to_bits));
        let mesh = match meshes.get(&key) {
            Some(mesh) => Arc::clone(mesh),
            None => {
                let entry = entries.get(format!("{hash}.bin").as_str());
                let Some(mesh) = entry.and_then(|b| read_mesh(b, baked)) else {
                    broken.push(name);
                    continue;
                };
                Arc::clone(meshes.entry(key).or_insert(Arc::new(mesh)))
            }
        };
        let place = Place {
            plate,
            origin,
            baked,
            scale,
        };
        let mut object = object(name, mesh, o, place, parts.take(id)).sanitized();
        // It was raised for supports that are gone; new ones raise it by themselves.
        if out.saved_unloaded && object.support_edits.added.is_empty() {
            object.position_mm[2] = 0.0;
        }
        out.objects.push(object);
    }

    out.notes
        .extend(named("locked in Lychee by the maker", &locked));
    out.notes
        .extend(named("used there to cut another model", &cutters));
    out.notes.extend(named("not readable", &broken));
    if out.objects.is_empty() {
        let why = out.notes.join(", ");
        return Err(LycheeError::Empty(if why.is_empty() {
            why
        } else {
            format!(": {why}")
        }));
    }
    if parts.solid_blocks > 0 {
        out.notes
            .push("the blocks that keep a hollow model solid in places".into());
    }
    Ok(out)
}

/// Where a model stands, apart from what its own row says.
struct Place {
    plate: usize,
    /// Of its plate, among Lychee's plates.
    origin: Vec3,
    /// The part of the scale that went into the mesh.
    baked: Vec3,
    scale: Vec3,
}

/// One model of the scene.
fn object(name: String, mesh: Arc<Mesh>, o: &Value, at: Place, parts: Belongings) -> ProjectObject {
    let deg = o.get("rotation").vec3().unwrap_or(Vec3::ZERO);
    let rad = Vec3::new(deg.x, deg.y, deg.z).map(f32::to_radians);
    let turn =
        Quat::from_rotation_z(rad.z) * Quat::from_rotation_y(rad.y) * Quat::from_rotation_x(rad.x);
    // Ours are the same three turns, but in the other order.
    let rotation = if [rad.x, rad.y, rad.z].iter().filter(|a| **a != 0.0).count() <= 1 {
        deg
    } else {
        Vec3::from(turn.to_euler(EulerRot::XYZ)).map(f32::to_degrees)
    };
    // Lychee turns a model about its mesh's origin, we about the middle of its box. Those are the
    // same spot in every file seen, but nothing says they have to be.
    let middle = mesh.aabb().map_or(Vec3::ZERO, |b| b.center());
    let off = Mat3::from_quat(turn) * (at.scale * middle);
    let position = o.get("position").vec3().unwrap_or(Vec3::ZERO);
    let xy = position - at.origin + off;

    let hollowing = o.get("hollowing");
    let hollow = hollowing.get("enabled").is(true);
    let size = |v: &Value, key| v.get(key).size();
    let wall = hollow.then(|| size(hollowing, "outer").unwrap_or(2.0));
    let infill = (hollow && hollowing.get("infillEnabled").is(true)).then(|| Infill {
        cell_mm: size(hollowing, "infillInterval").unwrap_or(Infill::default().cell_mm),
        ..Infill::default()
    });
    let drain_holes = parts.drains.iter().filter_map(|h| {
        let settings = h.get("settings");
        Some(DrainHoleData {
            point: (h.get("tip").vec3()? * at.baked).to_array(),
            // Theirs points out of the model, ours into it.
            dir: (-(h.get("tipNormal").vec3()? / at.baked))
                .try_normalize()?
                .to_array(),
            radius_mm: size(settings, "diameter").unwrap_or(3.0) / 2.0,
            length_mm: size(settings, "depth").unwrap_or(3.0),
            through_wall: hollow,
        })
    });

    let contacts: Vec<(Vec3, f32)> = parts
        .supports
        .iter()
        .filter_map(|s| {
            let tip = s.at(&["settings", "tip"]);
            let radius = size(tip, "pointDiameter").unwrap_or(0.3) / 2.0;
            Some((s.get("tip").vec3()? * at.baked, radius))
        })
        .collect();
    let lift = position.z - at.origin.z;
    let supported = !contacts.is_empty();
    let mut cfg = SupportConfig::default();
    if supported {
        // Each contact keeps its own size. The rest of a support is what most of them have.
        let most = |part, key| {
            usual(
                parts
                    .supports
                    .iter()
                    .map(|s| s.at(&["settings", part, key])),
            )
        };
        let half = |v: Option<f32>, or: f32| v.map_or(or, |d| d / 2.0);
        cfg.contact_radius_mm = half(most("tip", "pointDiameter"), cfg.contact_radius_mm);
        cfg.pillar_radius_mm = half(most("tip", "diameter"), cfg.pillar_radius_mm);
        cfg.base_radius_mm = half(most("base", "diameter"), cfg.base_radius_mm);
        cfg.tip_length_mm = most("tip", "length").unwrap_or(cfg.tip_length_mm);
        cfg.lift_mm = lift.max(0.0);
        // One that stands on the model there has to be able to do so here.
        cfg.allow_on_model = parts
            .supports
            .iter()
            .any(|s| s.get("isBaseTip").is(true) && s.get("parentBaseId").str().is_none());
        cfg.raft = o
            .at(&["foundation", "enabled"])
            .is(true)
            .then(Raft::default);
    }
    ProjectObject {
        plate: at.plate,
        name,
        rotation_deg: rotation.to_array(),
        scale_pct: (at.scale * 100.0).to_array(),
        scale_locked: at.scale == Vec3::splat(at.scale.x),
        position_mm: [xy.x, xy.y, if supported { lift.min(0.0) } else { lift }],
        hollow_wall_mm: wall,
        drain_holes: drain_holes.collect(),
        infill,
        support: None,
        support_cfg: Some(cfg),
        support_edits: SupportEdits {
            manual_only: supported,
            added: contacts
                .into_iter()
                .map(|(pos, radius)| ManualSupport {
                    pos,
                    contact_radius_mm: Some(radius),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        },
        blocked_areas: Vec::new(),
        locked: false,
        protected_side: None,
        mesh,
    }
}

/// The part of a scale that has to go into the mesh (mirroring, and sizes past what an object can
/// be scaled by), and what is left for the object.
fn split_scale(scale: Vec3) -> (Vec3, Vec3) {
    let scale = scale.map(|s| if s == 0.0 { 1.0 } else { s });
    let size = scale.abs();
    if size.to_array().iter().all(|s| SCALES.contains(s)) {
        (scale.signum(), size)
    } else {
        (scale, Vec3::ONE)
    }
}

/// The value most of them have.
fn usual<'a>(values: impl Iterator<Item = &'a Value>) -> Option<f32> {
    let mut seen: Vec<(f32, usize)> = Vec::new();
    for v in values.filter_map(Value::size) {
        match seen.iter_mut().find(|(s, _)| (s - v).abs() < 1e-3) {
            Some((_, n)) => *n += 1,
            None => seen.push((v, 1)),
        }
    }
    // The first of equals, so the same file always gives the same answer.
    let most = seen.iter().map(|(_, n)| *n).max()?;
    seen.iter().find(|(_, n)| *n == most).map(|(v, _)| *v)
}

fn layer_height(resin: &Value) -> Option<u32> {
    let h = resin.at(&["normalLayerHeight", "value"]).size()?;
    (5.0..=300.0).contains(&h).then(|| h.round() as u32)
}

/// `what`, with the first few names it goes for.
fn named(what: &str, names: &[String]) -> Option<String> {
    const SHOWN: usize = 3;
    if names.is_empty() {
        return None;
    }
    let mut list = names[..names.len().min(SHOWN)].join(", ");
    if names.len() > SHOWN {
        list += &format!(" and {} more", names.len() - SHOWN);
    }
    Some(format!("{list} ({what})"))
}

/// What belongs to one model.
#[derive(Default)]
struct Belongings<'a> {
    supports: Vec<&'a Value>,
    drains: Vec<&'a Value>,
}

/// Supports and drain holes, by the model they are on.
struct Parts<'a> {
    by_model: HashMap<&'a str, Belongings<'a>>,
    solid_blocks: usize,
}

impl<'a> Parts<'a> {
    fn of(scene: &'a Value) -> Self {
        let mut by_model: HashMap<&str, Belongings> = HashMap::new();
        for (_, s) in rows(scene.at(&["supports", "present"])) {
            // Braces end on another support instead of the model. Ours come with the columns.
            if s.get("parentTipId").str().is_some() {
                continue;
            }
            if let Some(model) = s.get("objectIdTip").str() {
                by_model.entry(model).or_default().supports.push(s);
            }
        }
        for (_, h) in rows(scene.at(&["holes", "present"])) {
            if let Some(model) = h.get("objectId").str() {
                by_model.entry(model).or_default().drains.push(h);
            }
        }
        Self {
            by_model,
            solid_blocks: rows(scene.at(&["hollowBlockers", "present"])).len(),
        }
    }

    fn take(&mut self, model: &str) -> Belongings<'a> {
        self.by_model.remove(model).unwrap_or_default()
    }
}

/// The rows of a `{byId, allIds}` table, in the order of `allIds`.
fn rows(table: &Value) -> Vec<(&str, &Value)> {
    let Value::Map(by_id) = table.get("byId") else {
        return Vec::new();
    };
    match table.get("allIds") {
        Value::Array(ids) => {
            let at: HashMap<&str, &Value> = by_id.iter().map(|(k, v)| (k.as_str(), v)).collect();
            let mut seen = HashSet::new();
            ids.iter()
                .filter_map(Value::str)
                .filter(|id| seen.insert(*id))
                .filter_map(|id| at.get_key_value(id).map(|(k, v)| (*k, *v)))
                .collect()
        }
        _ => by_id.iter().map(|(k, v)| (k.as_str(), v)).collect(),
    }
}

/// The chosen row of a `{byId, selectedId}` table.
fn selected(table: &Value) -> &Value {
    table
        .get("selectedId")
        .str()
        .map_or(&Value::Null, |id| table.at(&["byId", id]))
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    let four = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(four.try_into().ok()?) as usize)
}

/// The entries of the file by name.
fn entries(bytes: &[u8]) -> Result<HashMap<String, &[u8]>, LycheeError> {
    let cut = Unreadable("cut short");
    let (Some(head), Some(json)) = (u32_at(bytes, 4), u32_at(bytes, 12)) else {
        return Err(cut);
    };
    let index = bytes.get(16..16 + json).ok_or(Unreadable("no index"))?;
    let index: serde_json::Value =
        serde_json::from_slice(index).map_err(|_| Unreadable("no index"))?;
    let files = index["mangoFiles"]
        .as_object()
        .ok_or(Unreadable("no list of contents"))?;
    let number = |v: &serde_json::Value| -> Option<usize> {
        let n = v.as_u64().or_else(|| v.as_str()?.parse().ok())?;
        usize::try_from(n).ok()
    };
    files
        .iter()
        .map(|(name, e)| {
            let start = number(&e["offset"])?.checked_add(8 + head)?;
            let end = start.checked_add(number(&e["size"])?)?;
            Some((name.clone(), bytes.get(start..end)?))
        })
        .collect::<Option<_>>()
        .ok_or(cut)
}

/// A mesh entry: five counts, the corners of each triangle, then the vertices. `None` if damaged.
fn read_mesh(b: &[u8], scale: Vec3) -> Option<Mesh> {
    let (corners, floats) = (u32_at(b, 8)?, u32_at(b, 12)?);
    if corners == 0 || !corners.is_multiple_of(3) || !floats.is_multiple_of(3) {
        return None;
    }
    let body = b.get(20..)?;
    let split = body.len().checked_sub(floats.checked_mul(4)?)?;
    let (index, vertices) = body.split_at(split);
    let vertices: Vec<Vec3> = vertices
        .as_chunks::<12>()
        .0
        .iter()
        .map(|v| {
            let at = |i: usize| f32::from_le_bytes([v[i], v[i + 1], v[i + 2], v[i + 3]]);
            Vec3::new(at(0), at(4), at(8)) * scale
        })
        .collect();
    if !vertices.iter().all(|v| oni_geo::support::sane_point(*v)) {
        return None;
    }
    // Small meshes may use two bytes for a corner.
    let index: Vec<usize> = if index.len() == corners.checked_mul(4)? {
        let four = |c: &[u8; 4]| u32::from_le_bytes(*c) as usize;
        index.as_chunks().0.iter().map(four).collect()
    } else if index.len() == corners.checked_mul(2)? {
        let two = |c: &[u8; 2]| u16::from_le_bytes(*c) as usize;
        index.as_chunks().0.iter().map(two).collect()
    } else {
        return None;
    };
    // A mirror image needs its faces turned round to look outward again.
    let mirrored = scale.x * scale.y * scale.z < 0.0;
    let triangles = index.as_chunks::<3>().0.iter().map(|t| {
        let [a, b, c] = t.map(|i| vertices.get(i).copied());
        let (b, c) = if mirrored { (c, b) } else { (b, c) };
        Some(Triangle::new(a?, b?, c?))
    });
    triangles.collect::<Option<Vec<_>>>().map(Mesh::new)
}

/// A MessagePack value, as far as a scene uses it.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    Array(Vec<Value>),
    Map(Vec<(String, Value)>),
}

impl Value {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader { rest: bytes };
        let v = r.value(0)?;
        r.rest.is_empty().then_some(v)
    }

    /// The value of a map at `key`; `Null` when there is none.
    fn get(&self, key: &str) -> &Value {
        match self {
            Value::Map(m) => m
                .iter()
                .find(|(k, _)| k == key)
                .map_or(&Value::Null, |(_, v)| v),
            _ => &Value::Null,
        }
    }

    fn at(&self, path: &[&str]) -> &Value {
        path.iter().fold(self, |v, key| v.get(key))
    }

    fn is_null(&self) -> bool {
        *self == Value::Null
    }

    fn is(&self, b: bool) -> bool {
        *self == Value::Bool(b)
    }

    /// Text that says something.
    fn str(&self) -> Option<&str> {
        match self {
            Value::Text(t) if !t.trim().is_empty() => Some(t),
            _ => None,
        }
    }

    fn text(&self, key: &str) -> Option<String> {
        self.get(key).str().map(|t| t.trim().to_string())
    }

    fn number(&self) -> Option<f32> {
        match self {
            Value::Number(n) if n.is_finite() => Some(*n as f32),
            _ => None,
        }
    }

    /// A length, so more than nothing.
    fn size(&self) -> Option<f32> {
        self.number().filter(|n| *n > 0.0 && *n < 1.0e4)
    }

    fn vec3(&self) -> Option<Vec3> {
        let at = |key| self.get(key).number();
        let v = Vec3::new(at("x")?, at("y")?, at("z")?);
        oni_geo::support::sane_point(v).then_some(v)
    }
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    /// Deeper than any scene; a file made to nest without end must not run out of stack.
    const DEEPEST: usize = 64;

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.rest.split_at_checked(n)?;
        self.rest = rest;
        Some(head)
    }

    /// A big-endian number of `n` bytes.
    fn uint(&mut self, n: usize) -> Option<u64> {
        let bytes = self.take(n)?;
        Some(bytes.iter().fold(0, |v, b| v << 8 | u64::from(*b)))
    }

    fn len(&mut self, n: usize) -> Option<usize> {
        usize::try_from(self.uint(n)?).ok()
    }

    fn text(&mut self, len: usize) -> Option<Value> {
        let bytes = self.take(len)?;
        Some(Value::Text(String::from_utf8_lossy(bytes).into_owned()))
    }

    fn array(&mut self, len: usize, depth: usize) -> Option<Value> {
        (0..len)
            .map(|_| self.value(depth + 1))
            .collect::<Option<_>>()
            .map(Value::Array)
    }

    fn map(&mut self, len: usize, depth: usize) -> Option<Value> {
        let entry = |_| {
            let key = match self.value(depth + 1)? {
                Value::Text(t) => t,
                Value::Number(n) => n.to_string(),
                _ => return None,
            };
            Some((key, self.value(depth + 1)?))
        };
        (0..len).map(entry).collect::<Option<_>>().map(Value::Map)
    }

    fn skip(&mut self, len: usize) -> Option<Value> {
        self.take(len).map(|_| Value::Null)
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > Self::DEEPEST {
            return None;
        }
        let tag = self.take(1)?[0];
        let low = usize::from(tag);
        Some(match tag {
            0x00..=0x7f => Value::Number(f64::from(tag)),
            0x80..=0x8f => self.map(low & 0xf, depth)?,
            0x90..=0x9f => self.array(low & 0xf, depth)?,
            0xa0..=0xbf => self.text(low & 0x1f)?,
            0xc0 => Value::Null,
            0xc2 | 0xc3 => Value::Bool(tag == 0xc3),
            // Raw bytes and extensions: nothing we need is in one.
            0xc4..=0xc6 => {
                let n = self.len(1 << (tag - 0xc4))?;
                self.skip(n)?
            }
            0xc7..=0xc9 => {
                let n = self.len(1 << (tag - 0xc7))?;
                self.skip(n.checked_add(1)?)?
            }
            0xca => Value::Number(f64::from(f32::from_bits(self.uint(4)? as u32))),
            0xcb => Value::Number(f64::from_bits(self.uint(8)?)),
            0xcc..=0xcf => Value::Number(self.uint(1 << (tag - 0xcc))? as f64),
            0xd0..=0xd3 => {
                let n = 1 << (tag - 0xd0);
                let unused = 64 - 8 * n as u32;
                Value::Number(((self.uint(n)? << unused) as i64 >> unused) as f64)
            }
            0xd4..=0xd8 => self.skip((1 << (tag - 0xd4)) + 1)?,
            0xd9..=0xdb => {
                let n = self.len(1 << (tag - 0xd9))?;
                self.text(n)?
            }
            0xdc | 0xdd => {
                let n = self.len(if tag == 0xdc { 2 } else { 4 })?;
                self.array(n, depth)?
            }
            0xde | 0xdf => {
                let n = self.len(if tag == 0xde { 2 } else { 4 })?;
                self.map(n, depth)?
            }
            0xe0..=0xff => Value::Number(f64::from(tag as i8)),
            0xc1 => return None,
        })
    }
}

#[cfg(test)]
mod tests;
