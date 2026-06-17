// SPDX-License-Identifier: AGPL-3.0-or-later
//! Anchor contact points without cutting through the model, using the rasterized [`SolidGrid`] for
//! all collision queries (robust on imperfect meshes).
//!
//! The **base pillar is always vertical**. If a straight drop from the contact is clear we go to the
//! plate; if "support on model" is on we rest on the first solid below; otherwise we shift the
//! vertical pillar sideways to a nearby clear column and the **tip angles up** to the contact — and
//! that angled tip is collision-checked so it can't run through the model. No downward struts, no
//! tip ever points down.

use crate::solid::SolidGrid;
use glam::Vec3;
use oni_geo::support::{Bridge, Pillar, SupportConfig, SupportPoint, SupportTip};

pub struct Routed {
    pub tips: Vec<SupportTip>,
    pub pillars: Vec<Pillar>,
    pub bridges: Vec<Bridge>,
    pub unsupported: Vec<SupportPoint>,
}

pub fn route(grid: &SolidGrid, points: &[SupportPoint], cfg: &SupportConfig) -> Routed {
    let mut tips = Vec::with_capacity(points.len());
    let mut pillars = Vec::new();

    for p in points {
        let contact = p.pos;
        let below = grid.highest_solid_below(contact.x, contact.y, contact.z);

        // Pick the (always vertical) base column and where it lands.
        let (col_x, col_y, landing_z, on_plate) = match below {
            None => (contact.x, contact.y, 0.0, true), // clear straight down to the plate
            Some(z) if cfg.allow_on_model => (contact.x, contact.y, z, false), // rest on the model
            Some(z) => match find_clear_column(grid, contact, cfg) {
                // Plate-only: shift sideways to a clear column; the tip angles up to the contact.
                Some((qx, qy)) => (qx, qy, 0.0, true),
                // Nothing reachable cleanly — rest vertically on the model rather than pierce.
                None => (contact.x, contact.y, z, false),
            },
        };

        // Joint where the vertical pillar meets the (possibly angled-up) tip.
        let joint_z = (contact.z - cfg.tip_length_mm).max(landing_z);
        let tip_base = Vec3::new(col_x, col_y, joint_z);
        tips.push(SupportTip {
            contact,
            base: tip_base,
            radius_mm: cfg.contact_radius_mm,
        });
        if joint_z > landing_z + 0.05 {
            pillars.push(Pillar {
                base: Vec3::new(col_x, col_y, landing_z),
                top: tip_base,
                radius_mm: cfg.pillar_radius_mm,
                on_plate,
            });
        }
    }

    Routed {
        tips,
        pillars,
        bridges: Vec::new(),
        unsupported: Vec::new(),
    }
}

/// Nearest `(x, y)` near the contact whose vertical column is clear to the plate **and** whose
/// angled tip up to the contact clears the model. Bounded so the bend stays "within reason".
fn find_clear_column(grid: &SolidGrid, contact: Vec3, cfg: &SupportConfig) -> Option<(f32, f32)> {
    let max_off = (cfg.tip_length_mm * 1.5).clamp(2.0, 8.0);
    const DIRS: usize = 12;
    const STEPS: usize = 4;
    let joint_z = (contact.z - cfg.tip_length_mm).max(0.0);
    for s in 1..=STEPS {
        let r = max_off * s as f32 / STEPS as f32;
        for d in 0..DIRS {
            let a = std::f32::consts::TAU * d as f32 / DIRS as f32;
            let (qx, qy) = (contact.x + r * a.cos(), contact.y + r * a.sin());
            if grid.highest_solid_below(qx, qy, contact.z).is_some() {
                continue; // column not clear to the plate
            }
            let base = Vec3::new(qx, qy, joint_z);
            if segment_clear(grid, base, contact) {
                return Some((qx, qy));
            }
        }
    }
    None
}

/// True if the open segment `a..b` stays outside the model (sampled against the occupancy grid).
fn segment_clear(grid: &SolidGrid, a: Vec3, b: Vec3) -> bool {
    let steps = ((a - b).length() / grid.cell()).ceil().max(4.0) as usize;
    for i in 1..steps {
        if grid.solid_at(a.lerp(b, i as f32 / steps as f32)) {
            return false;
        }
    }
    true
}
