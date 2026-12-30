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
    /// Inspect a .goo from any slicer: settings, per-layer table, supports, islands, integrity.
    Inspect(InspectArgs),
}

#[derive(Args)]
struct InspectArgs {
    /// The .goo file to inspect.
    file: PathBuf,
    /// A second .goo to compare against (e.g. the same model sliced in Lychee).
    #[arg(long)]
    compare: Option<PathBuf>,
    /// Print every layer's row instead of grouping identical layers.
    #[arg(long)]
    layers: bool,
    /// Skip the print-resolution island scan (the slowest part).
    #[arg(long)]
    no_islands: bool,
    /// Also compare the two files pixel by pixel and write an HTML page with the findings, the
    /// score and pictures of every difference (needs --compare; FILE is ours, the other the reference).
    #[arg(long, requires = "compare", value_name = "HTML")]
    report: Option<PathBuf>,
}

#[derive(Args)]
struct SliceArgs {
    /// Input model: STL (binary or ASCII) or 3MF (`.3mf` / `.oni`; all objects imported).
    input: PathBuf,
    /// Output file. The format follows from its extension and the printer unless --format is given.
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
    /// Override layer height, micrometers.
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
        Cmd::Inspect(a) => run_inspect(a),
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

    // A printer without gray levels slices black and white (`PrinterProfile::effective_settings`,
    // applied in oni-core); say so rather than silently ignoring the request.
    if !printer.supports_anti_aliasing && settings.anti_alias != AntiAlias::None {
        eprintln!(
            "note: {} doesn't support anti-aliasing; slicing without it.",
            printer.meta.name
        );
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
        None => format_for(&a.output, printer.default_format),
    };

    let ext = a
        .input
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "lys" {
        return Err(anyhow!(
            "the command line can't read Lychee scenes; open it in the app and slice it there"
        ));
    }

    let models: Vec<PositionedModel> = if ext == "3mf" || ext == "oni" {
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
    for b in islands.bases.iter().filter(|b| b.is_weak()) {
        eprintln!("warning: may come loose from the plate: {}", base_line(b));
    }
    if format == FormatId::Goo {
        eprintln!(
            "note: .goo is a spec-faithful encoder but not yet hardware-validated — open it in UVtools before printing."
        );
    }
    Ok(())
}

fn run_inspect(a: InspectArgs) -> Result<()> {
    use oni_core::inspect::{inspect_goo, InspectOptions, InspectReport};
    let opts = InspectOptions {
        islands: !a.no_islands,
    };
    let load = |path: &PathBuf| -> Result<(String, InspectReport)> {
        let bytes = std::fs::read(path).with_context(|| format!("reading `{}`", path.display()))?;
        let report =
            inspect_goo(&bytes, &opts).with_context(|| format!("parsing `{}`", path.display()))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok((name, report))
    };
    // A comparison inspects both files at once, one per thread; they are independent.
    let (first, second) = std::thread::scope(|s| {
        let other = a.compare.as_ref().map(|p| s.spawn(move || load(p)));
        let first = load(&a.file);
        (
            first,
            other.map(|h| h.join().expect("inspect thread panicked")),
        )
    });
    let first = first?;
    print_report(&first.0, &first.1, a.layers);
    let mut undecodable = first.1.has_undecodable_layers();
    if let Some(second) = second {
        let second = second?;
        println!();
        print_report(&second.0, &second.1, a.layers);
        println!();
        print_comparison(&first, &second);
        undecodable |= second.1.has_undecodable_layers();
        if let (Some(out), Some(other)) = (&a.report, &a.compare) {
            write_report(out, (&a.file, &first), (other, &second))?;
        }
    }
    if undecodable {
        return Err(anyhow!("layers that don't decode: do not print this file"));
    }
    Ok(())
}

/// Pixel-compare ours with the reference and write the HTML page.
fn write_report(
    out: &PathBuf,
    (ours_path, ours): (&PathBuf, &(String, oni_core::inspect::InspectReport)),
    (theirs_path, theirs): (&PathBuf, &(String, oni_core::inspect::InspectReport)),
) -> Result<()> {
    use oni_core::compare::{add_island_snapshots, compare_goo, score};
    use oni_core::report::{html, ReportInput};
    let a =
        std::fs::read(ours_path).with_context(|| format!("reading `{}`", ours_path.display()))?;
    let b = std::fs::read(theirs_path)
        .with_context(|| format!("reading `{}`", theirs_path.display()))?;
    let mut cmp = compare_goo(&a, &b).context("comparing the files pixel by pixel")?;
    add_island_snapshots(&mut cmp, &a, &b, [&ours.1, &theirs.1], 3)?;
    let sc = score(&ours.1, &theirs.1, &cmp);
    let page = html(&ReportInput {
        ours_name: &ours.0,
        theirs_name: &theirs.0,
        ours: &ours.1,
        theirs: &theirs.1,
        cmp: &cmp,
        score: &sc,
    });
    std::fs::write(out, page).with_context(|| format!("writing `{}`", out.display()))?;
    println!();
    let al = &cmp.alignment;
    println!(
        "Pixels       {} of {} layers match within {} px; reference lines up {} ({:.2} % overlap{})",
        cmp.matching_layers(),
        cmp.layers.len(),
        oni_core::compare::FAR_PX,
        al.flip.label(),
        al.iou * 100.0,
        if !al.decisive() {
            ", too symmetric to judge handedness"
        } else if al.flip.mirrors() {
            ": the files are MIRROR IMAGES of each other"
        } else {
            ""
        }
    );
    match &sc.not_comparable {
        Some(why) => println!("Score        not comparable: {why}"),
        None => println!("Score        {:.1} / 10", sc.value),
    }
    println!("Report       {}", out.display());
    Ok(())
}

fn waits_str(w: [f32; 3]) -> String {
    format!("{}/{}/{} s", trim(w[0]), trim(w[1]), trim(w[2]))
}

/// A number without trailing zeros (2.10 -> 2.1, 3.00 -> 3).
fn trim(v: f32) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn hms(secs: u32) -> String {
    format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
}

fn mirror_str(h: &oni_core::inspect::GooHeader) -> &'static str {
    match (h.mirror_x, h.mirror_y) {
        (false, false) => "none",
        (true, false) => "X",
        (false, true) => "Y",
        (true, true) => "X+Y",
    }
}

fn print_report(name: &str, r: &oni_core::inspect::InspectReport, all_layers: bool) {
    let h = &r.header;
    println!("{name}  (written by {} {})", h.software, h.software_version);
    println!(
        "  Printer      {}  {} x {} px, {:.1} x {:.1} um pixels, mirror {}",
        h.printer_name,
        h.resolution.x,
        h.resolution.y,
        r.pixel_mm.0 * 1000.0,
        r.pixel_mm.1 * 1000.0,
        mirror_str(h)
    );
    println!(
        "  Layers       {} x {} um = {:.2} mm",
        h.layer_count,
        trim(h.layer_height_mm * 1000.0),
        h.layer_count as f32 * h.layer_height_mm
    );
    println!(
        "  Exposure     bottom {} s x {} layers, {} transition layers, normal {} s",
        trim(h.bottom_exposure_s),
        h.bottom_layers,
        h.transition_layers,
        trim(h.exposure_s)
    );
    if h.delay_mode_waits {
        println!(
            "  Waits        bottom {}, normal {}  (before lift / after lift / before cure)",
            waits_str(h.bottom_waits_s),
            waits_str(h.waits_s)
        );
    } else {
        println!(
            "  Waits        single light-off delay {} s",
            trim(h.turn_off_s)
        );
    }
    println!(
        "  Motion       lift {} mm @ {}, retract {} mm @ {}",
        trim(h.lift[0]),
        trim(h.lift[1]),
        trim(h.retract[0]),
        trim(h.retract[1])
    );
    let aa = match h.anti_aliasing {
        0 => "off".to_string(),
        n => format!("x{n}"),
    };
    println!("  Anti-alias   {aa}");
    println!("  Print time   {} (header)", hms(h.printing_time_s));
    println!(
        "  Resin        {:.2} ml cured by the layers (header says {:.2} ml)",
        r.cured_volume_mm3 / 1000.0,
        h.volume_mm3 / 1000.0
    );

    // Per-layer table: consecutive layers with identical parameters collapse into one row.
    println!("  Layer table  exposure, then waits before lift / after lift / before cure");
    let mut groups: Vec<(u32, u32, f32, [f32; 3])> = Vec::new();
    for l in &r.layers {
        match groups.last_mut() {
            Some(g) if !all_layers && g.2 == l.exposure_s && g.3 == l.waits_s => g.1 = l.index,
            _ => groups.push((l.index, l.index, l.exposure_s, l.waits_s)),
        }
    }
    let shown = if all_layers { groups.len() } else { 16 };
    for (a, b, e, w) in groups.iter().take(shown) {
        let range = if a == b {
            a.to_string()
        } else {
            format!("{a}-{b}")
        };
        println!("    {range:>11}  {:>7} s  {}", trim(*e), waits_str(*w));
    }
    if groups.len() > shown {
        println!(
            "    ... {} more groups (--layers shows all)",
            groups.len() - shown
        );
    }

    // Structure every 10% of the height: how much cures and how it is split up. Low in the print
    // the separate cross-sections are support pillars, so their count and thickness compare supports.
    println!("  Structure    height       area mm2  sections  pillar dia (median of those < 3 mm)");
    let n = r.layers.len();
    for k in 0..10 {
        let Some(l) = r.layers.get(n * k / 10) else {
            continue;
        };
        let pillar = l
            .median_pillar_mm
            .map(|d| format!("{d:.2} mm"))
            .unwrap_or_else(|| "-".into());
        println!(
            "    {:>3}%  z {:>6.2} mm  {:>8.1}  {:>8}  {pillar}",
            k * 10,
            l.z_mm,
            l.cured_area_mm2,
            l.cross_sections
        );
    }
    match &r.islands {
        Some(s) if s.is_empty() => println!("  Islands      none"),
        Some(s) => {
            println!(
                "  Islands      {} (+{} specks): material with nothing beneath it",
                s.islands.len(),
                s.specks
            );
            for i in s.islands.iter().take(5) {
                println!(
                    "    layer {} (z {:.2} mm) at ({:.1}, {:.1}) mm, {:.3} mm2",
                    i.layer,
                    i.z_um as f32 / 1000.0,
                    i.pos_mm.x,
                    i.pos_mm.y,
                    i.area_mm2
                );
            }
        }
        None => println!("  Islands      not scanned"),
    }
    let bases = r.islands.iter().flat_map(|s| &s.bases);
    for b in bases.filter(|b| b.is_weak()).take(5) {
        println!("  Weak hold    {}", base_line(b));
    }
    if r.problems.is_empty() {
        println!(
            "  Integrity    all {} layers decode, checksums match, every layer fills the panel",
            r.layers.len()
        );
    } else {
        println!("  Problems");
        for p in &r.problems {
            println!("    ! {p}");
        }
    }
}

fn print_comparison(
    (an, a): &(String, oni_core::inspect::InspectReport),
    (bn, b): &(String, oni_core::inspect::InspectReport),
) {
    println!("Comparison   {an}  vs  {bn}");
    let (ha, hb) = (&a.header, &b.header);
    let row = |label: &str, x: String, y: String| {
        let mark = if x == y { " " } else { "!" };
        println!("  {mark} {label:<18} {x:<26} {y}");
    };
    let res = |h: &oni_core::inspect::GooHeader| format!("{}x{}", h.resolution.x, h.resolution.y);
    let lift =
        |h: &oni_core::inspect::GooHeader| format!("{} mm @ {}", trim(h.lift[0]), trim(h.lift[1]));
    row("resolution", res(ha), res(hb));
    row("mirror", mirror_str(ha).into(), mirror_str(hb).into());
    row(
        "layer height um",
        trim(ha.layer_height_mm * 1000.0),
        trim(hb.layer_height_mm * 1000.0),
    );
    row(
        "layers",
        ha.layer_count.to_string(),
        hb.layer_count.to_string(),
    );
    row(
        "bottom layers",
        ha.bottom_layers.to_string(),
        hb.bottom_layers.to_string(),
    );
    row(
        "transition layers",
        ha.transition_layers.to_string(),
        hb.transition_layers.to_string(),
    );
    row(
        "bottom exposure s",
        trim(ha.bottom_exposure_s),
        trim(hb.bottom_exposure_s),
    );
    row(
        "normal exposure s",
        trim(ha.exposure_s),
        trim(hb.exposure_s),
    );
    row(
        "bottom waits",
        waits_str(ha.bottom_waits_s),
        waits_str(hb.bottom_waits_s),
    );
    row("normal waits", waits_str(ha.waits_s), waits_str(hb.waits_s));
    row("lift", lift(ha), lift(hb));
    row(
        "anti-alias",
        ha.anti_aliasing.to_string(),
        hb.anti_aliasing.to_string(),
    );
    row(
        "print time",
        hms(ha.printing_time_s),
        hms(hb.printing_time_s),
    );
    row(
        "resin ml (layers)",
        format!("{:.2}", a.cured_volume_mm3 / 1000.0),
        format!("{:.2}", b.cured_volume_mm3 / 1000.0),
    );
    // The mirror flags describe each slicer's own convention, not the pixels underneath: Lychee
    // writes Y and we write X while lighting exact mirror images (2026-12-04). Only comparing the
    // pixels settles handedness, which is what --report does.
    if (ha.mirror_x, ha.mirror_y) != (hb.mirror_x, hb.mirror_y) {
        println!(
            "    note: the mirror flags differ, which proves nothing either way; --report compares the pixels"
        );
    }

    // What the machine does per layer, for every layer both files have.
    let common = a.layers.len().min(b.layers.len());
    let diffs: Vec<usize> = (0..common)
        .filter(|&i| {
            let (x, y) = (&a.layers[i], &b.layers[i]);
            (x.exposure_s - y.exposure_s).abs() > 1e-3
                || x.waits_s
                    .iter()
                    .zip(&y.waits_s)
                    .any(|(p, q)| (p - q).abs() > 1e-3)
        })
        .collect();
    if diffs.is_empty() {
        println!("  Layer table: identical exposure and waits on all {common} common layers");
    } else {
        println!(
            "  Layer table: {} of {common} common layers differ; the first:",
            diffs.len()
        );
        for &i in diffs.iter().take(8) {
            let (x, y) = (&a.layers[i], &b.layers[i]);
            println!(
                "    layer {i:>5}: {} s {}   vs   {} s {}",
                trim(x.exposure_s),
                waits_str(x.waits_s),
                trim(y.exposure_s),
                waits_str(y.waits_s)
            );
        }
    }
    let islands = |r: &oni_core::inspect::InspectReport| {
        r.islands
            .as_ref()
            .map(|s| format!("{} (+{} specks)", s.islands.len(), s.specks))
            .unwrap_or_else(|| "not scanned".into())
    };
    println!("  Islands:     {}   vs   {}", islands(a), islands(b));
    if ha.layer_count != hb.layer_count {
        println!(
            "  Note: {} vs {} layers, so the model sits or is oriented differently; compare the \
             structure tables by height rather than layer by layer.",
            ha.layer_count, hb.layer_count
        );
    }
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
/// The format of a file with this name. The printer's own when its extension fits: two formats are
/// called `.ctb`, and a printer reads only one of them.
fn format_for(output: &std::path::Path, own: FormatId) -> FormatId {
    let ext = output.extension().map(|e| e.to_string_lossy());
    match ext.and_then(|e| FormatId::from_extension(&e)) {
        Some(f) if f.extension() != own.extension() => f,
        _ => own,
    }
}

/// What stands on too little, in words.
fn base_line(b: &oni_core::Base) -> String {
    format!(
        "{:.1} mm² on the plate at ({:.1}, {:.1}) mm, holding {:.0} mm² at layer {}",
        b.area_mm2, b.middle_mm.x, b.middle_mm.y, b.layer_area_mm2, b.layer
    )
}

#[cfg(test)]
mod tests {
    /// Both kinds of CTB have the same extension, so the printer decides which one is written.
    #[test]
    fn a_ctb_is_the_kind_the_printer_reads() {
        let format = |name: &str, own| super::format_for(std::path::Path::new(name), own);
        use super::FormatId::{Ctb, CtbEncrypted, Goo};
        assert_eq!(format("a.ctb", CtbEncrypted), CtbEncrypted);
        assert_eq!(format("a.CTB", Ctb), Ctb);
        assert_eq!(format("a.ctb", Goo), Ctb);
        assert_eq!(format("a.goo", CtbEncrypted), Goo);
        assert_eq!(format("a", CtbEncrypted), CtbEncrypted);
    }
}
