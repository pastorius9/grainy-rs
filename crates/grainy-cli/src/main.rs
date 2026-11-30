//! `grainy-cli`: render photos from the command line using the exact same shared export
//! specification, presets and pipeline as the desktop export dialog and MCP server, and show a
//! photo's metadata.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use grainy_codecs::{ExportFormat, Metadata, SizeLimit};
use grainy_core::export::{
    all_presets, find_preset, load_user_presets, parse_hex_color, validate_custom_text, validate_subfolder,
    CollisionPolicy, ExportPreset, ExportSpec, OutputSharpen, SharpenAmount, SharpenMedia, TiffCompression, Watermark,
    WatermarkAnchor, WatermarkFont, WatermarkKind, MAX_PAPER_PPI, MAX_SEQUENCE_START, MAX_SIZE_LIMIT_KB, MIN_PAPER_PPI,
    MIN_SIZE_LIMIT_KB,
};
use grainy_engine::files::{export_photo, export_photo_with_cancel, parse_format, photo_info, ExportRequest};
use grainy_platform::export_safety::{resolve_safe_subfolder, OverwriteGuard};
use grainy_service::export::{
    check_export_naming, export_batches, original_path_key, ExportJob, ExportOptions as ServiceExportOptions, Exporter,
    Longest,
};
use grainy_service::Failure;
use serde_json::{json, Map, Value};

const USAGE: &str = "\
usage:
  grainy-cli render <source> -o <output> [options]
  grainy-cli render <source> [more sources...] --output-dir <dir> [options]
  grainy-cli presets [--presets-file <file.json>]
  grainy-cli info <source>
  grainy-cli merge hdr|panorama <first> <second> [more photos] -o <new file.tif>

render options:
  -o, --output <file>         the single new file to create (never overwrites existing files)
  --output-dir <dir>          export one or more photos into <dir> using naming templates / presets
  --settings <file.json>      develop settings JSON (missing keys are defaults)
  --export-settings <file>    shared ExportSpec JSON (same format as app/MCP presets)
  --export-preset <name>      apply built-in or user export preset (repeatable with --output-dir)
  --presets-file <file.json>  JSON file with saved user export presets
  --format <name>             JPEG | PNG | \"PNG 16-bit\" | \"TIFF 8-bit\" | \"TIFF 16-bit\" | \"TIFF HDR 32-bit\" |
                              AVIF | \"AVIF HDR 10-bit\" | \"JPEG XL\" | Original
  --quality <0-100>           JPEG, AVIF and lossy JPEG XL quality (default 95)
  --lossless                  write mathematically lossless JPEG XL
  --jxl-depth <8|16>          JPEG XL bits per channel (default 16)
  --tiff-compression <mode>   none | lzw | zip (lossless with predictor for 8/16-bit TIFF)
  --max-size-kb <N>           JPEG file-size limit in KB (finds highest fitting quality; fails if impossible)
  --longest <N>               shrink so the long side is N pixels (never enlarges)
  --box <W>x<H>               shrink into a box (0 = no limit on that side), with --fit inside|cover
  --fit inside|cover          how the box is used (default inside)
  --color-space <name>        sRGB | \"Display P3\" | \"Adobe RGB\" | \"ProPhoto RGB\" | ... or an RGB ICC file
  --keep-metadata             copy the source's EXIF and write EXIF/XMP/IPTC
  --no-keep-metadata          override a preset's keep_metadata setting
  --metadata <file.json>      user metadata (creator, copyright, caption, title, city, ...) with --keep-metadata
  --keywords <a,b,c>          keywords with --keep-metadata
  --grayscale / --no-grayscale  neutral sRGB results become one-channel gray files
  --dither / --no-dither        fixed triangular noise before 8-bit rounding
  --sharpen-media <mode>      none | screen | matte_paper | glossy_paper (post-resize output sharpening)
  --sharpen-amount <level>    low | standard | high (default standard)
  --sharpen-ppi <72-1200>     print resolution PPI for paper sharpening (default 300)
  --watermark-text <text>     enable text watermark
  --watermark-image <png>     enable PNG-with-alpha watermark
  --watermark-anchor <pos>    top_left | top_center | top_right | middle_left | center | middle_right |
                              bottom_left | bottom_center | bottom_right
  --watermark-inset <0-25>    inset margin as % of short edge (default 3)
  --watermark-size <1-50>     size as % of short edge (default 5)
  --watermark-opacity <1-100> opacity % (default 70)
  --watermark-color <#RRGGBB> text watermark colour in sRGB hex (default #FFFFFF)
  --watermark-font <font>     sans | clean | mono (default sans)
  --naming <pattern>          filename pattern for --output-dir (default {stem}_grainy)
  --custom-text <text>        value for {custom} naming token
  --sequence-start <N>        starting number for {n} / {n:0Nd} (default 1)
  --subfolder <name>          one subfolder inside --output-dir
  --on-collision <policy>     rename | skip (default rename; grainy-cli never overwrites existing files)
JPEG XL defaults to lossless unless --quality is supplied.";

fn main() -> ExitCode {
    grainy_core::settings::set_hdr_feature(true);
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().map_err(|_| "argument is not valid Unicode".to_owned()))
        .collect::<Result<Vec<_>, _>>();
    match args.and_then(|args| run(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("grainy-cli: {}", message.lines().next().unwrap_or("failed"));
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("render") => render(&args[1..]),
        Some("presets") => list_presets(&args[1..]),
        Some("merge") => merge(&args[1..]),
        Some("info") => info(&args[1..]),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command {other:?} (try: render, presets, info, merge)")),
        None => Err("no command (try: render, presets, info, merge; --help for usage)".into()),
    }
}

fn read_json_value(path: &str, what: &str) -> Result<Value, String> {
    use std::io::Read;
    const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
    let file = std::fs::File::open(path).map_err(|e| format!("cannot read {what} {path}: {e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_JSON_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {what} {path}: {e}"))?;
    if bytes.len() > MAX_JSON_BYTES {
        return Err(format!("{what} {path} exceeds 16 MiB size limit"));
    }
    let text = String::from_utf8(bytes).map_err(|e| format!("{what} {path} is not valid UTF-8: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{what} {path} is not valid JSON: {e}"))
}

fn read_json_object(path: &str, what: &str) -> Result<Map<String, Value>, String> {
    match read_json_value(path, what)? {
        Value::Object(map) => Ok(map),
        _ => Err(format!("{what} {path} must be a JSON object")),
    }
}

fn load_presets_file(path: Option<&str>) -> Result<Vec<ExportPreset>, String> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let val = read_json_value(path, "presets file")?;
    let stored = match &val {
        Value::Array(_) => &val,
        Value::Object(obj) => obj.get("presets").unwrap_or(&val),
        _ => return Err(format!("presets file {path} must be a JSON array or object with \"presets\"")),
    };
    Ok(load_user_presets(stored, true))
}

fn list_presets(args: &[String]) -> Result<(), String> {
    let mut presets_file: Option<String> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--presets-file" => {
                presets_file = Some(iter.next().cloned().ok_or("--presets-file needs a value")?);
            }
            "-h" | "--help" => {
                println!("usage: grainy-cli presets [--presets-file <file.json>]");
                return Ok(());
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let user = load_presets_file(presets_file.as_deref())?;
    let presets: Vec<Value> = all_presets(&user)
        .into_iter()
        .map(|p| {
            json!({
                "name": p.name,
                "built_in": p.builtin,
                "settings": Value::Object(p.spec.to_json_map(None)),
            })
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&presets).map_err(|e| e.to_string())?);
    Ok(())
}

fn merge(args: &[String]) -> Result<(), String> {
    use grainy_engine::merge::{merge_to_tiff, Mode};
    let usage = "usage: grainy-cli merge hdr|panorama <first> <second> [more photos] -o <new file.tif>";
    let [kind, sources @ .., option, destination] = args else { return Err(usage.into()) };
    if sources.len() < 2 || !matches!(option.as_str(), "-o" | "--output") {
        return Err(usage.into());
    }
    let mode = match kind.as_str() {
        "hdr" => Mode::Hdr,
        "panorama" => Mode::Panorama,
        _ => return Err(usage.into()),
    };
    let paths = sources.iter().map(PathBuf::from).collect::<Vec<_>>();
    let output = PathBuf::from(destination);
    if grainy_platform::user_paths::is_oracle_folder(&output, &grainy_platform::Environment::current()) {
        return Err("the Python Grainy folder is read-only".into());
    }
    let (width, height) = merge_to_tiff(&paths, &output, mode, &std::sync::atomic::AtomicBool::new(false), &|_| {})?;
    println!("{} ({} x {})", output.display(), width, height);
    Ok(())
}

fn info(args: &[String]) -> Result<(), String> {
    let [source] = args else { return Err("usage: grainy-cli info <source>".into()) };
    let metadata = photo_info(source).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(&Value::Object(metadata)).map_err(|e| e.to_string())?;
    println!("{text}");
    Ok(())
}

fn parse_box(text: &str) -> Result<(usize, usize), String> {
    let bad = || format!("--box wants WIDTHxHEIGHT, for example 2048x1536, not {text:?}");
    let (w, h) = text.split_once(['x', 'X']).ok_or_else(bad)?;
    Ok((w.trim().parse().map_err(|_| bad())?, h.trim().parse().map_err(|_| bad())?))
}

fn format_from_name(output: &Path) -> Result<ExportFormat, String> {
    let ext = output.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    Ok(match ext.as_str() {
        "jpg" | "jpeg" => ExportFormat::Jpeg,
        "png" => ExportFormat::Png,
        "tif" | "tiff" => ExportFormat::Tiff8,
        "avif" => ExportFormat::Avif,
        "jxl" => ExportFormat::JpegXl,
        _ => return Err("cannot tell the format from the output name: give --format".into()),
    })
}

fn canonical_format_name(name: &str) -> Result<&'static str, String> {
    Ok(match name.trim().to_ascii_lowercase().as_str() {
        "jpeg" | "jpg" => "JPEG",
        "png" => "PNG",
        "png 16-bit" => "PNG 16-bit",
        "tiff 8-bit" => "TIFF 8-bit",
        "tiff 16-bit" => "TIFF 16-bit",
        "tiff hdr 32-bit" => "TIFF HDR 32-bit",
        "avif" => "AVIF",
        "avif hdr 10-bit" => "AVIF HDR 10-bit",
        "jpeg xl" | "jxl" => "JPEG XL",
        "original" => "Original",
        _ => return Err(format!("unknown format {name:?}")),
    })
}

#[derive(Default)]
struct CliOverrides {
    format_name: Option<String>,
    quality: Option<f64>,
    jxl_lossless: Option<bool>,
    jxl_8bit: Option<bool>,
    longest: Option<usize>,
    boxed: Option<(usize, usize)>,
    cover: bool,
    color_space: Option<String>,
    keep_metadata: Option<bool>,
    user_metadata: Metadata,
    keywords: String,
    grayscale: Option<bool>,
    dither: Option<bool>,
    tiff_compression: Option<TiffCompression>,
    max_file_size_kb: Option<u32>,
    sharpen_media: Option<SharpenMedia>,
    sharpen_amount: Option<SharpenAmount>,
    sharpen_ppi: Option<u32>,
    wm_kind: Option<WatermarkKind>,
    wm_text: Option<String>,
    wm_image: Option<String>,
    wm_anchor: Option<WatermarkAnchor>,
    wm_inset: Option<f32>,
    wm_size: Option<f32>,
    wm_opacity: Option<f32>,
    wm_color: Option<[u8; 3]>,
    wm_font: Option<WatermarkFont>,
    naming: Option<String>,
    custom_text: Option<String>,
    sequence_start: Option<u32>,
    subfolder: Option<String>,
    collision: Option<CollisionPolicy>,
}

impl CliOverrides {
    fn apply_to_spec(&self, base: &ExportSpec) -> Result<ExportSpec, String> {
        let mut spec = base.clone();
        if let Some(ref f) = self.format_name {
            spec.format = f.clone();
        }
        if let Some(q) = self.quality {
            spec.quality = q.round().clamp(0.0, 100.0) as u32;
        }
        if let Some(v) = self.jxl_lossless {
            spec.jxl_lossless = v;
        } else if self.format_name.as_deref() == Some("JPEG XL") && self.quality.is_none() {
            spec.jxl_lossless = true;
        }
        if let Some(v) = self.jxl_8bit {
            spec.jxl_8bit = v;
        }
        if let Some(n) = self.longest {
            spec.longest = u32::try_from(n).map_err(|_| "--longest is too large")?;
        }
        if let Some(ref cs) = self.color_space {
            spec.color_space = cs.clone();
        }
        if let Some(v) = self.keep_metadata {
            spec.keep_metadata = v;
        }
        if let Some(v) = self.grayscale {
            spec.grayscale = v;
        }
        if let Some(v) = self.dither {
            spec.dither = v;
        }
        if let Some(c) = self.tiff_compression {
            spec.tiff_compression = c;
        }
        if let Some(kb) = self.max_file_size_kb {
            spec.max_file_size_kb = Some(kb);
        }
        if let Some(media) = self.sharpen_media {
            spec.output_sharpen.media = media;
        }
        if let Some(amount) = self.sharpen_amount {
            spec.output_sharpen.amount = amount;
        }
        if let Some(ppi) = self.sharpen_ppi {
            spec.output_sharpen.resolution_ppi = ppi;
        }
        if let Some(kind) = self.wm_kind {
            spec.watermark.kind = kind;
        }
        if let Some(ref text) = self.wm_text {
            spec.watermark.text = text.clone();
        }
        if let Some(ref img) = self.wm_image {
            spec.watermark.image_path = img.clone();
        }
        if let Some(anchor) = self.wm_anchor {
            spec.watermark.anchor = anchor;
        }
        if let Some(inset) = self.wm_inset {
            spec.watermark.inset = inset;
        }
        if let Some(size) = self.wm_size {
            spec.watermark.size = size;
        }
        if let Some(opacity) = self.wm_opacity {
            spec.watermark.opacity = opacity;
        }
        if let Some(color) = self.wm_color {
            spec.watermark.color = color;
        }
        if let Some(font) = self.wm_font {
            spec.watermark.font = font;
        }
        if let Some(ref naming) = self.naming {
            spec.naming = naming.clone();
        }
        if let Some(ref custom) = self.custom_text {
            spec.custom_text = custom.clone();
        }
        if let Some(seq) = self.sequence_start {
            spec.sequence_start = seq;
        }
        if let Some(ref sub) = self.subfolder {
            spec.subfolder = sub.clone();
        }
        if let Some(col) = self.collision {
            spec.collision = col;
        }
        spec.validate(true, true)?;
        if spec.collision == CollisionPolicy::Overwrite {
            return Err(
                "overwrite collision policy is not supported in grainy-cli (use --on-collision rename or skip)".into(),
            );
        }
        Ok(spec)
    }
}

struct CliExporter;

fn cli_files_failure(error: &grainy_engine::files::Error) -> Failure {
    use grainy_engine::files::Error as E;
    match error {
        E::Cancelled => Failure::new("Cancelled", "cancelled"),
        E::OverwriteRefused(refusal) => Failure::new("OverwriteRefused", refusal.english_message()),
        E::Io(e) | E::Codecs(grainy_codecs::Error::Io(e)) => Failure::io(e),
        _ => Failure::new("ValueError", error.to_string()),
    }
}

fn cli_library_failure(error: &grainy_library::Error) -> Failure {
    match error {
        grainy_library::Error::Cancelled => Failure::new("Cancelled", "cancelled"),
        grainy_library::Error::OverwriteRefused(refusal) => Failure::new("OverwriteRefused", refusal.english_message()),
        _ => Failure::new("OSError", error.to_string()),
    }
}

impl Exporter for CliExporter {
    fn export_image(&self, job: &ExportJob<'_>) -> Result<Value, Failure> {
        let options = job.options;
        let format = parse_format(&options.format).ok_or_else(|| Failure::new("ValueError", &options.format))?;
        let longest = job.longest.map(|l| match l {
            Longest::Side(n) => SizeLimit::Longest((*n).max(0) as usize),
            Longest::Box(w, h, fit) => {
                SizeLimit::Box { width: (*w).max(0) as usize, height: (*h).max(0) as usize, cover: fit == "cover" }
            }
        });
        let settings = job.record.get("settings").and_then(Value::as_object).cloned().unwrap_or_default();
        let guard = Arc::new(OverwriteGuard::disallow(None));
        let request = ExportRequest {
            format,
            quality: options.quality as f64,
            longest,
            color_space: options.color_space.clone(),
            keep_metadata: options.keep_metadata,
            user_metadata: job.record.get("user_metadata").and_then(Value::as_object).cloned().unwrap_or_default(),
            keywords: job.record.get("keywords").and_then(Value::as_str).unwrap_or("").to_owned(),
            grayscale: options.grayscale,
            dither: options.dither,
            jxl_lossless: options.jxl_lossless,
            jxl_8bit: options.jxl_8bit,
            tiff_compression: options.tiff_compression,
            max_file_size_kb: options.max_file_size_kb,
            output_sharpen: options.output_sharpen,
            watermark: options.watermark.clone(),
            overwrite_guard: Some(guard),
        };
        let path = job.record.get("path").and_then(Value::as_str).unwrap_or("");
        let (w, h) = export_photo_with_cancel(path, job.destination, &settings, &request, job.cancel)
            .map_err(|e| cli_files_failure(&e))?;
        Ok(json!([w, h]))
    }

    fn copy_original(&self, record: &Value, destination: &Path) -> Result<Value, Failure> {
        self.copy_original_with_guard(record, destination, &OverwriteGuard::disallow(None), None)
    }

    fn copy_original_with_guard(
        &self,
        record: &Value,
        destination: &Path,
        _guard: &OverwriteGuard,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, Failure> {
        let guard = OverwriteGuard::disallow(None);
        let (w, h) = grainy_library::quick_export::copy_original_with_guard(record, destination, &guard, cancel)
            .map_err(|e| cli_library_failure(&e))?;
        Ok(json!([w, h]))
    }

    fn run_worker(&self, active_workers: usize, work: &mut (dyn FnMut() + Send)) {
        grainy_engine::files::run_export_worker(active_workers, work);
    }
}

fn render(args: &[String]) -> Result<(), String> {
    let mut sources: Vec<String> = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut output_dir: Option<PathBuf> = None;
    let mut settings = Map::new();
    let mut export_settings_file: Option<String> = None;
    let mut preset_names: Vec<String> = Vec::new();
    let mut presets_file: Option<String> = None;
    let mut ov = CliOverrides::default();

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = |name: &str| iter.next().cloned().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "-o" | "--output" => output = Some(PathBuf::from(value(arg)?)),
            "--output-dir" => output_dir = Some(PathBuf::from(value(arg)?)),
            "--settings" => settings = read_json_object(&value(arg)?, "settings file")?,
            "--export-settings" => export_settings_file = Some(value(arg)?),
            "--export-preset" => preset_names.push(value(arg)?),
            "--presets-file" => presets_file = Some(value(arg)?),
            "--format" => ov.format_name = Some(canonical_format_name(&value(arg)?)?.to_owned()),
            "--lossless" => ov.jxl_lossless = Some(true),
            "--jxl-depth" => {
                ov.jxl_8bit = Some(match value(arg)?.as_str() {
                    "8" => true,
                    "16" => false,
                    _ => return Err("--jxl-depth requires 8 or 16".into()),
                });
            }
            "--quality" => {
                let text = value(arg)?;
                let q: f64 = text.parse().map_err(|_| format!("--quality wants a number, not {text:?}"))?;
                if !q.is_finite() || !(0.0..=100.0).contains(&q) {
                    return Err(format!("--quality must be between 0 and 100, not {text:?}"));
                }
                ov.quality = Some(q);
            }
            "--tiff-compression" => {
                let text = value(arg)?;
                ov.tiff_compression = Some(
                    TiffCompression::parse(&text)
                        .ok_or_else(|| format!("--tiff-compression must be none, lzw or zip, not {text:?}"))?,
                );
            }
            "--max-size-kb" => {
                let text = value(arg)?;
                let kb: u32 = text.parse().map_err(|_| format!("--max-size-kb wants an integer, not {text:?}"))?;
                if !(MIN_SIZE_LIMIT_KB..=MAX_SIZE_LIMIT_KB).contains(&kb) {
                    return Err(format!("--max-size-kb must be between {MIN_SIZE_LIMIT_KB} and {MAX_SIZE_LIMIT_KB}"));
                }
                ov.max_file_size_kb = Some(kb);
            }
            "--longest" => {
                let text = value(arg)?;
                let n: usize = text.parse().map_err(|_| format!("--longest wants a whole number, not {text:?}"))?;
                if n == 0 {
                    return Err("--longest must be greater than 0".into());
                }
                ov.longest = Some(n);
            }
            "--box" => ov.boxed = Some(parse_box(&value(arg)?)?),
            "--fit" => {
                ov.cover = match value(arg)?.as_str() {
                    "inside" => false,
                    "cover" => true,
                    other => return Err(format!("--fit is inside or cover, not {other:?}")),
                }
            }
            "--color-space" => ov.color_space = Some(value(arg)?),
            "--keep-metadata" => ov.keep_metadata = Some(true),
            "--no-keep-metadata" => ov.keep_metadata = Some(false),
            "--metadata" => ov.user_metadata = read_json_object(&value(arg)?, "metadata file")? as Metadata,
            "--keywords" => ov.keywords = value(arg)?,
            "--grayscale" => ov.grayscale = Some(true),
            "--no-grayscale" => ov.grayscale = Some(false),
            "--dither" => ov.dither = Some(true),
            "--no-dither" => ov.dither = Some(false),
            "--sharpen-media" => {
                let text = value(arg)?;
                ov.sharpen_media = Some(SharpenMedia::parse(&text).ok_or_else(|| {
                    format!("--sharpen-media must be none, screen, matte_paper or glossy_paper, not {text:?}")
                })?);
            }
            "--sharpen-amount" => {
                let text = value(arg)?;
                ov.sharpen_amount = Some(
                    SharpenAmount::parse(&text)
                        .ok_or_else(|| format!("--sharpen-amount must be low, standard or high, not {text:?}"))?,
                );
            }
            "--sharpen-ppi" => {
                let text = value(arg)?;
                let ppi: u32 = text.parse().map_err(|_| format!("--sharpen-ppi wants an integer, not {text:?}"))?;
                if !(MIN_PAPER_PPI..=MAX_PAPER_PPI).contains(&ppi) {
                    return Err(format!("--sharpen-ppi must be between {MIN_PAPER_PPI} and {MAX_PAPER_PPI}"));
                }
                ov.sharpen_ppi = Some(ppi);
            }
            "--watermark-text" => {
                ov.wm_kind = Some(WatermarkKind::Text);
                ov.wm_text = Some(value(arg)?);
            }
            "--watermark-image" => {
                ov.wm_kind = Some(WatermarkKind::Image);
                ov.wm_image = Some(value(arg)?);
            }
            "--watermark-anchor" => {
                let text = value(arg)?;
                ov.wm_anchor = Some(
                    WatermarkAnchor::parse(&text).ok_or_else(|| format!("--watermark-anchor {text:?} is not valid"))?,
                );
            }
            "--watermark-inset" => {
                let text = value(arg)?;
                let v: f32 = text.parse().map_err(|_| format!("--watermark-inset wants a number, not {text:?}"))?;
                if !v.is_finite() || !(0.0..=25.0).contains(&v) {
                    return Err("--watermark-inset must be between 0 and 25".into());
                }
                ov.wm_inset = Some(v);
            }
            "--watermark-size" => {
                let text = value(arg)?;
                let v: f32 = text.parse().map_err(|_| format!("--watermark-size wants a number, not {text:?}"))?;
                if !v.is_finite() || !(1.0..=50.0).contains(&v) {
                    return Err("--watermark-size must be between 1 and 50".into());
                }
                ov.wm_size = Some(v);
            }
            "--watermark-opacity" => {
                let text = value(arg)?;
                let v: f32 = text.parse().map_err(|_| format!("--watermark-opacity wants a number, not {text:?}"))?;
                if !v.is_finite() || !(1.0..=100.0).contains(&v) {
                    return Err("--watermark-opacity must be between 1 and 100".into());
                }
                ov.wm_opacity = Some(v);
            }
            "--watermark-color" => {
                let text = value(arg)?;
                ov.wm_color = Some(
                    parse_hex_color(&text).ok_or_else(|| format!("--watermark-color must be #RRGGBB, not {text:?}"))?,
                );
            }
            "--watermark-font" => {
                let text = value(arg)?;
                ov.wm_font = Some(
                    WatermarkFont::parse(&text)
                        .ok_or_else(|| format!("--watermark-font must be sans, clean or mono, not {text:?}"))?,
                );
            }
            "--naming" => {
                let text = value(arg)?;
                check_export_naming(&Value::String(text.clone())).map_err(|e| e.to_string())?;
                ov.naming = Some(text);
            }
            "--custom-text" => {
                let text = value(arg)?;
                validate_custom_text(&text)?;
                ov.custom_text = Some(text);
            }
            "--sequence-start" => {
                let text = value(arg)?;
                let n: u32 = text.parse().map_err(|_| format!("--sequence-start wants an integer, not {text:?}"))?;
                if !(1..=MAX_SEQUENCE_START).contains(&n) {
                    return Err(format!("--sequence-start must be between 1 and {MAX_SEQUENCE_START}"));
                }
                ov.sequence_start = Some(n);
            }
            "--subfolder" => {
                let text = value(arg)?;
                validate_subfolder(&text)?;
                ov.subfolder = Some(text);
            }
            "--on-collision" => {
                let text = value(arg)?;
                let parsed = CollisionPolicy::parse(&text)
                    .ok_or_else(|| format!("--on-collision must be rename or skip, not {text:?}"))?;
                if parsed == CollisionPolicy::Overwrite {
                    return Err("--on-collision overwrite is not supported in grainy-cli; use rename or skip".into());
                }
                ov.collision = Some(parsed);
            }
            "--overwrite" => {
                return Err(
                    "--overwrite is not supported in grainy-cli; existing files are never overwritten (use --on-collision rename or skip)"
                        .into(),
                );
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            flag if flag.starts_with('-') && flag.len() > 1 => return Err(format!("unknown option {flag}")),
            _ => sources.push(arg.clone()),
        }
    }

    if sources.is_empty() {
        return Err("usage: grainy-cli render <source> -o <output> [options]".into());
    }
    if output.is_some() && output_dir.is_some() {
        return Err("give -o <output> or --output-dir <dir>, not both".into());
    }
    if ov.longest.is_some() && ov.boxed.is_some() {
        return Err("--longest and --box cannot be combined".into());
    }
    if export_settings_file.is_some() && !preset_names.is_empty() {
        return Err("give --export-settings or --export-preset, not both".into());
    }

    let user_presets = load_presets_file(presets_file.as_deref())?;

    // Mode 1: batch/directory export (`--output-dir <dir>`), supporting naming templates, collisions & multi-preset runs.
    if let Some(root_dir) = output_dir {
        if grainy_platform::user_paths::is_oracle_folder(&root_dir, &grainy_platform::Environment::current()) {
            return Err("the Python Grainy folder is read-only".into());
        }
        let mut protected = HashSet::new();
        let mut records = Vec::with_capacity(sources.len());
        for (i, src) in sources.iter().enumerate() {
            let p = Path::new(src);
            protected.insert(original_path_key(p));
            let info = photo_info(p).unwrap_or_default();
            let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| src.clone());
            records.push(json!({
                "id": (i + 1) as i64,
                "name": name,
                "path": src,
                "settings": settings,
                "info": Value::Object(info),
                "user_metadata": Value::Object(ov.user_metadata.clone()),
                "keywords": ov.keywords,
            }));
        }

        let specs: Vec<(String, ExportSpec)> = if !preset_names.is_empty() {
            let mut out = Vec::with_capacity(preset_names.len());
            for name in &preset_names {
                let preset =
                    find_preset(&user_presets, name).ok_or_else(|| format!("unknown export preset {name:?}"))?;
                out.push((preset.name, ov.apply_to_spec(&preset.spec)?));
            }
            out
        } else if let Some(ref path) = export_settings_file {
            let map = read_json_object(path, "export settings file")?;
            let base = ExportSpec::from_json_map(&map, true, true, true)?;
            vec![(String::new(), ov.apply_to_spec(&base)?)]
        } else {
            let base = ExportSpec { grayscale: false, dither: false, ..ExportSpec::default() };
            vec![(String::new(), ov.apply_to_spec(&base)?)]
        };

        let mut batches = Vec::with_capacity(specs.len());
        for (preset_name, spec) in specs {
            let folder = resolve_safe_subfolder(&root_dir, &spec.subfolder)?;
            if grainy_platform::user_paths::is_oracle_folder(&folder, &grainy_platform::Environment::current()) {
                return Err("the Python Grainy folder is read-only".into());
            }
            std::fs::create_dir_all(&folder).map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
            let mut opts = ServiceExportOptions::from_spec(&spec, preset_name, protected.clone());
            if let Some((w, h)) = ov.boxed {
                opts.longest = Longest::Box(w as i64, h as i64, if ov.cover { "cover" } else { "inside" }.into());
            }
            batches.push((folder, opts));
        }

        let workers = grainy_library::quick_export::rs_export_concurrency_here(&records).unwrap_or(1).max(1);
        let result =
            export_batches(&records, &batches, None, None, &CliExporter, true, workers).map_err(|e| e.to_string())?;
        if let Some(outputs) = result.get("outputs").and_then(Value::as_array) {
            for item in outputs {
                let p = item["path"].as_str().unwrap_or("");
                let w = item["size"][0].as_u64().unwrap_or(0);
                let h = item["size"][1].as_u64().unwrap_or(0);
                println!("{p} ({w}x{h})");
            }
        }
        if let Some(failures) = result.get("failures").and_then(Value::as_array).filter(|f| !f.is_empty()) {
            for f in failures {
                if let Some(msg) = f.as_str() {
                    eprintln!("grainy-cli: {msg}");
                }
            }
            return Err(failures[0].as_str().unwrap_or("export failed").to_owned());
        }
        return Ok(());
    }

    // Mode 2: single-file export (`-o <output>`).
    if sources.len() > 1 {
        return Err("multiple source files require --output-dir <dir>".into());
    }
    if preset_names.len() > 1 {
        return Err("multiple --export-preset values require --output-dir <dir>".into());
    }
    let source = &sources[0];
    let output = output.ok_or("render needs -o <output> or --output-dir <dir>")?;
    if grainy_platform::user_paths::is_oracle_folder(&output, &grainy_platform::Environment::current()) {
        return Err("the Python Grainy folder is read-only".into());
    }

    let request = if export_settings_file.is_some() || !preset_names.is_empty() {
        let base = if let Some(name) = preset_names.first() {
            find_preset(&user_presets, name).ok_or_else(|| format!("unknown export preset {name:?}"))?.spec
        } else {
            let path = export_settings_file.as_deref().unwrap();
            let map = read_json_object(path, "export settings file")?;
            ExportSpec::from_json_map(&map, true, true, true)?
        };
        let spec = ov.apply_to_spec(&base)?;
        if spec.format == "Original" {
            let p = Path::new(source);
            let info = photo_info(p).unwrap_or_default();
            let rec = json!({
                "path": source,
                "settings": settings,
                "info": Value::Object(info),
                "user_metadata": Value::Object(ov.user_metadata),
                "keywords": ov.keywords,
            });
            let (w, h) = grainy_library::quick_export::copy_original_with_guard(
                &rec,
                &output,
                &OverwriteGuard::disallow(None),
                None,
            )
            .map_err(|e| e.to_string())?;
            println!("{} ({w}x{h})", output.display());
            return Ok(());
        }
        let mut req = ExportRequest::from_spec(&spec, ov.user_metadata, ov.keywords).map_err(|e| e.to_string())?;
        req.overwrite_guard = Some(Arc::new(OverwriteGuard::disallow(None)));
        if let Some((width, height)) = ov.boxed {
            req.longest = Some(SizeLimit::Box { width, height, cover: ov.cover });
        }
        req
    } else {
        // Exact v0.6.0 defaults when neither --export-settings nor --export-preset is given.
        if ov.format_name.as_deref() == Some("Original") {
            let p = Path::new(source);
            let info = photo_info(p).unwrap_or_default();
            let rec = json!({
                "path": source,
                "settings": settings,
                "info": Value::Object(info),
                "user_metadata": Value::Object(ov.user_metadata),
                "keywords": ov.keywords,
            });
            let (w, h) = grainy_library::quick_export::copy_original_with_guard(
                &rec,
                &output,
                &OverwriteGuard::disallow(None),
                None,
            )
            .map_err(|e| e.to_string())?;
            println!("{} ({w}x{h})", output.display());
            return Ok(());
        }
        let format = match ov.format_name.as_deref() {
            Some(name) => parse_format(name).ok_or_else(|| format!("unknown format {name:?}"))?,
            None => format_from_name(&output)?,
        };
        let mut req = ExportRequest {
            format,
            quality: ov.quality.unwrap_or(95.0),
            longest: match (ov.longest, ov.boxed) {
                (Some(n), _) => Some(SizeLimit::Longest(n)),
                (_, Some((width, height))) => Some(SizeLimit::Box { width, height, cover: ov.cover }),
                _ => None,
            },
            color_space: ov.color_space.unwrap_or_else(|| "sRGB".into()),
            keep_metadata: ov.keep_metadata.unwrap_or(false),
            user_metadata: ov.user_metadata,
            keywords: ov.keywords,
            grayscale: ov.grayscale.unwrap_or(false),
            dither: ov.dither.unwrap_or(false),
            jxl_lossless: ov.jxl_lossless.unwrap_or(format == ExportFormat::JpegXl && ov.quality.is_none()),
            jxl_8bit: ov.jxl_8bit.unwrap_or(false),
            tiff_compression: ov.tiff_compression.unwrap_or(TiffCompression::None),
            max_file_size_kb: ov.max_file_size_kb,
            output_sharpen: OutputSharpen {
                media: ov.sharpen_media.unwrap_or(SharpenMedia::None),
                amount: ov.sharpen_amount.unwrap_or(SharpenAmount::Standard),
                resolution_ppi: ov.sharpen_ppi.unwrap_or(300),
            },
            watermark: Watermark {
                kind: ov.wm_kind.unwrap_or(WatermarkKind::None),
                text: ov.wm_text.unwrap_or_default(),
                image_path: ov.wm_image.unwrap_or_default(),
                anchor: ov.wm_anchor.unwrap_or(WatermarkAnchor::BottomRight),
                inset: ov.wm_inset.unwrap_or(3.0),
                size: ov.wm_size.unwrap_or(5.0),
                opacity: ov.wm_opacity.unwrap_or(70.0),
                color: ov.wm_color.unwrap_or([255, 255, 255]),
                font: ov.wm_font.unwrap_or(WatermarkFont::Sans),
            },
            overwrite_guard: Some(Arc::new(OverwriteGuard::disallow(None))),
        };
        if req.format == ExportFormat::JpegXl && ov.quality.is_none() && ov.jxl_lossless.is_none() {
            req.jxl_lossless = true;
        }
        req
    };

    let (width, height) = export_photo(source, &output, &settings, &request).map_err(|e| e.to_string())?;
    println!("{} ({width}x{height})", output.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_rejects_bad_quality_zero_longest_and_oversized_json() {
        let dir = std::env::temp_dir().join(format!("grainy-cli-robust-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let out = dir.join("out.jpg").to_string_lossy().into_owned();
        for bad_q in ["NaN", "inf", "-1", "101"] {
            let args =
                vec!["render".into(), "input.jpg".into(), "-o".into(), out.clone(), "--quality".into(), bad_q.into()];
            assert!(run(&args).is_err(), "quality {bad_q} should fail");
        }
        let zero_longest =
            vec!["render".into(), "input.jpg".into(), "-o".into(), out.clone(), "--longest".into(), "0".into()];
        assert!(run(&zero_longest).is_err());

        for bad_flag in [
            vec!["--tiff-compression", "bogus"],
            vec!["--max-size-kb", "0"],
            vec!["--sharpen-media", "canvas"],
            vec!["--sharpen-ppi", "10"],
            vec!["--watermark-color", "red"],
            vec!["--on-collision", "clobber"],
        ] {
            let mut args = vec!["render".into(), "input.jpg".into(), "-o".into(), out.clone()];
            args.extend(bad_flag.into_iter().map(String::from));
            assert!(run(&args).is_err());
        }

        let big_json = dir.join("big.json");
        let file = std::fs::File::create(&big_json).unwrap();
        file.set_len(17 * 1024 * 1024).unwrap();
        drop(file);
        assert!(read_json_object(&big_json.to_string_lossy(), "settings file").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
