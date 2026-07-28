//! Regenerates the OniSlicer app icons from a single **resolution-independent** drawing, so every
//! platform gets crisp artwork instead of one PNG resampled badly:
//!
//! * `crates/oni-app/assets/icon.png`  — 256×256, embedded in the binary + installed for Linux/XDG
//! * `crates/oni-app/assets/icon.ico`  — multi-size, embedded into the Windows `.exe` by `build.rs`
//! * `crates/oni-app/assets/icon.icns` — multi-size, used by the macOS `.app` bundle
//!
//! Run via `make icons` (this crate is excluded from the workspace, so it never affects normal builds).
//! The artwork is a deliberate placeholder — a sliced/layered model on a build plate in the app's amber
//! accent. Replace the drawing here (or swap the emitted files) and everything downstream follows.

use image::{ImageEncoder, Rgba, RgbaImage};
use std::io::Write;
use std::path::Path;

const BG: [u8; 3] = [22, 25, 32]; // dark slate, matches the app chrome
const ACCENT: [u8; 3] = [238, 158, 64]; // app ACCENT amber
const PLATE: [u8; 3] = [110, 120, 140]; // muted build plate

/// Antialiased coverage of a rounded square covering the whole `size`×`size` canvas.
fn rounded_cov(x: f32, y: f32, size: f32, r: f32) -> f32 {
    let dx = if x < r {
        r - x
    } else if x > size - r {
        x - (size - r)
    } else {
        0.0
    };
    let dy = if y < r {
        r - y
    } else if y > size - r {
        y - (size - r)
    } else {
        0.0
    };
    (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0)
}

/// A square canvas that knows its own rounded-square mask, so every draw call is clipped to the icon
/// silhouette without threading `size`/`radius` through each call.
struct Canvas {
    img: RgbaImage,
    size: f32,
    radius: f32,
}

impl Canvas {
    fn new(size: u32) -> Self {
        Self {
            img: RgbaImage::from_pixel(size, size, Rgba([0, 0, 0, 0])),
            size: size as f32,
            radius: size as f32 * 0.203, // 52/256
        }
    }

    fn blend(&mut self, x: u32, y: u32, color: [u8; 3], a: f32) {
        let px = self.img.get_pixel_mut(x, y);
        for (dst, src) in px.0.iter_mut().zip(color.iter()) {
            *dst = (*src as f32 * a + *dst as f32 * (1.0 - a)).round() as u8;
        }
        px.0[3] = (a * 255.0).max(px.0[3] as f32).min(255.0) as u8;
    }

    /// Fill the whole rounded square.
    fn fill_background(&mut self, color: [u8; 3]) {
        for y in 0..self.img.height() {
            for x in 0..self.img.width() {
                let a = rounded_cov(x as f32 + 0.5, y as f32 + 0.5, self.size, self.radius);
                if a > 0.0 {
                    self.blend(x, y, color, a);
                }
            }
        }
    }

    /// Antialiased axis-aligned rectangle, clipped to the rounded-square background.
    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3]) {
        let last = self.img.width() - 1;
        for y in (y0.floor().max(0.0) as u32)..=(y1.ceil() as u32).min(last) {
            for x in (x0.floor().max(0.0) as u32)..=(x1.ceil() as u32).min(last) {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let cx = ((x1 - px).min(px - x0) + 0.5).clamp(0.0, 1.0);
                let cy = ((y1 - py).min(py - y0) + 0.5).clamp(0.0, 1.0);
                let a = cx * cy * rounded_cov(px, py, self.size, self.radius);
                if a > 0.0 {
                    self.blend(x, y, color, a);
                }
            }
        }
    }
}

/// Draw the icon at an arbitrary size. Detail is reduced on tiny canvases so 16px still reads.
fn render(size: u32) -> RgbaImage {
    let sf = size as f32;
    let mut c = Canvas::new(size);
    c.fill_background(BG);

    // Sliced pyramid: layer bars widening toward the base, gaps reading as layer lines.
    let layers = if size < 32 { 4 } else { 7 };
    let (top, bottom) = (sf * 0.20, sf * 0.70);
    let lh = (bottom - top) / layers as f32;
    let gap = (lh * 0.20).max(if size < 48 { 0.75 } else { 1.0 });
    let (half_top, half_bot) = (sf * 0.055, sf * 0.30);
    for i in 0..layers {
        let y0 = top + i as f32 * lh;
        let t = (i as f32 + 1.0) / layers as f32;
        let half = half_top + (half_bot - half_top) * t;
        c.rect(sf * 0.5 - half, y0, sf * 0.5 + half, y0 + lh - gap, ACCENT);
    }
    // Build plate.
    c.rect(sf * 0.175, sf * 0.755, sf * 0.825, sf * 0.815, PLATE);
    c.img
}

fn png_bytes(img: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(
            img,
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgba8,
        )
        .expect("encode png");
    out
}

/// macOS `.icns`: `icns` magic + total length, then `(OSType, length, PNG)` chunks. The chosen types
/// are the PNG-accepting ones (10.7+), covering 16…1024 including the @2x variants.
fn write_icns(path: &Path) {
    const ENTRIES: &[(&[u8; 4], u32)] = &[
        (b"icp4", 16),
        (b"icp5", 32),
        (b"icp6", 64),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
        (b"ic10", 1024), // 512@2x
        (b"ic11", 32),   // 16@2x
        (b"ic12", 64),   // 32@2x
        (b"ic13", 256),  // 128@2x
        (b"ic14", 512),  // 256@2x
    ];
    let mut body = Vec::new();
    for (ty, size) in ENTRIES {
        let png = png_bytes(&render(*size));
        body.extend_from_slice(*ty);
        body.extend_from_slice(&(png.len() as u32 + 8).to_be_bytes());
        body.extend_from_slice(&png);
    }
    let mut f = std::fs::File::create(path).expect("create icns");
    f.write_all(b"icns").unwrap();
    f.write_all(&(body.len() as u32 + 8).to_be_bytes()).unwrap();
    f.write_all(&body).unwrap();
}

/// Windows `.ico`. The `ico` crate picks BMP for the small entries and PNG for 256 — the combination
/// Explorer expects.
fn write_ico(path: &Path) {
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    for size in [16u32, 24, 32, 48, 64, 128, 256] {
        let img = render(size);
        let entry = ico::IconImage::from_rgba_data(size, size, img.into_raw());
        dir.add_entry(ico::IconDirEntry::encode(&entry).expect("encode ico entry"));
    }
    dir.write(std::fs::File::create(path).expect("create ico"))
        .expect("write ico");
}

/// `--preview <file.png>`: a contact sheet of the small sizes, nearest-neighbour magnified ×8, so you
/// can eyeball whether replacement artwork still reads at 16/24/32/48 px before shipping it.
fn write_preview(path: &Path) {
    const SIZES: [u32; 4] = [16, 24, 32, 48];
    const ZOOM: u32 = 8;
    let (w, h) = (SIZES.iter().sum::<u32>() * ZOOM, 48 * ZOOM);
    let mut sheet = RgbaImage::from_pixel(w, h, Rgba([40, 40, 40, 255]));
    let mut ox = 0;
    for s in SIZES {
        let src = render(s);
        for y in 0..s * ZOOM {
            for x in 0..s * ZOOM {
                let p = *src.get_pixel(x / ZOOM, y / ZOOM);
                if p.0[3] > 0 {
                    sheet.put_pixel(ox + x, y, p);
                }
            }
        }
        ox += s * ZOOM;
    }
    sheet.save(path).expect("write preview");
    println!("wrote preview {}", path.display());
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--preview") {
        let out = args.get(i + 1).map(String::as_str).unwrap_or("preview.png");
        write_preview(Path::new(out));
        return;
    }
    let root = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| "crates/oni-app/assets".to_string());
    let dir = Path::new(&root);
    std::fs::create_dir_all(dir).expect("assets dir");

    render(256).save(dir.join("icon.png")).expect("write png");
    write_ico(&dir.join("icon.ico"));
    write_icns(&dir.join("icon.icns"));
    println!(
        "wrote icon.png / icon.ico / icon.icns into {}",
        dir.display()
    );
}
