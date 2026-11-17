// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer desktop application.
//!
//! The document lives in `oni-scene`; this crate is the window around it. Modules by concern:
//! `app` (state and the frame), `panels` (everything that is not the 3D view), `view3d` (the 3D
//! view and its input), `layers` (the 2D layer view), `draw` (scene to draw list), `render` (wgpu), `camera`, `pick`,
//! `workers` (background threads), `theme`.

mod app;
mod camera;
mod diagram;
mod draw;
mod gizmo;
mod layers;
mod library;
mod panels;
mod pick;
mod presets;
mod render;
mod settings;
mod sim;
mod theme;
mod tools;
mod view3d;
mod viewcube;
mod workers;

/// Display name and persistence identity. Changing it orphans saved settings.
const APP_NAME: &str = "OniSlicer";
/// Wayland `app_id` / X11 `WM_CLASS`; must match `packaging/onislicer.desktop`.
const APP_ID: &str = "onislicer";

fn main() -> eframe::Result<()> {
    env_logger::init();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_NAME)
        .with_app_id(APP_ID)
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([960.0, 600.0]);
    let icon = include_bytes!("../../oni-app/assets/icon.png");
    if let Ok(icon) = eframe::icon_data::from_png_bytes(icon.as_slice()) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport,
        // Its own state file: the old app keeps its settings under `app.ron` in the same folder,
        // in a format this one does not read.
        persistence_path: eframe::storage_dir(APP_NAME).map(|d| d.join("studio.ron")),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
