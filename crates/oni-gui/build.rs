//! Embeds the Windows executable resources (icon + version metadata) so `onislicer.exe` shows the
//! app icon in Explorer, the taskbar and Alt-Tab — the Windows counterpart to the `.desktop` entry we
//! install on Linux. Everywhere else this is a no-op.
//!
//! Note the target check reads `CARGO_CFG_TARGET_OS`, **not** `cfg!(windows)`: a build script runs on
//! the *host*, so `cfg!` would test the wrong machine when cross-compiling (which is exactly how this
//! repo builds Windows artifacts, from Linux via `cargo zigbuild`).

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    res.set("ProductName", "OniSlicer");
    res.set("FileDescription", "OniSlicer — MSLA resin slicer");
    res.set("CompanyName", "OniSlicer");
    res.set(
        "LegalCopyright",
        "Copyright (C) 2026 The OniSlicer contributors. AGPL-3.0-or-later.",
    );

    // Deliberately non-fatal: embedding needs a resource compiler (`windres`/`llvm-rc`/`rc.exe`) that
    // a cross-build container may not carry. A missing icon must never break an otherwise good build.
    if let Err(e) = res.compile() {
        println!("cargo:warning=Windows icon/metadata not embedded ({e}); the .exe will use the default icon.");
    }
}
