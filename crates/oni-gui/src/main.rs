// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer desktop application.
//!
//! The document lives in `oni-scene`; this crate is the window around it. Modules by concern:
//! `app` (state and the frame), `panels` (everything that is not the 3D view), `view3d` (the 3D
//! view and its input), `layers` (the 2D layer view), `draw` (scene to draw list), `render` (wgpu), `camera`, `pick`,
//! `workers` (background threads), `theme`, `macos` (requests only macOS makes).

// Without this Windows opens a console next to the window. Debug builds keep it, for the log.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod camera;
mod diagram;
mod draw;
mod gizmo;
mod layers;
mod library;
#[cfg(target_os = "macos")]
mod macos;
mod panels;
mod pick;
mod presets;
mod render;
mod sculpts;
mod settings;
mod sim;
mod sliced;
mod theme;
mod thin;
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
    // Answered before a window opens, so a package can be checked on a machine without a screen.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == "--version" || a == "-V")
    {
        println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Files to open, from a file manager or the command line. Absolute, because a project's path
    // is remembered.
    let files: Vec<std::path::PathBuf> = std::env::args_os()
        .skip(1)
        .map(|a| std::path::absolute(&a).unwrap_or_else(|_| a.into()))
        .collect();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_NAME)
        .with_app_id(APP_ID)
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([960.0, 600.0]);
    let icon = include_bytes!("../assets/icon.png");
    if let Ok(icon) = eframe::icon_data::from_png_bytes(icon.as_slice()) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport,
        // Pinned to the app name: eframe would take the folder from the app id, which on macOS is
        // a different one. `app.ron` in the same folder is the retired first app's, which this one
        // does not read.
        persistence_path: eframe::storage_dir(APP_NAME).map(|d| d.join("studio.ron")),
        ..Default::default()
    };
    #[cfg(target_os = "macos")]
    macos::listen();
    let ran = eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc, files)))),
    );
    // Started from an icon there is no terminal to read the error in.
    #[cfg(any(windows, target_os = "macos"))]
    if let Err(e) = &ran {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(APP_NAME)
            .set_description(format!(
                "OniSlicer could not start: {e}\n\nUpdating the graphics driver may help."
            ))
            .show();
    }
    ran
}
