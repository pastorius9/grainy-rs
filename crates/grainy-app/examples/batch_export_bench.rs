//! Headless batch export benchmark and pixel-verification tool.
//!
//! Usage:
//!   batch_export_bench <source_dir> <out_dir> [options]
//!
//! Options:
//!   --mode gui|gui-cpu|mcp|serial-cpu|serial-gpu   (default: gui)
//!   --format <name>                                (default: JPEG)
//!   --quality <u32>                                (default: 90)
//!   --lossless                                      (JPEG XL, 16-bit)
//!   --longest <u32>                                (default: 0)
//!   --color-space <name>                           (default: sRGB)
//!   --no-metadata                                  (default: keep metadata)
//!   --no-dither                                    (default: dither on)
//!   --runs <n>                                     (default: 1)
//!   --workers <n>                                  (override worker count)
//!   --only <substring>                             (filter filenames)
//!   --verify-against <ref_dir>                     (verify exact pixels vs reference)
//!   --per-photo                                    (print per-photo timings in serial modes)

use std::collections::HashSet;
use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use grainy_app::export::{self, AppExporter, ExportOptions, FORMATS};
use grainy_catalog::export_receipts::SqliteReceiptStore;
use grainy_core::Settings;
use grainy_engine::files::Cms;
use grainy_platform::export_safety::ReceiptStore;
use grainy_service::export::{export_records, Exporter};
use serde_json::{json, Map, Value};

struct Config {
    source_dir: PathBuf,
    out_dir: PathBuf,
    mode: String,
    format: String,
    quality: u32,
    lossless: bool,
    longest: u32,
    color_space: String,
    keep_metadata: bool,
    dither: bool,
    runs: usize,
    workers: Option<usize>,
    only: Option<String>,
    verify_against: Option<PathBuf>,
    receipts_dir: Option<PathBuf>,
    per_photo: bool,
}

fn parse_args() -> Result<Config, Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() < 2 {
        return Err("usage: batch_export_bench <source_dir> <out_dir> [options]".into());
    }
    let mut cfg = Config {
        source_dir: PathBuf::from(&args[0]),
        out_dir: PathBuf::from(&args[1]),
        mode: "gui".into(),
        format: "JPEG".into(),
        quality: 90,
        lossless: false,
        longest: 0,
        color_space: "sRGB".into(),
        keep_metadata: true,
        dither: true,
        runs: 1,
        workers: None,
        only: None,
        verify_against: None,
        receipts_dir: None,
        per_photo: false,
    };
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                i += 1;
                cfg.mode = args.get(i).ok_or("--mode needs a value")?.clone();
            }
            "--format" => {
                i += 1;
                cfg.format = args.get(i).ok_or("--format needs a value")?.clone();
            }
            "--quality" => {
                i += 1;
                cfg.quality = args.get(i).ok_or("--quality needs a value")?.parse()?;
            }
            "--longest" => {
                i += 1;
                cfg.longest = args.get(i).ok_or("--longest needs a value")?.parse()?;
            }
            "--color-space" => {
                i += 1;
                cfg.color_space = args.get(i).ok_or("--color-space needs a value")?.clone();
            }
            "--no-metadata" => cfg.keep_metadata = false,
            "--lossless" => cfg.lossless = true,
            "--no-dither" => cfg.dither = false,
            "--runs" => {
                i += 1;
                cfg.runs = args.get(i).ok_or("--runs needs a value")?.parse()?;
            }
            "--workers" => {
                i += 1;
                cfg.workers = Some(args.get(i).ok_or("--workers needs a value")?.parse()?);
            }
            "--only" => {
                i += 1;
                cfg.only = Some(args.get(i).ok_or("--only needs a value")?.clone());
            }
            "--verify-against" => {
                i += 1;
                cfg.verify_against = Some(PathBuf::from(args.get(i).ok_or("--verify-against needs a value")?));
            }
            "--receipts-dir" => {
                i += 1;
                cfg.receipts_dir = Some(PathBuf::from(args.get(i).ok_or("--receipts-dir needs a value")?));
            }
            "--per-photo" => cfg.per_photo = true,
            other => return Err(format!("unknown argument: {other}").into()),
        }
        i += 1;
    }
    Ok(cfg)
}

fn imported_raw_record(id: u64, path: &Path) -> Result<(Value, Settings), Box<dyn Error>> {
    let mut info = match grainy_raw::metadata::read_metadata(path) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let format = path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
    info.insert("format".into(), Value::String(format));
    info.insert("linear_raw".into(), Value::Bool(grainy_raw::raw_defaults::linear_raw(path)));
    let (settings, _notes) = grainy_raw::raw_defaults::resolve(&Value::Object(info.clone()), &[], Some(path), None)?;
    // Populate oriented width/height just like an imported catalog row does.
    if let Ok(thumb) = grainy_raw::extract_thumbnail(path) {
        info.insert("width".into(), Value::from(thumb.full_size.0));
        info.insert("height".into(), Value::from(thumb.full_size.1));
    } else if let Ok(raw) = grainy_raw::RawFile::open(path) {
        let sz = raw.metadata().sizes;
        let flip = raw.metadata().flip;
        let (w, h) = if (flip & 4) != 0 { (sz[2], sz[3]) } else { (sz[3], sz[2]) };
        info.insert("width".into(), Value::from(w));
        info.insert("height".into(), Value::from(h));
    }
    let record = export::session_record(id, path, &settings, &Value::Object(info));
    Ok((record, settings))
}

fn clean_dir(dir: &Path) -> Result<(), Box<dyn Error>> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    fs::create_dir_all(dir)?;
    Ok(())
}

fn verify_outputs(actual_dir: &Path, ref_dir: &Path, only: Option<&str>) -> Result<(), Box<dyn Error>> {
    let mut ref_files: Vec<PathBuf> = fs::read_dir(ref_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .filter(|p| only.is_none_or(|sub| p.file_name().unwrap_or_default().to_string_lossy().contains(sub)))
        .collect();
    ref_files.sort();
    let mut actual_files: Vec<PathBuf> =
        fs::read_dir(actual_dir)?.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_file()).collect();
    actual_files.sort();
    if ref_files.len() != actual_files.len() {
        return Err(format!("file count mismatch: ref={} actual={}", ref_files.len(), actual_files.len()).into());
    }
    let cms = Cms::for_loading();
    let load_opts = grainy_codecs::LoadOptions::default();
    let mut exact_bytes = 0usize;
    let mut exact_pixels = 0usize;
    for (r, a) in ref_files.iter().zip(&actual_files) {
        let rname = r.file_name().unwrap().to_string_lossy();
        let aname = a.file_name().unwrap().to_string_lossy();
        if rname != aname {
            return Err(format!("filename mismatch: ref={rname} actual={aname}").into());
        }
        let rb = fs::read(r)?;
        let ab = fs::read(a)?;
        if rb == ab {
            exact_bytes += 1;
            exact_pixels += 1;
            continue;
        }
        let ext = r.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let (max_diff, diff_count, total) = if ext == "jpg" || ext == "jpeg" {
            let rd = image::load_from_memory_with_format(&rb, image::ImageFormat::Jpeg)?.into_rgb8();
            let ad = image::load_from_memory_with_format(&ab, image::ImageFormat::Jpeg)?.into_rgb8();
            if rd.dimensions() != ad.dimensions() {
                return Err(format!("{rname}: decoded JPEG shape mismatch").into());
            }
            let mut max_d = 0u8;
            let mut count = 0usize;
            for (&x, &y) in rd.as_raw().iter().zip(ad.as_raw()) {
                let d = x.abs_diff(y);
                if d > 0 {
                    count += 1;
                    max_d = max_d.max(d);
                }
            }
            (f64::from(max_d), count, rd.as_raw().len())
        } else {
            let rl = grainy_codecs::load_image(r, &load_opts, &cms)?;
            let al = grainy_codecs::load_image(a, &load_opts, &cms)?;
            if rl.pixels.dim() != al.pixels.dim() {
                return Err(format!("{rname}: decoded shape mismatch").into());
            }
            let mut max_d = 0.0f64;
            let mut count = 0usize;
            for (&x, &y) in rl.pixels.iter().zip(al.pixels.iter()) {
                let d = (f64::from(x) - f64::from(y)).abs();
                if d > 0.0 {
                    count += 1;
                    max_d = max_d.max(d);
                }
            }
            (max_d, count, rl.pixels.len())
        };
        if diff_count == 0 {
            exact_pixels += 1;
            println!("VERIFY {rname}: bytes differ ({} vs {}), decoded pixels IDENTICAL", rb.len(), ab.len());
        } else {
            println!(
                "VERIFY DIFF {rname}: {diff_count}/{total} samples differ, max_diff={max_diff} (bytes {} vs {})",
                rb.len(),
                ab.len()
            );
            return Err(format!("pixel difference detected in {rname}: max_diff={max_diff}").into());
        }
    }
    println!(
        "VERIFY OK: {}/{}, exact_bytes={exact_bytes}, exact_pixels={exact_pixels}",
        ref_files.len(),
        actual_files.len()
    );
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let cfg = parse_args()?;
    let mut paths: Vec<PathBuf> = fs::read_dir(&cfg.source_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .filter(|p| {
            cfg.only.as_deref().is_none_or(|sub| p.file_name().unwrap_or_default().to_string_lossy().contains(sub))
        })
        .collect();
    paths.sort();
    if paths.is_empty() {
        return Err("no input files found".into());
    }

    let mut records = Vec::with_capacity(paths.len());
    for (idx, path) in paths.iter().enumerate() {
        let (rec, settings) = imported_raw_record(idx as u64 + 1, path)?;
        let w = rec["info"]["width"].as_u64().unwrap_or(0);
        let h = rec["info"]["height"].as_u64().unwrap_or(0);
        let iso = rec["info"]["iso"].as_f64().unwrap_or(0.0);
        let nl = settings.f64("noise_luma");
        let nc = settings.f64("noise_color");
        let sh = settings.f64("sharpen");
        let tv = settings.i64("tone_version");
        let dv = settings.i64("detail_version");
        println!(
            "INPUT {:02}: {:65} {}x{} ISO={:.0} tv={} dv={} sharpen={:.0} luma_nr={:.0} color_nr={:.0}",
            idx + 1,
            path.file_name().unwrap().to_string_lossy(),
            w,
            h,
            iso,
            tv,
            dv,
            sh,
            nl,
            nc,
        );
        records.push(rec);
    }

    let format_idx =
        FORMATS.iter().position(|f| *f == cfg.format).ok_or_else(|| format!("unknown format {}", cfg.format))?;
    let color_idx = export::COLOR_SPACES
        .iter()
        .position(|c| *c == cfg.color_space)
        .ok_or_else(|| format!("unknown color space {}", cfg.color_space))?;
    let default_workers = grainy_library::quick_export::rs_export_concurrency_here(&records)?;
    let workers = cfg.workers.unwrap_or(default_workers);
    println!(
        "CONFIG: mode={} format={} q={} longest={} cs={} meta={} dither={} files={} workers={} (default={})",
        cfg.mode,
        cfg.format,
        cfg.quality,
        cfg.longest,
        cfg.color_space,
        cfg.keep_metadata,
        cfg.dither,
        records.len(),
        workers,
        default_workers,
    );

    let mut run_times = Vec::with_capacity(cfg.runs);
    for run in 0..cfg.runs {
        clean_dir(&cfg.out_dir)?;
        let mut opts = ExportOptions {
            folder: cfg.out_dir.to_string_lossy().into_owned(),
            format: format_idx,
            quality: cfg.quality,
            jxl_lossless: cfg.lossless,
            jxl_8bit: false,
            longest: cfg.longest,
            color_space: color_idx,
            keep_metadata: cfg.keep_metadata,
            grayscale: true,
            dither: cfg.dither,
            naming: "{stem}_grainy".into(),
            ..ExportOptions::default()
        };
        opts.set_format(format_idx);
        let receipts: Option<Arc<dyn ReceiptStore>> = cfg.receipts_dir.as_ref().map(|dir| {
            let _ = fs::create_dir_all(dir);
            Arc::new(SqliteReceiptStore::open_lazy(dir, false)) as Arc<dyn ReceiptStore>
        });
        let mut service_opts = opts.service();
        service_opts.receipts = receipts.clone();
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        let (exported, failures) = match cfg.mode.as_str() {
            "gui" => {
                if cfg.workers.is_none() {
                    let progress = |_: usize, _: usize| {};
                    let out = export::run_records_with_safety(
                        &records,
                        &opts,
                        HashSet::new(),
                        receipts.clone(),
                        &progress,
                        &cancel,
                        true,
                    )?;
                    (out.outputs.len(), out.failures)
                } else {
                    let exporter = AppExporter::new();
                    let res = export_records(
                        &records,
                        &cfg.out_dir,
                        &service_opts,
                        Some(&cancel),
                        None,
                        &exporter,
                        false,
                        workers,
                    )?;
                    let outputs = res["outputs"].as_array().map_or(0, Vec::len);
                    let fails: Vec<String> = res["failures"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect();
                    (outputs, fails)
                }
            }
            "gui-cpu" => {
                let exporter = grainy_mcp::engine::EngineExporter;
                let res = export_records(
                    &records,
                    &cfg.out_dir,
                    &service_opts,
                    Some(&cancel),
                    None,
                    &exporter,
                    false,
                    workers,
                )?;
                let outputs = res["outputs"].as_array().map_or(0, Vec::len);
                let fails: Vec<String> = res["failures"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                (outputs, fails)
            }
            "mcp" => {
                let exporter = grainy_mcp::engine::EngineExporter;
                let res = export_records(
                    &records,
                    &cfg.out_dir,
                    &service_opts,
                    Some(&cancel),
                    None,
                    &exporter,
                    true,
                    workers,
                )?;
                let outputs = res["outputs"].as_array().map_or(0, Vec::len);
                let fails: Vec<String> = res["failures"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                (outputs, fails)
            }
            "serial-cpu" | "serial-gpu" => {
                let app_exp = (cfg.mode == "serial-gpu").then(AppExporter::new);
                let mcp_exp = grainy_mcp::engine::EngineExporter;
                let exporter: &dyn Exporter = match &app_exp {
                    Some(e) => e,
                    None => &mcp_exp,
                };
                let mut exported = 0usize;
                let mut failures = Vec::new();
                for rec in &records {
                    let t0 = Instant::now();
                    let res = export_records(
                        std::slice::from_ref(rec),
                        &cfg.out_dir,
                        &service_opts,
                        Some(&cancel),
                        None,
                        exporter,
                        false,
                        1,
                    )?;
                    let dt = t0.elapsed().as_secs_f64();
                    if cfg.per_photo {
                        println!("  PHOTO {:65} {:7.3} s", rec["name"].as_str().unwrap_or(""), dt);
                    }
                    exported += res["outputs"].as_array().map_or(0, Vec::len);
                    for f in res["failures"].as_array().into_iter().flatten() {
                        if let Some(s) = f.as_str() {
                            failures.push(s.to_owned());
                        }
                    }
                }
                (exported, failures)
            }
            other => return Err(format!("unknown mode: {other}").into()),
        };
        let elapsed = start.elapsed().as_secs_f64();
        run_times.push(elapsed);
        println!("RUN {}: {:.3} s (exported={}, failures={})", run + 1, elapsed, exported, failures.len());
        if !failures.is_empty() {
            for f in &failures {
                eprintln!("  FAILURE: {f}");
            }
            return Err("export had failures".into());
        }
    }
    let mut sorted = run_times.clone();
    sorted.sort_by(f64::total_cmp);
    let median = sorted[sorted.len() / 2];
    println!(
        "SUMMARY: {}",
        json!({
            "mode": cfg.mode,
            "format": cfg.format,
            "quality": cfg.quality,
            "longest": cfg.longest,
            "workers": workers,
            "runs_s": run_times,
            "median_s": median,
        })
    );
    if let Some(ref_dir) = &cfg.verify_against {
        verify_outputs(&cfg.out_dir, ref_dir, cfg.only.as_deref())?;
    }
    Ok(())
}
