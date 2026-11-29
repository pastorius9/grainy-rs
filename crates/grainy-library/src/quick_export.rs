//! Port of `luma/quick_export.py`: quick export presets and lossless original copies with Grainy XMP settings.

use crate::pyformat::{self, Arg};
use crate::xmp::write_sidecar;
use crate::{pathx, Error, Result};
use grainy_catalog::folders::Platform;
use grainy_catalog::Catalog;
use serde_json::{json, Map, Value};
use std::fs::{self, File};
use std::io;
use std::path::Path;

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
    let name = pyformat::format(naming, &[("stem", Arg::Str("photo".into())), ("n", Arg::Int(1))]).ok()?;
    let platform = Platform::native();
    if name.trim().is_empty() || pathx::name(platform, &name) != name || name.chars().any(|c| "<>:\"/\\|?*".contains(c))
    {
        return None;
    }
    Some(result)
}

/// Port of `quick_export.copy_original`: creates a new original and XMP pair exclusively (an existing file is
/// an error) and cleans up only its own files on failure. `record` is the catalogue row (`path`, `info`, ...).
/// Returns `info['width']`, `info['height']` (0 when absent).
pub fn copy_original(record: &Value, destination: &Path) -> Result<(Value, Value)> {
    let platform = Platform::native();
    let destination_text = pathx::text(destination);
    let sidecar = pathx::with_suffix(platform, &destination_text, ".xmp");
    let mut created: Vec<String> = Vec::new();
    let outcome = (|| -> Result<()> {
        let original =
            record.get("path").and_then(Value::as_str).ok_or_else(|| Error::Type("KeyError: 'path'".into()))?;
        if pathx::same(platform, &pathx::resolve(platform, original), &pathx::resolve(platform, &destination_text)) {
            return Err(Error::value("원본과 같은 위치로 내보낼 수 없습니다."));
        }
        let temporary = tempfile::Builder::new().prefix("grainy-export-").tempdir()?;
        let settings = temporary.path().join("settings.xmp");
        write_sidecar(record, &settings)?;
        for (source, target) in
            [(original.to_owned(), destination_text.clone()), (pathx::text(&settings), sidecar.clone())]
        {
            let target_path = Path::new(&target);
            if fs::symlink_metadata(target_path).is_ok() {
                return Err(Error::os(
                    &io::Error::new(io::ErrorKind::AlreadyExists, "destination already exists"),
                    target_path,
                    true,
                ));
            }
            let source_path = Path::new(&source);
            let mut incoming = File::open(source_path).map_err(|e| Error::os(&e, source_path, true))?;
            if !incoming.metadata().map_err(|e| Error::os(&e, source_path, true))?.is_file() {
                return Err(Error::os(
                    &io::Error::new(io::ErrorKind::InvalidInput, "source is not a regular file"),
                    source_path,
                    true,
                ));
            }
            let parent_dir =
                target_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
            let mut staged =
                tempfile::NamedTempFile::new_in(parent_dir).map_err(|e| Error::os(&e, target_path, true))?;
            io::copy(&mut incoming, staged.as_file_mut()).map_err(|e| Error::os(&e, target_path, true))?;
            staged.as_file().sync_all().map_err(|e| Error::os(&e, target_path, true))?;
            staged.persist_noclobber(target_path).map_err(|e| Error::os(&e.error, target_path, true))?;
            created.push(target.clone());
        }
        Ok(())
    })();
    if let Err(error) = outcome {
        for path in created.iter().rev() {
            let _ = fs::remove_file(path);
        }
        return Err(error);
    }
    crate::folder_sync::note_output(platform, &destination_text);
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
