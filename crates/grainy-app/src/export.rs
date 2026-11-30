//! Export: the options of the export dialog (luma/app.py `ExportDialog`), the saved "previous export" settings
//! (`quick_export.previous` / `PREFERENCE`), the catalogue records an export works on, the new file names
//! (`photo_service.export_plans` through `grainy_service`, `{stem}_grainy` with a number when a name is taken)
//! and the export run (a background job of the window): `photo_service.export_records` through `grainy_service`
//! with `grainy_engine::files::export_photo` for the files and `quick_export.copy_original` for "원본 + 설정".

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use grainy_codecs::SizeLimit;
use grainy_core::export::{
    validate_custom_text, validate_naming_template, validate_subfolder, CollisionPolicy, ExportSpec, OutputSharpen,
    TiffCompression, Watermark, WatermarkKind, MAX_PAPER_PPI, MAX_SEQUENCE_START, MAX_SIZE_LIMIT_KB, MIN_PAPER_PPI,
    MIN_SIZE_LIMIT_KB,
};
use grainy_core::Settings;
use grainy_engine::files::{export_photo_with_cancel, parse_format, ExportRequest};
use grainy_library::pyformat::{self, Arg};
use grainy_platform::export_safety::{insert_protected_path, resolve_safe_subfolder, OverwriteGuard, ReceiptStore};
use grainy_service::export::{ExportJob, Exporter, Longest};
use grainy_service::Failure;
use serde_json::{json, Map, Value};

use crate::render::Waker;
use crate::text::{tr, tr_dynamic, tr_with};

/// Stable format indices; append new formats so existing selections keep their meaning.
/// "Original" copies the source and writes a Grainy XMP.
pub const FORMATS: [&str; 10] = [
    "JPEG",
    "AVIF",
    "JPEG XL",
    "PNG",
    "PNG 16-bit",
    "TIFF 16-bit",
    "TIFF 8-bit",
    "TIFF HDR 32-bit",
    "Original",
    "AVIF HDR 10-bit",
];

/// The indices in [`FORMATS`] the dialog lists, in order (HDR outputs are skipped while
/// `engine.HDR_FEATURE` is off).
pub fn listed_formats() -> Vec<usize> {
    (0..FORMATS.len())
        .filter(|i| !matches!(FORMATS[*i], "TIFF HDR 32-bit" | "AVIF HDR 10-bit") || crate::hdr::enabled())
        .collect()
}
/// The output colour spaces of the dialog.
pub const COLOR_SPACES: [&str; 4] = ["sRGB", "Adobe RGB", "Display P3", "ProPhoto RGB"];
/// The default naming (`ExportDialog.naming`).
pub const NAMING: &str = "{stem}_grainy";

/// The text of a format in the dialog's list (`원본 + 설정` for `Original`, Korean source).
pub fn format_label(format: &str) -> &str {
    if format == "Original" {
        "원본 + 설정"
    } else {
        format
    }
}

/// The export dialog's values.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportOptions {
    pub folder: String,
    /// Index in [`FORMATS`].
    pub format: usize,
    /// JPEG XL accepts 0–100. Other formats retain their 40–100 range.
    pub quality: u32,
    pub jxl_lossless: bool,
    pub jxl_8bit: bool,
    /// Long side in pixels; 0 keeps the original size.
    pub longest: u32,
    /// Index in [`COLOR_SPACES`].
    pub color_space: usize,
    pub keep_metadata: bool,
    pub grayscale: bool,
    pub dither: bool,
    pub naming: String,
    /// Lossless TIFF compression for 8-bit and 16-bit TIFF files.
    pub tiff_compression: TiffCompression,
    /// Optional maximum JPEG file size in KB (1 KB = 1024 bytes).
    pub max_file_size_kb: Option<u32>,
    /// Post-resize output sharpening (off by default).
    pub output_sharpen: OutputSharpen,
    /// Colour-managed text or PNG-with-alpha watermark (off by default).
    pub watermark: Watermark,
    /// Custom text for the `{custom}` naming token.
    pub custom_text: String,
    /// Starting sequence number for `{n}` / `{n:0Nd}`.
    pub sequence_start: u32,
    /// Collision behaviour for existing non-original files (`Rename` by default).
    pub collision: CollisionPolicy,
    /// Optional single subfolder inside `folder`.
    pub subfolder: String,
    /// Active preset name used for `{export_preset}` token expansion.
    pub export_preset_name: String,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            folder: String::new(),
            format: 0,
            quality: 95,
            jxl_lossless: false,
            jxl_8bit: false,
            longest: 0,
            color_space: 0,
            keep_metadata: false,
            grayscale: true,
            dither: true,
            naming: NAMING.to_owned(),
            tiff_compression: TiffCompression::None,
            max_file_size_kb: None,
            output_sharpen: OutputSharpen::default(),
            watermark: Watermark::default(),
            custom_text: String::new(),
            sequence_start: 1,
            collision: CollisionPolicy::Rename,
            subfolder: String::new(),
            export_preset_name: String::new(),
        }
    }
}

/// Which fields apply to the chosen format (`format_changed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fields {
    pub quality: bool,
    pub color_space: bool,
    pub longest: bool,
    pub keep_metadata: bool,
    pub grayscale: bool,
    pub dither: bool,
    pub tiff_compression: bool,
    pub max_file_size_kb: bool,
    pub output_sharpen: bool,
    pub watermark: bool,
}

/// The naming check of the dialog and of `quick_export.previous`: the name for `stem='photo', n=1` is not empty,
/// is one file name and has no character Windows refuses.
pub fn naming_ok(naming: &str) -> bool {
    let Ok(name) = pyformat::format(naming, &[("stem", Arg::Str("photo".into())), ("n", Arg::Int(1))]) else {
        return false;
    };
    let platform = grainy_library::Platform::native();
    let reserved = matches!(
        name.split('.').next().unwrap_or(&name).to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    !name.trim().is_empty()
        && name != "."
        && name != ".."
        && !reserved
        && grainy_library::pathx::name(platform, &name) == name
        && !name.chars().any(|c| "<>:\"/\\|?*".contains(c) || c.is_control())
}

impl ExportOptions {
    /// The format string.
    pub fn format_name(&self) -> &'static str {
        FORMATS[self.format.min(FORMATS.len() - 1)]
    }

    /// Whether the format writes the XMP sidecar and copies the original (`원본 + 설정`).
    pub fn is_original(&self) -> bool {
        self.format_name() == "Original"
    }

    /// Port of `format_changed`: which fields apply to the chosen format.
    pub fn fields(&self) -> Fields {
        let f = self.format_name();
        Fields {
            quality: matches!(f, "JPEG" | "AVIF" | "AVIF HDR 10-bit") || (f == "JPEG XL" && !self.jxl_lossless),
            color_space: !matches!(f, "AVIF HDR 10-bit" | "TIFF HDR 32-bit" | "Original" | "JPEG XL"),
            longest: f != "Original",
            keep_metadata: f != "Original",
            grayscale: matches!(f, "JPEG" | "PNG" | "TIFF 8-bit" | "TIFF 16-bit"),
            dither: matches!(f, "JPEG" | "AVIF" | "PNG" | "TIFF 8-bit") || (f == "JPEG XL" && self.jxl_8bit),
            tiff_compression: matches!(f, "TIFF 8-bit" | "TIFF 16-bit"),
            max_file_size_kb: f == "JPEG",
            output_sharpen: f != "Original",
            watermark: f != "Original",
        }
    }

    /// `(quality, colour space, grayscale, dither)` of [`ExportOptions::fields`].
    pub fn enabled(&self) -> (bool, bool, bool, bool) {
        let f = self.fields();
        (f.quality, f.color_space, f.grayscale, f.dither)
    }

    /// Port of the dialog's `format_changed` side effect: JPEG XL is written in sRGB only.
    pub fn set_format(&mut self, index: usize) {
        self.format = index.min(FORMATS.len() - 1);
        if self.format_name() == "JPEG XL" {
            self.color_space = 0;
        } else {
            self.quality = self.quality.max(40);
        }
        if self.format_name() != "JPEG" {
            self.max_file_size_kb = None;
        }
        if !matches!(self.format_name(), "TIFF 8-bit" | "TIFF 16-bit") {
            self.tiff_compression = TiffCompression::None;
        }
    }

    /// Convert to the shared [`ExportSpec`] used by presets, CLI and MCP.
    pub fn to_spec(&self) -> ExportSpec {
        let f = self.format_name();
        ExportSpec {
            format: f.to_owned(),
            quality: self.quality,
            jxl_lossless: f == "JPEG XL" && self.jxl_lossless,
            jxl_8bit: f == "JPEG XL" && self.jxl_8bit,
            longest: self.longest,
            color_space: COLOR_SPACES[self.color_space.min(3)].to_owned(),
            keep_metadata: self.keep_metadata,
            naming: self.naming.clone(),
            grayscale: self.grayscale,
            dither: self.dither,
            tiff_compression: if matches!(f, "TIFF 8-bit" | "TIFF 16-bit") {
                self.tiff_compression
            } else {
                TiffCompression::None
            },
            max_file_size_kb: if f == "JPEG" { self.max_file_size_kb } else { None },
            output_sharpen: if f == "Original" { OutputSharpen::default() } else { self.output_sharpen },
            watermark: if f == "Original" { Watermark::default() } else { self.watermark.clone() },
            custom_text: self.custom_text.clone(),
            sequence_start: self.sequence_start.max(1),
            collision: self.collision,
            subfolder: self.subfolder.clone(),
        }
    }

    /// Build dialog options from a shared [`ExportSpec`], keeping the given destination folder.
    pub fn from_spec(spec: &ExportSpec, folder: String, export_preset_name: String) -> Self {
        let format = FORMATS.iter().position(|f| *f == spec.format).unwrap_or(0);
        let color_space = COLOR_SPACES.iter().position(|c| *c == spec.color_space).unwrap_or(0);
        let mut opts = Self {
            folder,
            format,
            quality: spec.quality,
            jxl_lossless: spec.format == "JPEG XL" && spec.jxl_lossless,
            jxl_8bit: spec.format == "JPEG XL" && spec.jxl_8bit,
            longest: spec.longest,
            color_space,
            keep_metadata: spec.keep_metadata,
            grayscale: spec.grayscale,
            dither: spec.dither,
            naming: spec.naming.clone(),
            tiff_compression: spec.tiff_compression,
            max_file_size_kb: spec.max_file_size_kb,
            output_sharpen: spec.output_sharpen,
            watermark: spec.watermark.clone(),
            custom_text: spec.custom_text.clone(),
            sequence_start: spec.sequence_start.max(1),
            collision: spec.collision,
            subfolder: spec.subfolder.clone(),
            export_preset_name,
        };
        opts.set_format(opts.format);
        opts
    }

    /// Port of `ExportDialog.validate`: the Korean source of the message when the values cannot be used.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.folder.trim().is_empty() || !Path::new(&self.folder).is_dir() {
            return Err("저장할 폴더를 선택해 주세요.");
        }
        if !naming_ok(&self.naming) {
            return Err("{stem}, {n:03d}와 유효한 파일 이름만 사용하세요.");
        }
        Ok(())
    }

    /// Full dialog validation covering extended tokens, custom text, subfolder, size limit,
    /// output sharpening and watermark settings, returning a localized message on error.
    pub fn validate_dialog(&self) -> Result<(), String> {
        if self.folder.trim().is_empty() || !Path::new(&self.folder).is_dir() {
            return Err(tr("저장할 폴더를 선택해 주세요."));
        }
        if validate_naming_template(&self.naming).is_err() {
            return Err(tr("파일 이름 규칙이 올바르지 않습니다. 허용된 토큰과 유효한 파일 이름 문자만 사용하세요."));
        }
        if validate_custom_text(&self.custom_text).is_err() {
            return Err(tr("사용자 텍스트에 사용할 수 없는 파일 이름 문자가 포함되어 있습니다."));
        }
        if validate_subfolder(&self.subfolder).is_err() {
            return Err(tr("하위 폴더는 경로 구분자 없는 한 단계 폴더 이름만 입력할 수 있습니다."));
        }
        if !(1..=MAX_SEQUENCE_START).contains(&self.sequence_start) {
            return Err(tr("시작 번호는 1에서 999999 사이여야 합니다."));
        }
        if let Some(kb) = self.max_file_size_kb {
            if self.format_name() == "JPEG" && !(MIN_SIZE_LIMIT_KB..=MAX_SIZE_LIMIT_KB).contains(&kb) {
                return Err(tr("JPEG 파일 크기 제한은 1~1000000 KB 사이여야 합니다."));
            }
        }
        if self.format_name() != "Original" {
            if self.output_sharpen.is_enabled()
                && !(MIN_PAPER_PPI..=MAX_PAPER_PPI).contains(&self.output_sharpen.resolution_ppi)
            {
                return Err(tr("인쇄 해상도는 72~1200 PPI 사이여야 합니다."));
            }
            if self.watermark.is_enabled() {
                if self.watermark.validate().is_err() {
                    return Err(match self.watermark.kind {
                        WatermarkKind::Text => tr("워터마크 텍스트와 크기·불투명도 값을 확인해 주세요."),
                        WatermarkKind::Image => tr("워터마크 PNG 파일을 선택하고 크기·불투명도 값을 확인해 주세요."),
                        WatermarkKind::None => tr("워터마크 설정이 올바르지 않습니다."),
                    });
                }
                if self.watermark.kind == WatermarkKind::Image {
                    let p = Path::new(self.watermark.image_path.trim());
                    if !p.is_file() {
                        return Err(tr("선택한 워터마크 PNG 파일을 찾을 수 없습니다."));
                    }
                    let ok_sig = std::fs::File::open(p)
                        .and_then(|mut f| {
                            use std::io::Read;
                            let mut buf = [0u8; 8];
                            f.read_exact(&mut buf)?;
                            Ok(buf == *b"\x89PNG\r\n\x1a\n")
                        })
                        .unwrap_or(false);
                    if !ok_sig {
                        return Err(tr("워터마크 이미지는 올바른 PNG 파일이어야 합니다."));
                    }
                }
            }
        }
        Ok(())
    }

    /// The values `start_export` keeps as the "previous export" (`options` of `start_export`, in its order).
    /// New optional keys are omitted when off/default so legacy golden expectations stay identical.
    pub fn saved(&self) -> Map<String, Value> {
        self.to_spec().to_json_map(Some(&self.folder))
    }

    /// The dialog's values for a saved export (`quick_export.previous`'s result, or a preset with a folder).
    pub fn from_saved(saved: &Map<String, Value>) -> Self {
        let text = |key: &str| saved.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let flag = |key: &str| saved.get(key).and_then(Value::as_bool).unwrap_or(true);
        let format = text("format");
        let space = text("color_space");
        let tiff_compression = saved
            .get("tiff_compression")
            .and_then(Value::as_str)
            .and_then(TiffCompression::parse)
            .unwrap_or(TiffCompression::None);
        let max_file_size_kb = saved
            .get("max_file_size_kb")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&kb| (MIN_SIZE_LIMIT_KB..=MAX_SIZE_LIMIT_KB).contains(&kb));
        let output_sharpen =
            saved.get("output_sharpen").and_then(|v| OutputSharpen::from_json(v).ok()).unwrap_or_default();
        let watermark = saved.get("watermark").and_then(|v| Watermark::from_json(v).ok()).unwrap_or_default();
        let collision = saved
            .get("collision")
            .and_then(Value::as_str)
            .and_then(CollisionPolicy::parse)
            .unwrap_or(CollisionPolicy::Rename);
        let sequence_start = saved
            .get("sequence_start")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| (1..=MAX_SEQUENCE_START).contains(&n))
            .unwrap_or(1);
        Self {
            folder: text("folder"),
            // Presets from lossless-only releases continue to produce lossless 16-bit files.
            jxl_lossless: format == "JPEG XL" && flag("jxl_lossless"),
            jxl_8bit: saved.get("jxl_8bit").and_then(Value::as_bool).unwrap_or(false),
            format: FORMATS.iter().position(|f| *f == format).unwrap_or(0),
            quality: saved.get("quality").and_then(Value::as_u64).unwrap_or(95) as u32,
            longest: saved.get("longest").and_then(Value::as_u64).unwrap_or(0) as u32,
            color_space: COLOR_SPACES.iter().position(|c| *c == space).unwrap_or(0),
            keep_metadata: saved.get("keep_metadata").and_then(Value::as_bool).unwrap_or(false),
            grayscale: flag("grayscale"),
            dither: flag("dither"),
            naming: text("naming"),
            tiff_compression,
            max_file_size_kb,
            output_sharpen,
            watermark,
            custom_text: text("custom_text"),
            sequence_start,
            collision,
            subfolder: text("subfolder"),
            export_preset_name: String::new(),
        }
    }

    /// The options of `photo_service.export_records` (the values go through as the oracle passes them).
    pub fn service(&self) -> grainy_service::export::ExportOptions {
        self.service_with_protected(HashSet::new())
    }

    /// Like [`ExportOptions::service`] with the set of protected original photo path keys.
    pub fn service_with_protected(
        &self,
        protected_originals: HashSet<String>,
    ) -> grainy_service::export::ExportOptions {
        let spec = self.to_spec();
        grainy_service::export::ExportOptions::from_spec(&spec, &self.export_preset_name, protected_originals)
    }

    /// The engine's request for these values (a plain photo without catalogue metadata).
    pub fn request(&self) -> Result<ExportRequest, String> {
        let spec = self.to_spec();
        let mut req = ExportRequest::from_spec(&spec, Map::new(), String::new()).map_err(|e| e.to_string())?;
        req.quality = f64::from(self.quality.clamp(if self.format_name() == "JPEG XL" { 0 } else { 40 }, 100));
        Ok(req)
    }
}

/// Port of `quick_export.previous` on the stored preference: the saved export settings when they are valid.
pub fn previous(stored: Option<&Value>) -> Option<Map<String, Value>> {
    grainy_library::quick_export::validate_previous(stored?, crate::hdr::enabled())
}

/// The record of a photo that is not in a catalogue (a session): what `export_records` reads of a
/// `Catalog.photo` row.
pub fn session_record(id: u64, path: &Path, settings: &Settings, info: &Value) -> Value {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    json!({
        "id": id,
        "name": name,
        "path": path.to_string_lossy(),
        "settings": Value::Object(settings.0.clone()),
        "info": if info.is_object() { info.clone() } else { json!({}) },
        "user_metadata": {},
        "keywords": "",
        "rating": 0,
        "label": "",
    })
}

/// Port of `[self.catalog.photo(i) for i in ids]` of `start_export`: the catalogue rows of `ids` with the settings
/// of the window (`settings[i]`, which equal the stored ones after the commit). A photo that is gone from the
/// catalogue is an error (the oracle's `TypeError` on `None`).
pub fn catalog_records(
    catalog: &grainy_catalog::Catalog,
    ids: &[u64],
    settings: &[Settings],
) -> Result<Vec<Value>, String> {
    let mut records = Vec::with_capacity(ids.len());
    for (id, settings) in ids.iter().zip(settings) {
        let mut row = catalog
            .photo(*id as i64)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("photo {id} is not in the catalogue"))?;
        row["settings"] = Value::Object(settings.0.clone());
        records.push(row);
    }
    Ok(records)
}

/// The keys of the oracle's `engine.DEFAULTS` in its insertion order. `normalized()` returns the settings in this
/// order and `json.dumps` keeps it, so the XMP sidecar of "원본 + 설정" (`luma:Settings`) has the keys in this
/// order; the Rust defaults are sorted alphabetically. A test compares the list with the oracle's.
pub const DEFAULTS_ORDER: &[&str] = &[
    "exposure",
    "contrast",
    "highlights",
    "shadows",
    "whites",
    "blacks",
    "temperature",
    "tint",
    "saturation",
    "vibrance",
    "clarity",
    "sharpen",
    "vignette",
    "grain",
    "vignette_midpoint",
    "vignette_roundness",
    "vignette_feather",
    "vignette_highlights",
    "grain_size",
    "grain_roughness",
    "rotation",
    "straighten",
    "flip",
    "crop",
    "curve",
    "hsl",
    "monochrome",
    "video_color",
    "video_time",
    "hdr",
    "hdr_limit",
    "hdr_brightness",
    "sdr_exposure",
    "sdr_compression",
    "photo_filter",
    "photo_filter_enabled",
    "photo_filter_density",
    "photo_filter_luminosity",
    "tone_version",
    "detail_version",
    "rgb_curves",
    "parametric",
    "mixer_mode",
    "kelvin",
    "wb_reference",
    "kelvin_enabled",
    "grading",
    "grading_balance",
    "calibration",
    "point_colors",
    "texture",
    "dehaze",
    "noise_luma",
    "noise_color",
    "sharpen_radius",
    "sharpen_detail",
    "sharpen_mask",
    "distortion",
    "distortion_k2",
    "distortion_k3",
    "lens_vignette",
    "ca_red",
    "ca_blue",
    "defringe",
    "perspective_v",
    "perspective_h",
    "aspect_scale",
    "shift_x",
    "shift_y",
    "transform_scale",
    "guides",
    "lens_profile",
    "camera_matrix",
    "lensfun",
    "lensfun_enabled",
    "lensfun_distortion",
    "lensfun_tca",
    "lensfun_vignette",
    "lensfun_scale",
    "upright",
    "upright_crop",
    "masks",
    "retouch",
    "working_space",
    "raw_mode",
    "raw_kelvin",
    "raw_tint",
    "raw_neutral",
    "dcp_profile",
    "dcp_huesat",
    "dcp_look",
    "dcp_tone",
    "dcp_exposure",
    "negative",
    "negative_base",
    "negative_peak",
    "negative_range",
    "negative_density",
    "film_look",
    "film_strength",
    "tone_mapping",
    "drt_contrast",
    "drt_toe",
    "drt_shoulder",
    "drt_white",
    "panels_off",
];

/// The settings with their keys in the oracle's order ([`DEFAULTS_ORDER`]; other keys follow as they were).
pub fn python_order(settings: &Map<String, Value>) -> Map<String, Value> {
    let mut ordered = Map::new();
    for key in DEFAULTS_ORDER {
        if let Some(value) = settings.get(*key) {
            ordered.insert((*key).to_owned(), value.clone());
        }
    }
    for (key, value) in settings {
        if !ordered.contains_key(key) {
            ordered.insert(key.clone(), value.clone());
        }
    }
    ordered
}

/// `engine.export_image` and `quick_export.copy_original` for `photo_service.export_records`.
/// Uses the canonical CPU develop pipeline (`grainy_engine::files::export_photo`) so batch
/// exports avoid the 18-28 s per-batch GPU shader compilation overhead, VRAM exhaustion on
/// high-megapixel RAWs, and f32 GPU vs. canonical CPU pixel drift.
pub struct AppExporter {
    #[cfg(test)]
    gpu: std::sync::Mutex<Option<grainy_gpu::Gpu>>,
}

impl Default for AppExporter {
    fn default() -> Self {
        Self::new()
    }
}

impl AppExporter {
    pub fn new() -> Self {
        Self::with_gpu(false)
    }

    fn with_gpu(_enabled: bool) -> Self {
        Self {
            #[cfg(test)]
            gpu: std::sync::Mutex::new(None),
        }
    }
}

fn failure_of(error: &grainy_engine::files::Error) -> Failure {
    use grainy_engine::files::Error as E;
    match error {
        E::Cancelled => Failure::new("Cancelled", "cancelled"),
        E::OverwriteRefused(refusal) => Failure::new("OverwriteRefused", refusal.korean_message()),
        E::Io(e) | E::Codecs(grainy_codecs::Error::Io(e)) => Failure::io(e),
        _ => Failure::new("ValueError", error.to_string()),
    }
}

fn library_failure_of(error: &grainy_library::Error) -> Failure {
    match error {
        grainy_library::Error::Cancelled => Failure::new("Cancelled", "cancelled"),
        grainy_library::Error::OverwriteRefused(refusal) => Failure::new("OverwriteRefused", refusal.korean_message()),
        other => Failure::new("OSError", other.to_string()),
    }
}

fn localize_failure_line(line: &str) -> String {
    if let Some((name, detail)) = line.split_once(": ") {
        format!("{name}: {}", tr_dynamic(detail))
    } else {
        tr_dynamic(line)
    }
}

impl Exporter for AppExporter {
    fn export_image(&self, job: &ExportJob<'_>) -> Result<Value, Failure> {
        // `folder_sync.note_output`: a file Grainy writes is not a new photo for the automatic folder import.
        grainy_library::folder_sync::note_output(
            grainy_library::Platform::native(),
            &grainy_library::pathx::text(job.destination),
        );
        let options = job.options;
        let format =
            parse_format(&options.format).ok_or_else(|| Failure::new("KeyError", format!("'{}'", options.format)))?;
        let longest = job.longest.map(|l| match l {
            Longest::Side(n) => SizeLimit::Longest((*n).max(0) as usize),
            Longest::Box(w, h, fit) => {
                SizeLimit::Box { width: (*w).max(0) as usize, height: (*h).max(0) as usize, cover: fit == "cover" }
            }
        });
        let get = |key: &str| job.record.get(key).cloned().unwrap_or(Value::Null);
        let request = ExportRequest {
            format,
            quality: options.quality as f64,
            longest,
            color_space: options.color_space.clone(),
            keep_metadata: options.keep_metadata,
            user_metadata: get("user_metadata").as_object().cloned().unwrap_or_default(),
            keywords: get("keywords").as_str().unwrap_or_default().to_owned(),
            grayscale: options.grayscale,
            dither: options.dither,
            jxl_lossless: options.jxl_lossless,
            jxl_8bit: options.jxl_8bit,
            tiff_compression: options.tiff_compression,
            max_file_size_kb: options.max_file_size_kb,
            output_sharpen: options.output_sharpen,
            watermark: options.watermark.clone(),
            overwrite_guard: Some(job.guard.clone()),
        };
        let path = get("path");
        let settings = get("settings").as_object().cloned().unwrap_or_default();
        let (w, h) = export_photo_with_cancel(
            path.as_str().unwrap_or_default(),
            job.destination,
            &settings,
            &request,
            job.cancel,
        )
        .map_err(|e| failure_of(&e))?;
        Ok(json!([w, h]))
    }

    fn copy_original(&self, record: &Value, destination: &Path) -> Result<Value, Failure> {
        self.copy_original_with_guard(record, destination, &OverwriteGuard::disallow(None), None)
    }

    fn copy_original_with_guard(
        &self,
        record: &Value,
        destination: &Path,
        guard: &OverwriteGuard,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, Failure> {
        // The sidecar writes the settings as they are given: in the oracle's key order, as `normalized()` has them.
        let mut record = record.clone();
        if let Some(settings) = record.get("settings").and_then(Value::as_object) {
            record["settings"] = Value::Object(python_order(settings));
        }
        let (w, h) = grainy_library::quick_export::copy_original_with_guard(&record, destination, guard, cancel)
            .map_err(|e| library_failure_of(&e))?;
        Ok(json!([w, h]))
    }

    fn run_worker(&self, active_workers: usize, work: &mut (dyn FnMut() + Send)) {
        grainy_engine::files::run_export_worker(active_workers, work);
    }
}

/// What an export run reports (`photo_service.export_records`' result).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    /// `{path, size, bytes, photo_id, edit_signature}` of each file written, in the order of the photos.
    pub outputs: Vec<Value>,
    /// `name: message` per photo that failed.
    pub failures: Vec<String>,
    /// Photos not started because the run was cancelled.
    pub skipped: usize,
}

impl Outcome {
    /// The files written.
    pub fn written(&self) -> Vec<PathBuf> {
        self.outputs.iter().filter_map(|o| o["path"].as_str().map(PathBuf::from)).collect()
    }

    /// What `start_export` hands `record_exports`: `path`, `photo_id`, `edit_signature` of each output.
    pub fn history_items(&self) -> Vec<Value> {
        self.outputs
            .iter()
            .map(|o| json!({"path": o["path"], "photo_id": o["photo_id"], "edit_signature": o["edit_signature"]}))
            .collect()
    }
}

/// Collect canonical platform path keys for every photo recorded in `catalog`.
/// Fails closed (`Err`) if the catalogue cannot be queried or contains an invalid path.
pub fn protected_originals_of(catalog: &grainy_catalog::Catalog) -> Result<HashSet<String>, String> {
    let rows = catalog
        .rows("SELECT DISTINCT path FROM photos", [])
        .map_err(|e| tr_with("원본 사진 목록을 확인할 수 없어 덮어쓰기를 중단했습니다: {0}", &[&e.to_string()]))?;
    let mut set = HashSet::with_capacity(rows.len() * 2);
    for row in rows {
        match row.get("path").and_then(Value::as_str) {
            Some(p) if !p.is_empty() => insert_protected_path(&mut set, Path::new(p)),
            _ => return Err(tr("원본 사진 목록에 올바르지 않은 경로가 있어 덮어쓰기를 중단했습니다.")),
        }
    }
    Ok(set)
}

fn target_folder_of(options: &ExportOptions) -> Result<PathBuf, String> {
    let base = PathBuf::from(&options.folder);
    crate::paths::writable(&base).map_err(|e| e.to_string())?;
    if options.subfolder.is_empty() {
        return Ok(base);
    }
    validate_subfolder(&options.subfolder)
        .map_err(|_| tr("하위 폴더는 경로 구분자 없는 한 단계 폴더 이름만 입력할 수 있습니다."))?;
    let child = resolve_safe_subfolder(&base, &options.subfolder).map_err(|msg| {
        if msg.contains("symbolic link") {
            tr("하위 폴더에는 심볼릭 링크를 사용할 수 없습니다.")
        } else if msg.contains("exists as a file") {
            tr("하위 폴더 경로에 이미 같은 이름의 파일이 있습니다.")
        } else if msg.contains("stay directly inside") {
            tr("하위 폴더는 선택한 내보내기 폴더 안에 있어야 합니다.")
        } else {
            tr("하위 폴더는 경로 구분자 없는 한 단계 폴더 이름만 입력할 수 있습니다.")
        }
    })?;
    crate::paths::writable(&child).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&child).map_err(|e| e.to_string())?;
    Ok(child)
}

/// Port of `photo_service.export_records` for the dialog's values: `progress(done, total)` after each photo; a
/// cancel skips the photos not started. An existing file is never overwritten unless explicitly requested
/// (`CollisionPolicy::Overwrite`) and proven unchanged via a Grainy export receipt, and original photos are never
/// overwritten under any policy.
pub fn run_records(
    records: &[Value],
    options: &ExportOptions,
    progress: &(dyn Fn(usize, usize) + Sync),
    cancel: &AtomicBool,
) -> Result<Outcome, String> {
    run_records_with_safety(records, options, HashSet::new(), None, progress, cancel, true)
}

pub fn run_records_with_protected(
    records: &[Value],
    options: &ExportOptions,
    protected_originals: HashSet<String>,
    progress: &(dyn Fn(usize, usize) + Sync),
    cancel: &AtomicBool,
    enabled: bool,
) -> Result<Outcome, String> {
    run_records_with_safety(records, options, protected_originals, None, progress, cancel, enabled)
}

pub fn run_records_with_safety(
    records: &[Value],
    options: &ExportOptions,
    protected_originals: HashSet<String>,
    receipts: Option<Arc<dyn ReceiptStore>>,
    progress: &(dyn Fn(usize, usize) + Sync),
    cancel: &AtomicBool,
    enabled: bool,
) -> Result<Outcome, String> {
    let folder = target_folder_of(options)?;
    let total = records.len();
    let workers = grainy_library::quick_export::rs_export_concurrency_here(records).map_err(|e| e.to_string())?;
    let report = |done: usize| progress(done, total);
    let exporter = AppExporter::with_gpu(enabled);
    let mut service_opts = options.service_with_protected(protected_originals);
    service_opts.receipts = receipts;
    let result = grainy_service::export::export_records(
        records,
        &folder,
        &service_opts,
        Some(cancel),
        Some(&report),
        &exporter,
        false,
        workers,
    )
    .map_err(|e| e.to_string())?;
    let list = |key: &str| result[key].as_array().cloned().unwrap_or_default();
    Ok(Outcome {
        outputs: list("outputs"),
        failures: list("failures").iter().filter_map(|f| f.as_str().map(localize_failure_line)).collect(),
        skipped: result["skipped"].as_u64().unwrap_or(0) as usize,
    })
}

/// Export `records` across multiple [`ExportOptions`] batches (multi-preset export) in a single run.
pub fn run_batches_with_protected(
    records: &[Value],
    option_batches: &[ExportOptions],
    protected_originals: HashSet<String>,
    progress: &(dyn Fn(usize, usize) + Sync),
    cancel: &AtomicBool,
    enabled: bool,
) -> Result<Outcome, String> {
    run_batches_with_safety(records, option_batches, protected_originals, None, progress, cancel, enabled)
}

/// Like [`run_batches_with_protected`], attaching a shared [`ReceiptStore`] across all batches.
pub fn run_batches_with_safety(
    records: &[Value],
    option_batches: &[ExportOptions],
    protected_originals: HashSet<String>,
    receipts: Option<Arc<dyn ReceiptStore>>,
    progress: &(dyn Fn(usize, usize) + Sync),
    cancel: &AtomicBool,
    enabled: bool,
) -> Result<Outcome, String> {
    let mut batches = Vec::with_capacity(option_batches.len());
    for opts in option_batches {
        let folder = target_folder_of(opts)?;
        let mut service_opts = opts.service_with_protected(protected_originals.clone());
        service_opts.receipts = receipts.clone();
        batches.push((folder, service_opts));
    }
    let total = records.len() * batches.len();
    let workers = grainy_library::quick_export::rs_export_concurrency_here(records).map_err(|e| e.to_string())?;
    let report = |done: usize| progress(done, total);
    let exporter = AppExporter::with_gpu(enabled);
    let result = grainy_service::export::export_batches(
        records,
        &batches,
        Some(cancel),
        Some(&report),
        &exporter,
        false,
        workers,
    )
    .map_err(|e| e.to_string())?;
    let list = |key: &str| result[key].as_array().cloned().unwrap_or_default();
    Ok(Outcome {
        outputs: list("outputs"),
        failures: list("failures").iter().filter_map(|f| f.as_str().map(localize_failure_line)).collect(),
        skipped: result["skipped"].as_u64().unwrap_or(0) as usize,
    })
}

/// Port of `photo_service.export_plans`: the new file of each source in `folder` (names already in the folder
/// or planned before are skipped: `{stem}_grainy.jpg`, then `{stem}_grainy_2.jpg`…).
pub fn plans(items: &[(PathBuf, Settings)], folder: &Path, format: &str, naming: &str) -> Result<Vec<PathBuf>, String> {
    let records: Vec<Value> = items
        .iter()
        .map(|(path, settings)| json!({"path": path.to_string_lossy(), "settings": Value::Object(settings.0.clone())}))
        .collect();
    let plans = grainy_service::export::export_plans(&records, folder, format, naming).map_err(|e| e.to_string())?;
    Ok(plans.into_iter().map(|(_, path)| PathBuf::from(path)).collect())
}

/// What the export job reports.
#[derive(Debug, Clone, PartialEq)]
pub enum ExportEvent {
    /// `done` of `total` photos handled.
    Progress { done: usize, total: usize },
    /// All handled: the files written and a message per failure.
    Finished { written: Vec<PathBuf>, failures: Vec<String> },
}

/// Exports `items` (source path and settings, photos outside a catalogue) with `options`: the files written and a
/// message per failure. `progress(done, total)` after each photo; a cancel skips the photos not started.
pub fn run(
    items: &[(PathBuf, Settings)],
    options: &ExportOptions,
    progress: &(dyn Fn(usize, usize) + Sync),
    cancel: &AtomicBool,
) -> (Vec<PathBuf>, Vec<String>) {
    let records: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(i, (path, settings))| session_record(i as u64 + 1, path, settings, &Value::Null))
        .collect();
    match run_records(&records, options, progress, cancel) {
        Ok(outcome) => (outcome.written(), outcome.failures),
        Err(message) => (Vec::new(), vec![message]),
    }
}

/// [`run`] on a thread of its own: events arrive on the receiver and `waker` is called after each.
pub fn spawn(items: Vec<(PathBuf, Settings)>, options: ExportOptions, waker: Option<Waker>) -> Receiver<ExportEvent> {
    let (tx, rx) = channel();
    let work = move || {
        let send = |event: ExportEvent| {
            let _ = tx.send(event);
            if let Some(waker) = &waker {
                waker();
            }
        };
        let progress = |done: usize, total: usize| send(ExportEvent::Progress { done, total });
        let (written, failures) = run(&items, &options, &progress, &AtomicBool::new(false));
        send(ExportEvent::Finished { written, failures });
    };
    if let Err(error) = std::thread::Builder::new().name("grainy-export".into()).spawn(work) {
        log::error!("cannot start the export thread: {error}");
    }
    rx
}

#[test]
fn disabled_export_gpu_opens_no_adapter() {
    assert!(AppExporter::with_gpu(false).gpu.lock().unwrap().is_none());
}
