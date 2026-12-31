// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use serde_json::json;

/// The smallest MessagePack that says the same.
fn pack(v: &serde_json::Value, out: &mut Vec<u8>) {
    use serde_json::Value as J;
    let head = |out: &mut Vec<u8>, tag: u8, n: usize| {
        out.push(tag);
        out.extend((n as u32).to_be_bytes());
    };
    match v {
        J::Null => out.push(0xc0),
        J::Bool(b) => out.push(0xc2 + u8::from(*b)),
        J::Number(n) => {
            out.push(0xcb);
            out.extend(n.as_f64().unwrap().to_be_bytes());
        }
        J::String(s) => {
            head(out, 0xdb, s.len());
            out.extend(s.bytes());
        }
        J::Array(a) => {
            head(out, 0xdd, a.len());
            a.iter().for_each(|v| pack(v, out));
        }
        J::Object(m) => {
            head(out, 0xdf, m.len());
            for (k, v) in m {
                pack(&J::String(k.clone()), out);
                pack(v, out);
            }
        }
    }
}

/// A file with this scene and a 10 mm cube called `cube`, its faces outward.
fn file(scene: &serde_json::Value) -> Vec<u8> {
    let cube = oni_geo::Primitive::Cube.build(10.0);
    let middle = cube.aabb().unwrap().center();
    let (vertices, index) = cube.indexed();
    let mut mesh = Vec::new();
    for n in [2, 12, index.len(), vertices.len() * 3, 0] {
        mesh.extend((n as u32).to_le_bytes());
    }
    mesh.extend(index.iter().flat_map(|i| i.to_le_bytes()));
    let floats = vertices.iter().flat_map(|v| (*v - middle).to_array());
    mesh.extend(floats.flat_map(f32::to_le_bytes));

    let mut raised = Vec::new();
    pack(scene, &mut raised);
    for (b, k) in raised.iter_mut().zip(KEY.iter().cycle()) {
        *b = b.wrapping_add(*k);
    }
    let index = json!({
        "version": "3.1.0",
        "mangoFiles": {
            "cube.bin": { "offset": 0, "size": mesh.len() },
            "scene.bin": { "offset": mesh.len(), "size": raised.len() },
        }
    })
    .to_string();
    let mut out = Vec::new();
    for n in [4, index.len() + 8, index.len() + 4, index.len()] {
        out.extend((n as u32).to_le_bytes());
    }
    out.extend(index.bytes());
    out.extend(mesh);
    out.extend(raised);
    out
}

fn xyz(x: f64, y: f64, z: f64) -> serde_json::Value {
    json!({ "x": x, "y": y, "z": z })
}

fn table(rows: serde_json::Value) -> serde_json::Value {
    let ids: Vec<_> = rows.as_object().unwrap().keys().cloned().collect();
    json!({ "present": { "byId": rows, "allIds": ids } })
}

fn cube(name: &str) -> serde_json::Value {
    json!({
        "name": name, "plateId": "pl0", "properties": { "hash": "cube" },
        "position": xyz(1.0, 2.0, 0.0), "rotation": xyz(0.0, 0.0, 0.0), "scale": xyz(1.0, 1.0, 1.0),
    })
}

fn scene(objects: serde_json::Value) -> serde_json::Value {
    json!({
        "objects": table(objects),
        "plates": table(json!({ "pl0": {
            "position": xyz(0.0, 0.0, 0.0), "size": xyz(211.68, 118.37, 220.0),
        } })),
    })
}

fn with(mut v: serde_json::Value, more: serde_json::Value) -> serde_json::Value {
    let more = more.as_object().unwrap().clone();
    v.as_object_mut().unwrap().extend(more);
    v
}

fn support(tip: serde_json::Value, wide: f64) -> serde_json::Value {
    json!({
        "objectIdTip": "a", "tip": tip, "parentTipId": null, "parentBaseId": null,
        "settings": {
            "tip": { "pointDiameter": wide, "diameter": 1.2, "length": 3.0 },
            "base": { "diameter": 6.0 },
        },
    })
}

fn near(a: Vec3, b: Vec3) -> bool {
    a.distance(b) < 0.02
}

/// The numbers of a real scene saved by Lychee 7.6: a cube turned about all three axes, scaled
/// differently along each, with one trunk that carries branches. Lychee keeps where a branch meets
/// the trunk apart from the trunk's own tip, so the two only line up when the turns are read in
/// the right order; and that spot is only above the plate when the height is the lowest point's.
#[test]
fn a_turned_and_stretched_model_stands_where_it_did() {
    let turned = with(
        cube("cube"),
        json!({
            "position": xyz(-53.485, 10.759, 25.944),
            "rotation": xyz(27.66, -23.144, -11.641),
            "scale": xyz(3.54, 2.553, 1.851),
        }),
    );
    let v = with(
        scene(json!({ "a": turned })),
        json!({ "supports": table(json!({ "s": support(xyz(-5.0, 4.387, 1.665), 0.4) })) }),
    );
    let read = load(&file(&v)).unwrap();
    let o = &read.objects[0];
    let cfg = o.support_cfg.unwrap();
    assert!((cfg.lift_mm - 25.944).abs() < 1e-3 && o.position_mm[2] == 0.0);
    let offset = Vec3::from(o.position_mm) + Vec3::Z * cfg.lift_mm;
    let t = oni_geo::placement_transform(
        &o.mesh,
        Vec3::from(o.scale_pct) / 100.0,
        o.rotation_deg.map(f32::to_radians),
        offset,
    );
    let at = Vec3::new(-53.485, 10.759, 0.0);
    let tip = t.transform_point3(o.support_edits.added[0].pos);
    // The tip goes 3.13 mm out along the face, and its trunk stands under the end of that.
    let out = (t.inverse().transpose())
        .transform_vector3(Vec3::new(-0.998, -0.04, -0.056))
        .normalize();
    let trunk = tip + out * 3.13;
    let meets = t.transform_point3(Vec3::new(-8.628, 0.176, -9.415));
    assert!(
        near(trunk.with_z(0.0), meets.with_z(0.0)),
        "{trunk} {meets}"
    );
    assert!(near(meets.with_z(0.0), at + Vec3::new(-19.94, 12.77, 0.0)));
    assert!(meets.z > 0.0);
}

#[test]
fn supports_keep_their_places_and_sizes() {
    let brace = with(
        support(xyz(0.0, 0.0, 0.0), 0.4),
        json!({ "parentTipId": "s1" }),
    );
    let v = with(
        scene(json!({
            "a": with(cube("cube"), json!({ "position": xyz(0.0, 0.0, 6.0) })),
            "b": cube("bare"),
        })),
        json!({ "supports": table(json!({
            "s1": support(xyz(0.0, 0.0, -5.0), 0.45),
            "s2": support(xyz(3.0, 0.0, -5.0), 0.45),
            "s3": support(xyz(-3.0, 0.0, -5.0), 0.6),
            "s4": brace,
        })) }),
    );
    let read = load(&file(&v)).unwrap();
    let edits = &read.objects[0].support_edits;
    let widths: Vec<_> = edits.added.iter().map(|m| m.contact_radius_mm).collect();
    assert_eq!(widths, [Some(0.225), Some(0.225), Some(0.3)]);
    assert!(edits.manual_only);
    let cfg = read.objects[0].support_cfg.unwrap();
    assert_eq!(
        (cfg.contact_radius_mm, cfg.pillar_radius_mm, cfg.lift_mm),
        (0.225, 0.6, 6.0)
    );
    assert!(!cfg.allow_on_model && cfg.raft.is_none());
    // One without supports has none to generate, and stands where it stood.
    let bare = &read.objects[1];
    assert!(bare.support_edits.is_empty());
    assert_eq!(bare.position_mm, [1.0, 2.0, 0.0]);
    // Copies share their mesh.
    assert!(Arc::ptr_eq(&read.objects[0].mesh, &bare.mesh));
}

#[test]
fn hollowing_and_drain_holes_come_along() {
    let hollow = with(
        cube("cube"),
        json!({ "hollowing": { "enabled": true, "outer": 1.5 } }),
    );
    let v = with(
        scene(json!({ "a": hollow })),
        json!({
            "holes": table(json!({ "h": {
                "objectId": "a", "tip": xyz(0.0, 0.0, -5.0), "tipNormal": xyz(0.0, 0.0, -1.0),
                "settings": { "diameter": 3.5, "depth": 2.0 },
            } })),
            "hollowBlockers": table(json!({ "b": { "objectId": "a" } })),
        }),
    );
    let read = load(&file(&v)).unwrap();
    let o = &read.objects[0];
    assert_eq!(o.hollow_wall_mm, Some(1.5));
    let h = o.drain_holes[0];
    assert_eq!(
        (h.dir, h.radius_mm, h.through_wall),
        ([0.0, 0.0, 1.0], 1.75, true)
    );
    assert_eq!(read.notes.len(), 1, "{:?}", read.notes);
}

/// What its maker does not let out of Lychee does not come out of it here either.
#[test]
fn a_locked_model_is_left_out_and_named() {
    let locked = |what: &str| with(cube("Secret"), json!({ "restrictions": { what: true } }));
    for what in ["no3dExportable", "proSlicingOnly"] {
        let read = load(&file(&scene(
            json!({ "a": locked(what), "b": cube("open") }),
        )))
        .unwrap();
        assert_eq!(read.objects.len(), 1);
        assert_eq!(read.objects[0].name, "open");
        assert!(read.notes[0].contains("Secret"));
        let alone = load(&file(&scene(json!({ "a": locked(what) })))).unwrap_err();
        assert!(alone.to_string().contains("Secret"), "{alone}");
    }
}

#[test]
fn models_that_cut_others_are_not_printed() {
    let read = load(&file(&scene(json!({
        "a": cube("body"),
        "b": with(cube("cutter"), json!({ "isHole": true })),
        "c": with(cube("other"), json!({ "booleanMode": "subtract" })),
        "d": with(cube("gone"), json!({ "isOnScene": false })),
    }))))
    .unwrap();
    assert_eq!(read.objects.len(), 1);
    assert_eq!(read.notes.len(), 1);
}

/// Lychee can save a scene before its models are loaded: none of them is on it then, and the
/// supports are gone. The models are still there to open, back on the plate.
#[test]
fn a_scene_saved_before_it_was_loaded_still_gives_its_models() {
    let early = |name| {
        let gone = json!({ "isOnScene": false, "position": xyz(10.0, 5.0, 4.0) });
        with(cube(name), gone)
    };
    let read = load(&file(&scene(json!({ "a": early("a"), "b": early("b") })))).unwrap();
    assert!(read.saved_unloaded);
    assert_eq!(read.objects.len(), 2);
    assert_eq!(read.objects[0].position_mm, [10.0, 5.0, 0.0]);
    let read = load(&file(&scene(json!({ "a": early("a"), "b": cube("b") })))).unwrap();
    assert!(!read.saved_unloaded);
    assert_eq!(read.objects.len(), 1);
}

/// A mirrored model, and one made in meters: what an object's scale can't hold is in the mesh.
#[test]
fn mirrored_and_very_small_models_keep_their_size_and_side() {
    let v = scene(json!({
        "a": with(cube("a"), json!({ "scale": xyz(-1.0, 2.0, 1.0) })),
        "b": with(cube("b"), json!({ "scale": xyz(330.0, 330.0, 330.0) })),
    }));
    let v = with(
        v,
        json!({ "supports": table(json!({ "s": support(xyz(4.0, 0.0, -5.0), 0.4) })) }),
    );
    let read = load(&file(&v)).unwrap();
    let a = &read.objects[0];
    assert!(a.mesh.signed_volume() > 999.0);
    assert_eq!(a.scale_pct, [100.0, 200.0, 100.0]);
    assert_eq!(a.support_edits.added[0].pos, Vec3::new(-4.0, 0.0, -5.0));
    let b = &read.objects[1];
    assert_eq!(b.scale_pct, [100.0; 3]);
    assert!((b.mesh.aabb().unwrap().size().x - 3300.0).abs() < 0.1);
}

#[test]
fn plates_and_the_printer_are_found_again() {
    let mut v = scene(json!({
        "a": cube("a"),
        "b": with(cube("b"), json!({ "plateId": "pl1", "position": xyz(251.0, 2.0, 0.0) })),
    }));
    v["plates"] = table(json!({
        "pl0": { "position": xyz(0.0, 0.0, 0.0), "size": xyz(211.68, 118.37, 220.0) },
        "pl1": { "position": xyz(250.0, 0.0, 0.0) },
    }));
    let printer = |name: &str| json!({ "selectedId": "p", "byId": { "p": { "name": name } } });
    v["printers"] = printer("Elegoo Saturn 4 Ultra 16K");
    v["resins"] = json!({ "selectedId": "r", "byId": { "r": {
        "normalLayerHeight": { "value": 35.0, "unit": "um" },
    } } });
    let read = load(&file(&v)).unwrap();
    assert_eq!((read.plates, read.layer_height_um), (2, Some(35)));
    assert_eq!(read.objects[1].plate, 1);
    assert_eq!(read.objects[1].position_mm, [1.0, 2.0, 0.0]);

    let reg = ProfileRegistry::with_bundled();
    let found = |read: &LycheeScene| read.printer_in(&reg).map(|p| p.meta.id.0.clone());
    assert_eq!(found(&read).as_deref(), Some("elegoo/saturn-4-ultra-16k"));
    // Named without its screen, a printer is only ours if the plate is as large.
    v["printers"] = printer("Elegoo Saturn 4 Ultra");
    let mut read = load(&file(&v)).unwrap();
    let ours = reg.printer("elegoo/saturn-4-ultra").unwrap();
    read.plate_mm = Some([ours.build_volume_mm[0], ours.build_volume_mm[1]]);
    assert_eq!(found(&read).as_deref(), Some("elegoo/saturn-4-ultra"));
    read.plate_mm = Some([100.0, 50.0]);
    assert_eq!(found(&read), None);
}

/// A file is someone else's: cut short or changed anywhere, it is refused or read, never a panic.
#[test]
fn damaged_files_are_refused() {
    let v = with(
        scene(json!({ "a": cube("a") })),
        json!({ "supports": table(json!({ "s": support(xyz(0.0, 0.0, -5.0), 0.4) })) }),
    );
    let good = file(&v);
    assert!(load(&good).is_ok());
    for n in 0..good.len() {
        assert!(load(&good[..n]).is_err(), "cut at {n}");
    }
    for i in 0..good.len() {
        for flip in [0x01, 0x80, 0xff] {
            let mut bad = good.clone();
            bad[i] ^= flip;
            let _ = load(&bad);
        }
    }
    // Nested without end, and a list that says it is longer than the file.
    assert_eq!(Value::parse(&[0x91; 100_000]), None);
    assert_eq!(Value::parse(&[0xdd, 0xff, 0xff, 0xff, 0xff, 0x01]), None);
}

#[test]
fn numbers_of_every_width_are_read() {
    let of = |b: &[u8]| Value::parse(b).and_then(|v| v.number());
    assert_eq!(of(&[0x05]), Some(5.0));
    assert_eq!(of(&[0xff]), Some(-1.0));
    assert_eq!(of(&[0xcd, 0x01, 0x00]), Some(256.0));
    assert_eq!(of(&[0xd0, 0xfe]), Some(-2.0));
    assert_eq!(of(&[0xd1, 0xff, 0x00]), Some(-256.0));
    assert_eq!(
        of(&[0xd3, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
        Some(-1.0)
    );
    assert_eq!(of(&[0xca, 0x3f, 0x80, 0, 0]), Some(1.0));
}

/// Real scenes, when there are any: `ONI_LYS=<folder> cargo test -p oni-project real_scenes -- --ignored --nocapture`
#[test]
#[ignore = "needs a folder of scenes"]
fn real_scenes() {
    let dir = std::env::var("ONI_LYS").expect("ONI_LYS");
    for f in std::fs::read_dir(dir).unwrap().flatten() {
        let path = f.path();
        if path.extension().is_none_or(|e| e != "lys") {
            continue;
        }
        let read = load_path(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        println!(
            "{}: printer {:?}, {:?} um, plates {}, notes {:?}",
            path.display(),
            read.printer,
            read.layer_height_um,
            read.plates,
            read.notes
        );
        for o in &read.objects {
            println!(
                "  {}: {} triangles, volume {:.1}, at {:?}, turned {:?}, scale {:?}, {} supports, lift {:?}, wall {:?}, {} holes",
                o.name, o.mesh.triangle_count(), o.mesh.signed_volume(), o.position_mm,
                o.rotation_deg, o.scale_pct, o.support_edits.added.len(),
                o.support_cfg.map(|c| c.lift_mm), o.hollow_wall_mm, o.drain_holes.len()
            );
        }
    }
}

/// `testdata/cube.lys` is what the app's own test opens. After a change to it here:
/// `ONI_WRITE=1 cargo test -p oni-project the_sample_scene`.
#[test]
fn the_sample_scene_is_the_one_in_the_repository() {
    let corners = [
        (-4.0, -4.0),
        (4.0, -4.0),
        (-4.0, 4.0),
        (4.0, 4.0),
        (0.0, 0.0),
    ];
    let supports: serde_json::Map<_, _> = corners
        .iter()
        .enumerate()
        .map(|(i, (x, y))| {
            let wide = if i == 4 { 0.6 } else { 0.4 };
            (format!("s{i}"), support(xyz(*x, *y, -5.0), wide))
        })
        .collect();
    let v = with(
        scene(json!({
            "a": with(cube("cube"), json!({ "position": xyz(10.0, 5.0, 6.0) })),
            "b": with(cube("locked"), json!({ "restrictions": { "no3dExportable": true } })),
        })),
        json!({
            "supports": table(supports.into()),
            "printers": { "selectedId": "p", "byId": { "p": { "name": "Elegoo Saturn 4 Ultra 16K" } } },
            "resins": { "selectedId": "r", "byId": { "r": { "normalLayerHeight": { "value": 50.0 } } } },
        }),
    );
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/cube.lys");
    if std::env::var_os("ONI_WRITE").is_some() {
        std::fs::create_dir_all(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata")).unwrap();
        std::fs::write(path, file(&v)).unwrap();
    }
    assert_eq!(std::fs::read(path).unwrap(), file(&v));
}
