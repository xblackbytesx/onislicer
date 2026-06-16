// SPDX-License-Identifier: AGPL-3.0-or-later
//! OniSlicer CLI — slice an STL to a printer format, or inspect bundled profiles.

use anyhow::{anyhow, Context, Result};
use clap::{Args, Parser, Subcommand};
use oni_core::{default_settings, prepare_model, slice_to_path, CancelToken, JobConfig};
use oni_geo::{stl::load_stl_path, PositionedModel};
use oni_profiles::ProfileRegistry;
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
    /// Input mesh (STL, binary or ASCII).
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
    /// Output format override: goo | svg.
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
    let mut settings = if let Some(pp) = &a.print_profile {
        let (print, _, _) = reg.resolve_print(pp)?;
        print.settings
    } else if let Some(r) = &a.resin {
        reg.resin(r)
            .map(|res| res.base)
            .ok_or_else(|| anyhow!("unknown resin '{}'", r))?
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
        Some(s) => FormatId::from_extension(s)
            .ok_or_else(|| anyhow!("unknown format '{}' (try goo or svg)", s))?,
        None => a
            .output
            .extension()
            .and_then(|e| FormatId::from_extension(&e.to_string_lossy()))
            .unwrap_or(printer.default_format),
    };

    let mesh = load_stl_path(&a.input)
        .with_context(|| format!("loading STL `{}`", a.input.display()))?;
    println!(
        "Loaded {} ({} triangles)",
        a.input.display(),
        mesh.triangle_count()
    );

    let mut model = PositionedModel::new(mesh);
    prepare_model(&mut model, &printer);

    let cfg = JobConfig {
        printer,
        settings,
        format,
    };

    println!(
        "Slicing -> {} [{}] @ {} um layers ...",
        a.output.display(),
        format.display_name(),
        cfg.settings.layer_height_um
    );

    let cancel = CancelToken::new();
    let progress = |done: u32, total: u32| {
        let pct = if total == 0 { 100 } else { done * 100 / total };
        print!("\r  {done}/{total} layers ({pct}%)   ");
        let _ = std::io::stdout().flush();
    };

    let summary = slice_to_path(&[model], &cfg, &a.output, &cancel, &progress)
        .with_context(|| "slicing failed")?;
    println!(
        "\nDone: {} layers written to {}",
        summary.layer_count,
        a.output.display()
    );
    if format == FormatId::Goo {
        eprintln!(
            "note: .goo is a spec-faithful encoder but not yet hardware-validated — open it in UVtools before printing."
        );
    }
    Ok(())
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
            r.meta.id, r.meta.name, r.base.layer_height_um, r.base.exposure.normal_s, r.base.exposure.bottom_s
        );
    }
    println!("\nMatched print profiles:");
    for pr in reg.prints() {
        println!("  {:<34} {} + {}", pr.meta.id, pr.printer, pr.resin);
    }
    Ok(())
}
