//! Port of `luma/quick_export.py`: quick export presets and lossless original copies with Grainy XMP settings.

use crate::pyformat::{self, Arg};
use crate::xmp::write_sidecar;
use crate::{pathx, Error, Result};
use grainy_catalog::folders::Platform;
use grainy_catalog::Catalog;
use grainy_platform::export_safety::{
    preflight_original_pair, same_target_path, with_xmp_extension, write_original_and_sidecar, ExportWriteError,
    OverwriteGuard, OverwriteRefusal,
};
use serde_json::{json, Map, Value};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Catalogue preference holding the previous export settings.
pub const PREFERENCE: &str = "previous_photo_export";
/// `quick_export.FORMATS`.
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

/// `quick_export.SUFFIXES`: the file suffix of a format (`Original` has none).
pub fn suffix(format: &str) -> Option<&'static str> {
    Some(match format {
        "JPEG" => ".jpg",
        "AVIF" | "AVIF HDR 10-bit" => ".avif",
        "JPEG XL" => ".jxl",
        "PNG" | "PNG 16-bit" => ".png",
        "TIFF 16-bit" | "TIFF 8-bit" | "TIFF HDR 32-bit" => ".tif",
        _ => return None,
    })
}

/// Port of `quick_export.preset`: `small`, `large` or `original`; anything else is a `ValueError(kind)`.
pub fn preset(kind: &str) -> Result<Map<String, Value>> {
    let jxl = matches!(kind, "jxl" | "jxl-lossless");
    if !jxl && !["small", "large", "original"].contains(&kind) {
        return Err(Error::value(kind));
    }
    let mut value = json!({
        "format": if jxl { "JPEG XL" } else if kind == "original" { "Original" } else { "JPEG" },
        "quality": if jxl { 85 } else if kind == "small" { 80 } else { 100 },
        "longest": if kind == "small" { 2048 } else { 0 },
        "color_space": "sRGB",
        "keep_metadata": false,
        "naming": "{stem}",
        "grayscale": true,
        "dither": true,
    });
    if jxl {
        value["jxl_lossless"] = (kind == "jxl-lossless").into();
        value["jxl_8bit"] = false.into();
    }
    Ok(value.as_object().cloned().unwrap_or_default())
}

fn is_int_in(value: &Value, low: i64, high: i64) -> bool {
    value.as_i64().is_some_and(|n| (low..=high).contains(&n))
}

/// Port of `quick_export.previous`: the saved export settings, or `None` when absent or not valid. `hdr_feature`
/// is `engine.HDR_FEATURE` (whether 32-bit HDR TIFF export is available).
pub fn previous(catalog: &Catalog, hdr_feature: bool) -> Result<Option<Map<String, Value>>> {
    let value = catalog.preference(PREFERENCE, Value::Null)?;
    Ok(validate_previous(&value, hdr_feature))
}

/// The validation of [`previous`] on a stored value.
pub fn validate_previous(value: &Value, hdr_feature: bool) -> Option<Map<String, Value>> {
    let object = value.as_object()?;
    let mut result = Map::new();
    for key in ["folder", "format", "quality", "longest", "color_space", "keep_metadata", "naming"] {
        let field = match object.get(key) {
            Some(v) => v.clone(),
            None if key == "quality" && value["format"] == "JPEG XL" => 95.into(),
            None => return None,
        };
        result.insert(key.into(), field);
    }
    if !result["folder"].as_str().is_some_and(|s| !s.is_empty()) {
        return None;
    }
    let format = result["format"].as_str()?;
    if !FORMATS.contains(&format) || (matches!(format, "TIFF HDR 32-bit" | "AVIF HDR 10-bit") && !hdr_feature) {
        return None;
    }
    let minimum = if format == "JPEG XL" { 0 } else { 40 };
    if format == "JPEG XL" {
        for key in ["jxl_lossless", "jxl_8bit"] {
            if let Some(value) = object.get(key) {
                result.insert(key.into(), value.as_bool()?.into());
            }
        }
    }
    if !is_int_in(&result["quality"], minimum, 100) || !is_int_in(&result["longest"], 0, 30000) {
        return None;
    }
    if !["sRGB", "Adobe RGB", "Display P3", "ProPhoto RGB"].contains(&result["color_space"].as_str()?) {
        return None;
    }
    if !result["keep_metadata"].is_boolean() {
        return None;
    }
    // Added in 0.5.53; earlier saved settings keep working with both enabled.
    for key in ["grayscale", "dither"] {
        let v = object.get(key).cloned().unwrap_or(Value::Bool(true));
        if !v.is_boolean() {
            return None;
        }
        result.insert(key.into(), v);
    }
    let naming = result["naming"].as_str()?;
    let naming_valid = grainy_core::export::validate_naming_template(naming).is_ok()
        || pyformat::format(naming, &[("stem", Arg::Str("photo".into())), ("n", Arg::Int(1))]).ok().is_some_and(
            |name| {
                let platform = Platform::native();
                !name.trim().is_empty()
                    && pathx::name(platform, &name) == name
                    && !name.chars().any(|c| "<>:\"/\\|?*".contains(c))
            },
        );
    if !naming_valid {
        return None;
    }
    // Optional professional export fields (v0.7+); omitted in older saves and preserved when valid.
    if let Some(v) = object.get("tiff_compression") {
        let comp = grainy_core::export::TiffCompression::parse(v.as_str()?)?;
        if comp != grainy_core::export::TiffCompression::None {
            result.insert("tiff_compression".into(), Value::String(comp.as_str().into()));
        }
    }
    if let Some(v) = object.get("max_file_size_kb") {
        if !v.is_null() {
            let kb = u32::try_from(v.as_u64()?).ok()?;
            if !(grainy_core::export::MIN_SIZE_LIMIT_KB..=grainy_core::export::MAX_SIZE_LIMIT_KB).contains(&kb) {
                return None;
            }
            result.insert("max_file_size_kb".into(), Value::from(kb));
        }
    }
    if let Some(v) = object.get("output_sharpen") {
        if !v.is_null() {
            let sharpen = grainy_core::export::OutputSharpen::from_json(v).ok()?;
            if sharpen.is_enabled() {
                result.insert("output_sharpen".into(), sharpen.to_json());
            }
        }
    }
    if let Some(v) = object.get("watermark") {
        if !v.is_null() {
            let wm = grainy_core::export::Watermark::from_json(v).ok()?;
            if wm.is_enabled() {
                result.insert("watermark".into(), wm.to_json());
            }
        }
    }
    if let Some(v) = object.get("custom_text") {
        let text = v.as_str()?;
        grainy_core::export::validate_custom_text(text).ok()?;
        if !text.is_empty() {
            result.insert("custom_text".into(), Value::String(text.to_owned()));
        }
    }
    if let Some(v) = object.get("sequence_start") {
        let start = u32::try_from(v.as_u64()?).ok()?;
        if !(1..=grainy_core::export::MAX_SEQUENCE_START).contains(&start) {
            return None;
        }
        if start != 1 {
            result.insert("sequence_start".into(), Value::from(start));
        }
    }
    if let Some(v) = object.get("collision") {
        let policy = grainy_core::export::CollisionPolicy::parse(v.as_str()?)?;
        if policy != grainy_core::export::CollisionPolicy::Rename {
            result.insert("collision".into(), Value::String(policy.as_str().into()));
        }
    }
    if let Some(v) = object.get("subfolder") {
        let sub = v.as_str()?;
        grainy_core::export::validate_subfolder(sub).ok()?;
        if !sub.is_empty() {
            result.insert("subfolder".into(), Value::String(sub.to_owned()));
        }
    }
    Some(result)
}

/// Port of `quick_export.copy_original`: creates a new original and XMP pair exclusively (an existing file is
/// an error) and cleans up only its own files on failure. `record` is the catalogue row (`path`, `info`, ...).
/// Returns `info['width']`, `info['height']` (0 when absent).
pub fn copy_original(record: &Value, destination: &Path) -> Result<(Value, Value)> {
    copy_original_with_guard(record, destination, &OverwriteGuard::disallow(None), None)
}

/// Like [`copy_original`], enforcing [`OverwriteGuard`] for both the copied original and its `.xmp` sidecar,
/// supporting mid-copy cancellation, rolling back halfway failures so a mixed pair is never left behind, and
/// recording receipts for both files when `guard.receipts` is set.
pub fn copy_original_with_guard(
    record: &Value,
    destination: &Path,
    guard: &OverwriteGuard,
    cancel: Option<&AtomicBool>,
) -> Result<(Value, Value)> {
    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(Error::Cancelled);
    }
    let platform = Platform::native();
    let destination_text = pathx::text(destination);
    let sidecar_text = pathx::with_suffix(platform, &destination_text, ".xmp");
    let sidecar_path = PathBuf::from(&sidecar_text);

    let original = record.get("path").and_then(Value::as_str).ok_or_else(|| Error::Type("KeyError: 'path'".into()))?;
    let original_path = Path::new(original);
    if same_target_path(original_path, destination)
        || same_target_path(&with_xmp_extension(original_path), &sidecar_path)
    {
        return Err(Error::value("원본과 같은 위치로 내보낼 수 없습니다."));
    }

    if let Err(refusal) = preflight_original_pair(destination, &sidecar_path, original_path, guard) {
        if refusal == OverwriteRefusal::OverwriteNotAllowed && !guard.allow_replace {
            let existing = if fs::symlink_metadata(destination).is_ok() { destination } else { &sidecar_path };
            return Err(Error::os(
                &io::Error::new(io::ErrorKind::AlreadyExists, "destination already exists"),
                existing,
                true,
            ));
        }
        return Err(Error::OverwriteRefused(refusal));
    }

    let temporary = tempfile::Builder::new().prefix("grainy-export-").tempdir()?;
    let settings = temporary.path().join("settings.xmp");
    write_sidecar(record, &settings)?;
    let xmp_bytes = fs::read(&settings)?;

    // Validate source readability up front so missing/non-regular sources keep the exact source path in OSError.
    let incoming = File::open(original_path).map_err(|e| Error::os(&e, original_path, true))?;
    if !incoming.metadata().map_err(|e| Error::os(&e, original_path, true))?.is_file() {
        return Err(Error::os(
            &io::Error::new(io::ErrorKind::InvalidInput, "source is not a regular file"),
            original_path,
            true,
        ));
    }
    drop(incoming);

    write_original_and_sidecar(original_path, destination, &sidecar_path, &xmp_bytes, guard, cancel).map_err(
        |err| match err {
            ExportWriteError::Cancelled => Error::Cancelled,
            ExportWriteError::Refused(OverwriteRefusal::OverwriteNotAllowed) if !guard.allow_replace => {
                let existing = if fs::symlink_metadata(destination).is_ok() { destination } else { &sidecar_path };
                Error::os(&io::Error::new(io::ErrorKind::AlreadyExists, "destination already exists"), existing, true)
            }
            ExportWriteError::Refused(refusal) => Error::OverwriteRefused(refusal),
            ExportWriteError::Io(io_err) => Error::os(&io_err, destination, true),
        },
    )?;

    crate::folder_sync::note_output(platform, &destination_text);
    crate::folder_sync::note_output(platform, &sidecar_text);
    let info = record.get("info").cloned().unwrap_or(json!({}));
    Ok((info.get("width").cloned().unwrap_or(json!(0)), info.get("height").cloned().unwrap_or(json!(0))))
}

/// Installed RAM in bytes (`render_cache.physical_memory`), `None` when it cannot be read.
pub fn physical_memory() -> Option<u64> {
    let Ok(mut system) = sysinfo::System::new() else { return None };
    system.refresh_memory();
    let total = system.total_memory();
    (total > 0).then_some(total)
}

/// Port of `quick_export.export_concurrency` with the machine given: photos exported at once. RAW decoding is
/// single-threaded, so a few in parallel raise throughput (measured in the oracle: 1 to 3 at a time cut a NEF
/// from 0.79 to 0.36 s). Bounded by CPU count and a quarter of RAM.
pub fn export_concurrency(records: &[Value], cpus: usize, memory: Option<u64>) -> Result<usize> {
    if records.len() < 2 || cpus < 8 {
        return Ok(1);
    }
    let mut pixels: u64 = 0;
    for r in records {
        let info = r.get("info").ok_or_else(|| Error::Type("KeyError: 'info'".into()))?;
        let side = |key: &str| -> Result<u64> {
            match info.get(key) {
                Some(v) if grainy_core::settings::truthy(v) => Ok(pyformat::py_int(v)?.max(0) as u64),
                _ => Ok(0),
            }
        };
        pixels = pixels.max(side("width")?.saturating_mul(side("height")?));
    }
    if pixels == 0 {
        pixels = 24_000_000;
    }
    let budget = memory.filter(|m| *m > 0).unwrap_or(8 * 1024 * 1024 * 1024) / 4;
    let per_photo = pixels.saturating_mul(3 * 4 * 8);
    let limit = (budget / per_photo.max(1)) as usize;
    Ok(1.max(4.min(cpus / 6).min(limit)))
}

/// [`export_concurrency`] for this machine (`os.cpu_count()` and the installed RAM).
pub fn export_concurrency_here(records: &[Value]) -> Result<usize> {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    export_concurrency(records, cpus, physical_memory())
}

/// Native Rust multi-core batch export concurrency: unlocks parallel LibRaw decode & codec encode
/// starting from 4-core machines (including 8–10 core Apple Silicon) up to 8 concurrent workers,
/// bounded by one-third of physical RAM using Grainy RS's compact float32 footprint.
pub fn rs_export_concurrency(records: &[Value], cpus: usize, memory: Option<u64>) -> Result<usize> {
    if records.len() < 2 || cpus < 4 {
        return Ok(1);
    }
    let mut pixels: u64 = 0;
    for r in records {
        let info = r.get("info").ok_or_else(|| Error::Type("KeyError: 'info'".into()))?;
        let side = |key: &str| -> Result<u64> {
            match info.get(key) {
                Some(v) if grainy_core::settings::truthy(v) => Ok(pyformat::py_int(v)?.max(0) as u64),
                _ => Ok(0),
            }
        };
        pixels = pixels.max(side("width")?.saturating_mul(side("height")?));
    }
    if pixels == 0 {
        pixels = 24_000_000;
    }
    let budget = memory.filter(|m| *m > 0).unwrap_or(8 * 1024 * 1024 * 1024) / 3;
    // Per-photo working set in Rust (source + developed float32 + encoder buffers ~ 4× RGB f32).
    let per_photo = pixels.saturating_mul(3 * 4 * 4);
    let ram_limit = (budget / per_photo.max(1)) as usize;
    let cpu_limit = (cpus / 2).clamp(2, 8);
    Ok(1.max(cpu_limit.min(ram_limit).min(records.len())))
}

/// [`rs_export_concurrency`] for this machine.
pub fn rs_export_concurrency_here(records: &[Value]) -> Result<usize> {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    rs_export_concurrency(records, cpus, physical_memory())
}

#[cfg(test)]
mod rs_concurrency_tests {
    use super::*;

    #[test]
    fn rs_export_concurrency_scales_on_apple_silicon_and_workstations() {
        let rec = json!({"info": {"width": 6000, "height": 4000}});
        let batch: Vec<Value> = vec![rec.clone(); 12];
        assert_eq!(rs_export_concurrency(&[rec], 16, Some(32 << 30)).unwrap(), 1);
        assert_eq!(rs_export_concurrency(&batch, 8, Some(16 << 30)).unwrap(), 4);
        assert_eq!(rs_export_concurrency(&batch, 16, Some(32 << 30)).unwrap(), 8);
        assert_eq!(rs_export_concurrency(&batch, 16, Some(2 << 30)).unwrap(), 1);
    }
}
