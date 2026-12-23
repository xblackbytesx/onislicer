// SPDX-License-Identifier: AGPL-3.0-or-later
//! The promise the router makes, checked on what actually prints: slice the finished supports and
//! the model separately, on a raster the router does not use, and allow them to share material
//! only where a support is meant to touch.

use oni_geo::support::{Pillar, SupportConfig, SupportEdits, SupportStructure, SupportTip};
use oni_geo::{Mesh, PositionedModel, Primitive};
use oni_geo::{Triangle, Vec3};
use oni_slice::{CpuSlicer, SliceParams, Slicer};
use oni_support::SupportSession;
use oni_types::{AntiAlias, Mirror, Resolution};

const PX: f32 = 0.06;
const DZ: f32 = 0.13;

/// `mesh` stretched, turned about X and Y (degrees), and moved so its middle is at `at`.
fn part(mesh: Mesh, size: Vec3, turn: (f32, f32), at: Vec3) -> Vec<Triangle> {
    let mid = mesh.aabb().unwrap().center();
    let (sx, cx) = turn.0.to_radians().sin_cos();
    let (sy, cy) = turn.1.to_radians().sin_cos();
    let place = |p: Vec3| {
        let p = (p - mid) * size;
        let p = Vec3::new(p.x, p.y * cx - p.z * sx, p.y * sx + p.z * cx);
        Vec3::new(p.x * cy + p.z * sy, p.y, -p.x * sy + p.z * cy) + at
    };
    mesh.triangles
        .iter()
        .map(|t| {
            Triangle::new(
                place(t.vertices[0]),
                place(t.vertices[1]),
                place(t.vertices[2]),
            )
        })
        .collect()
}

/// What a sculpt throws at the router: shells pushed into each other, a sheet thinner than a grid
/// cell, slopes at every angle, a narrow gap, a small island above it all.
fn sculpt() -> PositionedModel {
    let cube = || Primitive::Cube.build(1.0);
    let ball = || Primitive::Sphere.build(1.0);
    let mut t = part(
        ball(),
        Vec3::splat(14.0),
        (0.0, 0.0),
        Vec3::new(20.0, 20.0, 14.0),
    );
    t.extend(part(
        ball(),
        Vec3::splat(9.0),
        (0.0, 0.0),
        Vec3::new(26.0, 21.0, 19.0),
    ));
    t.extend(part(
        cube(),
        Vec3::new(18.0, 3.0, 5.0),
        (25.0, 35.0),
        Vec3::new(17.0, 25.0, 17.0),
    ));
    t.extend(part(
        cube(),
        Vec3::new(22.0, 16.0, 0.2),
        (12.0, -8.0),
        Vec3::new(20.0, 14.0, 8.0),
    ));
    t.extend(part(
        cube(),
        Vec3::new(1.0, 14.0, 20.0),
        (0.0, 0.0),
        Vec3::new(31.0, 14.0, 12.0),
    ));
    t.extend(part(
        cube(),
        Vec3::new(8.0, 8.0, 1.0),
        (0.0, 0.0),
        Vec3::new(26.0, 10.0, 16.0),
    ));
    t.extend(part(
        cube(),
        Vec3::new(8.0, 8.0, 1.0),
        (6.0, 0.0),
        Vec3::new(26.0, 10.0, 18.2),
    ));
    t.extend(part(
        cube(),
        Vec3::splat(1.2),
        (30.0, 30.0),
        Vec3::new(12.0, 10.0, 24.0),
    ));
    PositionedModel::new(Mesh::new(t))
}

/// Is `p` where one of the supports is meant to be in the model?
fn meant_to_touch(s: &SupportStructure, p: Vec3) -> bool {
    let flat = |a: Vec3| (a.x - p.x).hypot(a.y - p.y);
    let tip = |t: &SupportTip| (t.contact - p).length() < 0.3 + 2.0 * t.radius_mm + t.depth_mm;
    // A base, and the ground sloping up around it.
    let stands = |base: Vec3, r: f32| flat(base) < 1.5 * r + 0.1 && (p.z - base.z).abs() < 0.9;
    s.tips
        .iter()
        .any(|t| tip(t) || (t.cone_mm == 0.0 && stands(t.base, t.pillar_radius_mm)))
        || s.pillars
            .iter()
            .any(|q| !q.on_plate && stands(q.base, q.radius_mm))
}

/// Does this tip end on the pillar: at its top, or an arm somewhere along it?
fn stands_on(p: &Pillar, t: &SupportTip) -> bool {
    p.top == t.base
        || (t.cone_mm > 0.0
            && p.base.truncate() == t.base.truncate()
            && (p.base.z..p.top.z).contains(&t.base.z)
            && t.pillar_radius_mm <= p.radius_mm)
}

fn assert_nothing_cuts(model: &PositionedModel, cfg: &SupportConfig) -> SupportStructure {
    let s = SupportSession::new(model, cfg)
        .unwrap()
        .build(&SupportEdits::default(), &[]);
    let solids = Mesh::new(s.solids.iter().flat_map(|m| m.triangles.clone()).collect());
    let bb = model.world_aabb().unwrap();
    let origin = glam::Vec2::new(bb.min.x - 0.037, bb.min.y - 0.041);
    let (nx, ny) = ((bb.size().x / PX) as u32 + 2, (bb.size().y / PX) as u32 + 2);
    let params = SliceParams {
        resolution: Resolution::new(nx, ny),
        pixel_size_um: (PX * 1000.0, PX * 1000.0),
        layer_height_um: (DZ * 1000.0) as u32,
        plate_origin_mm: origin,
        mirror: Mirror::None,
        antialias: AntiAlias::None,
        xy_compensation_mm: [0.0, 0.0],
    };
    let supports = PositionedModel::new(solids);
    let (a, b) = (CpuSlicer::new(model), CpuSlicer::new(&supports));
    let mut cuts = Vec::new();
    for k in 0..(bb.max.z / DZ) as u32 {
        let (a, b) = (
            a.slice_layer(k, &params).unwrap(),
            b.slice_layer(k, &params).unwrap(),
        );
        for (i, (m, u)) in a.bitmap.pixels.iter().zip(&b.bitmap.pixels).enumerate() {
            if *m != 0 && *u != 0 {
                let p = Vec3::new(
                    origin.x + ((i as u32 % nx) as f32 + 0.5) * PX,
                    origin.y + ((i as u32 / nx) as f32 + 0.5) * PX,
                    (k as f32 + 0.5) * DZ,
                );
                if !meant_to_touch(&s, p) {
                    cuts.push(p);
                }
            }
        }
    }
    assert!(
        cuts.is_empty(),
        "{} pixels of support inside the model, first at {}",
        cuts.len(),
        cuts[0]
    );
    s
}

#[test]
fn supports_only_enter_the_model_where_they_touch_it() {
    let cfg = SupportConfig {
        allow_on_model: true,
        ..SupportConfig::default()
    };
    let s = assert_nothing_cuts(&sculpt(), &cfg);
    assert!(s.tips.len() > 30, "only {} supports", s.tips.len());
    // Every stub bridges a real gap; none is a blob on the surface it should hold up.
    for t in &s.tips {
        assert!((t.contact - t.base).length() >= 0.3, "{t:?}");
    }
}

#[test]
fn plate_only_supports_never_stand_on_the_model() {
    let cfg = SupportConfig::default();
    assert!(!cfg.allow_on_model, "supports on the model are opt-in");
    let s = assert_nothing_cuts(&sculpt(), &cfg);
    assert!(s.pillars.iter().all(|p| p.on_plate));
    // Some of these are only reached by an arm, which the check above slices too.
    assert!(s.tips.iter().any(|t| t.cone_mm > 0.0));
    // A tip without a pillar is only right this low, where it stands on the plate itself.
    for t in &s.tips {
        assert!(
            t.base.z == 0.0 || s.pillars.iter().any(|p| stands_on(p, t)),
            "{t:?}"
        );
    }
}
