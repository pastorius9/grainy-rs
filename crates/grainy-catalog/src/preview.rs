//! Port of `luma/preview_store.py` packet storage. Rendering and JPEG encoding belong to codecs/engine.
use crate::{integer, invalid, json, object, profiles, settings, string, Catalog, Result};
use grainy_core::Settings;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Port of `preview_store.VERSION`.
pub const VERSION: i64 = 4;
/// Port of `preview_store.signature`; directories, missing and inaccessible paths return None.
pub fn signature(path: impl AsRef<Path>) -> Option<Value> {
    let path = path.as_ref();
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    let path = crate::path_text(&fs::canonicalize(path).ok()?);
    Some(json!({"path":path,"size":meta.len(),"mtime_ns":u64::try_from(modified).ok()?}))
}
/// Port of `preview_store.snapshot`; reads settings and preview token in one read transaction.
pub fn snapshot(directory: impl AsRef<Path>, id: i64, full: bool) -> Result<Option<Value>> {
    let directory = directory.as_ref();
    snapshot_from(directory, directory, id, full)
}

/// Read catalogue rows from a private database snapshot and preview signatures from the original library.
pub fn snapshot_from(database_folder: &Path, directory: &Path, id: i64, full: bool) -> Result<Option<Value>> {
    let c = Catalog::open_reader(database_folder)?;
    snapshot_on(&c, directory, id, full)
}

fn snapshot_on(c: &Catalog, directory: &Path, id: i64, full: bool) -> Result<Option<Value>> {
    let columns = if full { "p.path,s.token,p.edits,p.metadata" } else { "p.path,s.token" };
    let Some(mut value) = c
        .rows(&format!("SELECT {columns} FROM photos p JOIN preview_state s ON s.photo_id=p.id WHERE p.id=?"), [id])?
        .pop()
    else {
        return Ok(None);
    };
    let path = string(&value["path"])?;
    let source = signature(path);
    let denied =
        source.is_none() && matches!(fs::metadata(path),Err(e) if e.kind()==std::io::ErrorKind::PermissionDenied);
    let offline = if source.is_none() { signature(directory.join(format!("previews/{id}.npz"))) } else { None };
    value["id"] = id.into();
    value["source"] = source.unwrap_or(Value::Null);
    value["denied"] = denied.into();
    value["offline"] = offline.unwrap_or(Value::Null);
    if full {
        value["settings"] = settings(&profiles::loads(&c.db, string(&value["edits"])?)?)?.0.into();
        value["info"] = serde_json::from_str(string(&value["metadata"])?)?;
    }
    Ok(Some(value))
}
/// Port of `preview_store.files`.
pub fn files(directory: impl AsRef<Path>, id: i64) -> (PathBuf, PathBuf) {
    let base = directory.as_ref().join("thumbnails");
    (base.join(format!("{id}.jpg")), base.join(format!("{id}.json")))
}
/// Port of `preview_store.inspect` result; the JPEG packet is returned for the UI/codec renderer.
pub struct Inspection {
    /// Original validated/decodeable JPEG from `preview_store.inspect` (even if its stamp is stale).
    pub image: Option<Vec<u8>>,
    /// JSON fields `rebuild`, `status`, `snapshot`, `color_space` from `preview_store.inspect`.
    pub state: Value,
}
fn decode_jpeg(payload: &[u8]) -> Result<image::DynamicImage> {
    if payload.len() > 4 * 1024 * 1024 {
        return Err(invalid("thumbnail too large"));
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(payload), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(|e| invalid(format!("invalid thumbnail: {e}")))
}
/// Port of `preview_store.inspect`, including useful stale/offline renders and stamp limits.
pub fn inspect(directory: impl AsRef<Path>, id: i64) -> Result<Inspection> {
    let current = snapshot(&directory, id, false)?;
    inspect_snapshot(directory, id, current)
}
fn read_bounded(path: &Path, limit: usize, too_large: &str) -> Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let mut data = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(invalid(too_large));
    }
    Ok(data)
}

fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Port of `preview_store.inspect` with an already captured snapshot for worker/test isolation.
pub fn inspect_snapshot(directory: impl AsRef<Path>, id: i64, current: Option<Value>) -> Result<Inspection> {
    inspect_snapshot_with_image(directory, id, current, drop)
}

/// Inspect the packet and hand its validated pixels to the screen renderer without decoding twice.
pub fn inspect_snapshot_with_image(
    directory: impl AsRef<Path>,
    id: i64,
    current: Option<Value>,
    decoded: impl FnOnce(image::DynamicImage),
) -> Result<Inspection> {
    let Some(current) = current else {
        return Ok(Inspection {
            image: None,
            state: json!({"rebuild":false,"status":"카탈로그에서 제거됨","snapshot":null}),
        });
    };
    let (jpeg, stamp) = files(&directory, id);
    let mut image = None;
    let mut valid = false;
    let mut color_space = "sRGB".to_owned();
    let attempt = (|| -> Result<()> {
        let payload = read_bounded(&jpeg, 4 * 1024 * 1024, "thumbnail too large")?;
        decoded(decode_jpeg(&payload)?);
        let payload = image.insert(payload);
        let stamp_bytes = read_bounded(&stamp, 8192, "thumbnail stamp too large")?;
        let meta: Value = serde_json::from_slice(&stamp_bytes)?;
        object(&meta)?;
        let stored_space = meta.get("color_space");
        color_space = stored_space.and_then(Value::as_str).unwrap_or("sRGB").into();
        if stored_space.is_some_and(|v| v.as_str().is_none())
            || !["sRGB", "ProPhoto RGB"].contains(&color_space.as_str())
        {
            color_space = "sRGB".into();
            return Err(invalid("invalid thumbnail color space"));
        }
        valid = json::equivalent(&meta["version"], &json!(VERSION))
            && meta["token"] == current["token"]
            && meta["path"] == current["path"]
            && meta["sha256"] == profiles::hash(payload);
        if !current["source"].is_null() {
            valid = valid && json::equivalent(&meta["source"], &current["source"]);
        } else if !current["offline"].is_null() && meta["source"].is_null() {
            valid = valid && json::equivalent(&meta["offline"], &current["offline"]);
        }
        Ok(())
    })();
    if attempt.is_err() {
        valid = false;
    }
    let missing = current["source"].is_null();
    let rebuild = !valid && (!missing || !current["offline"].is_null());
    let denied = current["denied"] == true;
    let status = if denied {
        if valid {
            "접근 권한 필요"
        } else if rebuild {
            "갱신 중"
        } else if image.is_some() {
            "접근 권한 필요 · 이전 미리보기"
        } else {
            "접근 권한 필요"
        }
    } else if valid {
        if missing {
            "오프라인"
        } else {
            ""
        }
    } else if rebuild {
        "갱신 중"
    } else if image.is_some() {
        "원본 없음 · 이전 미리보기"
    } else {
        "원본 없음"
    };
    Ok(Inspection {
        image,
        state: json!({"rebuild":rebuild,"status":status,"snapshot":current,"color_space":color_space}),
    })
}
/// Port of `preview_store.replace_file`; Windows permission/sharing collisions retry for up to 95 ms.
pub fn replace_file(source: impl AsRef<Path>, target: impl AsRef<Path>) -> Result<()> {
    for attempt in 0..20 {
        match fs::rename(source.as_ref(), target.as_ref()) {
            Ok(()) => return Ok(()),
            Err(e)
                if attempt < 19
                    && (e.kind() == std::io::ErrorKind::PermissionDenied
                        || matches!(e.raw_os_error(), Some(32 | 33))) =>
            {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(invalid("replacement retry exhausted"))
}
fn cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}
/// Port of `preview_store.publish` after JPEG encoding (RGB thumbnail, ICC profile, quality 88).
/// Validity is checked under an IMMEDIATE transaction before atomic replacement of each packet file.
pub fn publish(
    directory: impl AsRef<Path>,
    state: &Value,
    jpeg_payload: &[u8],
    cancel: Option<&AtomicBool>,
    color_space: &str,
) -> Result<bool> {
    publish_with(directory.as_ref(), state, jpeg_payload, cancel, color_space, None)
}

fn publish_with(
    directory: &Path,
    state: &Value,
    jpeg_payload: &[u8],
    cancel: Option<&AtomicBool>,
    color_space: &str,
    connection: Option<&rusqlite::Connection>,
) -> Result<bool> {
    if cancelled(cancel) {
        return Ok(false);
    }
    if !["sRGB", "ProPhoto RGB"].contains(&color_space) {
        return Err(invalid("unsupported thumbnail color space"));
    }
    decode_jpeg(jpeg_payload)?;
    let id = integer(&state["id"])?;
    let path = string(&state["path"])?;
    string(&state["token"])?;
    let stamp = json!({"token":state["token"],"path":state["path"],"source":state["source"],"offline":state["offline"],"version":VERSION,"color_space":color_space,"sha256":profiles::hash(jpeg_payload)});
    let (jpeg, meta) = files(directory, id);
    fs::create_dir_all(directory.join("thumbnails"))?;
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let unique = format!(
        "{}.{}.{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| invalid("clock before epoch"))?.as_nanos(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let temp = jpeg.with_file_name(format!("{id}.jpg.{unique}.tmp"));
    let temp_meta = meta.with_file_name(format!("{id}.json.{unique}.tmp"));
    let work = (|| -> Result<bool> {
        write_synced(&temp, jpeg_payload)?;
        write_synced(&temp_meta, json::dumps(&stamp, true, false, false).as_bytes())?;
        let owned;
        let db = match connection {
            Some(db) => db,
            None => {
                owned = crate::query::open_connection(&directory.join("catalog.sqlite"))?;
                &owned
            }
        };
        crate::transaction::run(db, true, || -> Result<bool> {
            let row = db
                .prepare("SELECT p.path,s.token FROM photos p JOIN preview_state s ON p.id=s.photo_id WHERE p.id=?")?
                .query_map([id], crate::row_value)?
                .next()
                .transpose()?;
            let Some(row) = row else { return Ok(false) };
            if row["token"] != state["token"] || row["path"] != state["path"] {
                return Ok(false);
            }
            if signature(path).unwrap_or(Value::Null) != state["source"] {
                return Ok(false);
            }
            if state["source"].is_null()
                && signature(directory.join(format!("previews/{id}.npz"))).unwrap_or(Value::Null) != state["offline"]
            {
                return Ok(false);
            }
            if cancelled(cancel) {
                return Ok(false);
            }
            replace_file(&temp, &jpeg)?;
            replace_file(&temp_meta, &meta)?;
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS rs_published_thumbnails (
                id INTEGER PRIMARY KEY, jpeg_hash TEXT NOT NULL, stamp_hash TEXT NOT NULL, publication TEXT NOT NULL)",
            )?;
            db.execute(
                "INSERT OR REPLACE INTO rs_published_thumbnails(id,jpeg_hash,stamp_hash,publication) VALUES(?,?,?,?)",
                rusqlite::params![
                    id,
                    stamp["sha256"].as_str(),
                    profiles::hash(json::dumps(&stamp, true, false, false).as_bytes()),
                    unique
                ],
            )?;
            Ok(true)
        })
    })();
    let _ = fs::remove_file(temp);
    let _ = fs::remove_file(temp_meta);
    work
}
/// Port of `preview_store.store_render` after JPEG encoding; rejects stale settings/source signatures.
pub fn store_render(
    directory: impl AsRef<Path>,
    id: i64,
    settings_value: &Settings,
    jpeg: &[u8],
    source: &Value,
    offline: &Value,
    color_space: &str,
) -> Result<bool> {
    let directory = directory.as_ref();
    let state = snapshot(directory, id, true)?;
    let Some(state) = matching_render(state, settings_value, source, offline) else { return Ok(false) };
    publish(directory, &state, jpeg, None, color_space)
}

/// Validate and publish an import thumbnail on the importing catalogue connection. An outer
/// IMMEDIATE transaction can durably commit several packet registrations together.
pub fn store_render_on(
    catalog: &Catalog,
    id: i64,
    settings: &Settings,
    jpeg: &[u8],
    source: &Value,
    offline: &Value,
    color_space: &str,
) -> Result<bool> {
    if catalog.is_reader() {
        return Err(invalid("catalog is read-only"));
    }
    let directory = catalog.directory();
    let state = snapshot_on(catalog, directory, id, true)?;
    let Some(state) = matching_render(state, settings, source, offline) else { return Ok(false) };
    publish_with(directory, &state, jpeg, None, color_space, Some(catalog.connection()))
}

fn matching_render(state: Option<Value>, settings: &Settings, source: &Value, offline: &Value) -> Option<Value> {
    state.filter(|state| {
        json::equivalent(&state["settings"], &Value::Object(settings.0.clone()))
            && state["source"] == *source
            && state["offline"] == *offline
    })
}

/// Stored array in `preview_store.load_offline` NPZ packets (C-order H×W×3).
#[derive(Clone, Debug, PartialEq)]
pub struct Pixels {
    /// Array dimensions stored in `pixels.npy` or `legacy_pixels.npy`.
    pub shape: [usize; 3],
    /// Values converted to float32 as in `load_offline`.
    pub values: Vec<f32>,
    /// Whether the packet stores float16 rather than float32.
    pub half: bool,
}
/// Port of the NPZ packet consumed by `preview_store.load_offline`.
#[derive(Clone, Debug, PartialEq)]
pub struct OfflinePacket {
    /// Main `pixels` array, including native camera pixels when present.
    pub pixels: Pixels,
    /// JSON `info` scalar, retaining RAW metadata and working space.
    pub info: Value,
    /// Optional legacy rendering for a native RAW packet.
    pub legacy_pixels: Option<Pixels>,
}
fn read_npy(data: &[u8]) -> Result<(String, Vec<usize>, &[u8])> {
    if data.get(..6) != Some(b"\x93NUMPY") {
        return Err(invalid("invalid NPY header"));
    }
    let version = *data.get(6).ok_or_else(|| invalid("truncated NPY"))?;
    let (start, len): (usize, usize) = match version {
        1 => {
            let bytes = data.get(8..10).ok_or_else(|| invalid("truncated NPY"))?;
            (10, u16::from_le_bytes([bytes[0], bytes[1]]) as usize)
        }
        2 | 3 => {
            let bytes = data.get(8..12).ok_or_else(|| invalid("truncated NPY"))?;
            (12, u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
        }
        _ => return Err(invalid("unsupported NPY version")),
    };
    let end = start.checked_add(len).ok_or_else(|| invalid("NPY header length overflow"))?;
    let header = std::str::from_utf8(data.get(start..end).ok_or_else(|| invalid("truncated NPY header"))?)
        .map_err(|_| invalid("invalid NPY text"))?;
    if !header.contains("'fortran_order': False") {
        return Err(invalid("only C-order NPY packets supported"));
    }
    let descr = header
        .split("'descr':")
        .nth(1)
        .and_then(|s| s.trim().strip_prefix('\''))
        .and_then(|s| s.split('\'').next())
        .ok_or_else(|| invalid("missing NPY dtype"))?
        .to_owned();
    let shape = header
        .split("'shape':")
        .nth(1)
        .and_then(|s| s.split('(').nth(1))
        .and_then(|s| s.split(')').next())
        .ok_or_else(|| invalid("missing NPY shape"))?;
    let shape = shape
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<usize>().map_err(|_| invalid("invalid NPY shape")))
        .collect::<Result<Vec<_>>>()?;
    Ok((descr, shape, &data[end..]))
}
fn pixels(data: &[u8]) -> Result<Pixels> {
    let (dtype, shape, bytes) = read_npy(data)?;
    if shape.len() != 3 || shape[0] == 0 || shape[1] == 0 || shape[2] != 3 {
        return Err(invalid("offline pixels must be HxWx3"));
    }
    let half = match dtype.as_str() {
        "<f2" => true,
        "<f4" => false,
        _ => return Err(invalid("offline pixels must be little endian float16 or float32")),
    };
    let count =
        shape.iter().try_fold(1usize, |a, b| a.checked_mul(*b)).ok_or_else(|| invalid("pixel size overflow"))?;
    let size = if half { 2 } else { 4 };
    if count.checked_mul(size) != Some(bytes.len()) {
        return Err(invalid("pixel length mismatch"));
    }
    let values: Vec<f32> = if half {
        bytes.as_chunks::<2>().0.iter().map(|b| half::f16::from_bits(u16::from_le_bytes(*b)).to_f32()).collect()
    } else {
        bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
    };
    if values.iter().any(|v| !v.is_finite()) {
        return Err(invalid("offline pixels contain non-finite values"));
    }
    Ok(Pixels { shape: [shape[0], shape[1], shape[2]], values, half })
}
fn npy(dtype: &str, shape: &[usize], bytes: &[u8]) -> Vec<u8> {
    let dims = if shape.is_empty() {
        String::new()
    } else {
        format!("{},", shape.iter().map(usize::to_string).collect::<Vec<_>>().join(", "))
    };
    let mut header = format!("{{'descr': '{dtype}', 'fortran_order': False, 'shape': ({dims}), }}");
    let pad = (64 - (10 + header.len() + 1) % 64) % 64;
    header.push_str(&" ".repeat(pad));
    header.push('\n');
    let mut out = b"\x93NUMPY\x01\x00".to_vec();
    out.extend((header.len() as u16).to_le_bytes());
    out.extend(header.as_bytes());
    out.extend(bytes);
    out
}
fn encode_pixels(p: &Pixels) -> Result<Vec<u8>> {
    let count =
        p.shape.iter().try_fold(1usize, |a, b| a.checked_mul(*b)).ok_or_else(|| invalid("pixel size overflow"))?;
    if p.shape[2] != 3 || p.values.len() != count {
        return Err(invalid("invalid pixel dimensions"));
    }
    let bytes = if p.half {
        p.values.iter().flat_map(|v| half::f16::from_f32(*v).to_bits().to_le_bytes().to_vec()).collect::<Vec<_>>()
    } else {
        p.values.iter().flat_map(|v| v.to_le_bytes()).collect()
    };
    Ok(npy(if p.half { "<f2" } else { "<f4" }, &p.shape, &bytes))
}
/// Port of `preview_store.load_offline` packet reading, before camera-source/color conversion.
pub fn read_offline(path: impl AsRef<Path>) -> Result<OfflinePacket> {
    const MAX_PIXEL_BYTES: usize = 256 * 1024 * 1024;
    const MAX_INFO_BYTES: usize = 16 * 1024 * 1024;
    let file = fs::File::open(path)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| invalid(e.to_string()))?;
    let mut get = |name: &str, limit: usize| -> Result<Vec<u8>> {
        let f = zip.by_name(name).map_err(|e| invalid(e.to_string()))?;
        if f.size() > limit as u64 {
            return Err(invalid("offline array too large"));
        }
        let mut data = Vec::new();
        f.take(limit as u64 + 1).read_to_end(&mut data)?;
        if data.len() > limit {
            return Err(invalid("offline array too large"));
        }
        Ok(data)
    };
    let p = pixels(&get("pixels.npy", MAX_PIXEL_BYTES)?)?;
    let data = get("info.npy", MAX_INFO_BYTES)?;
    let (dtype, shape, bytes) = read_npy(&data)?;
    if !shape.is_empty() {
        return Err(invalid("offline info must be a scalar"));
    }
    let text = if let Some(n) = dtype.strip_prefix("<U") {
        let n = n.parse::<usize>().map_err(|_| invalid("invalid Unicode dtype"))?;
        if n.checked_mul(4) != Some(bytes.len()) {
            return Err(invalid("invalid Unicode scalar"));
        }
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| {
                char::from_u32(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .ok_or_else(|| invalid("invalid Unicode codepoint"))
            })
            .collect::<Result<String>>()?
            .trim_end_matches('\0')
            .to_owned()
    } else {
        return Err(invalid("offline info must be a Unicode scalar"));
    };
    let info = serde_json::from_str(&text)?;
    let legacy_pixels = match zip.by_name("legacy_pixels.npy") {
        Ok(file) => {
            if file.size() > MAX_PIXEL_BYTES as u64 {
                return Err(invalid("offline array too large"));
            }
            let mut bytes = Vec::new();
            file.take(MAX_PIXEL_BYTES as u64 + 1).read_to_end(&mut bytes)?;
            if bytes.len() > MAX_PIXEL_BYTES {
                return Err(invalid("offline array too large"));
            }
            Some(pixels(&bytes)?)
        }
        Err(zip::result::ZipError::FileNotFound) => None,
        Err(e) => return Err(invalid(e.to_string())),
    };
    Ok(OfflinePacket { pixels: p, info, legacy_pixels })
}
/// Writes the NPZ schema consumed by `preview_store.load_offline` (as `manager.py` does).
/// Image processing, RAW wrapping, and working-space conversion remain caller responsibilities.
pub fn write_offline(path: impl AsRef<Path>, packet: &OfflinePacket) -> Result<()> {
    let text = json::dumps(&packet.info, true, false, false);
    let info = npy(
        &format!("<U{}", text.chars().count()),
        &[],
        &text.chars().flat_map(|c| (c as u32).to_le_bytes()).collect::<Vec<_>>(),
    );
    let mut arrays = vec![("pixels.npy", encode_pixels(&packet.pixels)?), ("info.npy", info)];
    if let Some(p) = &packet.legacy_pixels {
        arrays.push(("legacy_pixels.npy", encode_pixels(p)?));
    }
    let path = path.as_ref();
    let mut stage = tempfile::NamedTempFile::new_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
    let mut zip = zip::ZipWriter::new(stage.as_file_mut());
    for (name, data) in arrays {
        zip.start_file(
            name,
            zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
        )
        .map_err(|e| invalid(e.to_string()))?;
        zip.write_all(&data)?;
    }
    zip.finish().map_err(|e| invalid(e.to_string()))?.sync_all()?;
    stage.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Port of `preview_store.load_offline` after unpacking: chooses legacy/native pixels and marks provenance.
/// A caller-supplied color-management adapter ports `colorio.convert`; native camera RGB is identified by
/// `info.raw_native` and carries the unmodified `info.raw_info` needed by `rawcolor.CameraSource`.
pub fn load_offline(
    directory: impl AsRef<Path>,
    id: i64,
    settings: &Settings,
    convert: impl FnOnce(Pixels, &str, &str) -> Result<Pixels>,
) -> Result<(Pixels, Value)> {
    let path = directory.as_ref().join(format!("previews/{id}.npz"));
    let fingerprint = signature(&path).unwrap_or(Value::Null);
    let packet = read_offline(&path)?;
    let mut source = packet.pixels;
    let mut info = packet.info;
    object(&info)?;
    if let Some(recorded_path) = info["file_fingerprint"]["path"].as_str() {
        let catalog = Catalog::open_reader(directory.as_ref())?;
        let row = catalog.photo(id)?.ok_or_else(|| invalid("offline preview has no catalog photo"))?;
        // Relinking may have changed the catalog path since import. Compare the original
        // fingerprints when available, otherwise compare against the catalog path itself.
        let original = &row["info"]["file_fingerprint"];
        let expected = original["path"].as_str().or_else(|| row["path"].as_str()).unwrap_or_default();
        let platform = catalog.platform();
        if platform.path_key(recorded_path) != platform.path_key(expected)
            || (original["size"].is_number()
                && info["file_fingerprint"]["size"].is_number()
                && original["size"] != info["file_fingerprint"]["size"])
        {
            return Err(invalid("offline preview belongs to a different source"));
        }
    }
    let enabled = settings.str("raw_mode") != "legacy"
        || settings.bool("dcp_profile")
        || settings.bool("embedded_gain_map")
        || settings.bool("negative");
    if !enabled {
        if let Some(legacy) = packet.legacy_pixels {
            source = legacy;
            info["raw_native"] = false.into();
        }
    }
    if grainy_core::settings::truthy(&info["raw_native"]) {
        if info.get("raw_info").is_none() {
            return Err(invalid("native offline preview is missing raw_info"));
        }
        info["working_space"] = settings.str("working_space").into();
    } else if enabled {
        return Err(invalid("offline preview has no native sensor information"));
    } else {
        let old = info["working_space"].as_str().unwrap_or("sRGB");
        let new = settings.str("working_space");
        if old != new {
            source = convert(
                source,
                if old == "ProPhoto" { "Linear ProPhoto" } else { "Linear sRGB" },
                if new == "ProPhoto" { "Linear ProPhoto" } else { "Linear sRGB" },
            )?;
            info["working_space"] = new.into();
        }
    }
    source.half = false;
    info["offline_preview"] = true.into();
    info["offline_fingerprint"] = fingerprint;
    Ok((source, info))
}

/// Default on-disk thumbnail + offline preview cache limit (2 GiB).
pub const DEFAULT_CACHE_LIMIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Summary returned by [`prune_cache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneStats {
    pub removed_files: usize,
    pub freed_bytes: u64,
}

/// Only thumbnail pairs published with a content receipt can be reclaimed. Legacy pairs,
/// loose files and offline packets have no such proof and stay in place.
pub fn prune_cache(directory: impl AsRef<Path>, max_bytes: u64) -> Result<PruneStats> {
    prune_before(directory.as_ref(), max_bytes, SystemTime::now(), || {})
}

fn prune_before(
    directory: &Path,
    max_bytes: u64,
    started: SystemTime,
    after_scan: impl FnOnce(),
) -> Result<PruneStats> {
    let mut stats = PruneStats::default();
    let safe_dir = || fs::symlink_metadata(directory.join("thumbnails")).is_ok_and(|m| m.file_type().is_dir());
    if !safe_dir() {
        return Ok(stats);
    }
    let mut db = rusqlite::Connection::open_with_flags(
        directory.join("catalog.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    db.busy_timeout(Duration::from_secs(2))?;
    crate::catalog::tune_connection(&db, true)?;
    if !db.table_exists(None, "rs_published_thumbnails")? {
        return Ok(stats);
    }
    let mut candidates = Vec::new();
    let mut total = 0;
    let file_info = |path: &Path| {
        let m = fs::symlink_metadata(path).ok()?;
        m.file_type().is_file().then_some((m.modified().ok()?, m.len()))
    };
    {
        let mut stmt =
            db.prepare("SELECT r.id, p.id IS NOT NULL, r.publication FROM rs_published_thumbnails r LEFT JOIN photos p ON r.id=p.id")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?)))? {
            let (id, live, publication) = row?;
            let (jpg, stamp) = files(directory, id);
            if let (Some((j, a)), Some((s, b))) = (file_info(&jpg), file_info(&stamp)) {
                if j.max(s) < started && a <= 4 * 1024 * 1024 && b <= 8192 {
                    candidates.push((live, j.max(s), id, a + b, publication));
                    total += a + b;
                }
            }
        }
    }
    after_scan();
    candidates.sort_unstable();
    for (live, _, id, size, publication) in candidates {
        if live && total <= max_bytes {
            break;
        }
        // Serialize the final ownership and age checks with catalog restore, import and publish.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        use rusqlite::OptionalExtension;
        let receipt = tx
            .query_row(
                "SELECT jpeg_hash,stamp_hash,EXISTS(SELECT 1 FROM photos WHERE id=?1)
            FROM rs_published_thumbnails WHERE id=?1 AND publication=?2",
                rusqlite::params![id, publication],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)),
            )
            .optional()?;
        let Some((jpeg_hash, stamp_hash, still_live)) = receipt else { continue };
        if live != still_live || !safe_dir() {
            continue;
        }
        let (jpg, stamp) = files(directory, id);
        let verified = |path: &Path, hash: &str, limit| {
            file_info(path).is_some_and(|(time, len)| time < started && len <= limit)
                && fs::read(path).is_ok_and(|bytes| profiles::hash(&bytes) == hash)
        };
        if verified(&jpg, &jpeg_hash, 4 * 1024 * 1024) && verified(&stamp, &stamp_hash, 8192) {
            fs::remove_file(jpg)?;
            fs::remove_file(stamp)?;
            tx.execute("DELETE FROM rs_published_thumbnails WHERE id=?", [id])?;
            tx.commit()?;
            total = total.saturating_sub(size);
            stats.removed_files += 2;
            stats.freed_bytes += size;
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod prune_tests {
    use super::*;

    #[test]
    fn prune_requires_unchanged_receipts_and_skips_new_publications() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::new(dir.path()).unwrap();
        let bytes = |name| fs::write(dir.path().join(name), b"original").unwrap();
        bytes("thumbnails/2024.jpg");
        fs::create_dir(dir.path().join("previews")).unwrap();
        bytes("previews/2024.jpg");
        bytes("previews/2.npz");
        bytes("thumbnails/a.tmp");
        let (jpg, stamp) = files(dir.path(), 1);
        fs::write(&jpg, b"published").unwrap();
        fs::write(&stamp, b"stamp").unwrap();
        let db = catalog.connection();
        db.execute_batch("CREATE TABLE rs_published_thumbnails(id INTEGER PRIMARY KEY,jpeg_hash TEXT,stamp_hash TEXT,publication TEXT)")
            .unwrap();
        db.execute(
            "INSERT INTO rs_published_thumbnails VALUES(1,?,?,'first')",
            [profiles::hash(b"published"), profiles::hash(b"stamp")],
        )
        .unwrap();
        assert_eq!(prune_before(dir.path(), 0, UNIX_EPOCH, || {}).unwrap().removed_files, 0);
        fs::write(&jpg, b"user replacement").unwrap();
        assert_eq!(prune_cache(dir.path(), 0).unwrap().removed_files, 0);
        fs::write(&jpg, b"published").unwrap();
        let later = SystemTime::now() + Duration::from_secs(1);
        // A second publisher replaced both files with identical bytes while the pruner
        // walked. A coarse filesystem timestamp can still precede the cutoff.
        let republished = prune_before(dir.path(), 0, later, || {
            db.execute("UPDATE rs_published_thumbnails SET publication='second' WHERE id=1", []).unwrap();
        })
        .unwrap();
        assert_eq!(republished.removed_files, 0);
        assert!(jpg.exists() && stamp.exists());
        assert_eq!(prune_before(dir.path(), 0, later, || {}).unwrap().removed_files, 2);
        for name in ["thumbnails/2024.jpg", "previews/2024.jpg", "previews/2.npz", "thumbnails/a.tmp"] {
            assert_eq!(fs::read(dir.path().join(name)).unwrap(), b"original");
        }
    }
}
