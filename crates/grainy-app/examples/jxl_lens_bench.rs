//! Headless first-use / warm lens matching and JPEG XL encoder timings.
//! Use startup or options without inputs, or lens|lossless|lossless8|lossy|lossy8|full-lossless|full-lossy <RAW folder>. Temporary exports only.
use grainy_app::commands::lens::LensState;
use grainy_codecs::{export_image, ExportFormat, ExportOptions};
use grainy_engine::{
    develop,
    files::{load_photo, photo_info, Cms},
    Options, Output,
};
use grainy_lens::Database;
use serde_json::{json, Value};
use std::{error::Error, fs, path::PathBuf, time::Instant};

fn median(mut times: Vec<f64>) -> f64 {
    times.sort_by(f64::total_cmp);
    times[times.len() / 2]
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next().ok_or("expected lens, lossless or lossy")?;
    if mode == "options" {
        let stored = json!({"folder":".","format":"JPEG XL","quality":85,"longest":0,"color_space":"sRGB",
            "keep_metadata":true,"naming":"{stem}","grayscale":false,"dither":false});
        let args = json!({"format":"JPEG XL","quality":85});
        let schema = grainy_mcp::tools::schema("export_photos").unwrap();
        let mut app = Vec::new();
        let mut mcp = Vec::new();
        for _ in 0..9 {
            let start = Instant::now();
            for _ in 0..1000 {
                let saved =
                    grainy_library::quick_export::validate_previous(std::hint::black_box(&stored), false).unwrap();
                let options = grainy_app::export::ExportOptions::from_saved(&saved);
                std::hint::black_box(options.service());
            }
            app.push(start.elapsed().as_nanos() as f64 / 1000.);
            let start = Instant::now();
            for _ in 0..1000 {
                grainy_mcp::check(schema, std::hint::black_box(&args), "arguments").unwrap();
            }
            mcp.push(start.elapsed().as_nanos() as f64 / 1000.);
        }
        println!("{}", json!({"previous_ns":median(app),"mcp_validate_ns":median(mcp)}));
        return Ok(());
    }
    if mode == "startup" {
        let mut times = Vec::new();
        for _ in 0..9 {
            let begin = Instant::now();
            let ctx = eframe::egui::Context::default();
            let app = grainy_app::GrainyApp::new(&ctx);
            times.push(begin.elapsed().as_secs_f64() * 1000.);
            assert!(app.cx.state_ref::<LensState>().is_none());
        }
        println!("{}", json!({"headless_app_ms": median(times)}));
        return Ok(());
    }
    let mut files = fs::read_dir(PathBuf::from(args.next().ok_or("expected RAW folder")?))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    files.sort();
    if mode == "lens" {
        let mut setup = Vec::new();
        let mut first = Vec::new();
        for _ in 0..7 {
            let start = Instant::now();
            let state = std::hint::black_box(LensState::default());
            setup.push(start.elapsed().as_nanos() as f64);
            assert!(state.database().is_none());
            let start = Instant::now();
            let db = Database::builtin()?;
            first.push(start.elapsed().as_secs_f64() * 1000.);
            std::hint::black_box(db);
        }
        println!("{}", json!({"setup_ns": median(setup), "first_ms": median(first)}));
    } else if !matches!(
        mode.to_str(),
        Some("lossless" | "lossless8" | "lossy" | "lossy8" | "full-lossless" | "full-lossy")
    ) {
        return Err("expected lens, lossless or lossy".into());
    }
    let db = Database::builtin()?;
    let temp = tempfile::tempdir()?;
    for path in files.iter().filter(|path| path.is_file()) {
        let info = Value::Object(photo_info(path)?);
        if mode == "lens" {
            let mut times = Vec::new();
            for _ in 0..7 {
                let start = Instant::now();
                std::hint::black_box(db.match_metadata(&info));
                times.push(start.elapsed().as_secs_f64() * 1000.);
            }
            let matches = db.match_metadata(&info);
            println!(
                "{}",
                json!({"camera": info["camera"], "make": info["make"], "lens": info["lens"],
                "match": matches.candidates.iter().map(|r| &r.model).collect::<Vec<_>>(), "ms": median(times)})
            );
            continue;
        }
        let (settings, _) = grainy_raw::raw_defaults::resolve(&info, &[], Some(path), None)?;
        if mode == "full-lossless" || mode == "full-lossy" {
            let request = grainy_engine::files::ExportRequest {
                format: ExportFormat::JpegXl,
                quality: 85.,
                jxl_lossless: mode == "full-lossless",
                keep_metadata: true,
                ..Default::default()
            };
            let dest = temp.path().join("full.jxl");
            let mut times = Vec::new();
            let mut bytes = 0;
            for _ in 0..3 {
                let start = Instant::now();
                grainy_engine::files::export_photo(path, &dest, &settings.0, &request)?;
                times.push(start.elapsed().as_secs_f64() * 1000.);
                bytes = dest.metadata()?.len();
                fs::remove_file(&dest)?;
            }
            println!("{}", json!({"camera":info["camera"],"ms":median(times),"bytes":bytes}));
            continue;
        }
        let photo = load_photo(path, Some(2048), &settings)?;
        let pixels = develop(
            photo.photo.source(),
            &settings.0,
            &Options { output: Output::Named("sRGB"), ..Default::default() },
        )?;
        let options = ExportOptions {
            format: ExportFormat::JpegXl,
            quality: 85.,
            jxl_lossless: mode == "lossless" || mode == "lossless8",
            jxl_8bit: mode == "lossless8" || mode == "lossy8",
            keep_metadata: true,
            ..Default::default()
        };
        let mut times = Vec::new();
        let mut bytes = 0;
        for _ in 0..3 {
            let dest = temp.path().join("bench.jxl");
            let start = Instant::now();
            export_image(&pixels, path, &dest, &options, &Cms::for_export_of_developed_pixels())?;
            times.push(start.elapsed().as_secs_f64() * 1000.);
            bytes = dest.metadata()?.len();
            fs::remove_file(dest)?;
        }
        println!("{}", json!({"camera": info["camera"], "size": pixels.shape(), "ms":median(times), "bytes":bytes}));
    }
    Ok(())
}
