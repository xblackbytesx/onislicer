// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer CLI — slice an STL or 3MF to a printer format, or inspect bundled profiles.

use anyhow::{anyhow, Context, Result};
use clap::{Args, Parser, Subcommand};
use oni_core::{default_settings, prepare_model, slice_to_path, CancelToken, JobConfig};
use oni_geo::{stl::load_stl_path, Aabb, PositionedModel, Vec3};
use oni_profiles::{PrinterProfile, ProfileRegistry};
use oni_types::{AntiAlias, FormatId};
use std::io::Write;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "oni", version, about = "OniSlicer — a fast MSLA resin slicer")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Slice a model to a printer file.
    Slice(SliceArgs),
    /// Inspect bundled / available profiles.
    Profiles(ProfilesArgs),
}

#[derive(Args)]
struct SliceArgs {
    /// Input model: STL (binary or ASCII) or 3MF (`.3mf` / `.onislicer`; all objects imported).
    input: PathBuf,
    /// Output file. The format is inferred from its extension unless --format is given.
    #[arg(short, long)]
    output: PathBuf,
    /// Printer profile id, e.g. `elegoo/saturn-3-ultra`.
    #[arg(long)]
    printer: String,
    /// Matched print profile id (provides resin-tuned settings).
    #[arg(long)]
    print_profile: Option<String>,
    /// Resin profile id (uses its baseline settings).
    #[arg(long)]
    resin: Option<String>,
    /// Override layer height, micrometres.
    #[arg(long)]
    layer_height: Option<u32>,
    /// Output format override: goo | ctb | ctb-encrypted | nanodlp | svg.
    #[arg(long)]
    format: Option<String>,
    /// Override normal exposure (seconds).
    #[arg(long)]
    normal_exposure: Option<f32>,
    /// Override bottom exposure (seconds).
    #[arg(long)]
    bottom_exposure: Option<f32>,
    /// Anti-alias supersampling factor (1 = off).
    #[arg(long)]
    aa: Option<u8>,
}

#[derive(Args)]
struct ProfilesArgs {
    #[command(subcommand)]
    what: ProfilesCmd,
}

#[derive(Subcommand)]
enum ProfilesCmd {
    /// List bundled printers, resins and matched print profiles.
    List,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Slice(a) => run_slice(a),
        Cmd::Profiles(p) => match p.what {
            ProfilesCmd::List => list_profiles(),
        },
    }
}

fn run_slice(a: SliceArgs) -> Result<()> {
    let reg = ProfileRegistry::with_bundled();

    let printer = reg
        .printer(&a.printer)
        .cloned()
        .ok_or_else(|| anyhow!("unknown printer '{}'. Try `oni profiles list`.", a.printer))?;

    // Settings precedence: matched print profile > resin baseline > built-in default.
    // The resin's density/price come along for the usage figures written into the file; with no
    // resin selected they stay 0, which is those header fields' own "unknown".
    let mut usage = (0.0f32, 0.0f32);
    let mut settings = if let Some(pp) = &a.print_profile {
        let (print, _, res) = reg.resolve_print(pp)?;
        usage = (res.density_g_ml, res.price_per_liter);
        print.settings
    } else if let Some(r) = &a.resin {
        let res = reg.resin(r).ok_or_else(|| anyhow!("unknown resin '{r}'"))?;
        usage = (res.density_g_ml, res.price_per_liter);
        res.base
    } else {
        default_settings()
    };

    if let Some(lh) = a.layer_height {
        settings.layer_height_um = lh;
    }
    if let Some(e) = a.normal_exposure {
        settings.exposure.normal_s = e;
    }
    if let Some(e) = a.bottom_exposure {
        settings.exposure.bottom_s = e;
    }
    if let Some(f) = a.aa {
        settings.anti_alias = if f <= 1 {
            AntiAlias::None
        } else {
            AntiAlias::Grayscale { samples: f }
        };
    }

    let format = match &a.format {
        // `.ctb` is ambiguous, so accept explicit `ctb-encrypted` / `encrypted` tokens for the
        // encrypted container; everything else resolves by extension.
        Some(s) => match s.to_ascii_lowercase().as_str() {
            "ctb-encrypted" | "ctb_encrypted" | "encrypted" | "cbt" => FormatId::CtbEncrypted,
            other => FormatId::from_extension(other).ok_or_else(|| {
                anyhow!("unknown format '{s}' (try goo, ctb, ctb-encrypted, nanodlp or svg)")
            })?,
        },
        None => a
            .output
            .extension()
            .and_then(|e| FormatId::from_extension(&e.to_string_lossy()))
            .unwrap_or(printer.default_format),
    };

    let ext = a
        .input
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    let models: Vec<PositionedModel> = if ext == "3mf" || ext == "onislicer" {
        let imported = oni_project::import_3mf_path(&a.input)
            .with_context(|| format!("importing 3MF `{}`", a.input.display()))?;
        if imported.is_empty() {
            return Err(anyhow!("no objects found in `{}`", a.input.display()));
        }
        let tris: usize = imported.iter().map(|im| im.mesh.triangle_count()).sum();
        println!(
            "Loaded {} ({} object(s), {tris} triangles)",
            a.input.display(),
            imported.len(),
        );
        let mut models: Vec<PositionedModel> = imported
            .into_iter()
            .map(|im| PositionedModel::new(im.mesh))
            .collect();
        // 3MF meshes carry their source layout (transform baked in); center + drop the group as a
        // whole so the relative placement is preserved.
        prepare_group(&mut models, &printer);
        models
    } else {
        let mesh = load_stl_path(&a.input)
            .with_context(|| format!("loading STL `{}`", a.input.display()))?;
        println!(
            "Loaded {} ({} triangles)",
            a.input.display(),
            mesh.triangle_count()
        );
        let mut model = PositionedModel::new(mesh);
        prepare_model(&mut model, &printer);
        vec![model]
    };

    let cfg = JobConfig {
        printer,
        settings,
        format,
        density_g_ml: usage.0,
        price_per_liter: usage.1,
    };

    println!(
        "Slicing -> {} [{}] @ {} um layers ...",
        a.output.display(),
        format.display_name(),
        cfg.settings.layer_height_um
    );

    let cancel = CancelToken::new();
    let progress = |done: u32, total: u32| {
        let pct = (u64::from(done) * 100)
            .checked_div(u64::from(total))
            .unwrap_or(100);
        print!("\r  {done}/{total} layers ({pct}%)   ");
        let _ = std::io::stdout().flush();
    };

    let outcome = slice_to_path(&models, &cfg, &a.output, &cancel, &progress)
        .with_context(|| "slicing failed")?;
    println!(
        "\nDone: {} layers written to {}",
        outcome.summary.layer_count,
        a.output.display()
    );
    // Print-resolution islands: material with nothing beneath it, found on the layers just written.
    // Worth a loud line — each one prints detached and drops into the vat.
    let islands = &outcome.islands;
    if !islands.is_empty() {
        eprintln!(
            "warning: {} island(s) — material that will print detached. First few:",
            islands.total()
        );
        for i in islands.islands.iter().take(5) {
            eprintln!(
                "  layer {} (z {:.2} mm) at ({:.1}, {:.1}) mm — {:.3} mm²",
                i.layer,
                i.z_um as f32 / 1000.0,
                i.pos_mm.x,
                i.pos_mm.y,
                i.area_mm2
            );
        }
        if islands.specks > 0 {
            eprintln!(
                "  + {} speck(s) under the reporting threshold",
                islands.specks
            );
        }
    }
    if format == FormatId::Goo {
        eprintln!(
            "note: .goo is a spec-faithful encoder but not yet hardware-validated — open it in UVtools before printing."
        );
    }
    Ok(())
}

/// Center already-placed (world-coordinate) models on the plate and drop them onto z = 0 together,
/// preserving their relative layout. Used for multi-object 3MF imports.
fn prepare_group(models: &mut [PositionedModel], printer: &PrinterProfile) {
    let mut combined: Option<Aabb> = None;
    for m in models.iter() {
        if let Some(bb) = m.world_aabb() {
            match &mut combined {
                Some(c) => {
                    c.expand(bb.min);
                    c.expand(bb.max);
                }
                None => combined = Some(bb),
            }
        }
    }
    let Some(bb) = combined else {
        return;
    };
    let (bx, by, _bz) = printer.build_size();
    let c = bb.center();
    let shift = Vec3::new(bx * 0.5 - c.x, by * 0.5 - c.y, -bb.min.z);
    for m in models.iter_mut() {
        m.translate(shift);
    }
}

fn list_profiles() -> Result<()> {
    let reg = ProfileRegistry::with_bundled();
    println!("Printers:");
    for p in reg.printers() {
        let (x, y, z) = p.build_size();
        println!(
            "  {:<28} {:<24} {}x{} px, {:.0}x{:.0}x{:.0} mm -> .{}",
            p.meta.id,
            p.meta.name,
            p.resolution.x,
            p.resolution.y,
            x,
            y,
            z,
            p.default_format.extension()
        );
    }
    println!("\nResins:");
    for r in reg.resins() {
        println!(
            "  {:<28} {:<24} {} um, {:.1}s / {:.1}s",
            r.meta.id,
            r.meta.name,
            r.base.layer_height_um,
            r.base.exposure.normal_s,
            r.base.exposure.bottom_s
        );
    }
    println!("\nMatched print profiles:");
    for pr in reg.prints() {
        println!("  {:<34} {} + {}", pr.meta.id, pr.printer, pr.resin);
    }
    Ok(())
}
